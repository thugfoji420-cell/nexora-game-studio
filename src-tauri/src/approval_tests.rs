//! Phase 1 regression tests: an approval must say who decided it, and a system
//! decision must be backed by a live, scoped autonomy consent.
//!
//! These live beside the module they defend (`approval.rs` + the approval
//! commands in `jobs.rs`) instead of inside the already very large jobs test
//! module.

use rusqlite::params;
use uuid::Uuid;

use crate::approval::{self, AUTONOMY_SCOPE_ASSET_PIPELINE};
use crate::jobs::{approve_image_asset, approve_image_asset_by_system};
use crate::project::ProjectState;

fn project() -> (tempfile::TempDir, ProjectState) {
    let dir = tempfile::tempdir().unwrap();
    let state = ProjectState::create(&dir.path().join("project"), "Phase1").unwrap();
    (dir, state)
}

/// A managed generated image the image gate can review.
fn image_asset(project: &ProjectState) -> String {
    let id = Uuid::now_v7().to_string();
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path,
                        file_size, checksum, imported_at_ms, status, media_kind, source_type, processing_status)
                 VALUES (?1, ?2, 'concept.png', ?3, 4, 'abcd', 1, 'ready', 'image', 'generated', 'needs_review')",
                params![id, project.manifest.project_id, format!("assets/masters/{id}.png")],
            )
            .map(|_| ())
        })
        .unwrap();
    id
}

fn asset_row(project: &ProjectState, asset_id: &str) -> (String, String, String, Option<String>, String) {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT actor_type, decision_source, approval_stage, consent_id,
                COALESCE(provenance_json, '')
         FROM asset_approvals WHERE asset_id=?1",
        [asset_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )
    .unwrap()
}

fn in_valid_view(project: &ProjectState, asset_id: &str) -> i64 {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM valid_asset_approvals WHERE asset_id=?1",
        [asset_id],
        |row| row.get(0),
    )
    .unwrap()
}

#[test]
fn a_user_approval_records_the_user_and_the_image_stage() {
    let (_dir, project) = project();
    let asset = image_asset(&project);

    approve_image_asset(&project, &asset, None).unwrap();

    let (actor, source, stage, consent, provenance) = asset_row(&project, &asset);
    assert_eq!(actor, "user");
    assert_eq!(source, "user");
    assert_eq!(stage, "image_handoff");
    assert_eq!(consent, None);
    assert!(provenance.contains("\"actorType\":\"user\""));
    assert_eq!(in_valid_view(&project, &asset), 1);
}

#[test]
fn a_system_approval_without_a_consent_is_refused_and_writes_nothing() {
    let (_dir, project) = project();
    let asset = image_asset(&project);

    let error = approve_image_asset_by_system(&project, &asset, None, "missing-consent", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("recorded consent"), "{error}");

    let rows: i64 = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM asset_approvals WHERE asset_id=?1",
            [&asset],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(rows, 0, "a refused system approval must not create a row");
}

#[test]
fn a_system_approval_is_attributable_to_its_consent() {
    let (_dir, project) = project();
    let asset = image_asset(&project);
    let consent = approval::grant_consent(&project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-1"), "test")
        .unwrap();

    approve_image_asset_by_system(&project, &asset, None, &consent.consent_id, Some("plan-1"))
        .unwrap();

    let (actor, source, stage, recorded_consent, provenance) = asset_row(&project, &asset);
    assert_eq!(actor, "system");
    assert_eq!(source, "autonomy_consent");
    assert_eq!(stage, "image_handoff");
    assert_eq!(recorded_consent.as_deref(), Some(consent.consent_id.as_str()));
    assert!(provenance.contains("\"planRef\":\"plan-1\""));
    assert_eq!(in_valid_view(&project, &asset), 1);
}

#[test]
fn a_consent_cannot_authorize_another_plan_or_survive_revocation() {
    let (_dir, project) = project();
    let first = image_asset(&project);
    let second = image_asset(&project);
    let consent = approval::grant_consent(&project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-1"), "test")
        .unwrap();

    let mismatch = approve_image_asset_by_system(&project, &first, None, &consent.consent_id, Some("plan-2"))
        .unwrap_err()
        .to_string();
    assert!(mismatch.contains("different plan"), "{mismatch}");

    approval::revoke_consent(&project, &consent.consent_id).unwrap();
    let revoked = approve_image_asset_by_system(&project, &second, None, &consent.consent_id, Some("plan-1"))
        .unwrap_err()
        .to_string();
    assert!(revoked.contains("revoked"), "{revoked}");
}

#[test]
fn the_gate_view_refuses_a_system_row_that_lost_its_consent() {
    let (_dir, project) = project();
    let asset = image_asset(&project);

    // A row that claims a system/autonomy decision but names no consent is not
    // a valid approval, even though its status column says `approved`.
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, created_at_ms, updated_at_ms,
                        decision_source, actor_type, approval_stage, consent_id)
                 VALUES (?1, 'approved', 'system:autonomy_consent', 1, 1,
                        'autonomy_consent', 'system', 'image_handoff', NULL)",
                [&asset],
            )
            .map(|_| ())
        })
        .unwrap();

    assert_eq!(in_valid_view(&project, &asset), 0);
}

#[test]
fn an_image_approval_cannot_open_the_final_3d_gate() {
    let (_dir, project) = project();
    let asset = image_asset(&project);
    approve_image_asset(&project, &asset, None).unwrap();

    let final_gate: i64 = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM valid_asset_approvals WHERE asset_id=?1 AND approval_stage='model3d_final'",
            [&asset],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(final_gate, 0, "the image stage must not satisfy the 3D stage");
}

// --- legacy hardening (migration 035) ---

    fn legacy_approval(project: &ProjectState, asset_id: &str) {
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms, updated_at_ms, actor_type, decision_source, approval_stage)
                     VALUES (?1, 'approved', 'user', 1, 1, 1, 'legacy', 'legacy', 'image_handoff')",
                    [asset_id],
                )
                .map(|_| ())
            })
            .unwrap();
    }

    #[test]
    fn a_legacy_approval_is_readable_history_but_cannot_open_a_gate() {
        let (_dir, project) = project();
        let asset = image_asset(&project);
        legacy_approval(&project, &asset);

        // The row is preserved for audit...
        let (actor, source, _, _, _) = asset_row(&project, &asset);
        assert_eq!(actor, "legacy");
        assert_eq!(source, "legacy");
        // ...but it no longer authorizes the handoff.
        assert_eq!(in_valid_view(&project, &asset), 0);

        let state = approval::asset_approval_state(&project, &asset)
            .unwrap()
            .expect("state row");
        assert_eq!(state.state, "legacy_requires_reapproval");
        assert!(state.reason.contains("approve it again as the user"));

        // A genuine user decision replaces the legacy provenance and restores
        // the gate; nothing is deleted.
        approve_image_asset(&project, &asset, None).unwrap();
        assert_eq!(in_valid_view(&project, &asset), 1);
        let (actor, _, _, _, _) = asset_row(&project, &asset);
        assert_eq!(actor, "user");
        assert_eq!(
            approval::asset_approval_state(&project, &asset)
                .unwrap()
                .unwrap()
                .state,
            "approved"
        );
    }

    #[test]
    fn revoking_the_consent_stops_the_system_approval_from_opening_the_gate() {
        let (_dir, project) = project();
        let asset = image_asset(&project);
        let consent =
            approval::grant_consent(&project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-9"), "test")
                .unwrap();
        approve_image_asset_by_system(&project, &asset, None, &consent.consent_id, Some("plan-9"))
            .unwrap();
        assert_eq!(in_valid_view(&project, &asset), 1);

        approval::revoke_consent(&project, &consent.consent_id).unwrap();
        assert_eq!(
            in_valid_view(&project, &asset),
            0,
            "a revoked consent invalidates the approvals it authorized"
        );
        assert_eq!(
            approval::asset_approval_state(&project, &asset)
                .unwrap()
                .unwrap()
                .state,
            "invalid_consent"
        );
    }

    #[test]
    fn a_grant_is_bound_to_the_project_that_issued_it() {
        let (_dir, first) = project();
        let (_dir2, second) = project();
        let asset = image_asset(&second);
        let consent = approval::grant_consent(
            &first,
            AUTONOMY_SCOPE_ASSET_PIPELINE,
            Some("plan-1"),
            "test",
        )
        .unwrap();
        // The consent lives in the first project's database, so the second
        // project cannot even resolve it; the refusal is explicit either way.
        let error = approve_image_asset_by_system(
            &second,
            &asset,
            None,
            &consent.consent_id,
            Some("plan-1"),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("recorded consent"), "{error}");
    }

    #[test]
    fn a_row_without_provenance_is_answerable_as_needing_reapproval() {
        let (_dir, project) = project();
        let asset = image_asset(&project);
        // Simulates a row written by the old pipeline before migration 033 ran:
        // no actor_type at all. The hardened view must refuse it.
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO asset_approvals (asset_id, status, created_at_ms, updated_at_ms)
                     VALUES (?1, 'approved', 1, 1)",
                    [&asset],
                )
                .map(|_| ())
            })
            .unwrap();
        assert_eq!(in_valid_view(&project, &asset), 0);
        assert_eq!(
            approval::asset_approval_state(&project, &asset)
                .unwrap()
                .unwrap()
                .state,
            "legacy_requires_reapproval"
        );
    }

// --- full_game provenance remediation ---------------------------------------
//
// The Master Vision audit found the Dashboard's full-game chain approving its
// own asset through the *user* commands, so a pipeline decision was recorded as
// a human one. These tests pin the properties the fix relies on: the two kinds
// of decision stay distinguishable in the row itself, the deployment gate fails
// closed on anything that is not a live approval, and nothing can be reused
// across artifacts.

/// A processed 3D asset that the final gate can see (status ready, approved for
/// deployment by the processing pipeline).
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

fn approved_by_column(project: &ProjectState, asset_id: &str) -> String {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT COALESCE(approved_by, '') FROM asset_approvals WHERE asset_id=?1",
        [asset_id],
        |row| row.get(0),
    )
    .unwrap()
}

fn approval_rows(project: &ProjectState, asset_id: &str) -> i64 {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM asset_approvals WHERE asset_id=?1",
        [asset_id],
        |row| row.get(0),
    )
    .unwrap()
}

fn deploy_error(project: &ProjectState, asset_id: &str) -> String {
    crate::asset_delivery::deploy_model3d_to_unity(
        project,
        asset_id,
        "processing-job-1",
        "target-1",
        crate::asset_delivery::AssetCategory::Prop,
    )
    .unwrap_err()
}

#[test]
fn a_system_approval_records_system_attribution_never_the_user_label() {
    let (_dir, project) = project();
    let asset = image_asset(&project);
    let consent = approval::grant_consent(&project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("msg-4"), "dashboard")
        .unwrap();

    approve_image_asset_by_system(&project, &asset, None, &consent.consent_id, Some("msg-4")).unwrap();

    // The legacy column and the provenance columns must agree that NEXORA — not
    // the user — made this decision.
    assert_eq!(approved_by_column(&project, &asset), "system:autonomy_consent");
    let (actor, source, _, consent_id, _) = asset_row(&project, &asset);
    assert_eq!(actor, "system");
    assert_eq!(source, "autonomy_consent");
    assert_eq!(consent_id.as_deref(), Some(consent.consent_id.as_str()));
}

#[test]
fn repeating_an_approval_keeps_one_authoritative_row() {
    let (_dir, project) = project();
    let asset = image_asset(&project);

    approve_image_asset(&project, &asset, None).unwrap();
    approve_image_asset(&project, &asset, None).unwrap();

    assert_eq!(approval_rows(&project, &asset), 1, "an approval must not fork history");
    let (actor, source, stage, consent, _) = asset_row(&project, &asset);
    assert_eq!((actor.as_str(), source.as_str(), stage.as_str()), ("user", "user", "image_handoff"));
    assert_eq!(consent, None);
    assert_eq!(in_valid_view(&project, &asset), 1);
}

#[test]
fn a_refused_system_approval_cannot_downgrade_a_user_approval() {
    let (_dir, project) = project();
    let asset = image_asset(&project);
    approve_image_asset(&project, &asset, None).unwrap();

    let error = approve_image_asset_by_system(&project, &asset, None, "no-such-consent", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("recorded consent"), "{error}");

    // A refused decision changes nothing: the human approach still stands.
    assert_eq!(approved_by_column(&project, &asset), "user");
    assert_eq!(asset_row(&project, &asset).0, "user");
    assert_eq!(approval_rows(&project, &asset), 1);
    assert_eq!(in_valid_view(&project, &asset), 1);
}

#[test]
fn an_expired_consent_cannot_authorize_a_system_approval() {
    let (_dir, project) = project();
    let asset = image_asset(&project);
    let consent = approval::grant_consent(&project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("msg-5"), "dashboard")
        .unwrap();
    project
        .with_db(|db| {
            db.execute(
                "UPDATE autonomy_consents SET expires_at_ms = 1 WHERE consent_id=?1",
                [&consent.consent_id],
            )
            .map(|_| ())
        })
        .unwrap();

    let error = approve_image_asset_by_system(&project, &asset, None, &consent.consent_id, Some("msg-5"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("expired"), "{error}");
    assert_eq!(approval_rows(&project, &asset), 0);
    assert_eq!(in_valid_view(&project, &asset), 0);
}

#[test]
fn an_approval_never_opens_another_assets_gate() {
    let (_dir, project) = project();
    let approved = image_asset(&project);
    let other = image_asset(&project);
    approve_image_asset(&project, &approved, None).unwrap();

    assert_eq!(in_valid_view(&project, &approved), 1);
    assert_eq!(in_valid_view(&project, &other), 0, "approval must not leak between artifacts");
    assert_eq!(approval::asset_approval_state(&project, &other).unwrap(), None);
}

#[test]
fn deployment_fails_closed_without_a_live_final_approval() {
    let (_dir, project) = project();
    let asset = model3d_asset(&project);

    // (a) No approval at all.
    let missing = deploy_error(&project, &asset);
    assert!(missing.contains("final approval gate"), "{missing}");
    // A refused deployment must not leave a record behind that a later reader
    // could mistake for an approval.
    assert_eq!(approval_rows(&project, &asset), 0);

    // (b) A system row whose consent was revoked is not an approval.
    let consent = approval::grant_consent(&project, AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-9"), "test")
        .unwrap();
    approval::revoke_consent(&project, &consent.consent_id).unwrap();
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms,
                        updated_at_ms, decision_source, actor_type, actor_id, approval_stage, consent_id, decision_at_ms)
                 VALUES (?1, 'approved', 'system:autonomy_consent', 1, 1, 1,
                        'autonomy_consent', 'system', 'nexora', 'model3d_final', ?2, 1)",
                params![asset, consent.consent_id],
            )
            .map(|_| ())
        })
        .unwrap();
    let revoked = deploy_error(&project, &asset);
    assert!(revoked.contains("final approval gate"), "{revoked}");

    // (c) A genuine user approval passes the approval gate, and the next gate
    // (the processing report) is the one that refuses — proving the approval
    // check itself is satisfied by a real decision and by nothing else.
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, created_at_ms,
                        updated_at_ms, decision_source, actor_type, actor_id, approval_stage, consent_id, decision_at_ms)
                 VALUES (?1, 'approved', 'user', 2, 1, 2, 'user', 'user', 'local-user', 'model3d_final', NULL, 2)
                 ON CONFLICT(asset_id) DO UPDATE SET status='approved', approved_by='user', actor_type='user',
                        decision_source='user', approval_stage='model3d_final', consent_id=NULL, revoked_at_ms=NULL",
                [&asset],
            )
            .map(|_| ())
        })
        .unwrap();
    let past = deploy_error(&project, &asset);
    assert!(!past.contains("final approval gate"), "{past}");
    // The quality gate is the next refusal, so the approval gate was satisfied
    // by the real user decision and by nothing weaker.
    assert!(past.contains("quality gate"), "{past}");
}
