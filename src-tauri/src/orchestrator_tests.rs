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
fn selection_refuses_every_unproven_provider_capability_pair() {
    use crate::provider_readiness::SelectionGate;

    for (state, provider_id, capability) in [
        ("offline-local-image", "local.a1111", "text_to_image"),
        ("misconfigured-local-image", "local.a1111", "text_to_image"),
        ("blocked-local-image", "local.a1111", "text_to_image"),
        ("unknown-cloud-texture", "cloud.meshy", "texture_generation"),
        ("unsupported-local-image", "local.a1111", "image_to_image"),
    ] {
        let binding = orchestrator::bind(
            TaskCapability::Image,
            None,
            None,
            SelectionGate::unproven_provider(provider_id, capability),
        );
        assert_eq!(
            binding.provider_id, None,
            "{state} must not bind a provider"
        );
        assert_eq!(binding.basis, BindingBasis::None);
        assert!(
            binding.reason.contains("provider_readiness_unknown"),
            "{state} refusal must keep the canonical code: {}",
            binding.reason
        );
        let bound = binding
            .readiness
            .expect("selection must retain the Unknown record");
        assert_eq!(bound.provider_id, provider_id);
        assert_eq!(bound.capability, capability);
    }
}

#[test]
fn an_unprobed_canonical_record_cannot_bind_a_provider() {
    use crate::provider_readiness::{SelectionGate, admit_execution, capability_readiness};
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
        SelectionGate::unproven_provider(provider_id, "texture_generation"),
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
}

#[test]
fn an_unproven_image_route_cannot_be_selected_without_probe_evidence() {
    use crate::provider_readiness::SelectionGate;

    // A refined A1111 refusal carries the generic Unknown refusal code even
    // when the candidate has configuration context but no sealed evidence.
    let binding = orchestrator::bind(
        TaskCapability::Image,
        None,
        None,
        SelectionGate::unproven_none("text_to_image"),
    );
    assert!(
        binding.provider_id.is_none(),
        "no offer was made, so none is bound"
    );
    let bound = binding
        .readiness
        .expect("selection must retain the Unknown record");
    assert_eq!(bound.capability, "text_to_image");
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
    // Runtime state is owned by its row; the plan save only summarizes it.
    orchestrator::save_task(&project, &finished.tasks[0]).unwrap();
    finished.recompute_state();
    finished.updated_at_ms = orchestrator::now_ms();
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
    orchestrator::save_task(&project, &plan.tasks[0]).unwrap();
    plan.recompute_state();
    plan.updated_at_ms = orchestrator::now_ms();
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
    let (assets, version, tables, packs): (i64, i64, i64, i64) = project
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
                db.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('pack_plans','pack_members')",
                    [],
                    |row| row.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!(assets, 1, "the upgrade must not touch existing assets");
    assert_eq!(version, 44);
    assert_eq!(tables, 2);
    assert_eq!(packs, 2, "the upgrade adds the pack tables additively");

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

// ── R-4am: cancellation versus dispatch ────────────────────────────────────
//
// The race is a stale window, not a timing accident: `cancel_plan` retires the
// tasks that link a live job, so a claim whose row has not been inserted yet is
// invisible to it. These tests drive that exact sequence through the real
// claim, cancellation, insert and reconciliation code — no sleeps, no
// production test seams — and assert the resulting row state.

fn job_state(project: &ProjectState, job_id: &str) -> Option<(String, i64)> {
    use rusqlite::OptionalExtension;
    project
        .with_db(|db| {
            db.query_row(
                "SELECT status, cancellation_requested FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })
        .unwrap()
}

/// The worker's own claim predicate (`jobs.rs`): a row is runnable only while
/// it is queued, unflagged for cancellation and free of a reservation.
fn runnable_jobs(project: &ProjectState, job_id: &str) -> i64 {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM jobs WHERE job_id=?1 AND status='queued'
                 AND cancellation_requested=0 AND reserved_at_ms IS NULL",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
        })
        .unwrap()
}

/// Claim the plan's only task exactly as the driver does, returning the
/// deterministic job id the claim minted.
fn claim_only_task(project: &ProjectState, plan: &ExecutionPlan) -> String {
    let task_id = plan.tasks[0].task_id.clone();
    match orchestrator::claim_task_for_dispatch(project, &task_id, &plan.plan_id, None).unwrap() {
        orchestrator::TaskClaim::Won { job_id, .. } => job_id,
        other => panic!("expected a won claim, got {other:?}"),
    }
}

/// The insert the canonical creation path performs, under the claimed id.
fn insert_claimed_job(project: &ProjectState, job_id: &str) {
    crate::jobs::insert_job_with_id(
        project,
        &uuid::Uuid::parse_str(job_id).unwrap(),
        crate::jobs::IMAGE_GENERATION_JOB_TYPE,
        "{}".to_string(),
        1,
    )
    .unwrap();
}

/// Ordering A — the cancellation commits between the claim and the insert.
/// The snapshot cannot see the claim, so the re-check after creation is the
/// only thing that can stop the row from running under a cancelled plan.
#[test]
fn a_cancellation_before_the_insert_still_reaps_the_created_job() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("CancelA"), "CancelA").unwrap();
    let plan = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();

    // Dispatch claims the task and is descheduled before it creates the row.
    let job_id = claim_only_task(&project, &plan);
    assert!(job_state(&project, &job_id).is_none());

    // Cancellation arrives inside that window: the claim has no row, so the
    // snapshot returns nothing to cancel.
    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert!(
        live.is_empty(),
        "a claim without a job row is invisible to the cancellation snapshot"
    );

    // Creation resumes and inserts the row the claim authorized: runnable,
    // and owned by a plan that has already been cancelled.
    insert_claimed_job(&project, &job_id);
    assert_eq!(runnable_jobs(&project, &job_id), 1);

    // Dispatch re-reads ownership and reaps it.
    let released =
        orchestrator::release_cancelled_dispatch(&project, &plan.plan_id, &task_id, &job_id)
            .unwrap();
    assert!(
        released.is_some(),
        "dispatch must notice that the plan released the task"
    );
    let (status, cancellation_requested) = job_state(&project, &job_id).unwrap();
    assert_eq!(status, "cancelled");
    assert_eq!(cancellation_requested, 1);
    assert_eq!(
        runnable_jobs(&project, &job_id),
        0,
        "no runnable job may survive cancellation"
    );

    // The task stays cancelled: sync and retry authorization never revive it.
    let synced = orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(synced.task(&task_id).unwrap().state, TaskState::Cancelled);
    assert!(
        orchestrator::authorize_retries(&project, &plan.plan_id)
            .unwrap()
            .is_empty()
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Cancelled);
}

/// Ordering B — the insert commits before the cancellation. The cancellation
/// snapshot sees the linked row and reaps it through the normal live-job path;
/// the re-check must then be a harmless no-op and repeated cancellation must
/// stay idempotent.
#[test]
fn a_cancellation_after_the_insert_reaps_it_through_the_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("CancelB"), "CancelB").unwrap();
    let plan = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();

    let job_id = claim_only_task(&project, &plan);
    insert_claimed_job(&project, &job_id);
    assert_eq!(runnable_jobs(&project, &job_id), 1);

    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert_eq!(
        live,
        vec![job_id.clone()],
        "the snapshot sees a linked live job"
    );
    for live_job in &live {
        crate::jobs::request_cancellation(&project, live_job).unwrap();
    }
    assert_eq!(job_state(&project, &job_id).unwrap().0, "cancelled");
    assert_eq!(runnable_jobs(&project, &job_id), 0);

    // The post-creation re-check runs here too: already terminal, no error,
    // still cancelled, and no second state change.
    let released =
        orchestrator::release_cancelled_dispatch(&project, &plan.plan_id, &task_id, &job_id)
            .unwrap();
    assert!(released.is_some());
    assert_eq!(job_state(&project, &job_id), Some(("cancelled".into(), 1)));

    // Repeated cancellation is idempotent and reaps nothing twice.
    let (again, live_again) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(again.state, TaskState::Cancelled);
    assert!(live_again.is_empty());
    assert_eq!(job_state(&project, &job_id), Some(("cancelled".into(), 1)));
}

/// Control — a dispatch nobody cancelled keeps its job runnable, so the re-check
/// cannot become an accidental cancellation path for healthy plans.
#[test]
fn an_uncancelled_dispatch_keeps_its_job_runnable() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("CancelC"), "CancelC").unwrap();
    let plan = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();

    let job_id = claim_only_task(&project, &plan);
    insert_claimed_job(&project, &job_id);

    let released =
        orchestrator::release_cancelled_dispatch(&project, &plan.plan_id, &task_id, &job_id)
            .unwrap();
    assert!(released.is_none(), "a live plan owns its dispatch");
    assert_eq!(job_state(&project, &job_id), Some(("queued".into(), 0)));
    assert_eq!(runnable_jobs(&project, &job_id), 1);

    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Queued);
}

// ── R-4ao: recovering jobs orphaned by plan cancellation ───────────────────
//
// The dispatch re-check is one in-process moment. These tests reproduce the
// state a crash (or a refused cancellation) leaves behind — a cancelled task
// whose job row exists and can still run — using only persisted rows, then
// assert that the recovery paths stop it.

fn cancellation_events(project: &ProjectState, job_id: &str) -> i64 {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='cancelled'",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
        })
        .unwrap()
}

/// The crash window, exactly as the driver leaves it if the process dies
/// between the canonical insert and the post-insert cancellation re-check:
/// the task is cancelled before its row exists, the row is then inserted, and
/// nothing reaps it.
fn crash_window_orphan(project: &ProjectState) -> (ExecutionPlan, String, String) {
    let plan = sample_plan(
        project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();

    let job_id = claim_only_task(project, &plan);
    let (cancelled, live) = orchestrator::cancel_plan(project, &plan.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert!(
        live.is_empty(),
        "the cancellation snapshot cannot see a claim without a row"
    );

    insert_claimed_job(project, &job_id);
    assert_eq!(
        runnable_jobs(project, &job_id),
        1,
        "the crash window leaves a runnable job linked to a cancelled task"
    );
    (plan, task_id, job_id)
}

#[test]
fn plan_sync_reaps_a_job_orphaned_by_a_crash_in_the_dispatch_window() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("ReapSync"), "ReapSync").unwrap();
    let (plan, task_id, job_id) = crash_window_orphan(&project);

    let synced = orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();

    assert_eq!(job_state(&project, &job_id), Some(("cancelled".into(), 1)));
    assert_eq!(
        runnable_jobs(&project, &job_id),
        0,
        "no runnable job may survive the recovery pass"
    );
    assert_eq!(synced.task(&task_id).unwrap().state, TaskState::Cancelled);
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Cancelled);
}

#[test]
fn a_refused_recovery_is_visible_and_retried_by_the_next_pass() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("ReapRetry"), "ReapRetry").unwrap();
    let (plan, _task_id, job_id) = crash_window_orphan(&project);

    orchestrator::inject_reap_failure(&job_id);
    let error = orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap_err();
    assert!(
        error.to_string().contains(&job_id),
        "the refusal must name the job it could not stop: {error}"
    );
    assert_eq!(
        runnable_jobs(&project, &job_id),
        1,
        "a refused cancellation leaves the row live, not silently stopped"
    );

    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(job_state(&project, &job_id), Some(("cancelled".into(), 1)));
    assert_eq!(runnable_jobs(&project, &job_id), 0);
}

#[test]
fn repeated_recovery_and_repeated_cancellation_are_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("ReapIdem"), "ReapIdem").unwrap();
    let (plan, _task_id, job_id) = crash_window_orphan(&project);

    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(cancellation_events(&project, &job_id), 1);

    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let (again, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();

    assert_eq!(again.state, TaskState::Cancelled);
    assert!(live.is_empty());
    assert_eq!(
        cancellation_events(&project, &job_id),
        1,
        "recovery must not emit a second cancellation"
    );
    assert_eq!(job_state(&project, &job_id), Some(("cancelled".into(), 1)));
    assert_eq!(runnable_jobs(&project, &job_id), 0);
    assert_eq!(stored.state, TaskState::Cancelled);
}

#[test]
fn recovery_leaves_terminal_jobs_and_other_plans_alone() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("ReapScope"), "ReapScope").unwrap();

    // A job that really finished under a task cancelled later: terminal work is
    // preserved, not rewritten.
    let finished = sample_plan(
        &project,
        "generate an image of a barrel",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &finished).unwrap();
    let finished_job = claim_only_task(&project, &finished);
    insert_claimed_job(&project, &finished_job);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='completed' WHERE job_id=?1",
                rusqlite::params![finished_job],
            )
        })
        .unwrap();
    let (cancelled, live) = orchestrator::cancel_plan(&project, &finished.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert!(live.is_empty(), "a completed row is not live work");

    // A healthy plan's queued job in the same project.
    let healthy = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &healthy).unwrap();
    let healthy_job = claim_only_task(&project, &healthy);
    insert_claimed_job(&project, &healthy_job);

    let stopped = orchestrator::reap_cancelled_plan_jobs(&project, &finished.plan_id).unwrap();

    assert!(stopped.is_empty());
    assert_eq!(
        job_state(&project, &finished_job),
        Some(("completed".into(), 0)),
        "terminal jobs keep their state and are never flagged"
    );
    assert_eq!(
        job_state(&project, &healthy_job),
        Some(("queued".into(), 0))
    );
    assert_eq!(runnable_jobs(&project, &healthy_job), 1);
    assert_eq!(
        orchestrator::recover_cancelled_plan_jobs(&project).unwrap(),
        0,
        "nothing in this project is orphaned"
    );
}

#[test]
fn recovery_is_scoped_to_the_open_project() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ReapProject"), "ReapProject").unwrap();

    // A plan row that names another project, with a cancelled task and a live
    // linked job, must never be swept from this project's recovery pass.
    let foreign = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &foreign).unwrap();
    reassign_plan_owner(&project, &foreign.plan_id, "another-project");
    let task_id = foreign.tasks[0].task_id.clone();
    let job_id = claim_only_task(&project, &foreign);
    insert_claimed_job(&project, &job_id);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE orchestration_tasks SET state='cancelled' WHERE task_id=?1",
                rusqlite::params![task_id],
            )
        })
        .unwrap();
    assert_eq!(runnable_jobs(&project, &job_id), 1);

    assert_eq!(
        orchestrator::recover_cancelled_plan_jobs(&project).unwrap(),
        0,
        "a row naming another project is out of scope"
    );
    assert_eq!(
        job_state(&project, &job_id),
        Some(("queued".into(), 0)),
        "the foreign job stays untouched"
    );
}

// ── R-4ap: the production dispatch composition ──────────────────────────────
//
// The tests above call the pieces directly. These drive `advance_plan` into
// `dispatch_task` itself, so removing the post-insert ownership re-check from
// the production path cannot leave the suite green. A one-shot test hook stands
// exactly where a cancellation can land (row inserted, plan not yet re-read);
// nothing else about the dispatch is stubbed.

struct ImageParts {
    _server: test_support::MockHttpServer,
    config: crate::image_generation::ImageProviderConfig,
    registry: crate::providers::ProviderRegistry,
    snapshot: crate::hardware::HardwareSnapshot,
}

/// A real image dispatch with no network: the mock probe server, a healthy
/// local registry and an unknown hardware snapshot (image creation gates on
/// evidence and registry fit, not on VRAM).
fn image_parts() -> ImageParts {
    let (server, config, _evidence) = crate::image_generation::verified_local_probe_for_tests(None);
    let mut registry = crate::providers::ProviderRegistry::phase6(true).unwrap();
    registry
        .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
        .unwrap();
    ImageParts {
        _server: server,
        config,
        registry,
        snapshot: crate::hardware::HardwareSnapshot::unknown(),
    }
}

fn dispatch_ctx(parts: &ImageParts) -> orchestrator::DispatchContext<'_> {
    orchestrator::DispatchContext {
        registry: &parts.registry,
        snapshot: &parts.snapshot,
        image_config: &parts.config,
        blender_manual_executable: None,
    }
}

fn saved_image_plan(project: &ProjectState) -> ExecutionPlan {
    let plan = sample_plan(
        project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(project, &plan).unwrap();
    plan
}

/// The single job row a dispatch created, with its persisted status.
fn only_job(project: &ProjectState) -> (String, String) {
    project
        .with_db(|db| {
            db.query_row("SELECT job_id, status FROM jobs", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
        })
        .unwrap()
}

/// Cancels the plan from inside the dispatch window, where the claim has no
/// job row yet, so the cancellation snapshot cannot see it.
fn cancel_mid_dispatch(project: &ProjectState, plan_id: &str) {
    let (plan, live) = orchestrator::cancel_plan(project, plan_id).unwrap();
    assert_eq!(plan.state, TaskState::Cancelled);
    assert!(
        live.is_empty(),
        "the claim has no row in the cancellation snapshot yet"
    );
}

/// Ordering A through the real driver: the cancellation lands between the
/// canonical insert and the ownership re-check. Removing that re-check from
/// `dispatch_task` makes this test report a dispatch and fail.
#[test]
fn dispatch_stops_the_job_it_created_when_the_plan_is_cancelled_mid_dispatch() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ComposeCancel"), "ComposeCancel").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let parts = image_parts();

    orchestrator::clear_dispatch_hook();
    orchestrator::inject_dispatch_hook(cancel_mid_dispatch);
    let outcome =
        orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts)).unwrap();

    assert!(
        outcome.dispatched.is_empty(),
        "a plan cancelled mid-dispatch must not report the task as dispatched: {:?}",
        outcome.dispatched
    );
    assert_eq!(outcome.deferred.len(), 1);
    assert!(
        outcome.deferred[0].1.contains("released task"),
        "the deferral must name the cancellation: {:?}",
        outcome.deferred[0].1
    );

    let (job_id, status) = only_job(&project);
    assert_eq!(status, "cancelled");
    assert_eq!(job_state(&project, &job_id).unwrap().1, 1);
    assert_eq!(runnable_jobs(&project, &job_id), 0);

    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Cancelled);
}

/// The same composition without a cancellation: dispatch reports the task and
/// leaves a runnable job, so the re-check is not an accidental canceller.
#[test]
fn dispatch_through_the_driver_keeps_an_uncancelled_job_runnable() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ComposeLive"), "ComposeLive").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let parts = image_parts();

    orchestrator::clear_dispatch_hook();
    let outcome =
        orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts)).unwrap();

    assert_eq!(outcome.dispatched, vec![task_id.clone()]);
    assert!(outcome.deferred.is_empty());
    let (job_id, status) = only_job(&project);
    assert_eq!(status, "queued");
    assert_eq!(runnable_jobs(&project, &job_id), 1);

    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Queued);
}

/// Ordering B through the driver: the job row exists before the cancellation,
/// so the plan snapshot sees it and the command cancels exactly that row.
#[test]
fn a_cancellation_after_a_driver_dispatch_reaps_the_job_through_the_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ComposeAfter"), "ComposeAfter").unwrap();
    let plan = saved_image_plan(&project);
    let parts = image_parts();

    orchestrator::clear_dispatch_hook();
    orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts)).unwrap();
    let (job_id, status) = only_job(&project);
    assert_eq!(status, "queued");
    assert_eq!(runnable_jobs(&project, &job_id), 1);

    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert_eq!(
        live,
        vec![job_id.clone()],
        "the snapshot sees the row the dispatch created"
    );
    for live_job in &live {
        crate::jobs::request_cancellation(&project, live_job).unwrap();
    }
    assert_eq!(job_state(&project, &job_id).unwrap().0, "cancelled");
    assert_eq!(runnable_jobs(&project, &job_id), 0);
}

// ── R-4aq: approval ownership — order and atomicity ────────────────────────
//
// Ownership must be decided before the approval update, and both inside one
// write transaction. These assert the persisted row, not just the error: a
// refused approval must leave no trace on the task it aimed at.

fn task_row(project: &ProjectState, task_id: &str) -> (String, Option<String>) {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT state, approved_by FROM orchestration_tasks WHERE task_id=?1",
                rusqlite::params![task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .unwrap()
}

/// A plan whose single task waits behind the approval gate.
fn approval_plan(project: &ProjectState, goal: &str) -> ExecutionPlan {
    let plan = sample_plan(project, goal, TaskCapability::Quality);
    orchestrator::save_plan(project, &plan).unwrap();
    plan
}

#[test]
fn the_owning_project_can_approve_its_plan_task() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("ApproveOwn"), "ApproveOwn").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();

    let approved =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "  reviewer  ").unwrap();

    assert_eq!(approved.state, TaskState::Completed);
    assert_eq!(
        task_row(&project, &task_id),
        ("completed".into(), Some("reviewer".into())),
        "the approver is recorded trimmed on the persisted row"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = stored.task(&task_id).unwrap();
    assert!(task.approved_at_ms.is_some());
    assert!(task.finished_at_ms.is_some());
    assert_eq!(stored.state, TaskState::Completed);
}

#[test]
fn a_repeated_approval_is_idempotent_and_keeps_the_first_approver() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveAgain"), "ApproveAgain").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();

    orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "first").unwrap();
    let (stamp, _) = project
        .with_db(|db| {
            db.query_row(
                "SELECT approved_at_ms, approved_by FROM orchestration_tasks WHERE task_id=?1",
                rusqlite::params![task_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
        })
        .unwrap();

    let again =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "second").unwrap();

    assert_eq!(again.state, TaskState::Completed);
    assert_eq!(
        task_row(&project, &task_id),
        ("completed".into(), Some("first".into())),
        "a repeated approval never rewrites the recorded approver"
    );
    let (after, _) = project
        .with_db(|db| {
            db.query_row(
                "SELECT approved_at_ms, approved_by FROM orchestration_tasks WHERE task_id=?1",
                rusqlite::params![task_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
        })
        .unwrap();
    assert_eq!(
        after, stamp,
        "a repeated approval never rewrites the timestamp"
    );
}

#[test]
fn approving_a_task_of_another_plan_changes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveTask"), "ApproveTask").unwrap();
    let mine = approval_plan(&project, "review gate A");
    let other = approval_plan(&project, "review gate B");
    let other_task = other.tasks[0].task_id.clone();

    let error = orchestrator::approve_plan_task(&project, &mine.plan_id, &other_task, "reviewer")
        .unwrap_err();

    assert!(
        error.to_string().contains("is not part of plan"),
        "unexpected error: {error}"
    );
    assert_eq!(
        task_row(&project, &other_task),
        ("waiting_for_approval".into(), None),
        "the other plan's task must not be released"
    );
}

/// The finding: the update used to run before ownership was checked, so a plan
/// row naming another project could still have its task released before the
/// error was returned.
#[test]
fn approving_a_plan_of_another_project_leaves_its_task_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveForeign"), "ApproveForeign").unwrap();
    let foreign = sample_plan(&project, "review gate", TaskCapability::Quality);
    orchestrator::save_plan(&project, &foreign).unwrap();
    reassign_plan_owner(&project, &foreign.plan_id, "another-project");
    let task_id = foreign.tasks[0].task_id.clone();

    let error = orchestrator::approve_plan_task(&project, &foreign.plan_id, &task_id, "reviewer")
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("does not belong to this project"),
        "unexpected error: {error}"
    );
    assert_eq!(
        task_row(&project, &task_id),
        ("waiting_for_approval".into(), None),
        "a foreign plan's task must not be released"
    );
    let stored = orchestrator::load_plan(&project, &foreign.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::WaitingForApproval);

    // And the refusal leaves the owning project's own approval path intact.
    let own = approval_plan(&project, "review the exported model");
    let own_task = own.tasks[0].task_id.clone();
    let approved =
        orchestrator::approve_plan_task(&project, &own.plan_id, &own_task, "reviewer").unwrap();
    assert_eq!(approved.state, TaskState::Completed);
}

#[test]
fn a_missing_plan_or_task_fails_without_touching_anything() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveMissing"), "ApproveMissing").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();

    let no_plan = orchestrator::approve_plan_task(&project, "no-such-plan", &task_id, "reviewer")
        .unwrap_err();
    assert!(
        no_plan.to_string().contains("no execution plan"),
        "unexpected error: {no_plan}"
    );

    let no_task =
        orchestrator::approve_plan_task(&project, &plan.plan_id, "no-such-task", "reviewer")
            .unwrap_err();
    assert!(
        no_task.to_string().contains("is not part of plan"),
        "unexpected error: {no_task}"
    );

    assert_eq!(
        task_row(&project, &task_id),
        ("waiting_for_approval".into(), None),
        "a failed lookup must not release the real task"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::WaitingForApproval);
}

/// Two attempts through the shared connection cannot double-release.
///
/// This is **not** a SQLite locking test. Every connection in the process is
/// the same `Mutex<Connection>`, so the two threads are serialised before
/// SQLite sees them and this test would still pass with a deferred
/// transaction. What it pins is the contract of that serialisation — both
/// callers succeed, exactly one approver is recorded — and idempotency under a
/// real second attempt. `BEGIN IMMEDIATE` is verified by inspection of
/// `approve_plan_task`, not by this test.
#[test]
fn two_approval_attempts_through_one_connection_release_once() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveRace"), "ApproveRace").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();
    let barrier = std::sync::Barrier::new(2);
    let project = &project;
    let plan_id = plan.plan_id.clone();

    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            orchestrator::approve_plan_task(project, &plan_id, &task_id, "first")
        });
        let second = scope.spawn(|| {
            barrier.wait();
            orchestrator::approve_plan_task(project, &plan_id, &task_id, "second")
        });
        vec![first.join().unwrap(), second.join().unwrap()]
    });

    assert!(
        results.iter().all(|result| result.is_ok()),
        "both callers see a released task: {:?}",
        results
            .iter()
            .map(|r| r.as_ref().err().map(|e| e.to_string()))
            .collect::<Vec<_>>()
    );
    let (state, approved_by) = task_row(&project, &task_id);
    assert_eq!(state, "completed");
    assert!(
        matches!(approved_by.as_deref(), Some("first") | Some("second")),
        "exactly one approver is recorded: {approved_by:?}"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Completed);
}

// ── R-4aqa: refusal cases and the job-status boundary ──────────────────────

/// The persistent fingerprint of one task row: any approval write changes it.
fn task_snapshot(
    project: &ProjectState,
    task_id: &str,
) -> (String, Option<String>, Option<i64>, Option<i64>) {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT state, approved_by, approved_at_ms, finished_at_ms FROM orchestration_tasks WHERE task_id=?1",
                rusqlite::params![task_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
        })
        .unwrap()
}

/// Every plan and task row in this project's own database. Each test owns a
/// temp-dir project, so the whole database is the fixture and these counts
/// cannot include another test's rows.
fn row_counts(project: &ProjectState) -> (i64, i64) {
    project
        .with_db(|db| {
            let plans: i64 =
                db.query_row("SELECT COUNT(*) FROM orchestration_plans", [], |row| {
                    row.get(0)
                })?;
            let tasks: i64 =
                db.query_row("SELECT COUNT(*) FROM orchestration_tasks", [], |row| {
                    row.get(0)
                })?;
            Ok((plans, tasks))
        })
        .unwrap()
}

/// Every runtime-owned column of one task row. Structural saves must leave
/// this fingerprint byte-identical; only the single-row writers change it.
#[derive(Debug, PartialEq)]
struct RuntimeTaskRow {
    state: String,
    attempts: i64,
    job_id: Option<String>,
    provider_id: Option<String>,
    model: Option<String>,
    output_refs_json: String,
    error_kind: Option<String>,
    error_detail: Option<String>,
    started_at_ms: Option<i64>,
    finished_at_ms: Option<i64>,
    approved_by: Option<String>,
    approved_at_ms: Option<i64>,
    updated_at_ms: i64,
}

fn runtime_task_row(project: &ProjectState, task_id: &str) -> RuntimeTaskRow {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT state, attempts, job_id, provider_id, model, output_refs_json,\n                        error_kind, error_detail, started_at_ms, finished_at_ms,\n                        approved_by, approved_at_ms, updated_at_ms\n                 FROM orchestration_tasks WHERE task_id=?1",
                rusqlite::params![task_id],
                |row| {
                    Ok(RuntimeTaskRow {
                        state: row.get(0)?,
                        attempts: row.get(1)?,
                        job_id: row.get(2)?,
                        provider_id: row.get(3)?,
                        model: row.get(4)?,
                        output_refs_json: row.get(5)?,
                        error_kind: row.get(6)?,
                        error_detail: row.get(7)?,
                        started_at_ms: row.get(8)?,
                        finished_at_ms: row.get(9)?,
                        approved_by: row.get(10)?,
                        approved_at_ms: row.get(11)?,
                        updated_at_ms: row.get(12)?,
                    })
                },
            )
        })
        .unwrap()
}

/// Force a persisted plan row onto another owner. `save_plan` refuses this, so
/// legacy or corrupt rows are simulated the way a pre-repair database holds
/// them: the approval and recovery contracts must still refuse them.
fn reassign_plan_owner(project: &ProjectState, plan_id: &str, owner: &str) {
    project
        .with_db(|db| {
            let changed = db.execute(
                "UPDATE orchestration_plans SET project_id=?2 WHERE plan_id=?1",
                rusqlite::params![plan_id, owner],
            )?;
            assert_eq!(changed, 1, "the fixture plan row must exist");
            Ok(())
        })
        .unwrap();
}

/// The plan row's fingerprint; `updated_at_ms` moves only if a save ran.
fn plan_snapshot(project: &ProjectState, plan_id: &str) -> (String, String, i64) {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT state, project_id, updated_at_ms FROM orchestration_plans WHERE plan_id=?1",
                rusqlite::params![plan_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })
        .unwrap()
}

/// Migration 034 declares `orchestration_plans.project_id TEXT NOT NULL`, so a
/// plan whose ownership is *absent* cannot exist. The malformed owner the
/// schema does permit is the empty string, and that must be refused like any
/// other foreign owner.
#[test]
fn a_plan_whose_owner_is_empty_is_refused_without_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveNoOwner"), "ApproveNoOwner").unwrap();
    let malformed = sample_plan(&project, "review gate", TaskCapability::Quality);
    orchestrator::save_plan(&project, &malformed).unwrap();
    // `save_plan` now refuses an unowned plan, so the legacy row is planted
    // the way a pre-contract database would already hold it.
    reassign_plan_owner(&project, &malformed.plan_id, "");
    let task_id = malformed.tasks[0].task_id.clone();
    let task_before = task_snapshot(&project, &task_id);
    let plan_before = plan_snapshot(&project, &malformed.plan_id);
    let counts_before = row_counts(&project);
    assert_eq!(
        counts_before,
        (1, 1),
        "the fixture owns one plan and one task"
    );
    assert_eq!(task_before.0, "waiting_for_approval");

    let error = orchestrator::approve_plan_task(&project, &malformed.plan_id, &task_id, "reviewer")
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("does not belong to this project"),
        "an empty owner must be refused, not treated as unowned: {error}"
    );
    assert_eq!(
        task_snapshot(&project, &task_id),
        task_before,
        "a refused approval must leave the task row untouched"
    );
    assert_eq!(
        plan_snapshot(&project, &malformed.plan_id),
        plan_before,
        "a refused approval must not re-save the plan"
    );
    assert_eq!(
        row_counts(&project),
        counts_before,
        "a refused approval must not add or drop a plan or task row"
    );
}

/// The idempotent path returns the plan when the task is already released —
/// only for its owner. A foreign plan whose task looks released must still be
/// refused, and ownership must be decided before that return.
#[test]
fn a_foreign_plan_cannot_be_approved_through_its_idempotent_path() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(
        &directory.path().join("ApproveForeignReleased"),
        "ApproveForeignReleased",
    )
    .unwrap();
    let foreign = sample_plan(&project, "review gate", TaskCapability::Quality);
    orchestrator::save_plan(&project, &foreign).unwrap();
    let approved_at = orchestrator::now_ms();
    {
        let mut task = foreign.tasks[0].clone();
        task.state = TaskState::Completed;
        task.approved_by = Some("their-reviewer".to_string());
        task.approved_at_ms = Some(approved_at);
        task.finished_at_ms = Some(approved_at);
        orchestrator::save_task(&project, &task).unwrap();
    }
    reassign_plan_owner(&project, &foreign.plan_id, "another-project");
    let task_id = foreign.tasks[0].task_id.clone();
    let task_before = task_snapshot(&project, &task_id);
    let plan_before = plan_snapshot(&project, &foreign.plan_id);
    let counts_before = row_counts(&project);
    assert_eq!(
        counts_before,
        (1, 1),
        "the fixture owns one plan and one task"
    );
    assert_eq!(task_before.1.as_deref(), Some("their-reviewer"));

    let error = orchestrator::approve_plan_task(&project, &foreign.plan_id, &task_id, "reviewer")
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("does not belong to this project"),
        "an already-released foreign task must still be refused: {error}"
    );
    assert_eq!(
        task_snapshot(&project, &task_id),
        task_before,
        "the foreign approver and timestamps must not be rewritten"
    );
    assert_eq!(
        plan_snapshot(&project, &foreign.plan_id),
        plan_before,
        "the foreign plan row must not be rewritten"
    );
    assert_eq!(
        row_counts(&project),
        counts_before,
        "a refused foreign approval must not add or drop a plan or task row"
    );
}

/// A refused approval must leave no half-applied transaction behind.
///
/// A failure *after* the write inside the approval transaction cannot be
/// induced without a failure seam in production code, which this task
/// forbids — the only refusal that would follow a successful `UPDATE` is the
/// post-commit plan reload, and that cannot fail for an existing plan whose
/// ownership already passed. What is provable instead is the property that
/// matters: every refusal path leaves both rows byte-identical (nothing was
/// written, nothing was committed early), and the same project can still
/// approve afterwards (nothing was left locked or poisoned).
#[test]
fn every_approval_refusal_leaves_the_rows_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ApproveRefusals"), "ApproveRefusals").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();
    let task_before = task_snapshot(&project, &task_id);
    let plan_before = plan_snapshot(&project, &plan.plan_id);

    let counts_before = row_counts(&project);
    assert_eq!(
        counts_before,
        (1, 1),
        "the fixture owns one plan and one task"
    );
    let no_plan = orchestrator::approve_plan_task(&project, "no-such-plan", &task_id, "reviewer")
        .unwrap_err();
    assert!(no_plan.to_string().contains("no execution plan"));
    assert_eq!(
        row_counts(&project),
        counts_before,
        "a missing plan must not add or drop a row"
    );

    let counts_before = row_counts(&project);
    let no_task =
        orchestrator::approve_plan_task(&project, &plan.plan_id, "no-such-task", "reviewer")
            .unwrap_err();
    assert!(no_task.to_string().contains("is not part of plan"));
    assert_eq!(
        row_counts(&project),
        counts_before,
        "a missing task must not add or drop a row"
    );

    let counts_before = row_counts(&project);
    let empty_approver =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "   ").unwrap_err();
    assert!(empty_approver.to_string().contains("approver is required"));
    assert_eq!(
        row_counts(&project),
        counts_before,
        "an empty approver must not add or drop a row"
    );

    assert_eq!(
        task_snapshot(&project, &task_id),
        task_before,
        "no refusal may move the task row"
    );
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        plan_before,
        "no refusal may re-save the plan row"
    );

    // The refusals released nothing and left the gate intact.
    let approved =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "reviewer").unwrap();
    assert_eq!(approved.state, TaskState::Completed);
    let released = task_snapshot(&project, &task_id);
    assert_eq!(released.0, "completed");
    assert_eq!(released.1.as_deref(), Some("reviewer"));
    assert!(released.2.is_some() && released.3.is_some());
}

// ── F3: save_plan ownership and stale snapshots ───────────────────────────

/// The overwrite risk: a plan snapshot read before a claim must not rewrite
/// the claimed row when it is saved afterwards. The claim is the real
/// conditional production path, not a mocked transition.
#[test]
fn a_stale_plan_snapshot_cannot_revert_a_concurrent_claim() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("StaleClaim"), "StaleClaim").unwrap();
    let plan = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();
    assert_eq!(
        runtime_task_row(&project, &task_id).state,
        "planned",
        "the fixture starts pristine"
    );

    // planned + no job -> queued, attempt 1, deterministic job id.
    let job_id =
        match orchestrator::claim_task_for_dispatch(&project, &task_id, &plan.plan_id, None)
            .unwrap()
        {
            orchestrator::TaskClaim::Won { job_id, attempt } => {
                assert_eq!(attempt, 1, "the first claim mints attempt 1");
                job_id
            }
            other => panic!("expected the first claim to win, got {other:?}"),
        };
    let claimed = runtime_task_row(&project, &task_id);
    assert_eq!(claimed.state, "queued");
    assert_eq!(claimed.attempts, 1);
    assert_eq!(claimed.job_id.as_deref(), Some(job_id.as_str()));

    // The snapshot predates the claim and still says planned, attempt 0.
    assert_eq!(plan.tasks[0].state, TaskState::Planned);
    assert_eq!(plan.tasks[0].attempts, 0);
    assert!(plan.tasks[0].job_id.is_none());
    orchestrator::save_plan(&project, &plan).unwrap();

    assert_eq!(
        runtime_task_row(&project, &task_id),
        claimed,
        "a stale plan snapshot must not rewrite the claimed row"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Queued);
    assert_eq!(
        stored.state,
        TaskState::Queued,
        "the plan row summarizes the merged rows"
    );
}

#[test]
fn save_plan_refuses_a_plan_without_an_owner() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Unowned"), "Unowned").unwrap();
    let mut unowned = sample_plan(&project, "review gate", TaskCapability::Quality);

    for owner in ["", "   "] {
        unowned.project_id = owner.to_string();
        let error = orchestrator::save_plan(&project, &unowned).unwrap_err();
        assert!(
            error.to_string().contains("has no project owner"),
            "unexpected error for owner {owner:?}: {error}"
        );
        assert_eq!(row_counts(&project), (0, 0), "nothing may be written");
        assert!(
            orchestrator::load_plan(&project, &unowned.plan_id)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn save_plan_refuses_a_foreign_plan() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("ForeignSave"), "ForeignSave").unwrap();
    let mut foreign = sample_plan(&project, "review gate", TaskCapability::Quality);
    foreign.project_id = "another-project".to_string();

    let error = orchestrator::save_plan(&project, &foreign).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("does not belong to this project"),
        "unexpected error: {error}"
    );
    assert_eq!(row_counts(&project), (0, 0), "nothing may be written");
    assert!(
        orchestrator::load_plan(&project, &foreign.plan_id)
            .unwrap()
            .is_none()
    );
}

/// A row already owned by another project is never rewritten, even when the
/// in-memory plan names this project: the stored owner is authoritative.
#[test]
fn save_plan_never_rewrites_a_plan_owned_by_another_project() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("OwnedElsewhere"), "OwnedElsewhere").unwrap();
    let plan = sample_plan(&project, "review gate", TaskCapability::Quality);
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();
    reassign_plan_owner(&project, &plan.plan_id, "another-project");
    let plan_before = plan_snapshot(&project, &plan.plan_id);
    let task_before = runtime_task_row(&project, &task_id);
    let counts_before = row_counts(&project);

    let error = orchestrator::save_plan(&project, &plan).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("does not belong to this project"),
        "unexpected error: {error}"
    );
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        plan_before,
        "the refused write must not move the plan row"
    );
    assert_eq!(
        runtime_task_row(&project, &task_id),
        task_before,
        "the refused write must not move the task row"
    );
    assert_eq!(row_counts(&project), counts_before);
}

#[test]
fn a_stale_plan_snapshot_preserves_an_approval() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("StaleApproval"), "StaleApproval").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();

    let approved =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "reviewer").unwrap();
    assert_eq!(approved.state, TaskState::Completed);
    let approved_row = runtime_task_row(&project, &task_id);
    assert_eq!(approved_row.state, "completed");
    assert_eq!(approved_row.approved_by.as_deref(), Some("reviewer"));

    orchestrator::save_plan(&project, &plan).unwrap();

    assert_eq!(
        runtime_task_row(&project, &task_id),
        approved_row,
        "a stale gate snapshot must not reopen or rewrite the approval"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Completed);
    assert_eq!(
        stored.task(&task_id).unwrap().approved_by.as_deref(),
        Some("reviewer")
    );
}

#[test]
fn a_stale_plan_snapshot_preserves_cancellation_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("StaleCancel"), "StaleCancel").unwrap();
    let plan = sample_plan(
        &project,
        "generate an image of a crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();

    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert!(live.is_empty());
    let cancelled_row = runtime_task_row(&project, &task_id);
    assert_eq!(cancelled_row.state, "cancelled");
    assert_eq!(
        cancelled_row.error_detail.as_deref(),
        Some("cancelled with the plan")
    );
    assert!(cancelled_row.finished_at_ms.is_some());

    orchestrator::save_plan(&project, &plan).unwrap();

    assert_eq!(
        runtime_task_row(&project, &task_id),
        cancelled_row,
        "a stale snapshot must not resurrect cancelled work"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Cancelled);
    assert_eq!(stored.tasks[0].state, TaskState::Cancelled);
}

#[test]
fn a_structural_save_refreshes_the_definition_and_drops_removed_tasks() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Structural"), "Structural").unwrap();
    let plan = sample_plan(
        &project,
        "create a 3d model of a crate",
        TaskCapability::Model3d,
    );
    assert!(plan.tasks.len() > 1, "the fixture needs a multi-task graph");
    orchestrator::save_plan(&project, &plan).unwrap();
    let kept = plan.tasks[0].task_id.clone();
    let removed = plan.tasks.last().unwrap().task_id.clone();

    let mut revised = plan.clone();
    revised.goal = "create a 3d model of a crate, revised".to_string();
    revised.updated_at_ms = orchestrator::now_ms();
    revised.tasks.pop();
    orchestrator::save_plan(&project, &revised).unwrap();

    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.goal, revised.goal, "the definition is refreshed");
    assert_eq!(stored.tasks.len(), revised.tasks.len());
    assert!(
        stored.task(&removed).is_none(),
        "a task the definition no longer names is removed"
    );
    assert_eq!(
        stored
            .tasks
            .iter()
            .map(|task| task.task_id.clone())
            .collect::<Vec<_>>(),
        revised
            .tasks
            .iter()
            .map(|task| task.task_id.clone())
            .collect::<Vec<_>>(),
        "identity and ordering follow the definition"
    );
    assert_eq!(stored.task(&kept).unwrap().position, 0);
}

// --- F3-FOLLOW-UP-A: a submission's linkage failure must reach its caller ----

/// Queue the plan's first task the way the submit commands do, and return the
/// triple they hand to `crate::persist_submitted_task`: the plan, the claimed
/// task, and the version of the row the submission observed (the state the
/// plan save above wrote).
fn submitted_fixture(
    project: &ProjectState,
) -> (ExecutionPlan, PlanTask, orchestrator::TaskVersion) {
    let mut plan = sample_plan(project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(project, &plan).unwrap();
    let observed = orchestrator::TaskVersion::of(&plan.tasks[0]);
    let mut task = plan.tasks[0].clone();
    task.state = TaskState::Queued;
    task.job_id = Some("job-submit-1".into());
    task.started_at_ms = Some(orchestrator::now_ms());
    plan.tasks[0] = task.clone();
    plan.recompute_state();
    plan.updated_at_ms = orchestrator::now_ms();
    (plan, task, observed)
}

#[test]
fn a_submitted_link_persists_the_task_row_and_the_plan() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("Submit"), "Submit").unwrap();
    let (plan, task, observed) = submitted_fixture(&project);

    crate::persist_submitted_task(&project, &plan, Some(&task), Some(&observed))
        .expect("a valid submission link must persist");

    let row = runtime_task_row(&project, &task.task_id);
    assert_eq!(row.job_id.as_deref(), Some("job-submit-1"));
    assert!(row.started_at_ms.is_some(), "the claim timestamp is stored");
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Queued);
}

#[test]
fn a_failed_plan_save_is_returned_to_the_submission_caller() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SubmitPlanFail"), "SubmitPlanFail")
        .unwrap();
    let (mut plan, task, observed) = submitted_fixture(&project);
    // A definition that does not own the stored plan is refused by `save_plan`.
    plan.project_id = "another-project".into();

    let error = crate::persist_submitted_task(&project, &plan, Some(&task), Some(&observed))
        .expect_err("a refused plan save must not be reported as a stored submission");
    assert!(
        error
            .to_string()
            .contains("does not belong to this project"),
        "the caller receives the persistence cause: {error}"
    );

    // The runtime row moved first, and that partial progress is truthful and
    // intentional: the helper claims no atomicity across the two writes.
    assert_eq!(
        runtime_task_row(&project, &task.task_id).job_id.as_deref(),
        Some("job-submit-1")
    );
    // The plan row kept the state and owner of its last successful save.
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, TaskState::Planned);
    assert_eq!(stored.project_id, project.manifest.project_id);
}

#[test]
fn a_failed_task_save_is_returned_before_the_plan_is_written() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SubmitTaskFail"), "SubmitTaskFail")
        .unwrap();
    let (plan, task, observed) = submitted_fixture(&project);
    let before = plan_snapshot(&project, &plan.plan_id);
    // A persistence layer that cannot accept the row: the required write fails.
    project
        .with_db(|db| {
            db.execute_batch("DROP TABLE orchestration_tasks")?;
            Ok(())
        })
        .unwrap();

    let error = crate::persist_submitted_task(&project, &plan, Some(&task), Some(&observed))
        .expect_err("a failed task save must reach the caller");
    assert!(!error.to_string().is_empty());
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        before,
        "the plan save must not run after a task-save failure"
    );
}

#[test]
fn a_submission_link_failure_names_the_job_and_the_cause() {
    let message = crate::submission_link_message("job-submit-1", "database is locked");
    assert!(message.contains("job-submit-1"), "{message}");
    assert!(message.contains("database is locked"), "{message}");
    assert!(message.contains("could not be recorded"), "{message}");
}
// --- F3-FOLLOW-UP-B: a synchronization snapshot must not rewrite newer state ---
//
// The race is a stale window, not timing: `synchronize_plan` reads a plan,
// then observes job rows, then writes. Another writer can commit a runtime
// transition in that window, so every task write is now fenced on the version
// the snapshot was read from. These tests drive the real persistence path with
// the concurrent transition performed by its own production function.

/// Give an inserted fixture job the status the job engine would have written.
fn set_job_status(project: &ProjectState, job_id: &str, status: &str) {
    let changed = project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status=?2, updated_at_ms=?3 WHERE job_id=?1",
                rusqlite::params![job_id, status, orchestrator::now_ms()],
            )
        })
        .unwrap();
    assert_eq!(changed, 1, "the fixture job row must exist");
}

#[test]
fn a_synchronization_snapshot_persists_an_observed_completion() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SyncNormal"), "SyncNormal").unwrap();
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();
    let job_id = claim_only_task(&project, &plan);
    insert_claimed_job(&project, &job_id);
    set_job_status(&project, &job_id, "completed");

    let synced = orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();

    assert_eq!(synced.task(&task_id).unwrap().state, TaskState::Completed);
    assert_eq!(synced.state, TaskState::Completed);
    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row.state, "completed");
    assert_eq!(row.job_id.as_deref(), Some(job_id.as_str()));
}

#[test]
fn a_stale_snapshot_cannot_overwrite_a_persisted_cancellation() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SyncCancel"), "SyncCancel").unwrap();
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();
    let job_id = claim_only_task(&project, &plan);
    insert_claimed_job(&project, &job_id);

    // (A) The synchronization reads an older task snapshot.
    let snapshot = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.task(&task_id).unwrap().state, TaskState::Queued);

    // (B) A newer runtime transition commits: the job finishes, then the user
    // cancels the plan through its production cancellation path.
    set_job_status(&project, &job_id, "completed");
    let (cancelled, _) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    let after_cancel = plan_snapshot(&project, &plan.plan_id);

    // (C)+(D) The stale snapshot tries to persist its observed completion.
    let synced = orchestrator::synchronize_snapshot(&project, snapshot).unwrap();

    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row.state, "cancelled", "cancellation must not be overwritten");
    assert_eq!(
        row.error_detail.as_deref(),
        Some("cancelled with the plan"),
        "the cancellation evidence must survive"
    );
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        after_cancel,
        "a refused snapshot must not rewrite the plan row either"
    );
    assert_eq!(synced.task(&task_id).unwrap().state, TaskState::Cancelled);
    assert_eq!(
        synced.state,
        TaskState::Cancelled,
        "the caller sees persisted truth, not the stale snapshot's success"
    );
}

#[test]
fn a_stale_snapshot_cannot_overwrite_a_newer_job_link_or_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SyncRelink"), "SyncRelink").unwrap();
    let plan = sample_plan(&project, "generate an image of a crate", TaskCapability::Image);
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();
    let first_job = claim_only_task(&project, &plan);
    insert_claimed_job(&project, &first_job);

    let snapshot = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    set_job_status(&project, &first_job, "completed");

    // A newer link: the single-row writer another submission uses replaces the
    // job, the attempt count and the provider without touching anything else.
    let mut newer = snapshot.task(&task_id).unwrap().clone();
    newer.job_id = Some("job-newer".into());
    newer.attempts = 2;
    newer.provider_id = Some("local.other".into());
    orchestrator::save_task(&project, &newer).unwrap();

    let synced = orchestrator::synchronize_snapshot(&project, snapshot).unwrap();

    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row.job_id.as_deref(), Some("job-newer"));
    assert_eq!(row.attempts, 2);
    assert_eq!(row.provider_id.as_deref(), Some("local.other"));
    assert_eq!(
        row.state, "queued",
        "a completed status observed for the old job must not settle the new link"
    );
    assert_eq!(synced.task(&task_id).unwrap().state, TaskState::Queued);
}

#[test]
fn a_synchronization_snapshot_never_releases_an_approval_gate() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SyncGate"), "SyncGate").unwrap();
    let plan = approval_plan(&project, "review the exported model");
    let task_id = plan.tasks[0].task_id.clone();
    assert_eq!(
        orchestrator::load_plan(&project, &plan.plan_id)
            .unwrap()
            .unwrap()
            .task(&task_id)
            .unwrap()
            .state,
        TaskState::WaitingForApproval
    );

    // Even with a completed job row linked to the gated task, the gate is
    // released only by the approval path; synchronization must not complete it.
    let job_id = "00000000-0000-0000-0000-0000000000a1";
    insert_claimed_job(&project, job_id);
    set_job_status(&project, job_id, "completed");
    let mut linked = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap()
        .task(&task_id)
        .unwrap()
        .clone();
    linked.job_id = Some(job_id.into());
    orchestrator::save_task(&project, &linked).unwrap();
    let snapshot = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();

    let synced = orchestrator::synchronize_snapshot(&project, snapshot).unwrap();

    assert_eq!(
        synced.task(&task_id).unwrap().state,
        TaskState::WaitingForApproval
    );
    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row.state, "waiting_for_approval");
    assert_eq!(row.approved_by, None, "no approver may be invented");
    assert_eq!(row.job_id.as_deref(), Some(job_id));
}

#[test]
fn a_refused_snapshot_leaves_other_tasks_and_plans_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("SyncScope"), "SyncScope").unwrap();
    let plan = sample_plan(&project, "create a 3d model of a crate", TaskCapability::Model3d);
    assert!(plan.tasks.len() > 1, "the fixture needs more than one task");
    orchestrator::save_plan(&project, &plan).unwrap();
    let other = sample_plan(
        &project,
        "generate an image of a different crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &other).unwrap();
    let other_plan_before = plan_snapshot(&project, &other.plan_id);
    let other_task_before = runtime_task_row(&project, &other.tasks[0].task_id);

    let task_id = plan.tasks[0].task_id.clone();
    let job_id = claim_only_task(&project, &plan);
    insert_claimed_job(&project, &job_id);
    let snapshot = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    set_job_status(&project, &job_id, "completed");
    orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();

    let sibling_ids: Vec<String> = plan
        .tasks
        .iter()
        .skip(1)
        .map(|task| task.task_id.clone())
        .collect();
    let sibling_rows: Vec<RuntimeTaskRow> = sibling_ids
        .iter()
        .map(|id| runtime_task_row(&project, id))
        .collect();

    let synced = orchestrator::synchronize_snapshot(&project, snapshot).unwrap();

    assert_eq!(synced.task(&task_id).unwrap().state, TaskState::Cancelled);
    for (id, before) in sibling_ids.iter().zip(sibling_rows.iter()) {
        assert_eq!(
            &runtime_task_row(&project, id),
            before,
            "a refused snapshot must not touch tasks it did not move"
        );
    }
    assert_eq!(
        plan_snapshot(&project, &other.plan_id),
        other_plan_before,
        "another plan is never part of this snapshot"
    );
    assert_eq!(
        runtime_task_row(&project, &other.tasks[0].task_id),
        other_task_before
    );
}
// --- F4: a plan recovery failure is reported, never discarded ---
//
// `advance_plan` starts with the lease-aware recovery pass, which is also the
// only ownership proof the driver has: `synchronize_plan` writes plan rows
// without asking who owns the project. These tests displace this session's
// lock the way a takeover does (the bytes on disk stop being ours) and drive
// the real driver, so discarding the recovery result again would let a
// displaced session rewrite the plan and dispatch from it.

/// The lock file this session's ownership proof is read from (the fixture for
/// `project::LOCK_FILENAME`).
fn plan_lock_path(project: &ProjectState) -> std::path::PathBuf {
    project.root.join(".nexora.lock")
}

/// Replace this session's lock record with bytes that prove nothing and return
/// the original record, so a caller can restore ownership for a retry.
fn displace_plan_lock(project: &ProjectState) -> Vec<u8> {
    let path = plan_lock_path(project);
    let original = std::fs::read(&path).expect("an open session holds a lock record");
    std::fs::write(&path, b"{ \"not\": \"this session's lock\" }\n").unwrap();
    assert!(
        !project.owns_project_lock(),
        "the displacement must be observable as lost ownership"
    );
    original
}

fn job_count(project: &ProjectState) -> i64 {
    project
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
        .unwrap()
}

/// Recovery succeeds, and the pass it belongs to still advances the plan.
#[test]
fn a_settled_lease_does_not_stop_the_pass_from_advancing() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("RecoverAdvance"), "RecoverAdvance").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    // A dead worker's expired lease, unrelated to this plan.
    let dead = uuid::Uuid::now_v7().to_string();
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,started_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'image.generate','running','{}',1,1,0,1,1,1,'dead-worker')",
                rusqlite::params![&dead],
            )?;
            Ok(())
        })
        .unwrap();

    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts))
        .expect("a recovery that succeeds must not fail the pass");

    assert_eq!(
        outcome.dispatched,
        vec![task_id.clone()],
        "the pass still dispatches after a successful recovery"
    );
    let retired = job_state(&project, &dead).expect("the recovered row survives as history");
    assert_ne!(retired.0, "running", "the expired lease must be retired");
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.task(&task_id).unwrap().state, TaskState::Queued);
}

/// The failure reaches the caller with the original `JobError` intact: the
/// command layer reports why the pass did not run instead of advancing.
#[test]
fn a_failed_recovery_is_reported_with_its_original_cause() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("RecoverFails"), "RecoverFails").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let _original = displace_plan_lock(&project);

    let parts = image_parts();
    let error = orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts))
        .expect_err("a recovery this pass cannot perform must fail it");

    assert_eq!(
        error.to_string(),
        format!(
            "job recovery failed before advancing plan {}: {}",
            plan.plan_id,
            crate::jobs::JobError::NotProjectOwner
        ),
        "the original recovery error is preserved, not translated"
    );
    let stored = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.task(&task_id).unwrap().state,
        TaskState::Planned,
        "the failed task must not be marked dispatched"
    );
}

/// A failed recovery advances nothing and dispatches nothing: no job row and
/// no plan write may follow it.
#[test]
fn a_failed_recovery_writes_neither_a_job_nor_a_plan_update() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("RecoverNoWrite"), "RecoverNoWrite").unwrap();
    let plan = saved_image_plan(&project);
    let plan_before = plan_snapshot(&project, &plan.plan_id);
    let tasks_before: Vec<RuntimeTaskRow> = plan
        .tasks
        .iter()
        .map(|task| runtime_task_row(&project, &task.task_id))
        .collect();
    let jobs_before = job_count(&project);
    let _original = displace_plan_lock(&project);

    let parts = image_parts();
    let error = orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts))
        .expect_err("a failed recovery must fail the pass");
    assert!(error.to_string().contains("job recovery failed"));

    assert_eq!(
        job_count(&project),
        jobs_before,
        "no dispatch may create a job after a failed recovery"
    );
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        plan_before,
        "the plan row is not rewritten from a snapshot recovery did not settle"
    );
    for (task, before) in plan.tasks.iter().zip(tasks_before.iter()) {
        assert_eq!(
            &runtime_task_row(&project, &task.task_id),
            before,
            "no task may move when recovery failed"
        );
    }
}

/// A failed pass leaves every other plan and task exactly as it was.
#[test]
fn a_failed_recovery_leaves_unrelated_plans_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("RecoverScope"), "RecoverScope").unwrap();
    let plan = saved_image_plan(&project);
    let other = sample_plan(
        &project,
        "generate an image of a different crate",
        TaskCapability::Image,
    );
    orchestrator::save_plan(&project, &other).unwrap();
    let other_plan_before = plan_snapshot(&project, &other.plan_id);
    let other_task_before = runtime_task_row(&project, &other.tasks[0].task_id);
    let own_task_before = runtime_task_row(&project, &plan.tasks[0].task_id);
    let _original = displace_plan_lock(&project);

    let parts = image_parts();
    assert!(orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts)).is_err());

    assert_eq!(
        plan_snapshot(&project, &other.plan_id),
        other_plan_before,
        "another plan is never part of this pass"
    );
    assert_eq!(
        runtime_task_row(&project, &other.tasks[0].task_id),
        other_task_before,
        "another plan's task is untouched"
    );
    assert_eq!(
        runtime_task_row(&project, &plan.tasks[0].task_id),
        own_task_before,
        "the target plan's own task is untouched by a pass that never ran"
    );
    assert_eq!(job_count(&project), 0);
}

/// The failure is transient: once ownership is restored the same call runs a
/// normal pass, so a lock dispute costs one refused pass, not a lost plan.
#[test]
fn a_pass_refused_by_a_failed_recovery_succeeds_once_ownership_returns() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("RecoverRetry"), "RecoverRetry").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let original = displace_plan_lock(&project);

    let parts = image_parts();
    let error = orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts))
        .expect_err("the displaced session cannot recover");
    assert!(
        error.to_string().contains("does not own the project lock"),
        "{error}"
    );

    std::fs::write(plan_lock_path(&project), &original).unwrap();
    assert!(
        project.owns_project_lock(),
        "the fixture restored this session's record"
    );
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts))
        .expect("the retry runs the pass the failed one refused");

    assert_eq!(outcome.dispatched, vec![task_id]);
    assert_eq!(job_count(&project), 1);
}

/// The non-error contract is unchanged: a settled plan still returns the
/// outcome the callers read, with nothing dispatched.
#[test]
fn a_settled_plan_still_returns_its_outcome_after_a_successful_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("RecoverSettled"), "RecoverSettled").unwrap();
    let plan = saved_image_plan(&project);
    orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();

    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &dispatch_ctx(&parts))
        .expect("a recoverable pass on a settled plan still succeeds");

    assert_eq!(outcome.plan_id, plan.plan_id);
    assert_eq!(outcome.plan_state, "cancelled");
    assert!(outcome.dispatched.is_empty());
    assert!(outcome.deferred.is_empty());
    assert_eq!(job_count(&project), 0);
}
// --- F3-B FOLLOW-UP: the reconciliation writers are fenced too ---
//
// `record_failure_fenced` is the one write behind the five previously unfenced
// `persist_tasks` sites: the exhausted-budget refusal, compensation for a
// foreign job identity, the post-reset budget rail, and both triage refusals.
// Each decides from a plan read a moment earlier, with no transaction covering
// the decision. These tests drive the real function with a plan observed before
// a real production transition, so an unfenced write would overwrite it and be
// caught here. No hook, no sleep, no test-only production behaviour.

fn versions_of(
    plan: &ExecutionPlan,
) -> std::collections::HashMap<String, orchestrator::TaskVersion> {
    plan.tasks
        .iter()
        .map(|task| (task.task_id.clone(), orchestrator::TaskVersion::of(task)))
        .collect()
}

/// The control that reproduces the defect: the same stale snapshot written
/// through the unconditional single-row writer does overwrite the newer
/// cancellation. This is what the fence replaces, not an endorsement of it.
#[test]
fn an_unfenced_failure_write_would_overwrite_a_cancellation() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("UnfencedControl"), "UnfencedControl").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let stale = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();

    orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(runtime_task_row(&project, &task_id).state, "cancelled");

    // What the old code did: fail the task from the stale snapshot and write
    // the row with no version predicate.
    let mut old_plan = stale.clone();
    old_plan.record_failure(&task_id, FailureKind::Recoverable, "provider stalled");
    orchestrator::save_task(&project, old_plan.task(&task_id).unwrap()).unwrap();

    assert_eq!(
        runtime_task_row(&project, &task_id).state,
        "failed",
        "the unconditional writer is what could resurrect a retired task"
    );
}

#[test]
fn a_fenced_failure_never_overwrites_a_cancelled_task() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceCancel"), "FenceCancel").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let mut stale = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let versions = versions_of(&stale);

    orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    let cancelled_row = runtime_task_row(&project, &task_id);
    let cancelled_plan = plan_snapshot(&project, &plan.plan_id);

    let applied = orchestrator::record_failure_fenced(
        &project,
        &mut stale,
        &task_id,
        FailureKind::Recoverable,
        "provider stalled",
        &versions,
    )
    .unwrap();

    assert!(!applied, "a stale failure must be refused, not applied");
    assert_eq!(
        runtime_task_row(&project, &task_id),
        cancelled_row,
        "no runtime column may move on a refused failure"
    );
    assert_eq!(
        runtime_task_row(&project, &task_id).state,
        "cancelled",
        "the cancellation survives"
    );
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        cancelled_plan,
        "a refused failure must not rewrite the plan row either"
    );
    assert_eq!(job_count(&project), 0);
}

#[test]
fn a_fenced_failure_records_the_failure_and_its_cascade_when_nothing_moved() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceCascade"), "FenceCascade").unwrap();
    let plan = sample_plan(
        &project,
        "create a 3d model of a crate",
        TaskCapability::Model3d,
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let failed_id = plan
        .tasks
        .iter()
        .find(|task| task.capability == TaskCapability::Model3d)
        .unwrap()
        .task_id
        .clone();
    let mesh_id = plan
        .tasks
        .iter()
        .find(|task| task.capability == TaskCapability::Mesh)
        .unwrap()
        .task_id
        .clone();
    let mut snapshot = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let versions = versions_of(&snapshot);

    let applied = orchestrator::record_failure_fenced(
        &project,
        &mut snapshot,
        &failed_id,
        FailureKind::Permanent,
        "provider refused the model",
        &versions,
    )
    .unwrap();

    assert!(applied, "a legitimate failure still lands");
    let failed = runtime_task_row(&project, &failed_id);
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.error_kind.as_deref(), Some("permanent"));
    assert_eq!(
        failed.error_detail.as_deref(),
        Some("provider refused the model")
    );
    let mesh = runtime_task_row(&project, &mesh_id);
    assert_eq!(
        mesh.state, "cancelled",
        "a dependant is cancelled by the same fenced write"
    );
    assert_eq!(mesh.error_kind.as_deref(), Some("upstream_failed"));
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id).0,
        "failed",
        "the plan row reflects the recorded failure"
    );
}

#[test]
fn a_fenced_failure_never_overwrites_a_newer_job_link_or_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&directory.path().join("FenceClaim"), "FenceClaim").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let mut stale = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let versions = versions_of(&stale);

    // A real production claim: state queued, the deterministic job id, and the
    // attempt number the claim minted.
    let job_id = claim_only_task(&project, &plan);
    let claimed = runtime_task_row(&project, &task_id);
    assert_eq!(claimed.state, "queued");
    assert_eq!(claimed.attempts, 1);

    let applied = orchestrator::record_failure_fenced(
        &project,
        &mut stale,
        &task_id,
        FailureKind::Recoverable,
        "provider stalled",
        &versions,
    )
    .unwrap();

    assert!(!applied, "a newer claim owns the row");
    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row, claimed, "no column of the claimed row may move");
    assert_eq!(row.job_id.as_deref(), Some(job_id.as_str()));
    assert_eq!(row.attempts, 1, "the attempt number is not rewound");
}

#[test]
fn a_fenced_failure_never_clears_a_recorded_approval() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceApproval"), "FenceApproval").unwrap();
    let plan = sample_plan(&project, "review the final 3d asset", TaskCapability::Quality);
    orchestrator::save_plan(&project, &plan).unwrap();
    let task_id = plan.tasks[0].task_id.clone();
    assert_eq!(
        runtime_task_row(&project, &task_id).state,
        "waiting_for_approval"
    );
    let mut stale = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let versions = versions_of(&stale);

    orchestrator::approve_plan_task(&project, &plan.plan_id, &task_id, "reviewer").unwrap();
    let approved = runtime_task_row(&project, &task_id);
    assert_eq!(approved.state, "completed");
    assert_eq!(approved.approved_by.as_deref(), Some("reviewer"));

    let applied = orchestrator::record_failure_fenced(
        &project,
        &mut stale,
        &task_id,
        FailureKind::Permanent,
        "late failure",
        &versions,
    )
    .unwrap();

    assert!(!applied, "the release owns the row now");
    let row = runtime_task_row(&project, &task_id);
    assert_eq!(
        row, approved,
        "an approval, its timestamp and its approver are never erased"
    );
    assert_eq!(row.approved_by.as_deref(), Some("reviewer"));
}

#[test]
fn a_submission_link_never_overwrites_a_task_a_cancellation_owns() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceSubmit"), "FenceSubmit").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let mut claimed = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let observed = orchestrator::TaskVersion::of(claimed.task(&task_id).unwrap());
    let job_id = uuid::Uuid::now_v7().to_string();
    {
        let task = claimed.task_mut(&task_id).unwrap();
        task.state = TaskState::Queued;
        task.job_id = Some(job_id.clone());
        task.started_at_ms = Some(orchestrator::now_ms());
    }
    claimed.recompute_state();
    claimed.updated_at_ms = orchestrator::now_ms();

    // The cancellation commits while the job was being created.
    orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    let cancelled_row = runtime_task_row(&project, &task_id);
    let cancelled_plan = plan_snapshot(&project, &plan.plan_id);

    let error =
        crate::persist_submitted_task(&project, &claimed, claimed.task(&task_id), Some(&observed))
            .unwrap_err();

    assert!(
        error.to_string().contains("changed concurrently"),
        "the refusal names the concurrent transition: {error}"
    );
    assert_eq!(
        runtime_task_row(&project, &task_id),
        cancelled_row,
        "the cancelled row is not rewritten with the submission's claim"
    );
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id),
        cancelled_plan,
        "a refused link does not touch the plan row"
    );
}

#[test]
fn a_submission_link_records_the_claim_when_the_row_did_not_move() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceSubmitOk"), "FenceSubmitOk").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let mut claimed = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let observed = orchestrator::TaskVersion::of(claimed.task(&task_id).unwrap());
    let job_id = uuid::Uuid::now_v7().to_string();
    {
        let task = claimed.task_mut(&task_id).unwrap();
        task.state = TaskState::Queued;
        task.job_id = Some(job_id.clone());
        task.started_at_ms = Some(orchestrator::now_ms());
    }
    claimed.recompute_state();
    claimed.updated_at_ms = orchestrator::now_ms();

    crate::persist_submitted_task(&project, &claimed, claimed.task(&task_id), Some(&observed))
        .unwrap();

    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row.state, "queued");
    assert_eq!(row.job_id.as_deref(), Some(job_id.as_str()));
    assert_eq!(
        plan_snapshot(&project, &plan.plan_id).0,
        "queued",
        "the plan row follows the linked task"
    );
}

#[test]
fn a_stale_submission_failure_never_overwrites_a_cancelled_task() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceFailFirst"), "FenceFailFirst").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let mut stale = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();

    orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    let cancelled_row = runtime_task_row(&project, &task_id);

    crate::fail_first_task(
        &project,
        &mut stale,
        FailureKind::ProviderUnavailable,
        "no provider is configured",
    );

    let row = runtime_task_row(&project, &task_id);
    assert_eq!(
        row, cancelled_row,
        "a stale failure record is logged, never written over the owner"
    );
    assert_eq!(row.state, "cancelled");
}

#[test]
fn a_submission_failure_is_recorded_when_the_row_did_not_move() {
    let directory = tempfile::tempdir().unwrap();
    let project =
        ProjectState::create(&directory.path().join("FenceFailOk"), "FenceFailOk").unwrap();
    let plan = saved_image_plan(&project);
    let task_id = plan.tasks[0].task_id.clone();
    let mut snapshot = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();

    crate::fail_first_task(
        &project,
        &mut snapshot,
        FailureKind::ProviderUnavailable,
        "no provider is configured",
    );

    let row = runtime_task_row(&project, &task_id);
    assert_eq!(row.state, "failed");
    assert_eq!(row.error_kind.as_deref(), Some("provider_unavailable"));
    assert_eq!(
        row.error_detail.as_deref(),
        Some("no provider is configured")
    );
    assert_eq!(plan_snapshot(&project, &plan.plan_id).0, "failed");
}
