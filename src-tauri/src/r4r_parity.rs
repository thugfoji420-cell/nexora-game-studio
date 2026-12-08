//! R-4r cross-language parity probe.
//!
//! `scripts/r4r_parity.py` builds a corpus of publications (a real one plus one
//! mutation per case), records the Python gate's verdict, then runs this probe
//! with `NEXORA_R4R_CORPUS` set. The probe writes `rust-verdicts.json` next to
//! the corpus and the script compares the two. It runs as a normal test and is a
//! no-op when the variable is absent, so the default suite stays hermetic.
#![cfg(test)]

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::publication_gate;

// engine: free reason=replays a corpus that was captured elsewhere conditional=NEXORA_R4R_CORPUS
#[test]
fn writes_verdicts_for_the_parity_corpus() {
    let Ok(root) = std::env::var("NEXORA_R4R_CORPUS") else {
        return;
    };
    let root = Path::new(&root);
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut cases = Vec::new();
    let mut names: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("processing_report.json").is_file())
        .collect();
    names.sort();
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
    let document = json!({"cases": cases});
    fs::write(
        root.join("rust-verdicts.json"),
        serde_json::to_vec_pretty(&document).unwrap(),
    )
    .unwrap();
}
