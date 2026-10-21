# Live validation — 429 failover switchover (real Gemini + local A1111)

Date: 2026-10-15. Three live runs, all passing (`test result: ok`), against a
**live Gemini key** (loaded from the app's `llm_config.json`; value never
printed) and a **real local A1111 API** (`http://127.0.0.1:7860`,
`C:\AI\stable-diffusion-webui`, `--api`). Nothing in these runs is mocked or
stubbed — the 429s are real HTTP responses from Google's endpoint.

Reproducer (ignored live test in `src-tauri/src/image_generation.rs`):

```
python scripts/fix_test_manifest.py                       # compile + embed manifest
NEXORA_REAL_FAILOVER_PROJECT=<new evidence path> \
  ./src-tauri/target/debug/deps/nexora_game_studio_lib-*.exe \
  real_gemini_429_fails_over_to_local_a1111_in_one_attempt --ignored --nocapture
```

Note: `scripts/fix_test_manifest.py` strips all `--` separators before its
cargo-arg split (line 217), so test-binary flags (`--ignored`) cannot be
forwarded through `--run -- …`; running the already-patched harness exe
directly is equivalent to `cargo test --lib <filter> -- --ignored --nocapture`.

## Live vs induced — the boundary

| | |
|---|---|
| **Live** | Gemini API traffic (models.list + generateContent), the 429 rate-limit responses, A1111 health + txt2img generation, the job pipeline (durable jobs, events, failover executor), the SQLite evidence projects |
| **Induced** | The 429's *cause*: a quota burner fires real, parallel generateContent calls at the same live model until the rate limiter answers 429, and keeps burning through the job's cloud call so the switchover window cannot slip past a quota reset. Burned quota buys real (discarded) images; `NEXORA_LIVE_BURN_BUDGET` (default 20) bounds the spend. |
| **Not done** | No mocked HTTP, no injected `ImageError::Server(429)`, no patched failure points. The unit tests cover those paths; this validation deliberately keeps the wire real. |

## What the runs prove (all three runs, identical shape)

Run 1 — `C:\Users\Mak Tech\Documents\NexoraLive429FailoverEvidence` (first
run predated the tolerant assertions; its timeline was read straight from the
project's `nexora.db`), run 2 — `…Evidence2`, run 3 — `…Evidence3`.
Timeline (run 2, verbatim, `attempt=1` on every row):

```
t+0ms     [progress]        provider request started                      (cloud leg begins)
t+6978ms  [provider_failed] {"providerId":"cloud.gemini","label":"cloud.gemini",
                             "kind":"rateLimited","detail":"429 rate limited"}
t+6980ms  [progress]        provider response received — failed over: cloud.gemini (429 rate limited)
t+7037ms  [progress]        provider output validated                      (A1111 fallback leg done)
t+7097ms  [auto_retry]      generated concept was cropped (subject touches the image edge);
                            retrying with a fresh seed                     (image quality gate — see below)
```

Claims established by these events (asserted in the test, not just observed):

1. **The trigger is an authentic 429.** The `provider_failed` record is
   emitted from a wire-level `ImageError::Server(429)`; the burner separately
   logged `authentic 429 on the wire` in every wave and its own
   `saw_429=true`. No other status codes appeared.
2. **The switchover is same-attempt.** The cloud leg started, 429'd, and the
   fallback leg produced *validated output* — all inside `attempt=1`, with
   `attempt_count` still 1 after the whole window (`switchover + validated
   fallback output finished in ~7s, attempt_count=1`). The failover cost no
   attempt and no requeue.
3. **Order is enforced, not incidental.** The test asserts
   `provider request started` < `provider_failed (cloud 429)` < `provider
   output validated` within the attempt-1 window, so a regressions that
   reorders or drops the switchover fails the test.
4. **Provenance/trail contract.** The derived display trail names the
   abandoned leg (`failed over: cloud.gemini (429 rate limited)`), and the
   machine-readable record carries `kind: "rateLimited"` for
   `update_job_status`/UI consumption.

## Known gap hit live — the image quality gate reroll

All three runs ended `queued` with `IMAGE_PROVIDER_TRANSIENT` ("generated
concept was cropped (subject touches the image edge); retrying with a fresh
seed") — the app's post-generation validation re-rolled the *finished*
fallback output with a fresh seed. This is orthogonal to the failover and is
the documented "free reroll" pattern in
[image-fallback-failure-patterns.md](image-fallback-failure-patterns.md). The
test accepts this outcome (asserting it is exactly the quality-gate reroll,
not the failover consuming an attempt) and only asserts the provenance
contract (`asset_provenance.provider_id == local.a1111`, one delivered asset)
when the gate lets output through — that branch is asserted in code but was
**not exercised live** in these three runs because the gate rerolled every
output (including a deliberately margin-weighted prompt in run 3).

Consequence for the evidence chain: the fallback output is validated and
attributed in the job event stream (contract 1 + trail) on every run, but the
persisted provenance row (contract 2) appears only after an output survives
the quality gate.
