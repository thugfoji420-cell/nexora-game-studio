# HANDOFF — combined Phase 1+2 remediation, then Phase 2, Phase 1, image factory

## Phase 2 completion pass (latest)

- `plan_task`/`start_task` are plan-backed: they reuse a live plan for the same
goal (`orchestrator::reusable_plan`) or create and persist one, and `start_task`
links the real job id (image/3D/video) to its task and returns `planId`.
- Canonical `capability_readiness`: capability support, provider health and
machine admission are separate, the weakest decides, and unsupported/unknown
never becomes Ready.
- `ExecutionPlanGraph` renders persisted plans (states, dependencies, agent,
provider, job id, failures) with truthful loading/empty/error states — component
and tests exist; it is **not mounted** in the Dashboard yet.
- Still open: Dashboard asset-pack is component-owned, material/mesh submission
bypasses the orchestrator, and the graph is unrendered. Phase 2 stays open.

---

## Combined Phase 1 + Phase 2 remediation

Security remediation rather than new features:

- **Legacy approvals can no longer open a gate** (migration 035). Old rows stay
  readable; `asset_approval_states` reports `legacy_requires_reapproval`, and a
  user re-approval overwrites the provenance and restores the gate.
  `get_asset_approval_state(assetId)` exposes the reason to the UI.
- **Revoking a consent now invalidates the approvals it authorized** (the gate
  view requires a live consent).
- **Autonomy grants are bound to the project** that issued them and validated in
  the same transaction as the approval.
- **Task completion now comes from real job state**: `apply_job_status` +
  `sync_execution_plan(planId)`; submission never completes a task, and a stale
  poll cannot rewrite a failure or a cancellation.
- **Readiness vocabulary unified**: `ReadinessState` ⇄ `HealthState`, plus
  `ResourceBlocked`; `Unknown` never counts as ready.
- Timing test now proves the configured deadline is honoured and the child is
  terminated and reaped.

Open (not closed): `start_task`/`plan_task` are still not plan-backed, non-image
families still submit outside the orchestrator, and the task graph has no UI.
Evidence and disposition: `docs/phase1-phase2-remediation.md`.

---

## Phase 2 — Smart Brain orchestration, routing authority, provider readiness

One orchestration authority now exists: `src-tauri/src/orchestrator.rs`. It
classifies a goal, builds a dependency-aware plan with one owning agent per
task, binds the provider through exactly one producer per capability
(`factory_method` for media, `model_plan` for coding), persists the plan and its
task graph, and classifies failures for retry. Migration `034_orchestration.sql`
adds `orchestration_plans` / `orchestration_tasks` (additive, v33 upgrade
tested).

- `creation_factory::route`, `model_strategy::plan` and `routing::recommend` are
  now fact producers; `route_creation_request` and
  `create_image_from_smart_brain` go through `orchestrator::bind`, and the image
  command persists the plan before submitting the real job and records the
  classified failure when submission fails.
- A1111 readiness is capability-aware (`provider_readiness.rs`): API options +
  checkpoint, six states, cached 5 s, probed off the async runtime thread. A port
  that accepts a connection is no longer "ready".
- Validation/bypass has one policy (`ValidationRule`): approval, permission,
  resource admission and input integrity are mandatory and cannot be bypassed;
  optional rules need a reason + actor and are recorded. Command:
  `authorize_validation_bypass`.
- New commands: `orchestrate_goal`, `get_execution_plan`, `list_execution_plans`.
  Frontend bindings: `src/services/orchestrator.ts`.
- Contract and honest limits: `docs/phase2-orchestration.md`. Only the image
  path submits a job through the orchestrator so far; 3D/video/material plans
  are persisted but still submitted by their own surfaces, and the Dashboard
  does not render the task graph yet.

---

## Phase 1 — integrity baseline and governance

Approval provenance is implemented end to end. The defect: both approval
commands wrote `approved_by='user'` for every caller, and the Dashboard's
autonomous flows (`asset_pack`, `full_pipeline`) called them directly, so a
pipeline decision was recorded as a human one.

- Migration `033_approval_provenance.sql`: provenance columns on
  `asset_approvals`, `autonomy_consents`, and the `valid_asset_approvals` view.
- `src-tauri/src/approval.rs`: decision provenance, pure consent validation,
  grant/revoke. `jobs::approve_{image,model3d}_asset_by_system` are the only
  system routes; the plain commands remain user decisions.
- Every mandatory gate reads `valid_asset_approvals`: image→3D
  (`hunyuan_generation.rs`, `model3d_generation.rs`) and delivery
  (`asset_delivery.rs`, `engine_delivery.rs`). An image approval cannot satisfy
  the 3D gate; a system row without its consent is invalid.
- Dashboard: autonomous flows now show a consent card (“Run autonomously” /
  “Review each step”); the grant is scoped to the message, expires in 30 minutes
  and is revoked when the flow ends. Contract: `docs/approval-provenance.md`.
- Rust test stability: the Blender deadline test now measures against a ~5 s
  child (it previously asserted a 900 ms wall-clock bound and failed under load).
- Branch divergence is analysed, not changed: 149 branch-only vs 14 main-only
  commits, 38 files changed in both. See
  `docs/nexora-phase1-branch-consolidation.md`.

---

# Image factory + Smart Brain image routing

Status: **routing implemented in `local.a1111`** (readiness probe + capability
registration + image intent routing + tests). UI: mounted as `SmartBrainImagePanel` in `StudioChatPage` beside
`StudioOperationsPanel`; it submits through `smartBrainImage.ts`, polls the real
job, shows the generated assets and approves through `approveImageAsset`.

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


## Smart Brain image UI — remaining work (exact)

The backend path is complete: `route_creation_request` → `image_provider_for_route`
→ `create_image_generation_job`, exposed as `create_image_from_smart_brain` and
wrapped for the frontend by `src/services/smartBrainImage.ts`
(`createImageFromSmartBrain`, tested in `smartBrainImage.test.ts`).

Nothing mounts it. There is no dedicated Smart Brain page; the closest surface is
`src/pages/StudioChatPage.tsx` (4608 lines, already owns the chat pipeline,
model picker and StudioOperationsPanel). To finish:

1. Add a `SmartBrainImagePanel` component modelled on `BlenderVideoPanel`
   (`.blender-video*` styles in `src/styles.css` are the template to mirror):
   prompt textarea, reuse the Image Generator's request defaults, a submit button
   disabled while a submission is active (duplicate protection), the returned
   `methodId` + `reason`, then the real job status polled with
   `getJobDetails(jobId)` until `completed`/`failed`.
2. Preview with `getImageGenerationResult(jobId)` (same call the Image Generator
   uses) — never assume success from a queued job.
3. Approval must call the existing approve command used by the Image Generator;
   do not add a second approval path, and do not auto-approve or auto-start 3D.
4. Mount the panel inside `StudioChatPage` next to `StudioOperationsPanel`, then
   run `npx tsc --noEmit`, `npx vitest run`, and a Tauri build, and verify by
   launching that binary.

Checkpoint-aware readiness is still a job-time validation (the image job rejects a
missing checkpoint through `validate_image_generation`); the router state remains
"API listening / not listening" because checkpoint identity must come from
`model_registry::a1111_inventory`, which needs provider facts gathered over HTTP
by the caller that owns the A1111 client.


## Smart Brain image panel — shipped state

Mounted, built and live-verified on the 16:21 binary: the panel renders in Studio
Chat, submits to `create_image_from_smart_brain`, and with A1111 not running it
shows the router's blocker ("no Automatic1111 API is listening yet…") and the
FAILED stage, then re-enables the button. No console errors.

Not yet verified live: a successful generation run (A1111 was not running and was
not started), the completed-image preview path, and the approval click against a
real generated asset. Checkpoint-level readiness (API up, checkpoint missing) is
still evaluated by the image job, not by the router.
