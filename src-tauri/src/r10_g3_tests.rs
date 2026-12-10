//! R10-G3 tests: genre-agnostic asset-pack orchestration.
//!
//! Every test uses an isolated temporary project; production databases are
//! never touched. Concurrency is proven with barriers over one shared
//! handle (`std::thread::scope`); crash windows are simulated by dropping
//! the project between boundaries and reopening the same path. No sleeps
//! act as proof, no GPU/provider/network execution happens — image members
//! dispatch through the canonical creation path against the sealed mock
//! probe, and completions are recorded as persisted rows.
use crate::asset_pack::{
    MemberSpec, MemberState, PackSpec, PackState, StyleSpec, advance_pack, approve_member,
    approve_pack, authorize_pack_retries, cancel_member, cancel_pack, effective_input,
    invalidate_downstream, load_pack, member_transition_allowed, pack_attempt_job_id, plan_pack,
    recover_pack, retry_member, revise_member, validate_pack,
};
use crate::hardware::HardwareSnapshot;
use crate::orchestrator::{FailureKind, TaskCapability};
use crate::project::ProjectState;
use crate::providers::{HealthState, ProviderRegistry};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "R10-G3").unwrap();
    (dir, state)
}

fn reopen(dir: &tempfile::TempDir) -> ProjectState {
    ProjectState::open(&dir.path().join("project")).unwrap()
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

fn ctx(parts: &ImageParts) -> crate::asset_pack::PackDispatchContext<'_> {
    crate::asset_pack::PackDispatchContext {
        registry: &parts.registry,
        snapshot: &parts.snapshot,
        image_config: &parts.config,
        blender_manual_executable: None,
    }
}

fn img(id: &str, required: bool, deps: &[&str]) -> MemberSpec {
    MemberSpec {
        member_id: id.into(),
        capability: "image".into(),
        prompt: format!("a game asset called {id}"),
        required,
        depends_on: deps.iter().map(|s| s.to_string()).collect(),
        optional_depends_on: vec![],
        style_override: BTreeMap::new(),
        approval_required: false,
        max_attempts: None,
    }
}

fn pack_spec(id: &str, members: Vec<MemberSpec>) -> PackSpec {
    PackSpec {
        pack_id: id.into(),
        goal: format!("starter pack {id}"),
        style: StyleSpec::default(),
        reference_ids: vec![],
        pack_approval_required: false,
        members,
    }
}

fn member_job(project: &ProjectState, pack_id: &str, member_id: &str) -> Option<String> {
    load_pack(project, pack_id)
        .unwrap()
        .unwrap()
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .unwrap()
        .job_id
        .clone()
}

fn member_state(project: &ProjectState, pack_id: &str, member_id: &str) -> MemberState {
    load_pack(project, pack_id)
        .unwrap()
        .unwrap()
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .unwrap()
        .member_state
}

fn pack_state(project: &ProjectState, pack_id: &str) -> PackState {
    load_pack(project, pack_id).unwrap().unwrap().state
}

fn fail_job(project: &ProjectState, job_id: &str, code: &str, msg: &str, retryable: bool) {
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='failed', error_code=?1, error_message=?2, retryable=?3 WHERE job_id=?4",
                rusqlite::params![code, msg, if retryable { 1 } else { 0 }, job_id],
            )
        })
        .unwrap();
}

fn complete_job_with_asset(project: &ProjectState, job_id: &str, prompt: &str) -> String {
    let asset_id = uuid::Uuid::now_v7().to_string();
    let now = 1_700_000_000_000i64;
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='completed' WHERE job_id=?1",
                rusqlite::params![job_id],
            )
            .unwrap();
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type) VALUES (?1,?2,'out.png','/tmp/out.png',10,'abc',?3,'ready','generated')",
                rusqlite::params![asset_id, project.manifest.project_id, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO asset_provenance (asset_id, source_type, provider_id, provider_version, prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) VALUES (?1,'generated','local.a1111','test',?2,0,1,'{}',?3,?4)",
                rusqlite::params![asset_id, prompt, job_id, now],
            )
            .unwrap();
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    asset_id
}

// ── A. planning ────────────────────────────────────────────────────────────

#[test]
fn g3_member_transition_table() {
    use MemberState::*;
    // Legal: planning, approval release, dispatch, completion, failure,
    // blocking/unblocking, cancellation, and the single explicit retry.
    for (from, to) in [
        (Planned, AwaitingApproval),
        (Planned, Ready),
        (Planned, Cancelled),
        (AwaitingApproval, Ready),
        (AwaitingApproval, Planned),
        (Ready, Running),
        (Ready, Cancelled),
        (Ready, Blocked),
        (Running, Completed),
        (Running, Failed),
        (Running, Cancelled),
        (Blocked, Ready),
        (Blocked, Planned),
        (Failed, Ready),
    ] {
        assert!(
            member_transition_allowed(from, to),
            "{from:?} -> {to:?} must be legal"
        );
    }
    // Illegal: terminal reopening, skipping the retry gate, backwards flow.
    for (from, to) in [
        (Completed, Ready),
        (Completed, Planned),
        (Completed, Failed),
        (Cancelled, Ready),
        (Failed, Running),
        (Failed, Completed),
        (Running, Planned),
        (Running, AwaitingApproval),
        (Blocked, Completed),
        (Ready, Completed),
        (Planned, Completed),
        (Planned, Failed),
    ] {
        assert!(
            !member_transition_allowed(from, to),
            "{from:?} -> {to:?} must be refused"
        );
    }
}

#[test]
fn g3_a_valid_heterogeneous_pack_plans() {
    let (_dir, project) = project();
    let mut members = vec![img("village", true, &[]), img("props", false, &[])];
    members.push(MemberSpec {
        member_id: "texture".into(),
        capability: "material".into(),
        prompt: "weathered wood".into(),
        required: false,
        depends_on: vec![],
        optional_depends_on: vec![],
        style_override: BTreeMap::new(),
        approval_required: false,
        max_attempts: None,
    });
    let mut spec = pack_spec("pack-a1", members);
    spec.reference_ids = vec!["ref-sketch".into()];
    let pack = plan_pack(&project, &spec).unwrap();
    assert_eq!(pack.members.len(), 3);
    assert_eq!(pack.state, PackState::Planned);
    assert_eq!(pack.revision, 1);
    // User intent and references persist verbatim; members keep order
    // and creation timestamps.
    assert_eq!(pack.goal, "starter pack pack-a1");
    assert_eq!(pack.reference_ids, vec!["ref-sketch".to_string()]);
    assert!(pack.created_at_ms > 0 && pack.updated_at_ms >= pack.created_at_ms);
    let positions: Vec<usize> = pack.members.iter().map(|m| m.position).collect();
    assert_eq!(positions, vec![0, 1, 2]);
    assert!(pack.members.iter().all(|m| m.created_at_ms > 0));
    assert!(
        pack.members
            .iter()
            .all(|m| m.updated_at_ms >= m.created_at_ms)
    );
}

#[test]
fn g3_a_required_and_optional_members_are_explicit() {
    let (_dir, project) = project();
    let pack = plan_pack(
        &project,
        &pack_spec(
            "pack-a2",
            vec![img("req", true, &[]), img("opt", false, &[])],
        ),
    )
    .unwrap();
    assert!(
        pack.members
            .iter()
            .find(|m| m.member_id == "req")
            .unwrap()
            .required
    );
    assert!(
        !pack
            .members
            .iter()
            .find(|m| m.member_id == "opt")
            .unwrap()
            .required
    );
}

#[test]
fn g3_a_duplicate_ids_rejected() {
    let (_dir, project) = project();
    let err = plan_pack(
        &project,
        &pack_spec(
            "pack-a4",
            vec![img("dup", true, &[]), img("dup", false, &[])],
        ),
    )
    .unwrap_err();
    assert!(err.0.contains("duplicate"), "{err:?}");
}

#[test]
fn g3_a_missing_self_and_cross_pack_dependencies_rejected() {
    let (_dir, project) = project();
    let err = plan_pack(
        &project,
        &pack_spec("pack-a5", vec![img("a", true, &["ghost"])]),
    )
    .unwrap_err();
    assert!(err.0.contains("unknown member"), "{err:?}");
    let err = plan_pack(
        &project,
        &pack_spec("pack-a6", vec![img("a", true, &["a"])]),
    )
    .unwrap_err();
    assert!(err.0.contains("itself"), "{err:?}");
}

#[test]
fn g3_a_dependency_cycle_rejected() {
    let (_dir, project) = project();
    let err = plan_pack(
        &project,
        &pack_spec(
            "pack-a7",
            vec![img("a", true, &["b"]), img("b", true, &["a"])],
        ),
    )
    .unwrap_err();
    assert!(err.0.contains("cycle"), "{err:?}");
}

#[test]
fn g3_a_valid_diamond_graph_accepted() {
    let (_dir, project) = project();
    let pack = plan_pack(
        &project,
        &pack_spec(
            "pack-a9",
            vec![
                img("base", true, &[]),
                img("left", true, &["base"]),
                img("right", true, &["base"]),
                img("top", true, &["left", "right"]),
            ],
        ),
    )
    .unwrap();
    assert_eq!(pack.members.len(), 4);
}

#[test]
fn g3_a_style_inheritance_and_member_input() {
    let (_dir, project) = project();
    let mut style = StyleSpec::default();
    style.values.insert("art_style".into(), "low-poly".into());
    style.values.insert("palette".into(), "warm".into());
    let mut over = BTreeMap::new();
    over.insert("palette".into(), "cool".into());
    let spec = PackSpec {
        pack_id: "pack-a10".into(),
        goal: "style pack".into(),
        style,
        reference_ids: vec![],
        pack_approval_required: false,
        members: vec![MemberSpec {
            member_id: "m".into(),
            capability: "image".into(),
            prompt: "a tower".into(),
            required: true,
            depends_on: vec![],
            optional_depends_on: vec![],
            style_override: over,
            approval_required: false,
            max_attempts: None,
        }],
    };
    let pack = plan_pack(&project, &spec).unwrap();
    let effective = effective_input(&pack, &pack.members[0]).unwrap();
    assert!(effective.contains("art_style: low-poly"), "{effective}");
    assert!(effective.contains("palette: cool"), "{effective}");
    assert!(effective.contains("a tower"), "{effective}");
}

#[test]
fn g3_a_hard_constraint_conflict_rejected() {
    let (_dir, project) = project();
    let mut style = StyleSpec::default();
    style.values.insert("palette".into(), "warm".into());
    style.hard.insert("palette".into());
    let mut over = BTreeMap::new();
    over.insert("palette".into(), "neon-green".into());
    let spec = PackSpec {
        pack_id: "pack-a12".into(),
        goal: "hard style".into(),
        style,
        reference_ids: vec![],
        pack_approval_required: false,
        members: vec![MemberSpec {
            member_id: "m".into(),
            capability: "image".into(),
            prompt: "a hut".into(),
            required: true,
            depends_on: vec![],
            optional_depends_on: vec![],
            style_override: over,
            approval_required: false,
            max_attempts: None,
        }],
    };
    let err = plan_pack(&project, &spec).unwrap_err();
    assert!(err.0.contains("hard"), "{err:?}");
}

#[test]
fn g3_a_pack_approval_and_revision_invalidation() {
    let (_dir, project) = project();
    let spec = PackSpec {
        pack_id: "pack-a13".into(),
        goal: "approval pack".into(),
        style: StyleSpec::default(),
        reference_ids: vec![],
        pack_approval_required: true,
        members: vec![img("m", true, &[])],
    };
    let pack = plan_pack(&project, &spec).unwrap();
    assert_eq!(pack.state, PackState::AwaitingApproval);
    assert_eq!(pack.approved_revision, None);
    let pack = approve_pack(&project, "pack-a13", "owner").unwrap();
    assert_eq!(pack.approved_revision, Some(1));
    // Revision bumps and clears the pack approval; the member keeps its
    // own (it has none to lose here) but the pack gate re-arms.
    let pack = revise_member(&project, "pack-a13", "m", Some("a revised hut"), None, None).unwrap();
    assert_eq!(pack.revision, 2);
    assert_eq!(pack.approved_revision, None);
    let report = validate_pack(&project, "pack-a13").unwrap();
    assert!(
        report
            .checks
            .iter()
            .any(|(id, ok, _)| id == "pack_approval_current" && !ok),
        "{report:?}"
    );
}

#[test]
fn g3_a_unknown_capability_rejected_and_ids_validated() {
    let (_dir, project) = project();
    let bad = MemberSpec {
        member_id: "m".into(),
        capability: "teleport".into(),
        prompt: "x".into(),
        required: true,
        depends_on: vec![],
        optional_depends_on: vec![],
        style_override: BTreeMap::new(),
        approval_required: false,
        max_attempts: None,
    };
    assert!(plan_pack(&project, &pack_spec("pack-ax", vec![bad])).is_err());
    assert!(
        plan_pack(
            &project,
            &PackSpec {
                pack_id: "bad id!".into(),
                goal: "g".into(),
                style: StyleSpec::default(),
                reference_ids: vec![],
                pack_approval_required: false,
                members: vec![img("m", true, &[])],
            }
        )
        .is_err()
    );
    // Re-planning the same pack id is refused (revise instead).
    let spec = pack_spec("pack-reuse", vec![img("m", true, &[])]);
    plan_pack(&project, &spec).unwrap();
    assert!(plan_pack(&project, &spec).is_err());
}

// ── B. state machines ─────────────────────────────────────────────────────

#[test]
fn g3_b_pack_lifecycle_planned_running_completed() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(&project, &pack_spec("pack-b1", vec![img("m", true, &[])])).unwrap();
    assert_eq!(pack_state(&project, "pack-b1"), PackState::Planned);
    let out = advance_pack(&project, "pack-b1", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
    assert_eq!(pack_state(&project, "pack-b1"), PackState::Running);
    let job = member_job(&project, "pack-b1", "m").unwrap();
    complete_job_with_asset(&project, &job, "a game asset called m");
    advance_pack(&project, "pack-b1", &ctx(&parts)).unwrap();
    assert_eq!(pack_state(&project, "pack-b1"), PackState::Completed);
    assert_eq!(
        member_state(&project, "pack-b1", "m"),
        MemberState::Completed
    );
}

#[test]
fn g3_b_terminal_states_never_reopen() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(&project, &pack_spec("pack-b5", vec![img("m", true, &[])])).unwrap();
    advance_pack(&project, "pack-b1x", &ctx(&parts)).unwrap_err();
    let out = advance_pack(&project, "pack-b5", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
    let job = member_job(&project, "pack-b5", "m").unwrap();
    complete_job_with_asset(&project, &job, "x");
    advance_pack(&project, "pack-b5", &ctx(&parts)).unwrap();
    assert_eq!(pack_state(&project, "pack-b5"), PackState::Completed);
    // A late failed observation cannot resurrect the completed member.
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='failed', error_code='timeout', error_message='late', retryable=1 WHERE job_id=?1",
                rusqlite::params![job],
            )
        })
        .unwrap();
    advance_pack(&project, "pack-b5", &ctx(&parts)).unwrap();
    assert_eq!(
        member_state(&project, "pack-b5", "m"),
        MemberState::Completed
    );
    assert_eq!(pack_state(&project, "pack-b5"), PackState::Completed);
    // Terminal packs dispatch nothing more.
    let out = advance_pack(&project, "pack-b5", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
}

#[test]
fn g3_b_no_false_completion_and_blocked_semantics() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-b68",
            vec![img("a", true, &[]), img("b", true, &["a"])],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-b68", &ctx(&parts)).unwrap();
    let job = member_job(&project, "pack-b68", "a").unwrap();
    // Non-retryable failure with no budget path left: terminal, so the
    // required dependent blocks honestly (never silently fails).
    fail_job(&project, &job, "IMAGE_PROMPT_INVALID", "bad prompt", false);
    advance_pack(&project, "pack-b68", &ctx(&parts)).unwrap();
    // Non-retryable required failure blocks the dependent; the pack is
    // Failed, never Completed.
    assert_eq!(
        member_state(&project, "pack-b68", "b"),
        MemberState::Blocked
    );
    assert_eq!(pack_state(&project, "pack-b68"), PackState::Failed);
    let report = validate_pack(&project, "pack-b68").unwrap();
    assert_eq!(report.verdict, "invalid");
}

#[test]
fn g3_b_optional_failure_semantics_partial() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-b7",
            vec![img("req", true, &[]), img("opt", false, &[])],
        ),
    )
    .unwrap();
    let out = advance_pack(&project, "pack-b7", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 2);
    let req_job = member_job(&project, "pack-b7", "req").unwrap();
    let opt_job = member_job(&project, "pack-b7", "opt").unwrap();
    complete_job_with_asset(&project, &req_job, "a game asset called req");
    fail_job(
        &project,
        &opt_job,
        "IMAGE_PROVIDER_UNAVAILABLE",
        "down",
        false,
    );
    advance_pack(&project, "pack-b7", &ctx(&parts)).unwrap();
    // Required completion is preserved; optional failure documents as partial.
    assert_eq!(
        pack_state(&project, "pack-b7"),
        PackState::PartiallyComplete
    );
    let report = validate_pack(&project, "pack-b7").unwrap();
    assert_eq!(report.verdict, "valid_partial", "{report:?}");
}

#[test]
fn g3_b_approval_cannot_be_bypassed_by_driver() {
    let (_dir, project) = project();
    let parts = image_parts();
    let spec = PackSpec {
        pack_id: "pack-b9".into(),
        goal: "gated pack".into(),
        style: StyleSpec::default(),
        reference_ids: vec![],
        pack_approval_required: true,
        members: vec![img("m", true, &[])],
    };
    plan_pack(&project, &spec).unwrap();
    let out = advance_pack(&project, "pack-b9", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty(), "{out:?}");
    assert_eq!(member_job(&project, "pack-b9", "m"), None);
    approve_pack(&project, "pack-b9", "owner").unwrap();
    let out = advance_pack(&project, "pack-b9", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
}

// ── C. execution ──────────────────────────────────────────────────────────

#[test]
fn g3_c_dependency_order_and_unlock() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-c14",
            vec![img("a", true, &[]), img("b", true, &["a"])],
        ),
    )
    .unwrap();
    // First pass dispatches only the dependency-free member.
    let out = advance_pack(&project, "pack-c14", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
    assert!(member_job(&project, "pack-c14", "b").is_none());
    // Completing the upstream unlocks the dependent on the next pass.
    let job_a = member_job(&project, "pack-c14", "a").unwrap();
    complete_job_with_asset(&project, &job_a, "a game asset called a");
    let out = advance_pack(&project, "pack-c14", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
    assert!(member_job(&project, "pack-c14", "b").is_some());
}

#[test]
fn g3_c_independent_members_dispatch_and_no_duplicates() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-c129",
            vec![
                img("a", true, &[]),
                img("b", true, &[]),
                img("c", true, &[]),
            ],
        ),
    )
    .unwrap();
    let out = advance_pack(&project, "pack-c129", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 3);
    // Repeated passes dispatch nothing new: one job per member.
    for _ in 0..3 {
        let out = advance_pack(&project, "pack-c129", &ctx(&parts)).unwrap();
        assert!(out.dispatched.is_empty());
    }
    let count: i64 = project
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(count, 3);
}

#[test]
fn g3_c_optional_dependency_failure_does_not_block() {
    let (_dir, project) = project();
    let parts = image_parts();
    let mut b = img("b", true, &[]);
    b.optional_depends_on = vec!["opt".into()];
    plan_pack(
        &project,
        &pack_spec("pack-c5", vec![img("opt", false, &[]), b]),
    )
    .unwrap();
    advance_pack(&project, "pack-c5", &ctx(&parts)).unwrap();
    let opt_job = member_job(&project, "pack-c5", "opt").unwrap();
    fail_job(
        &project,
        &opt_job,
        "IMAGE_PROVIDER_UNAVAILABLE",
        "down",
        false,
    );
    // Optional failure never blocks: both settle, required work completes.
    let out = advance_pack(&project, "pack-c5", &ctx(&parts)).unwrap();
    assert!(member_job(&project, "pack-c5", "b").is_some(), "{out:?}");
    let b_job = member_job(&project, "pack-c5", "b").unwrap();
    complete_job_with_asset(&project, &b_job, "a game asset called b");
    advance_pack(&project, "pack-c5", &ctx(&parts)).unwrap();
    assert_eq!(
        member_state(&project, "pack-c5", "b"),
        MemberState::Completed
    );
}

#[test]
fn g3_c_resource_refusal_defers_without_burning_budget() {
    let (_dir, project) = project();
    let parts = down_parts();
    plan_pack(&project, &pack_spec("pack-c6", vec![img("m", true, &[])])).unwrap();
    let out = advance_pack(&project, "pack-c6", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
    assert!(!out.deferred.is_empty());
    let pack = load_pack(&project, "pack-c6").unwrap().unwrap();
    assert_eq!(pack.members[0].attempts, 0);
    assert_eq!(pack.members[0].job_id, None);
}

#[test]
fn g3_c_capability_routing_material_defers() {
    let (_dir, project) = project();
    let parts = image_parts();
    let m = MemberSpec {
        member_id: "tex".into(),
        capability: "material".into(),
        prompt: "rust".into(),
        required: true,
        depends_on: vec![],
        optional_depends_on: vec![],
        style_override: BTreeMap::new(),
        approval_required: false,
        max_attempts: None,
    };
    plan_pack(&project, &pack_spec("pack-c78", vec![m])).unwrap();
    let out = advance_pack(&project, "pack-c78", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
    let deferred = out.deferred.iter().find(|(id, _)| id == "tex").unwrap();
    assert!(!deferred.1.is_empty(), "deferrals carry the honest reason");
}

// ── D. partial completion ─────────────────────────────────────────────────

#[test]
fn g3_d_partial_preserves_successes_and_resumes() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-d12378",
            vec![
                img("good", true, &[]),
                img("bad", true, &[]),
                img("opt", false, &[]),
            ],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-d12378", &ctx(&parts)).unwrap();
    let good = member_job(&project, "pack-d12378", "good").unwrap();
    let bad = member_job(&project, "pack-d12378", "bad").unwrap();
    let opt = member_job(&project, "pack-d12378", "opt").unwrap();
    complete_job_with_asset(&project, &good, "a game asset called good");
    fail_job(&project, &bad, "TIMEOUT", "timed out", true);
    fail_job(&project, &opt, "IMAGE_PROVIDER_UNAVAILABLE", "down", false);
    // Retryable failure auto-authorizes: the failed required member goes
    // Ready while successes stand untouched.
    let out = advance_pack(&project, "pack-d12378", &ctx(&parts)).unwrap();
    assert!(out.retried.contains(&"bad".to_string()), "{out:?}");
    let pack = load_pack(&project, "pack-d12378").unwrap().unwrap();
    let good_m = pack.members.iter().find(|m| m.member_id == "good").unwrap();
    assert_eq!(good_m.member_state, MemberState::Completed);
    assert_eq!(good_m.job_id.as_deref(), Some(good.as_str()));
    // Successful and failed siblings keep distinct jobs and outputs.
    let bad2 = member_job(&project, "pack-d12378", "bad").unwrap();
    assert_ne!(bad, bad2);
    let opt_m = pack.members.iter().find(|m| m.member_id == "opt").unwrap();
    assert_eq!(opt_m.member_state, MemberState::Failed);
    let _ = opt;
}

#[test]
fn g3_d_restart_resumes_without_regenerating_successes() {
    let dir = tempfile::tempdir().unwrap();
    let proj = ProjectState::create(&dir.path().join("project"), "R10-G3").unwrap();
    plan_pack(
        &proj,
        &pack_spec(
            "pack-d7",
            vec![img("good", true, &[]), img("bad", true, &[])],
        ),
    )
    .unwrap();
    let parts = image_parts();
    advance_pack(&proj, "pack-d7", &ctx(&parts)).unwrap();
    let good = member_job(&proj, "pack-d7", "good").unwrap();
    complete_job_with_asset(&proj, &good, "a game asset called good");
    drop(proj);
    let proj = reopen(&dir);
    // Recovery reconciles rows without dispatching.
    let pack = recover_pack(&proj, "pack-d7").unwrap();
    assert_eq!(
        pack.members
            .iter()
            .find(|m| m.member_id == "good")
            .unwrap()
            .member_state,
        MemberState::Completed
    );
    let count: i64 = proj
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(count, 2);
    // Resume dispatches nothing new for the completed member.
    advance_pack(&proj, "pack-d7", &ctx(&parts)).unwrap();
    assert_eq!(
        member_job(&proj, "pack-d7", "good").as_deref(),
        Some(good.as_str())
    );
}

// ── E. retry ──────────────────────────────────────────────────────────────

#[test]
fn g3_e_retry_only_failed_member_preserves_siblings() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-e12",
            vec![img("good", true, &[]), img("bad", true, &[])],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-e12", &ctx(&parts)).unwrap();
    let good = member_job(&project, "pack-e12", "good").unwrap();
    let bad = member_job(&project, "pack-e12", "bad").unwrap();
    complete_job_with_asset(&project, &good, "a game asset called good");
    fail_job(&project, &bad, "TIMEOUT", "slow", true);
    advance_pack(&project, "pack-e12", &ctx(&parts)).unwrap();
    // The retry pass minted a distinct attempt id for `bad` only.
    let bad2 = member_job(&project, "pack-e12", "bad").unwrap();
    assert_ne!(bad, bad2);
    assert_eq!(
        member_job(&project, "pack-e12", "good").as_deref(),
        Some(good.as_str())
    );
    assert_eq!(
        load_pack(&project, "pack-e12")
            .unwrap()
            .unwrap()
            .members
            .iter()
            .find(|m| m.member_id == "good")
            .unwrap()
            .attempts,
        1
    );
    // Completing the retry settles the pack with both original outputs.
    complete_job_with_asset(&project, &bad2, "a game asset called bad");
    advance_pack(&project, "pack-e12", &ctx(&parts)).unwrap();
    assert_eq!(pack_state(&project, "pack-e12"), PackState::Completed);
}

#[test]
fn g3_e_retry_budget_and_single_retry_command() {
    let (_dir, project) = project();
    let parts = image_parts();
    let mut m = img("m", true, &[]);
    m.max_attempts = Some(2);
    plan_pack(&project, &pack_spec("pack-e45", vec![m])).unwrap();
    advance_pack(&project, "pack-e45", &ctx(&parts)).unwrap();
    let job1 = member_job(&project, "pack-e45", "m").unwrap();
    fail_job(&project, &job1, "TIMEOUT", "slow", true);
    recover_pack(&project, "pack-e45").unwrap();
    retry_member(&project, "pack-e45", "m").unwrap();
    advance_pack(&project, "pack-e45", &ctx(&parts)).unwrap();
    let job2 = member_job(&project, "pack-e45", "m").unwrap();
    assert_ne!(job1, job2);
    fail_job(&project, &job2, "TIMEOUT", "slow again", true);
    // Budget spent (2/2): no further authorization, explicit retry refused.
    assert!(
        authorize_pack_retries(&project, "pack-e45")
            .unwrap()
            .is_empty()
    );
    assert!(retry_member(&project, "pack-e45", "m").is_err());
    let pack = load_pack(&project, "pack-e45").unwrap().unwrap();
    assert_eq!(pack.members[0].attempts, 2);
}

#[test]
fn g3_e_retry_refusals() {
    let (_dir, proj) = project();
    let parts = image_parts();
    plan_pack(
        &proj,
        &pack_spec(
            "pack-e61011",
            vec![img("perm", true, &[]), img("done", true, &[])],
        ),
    )
    .unwrap();
    advance_pack(&proj, "pack-e61011", &ctx(&parts)).unwrap();
    let perm = member_job(&proj, "pack-e61011", "perm").unwrap();
    let done = member_job(&proj, "pack-e61011", "done").unwrap();
    fail_job(&proj, &perm, "IMAGE_PROMPT_INVALID", "bad prompt", false);
    complete_job_with_asset(&proj, &done, "a game asset called done");
    advance_pack(&proj, "pack-e61011", &ctx(&parts)).unwrap();
    // Non-retryable kind: no authorization, explicit retry refused.
    assert!(
        authorize_pack_retries(&proj, "pack-e61011")
            .unwrap()
            .is_empty()
    );
    assert!(retry_member(&proj, "pack-e61011", "perm").is_err());
    // Completed members are never retried.
    assert!(retry_member(&proj, "pack-e61011", "done").is_err());
    // Worker-refused rows (retryable=0) are never authorized.
    let (_dir2, proj2) = project();
    plan_pack(&proj2, &pack_spec("pack-e611b", vec![img("m", true, &[])])).unwrap();
    advance_pack(&proj2, "pack-e611b", &ctx(&parts)).unwrap();
    let job = member_job(&proj2, "pack-e611b", "m").unwrap();
    fail_job(&proj2, &job, "TIMEOUT", "slow", false);
    assert!(
        authorize_pack_retries(&proj2, "pack-e611b")
            .unwrap()
            .is_empty()
    );
    // Live previous attempts block retry.
    let (_dir3, proj3) = project();
    plan_pack(&proj3, &pack_spec("pack-e611c", vec![img("m", true, &[])])).unwrap();
    advance_pack(&proj3, "pack-e611c", &ctx(&parts)).unwrap();
    let job = member_job(&proj3, "pack-e611c", "m").unwrap();
    proj3
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='running', retryable=1 WHERE job_id=?1",
                rusqlite::params![job],
            )
        })
        .unwrap();
    proj3.with_db(|db| {
        db.execute(
            "UPDATE pack_members SET member_state='failed', error_kind='timeout', error_detail='x' WHERE member_id='m'",
            [],
        )
    })
    .unwrap();
    assert!(retry_member(&proj3, "pack-e611c", "m").is_err());
}

#[test]
fn g3_e_concurrent_retry_has_one_winner() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(&project, &pack_spec("pack-e7", vec![img("m", true, &[])])).unwrap();
    advance_pack(&project, "pack-e7", &ctx(&parts)).unwrap();
    let job = member_job(&project, "pack-e7", "m").unwrap();
    fail_job(&project, &job, "TIMEOUT", "slow", true);
    // Observe the failure first (recovery reconciles rows without
    // dispatching); then race the authorization across 8 threads.
    recover_pack(&project, "pack-e7").unwrap();
    assert_eq!(member_state(&project, "pack-e7", "m"), MemberState::Failed);
    let shared = Arc::new(project);
    let barrier = Arc::new(Barrier::new(8));
    let total: usize = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let shared = shared.clone();
            let barrier = barrier.clone();
            handles.push(scope.spawn(move || {
                barrier.wait();
                authorize_pack_retries(&shared, "pack-e7").unwrap().len()
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(total, 1, "exactly one thread authorizes the retry");
    let pack = load_pack(&shared, "pack-e7").unwrap().unwrap();
    assert_eq!(pack.members[0].member_state, MemberState::Ready);
}

#[test]
fn g3_e_retry_does_not_regenerate_downstream_success() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-e13",
            vec![img("a", true, &[]), img("b", true, &["a"])],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-e13", &ctx(&parts)).unwrap();
    // Fail the upstream before the downstream ever runs. The failure is
    // retryable with budget left, so the downstream stays pending
    // (Planned — never Failed, never Blocked) while only the upstream
    // retries. A retry revives exactly the failed member.
    let job_a = member_job(&project, "pack-e13", "a").unwrap();
    fail_job(&project, &job_a, "TIMEOUT", "slow", true);
    let out = advance_pack(&project, "pack-e13", &ctx(&parts)).unwrap();
    assert!(out.retried.contains(&"a".to_string()), "{out:?}");
    let job_a2 = member_job(&project, "pack-e13", "a").unwrap();
    assert_ne!(job_a, job_a2);
    assert_eq!(
        member_state(&project, "pack-e13", "b"),
        MemberState::Planned
    );
    assert_eq!(member_job(&project, "pack-e13", "b"), None);
    complete_job_with_asset(&project, &job_a2, "a game asset called a");
    let out = advance_pack(&project, "pack-e13", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
    assert_eq!(
        member_state(&project, "pack-e13", "b"),
        MemberState::Running
    );
}

// ── F. provenance ─────────────────────────────────────────────────────────

#[test]
fn g3_f_foreign_pack_project_and_output_rejected() {
    let (dir, project) = project();
    plan_pack(&project, &pack_spec("pack-f123", vec![img("m", true, &[])])).unwrap();
    // A pack from another project cannot be loaded or driven here.
    let other = ProjectState::create(&dir.path().join("other"), "other").unwrap();
    assert!(load_pack(&other, "pack-f123").unwrap().is_none());
    assert!(advance_pack(&other, "pack-f123", &ctx(&image_parts())).is_err());
    // A foreign output (asset owned by another project) fails validation.
    let parts = image_parts();
    advance_pack(&project, "pack-f123", &ctx(&parts)).unwrap();
    let job = member_job(&project, "pack-f123", "m").unwrap();
    project
        .with_db(|db| {
            db.execute(
                "UPDATE jobs SET status='completed' WHERE job_id=?1",
                rusqlite::params![job],
            )
        })
        .unwrap();
    let foreign_asset = uuid::Uuid::now_v7().to_string();
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type) VALUES (?1,'someone-else','x.png','/x',1,'q',1,'ready','generated')",
                rusqlite::params![foreign_asset],
            )
            .unwrap();
            db.execute(
                "INSERT INTO asset_provenance (asset_id, source_type, provider_id, provider_version, prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) VALUES (?1,'generated','local.a1111','t','p',0,1,'{}',?2,1)",
                rusqlite::params![foreign_asset, job],
            )
            .unwrap();
            db.execute(
                "UPDATE pack_members SET member_state='completed', output_asset_id=?1 WHERE member_id='m'",
                rusqlite::params![foreign_asset],
            )
        })
        .unwrap();
    let report = validate_pack(&project, "pack-f123").unwrap();
    assert_eq!(report.verdict, "invalid", "{report:?}");
}

#[test]
fn g3_f_duplicate_output_and_cancelled_success_rejected() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec("pack-f89", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    advance_pack(&project, "pack-f89", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-f89", "a").unwrap();
    let jb = member_job(&project, "pack-f89", "b").unwrap();
    let asset = complete_job_with_asset(&project, &ja, "a game asset called a");
    complete_job_with_asset(&project, &jb, "a game asset called b");
    // Reconcile output linkage before planting the duplicate.
    recover_pack(&project, "pack-f89").unwrap();
    // Assign the same output to both members: validation refuses.
    project
        .with_db(|db| {
            db.execute(
                "UPDATE pack_members SET member_state='completed', output_asset_id=?1 WHERE member_id='b'",
                rusqlite::params![asset],
            )
        })
        .unwrap();
    let report = validate_pack(&project, "pack-f89").unwrap();
    assert_eq!(report.verdict, "invalid");
    assert!(
        report
            .checks
            .iter()
            .any(|(id, ok, _)| id == "outputs_unique" && !ok)
    );
}

// ── G. final validation ───────────────────────────────────────────────────

#[test]
fn g3_g_complete_valid_pack_passes_and_validator_idempotent() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-g111",
            vec![img("a", true, &[]), img("b", true, &["a"])],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-g111", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-g111", "a").unwrap();
    complete_job_with_asset(&project, &ja, "a game asset called a");
    advance_pack(&project, "pack-g111", &ctx(&parts)).unwrap();
    let jb = member_job(&project, "pack-g111", "b").unwrap();
    complete_job_with_asset(&project, &jb, "a game asset called b");
    advance_pack(&project, "pack-g111", &ctx(&parts)).unwrap();
    let first = validate_pack(&project, "pack-g111").unwrap();
    let second = validate_pack(&project, "pack-g111").unwrap();
    assert_eq!(first.verdict, "valid", "{first:?}");
    assert_eq!(second.verdict, "valid");
    assert!(first.checks.iter().all(|(_, ok, _)| *ok));
    assert!(first.passed());
}

#[test]
fn g3_g_incomplete_and_unapproved_packs_do_not_release() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec("pack-g29", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    // Nothing completed yet: non-releasable.
    let report = validate_pack(&project, "pack-g29").unwrap();
    assert_eq!(report.verdict, "non_releasable", "{report:?}");
    // Pending member approval blocks release even after work completes.
    let spec = PackSpec {
        pack_id: "pack-g9x".into(),
        goal: "g".into(),
        style: StyleSpec::default(),
        reference_ids: vec![],
        pack_approval_required: false,
        members: vec![MemberSpec {
            member_id: "m".into(),
            capability: "image".into(),
            prompt: "x".into(),
            required: true,
            depends_on: vec![],
            optional_depends_on: vec![],
            style_override: BTreeMap::new(),
            approval_required: true,
            max_attempts: None,
        }],
    };
    plan_pack(&project, &spec).unwrap();
    let report = validate_pack(&project, "pack-g9x").unwrap();
    assert_eq!(report.verdict, "awaiting_approval", "{report:?}");
    let _ = parts;
}

// ── H. cancellation ───────────────────────────────────────────────────────

#[test]
fn g3_h_pack_and_member_cancellation() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-h123678",
            vec![
                img("a", true, &[]),
                img("b", true, &[]),
                img("c", true, &["a"]),
            ],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-h123678", &ctx(&parts)).unwrap();
    // Member cancellation touches only that member; its dependent blocks.
    let (pack, live) = cancel_member(&project, "pack-h123678", "a").unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(
        pack.members
            .iter()
            .find(|m| m.member_id == "a")
            .unwrap()
            .member_state,
        MemberState::Cancelled
    );
    assert_eq!(
        member_state(&project, "pack-h123678", "c"),
        MemberState::Blocked
    );
    // Unrelated member untouched.
    assert_eq!(
        member_state(&project, "pack-h123678", "b"),
        MemberState::Running
    );
    // Cancellation is idempotent.
    let (pack2, live2) = cancel_member(&project, "pack-h123678", "a").unwrap();
    assert!(live2.is_empty());
    assert_eq!(
        pack2
            .members
            .iter()
            .find(|m| m.member_id == "a")
            .unwrap()
            .member_state,
        MemberState::Cancelled
    );
    // Completing the unrelated member settles the pack Failed (required
    // member `a` was cancelled, nothing left dispatchable). Cancelling a
    // terminal pack is a no-op success that preserves completed work —
    // the G1 terminal-cancel discipline.
    let jb = member_job(&project, "pack-h123678", "b").unwrap();
    complete_job_with_asset(&project, &jb, "a game asset called b");
    advance_pack(&project, "pack-h123678", &ctx(&parts)).unwrap();
    assert_eq!(pack_state(&project, "pack-h123678"), PackState::Failed);
    let (pack, live) = cancel_pack(&project, "pack-h123678").unwrap();
    assert_eq!(pack.state, PackState::Failed);
    assert!(live.is_empty());
    assert_eq!(
        pack.members
            .iter()
            .find(|m| m.member_id == "b")
            .unwrap()
            .member_state,
        MemberState::Completed
    );
    // Restart after the terminal outcome dispatches nothing.
    let out = advance_pack(&project, "pack-h123678", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
    // Cancelling a Running pack parks it: members cancel, completed
    // members (none here yet) would be preserved, restart stays quiet.
    plan_pack(
        &project,
        &pack_spec(
            "pack-h123678b",
            vec![img("x", true, &[]), img("y", true, &[])],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-h123678b", &ctx(&parts)).unwrap();
    let (pack, _) = cancel_pack(&project, "pack-h123678b").unwrap();
    assert_eq!(pack.state, PackState::Cancelled);
    assert!(
        pack.members
            .iter()
            .all(|m| m.member_state == MemberState::Cancelled)
    );
    let out = advance_pack(&project, "pack-h123678b", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
}

#[test]
fn g3_h_completed_members_survive_cancellation() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec("pack-h6", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    advance_pack(&project, "pack-h6", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-h6", "a").unwrap();
    complete_job_with_asset(&project, &ja, "a game asset called a");
    advance_pack(&project, "pack-h6", &ctx(&parts)).unwrap();
    cancel_pack(&project, "pack-h6").unwrap();
    let pack = load_pack(&project, "pack-h6").unwrap().unwrap();
    let a = pack.members.iter().find(|m| m.member_id == "a").unwrap();
    assert_eq!(a.member_state, MemberState::Completed);
    assert!(a.output_asset_id.is_some());
    // Completed members cannot be individually cancelled.
    assert!(cancel_member(&project, "pack-h6", "a").is_err());
}

// ── I. concurrency ────────────────────────────────────────────────────────

#[test]
fn g3_i_two_drivers_dispatch_each_member_once() {
    let (_dir, project) = project();
    plan_pack(
        &project,
        &pack_spec(
            "pack-i12",
            vec![
                img("a", true, &[]),
                img("b", true, &[]),
                img("c", true, &[]),
                img("d", true, &[]),
            ],
        ),
    )
    .unwrap();
    let shared = Arc::new(project);
    let barrier = Arc::new(Barrier::new(2));
    // Race rounds: a concurrent driver may reset the other's in-flight
    // claim (its row has not materialized yet); the loser defers and the
    // deterministic identity converges on the next pass — exactly the G1
    // triage discipline. One round proves no duplication; follow-up
    // single-threaded passes prove convergence.
    for _ in 0..3 {
        std::thread::scope(|scope| {
            // Each driver builds its own dispatch context (own sealed probe);
            // only the shared project handle crosses threads — the same
            // in-process driver topology as production.
            let h1 = scope.spawn(|| {
                let parts = image_parts();
                barrier.wait();
                advance_pack(&shared, "pack-i12", &ctx(&parts)).unwrap()
            });
            let h2 = scope.spawn(|| {
                let parts = image_parts();
                barrier.wait();
                advance_pack(&shared, "pack-i12", &ctx(&parts)).unwrap()
            });
            (h1.join().unwrap(), h2.join().unwrap())
        });
    }
    // Single-threaded follow-up converges fully: every member linked,
    // no duplicates, no budget overspend.
    let parts = image_parts();
    for _ in 0..8 {
        let out = advance_pack(&shared, "pack-i12", &ctx(&parts)).unwrap();
        if out.dispatched.is_empty() {
            break;
        }
    }
    let count: i64 = shared
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(count, 4);
    let pack = load_pack(&shared, "pack-i12").unwrap().unwrap();
    assert!(pack.members.iter().all(|m| m.job_id.is_some()));
    assert_eq!(pack.members.iter().map(|m| m.attempts).sum::<u32>(), 4);
}

#[test]
fn g3_i_cancel_races_dispatch_without_duplication() {
    let (_dir, project) = project();
    plan_pack(
        &project,
        &pack_spec("pack-i4", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    let shared = Arc::new(project);
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        let s = shared.clone();
        let b = barrier.clone();
        scope.spawn(move || {
            let parts = image_parts();
            b.wait();
            let _ = advance_pack(&s, "pack-i4", &ctx(&parts));
        });
        let s = shared.clone();
        let b = barrier.clone();
        scope.spawn(move || {
            b.wait();
            let _ = cancel_pack(&s, "pack-i4");
        });
    });
    // Either the dispatch won (jobs exist, members running/cancelled) or
    // the cancel won (no jobs): both are consistent, never duplicated.
    let count: i64 = shared
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
        .unwrap();
    assert!(count <= 2);
    let pack = load_pack(&shared, "pack-i4").unwrap().unwrap();
    for m in &pack.members {
        if m.job_id.is_some() {
            assert!(m.attempts >= 1);
        }
    }
    // The pack state agrees with its members: no Completed with work pending.
    let report = validate_pack(&shared, "pack-i4").unwrap();
    assert_ne!(report.verdict, "valid");
}

#[test]
fn g3_i_recovery_rails_live_execution() {
    let dir = tempfile::tempdir().unwrap();
    let proj = ProjectState::create(&dir.path().join("project"), "R10-G3").unwrap();
    let parts = image_parts();
    plan_pack(
        &proj,
        &pack_spec("pack-i7", vec![img("a", true, &[]), img("b", true, &["a"])]),
    )
    .unwrap();
    advance_pack(&proj, "pack-i7", &ctx(&parts)).unwrap();
    let job_a = member_job(&proj, "pack-i7", "a").unwrap();
    drop(proj);
    // Restart while the job is still queued: recovery adopts, never dupes.
    let proj = reopen(&dir);
    let pack = recover_pack(&proj, "pack-i7").unwrap();
    assert_eq!(
        pack.members
            .iter()
            .find(|m| m.member_id == "a")
            .unwrap()
            .job_id
            .as_deref(),
        Some(job_a.as_str())
    );
    let out = advance_pack(&proj, "pack-i7", &ctx(&parts)).unwrap();
    assert!(
        out.dispatched.is_empty(),
        "nothing new while upstream still runs: {out:?}"
    );
    let count: i64 = proj
        .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn g3_i_repeated_commands_are_idempotent_or_refuse() {
    let (_dir, project) = project();
    plan_pack(&project, &pack_spec("pack-i10", vec![img("m", true, &[])])).unwrap();
    // Approvals idempotent.
    approve_pack(&project, "pack-i10", "owner").unwrap();
    approve_pack(&project, "pack-i10", "owner").unwrap();
    // Cancelling twice is safe.
    cancel_pack(&project, "pack-i10").unwrap();
    let (pack, live) = cancel_pack(&project, "pack-i10").unwrap();
    assert_eq!(pack.state, PackState::Cancelled);
    assert!(live.is_empty());
    // Retry of a non-failed member refuses.
    assert!(retry_member(&project, "pack-i10", "m").is_err());
    // Unknown member/pack ids refuse loudly.
    assert!(retry_member(&project, "pack-i10", "ghost").is_err());
    assert!(cancel_member(&project, "pack-i10", "ghost").is_err());
    assert!(approve_member(&project, "pack-i10", "ghost", "owner").is_err());
}

// ── determinism / identity ────────────────────────────────────────────────

#[test]
fn g3_ids_are_deterministic_and_namespaced() {
    let a = pack_attempt_job_id("pack-x", "m", 1);
    assert_eq!(a, pack_attempt_job_id("pack-x", "m", 1));
    assert_ne!(a, pack_attempt_job_id("pack-x", "m", 2));
    assert_ne!(a, pack_attempt_job_id("pack-x", "other", 1));
    assert!(uuid::Uuid::parse_str(&a).is_ok());
}

#[test]
fn g3_spent_budget_fails_through_the_driver_with_reason() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-budget",
            vec![img("m", true, &[]), img("dep", true, &["m"])],
        ),
    )
    .unwrap();
    // Spend the budget out of band (e.g. an operator lowered it): the
    // driver fails the member honestly instead of dispatching forever,
    // blocks the required dependent, and reports the reason.
    project
        .with_db(|db| db.execute("UPDATE pack_members SET attempts=2 WHERE member_id='m'", []))
        .unwrap();
    let out = advance_pack(&project, "pack-budget", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
    assert_eq!(out.failed.len(), 1);
    assert_eq!(out.failed[0].0, "m");
    assert!(!out.failed[0].1.is_empty());
    assert_eq!(
        member_state(&project, "pack-budget", "m"),
        MemberState::Failed
    );
    assert_eq!(
        member_state(&project, "pack-budget", "dep"),
        MemberState::Blocked
    );
}

#[test]
fn g3_member_approval_bound_to_revision_and_driver_gated() {
    let (_dir, project) = project();
    let parts = image_parts();
    let spec = PackSpec {
        pack_id: "pack-m1".into(),
        goal: "g".into(),
        style: StyleSpec::default(),
        reference_ids: vec![],
        pack_approval_required: false,
        members: vec![MemberSpec {
            member_id: "m".into(),
            capability: "image".into(),
            prompt: "a shrine".into(),
            required: true,
            depends_on: vec![],
            optional_depends_on: vec![],
            style_override: BTreeMap::new(),
            approval_required: true,
            max_attempts: None,
        }],
    };
    plan_pack(&project, &spec).unwrap();
    // Member approval gates dispatch.
    let out = advance_pack(&project, "pack-m1", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
    let pack = approve_member(&project, "pack-m1", "m", "owner").unwrap();
    let approved = pack.members.iter().find(|m| m.member_id == "m").unwrap();
    assert!(approved.approved_at_ms.is_some());
    assert_eq!(approved.approved_revision, Some(1));
    let out = advance_pack(&project, "pack-m1", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
}

#[test]
fn g3_migration_additive_fresh_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let proj = ProjectState::create(&dir.path().join("project"), "R10-G3").unwrap();
    let version: i64 = proj
        .with_db(|db| {
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
        })
        .unwrap();
    assert_eq!(version, 44);
    plan_pack(&proj, &pack_spec("pack-mig", vec![img("m", true, &[])])).unwrap();
    drop(proj);
    let proj = reopen(&dir);
    let version: i64 = proj
        .with_db(|db| {
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
        })
        .unwrap();
    assert_eq!(version, 44, "reopen must not re-apply or skip migrations");
    let pack = load_pack(&proj, "pack-mig").unwrap().unwrap();
    assert_eq!(pack.members.len(), 1);
}

#[test]
fn g3_genre_agnostic_planning_covers_styles() {
    let (_dir, project) = project();
    for (pack_id, theme) in [
        ("pack-racing", "neon racing hover-bike"),
        ("pack-horror", "abandoned horror asylum"),
        ("pack-scifi", "orbital sci-fi station"),
        ("pack-anime", "anime school rooftop"),
        ("pack-lowpoly", "low-poly desert outpost"),
        ("pack-arch", "brutalist architectural pavilion"),
    ] {
        let mut style = StyleSpec::default();
        style.values.insert("theme".into(), theme.into());
        // Member ids are globally unique in storage: prefix them per pack.
        let hero = format!("{pack_id}-hero");
        let prop = format!("{pack_id}-prop");
        let spec = PackSpec {
            pack_id: pack_id.into(),
            goal: format!("build a {theme} asset pack"),
            style,
            reference_ids: vec![],
            pack_approval_required: false,
            members: vec![img(&hero, true, &[]), img(&prop, false, &[&hero])],
        };
        let pack = plan_pack(&project, &spec).unwrap();
        assert_eq!(pack.members.len(), 2);
        let eff = effective_input(&pack, &pack.members[0]).unwrap();
        assert!(eff.contains(theme), "{eff}");
    }
}

#[test]
fn g3_invalidate_downstream_policy() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec(
            "pack-inv",
            vec![
                img("a", true, &[]),
                img("b", true, &["a"]),
                img("c", true, &["b"]),
            ],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-inv", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-inv", "a").unwrap();
    complete_job_with_asset(&project, &ja, "a game asset called a");
    advance_pack(&project, "pack-inv", &ctx(&parts)).unwrap();
    let jb = member_job(&project, "pack-inv", "b").unwrap();
    complete_job_with_asset(&project, &jb, "a game asset called b");
    // Revising the root with explicit downstream invalidation resets only
    // the affected chain; unaffected members would be preserved (here the
    // whole chain is affected, so b and c reset while a stays complete).
    let affected = invalidate_downstream(&project, "pack-inv", "a", false).unwrap();
    assert!(affected.contains(&"b".to_string()));
    assert!(affected.contains(&"c".to_string()));
    assert_eq!(
        member_state(&project, "pack-inv", "a"),
        MemberState::Completed
    );
    let _ = parts;
}

#[test]
fn g3_failure_kinds_classify_and_gate_retry() {
    assert!(FailureKind::Timeout.is_retryable());
    assert!(FailureKind::ProviderUnavailable.is_retryable());
    assert!(FailureKind::Recoverable.is_retryable());
    assert!(!FailureKind::PermissionDenied.is_retryable());
    assert!(!FailureKind::Unknown.is_retryable());
    assert!(!FailureKind::Permanent.is_retryable());
    assert_eq!(
        crate::orchestrator::classify_job_failure(Some("IMAGE_PROVIDER_UNREACHABLE"), None),
        FailureKind::ProviderUnavailable
    );
    assert_eq!(
        crate::orchestrator::classify_job_failure(Some("NO_SUCH_CODE"), None),
        FailureKind::Unknown
    );
    assert_eq!(TaskCapability::parse("image"), Some(TaskCapability::Image));
}
