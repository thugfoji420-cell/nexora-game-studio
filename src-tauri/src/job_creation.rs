//! Phase 2A.12.1: the admission wiring shared by the real job-creation
//! commands.
//!
//! The commands themselves only gather facts from `AppState` (the live
//! resource snapshot, the registered providers and the engines installed on
//! this machine) and then hand them to this module. Keeping the decision and
//! persistence here — instead of inline in each Tauri handler — is what makes
//! the wiring testable without a real Tauri app, a real engine or a real
//! generator. Nothing here starts, stops, reserves or re-routes anything.

use crate::{
    hunyuan_generation::{HunyuanGenerationRequest, HunyuanMode},
    image_generation::{self, ImageGenerationRequest},
    job_admission::{self},
    jobs::{self, JobInfo},
    model3d_generation::{Model3dGenerationRequest, Model3dMode},
    project::ProjectState,
    providers::Capability,
    resource_guard::{self, MemoryStatus},
    resource_pressure::{
        self, AdmissionRequest, ExistingGate, JobScale, JobTask, ResourceSnapshot,
    },
    video_generation::{self, VideoGenerationRequest, VideoMode},
};

/// One registered provider, reduced to the facts an admission decision needs.
#[derive(Clone, Debug)]
pub(crate) struct ProviderFacts {
    pub provider_id: String,
    pub label: String,
    pub enabled: bool,
    pub ready: bool,
    pub remote: bool,
    pub capabilities: Vec<Capability>,
}

/// Everything the advisor needs, gathered from `AppState` once per creation.
#[derive(Clone, Debug)]
pub(crate) struct AdmissionFacts {
    pub snapshot: ResourceSnapshot,
    pub memory: Option<MemoryStatus>,
    pub providers: Vec<ProviderFacts>,
    pub installed_engines: Vec<String>,
}

/// What was recorded, or why nothing was. The caller logs a `Failed`; a
/// `Skipped` outcome is a normal, honest "no evidence" (a diagnostic job, a
/// provider without an estimate, a pin-less engine).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AttachOutcome {
    Attached,
    Skipped(&'static str),
    Failed(String),
}

/// Runtime engine behind a provider id, when it has one.
pub(crate) fn runtime_for_provider(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "local.a1111" => Some("automatic1111"),
        "local.hunyuan" => Some("hunyuan3d"),
        "local.comfyui" => Some("comfyui"),
        _ if provider_id == video_generation::BACKUP_PROVIDER_ID => Some("comfyui"),
        _ => None,
    }
}

/// Capability a task maps to in the provider registry.
pub(crate) fn capability_for(task: JobTask) -> Capability {
    match task {
        JobTask::TextToImage => Capability::TextToImage,
        JobTask::ImageToImage => Capability::ImageToImage,
        JobTask::TextToVideo => Capability::TextToVideo,
        JobTask::ImageToVideo => Capability::ImageToVideo,
        JobTask::TextTo3d => Capability::HunyuanTextTo3d,
        JobTask::ImageTo3d => Capability::HunyuanImageTo3d,
        JobTask::TextureGeneration => Capability::TextureGeneration,
        JobTask::MeshProcessing | JobTask::BlenderCleanup | JobTask::LodGeneration => {
            Capability::MeshProcessing
        }
        JobTask::PromptGeneration => Capability::PromptGeneration,
    }
}

/// The model identity a provider genuinely exposes at request time.
///
/// Only real identities are returned: the checkpoint NEXORA actually pins for
/// A1111, the Gemini image model the adapter actually calls (its configured
/// value, or the adapter's own default), and the diffusion model the shipped
/// ComfyUI graph hardcodes. Providers that select a model internally (Hunyuan,
/// and Blender which is an engine, not a model) return `None` — a filename, a
/// provider label or a display name is never promoted to a model id.
pub(crate) fn model_identity(
    provider_id: &str,
    checkpoint: Option<&str>,
    gemini_model: Option<&str>,
) -> Option<String> {
    fn clean(value: Option<&str>) -> Option<String> {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    }
    match provider_id {
        image_generation::PROVIDER_ID => clean(checkpoint),
        image_generation::CLOUD_PROVIDER_ID => {
            clean(gemini_model).or_else(|| Some(image_generation::CLOUD_DEFAULT_MODEL.to_string()))
        }
        video_generation::PROVIDER_ID | video_generation::BACKUP_PROVIDER_ID => {
            Some(video_generation::DIFFUSION_MODEL.to_string())
        }
        _ => None,
    }
}

/// The task/scale/parameter triple a specific request implies. One helper per
/// request type, so the command handler and the tests cannot drift apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AdmissionInputs {
    pub task: JobTask,
    pub scale: JobScale,
    pub parameters: Vec<(String, String)>,
}

pub(crate) fn image_inputs(request: &ImageGenerationRequest) -> AdmissionInputs {
    AdmissionInputs {
        task: JobTask::TextToImage,
        scale: JobScale {
            batch: Some(request.output_count),
            width: Some(request.width),
            height: Some(request.height),
            frames: None,
        },
        parameters: vec![
            ("steps".to_string(), request.steps.to_string()),
            ("guidance".to_string(), request.guidance.to_string()),
        ],
    }
}

pub(crate) fn video_inputs(request: &VideoGenerationRequest) -> AdmissionInputs {
    AdmissionInputs {
        task: match request.mode {
            VideoMode::TextToVideo => JobTask::TextToVideo,
            VideoMode::ImageToVideo => JobTask::ImageToVideo,
        },
        scale: JobScale {
            batch: Some(1),
            width: Some(request.width),
            height: Some(request.height),
            frames: Some(request.frame_count),
        },
        parameters: vec![
            ("frames".to_string(), request.frame_count.to_string()),
            ("fps".to_string(), request.fps.to_string()),
        ],
    }
}

pub(crate) fn model3d_inputs(request: &Model3dGenerationRequest) -> AdmissionInputs {
    AdmissionInputs {
        task: match request.mode {
            Model3dMode::TextTo3d => JobTask::TextTo3d,
            Model3dMode::ImageTo3d => JobTask::ImageTo3d,
        },
        scale: JobScale {
            batch: Some(1),
            ..Default::default()
        },
        parameters: vec![("quality".to_string(), request.quality.clone())],
    }
}

pub(crate) fn hunyuan_inputs(request: &HunyuanGenerationRequest) -> AdmissionInputs {
    AdmissionInputs {
        task: match request.mode {
            HunyuanMode::TextTo3d => JobTask::TextTo3d,
            HunyuanMode::ImageTo3d => JobTask::ImageTo3d,
        },
        scale: JobScale {
            batch: Some(1),
            ..Default::default()
        },
        parameters: vec![
            ("quality".to_string(), request.quality.clone()),
            (
                "texture".to_string(),
                request
                    .generate_texture
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "default".into()),
            ),
        ],
    }
}

pub(crate) fn processing_inputs(profile: &str, quality: &str) -> AdmissionInputs {
    AdmissionInputs {
        task: JobTask::MeshProcessing,
        scale: JobScale::default(),
        parameters: vec![
            ("profile".to_string(), profile.to_string()),
            ("quality".to_string(), quality.to_string()),
        ],
    }
}

/// Build the advisory request for one task/provider from gathered facts. The
/// existing resource gate is consulted here and its refusal is carried into
/// the request, so the advisory layer can never be more permissive.
pub(crate) fn admission_request(
    task: JobTask,
    provider_id: &str,
    scale: &JobScale,
    facts: &AdmissionFacts,
) -> Result<AdmissionRequest, String> {
    let view = facts
        .providers
        .iter()
        .find(|view| view.provider_id == provider_id)
        .ok_or_else(|| format!("provider {provider_id} is not registered"))?;
    let runtime_id = runtime_for_provider(provider_id);
    let busy = runtime_id.is_some_and(|runtime| {
        facts
            .snapshot
            .busy_engines
            .iter()
            .any(|engine| engine == runtime)
    });
    // A resident engine that is already serving (even while idle between jobs)
    // must not be judged as a fresh start: its footprint is already committed,
    // and asking the start preflight for the same memory would refuse every job
    // after the first one. `already_running` below covers both cases; this flag
    // only decides whether the start gate applies.
    let engine_resident = runtime_id.is_some_and(|runtime| {
        facts.snapshot.engines.iter().any(|engine| {
            engine.runtime_id == runtime && matches!(engine.state.as_str(), "ready" | "busy")
        })
    });
    let startable = match provider_id {
        // Blender is launched per task, never as a resident service.
        "local.blender" => true,
        _ => runtime_id
            .map(|runtime| {
                resource_guard::is_demand_started(runtime)
                    && facts
                        .installed_engines
                        .iter()
                        .any(|engine| engine == runtime)
            })
            .unwrap_or(false),
    };
    let existing_gate = if engine_resident {
        ExistingGate::Allowed
    } else {
        match runtime_id.and_then(resource_guard::demand_for) {
            Some(demand) => {
                let holders: Vec<String> = facts
                    .snapshot
                    .engines
                    .iter()
                    .filter(|engine| engine.runtime_id != runtime_id.unwrap_or_default())
                    .filter(|engine| matches!(engine.state.as_str(), "ready" | "busy"))
                    .map(|engine| match engine.process_id {
                        Some(pid) => format!("{} (pid {pid})", engine.display_name),
                        None => engine.display_name.clone(),
                    })
                    .collect();
                match resource_guard::preflight(
                    runtime_id.unwrap_or_default(),
                    demand,
                    facts.memory,
                    &holders,
                ) {
                    Ok(()) => ExistingGate::Allowed,
                    Err(refusal) => ExistingGate::Refused(refusal.to_string()),
                }
            }
            None => ExistingGate::NotApplicable,
        }
    };
    Ok(AdmissionRequest {
        task,
        provider_id: provider_id.to_string(),
        provider_label: view.label.clone(),
        enabled: view.enabled,
        ready: view.ready,
        startable,
        busy,
        // A cloud provider never consumes this machine's RAM or VRAM, so it is
        // not judged by the local engine footprint.
        remote: view.remote,
        task_supported: view.capabilities.contains(&capability_for(task)),
        already_running: busy || engine_resident,
        existing_gate,
        estimate: resource_pressure::estimate(
            task,
            scale,
            match view.remote {
                true => None,
                false => task.local_engine(),
            },
            None,
            None,
        ),
    })
}

/// Record what the advisor said about a job that already exists.
///
/// Best-effort by construction: an unregistered provider or an unmeasurable
/// machine leaves the job without evidence, and a storage failure is returned
/// to the caller (never swallowed into a fake record). Nothing here starts an
/// engine, reserves memory, advances the job or re-decides the gate.
#[allow(clippy::too_many_arguments)]
pub(crate) fn attach(
    project: &ProjectState,
    job: &mut JobInfo,
    inputs: &AdmissionInputs,
    provider_id: Option<&str>,
    model_id: Option<&str>,
    facts: &AdmissionFacts,
    now_ms: u64,
) -> AttachOutcome {
    let Some(provider_id) = provider_id else {
        // A job with no provider (delay diagnostics) has no AI footprint to
        // estimate; inventing one would be worse than recording nothing.
        return AttachOutcome::Skipped("job names no provider");
    };
    let Ok(request) = admission_request(inputs.task, provider_id, &inputs.scale, facts) else {
        return AttachOutcome::Skipped("provider has no admission facts");
    };
    let admission = resource_pressure::admit(&facts.snapshot, &request, now_ms);
    let record = job_admission::build(
        now_ms,
        &job.job_type,
        inputs.task,
        Some(provider_id),
        model_id,
        &inputs.scale,
        inputs.parameters.clone(),
        admission,
        &facts.snapshot,
    );
    match jobs::record_resource_admission(project, &job.job_id, &record) {
        Ok(()) => {
            job.resource_admission = Some(record);
            AttachOutcome::Attached
        }
        Err(error) => AttachOutcome::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hardware::HardwareSnapshot,
        jobs::{self, CreateDiagnosticJobInput, FailureMode},
        providers::{HealthState, ProviderRegistry},
        resource_guard::MemoryStatus,
    };

    const MIB: u64 = 1024 * 1024;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let project =
            ProjectState::create(&dir.path().join("project"), "Job Creation Wiring").unwrap();
        (dir, project)
    }

    fn bytes(mib: u64) -> u64 {
        mib * MIB
    }

    fn memory(available_mib: u64) -> Option<MemoryStatus> {
        Some(MemoryStatus::from_bytes(
            bytes(4096),
            bytes(4096 + available_mib),
            bytes(16384),
            bytes(available_mib),
        ))
    }

    fn snapshot(available_mib: u64, free_vram_mib: u64) -> ResourceSnapshot {
        ResourceSnapshot {
            schema_version: 1,
            captured_at_ms: 1,
            age_ms: 0,
            stale: false,
            memory: resource_pressure::MemoryPressure {
                total_mib: Some(16384),
                available_mib: Some(available_mib),
                used_mib: Some(16384 - available_mib.min(16384)),
                pressure_percent: None,
                level: resource_pressure::PressureLevel::Normal,
                ..Default::default()
            },
            commit: resource_pressure::CommitPressure {
                used_mib: Some(4096),
                limit_mib: Some(4096 + available_mib),
                headroom_mib: Some(available_mib),
                pressure_percent: None,
                level: resource_pressure::PressureLevel::Normal,
                ..Default::default()
            },
            gpus: vec![resource_pressure::GpuPressure {
                name: "fixture gpu".into(),
                vendor: "nvidia".into(),
                dedicated_total_mib: Some(8192),
                dedicated_used_mib: Some(8192 - free_vram_mib.min(8192)),
                dedicated_free_mib: Some(free_vram_mib),
                level: resource_pressure::PressureLevel::Normal,
                ..Default::default()
            }],
            cpu: resource_pressure::CpuPressure {
                utilization_percent: Some(10),
                logical_count: Some(8),
                ..Default::default()
            },
            engines: Vec::new(),
            busy_engines: Vec::new(),
            active_jobs: 0,
            heavy_work_active: false,
            confidence: resource_pressure::MeasurementConfidence::Reported,
            errors: Vec::new(),
        }
    }

    fn blind_snapshot() -> ResourceSnapshot {
        let mut blind = snapshot(8192, 7900);
        blind.memory.total_mib = None;
        blind.memory.available_mib = None;
        blind.memory.used_mib = None;
        blind.commit.headroom_mib = None;
        blind.gpus[0].dedicated_total_mib = None;
        blind.gpus[0].dedicated_free_mib = None;
        blind.confidence = resource_pressure::MeasurementConfidence::Unknown;
        blind.errors = vec!["commit reading unavailable".into()];
        blind
    }

    fn provider(
        provider_id: &str,
        label: &str,
        remote: bool,
        capabilities: &[Capability],
    ) -> ProviderFacts {
        ProviderFacts {
            provider_id: provider_id.into(),
            label: label.into(),
            enabled: true,
            ready: true,
            remote,
            capabilities: capabilities.to_vec(),
        }
    }

    fn facts_with(snapshot: ResourceSnapshot, memory: Option<MemoryStatus>) -> AdmissionFacts {
        use Capability::*;
        AdmissionFacts {
            snapshot,
            memory,
            providers: vec![
                provider(
                    image_generation::PROVIDER_ID,
                    "Automatic1111",
                    false,
                    &[TextToImage, ImageToImage],
                ),
                provider(
                    image_generation::CLOUD_PROVIDER_ID,
                    "Gemini",
                    true,
                    &[TextToImage, ImageToImage],
                ),
                provider(
                    video_generation::PROVIDER_ID,
                    "ComfyUI",
                    false,
                    &[TextToVideo, ImageToVideo],
                ),
                provider(
                    "local.hunyuan",
                    "Hunyuan3D",
                    false,
                    &[HunyuanTextTo3d, HunyuanImageTo3d],
                ),
                provider("local.blender", "Blender", false, &[MeshProcessing]),
                provider(
                    "test.fixture.model3d",
                    "Fixture 3D",
                    false,
                    &[HunyuanTextTo3d, HunyuanImageTo3d],
                ),
            ],
            installed_engines: Vec::new(),
        }
    }

    fn facts() -> AdmissionFacts {
        facts_with(snapshot(8192, 7900), memory(8192))
    }

    fn image_request() -> ImageGenerationRequest {
        ImageGenerationRequest {
            schema_version: 1,
            prompt: "a lighthouse at dusk".into(),
            negative_prompt: None,
            width: 512,
            height: 512,
            seed: Some(7),
            steps: 20,
            guidance: 7.0,
            output_count: 2,
            checkpoint: None,
            intent: image_generation::ImageIntent::ConceptArt,
        }
    }

    fn video_request(mode: VideoMode) -> VideoGenerationRequest {
        VideoGenerationRequest {
            schema_version: 1,
            mode,
            prompt: "waves".into(),
            negative_prompt: None,
            width: 320,
            height: 192,
            frame_count: 9,
            fps: 8,
            seed: None,
            profile: video_generation::PROFILE_ID.into(),
            source_asset_id: None,
        }
    }

    fn model3d_request() -> Model3dGenerationRequest {
        Model3dGenerationRequest {
            schema_version: 1,
            mode: Model3dMode::TextTo3d,
            prompt: "a chair".into(),
            negative_prompt: None,
            source_asset_id: None,
            profile: crate::model3d_generation::PROFILE_ID.into(),
            quality: "draft".into(),
            seed: None,
            output_format: "glb".into(),
        }
    }

    fn hunyuan_request() -> HunyuanGenerationRequest {
        HunyuanGenerationRequest {
            schema_version: 1,
            mode: HunyuanMode::TextTo3d,
            prompt: "a lantern".into(),
            negative_prompt: None,
            source_asset_id: None,
            profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
            quality: "draft".into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: Some(false),
        }
    }

    /// A canonical refusal must fail before persistence: no job row exists and
    /// the refusal names the exact provider/capability that lacked verified
    /// execution evidence.
    fn assert_canonical_refusal_creates_no_jobs<T, E>(
        project: &ProjectState,
        result: Result<T, E>,
        provider_id: &str,
        capability: &str,
    ) where
        T: std::fmt::Debug,
        E: std::fmt::Display,
    {
        let error = result
            .expect_err("an unverified provider/capability must not create a job")
            .to_string();
        assert!(
            error.contains("provider_readiness_unknown"),
            "refusal must use the canonical code: {error}"
        );
        assert!(
            error.contains(provider_id),
            "refusal must name {provider_id}: {error}"
        );
        assert!(
            error.contains(capability),
            "refusal must name {capability}: {error}"
        );
        let count: i64 = project
            .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(count, 0, "a refused creation must persist no job row");
    }

    fn attach_new(
        project: &ProjectState,
        job: &mut JobInfo,
        inputs: &AdmissionInputs,
        provider: &str,
        model: Option<&str>,
        facts: &AdmissionFacts,
    ) -> AttachOutcome {
        attach(project, job, inputs, Some(provider), model, facts, 1_000)
    }

    #[test]
    fn model_identity_never_invents_an_identifier() {
        assert_eq!(
            model_identity(
                image_generation::PROVIDER_ID,
                Some("sdxl.safetensors"),
                None
            ),
            Some("sdxl.safetensors".into())
        );
        assert_eq!(
            model_identity(image_generation::PROVIDER_ID, None, Some("ignored")),
            None,
            "a local checkpoint is unknown until the config names one"
        );
        assert_eq!(
            model_identity(image_generation::PROVIDER_ID, Some("   "), None),
            None
        );
        assert_eq!(
            model_identity(image_generation::CLOUD_PROVIDER_ID, None, None),
            Some(image_generation::CLOUD_DEFAULT_MODEL.into())
        );
        assert_eq!(
            model_identity(
                image_generation::CLOUD_PROVIDER_ID,
                None,
                Some("gemini-custom")
            ),
            Some("gemini-custom".into())
        );
        assert_eq!(
            model_identity(video_generation::PROVIDER_ID, None, None),
            Some(video_generation::DIFFUSION_MODEL.into())
        );
        assert_eq!(
            model_identity(video_generation::BACKUP_PROVIDER_ID, None, None),
            Some(video_generation::DIFFUSION_MODEL.into())
        );
        assert_eq!(
            model_identity("local.hunyuan", Some("x"), Some("y")),
            None,
            "Hunyuan exposes no model identifier at request time"
        );
        assert_eq!(model_identity("local.blender", None, None), None);
    }

    #[test]
    fn image_inputs_carry_the_request_scale() {
        let inputs = image_inputs(&image_request());
        assert_eq!(inputs.task, resource_pressure::JobTask::TextToImage);
        assert_eq!(inputs.scale.batch, Some(2));
        assert_eq!(inputs.scale.width, Some(512));
        assert_eq!(
            inputs.parameters,
            vec![
                ("steps".to_string(), "20".to_string()),
                ("guidance".to_string(), "7".to_string()),
            ]
        );
    }

    #[test]
    fn video_inputs_map_both_modes_to_their_task() {
        let text = video_inputs(&video_request(VideoMode::TextToVideo));
        assert_eq!(text.task, resource_pressure::JobTask::TextToVideo);
        assert_eq!(text.scale.frames, Some(9));
        assert_eq!(text.scale.batch, Some(1));
        let image = video_inputs(&video_request(VideoMode::ImageToVideo));
        assert_eq!(image.task, resource_pressure::JobTask::ImageToVideo);
    }

    #[test]
    fn three_dimensional_inputs_keep_mode_and_quality() {
        let model = model3d_inputs(&model3d_request());
        assert_eq!(model.task, resource_pressure::JobTask::TextTo3d);
        assert_eq!(model.parameters, vec![("quality".into(), "draft".into())]);
        let hunyuan = hunyuan_inputs(&hunyuan_request());
        assert_eq!(hunyuan.task, resource_pressure::JobTask::TextTo3d);
        assert_eq!(
            hunyuan.parameters,
            vec![
                ("quality".to_string(), "draft".to_string()),
                ("texture".to_string(), "false".to_string()),
            ]
        );
        let processing = processing_inputs("vehicle", "master");
        assert_eq!(processing.task, resource_pressure::JobTask::MeshProcessing);
        assert_eq!(
            processing.parameters,
            vec![
                ("profile".to_string(), "vehicle".to_string()),
                ("quality".to_string(), "master".to_string()),
            ]
        );
    }

    #[test]
    fn an_unregistered_provider_cannot_be_requested() {
        let error = admission_request(
            resource_pressure::JobTask::TextToImage,
            "local.ghost",
            &JobScale::default(),
            &facts(),
        )
        .unwrap_err();
        assert!(error.contains("not registered"));
    }

    #[test]
    fn the_existing_gate_refusal_is_carried_into_the_request() {
        let starved = facts_with(snapshot(64, 64), memory(64));
        let request = admission_request(
            resource_pressure::JobTask::TextToImage,
            image_generation::PROVIDER_ID,
            &JobScale::default(),
            &starved,
        )
        .unwrap();
        assert!(matches!(
            request.existing_gate,
            resource_pressure::ExistingGate::Refused(_)
        ));
        let admission = resource_pressure::admit(&starved.snapshot, &request, 1_000);
        assert_eq!(admission.state, resource_pressure::AdmissionState::Blocked);
    }

    #[test]
    fn a_resident_engine_is_not_judged_as_a_fresh_start() {
        let mut resident = snapshot(64, 64);
        resident
            .engines
            .push(resource_pressure::EngineResourceView {
                runtime_id: "automatic1111".into(),
                display_name: "Automatic1111".into(),
                state: "ready".into(),
                process_id: Some(4372),
                working_set_mib: Some(7132),
                owned_by_nexora: true,
            });
        let facts = facts_with(resident, memory(64));
        let request = admission_request(
            resource_pressure::JobTask::TextToImage,
            image_generation::PROVIDER_ID,
            &JobScale::default(),
            &facts,
        )
        .unwrap();
        assert_eq!(
            request.existing_gate,
            resource_pressure::ExistingGate::Allowed
        );
        assert!(request.already_running);
        let admission = resource_pressure::admit(&facts.snapshot, &request, 1_000);
        assert_eq!(
            admission.state,
            resource_pressure::AdmissionState::AlreadyRunning
        );
    }

    #[test]
    fn a_cloud_provider_is_judged_without_local_engine_memory() {
        let starved = facts_with(snapshot(64, 64), memory(64));
        let request = admission_request(
            resource_pressure::JobTask::TextToImage,
            image_generation::CLOUD_PROVIDER_ID,
            &JobScale::default(),
            &starved,
        )
        .unwrap();
        assert!(request.remote);
        assert_eq!(
            request.existing_gate,
            resource_pressure::ExistingGate::NotApplicable
        );
    }

    #[test]
    fn local_image_job_creation_stores_evidence_and_the_model_identity() {
        let (_dir, project) = project();
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) =
            image_generation::verified_local_probe_for_tests(None);
        let created = jobs::create_image_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateImageGenerationJobInput {
                request: image_request(),
                provider_id: Some(image_generation::PROVIDER_ID.into()),
            },
            &probe_evidence,
            &probe_config,
        )
        .unwrap();
        let mut job = created.job;
        let outcome = attach_new(
            &project,
            &mut job,
            &image_inputs(&image_request()),
            image_generation::PROVIDER_ID,
            Some("sdxl.safetensors"),
            &facts(),
        );
        assert_eq!(outcome, AttachOutcome::Attached);
        let stored = jobs::resource_admission(&project, &job.job_id)
            .unwrap()
            .expect("evidence recorded");
        assert_eq!(stored.job_type, "image.generate");
        assert_eq!(stored.task, resource_pressure::JobTask::TextToImage);
        assert_eq!(
            stored.provider_id.as_deref(),
            Some(image_generation::PROVIDER_ID)
        );
        assert_eq!(stored.model_id.as_deref(), Some("sdxl.safetensors"));
        assert_eq!(stored.scale.batch, Some(2));
        assert!(job.resource_admission.is_some());
        assert_eq!(
            jobs::get(&project, &job.job_id).unwrap().resource_admission,
            Some(stored)
        );
    }

    #[test]
    fn cloud_image_job_creation_without_execution_evidence_is_refused() {
        let (_dir, project) = project();
        let mut registry = ProviderRegistry::phase8(false, false).unwrap();
        registry
            .set_cloud_gemini_state(true, HealthState::Healthy, None)
            .unwrap();
        let result = jobs::create_image_generation_with_key(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateImageGenerationJobInput {
                request: image_request(),
                provider_id: Some(image_generation::CLOUD_PROVIDER_ID.into()),
            },
            "fixture-key".to_string(),
        );
        assert_canonical_refusal_creates_no_jobs(
            &project,
            result,
            image_generation::CLOUD_PROVIDER_ID,
            "text_to_image",
        );
    }

    #[test]
    fn video_job_creation_without_execution_evidence_is_refused() {
        let (_dir, project) = project();
        let mut registry = ProviderRegistry::phase7(false, true).unwrap();
        registry
            .set_local_comfyui_state(true, true, true, None)
            .unwrap();
        let result = jobs::create_video_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateVideoGenerationJobInput {
                request: video_request(VideoMode::TextToVideo),
                provider_id: Some(video_generation::PROVIDER_ID.into()),
            },
        );
        assert_canonical_refusal_creates_no_jobs(
            &project,
            result,
            video_generation::PROVIDER_ID,
            "text_to_video",
        );
    }

    #[test]
    fn hunyuan_job_creation_without_execution_evidence_is_refused() {
        // Deterministic refusal: the endpoint-parameterized path against a
        // closed loopback port, so the verdict never depends on ambient
        // port-8081 state. Same sealed admission path as production.
        let _guard = crate::provider_readiness::probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(false, true).unwrap();
        let result = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateHunyuanGenerationJobInput {
                request: hunyuan_request(),
                provider_id: Some("local.hunyuan".into()),
            },
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
            crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
        );
        assert_canonical_refusal_creates_no_jobs(
            &project,
            result,
            "local.hunyuan",
            "hunyuan.text_to_3d",
        );
    }

    #[test]
    fn model3d_job_creation_attaches_evidence_to_the_created_job() {
        let (_dir, project) = project();
        let mut job = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        let outcome = attach_new(
            &project,
            &mut job,
            &model3d_inputs(&model3d_request()),
            "test.fixture.model3d",
            None,
            &facts(),
        );
        assert_eq!(outcome, AttachOutcome::Attached);
        assert!(
            jobs::resource_admission(&project, &job.job_id)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_diagnostic_job_records_nothing_and_still_creates() {
        let (_dir, project) = project();
        let job = jobs::create(
            &project,
            CreateDiagnosticJobInput {
                duration_ms: 10,
                failure_mode: FailureMode::None,
                max_attempts: 2,
            },
        )
        .unwrap();
        assert_eq!(jobs::stored_job_provider_id(&project, &job.job_id), None);
        assert!(
            jobs::resource_admission(&project, &job.job_id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_job_whose_provider_has_no_facts_stays_without_evidence() {
        let (_dir, project) = project();
        let mut job = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        let mut facts = facts();
        facts
            .providers
            .retain(|view| view.provider_id != "test.fixture.model3d");
        let outcome = attach_new(
            &project,
            &mut job,
            &model3d_inputs(&model3d_request()),
            "test.fixture.model3d",
            None,
            &facts,
        );
        assert_eq!(
            outcome,
            AttachOutcome::Skipped("provider has no admission facts")
        );
        assert!(job.resource_admission.is_none());
        assert!(
            jobs::resource_admission(&project, &job.job_id)
                .unwrap()
                .is_none()
        );
        assert!(jobs::get(&project, &job.job_id).is_ok());
    }

    #[test]
    fn a_persistence_failure_is_reported_and_never_faked() {
        let (_dir, project) = project();
        let mut job = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        project
            .with_db(|db| db.execute_batch("PRAGMA query_only=ON"))
            .unwrap();
        let outcome = attach_new(
            &project,
            &mut job,
            &model3d_inputs(&model3d_request()),
            "test.fixture.model3d",
            None,
            &facts(),
        );
        assert!(matches!(outcome, AttachOutcome::Failed(_)));
        assert!(job.resource_admission.is_none());
    }

    #[test]
    fn unknown_measurements_stay_unknown_and_are_listed() {
        let (_dir, project) = project();
        let mut job = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        let blind = facts_with(blind_snapshot(), None);
        let outcome = attach_new(
            &project,
            &mut job,
            &model3d_inputs(&model3d_request()),
            "test.fixture.model3d",
            None,
            &blind,
        );
        assert_eq!(outcome, AttachOutcome::Attached);
        let stored = jobs::resource_admission(&project, &job.job_id)
            .unwrap()
            .unwrap();
        assert_ne!(
            stored.admission.state,
            resource_pressure::AdmissionState::Safe
        );
        assert!(stored.availability.physical_free_mib.is_none());
        assert!(
            stored
                .missing_measurements
                .iter()
                .any(|entry| entry.contains("commit"))
        );
    }

    #[test]
    fn a_stale_snapshot_is_recorded_as_stale() {
        let (_dir, project) = project();
        let mut job = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        let mut stale = facts();
        stale.snapshot.stale = true;
        stale.snapshot.age_ms = 120_000;
        stale.snapshot.captured_at_ms = 0;
        attach(
            &project,
            &mut job,
            &model3d_inputs(&model3d_request()),
            Some("test.fixture.model3d"),
            None,
            &stale,
            600_000,
        );
        let stored = jobs::resource_admission(&project, &job.job_id)
            .unwrap()
            .unwrap();
        assert!(stored.snapshot.stale);
        assert!(stored.admission.snapshot_stale);
    }

    #[test]
    fn evidence_is_per_job_and_never_shared() {
        let (_dir, project) = project();
        let mut first = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        let mut second = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        attach_new(
            &project,
            &mut first,
            &model3d_inputs(&model3d_request()),
            "test.fixture.model3d",
            None,
            &facts(),
        );
        assert!(
            jobs::resource_admission(&project, &second.job_id)
                .unwrap()
                .is_none()
        );
        attach_new(
            &project,
            &mut second,
            &processing_inputs("vehicle", "master"),
            "local.blender",
            None,
            &facts(),
        );
        let first_record = jobs::resource_admission(&project, &first.job_id)
            .unwrap()
            .unwrap();
        let second_record = jobs::resource_admission(&project, &second.job_id)
            .unwrap()
            .unwrap();
        assert_ne!(first_record.task, second_record.task);
        assert_eq!(
            second_record.task,
            resource_pressure::JobTask::MeshProcessing
        );
    }

    #[test]
    fn a_historical_job_without_evidence_is_still_described() {
        let (_dir, project) = project();
        let job = jobs::create_model3d_fixture_job(&project, model3d_request()).unwrap();
        let loaded = jobs::get(&project, &job.job_id).unwrap();
        assert!(loaded.resource_admission.is_none());
        assert!(
            jobs::resource_admission(&project, &job.job_id)
                .unwrap()
                .is_none()
        );
    }
    // --- Phase 2A.12.2: Hunyuan image-to-3D ------------------------------

    fn hunyuan_image_request() -> HunyuanGenerationRequest {
        HunyuanGenerationRequest {
            schema_version: 1,
            mode: HunyuanMode::ImageTo3d,
            prompt: "a lantern".into(),
            negative_prompt: None,
            source_asset_id: Some("0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f".into()),
            profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
            quality: "draft".into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: Some(true),
        }
    }

    /// A ready managed image master plus (optionally) its review record. The
    /// 3D gate reads both, so creation tests need a real on-disk fixture.
    fn seed_hunyuan_image(project: &ProjectState, id: &str, approval: Option<&str>) {
        use sha2::{Digest, Sha256};
        let masters = project.root.join("assets").join("masters");
        std::fs::create_dir_all(&masters).unwrap();
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let bytes = cursor.into_inner();
        let path = masters.join(format!("{id}.png"));
        std::fs::write(&path, &bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind,source_type) VALUES (?1,?2,'concept.png',?3,?4,?5,1,'ready','image','generated')",
                    rusqlite::params![id, project.manifest.project_id, path.to_string_lossy(), bytes.len(), checksum],
                )
                .map(|_| ())
            })
            .unwrap();
        match approval {
            Some("approved") => jobs::approve_image_asset(project, id, None).unwrap(),
            Some(status) => project
                .with_db(|db| {
                    db.execute(
                        "INSERT INTO asset_approvals (asset_id,status,created_at_ms,updated_at_ms,actor_type,decision_source) VALUES (?1,?2,1,1,'user','user')",
                        rusqlite::params![id, status],
                    )
                    .map(|_| ())
                })
                .unwrap(),
            None => {}
        }
    }

    fn seed_approved_hunyuan_source(project: &ProjectState) {
        seed_hunyuan_image(
            project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f",
            Some("approved"),
        );
    }

    fn hunyuan_image_request_for(id: &str) -> HunyuanGenerationRequest {
        let mut request = hunyuan_image_request();
        request.source_asset_id = Some(id.into());
        request
    }

    fn create_image_to_3d(
        project: &ProjectState,
        registry: &ProviderRegistry,
        id: &str,
    ) -> Result<jobs::CreateHunyuanGenerationJobResult, jobs::JobError> {
        jobs::create_hunyuan_generation(
            project,
            registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateHunyuanGenerationJobInput {
                request: hunyuan_image_request_for(id),
                provider_id: Some("local.hunyuan".into()),
            },
        )
    }

    #[test]
    fn image_to_3d_creation_blocks_unapproved_sources() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(false, true).unwrap();

        for (id, status, label) in [
            ("0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60", None, "pending"),
            (
                "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e61",
                Some("rejected"),
                "rejected",
            ),
        ] {
            seed_hunyuan_image(&project, id, status);
            let error = create_image_to_3d(&project, &registry, id)
                .expect_err("an unapproved image must not create a 3D job")
                .to_string();
            assert!(
                error.contains("sourceAssetId"),
                "{label} refusal should name the gate: {error}"
            );
        }

        let error = create_image_to_3d(&project, &registry, "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e62")
            .expect_err("a missing image must not create a 3D job")
            .to_string();
        assert!(error.contains("sourceAssetId"), "{error}");
    }

    #[test]
    fn approved_image_handoff_is_exact_and_duplicate_start_is_refused() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(false, true).unwrap();
        let id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e63";
        seed_hunyuan_image(&project, id, Some("approved"));
        // The approved image passes the source lockout, proving the duplicate
        // guard is evaluated before canonical Hunyuan refusal for this fixture.
        let request = hunyuan_image_request_for(id).normalize().unwrap();
        jobs::ensure_hunyuan_source_available(&project, &request).unwrap();
        let payload = crate::hunyuan_generation::HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: None,
            request,
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        assert_eq!(payload.request.source_asset_id.as_deref(), Some(id));
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES (?1, ?2, 'queued', ?3, 1, 1, 1, 1)",
                    rusqlite::params![
                        "active-hunyuan-seed",
                        crate::hunyuan_generation::HUNYUAN_JOB_TYPE,
                        payload_json,
                    ],
                )?;
                Ok(())
            })
            .unwrap();

        let error = create_image_to_3d(&project, &registry, id)
            .expect_err("a second active 3D job for one image must be refused")
            .to_string();
        assert!(error.contains("already queued or running"), "{error}");
    }

    fn job_admission_param(key: &str, value: &str) -> crate::job_admission::AdmissionParameter {
        crate::job_admission::AdmissionParameter {
            key: key.to_string(),
            value: value.to_string(),
        }
    }

    #[test]
    fn hunyuan_image_to_3d_creation_without_execution_evidence_is_refused() {
        // Deterministic refusal: the endpoint-parameterized path against a
        // closed loopback port, so the verdict never depends on ambient
        // port-8081 state. Same sealed admission, resource gate, registry
        // fit and insert path as production.
        let _guard = crate::provider_readiness::probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        seed_approved_hunyuan_source(&project);
        let registry = ProviderRegistry::phase8(false, true).unwrap();
        let result = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateHunyuanGenerationJobInput {
                request: hunyuan_image_request(),
                provider_id: Some("local.hunyuan".into()),
            },
            "local.hunyuan",
            Capability::HunyuanImageTo3d,
            "hunyuan.image_to_3d",
            "http://127.0.0.1:9",
            crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
            crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
        );
        assert_canonical_refusal_creates_no_jobs(
            &project,
            result,
            "local.hunyuan",
            "hunyuan.image_to_3d",
        );
    }

    #[test]
    fn hunyuan_image_to_3d_resource_blocking_is_not_reached_without_evidence() {
        let _guard = crate::provider_readiness::probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        seed_approved_hunyuan_source(&project);
        let registry = ProviderRegistry::phase8(false, true).unwrap();
        let result = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateHunyuanGenerationJobInput {
                request: hunyuan_image_request(),
                provider_id: Some("local.hunyuan".into()),
            },
            "local.hunyuan",
            Capability::HunyuanImageTo3d,
            "hunyuan.image_to_3d",
            "http://127.0.0.1:9",
            crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
            crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
        );
        assert_canonical_refusal_creates_no_jobs(
            &project,
            result,
            "local.hunyuan",
            "hunyuan.image_to_3d",
        );
    }

    #[test]
    fn hunyuan_image_to_3d_without_provider_facts_is_refused() {
        let _guard = crate::provider_readiness::probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        seed_approved_hunyuan_source(&project);
        let registry = ProviderRegistry::phase8(false, true).unwrap();
        let result = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            jobs::CreateHunyuanGenerationJobInput {
                request: hunyuan_image_request(),
                provider_id: Some("local.hunyuan".into()),
            },
            "local.hunyuan",
            Capability::HunyuanImageTo3d,
            "hunyuan.image_to_3d",
            "http://127.0.0.1:9",
            crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
            crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
        );
        assert_canonical_refusal_creates_no_jobs(
            &project,
            result,
            "local.hunyuan",
            "hunyuan.image_to_3d",
        );
    }

    // --- Phase 2A.12.2: Blender processing and reprocessing ---------------

    /// One READY model3d asset on disk, the shape the processing command and
    /// the reprocess lookup both expect.
    fn model3d_asset(project: &ProjectState, asset_id: &str) {
        let masters = project.root.join("assets").join("masters");
        std::fs::create_dir_all(&masters).unwrap();
        let master = masters.join(format!("{asset_id}.glb"));
        std::fs::write(&master, b"glb-source-bytes").unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, ?2, 'raw.glb', ?3, 15, 'abc', 1, 'ready', 'imported', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'raw')",
                    rusqlite::params![asset_id, project.manifest.project_id, master.to_string_lossy()],
                )
            })
            .unwrap();
    }

    fn processing_registry() -> ProviderRegistry {
        ProviderRegistry::phase8(false, false).unwrap()
    }

    fn processing_hardware() -> HardwareSnapshot {
        crate::providers::tests::snapshot(Some(16_000), Some(50_000), None)
    }

    fn create_processing(
        project: &ProjectState,
        asset_id: &str,
        profile: &str,
        quality: &str,
    ) -> JobInfo {
        // The fixture exercises real executable discovery and version parsing
        // for the test machine without depending on its Blender installation.
        let blender = crate::blender::version_fixture_for_tests(&project.root);
        jobs::create_model3d_processing(
            project,
            &processing_registry(),
            &processing_hardware(),
            jobs::CreateModel3dProcessingJobInput {
                schema_version: 1,
                source_asset_id: asset_id.into(),
                profile: profile.into(),
                quality: quality.into(),
                provider_id: None,
            },
            Some(blender.as_path()),
        )
        .unwrap()
        .job
    }

    #[test]
    fn blender_processing_creation_records_processing_evidence() {
        let (_dir, project) = project();
        let asset_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e70";
        model3d_asset(&project, asset_id);
        let mut job = create_processing(&project, asset_id, "vehicle", "master");
        let inputs = processing_inputs("vehicle", "master");
        assert_eq!(inputs.task, resource_pressure::JobTask::MeshProcessing);
        let outcome = attach_new(
            &project,
            &mut job,
            &inputs,
            "local.blender",
            model_identity("local.blender", None, None).as_deref(),
            &facts(),
        );
        assert_eq!(outcome, AttachOutcome::Attached);
        let stored = jobs::resource_admission(&project, &job.job_id)
            .unwrap()
            .expect("processing evidence recorded");
        assert_eq!(stored.job_type, "model3d.processing");
        assert_eq!(stored.task, resource_pressure::JobTask::MeshProcessing);
        assert_eq!(stored.provider_id.as_deref(), Some("local.blender"));
        assert_eq!(stored.model_id, None, "Blender is an engine, not a model");
        assert_eq!(
            stored.parameters,
            vec![
                job_admission_param("profile", "vehicle"),
                job_admission_param("quality", "master"),
            ]
        );
        assert_eq!(stored.availability.physical_free_mib, Some(8192));
        assert_eq!(stored.availability.vram_free_mib, Some(7900));
        assert_eq!(
            jobs::get(&project, &job.job_id).unwrap().resource_admission,
            Some(stored)
        );
    }

    #[test]
    fn blender_processing_keeps_unknown_measurements_unknown() {
        let (_dir, project) = project();
        let asset_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e71";
        model3d_asset(&project, asset_id);
        let mut job = create_processing(&project, asset_id, "generic", "master");
        let blind = facts_with(blind_snapshot(), None);
        attach_new(
            &project,
            &mut job,
            &processing_inputs("generic", "master"),
            "local.blender",
            None,
            &blind,
        );
        let stored = jobs::resource_admission(&project, &job.job_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored.availability.physical_free_mib, None);
        assert_eq!(stored.availability.vram_free_mib, None);
        assert_ne!(
            stored.admission.state,
            resource_pressure::AdmissionState::Safe,
            "unmeasured is never safe"
        );
        // The job itself was created regardless: admission stays advisory.
        assert_eq!(
            jobs::get(&project, &job.job_id).unwrap().status.as_str(),
            "queued"
        );
    }

    #[test]
    fn blender_processing_attachment_failure_keeps_the_created_job() {
        let (_dir, project) = project();
        let asset_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e72";
        model3d_asset(&project, asset_id);
        let mut job = create_processing(&project, asset_id, "vehicle", "master");
        project
            .with_db(|db| db.execute_batch("PRAGMA query_only=ON"))
            .unwrap();
        let outcome = attach_new(
            &project,
            &mut job,
            &processing_inputs("vehicle", "master"),
            "local.blender",
            None,
            &facts(),
        );
        assert!(matches!(outcome, AttachOutcome::Failed(_)));
        assert!(job.resource_admission.is_none());
    }

    #[test]
    fn cancelling_a_processing_job_keeps_its_evidence_intact() {
        let (_dir, project) = project();
        let asset_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e73";
        model3d_asset(&project, asset_id);
        let mut job = create_processing(&project, asset_id, "vehicle", "master");
        attach_new(
            &project,
            &mut job,
            &processing_inputs("vehicle", "master"),
            "local.blender",
            None,
            &facts(),
        );
        let recorded = jobs::resource_admission(&project, &job.job_id)
            .unwrap()
            .unwrap();
        let cancelled = jobs::request_cancellation(&project, &job.job_id).unwrap();
        assert!(cancelled.cancellation_requested);
        assert_eq!(
            jobs::resource_admission(&project, &job.job_id).unwrap(),
            Some(recorded),
            "cancellation must not rewrite the recorded decision"
        );
    }

    #[test]
    fn reprocessing_attaches_to_the_new_job_and_preserves_history() {
        let (_dir, project) = project();
        let asset_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e74";
        model3d_asset(&project, asset_id);
        let mut original = create_processing(&project, asset_id, "vehicle", "master");
        attach_new(
            &project,
            &mut original,
            &processing_inputs("vehicle", "master"),
            "local.blender",
            None,
            &facts(),
        );
        let original_record = jobs::resource_admission(&project, &original.job_id)
            .unwrap()
            .unwrap();

        // What the reprocess command does: reuse the original's quality, take
        // the new profile, then attach to the newly created job only.
        let blender = crate::blender::version_fixture_for_tests(&project.root);
        let mut reprocessed = jobs::reprocess_model3d_asset(
            &project,
            &processing_registry(),
            &processing_hardware(),
            asset_id,
            &original.job_id,
            Some("generic".into()),
            None,
            Some(blender.as_path()),
        )
        .unwrap()
        .job;
        assert_ne!(reprocessed.job_id, original.job_id);
        attach_new(
            &project,
            &mut reprocessed,
            &processing_inputs("generic", "unchanged"),
            "local.blender",
            None,
            &facts(),
        );

        let new_record = jobs::resource_admission(&project, &reprocessed.job_id)
            .unwrap()
            .expect("reprocessed job has its own evidence");
        assert_eq!(
            new_record.parameters,
            vec![
                job_admission_param("profile", "generic"),
                job_admission_param("quality", "unchanged"),
            ]
        );
        assert_eq!(
            jobs::resource_admission(&project, &original.job_id).unwrap(),
            Some(original_record),
            "the original job's record is history and must not move"
        );
        assert_eq!(
            jobs::get(&project, &original.job_id).unwrap().job_type,
            "model3d.processing"
        );
        assert_eq!(
            jobs::get(&project, &reprocessed.job_id).unwrap().job_type,
            "model3d.processing"
        );
    }

    #[test]
    fn a_failed_reprocess_creates_no_evidence_or_cross_link() {
        let (_dir, project) = project();
        let asset_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e75";
        model3d_asset(&project, asset_id);
        let original = create_processing(&project, asset_id, "vehicle", "master");
        let blender = crate::blender::version_fixture_for_tests(&project.root);
        let jobs_before = jobs::list(&project).unwrap().len();
        let error = jobs::reprocess_model3d_asset(
            &project,
            &processing_registry(),
            &processing_hardware(),
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e99",
            &original.job_id,
            None,
            None,
            Some(blender.as_path()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("asset not found"));
        assert_eq!(jobs::list(&project).unwrap().len(), jobs_before);

        let error = jobs::reprocess_model3d_asset(
            &project,
            &processing_registry(),
            &processing_hardware(),
            asset_id,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e98",
            None,
            None,
            Some(blender.as_path()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("processing job not found"));
        assert_eq!(jobs::list(&project).unwrap().len(), jobs_before);
        assert!(
            jobs::resource_admission(&project, &original.job_id)
                .unwrap()
                .is_none()
        );
    }
}
