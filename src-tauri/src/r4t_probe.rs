//! R-4t differential probe.
//!
//! `scripts/r4t_differential.py` writes one directory per case (a `clean_master.glb`
//! and a `report.json`) plus an independent expectation for each. This probe runs
//! the **production** `lod0_evidence::verify` on every case and records its verdict,
//! so the Python reference and the Rust port are compared on identical bytes.
//!
//! A no-op unless `NEXORA_R4T_CORPUS` names a directory.
#![cfg(test)]

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::lod0_evidence;

// engine: free reason=replays a corpus that was captured elsewhere conditional=NEXORA_R4T_CORPUS
#[test]
fn writes_lod0_verdicts_for_the_differential_corpus() {
    let Ok(root) = std::env::var("NEXORA_R4T_CORPUS") else {
        return;
    };
    let root = Path::new(&root);
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("report.json").is_file())
        .collect();
    dirs.sort();
    let mut cases = Vec::new();
    for case in dirs {
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(case.join("report.json")).unwrap()).unwrap();
        let outcome = lod0_evidence::verify(&case.join("clean_master.glb"), &report);
        let row = match outcome {
            Ok(verified) => json!({
                "case": case.file_name().unwrap().to_string_lossy(),
                "verified": true,
                "tier": verified.tier,
                "triangles": verified.triangles,
                "reason": "",
            }),
            Err(error) => json!({
                "case": case.file_name().unwrap().to_string_lossy(),
                "verified": false,
                "tier": serde_json::Value::Null,
                "triangles": serde_json::Value::Null,
                "reason": error,
            }),
        };
        cases.push(row);
    }
    fs::write(
        root.join("rust-verdicts.json"),
        serde_json::to_vec_pretty(&json!({"cases": cases})).unwrap(),
    )
    .unwrap();
}
