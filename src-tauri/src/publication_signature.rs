//! Rust-side Ed25519 verification of a publication attestation.
//!
//! The signing contract already exists on the Python side
//! (`scripts/verify_publication.py`) and this module implements the *same*
//! bytes, not a parallel convention:
//!
//! ```text
//! canonical = b"nexora-publication-attestation/1.0\n"
//!             + json.dumps(payload, sort_keys=True, separators=(",", ":"),
//!                          ensure_ascii=False).encode("utf-8")
//! ```
//!
//! `serde_json` maps are `BTreeMap`s here (the `preserve_order` feature is off),
//! so object keys come out in the same sorted order Python produces, with the
//! same compact separators and the same UTF-8 escaping for the characters Python
//! escapes (`"`, `\`, and controls with the short forms for `\b \f \n \r \t`).
//!
//! What this module proves: a holder of the private key named by the trust store
//! signed *this payload*. It proves nothing about the producer's honesty, the
//! machine, approval, or quality, and it never invents trust: without an
//! explicitly configured store every entry point fails closed.

use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ED25519};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

/// Domain separation, byte-for-byte the Python constant.
pub const DOMAIN: &[u8] = b"nexora-publication-attestation/1.0\n";
pub const ATTESTATION_SCHEMA: &str = "nexora-publication-attestation/1.0";
pub const SIGNATURE_SCHEMA: &str = "nexora-publication-signature/1.0";
pub const TRUST_SCHEMA: &str = "nexora-trust-store/1.0";
pub const ALGORITHM: &str = "ed25519";

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// The bytes a signature covers. Same input, same bytes, as Python's `canonical`.
pub fn canonical(payload: &Value) -> Result<Vec<u8>, String> {
    if contains_float(payload) {
        // Python would format a float its own way; refusing is safer than
        // producing a canonical form that only one side agrees with.
        return Err("the payload carries a non-integer number, which this canonical \
                    form does not define"
            .into());
    }
    let body = serde_json::to_string(payload)
        .map_err(|error| format!("the payload cannot be canonicalized: {error}"))?;
    let mut bytes = DOMAIN.to_vec();
    bytes.extend_from_slice(body.as_bytes());
    Ok(bytes)
}

fn contains_float(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.is_f64(),
        Value::Array(items) => items.iter().any(contains_float),
        Value::Object(map) => map.values().any(contains_float),
        _ => false,
    }
}

/// A trust store as loaded from disk. Errors are strings because every caller
/// turns them into a delivery refusal.
#[derive(Debug)]
pub struct TrustStore {
    signers: serde_json::Map<String, Value>,
}

impl TrustStore {
    /// Load and validate the store. An absent store is an error, never "trust
    /// everything": there is no default signer.
    pub fn load(path: &Path) -> Result<TrustStore, String> {
        let bytes = fs::read(path).map_err(|error| {
            format!("the trust store {} cannot be read: {error}", path.display())
        })?;
        let store: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("the trust store is not readable JSON: {error}"))?;
        if store["schema"].as_str() != Some(TRUST_SCHEMA) {
            return Err(format!(
                "the trust store schema is {:?}, not {TRUST_SCHEMA:?}",
                store["schema"].as_str()
            ));
        }
        let signers = store["signers"]
            .as_object()
            .filter(|map| !map.is_empty())
            .ok_or_else(|| "the trust store lists no signers".to_string())?
            .clone();
        // Ambiguous ids: JSON keys are exact, but a store that names the same
        // signer twice under ids differing only by case or padding is a store
        // whose meaning depends on the reader. Refuse it rather than pick one.
        let mut seen = Vec::new();
        for id in signers.keys() {
            let normal = id.trim().to_lowercase();
            if seen.contains(&normal) {
                return Err(format!(
                    "the trust store names {id:?} more than once (ambiguous signer id)"
                ));
            }
            seen.push(normal);
        }
        Ok(TrustStore { signers })
    }

    /// The key for `key_id`, or a refusal. Revocation state must be an explicit
    /// `false`; a missing flag is not a promise.
    fn public_key(&self, key_id: &str) -> Result<Vec<u8>, String> {
        let signer = self
            .signers
            .get(key_id)
            .ok_or_else(|| format!("the signer {key_id:?} is not in the trust store"))?;
        if signer["revoked"].as_bool() != Some(false) {
            return Err(format!(
                "the signer {key_id:?} is revoked or its revocation state is unstated"
            ));
        }
        let algorithm = signer["algorithm"].as_str().unwrap_or("");
        if algorithm != ALGORITHM {
            return Err(format!(
                "the signer {key_id:?} uses {algorithm:?}, which this verifier does not implement"
            ));
        }
        let encoded = signer["public_key_b64"]
            .as_str()
            .ok_or_else(|| format!("the signer {key_id:?} carries no public_key_b64"))?;
        let key = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|error| format!("the signer {key_id:?} public key is not base64: {error}"))?;
        if key.len() != 32 {
            return Err(format!(
                "the trusted public key is {} bytes, not 32",
                key.len()
            ));
        }
        Ok(key)
    }
}

/// Verify an attestation's signature over `payload` and return the trusted key id.
///
/// `payload` must be the payload the caller independently checked against the
/// publication; this function does not decide what the payload means.
pub fn verify(
    payload: &Value,
    signature: &Value,
    store: &TrustStore,
) -> Result<String, String> {
    if signature["schema"].as_str() != Some(SIGNATURE_SCHEMA) {
        return Err(format!(
            "the signature block schema is {:?}, not {SIGNATURE_SCHEMA:?}",
            signature["schema"].as_str()
        ));
    }
    if signature["algorithm"].as_str() != Some(ALGORITHM) {
        return Err(format!(
            "the signature algorithm is {:?}, which this verifier does not implement",
            signature["algorithm"].as_str()
        ));
    }
    let key_id = signature["key_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "the attestation does not name a signer".to_string())?;
    let public = store.public_key(key_id)?;
    let encoded = signature["signature"]
        .as_str()
        .ok_or_else(|| "the attestation carries no signature value".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("the signature is not base64: {error}"))?;
    // Fixed length: a truncated signature is malformed, not merely wrong.
    if bytes.len() != 64 {
        return Err(format!("the signature is {} bytes, not 64", bytes.len()));
    }
    let canonical = canonical(payload)?;
    if signature["payload_sha256"].as_str() != Some(sha256_hex(&canonical).as_str()) {
        return Err("the signature was made over a different payload".into());
    }
    UnparsedPublicKey::new(&ED25519, public.as_slice())
        .verify(&canonical, &bytes)
        .map_err(|_| "the signature does not match this attestation".to_string())?;
    Ok(key_id.to_string())
}

/// Load a signed attestation file and verify it against the store.
pub fn verify_file(
    attestation_path: &Path,
    store: &TrustStore,
) -> Result<(Value, String), String> {
    let bytes = fs::read(attestation_path).map_err(|error| {
        format!(
            "the attestation {} cannot be read: {error}",
            attestation_path.display()
        )
    })?;
    let attestation: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("the attestation is not readable JSON: {error}"))?;
    if attestation["schema"].as_str() != Some(ATTESTATION_SCHEMA) {
        return Err(format!(
            "the attestation schema is {:?}, not {ATTESTATION_SCHEMA:?}",
            attestation["schema"].as_str()
        ));
    }
    let payload = attestation["payload"]
        .as_object()
        .map(|_| attestation["payload"].clone())
        .ok_or_else(|| "the attestation has no payload object".to_string())?;
    let key_id = verify(&payload, &attestation["signature"], store)?;
    Ok((payload, key_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store_with(key_id: &str, public: &[u8]) -> TrustStore {
        TrustStore {
            signers: json!({
                key_id: {
                    "algorithm": "ed25519",
                    "public_key_b64": base64::engine::general_purpose::STANDARD.encode(public),
                    "revoked": false
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        }
    }

    #[test]
    fn canonical_bytes_match_the_documented_layout() {
        let payload = json!({"b": 2, "a": "x", "nested": {"z": null, "y": [1, 2]}});
        let bytes = canonical(&payload).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "nexora-publication-attestation/1.0\n{\"a\":\"x\",\"b\":2,\"nested\":{\"y\":[1,2],\"z\":null}}"
        );
    }

    #[test]
    fn a_float_is_not_canonicalized() {
        let payload = json!({"value": 1.5});
        assert!(canonical(&payload).is_err());
    }

    #[test]
    fn an_unknown_signer_is_refused() {
        let store = store_with("alice", &[7u8; 32]);
        let error = store.public_key("bob").unwrap_err();
        assert!(error.contains("not in the trust store"), "{error}");
    }

    #[test]
    fn a_revoked_signer_is_refused() {
        let mut signers = json!({
            "alice": {"algorithm": "ed25519", "public_key_b64": "AA==", "revoked": true}
        })
        .as_object()
        .unwrap()
        .clone();
        let store = TrustStore {
            signers: signers.clone(),
        };
        assert!(store.public_key("alice").is_err());
        signers["alice"]["revoked"] = json!(null);
        let store = TrustStore { signers };
        assert!(store.public_key("alice").is_err());
    }

    #[test]
    fn an_unsupported_algorithm_is_refused() {
        let store = TrustStore {
            signers: json!({
                "alice": {"algorithm": "ecdsa-p256", "public_key_b64": "AA==", "revoked": false}
            })
            .as_object()
            .unwrap()
            .clone(),
        };
        let error = store.public_key("alice").unwrap_err();
        assert!(error.contains("does not implement"), "{error}");
    }

    #[test]
    fn a_short_public_key_is_refused() {
        let store = store_with("alice", &[1u8; 16]);
        let error = store.public_key("alice").unwrap_err();
        assert!(error.contains("not 32"), "{error}");
    }
}
