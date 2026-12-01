//! R9-B runtime selection and execution admission proofs.
//!
//! These tests exercise the production selection/admission path, not only
//! readiness constructors: a real factory or Smart Brain selection, the
//! mandatory consumed selection gate, the orchestrator binding, and the job
//! creation admission boundary. Health, configuration, compatibility and
//! availability context alone can never stand in for sealed probe evidence.

use crate::creation_factory::{self, FactoryRoute};
use crate::jobs::{self, CreateImageGenerationJobInput, CreateVideoGenerationJobInput};
use crate::model_strategy::{Choice, Source};
use crate::orchestrator::{self, BindingBasis, TaskCapability};
use crate::project::ProjectState;
use crate::provider_readiness::{SelectionGate, admit_execution};

fn temp_project(name: &str) -> (tempfile::TempDir, ProjectState) {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join(name), name).unwrap();
    (directory, project)
}

fn a1111_options(checkpoint: &str) -> Vec<u8> {
    test_support::ok_response(
        &serde_json::to_vec(&serde_json::json!({
            "sd_model_checkpoint": checkpoint,
            "sd_models": [],
        }))
        .unwrap(),
    )
}

/// The A1111 probe cache is process-wide, so cache-sensitive tests
/// serialize on the shared probe-cache test lock — plus a cache reset under
/// it — to keep each test's exchange count deterministic.
fn serial_probe() -> crate::provider_readiness::ProbeCacheTestGuard {
    let guard = crate::provider_readiness::probe_cache_test_lock();
    crate::provider_readiness::clear_cache();
    guard
}

fn mock_a1111(
    checkpoint: &str,
) -> (
    test_support::MockHttpServer,
    crate::image_generation::ImageProviderConfig,
) {
    let answer = a1111_options(checkpoint);
    let server = test_support::MockHttpServer::serve(vec![answer.clone(), answer]);
    let config = crate::image_generation::ImageProviderConfig {
        enabled: true,
        base_url: server.base_url().to_string(),
        timeout_seconds: 5,
        ..crate::image_generation::ImageProviderConfig::default()
    };
    (server, config)
}

fn image_generation_request(
    checkpoint: Option<&str>,
) -> crate::image_generation::ImageGenerationRequest {
    crate::image_generation::ImageGenerationRequest {
        schema_version: 1,
        prompt: "r9-b admission fixture".into(),
        negative_prompt: None,
        width: 256,
        height: 256,
        seed: Some(7),
        steps: 10,
        guidance: 7.0,
        output_count: 1,
        checkpoint: checkpoint.map(str::to_string),
        intent: crate::image_generation::ImageIntent::ConceptArt,
    }
}

#[test]
fn verified_a1111_selection_binds_and_executes() {
    let _probe = serial_probe();
    let checkpoint = "r9-b.safetensors";
    let (_server, config) = mock_a1111(checkpoint);
    let methods = creation_factory::available_methods(false, &config, Some(checkpoint));
    let route = creation_factory::route(
        "generate an image of a crate",
        creation_factory::FactoryPolicy::default(),
        &methods,
    );
    assert_eq!(
        route.selected.as_ref().map(|method| method.id.as_str()),
        Some("local.a1111")
    );

    let binding = orchestrator::bind(
        TaskCapability::Image,
        Some(&route),
        None,
        orchestrator::factory_selection_gate(
            TaskCapability::Image,
            Some(&route),
            &config,
            Some(checkpoint),
            None,
        ),
    );
    assert_eq!(binding.provider_id.as_deref(), Some("local.a1111"));
    assert_eq!(binding.basis, BindingBasis::FactoryMethod);
    let bound = binding.readiness.expect("binding retains sealed readiness");
    assert_eq!(bound.provider_id, "local.a1111");
    assert_eq!(bound.capability, "text_to_image");

    let (_directory, project) = temp_project("R9B image admission");
    let mut registry = crate::providers::ProviderRegistry::phase6(true).unwrap();
    registry
        .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
        .unwrap();
    let evidence = crate::provider_readiness::verify_a1111(&config, Some(checkpoint));
    let created = jobs::create_image_generation(
        &project,
        &registry,
        &crate::hardware::HardwareSnapshot::unknown(),
        CreateImageGenerationJobInput {
            request: image_generation_request(Some(checkpoint)),
            provider_id: None,
        },
        &evidence,
        &config,
    )
    .unwrap();
    assert_eq!(
        created.job.job_type,
        crate::image_generation::IMAGE_JOB_TYPE
    );
}

#[test]
fn unverified_providers_cannot_be_selected_or_executed() {
    let image_config = crate::image_generation::ImageProviderConfig::default();
    let video_choice = Choice {
        source: Source::Local,
        provider_id: crate::video_generation::PROVIDER_ID.into(),
        model: "wan".into(),
        label: "Local ComfyUI (Wan)".into(),
        reason: "test offer".into(),
    };
    let binding = orchestrator::bind(
        TaskCapability::Video,
        None,
        Some(&video_choice),
        orchestrator::model_selection_gate(
            TaskCapability::Video,
            Some(&video_choice),
            &image_config,
            None,
        ),
    );
    assert_eq!(binding.provider_id, None);
    assert_eq!(binding.basis, BindingBasis::None);
    assert!(binding.reason.contains("provider_readiness_unknown"));
    let bound = binding
        .readiness
        .expect("selection retains its Unknown record");
    assert_eq!(bound.provider_id, crate::video_generation::PROVIDER_ID);
    assert_eq!(bound.capability, "text_to_video");

    let (_directory, project) = temp_project("R9B video refusal");
    let error = jobs::create_video_generation(
        &project,
        &crate::providers::ProviderRegistry::phase6(true).unwrap(),
        &crate::hardware::HardwareSnapshot::unknown(),
        CreateVideoGenerationJobInput {
            request: crate::video_generation::VideoGenerationRequest {
                schema_version: 1,
                mode: crate::video_generation::VideoMode::TextToVideo,
                prompt: "r9-b refusal fixture".into(),
                negative_prompt: None,
                width: 256,
                height: 256,
                frame_count: 5,
                fps: 8,
                seed: None,
                profile: crate::video_generation::PROFILE_ID.into(),
                source_asset_id: None,
            },
            provider_id: Some(crate::video_generation::PROVIDER_ID.into()),
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("provider_readiness_unknown"),
        "execution must keep the canonical refusal: {error:?}"
    );
}

#[test]
fn caller_health_configuration_and_availability_cannot_admit_a1111() {
    let checkpoint = "r9-b-health.safetensors";
    let (_server, mut config) = mock_a1111(checkpoint);
    config.enabled = true;
    let record = crate::provider_readiness::capability_readiness(
        crate::image_generation::PROVIDER_ID,
        "text_to_image",
        crate::providers::HealthState::Healthy,
        false,
        Some(crate::providers::AvailabilityStage::Tested),
        "reachable and configured",
    );
    assert_eq!(
        record.state,
        crate::provider_readiness::ReadinessState::Unknown
    );
    admit_execution(&record).expect_err("context alone must not admit");

    let binding = orchestrator::bind(
        TaskCapability::Image,
        None,
        None,
        SelectionGate::unproven_provider(crate::image_generation::PROVIDER_ID, "text_to_image"),
    );
    assert_eq!(binding.provider_id, None);
    assert!(binding.reason.contains("provider_readiness_unknown"));
}

#[test]
fn a1111_evidence_is_bound_to_its_exact_configuration() {
    let _probe = serial_probe();
    let checkpoint = "r9-b.safetensors";
    let (_server, config) = mock_a1111(checkpoint);
    let evidence = crate::provider_readiness::verify_a1111(&config, Some(checkpoint));
    evidence
        .admit(&config, Some(checkpoint))
        .expect("exact configuration admits");

    let mut changed = config.clone();
    changed.timeout_seconds = config.timeout_seconds.saturating_add(1).max(1);
    let refusal = evidence
        .admit(&changed, Some(checkpoint))
        .expect_err("changed configuration must invalidate evidence");
    assert_eq!(refusal.code, "provider_readiness_unknown");

    let mut wrong_provider = config.clone();
    wrong_provider.provider_id = "cloud.gemini".into();
    evidence
        .admit(&wrong_provider, Some(checkpoint))
        .expect_err("evidence is not reusable for another provider");

    evidence
        .admit(&config, Some("another.safetensors"))
        .expect_err("evidence is not reusable for another checkpoint");
}

#[test]
fn selection_evidence_cannot_cross_providers_or_capabilities() {
    let _probe = serial_probe();
    let checkpoint = "r9-b.safetensors";
    let (_server, config) = mock_a1111(checkpoint);
    let local_choice = Choice {
        source: Source::Local,
        provider_id: crate::image_generation::PROVIDER_ID.into(),
        model: "stable-diffusion".into(),
        label: "Local Automatic1111".into(),
        reason: "test offer".into(),
    };
    let cloud_choice = Choice {
        source: Source::Online,
        provider_id: crate::image_generation::CLOUD_PROVIDER_ID.into(),
        model: "gemini-nano-banana-2.1".into(),
        label: "Cloud Gemini image".into(),
        reason: "test offer".into(),
    };

    // Genuine image evidence must not be rebound to the cloud selection, and
    // image evidence must not cover an unrelated mesh task.
    let mismatched_provider = orchestrator::bind(
        TaskCapability::Image,
        None,
        Some(&cloud_choice),
        SelectionGate::image(&config, Some(checkpoint)),
    );
    assert_eq!(mismatched_provider.provider_id, None);
    assert!(
        mismatched_provider
            .reason
            .contains("does not match sealed selection")
    );

    let mismatched_capability = orchestrator::bind(
        TaskCapability::Mesh,
        None,
        Some(&local_choice),
        SelectionGate::image(&config, Some(checkpoint)),
    );
    assert_eq!(mismatched_capability.provider_id, None);
    assert!(mismatched_capability.reason.contains("does not cover"));
}

#[test]
fn a_refused_image_choice_leaves_a_verified_alternative_selectable() {
    let _probe = serial_probe();
    let checkpoint = "r9-b.safetensors";
    let (_server, config) = mock_a1111(checkpoint);
    let cloud_choice = Choice {
        source: Source::Online,
        provider_id: crate::image_generation::CLOUD_PROVIDER_ID.into(),
        model: "gemini-nano-banana-2.1".into(),
        label: "Cloud Gemini image".into(),
        reason: "test offer".into(),
    };
    let local_choice = Choice {
        source: Source::Local,
        provider_id: crate::image_generation::PROVIDER_ID.into(),
        model: "stable-diffusion".into(),
        label: "Local Automatic1111".into(),
        reason: "test offer".into(),
    };
    let mut decision = crate::smart_brain::RoutingDecision {
        goal: "generate an image of a crate".into(),
        task_kind: "image".into(),
        candidates: vec![cloud_choice.clone(), local_choice.clone()],
        selected: Some(cloud_choice),
        provider_id: Some(crate::image_generation::CLOUD_PROVIDER_ID.into()),
        model: Some("gemini-nano-banana-2.1".into()),
        evidence: Vec::new(),
        routing_reason: "test route".into(),
        requires_confirmation: false,
        executable: true,
        executable_provider: Some(crate::image_generation::CLOUD_PROVIDER_ID.into()),
        execution_path: None,
        selection_is_advisory: false,
        execution_route: None,
        unsupported_reason: None,
        override_applied: false,
        plan_id: None,
    };
    let binding = crate::smart_brain::bind_canonical_model_selection(
        &mut decision,
        TaskCapability::Image,
        &config,
        Some(checkpoint),
        true,
    );
    // The refused cloud selection is not silently rebound: only the
    // independently verified local evidence may take its place.
    assert_eq!(binding.provider_id.as_deref(), Some("local.a1111"));
    assert_eq!(
        decision
            .selected
            .as_ref()
            .map(|choice| choice.provider_id.as_str()),
        Some("local.a1111")
    );
    assert!(decision.unsupported_reason.is_none());
}

#[test]
fn production_fallback_needs_its_own_verified_gate() {
    let _probe = serial_probe();
    let checkpoint = "r9-b.safetensors";
    let (_server, config) = mock_a1111(checkpoint);
    let local_choice = Choice {
        source: Source::Local,
        provider_id: crate::image_generation::PROVIDER_ID.into(),
        model: "stable-diffusion".into(),
        label: "Local Automatic1111".into(),
        reason: "test offer".into(),
    };
    let binding = orchestrator::bind_with_verified_fallback(
        TaskCapability::Image,
        None,
        Some(&local_choice),
        SelectionGate::unproven_provider(
            crate::image_generation::CLOUD_PROVIDER_ID,
            "text_to_image",
        ),
        SelectionGate::image(&config, Some(checkpoint)),
    );
    assert_eq!(binding.provider_id.as_deref(), Some("local.a1111"));
    assert_eq!(binding.basis, BindingBasis::ModelPlan);
}

#[test]
fn blender_mesh_selection_and_execution_use_the_same_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let blender = crate::blender::version_fixture_for_tests(directory.path());
    let method = crate::creation_factory::FactoryMethod {
        id: "nexora.blender.mesh".into(),
        label: "Blender mesh processing".into(),
        kind: crate::creation_factory::MethodKind::Procedural,
        capabilities: vec![crate::creation_factory::Capability::MeshProcessing],
        state: crate::creation_factory::MethodState::Ready,
        detail: "test mesh method".into(),
        paid: false,
        requires_model: None,
    };
    let route = FactoryRoute {
        intent: crate::creation_factory::classify("optimize this mesh"),
        capability: Some(crate::creation_factory::Capability::MeshProcessing),
        selected: Some(method),
        alternatives: Vec::new(),
        paid_alternative: None,
        procedural_kind: None,
        reason: "test mesh route".into(),
    };
    let binding = orchestrator::bind(
        TaskCapability::Mesh,
        Some(&route),
        None,
        orchestrator::factory_selection_gate(
            TaskCapability::Mesh,
            Some(&route),
            &crate::image_generation::ImageProviderConfig::default(),
            None,
            Some(blender.as_path()),
        ),
    );
    assert_eq!(binding.provider_id.as_deref(), Some("local.blender"));
    assert_eq!(binding.basis, BindingBasis::FactoryMethod);
    let bound = binding.readiness.expect("binding retains Blender evidence");
    assert_eq!(bound.provider_id, "local.blender");
    assert_eq!(bound.capability, "model_processing");

    let unsupported = orchestrator::bind(
        TaskCapability::Mesh,
        Some(&route),
        None,
        SelectionGate::unproven_provider("local.blender", "cleanup_optimization"),
    );
    assert_eq!(unsupported.provider_id, None);
    assert!(unsupported.reason.contains("provider_readiness_unknown"));
}

fn single_probe_config(
    server: &test_support::MockHttpServer,
) -> crate::image_generation::ImageProviderConfig {
    crate::image_generation::ImageProviderConfig {
        enabled: true,
        base_url: server.base_url().to_string(),
        timeout_seconds: 5,
        ..crate::image_generation::ImageProviderConfig::default()
    }
}

/// Different probe identities never share evidence, even when verified on
/// parallel threads: each identity observes its own endpoint exactly once,
/// each admits only under its own configuration, and cross-identity
/// admission fails closed with Unknown.
#[test]
fn parallel_probes_for_different_identities_cannot_share_evidence() {
    let _probe = serial_probe();
    let server_a = test_support::MockHttpServer::serve(vec![a1111_options("parallel-a.safetensors")]);
    let config_a = single_probe_config(&server_a);
    let server_b = test_support::MockHttpServer::serve(vec![a1111_options("parallel-b.safetensors")]);
    let config_b = single_probe_config(&server_b);
    std::thread::scope(|scope| {
        let pending_a = scope.spawn(|| {
            crate::provider_readiness::verify_a1111(&config_a, Some("parallel-a.safetensors"))
        });
        let pending_b = scope.spawn(|| {
            crate::provider_readiness::verify_a1111(&config_b, Some("parallel-b.safetensors"))
        });
        let evidence_a = pending_a.join().unwrap();
        let evidence_b = pending_b.join().unwrap();
        evidence_a
            .admit(&config_a, Some("parallel-a.safetensors"))
            .expect("own identity admits");
        evidence_b
            .admit(&config_b, Some("parallel-b.safetensors"))
            .expect("own identity admits");
        let cross_a = evidence_a
            .admit(&config_b, Some("parallel-b.safetensors"))
            .expect_err("cross-identity admission must fail");
        assert_eq!(cross_a.code, "provider_readiness_unknown");
        let cross_b = evidence_b
            .admit(&config_a, Some("parallel-a.safetensors"))
            .expect_err("cross-identity admission must fail");
        assert_eq!(cross_b.code, "provider_readiness_unknown");
    });
    server_a.join();
    server_b.join();
}

/// Parallel verifications for the same identity share the single cached
/// observation instead of re-probing: after one warm-up exchange the mock
/// sees no further traffic however many threads verify concurrently.
#[test]
fn parallel_probes_for_the_same_identity_share_one_observation() {
    let _probe = serial_probe();
    let checkpoint = "parallel-same.safetensors";
    let server = test_support::MockHttpServer::serve(vec![a1111_options(checkpoint)]);
    let config = single_probe_config(&server);
    let warmed = crate::provider_readiness::verify_a1111(&config, Some(checkpoint));
    warmed
        .admit(&config, Some(checkpoint))
        .expect("warmed identity admits");
    std::thread::scope(|scope| {
        let pending: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| crate::provider_readiness::verify_a1111(&config, Some(checkpoint))))
            .collect();
        for pending_evidence in pending {
            let evidence = pending_evidence.join().unwrap();
            assert!(evidence.diagnostic().is_selectable());
            evidence
                .admit(&config, Some(checkpoint))
                .expect("cached identity admits for every thread");
        }
    });
    server.join();
}

/// A checkpoint change is a new probe identity: it re-observes the endpoint,
/// the fresh evidence admits under the new checkpoint, the stale evidence no
/// longer admits under it, and the original identity keeps admitting — the
/// second observation augments the cache instead of evicting the first. A
/// configuration change (here the timeout) is likewise a new identity with
/// the same re-observe-and-augment behavior.
#[test]
fn checkpoint_change_reobserves_without_evicting_the_prior_identity() {
    let _probe = serial_probe();
    let server = test_support::MockHttpServer::serve(vec![
        a1111_options("ckpt-one.safetensors"),
        a1111_options("ckpt-two.safetensors"),
        a1111_options("ckpt-two.safetensors"),
    ]);
    let config = single_probe_config(&server);
    let first = crate::provider_readiness::verify_a1111(&config, Some("ckpt-one.safetensors"));
    first
        .admit(&config, Some("ckpt-one.safetensors"))
        .expect("first identity admits");
    let second = crate::provider_readiness::verify_a1111(&config, Some("ckpt-two.safetensors"));
    second
        .admit(&config, Some("ckpt-two.safetensors"))
        .expect("second identity admits");
    let stale = first
        .admit(&config, Some("ckpt-two.safetensors"))
        .expect_err("stale evidence must fail under the new checkpoint");
    assert_eq!(stale.code, "provider_readiness_unknown");
    first
        .admit(&config, Some("ckpt-one.safetensors"))
        .expect("original identity still admits");
    let retimed = crate::image_generation::ImageProviderConfig {
        timeout_seconds: 9,
        ..config.clone()
    };
    let third = crate::provider_readiness::verify_a1111(&retimed, Some("ckpt-two.safetensors"));
    third
        .admit(&retimed, Some("ckpt-two.safetensors"))
        .expect("retimed identity admits after re-observing");
    let stale_config = second
        .admit(&retimed, Some("ckpt-two.safetensors"))
        .expect_err("evidence from the old timeout must fail under the new config");
    assert_eq!(stale_config.code, "provider_readiness_unknown");
    second
        .admit(&config, Some("ckpt-two.safetensors"))
        .expect("prior-timeout identity still admits");
    assert_eq!(server.requests().len(), 3);
}
