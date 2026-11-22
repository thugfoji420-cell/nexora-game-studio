# Phase 1 + Phase 2 remediation register (2026-11-22)

Scope: a fresh audit of both phases against the code, followed by fixes. Phase 3
was not started. Each row is either fixed with a regression test, or explicitly
residual with evidence and disposition.

## Phase 1

| ID | Category | Severity | Finding | Fix | Evidence / test |
|---|---|---|---|---|---|
| R1 | Authorization | **Critical** | `valid_asset_approvals` accepted `legacy` rows, so approvals created by the old pipeline (which could approve without a click) still opened image→3D and delivery gates | Migration 035 excludes `legacy` from the gate view; rows stay readable; re-approval overwrites provenance to `user`; `asset_approval_states` reports `legacy_requires_reapproval` with a reason; command `get_asset_approval_state` | `approval_tests::a_legacy_approval_is_readable_history_but_cannot_open_a_gate`, `a_row_without_provenance_is_answerable_as_needing_reapproval` |
| R2 | Authorization | **High** | A revoked consent still left the approval it authorized in `valid_asset_approvals` (only the consent row changed) | The gate view now requires a live, non-revoked consent for every `system` row | `revoking_the_consent_stops_the_system_approval_from_opening_the_gate` |
| R3 | Consent | **High** | A grant was scoped to scope+plan but **not** to a project, so a grant from one project could be presented in another | `autonomy_consents.project_id` added, recorded at grant, validated in the same transaction as the approval; grant without a project is refused | `approval::tests::a_valid_consent_authorizes_only_its_own_scope_and_plan`, `a_grant_is_bound_to_the_project_that_issued_it` |
| R4 | Consent | **High** (residual) | A compromised WebView can call `grant_autonomy_consent` itself | Backend now requires the grant to be scoped, plan-bound, project-bound, unexpired, unrevoked, and validated inside the approval transaction. A Tauri webview cannot prove human presence without an OS-level authentication factor, which this architecture does not have | Residual, see `docs/approval-provenance.md` §9. Disposition: accepted with mitigation, not "resolved" |
| R5 | Tests | Medium | The timing test asserted a wall-clock window, so it could pass without proving the deadline was the configured one | Added a separate deterministic test: a 1 ms deadline must report exactly 1 ms and the child must be terminated and reaped | `blender_adapter::tests::the_configured_deadline_is_reported_and_its_child_is_terminated` |
| R6 | Tests/fixtures | Medium | Gate tests inserted `approved` rows with no provenance, which after R1 would silently become `legacy` and fail for the wrong reason | Fixtures now write explicit `user` provenance, matching what the test claims to simulate | `asset_delivery`, `engine_delivery`, `hunyuan_generation`, `job_creation`, `asset_delete` suites |
| R7 | Migration | Medium | No upgrade path exercised for 035 | `orchestrator_tests::an_existing_v33_project_upgrades_additively_and_keeps_its_records` now drops 034/035 objects/columns and proves the upgrade re-creates them | same |

## Phase 2

| ID | Category | Severity | Finding | Fix | Evidence / test |
|---|---|---|---|---|---|
| R8 | Orchestration | **High** | A task had no way to become `completed` from real job state; a submitted job only ever sat at `queued` | `apply_job_status` + `sync_execution_plan` observe the durable job (`status`, `error_message`) and advance only on evidence; terminal tasks are never resurrected or downgraded | `only_a_real_job_status_advances_a_task`, `a_failed_job_is_classified_and_a_failed_task_needs_an_explicit_retry`, `submission_alone_never_completes_a_task` |
| R9 | Routing | Medium | Readiness vocabulary was split across `HealthState`, `AvailabilityStage` and `ReadinessState` | Canonical `ReadinessState` with `from_health`/`to_health`, plus `ResourceBlocked` for machine admission; one mapping, tested | `the_legacy_health_vocabulary_maps_into_the_canonical_model` |
| R10 | Orchestration | **High** (residual) | `start_task`/`plan_task` are not plan-backed; only the image command persists a plan | Backend can now persist and observe plans for every family, but the pre-flight command and the Dashboard asset-pack chain still decide in the component | Residual; see `docs/phase2-orchestration.md` §10 |
| R11 | UI | **High** (residual) | The persisted task graph is not rendered; service commands exist | Not implemented. The Dashboard redesign is out of scope, and an unmounted panel would not be truthful observability | Residual |
| R12 | Execution | **High** (residual) | Only image submits a job through the orchestrator; 3D/video/material still submit via their own commands | Blocked by R10; `sync_execution_plan` can observe those jobs once a plan references them | Residual |

## Phase 2 completion pass (same day)

| ID | Change | Evidence | Status |
|---|---|---|---|
| R9 | Canonical `capability_readiness` (support → health → admission, weakest decides); unsupported/unknown never Ready; `ResourceBlocked` from real admission | `provider_readiness` 12 tests | **Complete for the orchestrator/factory path**; legacy `AvailabilityStage` remains a scoring rung |
| R10 | `plan_task` and `start_task` now create/reuse a persisted plan (`reusable_plan`), and `start_task` links the real job id to its task; `planId` returned | `orchestrator` 32 tests, idempotent reuse test | **Partial**: the Dashboard asset-pack chain still runs in the component |
| R11 | `ExecutionPlanGraph` renders persisted plans/tasks/dependencies/job ids/failures with loading, empty and error states | `ExecutionPlanGraph.test.tsx` 6 tests | **Partial**: component is not mounted in the Dashboard yet |
| R12 | Image, 3D and video started from the Dashboard are now plan-linked; `sync_execution_plan` observes their jobs | as above | **Partial**: material/mesh submission commands and asset-pack remain outside the orchestrator |

## Residual risk disposition

| Risk | Impact | Mitigation | Disposition |
|---|---|---|---|
| WebView can self-grant autonomy consent (R4) | Autonomous approvals recorded as system decisions inside a grant the user did not click | Scope + plan + project + expiry + revocation + same-transaction validation; user approvals always recorded as `user`; paid consent separate | Accepted residual; requires a future user-presence factor |
| Pre-flight/Dashboard still component-owned (R10–R12) | Two surfaces can disagree about the plan for non-image flows | Canonical `bind` still governs provider choice on execution paths; plans are persisted by the commands that run | Open; Phase 3 work, not silently closed |
| No task-graph UI (R11) | Observability is API-only | `list_execution_plans`/`get_execution_plan`/`sync_execution_plan` return persisted truth | Open |
