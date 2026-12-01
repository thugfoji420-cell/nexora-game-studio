//! R-4r: every route that used to be able to deliver without evidence.
//!
//! R-4q left `DeliveryEvidence::Unverified` as a runtime variant that was only
//! refused when the master happened to look like a job output. R-4r removes the
//! variant from production builds entirely (`#[cfg(test)]`) and refuses it
//! unconditionally, so the cases below are the *strongest* claim available: a
//! caller naming "unverified" cannot copy a single byte, for any adapter, for
//! any path shape.
//!
//! This module deliberately does not reuse the gate's helpers: it builds its
//! fixture paths by hand and inspects the destination afterwards.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::engine_delivery::{self, DeliveryEvidence, DeliveryPolicy, DeliveryRequest, Engine};
use crate::publication_gate;

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_publication() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    crate::blender_adapter::test_support::valid_publication(dir.path());
    dir
}

fn standalone_master() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let master = dir.path().join("purchased_sword.glb");
    fs::write(&master, b"standalone-bytes").unwrap();
    (dir, master)
}

fn engine_project(engine: Engine) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    match engine {
        Engine::Unity => {
            fs::create_dir_all(dir.path().join("Assets")).unwrap();
            fs::create_dir_all(dir.path().join("ProjectSettings")).unwrap();
            fs::create_dir_all(dir.path().join("Packages")).unwrap();
        }
        Engine::Unreal => {
            fs::write(dir.path().join("MyGame.uproject"), b"{}").unwrap();
            fs::create_dir_all(dir.path().join("Content")).unwrap();
        }
        Engine::Godot => fs::write(dir.path().join("project.godot"), b"config").unwrap(),
        Engine::Blender => fs::write(dir.path().join("game.blend"), b"blend").unwrap(),
        Engine::Generic => {}
    }
    dir
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// Deliver with the test-only unverified variant and require a refusal plus an
/// untouched destination.
fn refused(engine: Engine, master: &Path, project: &Path) -> String {
    let before = files_under(project);
    let checksum = sha(&fs::read(master).unwrap_or_default());
    let error = engine_delivery::deliver(&DeliveryRequest {
        engine,
        project_root: project,
        destination: None,
        master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: true,
        evidence: DeliveryEvidence::Unverified("escape attempt"),
        policy: DeliveryPolicy::IntegrityVerified,
    })
    .unwrap_err();
    assert!(
        error.contains("unverified delivery refused"),
        "expected an unverified refusal, got {error}"
    );
    // Nothing may appear beside the marker files the test itself created.
    let after = files_under(project);
    assert_eq!(after, before, "a refused delivery wrote {}", after.len());
    error
}

#[test]
fn unverified_is_refused_even_with_a_valid_publication_directory() {
    let publication = valid_publication();
    let project = engine_project(Engine::Godot);
    let master = publication.path().join("clean_master.glb");
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_when_the_manifest_was_deleted() {
    let publication = valid_publication();
    fs::remove_file(publication.path().join("run_manifest.json")).unwrap();
    let project = engine_project(Engine::Godot);
    let master = publication.path().join("clean_master.glb");
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_when_the_manifest_was_renamed() {
    let publication = valid_publication();
    fs::rename(publication.path().join("run_manifest.json"),
               publication.path().join("manifest.old.json")).unwrap();
    let project = engine_project(Engine::Godot);
    let master = publication.path().join("clean_master.glb");
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_when_the_manifest_is_malformed() {
    let publication = valid_publication();
    fs::write(publication.path().join("run_manifest.json"), b"{not json").unwrap();
    let project = engine_project(Engine::Godot);
    let master = publication.path().join("clean_master.glb");
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_inside_a_job_directory() {
    let job = tempfile::tempdir().unwrap();
    let run_dir = job.path().join(".nexora/jobs/j1/model3d_processing");
    fs::create_dir_all(&run_dir).unwrap();
    let master = run_dir.join("clean_master.glb");
    fs::write(&master, b"glb-bytes").unwrap();
    let project = engine_project(Engine::Godot);
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_for_a_deeply_nested_job_output() {
    let job = tempfile::tempdir().unwrap();
    let run_dir = job.path().join(".nexora/jobs/j2/model3d_processing/exports/raw");
    fs::create_dir_all(&run_dir).unwrap();
    let master = run_dir.join("clean_master.glb");
    fs::write(&master, b"glb-bytes").unwrap();
    let project = engine_project(Engine::Godot);
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_when_the_path_only_looks_like_a_job_after_resolution() {
    let job = tempfile::tempdir().unwrap();
    let run_dir = job.path().join(".nexora/jobs/j3/model3d_processing");
    fs::create_dir_all(&run_dir).unwrap();
    let master = run_dir.join("clean_master.glb");
    fs::write(&master, b"glb-bytes").unwrap();
    // A path that walks out and back in: canonicalization lands inside `.nexora`.
    let indirect = run_dir.join("../model3d_processing/clean_master.glb");
    assert!(fs::metadata(&indirect).is_ok());
    let project = engine_project(Engine::Godot);
    refused(Engine::Godot, &indirect, project.path());
}

#[test]
fn unverified_is_refused_when_the_parent_is_a_job_directory() {
    let job = tempfile::tempdir().unwrap();
    let run_dir = job.path().join(".nexora/jobs/j4/model3d_processing");
    fs::create_dir_all(run_dir.join("sub")).unwrap();
    let master = run_dir.join("sub/clean_master.glb");
    fs::write(&master, b"glb-bytes").unwrap();
    let project = engine_project(Engine::Godot);
    refused(Engine::Godot, &master, project.path());
}

#[test]
fn unverified_is_refused_for_every_adapter() {
    let publication = valid_publication();
    let master = publication.path().join("clean_master.glb");
    for engine in [Engine::Unity, Engine::Unreal, Engine::Godot, Engine::Blender, Engine::Generic] {
        let project = engine_project(engine);
        refused(engine, &master, project.path());
    }
}

#[test]
fn unverified_is_refused_for_a_standalone_asset_too() {
    // The product contract only delivers approved job assets, so there is no
    // "standalone but unverified" policy to fall back on. A user file that is
    // not a publication is refused rather than copied by this path.
    let (dir, master) = standalone_master();
    let project = engine_project(Engine::Generic);
    refused(Engine::Generic, &master, project.path());
    assert!(dir.path().join("purchased_sword.glb").is_file());
}

#[test]
fn a_retry_cannot_reuse_a_previous_verdict() {
    let publication = valid_publication();
    let master = publication.path().join("clean_master.glb");
    let project = engine_project(Engine::Godot);
    let checksum = sha(&fs::read(&master).unwrap());

    // First attempt with evidence succeeds.
    let first = engine_delivery::deliver(&DeliveryRequest {
        engine: Engine::Godot,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: true,
        evidence: DeliveryEvidence::Publication(publication.path()),
        policy: DeliveryPolicy::IntegrityVerified,
    })
    .unwrap();
    assert!(first.message.contains("integrity-verified"), "{}", first.message);

    // The publication then changes; the next attempt must not inherit the pass.
    fs::write(publication.path().join("vehicle_lod1.glb"), b"tampered").unwrap();
    let error = engine_delivery::deliver(&DeliveryRequest {
        engine: Engine::Godot,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: true,
        evidence: DeliveryEvidence::Publication(publication.path()),
        policy: DeliveryPolicy::IntegrityVerified,
    })
    .unwrap_err();
    assert!(error.contains("publication evidence refused"), "{error}");
}

#[test]
fn signer_authentication_without_a_trust_store_fails_closed() {
    let publication = valid_publication();
    let master = publication.path().join("clean_master.glb");
    let project = engine_project(Engine::Godot);
    let checksum = sha(&fs::read(&master).unwrap());
    let missing = project.path().join("no-such-store.json");
    let error = engine_delivery::deliver(&DeliveryRequest {
        engine: Engine::Godot,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(publication.path()),
        policy: DeliveryPolicy::SignerAuthenticated {
            trust_store: &missing,
            attestation: &publication.path().join("run_attestation.json"),
        },
    })
    .unwrap_err();
    assert!(error.contains("signature verification refused"), "{error}");
    assert_eq!(files_under(project.path()).len(), 1, "only the project marker remains");
}

#[test]
fn the_integrity_policy_never_claims_authentication() {
    let label = DeliveryPolicy::IntegrityVerified.label();
    assert!(label.contains("signer authenticity not established"), "{label}");
    assert!(!label.contains("authenticated"), "{label}");
    let store = PathBuf::from("C:/temp/store.json");
    let attestation = PathBuf::from("C:/temp/attestation.json");
    let label = DeliveryPolicy::SignerAuthenticated {
        trust_store: &store,
        attestation: &attestation,
    }
    .label();
    assert!(label.contains("signer-authenticated"), "{label}");
    assert_eq!(publication_gate::POLICY_VERSION, "nexora-delivery-evidence/1.1");
}
