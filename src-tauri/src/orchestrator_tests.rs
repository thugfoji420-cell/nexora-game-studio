//! Phase 2 — durable orchestration record tests.
//!
//! These exercise the real SQLite path, not the in-memory types: a plan and its
//! task graph must survive a save/load round trip, a failure must persist with
//! its classified cause, and an existing v33 project must upgrade additively
//! without losing its assets or approvals.

use crate::orchestrator::{
    self, AgentRole, BindingBasis, ExecutionPlan, FailureKind, PlanTask, RouteBinding, TaskCapability,
    TaskState,
};
use crate::project::ProjectState;

fn binding(capability: TaskCapability) -> RouteBinding {
    RouteBinding {
        capability,
        provider_id: Some("local.a1111".into()),
        model: None,
        basis: BindingBasis::FactoryMethod,
        reason: "Automatic1111 image generator: local AI".into(),
        alternatives: vec!["cloud.gemini".into()],
        decision_authority: orchestrator::DECISION_AUTHORITY.into(),
        readiness: None,
    }
}

fn sample_plan(project: &ProjectState, goal: &str, capability: TaskCapability) -> ExecutionPlan {
    orchestrator::build_plan(
        &project.manifest.project_id,
        goal,
        &binding(capability),
        orchestrator::now_ms(),
    )
}

#[test]
fn a_plan_and_its_task_graph_survive_a_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Orchestration"), "Orchestration").unwrap();
    let plan = sample_plan(
        &project,
        "create a 3d model from this concept image",
        TaskCapability::Model3d,
    );
    orchestrator::save_plan(&project, &plan).unwrap();

    let loaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .expect("the plan must be persisted");
    assert_eq!(loaded.plan_id, plan.plan_id);
    assert_eq!(loaded.goal, plan.goal);
    assert_eq!(loaded.task_kind, TaskCapability::Model3d);
    assert_eq!(loaded.tasks.len(), plan.tasks.len());
    assert_eq!(loaded.tasks[1].depends_on, plan.tasks[1].depends_on);
    assert_eq!(loaded.tasks[0].agent, AgentRole::Image);
    assert_eq!(
        loaded.tasks[1].agent,
        AgentRole::Model3d,
        "agent ownership must survive persistence"
    );
    assert_eq!(loaded.tasks[3].state, TaskState::WaitingForApproval);
    assert_eq!(
        loaded.route.decision_authority,
        orchestrator::DECISION_AUTHORITY
    );
    assert_eq!(loaded.route.basis, BindingBasis::FactoryMethod);
}

#[test]
fn readiness_denies_binding_for_every_non_selectable_state() {
    use crate::provider_readiness::{capability_readiness, ReadinessState};
    use crate::providers::HealthState;

    for (state, provider_id, capability, health, blocked, expected) in [
        (
            "offline",
            "local.a1111",
            "text_to_image",
            HealthState::Unavailable,
            false,
            ReadinessState::Unavailable,
        ),
        (
            "misconfigured",
            "local.a1111",
            "text_to_image",
            HealthState::Misconfigured,
            false,
            ReadinessState::Misconfigured,
        ),
        (
            "blocked",
            "local.a1111",
            "text_to_image",
            HealthState::Healthy,
            true,
            ReadinessState::ResourceBlocked,
        ),
        (
            "unknown",
            "cloud.meshy",
            "texture_generation",
            HealthState::Healthy,
            false,
            ReadinessState::Unknown,
        ),
        (
            "unsupported",
            "local.a1111",
            "image_to_image",
            HealthState::Healthy,
            false,
            ReadinessState::Unknown,
        ),
    ] {
        let readiness = capability_readiness(
            provider_id,
            capability,
            health,
            blocked,
            None,
            "probe detail",
        );
        assert_eq!(readiness.state, expected, "{state}");
        let binding = orchestrator::bind(TaskCapability::Image, None, None, Some(readiness));
        assert_eq!(
            binding.provider_id, None,
            "{state} must not bind a provider"
        );
        assert!(
            binding.reason.contains("cannot execute image"),
            "{state} refusal must explain itself: {}",
            binding.reason
        );
    }
}

#[test]
fn an_unprobed_canonical_record_cannot_bind_a_provider() {
    use crate::provider_readiness::{admit_execution, capability_readiness};
    use crate::providers::{AvailabilityStage, HealthState};

    let provider_id = crate::texture_providers::MESHY_PROVIDER_ID;
    let readiness = capability_readiness(
        provider_id,
        "texture_generation",
        HealthState::Healthy,
        false,
        Some(AvailabilityStage::Tested),
        "MESHY_API_KEY is configured",
    );
    assert_eq!(
        readiness.state,
        crate::provider_readiness::ReadinessState::Unknown
    );
    let refusal = admit_execution(&readiness).expect_err("unknown must not admit execution");
    assert_eq!(refusal.code, "provider_readiness_unknown");

    let binding = orchestrator::bind(
        TaskCapability::Material,
        None,
        None,
        Some(readiness.clone()),
    );
    assert_eq!(binding.provider_id, None);
    assert_eq!(binding.basis, BindingBasis::None);
    assert!(
        binding.reason.contains("provider_readiness_unknown"),
        "selection must keep the canonical refusal code: {}",
        binding.reason
    );
    assert!(binding.reason.contains(provider_id));
    let bound = binding
        .readiness
        .expect("binding must retain the Unknown record");
    assert_eq!(bound.provider_id, provider_id);
    assert_eq!(bound.capability, "texture_generation");
    assert!(bound
        .detail
        .contains("availability stage tested is diagnostic"));
}

#[test]
fn readiness_never_turns_degrades_into_an_implicit_ready() {
    use crate::provider_readiness::capability_readiness;
    use crate::providers::HealthState;

    let degraded = capability_readiness(
        "local.a1111",
        "text_to_image",
        HealthState::Degraded,
        false,
        None,
        "slow but answering",
    );
    // Degraded keeps its own state and detail: it is selectable by explicit
    // policy, never silently promoted to Ready.
    assert_eq!(degraded.state, crate::provider_readiness::ReadinessState::Degraded);
    assert!(degraded.is_selectable());
    let binding = orchestrator::bind(TaskCapability::Image, None, None, Some(degraded));
    assert!(binding.provider_id.is_none(), "no offer was made, so none is bound");
    assert!(binding.readiness.is_some());
}

#[test]
fn a_repeated_request_reuses_its_live_plan_but_never_a_terminal_one() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Reuse"), "Reuse").unwrap();
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();

    let reused = orchestrator::reusable_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    )
    .unwrap()
    .expect("an identical live request must reuse its plan");
    assert_eq!(reused.plan_id, plan.plan_id);

    // A different goal is not the same request.
    assert!(
        orchestrator::reusable_plan(&project, "generate an image of a barrel", TaskCapability::Image)
            .unwrap()
            .is_none()
    );

    // A finished plan must never be reused: a new request is new work.
    let mut finished = plan.clone();
    finished.tasks[0].state = TaskState::Completed;
    orchestrator::save_plan(&project, &finished).unwrap();
    assert!(
        orchestrator::reusable_plan(&project, "generate an image of a crate", TaskCapability::Image)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_submitted_job_and_its_state_persist_without_claiming_completion() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Jobs"), "Jobs").unwrap();
    let mut plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();

    let mut task = plan.tasks[0].clone();
    task.state = TaskState::Queued;
    task.job_id = Some("job-123".into());
    task.started_at_ms = Some(orchestrator::now_ms());
    orchestrator::save_task(&project, &task).unwrap();

    let loaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.tasks[0].state, TaskState::Queued);
    assert_eq!(loaded.tasks[0].job_id.as_deref(), Some("job-123"));
    assert!(
        !loaded.tasks[0].state.is_terminal(),
        "a submitted job is never recorded as completed"
    );

    // A classified failure is persisted with its kind, not just a string.
    plan.tasks[0].state = TaskState::Failed;
    plan.tasks[0].error_kind = Some(FailureKind::ProviderUnavailable);
    plan.tasks[0].error_detail = Some("Automatic1111 is not listening".into());
    orchestrator::save_plan(&project, &plan).unwrap();
    let loaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.tasks[0].error_kind, Some(FailureKind::ProviderUnavailable));
    assert_eq!(loaded.state, TaskState::Failed);
}

#[test]
fn plans_are_listed_newest_first_and_are_project_scoped() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Order"), "Order").unwrap();
    let first = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &first).unwrap();
    let mut second = sample_plan(&project, "generate an image of a barrel", TaskCapability::Image);
    second.created_at_ms = first.created_at_ms + 10;
    orchestrator::save_plan(&project, &second).unwrap();

    let plans = orchestrator::list_plans(&project, 10).unwrap();
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].plan_id, second.plan_id);
    assert_eq!(plans[1].plan_id, first.plan_id);
    assert_eq!(plans[0].basis, "factory_method");
}

#[test]
fn an_existing_v33_project_upgrades_additively_and_keeps_its_records() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Upgrade");
    {
        let project = ProjectState::create(&root, "Upgrade").unwrap();
        // Simulate a project written before Phase 2: no orchestration tables and
        // no v34 row, but real data elsewhere.
        let project_id = project.manifest.project_id.clone();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status)
                     VALUES ('legacy-asset', ?1, 'kept.png', 'assets/masters/kept.png', 4, 'abcd', 1, 'ready')",
                    rusqlite::params![project_id],
                )?;
                db.execute("DROP TABLE orchestration_tasks", [])?;
                db.execute("DROP TABLE orchestration_plans", [])?;
                // Return the consent table to its pre-035 shape as well.
                db.execute("DROP INDEX IF EXISTS idx_autonomy_consents_project", [])?;
                db.execute("ALTER TABLE autonomy_consents DROP COLUMN project_id", [])?;
                db.execute("ALTER TABLE autonomy_consents DROP COLUMN actor", [])?;
                db.execute("DELETE FROM schema_version WHERE version >= 34", [])?;
                Ok(())
            })
            .unwrap();
    }

    let project = ProjectState::open(&root).unwrap();
    let (assets, version, tables): (i64, i64, i64) = project
        .with_db(|db| {
            Ok((
                db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE asset_id='legacy-asset'",
                    [],
                    |row| row.get(0),
                )?,
                db.query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))?,
                db.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('orchestration_plans','orchestration_tasks')",
                    [],
                    |row| row.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!(assets, 1, "the upgrade must not touch existing assets");
    assert_eq!(version, 35);
    assert_eq!(tables, 2);

    // And the upgraded project can persist a plan immediately.
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();
    assert!(orchestrator::load_plan(&project, &plan.plan_id).unwrap().is_some());
}

#[test]
fn an_unknown_task_in_a_stored_plan_is_read_as_planned_not_invented() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Unknown"), "Unknown").unwrap();
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();
    project
        .with_db(|db| {
            db.execute(
                "UPDATE orchestration_tasks SET state='not_a_state', agent='not_an_agent' WHERE plan_id=?1",
                rusqlite::params![plan.plan_id],
            )?;
            Ok(())
        })
        .unwrap();
    let loaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.tasks[0].state, TaskState::Planned);
    assert_eq!(loaded.tasks[0].agent, AgentRole::Planning);
}

#[test]
fn plan_tasks_carry_the_job_type_they_can_actually_run() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Jobs2"), "Jobs2").unwrap();
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();
    let loaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.tasks[0].job_type.as_deref(),
        Some(crate::image_generation::IMAGE_JOB_TYPE)
    );
    assert!(loaded.tasks.iter().all(|task: &PlanTask| {
        task.has_job_path() == (task.capability == TaskCapability::Image)
    }));
}
