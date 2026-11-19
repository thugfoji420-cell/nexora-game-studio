//! Sequential engine initialization with a bounded startup pass.
//!
//! Phase 2A.7 fixed the false "75 % stall": application startup is finished when
//! every engine has been *settled* (ready, degraded, failed, or intentionally
//! idle), not when every engine is ready. Phase 2A.8 adds the missing half — a
//! budget. Each engine gets a slice of the pass, a single health probe gets a
//! hard ceiling, and an engine that is still answering slowly is **deferred**:
//! the pass moves on, the studio opens, and a background task keeps evaluating
//! it (probe only — startup never launches an engine to move the progress bar).
//!
//! Truthfulness rules this module enforces:
//!
//! * An engine is never reported ready because startup wants to finish. Ready
//!   means its health endpoint answered.
//! * A deferred engine keeps its real, in-progress state. `background` marks it
//!   as no longer blocking startup; it does not make it settled.
//! * `startup_budget_expired` is only true when the *total* budget ran out
//!   before an engine was evaluated. A per-engine deferral is reported through
//!   `deferred_engine_ids` and the timeline, not as a fake budget failure.
//! * Only one initialization pass can run (`is_initialized`), and every engine
//!   evaluation carries an epoch. A late probe result from a superseded
//!   evaluation is dropped instead of overwriting newer state.

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::Emitter;
use tokio::sync::Mutex as AsyncMutex;

use crate::engine_timeline::{EngineEventDraft, EngineEventKind, EngineTimeline, EventSource};
use crate::probe_error::ProbeFailureKind;
use crate::resource_guard;
use crate::runtime_manager::{RuntimeManager, RuntimeStatus, StartOutcome, status_key};
use crate::startup_policy::StartupPolicy;

/// How often a deferred engine is re-probed. Long enough not to hammer a
/// loading engine, short enough that the provider card turns green promptly.
const BACKGROUND_POLL: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    #[default]
    Idle,
    Queued,
    Starting,
    Initializing,
    HealthChecking,
    Ready,
    Degraded,
    Failed,
    Stopping,
    Stopped,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub provider_id: String,
    pub display_name: String,
    pub state: ProviderState,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub ready_at: Option<String>,
    pub health_check_count: u32,
    /// Milliseconds this engine's evaluation took (pass or background).
    pub elapsed_ms: u64,
    /// Unix ms when the pass finished with this engine. `None` while it is
    /// still being evaluated in the background.
    pub evaluated_at_ms: Option<i64>,
    /// Evaluation continues after the startup pass; it no longer blocks the
    /// studio and it is not counted as settled until it finishes.
    pub background: bool,
    /// Typed classification of the last failed probe, if any.
    pub probe_failure_kind: Option<ProbeFailureKind>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestratorStatus {
    pub state: ProviderState,
    pub current_provider: Option<String>,
    pub providers: Vec<ProviderInfo>,
    pub startup_order: Vec<String>,
    /// Engines that are genuinely serving (`ready` or `degraded`).
    pub completed_count: usize,
    /// Engines the initialization pass has finished with — including the
    /// demand-started ones it deliberately left IDLE. `startupComplete` and
    /// this, never a fake readiness, decide whether the studio may open.
    pub settled_count: usize,
    pub total_count: usize,
    /// The sequential initialization pass has finished.
    pub startup_complete: bool,
    /// The total startup budget ran out before every engine was evaluated.
    pub startup_budget_expired: bool,
    /// Engines whose evaluation was deferred to the background.
    pub deferred_engine_ids: Vec<String>,
    /// Engines currently being evaluated in the background.
    pub background_count: usize,
    /// The startup timing policy this pass ran under.
    pub budget_ms: u64,
    /// Time the pass actually took.
    pub elapsed_ms: u64,
    /// Monotonic status revision. Events are emitted from concurrent tasks, so
    /// clients keep the highest revision and drop late duplicates.
    pub sequence: u64,
}

/// Everything known about one engine, in one place. Replaces the four parallel
/// maps the pass used to keep (state, error, health count, timing).
#[derive(Clone, Debug, Default)]
struct ProviderTrack {
    state: ProviderState,
    error: Option<String>,
    health_checks: u32,
    elapsed_ms: u64,
    evaluated_at_ms: Option<i64>,
    failure_kind: Option<ProbeFailureKind>,
}

struct PassStatus {
    elapsed_ms: u64,
    budget_ms: u64,
    budget_expired: bool,
    complete: bool,
}

#[derive(Clone)]
pub struct ProviderOrchestrator {
    runtime_manager: Arc<RuntimeManager>,
    app_handle: Option<tauri::AppHandle>,
    startup_order: Vec<String>,
    tracks: Arc<AsyncMutex<HashMap<String, ProviderTrack>>>,
    /// Engines handed to background evaluation.
    deferred: Arc<AsyncMutex<HashSet<String>>>,
    /// Engines being evaluated right now, after the pass.
    background: Arc<AsyncMutex<HashSet<String>>>,
    /// Per-engine evaluation epoch; a stale result is ignored.
    epochs: Arc<AsyncMutex<HashMap<String, u64>>>,
    is_initialized: Arc<AsyncMutex<bool>>,
    initialization_complete: Arc<AtomicBool>,
    budget_expired: Arc<AtomicBool>,
    pass_elapsed_ms: Arc<AtomicU64>,
    sequence: Arc<AtomicU64>,
    policy: StartupPolicy,
    timeline: Option<Arc<EngineTimeline>>,
}

impl ProviderOrchestrator {
    pub fn new(runtime_manager: Arc<RuntimeManager>) -> Self {
        Self {
            runtime_manager,
            app_handle: None,
            startup_order: vec![
                "automatic1111".to_string(),
                "hunyuan3d".to_string(),
                "blender".to_string(),
                "comfyui".to_string(),
            ],
            tracks: Arc::new(AsyncMutex::new(HashMap::new())),
            deferred: Arc::new(AsyncMutex::new(HashSet::new())),
            background: Arc::new(AsyncMutex::new(HashSet::new())),
            epochs: Arc::new(AsyncMutex::new(HashMap::new())),
            is_initialized: Arc::new(AsyncMutex::new(false)),
            initialization_complete: Arc::new(AtomicBool::new(false)),
            budget_expired: Arc::new(AtomicBool::new(false)),
            pass_elapsed_ms: Arc::new(AtomicU64::new(0)),
            sequence: Arc::new(AtomicU64::new(0)),
            policy: StartupPolicy::default(),
            timeline: None,
        }
    }

    pub fn set_app_handle(&mut self, handle: tauri::AppHandle) {
        self.app_handle = Some(handle);
    }

    pub fn set_timeline(&mut self, timeline: Arc<EngineTimeline>) {
        self.timeline = Some(timeline);
    }

    /// The central timing policy in force. Read by tests; production always
    /// uses [`StartupPolicy::default`].
    #[cfg(test)]
    pub fn policy(&self) -> StartupPolicy {
        self.policy
    }

    fn note(&self, draft: EngineEventDraft) {
        if let Some(timeline) = &self.timeline {
            timeline.record_quietly(&draft);
        }
    }

    fn emit_event(&self, event: &str, payload: impl Serialize + Clone) {
        if let Some(handle) = &self.app_handle {
            let _ = handle.emit(event, payload);
        }
    }

    fn emit_log(&self, level: &str, provider_id: &str, message: &str) {
        self.emit_event(
            "orchestrator://log",
            serde_json::json!({
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "level": level,
                "providerId": provider_id,
                "message": message,
            }),
        );
    }

    fn emit_state_change(&self, provider_id: &str, state: ProviderState) {
        self.emit_event(
            "orchestrator://state-changed",
            serde_json::json!({
                "providerId": provider_id,
                "state": state,
            }),
        );
    }

    fn emit_progress(&self) {
        let tracks = self.tracks.clone();
        let deferred = self.deferred.clone();
        let background = self.background.clone();
        let startup_order = self.startup_order.clone();
        let app_handle = self.app_handle.clone();
        // Taken before the spawned task runs, so the revision and the state it
        // describes belong together even if several updates race.
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let pass = self.pass_status();

        tokio::spawn(async move {
            let tracks = tracks.lock().await.clone();
            let deferred = deferred.lock().await.clone();
            let background = background.lock().await.clone();
            let status = build_status(
                &startup_order,
                &tracks,
                &deferred,
                &background,
                &pass,
                sequence,
            );
            if let Some(handle) = app_handle {
                let _ = handle.emit("orchestrator://progress", status);
            }
        });
    }

    fn pass_status(&self) -> PassStatus {
        PassStatus {
            elapsed_ms: self.pass_elapsed_ms.load(Ordering::SeqCst),
            budget_ms: self.policy.total_budget.as_millis() as u64,
            budget_expired: self.budget_expired.load(Ordering::SeqCst),
            complete: self.initialization_complete.load(Ordering::SeqCst),
        }
    }

    /// Start evaluating one engine and return its epoch. Any result carrying an
    /// older epoch is stale by definition.
    async fn begin_evaluation(&self, provider_id: &str) -> u64 {
        let mut epochs = self.epochs.lock().await;
        let epoch = epochs.entry(provider_id.to_string()).or_insert(0);
        *epoch += 1;
        let epoch = *epoch;
        drop(epochs);
        let mut background = self.background.lock().await;
        background.remove(provider_id);
        drop(background);
        let mut tracks = self.tracks.lock().await;
        let track = tracks.entry(provider_id.to_string()).or_default();
        track.failure_kind = None;
        track.error = None;
        track.elapsed_ms = 0;
        track.evaluated_at_ms = None;
        epoch
    }

    async fn epoch_is_current(&self, provider_id: &str, epoch: u64) -> bool {
        self.epochs
            .lock()
            .await
            .get(provider_id)
            .copied()
            .map(|current| current == epoch)
            .unwrap_or(false)
    }

    async fn update_track<F>(&self, provider_id: &str, update: F)
    where
        F: FnOnce(&mut ProviderTrack),
    {
        let mut tracks = self.tracks.lock().await;
        update(tracks.entry(provider_id.to_string()).or_default());
    }

    /// Set a state only if the evaluation that produced it is still current.
    async fn set_state_if_current(
        &self,
        provider_id: &str,
        epoch: u64,
        state: ProviderState,
    ) -> bool {
        if !self.epoch_is_current(provider_id, epoch).await {
            return false;
        }
        self.update_track(provider_id, |track| track.state = state)
            .await;
        self.emit_state_change(provider_id, state);
        true
    }

    /// The sequential pass.
    ///
    /// Never cancels a start: [`RuntimeManager::start_runtime_bounded`] returns
    /// `StartedNotReady` when its wait expires, which is what keeps a spawned
    /// child from being orphaned by a dropped future.
    pub async fn initialize_sequential(&self) -> Result<(), String> {
        {
            let mut is_initialized = self.is_initialized.lock().await;
            if *is_initialized {
                return Ok(());
            }
            *is_initialized = true;
        }

        let pass_start = Instant::now();
        self.emit_log(
            "info",
            "system",
            &format!(
                "Starting sequential provider initialization (budget {}s, {}s per engine)",
                self.policy.total_budget.as_secs(),
                self.policy.per_engine_budget.as_secs()
            ),
        );
        self.emit_event(
            "orchestrator://started",
            serde_json::json!({
                "startupOrder": self.startup_order,
                "budgetMs": self.policy.total_budget.as_millis() as u64,
            }),
        );

        for provider_id in &self.startup_order {
            let slice = self.policy.slice_for(pass_start.elapsed());
            let epoch = self.begin_evaluation(provider_id).await;

            if slice.allowed.is_zero() {
                // The pass has no time left for this engine. It is not skipped
                // forever: background evaluation takes it from here.
                if slice.budget_exhausted {
                    self.budget_expired.store(true, Ordering::SeqCst);
                }
                self.defer_engine(provider_id, epoch, "startup_budget", 0)
                    .await;
                continue;
            }

            let engine_start = Instant::now();
            let deadline = engine_start + slice.allowed;
            let outcome = self.initialize_provider(provider_id, epoch, deadline).await;
            let elapsed = engine_start.elapsed().as_millis() as u64;
            self.finish_engine(provider_id, elapsed).await;

            if outcome == ProviderOutcome::Deferred {
                self.defer_engine(provider_id, epoch, "per_engine_budget", elapsed)
                    .await;
            }
            self.emit_progress();
        }

        let elapsed = pass_start.elapsed();
        self.pass_elapsed_ms
            .store(elapsed.as_millis() as u64, Ordering::SeqCst);
        // The pass itself is over: the studio may open. Engines still being
        // evaluated keep their real state and are flagged as background work.
        self.initialization_complete.store(true, Ordering::SeqCst);

        let tracks = self.tracks.lock().await;
        let ready_count = tracks
            .values()
            .filter(|track| matches!(track.state, ProviderState::Ready | ProviderState::Degraded))
            .count();
        drop(tracks);
        let background = self.background.lock().await.len();
        let deferred = self.deferred.lock().await.len();

        self.emit_log(
            "info",
            "system",
            &format!(
                "Provider initialization pass finished in {}ms: {}/{} ready, {} deferred to background",
                elapsed.as_millis(),
                ready_count,
                self.startup_order.len(),
                background
            ),
        );
        self.note(
            EngineEventDraft::new(
                "startup",
                if self.budget_expired.load(Ordering::SeqCst) {
                    EngineEventKind::StartupBudgetExpired
                } else {
                    EngineEventKind::StartupCompleted
                },
                EventSource::Startup,
            )
            .summary(format!(
                "Startup pass finished in {}ms ({} ready, {} deferred)",
                elapsed.as_millis(),
                ready_count,
                deferred
            ))
            .status("complete")
            .detail("elapsedMs", elapsed.as_millis() as u64)
            .detail("readyCount", ready_count)
            .detail("totalCount", self.startup_order.len())
            .detail("backgroundCount", background)
            .detail("deferredCount", deferred)
            .detail("budgetMs", self.policy.total_budget.as_millis() as u64),
        );

        self.emit_progress();
        self.emit_event(
            "orchestrator://completed",
            serde_json::json!({
                "readyCount": ready_count,
                "totalCount": self.startup_order.len(),
                "elapsedMs": elapsed.as_millis() as u64,
                "deferredCount": deferred,
            }),
        );

        Ok(())
    }

    async fn initialize_provider(
        &self,
        provider_id: &str,
        epoch: u64,
        deadline: Instant,
    ) -> ProviderOutcome {
        let display_name = get_display_name(provider_id);

        self.emit_log("info", provider_id, &format!("Initializing {display_name}"));
        self.set_state_if_current(provider_id, epoch, ProviderState::Queued)
            .await;
        self.emit_progress();

        self.emit_log(
            "info",
            provider_id,
            &format!("Checking if {display_name} is already running"),
        );
        self.set_state_if_current(provider_id, epoch, ProviderState::HealthChecking)
            .await;
        self.emit_progress();

        // A probe is a bounded observation, never a launch. Blender's
        // `--version` check is a synchronous subprocess and cannot be
        // interrupted by the timeout; it answers in well under a second.
        let probe_budget = self.policy.probe_budget.min(
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1)),
        );
        let probe_start = Instant::now();
        let probed =
            tokio::time::timeout(probe_budget, self.runtime_manager.check_health(provider_id))
                .await;
        let probe_elapsed = probe_start.elapsed();

        let health = match probed {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => {
                // `check_health` already recorded the typed probe failure.
                self.record_probe_failure(provider_id, &error, probe_elapsed, epoch)
                    .await;
                RuntimeStatus::Unavailable
            }
            Err(_) => {
                // Our own budget expired before the provider answered. This is
                // not a provider fault and must not become a red card.
                self.record_probe_timeout(provider_id, probe_elapsed, epoch)
                    .await;
                self.emit_log(
                    "warn",
                    provider_id,
                    &format!(
                        "{display_name} probe exceeded its {}ms budget — continuing in the background",
                        probe_budget.as_millis()
                    ),
                );
                // Still checking: the pass will defer it.
                self.set_state_if_current(provider_id, epoch, ProviderState::HealthChecking)
                    .await;
                return ProviderOutcome::Deferred;
            }
        };

        self.update_track(provider_id, |track| track.health_checks += 1)
            .await;

        if health == RuntimeStatus::Ready {
            self.emit_log(
                "info",
                provider_id,
                &format!("{display_name} is already running"),
            );
            self.note(
                EngineEventDraft::new(
                    provider_id,
                    EngineEventKind::ProbeSucceeded,
                    EventSource::Startup,
                )
                .summary(format!("{display_name} answered its health probe"))
                .status(status_key(health))
                .detail("elapsedMs", probe_elapsed.as_millis() as u64),
            );
            self.set_state_if_current(provider_id, epoch, ProviderState::Ready)
                .await;
            self.emit_progress();
            return ProviderOutcome::Settled;
        }

        // Heavyweight engines are job-demand only. Checking health above still
        // adopts an engine that was already running (manual start or a job), but
        // opening the app must not launch Hunyuan3D/ComfyUI/A1111. Their jobs
        // start them through the engine healer, which still runs preflight.
        if !resource_guard::may_start_at_initialization(provider_id, false) {
            self.emit_log(
                "info",
                provider_id,
                &format!("{display_name} starts on demand; skipping startup launch"),
            );
            let idle_state = if health == RuntimeStatus::Failed {
                ProviderState::Failed
            } else {
                ProviderState::Idle
            };
            self.set_state_if_current(provider_id, epoch, idle_state)
                .await;
            self.emit_progress();
            return ProviderOutcome::Settled;
        }

        self.emit_log("info", provider_id, &format!("Starting {display_name}"));
        self.set_state_if_current(provider_id, epoch, ProviderState::Starting)
            .await;
        self.emit_progress();

        // Never more than this engine's slice of the pass. The child keeps
        // loading after the wait; `StartedNotReady` hands it to background
        // evaluation with no orphaned process and no fabricated failure.
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(self.policy.per_engine_budget);
        let start_result = self
            .runtime_manager
            .start_runtime_bounded(provider_id, wait)
            .await;

        match start_result {
            Ok(StartOutcome::Ready) => {
                self.emit_log("info", provider_id, &format!("{display_name} is ready"));
                self.set_state_if_current(provider_id, epoch, ProviderState::Ready)
                    .await;
                self.emit_progress();
                ProviderOutcome::Settled
            }
            Ok(StartOutcome::StartedNotReady { pid }) => {
                let pid = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
                self.emit_log(
                    "info",
                    provider_id,
                    &format!(
                        "{display_name} is still starting{pid} — the studio will open and it will finish in the background"
                    ),
                );
                self.set_state_if_current(provider_id, epoch, ProviderState::Initializing)
                    .await;
                self.emit_progress();
                ProviderOutcome::Deferred
            }
            Err(start_error) => {
                let error = start_error.to_string();
                self.emit_log(
                    "error",
                    provider_id,
                    &format!("Failed to start {display_name}: {error}"),
                );
                self.update_track(provider_id, |track| {
                    track.error = Some(error);
                    track.failure_kind = Some(ProbeFailureKind::Unknown);
                })
                .await;
                self.set_state_if_current(provider_id, epoch, ProviderState::Failed)
                    .await;
                self.emit_progress();
                ProviderOutcome::Settled
            }
        }
    }

    async fn record_probe_failure(
        &self,
        provider_id: &str,
        error: &crate::runtime_manager::RuntimeError,
        elapsed: Duration,
        epoch: u64,
    ) {
        let kind = match error {
            crate::runtime_manager::RuntimeError::Probe(failure) => Some(failure.kind),
            _ => None,
        };
        self.update_track(provider_id, |track| track.failure_kind = kind)
            .await;
        if !self.epoch_is_current(provider_id, epoch).await {
            return;
        }
        self.note(
            EngineEventDraft::new(
                provider_id,
                EngineEventKind::ProbeFailed,
                EventSource::Startup,
            )
            .summary(format!(
                "{} probe failed{}",
                get_display_name(provider_id),
                kind.map(|kind| format!(" ({})", kind.as_str()))
                    .unwrap_or_default()
            ))
            .status("not_answering")
            .detail("elapsedMs", elapsed.as_millis() as u64)
            .detail("detail", error.to_string()),
        );
    }

    async fn record_probe_timeout(&self, provider_id: &str, elapsed: Duration, epoch: u64) {
        self.update_track(provider_id, |track| {
            track.failure_kind = Some(ProbeFailureKind::Timeout)
        })
        .await;
        if !self.epoch_is_current(provider_id, epoch).await {
            return;
        }
        self.note(
            EngineEventDraft::new(
                provider_id,
                EngineEventKind::ProbeFailed,
                EventSource::Startup,
            )
            .summary(format!(
                "{} probe exceeded the startup probe budget",
                get_display_name(provider_id)
            ))
            .status("checking")
            .probe_failure(ProbeFailureKind::Timeout)
            .detail("elapsedMs", elapsed.as_millis() as u64),
        );
    }

    /// Mark an engine as no longer holding the pass, then keep evaluating it.
    async fn defer_engine(
        &self,
        provider_id: &str,
        epoch: u64,
        reason: &'static str,
        elapsed_ms: u64,
    ) {
        {
            let mut deferred = self.deferred.lock().await;
            deferred.insert(provider_id.to_string());
        }
        {
            let mut background = self.background.lock().await;
            background.insert(provider_id.to_string());
        }
        self.emit_log(
            "info",
            provider_id,
            &format!(
                "{} deferred after {}ms ({reason}) — continuing in the background",
                get_display_name(provider_id),
                elapsed_ms
            ),
        );
        self.note(
            EngineEventDraft::new(
                provider_id,
                EngineEventKind::EvaluationDeferred,
                EventSource::Startup,
            )
            .summary(format!(
                "{} evaluation deferred to the background",
                get_display_name(provider_id)
            ))
            .detail("reason", reason)
            .detail("elapsedMs", elapsed_ms)
            .detail("budgetMs", self.policy.total_budget.as_millis() as u64),
        );
        self.emit_progress();

        let orchestrator = self.clone();
        let provider_id = provider_id.to_string();
        tokio::spawn(async move {
            orchestrator
                .run_background_evaluation(provider_id, epoch)
                .await;
        });
    }

    /// Probe a deferred engine until it settles, its grace expires, or a newer
    /// evaluation supersedes this one. Probes only: never a launch, never a
    /// model load, never a generation.
    async fn run_background_evaluation(&self, provider_id: String, epoch: u64) {
        let started = Instant::now();
        let deadline = started + self.policy.background_grace;
        self.note(
            EngineEventDraft::new(
                &provider_id,
                EngineEventKind::BackgroundEvaluationStarted,
                EventSource::Startup,
            )
            .summary(format!(
                "{} is being evaluated in the background",
                get_display_name(&provider_id)
            ))
            .detail("graceMs", self.policy.background_grace.as_millis() as u64),
        );

        loop {
            if !self.epoch_is_current(&provider_id, epoch).await {
                // A newer evaluation owns this engine; this result is stale.
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(BACKGROUND_POLL).await;
            if !self.epoch_is_current(&provider_id, epoch).await {
                return;
            }

            let probe = tokio::time::timeout(
                self.policy.probe_budget,
                self.runtime_manager.check_health(&provider_id),
            )
            .await;

            let settled_state = match probe {
                Ok(Ok(RuntimeStatus::Ready)) => Some(ProviderState::Ready),
                Ok(Ok(RuntimeStatus::Degraded)) => Some(ProviderState::Degraded),
                Ok(Ok(RuntimeStatus::Failed)) => Some(ProviderState::Failed),
                Ok(Ok(RuntimeStatus::Unavailable)) => {
                    // A demand-started engine that never answered is idle, not
                    // broken — the same rule the Providers page uses.
                    if resource_guard::is_demand_started(&provider_id) {
                        Some(ProviderState::Idle)
                    } else {
                        // A resident service Nexora tried to start and could
                        // not reach is a genuine failure to report.
                        Some(ProviderState::Failed)
                    }
                }
                Ok(Ok(RuntimeStatus::NotConfigured))
                | Ok(Ok(RuntimeStatus::NotInstalled))
                | Ok(Ok(RuntimeStatus::Stopped)) => Some(ProviderState::Idle),
                // Still starting/loading: keep observing.
                Ok(Ok(RuntimeStatus::Starting)) => None,
                Ok(Err(error)) => {
                    self.record_probe_failure(&provider_id, &error, BACKGROUND_POLL, epoch)
                        .await;
                    None
                }
                Err(_) => {
                    self.record_probe_timeout(&provider_id, BACKGROUND_POLL, epoch)
                        .await;
                    None
                }
            };

            if let Some(state) = settled_state {
                if self.set_state_if_current(&provider_id, epoch, state).await {
                    let elapsed = started.elapsed().as_millis() as u64;
                    self.finish_engine(&provider_id, elapsed).await;
                    self.clear_background(&provider_id).await;
                    self.note(
                        EngineEventDraft::new(
                            &provider_id,
                            EngineEventKind::BackgroundEvaluationFinished,
                            EventSource::Startup,
                        )
                        .summary(format!(
                            "{} finished background evaluation: {}",
                            get_display_name(&provider_id),
                            provider_state_key(state)
                        ))
                        .status(provider_state_key(state))
                        .detail("elapsedMs", elapsed),
                    );
                    self.emit_progress();
                }
                return;
            }
        }

        // Grace expired with the engine still not settled. Adopt whatever the
        // runtime manager actually recorded (never invent a failure) and stop
        // spending probes on it.
        if self.epoch_is_current(&provider_id, epoch).await {
            if let Ok(state) = self.runtime_manager.get_runtime(&provider_id).await {
                let mapped = map_runtime_status(state.status, &provider_id);
                self.set_state_if_current(&provider_id, epoch, mapped).await;
            }
            self.clear_background(&provider_id).await;
            let elapsed = started.elapsed().as_millis() as u64;
            self.finish_engine(&provider_id, elapsed).await;
            self.emit_log(
                "warn",
                &provider_id,
                &format!(
                    "{} did not settle within the {}s background window — leaving its last known state",
                    get_display_name(&provider_id),
                    self.policy.background_grace.as_secs()
                ),
            );
            self.note(
                EngineEventDraft::new(
                    &provider_id,
                    EngineEventKind::BackgroundEvaluationFinished,
                    EventSource::Startup,
                )
                .summary(format!(
                    "{} background evaluation window ended",
                    get_display_name(&provider_id)
                ))
                .status("unsettled")
                .detail("elapsedMs", elapsed)
                .detail("reason", "background_grace_expired"),
            );
            self.emit_progress();
        }
    }

    async fn clear_background(&self, provider_id: &str) {
        let mut background = self.background.lock().await;
        background.remove(provider_id);
    }

    async fn finish_engine(&self, provider_id: &str, elapsed_ms: u64) {
        let evaluated_at = chrono::Utc::now().timestamp_millis();
        self.update_track(provider_id, |track| {
            track.elapsed_ms = elapsed_ms;
            track.evaluated_at_ms = Some(evaluated_at);
        })
        .await;
    }

    pub async fn get_status(&self) -> OrchestratorStatus {
        let tracks = self.tracks.lock().await.clone();
        let deferred = self.deferred.lock().await.clone();
        let background = self.background.lock().await.clone();
        build_status(
            &self.startup_order,
            &tracks,
            &deferred,
            &background,
            &self.pass_status(),
            self.sequence.load(Ordering::SeqCst),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderOutcome {
    Settled,
    Deferred,
}

/// A provider state the initialization pass is finished with.
///
/// `Idle` is included on purpose: a demand-started engine the pass decided not
/// to launch is *settled*, not pending. `Failed` is settled too — it is a
/// result, and the startup screen must show it rather than wait for it.
fn is_settled(state: ProviderState) -> bool {
    matches!(
        state,
        ProviderState::Ready
            | ProviderState::Degraded
            | ProviderState::Failed
            | ProviderState::Idle
            | ProviderState::Stopped
    )
}

/// A state that still represents work in progress.
fn is_in_progress(state: ProviderState) -> bool {
    matches!(
        state,
        ProviderState::Queued
            | ProviderState::Starting
            | ProviderState::Initializing
            | ProviderState::HealthChecking
            | ProviderState::Stopping
    )
}

pub fn provider_state_key(state: ProviderState) -> &'static str {
    match state {
        ProviderState::Idle => "idle",
        ProviderState::Queued => "queued",
        ProviderState::Starting => "starting",
        ProviderState::Initializing => "initializing",
        ProviderState::HealthChecking => "health_checking",
        ProviderState::Ready => "ready",
        ProviderState::Degraded => "degraded",
        ProviderState::Failed => "failed",
        ProviderState::Stopping => "stopping",
        ProviderState::Stopped => "stopped",
    }
}

/// Build a status snapshot. Shared by the command read and the progress event
/// so both always agree on counts, the current engine and completion.
fn build_status(
    startup_order: &[String],
    tracks: &HashMap<String, ProviderTrack>,
    deferred: &HashSet<String>,
    background: &HashSet<String>,
    pass: &PassStatus,
    sequence: u64,
) -> OrchestratorStatus {
    let providers: Vec<ProviderInfo> = startup_order
        .iter()
        .map(|id| {
            let track = tracks.get(id).cloned().unwrap_or_default();
            ProviderInfo {
                provider_id: id.clone(),
                display_name: get_display_name(id),
                state: track.state,
                error: track.error,
                started_at: None,
                ready_at: None,
                health_check_count: track.health_checks,
                elapsed_ms: track.elapsed_ms,
                evaluated_at_ms: track.evaluated_at_ms,
                background: background.contains(id) && is_in_progress(track.state),
                probe_failure_kind: track.failure_kind,
            }
        })
        .collect();

    let completed_count = providers
        .iter()
        .filter(|p| matches!(p.state, ProviderState::Ready | ProviderState::Degraded))
        .count();
    let settled_count = providers.iter().filter(|p| is_settled(p.state)).count();
    let background_count = providers.iter().filter(|p| p.background).count();
    let current_provider = providers
        .iter()
        .find(|p| {
            !p.background
                && matches!(
                    p.state,
                    ProviderState::Starting
                        | ProviderState::Initializing
                        | ProviderState::HealthChecking
                )
        })
        .map(|p| p.provider_id.clone());

    // Background work no longer holds startup open: it is reported separately.
    let any_in_progress = providers
        .iter()
        .any(|p| is_in_progress(p.state) && !background.contains(&p.provider_id));
    let state = if any_in_progress {
        ProviderState::Starting
    } else if pass.complete || settled_count == startup_order.len() {
        ProviderState::Ready
    } else {
        ProviderState::Idle
    };

    let mut deferred_engine_ids: Vec<String> = deferred.iter().cloned().collect();
    deferred_engine_ids.sort();

    OrchestratorStatus {
        state,
        current_provider,
        providers,
        startup_order: startup_order.to_vec(),
        completed_count,
        settled_count,
        total_count: startup_order.len(),
        startup_complete: pass.complete,
        startup_budget_expired: pass.budget_expired,
        deferred_engine_ids,
        background_count,
        budget_ms: pass.budget_ms,
        elapsed_ms: pass.elapsed_ms,
        sequence,
    }
}

/// Translate a runtime status into the provider state the startup screen shows.
/// Used when a deferred engine's background window ends: the last recorded
/// runtime status is the evidence, and expecting it to be "ready" would be a
/// lie either way.
fn map_runtime_status(status: RuntimeStatus, provider_id: &str) -> ProviderState {
    match status {
        RuntimeStatus::Ready => ProviderState::Ready,
        RuntimeStatus::Degraded => ProviderState::Degraded,
        RuntimeStatus::Failed => ProviderState::Failed,
        RuntimeStatus::Starting => ProviderState::Initializing,
        RuntimeStatus::Stopped | RuntimeStatus::NotConfigured | RuntimeStatus::NotInstalled => {
            ProviderState::Idle
        }
        RuntimeStatus::Unavailable => {
            if resource_guard::is_demand_started(provider_id) {
                ProviderState::Idle
            } else {
                ProviderState::Failed
            }
        }
    }
}

fn get_display_name(provider_id: &str) -> String {
    match provider_id {
        "automatic1111" => "Automatic1111".to_string(),
        "hunyuan3d" => "Hunyuan3D".to_string(),
        "blender" => "Blender".to_string(),
        "comfyui" => "ComfyUI".to_string(),
        _ => provider_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(state: ProviderState) -> ProviderTrack {
        ProviderTrack {
            state,
            ..Default::default()
        }
    }

    fn tracks(entries: &[(&str, ProviderState)]) -> HashMap<String, ProviderTrack> {
        entries
            .iter()
            .map(|(id, state)| (id.to_string(), track(*state)))
            .collect()
    }

    fn order() -> Vec<String> {
        vec![
            "automatic1111".to_string(),
            "hunyuan3d".to_string(),
            "blender".to_string(),
            "comfyui".to_string(),
        ]
    }

    fn pass(complete: bool) -> PassStatus {
        PassStatus {
            elapsed_ms: 12_000,
            budget_ms: 45_000,
            budget_expired: false,
            complete,
        }
    }

    fn build(
        entries: &[(&str, ProviderState)],
        deferred: &[&str],
        background: &[&str],
        pass: &PassStatus,
    ) -> OrchestratorStatus {
        build_status(
            &order(),
            &tracks(entries),
            &deferred.iter().map(|id| id.to_string()).collect(),
            &background.iter().map(|id| id.to_string()).collect(),
            pass,
            1,
        )
    }

    #[test]
    fn every_engine_ready_is_a_complete_startup() {
        let status = build(
            &[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Ready),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Ready),
            ],
            &[],
            &[],
            &pass(true),
        );
        assert!(status.startup_complete);
        assert_eq!((status.completed_count, status.settled_count), (4, 4));
        assert_eq!(status.state, ProviderState::Ready);
        assert_eq!(status.budget_ms, 45_000);
        assert_eq!(status.elapsed_ms, 12_000);
    }

    #[test]
    fn a_demand_started_idle_engine_is_settled_but_not_ready() {
        let status = build(
            &[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Idle),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Ready),
            ],
            &[],
            &[],
            &pass(true),
        );
        assert_eq!(status.completed_count, 3);
        assert_eq!(status.settled_count, 4);
        assert!(status.startup_complete);
        let hunyuan = status
            .providers
            .iter()
            .find(|p| p.provider_id == "hunyuan3d")
            .unwrap();
        assert_eq!(hunyuan.state, ProviderState::Idle);
    }

    #[test]
    fn a_start_in_progress_keeps_the_pass_open_until_it_is_finished() {
        let running = build(
            &[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::HealthChecking),
                ("blender", ProviderState::Queued),
                ("comfyui", ProviderState::Idle),
            ],
            &[],
            &[],
            &pass(false),
        );
        assert!(!running.startup_complete);
        assert_eq!(running.settled_count, 2);
        assert_eq!(running.current_provider.as_deref(), Some("hunyuan3d"));
        assert_eq!(running.state, ProviderState::Starting);

        let finished = build(
            &[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Starting),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Idle),
            ],
            &[],
            &[],
            &pass(true),
        );
        assert!(finished.startup_complete);
    }

    #[test]
    fn a_deferred_engine_no_longer_blocks_the_studio() {
        // Hunyuan3D is still starting, but the pass is over and it was handed
        // to background evaluation: the studio may open, and the engine is
        // still reported truthfully as starting.
        let status = build(
            &[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::HealthChecking),
                ("blender", ProviderState::Idle),
                ("comfyui", ProviderState::Idle),
            ],
            &["hunyuan3d"],
            &["hunyuan3d"],
            &pass(true),
        );
        assert!(status.startup_complete);
        assert_eq!(status.background_count, 1);
        assert_eq!(status.deferred_engine_ids, vec!["hunyuan3d".to_string()]);
        // It is not settled and never counted as ready.
        assert_eq!(status.settled_count, 3);
        assert_eq!(status.completed_count, 1);
        // No current provider: nothing is blocking any more.
        assert_eq!(status.current_provider, None);
        assert_eq!(status.state, ProviderState::Ready);
        let hunyuan = status
            .providers
            .iter()
            .find(|p| p.provider_id == "hunyuan3d")
            .unwrap();
        assert_eq!(hunyuan.state, ProviderState::HealthChecking);
        assert!(hunyuan.background);
    }

    #[test]
    fn budget_expiry_is_reported_only_when_the_total_budget_ran_out() {
        let expired = PassStatus {
            budget_expired: true,
            complete: true,
            ..pass(true)
        };
        let status = build(
            &[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Idle),
                ("blender", ProviderState::Idle),
                ("comfyui", ProviderState::Queued),
            ],
            &["comfyui"],
            &["comfyui"],
            &expired,
        );
        assert!(status.startup_budget_expired);
        assert!(status.startup_complete);
        assert_eq!(status.background_count, 1);
    }

    #[test]
    fn a_genuine_failure_is_settled_and_keeps_its_error() {
        let mut tracks = tracks(&[
            ("automatic1111", ProviderState::Failed),
            ("hunyuan3d", ProviderState::Idle),
            ("blender", ProviderState::Ready),
            ("comfyui", ProviderState::Idle),
        ]);
        tracks.get_mut("automatic1111").unwrap().error = Some("port in use".to_string());
        let status = build_status(
            &order(),
            &tracks,
            &HashSet::new(),
            &HashSet::new(),
            &pass(true),
            5,
        );
        assert_eq!(status.settled_count, 4);
        assert_eq!(status.completed_count, 1);
        let failed = status
            .providers
            .iter()
            .find(|p| p.provider_id == "automatic1111")
            .unwrap();
        assert_eq!(failed.error.as_deref(), Some("port in use"));
    }

    #[test]
    fn missing_state_reads_as_idle_never_ready() {
        let status = build_status(
            &order(),
            &HashMap::new(),
            &HashSet::new(),
            &HashSet::new(),
            &pass(false),
            0,
        );
        assert!(
            status
                .providers
                .iter()
                .all(|p| p.state == ProviderState::Idle)
        );
        assert_eq!(status.completed_count, 0);
        assert_eq!(status.settled_count, 4);
    }

    #[test]
    fn per_engine_timing_and_typed_probe_failure_survive_the_contract() {
        let mut tracks = tracks(&[("hunyuan3d", ProviderState::Idle)]);
        {
            let track = tracks.get_mut("hunyuan3d").unwrap();
            track.elapsed_ms = 12_345;
            track.evaluated_at_ms = Some(1_700_000_000_000);
            track.failure_kind = Some(ProbeFailureKind::Timeout);
            track.health_checks = 3;
        }
        let status = build_status(
            &order(),
            &tracks,
            &HashSet::new(),
            &HashSet::new(),
            &pass(true),
            2,
        );
        let hunyuan = status
            .providers
            .iter()
            .find(|p| p.provider_id == "hunyuan3d")
            .unwrap();
        assert_eq!(hunyuan.elapsed_ms, 12_345);
        assert_eq!(hunyuan.evaluated_at_ms, Some(1_700_000_000_000));
        assert_eq!(hunyuan.probe_failure_kind, Some(ProbeFailureKind::Timeout));
        assert_eq!(hunyuan.health_check_count, 3);
        assert_eq!(status.sequence, 2);
    }

    #[test]
    fn settled_and_in_progress_classification_matches_the_policy() {
        for state in [
            ProviderState::Ready,
            ProviderState::Degraded,
            ProviderState::Failed,
            ProviderState::Idle,
            ProviderState::Stopped,
        ] {
            assert!(is_settled(state), "{state:?} must be settled");
            assert!(!is_in_progress(state), "{state:?} must not be in progress");
        }
        for state in [
            ProviderState::Queued,
            ProviderState::Starting,
            ProviderState::Initializing,
            ProviderState::HealthChecking,
            ProviderState::Stopping,
        ] {
            assert!(!is_settled(state), "{state:?} must not be settled");
            assert!(is_in_progress(state), "{state:?} must be in progress");
        }
    }

    #[test]
    fn an_expired_background_window_adopts_the_real_runtime_status() {
        assert_eq!(
            map_runtime_status(RuntimeStatus::Ready, "hunyuan3d"),
            ProviderState::Ready
        );
        assert_eq!(
            map_runtime_status(RuntimeStatus::Degraded, "comfyui"),
            ProviderState::Degraded
        );
        assert_eq!(
            map_runtime_status(RuntimeStatus::Failed, "automatic1111"),
            ProviderState::Failed
        );
        // Still loading is reported as in progress, never as ready.
        assert_eq!(
            map_runtime_status(RuntimeStatus::Starting, "hunyuan3d"),
            ProviderState::Initializing
        );
        // A demand-started engine nobody launched is idle, not failed.
        for id in ["automatic1111", "hunyuan3d", "comfyui"] {
            assert_eq!(
                map_runtime_status(RuntimeStatus::Unavailable, id),
                ProviderState::Idle
            );
        }
        assert_eq!(
            map_runtime_status(RuntimeStatus::Unavailable, "some_service"),
            ProviderState::Failed
        );
        assert_eq!(
            map_runtime_status(RuntimeStatus::Stopped, "hunyuan3d"),
            ProviderState::Idle
        );
    }

    #[test]
    fn the_startup_policy_is_the_single_source_of_budget_timing() {
        let orchestrator = ProviderOrchestrator::new(Arc::new(RuntimeManager::new()));
        let policy = orchestrator.policy();
        assert_eq!(policy.total_budget, StartupPolicy::default().total_budget);
        assert!(policy.probe_budget < policy.total_budget);
    }
}
