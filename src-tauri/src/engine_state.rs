//! One canonical interpretation of an engine's lifecycle state.
//!
//! The Providers page, the watchdog and autopilot all need to answer "what is
//! this engine doing?" and they used to answer it differently: a resident
//! `RuntimeStatus::Unavailable` read as "Offline" even when the engine was an
//! installed demand-started engine that simply is not running, and Blender's
//! `blender --version` probe was presented as if Blender were a resident
//! service. Both made a healthy studio look broken.
//!
//! The distinction this module enforces:
//!
//! * **Ready** — the service is answering its health endpoint right now.
//! * **Idle** — installed and available, but not running. For a demand-started
//!   engine the next job starts it; for a task-launched executable (Blender)
//!   every task launches it. Idle is not Offline and not Failed.
//! * **Starting** — an initialization is genuinely in progress.
//! * **Busy** — serving, with a job that names this engine in flight.
//! * **Degraded** — partially functional.
//! * **Failed** — an attempted start or operation actually failed.
//! * **Offline** — not installed, not configured, or unreachable, with a
//!   reason that distinguishes those cases.
//!
//! Ownership is preserved separately ([`EngineStatusView::owned`] and
//! [`EngineStatusView::external`]) so a service that was already running when
//! Nexora opened is never described as something Nexora started.

use serde::{Deserialize, Serialize};

use crate::resource_guard;
use crate::runtime_manager::{RuntimeKind, RuntimeState, RuntimeStatus};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineLifecycleState {
    Ready,
    Idle,
    Starting,
    Busy,
    Degraded,
    Failed,
    Offline,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatusView {
    pub runtime_id: String,
    pub display_name: String,
    pub state: EngineLifecycleState,
    /// Nexora spawned this process and is tracking it.
    pub owned: bool,
    /// A service that was already running when Nexora looked (never adopted as
    /// a child, so it must never be terminated by Nexora).
    pub external: bool,
    /// The engine is started by a job, not when the app opens.
    pub demand_started: bool,
    /// A task-launched executable (Blender), not a resident API service.
    pub on_demand_executable: bool,
    /// A manual start is meaningful and allowed.
    pub can_start: bool,
    pub process_id: Option<u32>,
    pub detail: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineHealthSummary {
    pub ready: usize,
    pub idle: usize,
    pub starting: usize,
    pub busy: usize,
    pub degraded: usize,
    pub failed: usize,
    pub offline: usize,
    pub total: usize,
    /// `healthy` | `starting` | `attention` | `none` — never a binary
    /// online/offline claim: the counts beside it carry the detail.
    pub verdict: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineHealthReport {
    pub engines: Vec<EngineStatusView>,
    pub summary: EngineHealthSummary,
}

/// Installed evidence for a registered runtime: discovery registered a
/// launcher or an install directory.
fn is_installed(runtime: &RuntimeState) -> bool {
    runtime.config.launcher_path.is_some() || runtime.config.install_path.is_some()
}

/// Classify one runtime snapshot. `busy` is derived from the job store, so a
/// serving engine is only reported busy for a job that actually names it.
pub fn classify(runtime: &RuntimeState, busy: bool) -> EngineStatusView {
    let runtime_id = runtime.config.runtime_id.clone();
    let demand_started = resource_guard::is_demand_started(&runtime_id);
    let on_demand_executable = runtime.config.kind == RuntimeKind::OnDemandExecutable;
    let owned = runtime.started_by_nexora;
    let installed = is_installed(runtime);
    // "External" describes a service that is running but was not started by
    // Nexora. An installed engine that is simply not running is idle, and a
    // task-launched executable is not a service at all; neither is external.
    let external = !owned
        && !on_demand_executable
        && matches!(
            runtime.status,
            RuntimeStatus::Ready | RuntimeStatus::Degraded | RuntimeStatus::Starting
        );

    let (state, detail) = match (on_demand_executable, runtime.status) {
        // Blender is launched per task: a passing `--version` probe proves the
        // binary exists, never that a resident service is serving requests.
        (true, RuntimeStatus::Ready) => (
            EngineLifecycleState::Idle,
            "Installed — available for mesh and export tasks".to_string(),
        ),
        (true, RuntimeStatus::Failed) => (
            EngineLifecycleState::Failed,
            "The executable check failed".to_string(),
        ),
        (true, RuntimeStatus::Degraded) => (
            EngineLifecycleState::Degraded,
            "Installed — some task operations may be unavailable".to_string(),
        ),
        (true, _) => (EngineLifecycleState::Offline, "Not installed".to_string()),
        (false, RuntimeStatus::Ready) if busy => (
            EngineLifecycleState::Busy,
            "Serving — a job is running".to_string(),
        ),
        (false, RuntimeStatus::Ready) if owned => {
            (EngineLifecycleState::Ready, "Serving".to_string())
        }
        (false, RuntimeStatus::Ready) => (
            EngineLifecycleState::Ready,
            "Serving — started outside Nexora".to_string(),
        ),
        (false, RuntimeStatus::Starting) => {
            (EngineLifecycleState::Starting, "Starting up".to_string())
        }
        (false, RuntimeStatus::Degraded) => (
            EngineLifecycleState::Degraded,
            "Reachable with a degraded capability set".to_string(),
        ),
        // A real attempted start or a probe of a serving engine failed.
        (false, RuntimeStatus::Failed) => (
            EngineLifecycleState::Failed,
            "The last start attempt failed".to_string(),
        ),
        // Not answering. For an installed demand-started engine that is the
        // normal resting state, not a fault.
        (false, RuntimeStatus::Unavailable) if demand_started && installed => (
            EngineLifecycleState::Idle,
            "Installed — starts with the first job that needs it".to_string(),
        ),
        (false, RuntimeStatus::Unavailable) => (
            EngineLifecycleState::Offline,
            "Not reachable — the service is not answering".to_string(),
        ),
        (false, RuntimeStatus::Stopped) if demand_started || installed => (
            EngineLifecycleState::Idle,
            "Installed — starts with the next job".to_string(),
        ),
        (false, RuntimeStatus::Stopped) => (EngineLifecycleState::Offline, "Stopped".to_string()),
        (false, RuntimeStatus::NotConfigured) => {
            (EngineLifecycleState::Offline, "Not configured".to_string())
        }
        (false, RuntimeStatus::NotInstalled) => {
            (EngineLifecycleState::Offline, "Not installed".to_string())
        }
    };

    let can_start = !on_demand_executable
        && installed
        && matches!(
            runtime.status,
            RuntimeStatus::Unavailable | RuntimeStatus::Stopped | RuntimeStatus::Failed
        );

    EngineStatusView {
        runtime_id,
        display_name: runtime.config.display_name.clone(),
        state,
        owned,
        external,
        demand_started,
        on_demand_executable,
        can_start,
        process_id: runtime.process_id,
        detail,
        // An idle engine's last probe error ("connection refused") describes the
        // normal resting state, not a fault: showing it would make an available
        // on-demand engine look broken.
        error: if state == EngineLifecycleState::Idle {
            None
        } else {
            runtime.error.clone()
        },
    }
}

/// Counts + verdict across every registered engine.
///
/// Nothing is hardcoded per provider: an engine that is installed and idle is
/// counted as idle, and only a genuine failure produces `attention`.
pub fn summarize(engines: &[EngineStatusView]) -> EngineHealthSummary {
    let mut summary = EngineHealthSummary {
        ready: 0,
        idle: 0,
        starting: 0,
        busy: 0,
        degraded: 0,
        failed: 0,
        offline: 0,
        total: engines.len(),
        verdict: String::new(),
    };
    for engine in engines {
        match engine.state {
            EngineLifecycleState::Ready => summary.ready += 1,
            EngineLifecycleState::Idle => summary.idle += 1,
            EngineLifecycleState::Starting => summary.starting += 1,
            EngineLifecycleState::Busy => summary.busy += 1,
            EngineLifecycleState::Degraded => summary.degraded += 1,
            EngineLifecycleState::Failed => summary.failed += 1,
            EngineLifecycleState::Offline => summary.offline += 1,
        }
    }
    summary.verdict = if summary.total == 0 {
        "none"
    } else if summary.failed > 0 || summary.degraded > 0 {
        "attention"
    } else if summary.starting > 0 {
        "starting"
    } else if summary.offline > 0 && summary.ready + summary.busy + summary.idle == 0 {
        "attention"
    } else {
        "healthy"
    }
    .to_string();
    summary
}

/// Startup order first (the user's mental model), then anything else.
fn order_key(runtime_id: &str) -> u8 {
    match runtime_id {
        "automatic1111" => 0,
        "hunyuan3d" => 1,
        "comfyui" => 2,
        "blender" => 3,
        _ => 4,
    }
}

/// Build the full report. `busy_engine_ids` are runtime ids derived from the
/// job store's active leases, never from a global activity flag.
pub fn report(runtimes: &[RuntimeState], busy_engine_ids: &[String]) -> EngineHealthReport {
    let mut engines: Vec<EngineStatusView> = runtimes
        .iter()
        .map(|runtime| {
            classify(
                runtime,
                busy_engine_ids
                    .iter()
                    .any(|id| id == &runtime.config.runtime_id),
            )
        })
        .collect();
    engines.sort_by(|a, b| {
        order_key(&a.runtime_id)
            .cmp(&order_key(&b.runtime_id))
            .then_with(|| a.runtime_id.cmp(&b.runtime_id))
    });
    let summary = summarize(&engines);
    EngineHealthReport { engines, summary }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_manager::{RuntimeConfig, RuntimeState, RuntimeType};

    fn runtime(
        id: &str,
        runtime_type: RuntimeType,
        kind: RuntimeKind,
        status: RuntimeStatus,
        owned: bool,
    ) -> RuntimeState {
        let mut state = RuntimeState::new(RuntimeConfig {
            runtime_id: id.to_string(),
            display_name: id.to_string(),
            runtime_type,
            kind,
            launcher_path: Some(format!("C:/AI/{id}/launch.exe")),
            ..Default::default()
        });
        state.status = status;
        state.started_by_nexora = owned;
        state.process_id = owned.then_some(4242);
        state
    }

    fn demand(id: &str, status: RuntimeStatus, owned: bool) -> RuntimeState {
        runtime(
            id,
            RuntimeType::Automatic1111,
            RuntimeKind::LongRunningService,
            status,
            owned,
        )
    }

    #[test]
    fn a_serving_engine_is_ready_and_busy_only_with_a_matching_job() {
        let state = demand("automatic1111", RuntimeStatus::Ready, false);
        let ready = classify(&state, false);
        assert_eq!(ready.state, EngineLifecycleState::Ready);
        assert!(ready.external);
        assert!(!ready.owned);
        assert!(ready.detail.contains("outside Nexora"));

        let busy = classify(&state, true);
        assert_eq!(busy.state, EngineLifecycleState::Busy);
    }

    #[test]
    fn an_installed_idle_demand_engine_is_idle_not_offline() {
        for status in [
            RuntimeStatus::Unavailable,
            RuntimeStatus::Stopped,
            RuntimeStatus::NotConfigured,
        ] {
            // NotConfigured is only idle for a runtime that is still installed;
            // give it a launcher (the helper already does).
            let engine = if status == RuntimeStatus::NotConfigured {
                demand("hunyuan3d", RuntimeStatus::Stopped, false)
            } else {
                demand("hunyuan3d", status, false)
            };
            let view = classify(&engine, false);
            assert_eq!(
                view.state,
                EngineLifecycleState::Idle,
                "status {status:?} must read as idle, not offline"
            );
        }
    }

    #[test]
    fn an_idle_engine_is_not_labelled_an_external_service() {
        // Installed, not running: available on demand, but no external process
        // exists to point at.
        let idle = classify(
            &demand("hunyuan3d", RuntimeStatus::Unavailable, false),
            false,
        );
        assert!(!idle.owned);
        assert!(
            !idle.external,
            "an engine that is not running must not be described as external"
        );
        assert!(!idle.on_demand_executable);

        // A service Nexora did not start, but which is answering, is external.
        let serving = classify(&demand("automatic1111", RuntimeStatus::Ready, false), false);
        assert!(serving.external);
        // ...and one Nexora spawned is owned, never external.
        let owned = classify(&demand("automatic1111", RuntimeStatus::Ready, true), false);
        assert!(owned.owned);
        assert!(!owned.external);
        // Blender is a task-launched executable, not a resident service.
        let blender = classify(
            &runtime(
                "blender",
                RuntimeType::Blender,
                RuntimeKind::OnDemandExecutable,
                RuntimeStatus::Ready,
                false,
            ),
            false,
        );
        assert!(!blender.external);
    }

    #[test]
    fn an_idle_engine_does_not_report_its_expected_probe_failure() {
        let mut state = demand("hunyuan3d", RuntimeStatus::Unavailable, false);
        state.error = Some("health check failed: connection refused".to_string());
        let view = classify(&state, false);
        assert_eq!(view.state, EngineLifecycleState::Idle);
        assert!(
            view.error.is_none(),
            "a not-running demand engine must not show a probe failure"
        );

        // A real failure keeps its error.
        let mut failed = demand("automatic1111", RuntimeStatus::Failed, true);
        failed.error = Some("startup timed out".to_string());
        assert_eq!(
            classify(&failed, false).error.as_deref(),
            Some("startup timed out")
        );
    }

    #[test]
    fn a_missing_install_still_reads_as_offline() {
        let mut state = demand("hunyuan3d", RuntimeStatus::Unavailable, false);
        state.config.launcher_path = None;
        state.config.install_path = None;
        assert_eq!(classify(&state, false).state, EngineLifecycleState::Offline);
    }

    #[test]
    fn a_failed_start_is_failed_and_startable() {
        let view = classify(&demand("automatic1111", RuntimeStatus::Failed, true), false);
        assert_eq!(view.state, EngineLifecycleState::Failed);
        assert!(view.can_start);
    }

    #[test]
    fn a_start_in_progress_is_starting_never_ready() {
        let view = classify(&demand("comfyui", RuntimeStatus::Starting, true), false);
        assert_eq!(view.state, EngineLifecycleState::Starting);
        assert!(!view.can_start);
    }

    #[test]
    fn blender_is_available_for_tasks_not_a_resident_ready_service() {
        let view = classify(
            &runtime(
                "blender",
                RuntimeType::Blender,
                RuntimeKind::OnDemandExecutable,
                RuntimeStatus::Ready,
                false,
            ),
            false,
        );
        assert_eq!(view.state, EngineLifecycleState::Idle);
        assert!(view.on_demand_executable);
        assert!(!view.can_start, "Blender starts per task, not via the API");
        assert!(view.detail.contains("available for"));

        let missing = runtime(
            "blender",
            RuntimeType::Blender,
            RuntimeKind::OnDemandExecutable,
            RuntimeStatus::NotConfigured,
            false,
        );
        assert_eq!(
            classify(&missing, false).state,
            EngineLifecycleState::Offline
        );
    }

    #[test]
    fn summary_counts_every_state_and_never_hides_an_idle_engine() {
        let engines = vec![
            classify(&demand("automatic1111", RuntimeStatus::Ready, false), false),
            classify(
                &demand("hunyuan3d", RuntimeStatus::Unavailable, false),
                false,
            ),
            classify(&demand("comfyui", RuntimeStatus::Ready, true), false),
            classify(
                &runtime(
                    "blender",
                    RuntimeType::Blender,
                    RuntimeKind::OnDemandExecutable,
                    RuntimeStatus::Ready,
                    false,
                ),
                false,
            ),
        ];
        let summary = summarize(&engines);
        assert_eq!(summary.total, 4);
        assert_eq!(summary.ready, 2);
        assert_eq!(summary.idle, 2);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.verdict, "healthy");
    }

    #[test]
    fn a_genuine_failure_wins_the_verdict_even_when_others_are_idle() {
        let engines = vec![
            classify(
                &demand("automatic1111", RuntimeStatus::Unavailable, false),
                false,
            ),
            classify(&demand("hunyuan3d", RuntimeStatus::Failed, true), false),
        ];
        let summary = summarize(&engines);
        assert_eq!((summary.failed, summary.idle), (1, 1));
        assert_eq!(summary.verdict, "attention");
    }

    #[test]
    fn nothing_installed_is_not_a_healthy_studio() {
        let summary = summarize(&[]);
        assert_eq!(summary.total, 0);
        assert_eq!(summary.verdict, "none");
    }

    #[test]
    fn report_orders_providers_like_the_startup_sequence() {
        let report = report(
            &[
                runtime(
                    "blender",
                    RuntimeType::Blender,
                    RuntimeKind::OnDemandExecutable,
                    RuntimeStatus::Ready,
                    false,
                ),
                demand("comfyui", RuntimeStatus::Ready, true),
                demand("automatic1111", RuntimeStatus::Ready, false),
            ],
            &["comfyui".to_string()],
        );
        let ids: Vec<&str> = report
            .engines
            .iter()
            .map(|e| e.runtime_id.as_str())
            .collect();
        assert_eq!(ids, vec!["automatic1111", "comfyui", "blender"]);
        assert_eq!(report.engines[1].state, EngineLifecycleState::Busy);
        assert_eq!(report.summary.busy, 1);
    }
}
