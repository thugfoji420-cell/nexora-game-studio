# Nexora Game Studio v0.2.12 — proven on the installed app

_Draft for review — 2026-10-23. Covers the installed-app verification round:
the e2e drivers committed in `66ce8f5`, the REA CLI fix in `0b19480`, and the
working-tree fixes those runs drove (repair retries with a per-run budget, the
Diagnostics repair card, the AI Settings model refresh). Version surfaces still
read 0.2.11 until the release bump._

This release is about proof rather than surface area. The studio was driven end
to end over WebView2/CDP — a real install, a real model, a real Unity project —
and every failure the runs produced was fixed instead of written down. The
draft is organised around what the verification found: the asset-flow chain is
now asserted by asset id and provenance rows, the model-switch path is proven
from the AI Settings dropdown through to `code_agent_runs` and the file on
disk, and a model that answers with an unreadable tool call no longer fails a
run that actually did the work.

## Highlights

- **A repeatable e2e suite** — `npm run test:e2e` drives the installed app
  (attaching over CDP or launching it), asserts on outcomes rather than
  timing, and writes a JUnit report; `npm run ci` now runs it, and a host with
  no desktop app records every stage as skipped instead of failing.
- **Model switch, proven end to end** — AI Settings shows the switched model,
  the code agent runs on it, `code_agent_runs` records it, and the file lands
  on disk. The same run exposed the unparseable-reply failure mode that the
  repair path (and its run-wide budget) now handles.
- **Asset flow, proven by database truth** — image approval persists in
  `asset_approvals`; the Make-a-3D chain is verified through
  `asset_provenance` and `model3d_processing_jobs`, and the generated master
  file is checked on disk.

## Changes

### test(e2e) — the verified suite — `66ce8f5` and this tree

- **CDP drivers per round** (`scripts/e2e_*.mjs`): app smoke, diagnostics,
  rounds 2–5, the model-switch and retry re-tests, the asset-flow chain, and
  the code-agent model protocol probe.
- **One repeatable suite** (`scripts/e2e/run.mjs`, `scripts/e2e/lib.mjs`):
  stable primitives instead of fixed sleeps — type the prompt first and wait
  for Send to enable, diff the conversation text before/after a send, wait for
  `aria-busy` to clear, poll the project DB and the filesystem for artifacts.
- **JUnit output for CI** (`scripts/e2e/junit.mjs`): `--junit <path>` /
  `E2E_JUNIT_PATH` (default `test-results/e2e/junit.xml`), one `<testcase>`
  per stage with `<failure>`/`<skipped>`, so a pipeline can consume the run.
  Covered by `scripts/e2e/junit.test.mjs`.
- **`npm run ci` now ends with the e2e suite** in its fast form. When no app
  can be attached or launched the run reports every stage as skipped, prints a
  loud banner, and exits 0 — nothing was verified, nothing failed.
  `--require-app` turns that into a failure for pipelines that must have a
  desktop.
- **The asset flow is a slow stage of the suite** (`asset flow: approve the
  image → make a 3D asset`): it approves a ready concept card, starts the 3D
  asset from it, and follows both legs through the job queue —
  `jobs.progress` and `model3d_processing_jobs.processing_stage` — instead of
  the conversation text or a fixed sleep, then asserts approval rows,
  provenance and the files on disk. The 3D output is parsed, not measured: a
  GLB is checked for the `glTF` magic, version 2, a consistent length, a
  readable JSON chunk and real mesh primitives with accessors (`glbInspect` in
  `scripts/e2e/lib.mjs`), because a byte count cannot tell a finished export
  from a header-only stub or a truncated copy. Every LOD path the pass reports
  must exist too. `--fast` skips the stage with the other slow ones, and a
  stalled job reports the percent it reached instead of a bare timeout. The
  polling primitive and the GLB parser are unit-tested in
  `scripts/e2e/lib.test.mjs` (4 polling cases: done, progress/stage changes
  reported once, pending job, stalled job at the deadline; 8 GLB cases,
  including a 64 KB file of zeros and a truncated model).
- **Only the Tauri webview counts as the app.** A browser tab on the Vite dev
  server sits on the same CDP port and looks identical by URL (a debug build
  loads `127.0.0.1:1420` too), so a page must expose `__TAURI_INTERNALS__`
  (or `tauri.localhost`) to be driven at all.

### fix(code agent) — what the model-switch run exposed — this tree

- An unreadable tool-call reply is now a **repair step**, not a failed run:
  the model is nudged with the parse error and the same step retries (two
  attempts per step), and a run that already wrote its files and then answered
  in prose closes as succeeded with a caveat instead of `Run failed`.
- Repair nudges are capped **per run** (four in total): a model that keeps
  answering with unusable replies fails fast with
  `repair retries exhausted: N unusable replies this run` instead of spending a
  fresh allowance at every step.
- The run history gives a repair step the friendly label
  **“Repairing model output”** with a tooltip explaining the recovery, instead
  of showing the raw parse error as if it were a file operation.
- **A run that still fails on unreadable replies gets one fresh attempt.**
  The step loop already re-asks the model and a run whose work landed closes
  as succeeded; above those, a run that ends `failed` on a parse error is now
  retried once with a clean transcript. The retry is its own audited run (the
  failed attempt keeps its row and error, and the result names it in
  `retriedFromRunId`), reuses the caller's cancellation channel so Stop still
  stops it, and only parse failures qualify — a timeout, a provider error, an
  exhausted step budget or a cancelled run is never retried.
- **The code milestone asserts the audit row, not just the file.** It waits for
  `code_agent_runs.status` to settle for *this* task and requires `succeeded`
  alongside the WASD code on disk: a run that writes and then fails is no
  longer a pass, and an older successful run cannot satisfy a new send. The
  verdict is a pure helper (`codeMilestoneVerdict`) with its own tests.
- Where the help text lived only in the logs, the Diagnostics page now reports
  the same numbers: repairs attempted, how many runs needed one, and the
  recovery rate (`code_agent_repair_stats`).
- Migration `018` widens the `code_agent_steps.intent` constraint so the new
  `repair` intent can be audited like any other step.

### feat(rea) — the reverse-engineering CLI is actually found — `0b19480`

- npm installs REA as `rea.cmd` on Windows, which `Command::new("rea")` cannot
  spawn, so the Providers page reported “not installed” on machines that had
  it; candidate names are probed and output is drained while the tool runs.
- An end-to-end test drives the real CLI against a checked-in fixture app and
  asserts the JSON evidence names it.

### fix(chat) — cards for assets that no longer exist — this tree

- Chat history keeps its ready cards, but the asset behind one can be deleted
  from the Assets page long after the card was written. Such a card still
  offered **Approve**, **Make a 3D asset from this** and **Send to Unity** for
  an id the project no longer has, so every click could only fail. The restore
  path now asks which ids survived (`assets_existing` / `asset_index`) and a
  card for a deleted asset drops those actions and says why instead.

### feat(chat) — an approved image is not a dead end — this tree

- Approving an image used to leave the card with no actions at all, so the
  concept could only become a model by regenerating it. An approved image card
  now keeps one action, **🧊 Continue to 3D**, which re-confirms the approval
  (idempotent) and runs the same Hunyuan3D + Blender chain from the same asset.
  The card is busy for the whole chain, so it cannot be started twice.

### fix(3D processing) — the exported base color sampled the lightmap atlas — this tree

- The material stages wired their textures to "whatever UV is active", so once
  `stage_lightmap_uvs` had created the smart-projected lightmap, the glTF export
  wrote `baseColorTexture.texCoord: 1`. The painted albedo lives on TEXCOORD_0,
  so the delivered base color read the *lightmap* atlas instead: measured on the
  fixture car, **0.0%** of face UV centroids landed inside their own albedo
  island under the old binding (the lightmap layout is unrelated to the painted
  one, so nearly every face sampled atlas background).
- Base color, normal and roughness textures are now pinned to the albedo channel
  by name (`ShaderNodeUVMap` → `UVMap`); a texture already bound elsewhere (a
  reprocessed model that sampled TEXCOORD_1) is re-pointed, never duplicated,
  and island-edge taps clamp (`extension = EXTEND`) instead of wrapping across
  the atlas.
- The lightmap is the active render channel only while it is being unwrapped and
  while the AO bake runs; both hand it back to the albedo afterwards (the bake
  does so in a `finally`), so no stage can leave it as the sampling UV.
- `stage_validate` re-pins every image texture before export and records
  `albedo_uv`, `base_color_uv`, `texture_uv` and `stray_uv` in the report, so a
  mis-bound map shows up in the report itself instead of only in the GLB.
- Re-processing an already-processed model reuses its second UV channel as the
  lightmap rather than stacking a third UV set.
- Verified by re-running the Blender pass on the fixture car — vehicle and
  generic profiles, plus a reprocess of the previously broken master: every
  material's base color and normal map exports with `texCoord: 0`, all mapped
  textures sample `UVMap`, `stray_uv` is empty, and **49,992/49,996 face
  centroids (100%)** fall inside their own albedo island (the four misses are
  degenerate UV triangles).

## Findings

### 3D processing (`nexora_mesh_processor.py`)

- The AO artifact is claimed but never written: `stage_bake_ao_artifact`
  reports `baked: true` with a `saved` path, yet no `ao.png` exists on disk
  after a run (the bake succeeds; the image save silently writes nothing). Not
  fixed here — it is a separate defect from the UV/material binding above.

### Model switch (`scripts/e2e_round5_model_switch.mjs`, `e2e_round5_retry.mjs`)

- AI Settings showed `nvidia/nemotron-3-ultra-550b-a55b` in the ACTIVE
  PROVIDER block and in the custom provider's model select, and the code agent
  recorded that exact model in `code_agent_runs.model` — the switch reaches
  the agent, not just the settings page.
- The first run failed with `model returned an invalid response: could not
  parse a tool-call JSON object` (4 steps, 1 file written) while the file on
  disk held valid WASD code. That mismatch is what the repair path fixes: the
  retry run finished `succeeded` in 2 steps (`read_files → finalize`) with the
  2908-byte file kept.
- Harness lesson: a bare `button:has-text("Test connection")` clicked a
  disabled card; the ping has to target the provider card that owns
  `#llm-model-custom`.
- A failed model save is session-only by design, and the chat bubble now says
  so and offers **Retry** — verified in both directions (12/12 checks, with
  the settings file temporarily read-only to force the real failure).

### Asset flow (`scripts/e2e/asset_flow.mjs`, `asset_flow_verify.mjs`, `asset_flow_finish.mjs`)

- Approval is **database truth**: the check is a row in `asset_approvals`, not
  the card's appearance; the UI only confirms it.
- The 3D chain's linkage is subtle: `asset_provenance.parent_asset_id` points
  from the generated 3D asset to the source image, but
  `model3d_processing_jobs.source_asset_id` is keyed on the **generated child**
  asset — a test that queries the image id finds no processing job at all.
- The chat card **re-binds to the final processed asset**, so the Approve
  button lives on the new 3D asset's card; the source image's card is no longer
  the one holding the action.
- Approving an image no longer empties the card: “Make a 3D asset from this”
  is replaced by **🧊 Continue to 3D**, which is the reliable post-approve
  signal (the old label never comes back on that card).
- Ready cards can outlive their assets: after a project cleanup a card still
  renders against a deleted id. The restore path now flags those ids and the
  card drops its actions, but a harness should still resolve card ids against
  `assets` before trusting them.
- Long chains must be waited on through the job queue (`jobs.progress`,
  `model3d_processing_jobs.processing_stage`), not the chat text — the
  Hunyuan3D + Blender pass runs far longer than a message stays “busy”.
- Work-order assertions have to match what the app renders now: the plan card
  replaced the old `Understood — **Image` ack, so a regex for the old wording
  reports a false failure on a perfectly good job.

### Suite lessons worth keeping

- Type the prompt first; Send only enables with input.
- Diff the conversation before/after a send — restored history otherwise
  satisfies almost any assertion.
- Assert structure, not cosmetics: a collapsed sidebar hides the “GAME STUDIO”
  subtitle, which broke a boot check that only looked for brand text.
- Wait on state — `aria-busy`, DOM nodes, DB rows, files — never on a fixed
  sleep.

## Verification

On this tree: `npm run secrets:check` ✓ · typecheck ✓ · 336 JS tests (34 files)
✓ · 499 Rust tests (0 failed, 5 ignored) ✓ · `cargo clippy --all-targets -D
warnings` ✓ · `cargo fmt --check` ✓ · `vite build` ✓.

E2E: the fast suite against a live install reports 7 passed / 2 skipped (the
two slow generation stages are skipped by design) and writes
`test-results/e2e/junit.xml`; a run on a host with no app reports 9 skipped and
exits 0; `--require-app` turns that into exit 1.

## Also included in this tag

- Diagnostics → **Code agent repairs** card (repairs attempted, runs affected,
  recovery rate) and the AI Settings **Refresh models** button that re-reads
  the configured endpoint, Gemini and the local engine and reports what each
  served.
- Root-level screenshots from the verification rounds removed from the
  repository root; the committed evidence stays under `test-results/`.
- The Windows NSIS installer is still built from this tree by
  `npm run tauri build` locally and by the Release workflow when the tag is
  pushed.
