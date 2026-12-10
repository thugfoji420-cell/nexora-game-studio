//! R10-FINAL-INTEGRATION: backend enforcement chain for the primary workflow.
#![cfg(test)]
//!
//! These tests prove the gates the audit traced by hand, with seeded compute
//! outputs (no GPU, no providers, no network):
//!
//! * a processed model can be delivered only after the final 3D approval,
//! * the approval must name the processed asset and its processing job,
//! * delivery refuses unapproved assets, missing files, and foreign projects,
//! * approval survives an application restart.
//!
//! Compute legs (image render, Hunyuan, Blender) are represented by seeded
//! rows and on-disk fixtures, exactly as the worker's persist step would
//! leave them. The approval, gate, and delivery code under test is the real
//! production path.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::engine_delivery::{self, Engine};
use crate::jobs::approve_model3d_asset;
use crate::project::ProjectState;

fn sha_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// One READY raw model plus one READY processed model awaiting review, with
/// the processing job row and provenance the approval gate requires.
fn seed_processed_pair(project: &ProjectState) -> (String, String, String) {
    let raw_id = Uuid::now_v7().to_string();
    let out_id = Uuid::now_v7().to_string();
    let job_id = Uuid::now_v7().to_string();
    let masters = project.root.join("assets").join("masters");
    std::fs::create_dir_all(&masters).unwrap();
    let raw_bytes = b"glb-raw-bytes";
    // A real GLB: delivery now verifies the LOD0 tier of the exact bytes it
    // ships, so the seeded processed master must be parseable geometry.
    let out_bytes = crate::blender_adapter::test_support::glb(2);
    let raw_master = masters.join(format!("{raw_id}.glb"));
    let out_master = masters.join(format!("{out_id}.glb"));
    std::fs::write(&raw_master, raw_bytes).unwrap();
    std::fs::write(&out_master, &out_bytes).unwrap();
    // The delivery gate requires the job's own publication: the seeded job gets
    // a real one whose master is exactly the bytes the asset row records.
    let publication = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(&job_id)
        .join("model3d_processing");
    std::fs::create_dir_all(&publication).unwrap();
    crate::blender_adapter::test_support::valid_publication_with_master(&publication, &out_bytes);
    project
        .with_db(|db| {
            db.execute(
                "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES (?1, 'model3d.processing', 'completed', '{}', 1, 1, 2, 1)",
                rusqlite::params![job_id],
            )?;
            db.execute(
                "INSERT INTO model3d_processing_jobs (job_id, source_asset_id, profile, quality, progress, created_at_ms, updated_at_ms) VALUES (?1, ?2, 'generic', 'master', 100, 1, 2)",
                rusqlite::params![job_id, raw_id],
            )?;
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, ?2, 'raw.glb', ?3, 13, ?4, 1, 'ready', 'imported', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'raw')",
                rusqlite::params![raw_id, project.manifest.project_id, raw_master.to_string_lossy(), sha_hex(raw_bytes)],
            )?;
            db.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, ?2, 'processed-model.glb', ?3, ?5, ?4, 1, 'ready', 'generated', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'ready_for_review')",
                rusqlite::params![
                    out_id,
                    project.manifest.project_id,
                    out_master.to_string_lossy(),
                    sha_hex(&out_bytes),
                    out_bytes.len() as i64
                ],
            )?;
            db.execute(
                "INSERT INTO asset_provenance (asset_id, source_type, provider_id, provider_version, prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) VALUES (?1, 'generated', 'local.blender', '1', 'processed', 0, 1, '{}', ?2, 1)",
                rusqlite::params![out_id, job_id],
            )?;
            Ok(())
        })
        .unwrap();
    (raw_id, out_id, job_id)
}

fn export_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("export");
    (dir, target)
}

fn deliver_generic(
    project: &ProjectState,
    asset_id: &str,
    export_root: &std::path::Path,
) -> Result<engine_delivery::DeliveryOutcome, String> {
    let approved = engine_delivery::approved_model_for_delivery(project, asset_id)?;
    engine_delivery::deliver(&engine_delivery::DeliveryRequest {
        engine: Engine::Generic,
        project_root: export_root,
        destination: None,
        master: &approved.master,
        filename: &approved.filename,
        checksum: &approved.checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: crate::publication_gate::DeliveryEvidence::Publication(
            &engine_delivery::publication_dir(&project.root, &approved.approved_job_id),
        ),
        policy: crate::engine_delivery::DeliveryPolicy::IntegrityVerified,
    })
}

#[test]
fn final_chain_approval_unlocks_generic_export() {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&dir.path().join("project"), "Final").unwrap();
    let (_raw, out_id, job_id) = seed_processed_pair(&project);
    approve_model3d_asset(&project, &out_id, &job_id).unwrap();

    let (_edir, export_root) = export_dir();
    let outcome = deliver_generic(&project, &out_id, &export_root).unwrap();
    let target = std::path::PathBuf::from(&outcome.target_path);
    assert!(target.is_file(), "delivery must write the file");
    let master_bytes = std::fs::read(
        project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{out_id}.glb")),
    )
    .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), master_bytes);
    assert_eq!(outcome.bytes_written as usize, master_bytes.len());
    assert!(!outcome.replaced_existing);
}

#[test]
fn unapproved_processed_model_cannot_reach_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&dir.path().join("project"), "Final").unwrap();
    let (_raw, out_id, _job) = seed_processed_pair(&project);
    let (_edir, export_root) = export_dir();
    let error = deliver_generic(&project, &out_id, &export_root)
        .expect_err("delivery without final approval must be refused");
    assert!(
        error.contains("final approval gate"),
        "refusal must name the gate: {error}"
    );
    assert!(
        !export_root.exists(),
        "a refused delivery must not create the export folder"
    );
}

#[test]
fn approved_asset_missing_file_cannot_be_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectState::create(&dir.path().join("project"), "Final").unwrap();
    let (_raw, out_id, job_id) = seed_processed_pair(&project);
    approve_model3d_asset(&project, &out_id, &job_id).unwrap();
    std::fs::remove_file(
        project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{out_id}.glb")),
    )
    .unwrap();
    let (_edir, export_root) = export_dir();
    let error = deliver_generic(&project, &out_id, &export_root)
        .expect_err("delivery of a missing master must be refused");
    assert!(
        error.contains("missing from disk"),
        "refusal must name the missing file: {error}"
    );
}

#[test]
fn approval_survives_restart_and_still_unlocks_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project");
    let project = ProjectState::create(&path, "Final").unwrap();
    let (_raw, out_id, job_id) = seed_processed_pair(&project);
    approve_model3d_asset(&project, &out_id, &job_id).unwrap();
    drop(project);

    let project = ProjectState::open(&path).unwrap();
    let (_edir, export_root) = export_dir();
    let outcome = deliver_generic(&project, &out_id, &export_root).unwrap();
    assert!(std::path::PathBuf::from(&outcome.target_path).is_file());
}

#[test]
fn foreign_project_asset_cannot_be_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let project_a = ProjectState::create(&dir.path().join("a"), "FinalA").unwrap();
    let (_raw, out_id, job_id) = seed_processed_pair(&project_a);
    approve_model3d_asset(&project_a, &out_id, &job_id).unwrap();
    drop(project_a);

    let project_b = ProjectState::create(&dir.path().join("b"), "FinalB").unwrap();
    let (_edir, export_root) = export_dir();
    let error = deliver_generic(&project_b, &out_id, &export_root)
        .expect_err("a foreign-project asset must be refused");
    assert!(
        error.contains("not found"),
        "refusal must not leak the asset: {error}"
    );
}
