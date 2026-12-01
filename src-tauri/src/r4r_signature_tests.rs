//! R-4r: cross-language proof that Rust verifies what Python signs.
//!
//! The fixture is produced by `scripts/r4r_sign_fixture.py` with a disposable
//! Ed25519 key inside a temp directory. Nothing here reads a production key,
//! and no key is written into a publication directory.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::engine_delivery::{self, DeliveryEvidence, DeliveryPolicy, DeliveryRequest, Engine};
use crate::publication_gate;
use crate::publication_signature::{self, TrustStore};

struct Signed {
    publication: tempfile::TempDir,
    work: tempfile::TempDir,
    attestation: PathBuf,
    store: PathBuf,
    substituted_store: PathBuf,
}

fn python() -> Option<String> {
    for candidate in ["python", "python3", "py"] {
        let status = std::process::Command::new(candidate)
            .arg("-c")
            .arg("import sys; sys.exit(0)")
            .status();
        if status.map(|status| status.success()).unwrap_or(false) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Ask the Python gate to build and sign the payload for a real publication.
fn signed_publication() -> Option<Signed> {
    // Every early return below is an environment gap and says so: a test that
    // silently returns `ok` without exercising the contract is worse than a
    // failure, because it reports evidence it never gathered.
    let python = match python() {
        Some(python) => python,
        None => {
            eprintln!("SKIP cross-language signature fixture: no python interpreter found");
            return None;
        }
    };
    let publication = tempfile::tempdir().unwrap();
    crate::blender_adapter::test_support::valid_publication(publication.path());
    let work = tempfile::tempdir().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("scripts")
        .join("r4r_sign_fixture.py");
    if !script.is_file() {
        eprintln!(
            "SKIP cross-language signature fixture: {} is missing",
            script.display()
        );
        return None;
    }
    let output = std::process::Command::new(&python)
        .arg(&script)
        .arg(publication.path())
        .arg(work.path())
        .output()
        .unwrap_or_else(|error| {
            panic!("the cross-language fixture could not be started ({python}): {error}")
        });
    // Exit 4 means `cryptography` is not installed: a real environment gap the
    // test may skip. Any other failure is a defect: the fixture publication is
    // Tier A by construction, so the Python gate refusing it would mean the two
    // implementations disagree, and skipping would hide that.
    if output.status.code() == Some(4) {
        eprintln!("SKIP cross-language signature fixture: cryptography is not installed");
        return None;
    }
    if !output.status.success() {
        panic!(
            "the Python gate refused the Tier A fixture publication (exit {:?}): {}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "the fixture's summary is not JSON ({error}): {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    Some(Signed {
        attestation: PathBuf::from(summary["attestation"].as_str()?),
        store: PathBuf::from(summary["trust_store"].as_str()?),
        substituted_store: PathBuf::from(summary["substituted_store"].as_str()?),
        publication,
        work,
    })
}

fn rewrite_attestation(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut document: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    edit(&mut document);
    fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
}

#[test]
fn a_python_signature_verifies_in_rust() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let store = TrustStore::load(&signed.store).unwrap();
    let (payload, key_id) = publication_signature::verify_file(&signed.attestation, &store).unwrap();
    assert_eq!(key_id, "r4r-test-key");
    assert_eq!(payload["publication"]["policy_version"], json!(publication_gate::POLICY_VERSION));
    // The payload the Python gate signed is the payload this Rust code sees.
    assert!(payload["publication"]["artifacts"].as_array().unwrap().len() >= 4);
}

#[test]
fn a_python_signed_publication_is_delivered_with_authentication() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let master = signed.publication.path().join("clean_master.glb");
    let checksum = format!(
        "{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(fs::read(&master).unwrap())
    );
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("project.godot"), b"config").unwrap();
    let outcome = engine_delivery::deliver(&DeliveryRequest {
        engine: Engine::Godot,
        project_root: project.path(),
        destination: None,
        master: &master,
        filename: "sword.glb",
        checksum: &checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(signed.publication.path()),
        policy: DeliveryPolicy::SignerAuthenticated {
            trust_store: &signed.store,
            attestation: &signed.attestation,
        },
    })
    .unwrap();
    assert!(outcome.message.contains("signer-authenticated"), "{}", outcome.message);
    assert!(outcome.message.contains("Signed by r4r-test-key"), "{}", outcome.message);
    assert_eq!(
        fs::read(&outcome.target_path).unwrap(),
        crate::blender_adapter::test_support::artifact_bytes("master")
    );
}

#[test]
fn an_altered_payload_is_refused() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let store = TrustStore::load(&signed.store).unwrap();
    rewrite_attestation(&signed.attestation, |document| {
        document["payload"]["publication"]["artifacts"][0]["sha256"] = json!("0".repeat(64));
    });
    let error = publication_signature::verify_file(&signed.attestation, &store).unwrap_err();
    assert!(error.contains("different payload"), "{error}");
}

#[test]
fn an_altered_signature_is_refused() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let store = TrustStore::load(&signed.store).unwrap();
    rewrite_attestation(&signed.attestation, |document| {
        let encoded = document["signature"]["signature"].as_str().unwrap().to_string();
        // Flip one base64 character, keeping the length valid.
        let mut chars: Vec<char> = encoded.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        document["signature"]["signature"] = json!(chars.into_iter().collect::<String>());
    });
    let error = publication_signature::verify_file(&signed.attestation, &store).unwrap_err();
    assert!(
        error.contains("does not match") || error.contains("different payload"),
        "{error}"
    );
}

#[test]
fn a_substituted_public_key_is_refused() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    // The store is well formed and the key is genuinely valid; it is simply not
    // the key that signed. That must fail, not fall back.
    let store = TrustStore::load(&signed.substituted_store).unwrap();
    let error = publication_signature::verify_file(&signed.attestation, &store).unwrap_err();
    assert!(error.contains("does not match"), "{error}");
}

#[test]
fn an_unknown_signer_is_refused() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let store = TrustStore::load(&signed.store).unwrap();
    rewrite_attestation(&signed.attestation, |document| {
        document["signature"]["key_id"] = json!("someone-else");
    });
    let error = publication_signature::verify_file(&signed.attestation, &store).unwrap_err();
    assert!(error.contains("not in the trust store"), "{error}");
}

#[test]
fn a_truncated_signature_is_malformed_not_merely_wrong() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let store = TrustStore::load(&signed.store).unwrap();
    rewrite_attestation(&signed.attestation, |document| {
        document["signature"]["signature"] = json!("AAAA");
    });
    let error = publication_signature::verify_file(&signed.attestation, &store).unwrap_err();
    assert!(error.contains("not 64"), "{error}");
}

#[test]
fn an_ambiguous_trust_store_is_refused() {
    let Some(signed) = signed_publication() else {
        eprintln!("SKIP python signature fixture unavailable");
        return;
    };
    let store_json: Value = serde_json::from_slice(&fs::read(&signed.store).unwrap()).unwrap();
    let key = store_json["signers"]["r4r-test-key"].clone();
    let ambiguous = json!({
        "schema": publication_signature::TRUST_SCHEMA,
        "signers": {"r4r-test-key": key.clone(), "R4R-Test-Key": key}
    });
    let path = signed.work.path().join("ambiguous-store.json");
    fs::write(&path, serde_json::to_vec(&ambiguous).unwrap()).unwrap();
    let error = TrustStore::load(&path).unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
}

#[test]
fn a_malformed_trust_store_fails_closed() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("broken.json");
    fs::write(&path, b"{not json").unwrap();
    assert!(TrustStore::load(&path).is_err());
    let path = work.path().join("wrong-schema.json");
    fs::write(&path, br#"{"schema":"other/1.0","signers":{}}"#).unwrap();
    assert!(TrustStore::load(&path).is_err());
    let path = work.path().join("empty-signers.json");
    fs::write(&path, br#"{"schema":"nexora-trust-store/1.0","signers":{}}"#).unwrap();
    assert!(TrustStore::load(&path).is_err());
}

#[test]
fn the_domain_prefix_is_the_python_constant() {
    assert_eq!(
        publication_signature::DOMAIN,
        b"nexora-publication-attestation/1.0\n"
    );
    // A payload signed over the prefix-less bytes is a different message.
    let payload = json!({"a": 1});
    let canonical = publication_signature::canonical(&payload).unwrap();
    assert!(canonical.starts_with(publication_signature::DOMAIN));
    assert_ne!(&canonical[publication_signature::DOMAIN.len()..], &canonical[..]);
}

#[test]
fn unicode_is_encoded_the_way_python_encodes_it() {
    // ensure_ascii=False: the same UTF-8 bytes, no \u escapes.
    let payload = json!({"name": "café", "emoji": "⚡"});
    let bytes = publication_signature::canonical(&payload).unwrap();
    let body = String::from_utf8(bytes[publication_signature::DOMAIN.len()..].to_vec()).unwrap();
    assert_eq!(body, "{\"emoji\":\"⚡\",\"name\":\"café\"}");
    // NFD and NFC are different strings and therefore different bytes: the
    // contract is byte-exact, not visually equivalent.
    let nfc = publication_signature::canonical(&json!({"n": "é"})).unwrap();
    let nfd = publication_signature::canonical(&json!({"n": "e\u{301}"})).unwrap();
    assert_ne!(nfc, nfd);
}
