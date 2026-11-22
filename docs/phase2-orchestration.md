# Phase 2 — orchestration, routing authority and provider readiness

Status: implemented (Phase 2, migration 034).
Supersedes nothing: Phase 1 (`docs/approval-provenance.md`) remains the approval
contract and is enforced unchanged.

This page is the contract for **who decides what runs**. If the code and this
page disagree, the code is wrong.

---

## 1. The problem it fixes

The audit found four planners that could each name a provider (B-02), an image
router that treated an open TCP port as readiness (B-03), a `validate()` that
contradicted how real providers are registered (B-04), and multi-step flows owned
by the React component with no persisted plan (B-11). The consequences were not
cosmetic: two surfaces could disagree about what would run, a cold Automatic1111
looked ready and then failed, and a restart lost the position of a running chain.

---

## 2. The authority (one source of truth)

`src-tauri/src/orchestrator.rs` is the only component allowed to decide what a
request runs. It owns:

* request classification (`classify_goal`)
* the plan shape and task dependencies (`build_plan`)
* agent ownership per task (`TaskCapability::agent`)
* the provider binding (`bind`)
* retry policy (`retry`, `retry_decision`)
* bypass policy (`authorize_bypass`)
* the persisted record (`save_plan`, `load_plan`, `list_plans`)

The producers remain, but they produce **facts**, not decisions:

| Component | Role now | Never does |
|---|---|---|
| `routing::recommend` | evidence scorer for providers/models | execute or persist a choice |
| `model_strategy::plan` | ordered model candidates per task | pick between itself and the factory |
| `creation_factory::route` | asset-method candidates from local facts | decide that its method will run |
| `smart_brain::decide` | the Dashboard's explanation card (a view) | bypass the orchestrator |
| generation/processing services | execute one job each | route |
| durable job system | owns execution state | plan |

### Binding precedence

`bind(capability, factory, model_choice, readiness)` is the **only** place the
producers meet. Exactly one governs:

* **`factory_method`** — media capabilities with a real job path (image, 3D,
  mesh, material, video). The factory's method list, filtered by
  capability-aware readiness, decides.
* **`model_plan`** — coding, which runs through the code agent's LLM chain.
* **`none`** — no producer had a candidate. This is a refusal carrying the
  producer's own reason, never a default provider.

Every plan stores `decision_authority = "orchestrator"`, so a reader never has to
guess which component chose.

---

## 3. Lifecycle

```
goal → classify → plan (task graph) → persist → bind provider
     → submit through the existing job system → observe → validate → next task
```

A plan is persisted **before** submission. The submission path sets the task to
`queued` with the real job id; nothing is `completed` until the job record says
so and a caller records the evidence.

### States (only these exist)

`planned`, `queued`, `running`, `waiting_for_provider`, `waiting_for_approval`,
`retrying`, `completed`, `failed`, `cancelled`.

`waiting_for_approval` is a real state, not a pause the orchestrator may skip:
the 3D plan always ends in a quality/approval task and an engine-delivery task
that only a user decision can unlock.

### Plan shapes

* **Image / video / material / mesh / code / planning** — one task.
* **3D** — `model3d.generate` → `mesh` → `quality` (`waiting_for_approval`) →
  `delivery`. When the goal names a concept/reference image, an `image` task is
  prepended and the 3D task depends on it.

Dependencies are explicit (`depends_on`), ordered deterministically, and a
missing dependency or cycle is reported (`has_dependency_cycle`) instead of
silently reordered.

---

## 4. Agent ownership and handoff

Ten logical roles (`AgentRole`), one owner per capability. A role may complete
only the capability it owns; `AgentRole::owns` asserts a single owner per
capability in tests. Handoff is the dependent task starting — never one agent
claiming another's output.

Roles: planning, research, image, model3d, mesh, material, video, code, quality,
engine_delivery. Research has no plan task yet: no current goal maps to it, and
inventing one would be fake progress.

---

## 5. Provider readiness (B-03)

`src-tauri/src/provider_readiness.rs` replaces the TCP-only check for
Automatic1111 with an API probe (`/sdapi/v1/options`) that classifies six states:

| State | Evidence | Selectable |
|---|---|---|
| `offline` | port closed | no |
| `starting` | port open, API has not answered | no |
| `ready` | 200 + a named checkpoint | yes |
| `degraded` | 200 + checkpoint, model list unreadable | yes (with a warning) |
| `unavailable` | 5xx | no |
| `misconfigured` | 404/405 (`--api` missing), 401/403, or no checkpoint | no |

Every readiness record names its probe (`api_options`), so a TCP observation can
never pass for an API check. The probe is cached for 5 s, runs on its own OS
thread (reqwest blocking panics inside an async runtime), and never starts an
engine, loads a model or downloads anything.

Other providers keep their existing health paths; the vocabulary is ready for
them when they expose a capability endpoint.

---

## 6. Validation and bypass (B-04)

One policy, implemented in Rust and callable by the UI:

| Rule | Kind |
|---|---|
| `approval_checkpoint` | **mandatory** |
| `permission` | **mandatory** |
| `resource_admission` | **mandatory** |
| `input_integrity` | **mandatory** |
| `preferred_model` | optional |
| `style_preference` | optional |
| `retry_budget` | optional |

Mandatory rules are refused with `mandatory_check_cannot_be_bypassed`. Optional
rules need a non-empty reason **and** a named actor; the decision is returned as
a `BypassRecord` (rule, reason, actor, timestamp). There is no frontend-only
bypass: the command is `authorize_validation_bypass` and it is the same function
the backend uses. A denied decision must be surfaced, never rendered as allowed.

This removes the old contradiction where `providers::validate()` rejected
enabled non-mock providers while `lib.rs` registered real providers through
bypass helpers: the registry's own schema is unchanged, and the bypass question
now has one documented policy instead of two behaviours.

---

## 7. Failure classification and recovery

`classify_failure(message)` maps an execution error to one of:

`provider_unavailable`, `provider_misconfigured`, `resource_denied`,
`invalid_input`, `validation_failed`, `permission_denied`, `timeout`,
`recoverable`, `permanent`, `upstream_failed`.

Only `provider_unavailable`, `timeout` and `recoverable` are retryable.
`retry_decision` and `ExecutionPlan::retry` enforce the attempt budget
(default 2) and refuse a permanent or permission failure. Each attempt is
recorded (`attempts`); completed upstream tasks are preserved; a failed task
cancels only its dependents, with the reason "an upstream task did not complete".

Each kind carries the guidance the Dashboard shows ("start the provider", "grant
the required approval", "wait for the GPU budget").

---

## 8. Durable record (migration 034)

| Table | Holds |
|---|---|
| `orchestration_plans` | plan id, project, goal, task kind, derived state, route provider/model/basis/reason, decision authority, timestamps |
| `orchestration_tasks` | task id, plan, position, agent, capability, dependencies (JSON), provider/model, state, attempts/max, input/output refs, job id, error kind/detail, start/finish |

Reuse over duplication: a task stores the **job id**; job state, assets and
approvals stay in their own tables. No plan row copies a job's payload.

Additive only: existing rows are untouched, the upgrade path is tested from a v33
project (assets preserved, tables created, schema_version 34).

---

## 9. Image execution, end to end

`create_image_from_smart_brain`:

1. classifies the prompt and binds the provider through the orchestrator;
2. persists the plan (intent survives a crash);
3. refuses non-free/no-provider routes with the router's own reason and records
   the failure kind;
4. submits through `create_image_generation_job` — the existing pipeline keeps
   provider validation, checkpoint checks and approval in one place;
5. marks the task `queued` with the real job id and returns the plan id.

The Dashboard already polls the real job and displays the real asset; image
approval and the 3D handoff gate are Phase 1 and unchanged.

---

## 9a. Observation of real job state (remediation)

`apply_job_status` maps a durable job status (`queued`, `running`, `completed`,
`failed`, `cancelled`) onto a task, and `sync_execution_plan(planId)` reads the
jobs a plan references and applies those facts. Rules enforced by test:

* a submitted job is `queued`; submission alone never completes a task;
* `completed` is set only from the job record;
* `failed` keeps its classified cause and a later `completed` poll cannot
  rewrite it (an explicit retry is required);
* a `completed` or `cancelled` task is never resurrected or downgraded.

## 9b. Unified readiness (remediation)

`ReadinessState` is the canonical vocabulary and now maps both ways to the
legacy `HealthState` (`from_health`/`to_health`), with `ResourceBlocked` for a
healthy provider the machine cannot currently admit. `Unknown` maps to
`Unavailable`, never to readiness. `AvailabilityStage` remains the provider's
evidence rung in scoring; it is not a readiness claim.

## 10. What is deliberately not done yet

* The orchestrator plans 3D/video/material tasks and persists them, but only the
  image path submits a job through it; the other surfaces still submit through
  their own commands. `sync_execution_plan` can observe those jobs once a plan
  references them. Wiring submission is Phase 3 work.
* `smart_brain::decide` / `start_task` remain the Dashboard's pre-flight view.
  They explain and validate candidates; they do not consult or create a plan.
* The Dashboard does not render the task graph. The service layer
  (`src/services/orchestrator.ts`) and the read commands exist; the visual
  timeline belongs to the Dashboard redesign.
* Research has no plan task because no current goal maps to it.

These are open, not silently closed: see `docs/phase1-phase2-remediation.md`
(R10–R12) for evidence and disposition.

These limits are recorded so no later reader mistakes a planned surface for a
shipped one.
