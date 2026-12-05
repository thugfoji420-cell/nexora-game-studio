# Shared evidence-parity corpus

One directory, two verifiers.

* Python: `src-tauri/blender/nexora_evidence.py` (`report_evidence_problems`)
* Rust: `src-tauri/src/blender_adapter.rs` (`report_evidence_problem`)

Every `*.json` here is a `{name, expect, report}` fixture. `expect` is
`"accept"` or `"reject"`, and **both** implementations must produce that verdict.
A disagreement is a test failure in either language; neither implementation may
be relaxed to make a fixture pass.

The corpus used to live outside the repository and was loaded only when
`NEXORA_EVIDENCE_FIXTURES` was set, which meant ordinary test runs skipped
parity silently. It is a repository file set now, and the tests fail if it is
missing, short, or if any fixture is skipped.

## What the corpus covers

| Range | Subject |
| --- | --- |
| `00`–`04` | positive control, unknown processor, future series, failed status, nonzero exit |
| `05`–`09` | LOD degeneracy, AO ordering, atlas gate, AO topology, reconciliation delta |
| `10`–`14` | wrong-typed counts, missing AO, stale topology, delivered degeneracy |
| `15` | legacy (`1.3.0`) compatibility |
| `16`–`24` | AO digest binding, LOD survivors, AO provenance, visual-gate failures |
| `25`–`29` | contract identity: accepted `1.6`, missing contract, stale document schema, superseded contract, an old report relabelled as the new series |

## Standard command

```
python scripts/check_parity.py
```

It runs the Python verifier over the corpus, then `cargo test --lib
evidence_parity_fixtures_agree`, and exits nonzero if either side disagrees or
if the corpus is short. CI runs the same command
(`.github/workflows/evidence-parity.yml`), so a skipped corpus cannot be green.

## Adding a fixture

Add a file in this directory with a unique `name`, a complete `report`, and the
`expect` verdict the contract requires. If the two verifiers disagree about a
new case, the case is describing a contract change: version the contract, do not
weaken a verifier.
