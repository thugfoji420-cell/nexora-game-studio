//! R-4s Tier corpus probe.
//!
//! `scripts/r4s_tier_corpus.py` builds a disposable corpus of Tier A/B and
//! malformed publications and records the Python verifier's verdict for each.
//! This probe runs the same directories through the **delivery** boundary
//! (`publication_gate::stage_and_copy` with the production verifier, which now
//! includes the LOD0 tier check) and writes `rust-verdicts.json`.
//!
//! A no-op unless `NEXORA_R4S_CORPUS` names a directory, so the default suite
//! stays hermetic.
#![cfg(test)]

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::publication_gate;

// engine: free reason=replays a corpus that was captured elsewhere conditional=NEXORA_R4S_CORPUS
#[test]
fn writes_delivery_verdicts_for_the_tier_corpus() {
    let Ok(root) = std::env::var("NEXORA_R4S_CORPUS") else {
        return;
    };
    let root = Path::new(&root);
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut names: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    names.sort();
    let mut cases = Vec::new();
    for case in names {
        let staging = tempfile::tempdir().unwrap();
        let verdict = publication_gate::stage_and_copy(
            &case,
            staging.path(),
            publication_gate::verify_staged_evidence,
        );
        let (accepted, reason) = match verdict {
            Ok(_) => (true, String::new()),
            Err(error) => (false, error),
        };
        cases.push(json!({
            "case": case.file_name().unwrap().to_string_lossy(),
            "rust_accepted": accepted,
            "rust_reason": reason,
        }));
    }
    fs::write(
        root.join("rust-verdicts.json"),
        serde_json::to_vec_pretty(&json!({"cases": cases})).unwrap(),
    )
    .unwrap();
}
