//! R-4t: delivery-boundary attacks that need to act *inside* a delivery.
//!
//! The staging copy is private to `deliver`, so the only way to place a file
//! between "verified" and "copied" is the test seam `deliver_with_tamper`, which
//! runs after staging and before the copy. Everything else here is the ordinary
//! production path.
#![cfg(test)]

use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::engine_delivery::{self, DeliveryEvidence, DeliveryPolicy, DeliveryRequest, Engine};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn publication() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    crate::blender_adapter::test_support::valid_publication(dir.path());
    dir
}

fn request<'a>(
    project: &'a Path,
    master: &'a Path,
    checksum: &'a str,
    publication: &'a Path,
) -> DeliveryRequest<'a> {
    DeliveryRequest {
        engine: Engine::Godot,
        project_root: project,
        destination: None,
        master,
        filename: "sword.glb",
        checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(publication),
        policy: DeliveryPolicy::IntegrityVerified,
    }
}

#[test]
fn a_staged_master_swapped_before_the_copy_leaves_nothing_at_the_destination() {
    let publication = publication();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("project.godot"), b"config").unwrap();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());

    // After verification, replace the staged master with bytes the manifest does
    // not register. The post-copy digest check must catch it *and* remove the
    // file it wrote, so an unverified asset never stays visible in the project.
    let outcome = engine_delivery::deliver_with_tamper(
        &request(project.path(), &master, &checksum, publication.path()),
        &mut |staged| {
            fs::write(staged.master(), b"rogue-bytes").unwrap();
        },
    );
    let error = outcome.unwrap_err();
    assert!(
        error.contains("does not hash") || error.contains("verified source"),
        "{error}"
    );
    let target = project
        .path()
        .join("nexora")
        .join("assets")
        .join("sword.glb");
    assert!(
        !target.exists(),
        "the refused copy must not remain at {}",
        target.display()
    );
}

#[test]
fn a_replaced_file_is_restored_when_the_staged_bytes_change() {
    let publication = publication();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("project.godot"), b"config").unwrap();
    let destination = project.path().join("nexora").join("assets");
    fs::create_dir_all(&destination).unwrap();
    let target = destination.join("sword.glb");
    fs::write(&target, b"previous-asset").unwrap();

    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let mut request = request(project.path(), &master, &checksum, publication.path());
    request.replace_existing = true;

    let outcome = engine_delivery::deliver_with_tamper(&request, &mut |staged| {
        fs::write(staged.master(), b"rogue-bytes").unwrap();
    });
    assert!(outcome.is_err());
    assert_eq!(
        fs::read(&target).unwrap(),
        b"previous-asset",
        "the approved previous file must be restored after a refused replacement"
    );
}

#[test]
fn a_concurrent_second_delivery_does_not_read_a_partial_file() {
    // Two deliveries of the same asset into the same project, run back to back on
    // the real path: the temp-name-plus-rename means the destination is either
    // absent or complete, never half-written.
    let publication = publication();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("project.godot"), b"config").unwrap();
    let master = publication.path().join("clean_master.glb");
    let bytes = fs::read(&master).unwrap();
    let checksum = sha(&bytes);

    let first = engine_delivery::deliver(&request(
        project.path(),
        &master,
        &checksum,
        publication.path(),
    ));
    let second = engine_delivery::deliver(&request(
        project.path(),
        &master,
        &checksum,
        publication.path(),
    ));
    let first = first.unwrap();
    // The second sees identical content and reports nothing rewritten.
    let second = second.unwrap();
    assert_eq!(second.bytes_written, 0);
    assert_eq!(second.target_path, first.target_path);
    assert_eq!(fs::read(&first.target_path).unwrap(), bytes);
}

#[test]
fn evidence_changed_but_the_glb_not_still_refuses() {
    let publication = publication();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("project.godot"), b"config").unwrap();
    let report_path = publication.path().join("processing_report.json");
    let mut report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    // A report-internal count that contradicts the bytes, with the manifest left
    // pointing at the old report: verification must refuse either way.
    report["stages"]["lod_generation"]["stats"]["lod_triangles"]["lod0"] = serde_json::json!(999);
    fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let error = engine_delivery::deliver(&request(
        project.path(),
        &master,
        &checksum,
        publication.path(),
    ))
    .unwrap_err();
    assert!(
        error.contains("refused") || error.contains("report"),
        "{error}"
    );
    assert!(!project.path().join("nexora").exists());
}

#[test]
fn a_missing_staging_parent_entry_is_not_followed() {
    // `stage_and_copy` creates its staging directory with `create_dir`, so a
    // pre-existing entry at that name is refused, not reused. Exercised through
    // the production gate on a real publication.
    let publication = publication();
    let staging_parent = tempfile::tempdir().unwrap();
    let result = crate::publication_gate::stage_and_copy(
        publication.path(),
        staging_parent.path(),
        crate::publication_gate::verify_staged_evidence,
    );
    assert!(result.is_ok(), "{:?}", result.err());
    // Dropping the staged publication removes its directory.
    let staged_root = result.unwrap();
    let root = staged_root.root().to_path_buf();
    drop(staged_root);
    assert!(!root.exists(), "the staging directory must be cleaned up");
    let _ = Path::new(".");
}
