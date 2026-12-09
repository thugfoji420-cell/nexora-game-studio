//! Review-remediation tests (F-01, F-02, F-03, F-07, F-08).
//!
//! These defend the delivery/authorization boundary that the independent review
//! found gaps in: a copy must never be reported without a durable record, a
//! delivery must be authorized by the canonical gate (never the raw decision
//! column), and the asset library must read the current authorization rather
//! than the historical decision.

use rusqlite::params;
use rusqlite::types::Value;
use uuid::Uuid;

use crate::approval::{self, AUTONOMY_SCOPE_ASSET_PIPELINE};
use crate::engine_delivery::{self, DeliveryOutcome, Engine};
use crate::project::ProjectState;

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "Delivery").unwrap();
    (dir, state)
}

fn model3d_asset(project: &ProjectState) -> String {
    let id = Uuid::now_v7().to_string();
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path,
                        file_size, checksum, imported_at_ms, status, media_kind, source_type, processing_status)
                 VALUES (?1, ?2, 'hero.glb', ?3, 4, 'abcd', 1, 'ready', 'model3d', 'generated', 'approved')",
                params![id, project.manifest.project_id, format!("assets/masters/{id}.glb")],
            )
            .map(|_| ())
        })
        .unwrap();
    id
}

fn processing_job(project: &ProjectState) {
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,progress,attempt_count,max_attempts,cancellation_requested,retryable)
                 VALUES ('pj-1','model3d.processing','completed','{}',1,1,1,100,1,1,0,0)",
                [],
            )
            .map(|_| ())
        })
        .unwrap();
}

fn system_approval(project: &ProjectState, asset_id: &str, consent_id: &str) {
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms,
                        updated_at_ms, decision_source, actor_type, actor_id, approval_stage, consent_id, decision_at_ms, approved_job_id)
                 VALUES (?1, 'approved', 'system:autonomy_consent', 5, 5, 5,
                        'autonomy_consent', 'system', 'nexora', 'model3d_final', ?2, 5, 'pj-1')",
                params![asset_id, consent_id],
            )
            .map(|_| ())
        })
        .unwrap();
}

fn live_consent(project: &ProjectState) -> approval::AutonomyConsentView {
    approval::grant_consent(project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-1"), "test").unwrap()
}

/// An approved 3D asset whose grant is live — the only state a delivery starts
/// from.
fn ready_to_deliver(project: &ProjectState) -> (String, String) {
    let asset = model3d_asset(project);
    processing_job(project);
    let consent = live_consent(project);
    system_approval(project, &asset, &consent.consent_id);
    (asset, consent.consent_id)
}

fn deliveries(project: &ProjectState, asset_id: &str) -> Vec<(String, String, i64)> {
    let db = project.db.lock().unwrap();
    let mut stmt = db
        .prepare(
            "SELECT delivery_id, status, delivery_revision FROM unity_deliveries
             WHERE asset_id=?1 ORDER BY delivery_revision",
        )
        .unwrap();
    let rows = stmt
        .query_map([asset_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows
}

fn outcome(status: &str, target: &str) -> DeliveryOutcome {
    DeliveryOutcome {
        engine: Engine::Unity,
        project_root: "C:/Unity".into(),
        destination_folder: "Assets/Nexora/Props".into(),
        target_path: target.into(),
        target_format: "glb".into(),
        conversion: Some("GLB + .meta + prefab".into()),
        status: status.into(),
        message: "Unity files written".into(),
        bytes_written: 4,
        replaced_existing: false,
        backup_path: None,
        import_confirmed: false,
        fbx_publication: None,
    }
}

// ---------------------------------------------------------------- F-01 ------

#[test]
fn a_delivery_is_durable_before_the_copy_and_finalized_after_it() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);

    let reservation =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();
    // The row exists before a byte moves: a crash here leaves evidence of the
    // intent, not silence.
    assert_eq!(
        deliveries(&project, &asset),
        vec![(reservation.delivery_id.clone(), "preparing".into(), 1)]
    );

    engine_delivery::finalize_delivery(&project, &reservation, &outcome("ready_for_import", "C:/Unity/Assets/hero.glb"))
        .unwrap();

    let rows = deliveries(&project, &asset);
    assert_eq!(rows, vec![(reservation.delivery_id.clone(), "ready_for_import".into(), 1)]);
    let (root, folder, target): (String, String, String) = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT unity_project_root, unity_destination_folder, target_path
             FROM unity_deliveries WHERE delivery_id=?1",
            [&reservation.delivery_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((root.as_str(), folder.as_str()), ("C:/Unity", "Assets/Nexora/Props"));
    assert_eq!(target, "C:/Unity/Assets/hero.glb");
}

#[test]
fn a_grant_that_lapses_during_the_copy_does_not_erase_what_happened() {
    // The authorization decision happens once, at reservation. A grant that
    // expires (or is retired) while the copy runs must not delete the evidence
    // of a copy the gate had already allowed — and it must stop the *next*
    // delivery.
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);
    let reservation =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();

    approval::retire_consent(&project, &consent_id, approval::RetirementReason::UserRevoked).unwrap();

    engine_delivery::finalize_delivery(&project, &reservation, &outcome("ready_for_import", "C:/Unity/Assets/hero.glb"))
        .expect("recording a copy that was authorized is not an authorization decision");
    assert_eq!(deliveries(&project, &asset), vec![(reservation.delivery_id.clone(), "ready_for_import".into(), 1)]);

    let refused =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap_err();
    assert_eq!(refused, "asset has no approval record");
    assert_eq!(deliveries(&project, &asset).len(), 1, "a refused delivery writes nothing");

    // The lifecycle read keeps both facts apart: the copy happened, and the
    // approval no longer authorizes.
    let state = approval::asset_approval_state(&project, &asset).unwrap().unwrap();
    assert_eq!(state.state, "invalid_consent");
    assert_eq!(state.consent_state, "revoked");
    assert_eq!(state.delivery.expect("the delivery stays readable").status, "ready_for_import");
}

#[test]
fn expiry_during_the_copy_behaves_the_same_as_revocation() {
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);
    let reservation =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();

    project
        .with_db(|db| {
            db.execute(
                "UPDATE autonomy_consents SET expires_at_ms = 1 WHERE consent_id=?1",
                [&consent_id],
            )
            .map(|_| ())
        })
        .unwrap();

    engine_delivery::finalize_delivery(&project, &reservation, &outcome("ready_for_import", "C:/Unity/Assets/hero.glb"))
        .unwrap();
    assert!(engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").is_err());
    let state = approval::asset_approval_state(&project, &asset).unwrap().unwrap();
    assert_eq!(state.consent_state, "expired");
    assert!(state.delivery.is_some());
}

#[test]
fn a_failed_copy_marks_the_reservation_failed_and_never_reports_success() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);

    // The real copy path refuses here (no processing report), so the helper
    // must mark the reserved row failed and return the error — the caller never
    // receives a delivery id for a copy that did not happen.
    let error = match crate::deploy_unity_with_history(
        &project,
        &asset,
        "",
        "",
        crate::asset_delivery::AssetCategory::Prop,
    ) {
        Ok(_) => panic!("a refused copy must not produce a deployment"),
        Err(error) => error,
    };
    assert!(error.contains("quality gate"), "{error}");
    let rows = deliveries(&project, &asset);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "failed");
}

#[test]
fn finalization_is_idempotent_and_never_rewrites_a_recorded_delivery() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let reservation =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();
    engine_delivery::finalize_delivery(&project, &reservation, &outcome("ready_for_import", "C:/Unity/Assets/hero.glb"))
        .unwrap();

    let again = engine_delivery::finalize_delivery(
        &project,
        &reservation,
        &outcome("failed", "C:/Unity/Assets/other.glb"),
    )
    .expect_err("only a preparing row may be finalized");
    assert!(again.contains("not awaiting finalization"), "{again}");
    assert_eq!(
        deliveries(&project, &asset),
        vec![(reservation.delivery_id.clone(), "ready_for_import".into(), 1)],
        "a retry must not rewrite the recorded outcome"
    );

    let forged = engine_delivery::DeliveryReservation {
        delivery_id: "not-a-delivery".into(),
        revision: 1,
        asset_id: asset.clone(),
        engine: Engine::Unity,
    };
    let missing =
        engine_delivery::finalize_delivery(&project, &forged, &outcome("ready_for_import", "x"))
            .unwrap_err();
    assert!(missing.contains("not awaiting finalization"), "{missing}");
}

/// Finalization is bound to the reservation's identity, not just to an id a
/// caller happens to hold: one delivery's reservation cannot record another
/// asset's copy.
#[test]
fn a_reservation_cannot_finalize_another_assets_delivery() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let reservation =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();

    let mut impostor = reservation.clone();
    impostor.asset_id = "another-asset".into();
    let refused =
        engine_delivery::finalize_delivery(&project, &impostor, &outcome("ready_for_import", "x"))
            .expect_err("a reservation is bound to the asset it was granted for");
    assert!(refused.contains("not awaiting finalization"), "{refused}");
    assert_eq!(
        deliveries(&project, &asset),
        vec![(reservation.delivery_id.clone(), "preparing".into(), 1)],
        "a refused finalization leaves the row exactly as it was"
    );

    engine_delivery::finalize_delivery(
        &project,
        &reservation,
        &outcome("ready_for_import", "C:/Unity/Assets/hero.glb"),
    )
    .unwrap();
    assert_eq!(deliveries(&project, &asset)[0].1, "ready_for_import");
}

#[test]
fn a_retry_adds_a_revision_and_leaves_the_first_record_alone() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let first = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();
    engine_delivery::finalize_delivery(&project, &first, &outcome("ready_for_import", "C:/Unity/Assets/hero.glb")).unwrap();
    let second = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();

    assert_eq!(first.revision, 1);
    assert_eq!(second.revision, 2);
    assert_ne!(first.delivery_id, second.delivery_id);
    let rows = deliveries(&project, &asset);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], (first.delivery_id.clone(), "ready_for_import".into(), 1));
    assert_eq!(rows[1], (second.delivery_id.clone(), "preparing".into(), 2));
}

#[test]
fn duplicate_delivery_requests_make_distinct_records_and_both_need_the_gate() {
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO unity_project_targets (target_id, display_name, project_root, created_at_ms, updated_at_ms)
                 VALUES ('target-1','Unity','C:/Unity',1,1)",
                [],
            )
            .map(|_| ())
        })
        .unwrap();

    // A repeated request is the same delivery attempt: the row is reused and its
    // revision advances, so duplicates never fork the history.
    crate::jobs::create_unity_delivery(&project, &asset, "pj-1", "target-1", 1).unwrap();
    crate::jobs::create_unity_delivery(&project, &asset, "pj-1", "target-1", 2).unwrap();
    let rows = deliveries(&project, &asset);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, 2);

    approval::retire_consent(&project, &consent_id, approval::RetirementReason::FlowCompleted).unwrap();
    let refused = crate::jobs::create_unity_delivery(&project, &asset, "pj-1", "target-1", 3)
        .expect_err("a retired grant authorizes no new row");
    assert!(refused.to_string().contains("not approved"), "{refused}");
    assert_eq!(deliveries(&project, &asset), rows, "a refused request changes nothing");
}

#[test]
fn failing_a_delivery_never_touches_files_it_did_not_create() {
    let (dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let destination = dir.path().join("Unity/Assets/Nexora/Props");
    std::fs::create_dir_all(&destination).unwrap();
    let sentinel = destination.join("hero.glb.meta");
    std::fs::write(&sentinel, b"pre-existing").unwrap();

    let reservation = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();
    engine_delivery::fail_delivery(&project, &reservation, "copy refused").unwrap();

    assert!(sentinel.exists(), "recovery must never delete a file it did not write");
    assert_eq!(deliveries(&project, &asset)[0].1, "failed");
}

#[test]
fn a_delivery_left_preparing_survives_a_restart_as_unfinished() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let reservation = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();
    let root = project.root.clone();
    drop(project);

    let reopened = ProjectState::open(&root).unwrap();
    let state = approval::asset_approval_state(&reopened, &asset).unwrap().unwrap();
    let delivery = state.delivery.expect("an interrupted copy stays visible");
    assert_eq!(delivery.status, "preparing");
    assert_eq!(delivery.revision, 1);
    assert_eq!(delivery.created_at_ms > 0, true);
    // Unfinished is not delivered: the row says exactly what is known.
    assert_ne!(delivery.status, "delivered");
    assert_eq!(deliveries(&reopened, &asset)[0].0, reservation.delivery_id);
}

// ---------------------------------------------------------------- F-02 ------

#[test]
fn the_unity_verification_reads_the_canonical_gate() {
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);
    let reservation = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();

    let delivery = crate::verify_unity_delivery_for_asset(&project, &asset)
        .expect("a live approval with a recorded delivery verifies");
    assert_eq!(delivery.delivery_id, reservation.delivery_id);

    approval::retire_consent(&project, &consent_id, approval::RetirementReason::UserRevoked).unwrap();
    let refused = crate::verify_unity_delivery_for_asset(&project, &asset).expect_err("retired grant refuses");
    assert!(refused.contains("not approved for unity delivery"), "{refused}");
}

#[test]
fn verification_refuses_every_grant_state_that_is_not_live() {
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);

    project
        .with_db(|db| {
            db.execute(
                "UPDATE autonomy_consents SET expires_at_ms = 1 WHERE consent_id=?1",
                [&consent_id],
            )
            .map(|_| ())
        })
        .unwrap();
    let err = crate::verify_unity_delivery_for_asset(&project, &asset).expect_err("expired");
    assert!(err.contains("not approved for unity delivery"), "{err}");

    // A missing grant row and a legacy provenance are refused the same way.
    let other = model3d_asset(&project);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms, updated_at_ms)
                 VALUES (?1, 'approved', 'legacy', 5, 5, 5)",
                [&other],
            )
            .map(|_| ())
        })
        .unwrap();
    let legacy = crate::verify_unity_delivery_for_asset(&project, &other).expect_err("legacy");
    assert!(legacy.contains("not approved for unity delivery"), "{legacy}");
}

#[test]
fn verification_separates_approved_from_delivered() {
    let (_dir, project) = project();
    let asset = model3d_asset(&project);
    processing_job(&project);
    let consent = live_consent(&project);
    system_approval(&project, &asset, &consent.consent_id);

    let not_yet = crate::verify_unity_delivery_for_asset(&project, &asset).expect_err("no delivery yet");
    assert!(not_yet.contains("never been sent to Unity"), "{not_yet}");
}

// ---------------------------------------------------------------- F-03 ------

fn listed(project: &ProjectState, asset_id: &str) -> crate::AssetInfo {
    let db = project.db.lock().unwrap();
    crate::query_assets(&db, crate::ASSET_SELECT, [])
        .unwrap()
        .into_iter()
        .find(|a| a.asset_id == asset_id)
        .expect("the asset is listed")
}

#[test]
fn the_library_reports_current_authorization_and_keeps_the_decision() {
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);

    let listed_asset = listed(&project, &asset);
    assert_eq!(listed_asset.approval_status.as_deref(), Some("approved"));
    assert_eq!(listed_asset.approval_decision.as_deref(), Some("approved"));

    approval::retire_consent(&project, &consent_id, approval::RetirementReason::FlowCompleted).unwrap();
    let retired = listed(&project, &asset);
    assert_eq!(
        retired.approval_status.as_deref(),
        Some("invalid_consent"),
        "the library must not present a retired authorization as approved"
    );
    assert_eq!(
        retired.approval_decision.as_deref(),
        Some("approved"),
        "the historical decision stays visible"
    );
    // Nothing else about the asset changed.
    assert_eq!(retired.status, "ready");
    assert!(retired.managed_master_exists == listed_asset.managed_master_exists);
}

#[test]
fn the_library_reports_expiry_legacy_and_human_approvals_truthfully() {
    let (_dir, project) = project();
    let (expired_asset, consent_id) = ready_to_deliver(&project);
    project
        .with_db(|db| {
            db.execute(
                "UPDATE autonomy_consents SET expires_at_ms = 1 WHERE consent_id=?1",
                [&consent_id],
            )
            .map(|_| ())
        })
        .unwrap();
    assert_eq!(listed(&project, &expired_asset).approval_status.as_deref(), Some("invalid_consent"));

    let legacy = model3d_asset(&project);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms, updated_at_ms)
                 VALUES (?1, 'approved', 'legacy', 5, 5, 5)",
                [&legacy],
            )
            .map(|_| ())
        })
        .unwrap();
    assert_eq!(
        listed(&project, &legacy).approval_status.as_deref(),
        Some("legacy_requires_reapproval")
    );

    let human = model3d_asset(&project);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms, updated_at_ms, decision_source, actor_type, actor_id, approval_stage)
                 VALUES (?1, 'approved', 'user', 5, 5, 5, 'user', 'user', 'local-user', 'model3d_final')",
                [&human],
            )
            .map(|_| ())
        })
        .unwrap();
    let human_row = listed(&project, &human);
    assert_eq!(human_row.approval_status.as_deref(), Some("approved"));
    assert_eq!(human_row.approval_decision.as_deref(), Some("approved"));

    let unreviewed = model3d_asset(&project);
    let none = listed(&project, &unreviewed);
    assert_eq!(none.approval_status, None);
    assert_eq!(none.approval_decision, None);
}

#[test]
fn a_delivered_but_unauthorized_asset_reports_both_facts_in_the_list() {
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);
    let reservation = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "C:/Unity", "Assets/Props", "").unwrap();
    engine_delivery::finalize_delivery(&project, &reservation, &outcome("delivered", "C:/Unity/Assets/Props/hero.glb")).unwrap();
    approval::retire_consent(&project, &consent_id, approval::RetirementReason::FlowFailed).unwrap();

    let row = listed(&project, &asset);
    assert_eq!(row.approval_status.as_deref(), Some("invalid_consent"));
    assert_eq!(row.unity_delivery_status.as_deref(), Some("delivered"), "history is not hidden");
}

// ----------------------------------------------------------- F-07 / F-08 ----

#[test]
fn a_system_row_without_an_autonomy_source_is_never_reported_approved() {
    let (_dir, project) = project();
    let asset = model3d_asset(&project);
    processing_job(&project);
    let consent = live_consent(&project);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms,
                        updated_at_ms, decision_source, actor_type, actor_id, approval_stage, consent_id, decision_at_ms)
                 VALUES (?1, 'approved', 'system', 5, 5, 5,
                        'manual_system', 'system', 'nexora', 'model3d_final', ?2, 5)",
                params![asset, consent.consent_id],
            )
            .map(|_| ())
        })
        .unwrap();

    // The gate refuses it, so the state read must refuse it too.
    let valid: i64 = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM valid_asset_approvals WHERE asset_id=?1",
            [&asset],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(valid, 0);
    let state = approval::asset_approval_state(&project, &asset).unwrap().unwrap();
    assert_eq!(state.state, "invalid_consent");
    assert_ne!(state.next_action, "none");
}

#[test]
fn a_clock_rollback_cannot_revive_an_expired_grant() {
    // Simulated without touching the machine clock: the grant's expiry is in the
    // future compared with the wall clock, but this app already observed time
    // past it (the persisted high-water mark), which is exactly the state a
    // rollback produces.
    let (_dir, project) = project();
    let (asset, consent_id) = ready_to_deliver(&project);
    assert_eq!(
        project.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM valid_asset_approvals WHERE asset_id=?1",
            [&asset],
            |row| row.get::<_, i64>(0),
        ).unwrap(),
        1
    );

    let expires: i64 = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT expires_at_ms FROM autonomy_consents WHERE consent_id=?1",
            [&consent_id],
            |row| row.get(0),
        )
        .unwrap();
    // "We have already been past the expiry": the mark passes it, the wall clock
    // (rolled back) does not need to.
    project
        .with_db(|db| approval::note_trusted_now(db, expires + 1_000))
        .unwrap();

    let valid: i64 = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM valid_asset_approvals WHERE asset_id=?1",
            [&asset],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(valid, 0, "a lapsed grant must not come back when the clock is set back");
    let state = approval::asset_approval_state(&project, &asset).unwrap().unwrap();
    assert_eq!(state.consent_state, "expired");

    // The mark only moves forward.
    project
        .with_db(|db| approval::note_trusted_now(db, 1))
        .unwrap();
    let mark: i64 = project
        .db
        .lock()
        .unwrap()
        .query_row("SELECT high_water_ms FROM trusted_clock WHERE id=1", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(mark, expires + 1_000);
}

// ---------------------------------------------------------------- F-04 ------

/// A Unity project on disk — the folders the deployer validates — with an empty
/// `Assets/` tree an import can be reported from.
fn unity_project(project: &ProjectState, name: &str) -> std::path::PathBuf {
    let root = project.root.join(name);
    std::fs::create_dir_all(root.join("Assets")).unwrap();
    std::fs::create_dir_all(root.join("ProjectSettings")).unwrap();
    root
}

/// Write the file an engine import would produce and return its absolute path.
fn write_import(root: &std::path::Path, relative: &str) -> std::path::PathBuf {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"glb-bytes").unwrap();
    path
}

/// Reserve a delivery bound to `unity` and move it to `ready_for_import`.
fn reserved_for_import(project: &ProjectState, asset: &str, unity: &std::path::Path) -> String {
    let reservation = engine_delivery::begin_delivery(
        project,
        asset,
        Engine::Unity,
        &unity.to_string_lossy(),
        "Assets/Nexora",
        "",
    )
    .unwrap();
    crate::jobs::update_unity_delivery_status(
        project,
        &reservation.delivery_id,
        "ready_for_import",
        None,
        None,
        None,
        None,
    )
    .unwrap();
    reservation.delivery_id
}

fn recorded_import(project: &ProjectState, delivery_id: &str) -> Option<String> {
    project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT imported_asset_path FROM unity_deliveries WHERE delivery_id=?1",
            [delivery_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn recorded_status(project: &ProjectState, delivery_id: &str) -> String {
    project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT status FROM unity_deliveries WHERE delivery_id=?1",
            [delivery_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn delivery_status_cannot_be_forged_without_evidence() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let unity = unity_project(&project, "Unity");
    write_import(&unity, "Assets/Props/hero.glb");
    let reservation = engine_delivery::begin_delivery(
        &project,
        &asset,
        Engine::Unity,
        &unity.to_string_lossy(),
        "Assets/Nexora",
        "",
    )
    .unwrap();

    // Preparing cannot jump straight to delivered.
    let skipped = crate::jobs::update_unity_delivery_status(
        &project,
        &reservation.delivery_id,
        "delivered",
        None,
        Some("Assets/Props/hero.glb".into()),
        None,
        None,
    )
    .expect_err("preparing -> delivered is not a legal transition");
    assert!(skipped.to_string().contains("cannot move to"), "{skipped}");

    crate::jobs::update_unity_delivery_status(
        &project,
        &reservation.delivery_id,
        "ready_for_import",
        None,
        None,
        None,
        None,
    )
    .unwrap();

    let no_path = crate::jobs::update_unity_delivery_status(
        &project,
        &reservation.delivery_id,
        "delivered",
        None,
        None,
        None,
        None,
    )
    .expect_err("delivered needs the imported path");
    assert!(
        no_path.to_string().contains("imported asset path"),
        "{no_path}"
    );

    let escaping = crate::jobs::update_unity_delivery_status(
        &project,
        &reservation.delivery_id,
        "delivered",
        None,
        Some("../../etc/passwd".into()),
        None,
        None,
    )
    .expect_err("a path outside the project is not evidence");
    assert!(
        escaping.to_string().contains("must not leave the project"),
        "{escaping}"
    );

    let unknown = crate::jobs::update_unity_delivery_status(
        &project,
        &reservation.delivery_id,
        "shipped",
        None,
        None,
        None,
        None,
    )
    .expect_err("unknown status is refused");
    assert!(
        unknown.to_string().contains("unknown delivery status"),
        "{unknown}"
    );

    // The legitimate path still works — and it names a file that really exists.
    crate::jobs::update_unity_delivery_status(
        &project,
        &reservation.delivery_id,
        "delivered",
        None,
        Some("Assets/Props/hero.glb".into()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(deliveries(&project, &asset)[0].1, "delivered");
    let completed: Option<i64> = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT completed_at_ms FROM unity_deliveries WHERE delivery_id=?1",
            [&reservation.delivery_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(completed.unwrap_or(0) > 0, "completion is timestamped");
}

// ------------------------------------------------------------------ R-03 -----

#[test]
fn a_relative_and_an_absolute_import_path_are_one_identity() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let unity = unity_project(&project, "Unity");
    let imported = write_import(&unity, "Assets/Props/hero.glb");

    let relative = reserved_for_import(&project, &asset, &unity);
    crate::jobs::update_unity_delivery_status(
        &project,
        &relative,
        "delivered",
        None,
        Some("Assets/Props/hero.glb".into()),
        None,
        None,
    )
    .unwrap();

    let absolute = reserved_for_import(&project, &asset, &unity);
    crate::jobs::update_unity_delivery_status(
        &project,
        &absolute,
        "delivered",
        None,
        Some(imported.to_string_lossy().into_owned()),
        None,
        None,
    )
    .unwrap();

    // A Windows-style spelling names the same in-project file.
    let windows_style = reserved_for_import(&project, &asset, &unity);
    crate::jobs::update_unity_delivery_status(
        &project,
        &windows_style,
        "delivered",
        None,
        Some("Assets\\Props\\hero.glb".into()),
        None,
        None,
    )
    .unwrap();

    for (delivery, spelling) in [
        (&relative, "relative"),
        (&absolute, "absolute"),
        (&windows_style, "windows-style"),
    ] {
        assert_eq!(
            recorded_import(&project, delivery).as_deref(),
            Some("Assets/Props/hero.glb"),
            "{spelling} spelling must record the same identity"
        );
        assert_eq!(recorded_status(&project, delivery), "delivered");
    }
}

#[test]
fn a_delivery_is_refused_when_the_import_cannot_be_proven() {
    let (dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let unity = unity_project(&project, "Unity");
    let delivery = reserved_for_import(&project, &asset, &unity);
    // A real file that exists, but not in this delivery's project.
    let outside = dir.path().join("outside.glb");
    std::fs::write(&outside, b"not-in-the-project").unwrap();
    let in_project = unity.to_string_lossy();

    let refused = [
        ("../escape.glb".to_string(), "must not leave the project"),
        (
            "Assets/Props/../../escape.glb".to_string(),
            "must not leave the project",
        ),
        (
            format!("{in_project}/Assets/Props/missing.glb"),
            "does not exist",
        ),
        (
            outside.to_string_lossy().into_owned(),
            "must not leave the project",
        ),
        (
            unity.join("Assets").to_string_lossy().into_owned(),
            "not a file",
        ),
    ];
    for (path, expected) in refused {
        let error = crate::jobs::update_unity_delivery_status(
            &project,
            &delivery,
            "delivered",
            None,
            Some(path.clone()),
            None,
            None,
        )
        .expect_err("an unproven import is not evidence");
        assert!(error.to_string().contains(expected), "{path}: {error}");
        assert_eq!(
            recorded_status(&project, &delivery),
            "ready_for_import",
            "{path} changed the row"
        );
        assert_eq!(
            recorded_import(&project, &delivery),
            None,
            "{path} was recorded as evidence"
        );
    }

    // The same path inside the project is accepted once it really exists.
    write_import(&unity, "Assets/Props/missing.glb");
    crate::jobs::update_unity_delivery_status(
        &project,
        &delivery,
        "delivered",
        None,
        Some(format!("{in_project}/Assets/Props/missing.glb")),
        None,
        None,
    )
    .unwrap();
    assert_eq!(recorded_status(&project, &delivery), "delivered");
}

#[test]
fn a_delivery_without_a_usable_root_cannot_claim_an_import() {
    let (dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let outside = dir.path().join("imported.glb");
    std::fs::write(&outside, b"bytes").unwrap();
    let absolute = outside.to_string_lossy().into_owned();

    // No root recorded at all (the legacy `create_unity_delivery` shape).
    let no_root =
        engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "").unwrap();
    crate::jobs::update_unity_delivery_status(
        &project,
        &no_root.delivery_id,
        "ready_for_import",
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let error = crate::jobs::update_unity_delivery_status(
        &project,
        &no_root.delivery_id,
        "delivered",
        None,
        Some(absolute.clone()),
        None,
        None,
    )
    .expect_err("a delivery with no project root cannot prove an import");
    assert!(error.to_string().contains("no project root"), "{error}");
    assert_eq!(
        recorded_status(&project, &no_root.delivery_id),
        "ready_for_import"
    );

    // A root that is not a directory is not a root.
    let missing_root = dir.path().join("no-such-unity-project");
    let broken = reserved_for_import(&project, &asset, &missing_root);
    let error = crate::jobs::update_unity_delivery_status(
        &project,
        &broken,
        "delivered",
        None,
        Some(absolute),
        None,
        None,
    )
    .expect_err("a missing root cannot prove an import");
    assert!(error.to_string().contains("not a folder"), "{error}");
    assert_eq!(recorded_status(&project, &broken), "ready_for_import");
    assert_eq!(recorded_import(&project, &broken), None);
}

#[test]
fn a_recorded_import_identity_survives_a_reopen_and_leaves_other_rows_alone() {
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let unity = unity_project(&project, "Unity");
    let imported = write_import(&unity, "Assets/Props/hero.glb");

    let delivered = reserved_for_import(&project, &asset, &unity);
    let untouched = reserved_for_import(&project, &asset, &unity);
    crate::jobs::update_unity_delivery_status(
        &project,
        &delivered,
        "delivered",
        None,
        Some(imported.to_string_lossy().into_owned()),
        None,
        None,
    )
    .unwrap();
    let rows_before = deliveries(&project, &asset).len();
    let root = project.root.clone();
    drop(project);

    let reopened = ProjectState::open(&root).unwrap();
    assert_eq!(recorded_status(&reopened, &delivered), "delivered");
    assert_eq!(
        recorded_import(&reopened, &delivered).as_deref(),
        Some("Assets/Props/hero.glb"),
        "the recorded identity is the project-relative path"
    );
    // The other delivery is exactly what it was.
    assert_eq!(recorded_status(&reopened, &untouched), "ready_for_import");
    assert_eq!(recorded_import(&reopened, &untouched), None);
    assert_eq!(deliveries(&reopened, &asset).len(), rows_before);
}

// ------------------------------------------------- R-01 (deliver_asset_to_engine) ------

/// A ready 3D asset whose approved master really exists on disk, so a delivery
/// adapter can copy it. The plain fixture above only records the path.
fn model3d_asset_with_master(project: &ProjectState) -> (String, std::path::PathBuf) {
    let id = Uuid::now_v7().to_string();
    let master = project
        .root
        .join("assets")
        .join("masters")
        .join(format!("{id}.glb"));
    std::fs::create_dir_all(master.parent().unwrap()).unwrap();
    // The master must be real geometry: the delivery gate counts LOD0 triangles
    // on the verified publication, so a placeholder would be refused.
    let bytes = crate::blender_adapter::test_support::glb(2);
    std::fs::write(&master, &bytes).unwrap();
    // Every engine copy now demands the approved job's verified publication;
    // this fixture publishes exactly the bytes the approved master carries.
    let publication = project
        .root
        .join(".nexora")
        .join("jobs")
        .join("pj-1")
        .join("model3d_processing");
    std::fs::create_dir_all(&publication).unwrap();
    crate::blender_adapter::test_support::valid_publication_with_master(&publication, &bytes);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path,
                        file_size, checksum, imported_at_ms, status, media_kind, source_type, processing_status)
                 VALUES (?1, ?2, 'hero.glb', ?3, 9, 'abcd', 1, 'ready', 'model3d', 'generated', 'approved')",
                params![id, project.manifest.project_id, master.to_string_lossy()],
            )
            .map(|_| ())
        })
        .unwrap();
    (id, master)
}

fn engine_input(asset_id: &str, engine: &str, root: &std::path::Path) -> crate::DeliverAssetToEngineInput {
    crate::DeliverAssetToEngineInput {
        asset_id: asset_id.to_string(),
        engine: engine.to_string(),
        project_root: root.to_string_lossy().into_owned(),
        destination: None,
        replace_existing: Some(false),
        category: None,
    }
}

/// The original defect: the copy ran first and the delivery row was written
/// afterwards, so a grant that lapsed during the copy left files in the engine
/// project with no delivery history at all.
///
/// This drives the real `deliver_asset_to_engine` path and retires the grant at
/// the exact seam between the durable reservation and the first byte, which is
/// deterministic — no sleep, no clock injection.
#[test]
fn deliver_asset_to_engine_reserves_before_copying_and_survives_retirement() {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&dir.path().join("project"), "Delivery").unwrap();
    let (asset, master) = model3d_asset_with_master(&project);
    processing_job(&project);
    let consent = live_consent(&project);
    system_approval(&project, &asset, &consent.consent_id);

    let godot = dir.path().join("GodotGame");
    std::fs::create_dir_all(&godot).unwrap();
    std::fs::write(godot.join("project.godot"), b"config_version=5").unwrap();
    let target = godot.join("assets/nexora/hero.glb");
    let input = engine_input(&asset, "godot", &godot);

    let consent_id = consent.consent_id.clone();
    let result = crate::deliver_asset_to_engine_inner(&project, &input, |reservation| {
        // The reservation is durable before the copy, and nothing has reached
        // the destination yet — the ordering the defect got wrong.
        assert_eq!(
            deliveries(&project, &asset),
            vec![(reservation.delivery_id.clone(), "preparing".into(), 1)],
            "the delivery row must exist before the copy"
        );
        assert!(
            !target.is_file() && !target.parent().unwrap().exists(),
            "no destination byte may exist while the row is being reserved"
        );
        // The grant dies mid-copy: the already-authorized operation may finish,
        // and its evidence must survive.
        approval::retire_consent(&project, &consent_id, approval::RetirementReason::UserRevoked)
            .unwrap();
    })
    .expect("a copy authorized at reservation time completes under that authorization");

    // Destination state: the approved bytes are really there.
    assert!(target.is_file(), "{}", target.display());
    assert_eq!(std::fs::read(&target).unwrap(), std::fs::read(&master).unwrap());

    // Database state: one finalized row, the one the caller was given.
    let rows = deliveries(&project, &asset);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, result.delivery_id);
    assert_eq!(rows[0].1, "ready_for_import");
    assert_eq!(rows[0].2, 1, "the reservation keeps revision 1");
    let (root, folder, path): (String, String, String) = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT unity_project_root, unity_destination_folder, target_path
             FROM unity_deliveries WHERE delivery_id=?1",
            [&result.delivery_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(root.as_str(), godot.to_string_lossy().as_ref());
    assert!(folder.ends_with("assets/nexora") || folder.ends_with("assets\\nexora"), "{folder}");
    assert_eq!(std::path::Path::new(&path), target.as_path());

    // A subsequent delivery is refused and changes nothing.
    let refused = crate::deliver_asset_to_engine_inner(&project, &input, |_| {})
        .expect_err("a retired grant authorizes no second delivery");
    assert!(refused.to_lowercase().contains("approval"), "{refused}");
    assert_eq!(deliveries(&project, &asset), rows, "a refused request writes nothing");
    assert_eq!(std::fs::read(&target).unwrap(), std::fs::read(&master).unwrap());
}

/// The Unity branch of the same command: the copy is refused by the quality
/// gate, and the only proof that the reservation came first is that a `failed`
/// row exists at all — the old code wrote nothing on that path.
#[test]
fn the_unity_branch_of_deliver_asset_to_engine_reserves_before_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&dir.path().join("project"), "Delivery").unwrap();
    let (asset, _consent) = ready_to_deliver(&project);

    let unity = dir.path().join("UnityGame");
    std::fs::create_dir_all(unity.join("Assets")).unwrap();
    std::fs::create_dir_all(unity.join("ProjectSettings")).unwrap();
    let input = engine_input(&asset, "unity", &unity);

    let error = crate::deliver_asset_to_engine_inner(&project, &input, |_| {})
        .expect_err("the quality gate refuses before any copy");
    assert!(error.contains("quality gate"), "{error}");

    let rows = deliveries(&project, &asset);
    assert_eq!(rows.len(), 1, "the reservation exists even though the copy was refused");
    assert_eq!(rows[0].1, "failed", "a refused copy is recorded as failed");
    let message: Option<String> = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT error_message FROM unity_deliveries WHERE delivery_id=?1",
            [&rows[0].0],
            |row| row.get(0),
        )
        .unwrap();
    assert!(message.unwrap_or_default().contains("quality gate"));
    assert!(
        !unity.join("Assets").join("Nexora").exists(),
        "a refused copy writes no destination bytes"
    );
}

// ------------------------------------------------- R-02 (expiry storage class) ------

fn consent_with_raw_expiry(project: &ProjectState, consent_id: &str, value: &str) {
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO autonomy_consents (consent_id, scope, plan_ref, surface, granted_at_ms,
                        expires_at_ms, revoked_at_ms, project_id, actor)
                 VALUES (?1, ?2, NULL, 'test', 1, ?3, NULL, ?4, 'local-user')",
                params![
                    consent_id,
                    AUTONOMY_SCOPE_ASSET_PIPELINE,
                    value,
                    project.manifest.project_id
                ],
            )
            .map(|_| ())
        })
        .unwrap();
}

/// Only a genuine INTEGER storage class may authorize. SQLite's INTEGER
/// affinity converts some text on insert (and a REAL stays REAL), so the test
/// records the *stored* class and asserts the gate closes for every one of them.
#[test]
fn a_malformed_expiry_cannot_authorize_a_delivery() {
    // Columns: input, the storage class SQLite actually keeps after INTEGER
    // affinity, and why it must not authorize. '1e18' is the interesting one:
    // affinity turns it into a genuine INTEGER, so only the plausibility bound
    // (a grant may not outlive its own grant time by a century) can refuse it.
    let cases: [(&str, &str); 7] = [
        ("999999999999999999999", "real"),
        ("1e18", "integer"),
        ("abc", "text"),
        ("", "text"),
        ("   ", "text"),
        ("1.5", "real"),
        ("-5", "integer"),
    ];
    for (value, expected_storage) in cases {
        let (_dir, project) = project();
        let asset = model3d_asset(&project);
        processing_job(&project);
        consent_with_raw_expiry(&project, "c-bad", value);
        system_approval(&project, &asset, "c-bad");

        let stored: String = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT typeof(expires_at_ms) FROM autonomy_consents WHERE consent_id='c-bad'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, expected_storage, "stored class for {value:?}");

        let refused = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "")
            .expect_err("a non-integer expiry authorizes nothing");
        assert_eq!(refused, "asset has no approval record", "{value:?}");

        let state = approval::asset_approval_state(&project, &asset)
            .unwrap()
            .expect("the lifecycle read still answers");
        assert_eq!(state.state, "invalid_consent", "{value:?}");
        assert_eq!(state.consent_state, "expired", "{value:?}");
        if stored != "integer" {
            assert_eq!(
                state.consent_expires_at_ms, None,
                "a non-integer expiry is not exposed as a timestamp ({value:?})"
            );
        }
        assert_eq!(deliveries(&project, &asset).len(), 0, "{value:?}");
    }

    // Positive control: the strict rule must not reject a real integer expiry.
    let (_dir, project) = project();
    let (asset, _consent) = ready_to_deliver(&project);
    let reservation = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "")
        .expect("a live INTEGER expiry still authorizes");
    assert_eq!(reservation.revision, 1);
}

// --------------------------------- AR-01 / AR-02 (grant-time domain) ---------

/// Insert a grant with the storage class the caller chose. `Value` is bound
/// as-is, so INTEGER affinity still does what it does (a numeric TEXT becomes a
/// genuine INTEGER) — exactly the behaviour the review exploited.
fn consent_with_raw_times(
    project: &ProjectState,
    consent_id: &str,
    granted: Value,
    expires: Value,
) {
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO autonomy_consents (consent_id, scope, plan_ref, surface, granted_at_ms,
                        expires_at_ms, revoked_at_ms, project_id, actor)
                 VALUES (?1, ?2, NULL, 'test', ?3, ?4, NULL, ?5, 'local-user')",
                params![
                    consent_id,
                    AUTONOMY_SCOPE_ASSET_PIPELINE,
                    granted,
                    expires,
                    project.manifest.project_id
                ],
            )
            .map(|_| ())
        })
        .unwrap();
}

fn stored_timestamp_classes(project: &ProjectState, consent_id: &str) -> (String, String) {
    project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT typeof(granted_at_ms), typeof(expires_at_ms)
             FROM autonomy_consents WHERE consent_id=?1",
            [consent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

fn valid_approval_count(project: &ProjectState, asset_id: &str) -> i64 {
    project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM valid_asset_approvals WHERE asset_id=?1",
            [asset_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// AR-01: 041's century ceiling is meaningless when `granted_at_ms` itself is
/// garbage — '1e18' in both columns compared two absurd magnitudes and read as
/// a live grant. Neither view may authorize or report `approved/active` for a
/// grant time that is not a real millisecond timestamp, and the malformed value
/// must not escape as a lifecycle timestamp either (AR-02).
#[test]
fn a_corrupt_grant_timestamp_cannot_authorize_a_delivery() {
    let now = crate::settings::now_ms() as i64;
    let live = now + 30 * 60 * 1000;
    // label, granted, expires, and the storage class each column really keeps.
    let cases: Vec<(&str, Value, Value, (&str, &str))> = vec![
        (
            "non-numeric TEXT",
            Value::Text("abc".into()),
            Value::Integer(live),
            ("text", "integer"),
        ),
        (
            "numeric TEXT affinity turns into 1e18",
            Value::Text("1e18".into()),
            Value::Integer(live),
            ("integer", "integer"),
        ),
        (
            "the review's bypass: '1e18' in both columns",
            Value::Text("1e18".into()),
            Value::Text("1e18".into()),
            ("integer", "integer"),
        ),
        (
            "REAL",
            Value::Real(1_500_000_000_000.5),
            Value::Integer(live),
            ("real", "integer"),
        ),
        (
            "BLOB",
            Value::Blob(vec![1, 2, 3]),
            Value::Integer(live),
            ("blob", "integer"),
        ),
        (
            "zero",
            Value::Integer(0),
            Value::Integer(live),
            ("integer", "integer"),
        ),
        (
            "negative",
            Value::Integer(-1),
            Value::Integer(live),
            ("integer", "integer"),
        ),
        (
            "i64::MIN",
            Value::Integer(i64::MIN),
            Value::Integer(live),
            ("integer", "integer"),
        ),
        (
            "i64::MAX in both columns",
            Value::Integer(i64::MAX),
            Value::Integer(i64::MAX),
            ("integer", "integer"),
        ),
        (
            "i64::MAX grant with an honest expiry",
            Value::Integer(i64::MAX),
            Value::Integer(live),
            ("integer", "integer"),
        ),
        (
            "one millisecond past the supported domain",
            Value::Integer(253_402_300_800_000),
            Value::Integer(253_402_300_799_999),
            ("integer", "integer"),
        ),
    ];

    for (label, granted, expires, expected_classes) in cases {
        let (_dir, project) = project();
        let asset = model3d_asset(&project);
        processing_job(&project);
        consent_with_raw_times(&project, "c-bad", granted, expires);
        system_approval(&project, &asset, "c-bad");

        assert_eq!(
            stored_timestamp_classes(&project, "c-bad"),
            (
                expected_classes.0.to_string(),
                expected_classes.1.to_string()
            ),
            "{label}: the fixture must store the representation it claims"
        );

        // The gate a delivery reads refuses it, and the state read agrees.
        assert_eq!(valid_approval_count(&project, &asset), 0, "{label}");
        let refused = engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "")
            .expect_err("a corrupt grant timestamp authorizes nothing");
        assert_eq!(refused, "asset has no approval record", "{label}");

        let state = approval::asset_approval_state(&project, &asset)
            .unwrap()
            .expect("the lifecycle read still answers");
        assert_eq!(state.state, "invalid_consent", "{label}");
        assert_eq!(state.consent_state, "expired", "{label}");
        assert_eq!(
            state.consent_expires_at_ms, None,
            "{label}: a malformed expiry is never exposed as a timestamp"
        );
        assert_eq!(deliveries(&project, &asset).len(), 0, "{label}");
    }
}

/// AR-01 positive control and the safe-arithmetic edges: an honest grant still
/// authorizes, the century ceiling is inclusive, a malformed relation is refused
/// without leaking its expiry, and anything shown stays inside the domain a
/// JavaScript `Date` can format.
#[test]
fn a_grant_time_inside_the_supported_domain_still_authorizes() {
    let now = crate::settings::now_ms() as i64;
    const MAX_MS: i64 = 253_402_300_799_999;
    const CENTURY: i64 = 3_153_600_000_000;
    // label, granted, expires, authorizes, the expiry may be shown as a date.
    let cases: [(&str, i64, i64, bool, bool); 8] = [
        (
            "a 30-minute grant",
            now - 60_000,
            now + 1_800_000,
            true,
            true,
        ),
        (
            "a 30-day grant",
            now - 60_000,
            now + 2_592_000_000,
            true,
            true,
        ),
        (
            "a one-year grant",
            now - 60_000,
            now + 31_536_000_000,
            true,
            true,
        ),
        ("exactly one century", now, now + CENTURY, true, true),
        (
            "one century and one millisecond",
            now,
            now + CENTURY + 1,
            false,
            false,
        ),
        (
            "an expiry one millisecond in the past",
            now - 3_600_000,
            now - 1,
            false,
            true,
        ),
        (
            "a grant that lapsed a day ago",
            now - 86_400_000,
            now - 86_400_000 + 1_800_000,
            false,
            true,
        ),
        (
            "the upper edge of the supported domain",
            MAX_MS - CENTURY,
            MAX_MS,
            true,
            true,
        ),
    ];

    for (label, granted, expires, authorized, showable) in cases {
        let (_dir, project) = project();
        let asset = model3d_asset(&project);
        processing_job(&project);
        consent_with_raw_times(
            &project,
            "c-ok",
            Value::Integer(granted),
            Value::Integer(expires),
        );
        system_approval(&project, &asset, "c-ok");

        let state = approval::asset_approval_state(&project, &asset)
            .unwrap()
            .unwrap();
        if authorized {
            assert_eq!(valid_approval_count(&project, &asset), 1, "{label}");
            engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "")
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(state.state, "approved", "{label}");
            assert_eq!(state.consent_state, "active", "{label}");
        } else {
            assert_eq!(valid_approval_count(&project, &asset), 0, "{label}");
            let refused =
                engine_delivery::begin_delivery(&project, &asset, Engine::Unity, "", "", "")
                    .expect_err("an expired or out-of-contract grant authorizes nothing");
            assert_eq!(refused, "asset has no approval record", "{label}");
            assert_eq!(state.state, "invalid_consent", "{label}");
            assert_eq!(state.consent_state, "expired", "{label}");
        }
        assert_eq!(
            state.consent_expires_at_ms,
            if showable { Some(expires) } else { None },
            "{label}"
        );
        if let Some(exposed) = state.consent_expires_at_ms {
            assert!(
                exposed > 0 && exposed <= MAX_MS,
                "{label}: an exposed expiry must stay inside the supported domain"
            );
        }
    }
}

/// Migration 042 changes view logic only. Replaying it over itself must keep
/// every stored grant and approval byte-for-byte, write one ledger row, and
/// leave the corrected behaviour in place.
#[test]
fn replaying_042_keeps_every_stored_grant_fact_and_the_ledger() {
    let (_dir, project) = project();
    let corrupt_asset = model3d_asset(&project);
    processing_job(&project);
    consent_with_raw_times(
        &project,
        "c-bad",
        Value::Text("1e18".into()),
        Value::Text("1e18".into()),
    );
    system_approval(&project, &corrupt_asset, "c-bad");
    let honest = live_consent(&project);
    let honest_asset = model3d_asset(&project);
    system_approval(&project, &honest_asset, &honest.consent_id);

    let grants = |project: &ProjectState| -> Vec<String> {
        let db = project.db.lock().unwrap();
        let mut stmt = db
            .prepare(
                "SELECT consent_id, typeof(granted_at_ms), quote(granted_at_ms),
                        typeof(expires_at_ms), quote(expires_at_ms),
                        COALESCE(quote(revoked_at_ms), 'null'), scope, surface,
                        COALESCE(project_id, ''), COALESCE(actor, '')
                 FROM autonomy_consents ORDER BY consent_id",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                let mut cells = Vec::new();
                for index in 0..10 {
                    cells.push(row.get::<_, String>(index).unwrap_or_default());
                }
                Ok(cells.join("|"))
            })
            .unwrap();
        rows.map(|row| row.unwrap()).collect()
    };
    let approvals = |project: &ProjectState| -> Vec<String> {
        let db = project.db.lock().unwrap();
        let mut stmt = db
            .prepare(
                "SELECT asset_id, status, COALESCE(actor_type, ''), COALESCE(decision_source, ''),
                        COALESCE(consent_id, ''), COALESCE(approval_stage, ''), quote(approved_at_ms)
                 FROM asset_approvals ORDER BY asset_id",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                let mut cells = Vec::new();
                for index in 0..7 {
                    cells.push(row.get::<_, String>(index).unwrap_or_default());
                }
                Ok(cells.join("|"))
            })
            .unwrap();
        rows.map(|row| row.unwrap()).collect()
    };

    let grants_before = grants(&project);
    let approvals_before = approvals(&project);
    project
        .db
        .lock()
        .unwrap()
        .execute_batch(include_str!("../migrations/042_grant_time_domain.sql"))
        .unwrap();

    assert_eq!(
        grants(&project),
        grants_before,
        "no grant fact may be rewritten"
    );
    assert_eq!(
        approvals(&project),
        approvals_before,
        "no approval fact may be rewritten"
    );
    let (version, ledger_rows): (i64, i64) = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT MAX(version), (SELECT COUNT(*) FROM schema_version WHERE version=42)
             FROM schema_version",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    // The subject is the ledger row, not the current schema head: a later
    // migration moves the head without replaying 042, and pinning 42 would make
    // this test fail for a reason it does not measure.
    assert_eq!(ledger_rows, 1, "a replay writes no second ledger row");
    assert!(
        version >= 42,
        "replaying 042 never moves the schema ledger backwards: {version}"
    );

    // The replay left the corrected behaviour in place, for both rows.
    assert_eq!(valid_approval_count(&project, &corrupt_asset), 0);
    assert_eq!(valid_approval_count(&project, &honest_asset), 1);
    let corrupt = approval::asset_approval_state(&project, &corrupt_asset)
        .unwrap()
        .unwrap();
    assert_eq!(corrupt.state, "invalid_consent");
    assert_eq!(corrupt.consent_expires_at_ms, None);
    let live = approval::asset_approval_state(&project, &honest_asset)
        .unwrap()
        .unwrap();
    assert_eq!(live.state, "approved");
    assert_eq!(live.consent_expires_at_ms, Some(honest.expires_at_ms));
}
