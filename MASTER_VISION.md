# MASTER_VISION.md — NEXORA Gaming Studio

**Status:** authoritative product direction
**Document version:** 1.0
**Applies to:** NEXORA Gaming Studio 0.2.x (pre-1.0), Tauri 2 + Rust backend, React 19 frontend
**Last evidence review:** HEAD `63f9d21`, branch `freebuff/hi-where-is-my-chat-history-gone-84c82b25-…`
**Audience:** human developers, product planning, and future AI coding agents in this repository

---

## How to read this document

NEXORA is an existing, working application, not a greenfield specification. Every
capability claim below was checked against the tree at the HEAD named above, and
each one carries one of four states:

| Label | Meaning |
|---|---|
| **CONFIRMED** | Implemented and exercised by code paths that exist in this tree; where noted, verified by a test, a build, or a live desktop run. |
| **PARTIAL** | Code exists but the user-facing workflow, validation, or coverage is incomplete, or the behaviour is narrower than the vision requires. |
| **PLANNED** | Required by this vision and not yet implemented. |
| **OPPORTUNITY** | Optional future improvement, not a commitment. |

Rules for anyone editing this file:

1. Never upgrade a label without evidence (a command, test, build, or live run).
2. Never describe a planned capability as existing, and never describe a partial
   one as finished.
3. When a mission changes status, update the affected table row and the roadmap
   entry in the same change.
4. Do not copy claims from historical reports, release notes or handoff notes into
   this document without re-verifying them against the tree.

---

## 1. Executive Summary

NEXORA Gaming Studio is a free-first, paid-optional, offline-capable, agentic
game-production platform for the desktop. It takes a natural-language goal and
carries it as far as real, available tools can carry it — concepts, art, 3D
assets, materials, video, code, builds and engine delivery — inside one
dashboard, with real job records, real files on disk, and user control over the
decisions that matter.

What already exists (evidence in §19) is substantial:

- A durable, project-scoped job system (SQLite + WAL, claim semantics, retries,
  cancellation, quota parking, recovery) that every generator already runs on.
- Real local generation: Automatic1111 images, ComfyUI video, Blender turntable
  video, Hunyuan3D models, Blender mesh processing, material and texture work.
- Cloud options that are opt-in and fail over deliberately (Gemini images with
  same-attempt 429 failover to the local engine), with keys held by the user.
- Human approval gates enforced in the backend before deployment, with
  append-only approval records and asset provenance.
- A Dashboard (Studio Chat) that is already the primary workspace and already
  merges image, video, 3D, code and application work into one prompt surface.
- A deterministic router (`creation_factory`, `smart_brain`, `model_strategy`)
  that explains which method it chose and why, and refuses to invent providers.

What is not yet true — and is the work this vision defines:

- Smart Brain is a keyword classifier plus a planner over a small task
  vocabulary. It does not yet decompose goals into dependency-aware plans,
  assign specialized agents, supervise execution, inspect quality, and recover.
- Selection is not yet scored against live health, latency, cost and quota.
- The Dashboard is unified in navigation, but several specialized workspaces
  (3D approval, materials, jobs, providers) remain separate destinations instead
  of contextual panels inside the conversation.
- Quality checks exist per artifact type (GLB validation, image composition
  gate) but are not a general, inspectable quality assessment.
- Engine support is effectively Unity delivery plus Blender processing; other
  engines are adapters to be built, not features to be claimed.

The product statement that governs all of it:

> **ONE DASHBOARD. ONE SMART BRAIN. MULTIPLE INTELLIGENT AGENTS. COMPLETE GAME PRODUCTION.**

---

## 2. Product Identity

NEXORA Gaming Studio is a **universal game-development platform** that produces
real game content and real game code through whatever permitted execution method
is actually available on the user's machine and network.

It is defined by four inseparable traits:

1. **Production, not advice.** A request ends in files, jobs, assets, builds and
   verified results — or in a clear, honest blocker. Recommending a tool without
   executing available work is not production.
2. **Universal scope.** Characters, creatures, vehicles, weapons, equipment,
   props, furniture, buildings, architecture, environments, terrain, vegetation,
   materials, textures, UI elements, modular kits, animation and cinematic
   output, gameplay code and tools — in any art direction the user asks for,
   from photorealistic to low-poly, hand-painted, anime, stylized, historical,
   modern, abstract or user-defined.
3. **Free-first economics.** Free and local methods are preferred; paid services
   are available only with explicit user authorization, and never silently.
4. **One workspace.** The user experiences one dashboard with one brain. Internal
   modularity (separate providers, pipelines, approval services) is an
   implementation detail, not a tour of studios.

NEXORA is explicitly **not**:

- a chat front-end with generation buttons bolted on;
- a collection of disconnected generators sharing a sidebar;
- a provider-configuration dashboard;
- an assistant that only explains how something could be done;
- a single-genre or single-style generator (no cyberpunk-only, neon-only,
  vehicle-only or one-engine-only identity);
- a system that reports success it has not verified.

The premium visual identity belongs to the application. It does not constrain the
art direction of generated game assets, which follow the user's brief and the
project's own style guide.

---

## 3. Mission and Long-Term Vision

**Mission.** Give a solo developer, a small team or a studio the practical
capability of a full production pipeline — concept, asset, material, animation,
code, build, delivery — on hardware they already own, using free resources first,
without surrendering their projects to a cloud dependency.

**Long-term vision.** NEXORA becomes the environment where a game is actually
made: one conversational production surface backed by a brain that plans, a set
of specialized agents that execute, a quality system that inspects, and an
approval system that keeps the human in control of what matters (what is canon,
what ships, what costs money).

Success is measured by completed work, not by features listed:

- A user describes a goal and receives produced assets and code, with evidence.
- The same goal still produces useful work with the network disconnected.
- Nothing paid happens without an explicit yes.
- No output is presented as finished, tested or deployable unless it was
  inspected and recorded as such.
- A returning user's project context is already understood; settled decisions
  are not re-litigated.

---

## 4. Core Product Principles

These decide arguments. When two designs conflict, the earlier principle wins
unless a non-negotiable rule (§24) says otherwise.

1. **Truth over optimism.** An honest blocker is worth more than a green check
   that is not real. Queued is not rendered. Generated is not approved. Approved
   is not deployed.
2. **Extend, never duplicate.** The job system, approval services, provider
   registry, image pipeline, code agent and delivery layer are the substrate.
   New capability extends them.
3. **Free-first, paid-by-consent.** Local and free resources are preferred; paid
   usage is explicit, attributable and budgeted.
4. **Offline is a first-class mode, not an error state.** Losing connectivity
   narrows capability; it does not end the session.
5. **One brain, many workers.** A single orchestration layer owns planning and
   task ownership; agents never make conflicting independent project changes.
6. **Quality is a target, not a side effect.** "It generated" begins quality
   work; it does not prove it.
7. **Automate the routine, gate the consequential.** Routine steps run without
   prompting; destructive, costly or canon-defining steps require approval.
8. **Everything inspectable.** Every job, asset, approval and delivery carries
   provenance that can be opened and checked later.
9. **Provider-agnostic, engine-agnostic.** No part of the product may assume one
   vendor, one model or one engine.
10. **The user's machine is respected.** RAM, VRAM, disk and thermal reality
    outrank the wish to start a job now.
11. **Premium, legible interface.** Professional visual quality plus plain
    language about what is happening, why, and what is needed next.
12. **Honest scope.** Confirmed, partial, planned and opportunity are stated in
    the product as clearly as in this document.

---

## 5. Free-First, Paid-Optional and Offline Strategy

NEXORA supports three operating conditions. They are not a preference toggle;
they are the state of the world at execution time, and the router evaluates them
per request.

### 5.1 Online, free-first

When connectivity exists:

- Prefer genuinely free execution: local engines, open models, procedural
  generation, free API tiers the user actually has access to.
- Establish that a method is free from its terms, not from reachability. A
  reachable endpoint is not a free service.
- Rank candidates by suitability for the step (capability, quality, constraints)
  before convenience: the cheapest method that meets the quality bar wins.
- Track real restrictions: quota windows, rate limits, context limits, licence
  terms, permitted commercial use.
- Re-check availability before submitting work, not only when a settings page is
  opened.

### 5.2 Paid, user-authorized

Paid models, subscriptions and API tiers are supported, and are sometimes the
correct choice — a paid model may be the only one that meets the requested
quality.

Non-negotiable requirements:

- Explicit authorization precedes paid consumption. Silence is not consent.
- The user can see which provider is paid, what it will cost where cost is
  knowable, and what it is being used for.
- User budgets, caps and per-provider preferences are respected.
- Free alternatives that meet the bar are preferred even when a paid key exists.
- A free provider failing must never silently escalate to a paid one.
- Credentials stay in secure storage; they never appear in logs, UI surfaces,
  generated documents or error text.

### 5.3 Offline, local

When connectivity is absent:

- Continue with installed local engines (image, video, 3D, Blender), local LLMs,
  procedural generators, project inspection, coding, asset preparation,
  optimization and testing.
- Report capabilities that genuinely require the network as unavailable — with
  the reason and what would restore them.
- Preserve queued work, files and history across the transition.
- Never claim a local capability unless the required tool or model is installed
  and operational.

### 5.4 Readiness vocabulary (mandatory)

NEXORA must never collapse these into one "ready" boolean:

| Term | Meaning |
|---|---|
| **Installed** | The application, model file or CLI exists on disk. |
| **Configured** | NEXORA has an address, path, key or settings for it. |
| **Reachable** | A probe received a response from it. |
| **Operational** | It completed a real, capability-specific operation. |
| **Capable for this task** | It can perform the specific requested capability under current constraints. |

Current state: readiness is modelled in places (`capability_registry` with
job-evidence verification, `connectivity` with a cached probe, `providers` health
states, `model_registry` model inventory, `provider_probe`) but is not uniform
across providers. The Smart Brain image route is still a TCP "listening" probe,
so an A1111 that is up but missing the required checkpoint is reported as ready
by the router and fails later at job validation. Closing that gap is a planned
follow-up, not a completed feature.

### 5.5 Connectivity transitions

- Detect loss and return of connectivity without aggressive polling.
- On loss: keep local jobs running, pause work that genuinely needs the network,
  mark those jobs honestly, keep files and history intact.
- On return: re-evaluate provider availability, then resume eligible work.
- Never resubmit an already-submitted job; never duplicate a paid request.
- Record the transition in the job event stream so the user can reconstruct it.

**Status:** PARTIAL. `connectivity.rs` provides a cached probe; `remote_recovery`
and `offline_replay` modules exist; per-provider reachability and
transition-driven resumption are not unified.

---

## 6. Smart Brain Architecture

Smart Brain is the central intelligence and orchestration layer. It is the only
component allowed to decide *what runs, in what order, on what, and why*.

### 6.1 Responsibilities

- Understand intent from natural language, in any language the user writes.
- Classify the task and retrieve the project context it needs.
- Decompose the goal into a dependency-aware plan.
- Discover candidate providers, models and tools with real availability facts.
- Select the best permitted candidate combination per step — not a model by name,
  but a workflow: model + tool + settings + environment.
- Assign work to specialized logical agents and own the sequencing.
- Assess resources (RAM, VRAM, disk, concurrency) before dispatch.
- Execute, observe and record.
- Inspect outputs against the requested art direction and the quality bar.
- Diagnose failures; retry only what is safe; escalate the rest.
- Verify deliverables and report what was produced and what was not.
- Persist task and project memory so the next request starts informed.

### 6.2 Model vs tool vs engine

- A **model** reasons, generates, classifies or analyses (LLM, diffusion model,
  image-to-3D model, segmentation model).
- A **tool** performs an operation with deterministic effects (Blender CLI, a
  compiler, a linter, a test runner, a converter, a renderer, a file writer).
- An **engine** hosts finished content (Unity, Unreal, Godot) and is reached
  through adapters, never through the model layer.

Smart Brain composes workflows across all three. It must not satisfy a request by
naming a model when the task needs a tool, nor by running a tool when the task
needed a model's judgement.

### 6.3 Selection policy

Candidate scoring considers, in roughly this order:

1. Capability fit for the specific step.
2. Hard constraints (offline, hardware, licence, permissions, audit duty).
3. Expected quality against the requested art direction.
4. Cost — free before paid; paid only when authorized and budgeted.
5. Availability and reliability (operational evidence, recent failures, quotas).
6. Latency and resource consumption.
7. User preference and per-project overrides.

Scoring must be explainable. Every routing decision shown to the user states the
chosen method, the reason, and — when nothing qualifies — the blocker. The
existing `RoutingDecision` contract in `smart_brain.rs` already does this for the
simple case, and that property must survive the planner's growth.

### 6.4 Current implementation, precisely

- `creation_factory.rs` — method registry with capability gating. It advertises
  procedural asset generation, re-materialization, mesh processing, Blender video
  (`nexora.blender.video`) and image generation (`local.a1111`), each gated on
  real local dependency resolution, and exposes `image_provider_for_route`.
- `smart_brain.rs` (1,149 lines) — the Dashboard routing decision. Its module
  documentation states the design rule directly: classify with a deterministic
  keyword rule, ask `model_strategy::plan` for ordered candidates with evidence,
  invent nothing, and report unsupported when no candidate exists.
- `model_strategy.rs` — pure planner: `TaskKind::{Coding, Image, Video, Model3d}`,
  `Offers`, `plan() -> Vec<Choice>`. Partially implemented: four task kinds, some
  model strings hard-coded, no live scoring.
- Adjacent routing and guard modules: `routing.rs` (2,742 lines),
  `routing_preferences.rs`, `routing_feedback.rs`, `shadow_ranking.rs`,
  `capability_registry.rs`, `provider_probe.rs`, `resource_guard.rs`,
  `resource_pressure.rs`, `job_admission.rs`, `evidence_inspection.rs`.

**Status:** PARTIAL → **orchestration implemented (Phase 2)**. `orchestrator.rs`
is now the single authority: it classifies, builds a dependency-aware plan with
per-task agent ownership, binds the provider through exactly one producer per
capability, persists the plan and task graph (migration 034), and classifies
failures for retry. The image path executes end to end through it; 3D, video and
material plans are persisted but still submitted by their own surfaces. Remaining
for later phases: executing every plan stage through the orchestrator, live
evidence in scoring, and on-screen plan supervision. Contract:
`docs/phase2-orchestration.md`.

### 6.5 What Smart Brain must never do

- Invent a provider, model, capability, path or success state.
- Bypass `job_admission`, `resource_guard`, `gpu_guard` or an approval gate to
  make progress appear.
- Start heavy local services or download models without the appropriate resource
  check and user authorization.
- Switch to a paid provider because a free one failed.

---
## 7. Intelligent Agent Ecosystem

Smart Brain is one brain; agents are its workers. They are **logical roles**, not
mandatory separate applications and not separate chat windows for the user.

### 7.1 Agent roles

| Agent | Responsibility | Existing substrate |
|---|---|---|
| Orchestrator | Understands the goal, builds the plan, owns sequencing and task ownership | `smart_brain.rs`, `model_strategy.rs`, `creation_factory.rs` |
| Research agent | Finds references, engine documentation, provider terms and free options | `research.rs` (exists; scope narrower than vision) |
| Concept/image agent | Produces concept art and textures through the image pipeline | `image_generation.rs`, `image_adapters.rs`, `texture_providers.rs` |
| 3D generation agent | Turns an approved image into geometry | `hunyuan_generation.rs`, `model_registry.rs` |
| Mesh processing agent | Cleanup, repair, optimization, LODs, GLB export | `blender.rs`, `blender_adapter.rs`, `model3d_processing.rs` |
| Material agent | UV inspection, texture application, material outputs | `material_texture.rs`, `rematerialize.rs` |
| Video agent | Turntables, cinematics, environment previews, encodes | `video_generation.rs`, `blender_video.rs`, `video_validation.rs` |
| Coding agent | Reads project files, plans, writes, builds, tests | `code_agent.rs`, `code_workspace.rs`, `command_exec.rs` |
| Validation agent | Structural checks, evidence inspection, quality gates | `model3d_validation.rs`, `evidence_inspection.rs`, `evidence_integrity.rs` |
| Delivery agent | Engine preparation, approved-only copy, manifests | `engine_delivery.rs`, `engine_state.rs`, `unity_scripts.rs` |
| Memory agent | Project context, decisions, prior outcomes | project DB, `chat_history.rs`, `workspace_files.rs` |

**Status:** PARTIAL → **ownership recorded (Phase 2)**. Every capability now has
exactly one owning role, asserted by test, and every persisted task names its
owner, dependencies, provider and state. Image, 3D, mesh, material, video, code,
quality and delivery roles appear in real plans; research has no plan task yet.
The image path is the first fully orchestrated flow: routed, planned, persisted,
submitted through the existing image job, observed from the job record, and
gated on the existing approval. Executing every stage through the orchestrator
(not just the image stage) remains Phase 3 work.

### 7.2 Coordination contract (mandatory)

1. **Single owner per task.** Each task in a plan has exactly one owning agent at
   a time; hand-off is explicit and recorded.
2. **No conflicting writes.** Agents never edit the same files or assets
   concurrently. Where contention is possible, the orchestrator serializes.
3. **Shared, scoped context.** Agents receive the project facts they need
   (paths, style guide, approved assets, constraints) — not the whole history.
4. **Validation between stages.** A downstream agent refuses input that failed its
   upstream validation instead of silently repairing it into something else.
5. **Recorded execution.** Every agent step appends to the job/event record with
   the model or tool used, the reason, the outcome, and any artifact hashes.
6. **Bounded autonomy.** An agent that cannot proceed stops and reports; it does
   not invent a workaround that changes project canon, spends money, or deletes
   user work.

### 7.3 Agent lifecycle

```
plan step -> select candidate -> admit (resource/permission) -> execute
   -> observe -> validate -> (pass) hand off  |  (safe defect) repair + revalidate
   -> (unsafe/failed) stop, classify, report
```

Recovery is allowed for defects that are safe and reversible (a mesh that needs a
recalculated normal, a render that needs a retry inside the attempt budget). It is
not allowed for defects that would hide a failure, alter approved canon, or spend
money.

---

## 8. Unified Dashboard Experience

The Dashboard is the primary production workspace. Image, video, 3D, materials,
code and delivery are reachable from one conversational surface; the user should
not have to travel between studios to complete an ordinary task.

### 8.1 Current state

**CONFIRMED (navigation and intent).** `src/pages/workspaces.ts` defines
`studio-chat` as *"Dashboard"*: "One prompt for everything: images, videos, 3D
assets, and any application — web, Android APK, Flutter, desktop, games — with the
Code Studio (files, editor, build & run) docked right inside." `code-studio` is
marked `visibleInSidebar: false` because it is merged into the Dashboard. The
Studio Chat page already owns the chat pipeline, provider/model picker and
`StudioOperationsPanel`, and now also hosts `SmartBrainImagePanel`.

**PARTIAL (contextual depth).** 3D review/deployment, materials, jobs and
providers are still separate sidebar destinations. Their function is correct;
their *placement* is not yet the contextual-panel experience this vision requires.

**PLANNED.** Contextual inline surfaces inside the conversation: interactive 3D
preview, inline video playback with real artifacts, code diffs with build/test
output, job timelines with live status, approval cards, and provider/blocker
explanations attached to the message that caused them.

### 8.2 Requirements

- One central prompt/input area; no "which studio first?" decision for ordinary
  work.
- Context-aware actions that appear because they are relevant, not as a wall of
  buttons.
- Inline previews: images, interactive 3D (existing `Model3dViewer` and Three.js
  viewer), video playback, code diffs, test and build results, logs.
- Live task state: queued, running, blocked, failed, completed — from real job
  records, never optimistic guesses.
- Project-aware answers: the current project, its assets, its constraints and its
  last decisions are already in context.
- Advanced controls available on demand (exposure settings, seeds, checkpoints,
  provider overrides, engine targets) without cluttering the default flow.
- Premium, consistent, responsive, accessible UI. The existing design system
  (`.studio-panel`, buttons, error banners, status chips) is the baseline to
  extend, not replace.

### 8.3 Preservation rule

Existing specialized workspaces may remain reachable (deep links, advanced use,
debugging). They must not be the *required* route for normal production, and
their functionality must not be discarded during consolidation. Removing a
workspace is acceptable only when its capability is fully present and verified in
the Dashboard.

---

## 9. Universal Game Asset Factory

NEXORA produces professional game assets for any genre and any art direction.

### 9.1 Supported categories (non-exhaustive)

Characters, creatures, vehicles, weapons, equipment, props, furniture, buildings,
architecture, environments, terrain, vegetation, materials, textures, UI elements,
modular game-ready kits, and user-defined categories.

### 9.2 Supported art directions (non-exhaustive)

Photorealistic, stylized, cartoon, anime, realistic, low-poly, hand-painted,
fantasy, sci-fi, historical, modern, abstract, and user-defined styles. No default
genre may leak into generation settings or prompt construction.

### 9.3 Pipeline stages

1. Understand the requested asset and its gameplay role.
2. Interpret art direction, scale, era, material language and target engine.
3. Generate or obtain a concept/reference image where useful.
4. Evaluate the concept against the brief (and the composition gate where the
   image will feed 3D).
5. Generate or obtain geometry through the best available permitted method.
6. Clean and optimize geometry (repair, normals, scale, topology sanity).
7. Prepare materials, PBR values and textures.
8. Produce or fix UVs when the pipeline requires them.
9. Produce LODs where the target pipeline benefits.
10. Prepare collision/physics-relevant data where applicable.
11. Validate the output structurally and visually.
12. Present the artifact for review with its provenance.
13. Prepare delivery in the target engine's expected form.

### 9.4 Current mapping

| Stage | Substrate | Status |
|---|---|---|
| Concept image | `image_generation.rs` + A1111 / Gemini | CONFIRMED |
| Image→3D | `hunyuan_generation.rs` (local Hunyuan3D CLI/HTTP) | CONFIRMED |
| Cleanup/repair/optimize/LOD/GLB | `blender.rs`, `model3d_processing.rs` | CONFIRMED |
| Materials/textures | `material_texture.rs`, `texture_providers.rs` | CONFIRMED |
| Re-materialization | `rematerialize.rs` | CONFIRMED |
| Structural validation | `model3d_validation.rs` | CONFIRMED |
| Review + approval | `asset_approvals`, `ImageApprovalPage`, `Model3dReviewPage` | CONFIRMED |
| Procedural assets | procedural factory options + creation factory methods | PARTIAL |
| Universal category/style coverage | prompt + preset layer | PARTIAL — coverage is broad but not evaluated per category |
| Automatic best-method choice per category | Smart Brain | PLANNED |

Reuse rule: no second image pipeline, no second job system, no second approval
path. Any new asset capability enters through the existing job types and the
existing approval services.

---

## 10. AAA Quality Standards

NEXORA targets the highest quality the available tools and hardware can actually
achieve, by default. "AAA" is a quality bar, not a genre and not photorealism.

### 10.1 Gaming asset quality dimensions

Visual fidelity; shape and proportion accuracy; geometry quality and topology
suitability; mesh integrity; clean normals; UV quality; material quality and PBR
consistency; texture detail and resolution; surface quality; lighting and shading
behaviour; scale correctness; engine compatibility; LOD quality; collision
suitability where relevant; performance and memory cost; freedom from artifacts;
and consistency with the requested art direction.

### 10.2 Code quality dimensions

Correctness; maintainability; architecture fit; security; performance; error
handling; tests that actually exercise the change; compatibility; integration with
existing modules; and real runtime behaviour rather than compilation alone.

### 10.3 Video quality dimensions

Composition; camera movement; lighting; animation; frame consistency; resolution;
encoding and playback compatibility; absence of artifacts; and honest reporting of
what was rendered (duration, fps, frame count, file size).

### 10.4 Quality process (mandatory)

1. Select the best permitted method and the highest practical settings the
   hardware sustains.
2. Run the task; never infer the outcome from submission.
3. **Inspect** the artifact with the checks appropriate to its type.
4. Repair safe, reversible defects, then **inspect again**.
5. Report what passed, what failed, and what could not be checked.
6. Never label an output "AAA-ready" because generation succeeded.

### 10.5 Current state

**CONFIRMED:** structural GLB validation, image composition gate for 3D-source
intent, video validation, asset checksums and provenance, backend re-check of
approval status before delivery, and inspection/evidence modules
(`evidence_inspection.rs`, `evidence_integrity.rs`, `calibration_evidence.rs`,
`latency_evidence.rs`, `retry_evidence.rs`, `cost_evidence.rs`).

**PARTIAL:** quality assessment is per-artifact and binary; there is no unified
quality record attached to an asset that a user or a future agent can read.

**PLANNED:** a quality report per artifact (dimensions above, with the checks
that ran), automatic repair loops with bounded attempts, and honest capability
statements when the available method cannot meet the requested bar.

---

## 11. Automatic Execution and Approval Policy

NEXORA is an autonomous production assistant: once the goal is clear and within
authorized scope, it runs the routine work without asking.

### 11.1 Routine work that must not require approval

Planning; task decomposition; provider discovery; model and tool selection;
generation; intermediate processing; Blender cleanup; optimization; quality
inspection; tests; safe error recovery; artifact preparation; reporting.

### 11.2 Mandatory protections (never removed for automation)

1. **Image approval** remains required before image→3D handoff wherever that
   workflow requires it.
2. **Final 3D approval** remains required before deployment.
3. **Paid usage** requires explicit authorization.
4. **Destructive or high-impact project changes** require appropriate permission.
5. **Overwrite/delete of user work** is protected.

### 11.3 Implementation reality

Approval is enforced in the backend, not only in the UI: `asset_approvals` records
decisions, and `asset_delivery.rs` re-checks the asset's processing and approval
status before copying anything to an engine target. The Smart Brain image panel
(`63f9d21`) approves through the existing command and never auto-approves or
auto-starts 3D. Any change that weakens a backend gate to simplify a UI flow is a
product defect.

**Provenance (Phase 1, migration 033 — CONFIRMED).** An approval row now names who
decided it. `actor_type` is `user`, `system` or `legacy`; a system decision must
carry the `consent_id` of a live autonomy grant, and every mandatory gate reads
the `valid_asset_approvals` view, which refuses a system row without its consent
and a row whose `approval_stage` does not match the gate. Autonomy is an explicit
choice on a consent card (“Run autonomously” / “Review each step”), persisted for
one plan with a 30-minute expiry and revoked when the flow ends; it never
approves anything by itself, and it does not grant paid spending. Rows written
before migration 033 are labelled `legacy` rather than `user`, because their
provenance cannot be reconstructed. `docs/approval-provenance.md` is the
contract.

Governing statement:

> **QUALITY FIRST. AUTOMATION FIRST. ESSENTIAL APPROVALS ALWAYS.**

---

## 12. Coding and Game Development Factory

Coding is first-class inside the Dashboard, not a side tool.

### 12.1 Scope

New systems and gameplay mechanics; UI implementation; character controllers; AI
behaviour; physics; inventory; combat; multiplayer features; architecture;
bug fixes; refactoring; optimization; integration; tests; build preparation.

### 12.2 Required workflow

1. Understand the feature or defect.
2. Inspect the relevant project context (files, existing patterns, constraints).
3. Plan the change; identify dependencies and affected files.
4. Make the change within the project sandbox.
5. Run the relevant checks and tests.
6. Diagnose failures from real output.
7. Recover safely within a bounded attempt budget.
8. Verify actual behaviour.
9. Present the diff, the commands run, the results, and remaining limitations.

Never claim code was written or tested when it was not. Never weaken a test, skip
a check or suppress a warning to make a result look green.

### 12.3 Current state

**CONFIRMED:** `code_agent.rs` implements a plan → `read_files` → `write_files` →
`finalize` tool loop with an `ask_user` escape, one tool call per turn,
project-root-sandboxed writes, a SQLite run/step/check/write audit trail, and
provider auto-fallback. `CodeStudioPage` exists and is merged into the Dashboard;
`code_workspace.rs`, `command_exec.rs`, `workspace_files.rs` provide the
file/build/run substrate. `rea_integration.rs` detects the local `rea` CLI for
reverse-engineering analysis, with every REA command approval-gated.

**PARTIAL:** the agent is invoked per-run, not scheduled by Smart Brain; it has no
multi-task plan ownership and no automatic test-selection strategy beyond the
checks it is told to run.

---

## 13. Video and Animation Production

Video output is part of the unified production workflow, not a separate product.

### 13.1 Scope

Asset turntables; orbit and cinematic camera moves; flythroughs; environment
previews; animation previews; scene renders; promotional clips; trailers;
procedural cinematics; engine captures; and user-defined clip types.

### 13.2 Requirements

- Real outputs on disk with recorded parameters (resolution, fps, duration, frame
  count, encoder, byte size).
- Inline playback of the real artifact, plus persisted job history.
- Queued is never reported as rendered; a job with no output path is a failure.
- Encoding and playback compatibility checked before the result is presented as
  deliverable.

### 13.3 Current state

**CONFIRMED:** ComfyUI video generation (`video_generation.rs`,
`comfy_progress.rs`); Blender turntable/camera video (`blender_video.rs`, plan
`nexora.blender.video`), live-verified with a real 320×180 clip; video details and
playback in the Jobs page (`src/services/blenderVideo.ts`, `<video>` element);
video validation (`video_validation.rs`); engine video preview component.

**PARTIAL:** playback is available in job detail surfaces, not inline in the
conversation for every video-producing path.

**PLANNED:** cinematic planning (shot list → renders → assembly), engine-based
capture, and clip-level quality review.

---

## 14. Engine-Agnostic Architecture

NEXORA must not be locked to one engine. Engines and exchange formats are
adapters behind a stable internal contract.

### 14.1 Targets

Unity, Unreal Engine, Godot, Blender (as production tool), and other installed or
supported engines and formats. Detection where technically possible; nothing
assumed present.

### 14.2 Required capabilities per engine adapter

- Detect the installation and its version.
- Prepare assets in the engine's expected form (scale, axes, materials, LODs).
- Export in a compatible format.
- Integrate into a project path chosen and validated by the user.
- Validate the integration (files landed, manifest, checksums).
- Apply engine-specific optimization where applicable.
- Report honestly what is and is not supported for that engine.

### 14.3 Current state

**CONFIRMED:** Unity delivery — named multi-project targets with traversal
validation, atomic copy, manifest, checksum verification, idempotent re-delivery,
`unity_deliveries` records (`asset_delivery.rs`, `unity_scripts.rs`); a Unity UPM
import package prototype exists under `unity/com.nexora.asset-importer`
(auto-import + verification; desktop-side write-back still pending, per README).
`engine_delivery.rs`, `engine_state.rs`, `engine_logs.rs`, `engine_timeline.rs`
provide the general delivery/state substrate. Godot and Unreal are named in code
paths (engine delivery, code agent context) but are **not** verified integrations.

**PLANNED:** first-class Godot and Unreal adapters, generic format exchange
(FBX/USDZ and similar), and per-engine quality/optimization rules.

---
## 15. Provider and API Ecosystem

NEXORA ships an extensible provider architecture so new models and services can be
added without rewriting Smart Brain or the application.

### 15.1 Requirements

- Local inference providers, cloud APIs, free tiers and user-authorized paid
  services in one model, distinguished by real attributes.
- A provider manifest/descriptor covering capabilities, transport, health check
  type, hardware requirements, licence metadata and permissions.
- Capability discovery (what this provider can do, at what size/resolution/kind).
- Health and operational state per provider, with evidence.
- Secure key storage and never rendering secrets into UI, logs or documents.
- Model catalogues that come from the provider where possible (see A1111
  inventory) instead of hard-coded lists.
- Explicit fallback chains, including the existing rule that a 429 fails over to
  a local engine in the same attempt rather than burning retries.
- Pricing/cost metadata where knowable, surfaced before paid execution.
- Per-provider limitations recorded (context window, max resolution, batch caps,
  rate/window quotas) and respected by the planner.

### 15.2 Current state

**CONFIRMED:** `providers.rs` (capability enum, manifest schema, compatibility
matrix, health states, validate helpers), `capability_registry.rs` (claims with
job-evidence verification), `model_registry.rs` (provider model inventory, e.g.
A1111 `/sdapi/v1/sd-models`), `provider_probe.rs`, `provider_orchestrator.rs`,
`runtime_manager.rs`, `comfy_progress.rs`, `openrouter.rs`, `llm.rs` (Gemini /
OpenAI / Anthropic / OpenAI-compatible / local), `llama_local.rs` (local GGUF),
`image_adapters.rs`, `texture_providers.rs`, quota parking in `jobs.rs` with the
`provider_quota_windows` table.

**PARTIAL:** manifest `validate()` intentionally rejects enabled non-mock
providers, so real providers are registered through bypass helpers — an
inconsistency that must be documented or resolved before the registry is extended.
Readiness granularity (§5.4) is not uniform. Per-task execution records (intent,
chosen model, reason, fallback chain, latency, tokens/cost) are not yet a single
queryable record.

**PLANNED:** a provider SDK-style extension point with tests, cost/limit metadata
used by the scorer, and a first-class "why this provider" explanation in the
Dashboard for every dispatched job.

---

## 16. Project Memory and Context

NEXORA must remember enough about a project to avoid asking for what it already
knows.

### 16.1 Scope of memory

Current project and its structure; existing assets and their provenance; style
guide and art direction; previous decisions and approved canon; current and
pending tasks; tool and provider history for this project; known constraints
(hardware, engine version, target platform); previous errors and their recovery
outcomes.

### 16.2 Requirements

- Scoped: memory belongs to a project (and optionally a workspace), not to a
  global blob.
- Bounded: context assembled per request from relevant facts, not the entire
  history pasted in.
- Auditable: the user can see which project facts informed an answer or plan.
- Secure: no secrets, keys or unrelated project data leak across scopes.
- Durable: survives restarts, crashes and connectivity transitions.
- Correctable: the user can fix a wrong remembered fact, and the correction
  sticks.

### 16.3 Current state

**CONFIRMED:** per-project SQLite database with `assets`, `asset_provenance`,
`asset_approvals`, `jobs`, `job_events`, `code_agent_runs/steps/checks`,
`unity_deliveries`, `model`, `schema_version`; chat history persistence
(`chat_history.rs`); workspace file listing (`workspace_files.rs`); asset index
(`asset_index.rs`).

**PARTIAL:** project memory exists as records; what Smart Brain recalls per request
is assembled ad hoc, and there is no single "project brief" object consulted by
planning.

**PLANNED:** a project brief assembled from canon decisions, style, targets and
constraints, consulted by the planner and updated as work completes.

---

## 17. Resource Intelligence

NEXORA must plan against the machine it is on.

### 17.1 Signals

CPU; GPU and vendor; VRAM total and free; RAM total and available; disk free;
pagefile/virtual memory; running processes relevant to the task; model memory
requirements; concurrent job count; measurable thermal or performance throttling
where available.

### 17.2 Required behaviour before heavy work

1. Estimate the requirement of the intended operation.
2. Inspect current capacity.
3. Decide whether it is safe now, safe serialized, or not safe.
4. Choose the execution strategy (reduce settings, queue, or decline).
5. Avoid unnecessary concurrency (one GPU-heavy engine at a time unless proven
   safe).
6. Queue or defer when required, with a stated reason and expected condition.
7. Explain resource blockers honestly, with numbers where available.

Never bypass an existing resource gate to make a task appear successful. Never
start heavy model downloads or generation without the appropriate authorization
and resource check. Demand-start heavy local services; shut them down when the
work is done rather than leaving VRAM occupied indefinitely.

### 17.3 Current state

**CONFIRMED:** `hardware.rs` (CPU/GPU/RAM/disk snapshot via CIM and NVIDIA-SMI),
`resource_guard.rs` (343 lines), `resource_pressure.rs`, `job_admission.rs`,
`gpu_guard.rs` (`GenerationGuard` parking A1111 while ComfyUI generates, with a
minimum restart gap), Hunyuan VRAM preflight in `jobs.rs`, provider compatibility
checks against `HardwareSnapshot`.

**PARTIAL:** arbitration covers the A1111↔ComfyUI pair well but not all
GPU-heavy providers; admission decisions are not uniformly surfaced to the user
as a scheduled-for-resources state.

**PLANNED:** a single resource scheduler that owns VRAM budgets across all
providers, with queued-for-resources as a first-class, explainable job state.

---

## 18. Security and Reliability

### 18.1 Assets to protect

User projects and source code; generated assets; project databases; API keys and
provider credentials; local files outside the project; engine projects; user
settings and history.

### 18.2 Principles

- Least privilege in the Tauri capability model and in provider access.
- Safe file operations: canonicalization, traversal checks, project-root
  confinement, atomic writes/copies where it matters.
- Explicit authorization for sensitive actions (money, deletion, overwrite,
  engine writes).
- Secret management: keys stored securely, never logged or rendered; a secret
  scan gate exists (`npm run secrets:check`).
- Input validation at the boundary (typed IPC payloads, manifest validation,
  path validation, size/format checks).
- Reliable job state transitions: legal transitions enforced, no state invented
  by the UI, recovery after interruption.
- No fake status, progress, readiness, output path or success report.
- Execution logs sufficient to reconstruct what happened (`job_events`, jsonl
  application log, orchestration logs), exportable for diagnosis.

### 18.3 Reliability rules

- Every long operation is a recorded job with an owner and a terminal outcome.
- Cancellation is requested and observed, not assumed.
- A crash or restart must leave the queue recoverable and assets consistent.
- Partial artifacts are never promoted to approved status.
- Autonomous execution is observable: the user can always answer "what is it
  doing, and why?".

**Current state:** CONFIRMED for the job queue, traversal protection, atomic
delivery, approval re-checks and secret scanning; the application log and
diagnostics page exist. PARTIAL for end-to-end audit of provider calls per task.

---

## 19. Existing Implementation Status

Evidence reviewed for this document: `README.md`, `HANDOFF.md`,
`docs/SMART_AI_BRAIN_AUDIT.md`, `docs/offline-self-coding.md`,
`src/pages/workspaces.ts`, `src/pages/navigation.ts`, the module inventory of
`src-tauri/src/` (≈70 modules), the page inventory of `src/pages/`, and the recent
commit history on this branch. Per-module internals were read only where a claim
depends on them.

Repository facts at this HEAD: version `0.2.13`; Tauri 2 + Rust 2024 backend;
React 19 + Vite 7 + TypeScript frontend with `three` for 3D viewing; SQLite via
`rusqlite` with per-project databases and 31 migration files; frontend test suite
in Vitest; Rust tests run through the patched `test:rust` wrapper (bare
`cargo test` crashes on Windows without the embedded manifest — use the wrapper).

### 19.1 A — CONFIRMED existing capabilities

| Capability | Evidence |
|---|---|
| Desktop shell, typed IPC, system dialogs | `src-tauri/src/main.rs`, `lib.rs`; Tauri 2 |
| Per-project SQLite with WAL and migrations | `project.rs`, `src-tauri/migrations/` (31 files) |
| Durable job queue: claim, transition, cancel, retry, recovery | `jobs.rs`, `job_creation.rs`, `job_guard.rs`, `job_admission.rs` |
| Quota parking with deterministic windows | migrations + `provider_quota_windows`, `QUOTA_PARK_HORIZON_MS` |
| A1111 image generation (txt2img/img2img), loopback-only | `image_generation.rs`, `image_adapters.rs` |
| Gemini cloud image with same-attempt 429 failover to local | README (0.2.14-era fix), `image_generation.rs` |
| ComfyUI video generation (history polling, progress) | `video_generation.rs`, `comfy_progress.rs`, `comfy_progress` cmd |
| Blender video (turntable/camera) with real MP4 output | `blender_video.rs`; live-verified render (12–24 frames, 320×180) |
| Hunyuan3D local generation | `hunyuan_generation.rs`, `model_registry.rs` |
| Blender processing: cleanup, repair, optimize, LODs, GLB export | `blender.rs`, `blender_adapter.rs`, `model3d_processing.rs` |
| GLB structural validation | `model3d_validation.rs` |
| Three.js interactive viewer + video preview component | `Model3dViewer`, `AssetVideoPreview` components |
| Approve / reject / reprocess with backend re-check before delivery | `asset_approvals` + `valid_asset_approvals`, `asset_delivery.rs`; provenance and autonomy consent in `approval.rs`, migration 033 (`docs/approval-provenance.md`) |
| Unity multi-target approved-only delivery (manifest, checksums) | `asset_delivery.rs`, `unity_scripts.rs`; UPM prototype in `unity/` |
| Provider registry with capabilities, compatibility, health | `providers.rs`, `capability_registry.rs`, `provider_probe.rs` |
| Hardware detection and resource guards | `hardware.rs`, `resource_guard.rs`, `resource_pressure.rs`, `gpu_guard.rs` |
| Studio Chat / Dashboard with multi-provider LLM and pipeline intents | `StudioChatPage.tsx`, `llm.rs`, `chat_router.rs` |
| Local code agent with sandboxed writes and audit tables | `code_agent.rs`, `code_workspace.rs` |
| Code Studio merged into the Dashboard (deep links retained) | `workspaces.ts` (`code-studio` hidden), `CodeStudioPage.tsx` |
| REA CLI detection, approval-gated commands | `rea_integration.rs` |
| Smart Brain router with explainable decision, no invented providers | `creation_factory.rs`, `smart_brain.rs`, `model_strategy.rs` |
| Smart Brain image panel: route → submit → poll → preview → approve | `SmartBrainImagePanel.tsx`, `smartBrainImage.ts` (commit `63f9d21`) |
| Materials/texture studio with separate approved output | `material_texture.rs`, `MaterialStudioPage.tsx` |
| Connectivity probe (cached, non-aggressive) | `connectivity.rs` |
| Diagnostics: logs export, engine recovery view | `diagnostics.rs`, `DiagnosticsPage.tsx` |
| Secret scan gate | `npm run secrets:check` |

### 19.2 B — PARTIALLY implemented capabilities

| Capability | What exists | What is missing |
|---|---|---|
| Smart Brain orchestration | Keyword classification + 4-task planner + explainable decision | Goal decomposition, dependency plans, agent assignment, supervision |
| Model/tool scoring | Static ordered candidates with evidence | Live health/latency/cost/quota in the score |
| Task classification | `TaskKind::{Coding, Image, Video, Model3d}` | Materials, engine delivery, research, QA, multi-step goals |
| Provider readiness | Health states, capability claims, job-evidence verification | Uniform installed→configured→reachable→operational→capable ladder |
| A1111 readiness for routing | TCP listening probe | Checkpoint-level readiness (`model_registry::a1111_inventory` unused by router) |
| Unified Dashboard | One prompt surface, image panel mounted, Code Studio docked | Inline 3D/video/diff/job-timeline surfaces; contextual panels for review and delivery |
| Agent ecosystem | Each capability exists as commands | Coordination, ownership, shared scoped context, validation between stages |
| Quality system | Per-artifact validation checks | Readable quality report per artifact; repair loops with bounded attempts |
| Offline mode | Local engines + local LLM provider + docs (`offline-self-coding.md`) | Per-provider offline state, transition-driven pause/resume, offline capability report in UI |
| Engine adapters | Unity delivery verified; Blender processing | Godot/Unreal adapters; generic format exchange; engine-specific optimization |
| Project memory | Rich DB records, chat history | Project brief consulted by planning |
| Resource scheduling | Guards, admission, GPU arbitration for A1111↔ComfyUI | Whole-machine VRAM budget; explainable queued-for-resources state |
| Coding factory | Sandboxed tool loop with audit trail | Task-level planning, automatic check selection, integration with the orchestrator |
| Video in Dashboard | Job detail playback, real artifacts | Inline conversation playback for every video path; cinematic planning |

### 19.3 C — PLANNED capabilities (not implemented)

- Smart Brain goal decomposition with dependency-aware plans and agent dispatch.
- Agent coordination contract enforced in code (task ownership, no conflicting
  writes, inter-stage validation, recorded execution per step).
- Scored candidate selection fed by live evidence (health, latency, quota, cost).
- Paid-usage consent flow with budgets, cost display, and an audit record.
- Unified readiness ladder surfaced consistently in every provider surface.
- Inline contextual 3D/video/code/job surfaces inside the Dashboard.
- Quality reports attached to artifacts, with bounded repair loops.
- Offline capability report and transition-driven job pause/resume.
- Godot and Unreal adapters; generic format exchange; engine-specific optimization.
- Project brief object consulted by planning.
- Whole-machine resource scheduler with VRAM budgets.
- Cinematic planning (shot list → renders → assembly) and engine capture.
- Per-task execution record: intent, chosen method, reason, fallback chain,
  latency, cost.

### 19.4 D — LONG-TERM OPPORTUNITIES (not commitments)

See §25. They are recorded to prevent them from being mistaken for roadmap
commitments.

### 19.5 Known unknowns and discrepancies

- The Phase 1 audit (`docs/SMART_AI_BRAIN_AUDIT.md`, 2026-11-18, HEAD `6ba24e6`)
  measured 99 `#[tauri::command]`s in `lib.rs`; the count has grown since. Treat
  module and command inventories in that audit as a snapshot, not current truth.
- That audit also recorded a path discrepancy: the plain repository checkout
  (`C:\Users\Mak Tech\nexora-game-studio`, branch `main`) is older than this
  worktree. Development happens here; do not audit or patch `main` and assume it
  reflects the running app.
- The local LLM provider slot was configured but its engine was not listening at
  audit time; `docs/offline-self-coding.md` describes the offline coding mode as a
  capability of the application when the local model is installed. This document
  therefore treats offline coding as CONFIRMED in code and conditional on the
  local model actually being installed and operational.
- The Smart Brain image success path (completed generation → preview → approval
  click on a real asset) has not been live-verified; only the blocker path was
  verified on a real binary (`63f9d21`). This is a verification gap, not a known
  defect.
- `providers.rs::validate()` rejects enabled non-mock providers while the
  application registers real providers through bypass helpers; the intent behind
  that split is undocumented.

---

## 20. Architecture Direction

The architecture direction is **extend and consolidate**, never rewrite.

### 20.1 Layers

```
Dashboard (React)  — one conversational surface, contextual panels
        │ typed IPC (Tauri commands, no ad-hoc strings)
Smart Brain        — intent → plan → candidate scoring → dispatch → supervise
        │
Agents (logical)   — image, 3D, mesh, material, video, code, validation, delivery
        │
Execution substrate — job queue, admission, resource/GPU guards, approval gates
        │
Adapters           — A1111, ComfyUI, Hunyuan3D, Blender, local LLM, cloud APIs
        │
Project store      — SQLite (jobs, assets, provenance, approvals, deliveries), files
```

### 20.2 Rules

1. New capability is a new *method* in `creation_factory` plus a handler that uses
   existing job types — not a new job system.
2. New providers register through the registry and declare capabilities; Smart
   Brain never hard-codes a provider id for selection logic (existing hard-coded
   strings in the planner are debt to remove, not a pattern to copy).
3. Every dispatched operation is a job with an owner, events, and a terminal
   state; the UI reads status from the backend and never from optimism.
4. Approval decisions live in the backend and are re-checked at the moment of
   consequence (delivery, deployment).
5. The Dashboard consumes a stable "routing decision + job status + artifact"
   shape; new surfaces render that shape instead of inventing their own.
6. Provider- and engine-specific knowledge lives in adapters and manifests, not
   in the UI or in Smart Brain's decision logic.
7. Anything that can fail is reported as data (status, reason code, evidence),
   not as a string the UI has to parse.

### 20.3 Anti-patterns (explicitly forbidden)

- A second image or video pipeline "for the Dashboard".
- A second approval mechanism, or an approval flag the UI can set directly.
- Polling loops per component that duplicate the job query the rest of the app
  already uses.
- Optimistic success states ("probably done") in any surface.
- Hard-coding a model name, provider id or engine path into decision logic.
- Silent fallbacks between free and paid providers.

---

## 21. User Experience Principles

1. **One place.** Ordinary work starts and finishes in the Dashboard.
2. **Plain truth.** Every state has a human-readable meaning: queued, running,
   blocked (with reason), failed (with reason and next step), completed (with the
   artifact).
3. **Explain decisions.** When a method is chosen, say which and why; when none
   qualifies, say what is missing and how to fix it (example already shipped: the
   router's "no Automatic1111 API is listening yet; start the local server…").
4. **Preview reality.** Show the actual artifact — image, model, clip, diff —
   never a placeholder standing in for a result.
5. **Progress that means something.** Percentages only where the provider reports
   real progress; otherwise an honest indeterminate state.
6. **Reversible where possible.** Destructive actions confirm; overwrites are
   avoided by producing new artifacts.
7. **Advanced on demand.** Seeds, checkpoints, sampling, provider overrides and
   engine targets appear when asked for, with sane defaults.
8. **Premium consistency.** One visual language: existing panel, chip, banner and
   button components extended rather than new styles invented per feature.
9. **Accessible.** Keyboard paths, focus management, readable contrast, semantic
   roles, status announced through live regions where appropriate.
10. **No dead controls.** A control either does something real or is not shown;
    a disabled control says why.
---

## 22. Phased Roadmap

Phases are dependency-ordered planning categories, not deadlines. Each phase
states its objective, the existing infrastructure it must reuse, the work
required, its dependencies, and how completion is verified. A phase is complete
only when its acceptance criteria are demonstrated — a passing test, a build, or a
live desktop run — not when its code is merged.

### Phase A — Consolidation and evidence baseline

**Objective.** Make the current system's status trustworthy and make the running
build match the repository, before adding capability.

**Existing infrastructure.** Job queue, approval services, router, provider
registry, test suites, audit documents.

**Required work.**
- Keep this document's status tables current; every capability claim cites
  evidence.
- Close the branch/main divergence documented in §19.5 so audits target the build
  that ships.
- Verify the remaining unverified paths of shipped work (for example: Smart Brain
  image success path — completed generation, preview, approval on a real asset).
- Record a baseline: Rust test count, Vitest count, typecheck, build, and one live
  smoke run per generator.

**Dependencies.** None.

**Acceptance criteria.** Baseline recorded with commands and results; every
CONFIRMED row in §19.1 has evidence attached; no capability is labelled from a
historical report alone.

**Verification.** `npx tsc --noEmit`, `npx vitest run`, `npm run test:rust`,
`npx tauri build --no-bundle`, plus one live run of the built binary.

### Phase B — Unified Dashboard integration

**Objective.** Ordinary production happens in one conversation, with contextual
surfaces instead of separate studios.

**Existing infrastructure.** `StudioChatPage` (Dashboard), `SmartBrainImagePanel`,
`studioRoutes`/`publicStageRoutes`, `Model3dViewer`, video preview component,
`JobsPage` detail sections, `StudioOperationsPanel`.

**Required work.**
- Mount contextual panels for 3D review, material/texture, delivery and job
  detail inside the Dashboard, driven by the artifacts a conversation produced.
- Inline artifact surfaces: real images, interactive 3D, video playback, code
  diffs with build/test output, job timeline with live status.
- Explain routing decisions in the conversation for every dispatched job.
- Keep the standalone workspaces reachable by deep link; do not delete capability.
- One job-status read path for the whole UI (no per-component polling loops).

**Dependencies.** Phase A (a trustworthy baseline).

**Acceptance criteria.** A user can go from prompt to approved, delivered asset
without leaving the Dashboard; every inline surface reads real job/asset data;
queued is never rendered as complete; no standalone workspace is required for the
flow it duplicates.

**Verification.** Frontend tests for panel state transitions (queued, running,
completed, failed, missing output, approval failure, duplicate-submit prevention);
typecheck; build; live run exercising one full path end to end.

### Phase C — Smart Brain orchestration and agent coordination

**Objective.** Turn the explainable router into a planner and supervisor.

**Existing infrastructure.** `creation_factory`, `smart_brain`, `model_strategy`,
`routing*`, `capability_registry`, `job_admission`, `resource_guard`,
`gpu_guard`, `jobs` events.

**Required work.**
- Broaden task classification beyond the four current kinds (materials, engine
  delivery, research, QA, multi-step goals).
- Dependency-aware plans: steps, artifacts passed between steps, validation
  between steps, retry budgets.
- Candidate scoring fed by real evidence (health, latency, quota, cost, licence).
- Agent assignment with single ownership and recorded hand-offs.
- Supervision: observe real job events, classify failure, recover safely or stop
  and report.
- Per-task execution record (intent, chosen method, reason, fallback chain,
  latency, cost) queryable from the UI and by later runs.

**Dependencies.** Phase B (a Dashboard that can display a plan and its progress).

**Acceptance criteria.** A multi-step goal (concept → 3D → cleanup → review) is
planned, executed, and reported from one prompt; each step shows its chosen method
and reason; a mid-plan failure is classified and either recovered within budget or
reported with the exact stopping point; no step can bypass a gate.

**Verification.** Rust unit tests for planning/scoring/ownership; failure-injection
tests for recovery classification; a live run of a multi-step goal with a
deliberately broken middle step.

### Phase D — Universal high-quality asset production

**Objective.** Meet the §10 quality bar across categories and art directions.

**Existing infrastructure.** Image pipeline, Hunyuan3D, Blender processing,
material/texture modules, procedural factory, validation and evidence modules,
approval gates.

**Required work.**
- Category- and style-aware prompt/settings construction (no genre leakage).
- Quality report per artifact: which checks ran, what passed, what is unverified.
- Bounded automatic repair for safe defects (normals, scale, UV presence,
  artifact retries) with re-inspection.
- Honest capability statement when the available method cannot meet the requested
  bar, with the best feasible result offered instead.
- Artifact-type coverage for LODs and collision prep where the target pipeline
  needs them.

**Dependencies.** Phase C (for selection and supervision), Phase B (for review
surfaces).

**Acceptance criteria.** Each supported category has at least one verified
end-to-end path at its intended art direction; quality reports exist for produced
artifacts; no artifact is labelled AAA-ready without an inspection record.

**Verification.** Per-category live runs on real hardware, with artifacts and
quality records retained; regression tests for the repair loop; approval still
required before handoff.

### Phase E — Coding and game-development integration

**Objective.** Code work is a first-class, plan-driven part of the same
conversation.

**Existing infrastructure.** `code_agent`, `code_workspace`, `command_exec`,
`workspace_files`, `CodeStudioPage` docked in the Dashboard, `rea_integration`.

**Required work.**
- Task-level planning for code work (files, dependencies, checks) owned by the
  orchestrator.
- Automatic selection of relevant checks/tests for the change.
- Diff and build/test output rendered inline in the Dashboard.
- Bounded recovery from failures; explicit report of what could not be verified.
- Preserve user code and project structure; no silent refactors.

**Dependencies.** Phase B, Phase C.

**Acceptance criteria.** A feature request produces a real diff, real checks, real
results, and an honest limitations statement; a failing check is diagnosed from
output rather than skipped; the audit trail answers what changed and why.

**Verification.** Rust/TS tests for the plan and gate logic; live run on a scratch
project with a deliberate failing test.

### Phase F — Video and cinematic production

**Objective.** Video is produced and reviewed in the unified flow.

**Existing infrastructure.** ComfyUI video, `blender_video` (turntable/camera),
video validation, job detail playback, engine preview components.

**Required work.**
- Inline playback for every video path in the Dashboard.
- Clip metadata recorded and displayed (resolution, fps, frames, duration, bytes,
  encoder).
- Shot-level planning: shot list → render per shot → assembly, with each shot a
  job.
- Quality checks appropriate to video (frame consistency, artifacts, playback).

**Dependencies.** Phase B, Phase C.

**Acceptance criteria.** A requested clip appears inline with true metadata; a
multi-shot sequence is planned and produced as separate, inspectable jobs; a queued
or failed render never appears as a finished clip.

**Verification.** Live renders on real hardware with ffprobe-confirmed metadata;
tests for status/metadata mapping.

### Phase G — Engine-agnostic production and delivery

**Objective.** Deliver approved content into the user's engine of choice.

**Existing infrastructure.** `engine_delivery`, `engine_state`, `engine_logs`,
`engine_timeline`, `asset_delivery` (Unity), `unity_scripts`, the UPM prototype.

**Required work.**
- Godot adapter (project detection, expected layout, import/validation).
- Unreal adapter (project detection, content paths, import/validation).
- Generic format exchange where an engine needs it (FBX/USDZ and similar).
- Per-engine optimization rules and validation after integration.
- Finish the Unity write-back loop (import status → `unity_deliveries`) that the
  UPM prototype anticipates.

**Dependencies.** Phase D (approved, quality-checked artifacts), Phase B.

**Acceptance criteria.** For each claimed engine: detection works, an approved
asset lands in a validated project path, the integration is verified by an
inspection step, and unapproved assets are refused by the backend.

**Verification.** Live delivery into an installed engine project per adapter;
backend tests proving approval-status enforcement; honest "not supported" reports
for anything untested.

### Phase H — Offline reliability, provider expansion, advanced autonomy

**Objective.** Deliver on the free-first/offline promise and broaden autonomy
safely.

**Existing infrastructure.** `connectivity`, `offline_replay`, `remote_recovery`,
local engines, `llama_local`, provider registry, quota governance, evidence
modules.

**Required work.**
- Unified readiness ladder (§5.4) per provider, surfaced in the UI.
- Transition-driven behaviour: pause network-only work, resume on reconnect, never
  duplicate submissions.
- Offline capability report: what works now, what needs the network, what needs an
  install.
- Checkpoint-level A1111 readiness via the provider model inventory.
- Paid-usage consent with budgets, cost display and audit records.
- Provider expansion through the registry (no Smart Brain rewrites).
- Advanced autonomy: longer plans with safe checkpoints, always bounded by the
  mandatory protections in §11.2.

**Dependencies.** Phases C, D, G.

**Acceptance criteria.** Pulling the network mid-plan preserves state, keeps local
work running, and resumes eligible work on reconnect without duplicates; every
provider surface shows the same readiness vocabulary; a paid action cannot occur
without a recorded authorization.

**Verification.** Live network-disconnect test during a multi-step plan; tests for
readiness mapping and paid-consent gating; audit-record inspection after a paid
run.

---

## 23. Acceptance Criteria (product level)

The product is on vision when all of the following are demonstrably true.

1. **Single surface.** A complete ordinary task (prompt → asset → approval →
   delivery) is performed in the Dashboard without visiting a separate studio.
2. **Real execution.** Every dispatched operation is a recorded job whose terminal
   state and artifact are readable from disk and the project database.
3. **Honest states.** Queued, running, blocked, failed and completed are accurate,
   distinguishable, and never optimistic. Unknown status is never shown as done.
4. **Approval integrity.** No image reaches 3D handoff, and no 3D asset reaches
   deployment, without the existing approval recorded and re-checked in the
   backend.
5. **Free-first, paid-consent.** Local/free methods are preferred; no paid call
   happens without an explicit, recorded authorization and a visible cost basis.
6. **Offline continuity.** With the network down, local production continues,
   network-only work is reported as blocked with a reason, and nothing is
   duplicated on reconnect.
7. **Readiness truth.** A provider is only described as ready for a task when it
   is operational for that task.
8. **Quality evidence.** Each produced artifact has an inspection record; nothing
   is called finished, tested or AAA-ready without it.
9. **Explainability.** For every dispatched job the user can see which method ran,
   why it was chosen, and what was rejected.
10. **Resource respect.** Heavy work is admitted on measured capacity; a resource
    blocker is reported with numbers rather than bypassed.
11. **No regressions.** Existing generators, approval flows, delivery and the
    image panel continue to work, with their tests green.
12. **No dead ends.** No visible control is inert; every failure offers a next
    step or a precise reason there is none.

---

## 24. Non-Negotiable Product Rules

1. NEXORA is a universal game-development platform, not a single-purpose
   generator.
2. Free-first is the default online policy.
3. Paid services require explicit authorization.
4. Offline operation must remain useful through local tools and models.
5. Smart Brain is the central intelligence and orchestrator.
6. Specialized agents work together behind one unified user experience.
7. The Dashboard is the primary production workspace.
8. Existing functional infrastructure must be preserved and extended.
9. No unnecessary duplicate pipelines or backends.
10. AAA-level professional quality is the default target.
11. Quality adapts to the requested art direction.
12. Automatic execution is preferred for routine authorized work.
13. Essential approval and safety checkpoints must remain.
14. Hardware and resource limitations must be respected.
15. No fake progress, readiness, execution, testing or completion.
16. Engine-agnostic architecture must be maintained.
17. All generated outputs must be inspectable and verifiable.
18. User projects and data must be protected.
19. The UI must remain premium, intuitive and accessible.
20. NEXORA should evolve into a real end-to-end game production system.

---

## 25. Long-Term Opportunities

Not commitments. Each would require its own mission, evidence and acceptance
criteria.

- **Asset library and reuse.** Semantic search over produced assets, variant
  families, and style-consistent reuse across a project.
- **Style memory.** Per-project art direction captured as a machine-consultable
  brief that steers generation.
- **Batch production.** Manifest-driven batches of assets with per-item recovery
  (`batch_queue.rs` is the starting point).
- **Multi-user and collaboration.** Shared projects, review by others, conflict-free
  asset ownership.
- **Plugin/adapter SDK.** Third-party providers, engines and tools added without
  touching core modules.
- **Remote capacity.** Optional offload of heavy generation to another machine the
  user owns, keeping credentials local.
- **Training and fine-tuning loops.** User-owned LoRAs/checkpoints produced from
  approved project assets, fully local.
- **Audio pipeline.** SFX, ambience and music generation integrated under the same
  approval and provenance rules.
- **Live engine round-trip.** Edit in engine, return to NEXORA with structured
  feedback, iterate — with the engine remaining the source of truth for scene
  state.
- **Quality telemetry.** Aggregate defect patterns across runs to improve prompts,
  settings and repair rules.
- **Playable prototype loop.** Scaffold a small playable slice (code + assets +
  build) as a planned, inspectable multi-agent goal.

---

## Appendix A — Status update procedure

When a mission changes the status of anything in this document:

1. Re-verify the claim against the tree, not against a report.
2. Update the row in §19 (A/B/C/D) and, if relevant, the phase in §22.
3. Record the evidence in the row: test name, command, build, or live run.
4. Downgrade honestly if a regression is discovered; do not leave a stale
   CONFIRMED entry.
5. Do not edit unrelated documents as a side effect of this file.

## Appendix B — Verification commands

| Check | Command | Notes |
|---|---|---|
| TypeScript | `npx tsc --noEmit` | Must exit 0 |
| Frontend tests | `npx vitest run` | Full suite; report file/test counts |
| Rust unit tests | `npm run test:rust` | Patched harness; never bare `cargo test` on Windows |
| Rust full tests | `npm run test:rust:all` | Optional deep pass |
| Desktop build | `npx tauri build --no-bundle` | Produces the binary used for live checks |
| Secret scan | `npm run secrets:check` | Must pass before release |

A capability is only CONFIRMED when the relevant row of this table plus, for
user-facing behaviour, a live run of the built binary supports it.
