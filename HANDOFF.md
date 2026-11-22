# HANDOFF — Image factory + Smart Brain image routing

Status: **routing implemented in `local.a1111`** (readiness probe + capability
registration + image intent routing + tests). Remaining: submitting a job
directly from the router result (the workspace still owns submission).

Previous note:

Status: **not implemented at the time of writing**. This mission ran out of context before any image
routing code could be written, so nothing was shipped and nothing is claimed.
The working tree is identical to `a05f1d0` except for this note.

## What already exists (verified by grepping, not re-read in full)

- `src-tauri/src/capability_registry.rs` — provider/capability claims registry,
  including `local.a1111` and a `Capability::TextToImage` entry with job-evidence
  verification (tests at lines ~989–1023).
- `src-tauri/src/model_registry.rs` — `a1111_inventory(facts, now_ms)` turns a
  real `/sdapi/v1/sd-models` listing into a provider model inventory, and reports
  `partial` when the pinned checkpoint is missing.
- `src-tauri/src/providers.rs` — `set_local_a1111_state` for provider state.
- `src-tauri/src/gpu_guard.rs` — `a1111_listening()`, a TCP probe of the A1111
  API port (currently private; make it `pub(crate)` to reuse from the router).
- `src-tauri/src/creation_factory.rs` — the Smart Brain router: `available_methods`
  currently advertises procedural asset, re-materialization, mesh processing and
  `nexora.blender.video`, each gated on real local dependency resolution.
- `src-tauri/src/image_generation.rs`, `image_adapters.rs`, `jobs.rs`
  (`image.generate`), `src/pages/ImageGeneratorPage.tsx` — the existing image
  pipeline, job type, approval flow and image→3D handoff. Reuse, do not duplicate.

## Next steps (in order)

1. Make `gpu_guard::a1111_listening` `pub(crate)`; in `creation_factory.rs` add
   `local.a1111` with `Capability::ImageGeneration` (or `TextToImage`) marked
   `State::Ready` only when the port probe succeeds, with an honest detail string
   for the unavailable case.
2. Route image intent: `AssetCategory::Image` → `[ImageGeneration]` capability.
   Keep paid providers out of automatic selection; explain blockers.
3. Submit through the existing `create_image_generation_job` path only; no new
   pipeline. Keep image approval mandatory before 3D handoff.
4. Tests: router test that image intent selects `local.a1111` only when listening;
   `cargo test --lib creation_factory::`, `cargo test --lib image_generation::`,
   `npx tsc --noEmit`, `npx vitest run`; then `npx tauri build --no-bundle`.
5. Do not run a heavy generation; A1111 is not started automatically.
