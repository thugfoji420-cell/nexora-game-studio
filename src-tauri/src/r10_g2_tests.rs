//! R10-G2 tests: retry executor, failure propagation, canonical error
//! classification and crash/concurrent recovery.
//!
//! Every test uses an isolated temporary project; production databases are
//! never touched. Concurrency is proven with barriers over one shared
//! handle (the in-process driver topology); crash windows are simulated by
//! dropping the project between boundaries and reopening the same path,
//! exactly as a restart would. No sleeps act as proof.
//!
//! Letter mapping rides on the test names (`g2_<area>_…`):
//! a = classification, b = allowlist, s = state machine, auth = eligibility,
//! exec = executor, prop = propagation, conc = concurrency, x = cross-cutting.
use crate::hardware::HardwareSnapshot;
use crate::orchestrator::{
    self, ExecutionPlan, FailureKind, PlanTask, RouteBinding, TaskCapability, TaskState,
};
use crate::project::ProjectState;
use crate::providers::{HealthState, ProviderRegistry};
use rusqlite::OptionalExtension;
use std::sync::{Arc, Barrier};

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "R10-G2").unwrap();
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
        reason: "R10-G2 test binding".into(),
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
    snapshot: HardwareSnapshot,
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
        snapshot: HardwareSnapshot::unknown(),
    }
}

fn down_parts() -> ImageParts {
    let (server, config, _evidence) = crate::image_generation::verified_local_probe_for_tests(None);
    let mut registry = ProviderRegistry::phase6(true).unwrap();
    registry
        .set_local_a1111_state(false, HealthState::Unavailable, Some("test outage".into()))
        .unwrap();
    ImageParts {
        _server: server,
        config,
        registry,
        snapshot: HardwareSnapshot::unknown(),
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

/// Plant a job row with explicit failure evidence, bypassing the worker.
fn plant_job(
    project: &ProjectState,
    job_id: &str,
    status: &str,
    code: Option<&str>,
    message: Option<&str>,
    retryable: bool,
) {
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,progress,error_code,error_message,retryable,cancellation_requested) VALUES (?1,?2,?3,'{}',1,1,1,3,1,0,?4,?5,?6,0)",
                rusqlite::params![
                    job_id,
                    crate::image_generation::IMAGE_JOB_TYPE,
                    status,
                    code,
                    message,
                    retryable as i64
                ],
            )
        })
        .unwrap();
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

/// Link a task to a job row as if the worker had picked it up.
fn link_task(project: &ProjectState, plan_id: &str, task_id: &str, job_id: &str) {
    let mut plan = orchestrator::load_plan(project, plan_id).unwrap().unwrap();
    let task = plan.task_mut(task_id).unwrap();
    task.state = TaskState::Running;
    task.job_id = Some(job_id.into());
    task.attempts = 1;
    save_runtime(project, &mut plan, &[task_id]);
}

fn load_task(project: &ProjectState, plan_id: &str, task_id: &str) -> PlanTask {
    orchestrator::load_plan(project, plan_id)
        .unwrap()
        .unwrap()
        .task(task_id)
        .unwrap()
        .clone()
}

fn job_count(project: &ProjectState) -> i64 {
    project
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get::<_, i64>(0)))
        .unwrap()
}

fn job_status(project: &ProjectState, job_id: &str) -> Option<String> {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT status FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
            .optional()
        })
        .unwrap()
}

// ── A. Canonical classification ────────────────────────────────────────────

#[test]
fn g2_a_structured_codes_map_to_documented_kinds() {
    let cases = [
        (
            "IMAGE_PROVIDER_UNREACHABLE",
            FailureKind::ProviderUnavailable,
        ),
        ("HUNYUAN_UNAVAILABLE", FailureKind::ProviderUnavailable),
        ("IMAGE_PROVIDER_TRANSIENT", FailureKind::ProviderUnavailable),
        ("VIDEO_PROVIDER_TIMEOUT", FailureKind::Timeout),
        ("IMAGE_QUOTA_EXPIRED", FailureKind::ProviderUnavailable),
        ("VIDEO_QUOTA_EXPIRED", FailureKind::ProviderUnavailable),
        ("JOB_INTERRUPTED", FailureKind::Recoverable),
        ("HUNYUAN_ADAPTER_ERROR", FailureKind::Recoverable),
        ("IMAGE_OUTPUT_GATE_REJECTED", FailureKind::Recoverable),
        ("INVALID_JOB_PAYLOAD", FailureKind::InvalidInput),
        ("INVALID_JOB_ID", FailureKind::InvalidInput),
        ("IMAGE_PROMPT_INVALID", FailureKind::InvalidInput),
        ("IMAGE_SUBMISSION_UNKNOWN", FailureKind::Unknown),
        ("REMOTE_STATUS_UNKNOWN", FailureKind::Unknown),
        ("IMAGE_CANCELLATION_FAILED", FailureKind::Unknown),
        ("VIDEO_OUTPUT_MALFORMED", FailureKind::ValidationFailed),
        ("IMAGE_REGISTRATION_FAILED", FailureKind::ValidationFailed),
    ];
    for (code, expected) in cases {
        assert_eq!(
            orchestrator::classify_job_failure(Some(code), Some("unrelated message")),
            expected,
            "code {code}"
        );
    }
}

#[test]
fn g2_a_generic_code_fallbacks_stay_conservative() {
    assert_eq!(
        orchestrator::classify_error_code("SOMETHING_TIMEOUT_MS"),
        Some(FailureKind::Timeout)
    );
    assert_eq!(
        orchestrator::classify_error_code("ENGINE_OFFLINE_NOW"),
        Some(FailureKind::ProviderUnavailable)
    );
    assert_eq!(
        orchestrator::classify_error_code("REQUEST_INVALID_SCHEMA"),
        Some(FailureKind::InvalidInput)
    );
    assert_eq!(orchestrator::classify_error_code("FUTURE_CODE_42"), None);
}

#[test]
fn g2_a_unrecognized_code_is_unknown_not_message_guessed() {
    // Structured evidence exists but names nothing known: honesty beats the
    // message heuristic, which would have guessed `Timeout` here.
    let kind =
        orchestrator::classify_job_failure(Some("FUTURE_CODE_42"), Some("the request timed out"));
    assert_eq!(kind, FailureKind::Unknown);
    assert!(!kind.is_retryable());
}

#[test]
fn g2_a_message_fallback_without_code_preserves_legacy_rules() {
    assert_eq!(
        orchestrator::classify_job_failure(None, Some("connection refused by engine")),
        FailureKind::ProviderUnavailable
    );
    assert_eq!(
        orchestrator::classify_job_failure(None, Some("generation timed out")),
        FailureKind::Timeout
    );
    assert_eq!(
        orchestrator::classify_job_failure(None, Some("prompt is invalid")),
        FailureKind::InvalidInput
    );
    assert_eq!(
        orchestrator::classify_job_failure(None, Some("utterly novel catastrophe")),
        FailureKind::Permanent
    );
}

#[test]
fn g2_a_no_evidence_is_unknown_and_never_retried() {
    let kind = orchestrator::classify_job_failure(None, None);
    assert_eq!(kind, FailureKind::Unknown);
    assert!(!kind.is_retryable());
    assert_eq!(FailureKind::parse("unknown"), Some(FailureKind::Unknown));
    assert!(FailureKind::ALL.contains(&FailureKind::Unknown));
}

// ── B. Retry allowlist ─────────────────────────────────────────────────────

#[test]
fn g2_b_only_documented_kinds_retry() {
    for kind in FailureKind::ALL {
        let retryable = kind.is_retryable();
        let expected = matches!(
            kind,
            FailureKind::ProviderUnavailable | FailureKind::Timeout | FailureKind::Recoverable
        );
        assert_eq!(retryable, expected, "{kind:?}");
    }
}

#[test]
fn g2_b_retry_decision_matches_allowlist_and_budget() {
    let allowed = orchestrator::retry_decision(FailureKind::Timeout, 1, 2);
    assert!(allowed.allowed);
    for kind in FailureKind::ALL {
        if !kind.is_retryable() {
            assert!(
                !orchestrator::retry_decision(kind, 0, 2).allowed,
                "{kind:?}"
            );
        }
    }
    assert!(!orchestrator::retry_decision(FailureKind::Timeout, 2, 2).allowed);
}

// ── S. State machine ───────────────────────────────────────────────────────

#[test]
fn g2_s_code_beats_message_in_sync_observation() {
    let mut task = task_of(&image_plan_for_state(), TaskCapability::Image);
    // The message alone would classify `InvalidInput`; the structured code
    // proves the provider was unreachable.
    let changed = orchestrator::apply_job_status_with_code(
        &mut task,
        "failed",
        Some("IMAGE_PROVIDER_UNREACHABLE"),
        Some("the prompt is invalid, engine gone"),
    );
    assert!(changed);
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error_kind, Some(FailureKind::ProviderUnavailable));
}

fn image_plan_for_state() -> ExecutionPlan {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&dir.path().join("project"), "R10-G2-state").unwrap();
    // Pure state-machine tests need no database rows; the plan is built and
    // returned without saving, and the scratch project is dropped with `dir`.
    orchestrator::build_plan(
        &project.manifest.project_id,
        "a thumbnail for the game",
        &binding(TaskCapability::Image, crate::image_generation::PROVIDER_ID),
        orchestrator::now_ms(),
    )
}

#[test]
fn g2_s_retrying_task_ignores_the_old_failed_observation() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_job(
        &project,
        &job_id,
        "failed",
        Some("VIDEO_PROVIDER_TIMEOUT"),
        Some("provider timed out"),
        true,
    );
    link_task(&project, &plan.plan_id, &image.task_id, &job_id);
    let synced = orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(
        synced.task(&image.task_id).unwrap().state,
        TaskState::Failed
    );
    let authorized = orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
    assert_eq!(authorized, vec![image.task_id.clone()]);
    // The old job row still reports `failed`: a later sync (or a second
    // driver pass before dispatch) must not drag the task back to Failed.
    let again = orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let task = again.task(&image.task_id).unwrap();
    assert_eq!(task.state, TaskState::Retrying);
    assert_eq!(task.error_kind, Some(FailureKind::Timeout));
}

#[test]
fn g2_s_failed_and_cancelled_and_completed_are_terminal_observations() {
    let mut task = task_of(&image_plan_for_state(), TaskCapability::Image);
    task.state = TaskState::Failed;
    task.error_kind = Some(FailureKind::Timeout);
    assert!(!orchestrator::apply_job_status(
        &mut task,
        "completed",
        None
    ));
    assert!(!orchestrator::apply_job_status(&mut task, "running", None));
    assert_eq!(task.state, TaskState::Failed);
    task.state = TaskState::Cancelled;
    assert!(!orchestrator::apply_job_status(
        &mut task,
        "failed",
        Some("x")
    ));
    task.state = TaskState::Completed;
    assert!(!orchestrator::apply_job_status(
        &mut task,
        "failed",
        Some("x")
    ));
}

// ── Auth. Retry eligibility ────────────────────────────────────────────────

/// Fail attempt 1 through the production sync path: link a running task to a
/// planted failed row, then synchronize.
fn fail_first_attempt(
    project: &ProjectState,
    plan: &ExecutionPlan,
    task_id: &str,
    code: Option<&str>,
    message: &str,
    flag: bool,
) -> String {
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, task_id, 1);
    plant_job(project, &job_id, "failed", code, Some(message), flag);
    link_task(project, &plan.plan_id, task_id, &job_id);
    let synced = orchestrator::synchronize_plan(project, &plan.plan_id).unwrap();
    let task = synced.task(task_id).unwrap();
    assert_eq!(task.state, TaskState::Failed, "setup must fail the task");
    job_id
}

#[test]
fn g2_auth_happy_path_authorizes_without_consuming_budget() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    let authorized = orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
    assert_eq!(authorized, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Retrying);
    // Authorization never consumes budget: the claim mints the number later.
    assert_eq!(task.attempts, 1);
    // Failure evidence is preserved for the audit trail.
    assert_eq!(task.error_kind, Some(FailureKind::Timeout));
}

#[test]
fn g2_auth_refuses_nonretryable_kinds() {
    for (code, message, flag) in [
        (Some("IMAGE_PROMPT_INVALID"), "prompt invalid", false),
        (Some("VIDEO_OUTPUT_MALFORMED"), "output malformed", false),
        (Some("IMAGE_SUBMISSION_UNKNOWN"), "may have executed", false),
        (None, "utterly novel catastrophe", false),
    ] {
        let (_dir, project) = project();
        let plan = image_plan(&project);
        let image = task_of(&plan, TaskCapability::Image);
        fail_first_attempt(&project, &plan, &image.task_id, code, message, flag);
        let authorized = orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
        assert!(authorized.is_empty(), "code {code:?}");
        let task = load_task(&project, &plan.plan_id, &image.task_id);
        assert_eq!(task.state, TaskState::Failed);
        assert_eq!(task.attempts, 1);
    }
}

#[test]
fn g2_auth_refuses_spent_budget() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    // Spend the budget out of band: the last attempt also failed.
    let mut plan_mut = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    plan_mut.task_mut(&image.task_id).unwrap().attempts = 2;
    save_runtime(&project, &mut plan_mut, &[&image.task_id]);
    let authorized = orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
    assert!(authorized.is_empty());
}

#[test]
fn g2_auth_worker_flag_false_blocks_even_transient_kinds() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    // The worker verdict wins: a transient-looking code the worker refused
    // to bless must not auto-retry.
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        false,
    );
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.error_kind, Some(FailureKind::Timeout));
    let authorized = orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
    assert!(authorized.is_empty());
}

#[test]
fn g2_auth_refuses_live_and_completed_previous_attempts() {
    for (status, flag) in [("running", false), ("queued", false), ("completed", false)] {
        let (_dir, project) = project();
        let plan = image_plan(&project);
        let image = task_of(&plan, TaskCapability::Image);
        let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
        plant_job(&project, &job_id, status, None, None, flag);
        // Out-of-band inconsistency the driver must not act on: task Failed
        // while its linked job is live or completed.
        let mut plan_mut = orchestrator::load_plan(&project, &plan.plan_id)
            .unwrap()
            .unwrap();
        let task = plan_mut.task_mut(&image.task_id).unwrap();
        task.state = TaskState::Failed;
        task.job_id = Some(job_id);
        task.attempts = 1;
        task.error_kind = Some(FailureKind::Timeout);
        task.error_detail = Some("provider timed out".into());
        save_runtime(&project, &mut plan_mut, &[&image.task_id]);
        let authorized = orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
        assert!(authorized.is_empty(), "status {status}");
        let task = load_task(&project, &plan.plan_id, &image.task_id);
        assert_eq!(task.state, TaskState::Failed);
    }
}

#[test]
fn g2_auth_refuses_missing_linkage_and_cancelled_plans() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    // Failed with no linked job: nothing verifiable to supersede.
    let mut plan_mut = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = plan_mut.task_mut(&image.task_id).unwrap();
    task.state = TaskState::Failed;
    task.attempts = 1;
    task.error_kind = Some(FailureKind::Timeout);
    task.error_detail = Some("provider timed out".into());
    save_runtime(&project, &mut plan_mut, &[&image.task_id]);
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
    // And nothing authorizes on a cancelled plan.
    fail_linkage_then_cancel(&project, &plan, &image.task_id);
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
}

fn fail_linkage_then_cancel(project: &ProjectState, plan: &ExecutionPlan, task_id: &str) {
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, task_id, 1);
    plant_job(
        project,
        &job_id,
        "failed",
        Some("VIDEO_PROVIDER_TIMEOUT"),
        Some("provider timed out"),
        true,
    );
    link_task(project, &plan.plan_id, task_id, &job_id);
    orchestrator::synchronize_plan(project, &plan.plan_id).unwrap();
    orchestrator::authorize_retries(project, &plan.plan_id).unwrap();
    orchestrator::cancel_plan(project, &plan.plan_id).unwrap();
}

#[test]
fn g2_auth_second_call_authorizes_nothing() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    assert_eq!(
        orchestrator::authorize_retries(&project, &plan.plan_id)
            .unwrap()
            .len(),
        1
    );
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
}

// ── Exec. Production retry executor ────────────────────────────────────────

#[test]
fn g2_exec_retry_creates_a_new_canonical_job_and_mints_one_attempt() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let old_id = fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("IMAGE_PROVIDER_UNREACHABLE"),
        "engine stopped answering",
        true,
    );
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.retried, vec![image.task_id.clone()]);
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    let new_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 2);
    assert_eq!(task.job_id.as_deref(), Some(new_id.as_str()));
    assert_ne!(task.job_id.as_deref(), Some(old_id.as_str()));
    // Exactly one attempt minted for one authorization: 1 → 2, never 3.
    assert_eq!(task.attempts, 2);
    assert_eq!(job_status(&project, &old_id).as_deref(), Some("failed"));
    assert!(job_status(&project, &new_id).is_some());
    assert_eq!(job_count(&project), 2);
}

#[test]
fn g2_exec_refusal_rewinds_the_authorization_without_burning_budget() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("IMAGE_PROVIDER_UNREACHABLE"),
        "engine stopped answering",
        true,
    );
    // Restart into a world where creation is refused: the retry claim must
    // rewind instead of burning the attempt it could not spend.
    let down = down_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&down)).unwrap();
    assert_eq!(outcome.retried, vec![image.task_id.clone()]);
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.attempts, 1, "a refused retry spends nothing");
    assert_eq!(job_count(&project), 1, "no job row for a refused creation");
}

#[test]
fn g2_exec_crash_between_authorize_and_dispatch_recovers_cleanly() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    assert_eq!(
        orchestrator::authorize_retries(&project, &plan.plan_id)
            .unwrap()
            .len(),
        1
    );
    drop(project);
    let project = reopen(&dir);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.attempts, 2);
    assert_eq!(job_count(&project), 2);
}

#[test]
fn g2_exec_crash_after_claim_rewinds_and_redispatches_on_the_same_identity() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
    // Crash after the claim committed but before creation: task Queued on
    // the new identity, attempts minted, no job row yet.
    let attempt2 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 2);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE orchestration_tasks SET state='queued', job_id=?1, attempts=2 WHERE task_id=?2",
                rusqlite::params![attempt2, image.task_id],
            )
        })
        .unwrap();
    drop(project);
    let project = reopen(&dir);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    // Triage rewound the orphaned claim, the fresh claim re-minted the same
    // deterministic identity: exactly one row, attempts honest.
    assert_eq!(job_count(&project), 2);
    assert!(job_status(&project, &attempt2).is_some());
    assert_eq!(
        load_task(&project, &plan.plan_id, &image.task_id).attempts,
        2
    );
}

#[test]
fn g2_exec_crash_after_insert_adopts_without_duplicating() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    orchestrator::authorize_retries(&project, &plan.plan_id).unwrap();
    // Crash after the insert but before linkage confirmation: the row exists
    // and the task names it.
    let attempt2 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 2);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE orchestration_tasks SET state='queued', job_id=?1, attempts=2 WHERE task_id=?2",
                rusqlite::params![attempt2, image.task_id],
            )
        })
        .unwrap();
    plant_job(&project, &attempt2, "queued", None, None, false);
    drop(project);
    let project = reopen(&dir);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    // Converged without duplicating: still exactly one row for attempt 2,
    // the task still names it, attempts still honest. A `Queued` task with
    // a live row waits for the worker — the pass correctly dispatches
    // nothing new.
    assert_eq!(job_count(&project), 2);
    assert!(outcome.dispatched.is_empty());
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Queued);
    assert_eq!(task.job_id.as_deref(), Some(attempt2.as_str()));
    assert_eq!(task.attempts, 2);
}

#[test]
fn g2_exec_exhaustion_propagates_honest_terminal_failure() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    let mesh = task_of(&plan, TaskCapability::Mesh);
    // A permanent failure cascades: dependants never execute on missing
    // inputs, the plan reports the truthful cause.
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("IMAGE_PROMPT_INVALID"),
        "prompt invalid",
        false,
    );
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().error_kind,
        Some(FailureKind::UpstreamFailed)
    );
    assert_eq!(
        reloaded.task(&mesh.task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert_eq!(reloaded.state, TaskState::Failed);
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    assert_eq!(job_count(&project), 1, "no retry for permanent failure");
}

#[test]
fn g2_exec_retryable_stays_pending_then_exhausts_deterministically() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("IMAGE_PROVIDER_UNREACHABLE"),
        "engine stopped answering",
        true,
    );
    // While retries remain, dependants wait — they are not cancelled.
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Planned
    );
    // The driver revives the branch and dispatches attempt 2.
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    // Attempt 2 fails too: the budget is now spent, so the failure cascades.
    let attempt2 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 2);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='failed', error_code='IMAGE_PROVIDER_UNREACHABLE', error_message='still down', retryable=1 WHERE job_id=?1",
                rusqlite::params![attempt2],
            )
        })
        .unwrap();
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let image_task = reloaded.task(&image.task_id).unwrap();
    assert_eq!(image_task.state, TaskState::Failed);
    assert_eq!(image_task.attempts, 2);
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
}

// ── Prop. Failure propagation ──────────────────────────────────────────────

#[test]
fn g2_prop_cancelled_parent_never_dispatches_dependants() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    let mesh = task_of(&plan, TaskCapability::Mesh);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("IMAGE_CANCELLATION_FAILED"),
        "provider refused the cancel request",
        false,
    );
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().error_kind,
        Some(FailureKind::UpstreamFailed)
    );
    assert_eq!(
        reloaded.task(&mesh.task_id).unwrap().error_kind,
        Some(FailureKind::UpstreamFailed)
    );
    assert!(reloaded
        .next_ready()
        .iter()
        .all(|task| task.task_id != model.task_id && task.task_id != mesh.task_id));
}

#[test]
fn g2_prop_independent_tasks_still_dispatch_after_a_sibling_fails() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let first = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &first.task_id,
        Some("IMAGE_PROMPT_INVALID"),
        "prompt invalid",
        false,
    );
    // An independent sibling with no dependencies stays schedulable and
    // dispatches while the failed branch stays terminal.
    let mut plan_mut = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let mut sibling = first.clone();
    sibling.task_id = format!("{}-sibling", first.task_id);
    sibling.position = 1;
    sibling.state = TaskState::Planned;
    sibling.job_id = None;
    sibling.attempts = 0;
    sibling.error_kind = None;
    sibling.error_detail = None;
    sibling.depends_on = Vec::new();
    plan_mut.tasks.push(sibling.clone());
    plan_mut.recompute_state();
    orchestrator::save_plan(&project, &plan_mut).unwrap();
    assert!(plan_mut
        .next_ready()
        .iter()
        .any(|task| task.task_id == sibling.task_id));
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert_eq!(outcome.dispatched, vec![sibling.task_id]);
    let failed = load_task(&project, &plan.plan_id, &first.task_id);
    assert_eq!(failed.state, TaskState::Failed);
}

#[test]
fn g2_prop_completed_tasks_and_assets_are_never_rewound() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    // Complete the image leg through the production sync path.
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_job(&project, &job_id, "completed", None, None, false);
    link_task(&project, &plan.plan_id, &image.task_id, &job_id);
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    // Fail the model leg permanently: the completed image must survive, and
    // the completed image must never become retry-eligible.
    let model_job = orchestrator::task_attempt_job_id(&plan.plan_id, &model.task_id, 1);
    plant_job(
        &project,
        &model_job,
        "failed",
        Some("INVALID_JOB_PAYLOAD"),
        Some("payload invalid"),
        false,
    );
    link_task(&project, &plan.plan_id, &model.task_id, &model_job);
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&image.task_id).unwrap().state,
        TaskState::Completed
    );
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Failed
    );
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
}

#[test]
fn g2_prop_parent_recovery_rescinds_upstream_cancellation() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    let mesh = task_of(&plan, TaskCapability::Mesh);
    // Legacy cascade: image completed, but the model was cancelled upstream
    // of an older failure and the mesh waits behind it.
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_job(&project, &job_id, "completed", None, None, false);
    link_task(&project, &plan.plan_id, &image.task_id, &job_id);
    let mut plan_mut = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    for task_id in [&model.task_id, &mesh.task_id] {
        let task = plan_mut.task_mut(task_id).unwrap();
        task.state = TaskState::Cancelled;
        task.error_kind = Some(FailureKind::UpstreamFailed);
        task.error_detail = Some("an upstream task did not complete".into());
    }
    save_runtime(&project, &mut plan_mut, &[&model.task_id, &mesh.task_id]);
    // The image completion is observed: the model becomes pending again
    // (all its dependencies are completed), while the mesh still waits
    // behind the non-completed model.
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Planned
    );
    assert_eq!(reloaded.task(&model.task_id).unwrap().error_kind, None);
    assert_eq!(
        reloaded.task(&mesh.task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert!(reloaded
        .next_ready()
        .iter()
        .any(|task| task.task_id == model.task_id));
}

#[test]
fn g2_prop_recovery_converges_when_completion_predates_cancellation() {
    let (_dir, project) = project();
    let plan = chain_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    // The image leg completes and the completion is observed first…
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_job(&project, &job_id, "completed", None, None, false);
    link_task(&project, &plan.plan_id, &image.task_id, &job_id);
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    // …then a legacy cascade row appears out of band. A later sync with
    // nothing new observed must still rescind it: recovery cannot depend
    // on witnessing the completion itself.
    let mut plan_mut = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = plan_mut.task_mut(&model.task_id).unwrap();
    task.state = TaskState::Cancelled;
    task.error_kind = Some(FailureKind::UpstreamFailed);
    task.error_detail = Some("an upstream task did not complete".into());
    save_runtime(&project, &mut plan_mut, &[&model.task_id]);
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.task(&model.task_id).unwrap().state, TaskState::Planned);
}

// ── Cancel / approve interplay ─────────────────────────────────────────────

#[test]
fn g2_x_cancel_during_retry_cancels_and_lists_live_work() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    assert_eq!(
        orchestrator::authorize_retries(&project, &plan.plan_id)
            .unwrap()
            .len(),
        1
    );
    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(
        cancelled.task(&image.task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert!(
        live.is_empty(),
        "no live job exists for an authorized retry"
    );
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Cancelled);
    // Cancellation clears stale failure evidence and blocks authorization.
    assert_eq!(task.error_kind, None);
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    assert_eq!(job_count(&project), 1);
}

#[test]
fn g2_x_completed_tasks_never_retry_even_with_budget() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let job_id = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 1);
    plant_job(&project, &job_id, "completed", None, None, false);
    link_task(&project, &plan.plan_id, &image.task_id, &job_id);
    orchestrator::synchronize_plan(&project, &plan.plan_id).unwrap();
    let task = load_task(&project, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Completed);
    assert!(orchestrator::authorize_retries(&project, &plan.plan_id)
        .unwrap()
        .is_empty());
    let parts = image_parts();
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &image_ctx(&parts)).unwrap();
    assert!(outcome.dispatched.is_empty());
    assert_eq!(job_count(&project), 1);
}

// ── Conc. Single-winner retry ──────────────────────────────────────────────

#[test]
fn g2_conc_concurrent_authorize_has_exactly_one_winner() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("VIDEO_PROVIDER_TIMEOUT"),
        "provider timed out",
        true,
    );
    let shared = Arc::new(project);
    let barrier = Arc::new(Barrier::new(8));
    let total: usize = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let shared = Arc::clone(&shared);
            let barrier = Arc::clone(&barrier);
            let plan_id = plan.plan_id.clone();
            handles.push(scope.spawn(move || {
                barrier.wait();
                orchestrator::authorize_retries(&shared, &plan_id)
                    .unwrap()
                    .len()
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(total, 1, "exactly one authorization across 8 racers");
    let task = load_task(&shared, &plan.plan_id, &image.task_id);
    assert_eq!(task.state, TaskState::Retrying);
    assert_eq!(task.attempts, 1, "losers must not consume budget");
}

#[test]
fn g2_conc_concurrent_advance_creates_exactly_one_retry_job() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    fail_first_attempt(
        &project,
        &plan,
        &image.task_id,
        Some("IMAGE_PROVIDER_UNREACHABLE"),
        "engine stopped answering",
        true,
    );
    let shared = Arc::new(project);
    let attempt2 = orchestrator::task_attempt_job_id(&plan.plan_id, &image.task_id, 2);
    // Race rounds: every interleave must keep the immediate invariants, and
    // one single-threaded follow-up pass must converge fully. A loser may
    // transiently reset the winner's in-flight claim (the reset cannot tell
    // a live creation from a dead owner's orphan without a time oracle, so
    // G2 deliberately avoids one); convergence is burn-free and duplicate-
    // free instead of instant.
    for _ in 0..3 {
        let barrier = Arc::new(Barrier::new(2));
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let shared = Arc::clone(&shared);
                let barrier = Arc::clone(&barrier);
                let (plan_id, task_id) = (plan.plan_id.clone(), image.task_id.clone());
                scope.spawn(move || {
                    let parts = image_parts();
                    let ctx = image_ctx(&parts);
                    barrier.wait();
                    let outcome = orchestrator::advance_plan(&shared, &plan_id, &ctx).unwrap();
                    // Whatever each pass reports, it must never claim a
                    // failure: terminal failure here would mean a duplicated
                    // or corrupt retry, not a second honest attempt.
                    assert!(
                        !outcome.dispatched.is_empty()
                            || !outcome.deferred.is_empty()
                            || !outcome.retried.is_empty()
                            || outcome.plan_state != "failed",
                        "pass for {task_id} must not terminally fail the branch"
                    );
                });
            }
        });
        // Immediate invariants, true in every interleave: exactly one
        // canonical row for attempt 2 (a twin insert conflicts and adopts),
        // and the budget is never overspent.
        let rows: i64 = shared
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                    rusqlite::params![attempt2],
                    |row| row.get::<_, i64>(0),
                )
            })
            .unwrap();
        assert_eq!(rows, 1);
        let task = load_task(&shared, &plan.plan_id, &image.task_id);
        assert!(task.attempts <= 2, "budget overspent: {}", task.attempts);
    }
    // One quiet pass converges: the task names attempt 2 with attempts
    // minted exactly once and still exactly one row.
    let parts = image_parts();
    orchestrator::advance_plan(&shared, &plan.plan_id, &image_ctx(&parts)).unwrap();
    let rows: i64 = shared
        .with_db(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                rusqlite::params![attempt2],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap();
    assert_eq!(rows, 1);
    let task = load_task(&shared, &plan.plan_id, &image.task_id);
    assert_eq!(task.attempts, 2);
    assert_eq!(task.job_id.as_deref(), Some(attempt2.as_str()));
}
