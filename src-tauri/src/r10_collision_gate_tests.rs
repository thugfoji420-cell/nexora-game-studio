//! Post-G2 collision gate: deterministic identity is NOT ownership.
//!
//! The jobs table persists no plan/task identity (the id is a one-way
//! hash), so same-id adoption must verify: task linkage intact, id
//! re-derives from the persisted attempt, job type compatible, payload
//! semantically matching this dispatch's inputs. Every test uses an
//! isolated temporary project; production databases are never touched.
use crate::orchestrator::{self, ExecutionPlan, PlanTask, RouteBinding, TaskCapability, TaskState};
use crate::project::ProjectState;
use crate::providers::{HealthState, ProviderRegistry};
use rusqlite::OptionalExtension;
use std::sync::{Arc, Barrier};

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "R10-GATE").unwrap();
    (dir, state)
}

fn reopen(dir: &tempfile::TempDir) -> ProjectState {
    ProjectState::open(&dir.path().join("project")).unwrap()
}

fn binding(capability: TaskCapability, provider_id: &str) -> RouteBinding {
    RouteBinding {
        capability,
        provider_id: Some(provider_id.into()),
        model: None,
        basis: crate::orchestrator::BindingBasis::FactoryMethod,
        reason: "gate test binding".into(),
        alternatives: vec![],
        decision_authority: orchestrator::DECISION_AUTHORITY.into(),
        readiness: None,
    }
}

fn image_plan(project: &ProjectState) -> ExecutionPlan {
    let plan = orchestrator::build_plan(
        &project.manifest.project_id,
        "a thumbnail for the game",
        &binding(TaskCapability::Image, crate::image_generation::PROVIDER_ID),
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(project, &plan).unwrap();
    plan
}

fn chain_plan(project: &ProjectState) -> ExecutionPlan {
    let plan = orchestrator::build_plan(
        &project.manifest.project_id,
        "create a 3d model from this concept image",
        &binding(
            TaskCapability::Model3d,
            crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
        ),
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(project, &plan).unwrap();
    plan
}

fn task_of(plan: &ExecutionPlan, capability: TaskCapability) -> PlanTask {
    plan.tasks
        .iter()
        .find(|task| task.capability == capability)
        .unwrap_or_else(|| panic!("plan has no {capability:?} task"))
        .clone()
}

struct ImageParts {
    _server: test_support::MockHttpServer,
    config: crate::image_generation::ImageProviderConfig,
    registry: ProviderRegistry,
    snapshot: crate::hardware::HardwareSnapshot,
}

fn image_parts() -> ImageParts {
    let (server, config, _evidence) = crate::image_generation::verified_local_probe_for_tests(None);
    let mut registry = ProviderRegistry::phase6(true).unwrap();
    registry
        .set_local_a1111_state(true, HealthState::Healthy, None)
        .unwrap();
    ImageParts {
        _server: server,
        config,
        registry,
        snapshot: crate::hardware::HardwareSnapshot::unknown(),
    }
}

fn image_ctx(parts: &ImageParts) -> orchestrator::DispatchContext<'_> {
    orchestrator::DispatchContext {
        registry: &parts.registry,
        snapshot: &parts.snapshot,
        image_config: &parts.config,
        blender_manual_executable: None,
    }
}

fn load_task(project: &ProjectState, plan_id: &str, task_id: &str) -> PlanTask {
    orchestrator::load_plan(project, plan_id)
        .unwrap()
        .unwrap()
        .task(task_id)
        .unwrap()
        .clone()
}

fn row_fields(project: &ProjectState, job_id: &str) -> Option<(String, String, String, i64)> {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT job_type, status, payload_json, attempt_count FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
        })
        .unwrap()
}

fn row_count(project: &ProjectState, job_id: &str) -> i64 {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap()
}

/// Dispatch attempt 1 for real, then return its persisted payload: the
/// reference a legitimate twin row must carry (same inputs, same payload).
fn real_attempt_payload(project: &ProjectState, plan_id: &str, task_id: &str) -> String {
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(project, plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![task_id.to_string()]);
    let job_id = orchestrator::task_attempt_job_id(plan_id, task_id, 1);
    row_fields(project, &job_id)
        .unwrap_or_else(|| panic!("attempt 1 row missing"))
        .2
}

/// Persist out-of-band runtime changes through the row-level writer, then
/// refresh the plan row. A fixture must not rely on `save_plan` writing
/// state: that is the stale-snapshot hazard F3 removes.
fn save_runtime(project: &ProjectState, plan: &mut ExecutionPlan, task_ids: &[&str]) {
    for task_id in task_ids {
        let task = plan.task(task_id).unwrap().clone();
        orchestrator::save_task(project, &task).unwrap();
    }
    plan.recompute_state();
    plan.updated_at_ms = orchestrator::now_ms();
    orchestrator::save_plan(project, plan).unwrap();
}

/// Reset a task to the pre-claim state while leaving rows alone, simulating
/// a crash before (or a reset interleaved with) creation.
fn unlink_task(project: &ProjectState, plan_id: &str, task_id: &str, attempts: u32) {
    let mut plan = orchestrator::load_plan(project, plan_id).unwrap().unwrap();
    let task = plan.task_mut(task_id).unwrap();
    task.state = TaskState::Planned;
    task.job_id = None;
    task.attempts = attempts;
    save_runtime(project, &mut plan, &[task_id]);
}

fn plant_row(
    project: &ProjectState,
    job_id: &str,
    job_type: &str,
    status: &str,
    payload: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
    retryable: bool,
) {
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,progress,error_code,error_message,retryable,cancellation_requested) VALUES (?1,?2,?3,?4,1,1,1,3,0,0,?5,?6,?7,0)",
                rusqlite::params![job_id, job_type, status, payload, error_code, error_message, retryable as i64],
            )
        })
        .unwrap();
}

fn mutate_json(payload: &str, pointer: &str, value: serde_json::Value) -> String {
    let mut parsed: serde_json::Value = serde_json::from_str(payload).unwrap();
    let target = pointer
        .split('/')
        .filter(|part| !part.is_empty())
        .fold(Some(&mut parsed), |node, part| {
            node.and_then(|node| node.get_mut(part))
        })
        .unwrap_or_else(|| panic!("pointer {pointer} missing"));
    *target = value;
    serde_json::to_string(&parsed).unwrap()
}

// ── A. Legitimate twin adoption ────────────────────────────────────────────

#[test]
fn gate_twin_matching_payload_adopts_without_duplicating() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let payload = real_attempt_payload(&project, &plan.plan_id, &image.task_id);
    // A twin won the same logical attempt in another process: the row
    // exists with the identical payload while this task never claimed.
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET payload_json=?1 WHERE job_id=?2",
                rusqlite::params![payload, det1],
            )
        })
        .unwrap();
    let before = row_fields(&project, &det1).unwrap();
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Queued);
    assert_eq!(task.job_id.as_deref(), Some(det1.as_str()));
    assert_eq!(task.attempts, 1, "twin adoption mints no second attempt");
    assert_eq!(row_count(&project, &det1), 1);
    assert_eq!(
        row_fields(&project, &det1).unwrap(),
        before,
        "adopted row is never mutated"
    );
}

// ── B/C/D/E/F/I. Foreign and incompatible rows fail closed ────────────────

#[test]
fn gate_squatter_empty_payload_fails_permanent_and_leaves_row() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_row(
        &project,
        &det1,
        crate::image_generation::IMAGE_JOB_TYPE,
        "queued",
        "{}",
        None,
        None,
        false,
    );
    let before = row_fields(&project, &det1).unwrap();
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error_kind, Some(orchestrator::FailureKind::Permanent));
    assert_eq!(
        task.attempts, 1,
        "foreign collision consumes no extra attempt"
    );
    assert_eq!(row_count(&project, &det1), 1);
    assert_eq!(
        row_fields(&project, &det1).unwrap(),
        before,
        "foreign row is never mutated"
    );
}

#[test]
fn gate_incompatible_job_type_fails_closed() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let payload = real_attempt_payload(&project, &plan.plan_id, &image.task_id);
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET job_type='hunyuan.generate', payload_json=?1 WHERE job_id=?2",
                rusqlite::params![payload, det1],
            )
        })
        .unwrap();
    let before = row_fields(&project, &det1).unwrap();
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(
        row_fields(&project, &det1).unwrap(),
        before,
        "incompatible row is never mutated"
    );
}

#[test]
fn gate_wrong_provider_in_payload_fails_closed() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let payload = real_attempt_payload(&project, &plan.plan_id, &image.task_id);
    let forged = mutate_json(&payload, "/providerId", serde_json::json!("cloud.gemini"));
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET payload_json=?1 WHERE job_id=?2",
                rusqlite::params![forged, det1],
            )
        })
        .unwrap();
    let before = row_fields(&project, &det1).unwrap();
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error_kind, Some(orchestrator::FailureKind::Permanent));
    assert_eq!(
        row_fields(&project, &det1).unwrap(),
        before,
        "forged row is never mutated"
    );
}

#[test]
fn gate_wrong_prompt_in_payload_fails_closed() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let payload = real_attempt_payload(&project, &plan.plan_id, &image.task_id);
    let forged = mutate_json(
        &payload,
        "/request/prompt",
        serde_json::json!("a different game entirely"),
    );
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET payload_json=?1 WHERE job_id=?2",
                rusqlite::params![forged, det1],
            )
        })
        .unwrap();
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error_kind, Some(orchestrator::FailureKind::Permanent));
}

#[test]
fn gate_malformed_payload_fails_closed() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_row(
        &project,
        &det1,
        crate::image_generation::IMAGE_JOB_TYPE,
        "queued",
        "not-json{{{",
        None,
        None,
        false,
    );
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(
        row_fields(&project, &det1).unwrap().1,
        "queued",
        "malformed row keeps its status"
    );
}

// ── G. Lifecycle states with verified payloads ─────────────────────────────

fn adopt_from_status(
    status: &str,
) -> (
    tempfile::TempDir,
    ProjectState,
    ExecutionPlan,
    PlanTask,
    String,
) {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let payload = real_attempt_payload(&project, &plan.plan_id, &image.task_id);
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET payload_json=?1, status=?2 WHERE job_id=?3",
                rusqlite::params![payload, status, det1],
            )
        })
        .unwrap();
    (dir, project, plan, image, det1)
}

#[test]
fn gate_verified_row_in_queued_or_running_state_adopts() {
    for status in ["queued", "running"] {
        let (_dir, project, plan, image, det1) = adopt_from_status(status);
        let parts = image_parts();
        let outcome =
            orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
        assert_eq!(
            outcome.dispatched,
            vec![image.task_id.clone()],
            "status {status}"
        );
        let task = load_task(&project, &plan.plan_id, &image.task_id);
        assert_eq!(task.job_id.as_deref(), Some(det1.as_str()));
        assert_eq!(task.attempts, 1);
        assert_eq!(row_count(&project, &det1), 1);
    }
}

#[test]
fn gate_verified_completed_row_completes_without_reexecution() {
    let (_dir, project, plan, image, det1) = adopt_from_status("completed");
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.attempts, 1);
    assert_eq!(row_count(&project, &det1), 1, "no duplicate execution");
}

#[test]
fn gate_verified_failed_row_fails_honestly_then_retries() {
    let (_dir, project, plan, image, det1) = adopt_from_status("failed");
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET error_code='IMAGE_PROVIDER_UNREACHABLE', error_message='engine stopped answering', retryable=1 WHERE job_id=?1",
                rusqlite::params![det1],
            )
        })
        .unwrap();
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    // Adoption reports the first dispatch; the same pass then observes the
    // failure, keeps dependants honest, authorizes a real retry, and
    // dispatches it — both dispatches are the same task, two attempts.
    assert_eq!(
        outcome.dispatched,
        vec![image.task_id.clone(), image.task_id.clone()]
    );
    let det2 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 2);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.job_id.as_deref(), Some(det2.as_str()));
    assert_eq!(task.attempts, 2);
    assert_eq!(row_count(&project, &det1), 1);
    assert_eq!(row_count(&project, &det2), 1);
}

#[test]
fn gate_verified_cancelled_row_cancels_honestly() {
    let (_dir, project, plan, image, det1) = adopt_from_status("cancelled");
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(row_count(&project, &det1), 1);
}

// ── C. Foreign project isolation ───────────────────────────────────────────

#[test]
fn gate_same_id_in_another_project_file_does_not_interfere() {
    let (_dir_a, project_a) = project();
    let plan_a = image_plan(&project_a);
    let image_a = task_of(&plan_a, TaskCapability::Image);
    let det_a = orchestrator::task_attempt_job_id(&plan_a.plan_id, &image_a.task_id, 1);
    let (_dir_b, project_b) = project();
    plant_row(
        &project_b,
        &det_a,
        crate::image_generation::IMAGE_JOB_TYPE,
        "queued",
        "{}",
        None,
        None,
        false,
    );
    let parts = image_parts();
    let outcome =
        orchestrator::advance_plan(&project_a, &plan_a.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image_a.task_id.clone()]);
    let task = load_task(&project_a, &plan_a.plan_id, &image_a.task_id);
    assert_eq!(task.attempts, 1);
    assert_eq!(row_count(&project_a, &det_a), 1);
    assert_eq!(row_count(&project_b, &det_a), 1, "project B row untouched");
}

// ── H/L. Stale linkage and restart convergence ─────────────────────────────

#[test]
fn gate_orphan_row_after_reset_reclaims_and_adopts() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let payload = real_attempt_payload(&project, &plan.plan_id, &image.task_id);
    // Crash after the twin's insert with this task's claim already reset:
    // Planned, unlinked, budget rewound — the row is orphaned but valid.
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET payload_json=?1 WHERE job_id=?2",
                rusqlite::params![payload, det1],
            )
        })
        .unwrap();
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    drop(project);
    let project = reopen(&dir);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.job_id.as_deref(), Some(det1.as_str()));
    assert_eq!(task.attempts, 1);
    assert_eq!(row_count(&project, &det1), 1);
}

#[test]
fn gate_failed_collision_stays_failed_across_restart() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_row(
        &project,
        &det1,
        crate::image_generation::IMAGE_JOB_TYPE,
        "queued",
        "{}",
        None,
        None,
        false,
    );
    let parts = image_parts();
    orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    let failed_before = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(failed_before.state, TaskState::Failed);
    drop(project);
    let project = reopen(&dir);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.attempts, 1, "restart never rewinds a failed collision");
    assert_eq!(row_count(&project, &det1), 1);
}

// ── J. Foreign output ownership ────────────────────────────────────────────

#[test]
fn gate_completed_row_with_foreign_owned_output_does_not_expose_it() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    // A verified completed row, but its provenance points at an asset owned
    // by another project: the task completes, yet the dependent leg must
    // not resolve (or execute on) foreign output.
    plant_row(
        &project,
        &det1,
        crate::image_generation::IMAGE_JOB_TYPE,
        "completed",
        &real_image_payload_for(&project, &plan, &image),
        None,
        None,
        false,
    );
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status) VALUES ('foreign-asset','someone-else','x.png','/tmp/x.png',1,'abc',1,'ready')",
                [],
            )?;
            db.execute(
                "INSERT INTO asset_provenance (asset_id,source_type,provider_id,provider_version,prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES ('foreign-asset','generated','local.a1111','1','fixture',7,1,'{}',?1,2)",
                rusqlite::params![det1],
            )
        })
        .unwrap();
    // Link the image task to the completed row, then drive the pass.
    let mut loaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = loaded.task_mut(&image.task_id).unwrap();
    task.state = TaskState::Running;
    task.job_id = Some(det1.clone());
    task.attempts = 1;
    save_runtime(&project, &mut loaded, &[&image.task_id]);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&image.task_id).unwrap().state,
        TaskState::Completed
    );
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Planned,
        "foreign-owned output never unlocks the dependent leg"
    );
    assert!(outcome.dispatched.is_empty());
}

fn real_image_payload_for(
    project: &ProjectState,
    plan: &ExecutionPlan,
    image: &PlanTask,
) -> String {
    // Build the payload the canonical path would persist for THESE inputs
    // by dispatching a throwaway plan with the same goal, then copy it.
    // The prompt is the plan goal, so the scratch plan must share it —
    // otherwise the payload would (correctly) fail verification.
    let scratch = orchestrator::build_plan(
        &project.manifest.project_id,
        &plan.goal,
        &binding(TaskCapability::Image, crate::image_generation::PROVIDER_ID),
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(project, &scratch).unwrap();
    let scratch_task = task_of(&scratch, TaskCapability::Image);
    let payload = real_attempt_payload(project, &scratch.plan_id, &scratch_task.task_id);
    let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(
        parsed
            .get("request")
            .and_then(|request| request.get("prompt"))
            .and_then(serde_json::Value::as_str),
        Some(plan.goal.as_str())
    );
    let _ = image;
    payload
}

/// A provider run already started from the surviving row while this task's
/// claim was reset: reclaiming must observe the live execution, never
/// start a second one and never lose the linkage.
#[test]
fn gate_live_row_reclaimed_after_claim_reset_no_second_execution() {
    let (_dir, project, plan, image, det1) = adopt_from_status("running");
    // Simulate the reset winning the race with the live claim: the task is
    // back to Planned with budget rewound, but the provider is running.
    unlink_task(&project, &plan.plan_id, &image.task_id, 0);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    // The pass adopts, then sync truthfully observes the live row: the
    // task tracks the running execution instead of duplicating it.
    assert_eq!(task.state, TaskState::Running);
    assert_eq!(task.job_id.as_deref(), Some(det1.as_str()));
    assert_eq!(task.attempts, 1);
    assert_eq!(
        row_count(&project, &det1),
        1,
        "no second provider execution"
    );
    assert_eq!(
        row_fields(&project, &det1).unwrap().1,
        "running",
        "live execution is never disturbed"
    );
}

// ── Concurrency: twin race still converges under verification ──────────────

#[test]
fn gate_concurrent_twin_dispatch_single_row_and_honest_attempts() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let det1 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    let shared = Arc::new(project);
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let shared = Arc::clone(&shared);
            let barrier = Arc::clone(&barrier);
            let plan_id = plan.plan_id.clone();
            scope.spawn(move || {
                let parts = image_parts();
                let ctx = image_ctx(&parts);
                barrier.wait();
                let _ = orchestrator::advance_plan(&shared, &plan_id, &ctx).unwrap();
            });
        }
    });
    assert_eq!(row_count(&shared, &det1), 1, "exactly one canonical row");
    let task = load_task(&shared, &plan.plan_id, &image.task_id);
    assert!(task.attempts <= 1, "budget respected: {}", task.attempts);
    // One quiet pass converges fully when a race left the claim reset.
    let parts = image_parts();
    orchestrator::advance_plan(&shared, &plan.plan_id, &image_ctx(&parts)).unwrap();
    let task = load_task(&shared, &plan.plan_id, &image.task_id);
    assert_eq!(task.attempts, 1);
    assert_eq!(task.job_id.as_deref(), Some(det1.as_str()));
    assert_eq!(row_count(&shared, &det1), 1);
}
