use crate::engine_logs::{EngineLog, spawn_with_logs};
use crate::engine_timeline::{
    EngineEventDraft, EngineEventKind, EngineOwnership, EngineTimeline, EventSource,
};
use crate::probe_error::ProbeFailure;
use crate::resource_guard;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::Emitter;
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeType {
    Automatic1111,
    Hunyuan3D,
    Blender,
    Comfyui,
}

/// How long a child Nexora spawned may take to answer its health endpoint
/// before the start is called a genuine failure. A1111 spends ~25-40 s loading
/// a checkpoint and Hunyuan3D can take longer; this is a stuck-start deadline,
/// not a performance target.
pub const ENGINE_STARTUP_TIMEOUT: Duration = Duration::from_secs(300);

/// What a failing health probe means while Nexora's own child is still alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingStart {
    /// Still loading: the runtime stays STARTING and shows no error.
    Starting,
    /// The child outlived every reasonable startup window.
    TimedOut,
}

fn pending_start_outcome(elapsed: Option<Duration>, timeout: Duration) -> PendingStart {
    match elapsed {
        Some(elapsed) if elapsed >= timeout => PendingStart::TimedOut,
        _ => PendingStart::Starting,
    }
}

/// One idle-sweep decision for a single runtime snapshot.
///
/// Only a demand-started engine Nexora owns, that is serving (`Ready`) and has
/// seen no work for the whole timeout may be released. A start in flight
/// (`Starting`), an adopted external service (never owned) and any active job or
/// generation all veto it. A zero timeout disables the policy.
fn idle_stop_decision(
    state: &RuntimeState,
    timeout: Duration,
    idle_for: Duration,
    work_active: bool,
) -> bool {
    resource_guard::is_demand_started(&state.config.runtime_id)
        && resource_guard::should_stop_idle(
            state.started_by_nexora,
            state.status == RuntimeStatus::Ready,
            idle_for,
            timeout,
            work_active,
        )
}

/// Consecutive failed probes before a serving engine is treated as down.
///
/// One missed 5 s timeout on a loaded 16 GB machine is not a dead engine, and
/// acting on it used to mark a healthy external service Failed and spawn a
/// duplicate on the same port.
pub const HEALTH_FAILURE_THRESHOLD: u32 = 2;

/// First restart delay. Each further failed attempt doubles it, up to
/// [`RESTART_MAX_DELAY`], so a persistently broken engine cannot loop-spawn.
pub const RESTART_BASE_DELAY: Duration = Duration::from_secs(90);
pub const RESTART_MAX_DELAY: Duration = Duration::from_secs(900);

fn restart_backoff(failed_attempts: u32) -> Duration {
    let factor = 1u32.checked_shl(failed_attempts.min(4)).unwrap_or(16);
    RESTART_BASE_DELAY
        .saturating_mul(factor)
        .min(RESTART_MAX_DELAY)
}

/// What one watchdog tick should do with a runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchdogAction {
    /// Nothing this tick: a start is in flight, a child is alive, or work is
    /// running.
    Observe,
    /// The engine answered: record Ready (this is also how an external service
    /// already running is adopted).
    Adopt,
    /// A serving engine missed a probe, but not persistently — keep the last
    /// known state instead of flipping to Failed.
    TransientFailure,
    /// Sustained failure of an engine Nexora does not own. Report it; never
    /// terminate, adopt as owned, or replace it.
    MarkUnavailable,
    /// Sustained failure of an engine Nexora spawned: one backoff-gated restart.
    Restart,
}

struct WatchdogInputs {
    health_ok: bool,
    has_live_child: bool,
    status: RuntimeStatus,
    owned: bool,
    consecutive_failures: u32,
    work_active: bool,
}

/// Decide what a failed probe means.
///
/// Restart authorization depends on actual ownership: `started_by_nexora` is
/// only ever true for a process this app spawned and is still tracking, so an
/// external A1111 can be adopted and reported, never relaunched.
fn watchdog_action(inputs: &WatchdogInputs) -> WatchdogAction {
    if inputs.health_ok {
        return WatchdogAction::Adopt;
    }
    // A tracked child is loading or serving; its probe is expected to fail
    // until it finishes.
    if inputs.has_live_child {
        return WatchdogAction::Observe;
    }
    // A busy engine answers slowly: restarting it would kill the generation
    // the job is waiting on.
    if inputs.work_active {
        return WatchdogAction::Observe;
    }
    // A start is still in flight; restarting here spawned a second engine on
    // the same port.
    if inputs.status == RuntimeStatus::Starting {
        return WatchdogAction::Observe;
    }
    if inputs.consecutive_failures + 1 < HEALTH_FAILURE_THRESHOLD {
        return WatchdogAction::TransientFailure;
    }
    if inputs.owned {
        WatchdogAction::Restart
    } else {
        WatchdogAction::MarkUnavailable
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStatus {
    NotConfigured,
    NotInstalled,
    Stopped,
    Starting,
    Ready,
    Degraded,
    Failed,
    Unavailable,
}

/// Stable, serialized name for a runtime status. Used in timeline details so a
/// reader never has to parse a debug format.
pub fn status_key(status: RuntimeStatus) -> &'static str {
    match status {
        RuntimeStatus::NotConfigured => "not_configured",
        RuntimeStatus::NotInstalled => "not_installed",
        RuntimeStatus::Stopped => "stopped",
        RuntimeStatus::Starting => "starting",
        RuntimeStatus::Ready => "ready",
        RuntimeStatus::Degraded => "degraded",
        RuntimeStatus::Failed => "failed",
        RuntimeStatus::Unavailable => "unavailable",
    }
}

/// How a bounded start finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartOutcome {
    /// The engine answered its health endpoint before the wait expired.
    Ready,
    /// The process exists but is still loading. The caller decides whether to
    /// keep waiting (legacy `start_runtime`) or hand it to background
    /// evaluation (startup, whose pass must not be held hostage). `pid` is
    /// `None` when the tracked child was not found in this call.
    StartedNotReady { pid: Option<u32> },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    LongRunningService,
    OnDemandExecutable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfig {
    pub runtime_id: String,
    pub display_name: String,
    pub runtime_type: RuntimeType,
    pub kind: RuntimeKind,
    pub install_path: Option<String>,
    pub launcher_path: Option<String>,
    pub base_url: Option<String>,
    pub health_endpoint: Option<String>,
    pub auto_start: bool,
    pub startup_args: Vec<String>,
    pub working_directory: Option<String>,
    pub environment: HashMap<String, String>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            runtime_id: String::new(),
            display_name: String::new(),
            runtime_type: RuntimeType::Automatic1111,
            kind: RuntimeKind::LongRunningService,
            install_path: None,
            launcher_path: None,
            base_url: None,
            health_endpoint: None,
            auto_start: false,
            startup_args: Vec::new(),
            working_directory: None,
            environment: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeState {
    pub config: RuntimeConfig,
    pub status: RuntimeStatus,
    pub started_by_nexora: bool,
    pub process_id: Option<u32>,
    pub last_health_check: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub startup_timestamp: Option<DateTime<Utc>>,
    pub readiness_time_ms: Option<u64>,
}

impl RuntimeState {
    pub fn new(config: RuntimeConfig) -> Self {
        Self {
            config,
            status: RuntimeStatus::NotConfigured,
            started_by_nexora: false,
            process_id: None,
            last_health_check: None,
            error: None,
            startup_timestamp: None,
            readiness_time_ms: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("runtime not found: {0}")]
    NotFound(String),
    #[error("runtime already running")]
    AlreadyRunning,
    #[error("runtime not started by nexora")]
    NotOwned,
    #[error("process spawn failed: {0}")]
    ProcessSpawn(String),
    #[error("health check failed: {0}")]
    HealthCheck(String),
    /// A health probe failed with a typed, non-string-matched cause.
    #[error("{0}")]
    Probe(ProbeFailure),
    #[error("timeout waiting for readiness")]
    Timeout,
    #[error("insufficient resources: {0}")]
    InsufficientResources(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
}

/// Commit reserved for one in-flight start. Dropped as soon as the process
/// exists or the start fails, so a failed start can never leak a reservation.
struct CommitReservation {
    map: Arc<std::sync::Mutex<HashMap<String, u64>>>,
    runtime_id: String,
}

impl CommitReservation {
    fn add(
        map: Arc<std::sync::Mutex<HashMap<String, u64>>>,
        runtime_id: &str,
        commit_mib: u64,
    ) -> Self {
        map.lock()
            .unwrap()
            .insert(runtime_id.to_string(), commit_mib);
        Self {
            map,
            runtime_id: runtime_id.to_string(),
        }
    }
}

impl Drop for CommitReservation {
    fn drop(&mut self) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(&self.runtime_id);
        }
    }
}

#[derive(Clone)]
pub struct RuntimeManager {
    runtimes: Arc<AsyncMutex<HashMap<String, RuntimeState>>>,
    child_processes: Arc<AsyncMutex<HashMap<String, std::process::Child>>>,
    app_handle: Option<tauri::AppHandle>,
    /// App JSONL log — engine recovery events persist here so the
    /// Diagnostics page can surface them after the fact.
    logger: Option<Arc<crate::logging::JsonLogger>>,
    /// Runtimes the GPU guard temporarily parks (skipped by the watchdog).
    suppressed: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    last_restart_attempt: Arc<std::sync::Mutex<HashMap<String, Instant>>>,
    /// Where engine stdout/stderr are captured. `None` keeps the old discard
    /// behavior for tests and headless use.
    log_dir: Option<PathBuf>,
    /// User-configured idle timeout for demand-started engines. `None` or zero
    /// disables idle stopping. Shared behind an `Arc` so a Settings save reaches
    /// the running watchdog immediately — tasks hold their own clone of this
    /// manager, so a plain field would only apply after a restart.
    idle_timeout: Arc<std::sync::Mutex<Option<Duration>>>,
    /// Serializes preflight+spawn so two heavyweight starts cannot both pass
    /// the check before either has reserved its memory.
    start_gate: Arc<AsyncMutex<()>>,
    /// Commit (MiB) reserved by starts that are between preflight and spawn.
    inflight_commit: Arc<std::sync::Mutex<HashMap<String, u64>>>,
    /// Durable lifecycle history. Optional so tests and headless use need no
    /// database; a missing timeline simply records nothing.
    timeline: Option<Arc<EngineTimeline>>,
}

/// True when the A1111 base URL accepts a TCP connection. Used only when the
/// HTTP probe timed out: a busy engine still listens, so it is alive.
async fn a1111_port_answers(base_url: &str) -> bool {
    let host_port = base_url
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let target = host_port.split('/').next().unwrap_or("127.0.0.1:7860");
    matches!(
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect(target),
        )
        .await,
        Ok(Ok(_))
    )
}

impl RuntimeManager {
    pub fn new() -> Self {
        Self {
            runtimes: Arc::new(AsyncMutex::new(HashMap::new())),
            child_processes: Arc::new(AsyncMutex::new(HashMap::new())),
            app_handle: None,
            logger: None,
            suppressed: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            last_restart_attempt: Arc::new(std::sync::Mutex::new(HashMap::new())),
            log_dir: None,
            idle_timeout: Arc::new(std::sync::Mutex::new(None)),
            start_gate: Arc::new(AsyncMutex::new(())),
            inflight_commit: Arc::new(std::sync::Mutex::new(HashMap::new())),
            timeline: None,
        }
    }

    /// Attach the durable engine timeline. Called once at app setup; every
    /// clone of the manager shares it.
    pub fn set_timeline(&mut self, timeline: Arc<EngineTimeline>) {
        self.timeline = Some(timeline);
    }

    /// Record one lifecycle event. Best effort by design: observability must
    /// never fail a start, a stop, or the watchdog.
    fn note(&self, draft: EngineEventDraft) {
        if let Some(timeline) = &self.timeline {
            timeline.record_quietly(&draft);
        }
    }

    pub fn set_app_handle(&mut self, handle: tauri::AppHandle) {
        self.app_handle = Some(handle);
    }

    pub fn set_logger(&mut self, logger: Arc<crate::logging::JsonLogger>) {
        self.logger = Some(logger);
    }

    pub fn set_log_dir(&mut self, dir: PathBuf) {
        self.log_dir = Some(dir);
    }

    /// Apply the user's idle timeout to every clone of this manager, including
    /// the running watchdog's. `Duration::ZERO` disables idle stopping.
    pub fn set_idle_timeout(&self, timeout: Duration) {
        *self.idle_timeout.lock().unwrap() = Some(timeout);
    }

    /// The idle timeout currently in force. `None` (never configured) and zero
    /// both mean idle stopping is off.
    pub fn idle_timeout(&self) -> Option<Duration> {
        *self.idle_timeout.lock().unwrap()
    }

    fn engine_log(&self, runtime_id: &str) -> Option<EngineLog> {
        self.log_dir
            .as_ref()
            .map(|dir| EngineLog::new(dir, runtime_id))
    }

    /// Persist an engine-recovery line to the app's JSONL log. Paired with
    /// `emit_init_log` at recovery sites so the in-app runtime feed and the
    /// Diagnostics page tell the same story.
    fn persist_recovery_log(&self, level: &str, message: &str) {
        if let Some(logger) = &self.logger {
            match level {
                "error" => logger.error("engine_recovery", message),
                "warn" => logger.warn("engine_recovery", message),
                _ => logger.info("engine_recovery", message),
            }
        }
    }

    fn emit_status_changed(&self, runtime_id: &str, status: RuntimeStatus) {
        if let Some(handle) = &self.app_handle {
            let _ = handle.emit(
                "runtime://status-changed",
                serde_json::json!({
                    "runtimeId": runtime_id,
                    "status": status,
                }),
            );
        }
    }

    fn emit_init_log(&self, level: &str, message: &str, runtime_id: Option<&str>) {
        if let Some(handle) = &self.app_handle {
            let _ = handle.emit(
                "runtime://init-log",
                serde_json::json!({
                    "timestamp": Utc::now().to_rfc3339(),
                    "level": level,
                    "message": message,
                    "runtimeId": runtime_id,
                }),
            );
        }
    }

    pub async fn register_runtime(&self, config: RuntimeConfig) -> Result<(), RuntimeError> {
        let mut runtimes = self.runtimes.lock().await;
        if runtimes.contains_key(&config.runtime_id) {
            return Err(RuntimeError::AlreadyRunning);
        }
        let runtime_id = config.runtime_id.clone();
        let display_name = config.display_name.clone();
        let installed = config.launcher_path.is_some() || config.install_path.is_some();
        let demand_started = resource_guard::is_demand_started(&runtime_id);
        let state = RuntimeState::new(config);
        runtimes.insert(state.config.runtime_id.clone(), state);
        drop(runtimes);
        self.note(
            EngineEventDraft::new(
                &runtime_id,
                EngineEventKind::Discovered,
                EventSource::Runtime,
            )
            .summary(format!("{display_name} registered"))
            .detail("installed", installed)
            .detail("demandStarted", demand_started),
        );
        Ok(())
    }

    pub async fn get_runtime(&self, runtime_id: &str) -> Result<RuntimeState, RuntimeError> {
        let runtimes = self.runtimes.lock().await;
        runtimes
            .get(runtime_id)
            .cloned()
            .ok_or_else(|| RuntimeError::NotFound(runtime_id.to_string()))
    }

    pub async fn list_runtimes(&self) -> Vec<RuntimeState> {
        let runtimes = self.runtimes.lock().await;
        runtimes.values().cloned().collect()
    }

    pub async fn update_runtime_state<F>(
        &self,
        runtime_id: &str,
        f: F,
    ) -> Result<RuntimeState, RuntimeError>
    where
        F: FnOnce(&mut RuntimeState),
    {
        let mut runtimes = self.runtimes.lock().await;
        let state = runtimes
            .get_mut(runtime_id)
            .ok_or_else(|| RuntimeError::NotFound(runtime_id.to_string()))?;
        let old_status = state.status;
        f(state);
        let new_status = state.status;
        let runtime_id_owned = state.config.runtime_id.clone();
        let ownership = EngineOwnership::from_owned(state.started_by_nexora);
        let display_name = state.config.display_name.clone();
        if old_status != new_status {
            drop(runtimes);
            self.emit_status_changed(&runtime_id_owned, new_status);
            // A transition is the authoritative story; probe observations are
            // recorded separately and never change what the studio reports.
            // The kind names the resulting state where one exists, so the
            // Diagnostics timeline reads as lifecycle, not as raw status churn.
            let kind = match new_status {
                RuntimeStatus::Ready => EngineEventKind::EngineReady,
                RuntimeStatus::Degraded => EngineEventKind::EngineDegraded,
                RuntimeStatus::Unavailable => EngineEventKind::EngineUnavailable,
                RuntimeStatus::Stopped
                | RuntimeStatus::NotConfigured
                | RuntimeStatus::NotInstalled => EngineEventKind::EngineIdle,
                RuntimeStatus::Starting | RuntimeStatus::Failed => EngineEventKind::StateChanged,
            };
            self.note(
                EngineEventDraft::new(&runtime_id_owned, kind, EventSource::Runtime)
                    .summary(format!(
                        "{display_name}: {} → {}",
                        status_key(old_status),
                        status_key(new_status)
                    ))
                    .status(status_key(new_status))
                    .ownership(ownership)
                    .detail("from", status_key(old_status))
                    .detail("to", status_key(new_status)),
            );
            let runtimes = self.runtimes.lock().await;
            Ok(runtimes.get(runtime_id).cloned().unwrap())
        } else {
            Ok(state.clone())
        }
    }

    /// Mark a runtime as temporarily managed by the GPU guard: the watchdog
    /// skips it entirely until unsuppressed, so A1111 is not auto-restarted
    /// while Hunyuan generations hold the VRAM.
    pub async fn suppress_runtime(&self, runtime_id: &str, suppressed: bool) {
        let mut set = self.suppressed.lock().unwrap();
        if suppressed {
            set.insert(runtime_id.to_string());
        } else {
            set.remove(runtime_id);
        }
    }

    pub fn is_suppressed(&self, runtime_id: &str) -> bool {
        self.suppressed.lock().unwrap().contains(runtime_id)
    }

    /// If a tracked engine process has ended, record its exit code once and
    /// drop the handle so a restart is not mistaken for a duplicate.
    async fn record_child_exit(&self, runtime_id: &str) {
        let mut processes = self.child_processes.lock().await;
        let ended = match processes.get_mut(runtime_id) {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => Some(status),
                _ => None,
            },
            None => None,
        };
        if let Some(status) = ended {
            processes.remove(runtime_id);
            if let Some(log) = self.engine_log(runtime_id) {
                log.note(&format!(
                    "process exited code={:?} success={}",
                    status.code(),
                    status.success()
                ));
            }
        }
    }

    /// Long-running watchdog: every `interval`, probe every auto-start
    /// long-running service and react to what the probe actually found.
    ///
    /// A single failed probe is not evidence of a dead engine — a loaded
    /// machine can miss a 5 s timeout — so a serving engine is only treated as
    /// down after [`HEALTH_FAILURE_THRESHOLD`] consecutive failures. Only an
    /// engine Nexora itself spawned may be restarted: a service that was
    /// already running when Nexora looked is adopted while it answers and
    /// reported unavailable while it does not, and is never terminated or
    /// replaced. Restarts back off exponentially per runtime, so a
    /// persistently broken service cannot loop-spawn processes.
    pub async fn run_watchdog(self: Arc<Self>, interval: Duration) {
        // Consecutive failed probes per runtime.
        let mut health_failures: HashMap<String, u32> = HashMap::new();
        // Failed restart attempts per runtime, for the exponential backoff.
        let mut restart_failures: HashMap<String, u32> = HashMap::new();
        // Runtimes seen serving at least once. An external engine that has
        // never served is simply idle and is not probed at all; one that has
        // served stays observed so its recovery is still noticed.
        let mut observed_serving: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        loop {
            tokio::time::sleep(interval).await;
            // Idle demand-started engines are released after the configured
            // timeout, but only while no job or GPU generation is running.
            // A1111 is demand-started like Hunyuan3D/ComfyUI, so the same
            // policy may free it — ownership, no work in flight and the
            // user's timeout all still have to hold.
            if let Some(timeout) = self.idle_timeout() {
                let work_active = crate::gpu_guard::work_active();
                if !work_active {
                    // Scan the snapshot, then act: the stop itself re-validates
                    // under the start gate, so a manual start or a job that
                    // lands between these two steps wins the race.
                    let ids: Vec<String> = self
                        .list_runtimes()
                        .await
                        .into_iter()
                        .filter(|state| {
                            idle_stop_decision(
                                state,
                                timeout,
                                crate::gpu_guard::idle_for(),
                                work_active,
                            )
                        })
                        .map(|state| state.config.runtime_id.clone())
                        .collect();
                    for runtime_id in ids {
                        let _ = self.stop_idle_engine(&runtime_id, timeout).await;
                    }
                }
            }
            let ids: Vec<String> = {
                let runtimes = self.runtimes.lock().await;
                runtimes
                    .values()
                    .filter(|state| {
                        state.config.kind == RuntimeKind::LongRunningService
                            && state.config.auto_start
                    })
                    .map(|state| state.config.runtime_id.clone())
                    .collect()
            };
            for runtime_id in ids {
                if self.is_suppressed(&runtime_id) {
                    continue;
                }
                let Ok(state) = self.get_runtime(&runtime_id).await else {
                    continue;
                };
                // An intentionally stopped/nonexistent engine is idle, not
                // something to probe: drop it from the observed set so it stops
                // costing a health check every tick until a job starts it.
                if matches!(
                    state.status,
                    RuntimeStatus::Stopped
                        | RuntimeStatus::NotConfigured
                        | RuntimeStatus::NotInstalled
                ) {
                    observed_serving.remove(&runtime_id);
                    health_failures.remove(&runtime_id);
                    continue;
                }
                // Demand-started engines are job-launched. One Nexora never
                // started, and has never seen serving, is simply idle: an idle
                // scan must neither probe nor launch it.
                if resource_guard::is_demand_started(&runtime_id)
                    && !state.started_by_nexora
                    && state.status != RuntimeStatus::Ready
                    && !observed_serving.contains(&runtime_id)
                {
                    continue;
                }
                let probe = self.probe_health(&state.config).await;
                let failure_detail = probe.as_ref().err().map(|error| error.to_string());
                let failure_kind = probe.as_ref().err().map(|error| error.kind);
                let action = watchdog_action(&WatchdogInputs {
                    health_ok: probe.is_ok(),
                    has_live_child: self.has_live_child(&runtime_id).await,
                    status: state.status,
                    owned: state.started_by_nexora,
                    consecutive_failures: health_failures.get(&runtime_id).copied().unwrap_or(0),
                    work_active: crate::gpu_guard::work_active(),
                });
                match action {
                    WatchdogAction::Observe => {}
                    WatchdogAction::Adopt => {
                        health_failures.remove(&runtime_id);
                        restart_failures.remove(&runtime_id);
                        observed_serving.insert(runtime_id.clone());
                        // Only record the adoption once: a serving engine that
                        // stays serving has no new story to tell.
                        if !state.started_by_nexora && state.status != RuntimeStatus::Ready {
                            self.note(
                                EngineEventDraft::new(
                                    &runtime_id,
                                    EngineEventKind::ExternalDetected,
                                    EventSource::Watchdog,
                                )
                                .summary(format!(
                                    "{} is serving and was started outside Nexora",
                                    state.config.display_name
                                ))
                                .status("ready")
                                .ownership(EngineOwnership::External)
                                .detail("previousStatus", status_key(state.status)),
                            );
                        }
                        // Adopt (or keep) healthy status — this is also how a
                        // service started outside Nexora is recognised.
                        let _ = self
                            .update_runtime_state(&runtime_id, |state| {
                                if state.status != RuntimeStatus::Ready || state.error.is_some() {
                                    state.status = RuntimeStatus::Ready;
                                    state.error = None;
                                }
                            })
                            .await;
                    }
                    WatchdogAction::TransientFailure => {
                        let failures = health_failures.entry(runtime_id.clone()).or_insert(0);
                        *failures += 1;
                        // An observation, not a transition: repeated failures
                        // collapse into one row while the state is unchanged.
                        self.note(
                            EngineEventDraft::new(
                                &runtime_id,
                                EngineEventKind::ProbeFailed,
                                EventSource::Watchdog,
                            )
                            .summary(format!(
                                "{} missed a health probe (debounced)",
                                state.config.display_name
                            ))
                            .status(status_key(state.status))
                            .ownership(EngineOwnership::from_owned(state.started_by_nexora))
                            .detail("consecutiveFailures", *failures),
                        );
                        if let Some(kind) = failure_kind {
                            // Filled in by the dedup update path.
                            tracing::debug!(kind = kind.as_str(), "watchdog transient failure");
                        }
                        // Keep the last known state and stay quiet: this is a
                        // missed probe, not a diagnosis.
                        tracing::debug!(
                            runtime_id = %runtime_id,
                            failures = *failures,
                            "watchdog: transient health failure, keeping last known state"
                        );
                    }
                    WatchdogAction::MarkUnavailable => {
                        let failures = health_failures.entry(runtime_id.clone()).or_insert(0);
                        *failures += 1;
                        // One diagnostic per failure streak, not one per tick: a
                        // service that stays down must not flood the log.
                        if *failures == HEALTH_FAILURE_THRESHOLD {
                            let message = format!(
                                "[watchdog] {} is not answering — Nexora did not start it, so it is left running{}",
                                state.config.display_name,
                                failure_detail
                                    .as_deref()
                                    .map(|detail| format!(" ({detail})"))
                                    .unwrap_or_default()
                            );
                            self.emit_init_log("warn", &message, Some(&runtime_id));
                            self.persist_recovery_log("warn", &message);
                        }
                        if *failures == HEALTH_FAILURE_THRESHOLD {
                            self.note(
                                EngineEventDraft::new(
                                    &runtime_id,
                                    EngineEventKind::RestartBlocked,
                                    EventSource::Watchdog,
                                )
                                .summary(format!(
                                    "{} is down — restart blocked: Nexora does not own it",
                                    state.config.display_name
                                ))
                                .status("unavailable")
                                .ownership(EngineOwnership::External)
                                .detail("reason", "ownership"),
                            );
                            self.note(
                                EngineEventDraft::new(
                                    &runtime_id,
                                    EngineEventKind::ExternalDisappeared,
                                    EventSource::Watchdog,
                                )
                                .summary(format!(
                                    "{} stopped answering its health endpoint",
                                    state.config.display_name
                                ))
                                .status("unavailable")
                                .ownership(EngineOwnership::External),
                            );
                        }
                        let error = failure_detail.clone();
                        let _ = self
                            .update_runtime_state(&runtime_id, |state| {
                                if state.status != RuntimeStatus::Starting {
                                    state.status = RuntimeStatus::Unavailable;
                                    state.error = error;
                                }
                            })
                            .await;
                    }
                    WatchdogAction::Restart => {
                        let failures = health_failures.entry(runtime_id.clone()).or_insert(0);
                        *failures += 1;
                        let attempts = restart_failures.get(&runtime_id).copied().unwrap_or(0);
                        let due = {
                            let mut last = self.last_restart_attempt.lock().unwrap();
                            let allowed = last
                                .get(&runtime_id)
                                .map(|at| at.elapsed() >= restart_backoff(attempts))
                                .unwrap_or(true);
                            if allowed {
                                last.insert(runtime_id.clone(), Instant::now());
                            }
                            allowed
                        };
                        if !due {
                            // A restart the backoff still holds back: worth one
                            // row per window, never one per tick.
                            self.note(
                                EngineEventDraft::new(
                                    &runtime_id,
                                    EngineEventKind::RestartBlocked,
                                    EventSource::Watchdog,
                                )
                                .summary(format!(
                                    "{} restart deferred by backoff ({} previous attempts)",
                                    state.config.display_name, attempts
                                ))
                                .status(status_key(state.status))
                                .ownership(EngineOwnership::Nexora)
                                .detail("reason", "backoff")
                                .detail("backoffMs", restart_backoff(attempts).as_millis() as u64),
                            );
                            continue;
                        }
                        if crate::gpu_guard::work_active() {
                            // Defensive: watchdog_action already refuses to
                            // restart while work is active.
                            self.note(
                                EngineEventDraft::new(
                                    &runtime_id,
                                    EngineEventKind::RestartBlocked,
                                    EventSource::Watchdog,
                                )
                                .summary(format!(
                                    "{} restart blocked: an active job owns it",
                                    state.config.display_name
                                ))
                                .status(status_key(state.status))
                                .ownership(EngineOwnership::Nexora)
                                .detail("reason", "active_job"),
                            );
                            continue;
                        }
                        self.note(
                            EngineEventDraft::new(
                                &runtime_id,
                                EngineEventKind::RestartScheduled,
                                EventSource::Watchdog,
                            )
                            .summary(format!(
                                "{} restart scheduled (attempt {})",
                                state.config.display_name,
                                attempts + 1
                            ))
                            .status(status_key(state.status))
                            .ownership(EngineOwnership::Nexora)
                            .detail("attempt", attempts + 1)
                            .detail("consecutiveFailures", *failures),
                        );
                        // An engine that exited on its own leaves its exit code
                        // here; recording it before the restart makes the
                        // Diagnostics trail explain the crash.
                        self.record_child_exit(&runtime_id).await;
                        let recovery_message = format!(
                            "[watchdog] {} unhealthy — restarting",
                            state.config.display_name
                        );
                        self.emit_init_log("warn", &recovery_message, Some(&runtime_id));
                        self.persist_recovery_log("warn", &recovery_message);
                        // Clear a stale Ready/Stopped flag so start_runtime
                        // actually spawns a new process.
                        let _ = self
                            .update_runtime_state(&runtime_id, |state| {
                                if state.status != RuntimeStatus::Starting {
                                    state.status = RuntimeStatus::Failed;
                                }
                            })
                            .await;
                        self.note(
                            EngineEventDraft::new(
                                &runtime_id,
                                EngineEventKind::RestartAttempted,
                                EventSource::Watchdog,
                            )
                            .summary(format!("{} restart started", state.config.display_name))
                            .status("starting")
                            .ownership(EngineOwnership::Nexora),
                        );
                        match self.start_runtime(&runtime_id).await {
                            Ok(()) => {
                                restart_failures.remove(&runtime_id);
                                self.persist_recovery_log(
                                    "info",
                                    &format!("[watchdog] {} restarted", state.config.display_name),
                                );
                            }
                            Err(error) => {
                                *restart_failures.entry(runtime_id.clone()).or_insert(0) += 1;
                                let attempt_count =
                                    restart_failures.get(&runtime_id).copied().unwrap_or(1);
                                self.note(
                                    EngineEventDraft::new(
                                        &runtime_id,
                                        EngineEventKind::BackoffChanged,
                                        EventSource::Watchdog,
                                    )
                                    .summary(format!(
                                        "{} restart failed; next attempt in {}s",
                                        state.config.display_name,
                                        restart_backoff(attempt_count).as_secs()
                                    ))
                                    .status(status_key(state.status))
                                    .ownership(EngineOwnership::Nexora)
                                    .detail("failedAttempts", attempt_count)
                                    .detail(
                                        "backoffMs",
                                        restart_backoff(attempt_count).as_millis() as u64,
                                    ),
                                );
                                let failure_message = format!(
                                    "[watchdog] {} restart failed: {error}",
                                    state.config.display_name
                                );
                                self.emit_init_log("error", &failure_message, Some(&runtime_id));
                                self.persist_recovery_log("error", &failure_message);
                            }
                        }
                    }
                }
            }
        }
    }

    pub async fn check_health(&self, runtime_id: &str) -> Result<RuntimeStatus, RuntimeError> {
        let config = {
            let state = self.get_runtime(runtime_id).await?;
            state.config
        };

        self.emit_init_log(
            "info",
            &format!("Checking {} health", config.display_name),
            Some(runtime_id),
        );

        let status = self.probe_health(&config).await;
        let probe_ownership = self
            .get_runtime(runtime_id)
            .await
            .map(|state| EngineOwnership::from_owned(state.started_by_nexora))
            .unwrap_or(EngineOwnership::None);
        match &status {
            Ok(()) => self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::ProbeSucceeded,
                    EventSource::Runtime,
                )
                .summary(format!("{} answered its health probe", config.display_name))
                .status("ready")
                .ownership(probe_ownership),
            ),
            Err(failure) => self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::ProbeFailed,
                    EventSource::Runtime,
                )
                .summary(format!(
                    "{} probe failed ({})",
                    config.display_name,
                    failure.kind.as_str()
                ))
                .status("not_answering")
                .ownership(probe_ownership)
                .probe_failure(failure.kind)
                .detail("detail", failure.detail.clone()),
            ),
        }

        let (new_status, error_str) = match &status {
            Ok(()) => {
                self.emit_init_log(
                    "info",
                    &format!("{} health check passed", config.display_name),
                    Some(runtime_id),
                );
                (RuntimeStatus::Ready, None)
            }
            Err(e) => {
                let err_str = e.to_string();
                // A child Nexora spawned and is still tracking is loading, not
                // broken: A1111 needs ~25-40 s and Hunyuan3D longer before its
                // port answers. Reporting Failed here is what turned a normal
                // startup into "Engine Failed" on the Providers/Image pages.
                if self.has_live_child(runtime_id).await {
                    let elapsed = self.await_tracked_startup(runtime_id).await;
                    match pending_start_outcome(elapsed, ENGINE_STARTUP_TIMEOUT) {
                        PendingStart::Starting => {
                            self.emit_init_log(
                                "info",
                                &format!(
                                    "{} is still starting (probe pending: {})",
                                    config.display_name, err_str
                                ),
                                Some(runtime_id),
                            );
                            self.update_runtime_state(runtime_id, |state| {
                                state.status = RuntimeStatus::Starting;
                                state.last_health_check = Some(Utc::now());
                                state.error = None;
                            })
                            .await?;
                            return Ok(RuntimeStatus::Starting);
                        }
                        PendingStart::TimedOut => {
                            let message = format!(
                                "startup timed out after {}s: {err_str}",
                                ENGINE_STARTUP_TIMEOUT.as_secs()
                            );
                            self.emit_init_log("error", &message, Some(runtime_id));
                            (RuntimeStatus::Failed, Some(message))
                        }
                    }
                } else {
                    // No start is in flight: whatever the transport wording is,
                    // the endpoint is not answering, and that is Unavailable —
                    // not a failed start. Classifying by text ("connection",
                    // "timeout") marked a demand-started A1111 Failed at boot,
                    // because reqwest words a refused connection as "error
                    // sending request for url (...)". Failed is reserved for a
                    // start we actually attempted that never became ready (the
                    // timed-out branch above).
                    self.emit_init_log(
                        "error",
                        &format!("{} health check failed: {}", config.display_name, err_str),
                        Some(runtime_id),
                    );
                    (RuntimeStatus::Unavailable, Some(err_str))
                }
            }
        };

        self.update_runtime_state(runtime_id, |state| {
            state.status = new_status;
            state.last_health_check = Some(Utc::now());
            state.error = error_str;
        })
        .await?;

        Ok(new_status)
    }

    /// Probe a runtime's endpoint without rewriting its recorded state.
    ///
    /// A reporting scan (the autopilot health pass) must not demote a serving
    /// engine from one missed probe: the watchdog owns that decision and
    /// debounces it with [`HEALTH_FAILURE_THRESHOLD`]. Rewriting Ready here
    /// also made the engine unrecoverable, because a demand-started engine that
    /// is not Ready stops being probed at all.
    pub async fn probe_runtime(&self, runtime_id: &str) -> Result<(), RuntimeError> {
        let config = self.get_runtime(runtime_id).await?.config;
        self.probe_health(&config)
            .await
            .map_err(RuntimeError::Probe)
    }

    /// One health probe against a runtime's configured endpoint, with no
    /// state change. Callers decide what a failure means: `check_health`
    /// classifies it, the watchdog debounces it. The error is a typed
    /// [`ProbeFailure`] — nothing downstream inspects its wording.
    async fn probe_health(&self, config: &RuntimeConfig) -> Result<(), ProbeFailure> {
        match config.runtime_type {
            RuntimeType::Automatic1111 => self.check_a1111_health(config).await,
            RuntimeType::Hunyuan3D => self.check_hunyuan_health(config).await,
            RuntimeType::Blender => self.check_blender_health(config).await,
            RuntimeType::Comfyui => self.check_comfyui_health(config).await,
        }
    }

    /// How long a probed runtime has been in its current start attempt, with a
    /// timestamp stamped on first observation so a start cannot be pending
    /// forever without a deadline.
    async fn await_tracked_startup(&self, runtime_id: &str) -> Option<Duration> {
        let state = self.get_runtime(runtime_id).await.ok()?;
        if state.started_by_nexora {
            let started = state.startup_timestamp.unwrap_or_else(Utc::now);
            if state.startup_timestamp.is_none() {
                let _ = self
                    .update_runtime_state(runtime_id, |state| {
                        state.startup_timestamp = Some(started);
                    })
                    .await;
            }
            return (Utc::now() - started).to_std().ok();
        }
        None
    }

    /// True when Nexora started this engine and its child process is still
    /// alive. Liveness is checked, never the ownership flag alone: a persisted
    /// `started_by_nexora` whose process is gone says nothing.
    pub async fn owns_live_child(&self, runtime_id: &str) -> bool {
        let owned = self
            .get_runtime(runtime_id)
            .await
            .map(|state| state.started_by_nexora)
            .unwrap_or(false);
        owned && self.has_live_child(runtime_id).await
    }

    async fn check_a1111_health(&self, config: &RuntimeConfig) -> Result<(), ProbeFailure> {
        let base_url = config
            .base_url
            .as_deref()
            .unwrap_or("http://127.0.0.1:7860");
        let endpoint = format!("{base_url}/sdapi/v1/options");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|error| ProbeFailure::from_reqwest(&error))?;

        let response = match client.get(&endpoint).send().await {
            Ok(response) => response,
            Err(error) => {
                // A1111 serves one API worker: while it samples, its HTTP
                // endpoints can exceed this probe's 5s budget even though the
                // service is alive and will answer once the generation ends.
                // Treat a listening port as alive (the same rule Hunyuan3D
                // already uses) so a busy engine is never restarted mid-job.
                if a1111_port_answers(base_url).await {
                    return Ok(());
                }
                return Err(ProbeFailure::from_reqwest(&error).at(&endpoint));
            }
        };

        if response.status().is_success() {
            Ok(())
        } else {
            let status = response.status().as_u16();
            Err(ProbeFailure::new(
                crate::probe_error::ProbeFailureKind::HttpStatus,
                format!("A1111 returned {status}"),
            )
            .at(&endpoint)
            .with_status(status))
        }
    }

    async fn check_comfyui_health(&self, config: &RuntimeConfig) -> Result<(), ProbeFailure> {
        let base_url = config
            .base_url
            .as_deref()
            .unwrap_or("http://127.0.0.1:8188");
        let endpoint = config.health_endpoint.as_deref().unwrap_or("/system_stats");
        let url = format!("{base_url}{endpoint}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|error| ProbeFailure::from_reqwest(&error))?;

        let response = client
            .get(&url)
            .send()
            .await
            .map_err(|error| ProbeFailure::from_reqwest(&error).at(&url))?;

        if response.status().is_success() {
            Ok(())
        } else {
            let status = response.status().as_u16();
            Err(ProbeFailure::new(
                crate::probe_error::ProbeFailureKind::HttpStatus,
                format!("ComfyUI returned {status}"),
            )
            .at(&url)
            .with_status(status))
        }
    }

    async fn check_hunyuan_health(&self, config: &RuntimeConfig) -> Result<(), ProbeFailure> {
        let base_url = config
            .base_url
            .as_deref()
            .unwrap_or("http://127.0.0.1:8081");
        let health_url = format!("{base_url}/health");

        // The /health endpoint can hang while the model is loading or under
        // load, even though the service is listening. Try the HTTP health
        // check first, but fall back to a TCP connect so a listening service
        // is still detected as ready instead of being marked offline.
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|error| ProbeFailure::from_reqwest(&error))?;
        match client.get(&health_url).send().await {
            Ok(response) if response.status().is_success() => return Ok(()),
            Ok(response) => {
                let status = response.status().as_u16();
                return Err(ProbeFailure::new(
                    crate::probe_error::ProbeFailureKind::HttpStatus,
                    format!("Hunyuan3D returned {status}"),
                )
                .at(&health_url)
                .with_status(status));
            }
            Err(_) => {
                // HTTP check failed (timeout or connect error). Fall back to a
                // plain TCP connect — if the port answers, the service is up.
            }
        }

        let host_port = base_url
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let tcp_target = host_port.split('/').next().unwrap_or("127.0.0.1:8081");
        match tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect(tcp_target),
        )
        .await
        {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(ProbeFailure::from_io(&err).at(tcp_target)),
            Err(_) => Err(ProbeFailure::timeout("Hunyuan3D health check timed out").at(tcp_target)),
        }
    }

    async fn check_blender_health(&self, config: &RuntimeConfig) -> Result<(), ProbeFailure> {
        let executable = config
            .launcher_path
            .as_deref()
            .or(config.install_path.as_deref())
            .ok_or_else(|| ProbeFailure::configuration("Blender executable not configured"))?;

        let mut cmd = Command::new(executable);
        cmd.arg("--version");
        // These are long-running services. Do not leave piped streams unread:
        // Hunyuan3D emits enough startup logs to fill the OS pipe buffer and
        // stall before its HTTP server becomes ready. The process is tracked
        // below for shutdown, while its output is intentionally discarded.
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x08000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        let output = cmd
            .output()
            .map_err(|error| ProbeFailure::from_io(&error).at(executable))?;

        if output.status.success() {
            Ok(())
        } else {
            Err(ProbeFailure::invalid_response(format!(
                "Blender --version exited with {}",
                output.status
            ))
            .at(executable))
        }
    }

    /// Self-healing entry point for the sync failover chains: bring an
    /// unreachable engine back and wait for its health probe. Returns true
    /// when the engine answers within `max_wait`. Blocks the calling thread
    /// (call it from a plain worker thread, never from async code). A
    /// GPU-suppressed engine is never started — the 3D pipeline owns the
    /// GPU until its guard drops (see `gpu_guard`).
    pub fn heal_blocking(&self, runtime_id: &str, max_wait: Duration) -> bool {
        if self.is_suppressed(runtime_id) {
            return false;
        }
        tauri::async_runtime::block_on(async move {
            let is_up = |status: &Result<RuntimeStatus, RuntimeError>| {
                matches!(
                    status,
                    Ok(RuntimeStatus::Ready) | Ok(RuntimeStatus::Degraded)
                )
            };
            // Already up (transient network blip) — nothing to heal.
            if is_up(&self.check_health(runtime_id).await) {
                return true;
            }
            // `start_runtime` is idempotent: the watchdog may be restarting
            // the engine already — kicking again is harmless.
            if self.start_runtime(runtime_id).await.is_err() {
                return false;
            }
            let deadline = std::time::Instant::now() + max_wait;
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if is_up(&self.check_health(runtime_id).await) {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
            }
        })
    }

    /// Start an engine and wait for readiness, with the historical stuck-start
    /// deadline. Callers that must not block (startup, whose budget is central)
    /// use [`Self::start_runtime_bounded`] instead.
    pub async fn start_runtime(&self, runtime_id: &str) -> Result<(), RuntimeError> {
        match self
            .start_runtime_bounded(runtime_id, ENGINE_STARTUP_TIMEOUT)
            .await?
        {
            StartOutcome::Ready => Ok(()),
            StartOutcome::StartedNotReady { .. } => {
                let error_msg = format!(
                    "Timeout waiting for {} to become ready ({}s)",
                    self.get_runtime(runtime_id)
                        .await
                        .map(|state| state.config.display_name)
                        .unwrap_or_else(|_| runtime_id.to_string()),
                    ENGINE_STARTUP_TIMEOUT.as_secs()
                );
                self.emit_init_log("error", &error_msg, Some(runtime_id));
                self.persist_recovery_log("error", &error_msg);
                self.update_runtime_state(runtime_id, |state| {
                    state.status = RuntimeStatus::Failed;
                    state.error = Some(error_msg.clone());
                })
                .await?;
                self.note(
                    EngineEventDraft::new(
                        runtime_id,
                        EngineEventKind::StartupFailed,
                        EventSource::Runtime,
                    )
                    .summary(error_msg.clone())
                    .status("failed")
                    .ownership(EngineOwnership::Nexora)
                    .detail("reason", "readiness_timeout"),
                );
                self.stop_runtime(runtime_id).await?;
                Err(RuntimeError::Timeout)
            }
        }
    }

    /// Start an engine, waiting at most `wait` for its health endpoint.
    ///
    /// `StartedNotReady` is deliberately **not** a failure: the process exists,
    /// Nexora owns it, and it is still loading. The legacy `start_runtime`
    /// treats it as the stuck-start failure it has always been (and stops the
    /// child); startup hands it to background evaluation instead so one slow
    /// engine cannot hold the whole studio.
    pub async fn start_runtime_bounded(
        &self,
        runtime_id: &str,
        wait: Duration,
    ) -> Result<StartOutcome, RuntimeError> {
        self.note(
            EngineEventDraft::new(
                runtime_id,
                EngineEventKind::StartupRequested,
                EventSource::Runtime,
            )
            .summary(format!("Start requested for {runtime_id}"))
            .detail("waitMs", wait.as_millis() as u64),
        );
        // Strongest duplicate guard: a live tracked child means the engine is
        // already starting or running, whatever a racing status update says.
        {
            let mut processes = self.child_processes.lock().await;
            if let Some(child) = processes.get_mut(runtime_id) {
                if child.try_wait().ok().flatten().is_none() {
                    drop(processes);
                    // Keep the watchdog from flipping a loading engine back to
                    // Failed and retrying every tick.
                    let _ = self
                        .update_runtime_state(runtime_id, |state| {
                            if state.status != RuntimeStatus::Ready
                                && state.status != RuntimeStatus::Starting
                            {
                                state.status = RuntimeStatus::Starting;
                                state.error = None;
                            }
                        })
                        .await;
                    // A live child is not the same thing as a ready engine: a
                    // loading A1111 has a child and no answering endpoint.
                    let status = self
                        .get_runtime(runtime_id)
                        .await
                        .map(|state| state.status)
                        .unwrap_or(RuntimeStatus::Starting);
                    let pid = self
                        .get_runtime(runtime_id)
                        .await
                        .ok()
                        .and_then(|state| state.process_id);
                    return Ok(if status == RuntimeStatus::Ready {
                        StartOutcome::Ready
                    } else {
                        StartOutcome::StartedNotReady { pid }
                    });
                }
                processes.remove(runtime_id);
            }
        }
        let (config, status) = {
            let state = self.get_runtime(runtime_id).await?;
            (state.config.clone(), state.status)
        };

        if matches!(status, RuntimeStatus::Starting | RuntimeStatus::Ready) {
            let pid = self
                .get_runtime(runtime_id)
                .await
                .ok()
                .and_then(|state| state.process_id);
            return Ok(if status == RuntimeStatus::Ready {
                StartOutcome::Ready
            } else {
                StartOutcome::StartedNotReady { pid }
            });
        }

        if config.runtime_type == RuntimeType::Blender {
            return Err(RuntimeError::Probe(ProbeFailure::configuration(
                "Blender is on-demand, not a service",
            )));
        }

        // A service already answering its health endpoint is adopted, never
        // spawned again: two A1111 processes would fight over port 7860 and
        // the GPU, and the second would silently replace the one a job uses.
        if matches!(
            self.check_health(runtime_id).await,
            Ok(RuntimeStatus::Ready) | Ok(RuntimeStatus::Degraded)
        ) {
            self.emit_init_log(
                "info",
                &format!(
                    "{} is already running outside Nexora — adopting it",
                    config.display_name
                ),
                Some(runtime_id),
            );
            self.update_runtime_state(runtime_id, |state| {
                state.status = RuntimeStatus::Ready;
                state.started_by_nexora = false;
                state.error = None;
            })
            .await?;
            self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::ExternalDetected,
                    EventSource::Runtime,
                )
                .summary(format!(
                    "{} is already serving — adopted, never restarted",
                    config.display_name
                ))
                .status("ready")
                .ownership(EngineOwnership::External)
                .detail("reason", "already_running"),
            );
            return Ok(StartOutcome::Ready);
        }

        // A start is work: this marks the idle clock now and again when the
        // attempt ends, so a manual Start (or any start) gets a full idle
        // window instead of inheriting the app's idle age, and a failed start
        // cannot pin the clock either. Bounded by the timeout — not a lease.
        let _startup_activity = crate::gpu_guard::StartupActivityGuard::acquire();

        // Serialize preflight through spawn. Without this, Hunyuan3D and
        // ComfyUI requests arriving together both read the same free commit
        // and both start, which is exactly the co-residency that crashed A1111.
        let start_gate = self.start_gate.lock().await;

        // Resource preflight: commit exhaustion, not CUDA OOM, is what killed
        // A1111 beside Hunyuan3D on this 16 GB machine. Refuse the start with
        // a named shortfall and the current holders; never kill them.
        let mut reservation: Option<CommitReservation> = None;
        if let Some(demand) = resource_guard::demand_for(runtime_id) {
            let holders: Vec<String> = {
                let runtimes = self.runtimes.lock().await;
                runtimes
                    .values()
                    .filter(|state| {
                        state.status == RuntimeStatus::Ready
                            && state.config.runtime_id != runtime_id
                            // A persisted PID whose process already exited is
                            // not holding anything; never blame it.
                            && state
                                .process_id
                                .map(resource_guard::process_alive)
                                .unwrap_or(true)
                    })
                    .map(|state| match state.process_id {
                        Some(pid) => format!("{} (pid {pid})", state.config.display_name),
                        None => state.config.display_name.clone(),
                    })
                    .collect()
            };
            let reserved_elsewhere: u64 = self
                .inflight_commit
                .lock()
                .unwrap()
                .iter()
                .filter(|(id, _)| id.as_str() != runtime_id)
                .map(|(_, mib)| *mib)
                .sum();
            let memory = resource_guard::memory_status().map(|mut status| {
                status.available_commit_mib = status
                    .available_commit_mib
                    .saturating_sub(reserved_elsewhere);
                status
            });
            if let Err(refusal) = resource_guard::preflight(runtime_id, demand, memory, &holders) {
                let message = refusal.to_string();
                self.emit_init_log("error", &message, Some(runtime_id));
                self.persist_recovery_log("error", &message);
                self.note(
                    EngineEventDraft::new(
                        runtime_id,
                        EngineEventKind::StartupFailed,
                        EventSource::Runtime,
                    )
                    .summary(format!(
                        "Start refused by the resource preflight: {message}"
                    ))
                    .status("failed")
                    .detail("reason", "insufficient_resources"),
                );
                self.update_runtime_state(runtime_id, |state| {
                    state.status = RuntimeStatus::Failed;
                    state.error = Some(message.clone());
                })
                .await?;
                return Err(RuntimeError::InsufficientResources(message));
            }
            reservation = Some(CommitReservation::add(
                self.inflight_commit.clone(),
                runtime_id,
                demand.commit_mib,
            ));
            drop(start_gate);
        } else {
            drop(start_gate);
        }

        self.emit_init_log(
            "info",
            &format!("Starting {} service", config.display_name),
            Some(runtime_id),
        );

        self.update_runtime_state(runtime_id, |state| {
            state.status = RuntimeStatus::Starting;
            state.startup_timestamp = Some(Utc::now());
            state.error = None;
        })
        .await?;

        let launcher = config
            .launcher_path
            .as_deref()
            .or(config.install_path.as_deref())
            .ok_or_else(|| RuntimeError::ProcessSpawn("No launcher configured".to_string()))?;

        let launcher_path = PathBuf::from(launcher);
        if !launcher_path.exists() {
            let error_msg = format!("Launcher not found: {}", launcher_path.display());
            self.emit_init_log("error", &error_msg, Some(runtime_id));
            self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::StartupFailed,
                    EventSource::Runtime,
                )
                .summary(format!("{} launcher is missing", config.display_name))
                .status("failed")
                .probe_failure(crate::probe_error::ProbeFailureKind::MissingExecutable)
                .detail("reason", "missing_executable"),
            );
            self.update_runtime_state(runtime_id, |state| {
                state.status = RuntimeStatus::Failed;
                state.error = Some(error_msg.clone());
            })
            .await?;
            return Err(RuntimeError::ProcessSpawn(error_msg));
        }

        self.emit_init_log(
            "info",
            &format!("Launcher found: {}", launcher_path.display()),
            Some(runtime_id),
        );

        let working_dir = config
            .working_directory
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                launcher_path
                    .parent()
                    .unwrap_or(&PathBuf::from("."))
                    .to_path_buf()
            });

        let mut cmd = Command::new(&launcher_path);
        cmd.current_dir(&working_dir);
        cmd.args(&config.startup_args);
        cmd.envs(&config.environment);
        // Discard service output. Nothing reads these streams, and an unread
        // pipe fills its 64 KiB buffer: Hunyuan3D stalls on blocked writes and
        // ComfyUI crashes sampling (tqdm flushing stderr raises Errno 22 once
        // the pipe backs up). Same treatment as the Blender version check.
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x08000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP

        let child = match self.engine_log(runtime_id) {
            Some(log) => spawn_with_logs(&mut cmd, &log),
            None => cmd.spawn(),
        }
        .map_err(|error| {
            self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::StartupFailed,
                    EventSource::Runtime,
                )
                .summary(format!("{} could not be launched", config.display_name))
                .status("failed")
                .detail("reason", "spawn_failed")
                .detail("detail", error.to_string()),
            );
            RuntimeError::ProcessSpawn(error.to_string())
        })?;

        let pid = child.id();

        self.emit_init_log(
            "info",
            &format!("Process started (PID: {})", pid),
            Some(runtime_id),
        );
        self.note(
            EngineEventDraft::new(
                runtime_id,
                EngineEventKind::StartupBegan,
                EventSource::Runtime,
            )
            .summary(format!(
                "{} process started (pid {pid})",
                config.display_name
            ))
            .status("starting")
            .ownership(EngineOwnership::Nexora)
            .detail("pid", pid),
        );

        {
            let mut processes = self.child_processes.lock().await;
            processes.insert(runtime_id.to_string(), child);
        }

        self.update_runtime_state(runtime_id, |state| {
            state.started_by_nexora = true;
            state.process_id = Some(pid);
        })
        .await?;

        // The OS now charges this process's commit; holding the preflight
        // reservation any longer would double-count and cause false refusals.
        drop(reservation);

        let start_time = Instant::now();
        let timeout = wait;
        let poll_interval = Duration::from_secs(2);
        let mut poll_count = 0;

        while start_time.elapsed() < timeout {
            tokio::time::sleep(poll_interval).await;
            poll_count += 1;

            self.emit_init_log(
                "info",
                &format!(
                    "Health check attempt {} ({}s elapsed)",
                    poll_count,
                    start_time.elapsed().as_secs()
                ),
                Some(runtime_id),
            );

            let health = self.check_health(runtime_id).await?;
            if health == RuntimeStatus::Ready {
                let readiness_ms = start_time.elapsed().as_millis() as u64;
                self.emit_init_log(
                    "info",
                    &format!("{} ready ({}ms)", config.display_name, readiness_ms),
                    Some(runtime_id),
                );
                self.update_runtime_state(runtime_id, |state| {
                    state.readiness_time_ms = Some(readiness_ms);
                })
                .await?;
                self.note(
                    EngineEventDraft::new(
                        runtime_id,
                        EngineEventKind::StartupSucceeded,
                        EventSource::Runtime,
                    )
                    .summary(format!(
                        "{} ready after {}ms",
                        config.display_name, readiness_ms
                    ))
                    .status("ready")
                    .ownership(EngineOwnership::Nexora)
                    .detail("readinessMs", readiness_ms),
                );
                return Ok(StartOutcome::Ready);
            }
        }

        // The wait expired while the child is alive. The engine stays
        // `Starting`: it is loading, not failed, and a caller with a startup
        // budget continues in the background instead of reporting a fault.
        self.emit_init_log(
            "info",
            &format!(
                "{} is still starting after {}s — continuing to evaluate it without blocking",
                config.display_name,
                wait.as_secs()
            ),
            Some(runtime_id),
        );
        self.update_runtime_state(runtime_id, |state| {
            if state.status != RuntimeStatus::Ready {
                state.status = RuntimeStatus::Starting;
                state.error = None;
            }
        })
        .await?;
        Ok(StartOutcome::StartedNotReady { pid: Some(pid) })
    }

    /// True when Nexora spawned this runtime and its process is still alive.
    pub async fn has_live_child(&self, runtime_id: &str) -> bool {
        let mut processes = self.child_processes.lock().await;
        match processes.get_mut(runtime_id) {
            Some(child) => {
                let alive = child.try_wait().ok().flatten().is_none();
                if !alive {
                    processes.remove(runtime_id);
                }
                alive
            }
            None => false,
        }
    }

    pub async fn stop_runtime(&self, runtime_id: &str) -> Result<(), RuntimeError> {
        let (started_by_nexora, _pid) = {
            let state = self.get_runtime(runtime_id).await?;
            (state.started_by_nexora, state.process_id)
        };

        if !started_by_nexora {
            return Err(RuntimeError::NotOwned);
        }

        let mut processes = self.child_processes.lock().await;
        let mut shutdown_error: Option<String> = None;
        let mut had_child = false;
        if let Some(mut child) = processes.remove(runtime_id) {
            had_child = true;
            if let Err(error) = child.kill() {
                shutdown_error = Some(error.to_string());
            }
            if let Ok(status) = child.wait()
                && let Some(log) = self.engine_log(runtime_id)
            {
                log.note(&format!(
                    "stopped by Nexora code={:?} success={}",
                    status.code(),
                    status.success()
                ));
            }
        }
        drop(processes);

        self.update_runtime_state(runtime_id, |state| {
            state.status = RuntimeStatus::Stopped;
            state.started_by_nexora = false;
            state.process_id = None;
            state.startup_timestamp = None;
            state.readiness_time_ms = None;
        })
        .await?;

        self.note(
            EngineEventDraft::new(
                runtime_id,
                EngineEventKind::EngineStopped,
                EventSource::Runtime,
            )
            .summary(format!("Engine {runtime_id} stopped"))
            .status("stopped")
            .ownership(EngineOwnership::Nexora)
            .detail("hadProcess", had_child),
        );
        match shutdown_error {
            Some(error) => self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::ShutdownFailed,
                    EventSource::Runtime,
                )
                .summary(format!(
                    "Engine {runtime_id} stopped but the process kill failed"
                ))
                .status("stopped")
                .ownership(EngineOwnership::Nexora)
                .detail("detail", error),
            ),
            None => self.note(
                EngineEventDraft::new(
                    runtime_id,
                    EngineEventKind::ShutdownCompleted,
                    EventSource::Runtime,
                )
                .summary(format!("Engine {runtime_id} shutdown completed"))
                .status("stopped")
                .ownership(EngineOwnership::Nexora),
            ),
        }

        Ok(())
    }

    /// Stop an engine only if it is still an owned, ready, genuinely idle
    /// demand-started engine when the stop actually executes.
    ///
    /// The sweep reads a snapshot and then acts; a manual start or a job can
    /// land in between. Holding the start gate across the re-check makes
    /// "still idle" and the kill one decision: a start that already began has
    /// either set `Starting` or marked activity, either of which vetoes this
    /// stop. `snapshot` is read after the gate is held, so the values reflect
    /// the state the decision is made on rather than the earlier scan.
    /// Returns true only when a process was actually stopped.
    async fn stop_idle_engine_with<F>(
        &self,
        runtime_id: &str,
        timeout: Duration,
        snapshot: F,
    ) -> bool
    where
        F: FnOnce() -> (Duration, bool),
    {
        let _gate = self.start_gate.lock().await;
        let (idle_for, work_active) = snapshot();
        let Ok(state) = self.get_runtime(runtime_id).await else {
            return false;
        };
        // Cheap, explicit re-validation: a start in flight owns the engine.
        if state.status != RuntimeStatus::Ready {
            return false;
        }
        if !idle_stop_decision(&state, timeout, idle_for, work_active) {
            self.emit_init_log(
                "info",
                &format!(
                    "[watchdog] {} is no longer idle — leaving it running",
                    state.config.display_name
                ),
                Some(runtime_id),
            );
            return false;
        }
        let message = format!(
            "[watchdog] {} idle for {}s — stopping it to free memory",
            state.config.display_name,
            timeout.as_secs()
        );
        self.emit_init_log("info", &message, Some(runtime_id));
        self.persist_recovery_log("info", &message);
        if let Some(log) = self.engine_log(runtime_id) {
            log.note(&format!("idle stop after {}s", timeout.as_secs()));
        }
        match self.stop_runtime(runtime_id).await {
            Ok(()) => {
                self.note(
                    EngineEventDraft::new(
                        runtime_id,
                        EngineEventKind::ReturnedToIdle,
                        EventSource::Watchdog,
                    )
                    .summary(format!(
                        "{} returned to idle after {}s without work",
                        state.config.display_name,
                        timeout.as_secs()
                    ))
                    .status("stopped")
                    .ownership(EngineOwnership::Nexora)
                    .detail("idleSeconds", timeout.as_secs()),
                );
                true
            }
            Err(error) => {
                self.emit_init_log(
                    "warn",
                    &format!(
                        "[watchdog] {} idle stop failed: {error}",
                        state.config.display_name
                    ),
                    Some(runtime_id),
                );
                false
            }
        }
    }

    /// [`Self::stop_idle_engine_with`] against the live activity clock.
    async fn stop_idle_engine(&self, runtime_id: &str, timeout: Duration) -> bool {
        self.stop_idle_engine_with(runtime_id, timeout, || {
            (
                crate::gpu_guard::idle_for(),
                crate::gpu_guard::work_active(),
            )
        })
        .await
    }

    pub async fn initialize_all(&self) -> Vec<(String, RuntimeStatus)> {
        self.emit_init_log("info", "Starting runtime initialization", None);

        let runtime_ids: Vec<String> = {
            let runtimes = self.runtimes.lock().await;
            runtimes.keys().cloned().collect()
        };

        self.emit_init_log(
            "info",
            &format!("Found {} registered runtimes", runtime_ids.len()),
            None,
        );

        let mut results = Vec::new();
        for runtime_id in runtime_ids {
            let config = {
                let state = self.get_runtime(&runtime_id).await.unwrap();
                state.config.clone()
            };

            self.emit_init_log(
                "info",
                &format!("Processing {}", config.display_name),
                Some(&runtime_id),
            );

            if !config.auto_start {
                self.emit_init_log(
                    "info",
                    &format!("{} is on-demand, checking health", config.display_name),
                    Some(&runtime_id),
                );
                let status = self
                    .check_health(&runtime_id)
                    .await
                    .unwrap_or(RuntimeStatus::Failed);
                self.emit_init_log(
                    if status == RuntimeStatus::Ready {
                        "info"
                    } else {
                        "warn"
                    },
                    &format!("{} status: {:?}", config.display_name, status),
                    Some(&runtime_id),
                );
                results.push((runtime_id, status));
                continue;
            }

            // Heavy engines are demand-started: opening the app is not a
            // reason to reserve 18 GiB of commit for A1111, 32 GiB for
            // Hunyuan3D or 8 GiB for ComfyUI. Their jobs start them through
            // the healer, which still runs the resource preflight. An already-running service is
            // adopted so an external launch is not duplicated.
            if resource_guard::is_demand_started(&runtime_id) {
                let probed = self
                    .check_health(&runtime_id)
                    .await
                    .unwrap_or(RuntimeStatus::Failed);
                // Not running is the normal state for a demand-started engine.
                // Reporting `Failed` here made an idle-but-installed engine
                // look broken at every launch (and lit up the Providers page
                // with a Retry banner nobody could fix by retrying). Only a
                // probe that actually reached the service may report Ready.
                let status = if probed == RuntimeStatus::Ready {
                    self.update_runtime_state(&runtime_id, |state| {
                        state.started_by_nexora = false;
                    })
                    .await
                    .ok();
                    RuntimeStatus::Ready
                } else {
                    self.update_runtime_state(&runtime_id, |state| {
                        state.status = RuntimeStatus::Unavailable;
                        state.error = None;
                    })
                    .await
                    .ok();
                    RuntimeStatus::Unavailable
                };
                self.emit_init_log(
                    "info",
                    &format!(
                        "{} is demand-started (not launched at startup), status: {:?}",
                        config.display_name, status
                    ),
                    Some(&runtime_id),
                );
                results.push((runtime_id, status));
                continue;
            }

            self.emit_init_log(
                "info",
                &format!("Checking if {} is already running", config.display_name),
                Some(&runtime_id),
            );
            let health = self
                .check_health(&runtime_id)
                .await
                .unwrap_or(RuntimeStatus::Failed);

            if health == RuntimeStatus::Ready {
                self.emit_init_log(
                    "info",
                    &format!("{} is already running", config.display_name),
                    Some(&runtime_id),
                );
                self.update_runtime_state(&runtime_id, |state| {
                    state.started_by_nexora = false;
                })
                .await
                .ok();
                results.push((runtime_id, RuntimeStatus::Ready));
            } else {
                self.emit_init_log(
                    "info",
                    &format!("{} not running, starting...", config.display_name),
                    Some(&runtime_id),
                );
                let start_result = self.start_runtime(&runtime_id).await;
                let final_status = if start_result.is_ok() {
                    RuntimeStatus::Ready
                } else {
                    RuntimeStatus::Failed
                };
                self.emit_init_log(
                    if final_status == RuntimeStatus::Ready {
                        "info"
                    } else {
                        "error"
                    },
                    &format!("{} initialization: {:?}", config.display_name, final_status),
                    Some(&runtime_id),
                );
                results.push((runtime_id, final_status));
            }
        }

        let ready_count = results
            .iter()
            .filter(|(_, s)| *s == RuntimeStatus::Ready)
            .count();
        self.emit_init_log(
            "info",
            &format!(
                "Runtime initialization completed: {}/{} ready",
                ready_count,
                results.len()
            ),
            None,
        );
        results
    }

    pub async fn shutdown_all(&self) -> Result<(), RuntimeError> {
        let runtime_ids: Vec<String> = {
            let runtimes = self.runtimes.lock().await;
            runtimes
                .values()
                .filter(|s| s.started_by_nexora)
                .map(|s| s.config.runtime_id.clone())
                .collect()
        };

        for runtime_id in runtime_ids {
            let _ = self.stop_runtime(&runtime_id).await;
        }
        Ok(())
    }

    pub fn discover_a1111() -> Option<RuntimeConfig> {
        Self::discover_a1111_at(Path::new(r"C:\AI\stable-diffusion-webui"))
    }

    /// A1111 discovery over an explicit install root, so tests can point it at a
    /// fixture tree instead of the machine's install.
    fn discover_a1111_at(base_path: &Path) -> Option<RuntimeConfig> {
        let venv_python = base_path.join("venv").join("Scripts").join("python.exe");
        let launch_py = base_path.join("launch.py");
        let launcher = base_path.join("webui-user.bat");

        if venv_python.exists() && launch_py.exists() {
            Some(RuntimeConfig {
                runtime_id: "automatic1111".to_string(),
                display_name: "Automatic1111".to_string(),
                runtime_type: RuntimeType::Automatic1111,
                kind: RuntimeKind::LongRunningService,
                install_path: Some(base_path.to_string_lossy().to_string()),
                launcher_path: Some(venv_python.to_string_lossy().to_string()),
                base_url: Some("http://127.0.0.1:7860".to_string()),
                health_endpoint: Some("/sdapi/v1/options".to_string()),
                auto_start: true,
                startup_args: vec![
                    "launch.py".to_string(),
                    "--api".to_string(),
                    "--nowebui".to_string(),
                    // SDXL checkpoints (e.g. Juggernaut XI Lightning) do not
                    // fit a 4 GB card without offloading — A1111's own SDXL
                    // guidance for 4 GB Nvidia is --lowvram --xformers. These
                    // args (not webui-user.bat) are what the app spawns.
                    "--lowvram".to_string(),
                    "--xformers".to_string(),
                    "--port".to_string(),
                    "7860".to_string(),
                ],
                working_directory: Some(base_path.to_string_lossy().to_string()),
                environment: HashMap::new(),
            })
        } else if launcher.exists() {
            Some(RuntimeConfig {
                runtime_id: "automatic1111".to_string(),
                display_name: "Automatic1111".to_string(),
                runtime_type: RuntimeType::Automatic1111,
                kind: RuntimeKind::LongRunningService,
                install_path: Some(base_path.to_string_lossy().to_string()),
                launcher_path: Some(launcher.to_string_lossy().to_string()),
                base_url: Some("http://127.0.0.1:7860".to_string()),
                health_endpoint: Some("/sdapi/v1/options".to_string()),
                auto_start: true,
                startup_args: vec!["--api".to_string(), "--nowebui".to_string()],
                working_directory: Some(base_path.to_string_lossy().to_string()),
                environment: HashMap::new(),
            })
        } else {
            None
        }
    }

    pub fn discover_hunyuan3d() -> Option<RuntimeConfig> {
        Self::discover_hunyuan3d_at(Path::new(r"C:\AI\Hunyuan3D"))
    }

    fn discover_hunyuan3d_at(base_path: &Path) -> Option<RuntimeConfig> {
        let entrypoint = base_path.join("api_server.py");

        if entrypoint.exists() {
            let python = find_service_python(&base_path)?;
            Some(RuntimeConfig {
                runtime_id: "hunyuan3d".to_string(),
                display_name: "Hunyuan3D".to_string(),
                runtime_type: RuntimeType::Hunyuan3D,
                kind: RuntimeKind::LongRunningService,
                install_path: Some(base_path.to_string_lossy().to_string()),
                launcher_path: Some(python.to_string_lossy().to_string()),
                base_url: Some("http://127.0.0.1:8081".to_string()),
                health_endpoint: Some("/health".to_string()),
                auto_start: true,
                startup_args: vec![
                    entrypoint.to_string_lossy().to_string(),
                    "--host".to_string(),
                    "127.0.0.1".to_string(),
                    "--port".to_string(),
                    "8081".to_string(),
                    "--limit-model-concurrency".to_string(),
                    "1".to_string(),
                ],
                working_directory: Some(base_path.to_string_lossy().to_string()),
                environment: HashMap::new(),
            })
        } else {
            None
        }
    }

    /// Local ComfyUI serving the stock Wan 2.1 text-to-video pipeline. The
    /// install lives next to the other AI engines in `C:\AI\ComfyUI`, so it
    /// is discovered the same way and auto-started like A1111/Hunyuan3D.
    pub fn discover_comfyui() -> Option<RuntimeConfig> {
        Self::discover_comfyui_at(Path::new(r"C:\AI\ComfyUI"), comfyui_cuda_available)
    }

    /// ComfyUI discovery with an injected CUDA probe. The probe decides the
    /// `--cpu` fallback, so tests can assert both verdicts deterministically
    /// rather than reading the process-wide cache the production wrapper uses.
    fn discover_comfyui_at(
        base_path: &Path,
        cuda_available: impl Fn(&Path) -> bool,
    ) -> Option<RuntimeConfig> {
        let entrypoint = base_path.join("main.py");

        if entrypoint.exists() {
            let python = find_service_python(base_path)?;
            let mut startup_args = vec![
                entrypoint.to_string_lossy().to_string(),
                "--listen".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "8188".to_string(),
            ];
            // ComfyUI 0.33 crashes at import without a visible CUDA GPU
            // (`torch.cuda.current_device()` raises) unless `--cpu` is set.
            // Wan still works on CPU, just slowly, so probe the venv torch
            // once and fall back to CPU mode instead of crash-looping.
            if !cuda_available(&python) {
                startup_args.push("--cpu".to_string());
            }
            Some(RuntimeConfig {
                runtime_id: "comfyui".to_string(),
                display_name: "ComfyUI".to_string(),
                runtime_type: RuntimeType::Comfyui,
                kind: RuntimeKind::LongRunningService,
                install_path: Some(base_path.to_string_lossy().to_string()),
                launcher_path: Some(python.to_string_lossy().to_string()),
                base_url: Some("http://127.0.0.1:8188".to_string()),
                health_endpoint: Some("/system_stats".to_string()),
                auto_start: true,
                startup_args,
                working_directory: Some(base_path.to_string_lossy().to_string()),
                environment: HashMap::new(),
            })
        } else {
            None
        }
    }

    pub fn discover_blender() -> Option<RuntimeConfig> {
        Self::discover_blender_at(Path::new(
            r"C:\Program Files\Blender Foundation\Blender 5.2\blender.exe",
        ))
    }

    fn discover_blender_at(executable: &Path) -> Option<RuntimeConfig> {
        if executable.exists() {
            Some(RuntimeConfig {
                runtime_id: "blender".to_string(),
                display_name: "Blender".to_string(),
                runtime_type: RuntimeType::Blender,
                kind: RuntimeKind::OnDemandExecutable,
                install_path: Some(executable.parent().unwrap().to_string_lossy().to_string()),
                launcher_path: Some(executable.to_string_lossy().to_string()),
                base_url: None,
                health_endpoint: None,
                auto_start: false,
                startup_args: vec![],
                working_directory: None,
                environment: HashMap::new(),
            })
        } else {
            None
        }
    }
}

/// Whether the service python's torch build can see a CUDA GPU. Cached per
/// process because importing torch takes seconds. A failed probe counts as
/// "no CUDA" so the runtime degrades to CPU mode instead of crashing.
fn comfyui_cuda_available(python: &Path) -> bool {
    use std::sync::OnceLock;
    static CUDA_OK: OnceLock<bool> = OnceLock::new();
    *CUDA_OK.get_or_init(|| {
        let mut cmd = Command::new(python);
        cmd.args([
            "-c",
            "import torch, sys; sys.exit(0 if torch.cuda.is_available() else 1)",
        ]);
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x08000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        cmd.status().map(|status| status.success()).unwrap_or(false)
    })
}

fn find_service_python(base_path: &Path) -> Option<PathBuf> {
    let venv_python = base_path.join(".venv").join("Scripts").join("python.exe");
    if venv_python.exists() {
        return Some(venv_python);
    }
    let venv_python = base_path.join("venv").join("Scripts").join("python.exe");
    if venv_python.exists() {
        return Some(venv_python);
    }

    which::which("python").ok()
}

impl Default for RuntimeManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(
        health_ok: bool,
        has_live_child: bool,
        status: RuntimeStatus,
        owned: bool,
        consecutive_failures: u32,
        work_active: bool,
    ) -> WatchdogInputs {
        WatchdogInputs {
            health_ok,
            has_live_child,
            status,
            owned,
            consecutive_failures,
            work_active,
        }
    }

    #[test]
    fn a_transient_probe_failure_never_fails_an_external_engine() {
        // First missed probe on a serving external service: nothing changes.
        assert_eq!(
            watchdog_action(&inputs(false, false, RuntimeStatus::Ready, false, 0, false)),
            WatchdogAction::TransientFailure
        );
        // Sustained failure: reported, never restarted (Nexora did not start it).
        assert_eq!(
            watchdog_action(&inputs(
                false,
                false,
                RuntimeStatus::Ready,
                false,
                HEALTH_FAILURE_THRESHOLD - 1,
                false
            )),
            WatchdogAction::MarkUnavailable
        );
        // Recovery is adoption, not a restart.
        assert_eq!(
            watchdog_action(&inputs(
                true,
                false,
                RuntimeStatus::Unavailable,
                false,
                3,
                false
            )),
            WatchdogAction::Adopt
        );
    }

    #[test]
    fn an_owned_engine_is_the_only_one_the_watchdog_may_restart() {
        assert_eq!(
            watchdog_action(&inputs(
                false,
                false,
                RuntimeStatus::Failed,
                true,
                HEALTH_FAILURE_THRESHOLD,
                false
            )),
            WatchdogAction::Restart
        );
        // Ownership is not a guess: without it the same state is only reported.
        assert_eq!(
            watchdog_action(&inputs(
                false,
                false,
                RuntimeStatus::Failed,
                false,
                HEALTH_FAILURE_THRESHOLD,
                false
            )),
            WatchdogAction::MarkUnavailable
        );
    }

    #[test]
    fn a_start_in_flight_or_a_live_child_is_never_started_again() {
        // STARTING with no tracked child (a lifecycle state we cannot act on).
        assert_eq!(
            watchdog_action(&inputs(
                false,
                false,
                RuntimeStatus::Starting,
                true,
                5,
                false
            )),
            WatchdogAction::Observe
        );
        // A tracked child is loading/serving even if the probe failed.
        assert_eq!(
            watchdog_action(&inputs(false, true, RuntimeStatus::Ready, true, 5, false)),
            WatchdogAction::Observe
        );
        // A running job owns the engine for its duration.
        assert_eq!(
            watchdog_action(&inputs(false, false, RuntimeStatus::Ready, true, 5, true)),
            WatchdogAction::Observe
        );
    }

    #[test]
    fn a_demand_started_engine_nobody_owns_is_left_idle() {
        // The watchdog's scan skips this case entirely (never probed, never
        // launched); the decision table must not call it a restart either.
        assert_eq!(
            watchdog_action(&inputs(
                false,
                false,
                RuntimeStatus::Unavailable,
                false,
                0,
                false
            )),
            WatchdogAction::TransientFailure
        );
        assert_eq!(
            watchdog_action(&inputs(
                false,
                false,
                RuntimeStatus::Stopped,
                false,
                4,
                false
            )),
            WatchdogAction::MarkUnavailable
        );
    }

    #[test]
    fn restart_backoff_grows_then_caps() {
        assert_eq!(restart_backoff(0), RESTART_BASE_DELAY);
        assert_eq!(restart_backoff(1), RESTART_BASE_DELAY * 2);
        assert_eq!(restart_backoff(2), RESTART_BASE_DELAY * 4);
        assert_eq!(restart_backoff(9), RESTART_MAX_DELAY);
        // Monotonic, never shorter than the base delay.
        let mut previous = Duration::ZERO;
        for attempt in 0..12 {
            let delay = restart_backoff(attempt);
            assert!(delay >= previous);
            assert!(delay >= RESTART_BASE_DELAY && delay <= RESTART_MAX_DELAY);
            previous = delay;
        }
    }

    #[test]
    fn test_runtime_config_default() {
        let config = RuntimeConfig::default();
        assert_eq!(config.runtime_id, "");
        assert!(!config.auto_start);
    }

    #[test]
    fn test_runtime_state_new() {
        let config = RuntimeConfig {
            runtime_id: "test".to_string(),
            display_name: "Test".to_string(),
            runtime_type: RuntimeType::Automatic1111,
            kind: RuntimeKind::LongRunningService,
            auto_start: true,
            ..Default::default()
        };
        let state = RuntimeState::new(config);
        assert_eq!(state.status, RuntimeStatus::NotConfigured);
        assert!(!state.started_by_nexora);
        assert!(state.process_id.is_none());
    }

    /// A fixture file and its parent directories. Discovery only checks that the
    /// path exists; whether it is a *usable* executable is `blender_readiness`'s
    /// contract, not this layer's.
    fn fixture_file(path: &Path) -> PathBuf {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"fixture").unwrap();
        path.to_path_buf()
    }

    #[test]
    fn test_discover_a1111() {
        // Nothing installed: None.
        let empty = tempfile::tempdir().unwrap();
        assert!(RuntimeManager::discover_a1111_at(empty.path()).is_none());

        // venv python + launch.py, and it wins over webui-user.bat when both
        // candidates are present.
        let install = tempfile::tempdir().unwrap();
        let venv_python =
            fixture_file(&install.path().join("venv").join("Scripts").join("python.exe"));
        std::fs::write(install.path().join("launch.py"), b"#").unwrap();
        std::fs::write(install.path().join("webui-user.bat"), b"@echo off").unwrap();
        let config = RuntimeManager::discover_a1111_at(install.path()).unwrap();
        assert_eq!(config.runtime_id, "automatic1111");
        assert_eq!(config.base_url, Some("http://127.0.0.1:7860".to_string()));
        assert_eq!(config.health_endpoint, Some("/sdapi/v1/options".to_string()));
        assert_eq!(
            config.launcher_path.as_deref().map(Path::new),
            Some(venv_python.as_path()),
            "the venv interpreter must win over the launcher script"
        );
        assert!(config.startup_args.iter().any(|a| a == "--api"));

        // Launcher-script-only install: still discovered, with the bat as launcher.
        let launcher_only = tempfile::tempdir().unwrap();
        std::fs::write(launcher_only.path().join("webui-user.bat"), b"@echo off").unwrap();
        let config = RuntimeManager::discover_a1111_at(launcher_only.path()).unwrap();
        let expected_launcher = launcher_only.path().join("webui-user.bat");
        assert_eq!(
            config.launcher_path.as_deref().map(Path::new),
            Some(expected_launcher.as_path()),
            "a launcher-script-only install launches through webui-user.bat"
        );
    }

    #[test]
    fn test_discover_hunyuan3d() {
        // No entrypoint: None, even though the machine running the tests has
        // python on PATH — the PATH fallback is consulted only after the
        // entrypoint is found.
        let empty = tempfile::tempdir().unwrap();
        assert!(
            RuntimeManager::discover_hunyuan3d_at(empty.path()).is_none(),
            "a tree without api_server.py must not be discovered"
        );

        let install = tempfile::tempdir().unwrap();
        std::fs::write(install.path().join("api_server.py"), b"#").unwrap();
        let venv_python =
            fixture_file(&install.path().join(".venv").join("Scripts").join("python.exe"));
        let config = RuntimeManager::discover_hunyuan3d_at(install.path()).unwrap();
        assert_eq!(config.runtime_id, "hunyuan3d");
        assert_eq!(config.base_url, Some("http://127.0.0.1:8081".to_string()));
        assert!(
            config
                .startup_args
                .iter()
                .any(|a| a.contains("limit-model-concurrency"))
        );
        assert_eq!(
            config.launcher_path.as_deref().map(Path::new),
            Some(venv_python.as_path()),
            "the fixture venv interpreter must win over the PATH fallback"
        );
        // Coverage note: `find_service_python`'s `which python` fallback (taken
        // only when the entrypoint exists but no venv does) is deliberately not
        // asserted here — proving it would need a host without python on PATH,
        // which is not reproducible. The venv-over-PATH precedence above is the
        // part this layer guarantees deterministically.
    }

    #[test]
    fn test_discover_comfyui() {
        let empty = tempfile::tempdir().unwrap();
        assert!(RuntimeManager::discover_comfyui_at(empty.path(), |_| true).is_none());

        let install = tempfile::tempdir().unwrap();
        std::fs::write(install.path().join("main.py"), b"#").unwrap();
        let venv_python =
            fixture_file(&install.path().join(".venv").join("Scripts").join("python.exe"));

        // No CUDA: the CPU fallback must be added, and the probe must have been
        // asked about this install's service python exactly once.
        let probed = std::cell::RefCell::new(Vec::new());
        let cpu = RuntimeManager::discover_comfyui_at(install.path(), |python| {
            probed.borrow_mut().push(python.to_path_buf());
            false
        })
        .unwrap();
        assert_eq!(cpu.runtime_id, "comfyui");
        assert_eq!(cpu.base_url, Some("http://127.0.0.1:8188".to_string()));
        assert_eq!(cpu.health_endpoint, Some("/system_stats".to_string()));
        assert_eq!(cpu.runtime_type, RuntimeType::Comfyui);
        assert!(cpu.auto_start);
        assert!(cpu.startup_args.iter().any(|a| a.ends_with("main.py")));
        assert!(
            cpu.startup_args.iter().any(|a| a == "--cpu"),
            "a probe that reports no CUDA must select the CPU fallback"
        );
        assert_eq!(probed.borrow().len(), 1, "the probe runs exactly once");
        assert_eq!(probed.borrow()[0].as_path(), venv_python.as_path());
        assert_eq!(
            cpu.launcher_path.as_deref().map(Path::new),
            Some(venv_python.as_path())
        );

        // CUDA present: the probe decides *only* the fallback flag — every other
        // part of the config is unchanged.
        let gpu = RuntimeManager::discover_comfyui_at(install.path(), |_| true).unwrap();
        assert!(
            !gpu.startup_args.iter().any(|a| a == "--cpu"),
            "a probe that reports CUDA must not force the CPU fallback"
        );
        assert_eq!(
            gpu.startup_args,
            cpu.startup_args
                .iter()
                .filter(|arg| arg.as_str() != "--cpu")
                .cloned()
                .collect::<Vec<String>>(),
            "the CUDA verdict must change nothing but the fallback flag"
        );
        assert_eq!(gpu.launcher_path, cpu.launcher_path);
        assert_eq!(gpu.base_url, cpu.base_url);
        assert_eq!(gpu.health_endpoint, cpu.health_endpoint);
    }

    #[test]
    fn test_discover_blender() {
        let empty = tempfile::tempdir().unwrap();
        assert!(RuntimeManager::discover_blender_at(&empty.path().join("blender.exe"))
            .is_none());

        let install = tempfile::tempdir().unwrap();
        let executable = fixture_file(&install.path().join("Blender 5.2").join("blender.exe"));
        let config = RuntimeManager::discover_blender_at(&executable).unwrap();
        assert_eq!(config.runtime_id, "blender");
        assert_eq!(config.kind, RuntimeKind::OnDemandExecutable);
        assert!(!config.auto_start);
        assert_eq!(config.base_url, None);
        assert_eq!(
            config.launcher_path.as_deref().map(Path::new),
            Some(executable.as_path())
        );
    }

    #[test]
    fn a_tracked_start_stays_pending_until_its_deadline() {
        let timeout = Duration::from_secs(300);
        assert_eq!(pending_start_outcome(None, timeout), PendingStart::Starting);
        assert_eq!(
            pending_start_outcome(Some(Duration::from_secs(20)), timeout),
            PendingStart::Starting
        );
        assert_eq!(
            pending_start_outcome(Some(timeout), timeout),
            PendingStart::TimedOut
        );
    }

    /// A reporting scan may ask "is it answering?" without the single-missed-
    /// probe demotion `check_health` performs. Rewriting a serving engine from
    /// one timeout is what the watchdog exists to debounce.
    #[tokio::test]
    async fn probe_runtime_never_rewrites_a_serving_engine() {
        let manager = RuntimeManager::new();
        manager
            .register_runtime(RuntimeConfig {
                runtime_id: "comfyui".to_string(),
                display_name: "ComfyUI".to_string(),
                runtime_type: RuntimeType::Comfyui,
                kind: RuntimeKind::LongRunningService,
                install_path: None,
                launcher_path: None,
                base_url: Some("http://127.0.0.1:1".to_string()),
                health_endpoint: None,
                auto_start: true,
                startup_args: vec![],
                working_directory: None,
                environment: HashMap::new(),
            })
            .await
            .unwrap();
        manager
            .update_runtime_state("comfyui", |state| {
                state.status = RuntimeStatus::Ready;
            })
            .await
            .unwrap();

        // The probe fails (closed port)…
        assert!(manager.probe_runtime("comfyui").await.is_err());
        // …but the recorded state is untouched: debouncing is the watchdog's
        // job, and a state rewrite here would hide the engine from it.
        let state = manager.get_runtime("comfyui").await.unwrap();
        assert_eq!(state.status, RuntimeStatus::Ready);
        assert!(state.error.is_none());
    }

    /// A refused connection is "not answering", never a failed start. This is
    /// the A1111-at-boot regression: reqwest words a refusal as "error sending
    /// request for url (...)", which the old wording check classified Failed.
    #[tokio::test]
    async fn an_unreachable_endpoint_is_unavailable_not_failed() {
        let manager = RuntimeManager::new();
        manager
            .register_runtime(RuntimeConfig {
                runtime_id: "automatic1111".to_string(),
                display_name: "Automatic1111".to_string(),
                runtime_type: RuntimeType::Automatic1111,
                kind: RuntimeKind::LongRunningService,
                install_path: Some("C:/AI/stable-diffusion-webui".to_string()),
                launcher_path: Some("C:/AI/stable-diffusion-webui/python.exe".to_string()),
                base_url: Some("http://127.0.0.1:1".to_string()),
                health_endpoint: None,
                auto_start: false,
                startup_args: vec![],
                working_directory: None,
                environment: HashMap::new(),
            })
            .await
            .unwrap();

        let status = manager.check_health("automatic1111").await.unwrap();
        assert_eq!(
            status,
            RuntimeStatus::Unavailable,
            "an engine that is not running must not read as a failed start"
        );
        let state = manager.get_runtime("automatic1111").await.unwrap();
        assert_eq!(state.status, RuntimeStatus::Unavailable);
    }

    /// A failed probe while Nexora's own child is alive is a start in progress,
    /// not a failure — and it must not stay pending forever.
    #[tokio::test]
    async fn a_live_tracked_child_reports_starting_then_times_out() {
        let manager = RuntimeManager::new();
        manager
            .register_runtime(RuntimeConfig {
                runtime_id: "automatic1111".to_string(),
                display_name: "Automatic1111".to_string(),
                runtime_type: RuntimeType::Automatic1111,
                kind: RuntimeKind::LongRunningService,
                install_path: None,
                launcher_path: None,
                base_url: Some("http://127.0.0.1:1".to_string()),
                health_endpoint: Some("/sdapi/v1/options".to_string()),
                auto_start: true,
                startup_args: vec![],
                working_directory: None,
                environment: HashMap::new(),
            })
            .await
            .unwrap();
        // A real child, tracked exactly the way start_runtime tracks one.
        let child = Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        manager
            .child_processes
            .lock()
            .await
            .insert("automatic1111".to_string(), child);
        manager
            .update_runtime_state("automatic1111", |state| {
                state.status = RuntimeStatus::Starting;
                state.started_by_nexora = true;
                state.startup_timestamp = Some(Utc::now());
            })
            .await
            .unwrap();

        // Probe fails (closed port) but the child is alive → STARTING, no error.
        let status = manager.check_health("automatic1111").await.unwrap();
        assert_eq!(status, RuntimeStatus::Starting);
        let state = manager.get_runtime("automatic1111").await.unwrap();
        assert_eq!(state.status, RuntimeStatus::Starting);
        assert!(state.error.is_none());
        assert!(manager.owns_live_child("automatic1111").await);

        // Past the deadline the same probe is a genuine failure.
        manager
            .update_runtime_state("automatic1111", |state| {
                state.startup_timestamp = Some(Utc::now() - chrono::Duration::seconds(400));
            })
            .await
            .unwrap();
        let status = manager.check_health("automatic1111").await.unwrap();
        assert_eq!(status, RuntimeStatus::Failed);
        let state = manager.get_runtime("automatic1111").await.unwrap();
        assert!(
            state
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("timed out")
        );

        if let Some(mut child) = manager.child_processes.lock().await.remove("automatic1111") {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Initialization may probe a demand-started engine, never launch it.
    ///
    /// The config here is exactly what the app registers for A1111 (auto-start
    /// on, long-running service, discovered launcher) except that the endpoint
    /// is a closed port, so the health probe fails for a well-understood
    /// reason instead of because the machine happens to lack the install.
    #[tokio::test]
    async fn initialization_probes_a1111_without_spawning_it() {
        let manager = RuntimeManager::new();
        manager
            .register_runtime(RuntimeConfig {
                runtime_id: "automatic1111".to_string(),
                display_name: "Automatic1111".to_string(),
                runtime_type: RuntimeType::Automatic1111,
                kind: RuntimeKind::LongRunningService,
                install_path: None,
                launcher_path: Some("C:/does/not/exist/webui.bat".to_string()),
                base_url: Some("http://127.0.0.1:1".to_string()),
                health_endpoint: Some("/sdapi/v1/options".to_string()),
                auto_start: true,
                startup_args: vec![],
                working_directory: None,
                environment: HashMap::new(),
            })
            .await
            .unwrap();

        let results = manager.initialize_all().await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "automatic1111");
        // Never READY: the health probe failed and nothing was started.
        assert_ne!(results[0].1, RuntimeStatus::Ready);
        // Not FAILED either: an engine that is simply not running yet is
        // unavailable (idle), which is the state the UI must show.
        assert_eq!(results[0].1, RuntimeStatus::Unavailable);
        assert!(manager.child_processes.lock().await.is_empty());
        let state = manager.get_runtime("automatic1111").await.unwrap();
        assert!(state.process_id.is_none());
        assert!(!state.started_by_nexora);
        assert_eq!(state.status, RuntimeStatus::Unavailable);
        assert!(state.error.is_none());
    }

    const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
    const LONG_IDLE: Duration = Duration::from_secs(4 * 60 * 60);

    fn idle_config(runtime_id: &str, runtime_type: RuntimeType) -> RuntimeConfig {
        RuntimeConfig {
            runtime_id: runtime_id.to_string(),
            display_name: runtime_id.to_string(),
            runtime_type,
            kind: RuntimeKind::LongRunningService,
            install_path: None,
            launcher_path: None,
            base_url: Some("http://127.0.0.1:1".to_string()),
            health_endpoint: Some("/health".to_string()),
            auto_start: true,
            startup_args: Vec::new(),
            working_directory: None,
            environment: HashMap::new(),
        }
    }

    async fn ready_engine(
        runtime_id: &str,
        runtime_type: RuntimeType,
        owned: bool,
    ) -> RuntimeManager {
        let manager = RuntimeManager::new();
        manager
            .register_runtime(idle_config(runtime_id, runtime_type))
            .await
            .unwrap();
        manager
            .update_runtime_state(runtime_id, |state| {
                state.status = RuntimeStatus::Ready;
                state.started_by_nexora = owned;
            })
            .await
            .unwrap();
        manager
    }

    /// A real, harmless child, tracked exactly the way `start_runtime` tracks one.
    fn tracked_child() -> std::process::Child {
        Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn idle_stop_needs_an_owned_ready_demand_engine_with_time_elapsed() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, true).await;
        let ready = manager.get_runtime("automatic1111").await.unwrap();
        assert!(idle_stop_decision(&ready, IDLE_TIMEOUT, LONG_IDLE, false));

        // A start in flight is never selected, however long the app has idled.
        let mut starting = ready.clone();
        starting.status = RuntimeStatus::Starting;
        assert!(!idle_stop_decision(
            &starting,
            IDLE_TIMEOUT,
            LONG_IDLE,
            false
        ));

        // An externally started engine is adopted, never owned, never stopped.
        let mut adopted = ready.clone();
        adopted.started_by_nexora = false;
        assert!(!idle_stop_decision(
            &adopted,
            IDLE_TIMEOUT,
            LONG_IDLE,
            false
        ));

        // Recent work, an active job/generation, and a disabled policy all veto.
        assert!(!idle_stop_decision(
            &ready,
            IDLE_TIMEOUT,
            Duration::from_secs(60),
            false
        ));
        assert!(!idle_stop_decision(&ready, IDLE_TIMEOUT, LONG_IDLE, true));
        assert!(!idle_stop_decision(
            &ready,
            Duration::ZERO,
            LONG_IDLE,
            false
        ));

        // Blender is on-demand, not a demand-started service.
        let mut blender = ready.clone();
        blender.config = idle_config("blender", RuntimeType::Blender);
        assert!(!idle_stop_decision(
            &blender,
            IDLE_TIMEOUT,
            LONG_IDLE,
            false
        ));
    }

    #[tokio::test]
    async fn a_manual_start_resets_the_idle_clock_and_the_mark_is_bounded() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, true).await;
        let state = manager.get_runtime("automatic1111").await.unwrap();

        // Hours of app idleness: the next sweep would stop the engine.
        crate::gpu_guard::set_activity_age_for_test(LONG_IDLE);
        assert!(idle_stop_decision(
            &state,
            IDLE_TIMEOUT,
            crate::gpu_guard::idle_for(),
            false
        ));

        // What `start_runtime` holds for the whole attempt: the clock resets, so
        // a freshly started engine is not swept on the next 15 s tick.
        let start = crate::gpu_guard::StartupActivityGuard::acquire();
        assert!(crate::gpu_guard::idle_for() < Duration::from_secs(5));
        assert!(!idle_stop_decision(
            &state,
            IDLE_TIMEOUT,
            crate::gpu_guard::idle_for(),
            false
        ));
        // A failed start releases the guard too (RAII), so the clock moves on
        // instead of pinning the engine as permanently active.
        drop(start);

        // After a whole timeout of genuine idleness it is eligible again.
        crate::gpu_guard::set_activity_age_for_test(Duration::from_secs(31 * 60));
        assert!(idle_stop_decision(
            &state,
            IDLE_TIMEOUT,
            crate::gpu_guard::idle_for(),
            false
        ));
    }

    #[tokio::test]
    async fn an_idle_owned_engine_is_stopped_and_a_second_sweep_finds_nothing() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, true).await;
        manager
            .child_processes
            .lock()
            .await
            .insert("automatic1111".to_string(), tracked_child());

        assert!(
            manager
                .stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (LONG_IDLE, false))
                .await
        );
        let state = manager.get_runtime("automatic1111").await.unwrap();
        assert_eq!(state.status, RuntimeStatus::Stopped);
        assert!(!state.started_by_nexora);
        assert!(state.process_id.is_none());
        assert!(manager.child_processes.lock().await.is_empty());

        // The next sweep decides from the new state: nothing to stop, no false
        // Stopped->Stopped churn and no second kill.
        assert!(
            !manager
                .stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (LONG_IDLE, false))
                .await
        );
    }

    #[tokio::test]
    async fn an_adopted_external_engine_is_never_stopped() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, false).await;

        assert!(
            !manager
                .stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (LONG_IDLE, false))
                .await
        );
        assert_eq!(
            manager.get_runtime("automatic1111").await.unwrap().status,
            RuntimeStatus::Ready
        );

        // The ownership check underneath refuses too, and the failed stop does
        // not rewrite the state to Stopped.
        assert!(matches!(
            manager.stop_runtime("automatic1111").await,
            Err(RuntimeError::NotOwned)
        ));
        assert_eq!(
            manager.get_runtime("automatic1111").await.unwrap().status,
            RuntimeStatus::Ready
        );
    }

    #[tokio::test]
    async fn two_concurrent_idle_stops_kill_once() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, true).await;
        manager
            .child_processes
            .lock()
            .await
            .insert("automatic1111".to_string(), tracked_child());

        let first = manager.clone();
        let second = manager.clone();
        let (a, b) = tokio::join!(
            first.stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (LONG_IDLE, false)),
            second.stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (LONG_IDLE, false)),
        );
        assert_eq!([a, b].iter().filter(|stopped| **stopped).count(), 1);
        assert_eq!(
            manager.get_runtime("automatic1111").await.unwrap().status,
            RuntimeStatus::Stopped
        );
    }

    #[tokio::test]
    async fn an_idle_stop_waits_for_a_start_in_flight() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, true).await;
        manager
            .child_processes
            .lock()
            .await
            .insert("automatic1111".to_string(), tracked_child());

        // Holding the gate models a start inside its preflight: the sweep must
        // not decide anything until that start has finished deciding.
        let gate = manager.start_gate.lock().await;
        let stopper = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (LONG_IDLE, false))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!stopper.is_finished(), "stops must serialize behind starts");
        drop(gate);
        assert!(stopper.await.unwrap());
        assert_eq!(
            manager.get_runtime("automatic1111").await.unwrap().status,
            RuntimeStatus::Stopped
        );
    }

    #[tokio::test]
    async fn an_active_generation_vetoes_an_idle_stop() {
        let manager = ready_engine("automatic1111", RuntimeType::Automatic1111, true).await;
        manager
            .child_processes
            .lock()
            .await
            .insert("automatic1111".to_string(), tracked_child());

        let generation = crate::gpu_guard::GenerationGuard::acquire();
        assert!(
            !manager
                .stop_idle_engine_with("automatic1111", IDLE_TIMEOUT, || (
                    LONG_IDLE,
                    crate::gpu_guard::work_active()
                ))
                .await
        );
        assert_eq!(
            manager.get_runtime("automatic1111").await.unwrap().status,
            RuntimeStatus::Ready
        );
        drop(generation);
    }

    #[tokio::test]
    async fn a_saved_idle_timeout_reaches_every_running_clone() {
        let manager = RuntimeManager::new();
        assert_eq!(manager.idle_timeout(), None);

        manager.set_idle_timeout(IDLE_TIMEOUT);
        assert_eq!(manager.idle_timeout(), Some(IDLE_TIMEOUT));

        // The watchdog holds its own clone: a later save must be visible there.
        let watchdog_view = manager.clone();
        manager.set_idle_timeout(Duration::ZERO);
        assert_eq!(watchdog_view.idle_timeout(), Some(Duration::ZERO));

        // 0 disables: a long-idle engine is still not selected.
        let state = ready_engine("automatic1111", RuntimeType::Automatic1111, true)
            .await
            .get_runtime("automatic1111")
            .await
            .unwrap();
        assert!(!idle_stop_decision(
            &state,
            Duration::ZERO,
            LONG_IDLE,
            false
        ));

        // 60 and the 1440 ceiling are both carried through unchanged.
        watchdog_view.set_idle_timeout(Duration::from_secs(60 * 60));
        assert_eq!(manager.idle_timeout(), Some(Duration::from_secs(3600)));
        watchdog_view.set_idle_timeout(Duration::from_secs(1440 * 60));
        assert_eq!(manager.idle_timeout(), Some(Duration::from_secs(86_400)));
    }

    /// The idle clock must be reset *before* the start gate is taken.
    ///
    /// That ordering is the whole protection: a start waiting for the gate has
    /// already marked activity, so an idle sweep that acquires the gate next
    /// sees a fresh clock and vetoes. Moving `StartupActivityGuard::acquire()`
    /// after the gate would leave a window where a starting engine looks idle.
    ///
    /// The gate is held by the test, so the real `start_runtime` cannot get past
    /// it: if the mark appears while the gate is still ours, the guard is
    /// provably taken first. The registered runtime has no launcher, so the
    /// attempt ends in a spawn error and nothing is ever launched.
    #[tokio::test]
    async fn start_runtime_marks_activity_before_it_takes_the_start_gate() {
        let manager = RuntimeManager::new();
        manager
            .register_runtime(idle_config("automatic1111", RuntimeType::Automatic1111))
            .await
            .unwrap();
        crate::gpu_guard::set_activity_age_for_test(LONG_IDLE);

        let gate = manager.start_gate.lock().await;
        let starter = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.start_runtime("automatic1111").await })
        };

        // Condition-driven wait (the poll interval is not an assertion): the
        // mark can only appear while the gate is held elsewhere if the guard is
        // acquired before the gate.
        let marked = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if crate::gpu_guard::idle_for() < Duration::from_secs(5) {
                    break true;
                }
                if starter.is_finished() {
                    break false;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the start attempt must reach its guard promptly");
        assert!(
            marked,
            "activity must be marked before start_gate is acquired"
        );
        assert!(
            !starter.is_finished(),
            "the start must still be waiting at the gate"
        );

        // Make the clock stale while the attempt is parked, so the mark seen
        // after it ends can only come from the guard's Drop.
        crate::gpu_guard::set_activity_age_for_test(LONG_IDLE);
        drop(gate);

        let result = starter.await.unwrap();
        assert!(
            result.is_err(),
            "no launcher is configured, so the start must fail"
        );
        assert!(
            manager.child_processes.lock().await.is_empty(),
            "a start without a launcher must not track a child"
        );
        // The guard is released on every exit path, so protection is bounded
        // rather than left pinned to the attempt.
        assert!(
            crate::gpu_guard::idle_for() < Duration::from_secs(5),
            "the guard must mark activity again when the attempt ends"
        );
    }

    /// A busy A1111 can miss the 5s HTTP probe while its port still accepts
    /// connections. That is liveness, not death: restarting it mid-generation
    /// cancels a real job.
    #[tokio::test]
    async fn a_listening_a1111_port_is_alive_when_the_http_probe_blocks() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        assert!(
            a1111_port_answers(&format!("http://{address}")).await,
            "a bound A1111 port must count as alive"
        );
    }
}
