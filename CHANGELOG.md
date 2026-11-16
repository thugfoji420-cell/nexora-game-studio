# Changelog

All notable changes to Nexora Game Studio are recorded in this file — the
single place where release history accumulates. When a release is cut, move
the `[Unreleased]` items into a new version heading at the top. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and version
numbers follow [Semantic Versioning](https://semver.org/).

Detailed narrative notes for a release live alongside it as
`docs/release-notes-<version>.md`; this file keeps the scannable summary.

## [Unreleased]

<!-- New changes accumulate here until a release is cut. -->

## [0.2.12]

## [0.2.11] - 2026-10-21

The self-coding studio. Seeded from
[docs/release-notes-v0.2.11.md](docs/release-notes-v0.2.11.md) (`579c0d5`).

### Added

- **Self-coding maintenance loop:** red self-checks open a
  git-checkpointed code-agent fix run with one backoff retry and one-click
  rollback; the Autopilot self-fix watch starts it automatically.
- **Full Unity game builds:** six-pass game builder with the bundled
  NexoraKit graphics kit (+ optional URP pass), post-build graphics report,
  and a game-look preview panel in chat.
- **Runtime-only code guard:** generated game code referencing `UnityEditor`
  or editor-only APIs is rejected before any project write, with the exact
  reason fed back to the model's retry.
- **One-click Open in Unity launcher:** batchmode compile check first, then
  the matching Unity Editor opens the generated project; already-open
  Editors are focused instead of duplicated.
- **Code workspace + Code Studio:** project-type detection, approved command
  runs behind a policy + approval flow, file browsing, checkpoints.
- **Autopilot** self-maintenance (model refresh, engine heal, job recovery,
  engine update) with the Diagnostics page and log viewer.
- Chat history persistence/restore, research-backed replies with web
  sources, Midjourney prompt mode, work-step trace UI.
- Online-first/local-fallback model strategy with a connectivity probe, REA
  integration, live ComfyUI queue progress, Respan tracing + server,
  Playwright visual suite, and the Nexora Unity asset-importer UPM package.

### Fixed

- Chat history survives restarts and restores with its cards intact.
- `cargo clippy -D warnings` clean again; a duplicated `#[test]` attribute
  had silently disabled the missing-database open/reset test, which now runs
  and passes.

## [0.2.10] - 2026-10-14

Tooling checkpoint. Seeded from
[docs/release-notes-v0.2.10.md](docs/release-notes-v0.2.10.md) (commits
`6339a18` … `fd0bf5b`, plus `82dac29`).

### Added

- **Retry now** on chat error bubbles: error cards carry the exact plan and
  failed job id (persisted in chat history) and re-queue the job through the
  real `retry_job` when eligible, restoring the ready card on success
  (`bcf4d49`).
- Chat error bubbles surface the job's real backend error
  (`error_code: error_message`) instead of a generic "image job failed" —
  Agent, Midjourney and the outer fallback alike (`bcf4d49`).
- `test-support` crate: shared std-only mock HTTP server with
  Content-Length-aware request parsing, canned response builders and accept
  deadlines, replacing ~300 lines of duplicated socket plumbing across four
  provider test modules (`6339a18`).
- Failure-pattern notes with regression guards for the image fallback wave
  ([docs/notes/image-fallback-failure-patterns.md](docs/notes/image-fallback-failure-patterns.md),
  `0fda20b`).

### Fixed

- **Rate-limited image jobs no longer burn attempts:** a `cloud.gemini` 429
  now fails over to the offline `local.a1111` provider in the **same
  attempt**; non-429 errors stay terminal and verbatim (`0fda20b`).
- Bare 429s and exhausted failover chains back off `2s × attempt` before
  re-queueing instead of retrying instantly (`0fda20b`).
- Promotion records the provider that actually generated the output, and the
  failover request never carries the Gemini API key (`0fda20b`).

### Changed

- Image and jobs test modules migrated onto the shared mock server; tests
  that never reach the endpoint now fail fast instead of hanging
  (`6339a18`, `0fda20b`).
- Line endings pinned with `.gitattributes` (LF in the repo and every
  checkout), ending phantom line-ending diffs in `git status` (`82dac29`).
