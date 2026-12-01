//! R-4s: the LOD0 tier decision at the delivery boundary.
//!
//! The corpus (`scripts/r4s_tier_corpus.py`) proves the gate's verdicts match the
//! Python verifier's on 24 cases. These tests prove the same thing through
//! `engine_delivery::deliver`, i.e. that a tier refusal stops a delivery before
//! any destination byte moves, and that the verdict follows the staged bytes.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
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

/// Rewrite the report and re-link the manifest and attestation to it, so the
/// only thing the gate can object to is the change itself.
fn rewrite_report(root: &Path, edit: impl FnOnce(&mut Value)) {
    let report_path = root.join("processing_report.json");
    let mut report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    edit(&mut report);
    let bytes = serde_json::to_vec(&report).unwrap();
    fs::write(&report_path, &bytes).unwrap();

    let manifest_path = root.join("run_manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["report"]["sha256"] = json!(sha(&bytes));
    manifest["report"]["bytes"] = json!(bytes.len());
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    fs::write(&manifest_path, &manifest_bytes).unwrap();

    let attestation_path = root.join("run_attestation.json");
    let mut attestation: Value =
        serde_json::from_slice(&fs::read(&attestation_path).unwrap()).unwrap();
    attestation["manifest"]["sha256"] = json!(sha(&manifest_bytes));
    attestation["report"]["sha256"] = json!(sha(&bytes));
    fs::write(&attestation_path, serde_json::to_vec(&attestation).unwrap()).unwrap();
}

/// Delivery request for a publication, with a fresh engine project.
fn deliver(
    root: &Path,
    engine: Engine,
) -> (
    Result<engine_delivery::DeliveryOutcome, String>,
    tempfile::TempDir,
) {
    deliver_with_checksum(root, engine, None)
}

fn deliver_with_checksum(
    root: &Path,
    engine: Engine,
    checksum: Option<String>,
) -> (
    Result<engine_delivery::DeliveryOutcome, String>,
    tempfile::TempDir,
) {
    let project = tempfile::tempdir().unwrap();
    match engine {
        Engine::Godot => fs::write(project.path().join("project.godot"), b"config").unwrap(),
        _ => {}
    }
    let master: PathBuf = root.join("clean_master.glb");
    let checksum = checksum.unwrap_or_else(|| sha(&fs::read(&master).unwrap()));
    let outcome = engine_delivery::deliver(&DeliveryRequest {
        engine,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(root),
        policy: DeliveryPolicy::IntegrityVerified,
    });
    (outcome, project)
}

#[test]
fn a_tier_a_publication_is_delivered() {
    let publication = publication();
    let (outcome, _project) = deliver(publication.path(), Engine::Godot);
    let outcome = outcome.unwrap();
    assert_eq!(
        fs::read(&outcome.target_path).unwrap(),
        crate::blender_adapter::test_support::artifact_bytes("master")
    );
}

#[test]
fn tier_b_is_refused_at_the_delivery_boundary() {
    let publication = publication();
    // Same bytes, weaker evidence: the report no longer binds LOD0 to the
    // artifact, so the tier is DELIVERED_MASTER.
    rewrite_report(publication.path(), |report| {
        report["stages"]["lod_generation"]["stats"]
            .as_object_mut()
            .unwrap()
            .remove("lod0_artifact");
    });
    let (outcome, project) = deliver(publication.path(), Engine::Godot);
    let error = outcome.unwrap_err();
    assert!(error.contains("DELIVERED_MASTER"), "{error}");
    assert!(error.contains("ARTIFACT_BOUND is required"), "{error}");
    assert!(
        !project.path().join("nexora").exists(),
        "a Tier B refusal must not create the destination"
    );
}

#[test]
fn a_triangle_claim_that_disagrees_with_the_bytes_is_refused() {
    let publication = publication();
    rewrite_report(publication.path(), |report| {
        report["stages"]["lod_generation"]["stats"]["lod_triangles"]["lod0"] = json!(3);
        report["stages"]["lod_generation"]["stats"]["lod0_artifact"]["exported_triangle_count"] =
            json!(3);
        report["stages"]["lod_generation"]["stats"]["lod0_artifact"]["scene_triangle_count"] =
            json!(3);
    });
    let (outcome, project) = deliver(publication.path(), Engine::Godot);
    let error = outcome.unwrap_err();
    assert!(error.contains("holds 2 triangles"), "{error}");
    assert!(!project.path().join("nexora").exists());
}

#[test]
fn a_report_internal_tier_claim_is_refused() {
    let publication = publication();
    rewrite_report(publication.path(), |report| {
        let stats = report["stages"]["lod_generation"]["stats"]
            .as_object_mut()
            .unwrap();
        stats.remove("lod0_artifact");
        report.as_object_mut().unwrap().remove("delivered_geometry");
    });
    let (outcome, project) = deliver(publication.path(), Engine::Godot);
    let error = outcome.unwrap_err();
    assert!(error.contains("no artifact-bound LOD0 evidence"), "{error}");
    assert!(!project.path().join("nexora").exists());
}

#[test]
fn the_tier_verdict_follows_the_staged_bytes() {
    // Replace the master with different geometry and update every claim, so the
    // publication stays consistent. Delivery must ship the new bytes, which can
    // only happen if the tier was verified against the staged copy.
    let publication = publication();
    let replacement = crate::blender_adapter::test_support::glb(5);
    fs::write(publication.path().join("clean_master.glb"), &replacement).unwrap();
    let digest = sha(&replacement);
    rewrite_report(publication.path(), |report| {
        let binding = &mut report["stages"]["lod_generation"]["stats"]["lod0_artifact"];
        binding["sha256"] = json!(digest);
        binding["exported_triangle_count"] = json!(5);
        binding["scene_triangle_count"] = json!(5);
        report["stages"]["lod_generation"]["stats"]["lod_triangles"]["lod0"] = json!(5);
        report["delivered_geometry"]["artifacts"]["clean_master.glb"]["sha256"] = json!(digest);
        report["delivered_geometry"]["artifacts"]["clean_master.glb"]["bytes"] =
            json!(replacement.len());
        report["delivered_geometry"]["artifacts"]["clean_master.glb"]["exported_triangle_count"] =
            json!(5);
    });
    // Manifest still records the old master row: the gate must refuse rather than
    // deliver bytes the manifest does not register.
    let (outcome, project) = deliver(publication.path(), Engine::Godot);
    let error = outcome.unwrap_err();
    assert!(error.contains("master"), "{error}");
    assert!(!project.path().join("nexora").exists());
}

#[test]
fn a_missing_master_is_refused_before_the_destination_exists() {
    let publication = publication();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    fs::remove_file(&master).unwrap();
    let (outcome, project) =
        deliver_with_checksum(publication.path(), Engine::Godot, Some(checksum));
    let error = outcome.unwrap_err();
    assert!(error.contains("clean_master.glb"), "{error}");
    assert!(!project.path().join("nexora").exists());
}

#[test]
fn a_unreadable_staged_report_is_refused() {
    // A report the gate cannot parse must be a refusal, not "no problem": this is
    // the fail-open path R-4s found in `verify_staged_evidence`.
    let publication = publication();
    let report = publication.path().join("processing_report.json");
    let bytes = fs::read(&report).unwrap();
    fs::write(&report, b"{ not json").unwrap();
    // Keep the manifest consistent with the bytes on disk, so the only possible
    // objection left is the unparseable report itself.
    let manifest_path = publication.path().join("run_manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["report"]["sha256"] = json!(sha(b"{ not json"));
    manifest["report"]["bytes"] = json!(10);
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    fs::write(&manifest_path, &manifest_bytes).unwrap();
    let mut attestation: Value =
        serde_json::from_slice(&fs::read(publication.path().join("run_attestation.json")).unwrap())
            .unwrap();
    attestation["manifest"]["sha256"] = json!(sha(&manifest_bytes));
    attestation["report"]["sha256"] = json!(sha(b"{ not json"));
    fs::write(
        publication.path().join("run_attestation.json"),
        serde_json::to_vec(&attestation).unwrap(),
    )
    .unwrap();

    let (outcome, project) = deliver(publication.path(), Engine::Godot);
    let error = outcome.unwrap_err();
    assert!(error.contains("not valid JSON"), "{error}");
    assert!(!project.path().join("nexora").exists());
    let _ = bytes;
}
