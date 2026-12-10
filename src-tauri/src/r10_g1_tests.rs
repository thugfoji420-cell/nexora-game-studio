//! R10-G1 tests: durable plan execution loop, crash-safe linkage, restart
//! recovery, approval/cancellation foundation, bounded busy handling.
//!
//! Every test uses an isolated temporary project; production databases are
//! never touched. Concurrency is proven with barriers and separate project
//! handles (never arbitrary sleeps); crash windows are simulated by dropping
//! the project between the claim, insert and confirm boundaries and
//! reopening the same path, exactly as a restart would.
//!
//! Letter mapping to the G1 task order rides on the test names (`g1_d_…`).
use crate::hardware::{Confidence, GpuSnapshot, HardwareSnapshot};
use crate::jobs;
use crate::orchestrator::{
    self, BindingBasis, ExecutionPlan, PlanTask, RouteBinding, TaskCapability, TaskClaim, TaskState,
};
use crate::project::ProjectState;
use crate::providers::{HealthState, ProviderRegistry};
use rusqlite::OptionalExtension;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Barrier,
};
use std::time::{Duration, Instant};

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "R10-G1").unwrap();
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
        basis: BindingBasis::FactoryMethod,
        reason: "R10-G1 test binding".into(),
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

fn model3d_plan(project: &ProjectState) -> ExecutionPlan {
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

fn quality_plan(project: &ProjectState) -> ExecutionPlan {
    let plan = orchestrator::build_plan(
        &project.manifest.project_id,
        "review gate",
        &binding(TaskCapability::Quality, "test.manual"),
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

/// Parts for an image dispatch that never touches the network: the mock
/// probe server plus its matching config/evidence, a healthy local registry
/// and an unknown hardware snapshot (image creation gates on evidence and
/// registry fit, not on VRAM).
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

fn image_ctx(parts: &ImageParts) -> orchestrator::DispatchContext<'_> {
    orchestrator::DispatchContext {
        registry: &parts.registry,
        snapshot: &parts.snapshot,
        image_config: &parts.config,
        blender_manual_executable: None,
    }
}

fn count_jobs(project: &ProjectState) -> i64 {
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
                |row| row.get::<_, String>(0),
            )
            .optional()
        })
        .unwrap()
}

// ── D: deterministic identity ─────────────────────────────────────────────

#[test]
fn g1_d_det_id_is_stable_versioned_and_accepted() {
    let first = orchestrator::task_attempt_job_id("plan", "task", 1);
    let second = orchestrator::task_attempt_job_id("plan", "task", 1);
    assert_eq!(first, second, "same coordinates must give the same id");
    let parsed = uuid::Uuid::parse_str(&first).unwrap();
    assert_eq!(parsed.get_version(), Some(uuid::Version::Random));
    assert_eq!(
        first,
        first.to_ascii_lowercase(),
        "must be canonical lowercase"
    );
    // Accepted by the same insert path the driver uses.
    let (_dir, project) = project();
    let job = jobs::insert_job_with_id(
        &project,
        &parsed,
        crate::image_generation::IMAGE_JOB_TYPE,
        "{}".into(),
        2,
    )
    .unwrap();
    assert_eq!(job.job_id, first);
}

#[test]
fn g1_e_attempts_and_tasks_have_distinct_ids() {
    let a1 = orchestrator::task_attempt_job_id("plan", "task", 1);
    let a2 = orchestrator::task_attempt_job_id("plan", "task", 2);
    let other_task = orchestrator::task_attempt_job_id("plan", "other", 1);
    let other_plan = orchestrator::task_attempt_job_id("plan-2", "task", 1);
    assert_ne!(a1, a2, "retry must not reuse a terminal job identity");
    assert_ne!(a1, other_task, "tasks must not share a logical identity");
    assert_ne!(a1, other_plan, "plans must not share a logical identity");
}

// ── A/B: concurrent claims ────────────────────────────────────────────────

#[test]
fn g1_a_concurrent_drivers_elect_exactly_one_winner() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    drop(project);
    let path = dir.path().join("project");

    // One shared handle (the in-process driver topology): the with_db mutex
    // serializes the claim transactions; the conditional UPDATE still
    // decides exactly one winner.
    let shared = Arc::new(ProjectState::open(&path).unwrap());
    let barrier = Arc::new(Barrier::new(8));
    let outcomes: Vec<TaskClaim> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let shared = Arc::clone(&shared);
            let barrier = Arc::clone(&barrier);
            let (task_id, plan_id) = (task.task_id.clone(), plan.plan_id.clone());
            handles.push(scope.spawn(move || {
                barrier.wait();
                orchestrator::claim_task_for_dispatch(&shared, &task_id, &plan_id, None).unwrap()
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let won: Vec<_> = outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            TaskClaim::Won { job_id, attempt } => Some((job_id, attempt)),
            _ => None,
        })
        .collect();
    assert_eq!(
        won.len(),
        1,
        "exactly one driver may win the claim: {outcomes:?}"
    );
    assert_eq!(*won[0].1, 1, "the first claim is attempt 1");
    for outcome in &outcomes {
        match outcome {
            TaskClaim::Won { .. } => {}
            TaskClaim::AlreadyLinked { job_id } => assert_eq!(job_id, won[0].0),
            TaskClaim::Ineligible { .. } => {}
        }
    }
    assert_eq!(count_jobs(&shared), 0, "claiming creates no job rows");
    let reloaded = orchestrator::load_plan(&shared, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.task(&task.task_id).unwrap().attempts, 1);
}

#[test]
fn g1_b_second_instance_cannot_open_and_adopts_after_handover() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);

    // The project file lock excludes a second live instance: cross-process
    // safety is enforced before SQLite is even reached.
    let path = dir.path().join("project");
    let second = ProjectState::open(&path);
    assert!(
        second.is_err(),
        "a second live handle must be refused while the first holds the lock"
    );
    drop(second);

    let claim = orchestrator::claim_task_for_dispatch(&project, &task.task_id, &plan.plan_id, None)
        .unwrap();
    let linked = match claim {
        TaskClaim::Won { job_id, .. } => job_id,
        other => panic!("first claim must win, got {other:?}"),
    };
    drop(project);

    // After handover (restart), the new handle sees the linkage and adopts
    // it instead of creating a second job.
    let restarted = reopen(&dir);
    let again =
        orchestrator::claim_task_for_dispatch(&restarted, &task.task_id, &plan.plan_id, None)
            .unwrap();
    assert_eq!(
        again,
        TaskClaim::AlreadyLinked { job_id: linked },
        "restart must adopt, never re-claim"
    );
    assert_eq!(count_jobs(&restarted), 0);
}

// ── TX1 edge cases ─────────────────────────────────────────────────────────

#[test]
fn g1_c_unrelated_linkage_is_never_overwritten() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let foreign = uuid::Uuid::now_v7().to_string();
    // Simulate a conflicting linkage written out of band.
    let mut tampered = task.clone();
    tampered.job_id = Some(foreign.clone());
    orchestrator::save_task(&project, &tampered).unwrap();

    let claim = orchestrator::claim_task_for_dispatch(&project, &task.task_id, &plan.plan_id, None)
        .unwrap();
    assert!(
        matches!(claim, TaskClaim::Ineligible { .. }),
        "a foreign linkage must refuse, got {claim:?}"
    );
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().job_id.as_deref(),
        Some(foreign.as_str()),
        "the foreign linkage must be preserved verbatim for reconciliation"
    );
}

#[test]
fn g1_f_insert_conflict_is_a_fail_closed_error() {
    let (_dir, project) = project();
    let id = uuid::Uuid::now_v7();
    jobs::insert_job_with_id(
        &project,
        &id,
        crate::image_generation::IMAGE_JOB_TYPE,
        "{}".into(),
        2,
    )
    .unwrap();
    let clash = jobs::insert_job_with_id(
        &project,
        &id,
        crate::image_generation::IMAGE_JOB_TYPE,
        "{}".into(),
        2,
    );
    assert!(clash.is_err(), "the jobs primary key elects a single owner");
    assert_eq!(count_jobs(&project), 1);
}

// ── Crash windows G/H/I + restart J ───────────────────────────────────────

#[test]
fn g1_g_crash_after_claim_recovers_without_duplicates() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let claim = orchestrator::claim_task_for_dispatch(&project, &task.task_id, &plan.plan_id, None)
        .unwrap();
    let job_id = match claim {
        TaskClaim::Won { job_id, attempt } => {
            assert_eq!(attempt, 1);
            job_id
        }
        other => panic!("first claim must win, got {other:?}"),
    };
    // Crash: the job row was never created. Restart must adopt the linkage…
    drop(project);
    let restarted = reopen(&dir);
    let again =
        orchestrator::claim_task_for_dispatch(&restarted, &task.task_id, &plan.plan_id, None)
            .unwrap();
    assert_eq!(
        again,
        TaskClaim::AlreadyLinked {
            job_id: job_id.clone()
        }
    );
    // …and the driver triages the rowless linkage back to Planned, then
    // re-dispatches the same attempt through canonical creation.
    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&restarted, &plan.plan_id, &context).unwrap();
    assert_eq!(outcome.dispatched, vec![task.task_id.clone()]);
    assert_eq!(count_jobs(&restarted), 1);
    let reloaded = orchestrator::load_plan(&restarted, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.job_id.as_deref(), Some(job_id.as_str()));
    assert_eq!(
        task.attempts, 1,
        "recovery must not consume a second attempt"
    );
}

#[test]
fn g1_h_crash_after_insert_adopts_the_row() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let job_id =
        match orchestrator::claim_task_for_dispatch(&project, &task.task_id, &plan.plan_id, None)
            .unwrap()
        {
            TaskClaim::Won { job_id, .. } => job_id,
            other => panic!("first claim must win, got {other:?}"),
        };
    // Crash after the insert, before confirmation: the row exists under the
    // deterministic identity.
    jobs::insert_job_with_id(
        &project,
        &uuid::Uuid::parse_str(&job_id).unwrap(),
        crate::image_generation::IMAGE_JOB_TYPE,
        "{}".into(),
        2,
    )
    .unwrap();
    drop(project);

    let restarted = reopen(&dir);
    let parts = image_parts();
    let context = image_ctx(&parts);
    for _ in 0..3 {
        orchestrator::advance_plan(&restarted, &plan.plan_id, &context).unwrap();
    }
    assert_eq!(
        count_jobs(&restarted),
        1,
        "repeated restarts must converge on one row (G/H/J)"
    );
    let reloaded = orchestrator::load_plan(&restarted, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().job_id.as_deref(),
        Some(job_id.as_str())
    );
}

#[test]
fn g1_i_crash_before_confirm_with_missing_row_resets_safely() {
    let (dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // Claim, then crash with no row: the task sits Queued + linked.
    let TaskClaim::Won { .. } =
        orchestrator::claim_task_for_dispatch(&project, &task.task_id, &plan.plan_id, None)
            .unwrap()
    else {
        panic!("first claim must win");
    };
    drop(project);

    // Triage (inside advance) resets a Queued task with no row; the pass
    // then re-dispatches the SAME attempt through canonical creation.
    let restarted = reopen(&dir);
    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&restarted, &plan.plan_id, &context).unwrap();
    assert_eq!(outcome.dispatched, vec![task.task_id.clone()]);
    assert_eq!(count_jobs(&restarted), 1);
    let reloaded = orchestrator::load_plan(&restarted, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.attempts, 1, "same attempt identity, no double count");
    // A further restart still converges.
    drop(restarted);
    let restarted = reopen(&dir);
    let parts = image_parts();
    let context = image_ctx(&parts);
    orchestrator::advance_plan(&restarted, &plan.plan_id, &context).unwrap();
    assert_eq!(count_jobs(&restarted), 1, "no duplicate job (J)");
}

// ── Leases K/L, unknown linkage M ──────────────────────────────────────────

fn queue_linked_image_job(project: &ProjectState, plan_id: &str, task_id: &str) -> String {
    let plan = orchestrator::load_plan(project, plan_id).unwrap().unwrap();
    let task = plan.task(task_id).unwrap().clone();
    let job_id =
        match orchestrator::claim_task_for_dispatch(project, task_id, plan_id, None).unwrap() {
            TaskClaim::Won { job_id, .. } => job_id,
            other => panic!("claim must win, got {other:?}"),
        };
    jobs::insert_job_with_id(
        project,
        &uuid::Uuid::parse_str(&job_id).unwrap(),
        crate::image_generation::IMAGE_JOB_TYPE,
        "{}".into(),
        2,
    )
    .unwrap();
    // Observe the linked job as running work, as the sync would.
    let mut running = task.clone();
    running.state = TaskState::Running;
    running.job_id = Some(job_id.clone());
    orchestrator::save_task(project, &running).unwrap();
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='running', updated_at_ms=?1 WHERE job_id=?2",
                rusqlite::params![orchestrator::now_ms(), job_id],
            )
        })
        .unwrap();
    job_id
}

#[test]
fn g1_k_fresh_lease_blocks_duplicate_dispatch() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let job_id = queue_linked_image_job(&project, &plan.plan_id, &task.task_id);

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(
        outcome.dispatched.is_empty(),
        "a live job must not be duplicated"
    );
    assert_eq!(count_jobs(&project), 1);
    assert_eq!(job_status(&project, &job_id).as_deref(), Some("running"));
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().state,
        TaskState::Running
    );
}

#[test]
fn g1_l_expired_lease_follows_r9_recovery() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let job_id = queue_linked_image_job(&project, &plan.plan_id, &task.task_id);
    // Age the heartbeat past any lease TTL so R9 recovery retires the row.
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET updated_at_ms=?1 WHERE job_id=?2",
                rusqlite::params![orchestrator::now_ms() - 3_600_000, job_id],
            )
        })
        .unwrap();

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(
        outcome.dispatched.is_empty(),
        "an expired job is never re-driven"
    );
    assert_eq!(
        count_jobs(&project),
        1,
        "recovery retires; it never duplicates"
    );
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().state,
        TaskState::Failed,
        "the task observes the retired job honestly"
    );
}

#[test]
fn g1_m_incompatible_linkage_fails_closed() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // Link the image task to a job of a type it could never have created.
    let foreign = jobs::create(
        &project,
        jobs::CreateDiagnosticJobInput {
            duration_ms: 10,
            failure_mode: jobs::FailureMode::None,
            max_attempts: 2,
        },
    )
    .unwrap();
    let mut linked = task.clone();
    linked.state = TaskState::Queued;
    linked.job_id = Some(foreign.job_id.clone());
    orchestrator::save_task(&project, &linked).unwrap();

    let parts = image_parts();
    let context = image_ctx(&parts);
    orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(
        task.state,
        TaskState::Failed,
        "mismatched linkage fails closed"
    );
    assert_eq!(
        task.error_kind,
        Some(orchestrator::FailureKind::InvalidInput)
    );
    assert_eq!(
        count_jobs(&project),
        1,
        "no second job is ever created for a poisoned linkage"
    );
}

// ── Full dispatch, ordering, deferral ──────────────────────────────────────

#[test]
fn g1_dispatch_image_task_through_canonical_creation() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let expected = orchestrator::task_attempt_job_id(&plan.plan_id, &task.task_id, 1);

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert_eq!(outcome.dispatched, vec![task.task_id.clone()]);
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.job_id.as_deref(), Some(expected.as_str()));
    assert_eq!(task.attempts, 1);
    // Idempotent: a second pass dispatches nothing new.
    let again = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(again.dispatched.is_empty());
    assert_eq!(count_jobs(&project), 1);
}

/// A minimal Hunyuan3D listener on the canonical port: TCP accept plus any
/// non-5xx answer to `GET /` is enough for the sealed probe to report the
/// stack alive (Degraded), which the creation gate admits. Returns None when
/// the port is already taken, so the test skips instead of fighting a real
/// server.
fn serve_hunyuan_stub(stop: Arc<AtomicBool>) -> Option<std::thread::JoinHandle<()>> {
    let listener = std::net::TcpListener::bind("127.0.0.1:8081").ok()?;
    listener.set_nonblocking(true).ok()?;
    Some(std::thread::spawn(move || {
        use std::io::{Read, Write};
        while !stop.load(Ordering::Relaxed) {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            };
            stream.set_nonblocking(false).ok();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    }))
}

fn hunyuan_snapshot() -> HardwareSnapshot {
    let mut snapshot = HardwareSnapshot::unknown();
    snapshot.gpus = vec![GpuSnapshot {
        name: "test-nvidia".into(),
        vendor: "nvidia".into(),
        vram_total_mib: Some(4096),
        vram_used_mib: Some(96),
        vram_free_mib: Some(4000),
        driver: None,
        source: "test".into(),
        confidence: Confidence::High,
    }];
    snapshot
}

#[test]
fn g1_dispatch_hunyuan_text_to_3d_through_canonical_creation() {
    let stop = Arc::new(AtomicBool::new(false));
    let Some(server) = serve_hunyuan_stub(Arc::clone(&stop)) else {
        eprintln!("SKIP: port 8081 is occupied; a real Hunyuan server owns the probe path");
        return;
    };
    let _guard = crate::provider_readiness::probe_cache_test_lock();
    crate::provider_readiness::clear_hunyuan_cache();

    let (_dir, project) = project();
    // A 3D goal with no concept-image words: the Model3d task is eligible
    // immediately (text-to-3D, no source asset needed).
    let plan = orchestrator::build_plan(
        &project.manifest.project_id,
        "create a 3d model of a dragon",
        &binding(
            TaskCapability::Model3d,
            crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
        ),
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let model = task_of(&plan, TaskCapability::Model3d);
    assert!(model.depends_on.is_empty());

    let registry = ProviderRegistry::phase8(true, true).unwrap();
    let snapshot = hunyuan_snapshot();
    let parts = image_parts();
    let context = orchestrator::DispatchContext {
        registry: &registry,
        snapshot: &snapshot,
        image_config: &parts.config,
        blender_manual_executable: None,
    };
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    assert_eq!(outcome.dispatched, vec![model.task_id.clone()]);
    assert_eq!(count_jobs(&project), 1);
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&model.task_id).unwrap();
    let expected = orchestrator::task_attempt_job_id(&plan.plan_id, &model.task_id, 1);
    assert_eq!(task.job_id.as_deref(), Some(expected.as_str()));
    let job_id = task.job_id.clone().unwrap();
    drop(reloaded);
    let job_type: String = project
        .with_db(|db| {
            db.query_row(
                "SELECT job_type FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
        })
        .unwrap();
    assert_eq!(job_type, crate::hunyuan_generation::HUNYUAN_JOB_TYPE);
}

#[test]
fn g1_v_dependency_ordering_dispatches_concept_first() {
    let (_dir, project) = project();
    let plan = model3d_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    // Only the concept image is eligible; the 3D task waits on its output.
    // (No Hunyuan endpoint in this test, but ordering is decided before any
    // provider is touched.)
    assert_eq!(outcome.dispatched, vec![image.task_id.clone()]);
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&model.task_id).unwrap().state,
        TaskState::Planned
    );
}

#[test]
fn g1_w_no_dispatch_behind_incomplete_dependencies() {
    let (_dir, project) = project();
    let plan = model3d_plan(&project);
    let model = task_of(&plan, TaskCapability::Model3d);
    // Even if the 3D task were forced into a dispatchable state, its
    // concept-image dependency is not Completed, so it must wait.
    let parts = image_parts();
    let context = image_ctx(&parts);
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert!(reloaded
        .task(&model.task_id)
        .unwrap()
        .depends_on
        .iter()
        .any(|dependency| {
            reloaded
                .tasks
                .iter()
                .any(|other| &other.task_id == dependency && other.state != TaskState::Completed)
        }));
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(
        !outcome.dispatched.contains(&model.task_id),
        "a task whose dependencies are incomplete must never dispatch"
    );
}

#[test]
fn g1_mesh_without_upstream_output_defers_without_spending_budget() {
    let (_dir, project) = project();
    let plan = orchestrator::build_plan(
        &project.manifest.project_id,
        "retopologize the mesh asset",
        &binding(TaskCapability::Mesh, "local.blender"),
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(&project, &plan).unwrap();
    let task = task_of(&plan, TaskCapability::Mesh);

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(outcome.dispatched.is_empty());
    assert_eq!(
        outcome.deferred.len(),
        1,
        "mesh without output defers, never fails"
    );
    assert_eq!(count_jobs(&project), 0, "deferral creates nothing");
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.task(&task.task_id).unwrap().attempts, 0);
}

#[test]
fn g1_x_unknown_job_status_never_fabricates_completion() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let mut task = task_of(&plan, TaskCapability::Image);
    let changed = orchestrator::apply_job_status(&mut task, "mystery-status", None);
    assert!(!changed, "an unknown status must leave the task untouched");
    assert_eq!(task.state, TaskState::Planned);
}

// ── Approval N/Q, cancellation O/P/R ───────────────────────────────────────

#[test]
fn g1_approve_releases_the_gate_and_is_idempotent() {
    let (_dir, project) = project();
    let plan = quality_plan(&project);
    let task = task_of(&plan, TaskCapability::Quality);
    assert_eq!(task.state, TaskState::WaitingForApproval);

    let released =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task.task_id, "reviewer")
            .unwrap();
    let task = released.task(&task.task_id).unwrap();
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.approved_by.as_deref(), Some("reviewer"));
    assert!(task.approved_at_ms.is_some());
    assert_eq!(released.state, TaskState::Completed);

    // Duplicate approval: idempotent success, no state churn.
    let again = orchestrator::approve_plan_task(&project, &plan.plan_id, &task.task_id, "reviewer")
        .unwrap();
    assert_eq!(
        again.task(&task.task_id).unwrap().state,
        TaskState::Completed
    );

    // Approval never fabricates job work: no job rows exist.
    assert_eq!(count_jobs(&project), 0);
}

#[test]
fn g1_approve_rejects_non_waiting_tasks() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let error = orchestrator::approve_plan_task(&project, &plan.plan_id, &task.task_id, "reviewer")
        .unwrap_err();
    assert!(
        error.0.contains("not waiting for approval"),
        "got: {error:?}"
    );
    let error =
        orchestrator::approve_plan_task(&project, &plan.plan_id, &task.task_id, "  ").unwrap_err();
    assert!(error.0.contains("approver is required"), "got: {error:?}");
}

#[test]
fn g1_n_concurrent_approval_is_idempotent() {
    let (dir, project) = project();
    let plan = quality_plan(&project);
    let task = task_of(&plan, TaskCapability::Quality);
    drop(project);
    let path = dir.path().join("project");

    // The lock forbids two live handles, so concurrency here is two racing
    // commands through one shared handle: exactly one UPDATE wins, the loser
    // reloads into an idempotent success.
    let shared = Arc::new(ProjectState::open(&path).unwrap());
    let barrier = Arc::new(Barrier::new(2));
    let (plan_id, task_id) = (plan.plan_id.clone(), task.task_id.clone());
    let first = {
        let (shared, barrier, plan_id, task_id) = (
            Arc::clone(&shared),
            Arc::clone(&barrier),
            plan_id.clone(),
            task_id.clone(),
        );
        std::thread::spawn(move || {
            barrier.wait();
            orchestrator::approve_plan_task(&shared, &plan_id, &task_id, "a")
        })
    };
    barrier.wait();
    let second = orchestrator::approve_plan_task(&shared, &plan_id, &task_id, "b");
    let first = first.join().unwrap();
    assert!(first.is_ok(), "first approval must succeed: {first:?}");
    assert!(
        second.is_ok(),
        "racing approval must be idempotent: {second:?}"
    );
    let reloaded = orchestrator::load_plan(&shared, &plan_id).unwrap().unwrap();
    let task = reloaded.task(&task_id).unwrap();
    assert_eq!(task.state, TaskState::Completed);
    assert!(task.approved_by.is_some());
}

#[test]
fn g1_cancel_plan_is_idempotent_and_preserves_completed() {
    let (_dir, project) = project();
    let plan = model3d_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    let model = task_of(&plan, TaskCapability::Model3d);
    let job_id = queue_linked_image_job(&project, &plan.plan_id, &image.task_id);

    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(live, vec![job_id.clone()]);
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert_eq!(
        cancelled.task(&image.task_id).unwrap().state,
        TaskState::Cancelled
    );
    // Completed work is never mutated by cancellation.
    let mut done = model.clone();
    done.state = TaskState::Completed;
    orchestrator::save_task(&project, &done).unwrap();
    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(
        cancelled.task(&model.task_id).unwrap().state,
        TaskState::Completed
    );
    assert!(live.is_empty(), "second cancel reports no live jobs");
    assert_eq!(cancelled.state, TaskState::Cancelled);
}

#[test]
fn g1_p_cancel_excludes_completed_jobs() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    let job_id = queue_linked_image_job(&project, &plan.plan_id, &task.task_id);
    // The job finished between linking and cancellation.
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='completed', completed_at_ms=?1, updated_at_ms=?1 WHERE job_id=?2",
                rusqlite::params![orchestrator::now_ms(), job_id],
            )
        })
        .unwrap();
    let mut done = task.clone();
    done.state = TaskState::Completed;
    done.job_id = Some(job_id.clone());
    orchestrator::save_task(&project, &done).unwrap();

    let (cancelled, live) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert!(
        live.is_empty(),
        "a completed job is never cancellation-requested"
    );
    assert_eq!(
        cancelled.task(&task.task_id).unwrap().state,
        TaskState::Completed,
        "cancellation racing with completion preserves the completion"
    );
}

// ── S: conditional save ────────────────────────────────────────────────────

#[test]
fn g1_s_conditional_save_detects_a_lost_race() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);

    // Stale expectation: someone else moved the task first.
    let mut stale = task.clone();
    stale.state = TaskState::Queued;
    assert!(
        !orchestrator::save_task_expected(&project, &stale, TaskState::Running).unwrap(),
        "a mismatched expectation must report the loss, not overwrite"
    );
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().state,
        TaskState::Planned
    );

    // Matching expectation: the write lands exactly once.
    assert!(orchestrator::save_task_expected(&project, &stale, TaskState::Planned).unwrap());
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().state,
        TaskState::Queued
    );
}

// ── T/U: busy handling, poisoned locks ─────────────────────────────────────

#[test]
fn g1_t_busy_timeout_is_wired_on_create_and_reopen() {
    let (dir, project) = project();
    let timeout: i64 = project
        .with_db(|db| db.query_row("PRAGMA busy_timeout", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(timeout, 5_000, "bounded busy wait must be configured");
    drop(project);
    let timeout: i64 = reopen(&dir)
        .with_db(|db| db.query_row("PRAGMA busy_timeout", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(timeout, 5_000, "the bound must survive reopen");
}

#[test]
fn g1_t_contention_is_bounded_never_silent() {
    let (_dir, project) = project();
    let db_path = project.info().database_path.clone();
    // The probe table is committed BEFORE the holder begins, so the main
    // write contends on the file lock itself (a write into an uncommitted
    // table would fail fast with "no such table" instead of contending).
    project
        .with_db(|db| db.execute("CREATE TABLE g1_busy_probe (id INTEGER PRIMARY KEY)", []))
        .unwrap();
    // A second connection holding EXCLUSIVE forces the project connection
    // into its bounded wait. File locks are per-handle on Windows (blocks
    // for the full timeout, then fails honestly) but per-process on POSIX
    // (same-process writes succeed at once). Both arms assert the
    // operation stays bounded and never reports silent success.
    let holder = rusqlite::Connection::open(&db_path).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(
        !holder.is_autocommit(),
        "the holder must hold its transaction"
    );

    let started = Instant::now();
    let result = project.with_db(|db| db.execute("INSERT INTO g1_busy_probe (id) VALUES (1)", []));
    let elapsed = started.elapsed();
    drop(holder);
    assert!(
        elapsed < Duration::from_secs(20),
        "contention must resolve within a bound, took {elapsed:?}"
    );
    match result {
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("busy") || message.contains("BUSY") || message.contains("locked"),
                "a failed write must surface the busy condition, got: {message}"
            );
            assert!(
                elapsed >= Duration::from_secs(4),
                "the bounded wait must actually wait out contention, took {elapsed:?}"
            );
        }
        Ok(_) => {
            // Same-process POSIX locking: the write succeeded at once. The
            // bound above still holds, and the busy-timeout wiring is proven
            // by g1_t_busy_timeout_is_wired_on_create_and_reopen.
            eprintln!("NOTE: no cross-connection conflict on this platform");
        }
    }
}

#[test]
fn g1_u_poisoned_lock_fails_safely() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    // Poison the db mutex from another thread, as a panicked holder would.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let _held = project.db.lock().unwrap();
                panic!("simulated holder panic");
            })
            .join()
            .expect_err("the holder must panic");
    });
    // with_db recovers the guard instead of panicking the caller: failure
    // is safe (usable connection), never silent.
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id).unwrap();
    assert!(reloaded.is_some(), "reads must survive a poisoned lock");
    assert_eq!(count_jobs(&project), 0);
}

// ── Budget exhaustion ──────────────────────────────────────────────────────

#[test]
fn g1_budget_exhaustion_fails_the_task_honestly() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // Spend the budget out of band (two compensated attempts), then advance.
    let mut spent = task.clone();
    spent.attempts = spent.max_attempts;
    spent.error_detail = Some("simulated refused attempts".into());
    orchestrator::save_task(&project, &spent).unwrap();

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(outcome.dispatched.is_empty());
    assert_eq!(count_jobs(&project), 0, "no budget means no job row");
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(
        task.state,
        TaskState::Failed,
        "exhaustion fails, never strands"
    );
    assert!(task.error_detail.is_some());
}

#[test]
fn g1_task_naming_a_different_provider_defers_never_dispatches_cloud() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // The stored route names a provider the autonomous driver must not
    // substitute: no cloud dispatch may originate from the driver.
    let mut retargeted = task.clone();
    retargeted.provider_id = Some("cloud.gemini".into());
    orchestrator::save_task(&project, &retargeted).unwrap();

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert!(
        outcome.dispatched.is_empty(),
        "a foreign provider must never dispatch"
    );
    assert_eq!(outcome.deferred.len(), 1);
    assert_eq!(count_jobs(&project), 0, "no job row for any provider");
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.state, TaskState::Planned);
    assert_eq!(task.attempts, 0, "a provider mismatch consumes no budget");
    assert_eq!(
        task.provider_id.as_deref(),
        Some("cloud.gemini"),
        "the stored route is untouched"
    );
}

#[test]
fn g1_crash_then_refusal_rewinds_across_restart() {
    use crate::providers::HealthState;
    let (dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // Claim, then crash before creation: the attempt is consumed on disk.
    let TaskClaim::Won { job_id, .. } =
        orchestrator::claim_task_for_dispatch(&project, &task.task_id, &plan.plan_id, None)
            .unwrap()
    else {
        panic!("first claim must win");
    };
    drop(project);
    // Restart into a world where creation is refused: triage rewinds the
    // orphaned claim, the fresh claim is refused, compensation rewinds
    // again. Net: zero consumed attempts, zero jobs, honest deferral.
    let restarted = reopen(&dir);
    let (server, config, _evidence) = crate::image_generation::verified_local_probe_for_tests(None);
    let _keepalive = server;
    let mut registry = ProviderRegistry::phase6(true).unwrap();
    registry
        .set_local_a1111_state(false, HealthState::Unavailable, Some("test outage".into()))
        .unwrap();
    let snapshot = HardwareSnapshot::unknown();
    let context = orchestrator::DispatchContext {
        registry: &registry,
        snapshot: &snapshot,
        image_config: &config,
        blender_manual_executable: None,
    };
    let outcome = orchestrator::advance_plan(&restarted, &plan.plan_id, &context).unwrap();
    assert!(outcome.dispatched.is_empty());
    assert_eq!(count_jobs(&restarted), 0);
    let reloaded = orchestrator::load_plan(&restarted, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.state, TaskState::Planned);
    assert_eq!(
        task.attempts, 0,
        "crash-reset plus refusal rewind leaves no debt"
    );
    assert!(task.job_id.is_none());
    let _ = job_id;
}

#[test]
fn g1_refusal_rewinds_the_claim_and_never_burns_budget() {
    use crate::providers::HealthState;
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // Evidence and input resolve, but the registry no longer admits the
    // provider: a deterministic creation refusal with no network involved.
    let (server, config, _evidence) = crate::image_generation::verified_local_probe_for_tests(None);
    let _keepalive = server;
    let mut registry = ProviderRegistry::phase6(true).unwrap();
    registry
        .set_local_a1111_state(false, HealthState::Unavailable, Some("test outage".into()))
        .unwrap();
    let snapshot = HardwareSnapshot::unknown();
    let context = orchestrator::DispatchContext {
        registry: &registry,
        snapshot: &snapshot,
        image_config: &config,
        blender_manual_executable: None,
    };
    for _ in 0..3 {
        let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
        assert!(outcome.dispatched.is_empty());
        assert_eq!(outcome.deferred.len(), 1);
    }
    assert_eq!(count_jobs(&project), 0, "a refusal creates nothing");
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.state, TaskState::Planned, "refusal is not failure");
    assert_eq!(
        task.attempts, 0,
        "refused claims rewind: attempts count jobs actually created"
    );
    assert!(task.error_detail.is_some(), "the reason stays visible");
}

#[test]
fn g1_deferral_does_not_starve_later_eligible_tasks() {
    use crate::orchestrator::AgentRole;
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let image = task_of(&plan, TaskCapability::Image);
    // A mesh task ahead of the image task in plan order, with no upstream
    // output: it must defer without blocking the image task behind it.
    let mut mesh = image.clone();
    mesh.task_id = format!("{}:mesh-head", plan.plan_id);
    mesh.position = 0;
    mesh.agent = AgentRole::Mesh;
    mesh.capability = TaskCapability::Mesh;
    mesh.provider_id = None;
    mesh.model = None;
    let mut reordered = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    for task in &mut reordered.tasks {
        if task.task_id == image.task_id {
            task.position = 1;
        }
    }
    reordered.tasks.push(mesh.clone());
    orchestrator::save_plan(&project, &reordered).unwrap();

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    assert_eq!(
        outcome.dispatched,
        vec![image.task_id.clone()],
        "the eligible task behind a deferral must still dispatch"
    );
    assert_eq!(outcome.deferred.len(), 1);
    assert_eq!(outcome.deferred[0].0, mesh.task_id);
    assert_eq!(count_jobs(&project), 1);
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.task(&mesh.task_id).unwrap().attempts, 0);
}

#[test]
fn g1_cancel_then_approve_is_refused_deterministically() {
    let (_dir, project) = project();
    let plan = quality_plan(&project);
    let task = task_of(&plan, TaskCapability::Quality);
    let (cancelled, _) = orchestrator::cancel_plan(&project, &plan.plan_id).unwrap();
    assert_eq!(
        cancelled.task(&task.task_id).unwrap().state,
        TaskState::Cancelled
    );
    // The gate no longer exists: approval of a cancelled plan fails with
    // the actual state, it never resurrects the task.
    let error = orchestrator::approve_plan_task(&project, &plan.plan_id, &task.task_id, "reviewer")
        .unwrap_err();
    assert!(
        error.0.contains("not waiting for approval"),
        "got: {error:?}"
    );
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded.task(&task.task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert_eq!(reloaded.state, TaskState::Cancelled);
}

#[test]
fn g1_restart_after_approval_preserves_release() {
    let (dir, project) = project();
    let plan = quality_plan(&project);
    let task = task_of(&plan, TaskCapability::Quality);
    orchestrator::approve_plan_task(&project, &plan.plan_id, &task.task_id, "reviewer").unwrap();
    drop(project);
    let restarted = reopen(&dir);
    let reloaded = orchestrator::load_plan(&restarted, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.approved_by.as_deref(), Some("reviewer"));
    assert!(task.approved_at_ms.is_some());
    // Duplicate approval after restart stays idempotent.
    let again =
        orchestrator::approve_plan_task(&restarted, &plan.plan_id, &task.task_id, "reviewer")
            .unwrap();
    assert_eq!(
        again.task(&task.task_id).unwrap().state,
        TaskState::Completed
    );
}

// ── Identity collision through the public path ─────────────────────────────

#[test]
fn g1_collision_through_creation_fails_permanent() {
    let (_dir, project) = project();
    let plan = image_plan(&project);
    let task = task_of(&plan, TaskCapability::Image);
    // Squat on the task's first-attempt identity with an unrelated row, as a
    // cross-task identity collision would.
    let squat = orchestrator::task_attempt_job_id(&plan.plan_id, &task.task_id, 1);
    jobs::insert_job_with_id(
        &project,
        &uuid::Uuid::parse_str(&squat).unwrap(),
        crate::image_generation::IMAGE_JOB_TYPE,
        "{}".into(),
        2,
    )
    .unwrap();

    let parts = image_parts();
    let context = image_ctx(&parts);
    let outcome = orchestrator::advance_plan(&project, &plan.plan_id, &context).unwrap();
    // Post-G2 collision-gate restoration: a same-id row whose payload does
    // not match this dispatch's inputs is unverifiable (here: `{}` carries
    // no provider, prompt, or checkpoint), so the claim fails closed — the
    // row is never adopted, overwritten, or mutated. Legitimate twin
    // adoption (identical inputs, identical payload) is proven separately
    // by the collision-gate battery; this test guards the foreign-row
    // direction.
    assert!(outcome.dispatched.is_empty());
    let reloaded = orchestrator::load_plan(&project, &plan.plan_id)
        .unwrap()
        .unwrap();
    let task = reloaded.task(&task.task_id).unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error_kind, Some(orchestrator::FailureKind::Permanent));
    assert_eq!(count_jobs(&project), 1, "the squatter row is never adopted");
}
