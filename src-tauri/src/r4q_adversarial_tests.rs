//! R-4q adversarial tests for the delivery evidence gate.
//!
//! This module is deliberately independent of the gate's own test fixtures: it
//! builds hostile publications from raw bytes and JSON, then drives the public
//! entry points (`publication_gate::stage_and_copy` and `engine_delivery::deliver`)
//! and inspects the side effects. It does not call the gate's private helpers, so
//! a bug in those helpers cannot hide itself here.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::engine_delivery::{self, DeliveryEvidence, DeliveryPolicy, DeliveryRequest, Engine};
use crate::publication_gate::{self, POLICY_VERSION};

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A hostile publication built from scratch. `tamper` receives the directory
/// after the honest version is written, so each test states its own attack.
struct Attack {
    dir: tempfile::TempDir,
}

impl Attack {
    fn new(tamper: impl FnOnce(&Path)) -> Attack {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let roles = [
            ("clean_master.glb", "master"),
            ("vehicle_lod1.glb", "lod1"),
            ("vehicle_lod2.glb", "lod2"),
            ("clean_collider.glb", "collider"),
        ];
        let mut rows = Vec::new();
        for (name, role) in roles {
            let bytes = format!("bytes-of-{role}").into_bytes();
            fs::write(root.join(name), &bytes).unwrap();
            rows.push(json!({
                "path": name, "role": role, "required": true,
                "sha256": digest(&bytes), "bytes": bytes.len()
            }));
        }
        write_evidence(root, &rows);
        tamper(root);
        Attack { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn write_evidence(root: &Path, rows: &[serde_json::Value]) {
    let report = json!({
        "pipeline": {"processor": "nexora-mesh-processor/1.3.0"},
        "run": {"run_id": "run-1"},
        "source": {"sha256": digest(b"source-bytes"), "bytes": 12},
        "final_status": "READY_FOR_REVIEW",
        "binding": {"manifest": "run_manifest.json", "status": "complete"},
    });
    let report_bytes = serde_json::to_vec(&report).unwrap();
    fs::write(root.join("processing_report.json"), &report_bytes).unwrap();
    let manifest = json!({
        "schema": "nexora-run-manifest/1.0",
        "run": {"run_id": "run-1", "final_status": "READY_FOR_REVIEW", "exit_code": 0},
        "source": {"sha256": digest(b"source-bytes"), "bytes": 12},
        "report": {
            "path": "processing_report.json",
            "sha256": digest(&report_bytes),
            "bytes": report_bytes.len(),
            "schema": "nexora-producer-report/1.2.0",
            "run_id": "run-1",
            "final_status": "READY_FOR_REVIEW",
            "exit_code": 0
        },
        "artifacts": rows,
    });
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    fs::write(root.join("run_manifest.json"), &manifest_bytes).unwrap();
    let attestation = json!({
        "schema": "nexora-run-attestation/1.0",
        "run_id": "run-1",
        "manifest": {"path": "run_manifest.json", "sha256": digest(&manifest_bytes)},
        "report": {"path": "processing_report.json", "sha256": digest(&report_bytes)},
        "artifacts_root": digest(&serde_json::to_vec(&rows).unwrap()),
        "committed_at": "2026-01-01T00:00:00Z",
    });
    fs::write(
        root.join("run_attestation.json"),
        serde_json::to_vec(&attestation).unwrap(),
    )
    .unwrap();
}

fn reseal(root: &Path) {
    let manifest_bytes = fs::read(root.join("run_manifest.json")).unwrap();
    let path = root.join("run_attestation.json");
    let mut attestation: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    attestation["manifest"]["sha256"] = json!(digest(&manifest_bytes));
    fs::write(&path, serde_json::to_vec(&attestation).unwrap()).unwrap();
}

fn edit_manifest(root: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = root.join("run_manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    edit(&mut manifest);
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    reseal(root);
}

fn refuse(attack: &Attack) -> String {
    let staging = tempfile::tempdir().unwrap();
    let error = publication_gate::stage_and_copy(
        attack.path(),
        staging.path(),
        publication_gate::verify_staged_evidence,
    )
    .unwrap_err();
    // Nothing may be left behind, and no staging directory may survive.
    let leftovers: Vec<_> = fs::read_dir(staging.path()).unwrap().filter_map(|e| e.ok()).collect();
    assert!(leftovers.is_empty(), "staging survived a refusal: {leftovers:?}");
    error
}

#[test]
fn a_hard_link_registered_twice_is_one_physical_file() {
    let attack = Attack::new(|root| {
        let master = root.join("clean_master.glb");
        let lod1 = root.join("vehicle_lod1.glb");
        fs::remove_file(&lod1).unwrap();
        fs::hard_link(&master, &lod1).unwrap();
        let bytes = fs::read(&master).unwrap();
        edit_manifest(root, |manifest| {
            manifest["artifacts"][1]["sha256"] = json!(digest(&bytes));
            manifest["artifacts"][1]["bytes"] = json!(bytes.len());
        });
    });
    let error = refuse(&attack);
    assert!(error.contains("same physical file"), "{error}");
}

#[test]
fn a_manifest_cannot_declare_the_same_artifact_twice() {
    let attack = Attack::new(|root| {
        edit_manifest(root, |manifest| {
            let row = manifest["artifacts"][0].clone();
            manifest["artifacts"].as_array_mut().unwrap().push(row);
        });
    });
    let error = refuse(&attack);
    assert!(error.contains("more than once"), "{error}");
}

#[test]
fn a_manifest_cannot_grant_itself_an_executable() {
    let attack = Attack::new(|root| {
        fs::write(root.join("helper.exe"), b"MZ").unwrap();
        fs::remove_file(root.join("clean_collider.glb")).unwrap();
        // Re-register the collider role under an executable name: the role stays
        // unique, so only the file-type rule stands between this and delivery.
        edit_manifest(root, |manifest| {
            manifest["artifacts"][3]["path"] = json!("helper.exe");
            manifest["artifacts"][3]["sha256"] = json!(digest(b"MZ"));
            manifest["artifacts"][3]["bytes"] = json!(2);
        });
    });
    let error = refuse(&attack);
    assert!(error.contains("not a permitted"), "{error}");
}

#[test]
fn a_missing_report_is_refused_even_with_a_valid_manifest() {
    let attack = Attack::new(|root| {
        fs::remove_file(root.join("processing_report.json")).unwrap();
    });
    let error = refuse(&attack);
    assert!(error.contains("processing_report.json"), "{error}");
}

#[test]
fn a_tampered_master_is_refused() {
    let attack = Attack::new(|root| {
        fs::write(root.join("clean_master.glb"), b"swapped").unwrap();
    });
    let error = refuse(&attack);
    assert!(
        error.contains("does not match the manifest digest") || error.contains("wrong size"),
        "{error}"
    );
}

#[test]
fn an_attestation_for_an_older_manifest_is_refused() {
    let attack = Attack::new(|root| {
        edit_manifest(root, |manifest| {
            manifest["run"]["finished_at"] = json!("2025-01-01T00:00:00Z");
        });
        // Undo the reseal: the attestation now names the previous manifest.
        let path = root.join("run_attestation.json");
        let mut attestation: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        attestation["manifest"]["sha256"] = json!("0".repeat(64));
        fs::write(&path, serde_json::to_vec(&attestation).unwrap()).unwrap();
    });
    let error = refuse(&attack);
    assert!(error.contains("different manifest"), "{error}");
}

#[test]
fn a_traversing_name_is_refused() {
    let attack = Attack::new(|root| {
        edit_manifest(root, |manifest| {
            manifest["artifacts"][0]["path"] = json!("../clean_master.glb");
        });
    });
    let error = refuse(&attack);
    assert!(error.contains("plain file name"), "{error}");
}

#[test]
fn delivery_never_creates_the_destination_when_evidence_fails() {
    let attack = Attack::new(|root| {
        fs::write(root.join("clean_master.glb"), b"swapped").unwrap();
    });
    let project = tempfile::tempdir().unwrap();
    fs::create_dir_all(project.path().join("Assets")).unwrap();
    fs::create_dir_all(project.path().join("ProjectSettings")).unwrap();
    let master = attack.path().join("clean_master.glb");
    let checksum = digest(&fs::read(&master).unwrap());
    let error = engine_delivery::deliver(&DeliveryRequest {
        engine: Engine::Unity,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(attack.path()),
        policy: DeliveryPolicy::IntegrityVerified,
    })
    .unwrap_err();
    assert!(error.contains("publication evidence refused"), "{error}");
    // The Unity branch would write under Assets/Nexora; nothing may be there.
    let written: Vec<PathBuf> = walk(&project.path().join("Assets"));
    assert!(written.is_empty(), "a refused delivery wrote {written:?}");
}

#[test]
fn delivery_records_the_policy_and_delivers_verified_bytes() {
    let publication = tempfile::tempdir().unwrap();
    crate::blender_adapter::test_support::valid_publication(publication.path());
    let project = tempfile::tempdir().unwrap();
    fs::create_dir_all(project.path().join("Assets")).unwrap();
    fs::create_dir_all(project.path().join("ProjectSettings")).unwrap();
    let master = publication.path().join("clean_master.glb");
    let checksum = digest(&fs::read(&master).unwrap());
    let outcome = engine_delivery::deliver(&DeliveryRequest {
        engine: Engine::Unity,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(publication.path()),
        policy: DeliveryPolicy::IntegrityVerified,
    })
    .unwrap();
    assert!(outcome.message.contains(POLICY_VERSION), "{}", outcome.message);
    assert_eq!(
        fs::read(&outcome.target_path).unwrap(),
        crate::blender_adapter::test_support::artifact_bytes("master")
    );
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}
