//! R10-G4: pack orchestration stress, integrity & concurrency hardening.
//!
//! G4 is NOT a feature phase. These tests attack the G1/G2/G3 canonical
//! paths (creation, claim, collision adoption, retry, recovery, pack
//! driver, approval, cancellation, provenance, validation, SQLite) with
//! deterministic barrier-scheduled concurrency, repeated execution, and
//! seeded randomized operation sequences.
//!
//! Isolation model (also the answer to the G3 flake question): every test
//! owns an isolated temporary project database; pack IDs may repeat across
//! tests because no state is ever shared. Cross-test contamination is
//! proven absent by construction plus dedicated isolation tests below.
//! Concurrency inside a test uses barriers and channels over one shared
//! `ProjectState` handle (`std::thread::scope`) — never sleeps as proof.
//! No GPU, no real providers, no network beyond loopback mock fixtures.

use crate::asset_pack::{
    MemberSpec, MemberState, PackSpec, PackState, StyleSpec, advance_pack, approve_member,
    approve_pack, authorize_pack_retries, cancel_member, cancel_pack, load_pack,
    pack_attempt_job_id, plan_pack, recover_pack, retry_member, revise_member, validate_pack,
};
use crate::hardware::HardwareSnapshot;
use crate::orchestrator::FailureKind;
use crate::project::ProjectState;
use crate::providers::{HealthState, ProviderRegistry};
use rusqlite::OptionalExtension;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Barrier};

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "R10-G4").unwrap();
    (dir, state)
}

struct ImageParts {
    _server: test_support::MockHttpServer,
    config: crate::image_generation::ImageProviderConfig,
    registry: ProviderRegistry,
    snapshot: HardwareSnapshot,
}

fn probe_body() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "sd_model_checkpoint": "fixture.safetensors",
        "sd_models": [],
    }))
    .unwrap()
}

/// One mock probe with a budget sized for TTL-expiry re-probes.
///
/// R10-FINAL-INTEGRATION: `verify_a1111` caches sealed evidence for 5 s
/// process-wide. Under full-suite parallel load a test thread can stall
/// past the TTL between dispatches, forcing a fresh HTTP probe per
/// dispatch. The old two-answer server then went silent mid-test and the
/// (correct, fail-closed) Offline refusal surfaced as a dispatch deferral.
/// A 32-exchange budget covers every verify this module can perform
/// (setup + worst-case dispatch/round counts + stall re-probes) while
/// staying bounded and deterministic. Production code is unchanged: the
/// refusal path it exposed behaved exactly as designed.
fn image_parts() -> ImageParts {
    big_parts(32)
}

/// High-volume mock probe for tests that dispatch dozens of times in one
/// test: every exchange answers the sealed fixture shape.
fn big_parts(exchanges: usize) -> ImageParts {
    let server = test_support::MockHttpServer::serve_with(exchanges, move |_, _| {
        test_support::ok_response(&probe_body())
    });
    let config = crate::image_generation::ImageProviderConfig {
        enabled: true,
        base_url: server.base_url().to_string(),
        timeout_seconds: 5,
        ..crate::image_generation::ImageProviderConfig::default()
    };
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

fn attempts_of(project: &ProjectState, pack_id: &str, member_id: &str) -> u32 {
    load_pack(project, pack_id)
        .unwrap()
        .unwrap()
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .unwrap()
        .attempts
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

fn job_rows(project: &ProjectState, job_id: &str) -> i64 {
    project
        .with_db(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
        })
        .unwrap()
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

fn job_prompt(project: &ProjectState, job_id: &str) -> Option<String> {
    let payload: Option<String> = project
        .with_db(|db| {
            db.query_row(
                "SELECT payload_json FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
            .optional()
        })
        .unwrap();
    payload.and_then(|p| {
        serde_json::from_str::<serde_json::Value>(&p)
            .ok()?
            .get("request")?
            .get("prompt")?
            .as_str()
            .map(str::to_string)
    })
}

// ── A. isolation: the G3 flake question ───────────────────────────────────
// The single historical failure referenced another test's pack id. Every
// test below proves the isolation property that rules out cross-test
// contamination: separate tempdir databases share nothing, so identical
// pack ids in different projects can never observe each other.

#[test]
fn g4_same_pack_id_two_projects_fully_isolated() {
    let (_d1, p1) = project();
    let (_d2, p2) = project();
    for p in [&p1, &p2] {
        plan_pack(
            p,
            &pack_spec("pack-same", vec![img("a", true, &[])]).clone(),
        )
        .unwrap();
    }
    // Same pack id, different members per project would collide if shared.
    let parts = image_parts();
    advance_pack(&p1, "pack-same", &ctx(&parts)).unwrap();
    // p2 untouched: still planned, no jobs, no linkage leakage.
    assert_eq!(
        member_state(&p2, "pack-same", "a"),
        MemberState::Planned,
        "project 2 must not observe project 1's dispatch"
    );
    assert!(member_job(&p2, "pack-same", "a").is_none());
    let j1 = member_job(&p1, "pack-same", "a").unwrap();
    complete_job_with_asset(&p1, &j1, "a game asset called a");
    advance_pack(&p1, "pack-same", &ctx(&parts)).unwrap();
    assert_eq!(member_state(&p1, "pack-same", "a"), MemberState::Completed);
    assert_eq!(member_state(&p2, "pack-same", "a"), MemberState::Planned);
    assert_eq!(
        job_rows(&p2, &j1),
        0,
        "job ids never cross project databases"
    );
}

#[test]
fn g4_eight_projects_parallel_no_shared_state() {
    let barrier = Arc::new(Barrier::new(8));
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let barrier = barrier.clone();
            handles.push(s.spawn(move || {
                let (_dir, p) = project();
                // NOTE: pack id intentionally identical in all threads.
                plan_pack(&p, &pack_spec("pack-shared-id", vec![img("m", true, &[])])).unwrap();
                barrier.wait();
                let parts = image_parts();
                let out = advance_pack(&p, "pack-shared-id", &ctx(&parts)).unwrap();
                let pack = load_pack(&p, "pack-shared-id").unwrap().unwrap();
                assert_eq!(pack.members.len(), 1);
                assert_eq!(pack.members[0].attempts, 1);
                assert_eq!(out.dispatched.len(), 1);
                // Every project dispatches its OWN job identity.
                let jid = pack_attempt_job_id("pack-shared-id", "m", 1);
                assert_eq!(out.dispatched[0], jid);
                assert_eq!(job_rows(&p, &jid), 1);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
    });
}

// ── B. canonical creation & claim stress ──────────────────────────────────

#[test]
fn g4_eight_drivers_one_member_single_job() {
    let (_dir, project) = project();
    plan_pack(&project, &pack_spec("pack-b8", vec![img("m", true, &[])])).unwrap();
    let barrier = Arc::new(Barrier::new(8));
    let pr = &project;
    let outcomes = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let b = barrier.clone();
            handles.push(s.spawn(move || {
                let parts = image_parts();
                b.wait();
                advance_pack(pr, "pack-b8", &ctx(&parts)).unwrap()
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let jid = pack_attempt_job_id("pack-b8", "m", 1);
    assert_eq!(job_rows(&project, &jid), 1, "exactly one canonical job row");
    assert_eq!(
        attempts_of(&project, "pack-b8", "m"),
        1,
        "attempt minted once"
    );
    let mut seen = BTreeSet::new();
    for out in &outcomes {
        for j in &out.dispatched {
            seen.insert(j.clone());
        }
    }
    assert_eq!(
        seen,
        BTreeSet::from([jid.clone()]),
        "all drivers converge on one job"
    );
    assert_eq!(member_state(&project, "pack-b8", "m"), MemberState::Running);
    assert_eq!(
        member_job(&project, "pack-b8", "m").as_deref(),
        Some(jid.as_str())
    );
}

#[test]
fn g4_claim_vs_cancel_pack_converges_without_duplicates() {
    // Regression test for a genuine race found by this harness: a cancel
    // landing between an advance's state load and its pack-state persist
    // used to abort the driver with "illegal pack transition to running".
    // The convergent refresh now absorbs the race; repeat the collision
    // to prove it stays absorbed.
    for round in 0..8 {
        let pack_id = format!("pack-bc-{round}");
        let (_dir, project) = project();
        plan_pack(
            &project,
            &pack_spec(&pack_id, vec![img("a", true, &[]), img("b", true, &[])]),
        )
        .unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let pr = &project;
        let pid = pack_id.clone();
        let (r_advance, r_cancel) = std::thread::scope(|s| {
            let b = barrier.clone();
            let pid1 = pid.clone();
            let h1 = s.spawn(move || {
                let parts = image_parts();
                b.wait();
                advance_pack(pr, &pid1, &ctx(&parts)).unwrap()
            });
            let b = barrier.clone();
            let pid2 = pid.clone();
            let h2 = s.spawn(move || {
                b.wait();
                cancel_pack(pr, &pid2).unwrap()
            });
            (h1.join().unwrap(), h2.join().unwrap())
        });
        let _ = (r_advance, r_cancel);
        // No driver error is the regression assertion: both orders must
        // converge without an illegal-transition abort.
        let pack = load_pack(&project, &pack_id).unwrap().unwrap();
        assert!(
            matches!(
                pack.state,
                PackState::Cancelled
                    | PackState::Running
                    | PackState::PartiallyComplete
                    | PackState::Completed
                    | PackState::Failed
            ),
            "round {round}: unexpected state {:?}",
            pack.state
        );
    }
    // One pack driven to quiescence for the duplicate/budget assertions.
    // Drive to quiescence honestly: complete anything still running, then
    // advance; a cancelled pack must never resume.
    let (_dir_q, project_q) = project();
    plan_pack(
        &project_q,
        &pack_spec("pack-bc-q", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    cancel_pack(&project_q, "pack-bc-q").unwrap();
    let parts = image_parts();
    for _ in 0..6 {
        let pack = load_pack(&project_q, "pack-bc-q").unwrap().unwrap();
        if pack.state == PackState::Cancelled {
            break;
        }
        for m in &pack.members {
            if m.member_state == MemberState::Running
                && let Some(jid) = m.job_id.clone()
            {
                complete_job_with_asset(
                    &project_q,
                    &jid,
                    &format!("a game asset called {}", m.member_id),
                );
            }
        }
        advance_pack(&project_q, "pack-bc-q", &ctx(&parts)).unwrap();
    }
    let pack = load_pack(&project_q, "pack-bc-q").unwrap().unwrap();
    for m in &pack.members {
        let rows = m
            .job_id
            .as_ref()
            .map(|j| job_rows(&project_q, j))
            .unwrap_or(0);
        assert!(rows <= 1, "no duplicate job rows for {}", m.member_id);
        assert!(
            m.attempts <= m.max_attempts,
            "budget intact for {}",
            m.member_id
        );
    }
    if pack.state == PackState::Cancelled {
        let report = validate_pack(&project_q, "pack-bc-q").unwrap();
        assert_ne!(
            report.verdict, "valid",
            "cancelled pack never releases as valid: {report:?}"
        );
        // Cancelled work never resumes.
        let out = advance_pack(&project_q, "pack-bc-q", &ctx(&parts)).unwrap();
        assert!(out.dispatched.is_empty());
    }
}

#[test]
fn g4_restart_windows_no_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project");
    let p = ProjectState::create(&path, "R10-G4").unwrap();
    plan_pack(
        &p,
        &pack_spec("pack-br", vec![img("a", true, &[]), img("b", true, &["a"])]),
    )
    .unwrap();
    let parts = image_parts();
    advance_pack(&p, "pack-br", &ctx(&parts)).unwrap();
    let ja = member_job(&p, "pack-br", "a").unwrap();
    drop(p);
    // Crash between claim/creation and completion: recovery must adopt,
    // never duplicate.
    let p = ProjectState::open(&path).unwrap();
    recover_pack(&p, "pack-br").unwrap();
    advance_pack(&p, "pack-br", &ctx(&parts)).unwrap();
    assert_eq!(member_job(&p, "pack-br", "a").as_deref(), Some(ja.as_str()));
    assert_eq!(job_rows(&p, &ja), 1);
    complete_job_with_asset(&p, &ja, "a game asset called a");
    drop(p);
    // Crash between completion and sync: recovery observes the row.
    let p = ProjectState::open(&path).unwrap();
    recover_pack(&p, "pack-br").unwrap();
    assert_eq!(member_state(&p, "pack-br", "a"), MemberState::Completed);
    advance_pack(&p, "pack-br", &ctx(&parts)).unwrap();
    // Diagnostic context (not a retry): if a transient dispatch deferral
    // ever recurs under extreme machine load, the panic names the member
    // states and job rows instead of a bare None.
    let jb = member_job(&p, "pack-br", "b").unwrap_or_else(|| {
        panic!(
            "member b has no linked job after post-restart advance: {:?}",
            load_pack(&p, "pack-br").unwrap().unwrap().members
        )
    });
    assert_eq!(attempts_of(&p, "pack-br", "b"), 1);
    complete_job_with_asset(&p, &jb, "a game asset called b");
    advance_pack(&p, "pack-br", &ctx(&parts)).unwrap();
    let pack = load_pack(&p, "pack-br").unwrap().unwrap();
    assert_eq!(pack.state, PackState::Completed);
    assert_eq!(job_rows(&p, &ja), 1);
    assert_eq!(job_rows(&p, &jb), 1);
    let report = validate_pack(&p, "pack-br").unwrap();
    assert_eq!(report.verdict, "valid", "{report:?}");
}

#[test]
fn g4_repeated_advance_is_idempotent() {
    let (_dir, project) = project();
    let parts = big_parts(64);
    plan_pack(
        &project,
        &pack_spec("pack-bi", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    for _ in 0..20 {
        advance_pack(&project, "pack-bi", &ctx(&parts)).unwrap();
    }
    for m in ["a", "b"] {
        let jid = pack_attempt_job_id("pack-bi", m, 1);
        assert_eq!(job_rows(&project, &jid), 1, "no duplicate jobs for {m}");
        assert_eq!(attempts_of(&project, "pack-bi", m), 1);
    }
}

// ── C. collision gate stress ──────────────────────────────────────────────

#[test]
fn g4_stale_linkage_resets_and_converges() {
    let (_dir, project) = project();
    let parts = big_parts(64);
    plan_pack(&project, &pack_spec("pack-cs", vec![img("m", true, &[])])).unwrap();
    advance_pack(&project, "pack-cs", &ctx(&parts)).unwrap();
    let jid = pack_attempt_job_id("pack-cs", "m", 1);
    assert_eq!(job_rows(&project, &jid), 1);
    // Simulate crash between claim and creation: linked member, no row.
    project
        .with_db(|db| db.execute("DELETE FROM jobs WHERE job_id=?1", rusqlite::params![jid]))
        .unwrap();
    recover_pack(&project, "pack-cs").unwrap();
    assert_eq!(member_state(&project, "pack-cs", "m"), MemberState::Planned);
    assert_eq!(
        attempts_of(&project, "pack-cs", "m"),
        0,
        "uncreated attempt rewound"
    );
    advance_pack(&project, "pack-cs", &ctx(&parts)).unwrap();
    assert_eq!(member_state(&project, "pack-cs", "m"), MemberState::Running);
    assert_eq!(
        member_job(&project, "pack-cs", "m").as_deref(),
        Some(jid.as_str())
    );
    assert_eq!(
        job_rows(&project, &jid),
        1,
        "same deterministic id re-created once"
    );
    assert_eq!(attempts_of(&project, "pack-cs", "m"), 1);
}

#[test]
fn g4_foreign_payload_row_fails_closed() {
    let (_dir, project) = project();
    plan_pack(
        &project,
        &pack_spec("pack-cf", vec![img("m", true, &[]), img("d", true, &["m"])]),
    )
    .unwrap();
    // Plant a foreign row under the deterministic id: right type, forged
    // prompt. The verified-adoption check must refuse it.
    let jid = pack_attempt_job_id("pack-cf", "m", 1);
    let forged = serde_json::json!({
        "request": {"prompt": "forged prompt", "schema_version": 1},
        "providerId": "local.a1111",
    });
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES (?1,'image.generate','queued',?2,3,3,3)",
                rusqlite::params![jid, forged.to_string()],
            )
        })
        .unwrap();
    let parts = image_parts();
    let out = advance_pack(&project, "pack-cf", &ctx(&parts)).unwrap();
    assert!(
        out.dispatched.is_empty(),
        "foreign row never adopted: {out:?}"
    );
    assert_eq!(member_state(&project, "pack-cf", "m"), MemberState::Failed);
    let pack = load_pack(&project, "pack-cf").unwrap().unwrap();
    let m = pack.members.iter().find(|m| m.member_id == "m").unwrap();
    assert_eq!(m.error_kind, Some(FailureKind::Permanent));
    assert_eq!(member_state(&project, "pack-cf", "d"), MemberState::Blocked);
    assert_eq!(
        job_rows(&project, &jid),
        1,
        "no twin created beside the foreign row"
    );
    let report = validate_pack(&project, "pack-cf").unwrap();
    assert_ne!(report.verdict, "valid");
}

#[test]
fn g4_wrong_type_row_fails_closed() {
    let (_dir, project) = project();
    plan_pack(
        &project,
        &pack_spec("pack-ct", vec![img("m", true, &[])]).clone(),
    )
    .unwrap();
    // Right id, incompatible job type.
    let jid = pack_attempt_job_id("pack-ct", "m", 1);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES (?1,'video.generate','queued','{}',3,3,3)",
                rusqlite::params![jid],
            )
        })
        .unwrap();
    let parts = image_parts();
    let out = advance_pack(&project, "pack-ct", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty(), "{out:?}");
    assert_eq!(member_state(&project, "pack-ct", "m"), MemberState::Failed);
    assert_eq!(job_rows(&project, &jid), 1);
}

// ── D. retry & attempt accounting stress ──────────────────────────────────

fn complete_queued_running(project: &ProjectState, pack_id: &str, skip: &[String]) {
    let pack = load_pack(project, pack_id).unwrap().unwrap();
    for m in &pack.members {
        if m.member_state == MemberState::Running
            && let Some(jid) = m.job_id.clone()
            && !skip.iter().any(|s| s == &jid)
        {
            let st: String = project
                .with_db(|db| {
                    db.query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        rusqlite::params![jid],
                        |row| row.get(0),
                    )
                })
                .unwrap();
            // Only untouched queued work is completed: deliberately failed
            // jobs stay failed so failure propagation is exercised, not paved over.
            if st == "queued" {
                complete_job_with_asset(
                    project,
                    &jid,
                    &format!("a game asset called {}", m.member_id),
                );
            }
        }
    }
}

fn failed_retryable_pack(project: &ProjectState, pack_id: &str, parts: &ImageParts) -> String {
    plan_pack(project, &pack_spec(pack_id, vec![img("m", true, &[])])).unwrap();
    advance_pack(project, pack_id, &ctx(parts)).unwrap();
    let jid = pack_attempt_job_id(pack_id, "m", 1);
    fail_job(project, &jid, "timeout", "sealed outage", true);
    // Observe via recovery (sync without dispatch): the driver would
    // auto-retry a retryable failure in the same pass, leaving no stable
    // Failed member to authorize explicitly.
    recover_pack(project, pack_id).unwrap();
    assert_eq!(member_state(project, pack_id, "m"), MemberState::Failed);
    jid
}

#[test]
fn g4_retry_vs_retry_single_winner() {
    let (_dir, project) = project();
    let parts = big_parts(64);
    failed_retryable_pack(&project, "pack-d6", &parts);
    let barrier = Arc::new(Barrier::new(6));
    let pr = &project;
    let wins = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for _ in 0..6 {
            let b = barrier.clone();
            handles.push(s.spawn(move || {
                b.wait();
                retry_member(pr, "pack-d6", "m").is_ok()
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        wins.iter().filter(|w| **w).count(),
        1,
        "exactly one retry wins: {wins:?}"
    );
    assert_eq!(
        attempts_of(&project, "pack-d6", "m"),
        1,
        "authorization never mints"
    );
    advance_pack(&project, "pack-d6", &ctx(&parts)).unwrap();
    let j2 = pack_attempt_job_id("pack-d6", "m", 2);
    assert_eq!(job_rows(&project, &j2), 1);
    assert_eq!(attempts_of(&project, "pack-d6", "m"), 2);
}

#[test]
fn g4_retry_vs_cancel_member_converges() {
    let (_dir, project) = project();
    let parts = big_parts(64);
    failed_retryable_pack(&project, "pack-dc", &parts);
    let barrier = Arc::new(Barrier::new(2));
    let pr = &project;
    let (r_retry, r_cancel) = std::thread::scope(|s| {
        let b = barrier.clone();
        let h1 = s.spawn(move || {
            b.wait();
            retry_member(pr, "pack-dc", "m").is_ok()
        });
        let b = barrier.clone();
        let h2 = s.spawn(move || {
            b.wait();
            cancel_member(pr, "pack-dc", "m").is_ok()
        });
        (h1.join().unwrap(), h2.join().unwrap())
    });
    let state = member_state(&project, "pack-dc", "m");
    // Either retry won (Ready, cancellable after) or cancel won (Cancelled,
    // retry refused). Both are valid; duplicates and budget overspend are not.
    assert!(
        matches!(state, MemberState::Ready | MemberState::Cancelled),
        "retry={r_retry} cancel={r_cancel} state={state:?}"
    );
    assert!(attempts_of(&project, "pack-dc", "m") <= 1);
    let j1 = pack_attempt_job_id("pack-dc", "m", 1);
    let j2 = pack_attempt_job_id("pack-dc", "m", 2);
    assert_eq!(job_rows(&project, &j1), 1);
    assert_eq!(job_rows(&project, &j2), 0, "loser creates nothing");
}

#[test]
fn g4_repeated_authorize_is_safe() {
    let (_dir, project) = project();
    let parts = image_parts();
    failed_retryable_pack(&project, "pack-da", &parts);
    for _ in 0..3 {
        authorize_pack_retries(&project, "pack-da").unwrap();
    }
    assert_eq!(member_state(&project, "pack-da", "m"), MemberState::Ready);
    assert_eq!(
        attempts_of(&project, "pack-da", "m"),
        1,
        "authorization never mints attempts"
    );
}

#[test]
fn g4_restart_after_authorize_no_dup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project");
    let p = ProjectState::create(&path, "R10-G4").unwrap();
    let parts = big_parts(64);
    failed_retryable_pack(&p, "pack-dr", &parts);
    authorize_pack_retries(&p, "pack-dr").unwrap();
    drop(p);
    let p = ProjectState::open(&path).unwrap();
    recover_pack(&p, "pack-dr").unwrap();
    assert_eq!(member_state(&p, "pack-dr", "m"), MemberState::Ready);
    retry_member(&p, "pack-dr", "m").unwrap_or(());
    advance_pack(&p, "pack-dr", &ctx(&parts)).unwrap();
    let j2 = pack_attempt_job_id("pack-dr", "m", 2);
    assert_eq!(job_rows(&p, &j2), 1);
    assert_eq!(attempts_of(&p, "pack-dr", "m"), 2);
}

// ── E. pack driver stress ─────────────────────────────────────────────────

fn wide_pack_spec() -> PackSpec {
    pack_spec(
        "pack-e11",
        vec![
            img("r1", true, &[]),
            img("r2", true, &[]),
            img("r3", true, &[]),
            img("d1", true, &["r1", "r2"]),
            img("d2", true, &["r2", "r3"]),
            img("c1", true, &["r1"]),
            img("c2", true, &["c1"]),
            img("c3", true, &["c2"]),
            img("o1", false, &["d1"]),
            img("o2", false, &["c3"]),
            img("j", true, &["d1", "d2", "c3"]),
        ],
    )
}

#[test]
fn g4_wide_graph_two_drivers_converge() {
    let (_dir, project) = project();
    let parts = big_parts(512);
    plan_pack(&project, &wide_pack_spec()).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let pr = &project;
    std::thread::scope(|s| {
        for _ in 0..2 {
            let b = barrier.clone();
            s.spawn(move || {
                let parts = big_parts(512);
                b.wait();
                for _ in 0..30 {
                    let out = advance_pack(pr, "pack-e11", &ctx(&parts)).unwrap();
                    if out.dispatched.is_empty()
                        && load_pack(pr, "pack-e11").unwrap().unwrap().state == PackState::Completed
                    {
                        break;
                    }
                }
            });
        }
    });
    // Finish deterministically: complete everything still running.
    for _ in 0..30 {
        let pack = load_pack(&project, "pack-e11").unwrap().unwrap();
        if pack.state == PackState::Completed {
            break;
        }
        for m in &pack.members {
            if m.member_state == MemberState::Running
                && let Some(jid) = m.job_id.clone()
            {
                let st: String = project
                    .with_db(|db| {
                        db.query_row(
                            "SELECT status FROM jobs WHERE job_id=?1",
                            rusqlite::params![jid],
                            |row| row.get(0),
                        )
                    })
                    .unwrap();
                if st == "queued" {
                    complete_job_with_asset(
                        &project,
                        &jid,
                        &format!("a game asset called {}", m.member_id),
                    );
                }
            }
        }
        advance_pack(&project, "pack-e11", &ctx(&parts)).unwrap();
    }
    let pack = load_pack(&project, "pack-e11").unwrap().unwrap();
    assert_eq!(pack.state, PackState::Completed, "wide graph converges");
    for m in &pack.members {
        assert_eq!(m.attempts, 1, "{} dispatched exactly once", m.member_id);
        if let Some(jid) = &m.job_id {
            assert_eq!(job_rows(&project, jid), 1);
        }
    }
    let report = validate_pack(&project, "pack-e11").unwrap();
    assert_eq!(report.verdict, "valid", "{report:?}");
}

#[test]
fn g4_required_failure_blocks_wide_graph_preserves_successes() {
    let (_dir, project) = project();
    let parts = big_parts(512);
    plan_pack(&project, &wide_pack_spec()).unwrap();
    advance_pack(&project, "pack-e11", &ctx(&parts)).unwrap();
    // Fail one root permanently; the rest of the graph must settle honestly.
    let jr1 = pack_attempt_job_id("pack-e11", "r1", 1);
    fail_job(&project, &jr1, "invalid_input", "bad prompt", false);
    let skip = vec![jr1.clone()];
    for _ in 0..20 {
        let pack = load_pack(&project, "pack-e11").unwrap().unwrap();
        let pending = pack.members.iter().any(|m| {
            matches!(
                m.member_state,
                MemberState::Planned | MemberState::Ready | MemberState::Running
            )
        });
        if !pending {
            break;
        }
        complete_queued_running(&project, "pack-e11", &skip);
        advance_pack(&project, "pack-e11", &ctx(&parts)).unwrap();
    }
    let pack = load_pack(&project, "pack-e11").unwrap().unwrap();
    // Unaffected roots completed and keep their assets.
    for m in ["r2", "r3"] {
        assert_eq!(
            member_state(&project, "pack-e11", m),
            MemberState::Completed
        );
    }
    // Dependents of the failed root are blocked, never silently failed.
    for m in ["d1", "c1", "c2", "c3", "j"] {
        assert_eq!(
            member_state(&project, "pack-e11", m),
            MemberState::Blocked,
            "{m} must block on failed r1"
        );
    }
    assert!(matches!(
        pack.state,
        PackState::Failed | PackState::PartiallyComplete
    ));
    let report = validate_pack(&project, "pack-e11").unwrap();
    assert_ne!(report.verdict, "valid", "required failure never releases");
}

#[test]
fn g4_cancel_vs_dispatch_race_stays_honest() {
    let (_dir, project) = project();
    let parts = big_parts(128);
    plan_pack(
        &project,
        &pack_spec("pack-ex", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    advance_pack(&project, "pack-ex", &ctx(&parts)).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let pr = &project;
    std::thread::scope(|s| {
        let b = barrier.clone();
        s.spawn(move || {
            let parts = big_parts(128);
            b.wait();
            for _ in 0..10 {
                if load_pack(pr, "pack-ex").unwrap().unwrap().state == PackState::Cancelled {
                    break;
                }
                let pack = load_pack(pr, "pack-ex").unwrap().unwrap();
                for m in &pack.members {
                    if m.member_state == MemberState::Running
                        && let Some(jid) = m.job_id.clone()
                    {
                        complete_job_with_asset(
                            pr,
                            &jid,
                            &format!("a game asset called {}", m.member_id),
                        );
                    }
                }
                if advance_pack(pr, "pack-ex", &ctx(&parts)).is_err() {
                    break;
                }
            }
        });
        let b = barrier.clone();
        s.spawn(move || {
            b.wait();
            let _ = cancel_pack(pr, "pack-ex");
        });
    });
    let pack = load_pack(&project, "pack-ex").unwrap().unwrap();
    for m in &pack.members {
        if let Some(jid) = &m.job_id {
            assert_eq!(
                job_rows(&project, jid),
                1,
                "no duplicates for {}",
                m.member_id
            );
        }
        assert!(m.attempts <= m.max_attempts);
    }
    if pack.state == PackState::Cancelled {
        assert!(
            pack.members
                .iter()
                .all(|m| m.member_state != MemberState::Running),
            "cancel leaves no running members"
        );
        // Cancelled work never resumes.
        let out = advance_pack(&project, "pack-ex", &ctx(&parts)).unwrap();
        assert!(out.dispatched.is_empty());
    } else {
        // The completer won outright: a truthful terminal state.
        assert!(matches!(
            pack.state,
            PackState::Completed | PackState::PartiallyComplete | PackState::Failed
        ));
    }
}

#[test]
fn g4_deferral_then_readiness_dispatches() {
    let (_dir, project) = project();
    plan_pack(
        &project,
        &pack_spec("pack-ed", vec![img("a", true, &[])]).clone(),
    )
    .unwrap();
    // Provider down: honest deferral, zero jobs, zero attempts.
    let down = {
        let (server, config, _evidence) =
            crate::image_generation::verified_local_probe_for_tests(None);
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
    };
    let out = advance_pack(&project, "pack-ed", &ctx(&down)).unwrap();
    assert!(out.dispatched.is_empty());
    assert_eq!(
        attempts_of(&project, "pack-ed", "a"),
        0,
        "deferral spends no budget"
    );
    // Provider recovers: dispatch proceeds on the same approved inputs.
    let parts = image_parts();
    let out = advance_pack(&project, "pack-ed", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
    assert_eq!(attempts_of(&project, "pack-ed", "a"), 1);
}

// ── F. dependency graph stress ────────────────────────────────────────────

#[test]
fn g4_linear_chain_strict_order_no_skip() {
    let (_dir, project) = project();
    let parts = big_parts(128);
    plan_pack(
        &project,
        &pack_spec(
            "pack-f5",
            vec![
                img("n0", true, &[]),
                img("n1", true, &["n0"]),
                img("n2", true, &["n1"]),
                img("n3", true, &["n2"]),
                img("n4", true, &["n3"]),
            ],
        ),
    )
    .unwrap();
    let mut order = Vec::new();
    for _ in 0..12 {
        let out = advance_pack(&project, "pack-f5", &ctx(&parts)).unwrap();
        for j in &out.dispatched {
            order.push(j.clone());
        }
        let pack = load_pack(&project, "pack-f5").unwrap().unwrap();
        if pack.state == PackState::Completed {
            break;
        }
        for m in &pack.members {
            if m.member_state == MemberState::Running
                && let Some(jid) = m.job_id.clone()
            {
                complete_job_with_asset(
                    &project,
                    &jid,
                    &format!("a game asset called {}", m.member_id),
                );
            }
        }
    }
    let expected: Vec<String> = (0..5)
        .map(|i| pack_attempt_job_id("pack-f5", &format!("n{i}"), 1))
        .collect();
    assert_eq!(
        order, expected,
        "chain dispatches strictly in order, once each"
    );
    let report = validate_pack(&project, "pack-f5").unwrap();
    assert_eq!(report.verdict, "valid", "{report:?}");
}

#[test]
fn g4_diamond_join_dispatches_once_under_two_drivers() {
    let (_dir, project) = project();
    let parts = big_parts(128);
    plan_pack(
        &project,
        &pack_spec(
            "pack-fd",
            vec![
                img("top", true, &[]),
                img("left", true, &["top"]),
                img("right", true, &["top"]),
                img("join", true, &["left", "right"]),
            ],
        ),
    )
    .unwrap();
    advance_pack(&project, "pack-fd", &ctx(&parts)).unwrap();
    let jt = member_job(&project, "pack-fd", "top").unwrap();
    complete_job_with_asset(&project, &jt, "a game asset called top");
    let barrier = Arc::new(Barrier::new(2));
    let pr = &project;
    std::thread::scope(|s| {
        for _ in 0..2 {
            let b = barrier.clone();
            s.spawn(move || {
                let parts = big_parts(128);
                b.wait();
                for _ in 0..10 {
                    advance_pack(pr, "pack-fd", &ctx(&parts)).unwrap();
                }
            });
        }
    });
    for m in ["left", "right"] {
        let jid = pack_attempt_job_id("pack-fd", m, 1);
        assert_eq!(job_rows(&project, &jid), 1, "{m} dispatched once");
    }
    // Finish and prove the join fires exactly once with both parents done.
    for _ in 0..10 {
        let pack = load_pack(&project, "pack-fd").unwrap().unwrap();
        if pack.state == PackState::Completed {
            break;
        }
        for m in &pack.members {
            if m.member_state == MemberState::Running
                && let Some(jid) = m.job_id.clone()
            {
                complete_job_with_asset(
                    &project,
                    &jid,
                    &format!("a game asset called {}", m.member_id),
                );
            }
        }
        advance_pack(&project, "pack-fd", &ctx(&parts)).unwrap();
    }
    let jid = pack_attempt_job_id("pack-fd", "join", 1);
    assert_eq!(job_rows(&project, &jid), 1, "join dispatched once");
    assert_eq!(
        member_state(&project, "pack-fd", "join"),
        MemberState::Completed
    );
}

#[test]
fn g4_optional_vs_required_failure_policy() {
    let (_dir, project) = project();
    let parts = big_parts(128);
    let mut members = vec![
        img("req", true, &[]),
        img("needs-req", true, &["req"]),
        img("wants-opt", true, &[]),
    ];
    let mut opt = img("opt", false, &[]);
    opt.optional_depends_on = vec!["wants-opt".into()];
    members.push(opt);
    let mut needs_opt = img("needs-opt", true, &[]);
    needs_opt.depends_on = vec!["opt".into()];
    members.push(needs_opt);
    plan_pack(&project, &pack_spec("pack-fo", members)).unwrap();
    advance_pack(&project, "pack-fo", &ctx(&parts)).unwrap();
    // Optional member fails: required edge on the failed optional blocks
    // its required dependent, everything else proceeds.
    let jo = member_job(&project, "pack-fo", "opt").unwrap();
    fail_job(&project, &jo, "invalid_input", "bad optional", false);
    let skip = vec![jo.clone()];
    for _ in 0..10 {
        let pack = load_pack(&project, "pack-fo").unwrap().unwrap();
        let pending = pack.members.iter().any(|m| {
            matches!(
                m.member_state,
                MemberState::Planned | MemberState::Ready | MemberState::Running
            )
        });
        if !pending {
            break;
        }
        complete_queued_running(&project, "pack-fo", &skip);
        advance_pack(&project, "pack-fo", &ctx(&parts)).unwrap();
    }
    assert_eq!(
        member_state(&project, "pack-fo", "req"),
        MemberState::Completed
    );
    assert_eq!(
        member_state(&project, "pack-fo", "needs-req"),
        MemberState::Completed
    );
    assert_eq!(
        member_state(&project, "pack-fo", "wants-opt"),
        MemberState::Completed
    );
    assert_eq!(
        member_state(&project, "pack-fo", "needs-opt"),
        MemberState::Blocked,
        "required edge on a failed optional blocks"
    );
    let pack = load_pack(&project, "pack-fo").unwrap().unwrap();
    // Permanently blocked on a failed optional: Blocked (waiting on failed
    // upstream), never Failed (its own work did not fail) — and never releasable.
    assert!(
        matches!(pack.state, PackState::Failed | PackState::Blocked),
        "unexpected pack state {:?}",
        pack.state
    );
}

// ── G. approval & revision stress ─────────────────────────────────────────

#[test]
fn g4_approval_vs_revision_race_stays_honest() {
    // Regression test for a genuine approval-bypass race found by this
    // harness: approve_member used to stamp whatever revision was live at
    // write time, so an approval granted against rev N could land on rev
    // N+1 content the approver never saw. Approvals are now revision-bound
    // at the SQL predicate: stale approvals are impossible, not just inert.
    for round in 0..10 {
        let pack_id = format!("pack-ga-{round}");
        let (_dir, project) = project();
        let parts = big_parts(128);
        let mut m = img("m", true, &[]);
        m.approval_required = true;
        plan_pack(&project, &pack_spec(&pack_id, vec![m])).unwrap();
        let out = advance_pack(&project, &pack_id, &ctx(&parts)).unwrap();
        assert!(out.dispatched.is_empty());
        let barrier = Arc::new(Barrier::new(2));
        let pr = &project;
        let pid = pack_id.clone();
        let (r_approve, r_revise) = std::thread::scope(|s| {
            let b = barrier.clone();
            let pid1 = pid.clone();
            let h1 = s.spawn(move || {
                b.wait();
                approve_member(pr, &pid1, "m", "owner").is_ok()
            });
            let b = barrier.clone();
            let pid2 = pid.clone();
            let h2 = s.spawn(move || {
                b.wait();
                revise_member(pr, &pid2, "m", Some("revised prompt"), None, None).is_ok()
            });
            (h1.join().unwrap(), h2.join().unwrap())
        });
        let pack = load_pack(&project, &pack_id).unwrap().unwrap();
        let member = pack.members.iter().find(|m| m.member_id == "m").unwrap();
        let approved_live =
            member.approved_revision == Some(pack.revision) && member.approved_by.is_some();
        // Invariant: no live approval may point at a superseded revision.
        // Either the approval won at the live revision, or the revision won
        // and cleared it — never a stale stamp with an approver attached.
        let stale = member
            .approved_revision
            .map(|r| r != pack.revision)
            .unwrap_or(false);
        assert!(
            !stale || member.approved_by.is_none(),
            "round {round}: live stale approval: {member:?}"
        );
        let out = advance_pack(&project, &pack_id, &ctx(&parts)).unwrap();
        if approved_live {
            assert_eq!(
                out.dispatched.len(),
                1,
                "round {round}: live approval authorizes dispatch"
            );
            // The dispatched job carries the reviewed inputs.
            let jid = member_job(&project, &pack_id, "m").unwrap();
            let prompt = job_prompt(&project, &jid).unwrap();
            assert!(
                prompt == "revised prompt" || prompt == "a game asset called m",
                "round {round}: job inputs match the winning revision: {prompt}"
            );
        } else {
            assert!(
                out.dispatched.is_empty(),
                "round {round}: no dispatch on missing approval (approve={r_approve} revise={r_revise})"
            );
        }
    }
}

#[test]
fn g4_concurrent_revises_serialize_loudly() {
    // Four threads revise the same member at once: the revision CAS lets
    // winners through in sequence and refuses losers loudly — approvals
    // are cleared by every winning bump and no revision is skipped or
    // applied twice.
    let (_dir, project) = project();
    let mut m = img("m", true, &[]);
    m.approval_required = true;
    plan_pack(&project, &pack_spec("pack-gr2", vec![m])).unwrap();
    approve_member(&project, "pack-gr2", "m", "owner").unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let pr = &project;
    let results = std::thread::scope(|s| {
        (0..4)
            .map(|i| {
                let b = barrier.clone();
                s.spawn(move || {
                    b.wait();
                    revise_member(
                        pr,
                        "pack-gr2",
                        "m",
                        Some(&format!("prompt-{i}")),
                        None,
                        None,
                    )
                    .is_ok()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let wins = results.iter().filter(|w| **w).count() as i64;
    let pack = load_pack(&project, "pack-gr2").unwrap().unwrap();
    // Every winner bumped exactly once; losers failed on the CAS.
    assert_eq!(
        pack.revision,
        1 + wins,
        "revision counts the winners: {results:?}"
    );
    let member = pack.members.iter().find(|m| m.member_id == "m").unwrap();
    assert!(
        member.approved_by.is_none(),
        "every bump clears approvals: {member:?}"
    );
    assert!(member.approved_revision.is_none());
    // The surviving prompt is one of the attempted revisions.
    assert!(
        member.prompt.starts_with("prompt-"),
        "unexpected prompt: {}",
        member.prompt
    );
}

#[test]
fn g4_concurrent_approvers_converge() {
    let (_dir, project) = project();
    let parts = image_parts();
    let mut m = img("m", true, &[]);
    m.approval_required = true;
    plan_pack(&project, &pack_spec("pack-gm", vec![m])).unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let pr = &project;
    let results = std::thread::scope(|s| {
        (0..4)
            .map(|i| {
                let b = barrier.clone();
                s.spawn(move || {
                    b.wait();
                    approve_member(pr, "pack-gm", "m", &format!("owner-{i}")).is_ok()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(
        results.iter().all(|r| *r),
        "concurrent approvals are idempotent: {results:?}"
    );
    let pack = load_pack(&project, "pack-gm").unwrap().unwrap();
    let member = pack.members.iter().find(|m| m.member_id == "m").unwrap();
    assert_eq!(member.approved_revision, Some(pack.revision));
    assert!(member.approved_by.is_some());
    let out = advance_pack(&project, "pack-gm", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 1);
}

#[test]
fn g4_pack_approval_attribution_persisted_and_gates_release() {
    // Pack-level approval: attribution (by/at/revision) persists, members
    // release from Planned to Ready exactly once, and a concurrent
    // revision visibly invalidates the approval instead of silently
    // surviving it.
    let (_dir, project) = project();
    let parts = big_parts(64);
    let mut spec = pack_spec("pack-gp", vec![img("a", true, &[]), img("b", true, &[])]);
    spec.pack_approval_required = true;
    plan_pack(&project, &spec).unwrap();
    let out = advance_pack(&project, "pack-gp", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty(), "plan gate holds before approval");
    let pack = approve_pack(&project, "pack-gp", "owner").unwrap();
    assert_eq!(pack.approved_by.as_deref(), Some("owner"));
    assert!(pack.approved_at_ms.is_some());
    assert_eq!(pack.approved_revision, Some(pack.revision));
    assert!(
        pack.members
            .iter()
            .all(|m| m.member_state == MemberState::Ready),
        "approval releases pack-gated members"
    );
    // Repeated approval is idempotent, not a second revision.
    let again = approve_pack(&project, "pack-gp", "owner").unwrap();
    assert_eq!(again.revision, pack.revision);
    let out = advance_pack(&project, "pack-gp", &ctx(&parts)).unwrap();
    assert_eq!(out.dispatched.len(), 2);
}

#[test]
fn g4_revise_vs_dispatch_uses_live_inputs() {
    let (_dir, project) = project();
    plan_pack(&project, &pack_spec("pack-gr", vec![img("m", true, &[])])).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let pr = &project;
    let (r_dispatch, r_revise) = std::thread::scope(|s| {
        let b = barrier.clone();
        let h1 = s.spawn(move || {
            let parts = big_parts(128);
            b.wait();
            advance_pack(pr, "pack-gr", &ctx(&parts)).unwrap()
        });
        let b = barrier.clone();
        let h2 = s.spawn(move || {
            b.wait();
            revise_member(pr, "pack-gr", "m", Some("revised prompt"), None, None).is_ok()
        });
        (h1.join().unwrap(), h2.join().unwrap())
    });
    let _ = r_dispatch;
    let pack = load_pack(&project, "pack-gr").unwrap().unwrap();
    let member = pack.members.iter().find(|m| m.member_id == "m").unwrap();
    if r_revise {
        // Revision won the race: no job may exist on the superseded prompt.
        assert_eq!(member.prompt, "revised prompt");
        if let Some(jid) = &member.job_id {
            assert_eq!(
                job_prompt(&project, jid).as_deref(),
                Some("revised prompt"),
                "created job must carry live inputs"
            );
        }
    } else {
        // Dispatch won: the revision is refused loudly, inputs unchanged.
        assert_eq!(member.prompt, "a game asset called m");
        let jid = member.job_id.clone().expect("dispatch claimed");
        assert_eq!(
            job_prompt(&project, &jid).as_deref(),
            Some("a game asset called m")
        );
        assert_eq!(job_rows(&project, &jid), 1);
    }
    assert!(attempts_of(&project, "pack-gr", "m") <= 1);
}

// ── H. terminal states ────────────────────────────────────────────────────

#[test]
fn g4_repeated_cancel_and_no_resume() {
    let (_dir, project) = project();
    let parts = big_parts(64);
    plan_pack(
        &project,
        &pack_spec("pack-hc", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    advance_pack(&project, "pack-hc", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-hc", "a").unwrap();
    complete_job_with_asset(&project, &ja, "a game asset called a");
    advance_pack(&project, "pack-hc", &ctx(&parts)).unwrap();
    for _ in 0..3 {
        let (pack, _) = cancel_pack(&project, "pack-hc").unwrap();
        assert_eq!(pack.state, PackState::Cancelled);
    }
    // Restart: cancelled work never resumes, successes preserved.
    recover_pack(&project, "pack-hc").unwrap();
    let out = advance_pack(&project, "pack-hc", &ctx(&parts)).unwrap();
    assert!(out.dispatched.is_empty());
    assert_eq!(
        member_state(&project, "pack-hc", "a"),
        MemberState::Completed
    );
    let report = validate_pack(&project, "pack-hc").unwrap();
    assert_ne!(report.verdict, "valid");
}

#[test]
fn g4_completed_member_retry_refused() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(&project, &pack_spec("pack-hr", vec![img("a", true, &[])])).unwrap();
    advance_pack(&project, "pack-hr", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-hr", "a").unwrap();
    complete_job_with_asset(&project, &ja, "a game asset called a");
    advance_pack(&project, "pack-hr", &ctx(&parts)).unwrap();
    assert!(retry_member(&project, "pack-hr", "a").is_err());
    assert_eq!(job_rows(&project, &ja), 1, "no regeneration job created");
}

// ── I. provenance & asset integrity ───────────────────────────────────────

#[test]
fn g4_foreign_asset_never_links() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(&project, &pack_spec("pack-ia", vec![img("a", true, &[])])).unwrap();
    advance_pack(&project, "pack-ia", &ctx(&parts)).unwrap();
    let ja = member_job(&project, "pack-ia", "a").unwrap();
    let asset = complete_job_with_asset(&project, &ja, "a game asset called a");
    // Tamper the asset owner: it is now foreign to this project.
    project
        .with_db(|db| {
            db.execute(
                "UPDATE assets SET project_id='foreign-project' WHERE asset_id=?1",
                rusqlite::params![asset],
            )
        })
        .unwrap();
    advance_pack(&project, "pack-ia", &ctx(&parts)).unwrap();
    let pack = load_pack(&project, "pack-ia").unwrap().unwrap();
    let member = pack.members.iter().find(|m| m.member_id == "a").unwrap();
    // The job honestly completed, but the foreign asset is not linked.
    assert_eq!(member.member_state, MemberState::Completed);
    assert!(
        member.output_asset_id.is_none(),
        "foreign asset must not link"
    );
    let report = validate_pack(&project, "pack-ia").unwrap();
    assert_ne!(
        report.verdict, "valid",
        "missing output blocks release: {report:?}"
    );
}

#[test]
fn g4_duplicate_output_rejected() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec("pack-io", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    advance_pack(&project, "pack-io", &ctx(&parts)).unwrap();
    for m in ["a", "b"] {
        let j = member_job(&project, "pack-io", m).unwrap();
        complete_job_with_asset(&project, &j, &format!("a game asset called {m}"));
    }
    advance_pack(&project, "pack-io", &ctx(&parts)).unwrap();
    // Force the same asset onto both members.
    let asset: String = project
        .with_db(|db| {
            db.query_row(
                "SELECT output_asset_id FROM pack_members WHERE member_id='a' AND pack_id='pack-io'",
                [],
                |row| row.get(0),
            )
        })
        .unwrap();
    project
        .with_db(|db| {
            db.execute(
                "UPDATE pack_members SET output_asset_id=?1 WHERE member_id='b' AND pack_id='pack-io'",
                rusqlite::params![asset],
            )
        })
        .unwrap();
    let report = validate_pack(&project, "pack-io").unwrap();
    assert_ne!(
        report.verdict, "valid",
        "duplicate output never releases: {report:?}"
    );
    assert!(
        report
            .checks
            .iter()
            .any(|(name, ok, _)| name == "outputs_unique" && !ok),
        "the uniqueness check fires: {report:?}"
    );
}

// ── J. concurrent validation ──────────────────────────────────────────────

#[test]
fn g4_concurrent_validators_agree() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec("pack-jv", vec![img("a", true, &[]), img("b", true, &["a"])]),
    )
    .unwrap();
    advance_pack(&project, "pack-jv", &ctx(&parts)).unwrap();
    let barrier = Arc::new(Barrier::new(6));
    let pr = &project;
    let verdicts = std::thread::scope(|s| {
        (0..6)
            .map(|_| {
                let b = barrier.clone();
                s.spawn(move || {
                    b.wait();
                    let r = validate_pack(pr, "pack-jv").unwrap();
                    (
                        r.verdict,
                        r.checks.iter().map(|(_, ok, _)| *ok).collect::<Vec<_>>(),
                    )
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    for v in &verdicts {
        assert_eq!(v, &verdicts[0], "validators are deterministic reads");
    }
}

// ── K. SQLite stress ──────────────────────────────────────────────────────

#[test]
fn g4_reopen_and_concurrent_open_stable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project");
    let p = ProjectState::create(&path, "R10-G4").unwrap();
    plan_pack(&p, &pack_spec("pack-kr", vec![img("a", true, &[])])).unwrap();
    drop(p);
    for _ in 0..5 {
        let p = ProjectState::open(&path).unwrap();
        let version: i64 = p
            .with_db(|db| {
                db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                    row.get(0)
                })
            })
            .unwrap();
        assert_eq!(version, 44);
        let pack = load_pack(&p, "pack-kr").unwrap().unwrap();
        assert_eq!(pack.members.len(), 1, "pack data survives reopen");
    }
    // The project lock is exclusive: a second open while a handle lives is
    // refused (fail-closed single ownership), and succeeds after release.
    let held = ProjectState::open(&path).unwrap();
    assert!(
        ProjectState::open(&path).is_err(),
        "concurrent open must be refused while locked"
    );
    drop(held);
    let p = ProjectState::open(&path).unwrap();
    let version: i64 = p
        .with_db(|db| {
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
        })
        .unwrap();
    assert_eq!(version, 44);
}

#[test]
fn g4_sustained_contention_no_corruption() {
    let (_dir, project) = project();
    let parts = image_parts();
    plan_pack(
        &project,
        &pack_spec("pack-kc", vec![img("a", true, &[]), img("b", true, &[])]),
    )
    .unwrap();
    advance_pack(&project, "pack-kc", &ctx(&parts)).unwrap();
    for m in ["a", "b"] {
        let j = member_job(&project, "pack-kc", m).unwrap();
        complete_job_with_asset(&project, &j, &format!("a game asset called {m}"));
    }
    advance_pack(&project, "pack-kc", &ctx(&parts)).unwrap();
    assert_eq!(
        load_pack(&project, "pack-kc").unwrap().unwrap().state,
        PackState::Completed
    );
    // 8 threads × 40 mixed read/recover/validate rounds on settled state.
    let barrier = Arc::new(Barrier::new(8));
    let pr = &project;
    std::thread::scope(|s| {
        for _ in 0..8 {
            let b = barrier.clone();
            s.spawn(move || {
                b.wait();
                for _ in 0..40 {
                    let pack = load_pack(pr, "pack-kc").unwrap().unwrap();
                    assert_eq!(pack.state, PackState::Completed);
                    recover_pack(pr, "pack-kc").unwrap();
                    let report = validate_pack(pr, "pack-kc").unwrap();
                    assert_eq!(report.verdict, "valid");
                }
            });
        }
    });
}

// ── L. seeded randomized state-machine testing ────────────────────────────

struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % bound.max(1)
    }
}

fn assert_pack_invariants(project: &ProjectState, pack_id: &str, context: &str) {
    let pack = load_pack(project, pack_id).unwrap().unwrap();
    let mut ids = BTreeSet::new();
    for m in &pack.members {
        assert!(
            ids.insert(m.member_id.clone()),
            "{context}: duplicate member {}",
            m.member_id
        );
        assert!(
            m.attempts <= m.max_attempts,
            "{context}: budget overspend {}",
            m.member_id
        );
    }
    let mut linked = BTreeSet::new();
    for m in &pack.members {
        if let Some(jid) = &m.job_id {
            assert!(
                linked.insert(jid.clone()),
                "{context}: job shared by two members"
            );
            assert_eq!(
                job_rows(project, jid),
                1,
                "{context}: duplicate job row {jid}"
            );
        }
        if m.member_state == MemberState::Completed {
            let jid = m.job_id.clone().expect("completed member links a job");
            let status: String = project
                .with_db(|db| {
                    db.query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        rusqlite::params![jid],
                        |row| row.get(0),
                    )
                })
                .unwrap();
            assert_eq!(
                status, "completed",
                "{context}: completed member without completed job"
            );
        }
    }
    if pack.state == PackState::Completed {
        assert!(
            pack.members
                .iter()
                .filter(|m| m.required)
                .all(|m| m.member_state == MemberState::Completed),
            "{context}: pack completed without all required members"
        );
    }
    let report = validate_pack(project, pack_id).unwrap();
    assert!(
        [
            "valid",
            "valid_partial",
            "non_releasable",
            "invalid",
            "awaiting_approval"
        ]
        .contains(&report.verdict.as_str()),
        "{context}: unknown verdict {}",
        report.verdict
    );
    if report.verdict == "valid" {
        assert!(
            pack.members
                .iter()
                .filter(|m| m.required)
                .all(|m| m.member_state == MemberState::Completed),
            "{context}: valid verdict without required completion"
        );
    }
}

#[test]
fn g4_seeded_op_sequences_hold_invariants() {
    for seed in [7u64, 42, 1234, 99, 2026] {
        let (_dir, project) = project();
        let parts = big_parts(1024);
        let pack_id = format!("pack-seed-{seed}");
        plan_pack(
            &project,
            &pack_spec(
                &pack_id,
                vec![
                    img("a", true, &[]),
                    img("b", true, &["a"]),
                    img("c", false, &["a"]),
                    img("d", true, &[]),
                ],
            ),
        )
        .unwrap();
        let mut rng = Lcg(seed);
        for step in 0..60 {
            let context = format!("seed={seed} step={step}");
            let pack = load_pack(&project, &pack_id).unwrap().unwrap();
            if pack.state == PackState::Cancelled || pack.state == PackState::Completed {
                break;
            }
            match rng.next(10) {
                0 => {
                    advance_pack(&project, &pack_id, &ctx(&parts)).unwrap();
                }
                1 => {
                    // Complete a random running member.
                    let running: Vec<(String, String)> = pack
                        .members
                        .iter()
                        .filter(|m| m.member_state == MemberState::Running && m.job_id.is_some())
                        .map(|m| (m.member_id.clone(), m.job_id.clone().unwrap()))
                        .collect();
                    if !running.is_empty() {
                        let (mid, jid) = &running[rng.next(running.len() as u64) as usize];
                        complete_job_with_asset(
                            &project,
                            jid,
                            &format!("a game asset called {mid}"),
                        );
                        advance_pack(&project, &pack_id, &ctx(&parts)).unwrap();
                    }
                }
                2 | 3 => {
                    // Fail a random running member (retryable timeout or permanent).
                    let running: Vec<String> = pack
                        .members
                        .iter()
                        .filter(|m| m.member_state == MemberState::Running && m.job_id.is_some())
                        .map(|m| m.member_id.clone())
                        .collect();
                    if !running.is_empty() {
                        let mid = &running[rng.next(running.len() as u64) as usize];
                        let jid = member_job(&project, &pack_id, mid).unwrap();
                        if rng.next(2) == 0 {
                            fail_job(&project, &jid, "timeout", "seeded outage", true);
                        } else {
                            fail_job(&project, &jid, "invalid_input", "seeded bad input", false);
                        }
                        advance_pack(&project, &pack_id, &ctx(&parts)).unwrap();
                    }
                }
                4 => {
                    // Retry a random failed member (legal or refused — both fine).
                    let failed: Vec<String> = pack
                        .members
                        .iter()
                        .filter(|m| m.member_state == MemberState::Failed)
                        .map(|m| m.member_id.clone())
                        .collect();
                    if !failed.is_empty() {
                        let mid = &failed[rng.next(failed.len() as u64) as usize];
                        let _ = retry_member(&project, &pack_id, mid);
                        advance_pack(&project, &pack_id, &ctx(&parts)).unwrap();
                    }
                }
                5 => {
                    let _ = authorize_pack_retries(&project, &pack_id);
                }
                6 => {
                    // Cancel a random non-terminal, non-completed member.
                    let open: Vec<String> = pack
                        .members
                        .iter()
                        .filter(|m| {
                            !m.member_state.is_terminal()
                                && m.member_state != MemberState::Completed
                        })
                        .map(|m| m.member_id.clone())
                        .collect();
                    if !open.is_empty() {
                        let mid = &open[rng.next(open.len() as u64) as usize];
                        let _ = cancel_member(&project, &pack_id, mid);
                    }
                }
                7 => {
                    // Revise a random revisable member's prompt.
                    let revisable: Vec<String> = pack
                        .members
                        .iter()
                        .filter(|m| {
                            !matches!(
                                m.member_state,
                                MemberState::Completed
                                    | MemberState::Running
                                    | MemberState::Cancelled
                            )
                        })
                        .map(|m| m.member_id.clone())
                        .collect();
                    if !revisable.is_empty() {
                        let mid = &revisable[rng.next(revisable.len() as u64) as usize];
                        let prompt = format!("seed {seed} step {step} revision");
                        let _ = revise_member(&project, &pack_id, mid, Some(&prompt), None, None);
                    }
                }
                8 => {
                    recover_pack(&project, &pack_id).unwrap();
                }
                _ => {
                    let _ = validate_pack(&project, &pack_id).unwrap();
                }
            }
            assert_pack_invariants(&project, &pack_id, &context);
        }
    }
}

// ── M. performance & resource bounds ──────────────────────────────────────

#[test]
fn g4_wide_graph_rounds_bounded() {
    let (_dir, project) = project();
    let parts = big_parts(1024);
    let mut members = Vec::new();
    for i in 0..4 {
        members.push(img(&format!("root-{i}"), true, &[]));
    }
    for i in 0..10 {
        let dep = format!("root-{}", i % 4);
        members.push(MemberSpec {
            member_id: format!("leaf-{i}"),
            capability: "image".into(),
            prompt: format!("leaf {i}"),
            required: i % 3 != 0,
            depends_on: vec![dep],
            optional_depends_on: vec![],
            style_override: BTreeMap::new(),
            approval_required: false,
            max_attempts: None,
        });
    }
    plan_pack(&project, &pack_spec("pack-perf", members)).unwrap();
    let started = std::time::Instant::now();
    let mut rounds = 0u32;
    for _ in 0..60 {
        rounds += 1;
        advance_pack(&project, "pack-perf", &ctx(&parts)).unwrap();
        let pack = load_pack(&project, "pack-perf").unwrap().unwrap();
        if pack.state == PackState::Completed || pack.state == PackState::PartiallyComplete {
            break;
        }
        for m in &pack.members {
            if m.member_state == MemberState::Running
                && let Some(jid) = m.job_id.clone()
            {
                complete_job_with_asset(&project, &jid, &format!("leaf {}", m.member_id));
            }
        }
    }
    let elapsed = started.elapsed();
    let pack = load_pack(&project, "pack-perf").unwrap().unwrap();
    assert!(
        matches!(
            pack.state,
            PackState::Completed | PackState::PartiallyComplete
        ),
        "14-member graph must settle, got {:?}",
        pack.state
    );
    // 14 members settle in a handful of driver rounds — linear, not quadratic.
    assert!(rounds <= 2 * 14 + 4, "driver rounds bounded, took {rounds}");
    assert!(
        elapsed.as_secs() < 60,
        "settles in well under a minute: {elapsed:?}"
    );
    let total_attempts: u32 = pack.members.iter().map(|m| m.attempts).sum();
    assert_eq!(
        total_attempts, 14,
        "one attempt per member, no runaway creation"
    );
}
