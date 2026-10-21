# Maturity rubric

Labels for status tables and reports (e.g. the README "Project Status"
table). Four levels, ascending: **Beta → Functional → Stable →
Comprehensive**. Pick the lowest level that fits; a row may only be raised
when the stated evidence exists.

| Level | Definition | Evidence bar |
|-------|------------|--------------|
| **Beta** | Works for real use, but has known gaps, rough edges, or unproven paths. Usable with caveats; behavior may still change. | End-to-end usable; known gaps written down somewhere a reader will find them. |
| **Functional** | Does its job reliably in normal operation. Not yet hardened: edge cases, failure recovery, or full test coverage may be missing. | The happy path and ordinary failure handling work; no known gaps on the primary use case. |
| **Stable** | Production-grade for its scope. Safe to rely on; failures are exceptional and guarded against regressions. | Regression tests cover the behavior, failure modes are handled and documented, and the claims have been verified (live evidence where applicable). |
| **Comprehensive** | Stable *plus* breadth: the whole surface is covered and evidenced — tests, docs, edge cases, and integrations included. | Everything at Stable, plus broad/deep coverage with no material blind spots. |

Rules for consistent status updates:

- **When unsure, report the lower level.** A label is a claim with the
  evidence bar behind it, not a vibe.
- **Beta may ship; the label is the caveat.** Don't raise to Functional
  while known gaps remain on the primary use case.
- **Evidence moves with the claim.** Raising a level in a status update
  should cite what changed (new tests, live validation, closed gap).
- **Version numbers are orthogonal.** Pre-1.0 versions can be Stable;
  Comprehensive is about coverage breadth, not version.

Current placements (README "Project Status"): Tauri shell, frontend,
backend, DB schema, and image failover are **Stable**; test coverage is
**Comprehensive**; provider adapters, Blender, and Unity delivery are
**Functional**; Studio Chat & local code agent are **Beta**.
