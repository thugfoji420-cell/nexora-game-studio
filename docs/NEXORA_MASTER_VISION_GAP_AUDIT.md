# NEXORA Gaming Studio — Master Vision Audit & Gap Analysis

**Document:** `docs/NEXORA_MASTER_VISION_GAP_AUDIT.md`
**Audit type:** read-only, evidence-based, implementation-free
**Audit date:** 2026-11-22
**Audited tree:** `C:\Users\Mak Tech\.freebuff\worktrees\84c82b25\nexora-game-studio`
**Branch:** `freebuff/hi-where-is-my-chat-history-gone-84c82b25-2fc4-4cc5-a34b-eb855f8d7055`
**HEAD at start and end:** `5f59c2f96bdfa58221f16bc7958d998b6c376088`
**Vision under audit:** `MASTER_VISION.md` (1,418 lines, commit `5f59c2f`)
**Application version:** 0.2.13 (`package.json`, `src-tauri/tauri.conf.json`)

> This audit changed exactly one file: this report. No source, schema, migration,
> provider setting, model configuration, asset, project, database or behaviour was
> modified. No generation, deployment, model download or paid API call was made.

---

## 1. Executive Summary

NEXORA is substantially further along than a typical pre-1.0 prototype, and further
from the MASTER_VISION than its own status tables imply in two specific places:
**approval governance** and **single-brain architecture**.

### 1.1 What is genuinely working

Verified in this audit at evidence levels 1–2 (and, where noted, by prior live runs
recorded in the repository):

- A durable, per-project SQLite job system with legal state transitions, claim
  ownership, retries, cancellation, quota parking and recovery (`jobs.rs`,
  12,159 lines, 114 unit tests; `migrations/020_provider_quota_windows.sql`).
- A real local production chain: Automatic1111 images, ComfyUI video, Blender
  turntable/camera video, Hunyuan3D geometry, Blender mesh cleanup/LOD/PBR/collision,
  GLB structural validation, Three.js review, approved-only Unity delivery.
- Backend-enforced approval gates that are re-checked at the moment of consequence
  (`asset_delivery.rs:1438-1458`, `engine_delivery.rs:569-600`, `hunyuan_generation.rs:244`).
- A working code agent with a sandboxed write boundary, syntax-feedback loop,
  approval-gated command execution and audit tables (`code_agent.rs:1-30`, 69 tests).
- A partially unified Dashboard: one prompt surface that already dispatches image,
  video, 3D, code and full-pipeline intents (`StudioChatPage.tsx:2423-3620`).
- Substantial, honest provider/resource infrastructure: capability registry with
  evidence sources, routing evidence ladder, resource admission records, hardware
  snapshot, GPU arbitration, demand-start orchestration.

Measured baseline (this audit, this machine, this HEAD):

| Check | Result |
|---|---|
| `npx tsc --noEmit` | exit 0 |
| `npx vitest run` | **63 files / 750 tests passed** (9.84 s) |
| `npm run test:rust` | **1,577 passed, 1 failed, 5 ignored** (76.28 s, exit 101) |
| Isolated rerun of the failing test | **1 passed** (load-sensitive, see §20.3) |
| `npm run secrets:check` | ok — 466 tracked files scanned |
| A1111 :7860 / Ollama :11434 / ComfyUI :8188 | all **closed** (none started) |
| Approval gates | enforced in backend; **bypassed by the UI** in two autonomous flows (§13.3) |

### 1.2 The two findings that matter most

**F-1 — The Dashboard approves on the user's behalf (high severity, confirmed).**
`StudioChatPage.tsx` calls `approveImageAsset(...)` itself in the autonomous asset
pack (`:2907-2934`) and in `full_pipeline` (`:3487-3490`), and calls
`approveModel3dAsset(...)` at `:2936` before reporting the asset as approved. The
backend gate is satisfied *because the UI created the approval*, so the recorded
audit trail cannot distinguish "the user decided" from "the pipeline decided".
MASTER_VISION §11.2 makes image approval non-negotiable before 3D handoff and §20.3
forbids an approval the UI can set on its own. This is not a crash; it is a
governance defect that invalidates acceptance criterion AC-4 for those flows.

**F-2 — There is no single Smart Brain (high severity, confirmed).**
Four independent decision layers coexist and none owns the others:
`routing.rs` (2,742 lines, scored provider/model recommendation with an evidence
ladder), `smart_brain.rs` + `model_strategy.rs` (keyword classification + 4-task
planner used by the Dashboard), `creation_factory.rs` (capability-gated method
registry used by the Smart Brain image panel), and `agent.rs` + `chat_router.rs`
(8-intent LLM/heuristic planner that actually drives the Dashboard's pipeline
buttons). They answer overlapping questions with different vocabularies and
different readiness rules. MASTER_VISION §6 requires one component to decide *what
runs, in what order, on what, and why*.

### 1.3 Readiness in one line

**A credible, honest, local production tool exists; the unified autonomous studio
described by MASTER_VISION does not yet exist.** The gap is concentrated in three
places — governance (F-1), one-brain consolidation (F-2), and inline Dashboard
surfaces (3D/video/job timeline) — rather than in missing generators. Most of the
roadmap is integration and control, not new capability.

### 1.4 Scope of what is missing

- Dependency-aware multi-agent plans: **missing** (no DAG planning, no task
  ownership, no inter-step validation).
- A project brief consulted by planning: **missing**.
- Inline interactive 3D and inline video playback in the conversation: **missing**.
- Whole-machine VRAM scheduling: **partial** (A1111↔ComfyUI only).
- Offline transition pause/resume and an offline capability report: **missing**.
- A unified per-artifact quality report and bounded repair loop: **partial**.
- Godot/Unreal delivery: **implemented, unverified against a real engine project**.

---

## 2. Audit Scope and Methodology

### 2.1 Question answered

*How much of `MASTER_VISION.md` is actually implemented in the current worktree, what
is the evidence for each claim, and in what order should the remainder be built
without rebuilding or damaging what works?*

### 2.2 Method

1. **Vision first.** `MASTER_VISION.md` was read in full (all 1,418 lines, all 25
   sections plus Appendices A and B) and converted into discrete requirements
   (§22 of this report).
2. **Baseline independently re-measured.** Git state, versions, migration count,
   command surface, file inventory and line counts were taken from the tree, not
   from prior audits.
3. **Targeted source inspection.** Modules were read at the sites where a
   requirement depends on behaviour: registration, gates, state machines, routing
   decisions, quality checks, approval SQL, resource preflight. The whole
   repository was not dumped; 124,927 Rust lines and 50,361 frontend lines were
   sampled where claims are made.
4. **Safe verification only.** Typecheck, Vitest, the Rust unit suite through the
   supported wrapper, the secret scan, and loopback port probes. No generation, no
   GPU load, no engine deployment, no paid call, no database writes.
5. **Evidence classification** (per the mission's levels):

| Level | Meaning | Used for |
|---|---|---|
| **L1** | Static source/configuration evidence | presence, gates, wiring |
| **L2** | Automated unit/integration tests | behaviour under test |
| **L3** | Component integration | modules exercised together |
| **L4** | Real execution with real output | artifacts on disk |
| **L5** | Complete end-to-end user workflow | prompt → approved deliverable |

Every requirement in §22 carries its highest achieved level. **Code existence was
never treated as proof of working behaviour, and a green unit suite was never
treated as proof of a working user workflow.**

### 2.3 Status vocabulary

The mission's letters are used throughout:

| Letter | Meaning |
|---|---|
| **A** | Implemented and verified (evidence confirms it works) |
| **B** | Implemented but partial (complete workflow missing) |
| **C** | Implemented but unverified (code exists, behaviour not sufficiently verified) |
| **D** | Missing (no meaningful implementation) |
| **E** | Broken or blocked (confirmed issue prevents it) |
| **F** | Future / not applicable |

### 2.4 Historical findings handling

Prior audits (`docs/SMART_AI_BRAIN_AUDIT.md`, 2026-11-18, HEAD `6ba24e6`;
`docs/application-audit.md`; `docs/offline-self-coding.md`) were **not** reused as
evidence. Their conclusions were re-tested against this tree and are reconciled in
§22's recheck table and in §24 (blocker register).

---

## 3. Git and Repository Baseline

### 3.1 Recorded state (independently verified)

| Fact | Value |
|---|---|
| Branch | `freebuff/hi-where-is-my-chat-history-gone-84c82b25-2fc4-4cc5-a34b-eb855f8d7055` |
| HEAD | `5f59c2f96bdfa58221f16bc7958d998b6c376088` — *Document NEXORA's master vision, quality bar and phased roadmap* |
| HEAD date | 2026-11-22 16:37:11 +0500 |
| Tracked modifications | **0** |
| Untracked entries (`git status --porcelain`) | **42** (all `??`) |
| Untracked files (`git ls-files --others`) | **68** (porcelain collapses directories) |
| Stash | `stash@{0}: On main: user-main-changes-before-freebuff-merge` — **intact, untouched** |
| Push state | nothing pushed in this audit; no remote operation performed |
| `MASTER_VISION.md` | present, 1,418 lines, added by HEAD commit |

### 3.2 Recent history (this branch)

```
5f59c2f 2026-11-22 16:37  Document NEXORA's master vision…            MASTER_VISION.md (+1418)
63f9d21 2026-11-22 16:24  Add the Smart Brain image panel…            6 files (+337 −2)
de599b0 2026-11-22 15:59  Expose the Smart Brain image command…       3 files (+103 −2)
85928e3 2026-11-22 15:56  Execute Smart Brain image requests…         2 files (+133)
063a4f5 2026-11-22 15:53  Route image requests to Automatic1111…      3 files (+145 −2)
```

### 3.3 Untracked material preserved (not modified, not deleted)

The 42 porcelain entries are pre-existing audit/verification artifacts:
`e2e-clean/`, `real-generation/`, `visual-audit/**` (screenshots and Playwright
scripts), `scripts/_patch_quota_windows.py`, `scripts/e2e/resume*.mjs`,
`shimmer-demo.html`. They were left exactly as found. They are **not** part of this
audit's evidence except where explicitly named.

### 3.4 Branch/main divergence — still present (see §24, B-07)

| Path | Branch | HEAD | Version |
|---|---|---|---|
| Audit target (worktree) | `freebuff/…eb855f8d7055` | `5f59c2f` | **0.2.13** |
| Plain checkout `C:\Users\Mak Tech\nexora-game-studio` | `main` | `bc2d060` | **0.2.11** |

`main` was inspected **read-only** for this single fact and is **not** audited here.
Any future audit that targets `main` will measure an older application.

### 3.5 Repository facts measured at this HEAD

| Metric | Value |
|---|---|
| Rust source | 84 top-level modules + 4 submodule dirs, **124,927 lines** |
| Largest Rust modules | `jobs.rs` 12,159 · `lib.rs` 9,873 · `llm.rs` 6,221 · `routing_feedback.rs` 5,049 · `image_generation.rs` 4,473 · `code_agent.rs` 3,923 |
| Tauri commands | **213 registered** in `generate_handler!` (48 of them module-namespaced); `lib.rs` declares 166 |
| Migrations | **31** files (`001`–`032`, no `011`) |
| Frontend | 23 pages, 25 components, 87 services, **50,361 lines** TS/TSX |
| Largest frontend files | `StudioChatPage.tsx` 4,610 · `HunyuanGeneratorPage.tsx` 2,490 · `routing.test.ts` 2,092 · `ProvidersPage.tsx` 1,564 |
| Rust test attributes | 1,592 (`#[test]`/`#[tokio::test]`); suite executes 1,583 |
| Frontend tests | 63 files / 750 tests |
| Secret scan | 466 tracked files, clean |

### 3.6 Anchors that must survive

Per the mission and MASTER_VISION §8.3/§19: the wooden crate original, user
projects, `assets/masters`, project databases, provider settings, model
configuration and the pre-existing untracked artifacts. **None were touched.**

---

## 4. Current Architecture

### 4.1 Actual layering (as implemented)

```
React Dashboard (StudioChatPage, 4,610 L)
  │  chat pipeline: agent.rs plan → runImage / runModel3d / runVideo / runCode
  │  panels: StudioOperationsPanel, SmartBrainImagePanel, GamePreviewPanel
  │
Tauri IPC — 213 commands, typed payloads, minimal capability set
  │
Decision layers (four, not one):
  ├─ agent.rs + chat_router.rs   (8 intents; LLM or keyword; drives Dashboard)
  ├─ smart_brain.rs + model_strategy.rs (4 TaskKinds; keyword; routing card)
  ├─ creation_factory.rs         (capability-gated factory methods; image panel)
  └─ routing.rs                  (scored provider/model recommendation, evidence ladder)
  │
Execution substrate
  ├─ jobs.rs (queue, legal transitions, retry, cancel, quota parking)
  ├─ job_creation / job_guard / job_admission / resource_guard / resource_pressure
  ├─ gpu_guard (A1111 ↔ ComfyUI arbitration), startup_policy, provider_orchestrator
  └─ asset_approvals + asset_delivery / engine_delivery (backend re-checked gates)
  │
Adapters
  ├─ A1111 (image_generation.rs, image_adapters.rs), Gemini image + 429 failover
  ├─ ComfyUI (video_generation.rs), Blender video (blender_video.rs)
  ├─ Hunyuan3D (hunyuan_generation.rs), Blender mesh (blender.rs, blender_adapter.rs)
  ├─ Materials (material_texture.rs, texture_providers.rs, rematerialize.rs)
  └─ LLM (llm.rs: Gemini/OpenAI/Anthropic/custom/local; llama_local sidecar)
  │
Project store — per-project SQLite (31 migrations), WAL, assets/provenance/approvals/
                 jobs/job_events/code_agent_*/unity_deliveries/unity_project_targets
```

### 4.2 Architectural strengths (preserve)

1. **One job system for every generator.** No parallel queue exists; every generator
   creates a typed job and runs through `jobs.rs`.
2. **One approval store.** `asset_approvals` is the single approval authority; images,
   3D and textured assets all write to it, and delivery re-reads it.
3. **Backend re-check at the point of consequence.** `asset_delivery.rs:1455-1458`
   and `engine_delivery.rs:594-600` refuse to move an asset unless both
   `processing_status` and `approval_status` are `approved`.
4. **Honest failure vocabulary.** `legal_transition` (queued→running→completed/
   failed/cancelled, failed→queued) rejects invented states; failure carries
   `error_code`, `error_message`, `retryable`.
5. **Evidence-first modules.** `capability_registry`, `routing`, `job_admission`,
   `offline_replay`, `shadow_ranking` are pure functions with explicit "unverifiable"
   outcomes rather than optimistic guesses.

### 4.3 Architectural risks (documented, not fixed)

| Risk | Evidence | Consequence |
|---|---|---|
| Four routing authorities | §1.2 F-2 | No single place to add capability, scoring or supervision |
| Frontend owns orchestration | `StudioChatPage.tsx:2907-3620` | Multi-step autonomy lives in a 4,610-line component; no backend supervision, no resumable plan |
| Service layer is very large | `lib.rs` 9,873 L, 166 commands | Registration drift risk; `AppState` coupling |
| Doc/code drift | `ecosystem.rs:1-20` claims “NEXORA has no image/video/audio/3D request pipeline yet” while four such pipelines exist | Misleads future agents; undermines “truth over optimism” |
| Version string drift | `src/App.tsx:98` fallback `version: "0.2.12"` vs 0.2.13 elsewhere | Cosmetic but contradicts §18.2 (no invented facts) |
| Plaintext provider keys | `llm.rs:1795-1801` writes `llm_config.json` verbatim | See §19.3 |

### 4.4 Duplicate and disconnected systems (audit §23 has recommendations)

| Concern | Duplicates found |
|---|---|
| Task classification | `agent.rs` (8 intents, LLM+heuristic), `smart_brain::classify` (4 kinds, keyword), `creation_factory::classify` (asset categories) |
| Model/provider selection | `routing.rs::recommend` (scored), `model_strategy::plan` (ordered), `creation_factory::route` (capability+rank), `providers::best_provider` |
| Readiness vocabulary | `capability_registry` (6 statuses), `routing` (8-rung evidence ladder), `providers::HealthState` (5), `runtime_manager::RuntimeStatus`, `engine_state` (7), `creation_factory::MethodState` (2) |
| Routing UI | `SmartRoutingPanel` (routing.rs), `SmartTaskCard` (chat), `SmartBrainImagePanel` (creation factory) |
| Job status read | `services/jobs.ts` shared by panels, plus per-component poll timers (`SmartBrainImagePanel.tsx:49-80`, `Model3dReviewPage.tsx`, `JobsPage.tsx`) |

None of these is a defect on its own; together they are the reason MASTER_VISION §6
cannot yet be satisfied by extending a single module.

---

## 5. Frontend and Dashboard

### 5.1 Inventory

15 workspace IDs (`src/pages/workspaces.ts:1-17`), 13 alias routes, 23 page modules,
25 components, 87 services.

| Workspace | Sidebar | Role today | Classification (mission §10) |
|---|---|---|---|
| `studio-chat` (Dashboard) | yes | one prompt, chat pipeline, image panel, operations panel | **Essential primary experience** |
| `code-studio` | hidden | docked inside Dashboard; deep-link standalone | **Contextual capability** (already merged) |
| `hunyuan-generator` (Universal 3D) | yes | one-prompt 3D production | **Duplicate entry point** to Dashboard 3D intent (kept as deep link) |
| `image-generator` | yes | create/review/approve images | **Contextual capability** |
| `video-generator` | yes | ComfyUI video | **Contextual capability** |
| `model3d-review` | hidden | Blender review + engine deploy + `Model3dViewer` | **Incomplete experience** (not reachable from conversation) |
| `material-studio` | yes | texturing, separate approved output | **Contextual capability** |
| `assets` | yes | asset library with provenance/approval | **Essential library** |
| `jobs` | hidden | durable jobs, video details, diagnostics | **Developer-only tool** today; candidate for inline timeline |
| `providers` | yes | hardware, capability registry, routing panel, models | **Developer-only tool** / system console |
| `llm-settings` | yes | AI brain configuration | system |
| `settings` | yes | shell preferences | system |
| `diagnostics` | yes | log export, engine recovery | **Developer-only tool** |
| `projects` | hidden | project create/open/close | contextual |
| `model3d-generator` | hidden | explicitly compatible 3D provider | legacy/deep link |

All 15 are reachable and 13 public aliases resolve to exactly one implementation
(`workspaces.ts:19-33`), so **no unreachable UI route was found** and no workspace was
deleted or changed.

### 5.2 What the Dashboard actually does

`StudioChatPage.tsx` is the real product surface:

- Chat with streaming LLM replies, provider/model picker, attachments, markdown.
- Intent dispatch for image, video, model3d, code, chat, **asset_pack** and
  **full_pipeline** (`:3421-3620`).
- Real job polling and per-message result cards with images (`:4184`), code cards,
  3D cards.
- Approve / escalate-to-3D actions (`:3768-3810`), smart routing card, operations
  panel, Smart Brain image panel (`:4288-4289`).
- Code agent progress with step icons including `run_command` (`:2718-2732`).

### 5.3 Dashboard gaps against MASTER_VISION §8.2

| Requirement | Status | Evidence |
|---|---|---|
| One central prompt area | **A** | `StudioChatPage.tsx` mounted by `App.tsx`; Dashboard default route |
| Context-aware actions | **B** | Actions appear on result cards, not from project context |
| Inline images | **A** | `:4184` `<img src={card.previewUrl}>` |
| Inline interactive 3D | **D** | `Model3dViewer` is only rendered in `Model3dReviewPage.tsx` |
| Inline video playback | **D** | playback lives in `JobsPage.tsx:628-645`; chat has no `<video>` |
| Inline code diffs / build output | **B** | code cards and work-step rows; Code Studio dock is separate component |
| Live job state from records | **A** | `StudioOperationsPanel.tsx:1-60` reads `listJobs`, `recoverable_image_jobs`; panel comment states no invented state |
| Approval cards | **A** (buttons) / **B** (governance) | see §13.3 |
| Provider/blocker explanation in the message | **B** | router blocker text surfaced verbatim by `SmartBrainImagePanel`; not for every job |
| Advanced controls on demand | **B** | available in dedicated studios, not as Dashboard disclosure |
| Premium/accessible/responsive | **C** | design system exists (`.studio-panel`, chips, banners); no a11y automation, not visually reviewed in this audit |

### 5.4 Frontend code-health observations

- 4,610-line page with orchestration, rendering and transport in one module: the
  largest maintainability risk on the frontend.
- Poll timers per component (2 s in `SmartBrainImagePanel`, 1 s in
  `Model3dReviewPage`) instead of one job-status subscription; MASTER_VISION §20.3
  calls per-component polling an anti-pattern.
- No optimistic success was found; unknown job status maps to `running`
  (`smartBrainImageState.ts`, tested).

---

## 6. Backend and Service Architecture

### 6.1 Command surface

- **213 commands registered** in `lib.rs`'s `generate_handler!`, 48 namespaced
  (`code_agent::`, `maintenance::`, `unity_scripts::`, `llm?`, …).
- 166 `#[tauri::command]` attributes in `lib.rs` itself; 214 attribute occurrences
  repo-wide, i.e. every command definition found corresponds to a registered entry
  (one attribute occurrence is non-declarative/duplicated in comments/tests).
- Prior audit measured 99 commands at `6ba24e6`; the surface has **more than
  doubled**. Treat older command inventories as historical.

### 6.2 Service boundaries actually observed

| Boundary | Module | Health |
|---|---|---|
| Project lifecycle/DB | `project.rs` (2,249) | strong; per-project DB, WAL, migrations |
| Jobs | `jobs.rs` (12,159) | strong but monolithic; 114 tests |
| Registration/glue | `lib.rs` (9,873) | **too large**; mixes command shims, chat pipeline, adapters |
| Providers | `providers.rs`, `capability_registry.rs`, `provider_probe.rs`, `provider_orchestrator.rs` | layered, partially inconsistent (validate vs bypass) |
| Execution guards | `resource_guard.rs` (343), `resource_pressure.rs` (2,209), `job_admission.rs` (739), `gpu_guard.rs` | real, narrow GPU arbitration |
| Code agent | `code_agent.rs` (3,923), `code_workspace.rs`, `command_exec.rs` | strong sandbox discipline |
| Delivery | `asset_delivery.rs` (2,193), `engine_delivery.rs` (1,273), `unity_scripts.rs` | strong approval re-check |
| Evidence | 6 `*_evidence.rs` + `offline_replay`, `shadow_ranking` | read-only by construction, honest "unverifiable" |
| Self-maintenance | `autopilot.rs` (1,301) | real; model refresh, engine heal, job recovery, self-fix |

### 6.3 Error propagation

Backend errors are typed (`JobError`, `ProviderError`, `ModelValidationError`,
`TextureProviderError`, `CodeAgentError`) and surfaced as `Result<_, String>` at the
IPC boundary with the original code preserved where it matters
(`IMAGE_FALLBACK_*`, `TEXTURE_PROVIDER_UNAUTHORIZED`). No command was found that
returns success on failure. The weakness is **granularity**: several commands
collapse distinct conditions into one message string, so the UI cannot branch on
cause — contrary to MASTER_VISION §20.2 rule 7 ("anything that can fail is reported
as data").

### 6.4 Dead / placeholder / mock code found

| Item | Nature | Risk |
|---|---|---|
| `providers.rs` mock providers (`mock_basic`, `mock_gpu_heavy`, `mock_unavailable`) | test/diagnostic fixtures, bounded | none if kept out of selection |
| `routing.rs`, `shadow_ranking.rs`, `offline_replay.rs` | recommendation/analysis only, never execute | none; must not be mistaken for the executor |
| `HunyuanGeneratorPage`/`Model3dGeneratorPage` | real, but duplicated entry points | confusion, not dead code |
| `ecosystem.rs` media models | cataloged, `chat_selectable: false`, correctly labelled "not routed yet" **but the module header claims no media pipeline exists at all** | stale documentation (B-10) |
| `unity/com.nexora.asset-importer` | UPM prototype; desktop write-back pending (README) | honest partial |

No mock was found standing in for a shipped user feature.

---

## 7. Smart Brain

### 7.1 Lifecycle audit (mission §5 stages)

| Stage | Implemented? | Evidence | Status |
|---|---|---|---|
| Intent understanding | partial | `smart_brain::classify` whole-word English keywords (`:49-140`); `agent.rs` LLM classification into 8 intents with heuristic fallback | **B** |
| Project context | partial | chat history, `workspace_files`, current project in `StudioChatPage`; no project brief object | **B** |
| Planning | partial | `agent.rs` produces an `AgentPlan` (subject, quality, steps, fileName); `model_strategy::plan` orders candidates; **no dependency graph** | **B/D** |
| Task decomposition | minimal | fixed intent templates (full_pipeline = image→3D; asset_pack = image→approve→3D→approve) | **B** |
| Capability discovery | yes | `creation_factory::available_methods` gates on Blender/script/ffmpeg/port; `capability_registry` | **A/B** |
| Model/tool selection | yes, fragmented | four selectors (§4.4); `model_strategy` has 4 TaskKinds and no live scoring | **B** |
| Agent assignment | **no** | no ownership field, no hand-off record; modules are invoked directly | **D** |
| Execution | yes | jobs.rs + typed job creators | **A** |
| Observation | yes | `job_events`, polling, `JobsPage`, panels | **A** |
| Quality validation | partial | per-artifact checks (§12) | **B** |
| Error recovery | partial | retry/fallback/quota parking/recovery; no failure classification for orchestration | **B** |
| Result delivery | yes | result cards, assets, delivery records | **A** |

### 7.2 Is Smart Brain an orchestrator?

**No. It is a routing/planning layer plus a frontend-orchestrated pipeline.**
The real multi-step sequencing for `full_pipeline` and `asset_pack` lives in
`StudioChatPage.tsx` (React), not in Rust. Consequence: a plan cannot be resumed
after a restart, cannot be supervised, cannot enforce task ownership, and cannot be
inspected by another client. This is the single largest architectural distance
between the application and MASTER_VISION §6.

### 7.3 Selection policy vs MASTER_VISION §6.3

| Criterion | Reality |
|---|---|
| Capability fit | yes (`capabilities_for`, capability gating) |
| Hard constraints | partial (resource admission, offline flag, paid flag) |
| Expected quality vs art direction | **no** |
| Cost | only a boolean `paid` + `allow_paid`; no budgets or price basis |
| Availability/reliability | ordered by kind/rank; `routing.rs` scores evidence but is not the executor's selector |
| Latency | no |
| User preference/overrides | yes (`routing_preferences.rs` hard/soft, `smart_brain` validated override) |
| Explainability | **strong** — `RoutingDecision` carries candidates, selected, reason, evidence, `unsupported_reason`, `execution_route` |

### 7.4 Smart Brain image path (the most complete instance)

`route_creation_request` → `image_provider_for_route` (`creation_factory.rs:1134-1152`,
refuses non-image and unauthorized paid methods) → `create_image_generation_job` →
`create_image_from_smart_brain` → `services/smartBrainImage.ts` →
`SmartBrainImagePanel` (poll real status → `getImageGenerationResult` →
`getAssetPreview` → `approveImageAsset`). This is a genuine router→job→artifact→
approval loop, and it is the correct pattern to extend. Its **success path is
unverified live** (A1111 was closed during this audit; port 7860 CLOSED).

---

## 8. Agent Ecosystem

### 8.1 Role-by-role reality

| Role (MASTER_VISION §7.1) | Code | Executes real work? | Selected by an orchestrator? |
|---|---|---|---|
| Orchestrator | `smart_brain`, `model_strategy`, `creation_factory`, `agent` | routing only | n/a |
| Research | `research.rs` (DuckDuckGo HTML + page fetch) | yes (network) | no — invoked by chat |
| Concept/image | `image_generation`, `image_adapters`, `texture_providers` | yes | only via image panel / chat |
| 3D generation | `hunyuan_generation`, `model_registry` | yes | chat / Hunyuan page |
| Mesh processing | `blender`, `blender_adapter`, `model3d_processing` | yes | chat / review page |
| Material | `material_texture`, `rematerialize`, `texture_providers` | yes | Material Studio |
| Video | `video_generation`, `blender_video`, `video_validation` | yes | Video page / chat |
| Coding | `code_agent`, `code_workspace`, `command_exec` | yes | chat / Code Studio |
| Validation | `model3d_validation`, `evidence_*` | yes (pure checks) | called by pipeline |
| Delivery | `engine_delivery`, `asset_delivery`, `unity_scripts` | yes | review page |
| Memory | project DB, `chat_history`, `workspace_files` | records only | no |

**Verdict:** all eleven roles have real code; **none is an agent in the
coordination sense**. There is no task ownership, no hand-off record, no shared
scoped context object, no inter-stage refusal, and no per-step model/tool record
beyond job events. MASTER_VISION §7.2's six-point contract is **not implemented**.

### 8.2 What does exist that resembles coordination

- `runModel3d(plan, msgId, sourceAssetId)` chains image→3D inside one React call,
  and `hunyuan_generation.rs:244` refuses an unapproved generated image — a real
  inter-stage gate.
- `autopilot.rs` performs bounded self-maintenance (model refresh, engine heal, job
  recovery, self-fix) with per-task chips and opt-in engine updates.
- `batch_queue.rs` runs sequential prompts through the normal Hunyuan pipeline with
  a crash-safe manifest and pause/cancel at item boundaries.

These are useful substrates for the orchestrator, not substitutes for it.

---

## 9. Free-First, Paid-Optional and Offline

### 9.1 Free-first

`creation_factory::rank` orders `LocalAi (preferred) → Procedural → EngineNative →
LocalAi → FreeCloud → PaidCloud`, and `route` removes paid methods unless
`allow_paid` is set (`creation_factory.rs:284-320`). `model_strategy::plan` names
only providers whose evidence exists (key configured / engine present). This is real
free-first policy, not a slogan. Missing: quality-aware and cost-aware ranking; the
"cheapest method that meets the quality bar" rule cannot be evaluated because there
is no quality bar per method.

### 9.2 Paid authorization

| Path | Gate | Status |
|---|---|---|
| Chat/LLM automatic routing | `paid_fallback_approved` (default `false`), enforced in `chat_router.rs:1209`; surfaced as `paid_approved` in execution records | **A/B** |
| Factory method selection | `FactoryPolicy.allow_paid` default `false`; paid alternative reported, never selected | **A** |
| Image→3D paid route (`image_provider_for_route`) | refuses paid methods outright | **A** |
| Paid texture (Meshy) | migration `029_paid_task_lifecycle.sql` records `requested/accepted/unknown/rejected`, never auto-resubmits an ambiguous submission | **A** (no consent dialog found; consent is configuration-level) |
| Unified consent UI with cost display and per-task audit | **not found** | **D** |

No path was found where a **free provider failure silently escalates to paid**. The
image 429 failover goes the other way (cloud → local), documented in
`docs/notes/failover-executor-contract.md` and guarded by tests.

### 9.3 Offline

| Requirement | Reality | Status |
|---|---|---|
| Cheap cached connectivity probe | `connectivity.rs`: 3 s probe, 60 s TTL, `None` = unknown treated as online | **A** |
| Local production continues offline | local engines do not need the network; verified by architecture, not by a live disconnect test | **B** |
| Network-only work marked blocked with reason | provider errors surface; no offline capability report | **B** |
| Transition-driven pause/resume | **not implemented** | **D** |
| Never duplicate on reconnect | paid submission states + recovery records prevent resubmission; general job resumption not tracked | **B** |
| Local LLM available | **Ollama :11434 CLOSED at audit time**; `llama_local.rs` sidecar exists | **C** |

**Answer to the mission's question:** offline mode today keeps the *application and
local engines* useful (image pipeline if A1111 is installed, Blender/Hunyuan work,
code editing, delivery). It does **not** provide an offline *brain* unless a local
LLM is installed and running, and it does not provide offline *planning continuity*.

### 9.4 Readiness vocabulary

`capability_registry.rs` is the strongest implementation: six statuses
(`Verified/Discovered/ConfigurationDependent/Unavailable/Unsupported/Unknown`), seven
requirement facts with tri-state satisfaction, and an explicit rule that *"readiness
never implies verification"*. `routing.rs` adds a separate eight-rung evidence
ladder. Neither is used by `creation_factory`'s A1111 method, which uses a TCP probe.
So the §5.4 ladder exists **in modules**, not **as a product-wide contract**.

---

## 10. Providers and Model Ecosystem

### 10.1 Registry reality

- `providers.rs` (2,492 L, 30 tests): capability enum, manifest schema v1,
  compatibility matrix vs `HardwareSnapshot`, health states, license/permission
  validation, selection and diagnostic validation.
- Real providers are registered through **bypass helpers**
  (`register_core_local_http`, `register_core_local_cli`, `register_remote_api`;
  `providers.rs:507-524`, `lib.rs:4558`) because `ProviderManifest::validate()`
  rejects `enabled && execution_mode != InternalMock` (`providers.rs:173-175`).
  **The historical inconsistency is still present and unchanged** (B-04).
- `capability_registry.rs` (1,454 L) separates supported / implemented / configured /
  present / available / resourced, with `EvidenceSource` naming the single source of
  each claim and `SuccessfulJob` as the only route to `Verified`.
- `model_registry.rs` (1,574 L) builds provider model inventories — e.g.
  `a1111_inventory` from `/sdapi/v1/sd-models` reporting `partial` when the pinned
  checkpoint is missing.
- `ecosystem.rs` (3,123 L) catalogs 24 chat providers plus media models with an
  explicit "cataloged, never routed" rule.

### 10.2 Gaps

1. **The A1111 router does not use the inventory.** `creation_factory::available_methods`
   marks `local.a1111` ready on a TCP connect (`gpu_guard::a1111_listening`), so an API
   with the wrong checkpoint is "ready" and fails later at job validation. Confirmed
   by source; MASTER_VISION §5.4 documents it as a known gap. → **B-03**.
2. **No cost/limit metadata feeding selection.** Quota windows exist and are enforced
   by parking, but neither `model_strategy` nor `creation_factory` reads them when
   ranking.
3. **Per-task execution record is incomplete.** `routing_feedback::DecisionSummary`
   stores candidate identities, reasons and freshness flags — but not requirements,
   provider facts, scores, latency or cost (`offline_replay.rs:1-30` states this
   explicitly). The mission's "intent, chosen model, reason, fallback chain, latency,
   cost in one queryable record" is therefore **partial**.
4. **Provider health is a stored state refreshed on demand**, not continuous, and is
   not per-capability.
5. **Secrets.** API keys live in `llm_config.json` written verbatim by
   `write_config_file` (`llm.rs:1795-1801`) under the app config dir. No keychain
   integration and no field encryption were found. The secret *scan* gate passes, and
   keys are never logged (several sanitizers exist: `probe_error.rs` redacts secrets
   and query strings), but at-rest protection is filesystem-only. → **B-06**.

---

## 11. Universal Asset Factory

### 11.1 Pipeline stage-by-stage

| # | Stage (MASTER_VISION §9.3) | Implementation | Status | Evidence level |
|---|---|---|---|---|
| 1 | Understand asset + gameplay role | `agent.rs` intent/quality extraction; `creation_factory::classify` categories | **B** | L2 |
| 2 | Interpret art direction / scale / era / engine | prompt construction + presets; no structured style brief | **B** | L1 |
| 3 | Concept/reference image | `image_generation.rs` + A1111 / Gemini | **A** (L2 + prior live runs) | L2/L4 |
| 4 | Evaluate concept (composition gate) | `ImageIntent::requires_composition_gate()` (`image_generation.rs:303`), applied in `jobs.rs:3548` | **A** | L2 |
| 5 | Geometry (image→3D) | `hunyuan_generation.rs` (2,160 L), approval-gated source | **A** | L2/L4-historical |
| 6 | Clean/optimize geometry | `blender.rs`, `blender_adapter.rs`, `nexora_mesh_processor.py` | **A** | L2/L4 |
| 7 | Materials / PBR / textures | `material_texture.rs` (3,078 L), `texture_providers.rs`, `rematerialize.rs` | **A** | L2 |
| 8 | UV handling | processor inspects/applies; additive texture workflow | **B** | L1/L2 |
| 9 | LODs | `ProcessingReport.lod0/1/2_triangles`; LOD files in `Model3dProcessingResult` | **A** | L2 |
| 10 | Collision prep | `collision_generated`, `collision_triangles` in report; Unity deployer writes collider | **A** | L2 |
| 11 | Validation | `model3d_validation.rs` (1,121 L) | **A** | L2 |
| 12 | Review with provenance | `Model3dReviewPage`, `asset_provenance`, `Model3dViewer` | **A** | L2/L4 |
| 13 | Engine-ready delivery | `asset_delivery.rs` (Unity), `engine_delivery.rs` | **A** (Unity) | L2 |

**Chain verdict:** every stage exists and is individually tested. The **complete chain
from one prompt** exists in `StudioChatPage` for `full_pipeline`, but its live
completion is not verified in this audit, and it auto-approves (F-1). So the factory
is **B** as a product workflow, **A** as a set of stages.

### 11.2 Category coverage

`creation_factory::concrete_category` recognises props, furniture, modular
architecture, vegetation and rock; `capabilities_for` maps image, video, material,
terrain, building, character, vehicle and unknown to capability sets
(`creation_factory.rs:255-272`). Character, creature, weapon, equipment and vehicle
have capability routing but **no category-specific prompt/settings logic** — they rely
on the generic image/3D path. Terrain and vegetation have procedural kinds. So:

- **Procedural + AI coexistence:** yes — both are `FactoryMethod`s and the router
  prefers local AI, then procedural (`rank`, `:276-290`).
- **Universal category quality:** not demonstrated per category. There is no
  per-category acceptance test or art-direction brief.

### 11.3 Procedural vs AI

The procedural path (Blender scripts, `nexora.procedural.asset`,
`nexora.procedural.material`, `nexora.blender.mesh`) is real and free. The AI path is
real where engines exist. The router's honest fallback text ("the free procedural
'…' generator creates a stylized stand-in for this category") is exactly the right
behaviour. **No placeholder was found being presented as a production AI asset.**

---

## 12. AAA Quality and QA

### 12.1 What exists (and is genuinely enforced)

| Dimension | Mechanism | Strength |
|---|---|---|
| GLB container/structure | `model3d_validation.rs`: GLB/glTF parse, accessor/layout limits, animation count, texture refs, 256 MiB cap | strong structural gate |
| Geometry statistics | `nexora_mesh_processor.py` → `ProcessingReport` (vertices/faces/triangles before/after, duplicates, degenerate faces, loose geometry, tiny components) | measured, not asserted |
| Normals / transforms / scale | `normals_recalculated`, `transforms_normalized`, `scale_normalized`, `orientation_normalized` | real repair + record |
| LODs / collision | `lod0/1/2_triangles`, `collision_generated`, `collision_triangles` | present |
| PBR upgrade | `pbr_stats` (normal/roughness maps, AO bake, metallic clamping) | present |
| Quality score | `calculate_quality_score(report, …)` in the mesh processor; `quality_score`, `quality_rating`, `category_confidence` in `ProcessingReport`; regression test `scripts/test_mesh_processor_score.py` | **a per-artifact numeric score exists** |
| Image composition | `requires_composition_gate` for 3D-source intent; automatic re-roll recorded in `job_events` (`"quality gate re-rolled the output"`, `image_generation.rs:3517`) | real, narrow |
| Video | `video_validation.rs`: MP4 box walk, track/sample tables, dimensions, fps, duration, frame count, codec | metadata-level only |
| Delivery quality gate | refuses an approved asset whose processing report is missing (`asset_delivery.rs:1464-1483`) | strong |
| Evidence modules | `calibration/cost/latency/retry_evidence`, `evidence_inspection`, `evidence_integrity` | honest, read-only |

### 12.2 What is missing

1. **No unified quality record.** The mesh processor writes a score into its job
   report; images and video have no equivalent artifact-level record. A user cannot
   ask "show me the quality report for this asset" across types.
2. **No topology/UV quality assessment.** No manifold/ngon/UV-overlap/stretch checks
   were found; LOD ratios are recorded, not evaluated against a target.
3. **No bounded repair loop.** The Blender pass repairs inside one run; the image gate
   re-rolls once. There is no generic "inspect → repair → re-inspect → report"
   controller with an attempt budget.
4. **No art-direction adaptation.** Quality is judged structurally, not against the
   requested style.
5. **Video quality is container-level.** No frame consistency, artifact, lighting or
   composition analysis.
6. **Code quality** relies on the code agent's syntax check + whatever command the
   model chooses to run; no automatic test selection or coverage gate.

### 12.3 Honest assessment

**NEXORA has real quality *checks*, not yet a quality *system*.** It does not label
outputs "AAA-ready" on generation success — the risk here is under-claiming, not
over-claiming. Against MASTER_VISION §10.4 steps 3–6, steps 3 and 4 exist per
artifact type; step 5 (report what could not be checked) exists only inside
`ProcessingReport.warnings/errors`; step 6 is honoured in the UI wording.

Status: **B**. Criteria defined ✔ · automated inspection ✔ (typed) · measurable
acceptance ✔ (partial) · defect detection ✔ (partial) · safe auto-correction ✔
(processor only) · post-correction verification ✔ (processor) · honest reporting ✔.

---

## 13. Automatic Execution and Approvals

### 13.1 Automation that exists

| Routine step | Automatic today? |
|---|---|
| Intent classification | yes (`agent.rs` / `smart_brain`) |
| Model/tool selection | yes, ordered by rules |
| Job creation, claim, retry, quota parking | yes |
| Blender cleanup / optimization / LOD / PBR | yes, inside the processing job |
| Composition re-roll | yes, once |
| Failure retry within attempt budget | yes |
| Model catalogue refresh, engine heal, job recovery, self-fix | yes (`autopilot`, opt-in for engine updates) |
| Multi-step sequencing (image→3D→approve) | yes, **in the React component** |
| Delivery | no — explicit user action (correct) |

### 13.2 Backend enforcement (verify frontend AND backend)

| Protection | Backend | Frontend |
|---|---|---|
| Image approval before 3D | **yes** — `hunyuan_generation.rs:244,382` SQL requires an `approved` row for generated images; test `generated_image_needs_approval_before_handoff` (`:1312`) | **weakened** — UI creates the approval itself (see 13.3) |
| Final 3D approval before deployment | **yes** — `asset_delivery.rs:1455-1458`, `engine_delivery.rs:594-600`, `record_delivery` re-reads `asset_approvals` | mostly yes; `runAssetPack` auto-approves the 3D asset (`:2936`) |
| Paid usage authorization | yes (`allow_paid`, `paid_fallback_approved`, paid task lifecycle) | yes for chat; no per-action consent dialog |
| Destructive/high-impact changes | yes — command approval prompt, checkpoint rollback confirmation (`CodeStudioPage.tsx:38-46`), `.bak` on replace | yes |
| Overwrite protection | yes — engine delivery writes temp then renames, keeps timestamped `.bak`, generated unique names on collision; asset masters separate from outputs | yes |

### 13.3 F-1 in detail (the important one)

```ts
// StudioChatPage.tsx:2907-2936  (intent: asset_pack)
const { assetId: imageAssetId } = await runImage(plan, msgId, holder);
await approveImageAsset(imageAssetId, holder.jobId ?? null);   // ← no user decision
…
const { assetId: assetId3d, processingJobId } = await runModel3d(plan, msgId, imageAssetId);
…
await approveModel3dAsset({ assetId: assetId3d, processingJobId }); // ← no user decision
```

```ts
// StudioChatPage.tsx:3487-3490  (intent: full_pipeline)
const concept = await runImage({ ...plan, count: 1, quality: "high" }, msgId, {});
await approveImageAsset(concept.assetId, null);                // ← no user decision
const { assetId, processingJobId } = await runModel3d(plan, msgId, concept.assetId);
```

Why this matters even though the backend gate passes:

1. The approval **audit record cannot distinguish** a human decision from a
   pipeline decision — `approve_image_asset` writes `approved_by` from the caller
   (`jobs.rs:5674-5740`), and the autonomous caller passes no reviewer identity.
2. MASTER_VISION §11.2.1 requires image approval *before handoff*; here approval is
   manufactured *to enable* handoff. The ordering is inverted.
3. §20.3 explicitly forbids "an approval flag the UI can set directly".
4. `handleEscalateTo3d` (`:3784-3810`) also calls `approveImageAsset`, but there the
   call is the direct result of the user pressing "Continue to 3D", so it is
   defensible as click-consent. `handleApproveImage` (`:3768`) is a genuine review.

**This is a product-policy decision, not a bug to patch blindly.** Either the
"autonomous pack" must become an explicit opt-in with a recorded authorization
(e.g. `approved_by = "user:pack-consent"` plus a policy flag), or those flows must
pause at a real review card. This audit does not choose for the product; it records
that the current state contradicts MASTER_VISION and that the audit trail cannot tell
the two apart.

---

## 14. Coding and Game Development Factory

### 14.1 Verified capabilities

| Requirement | Status | Evidence |
|---|---|---|
| Read/plan/write/finalize tool loop | **A** | `code_agent.rs:1-30`; 69 tests; `MAX_STEPS=8` |
| Sandboxed writes | **A** | canonicalize + prefix check (`:782-800`), `..` rejected pre-canonicalization, extension whitelist in `workspace_files`, 512 KiB cap; tests `resolve_under_rejects_traversal` (`:3088`) |
| Read-only default, explicit edit opt-in | **A** | module doc rule 7 |
| Command execution | **A** | `run_command` intent, policy + interactive approval (`:697-760`, `:1335`), tests for allow-once and deny (`:2841`, `:2864`) |
| Audit trail | **A** | `code_agent_runs/steps/checks/file_writes` |
| Provider fallback so a quota hit does not kill a run | **A** | `llm.rs` fallback chain + `paid_fallback_approved` gate |
| Syntax feedback loop | **A** | failed check fed back to the model |
| Code Studio docked in Dashboard | **A** | `workspaces.ts` (`code-studio` hidden), `CodeStudioPage` |
| Automatic test selection for a change | **D** | no test-impact analysis; model chooses commands |
| Diff presentation | **B** | code cards + editor; no unified inline diff with build/test output |
| End-to-end real task verified in this audit | **C** | unit/e2e scripts exist; not executed (no e2e run, no `*.spec.ts` in `tests/`) |
| Task-level planning owned by orchestrator | **D** | `agent.rs` plan is per-run, not scheduled |

### 14.2 Can NEXORA complete a real coding task end to end?

**Yes, with a human in the loop, within a project sandbox** — this is the most mature
autonomous capability in the product. What it cannot yet do is accept a multi-task
goal, plan dependencies, choose the right checks per change, and report a verified
result without the model deciding what to run.

### 14.3 Safety notes

The module doc is unusually honest: the boundary "is not an OS sandbox and does not
stop a hostile local process racing filesystem operations or secrets embedded in
source" (`code_agent.rs:29-30`). That honesty should be preserved in user-facing
copy (MASTER_VISION §4.1).

---

## 15. Video Production

| Requirement | Status | Evidence |
|---|---|---|
| Blender turntable/camera render with real MP4 | **A** | `blender_video.rs`; `nexora.blender.video` in `creation_factory`; live-verified real clip earlier in this branch (MASTER_VISION §13.3, HANDOFF) |
| ComfyUI video (Wan) | **A/B** | `video_generation.rs` (3,012 L, tests), `comfy_progress.rs`; not live in this audit (port 8188 closed) |
| Resolution/FPS/duration/frame cap | **A** | render plan + `blender_video_options`; Jobs page shows width/height/fps/frames/duration/stage (`JobsPage.tsx:628-645`) |
| FFmpeg encode | **A** | `find_ffmpeg()` gates the method's readiness |
| Job persistence and details | **A** | `blender.video` job type + details row |
| Failure handling | **A** | job error codes; "no output path is a failure" enforced by validation |
| Playback | **B** | `<video>`/`AssetVideoPreview` in job detail and engine preview, **not inline in the conversation** |
| Video validation | **A** | `video_validation.rs` (692 L) container/track/sample checks |
| Inline Dashboard playback | **D** | confirmed absent from `StudioChatPage` |
| Shot-list / cinematic planning / assembly | **D** | none |
| Quality review beyond container metadata | **D** | none |

Status: **B** as a unified workflow, **A** as a renderer. No defect was found in the
Blender video path; it was not reopened or re-verified live because this audit does
not launch renders.

---

## 16. Engine Integration

| Engine | Detection | Export/prepare | Delivery | Post-import verification | Live test in real engine | Status |
|---|---|---|---|---|---|---|
| **Unity** | `detect_engine_project` (Assets/ + ProjectSettings/ markers) | GLB + `.meta` + prefab + LODs + collider, FBX twin | `asset_delivery.rs` atomic copy, manifest, checksums, idempotent | `verify_engine_delivery`; `.meta` evidence; UPM package prototype | Prior verified delivery records exist; not repeated here | **A** |
| **Unreal** | `.uproject` marker | FBX into `Content/` (glTF not native) | `engine_delivery` copy with `.bak`/atomic rename | Engine evidence would be `.uasset`; not produced | **No** | **C** |
| **Godot** | project marker | GLB into project folder (glTF native) | same model | `.import` evidence not produced | **No** | **C** |
| **Blender** | `.blend` context | GLB beside project | copy | Blender importer | **No** | **C** |
| **Generic** | user-chosen folder | plain export | copy | none | **No** | **C** |

Unit tests exist for the non-Unity paths — `unreal_refuses_a_glb_without_an_fbx_twin`
(`engine_delivery.rs:863`) and `a_godot_delivery_writes_the_glb_inside_the_project`
(`:882`) — so the adapters are **not stubs**. But MASTER_VISION §19.2 calls
Godot/Unreal "not verified integrations", and this audit agrees: **no real engine
project was imported and inspected**. Treat them as implemented-but-unverified, not
as supported features. Exchange formats beyond GLB/FBX (USDZ) are absent.

---

## 17. Resource Intelligence

| Signal / behaviour | Implementation | Status |
|---|---|---|
| CPU/GPU/RAM/disk snapshot | `hardware.rs` (1,029 L), CIM + NVIDIA-SMI, 60 s cache, typed `Confidence` | **A** |
| VRAM total/free | `GpuSnapshot` with source + confidence | **A** |
| Commit/pagefile awareness | `resource_guard::MemoryStatus` (commit used/limit/available) | **A** |
| Preflight refusal with named shortfall | `resource_guard::preflight` (343 L), does not kill processes | **A** |
| Admission evidence record | `job_admission.rs` (739 L), bounded, explicitly not a measurement | **A** |
| Pressure/queue estimates | `resource_pressure.rs` (2,209 L), `Admission`, `JobScale` | **A** |
| GPU arbitration | `gpu_guard.rs`: parks A1111 while ComfyUI runs, 90 s minimum restart gap | **B** (pair only) |
| Hunyuan VRAM preflight | `jobs::hunyuan_vram_preflight` | **A** |
| Demand-start / idle shutdown | `runtime_manager`, `startup_policy`, `provider_orchestrator` (serial startup) | **A** |
| Whole-machine VRAM budget across all providers | none | **D** |
| Explainable "queued for resources" job state | admission records + Providers page; not a job status | **B** |
| Cancellation observed, not assumed | `request_cancellation` + `legal_transition` | **A** |

This machine (historical: i7-11800H, 16 GB RAM, RTX 3050 Laptop 4 GB VRAM) is
respected by design: `A1111_DEMAND.commit_mib = 18 GiB` with a named refusal rather
than a crash. That is exactly MASTER_VISION §17's intent. **Do not weaken these
guards for automation.**

---

## 18. Database, Job Lifecycle and Reliability

### 18.1 Schema

31 migrations, per-project SQLite with WAL. Core tables: `assets`,
`asset_provenance`, `asset_approvals`, `jobs`, `job_events`, `provider_quota_windows`,
`code_agent_runs/steps/checks/file_writes`, `unity_deliveries`, `unity_project_targets`,
`material_texture_jobs`, `model`, `schema_version`. Migrations are additive and
versioned; `029_paid_task_lifecycle.sql` documents each added column's semantics in
comments (a good convention worth keeping).

### 18.2 Lifecycle

```
legal_transition (jobs.rs:388-405):
  queued→running | queued→cancelled
  running→queued (requeue) | running→completed | running→failed | running→cancelled
  failed→queued
```

`transition()` (`:426`) refuses an illegal move, updates the row only if the current
status matches (compare-and-set), clears `owner_token`, and appends a `job_events`
row in the same transaction. This is a correct, auditable state machine and it is
used by every generator.

### 18.3 Persisted-state vs filesystem consistency

| Risk | Reality |
|---|---|
| Approved asset whose master file is gone | caught at delivery: `approved master file is missing from disk` (`engine_delivery.rs:641-644`) |
| Approved asset without processing report | caught (`asset_delivery.rs:1464-1483`) |
| Orphan job rows | `maintenance`, `recover`, `autopilot` job recovery; batch manifest reload marks paused |
| Half-written delivery | temp file + rename; `.bak` retained |
| Paid submission ambiguity | `submission_state=unknown`, never auto-resubmitted (migration 029) |
| Quota park expiry | deterministic windows, `QUOTA_PARK_HORIZON_MS`, max 40 parks |
| DB writes during crash | WAL + transactions |

**Residual risks:** no schema-level foreign key from `job_events` to a surviving
job after retention pruning (migration 015 rebuilds `asset_approvals`); no periodic
integrity sweep comparing `assets.managed_master_path` across the whole project
(only at delivery time); no orphan *asset* detector found (only orphan jobs).

### 18.4 Data-consistency verdict

**A** for the job state machine and delivery gates. **B** for project-wide integrity
sweeps. No inconsistent persisted state was *observed*, but no sweep proves absence.

---

## 19. Security and Reliability

### 19.1 Confirmed protections

| Control | Evidence |
|---|---|
| Minimal Tauri capability set | `src-tauri/capabilities/default.json`: core default + dialog open + events + one sidecar (`llama-server`) only |
| CSP | `tauri.conf.json:29` restricts script-src to self; connect-src to self/ipc/loopback |
| Path traversal defence | canonicalize + prefix checks in code agent, engine delivery, asset delivery, workspace files; tests for Windows junction escapes (`workspace_files::tests::rejects_windows_junction_ancestors`) |
| Atomic writes/copies | temp + rename; `.bak` retention |
| Project-root confinement | code agent write gate; engine delivery resolves inside project root |
| Secret scanning | `npm run secrets:check` — **ran clean, 466 files** |
| Secret redaction in errors | `probe_error.rs` sanitizes endpoints and details; tests |
| Command execution | approval prompt with allow-once/always/deny; `command_exec` policy |
| Paid gating | §9.2 |
| Destructive rollback confirmation | `CodeStudioPage.checkpointRestorePrompt` names the checkpoint and what is lost |
| No credential in UI/log | keys never rendered; adapters report `credentialConfigured` boolean only |

### 19.2 Confirmed weaknesses (not exploited, not fixed)

1. **Plaintext key file.** `llm_config.json` is written verbatim
   (`llm.rs:1795-1801`). OS keychain (DPAPI/Credential Manager) integration absent.
   Threat model: another process or user with access to the profile. Severity:
   **medium**; hardening, not a remote vulnerability.
2. **Frontend-held orchestration authority.** Any code running in the webview can call
   `approve_*` (the commands are intentionally callable); F-1 shows the product itself
   uses that to auto-approve. Backend cannot distinguish a review from a bulk action
   because the command has no consent token. Severity: **high** (governance).
3. **`approved_by` is caller-supplied** with no verification of user presence
   (`jobs.rs:5674+`).
4. **No rate/size limit on some IPC payloads** beyond per-module caps (write 512 KiB,
   model 256 MiB, video 256 MiB) — adequate but not systematic.
5. **Suspected, not confirmed:** a hostile local process racing filesystem operations
   during code-agent writes (explicitly acknowledged in `code_agent.rs:29-30`).

### 19.3 Reliability

Long operations are jobs with owners and terminal outcomes; cancellation is
requested and observed; recovery exists at startup and via autopilot; partial
artifacts are never promoted (approval requires a processing job + report). Logs are
exportable and `diagnostics.rs` surfaces chat-failure and engine-recovery logs.

---

## 20. Testing and Verification

### 20.1 Executed in this audit

| Check | Command | Result | Level |
|---|---|---|---|
| TypeScript | `npx tsc --noEmit` | **exit 0** | L2 (static) |
| Frontend | `npx vitest run --configLoader runner` | **63 files / 750 tests passed**, 9.84 s | L2 |
| Rust | `npm run test:rust` | **1577 passed / 1 failed / 5 ignored**, 76.28 s, exit 101 | L2 |
| Failing test isolated | `python scripts/fix_test_manifest.py --run -- --lib blender_adapter::tests::a_pass_that_outlives_its_deadline_is_killed` | **1 passed** (0.52 s) | L2 |
| Secrets | `npm run secrets:check` | ok, 466 files | L1/L2 |
| Loopback probes | `/dev/tcp` on 7860, 11434, 8188 | all closed | runtime |
| Git baseline | read-only git | see §3 | — |

### 20.2 Coverage shape (module test counts, Rust)

`jobs.rs` 114 · `image_generation.rs` 68 · `code_agent.rs` 69 · `routing.rs` 49 ·
`smart_brain.rs` 31 · `providers.rs` 30 · `creation_factory.rs` 20 ·
`engine_delivery.rs` 14 · `model3d_validation.rs` 5 · `video_validation.rs` 4.
Frontend: `StudioChatPage.test.ts` 99 tests, `routing.test.ts` 2,092 lines,
`StudioChatPage.assetActions.test.tsx` 15.

### 20.3 The one failure — diagnosed, not hidden

```
blender_adapter::tests::a_pass_that_outlives_its_deadline_is_killed
panicked at src\blender_adapter.rs:818:
the wait must end at its deadline, took 2.6934713s
```

It passes in isolation. Cause: a wall-clock deadline assertion executed while the
full suite saturates the machine (this audit also ran a parallel Vitest pass and a
git scan). **Classification: non-deterministic timing assertion (test-suite
reliability defect), not a product defect.** It does mean "the Rust suite is green"
is not a statement one can currently make without qualification. Do not "fix" it by
loosening the assertion without measuring the wait; prefer a monotonic-clock bound
with an explicit tolerance or a larger budget under load.

### 20.4 Evidence-level assessment per capability

| Capability | Highest level | Note |
|---|---|---|
| Job state machine | L2 | 114 tests, include legal/illegal transitions |
| Image generation (A1111) | L4-historical | not re-executed; A1111 closed |
| Smart Brain image panel | L3 | blocker path live-verified (`63f9d21`); success path not |
| 3D chain (Hunyuan→Blender→GLB) | L4-historical | modules + tests; not re-run |
| Blender video | L4 | prior live render in this branch |
| Unity delivery | L4-historical | delivery records exist; not repeated |
| Godot/Unreal delivery | L2 | unit tests only |
| Code agent | L3 | command execution tested with scripted approvals; no live app run |
| Dashboard end-to-end | L3 | component tests; not clicked through |
| Full prompt→approved→delivered | **L3** | no complete L5 run in this audit |

### 20.5 Test-infrastructure gaps

- No `*.spec.ts` files under `tests/`; Playwright config points at a `visual`
  directory (visual audit scripts are untracked). `npm run test:e2e` runs
  `scripts/e2e/run.mjs` — present but not executed here (it requires the app/build).
- No accessibility automation, no performance budgets, no provider-contract tests
  against live services (by design, to stay offline).
- Rust suite is load-sensitive (§20.3).
- README's "117 tests / 264 tests" figures are **stale** (actual: 750 / 1,583).

---

## 21. Navigation and UX

### 21.1 Route map and classification

15 workspaces, 13 public aliases, all resolving to one implementation
(`workspaces.ts:1-33`). Classification per mission §10:

| Class | Workspaces |
|---|---|
| **Essential primary experience** | `studio-chat` (Dashboard) |
| **Essential library** | `assets` |
| **Contextual capability** | `image-generator`, `video-generator`, `material-studio`, `code-studio` (docked), `hunyuan-generator` (duplicate 3D entry) |
| **Incomplete experience** | `model3d-review` (hidden; required for 3D approval + delivery) |
| **Developer-only tool** | `jobs`, `providers`, `diagnostics`, `llm-settings`, `settings`, `projects`, `model3d-generator` |

### 21.2 Usability findings

1. **The Dashboard is genuinely the primary surface** — a user can prompt for an
   image, video, 3D asset, full pipeline, asset pack or code change without choosing
   a studio. This satisfies the hardest part of MASTER_VISION §8.1.
2. **The review/delivery step breaks the single-surface promise.** A produced 3D asset
   must be reviewed and delivered on `model3d-review`, which is `visibleInSidebar:
   false`. It is reachable from result cards, but the *interactive viewer* and the
   *engine target picker* live only there. This is the most consequential UX gap.
3. **Two 3D entry points** (`hunyuan-generator` in the sidebar and Dashboard 3D
   intent) do the same thing with different code paths
   (`HunyuanGeneratorPage.tsx` 2,490 L vs `runModel3d` in the Dashboard). Confusion
   risk, duplication risk; consolidation must not delete either until the Dashboard
   path reaches parity.
4. **Advanced controls are studio-bound.** Seeds, checkpoints, engine targets and
   provider overrides are on dedicated pages, not disclosed contextually.
5. **No dead control was found** in the source: disabled states carry reasons (e.g.
   `canSubmitSmartBrainImage`), and `StudioOperationsPanel` refuses to render invented
   state. Not verified by clicking.
6. **Accessibility is unverified.** Semantic roles and live regions were not audited;
   no a11y test exists. Design system (`.studio-panel`, chips, banners) is consistent
   in CSS usage but was not visually reviewed.

### 21.3 Navigation verdict

**B.** Unified intent, fragmented execution surfaces. The route to "one unified
production experience without losing functionality" is additive: mount the existing
`Model3dViewer`, `AssetVideoPreview`, `JobsPage` detail sections and delivery picker as
contextual panels inside the conversation, keeping the standalone routes as deep
links (MASTER_VISION §8.3).

---

## 22. Requirement-by-Requirement Gap Matrix

Status letters: **A** verified · **B** partial · **C** unverified · **D** missing ·
**E** broken/blocked · **F** future. Priorities: **P0** security/data/correctness/
architecture blocker · **P1** core vision · **P2** integration/quality/usability ·
**P3** advanced. "Deps" lists requirement IDs that must land first.

### 22.1 Policy, providers, offline (MASTER_VISION §5, §15)

| ID | Requirement | Current implementation | Status | Evidence | Missing work | Deps | Pri |
|---|---|---|---|---|---|---|---|
| R-01 | Free/local methods preferred online | `creation_factory::rank` tiers local→procedural→native→free cloud→paid; `model_strategy::plan` orders local fallback | **B** | `creation_factory.rs:276-320`; `model_strategy.rs` | Quality- and cost-aware ranking; live quota/latency in the order | R-10 | P1 |
| R-02 | Explicit paid authorization before spend | `paid_fallback_approved` gate; `FactoryPolicy.allow_paid` default false; paid task lifecycle states | **B** | `chat_router.rs:1209`; `llm.rs:305`; migration 029 | Per-action consent record with cost basis + budget; unify across image/texture/chat | R-23 | P1 |
| R-03 | Free failure never silently escalates to paid | Failover chain is cloud→local; factory refuses paid unless authorized | **A** | `docs/notes/failover-executor-contract.md`; `image_provider_for_route` | Keep as invariant; add regression test at orchestrator level | — | P1 |
| R-04 | Offline local production remains useful | Local engines independent of network; Blender/Hunyuan/code/delivery work offline | **B** | `connectivity.rs`; module inventory | Offline capability report; local LLM installed+running for offline brain | R-12, R-05 | P1 |
| R-05 | Connectivity transitions pause/resume without duplicates | Cached probe only; no transition handling | **D** | `connectivity.rs:1-25` | Transition detector, pause/resume policy, duplicate guard, job event record | R-65 | P2 |
| R-06 | Five-rung readiness vocabulary product-wide | `capability_registry` (6 statuses) + `routing` ladder + `engine_state` (7) + `HealthState` (5) | **B** | `capability_registry.rs:44-62`; `engine_state.rs:1-25` | One mapping table used by every surface; delete divergent vocabularies | R-17 | P1 |
| R-07 | Provider manifest registry with capabilities/licence/permissions | Full schema v1 + compatibility matrix + validation | **A** | `providers.rs:140-260`; 30 tests | — | — | P2 |
| R-08 | Per-provider health and operational evidence | Stored `HealthState`, refreshed on demand; `SuccessfulJob` evidence in capability registry | **B** | `providers.rs`; `capability_registry` | Continuous/per-capability health; last-failure + latency in one view | R-23 | P2 |
| R-09 | Model catalogue from the provider | A1111 `/sdapi/v1/sd-models`, OpenRouter, Ollama tags, Gemini list | **B** | `model_registry.rs`; `ecosystem.rs` | Router must consume `a1111_inventory` instead of TCP probe | R-17 | P2 |
| R-10 | Cost/limit metadata drives selection | Quota parking enforced; no pricing in planner | **D** | `model_strategy.rs`; `provider_quota_windows` | Cost model + limits in candidate score, shown before paid use | R-02 | P2 |
| R-11 | Same-attempt 429 failover to local | `FailoverCommandExecutor`, guarded by contract note + tests | **A** | `docs/notes/failover-executor-contract.md`; `image_generation.rs` | — | — | P2 |
| R-12 | Credentials stored securely | Plaintext `llm_config.json`; no keychain | **C** | `llm.rs:1795-1801` | OS keychain/DPAPI; migrate existing file; never re-print keys | — | P1 |
| R-13 | Manifest validation consistent with real registration | `validate()` rejects enabled non-mock; bypass helpers used | **E** | `providers.rs:173-175,507-524`; `lib.rs:4558` | Decide semantics (real providers are not "mock"); remove bypass or document as schema rule | R-07 | P2 |

### 22.2 Smart Brain and agents (MASTER_VISION §6, §7)

| ID | Requirement | Current implementation | Status | Evidence | Missing work | Deps | Pri |
|---|---|---|---|---|---|---|---|
| R-14 | Understand intent in the user's language | Keyword classifier (EN, whole-word) + LLM intent classifier (8 intents) with heuristic fallback | **B** | `smart_brain.rs:49-140`; `agent.rs:1-25` | Non-English classification; unify the two classifiers | R-18 | P1 |
| R-15 | Project context retrieved per request | Chat history, file listing, current project; no project brief | **B** | `chat_history.rs`, `workspace_files.rs` | Project brief object (style, canon, targets, constraints) consulted by planning | R-24 | P1 |
| R-16 | Dependency-aware plan with artifacts between steps | Fixed templates in React; no DAG | **D** | `StudioChatPage.tsx:2907-2990` | Backend plan model: steps, inputs/outputs, validation, retry budget | R-18, R-15 | P1 |
| R-17 | Explainable per-step model/tool selection | `RoutingDecision` (candidates, selected, reason, evidence, blocker); `routing.rs` score breakdown | **B** | `smart_brain.rs:16-45`; `routing.rs:1-35` | One selector, live evidence, executed by the same component that decides | R-18 | P1 |
| R-18 | One orchestration authority | Four decision layers + React sequencing | **E** | §1.2 F-2; §4.4 | Designate canonical router; make others producers of facts or views; move sequencing into Rust | — | **P0** |
| R-19 | Agent assignment, single ownership, recorded hand-offs | None | **D** | no ownership field in jobs/plans | Task ownership + hand-off events + contention serialization | R-16 | P1 |
| R-20 | Validation between stages (downstream refuses bad input) | Image→3D approval SQL; delivery re-check; GLB validation before review | **B** | `hunyuan_generation.rs:244`; `asset_delivery.rs:1455` | General contract: each stage declares accepted artifact state | R-19 | P1 |
| R-21 | Execution and observation recorded | `jobs` + `job_events`; UI reads real status | **A** | `jobs.rs:426-470` | — | — | P2 |
| R-22 | Failure diagnosis and bounded safe recovery | `FailureMode`, retry bounds, quota parking, recovery, autopilot | **B** | `jobs.rs`; `autopilot.rs` | Failure classification for plans; recovery that preserves plan position | R-16 | P1 |
| R-23 | Single per-task execution record (intent, method, reason, fallback, latency, cost) | `DecisionSummary` partial; routing scores not persisted | **B** | `offline_replay.rs:1-30`; `routing_feedback.rs` | Persist scores, latency, cost, fallback chain; query API | R-08 | P2 |
| R-24 | Durable project memory | Per-project DB, chat history, asset index | **B** | §16 of MASTER_VISION; `project.rs` | Brief assembled per request; correctable facts | R-15 | P2 |
| R-25 | Memory is correctable by the user | Not implemented | **D** | — | Editable facts with provenance; correction sticks | R-24 | P3 |

### 22.3 Dashboard and UX (MASTER_VISION §8, §21)

| ID | Requirement | Current implementation | Status | Evidence | Missing work | Deps | Pri |
|---|---|---|---|---|---|---|---|
| R-26 | One central prompt for ordinary work | `StudioChatPage` dispatches image/video/3D/code/pipelines | **A** | `StudioChatPage.tsx:3421-3620`; `workspaces.ts` | — | — | P1 |
| R-27 | Inline real image preview | `<img src={card.previewUrl}>` from `getAssetPreview` | **A** | `StudioChatPage.tsx:4184,2527` | — | — | P2 |
| R-28 | Inline interactive 3D preview | Viewer only on review page | **D** | `Model3dReviewPage.tsx:31` | Mount `Model3dViewer` in a contextual panel | R-32 | P1 |
| R-29 | Inline video playback with real artifact | Jobs page only | **D** | `JobsPage.tsx:628-645` | Conversation-side player using recorded output path | R-32 | P2 |
| R-30 | Inline code diff + build/test output | Code cards + work steps; Code Studio dock | **B** | `:2718-2732`; `CodeStudioPage.tsx` | Unified diff view with command results attached | R-31 | P2 |
| R-31 | One job-status read path; no per-component polling | Shared `services/jobs.ts`, but 1–2 s timers per component | **B** | `SmartBrainImagePanel.tsx:49-80`; `Model3dReviewPage.tsx` | Single subscription/store; remove duplicate poll loops | R-21 | P1 |
| R-32 | Contextual panels for 3D review, materials, delivery, job detail | Separate destinations | **B** | `workspaces.ts`; `model3d-review` hidden | Panel host keyed by artifact, reusing existing components | R-28 | P2 |
| R-33 | Routing decision explained for every dispatched job | Explanation for Smart Brain image + routing card; not all jobs | **B** | `SmartBrainImagePanel.tsx`; `SmartRoutingPanel` | Attach decision record to each job and render it | R-23 | P2 |
| R-34 | Premium, consistent, accessible, responsive UI | Design system exists; no a11y/responsive verification | **C** | `styles.css`; no a11y tests | Keyboard/focus/contrast audit; responsive checks; status live regions | R-26 | P2 |
| R-35 | Preserve specialized workspaces as deep links | 15 workspaces + 13 aliases intact | **A** | `workspaces.ts` | — | — | P0 |

### 22.4 Asset factory and quality (MASTER_VISION §9, §10)

| ID | Requirement | Current implementation | Status | Evidence | Missing work | Deps | Pri |
|---|---|---|---|---|---|---|---|
| R-36 | Concept image → preview → approval | Image pipeline + panel + approval command | **A** (L2/L4-historical) | `image_generation.rs`; `SmartBrainImagePanel.tsx` | Live success-path verification | — | P1 |
| R-37 | Image→3D→cleanup→materials→LOD→collision→validation→review→delivery | Every stage exists; chain driven by React | **B** | §11.1 table | Backend-owned chain + live end-to-end run | R-16, R-32 | P1 |
| R-38 | Universal category coverage at intended quality | Category routing for 9 categories; no per-category quality proof | **B** | `creation_factory.rs:240-272` | Per-category prompt/settings logic + one verified path each | R-39, R-41 | P1 |
| R-39 | Art-direction / style adaptation (no genre leakage) | Prompt + presets; no structured style brief | **B** | `agent.rs` quality presets | Style brief per project; category-aware prompts; leakage tests | R-15 | P2 |
| R-40 | Structural GLB validation | Full GLB/glTF parser with caps | **A** | `model3d_validation.rs` (1,121 L) | — | — | P2 |
| R-41 | Unified per-artifact quality report | Mesh score in `ProcessingReport`; others lack an equivalent | **D** | `model3d_processing.rs:23-70`; mesh processor | Quality record table + one report shape across image/3D/video/code | R-42 | P1 |
| R-42 | Bounded automatic repair + re-inspection | Blender pass repairs in-run; image gate re-rolls once | **B** | `nexora_mesh_processor.py`; `image_generation.rs:3517` | Repair controller with attempt budget + post-repair inspection record | R-41 | P2 |
| R-43 | Topology/UV quality assessment | Not implemented | **D** | no manifold/UV checks found | Topology + UV metrics; thresholds per asset class | R-41 | P2 |
| R-44 | Video quality review (frames, artifacts, composition) | Container metadata only | **D** | `video_validation.rs` | Frame sampling/consistency checks; playback verification | R-41 | P3 |
| R-45 | Code quality automation (test selection, coverage) | Syntax check + model-chosen commands | **D** | `code_agent.rs` | Change→test mapping; required checks per project type | R-53 | P2 |

### 22.5 Automation, approvals, coding, video, engines (MASTER_VISION §11–§14)

| ID | Requirement | Current implementation | Status | Evidence | Missing work | Deps | Pri |
|---|---|---|---|---|---|---|---|
| R-46 | Routine steps run without prompting | Plan, select, generate, process, retry, maintain | **B** | `autopilot.rs`; `StudioChatPage.tsx` | Remove remaining manual hops once Dashboard panels exist | R-37 | P1 |
| R-47 | **Image approval before 3D handoff** | Backend enforced; UI auto-approves in `asset_pack` and `full_pipeline` | **B** | `hunyuan_generation.rs:244`; `StudioChatPage.tsx:2919,3489` | Make autonomy an explicit, recorded consent; or require a review card | R-48 | **P0** |
| R-48 | **Final 3D approval before deployment** | Delivery re-checks approval; `runAssetPack` auto-approves the asset | **B** | `asset_delivery.rs:1455`; `engine_delivery.rs:594`; `:2936` | Same consent model as R-47; `approved_by` must identify a real decision | R-47 | **P0** |
| R-49 | Destructive/high-impact actions authorized | Command approval prompt, rollback confirmation, `.bak` | **A** | `command_exec.rs`; `CodeStudioPage.tsx:38-46` | — | — | P0 |
| R-50 | Overwrite/delete protection | Temp+rename, timestamped `.bak`, unique names, delete commands | **A** | `engine_delivery.rs:1-25`; `asset_delete.rs` | — | — | P0 |
| R-51 | Coding agent: read/plan/write/build/test within sandbox | Complete tool loop with approvals and audit tables | **A** | `code_agent.rs`; 69 tests | — | — | P1 |
| R-52 | Coding task planning owned by orchestrator | Per-run, frontend-invoked | **D** | `StudioChatPage.tsx:2702-2760` | Backend plan + check selection + inline results | R-16 | P1 |
| R-53 | Real video output with true metadata | Blender + ComfyUI; metadata in job details | **A** | `blender_video.rs`; `JobsPage.tsx:628` | Inline playback (R-29) | — | P2 |
| R-54 | Shot-list cinematic planning and assembly | None | **D** | — | Shot planning, per-shot jobs, assembly | R-37 | P3 |
| R-55 | Unity approved-only delivery | Atomic copy, manifest, checksums, records | **A** | `asset_delivery.rs`; `unity_scripts.rs` | UPM write-back loop | — | P1 |
| R-56 | Godot and Unreal adapters | Implemented with unit tests, never run against a real engine project | **C** | `engine_delivery.rs:863,882` | Live import verification per engine; honest support matrix | R-55 | P2 |
| R-57 | Engine detection and post-import verification | Marker-based detection; `.meta` evidence; `verify_engine_delivery` | **B** | `engine_delivery.rs:115`; `Model3dReviewPage.tsx` | Evidence per engine (`.import`, `.uasset`) | R-56 | P2 |
| R-58 | Generic exchange formats (FBX/USDZ) | FBX twin for Unity/Unreal; no USDZ | **B** | `fbx_twin_for`; `engine_delivery.rs` | USDZ/other exporters where required | R-56 | P3 |

### 22.6 Resources, database, security, honesty (MASTER_VISION §16–§18, §24)

| ID | Requirement | Current implementation | Status | Evidence | Missing work | Deps | Pri |
|---|---|---|---|---|---|---|---|
| R-59 | Hardware snapshot (CPU/GPU/RAM/disk) | CIM + NVIDIA-SMI, typed confidence, 60 s cache | **A** | `hardware.rs` | — | — | P2 |
| R-60 | Resource preflight and admission before heavy work | `resource_guard`, `resource_pressure`, `job_admission`, Hunyuan preflight | **A** | files + tests | — | — | P0 |
| R-61 | Whole-machine VRAM scheduler | A1111↔ComfyUI guard only | **D** | `gpu_guard.rs` | Cross-provider budget, reservations, queue | R-60 | P2 |
| R-62 | Explain resource blockers with numbers | Named refusal + admission record + Providers page | **B** | `resource_guard.rs`; `ProvidersPage.tsx` | Surface on the job itself; "queued for resources" state | R-31 | P2 |
| R-63 | Durable job lifecycle with legal transitions | Compare-and-set transitions + events | **A** | `jobs.rs:388-470` | — | — | P1 |
| R-64 | Persisted state matches filesystem | Checked at delivery; recovery on startup | **B** | `asset_delivery.rs:1464`; `autopilot.rs` | Project-wide integrity sweep; orphan asset detection | R-63 | P2 |
| R-65 | Path validation and atomic writes | Canonicalization, prefix checks, junction tests, temp+rename | **A** | `code_agent.rs:782`; `workspace_files` tests | — | — | P0 |
| R-66 | Secret scan and redaction | `secrets:check` clean; `probe_error` redaction | **A** | command output; tests | — | — | P1 |
| R-67 | Diagnostics and exportable logs | `diagnostics.rs`, `DiagnosticsPage` | **A** | module + page | — | — | P2 |
| R-68 | No fake progress/readiness/completion | Unknown→running; queued never completed; panels avoid invented state | **B** | `smartBrainImageState.ts` + test; `StudioOperationsPanel.tsx` | Fix stale claims (B-10), version string drift, and the `approved_by` ambiguity | R-47 | P1 |

### 22.7 MASTER_VISION §23 acceptance criteria — direct verdict

| AC | Criterion | Status | Why |
|---|---|---|---|
| AC-1 | Complete ordinary task in the Dashboard | **B** | prompt→asset works; approval/delivery require `model3d-review` |
| AC-2 | Every operation is a recorded job with on-disk artifact | **A** | `jobs`/`job_events` + asset masters |
| AC-3 | Honest, distinguishable states | **A/B** | state machine strong; remote identity recovery states documented |
| AC-4 | Approval integrity before handoff/deployment | **B** | backend gates hold; UI manufactures approvals (F-1) |
| AC-5 | Free-first, paid-consent with visible cost basis | **B** | consent exists; cost basis/UI missing |
| AC-6 | Offline continuity, nothing duplicated | **B** | local work continues; transitions not handled |
| AC-7 | Readiness truth per task | **B** | strong in registry; TCP-only for A1111 route |
| AC-8 | Quality evidence per artifact | **B** | mesh report + GLB/video validation; no unified record |
| AC-9 | Explainability for every dispatched job | **B** | strong for routing card/image; not all jobs |
| AC-10 | Resource respect with numbers | **A** | guards + admission records |
| AC-11 | No regressions; existing generators/tests green | **B** | 750 FE green; Rust 1577/1 load-flaky |
| AC-12 | No dead ends / inert controls | **C** | source looks honest; not clicked through |

### 22.8 Recheck of historical findings (mission §22)

| # | Historical claim | Verdict | Current evidence |
|---|---|---|---|
| 1 | Snapshots referenced `main` at 0.2.11 while the worktree was 0.2.13 | **Still present** | `main` = `bc2d060`, `package.json` 0.2.11; worktree = 0.2.13 |
| 2 | "99-command count" was a dated snapshot | **Resolved as stale** | 213 registered commands now (48 namespaced); prior audit measured 99 at `6ba24e6` |
| 3 | Local LLM configured but not listening | **Still present** | TCP 11434 **closed** during this audit; `llama_local.rs` exists |
| 4 | Smart Brain image success path unverified | **Still present** | TCP 7860 **closed**; blocker path only; `HANDOFF.md` concurs |
| 5 | `providers.rs::validate()` rejects enabled non-mock providers while real providers register through bypass helpers | **Still present, unchanged** | `providers.rs:173-175`; `register_core_local_http`/`register_remote_api` at `:507-524`, `lib.rs:4558` |

Additional drift found while rechecking:

| # | Finding | Verdict |
|---|---|---|
| 6 | `ecosystem.rs:1-20` says “NEXORA has no image/video/audio/3D request pipeline yet” | **Stale and materially false** — four such pipelines exist → B-10 |
| 7 | README claims 117 frontend / 264 backend tests | **Stale** — 750 / 1,583 |
| 8 | `App.tsx:98` default `version: "0.2.12"` | **Stale** — 0.2.13 → B-11 |
| 9 | Rust suite "green" in prior reports | **Qualified** — one load-sensitive failure → B-08 |

---

## 23. Existing Work Preservation and Duplication

Recommendations use the mission vocabulary. **Nothing below was changed.**

| Subsystem | Main files / entry points | Integration state | Verification | Known defects | Recommendation |
|---|---|---|---|---|---|
| Job queue | `jobs.rs` (12,159 L), `job_creation.rs`, `job_guard.rs`, `job_admission.rs` | core of everything | 114 tests | monolithic; per-component polling consumers | **KEEP AS IS** (extract only when orchestration lands) |
| Project store | `project.rs`, 31 migrations | core | tests + migration history | no project-wide integrity sweep | **KEEP AND EXTEND** (add sweep, never rewrite) |
| Approval store | `asset_approvals`, `jobs::approve_*`, `reject_*`, `reprocess_*` | enforced in backend | tests | caller-supplied `approved_by`; UI auto-approval | **FIX** consent semantics (R-47/48) — do not add another approval path |
| Provider registry | `providers.rs`, `capability_registry.rs`, `model_registry.rs`, `provider_probe.rs` | used by Providers page + routing | 30+ tests | validate/bypass inconsistency (R-13) | **CONSOLIDATE** readiness; **FIX** validation semantics |
| Routing | `routing.rs` (scored, evidence ladder), `routing_feedback.rs`, `routing_preferences.rs`, `shadow_ranking.rs`, `offline_replay.rs` | powers SmartRoutingPanel + analysis | 49 tests | not the executor's selector | **KEEP AS THE CANONICAL SCORER**; make it the one selector (R-18) |
| Smart Brain router | `smart_brain.rs`, `model_strategy.rs` | Dashboard routing card | 31 tests | 4 TaskKinds; no live evidence | **EXTEND or DEMOTE** — must not remain a parallel authority |
| Creation factory | `creation_factory.rs` (1,708 L) | Smart Brain image route + procedural methods | 20 tests | TCP-only A1111 readiness | **EXTEND**; feed `a1111_inventory` |
| Chat agent planner | `agent.rs`, `chat_router.rs` | drives Dashboard pipelines | tests | duplicates intent classification | **CONSOLIDATE** classification with R-17 |
| Image pipeline | `image_generation.rs` (4,473 L), `image_adapters.rs`, `texture_providers.rs` | used by Dashboard + Image page | 68 tests | live success path unverified | **KEEP AND VERIFY** |
| 3D chain | `hunyuan_generation.rs`, `model3d_generation.rs`, `model3d_processing.rs`, `blender.rs`, `blender_adapter.rs`, `nexora_mesh_processor.py` | used by Dashboard + 3D pages | tests + live history | chain orchestrated in React | **KEEP**; move sequencing to backend |
| Materials | `material_texture.rs`, `rematerialize.rs`, `texture_providers.rs` | Material Studio | tests | paid consent config-level only | **KEEP AND VERIFY** |
| Video | `video_generation.rs`, `blender_video.rs`, `video_validation.rs`, `comfy_progress.rs` | Video page + Jobs page | tests + prior live render | no inline playback | **KEEP**; add Dashboard surface |
| Code agent | `code_agent.rs`, `code_workspace.rs`, `command_exec.rs`, `workspace_files.rs` | Dashboard + Code Studio | 69 tests | no test selection | **KEEP AS IS**; extend planning elsewhere |
| Engine delivery | `asset_delivery.rs`, `engine_delivery.rs`, `engine_state.rs`, `engine_logs.rs`, `engine_timeline.rs`, `unity_scripts.rs` | review page | tests | Godot/Unreal unverified | **KEEP**; **COMPLETE INTEGRATION** for Godot/Unreal |
| Resource intelligence | `hardware.rs`, `resource_guard.rs`, `resource_pressure.rs`, `gpu_guard.rs`, `job_admission.rs` | gates + Providers page | tests | pair-only arbitration | **KEEP AS IS**; extend to a budget later |
| Self-maintenance | `autopilot.rs`, `maintenance.rs`, `startup_policy.rs` | Dashboard badge + settings | tests | — | **KEEP** |
| Evidence/analysis | `*_evidence.rs`, `evidence_inspection.rs`, `evidence_integrity.rs`, `offline_replay.rs`, `shadow_ranking.rs` | read-only analysis | tests | none (honest by construction) | **KEEP AS IS** |
| Dashboard | `StudioChatPage.tsx` (4,610 L), `StudioOperationsPanel`, `SmartBrainImagePanel`, `GamePreviewPanel` | primary surface | 99+ tests | auto-approval; per-component polling; size | **EXTEND** with contextual panels; **FIX** approvals; extract orchestration |
| Specialized workspaces | 14 pages | deep links | component tests | duplicate 3D entry | **DEPRECATE ONLY AFTER MIGRATION** (`hunyuan-generator` entry, `model3d-review` flow) |
| UPM importer | `unity/com.nexora.asset-importer` | prototype | manual | write-back pending | **KEEP**; finish in engine phase |

### 23.1 Canonical choices recommended

| Concern | Canonical | Others become |
|---|---|---|
| Task classification | one classifier producing a shared `TaskKind` superset | `smart_brain::classify`, `agent.rs` heuristics — feed it, don't fork |
| Candidate scoring | `routing.rs` | `model_strategy::plan` becomes a thin adapter |
| Capability/method availability | `capability_registry` + `creation_factory` methods | TCP probe becomes one requirement fact |
| Readiness vocabulary | `capability_registry` statuses + `engine_state` for engines | one mapping layer for UI |
| Plan execution | Rust orchestrator over `jobs` | React sequencing becomes a renderer of plan state |
| Approval | `asset_approvals` (unchanged) | no second mechanism; add consent provenance |

### 23.2 Explicitly not to be rebuilt

Job queue · approval store · image pipeline · Blender processor · GLB validator ·
Unity delivery · hardware/resource guards · provider manifest schema · evidence
modules · code-agent sandbox. Rebuilding any of these would violate §4.2 and risk
the working product.

---

## 24. Critical Blocker Register

Severity: **Critical** = undermines a non-negotiable rule or blocks the next phase;
**High** = blocks a core vision requirement; **Medium** = degrades quality or trust;
**Low** = cosmetic/technical debt.

### B-01 — UI manufactures approvals in autonomous flows

| Field | Detail |
|---|---|
| Affected subsystem | Dashboard orchestration → approval store |
| Severity | **Critical** (governance) |
| Evidence | `StudioChatPage.tsx:2919` (`approveImageAsset` in `runAssetPack`), `:2936` (`approveModel3dAsset`), `:3489` (auto-approve in `full_pipeline`) |
| Confirmed root cause | Multi-step flows were implemented in the React component and needed the backend gate satisfied, so they called the approval command themselves; `approved_by` is caller-supplied (`jobs.rs:5674+`) |
| Workaround today | Use the single-step paths (`handleApproveImage`, `handleEscalateTo3d`) where the user clicks |
| Required resolution | Explicit autonomy consent recorded in the approval row (policy flag + consent timestamp + identity), or a mandatory review card before handoff/deploy |
| Dependencies | None; must precede orchestration (Phase 4) |
| Blocks a phase | Yes — Phase 4 (agents would multiply this pattern) |
| Status (2026-11-22) | **Resolved in Phase 1** — see §28.1 |

### B-02 — Four competing routing/planning authorities

| Field | Detail |
|---|---|
| Affected subsystem | `routing.rs`, `smart_brain.rs`, `model_strategy.rs`, `creation_factory.rs`, `agent.rs`, `chat_router.rs` |
| Severity | **Critical** (architecture) |
| Evidence | §4.4, §1.2; `smart_brain.rs:49`; `creation_factory.rs:284`; `routing.rs:1-35`; `agent.rs:17` |
| Confirmed root cause | Incremental delivery: each phase added a router instead of extending one |
| Workaround | None for product; developers must know which router applies to which surface |
| Required resolution | Designate a canonical scorer/planner; convert others into fact producers or views; single `TaskKind` vocabulary |
| Dependencies | B-06 (readiness vocabulary) should land with it |
| Blocks a phase | Yes — Phase 3/4 |
| Status (2026-11-22) | **Partially resolved in Phase 2** — see §29.1 |

### B-03 — A1111 routing readiness is a TCP probe

| Field | Detail |
|---|---|
| Affected subsystem | `creation_factory::available_methods` |
| Severity | **High** |
| Evidence | `creation_factory.rs:1195-1200`; `gpu_guard::a1111_listening`; `model_registry::a1111_inventory` unused by router |
| Confirmed root cause | Checkpoint identity requires an HTTP inventory call; the router deliberately avoided network work |
| Workaround | The image job rejects a missing checkpoint (`validate_image_generation`), so failure is honest but late |
| Required resolution | Feed `a1111_inventory` (or a cached inventory) into the method's state and detail |
| Dependencies | R-09 |
| Blocks a phase | No, but it blocks AC-7 |
| Status (2026-11-22) | **Resolved in Phase 2** — see §29.2 |

### B-04 — `providers::validate()` contradicts real provider registration

| Field | Detail |
|---|---|
| Affected subsystem | Provider registry |
| Severity | **Medium** |
| Evidence | `providers.rs:173-175` rejects `enabled && mode != InternalMock`; `:507-524` + `lib.rs:4558` register real providers through bypass helpers |
| Confirmed root cause | The schema's original intent was “manifests describe mock/diagnostic providers only”; real adapters were added later |
| Workaround | None needed today; bypass helpers work |
| Required resolution | Decide semantics, encode it in the schema (e.g. `InternalMock` vs `LocalHttp`/`RemoteApi` validated separately), remove or document bypass |
| Dependencies | R-06/R-13 |
| Blocks a phase | Yes — Phase 3 (provider expansion) |
| Status (2026-11-22) | **Resolved as a policy in Phase 2** — see §29.3 |

### B-05 — Local LLM not running

| Field | Detail |
|---|---|
| Affected subsystem | Offline brain / coding |
| Severity | **Medium** (environment, not code) |
| Evidence | TCP 11434 **closed**; `llama_local.rs` present; `docs/offline-self-coding.md` |
| Confirmed root cause | Runtime not started on this machine at audit time |
| Workaround | Configure a cloud key, or start the local runtime |
| Required resolution | Operator action + a UI readiness statement (installed/configured/running) |
| Dependencies | R-04/R-06 |
| Blocks a phase | No, but offline acceptance (Phase 8) needs it |

### B-06 — API keys stored in plaintext JSON

| Field | Detail |
|---|---|
| Affected subsystem | Settings/LLM configuration |
| Severity | **High** (security hardening) |
| Evidence | `llm.rs:1795-1801` writes `llm_config.json` verbatim under the app config dir; no keychain crate usage found |
| Confirmed root cause | Simplicity; secret scan covers the repo, not the user profile |
| Workaround | File-system permissions of the user profile; keys never logged |
| Required resolution | OS keychain/DPAPI with migration; keep the file for non-secret fields |
| Dependencies | None |
| Blocks a phase | No; include in Phase 1 hardening or Phase 8 |

### B-07 — `main` is older than the runnable worktree

| Field | Detail |
|---|---|
| Affected subsystem | Repository/process |
| Severity | **High** (audit correctness) |
| Evidence | `main` @ `bc2d060`, 0.2.11; worktree @ `5f59c2f`, 0.2.13 |
| Confirmed root cause | Development happens in the worktree; no consolidation step |
| Workaround | Always audit/build the worktree |
| Required resolution | Owner-authorized merge/fast-forward of the branch into `main` (outside audit scope) |
| Dependencies | Owner decision |
| Blocks a phase | Yes — Phase 1 acceptance (“build matches repo”) |

### B-08 — Rust suite has a load-sensitive timing test

| Field | Detail |
|---|---|
| Affected subsystem | Test infrastructure |
| Severity | **Medium** |
| Evidence | Full run: `a_pass_that_outlives_its_deadline_is_killed` failed (took 2.69 s); isolated run passed in 0.52 s |
| Confirmed root cause | Wall-clock deadline assertion with no tolerance under CPU contention |
| Workaround | Rerun in isolation; don't treat a single red as a product regression without checking |
| Required resolution | Tolerance/monotonic budget, or mark as serial (`--test-threads`) |
| Dependencies | None |
| Blocks a phase | No; but “suite green” is a Phase 1 criterion |
| Status (2026-11-22) | **Resolved in Phase 1** — see §28.2 |

### B-09 — No inline 3D/video/job-timeline in the conversation

| Field | Detail |
|---|---|
| Affected subsystem | Dashboard |
| Severity | **High** (core UX requirement) |
| Evidence | `Model3dViewer` only in `Model3dReviewPage.tsx`; video only in `JobsPage.tsx:628` |
| Confirmed root cause | Surfaces were built as pages before the Dashboard became primary |
| Workaround | Result cards link/navigate to the review page and jobs page |
| Required resolution | Mount existing components as contextual panels (no new viewer) |
| Dependencies | R-31 (single job read path) |
| Blocks a phase | Yes — Phase 3 |

### B-10 — Stale documentation that contradicts the code

| Field | Detail |
|---|---|
| Affected subsystem | `ecosystem.rs`, README, `App.tsx` fallback version |
| Severity | **Medium** (truth/trust) |
| Evidence | `ecosystem.rs:1-20` “no image/video/audio/3D request pipeline yet”; README 117/264 tests vs 750/1,583; `App.tsx:98` “0.2.12” |
| Confirmed root cause | Docs not updated when pipelines landed |
| Workaround | Trust `MASTER_VISION.md` + code |
| Required resolution | Correct the comments/figures in a docs-only change; never let an agent read them as current |
| Dependencies | None |
| Blocks a phase | No |

### B-11 — Frontend-owned orchestration is not resumable or supervised

| Field | Detail |
|---|---|
| Affected subsystem | Dashboard/Backend boundary |
| Severity | **High** |
| Evidence | `StudioChatPage.tsx:2907-2990` (chain), `:3421-3620` (dispatch); no plan persistence table |
| Confirmed root cause | Fastest path to a working multi-step flow was in the component |
| Workaround | Single-step intents remain usable if the app restarts |
| Required resolution | Plan/job model in Rust with step state, persisted events, resumable position |
| Dependencies | B-01, B-02 |
| Blocks a phase | Yes — Phase 4 |
| Status (2026-11-22) | **Partially resolved in Phase 2** — see §29.4 |

### 24.1 Suspected but unconfirmed

| Item | Status |
|---|---|
| Checkpoint mismatch produces a confusing late failure rather than a clear router blocker | **Suspected** (source shows the probe is TCP-only; behaviour not run) |
| Godot/Unreal copy paths may leave engine-side files unimported without a plugin | **Suspected** (documented in `engine_delivery.rs` header; not run) |
| Hostile local process racing code-agent writes | **Suspected**, explicitly acknowledged by the module |
| Non-Unity delivery approvals re-check | Confirmed in code; not exercised against a real engine project |

---

## 25. Phase-Wise Implementation Roadmap

Phases are dependency-ordered. **None is started.** Each lists the twelve items the
mission requires. Phases A–H from MASTER_VISION §22 are preserved as categories but
**reordered and split** where the audit found a different dependency order:
approval integrity and routing consolidation come **before** Dashboard work, because
otherwise every new surface would inherit the auto-approval pattern.

### Phase 1 (≈ MASTER_VISION A) — Integrity baseline and governance

1. **Objective.** Make status, approvals and the test baseline trustworthy before
   adding capability.
2. **Starting condition.** HEAD `5f59c2f`; FE green; Rust 1577/1 flaky; approvals
   enforced in backend but manufactured by two UI flows; `main` older than worktree.
3. **Existing code to reuse.** `asset_approvals`, `jobs::approve_*`, `job_events`,
   `docs/NEXORA_MASTER_VISION_GAP_AUDIT.md`, the deterministic parts of both suites.
4. **Remaining work.**
   - Decide and implement autonomy consent semantics for B-01 (recorded policy +
     identity, or mandatory review card).
   - Add `approved_by` provenance that distinguishes `user`, `user:pack-consent`,
     and reject empty/unknown callers.
   - Stabilise the timing test (B-08) without weakening its intent.
   - Owner-authorized branch consolidation (B-07) — **requires explicit owner action**.
   - Correct stale docs (B-10) and record the real test counts.
   - Re-run and record the baseline in this audit's §20 table.
5. **Dependencies.** None.
6. **Affected files/subsystems.** `src/pages/StudioChatPage.tsx`, `jobs.rs`
   (approve commands), `asset_approvals` schema (additive migration), `blender_adapter.rs`
   test, `README.md`/`ecosystem.rs` comments, this report.
7. **Sequence.** Consent policy → schema/provenance → UI flows → tests → docs → baseline.
8. **Safety.** Additive migration only; no deletion of approvals; no change to
   delivery gates; never auto-approve in tests.
9. **Validation.** Unit tests for consent provenance; an integration test proving an
   autonomous run records the consent source; full suites; one live smoke run.
10. **Acceptance criteria.** No flow can create an approval without a recorded
    decision source; suite green twice consecutively; docs match measured counts.
11. **Definition of Done.** Tests + live run + updated §23 tables in `MASTER_VISION.md`.
12. **Must not change.** Delivery gates, job state machine, resource guards, existing
    approval commands' backend enforcement.

### Phase 2 (≈ A/B bridge) — Routing and readiness consolidation

1. **Objective.** One selector, one readiness vocabulary, live evidence in the score.
2. **Starting condition.** Four routers; six readiness vocabularies; scored `routing.rs`
   not used by executors.
3. **Existing code.** `routing.rs`, `routing_preferences.rs`, `capability_registry.rs`,
   `model_registry.rs`, `creation_factory.rs`, `smart_brain.rs`, `model_strategy.rs`.
4. **Remaining work.** Canonical `TaskKind` superset; adapter from `model_strategy` to
   `routing`; `a1111_inventory` in method state (B-03); uniform readiness mapping;
   resolve `validate()`/bypass semantics (B-04); keep `RoutingDecision` shape.
5. **Dependencies.** Phase 1 (trustworthy approvals/evidence).
6. **Affected files.** `routing.rs`, `routing_preferences.rs`, `capability_registry.rs`,
   `creation_factory.rs`, `smart_brain.rs`, `model_strategy.rs`, `providers.rs`, `lib.rs`
   (registration), `SmartRoutingPanel.tsx`, `ProvidersPage.tsx`.
7. **Sequence.** Vocabulary → adapters → inventory-fed readiness → delete duplicate
   selection paths → tests → UI mapping.
8. **Safety.** Keep every existing blocker string; never let a missing fact become
   “ready”; no paid route may appear without authorization.
9. **Validation.** Table-driven tests across all task kinds; readiness-mapping tests;
   a live router check with A1111 up and with a wrong checkpoint.
10. **Acceptance.** Exactly one component chooses provider/model for a dispatched job;
    every provider surface shows the same rungs; wrong checkpoint is blocked before job creation.
11. **DoD.** Tests + router trace recorded in a live run.
12. **Must not change.** `jobs.rs` selection-independent guarantees; approval store;
    existing provider ids and model strings that are correct.

### Phase 3 (≈ B) — Unified Dashboard integration

1. **Objective.** Ordinary production finishes in the conversation.
2. **Starting condition.** One prompt surface; images inline; 3D/video/delivery elsewhere.
3. **Existing code.** `Model3dViewer`, `AssetVideoPreview`, `JobsPage` detail sections,
   `Model3dReviewPage` delivery picker, `SmartBrainImagePanel`, `StudioOperationsPanel`.
4. **Remaining work.** Contextual panel host keyed by artifact; inline 3D viewer; inline
   video; inline job timeline; single job-status subscription (R-31); delivery picker in
   the panel; keep deep links.
5. **Dependencies.** Phase 2 (decision record to display).
6. **Affected files.** `StudioChatPage.tsx`, new panel components, `styles.css`,
   `services/jobs.ts` (subscription), `Model3dReviewPage.tsx` (extract sections).
7. **Sequence.** Status store → panel host → 3D → video → timeline → delivery → a11y pass.
8. **Safety.** No capability removed from standalone routes; no second viewer; no
   optimistic completion; approvals stay visible.
9. **Validation.** Component tests for queued/running/completed/failed/missing-output/
   approval-failure/duplicate-submit; live run of prompt→approve→deliver.
10. **Acceptance.** AC-1 satisfied without visiting a studio; every inline surface reads
    real job/asset data.
11. **DoD.** Tests + live end-to-end + screenshots retained as evidence.
12. **Must not change.** `Model3dViewer` rendering behaviour; existing routes/aliases.

### Phase 4 (≈ C) — Backend plan model and agent coordination

1. **Objective.** Dependency-aware plans executed and supervised in Rust.
2. **Starting condition.** Fixed templates in React; no ownership, no resumable plan.
3. **Existing code.** `jobs`, `job_events`, `creation_factory`, `code_agent` loop,
   `batch_queue` manifest pattern, `autopilot` scheduling.
4. **Remaining work.** Plan/step schema; artifact contracts between steps; single
   ownership + hand-off events; failure classification; resume from last completed step;
   per-task execution record (R-23).
5. **Dependencies.** Phases 1–3.
6. **Affected files.** New `plan.rs` (or equivalent) + migration, `jobs.rs`, `lib.rs`,
   `StudioChatPage.tsx` (render plan state only), `routing_feedback.rs`.
7. **Sequence.** Schema → single-step plan → multi-step image→3D → failure injection →
   resume → execution record → UI.
8. **Safety.** Stop-and-report on unsafe defects; no gate bypass; bounded attempts;
   never auto-approve (Phase 1 policy applies).
9. **Validation.** Planning/scoring/ownership unit tests; failure-injection tests;
   a live multi-step goal with a deliberately broken middle step.
10. **Acceptance.** One prompt produces concept→3D→review with per-step method+reason;
    a mid-plan failure reports the exact stopping point; no step bypasses a gate.
11. **DoD.** Tests + live run + event trace retained.
12. **Must not change.** Job state machine, approval semantics, resource admission.

### Phase 5 (≈ D) — Quality system and AAA bar

1. **Objective.** One quality record per artifact, bounded repair, honest ratings.
2. **Starting condition.** Strong per-type checks; no unified record; no topology/UV metrics.
3. **Existing code.** Mesh processor score, `model3d_validation`, `video_validation`,
   composition gate, `evidence_*` modules, delivery report gate.
4. **Remaining work.** Quality record table + report shape; topological/UV metrics;
   repair controller with re-inspection; art-direction criteria; per-category runs.
5. **Dependencies.** Phases 3–4 (surfaces + supervision).
6. **Affected files.** `nexora_mesh_processor.py`, `model3d_processing.rs`, new quality
   module + migration, `image_generation.rs`, `video_validation.rs`, review UI.
7. **Sequence.** Record shape → image → 3D → video → code → repair loop → UI.
8. **Safety.** Repair only safe/reversible defects; never relabel a failed check as
   passed; no unbounded loops; no expensive batch runs without consent.
9. **Validation.** Per-category live runs on real hardware with retained artifacts;
   regression tests for the repair loop; approval still required.
10. **Acceptance.** Every produced artifact has an inspection record; nothing is called
    AAA-ready without one; defects are reported with their check names.
11. **DoD.** Records + artifacts + live runs documented.
12. **Must not change.** Structural validators' strictness; delivery report gate.

### Phase 6 (≈ E) — Coding factory plan integration

1. **Objective.** Code work is planned, checked and reported like any other step.
2. **Starting condition.** Mature sandboxed agent; per-run invocation; no test selection.
3. **Existing code.** `code_agent`, `code_workspace`, `command_exec`, `maintenance`
   checkpoints, `CodeStudioPage`.
4. **Remaining work.** Task-level plan ownership; change→check mapping; inline diff with
   real command output; bounded recovery; limitations report.
5. **Dependencies.** Phases 3–4.
6. **Affected files.** `code_agent.rs`, `agent.rs` (prompt), new check-selector module,
   `StudioChatPage.tsx`, `CodeStudioPage.tsx`.
7. **Sequence.** Check mapping → plan integration → inline diff → failure recovery → UI.
8. **Safety.** Preserve sandbox rules, read-only default, approval prompts, checkpoints.
9. **Validation.** Live run on a scratch project with a deliberate failing test; deny-path test.
10. **Acceptance.** Real diff + real checks + honest limitations; a failing check is
    diagnosed, never skipped.
11. **DoD.** Tests + live run audit trail.
12. **Must not change.** Write gate, extension whitelist, command approval policy.

### Phase 7 (≈ F/G) — Video integration and engine breadth

1. **Objective.** Video inline; Godot/Unreal verified or honestly unsupported.
2. **Starting condition.** Real renderers; playback in job detail; adapters tested but
   never run against a real engine.
3. **Existing code.** `blender_video`, `video_generation`, `AssetVideoPreview`,
   `engine_delivery` (Unity/Unreal/Godot/Blender/Generic), `unity_scripts`, UPM package.
4. **Remaining work.** Inline playback + metadata; shot-list planning; Godot/Unreal
   live verification; per-engine import evidence; UPM write-back; USDZ if needed.
5. **Dependencies.** Phases 3–5.
6. **Affected files.** video modules + panel, `engine_delivery.rs`, `UnityLauncherCard`,
   `unity/` package, `Model3dReviewPage.tsx`.
7. **Sequence.** Inline video → metadata chips → per-engine live test → evidence → write-back.
8. **Safety.** Never claim an engine import without evidence; no writes outside project.
9. **Validation.** ffprobe-confirmed clips; live delivery into installed Godot/Unreal
   projects; backend refusal of unapproved assets.
10. **Acceptance.** Each claimed engine: detect, deliver, verify; unsupported engines
    reported as unsupported.
11. **DoD.** Live evidence per engine + tests.
12. **Must not change.** Approved-only rule; atomic copy/`.bak`; Unity behaviour.

### Phase 8 (≈ H) — Offline reliability, provider ecosystem, advanced autonomy

1. **Objective.** Deliver the free-first/offline promise and bounded autonomy.
2. **Starting condition.** Cached probe; no transitions; plaintext keys; no cost model.
3. **Existing code.** `connectivity`, `remote_recovery`, `offline_replay`, `llama_local`,
   `providers`, quota parking, evidence modules.
4. **Remaining work.** Keychain; offline capability report; transition pause/resume with
   duplicate guards; cost/budget metadata; longer plans with checkpoints.
5. **Dependencies.** Phases 2–7.
6. **Affected files.** `llm.rs`, `settings.rs`, `connectivity.rs`, `jobs.rs`,
   `routing.rs`, provider UI.
7. **Sequence.** Keychain → readiness UI → offline report → transitions → cost → autonomy.
8. **Safety.** Never duplicate a paid submission; never resume into a gate; keys never
   logged or rendered.
9. **Validation.** Live network-disconnect mid-plan; two-account/secret tests;
   paid-consent audit inspection.
10. **Acceptance.** Disconnect preserves state, resumes eligible work without duplicates;
    every surface shows the same readiness; no paid action without recorded authorization.
11. **DoD.** Live tests + audit record.
12. **Must not change.** Free-first default, paid consent requirement, resource guards.

---

## 26. Recommended First Implementation Phase

**Phase 1 — Integrity baseline and governance**, with **Phase 2 (routing
consolidation) scoped immediately after it**.

Why this one:

1. **It is a prerequisite, not a preference.** Every later phase adds dispatch paths.
   If autonomy consent is not defined first, Phase 4 will replicate B-01 across plans.
2. **It is small and low-risk.** One UI policy decision, additive provenance on
   `asset_approvals`, one test stabilisation, documentation corrections. No generator,
   schema rewrite or guard is touched.
3. **It restores the ability to make claims.** MASTER_VISION's own rules (and this
   audit) require evidence. Until the suite is deterministic and approvals are
   attributable, "verified" cannot be asserted honestly.
4. **It unblocks measurement for everything else.** The roadmap's acceptance criteria
   depend on a trustworthy baseline.

**Explicitly not first:** Dashboard panels (Phase 3), quality (Phase 5), Godot/Unreal
(Phase 7). They are valuable but would build on unresolved governance.

**First three concrete tasks** (for whichever agent is authorized next):

1. Write the consent-policy decision (documented in `MASTER_VISION.md` §11 + one schema
   field) and make `approve_image_asset`/`approve_model3d_asset` record its source.
2. Convert `runAssetPack` and `full_pipeline` to that policy (or to a review card).
3. Fix the timing test with a tolerance and prove the suite green twice.

---

## 27. Risks and Dependencies

### 27.1 Dependency graph (implementation order)

```
Phase 1 governance ──► Phase 2 routing/readiness ──► Phase 3 Dashboard surfaces
        │                        │                            │
        │                        └──────────► Phase 4 plan/agents ◄─┘
        │                                          │
        │                                          ├──► Phase 5 quality
        │                                          ├──► Phase 6 coding
        │                                          └──► Phase 7 video/engines
        │                                                        │
        └──────────────────────────────► Phase 8 offline/providers/autonomy
```

### 27.2 Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Autonomy consent is “solved” by removing the autonomous pack | Medium | High (loses a real feature) | Keep the flow; add recorded consent |
| Router consolidation breaks a working surface | Medium | High | Adapter-first; keep `RoutingDecision` shape; regression tests |
| Dashboard panels duplicate viewers | Medium | Medium | Reuse `Model3dViewer`/`AssetVideoPreview`; no new renderer |
| Quality records become another parallel system | Medium | Medium | One record shape, one table, referenced by delivery |
| Engine claims outrun verification | High | High | Live import evidence per engine; honest “unsupported” |
| GPU/VRAM regressions from new concurrency | Low–Medium | High | Never bypass `resource_guard`/`gpu_guard`; keep admission records |
| Test suite stays flaky | Medium | Medium | Serialise or tolerance; assert on monotonic time |
| Branch divergence worsens | Medium | High | Owner-authorized consolidation in Phase 1 |

### 27.3 Cross-phase invariants (must survive every phase)

1. `asset_approvals` remains the only approval store, re-checked at delivery.
2. `jobs.legal_transition` remains the only state authority.
3. `resource_guard`/`gpu_guard`/`job_admission` are never bypassed.
4. Free-first stays the default; paid stays opt-in.
5. No secret is logged, rendered or committed.
6. No capability is deleted before its Dashboard replacement is verified.

---

## 28. Final Readiness Assessment

### 28.1 Scorecard against MASTER_VISION

| Area | Weight | Status | Summary |
|---|---|---|---|
| Job/execution substrate | 15% | **A** | Durable, auditable, tested; the strongest layer |
| Local generators (image/3D/video/materials) | 20% | **A/B** | Real stages; end-to-end chain not re-verified live |
| Approval/safety | 15% | **B** | Backend gates strong; UI manufactures approvals |
| Smart Brain/agents | 15% | **D/B** | Router exists; no orchestration, no ownership, four authorities |
| Unified Dashboard | 10% | **B** | One prompt; missing inline 3D/video/timeline |
| Quality system | 10% | **B** | Per-type checks + mesh score; no unified record |
| Providers/offline | 10% | **B** | Rich registry; plaintext keys; no transitions |
| Engines | 5% | **A/C** | Unity verified; Godot/Unreal implemented, unverified |

**Overall: a strong local production backend with a partially unified front end, short
of the vision in governance and orchestration.**

### 28.2 What a user can do today (end to end)

- Prompt the Dashboard for an image → real job → preview → approve (manually).
- Prompt for a 3D asset → image (if needed) → Hunyuan → Blender → review page →
  approve → deliver to Unity.
- Prompt for code → sandboxed agent → files written → commands run with approval.
- Render a Blender turntable video → inspect metadata in Jobs.
- Run a multi-step pack autonomously — **but the approvals are automatic**.

### 28.3 What a user cannot do today

- Review a 3D asset or watch a clip without leaving the conversation.
- Ask for a multi-step goal that survives a restart or shows a supervised plan.
- See why a *non*-Smart-Brain job chose its provider, with cost/latency.
- Get an offline capability report or have work paused/resumed on network change.
- Receive a quality report for an image or video comparable to the mesh report.
- Deliver to Godot/Unreal with verified import evidence.

### 28.4 Verdict

**Not vision-complete; not a rewrite candidate.** The correct strategy remains
MASTER_VISION §20: extend and consolidate. Phase 1 is small, urgent and unblocks
everything else.

---

## 29. Audit Limitations

Honest statement of what this audit did **not** establish:

1. **No live generation.** A1111 (:7860), Ollama (:11434) and ComfyUI (:8188) were all
   closed and were deliberately not started. No image, 3D, material or video artifact
   was produced or inspected in this audit.
2. **No UI interaction.** The Dashboard, panels and approval buttons were not clicked.
   No screenshots were taken. UX/accessibility claims are source-based only (L1).
3. **No engine deployment.** Unity/Godot/Unreal projects were not written to.
   Godot/Unreal remain **unverified** (C), not supported.
4. **No paid call, no downloads, no GPU inference, no pagefile/system changes.**
5. **One flaky Rust test.** Full suite exited 101; the failure passes in isolation and
   is classified as load-sensitive. A second full run was not performed (it would not
   resolve determinism).
6. **No e2e run.** `scripts/e2e/run.mjs` exists and requires the app/build; not executed.
   No Playwright specs exist under `tests/`.
7. **No database inspection.** Per-project DBs were not opened or modified; schema facts
   come from migrations, not live tables.
8. **No full static analysis.** `cargo clippy -D warnings` and `cargo fmt --check` were
   not run (they are part of `npm run ci`, outside this audit's bounded checks).
9. **No performance measurement.** No timings beyond test durations; no claim about
   speed or resource use under load.
10. **Sampling, not exhaustive reading.** 124,927 Rust lines and 50,361 frontend lines
    were inspected at the sites where requirements depend on behaviour; unexamined code
    may contain defects this audit did not find.
11. **Historical claims** were re-tested where cheap; prior audits' architectural
    descriptions were not fully re-derived.
12. **Branch/main**: `main` was read only for its branch name, HEAD and version; it is
    not audited.

---

## 30. Evidence Appendix

### 30.1 Commands run (all read-only or non-mutating)

```bash
# Baseline
git rev-parse --abbrev-ref HEAD; git rev-parse HEAD
git status --porcelain=v1; git ls-files --others --exclude-standard
git stash list; git log -5 --stat
git -C "C:/Users/Mak Tech/nexora-game-studio" rev-parse --abbrev-ref HEAD

# Inventory
wc -l src-tauri/src/*.rs; find src -name '*.ts*' | xargs wc -l
ls src-tauri/migrations | wc -l
grep -c 'tauri::command' src-tauri/src/lib.rs   # 166 in lib.rs, 213 registered

# Safe verification
npx tsc --noEmit                                  # exit 0
npx vitest run --configLoader runner              # 63 files / 750 tests
npm run test:rust                                 # 1577 pass / 1 fail / 5 ignored
python scripts/fix_test_manifest.py --run -- --lib \
  blender_adapter::tests::a_pass_that_outlives_its_deadline_is_killed   # pass
npm run secrets:check                             # ok, 466 files

# Loopback probes (no service started)
# 7860 CLOSED · 11434 CLOSED · 8188 CLOSED
```

### 30.2 Key file:line index

| Claim | Location |
|---|---|
| Workspaces/aliases | `src/pages/workspaces.ts:1-33`; `src/pages/navigation.ts` |
| Dashboard panels mounted | `src/pages/StudioChatPage.tsx:4288-4289` |
| Auto-approval | `src/pages/StudioChatPage.tsx:2919,2936,3489` |
| Manual approval/escalation | `src/pages/StudioChatPage.tsx:3768,3784-3810` |
| Inline image | `src/pages/StudioChatPage.tsx:4184` |
| Chat dispatch | `src/pages/StudioChatPage.tsx:2423,2532,2702,3421-3620` |
| Smart Brain decision | `src-tauri/src/smart_brain.rs:16-45,49-140` |
| Planner | `src-tauri/src/model_strategy.rs:19-160` |
| Factory routing | `src-tauri/src/creation_factory.rs:255-320,1134-1260` |
| Scored routing/evidence ladder | `src-tauri/src/routing.rs:1-35` |
| Legal transitions | `src-tauri/src/jobs.rs:388-470` |
| Image approval gate | `src-tauri/src/hunyuan_generation.rs:244,382`; test `:1312` |
| Delivery approval re-check | `src-tauri/src/asset_delivery.rs:1438-1458` |
| Engine approval gate | `src-tauri/src/engine_delivery.rs:569-600,683-700` |
| Godot/Unreal tests | `src-tauri/src/engine_delivery.rs:863,882` |
| Capability statuses | `src-tauri/src/capability_registry.rs:44-120` |
| Manifest validate/bypass | `src-tauri/src/providers.rs:159-200,507-524`; `lib.rs:4558` |
| Code agent sandbox | `src-tauri/src/code_agent.rs:1-30,782-800`; tests `:2841,3088` |
| Resource guard | `src-tauri/src/resource_guard.rs:1-60` |
| Admission record | `src-tauri/src/job_admission.rs:1-20` |
| Connectivity probe | `src-tauri/src/connectivity.rs:1-110` |
| Offline replay scope | `src-tauri/src/offline_replay.rs:1-30` |
| Paid lifecycle | `src-tauri/migrations/029_paid_task_lifecycle.sql` |
| Paid chat gate | `src-tauri/src/chat_router.rs:1209`; `llm.rs:305` |
| Plaintext key write | `src-tauri/src/llm.rs:1795-1801` |
| Secrets/CSP/capabilities | `src-tauri/tauri.conf.json:29`; `src-tauri/capabilities/default.json` |
| Mesh quality report | `src-tauri/src/model3d_processing.rs:23-70`; `src-tauri/blender/nexora_mesh_processor.py` |
| Video validation | `src-tauri/src/video_validation.rs:1-60` |
| Video details UI | `src/pages/JobsPage.tsx:628-645` |
| 3D viewer placement | `src/pages/Model3dReviewPage.tsx:31` |
| Autopilot | `src-tauri/src/autopilot.rs:1-60` |
| Stale ecosystem claim | `src-tauri/src/ecosystem.rs:1-20` |
| Version fallback | `src/App.tsx:98` |
| Failover contract | `docs/notes/failover-executor-contract.md` |

### 30.3 Test names cited

- `hunyuan_generation::tests::generated_image_needs_approval_before_handoff`
- `engine_delivery::tests::unreal_refuses_a_glb_without_an_fbx_twin`
- `engine_delivery::tests::a_godot_delivery_writes_the_glb_inside_the_project`
- `engine_delivery::tests::an_approved_replacement_keeps_the_previous_file`
- `code_agent::tests::resolve_under_rejects_traversal`
- `code_agent::tests::run_command_executes_after_allow_once_and_reports_output_to_the_model`
- `code_agent::tests::run_command_denied_by_the_user_does_not_fail_the_run`
- `workspace_files::tests::rejects_windows_junction_ancestors`
- `blender_adapter::tests::a_pass_that_outlives_its_deadline_is_killed` (load-sensitive)
- Frontend: `smartBrainImageState.test.ts` (6), `StudioChatPage.test.ts` (99),
  `StudioChatPage.assetActions.test.tsx` (15), `workspaces.test.ts`

### 30.4 Confirmation of non-modification

- Application source: **unchanged** (0 tracked modifications at start and end).
- Database schema/content: **unchanged** (no DB opened, no migration applied).
- Provider/model/API configuration: **unchanged** (config files not opened for values).
- User assets/projects/engines: **unchanged** (no generation, no delivery).
- Untracked files: **42 porcelain entries / 68 files preserved**.
- `stash@{0}`: **intact**.
- Push: **none**.

---

### 30.5 MASTER_VISION section coverage index

Every section of `MASTER_VISION.md` was read and assessed. Where it is assessed:

| MASTER_VISION section | Assessed in |
|---|---|
| §1 Executive Summary | §1, §28 |
| §2 Product Identity | §1, §27.3 (invariants) |
| §3 Mission and Long-Term Vision | §28.1–28.3 |
| §4 Core Product Principles | §27.3; findings F-1/F-2 |
| §5 Free-First / Paid / Offline | §9, §22.1 (R-01…R-06), §24 B-05/B-06 |
| §6 Smart Brain Architecture | §7, §22.2 (R-14…R-18), §24 B-02/B-03 |
| §7 Intelligent Agent Ecosystem | §8, §22.2 (R-19…R-22) |
| §8 Unified Dashboard | §5, §21, §22.3 (R-26…R-35), §24 B-09 |
| §9 Universal Game Asset Factory | §11, §22.4 (R-36…R-39) |
| §10 AAA Quality Standards | §12, §22.4 (R-40…R-45) |
| §11 Automatic Execution and Approval Policy | §13, §22.5 (R-46…R-50), §24 B-01 |
| §12 Coding and Game Development Factory | §14, §22.5 (R-51/R-52) |
| §13 Video and Animation Production | §15, §22.5 (R-53/R-54) |
| §14 Engine-Agnostic Architecture | §16, §22.5 (R-55…R-58) |
| §15 Provider and API Ecosystem | §10, §22.1 (R-07…R-13) |
| §16 Project Memory and Context | §7.1, §22.2 (R-15/R-24/R-25) |
| §17 Resource Intelligence | §17, §22.6 (R-59…R-62) |
| §18 Security and Reliability | §19, §22.6 (R-63…R-67) |
| §19 Existing Implementation Status | §4, §5, §23 (status tables re-derived) |
| §20 Architecture Direction | §4.4, §23.1 (canonical choices) |
| §21 User Experience Principles | §5.3, §21 |
| §22 Phased Roadmap | §25 (reordered per dependency findings) |
| §23 Acceptance Criteria | §22.7 (AC-1…AC-12) |
| §24 Non-Negotiable Product Rules | §27.3, §13.2, §19 |
| §25 Long-Term Opportunities | treated as F (future); not assessed as requirements |
| Appendix A/B | §20.1 uses the verification commands; §22.8 rechecks the status claims |

---

*End of audit body. Phase 1 was implemented after this audit; §28 records what
changed and what still stands.*

---

## 28. Phase 1 resolution addendum (2026-11-22)

This section is appended after the fact. It does not rewrite the findings above;
it records what Phase 1 changed and what remains open.

### 28.1 B-01 — resolved: approval provenance and autonomy consent

Implemented as migration `033_approval_provenance.sql`, `src-tauri/src/approval.rs`,
`jobs.rs` provenance-aware approve/reject, the `valid_asset_approvals` gate view,
and the Dashboard consent card.

- A user decision is `actor_type='user'`; a system decision is
  `actor_type='system'` and must carry a live, scoped `consent_id` validated in
  the same transaction as the write.
- Rows written before the migration are labelled `legacy`, not `user`.
- Every mandatory gate reads `valid_asset_approvals`: image→3D
  (`hunyuan_generation.rs`, `model3d_generation.rs`) and delivery
  (`asset_delivery.rs`, `engine_delivery.rs`), with stage checks so an image
  approval cannot open the 3D gate.
- The Dashboard no longer approves silently: autonomous flows ask “Run
  autonomously” or “Review each step”; the grant is plan-scoped, expires in 30
  minutes and is revoked at the end of the flow.
- Paid authorization, destructive-command prompts and overwrite protection were
  **not** relaxed and remain separate from autonomy consent.

The same-command distinction the audit recommended (“policy flag + consent
timestamp + identity”) was implemented at the store and command layer instead of
as a caller-supplied flag, so no UI code path can claim a user decision.

Contract: `docs/approval-provenance.md`.

### 28.2 B-08 — resolved: the timing test no longer asserts a tight wall clock

The test `blender_adapter::tests::a_pass_that_outlives_its_deadline_is_killed`
asserted that a kill happened within a 900 ms wall-clock window while the suite
saturated all cores. The child was too short for that budget to be meaningful,
so scheduling noise decided the result.

The child now sleeps ~5 s and the assertion bounds the wait at 2500 ms: it still
proves the wait ended at its deadline rather than at child exit (which would be
~5 s), but no longer depends on the machine being idle. Production code is
unchanged.

Verified: the test passes in isolation and in the full suite (1588 passed, 0
failed, 5 ignored).

### 28.3 B-07 — investigated, not changed

Divergence is unchanged and was measured read-only: merge base `80d159b`, 149
branch-only commits, 14 main-only commits, 38 files changed in both. The safe
procedure is recorded in `docs/nexora-phase1-branch-consolidation.md`; no merge,
rebase, cherry-pick, switch, stash apply or push was performed.

### 28.4 Still open from this audit

B-02 (four routing authorities), B-03, B-04, B-05, B-06, B-09 (inline 3D/video
surface) and B-10 remain as recorded. They are Phase 2+ work and were
deliberately not started.

---

## 29. Phase 2 resolution addendum (2026-11-22)

Appended after Phase 2. The findings above are unchanged; this records what the
implementation actually changed. Contract: `docs/phase2-orchestration.md`.

### 29.1 B-02 — one orchestration authority, producers demoted

`orchestrator.rs` is the only component that decides what a request runs. It
classifies, plans, assigns agent ownership, binds a provider, persists the plan
and classifies failures. `routing::recommend`, `model_strategy::plan`,
`creation_factory::route` and `smart_brain::decide` remain as fact producers and
views; `bind` is the single place the factory and the model plan are compared,
with one producer governing per capability and the basis stored in the plan.
`route_creation_request` and `create_image_from_smart_brain` now go through it,
and a binding that refuses clears any method the factory had selected.

Still open: `start_task`/`plan_task` present the Dashboard's pre-flight view and
are not yet plan-backed; the four modules still exist.

### 29.2 B-03 — A1111 readiness is an API check

`provider_readiness.rs` probes `/sdapi/v1/options` and classifies `offline`,
`starting`, `ready`, `degraded`, `unavailable`, `misconfigured`; a named
checkpoint is required for `ready`, and the method detail now says which state
was observed. `creation_factory::available_methods` consumes it (a `_with`
variant exists for tests). The probe is cached, threaded and never starts an
engine. Not done: feeding full `a1111_inventory` into the method list.

### 29.3 B-04 — one documented bypass policy

`ValidationRule` defines four mandatory checks (approval, permission, resource
admission, input integrity) that `authorize_bypass` refuses with a stable code,
and three optional checks that require a reason and an actor and are recorded.
The same function backs the `authorize_validation_bypass` command, so there is no
frontend-only bypass. The manifest schema itself is unchanged; real providers
still register through their dedicated helpers, now documented as the intended
path rather than an undocumented contradiction.

### 29.4 B-11 — plans and task state are durable

Migration 034 adds `orchestration_plans` and `orchestration_tasks`; plans are
saved before submission, tasks carry the real job id, dependencies, attempts,
agent and classified failure, and the plan state is derived from its tasks (a
submitted job is `queued`, never `completed`). The v33 upgrade path is tested
with existing assets preserved.

Still open: the Dashboard's asset-pack/full-pipeline chain still runs in the
component, and only the image path submits a job through the orchestrator. The
task graph is not rendered yet.

### 30. Combined Phase 1 + Phase 2 remediation (2026-11-22)

A fresh audit of both phases found four defects the phase reports had understated
and confirmed three incomplete items. Register with evidence and disposition:
`docs/phase1-phase2-remediation.md`.

**Fixed**

1. **Legacy approvals authorized gates.** Migration 035 removes `legacy` from
   `valid_asset_approvals`; history is preserved, `asset_approval_states`
   explains `legacy_requires_reapproval`, and a user re-approval restores the
   gate with `user` provenance. This directly closes the residual B-01 risk the
   Phase 1 report had accepted.
2. **Revoked consent did not invalidate its approvals.** The gate view now
   requires a live consent for system rows.
3. **Consent was not project-scoped.** Grants carry `project_id`, validated in
   the approval transaction.
4. **Tasks could not complete from real job state.** `apply_job_status` +
   `sync_execution_plan` observe the durable job; completion is evidence-based
   and terminal states are not rewritten by late polls.
5. **Readiness vocabulary was split (B-06 partially).** Canonical
   `ReadinessState` with `from_health`/`to_health` and `ResourceBlocked`.
6. **Timing test proved elapsed time, not the policy.** A separate test now
   asserts the configured deadline is reported and the child is reaped.

**Still open (not silently closed)**

* `start_task`/`plan_task` are not plan-backed; the Dashboard asset-pack chain
  remains component-owned (R10).
* 3D/video/material jobs are still submitted outside the orchestrator (R12).
* The task graph has no UI (R11).
* The WebView can self-grant an autonomy consent; mitigations are recorded and
  the risk is accepted, not claimed resolved (R4).

### 29.5 Still open after Phase 2

B-05 (local LLM not running), B-06 (readiness vocabulary still split between
`HealthState`, `AvailabilityStage` and the new `ReadinessState`), B-09 (inline
3D/video surface), B-10 (stale docs elsewhere) and the execution wiring of
3D/video/material plans remain. Phase 3 was not started.

