use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::Emitter;
use tokio::sync::Mutex as AsyncMutex;

use crate::resource_guard;
use crate::runtime_manager::{RuntimeManager, RuntimeStatus};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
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
    /// demand-started ones it deliberately left IDLE. Progress and "can the
    /// studio open?" are answered from this, never from a fake readiness.
    pub settled_count: usize,
    pub total_count: usize,
    /// The sequential initialization pass has finished. This is *application
    /// startup* completion, deliberately independent of any engine's readiness.
    pub startup_complete: bool,
    /// Monotonic status revision. Events are emitted from concurrent tasks, so
    /// clients keep the highest revision and drop late duplicates.
    pub sequence: u64,
}

#[derive(Clone)]
pub struct ProviderOrchestrator {
    runtime_manager: Arc<RuntimeManager>,
    app_handle: Option<tauri::AppHandle>,
    startup_order: Vec<String>,
    provider_states: Arc<AsyncMutex<HashMap<String, ProviderState>>>,
    provider_errors: Arc<AsyncMutex<HashMap<String, String>>>,
    provider_health_counts: Arc<AsyncMutex<HashMap<String, u32>>>,
    is_initialized: Arc<AsyncMutex<bool>>,
    initialization_complete: Arc<AtomicBool>,
    sequence: Arc<AtomicU64>,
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
            provider_states: Arc::new(AsyncMutex::new(HashMap::new())),
            provider_errors: Arc::new(AsyncMutex::new(HashMap::new())),
            provider_health_counts: Arc::new(AsyncMutex::new(HashMap::new())),
            is_initialized: Arc::new(AsyncMutex::new(false)),
            initialization_complete: Arc::new(AtomicBool::new(false)),
            sequence: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn set_app_handle(&mut self, handle: tauri::AppHandle) {
        self.app_handle = Some(handle);
    }

    pub fn set_startup_order(&mut self, order: Vec<String>) {
        self.startup_order = order;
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
        let states = self.provider_states.clone();
        let errors = self.provider_errors.clone();
        let health_counts = self.provider_health_counts.clone();
        let startup_order = self.startup_order.clone();
        let app_handle = self.app_handle.clone();
        // Taken before the spawned task runs, so the revision and the state it
        // describes belong together even if several updates race.
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let startup_complete = self.initialization_complete.load(Ordering::SeqCst);

        tokio::spawn(async move {
            let states = states.lock().await.clone();
            let errors = errors.lock().await.clone();
            let health_counts = health_counts.lock().await.clone();

            let status = build_status(
                &startup_order,
                &states,
                &errors,
                &health_counts,
                sequence,
                startup_complete,
            );

            if let Some(handle) = app_handle {
                let _ = handle.emit("orchestrator://progress", status);
            }
        });
    }

    pub async fn initialize_sequential(&self) -> Result<(), String> {
        let mut is_initialized = self.is_initialized.lock().await;
        if *is_initialized {
            return Ok(());
        }
        *is_initialized = true;
        drop(is_initialized);

        self.emit_log(
            "info",
            "system",
            "Starting sequential provider initialization",
        );
        self.emit_event(
            "orchestrator://started",
            serde_json::json!({
                "startupOrder": self.startup_order,
            }),
        );

        for provider_id in &self.startup_order {
            self.initialize_provider(provider_id).await;
        }

        // The pass is over: application startup is complete even though engines
        // may still be STARTING (they continue in the background) and the
        // demand-started ones are intentionally IDLE.
        self.initialization_complete.store(true, Ordering::SeqCst);

        let states = self.provider_states.lock().await;
        let ready_count = states
            .values()
            .filter(|s| matches!(s, ProviderState::Ready | ProviderState::Degraded))
            .count();

        self.emit_log(
            "info",
            "system",
            &format!(
                "Provider initialization completed: {}/{} ready",
                ready_count,
                self.startup_order.len()
            ),
        );

        drop(states);
        self.emit_progress();
        self.emit_event(
            "orchestrator://completed",
            serde_json::json!({
                "readyCount": ready_count,
                "totalCount": self.startup_order.len(),
            }),
        );

        Ok(())
    }

    async fn initialize_provider(&self, provider_id: &str) {
        let display_name = get_display_name(provider_id);

        self.emit_log(
            "info",
            provider_id,
            &format!("Initializing {}", display_name),
        );
        self.set_provider_state(provider_id, ProviderState::Queued)
            .await;
        self.emit_progress();

        // Check if already running
        self.emit_log(
            "info",
            provider_id,
            &format!("Checking if {} is already running", display_name),
        );
        self.set_provider_state(provider_id, ProviderState::HealthChecking)
            .await;
        self.emit_progress();

        let health = self
            .runtime_manager
            .check_health(provider_id)
            .await
            .unwrap_or(RuntimeStatus::Failed);

        if health == RuntimeStatus::Ready {
            self.emit_log(
                "info",
                provider_id,
                &format!("{} is already running", display_name),
            );
            self.set_provider_state(provider_id, ProviderState::Ready)
                .await;
            self.emit_progress();
            return;
        }

        // Heavyweight engines are job-demand only. Checking health above still
        // adopts an engine that was already running (manual start or a job), but
        // opening the app must not launch Hunyuan3D/ComfyUI: the preflight that
        // would otherwise run here is a guard against starting them, not a
        // reason to try. Their jobs start them through the engine healer.
        if !resource_guard::may_start_at_initialization(provider_id, false) {
            self.emit_log(
                "info",
                provider_id,
                &format!("{} starts on demand; skipping startup launch", display_name),
            );
            self.set_provider_state(provider_id, ProviderState::Idle)
                .await;
            self.emit_progress();
            return;
        }

        // Start the provider
        self.emit_log("info", provider_id, &format!("Starting {}", display_name));
        self.set_provider_state(provider_id, ProviderState::Starting)
            .await;
        self.emit_progress();

        let start_result = self.runtime_manager.start_runtime(provider_id).await;

        if let Err(start_error) = start_result {
            let error = start_error.to_string();
            self.emit_log(
                "error",
                provider_id,
                &format!("Failed to start {}: {}", display_name, error),
            );
            self.set_provider_error(provider_id, error).await;
            self.set_provider_state(provider_id, ProviderState::Failed)
                .await;
            self.emit_progress();
            return;
        }

        // Wait for ready with health checks
        self.emit_log(
            "info",
            provider_id,
            &format!("Waiting for {} to become ready", display_name),
        );
        self.set_provider_state(provider_id, ProviderState::Initializing)
            .await;
        self.emit_progress();

        let timeout = Duration::from_secs(180);
        let poll_interval = Duration::from_secs(2);
        let start_time = Instant::now();
        let mut poll_count = 0;

        while start_time.elapsed() < timeout {
            tokio::time::sleep(poll_interval).await;
            poll_count += 1;

            self.increment_health_count(provider_id).await;
            self.emit_log(
                "info",
                provider_id,
                &format!(
                    "Health check {}/{} ({}s elapsed)",
                    poll_count,
                    timeout.as_secs() / poll_interval.as_secs(),
                    start_time.elapsed().as_secs()
                ),
            );
            self.emit_progress();

            let health = self
                .runtime_manager
                .check_health(provider_id)
                .await
                .unwrap_or(RuntimeStatus::Failed);

            if health == RuntimeStatus::Ready {
                self.emit_log("info", provider_id, &format!("{} is ready", display_name));
                self.set_provider_state(provider_id, ProviderState::Ready)
                    .await;
                self.emit_progress();
                return;
            }
        }

        // Timeout
        let error = format!(
            "Timeout waiting for {} to become ready (180s)",
            display_name
        );
        self.emit_log("error", provider_id, &error);
        self.set_provider_error(provider_id, error).await;
        self.set_provider_state(provider_id, ProviderState::Failed)
            .await;
        self.emit_progress();
    }

    async fn set_provider_state(&self, provider_id: &str, state: ProviderState) {
        let mut states = self.provider_states.lock().await;
        states.insert(provider_id.to_string(), state);
        self.emit_state_change(provider_id, state);
    }

    async fn set_provider_error(&self, provider_id: &str, error: String) {
        let mut errors = self.provider_errors.lock().await;
        errors.insert(provider_id.to_string(), error);
    }

    async fn increment_health_count(&self, provider_id: &str) {
        let mut counts = self.provider_health_counts.lock().await;
        let count = counts.entry(provider_id.to_string()).or_insert(0);
        *count += 1;
    }

    pub async fn get_status(&self) -> OrchestratorStatus {
        let states = self.provider_states.lock().await.clone();
        let errors = self.provider_errors.lock().await.clone();
        let health_counts = self.provider_health_counts.lock().await.clone();

        build_status(
            &self.startup_order,
            &states,
            &errors,
            &health_counts,
            self.sequence.load(Ordering::SeqCst),
            self.initialization_complete.load(Ordering::SeqCst),
        )
    }

    pub async fn shutdown_all(&self) -> Result<(), String> {
        self.emit_log("info", "system", "Shutting down all providers");

        for provider_id in self.startup_order.iter().rev() {
            let display_name = get_display_name(provider_id);
            self.emit_log("info", provider_id, &format!("Stopping {}", display_name));
            self.set_provider_state(provider_id, ProviderState::Stopping)
                .await;

            let _ = self.runtime_manager.stop_runtime(provider_id).await;
            self.set_provider_state(provider_id, ProviderState::Stopped)
                .await;
        }

        self.emit_log("info", "system", "All providers stopped");
        Ok(())
    }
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

/// Build a status snapshot. Shared by the command read and the progress event
/// so both always agree on counts, the current engine and completion.
fn build_status(
    startup_order: &[String],
    states: &HashMap<String, ProviderState>,
    errors: &HashMap<String, String>,
    health_counts: &HashMap<String, u32>,
    sequence: u64,
    startup_complete: bool,
) -> OrchestratorStatus {
    let providers: Vec<ProviderInfo> = startup_order
        .iter()
        .map(|id| {
            let state = states.get(id).copied().unwrap_or(ProviderState::Idle);
            ProviderInfo {
                provider_id: id.clone(),
                display_name: get_display_name(id),
                state,
                error: errors.get(id).cloned(),
                started_at: None,
                ready_at: None,
                health_check_count: health_counts.get(id).copied().unwrap_or(0),
            }
        })
        .collect();

    let completed_count = providers
        .iter()
        .filter(|p| matches!(p.state, ProviderState::Ready | ProviderState::Degraded))
        .count();
    let settled_count = providers.iter().filter(|p| is_settled(p.state)).count();
    let current_provider = providers
        .iter()
        .find(|p| {
            matches!(
                p.state,
                ProviderState::Starting
                    | ProviderState::Initializing
                    | ProviderState::HealthChecking
            )
        })
        .map(|p| p.provider_id.clone());

    let any_in_progress = providers.iter().any(|p| is_in_progress(p.state));
    let state = if any_in_progress {
        ProviderState::Starting
    } else if startup_complete || settled_count == startup_order.len() {
        ProviderState::Ready
    } else {
        ProviderState::Idle
    };

    OrchestratorStatus {
        state,
        current_provider,
        providers,
        startup_order: startup_order.to_vec(),
        completed_count,
        settled_count,
        total_count: startup_order.len(),
        startup_complete,
        sequence,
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

    fn states(entries: &[(&str, ProviderState)]) -> HashMap<String, ProviderState> {
        entries
            .iter()
            .map(|(id, state)| (id.to_string(), *state))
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

    #[test]
    fn every_engine_ready_is_a_complete_startup() {
        let status = build_status(
            &order(),
            &states(&[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Ready),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Ready),
            ]),
            &HashMap::new(),
            &HashMap::new(),
            3,
            true,
        );
        assert!(status.startup_complete);
        assert_eq!((status.completed_count, status.settled_count), (4, 4));
        assert_eq!(status.sequence, 3);
        assert_eq!(status.state, ProviderState::Ready);
    }

    #[test]
    fn a_demand_started_idle_engine_is_settled_but_not_ready() {
        // The regression behind the 75% stall: Hunyuan3D stays IDLE because the
        // initialization pass must not launch it, and that must count as done.
        let status = build_status(
            &order(),
            &states(&[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Idle),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Ready),
            ]),
            &HashMap::new(),
            &HashMap::new(),
            1,
            true,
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
        let running = build_status(
            &order(),
            &states(&[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::HealthChecking),
                ("blender", ProviderState::Queued),
                ("comfyui", ProviderState::Idle),
            ]),
            &HashMap::new(),
            &HashMap::new(),
            4,
            false,
        );
        assert!(!running.startup_complete);
        assert_eq!(running.settled_count, 2);
        assert_eq!(running.current_provider.as_deref(), Some("hunyuan3d"));
        assert_eq!(running.state, ProviderState::Starting);

        // Once the pass ends, an engine still starting continues in the
        // background and the studio may open.
        let finished = build_status(
            &order(),
            &states(&[
                ("automatic1111", ProviderState::Ready),
                ("hunyuan3d", ProviderState::Starting),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Idle),
            ]),
            &HashMap::new(),
            &HashMap::new(),
            9,
            true,
        );
        assert!(finished.startup_complete);
        assert_eq!(finished.sequence, 9);
    }

    #[test]
    fn a_genuine_failure_is_settled_and_keeps_its_error() {
        let errors = HashMap::from([("automatic1111".to_string(), "port in use".to_string())]);
        let status = build_status(
            &order(),
            &states(&[
                ("automatic1111", ProviderState::Failed),
                ("hunyuan3d", ProviderState::Idle),
                ("blender", ProviderState::Ready),
                ("comfyui", ProviderState::Idle),
            ]),
            &errors,
            &HashMap::new(),
            5,
            true,
        );
        assert_eq!(status.settled_count, 4);
        // Only Blender is genuinely serving; a failed and two idle engines are
        // settled but never counted as ready.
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
            &HashMap::new(),
            &HashMap::new(),
            0,
            false,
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
}
