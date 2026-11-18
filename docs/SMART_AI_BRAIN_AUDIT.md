# SMART AI BRAIN — PHASE 1 AUDIT (read-only)

Date: 2026-11-18
Audited tree: `C:\Users\Mak Tech\.freebuff\worktrees\84c82b25\nexora-game-studio`
Branch `freebuff/hi-where-is-my-chat-history-gone-84c82b25-…`, HEAD `6ba24e6` + uncommitted work (version 0.2.13)
No source, config, database, engine or environment change was made for this audit.

## 0. Important discrepancy found first

| Path | State | Consequence |
|---|---|---|
| `C:\Users\Mak Tech\nexora-game-studio` (the path named in the brief) | branch `main`, version **0.2.11** | older than the build you actually run |
| Audited worktree (above) | version **0.2.13** + uncommitted fixes | this is the code the installed app was built from |
| Installed app `%LOCALAPPDATA%\Programs\Nexora Game Studio\nexora-game-studio.exe` | 0.2.13, 2026-11-18 13:32 | matches the worktree, not `main` |

**Recommendation before any Phase 2 work:** consolidate (commit the worktree, fast-forward `main`). Auditing or patching `main` would resurrect bugs already fixed (chat fast path, e2e deadline, quota parking).

## 1. Executive summary

The app already has more of a "brain" than the brief assumes: a manifest-based provider registry with capability + hardware-fit validation, a serialized engine orchestrator, a durable SQLite job queue with retryable classification and quota parking, a pure per-task model planner, and a local-first asset pipeline guarded by human approval gates that are re-checked in the backend.

What it does **not** have: an intent classifier covering all task kinds, a scored model selector that uses live health/latency/cost, a capability registry that separates *configured → reachable → authenticated → tested*, a circuit breaker, per-task execution history/metrics, or resource-aware scheduling beyond a single A1111↔ComfyUI GPU guard.

So the correct strategy is **extend**, not rewrite. Estimated real work is concentrated in three files (`model_strategy.rs`, `providers.rs`, `jobs.rs`) plus one new module.

## 2. Actual architecture

| Layer | Reality |
|---|---|
| Frontend | React 19.1 + Vite 7.1 + TS 5.9, `three` 0.175 for the 3D viewer. 16 pages, 12 components, 46 services (`.ts` + colocated tests). |
| Shell | Tauri 2 (`@tauri-apps/api` 2.12), Rust edition 2024. |
| Backend | 46 Rust modules, **55,321 lines**, **99 `#[tauri::command]`** in `lib.rs` (5,512 lines). |
| HTTP | `reqwest` blocking + `rustls`, `tungstenite` for ws, `tokio` timers/process. |
| DB | SQLite via bundled `rusqlite`, per project, **21 migrations**. |
| Tables | `assets`, `asset_approvals`, `asset_provenance`, `jobs`, `job_events`, `provider_quota_windows`, `code_agent_runs/steps/checks/file_writes`, `unity_deliveries`, `unity_project_targets`, `model`, `schema_version`. |
| Engines | A1111 :7860, ComfyUI :8188, Hunyuan3D :8081, Blender 5.2 CLI, WAN 2.1 in ComfyUI. |

Largest modules: `jobs.rs` 8,312 · `lib.rs` 5,512 · `llm.rs` 4,343 · `image_generation.rs` 3,890 · `code_agent.rs` 3,106 · `video_generation.rs` 2,953 · `asset_delivery.rs` 2,193 · `providers.rs` 1,993.

## 3. Existing "brain" components (file · symbol · verdict)

| Concern | Where | Verdict |
|---|---|---|
| Capability model | `providers.rs` `enum Capability` (20 variants incl. `model3d.*`, `hunyuan.*`) | **Implemented, reusable** |
| Provider manifests | `providers.rs` `ProviderManifest` + `validate()` schema v1; `ExecutionMode`, `HealthCheckType`, `HardwareRequirements`, `LicenseMetadata`, `Permission` | **Implemented**; `validate()` intentionally rejects `enabled && mode != InternalMock`, so real providers are registered through `register_core_local_http` / `register_remote_api` bypasses — inconsistent, document before extending |
| Provider registry | `ProviderRegistry::{register, register_core_local_http, register_remote_api, list, view, set_*_state, validate_image_generation, validate_video_generation}` | **Implemented**; health is a stored state, refreshed by `refresh_provider_health` — not continuous |
| Hardware fit | `providers.rs` `Compatibility/CompatibilityReasonCode` vs `hardware::HardwareSnapshot` | **Implemented** (RAM/VRAM/disk/vendor), good reuse for the scheduler |
| Engine orchestration | `provider_orchestrator.rs` `ProviderState`, startup order a1111 → hunyuan3d → blender → comfyui, `orchestrator://` events | **Implemented**, strictly **serial**, no VRAM budget check between steps |
| Engine lifecycle | `runtime_manager.rs` (1,162 L): discover/start/stop/health, `comfyui_cuda_available()` | **Implemented** |
| GPU arbitration | `gpu_guard.rs`: `GenerationGuard`, parks A1111 while ComfyUI generates, `MIN_RESTART_GAP_MS = 90_000` | **Implemented but narrow** (only A1111↔ComfyUI) |
| VRAM preflight | `jobs::hunyuan_vram_preflight` | **Implemented** |
| Task planner | `model_strategy.rs` `plan(TaskKind, Offers)` → `Vec<Choice>` (pure, unit-tested) + `resolve_auto_plan` command | **Partially implemented**: 4 task kinds only, no scoring, emits provider ids that are not in the registry (`cloud.free`, `local.ollama`), model strings hard-coded (`gemini-nano-banana-2.1`, `wan`) |
| LLM transport | `llm.rs`: OpenAI/Anthropic/Gemini/Custom(OpenAI-compatible)/Local; streaming; `extract_retry_delay`, `friendly_api_error`, model-list discovery, `call_with_installed_model_fallback`, `is_fallback`/`fallback_from`, `auto_switch_on_quota_hit` (default true) | **Implemented**; one active provider per config, no per-model capability tags |
| Durable queue | `jobs.rs`: `create*`, `claim`, `transition`, `legal_transition`, `ERROR` codes, `retry()`, `request_cancellation`, `not_before_ms`, `owner_token` leases, `recover` path | **Implemented and strong** — the foundation for Phase 3/4 |
| Retry policy | `jobs.rs` `FailureMode::{None, Retryable, Permanent}`, `attempt_count/max_attempts` (1..=5) | **Implemented**; `retry()` refuses when `max_attempts >= MAX_ATTEMPTS` (known quirk, still open) |
| Quota governance | migrations 019/020/021, `QUOTA_PARK_HORIZON_MS` 6 h, `MAX_QUOTA_PARKS` 40, ±120 s deterministic jitter, `waiting_code_for()`, `provider_quota_windows` | **Implemented, best-in-class** — do not touch |
| Batch runner | `batch_queue.rs`: manifest per batch, `ITEM_TIMEOUT_SECS = 7200`, 2 s poll, `recover_interrupted` | **Implemented** |
| Approval gates | `asset_approvals` + `approve_image_asset` / `approve_model3d_asset` / `reject_model3d_asset` / `reprocess_model3d_asset`; `asset_delivery.rs:1455` re-checks `processing_status == approved && approval_status == approved` **server-side** before engine deploy | **Implemented and enforced in backend** — preserve |
| REA | `rea_integration.rs`: `detect()` runs `rea --version` (8 s timeout) | **Detection only**; not an executor |
| Code agent | `code_agent.rs` (3,106 L) + tables + `docs/notes/code-agent-sandbox-rules.md` | **Implemented** |
| Connectivity | `connectivity.rs`: 204 probe, 60 s cache, single global state | **Implemented**; per-provider reachability not modeled |
| Observability | `job_events` rows, `orchestrator://log` events, `logging.rs` jsonl, `respan.rs` spans | **Partial**: no per-task execution record (intent, chosen model, reason, fallback chain, latency, tokens) |
| Circuit breaker | — | **Missing** |
| Intent classifier | — | **Missing** (chat page does a heuristic `needsPlanning()` only) |

## 4. Provider matrix (status separated)

Codes: C = configured, R = reachable, A = authenticated (verified), T = tested this session.

| Provider | Transport | C | R | A | T | Notes |
|---|---|---|---|---|---|---|
| NVIDIA NIM `custom` | OpenAI-compatible, `integrate.api.nvidia.com/v1` | yes | yes | yes | yes (historical e2e) | active model `nvidia/nemotron-3-ultra-550b-a55b`; primary brain |
| Gemini chat | native Gemini API | yes | yes (403 anon = reachable) | unverified | no | `gemini-3.1-pro-preview` |
| Gemini image (`cloud.gemini`) | remote API | yes (key on file) | yes | unverified | no | image fallback path |
| OpenRouter (`remote.openrouter`) | OpenAI-compatible | key missing, `enabled=false` | yes (200 anon) | no | no | slot exists, `openrouter.rs` fully written (738 L) |
| Local LLM (`Local`, :11434) | OpenAI-compatible | configured (`qwen2.5-coder:14b`) | **no** | n/a | n/a | **broken slot**: no Ollama installed/listening; `llama_local.rs` can manage `qwen2.5-coder:7b` GGUF but engine is absent |
| OpenAI / Anthropic | native | no | yes | no | no | reachable, no credentials anywhere |
| HF | HTTPS | `HF_TOKEN` env set | yes | unverified | no | not used by the app |

## 5. Local engine matrix

| Engine | Endpoint/format | Health | Submit | Status | Retrieve | Cancel | Timeout | Verified usable |
|---|---|---|---|---|---|---|---|---|
| A1111 v1.10.1 | `127.0.0.1:7860` `/sdapi/v1/*` | `set_local_a1111_state` + watchdog restart | `create_image_generation_job` | job poll | `get_image_generation_result` | `request_job_cancellation` | 60 s config | yes (running, Juggernaut XI, `--lowvram --xformers`) |
| ComfyUI 0.33.0 | `127.0.0.1:8188` `/prompt`, `/history` | `set_local_comfyui_state`, CUDA probe | `create_video_generation_job` | `comfy_progress.rs` | result cmd | job cancellation | 120 s config | yes (running, WAN 2.1 1.3B) |
| Hunyuan3D 0.1.0 | `127.0.0.1:8081` `/generate`, `/status/{uid}` | `set_local_hunyuan_state` | `create_hunyuan_generation_job` | poll | `get_hunyuan_generation_result` | job cancellation | job-level | yes |
| Blender 5.2 LTS | CLI `discover_blender`/`validate_blender_executable` | process/CLI check | `create_model3d_processing_job` | job poll | processing result | best-effort | job-level | yes |

Resource conflicts: only `gpu_guard.rs`; `hunyuan_vram_preflight`; orchestrator is serial. Nothing prevents a human from starting A1111 + ComfyUI + Hunyuan at once from the UI.

## 6. Pipeline protection (verified)

`ImageApprovalPage` (Gate A, "only an approved image can move into 3D") → `approve_image_asset` → `asset_approvals` row.
`Model3dReviewPage` (Gate B + deploy) requires `approvalStatus === "approved"` in UI, and `asset_delivery.rs:1455` repeats the check in Rust: reject unless `processing_status == "approved"` **and** `approval_status == "approved"`, plus a processing-report quality gate (`1477`, `1483`).
Conclusion: **the human gates cannot be bypassed by UI navigation.** Keep them.

Genre neutrality: all copy/strategy strings inspected are generic ("concept", "asset", "3D"); the only genre-ish tokens live in sample data. No change needed.

## 7. Reliability present vs missing

Present: durable queue with leases, legal state transitions, retryable/permanent split, quota windows honored at claim time, quota park bounds, batch interruption recovery, scene-level output validation (`model3d_validation.rs`, `video_validation.rs`), GPU park/relaunch, connectivity cache.

Missing: circuit breaker per provider, exponential backoff for provider HTTP calls (only "respect the retry delay the provider states"), token/cost accounting, per-provider latency history, dead-letter view, idempotency keys for image/video jobs (retry can create a second asset), and continuous health sampling.

## 8. Config/DB dependencies

- `llm_config.json` (chat provider/model/keys) — schema tolerant via `serde(alias)`, `canonical_config_value`.
- `config/image-provider.v1.json`, `config/video-provider.v1.json`, `config/settings.json` (a1111/hunyuan/openrouter blocks).
- `model-catalog.json` (autopilot merge of curated + discovered models; currently **0 entries**).
- SQLite per project: migrations 1–21, schema_version enforced; `provider_quota_windows` PK `provider_id`.

## 9. Security / privacy risks

1. API keys live in plain JSON under `%LOCALAPPDATA%\com.nexora.gamestudio` — no OS keychain. **Risk: medium.** Phase 2 should move to Windows Credential Manager (passwords crate / `keyring`) with migration.
2. `GOOGLE_APPLICATION_CREDENTIALS` is set globally; the app should never pick it up implicitly (today it does not — Gemini uses its own key field).
3. Cloud image fallback sends user prompts/assets off-device; per your rule 14 this needs an explicit consent toggle before any automatic cloud escalation.
4. Logs: `logging.rs` writes jsonl; no redaction layer observed for provider headers — verify before adding request tracing.
5. Deploy path is gated, but `reprocess_model3d_asset` can supersede an approved asset; confirm UX warning exists (not verified).

## 10. Performance / hardware constraints (live)

RTX 3050 Laptop **4 GB VRAM** (1.9 GB already used), 16 GB RAM, driver 617.42, CUDA 12.1 + 13.0, smoke: `8.6`.
**C: has ~8 GB free** — a hard blocker for any new model; Wan fp16 + umt5 already consume ~9 GB.
Consequences: SDXL only with `--lowvram`; Hunyuan3D ~9 min/asset; no room for a 14B local LLM; sequential engine use is mandatory, not a preference.

## 11. Broken / duplicated / misleading

| Item | Evidence | Severity |
|---|---|---|
| `local` LLM provider unusable (no Ollama) | `llm_config.json` model `qwen2.5-coder:14b`, `:11434` closed | **High (misleading UI)** |
| `model_strategy::plan` emits non-registry provider ids | `"cloud.free"`, `"local.ollama"` in `model_strategy.rs:89,96,105` | Medium (dead recommendation) |
| Strategy hard-codes model names that may not exist | `gemini-nano-banana-2.1`, `"wan"`, `qwen/qwen3-coder:free` | Medium |
| TaskKind covers only 4 of 12 briefed intents | `model_strategy.rs:31` | High for "Smart Brain" scope |
| No per-task execution record | only `job_events` | High for explainability |
| `retry()` refuses at `max_attempts >= 5` | `jobs.rs:1154` | Low, pre-existing |
| Quota/backoff logic duplicated across image/video/hunyuan generators | 251 hits in `jobs.rs`, 104 in `image_generation.rs`, 53 in `video_generation.rs` | Low (don't refactor now) |
| `model-catalog.json` empty | 0 entries | Low |
| Two checkouts diverge (main 0.2.11 vs worktree 0.2.13) | see §0 | **High process risk** |

## 12. Reuse / extend / do not touch

**Reuse as-is:** `jobs.rs` queue + quota parking + `not_before_ms` claim gate; `asset_approvals`; `provider_quota_windows`; `gpu_guard`; `hunyuan_vram_preflight`; `asset_delivery` gates; batch recovery; `llm::call_with_installed_model_fallback`.

**Extend:** `providers.rs` (add `auth_status`, `last_latency_ms`, `last_success_at`, modality/context fields, per-provider probe); `model_strategy.rs` (TaskKind → 12, scoring, real ids); `provider_orchestrator.rs` (parallel-safe start only for non-GPU engines); `llm.rs` (per-task model table, not one active model).

**Do not touch:** approval commands and their Rust-side re-checks, quota park constants, migration history, `asset_delivery` deployment gate, engine launch args (`--lowvram --xformers`), `E2E_ALLOW_STALE_APP` guard.

## 13. Test baseline (measured today)

| Check | Result | Command |
|---|---|---|
| TypeScript | **pass**, exit 0 | `npm run typecheck` |
| Vitest | **36 files / 409 tests passed** (1.70 s) | `npm run test:js` |
| Rust unit tests present | **583 `#[test]`** (not executed this session — Phase 1 forbids load) | `grep -c "#\[test\]"` |
| E2E | **11/11 passed** on installed 0.2.13 (`test-results/e2e-full-0213.log`) | `node scripts/e2e/run.mjs --require-app --app …` |

## 14. Proposed Smart Brain — extension design

```
prompt → IntentClassifier (12 kinds, cheap heuristic first, LLM only when ambiguous)
       → CapabilityRegistry (configured / reachable / authenticated / tested per provider+model)
       → Selector::score(task, candidates)  [compat 40 · health 20 · latency 15 · cost 10 · context 10 · user-pref 5]
       → Router (task → executor: llm_chat | a1111 | comfy | hunyuan | blender | code_agent)
       → Executor (existing job queue; idempotency key)
       → Validator (file exists, size, format, metadata, engine exit, deploy target)
       → ExecutorRecord (task_id, intent, model, reason, fallbacks, latency, tokens, error class, validation)
```

New module: `src-tauri/src/brain.rs` (classifier + selector + record), plus migration `022_brain_task_runs.sql`. Everything else is edits to existing files:

| File | Change | Why | Regression guard |
|---|---|---|---|
| `providers.rs` | add auth/latency/modality fields to `ProviderHealth`/`ProviderView`; keep serialized defaults | status separation | existing 583 tests + new serialization tests |
| `model_strategy.rs` | 12 `TaskKind`s; scoring fn; registry-valid ids | the actual "smart" part | pure-function unit tests |
| `provider_orchestrator.rs` | optional non-GPU concurrency | startup time | e2e boot check |
| `llm.rs` | per-task model map (optional field, defaults preserved) | routing without changing user's active provider | config round-trip tests |
| `jobs.rs` | idempotency key column (additive) + circuit-breaker check at claim | duplicate-asset prevention | migration test + queue tests |
| `lib.rs` | wire new commands `brain_classify`, `brain_status`, `brain_history` | UI/telemetry | command registration test |
| `src/pages/StudioChatPage.tsx` | show chosen model + reason | explainability | existing 97 tests |

## 15. Implementation sequence (after approval)

1. **Phase 2 (foundation, low risk):** registry status fields + startup probes + persist `ProviderHealth` history. No routing change.
2. **Phase 3 (routing):** IntentClassifier + scored Selector + per-task model table, behind a feature flag defaulting to current behavior.
3. **Phase 4 (reliability):** circuit breaker, idempotency keys, backoff, output validator hooks.
4. **Phase 5 (observability):** `brain_task_runs` + UI "why this model" line.
5. **Phase 6 (UI):** status badges only where truthful; no developer clutter.

## 16. Risks & rollback

| Risk | Mitigation | Rollback |
|---|---|---|
| Routing change alters active provider silently (violates rule 13) | feature flag OFF by default; selector only *recommends* until user enables "Auto" | flip flag |
| Migration touches jobs table | additive `ALTER TABLE … ADD COLUMN`, no data rewrite | `DROP COLUMN` in a revert migration on a project copy |
| Extra probe traffic hits paid providers | probes use model-list/`GET /models` only, never completions | disable probe scheduler |
| VRAM exhaustion by new concurrency | keep serial GPU queue; only non-GPU engines parallel | revert orchestrator order list |
| Disk full during model ops | preflight disk check before any job that writes > 1 GB | job refuses early |

## 17. Open questions for the user (needed before Phase 2)

1. Should the Smart Brain auto-select providers, or only recommend while the user keeps manual control?
2. Is sending prompts/assets to Gemini allowed by default, or must every cloud escalation ask?
3. Do you want the `local` (Ollama) slot removed or kept disabled until a runtime is installed?
4. Approve moving API keys to Windows Credential Manager (changes config storage format)?
