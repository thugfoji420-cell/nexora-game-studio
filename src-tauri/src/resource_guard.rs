//! Resource preflight and idle-engine policy for heavyweight local engines.
//!
//! The A1111 crashes on this machine were Windows *commit* exhaustion while
//! Hunyuan3D and ComfyUI shared the same 16 GB box, not CUDA OOM. Starting an
//! engine therefore has to be a resource decision, not only a user toggle:
//! the caller asks [`preflight`] with the engine's working-set demand and gets
//! a named refusal instead of a process that starves the machine.
//!
//! Nothing here kills processes. A refusal explains the shortfall and lists
//! the engines currently holding memory so the caller can surface safe options.

use std::fmt;
use std::time::Duration;

use serde::Serialize;

pub const MIB: u64 = 1024 * 1024;

/// Measured memory counters, all in MiB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryStatus {
    pub commit_used_mib: u64,
    pub commit_limit_mib: u64,
    pub available_commit_mib: u64,
    pub physical_total_mib: u64,
    pub physical_available_mib: u64,
}

impl MemoryStatus {
    /// Build from raw byte counters (used by tests and the Windows probe).
    pub fn from_bytes(
        commit_used: u64,
        commit_limit: u64,
        physical_total: u64,
        physical_available: u64,
    ) -> Self {
        Self {
            commit_used_mib: commit_used / MIB,
            commit_limit_mib: commit_limit / MIB,
            available_commit_mib: commit_limit.saturating_sub(commit_used) / MIB,
            physical_total_mib: physical_total / MIB,
            physical_available_mib: physical_available / MIB,
        }
    }
}

/// What an engine needs to run a job without starving the rest of the system.
///
/// Commit is the binding constraint on Windows: a process reserves private
/// commit it may never touch, and the limit includes the pagefile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineDemand {
    pub commit_mib: u64,
    pub physical_mib: u64,
}

/// A1111 with an SDXL checkpoint at `--lowvram`: ~15–18 GiB private commit.
pub const A1111_DEMAND: EngineDemand = EngineDemand {
    commit_mib: 18 * 1024,
    physical_mib: 4 * 1024,
};
/// Hunyuan3D observed at 25–36 GiB commit while generating.
pub const HUNYUAN_DEMAND: EngineDemand = EngineDemand {
    commit_mib: 32 * 1024,
    physical_mib: 6 * 1024,
};
/// ComfyUI's stock Wan pipeline, model plus torch runtime.
pub const COMFYUI_DEMAND: EngineDemand = EngineDemand {
    commit_mib: 8 * 1024,
    physical_mib: 2 * 1024,
};

pub fn demand_for(runtime_id: &str) -> Option<EngineDemand> {
    match runtime_id {
        "automatic1111" => Some(A1111_DEMAND),
        "hunyuan3d" => Some(HUNYUAN_DEMAND),
        "comfyui" => Some(COMFYUI_DEMAND),
        _ => None,
    }
}

/// Engines that are started only for a job that needs them, never just because
/// the app opened.
///
/// A1111 belongs here too: it is the default image engine, and the Phase 2A
/// launch measurement showed its model load can consume an entire 16 GB
/// machine's remaining commit. The first image job starts it through the
/// engine healer (or the job-creation readiness wait), which still runs the
/// resource preflight below.
pub fn is_demand_started(runtime_id: &str) -> bool {
    matches!(runtime_id, "automatic1111" | "hunyuan3d" | "comfyui")
}

/// Startup policy: only an engine that is already healthy may stay up at app
/// start; a demand-started engine is never launched during initialization.
pub fn may_start_at_initialization(runtime_id: &str, already_running: bool) -> bool {
    already_running || !is_demand_started(runtime_id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRefusal {
    pub runtime_id: String,
    pub resource: &'static str,
    pub required_mib: u64,
    pub available_mib: u64,
    pub holders: Vec<String>,
}

impl fmt::Display for ResourceRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not enough {} to start {}: needs {} MiB, {} MiB available",
            self.resource, self.runtime_id, self.required_mib, self.available_mib
        )?;
        if self.holders.is_empty() {
            write!(f, "; no engine is currently holding memory")
        } else {
            write!(f, "; currently holding memory: {}", self.holders.join(", "))
        }
    }
}

/// Decide whether `runtime_id` may start. `None` memory status (unsupported
/// platform or a failed probe) allows the start: refusing on missing evidence
/// would make the engine unusable, and the caller still has its own timeouts.
pub fn preflight(
    runtime_id: &str,
    demand: EngineDemand,
    status: Option<MemoryStatus>,
    holders: &[String],
) -> Result<(), ResourceRefusal> {
    let Some(status) = status else {
        return Ok(());
    };
    if status.available_commit_mib < demand.commit_mib {
        return Err(ResourceRefusal {
            runtime_id: runtime_id.to_string(),
            resource: "committed memory",
            required_mib: demand.commit_mib,
            available_mib: status.available_commit_mib,
            holders: holders.to_vec(),
        });
    }
    if status.physical_available_mib < demand.physical_mib {
        return Err(ResourceRefusal {
            runtime_id: runtime_id.to_string(),
            resource: "free physical memory",
            required_mib: demand.physical_mib,
            available_mib: status.physical_available_mib,
            holders: holders.to_vec(),
        });
    }
    Ok(())
}

/// An engine may be stopped only when Nexora started it, it is idle, no job is
/// running, and the user's timeout has actually elapsed. A zero timeout
/// disables idle stopping entirely.
pub fn should_stop_idle(
    started_by_nexora: bool,
    status_ready: bool,
    idle_for: Duration,
    timeout: Duration,
    work_active: bool,
) -> bool {
    started_by_nexora && status_ready && !work_active && !timeout.is_zero() && idle_for >= timeout
}

/// Windows commit/physical counters. `None` when the probe is unavailable.
#[cfg(windows)]
pub fn memory_status() -> Option<MemoryStatus> {
    use winapi::shared::minwindef::TRUE;
    use winapi::um::sysinfoapi::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != TRUE {
        return None;
    }
    let commit_used = status
        .ullTotalPageFile
        .saturating_sub(status.ullAvailPageFile);
    Some(MemoryStatus::from_bytes(
        commit_used,
        status.ullTotalPageFile,
        status.ullTotalPhys,
        status.ullAvailPhys,
    ))
}

#[cfg(not(windows))]
pub fn memory_status() -> Option<MemoryStatus> {
    None
}

/// True when `pid` names a live process. Used so holder reporting never blames
/// a persisted PID whose process has already exited (Windows recycles PIDs).
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    use winapi::shared::minwindef::FALSE;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::{GetExitCodeProcess, OpenProcess};
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;

    /// `STILL_ACTIVE` from the Windows SDK; winapi exposes it per-module and
    /// not in every feature set, so the documented value is used directly.
    const STILL_ACTIVE_CODE: u32 = 259;

    if pid == 0 {
        return false;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if handle.is_null() {
        return false;
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe { CloseHandle(handle) };
    ok != FALSE && code == STILL_ACTIVE_CODE
}

#[cfg(not(windows))]
pub fn process_alive(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(available_commit_mib: u64, available_phys_mib: u64) -> MemoryStatus {
        MemoryStatus {
            commit_used_mib: 10_000,
            commit_limit_mib: 41_000,
            available_commit_mib,
            physical_total_mib: 16_000,
            physical_available_mib: available_phys_mib,
        }
    }

    #[test]
    fn insufficient_commit_refuses_with_engine_and_holder_detail() {
        let refusal = preflight(
            "hunyuan3d",
            HUNYUAN_DEMAND,
            Some(status(20_000, 8_000)),
            &["automatic1111 (pid 42)".to_string()],
        )
        .unwrap_err();
        assert_eq!(refusal.resource, "committed memory");
        assert_eq!(refusal.required_mib, 32 * 1024);
        assert!(refusal.to_string().contains("automatic1111 (pid 42)"));
    }

    #[test]
    fn sufficient_resources_allow_the_start() {
        assert!(
            preflight(
                "automatic1111",
                A1111_DEMAND,
                Some(status(28_000, 8_000)),
                &[]
            )
            .is_ok()
        );
    }

    #[test]
    fn physical_shortfall_is_reported_when_commit_is_fine() {
        let refusal =
            preflight("comfyui", COMFYUI_DEMAND, Some(status(30_000, 512)), &[]).unwrap_err();
        assert_eq!(refusal.resource, "free physical memory");
    }

    #[test]
    fn missing_measurement_does_not_block_engine_start() {
        assert!(preflight("automatic1111", A1111_DEMAND, None, &[]).is_ok());
    }

    #[test]
    fn idle_stop_requires_ownership_no_work_and_elapsed_timeout() {
        let timeout = Duration::from_secs(600);
        assert!(should_stop_idle(
            true,
            true,
            Duration::from_secs(601),
            timeout,
            false
        ));
        // A running job always wins.
        assert!(!should_stop_idle(
            true,
            true,
            Duration::from_secs(601),
            timeout,
            true
        ));
        // Never stop what Nexora did not start.
        assert!(!should_stop_idle(
            false,
            true,
            Duration::from_secs(601),
            timeout,
            false
        ));
        // A zero timeout disables the policy.
        assert!(!should_stop_idle(
            true,
            true,
            Duration::from_secs(99_999),
            Duration::ZERO,
            false
        ));
    }

    #[test]
    fn every_heavy_engine_is_demand_started() {
        assert!(is_demand_started("hunyuan3d"));
        assert!(is_demand_started("comfyui"));
        // A1111 no longer reserves its ~18 GiB at app start: a job starts it.
        assert!(is_demand_started("automatic1111"));
        assert!(!is_demand_started("blender"));
    }

    #[test]
    fn initialization_never_launches_demand_engines() {
        assert!(!may_start_at_initialization("comfyui", false));
        assert!(!may_start_at_initialization("hunyuan3d", false));
        assert!(!may_start_at_initialization("automatic1111", false));
        // Already running (manual start) is adopted, not duplicated.
        assert!(may_start_at_initialization("comfyui", true));
        assert!(may_start_at_initialization("automatic1111", true));
    }

    #[test]
    fn live_process_probe_distinguishes_running_from_recycled_pids() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0));
    }
}
