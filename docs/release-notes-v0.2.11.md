# Nexora Game Studio v0.2.11 — the self-coding studio

_Draft for review — 2026-10-21. Covers the v0.2.11 build-out committed as
`579c0d5`, plus the release commits on top._

This release is the studio build-out: the app now maintains itself (the
self-coding maintenance loop with one-click rollback and an Autopilot
watch), drives full Unity game builds end to end (bundled graphics kit,
game-look preview, runtime-only code guard, one-click Open in Unity), and
ships a code workspace with approved command runs.

## Highlights

- **Self-coding maintenance loop** — red self-checks open a
  git-checkpointed fix run by the code agent: checkpoint → fix → re-run the
  same checks, with one backoff retry on a failed pass and a one-click
  rollback to the pre-fix checkpoint. The Autopilot self-fix watch starts it
  automatically when a code run leaves red checks and the project allows
  self-editing.
- **Full Unity game builds** — one prompt becomes a design brief plus six
  runtime C# files assembled with the bundled NexoraKit graphics kit (plus
  an optional URP high-end pass), a graphics report of the AAA signals the
  code actually contains, and a 2D game-look preview panel shown in chat
  before Unity ever opens.
- **Runtime-only code guard** — generated game code referencing
  `UnityEditor` or editor-only APIs (`AssetDatabase`, `EditorApplication`,
  `[MenuItem]`, `#if UNITY_EDITOR`, …) is rejected before it can be written
  to the project; the retry attempt is told exactly what to remove, and
  comments/strings mentioning those names never false-positive.
- **One-click Open in Unity** — the launcher runs a batchmode compile check
  first (the Editor locks the project once it has it open), then opens the
  generated project in the matching Unity Editor version and shows the
  verdict inline; an already-open Editor is focused instead of duplicated.
- **Code workspace + Code Studio** — project-type detection (web, Android,
  Flutter, Unity, Rust, …), approved command runs behind a policy + approval
  flow, file browsing/editing, checkpoints and one-click restore.
- **Autopilot** — the self-maintenance brain for model refresh, engine heal,
  job recovery and engine updates, surfaced on the Diagnostics page with a
  log viewer.

## Changes

### Added — `579c0d5`

- **Self-coding maintenance loop** (`maintenance.rs`, Studio chat self-fix
  cards): git checkpoints for fix runs, run-recorded check verdicts
  (`record_code_agent_checks`), a pending-fix query (`self_fix_pending`) and
  one-click rollback, with an escalation card when the fix budget runs out.
- **Autopilot** (`autopilot.rs` + Diagnostics toggles): self-fix watch plus
  automatic model refresh, engine heal, job recovery and engine updates.
- **Code workspace + Code Studio** (`code_workspace.rs`, `command_exec.rs`,
  `CodeStudioPage`): project-type detection with suggested build/test
  commands, user-approved shell execution, file browsing, checkpoints.
- **Unity build flow** (`unityGameBuilder`, `graphicsReport`, `gamePreview`,
  `unity_scripts`): the six-pass game builder with the bundled NexoraKit +
  URP kit, the post-build graphics report, the game-look preview panel, the
  runtime-only code guard, and the `unity_open_project` launcher.
- **Chat**: history persistence and restore (the "where is my chat history"
  fix), research-backed replies with web sources (`research.rs`), Midjourney
  prompt mode, and the work-step trace UI.
- **Model strategy + connectivity** (`model_strategy.rs`, `connectivity.rs`):
  online-first / local-fallback switching behind a cheap connectivity probe.
- **REA integration** (`rea_integration.rs`) and **live ComfyUI queue
  progress** for video jobs (`comfy_progress.rs`).
- **Tracing** (`respan.rs`, `server/`): Respan span exporter paired with the
  Node tracing server.
- **Playwright visual suite** (`tests/visual/`, `visual.yml`) and the
  **Nexora Unity asset-importer** UPM package (`unity/com.nexora.asset-importer`)
  with its file-based import handoff.
- Docs: maturity rubric, refreshed application audit, and failure-pattern /
  contract notes under `docs/notes/`.
- Migrations `015` (job log retention), `016` (run command intent) and
  `017` (code agent check records).

### Fixed — `579c0d5`

- Chat history survives restarts and restores with its cards intact.
- `cargo clippy -D warnings` is clean again: duplicated `#[test]` attributes
  in `project.rs` / `maintenance.rs` had also silently disabled the
  `missing_database_refuses_open_and_reset_database_recovers` test, which
  now runs and passes.

## Verification

On the tagged tree: `npm run secrets:check` ✓ · typecheck ✓ · 311 JS tests
(31 files) ✓ · 465 Rust tests (0 failed, 5 ignored) ✓ · `vite build` ✓ ·
`cargo clippy --all-targets -- -D warnings` ✓ · `cargo fmt --check` ✓.

## Also included in this tag

- The Windows NSIS installer is built from this tree by
  `npm run tauri build` locally and by the Release workflow when the tag is
  pushed.
