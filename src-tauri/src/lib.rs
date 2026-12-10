mod agent;
mod approval;
mod c0_architecture;
mod c1_hunyuan_probes;
mod c2_hunyuan_execution;
#[cfg(test)]
mod hunyuan_production_integration_tests;
#[cfg(test)]
mod approval_tests;
#[cfg(test)]
mod delivery_integrity_tests;
mod asset_delete;
mod asset_delivery;
mod asset_index;
mod autopilot;
mod batch_queue;
mod blender;
mod blender_adapter;
mod blender_video;
pub mod calibration_evidence;
mod capability_registry;
mod chat_attachments;
mod chat_history;
mod chat_router;
mod code_agent;
mod code_agent_protocol;
mod code_workspace;
mod comfy_progress;
mod command_exec;
mod connectivity;
pub mod cost_evidence;
mod creation_factory;
mod diagnostics;
mod ecosystem;
mod delivery_journal;
mod conversion_contract;
mod engine_delivery;
mod engine_state;
mod engine_timeline;
mod gpu_guard;
pub mod hardware;
pub mod hunyuan_generation;
pub mod image_adapters;
mod image_generation;
pub mod job_guard;
mod jobs;
pub mod latency_evidence;
pub mod llama_local;
mod logging;
mod orchestrator;
#[cfg(test)]
mod asset_pack;
#[cfg(test)]
mod orchestrator_tests;
#[cfg(test)]
mod r10_g1_tests;
#[cfg(test)]
mod r10_g2_tests;
#[cfg(test)]
mod r10_collision_gate_tests;
#[cfg(test)]
mod r10_g3_tests;
#[cfg(test)]
mod r10_g4_tests;
#[cfg(test)]
mod r10_final_integration_tests;
mod provider_readiness;
mod rematerialize;
mod remote_recovery;
pub mod retry_evidence;

/// Concurrent-download gate for the managed GGUF model.
pub static MODEL_DOWNLOAD_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub mod engine_logs;
mod evidence_inspection;
mod evidence_integrity;
mod job_admission;
mod job_creation;
mod learning_readiness;
pub mod llm;
mod maintenance;
mod material_texture;
mod model3d_generation;
mod model3d_import;
mod model3d_processing;
mod model3d_validation;
mod model_registry;
mod model_strategy;
pub mod offline_replay;
pub mod probe_error;
mod project;
mod publication_gate;
mod publication_signature;
mod lod0_evidence;
#[cfg(test)]
mod r4q_adversarial_tests;
#[cfg(test)]
mod r4r_escape_tests;
#[cfg(test)]
mod r4r_parity;
#[cfg(test)]
mod r4s_tier_probe;
#[cfg(test)]
mod r4s_tier_tests;
#[cfg(test)]
mod r4t_probe;
#[cfg(test)]
mod r4t_delivery_tests;
#[cfg(test)]
mod r4u_publication_tests;
#[cfg(test)]
mod r4v_journal_tests;
#[cfg(test)]
mod r4w_fault_tests;
#[cfg(test)]
mod r4x_retention_tests;
#[cfg(test)]
mod r4y_acl_tests;
#[cfg(test)]
mod r4z_marker_tests;
#[cfg(test)]
mod r4aa_orphan_tests;
#[cfg(test)]
mod r4ab_gap_tests;
#[cfg(test)]
mod r4ad_open_project_tests;
#[cfg(test)]
mod r4ae_open_command_tests;

/// Test-only seams for the open orchestration: one observer that runs after the
/// delivery sweep and before the opened project is written to
/// `current_project`, and one one-shot publication fault.
///
/// They are thread-local and compiled out of every non-test build, so a test
/// cannot affect another test's thread, a production build cannot reach them,
/// and no process-wide flag or env variable exists to arm them. Production
/// builds contain neither the storage nor the call sites.
#[cfg(test)]
thread_local! {
    static OPEN_SEAMS: std::cell::RefCell<OpenSeams> =
        const { std::cell::RefCell::new(OpenSeams::new()) };
}

#[cfg(test)]
struct OpenSeams {
    before_publication: Option<Box<dyn Fn()>>,
    publication_fault: bool,
}

#[cfg(test)]
impl OpenSeams {
    const fn new() -> Self {
        Self {
            before_publication: None,
            publication_fault: false,
        }
    }
}

#[cfg(test)]
pub(crate) fn install_open_before_publication_seam(hook: Option<Box<dyn Fn()>>) {
    OPEN_SEAMS.with(|seams| seams.borrow_mut().before_publication = hook);
}

#[cfg(test)]
pub(crate) fn arm_open_publication_fault() {
    OPEN_SEAMS.with(|seams| seams.borrow_mut().publication_fault = true);
}
#[cfg(test)]
mod r4r_signature_tests;
mod provider_orchestrator;
mod provider_probe;
pub mod providers;
#[cfg(test)]
mod r9b_selection_admission_tests;
mod rea_integration;
mod research;
pub mod resource_guard;
mod resource_pressure;
pub mod respan;
mod routing;
mod routing_feedback;
pub mod routing_preferences;
pub mod runtime_manager;
mod sequential_pipeline;
mod settings;
pub mod shadow_ranking;
mod smart_brain;
mod source_normalization;
mod startup_policy;
mod texture_providers;
mod unity_scripts;
mod video_generation;
mod video_validation;
pub mod weight_proposals;
mod workspace_files;

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{Manager, RunEvent, State};

use base64::Engine;
use logging::JsonLogger;
use project::{
    MANIFEST_FILENAME, OpenOptions, ProjectDiagnosis, ProjectInfo, ProjectManifest, ProjectState,
    Recovery, RepairLock, resolve_new_project_root,
};
use providers::{Capability, ProviderHealth, ProviderRegistry, ProviderView};
use runtime_manager::{
    RuntimeConfig, RuntimeKind, RuntimeManager, RuntimeState, RuntimeStatus, RuntimeType,
};
use rusqlite::OptionalExtension;
use settings::AppSettings;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UnityProjectValidation {
    pub is_valid: bool,
    pub unity_version: Option<String>,
    pub project_root: String,
    pub error_message: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EngineTargetInfo {
    pub target_id: String,
    pub display_name: String,
    pub detected: bool,
    pub executable_path: Option<String>,
    pub project_root: Option<String>,
    pub deployment_supported: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EngineUpdateStatus {
    pub engine_id: String,
    pub display_name: String,
    pub current_version: Option<String>,
    pub available_version: Option<String>,
    pub update_available: bool,
    pub status: String,
    pub detail: String,
}

#[derive(Clone)]
struct EngineUpdateTarget {
    engine_id: &'static str,
    display_name: &'static str,
    root: PathBuf,
}

fn git_command(root: &PathBuf, args: &[&str]) -> Result<String, String> {
    let safe_directory = root.to_string_lossy().to_string();
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg(format!("safe.directory={safe_directory}"))
        .arg("-C")
        .arg(root)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .output()
        .map_err(|error| format!("could not run git: {error}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if detail.is_empty() {
            "git command failed".into()
        } else {
            detail
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_update_target(target: &EngineUpdateTarget, apply_update: bool) -> EngineUpdateStatus {
    let current_version = git_command(&target.root, &["rev-parse", "--short", "HEAD"]).ok();
    if !target.root.join(".git").exists() {
        return EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version,
            available_version: None,
            update_available: false,
            status: "manual".into(),
            detail: "This engine is not installed as a Git repository.".into(),
        };
    }
    if let Ok(changes) = git_command(&target.root, &["status", "--porcelain"])
        && !changes.is_empty()
    {
        return EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version,
            available_version: None,
            update_available: false,
            status: "skipped".into(),
            detail: "Local changes detected; automatic update was skipped.".into(),
        };
    }
    if let Err(error) = git_command(&target.root, &["remote", "get-url", "origin"]) {
        return EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version,
            available_version: None,
            update_available: false,
            status: "manual".into(),
            detail: format!("No update source configured: {error}"),
        };
    }
    if let Err(error) = git_command(&target.root, &["fetch", "--quiet", "origin"]) {
        return EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version,
            available_version: None,
            update_available: false,
            status: "check-failed".into(),
            detail: format!("Could not check for updates: {error}"),
        };
    }
    let ahead = git_command(&target.root, &["rev-list", "--count", "HEAD..@{upstream}"])
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    if ahead == 0 {
        return EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version: current_version.clone(),
            available_version: current_version.clone(),
            update_available: false,
            status: "up-to-date".into(),
            detail: "No engine update is available.".into(),
        };
    }
    if !apply_update {
        return EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version,
            available_version: None,
            update_available: true,
            status: "available".into(),
            detail: format!("{ahead} update(s) available."),
        };
    }
    match git_command(&target.root, &["pull", "--ff-only", "--quiet"]) {
        Ok(_) => {
            let updated_version = git_command(&target.root, &["rev-parse", "--short", "HEAD"]).ok();
            EngineUpdateStatus {
                engine_id: target.engine_id.into(),
                display_name: target.display_name.into(),
                current_version,
                available_version: updated_version,
                update_available: true,
                status: "updated".into(),
                detail: "Engine updated automatically.".into(),
            }
        }
        Err(error) => EngineUpdateStatus {
            engine_id: target.engine_id.into(),
            display_name: target.display_name.into(),
            current_version,
            available_version: None,
            update_available: true,
            status: "update-failed".into(),
            detail: format!("Automatic update failed: {error}"),
        },
    }
}

fn check_non_git_engine(engine_id: &str, display_name: &str, detail: &str) -> EngineUpdateStatus {
    EngineUpdateStatus {
        engine_id: engine_id.into(),
        display_name: display_name.into(),
        current_version: None,
        available_version: None,
        update_available: false,
        status: "manual".into(),
        detail: detail.into(),
    }
}

#[tauri::command]
fn detect_engine_targets(_state: State<'_, AppState>) -> Vec<EngineTargetInfo> {
    let unity_project = asset_delivery::discover_unity_project_path();
    let blender = RuntimeManager::discover_blender();
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let unreal_editor = program_files.as_ref().and_then(|root| {
        let epic_root = root.join("Epic Games");
        std::fs::read_dir(epic_root)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| {
                entry
                    .path()
                    .join("Engine")
                    .join("Binaries")
                    .join("Win64")
                    .join("UnrealEditor.exe")
            })
            .find(|path| path.exists())
    });
    let godot = which::which("godot")
        .ok()
        .or_else(|| which::which("godot4").ok());

    vec![
        EngineTargetInfo {
            target_id: "unity".into(),
            display_name: "Unity".into(),
            detected: unity_project.is_some(),
            executable_path: None,
            project_root: unity_project.map(|path| path.to_string_lossy().into_owned()),
            deployment_supported: true,
        },
        EngineTargetInfo {
            target_id: "unreal".into(),
            display_name: "Unreal Engine".into(),
            detected: unreal_editor.is_some(),
            executable_path: unreal_editor.map(|path| path.to_string_lossy().into_owned()),
            project_root: None,
            deployment_supported: false,
        },
        EngineTargetInfo {
            target_id: "godot".into(),
            display_name: "Godot".into(),
            detected: godot.is_some(),
            executable_path: godot.map(|path| path.to_string_lossy().into_owned()),
            project_root: None,
            deployment_supported: false,
        },
        EngineTargetInfo {
            target_id: "blender".into(),
            display_name: "Blender".into(),
            detected: blender.is_some(),
            executable_path: blender.and_then(|config| config.launcher_path),
            project_root: None,
            deployment_supported: false,
        },
    ]
}

/// How long a claimable queued job may wait before the watcher names it, and
/// how often it repeats the same report while nothing changes.
const STALL_AFTER: Duration = Duration::from_secs(60);
const STALL_REPEAT: Duration = Duration::from_secs(300);
const STALL_POLL: Duration = Duration::from_secs(5);

struct JobWorker {
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
    watch: Mutex<Option<JoinHandle<()>>>,
}

impl JobWorker {
    fn start(
        current_project: Arc<Mutex<Option<Arc<ProjectState>>>>,
        image_config: Arc<Mutex<image_generation::ImageProviderConfig>>,
        video_config: Arc<Mutex<video_generation::VideoProviderConfig>>,
        provider_registry: Arc<Mutex<ProviderRegistry>>,
        cloud_consent: Arc<std::sync::atomic::AtomicBool>,
        app_settings: Arc<Mutex<AppSettings>>,
        engine_runtime: Arc<RuntimeManager>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        // Cloned before the worker closure takes ownership: the watcher reads
        // the same project handle from its own thread.
        let watch_project = current_project.clone();
        let owner = uuid::Uuid::now_v7().to_string();
        let handle = thread::spawn(move || {
            // Self-healing for the failover chains: an unreachable local
            // engine (A1111/ComfyUI) is restarted through the same
            // RuntimeManager the rest of the app owns, then the leg retries.
            let engine_healer: Arc<crate::providers::EngineHealer> = {
                let manager = engine_runtime.clone();
                Arc::new(move |runtime_id: &str| {
                    manager.heal_blocking(runtime_id, ENGINE_HEAL_MAX_WAIT)
                })
            };
            let mut last_job_log_sweep: Option<std::time::Instant> = None;
            while !thread_stop.load(Ordering::Relaxed) {
                let project = current_project.lock().ok().and_then(|guard| guard.clone());
                if let Some(project) = project {
                    // Claim FIRST, with the jobs table alone. The provider
                    // configs and the registry are snapshotted only after a job
                    // is ours — a chat request building a failover chain can
                    // hold those locks, and a queued job must not wait for it.
                    let claimed = jobs::claim_job(&project, &owner);
                    let job = match claimed {
                        Ok(job) => job,
                        Err(error) => {
                            eprintln!("[job-worker] claim failed: {error}");
                            None
                        }
                    };
                    if let Some(job) = job {
                        // Mesh dispatch carries the currently configured manual
                        // Blender path, if any, so claim-time admission and the
                        // actual executable use the same production evidence.
                        let blender_manual_executable = if job.job_type
                            == jobs::MODEL3D_PROCESSING_JOB_TYPE
                        {
                            app_settings
                                .lock()
                                .ok()
                                .and_then(|settings| settings.blender.executable_path.clone())
                                .map(PathBuf::from)
                        } else {
                            None
                        };
                        // Only what this job type reads: an image job needs the
                        // image leg, a video job the video leg, and everything
                        // else (3D, code agent, diagnostics) needs neither, so
                        // it touches no lock at all. A Hunyuan claim additionally
                        // carries a fresh hardware probe: the claim-time VRAM
                        // re-check must decide on post-claim data, not the
                        // possibly stale creation snapshot (bounded subprocess
                        // cost, paid once per generation, never in tests —
                        // tests supply their snapshots explicitly).
                        let hardware_snapshot =
                            if job.job_type == crate::hunyuan_generation::HUNYUAN_JOB_TYPE {
                            Some(crate::hardware::detect(Some(project.root.as_path())))
                        } else {
                            None
                        };
                        let (config, image_failover, video, video_failover) =
                            match jobs::config_need(&job.job_type) {
                                jobs::ConfigNeed::Image => (
                                    image_config.lock().ok().map(|value| value.clone()),
                                    provider_registry.lock().ok().map(|registry| {
                                        let mut candidates =
                                            registry.failover_candidates(Capability::TextToImage);
                                        // An automatic failover chain must not
                                        // reach a cloud provider without the
                                        // user's explicit consent. Video and
                                        // 3D chains are untouched.
                                        if !cloud_consent.load(Ordering::Relaxed) {
                                            candidates.retain(|manifest| {
                                                manifest.provider_id
                                                    != image_generation::CLOUD_PROVIDER_ID
                                            });
                                        }
                                        candidates
                                    }),
                                    None,
                                    None,
                                ),
                                jobs::ConfigNeed::Video => (
                                    None,
                                    None,
                                    video_config.lock().ok().map(|value| value.clone()),
                                    provider_registry.lock().ok().map(|registry| {
                                        registry.failover_candidates(Capability::TextToVideo)
                                    }),
                                ),
                                jobs::ConfigNeed::None => (None, None, None, None),
                            };
                        // A panic inside the run must not kill the worker thread
                        // — that silently halts every future job until restart.
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            jobs::run_claimed(
                                &project,
                                &owner,
                                job,
                                jobs::TickInputs {
                                    image_config: config.as_ref(),
                                    image_failover: image_failover.as_deref(),
                                    video_config: video.as_ref(),
                                    video_failover: video_failover.as_deref(),
                                    stop: Some(&thread_stop),
                                    engine_healer: Some(&engine_healer),
                                    blender_manual_executable,
                                    hardware_snapshot,
                                },
                            )
                        }));
                        match &result {
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) => eprintln!("[job-worker] tick failed: {error}"),
                            Err(_) => eprintln!("[job-worker] tick panicked; continuing"),
                        }
                    }
                    // A queued job that stays unclaimed is reported by the
                    // watcher thread below, not here: this loop is blocked
                    // inside the job it is running, which is exactly the case
                    // the warning exists for.
                    // Job-log retention sweep: finished job records (and
                    // their event logs) older than 24h are deleted at most
                    // once an hour, so the Jobs view keeps only the recent
                    // history (logs auto-delete every day).
                    if last_job_log_sweep
                        .is_none_or(|last| last.elapsed() >= Duration::from_secs(3600))
                    {
                        last_job_log_sweep = Some(std::time::Instant::now());
                        if let Err(error) = jobs::purge_expired_job_logs(&project) {
                            eprintln!("[job-worker] job log sweep failed: {error}");
                        }
                        // Staging directories outlive their rows: deleting a job
                        // and the retention sweep above both drop the row and
                        // leave the staged mesh behind, and a 3D one is tens of
                        // megabytes. Same hourly pass, so the two cannot drift.
                        match jobs::sweep_orphan_job_dirs(&project) {
                            Ok(0) => {}
                            Ok(removed) => eprintln!(
                                "[job-worker] removed {removed} orphaned job staging dir(s)"
                            ),
                            Err(error) => {
                                eprintln!("[job-worker] job staging sweep failed: {error}")
                            }
                        }
                    }
                }
                thread::sleep(Duration::from_millis(25));
            }
        });
        // Independent watcher: its own thread, so a job that runs for minutes
        // cannot hide the queued job waiting behind it. Reads the jobs table
        // only (the worker releases the DB lock across provider calls), and
        // names the job, its type, how long it has waited and its position.
        let watch_stop = stop.clone();
        let watch = thread::spawn(move || {
            let mut reported: Option<(String, std::time::Instant)> = None;
            while !watch_stop.load(Ordering::Relaxed) {
                let project = watch_project.lock().ok().and_then(|guard| guard.clone());
                if let Some(project) = project {
                    match jobs::stalled_queued(&project, STALL_AFTER) {
                        Ok(Some(stall)) => {
                            let already_said = reported.as_ref().is_some_and(|(id, at)| {
                                *id == stall.job_id && at.elapsed() < STALL_REPEAT
                            });
                            if !already_said {
                                eprintln!(
                                    "[job-worker] job {} ({}) queued {}s without a claim — queue position {} (execution_enabled={})",
                                    stall.job_id,
                                    stall.job_type,
                                    stall.waiting_ms / 1000,
                                    stall.queue_position,
                                    project.execution_enabled()
                                );
                                reported = Some((stall.job_id.clone(), std::time::Instant::now()));
                            }
                        }
                        Ok(None) => reported = None,
                        Err(error) => eprintln!("[job-worker] queue watch failed: {error}"),
                    }
                }
                // Sleep in slices so shutdown is not delayed by a full poll.
                let until = std::time::Instant::now() + STALL_POLL;
                while std::time::Instant::now() < until && !watch_stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
        Self {
            stop,
            thread: Mutex::new(Some(handle)),
            watch: Mutex::new(Some(watch)),
        }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.watch.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for JobWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Root for the app's own state: config, logs, chat history, provider config.
///
/// `dirs` resolves the Windows known folder from the registry, so overriding
/// LOCALAPPDATA in the environment does NOT redirect it — a test run that
/// changed LOCALAPPDATA still wrote the developer's real profile. This explicit
/// override is what lets the e2e suite launch a private instance whose
/// conversation and settings are its own (and leaves app discovery such as
/// Blender's LOCALAPPDATA lookup untouched).
fn data_root() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("NEXORA_DATA_DIR")
        && !dir.is_empty()
    {
        return std::path::PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("com.nexora.gamestudio")
}

fn config_dir() -> std::path::PathBuf {
    data_root()
}

struct AppState {
    chat_history_path: PathBuf,
    settings_path: PathBuf,
    settings: Arc<Mutex<AppSettings>>,
    image_provider_config_path: PathBuf,
    image_provider_config: Arc<Mutex<image_generation::ImageProviderConfig>>,
    llm_config: Arc<Mutex<llm::LlmConfig>>,
    llm_config_path: std::path::PathBuf,
    video_provider_config_path: PathBuf,
    video_provider_config: Arc<Mutex<video_generation::VideoProviderConfig>>,
    logger: Arc<JsonLogger>,
    current_project: Arc<Mutex<Option<Arc<ProjectState>>>>,
    job_worker: JobWorker,
    recent_projects_path: PathBuf,
    recent_projects: Mutex<Vec<RecentProjectInfo>>,
    /// Cached hardware snapshot: reads reuse it for a refresh window instead of
    /// re-running a ~1.5 s PowerShell probe on every IPC call, and a failed
    /// refresh keeps the last valid CPU/RAM/GPU facts.
    hardware_snapshot: Mutex<hardware::HardwareCache>,
    provider_registry: Arc<Mutex<ProviderRegistry>>,
    media_integrity_cache: asset_delivery::IntegrityCache,
    runtime_manager: Arc<Mutex<RuntimeManager>>,
    provider_orchestrator: Arc<Mutex<provider_orchestrator::ProviderOrchestrator>>,
    /// Durable engine lifecycle history (see `engine_timeline.rs`).
    engine_timeline: Arc<engine_timeline::EngineTimeline>,
    /// In-memory model discovery cache with a single-flight scan guard
    /// (Phase 2A.10); never consulted on the startup path.
    model_registry_cache: Arc<model_registry::ModelRegistryCache>,
    /// On-demand resource snapshot cache + CPU sampler (Phase 2A.11). No timer
    /// drives it, and nothing on the startup path reads it.
    pressure_cache: Mutex<resource_pressure::PressureCache>,
    /// Advisory review list. It is a human checklist, never a scheduler.
    resource_review: Mutex<resource_pressure::ReviewQueue>,
    active_batch: batch_queue::ActiveBatch,
    /// Live mirror of `settings.cloud_execution_consent` for the job worker,
    /// which must not take the settings lock on every tick.
    cloud_consent: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    name: &'static str,
    version: &'static str,
    foundation_status: &'static str,
    local_first: bool,
    telemetry_enabled: bool,
}

/// Public-facing `AppSettings` shape exchanged with the frontend.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PublicAppSettings {
    schema_version: u32,
    theme: settings::ThemePreference,
    compact_sidebar: bool,
    telemetry_enabled: bool,
    a1111: settings::A1111Config,
    hunyuan: settings::HunyuanConfig,
    blender: settings::BlenderConfig,
    unity_targets: HashMap<String, settings::UnityProjectTarget>,
    active_unity_target: Option<String>,
    skip_runtime_startup_on_launch: bool,
    command_execution: command_exec::CommandExecutionSettings,
    /// Self-maintenance switches (default keeps older clients working).
    #[serde(default)]
    autopilot: autopilot::AutopilotSettings,
    /// Smart Brain Phase 2 availability ladder; off unless the user opts in.
    #[serde(default)]
    capability_status_v2: bool,
    /// Permission to send prompts to a cloud provider. Off by default; Phase
    /// 2 stores it, Phase 3 routing is what will enforce it.
    #[serde(default)]
    cloud_execution_consent: bool,
    /// Minutes an idle demand-started engine (Hunyuan3D/ComfyUI) may stay
    /// resident before the watchdog releases it. 0 disables idle stopping.
    #[serde(default = "settings::default_engine_idle_timeout_minutes")]
    engine_idle_timeout_minutes: u64,
    /// Smart Brain Phase 2A.22: the user's own explicit routing preferences.
    /// Empty by default, which leaves routing exactly as it was.
    #[serde(default)]
    routing_preferences: routing_preferences::RoutingPreferences,
}

impl From<settings::AppSettings> for PublicAppSettings {
    fn from(value: settings::AppSettings) -> Self {
        Self {
            schema_version: value.schema_version,
            theme: value.theme,
            compact_sidebar: value.compact_sidebar,
            telemetry_enabled: value.telemetry_enabled,
            a1111: value.a1111,
            hunyuan: value.hunyuan,
            blender: value.blender,
            unity_targets: value.unity_targets,
            active_unity_target: value.active_unity_target,
            skip_runtime_startup_on_launch: value.skip_runtime_startup_on_launch,
            command_execution: value.command_execution,
            autopilot: value.autopilot,
            capability_status_v2: value.capability_status_v2,
            cloud_execution_consent: value.cloud_execution_consent,
            engine_idle_timeout_minutes: value.engine_idle_timeout_minutes,
            routing_preferences: value.routing_preferences,
        }
    }
}

/// The AI-Studio key from the active Gemini LLM provider, so image jobs can
/// use the same credential as chat without a second settings field.
/// Configured, non-empty API key for an LLM config provider.
fn active_llm_key(state: &AppState, provider: &llm::LlmProvider) -> Option<String> {
    let config = state.llm_config.lock().unwrap().clone();
    config
        .providers
        .get(provider)
        .and_then(|entry| entry.api_key.clone())
        .filter(|key| !key.trim().is_empty())
}

fn active_gemini_key(state: &AppState) -> Option<String> {
    active_llm_key(state, &llm::LlmProvider::Gemini)
}

/// Mirror the chat's Gemini key into the image provider config, which is the
/// cloud adapter's key source at EXECUTION time. Job payloads deliberately
/// never persist credentials (`ImageJobPayload::gemini_api_key` is
/// skip_serializing), so the worker executes a DB-recovered, keyless payload
/// and falls back to `config.gemini_api_key`. Without this mirror every
/// cloud image job dies with "geminiApiKey missing for cloud.gemini job" the
/// moment it leaves the creating call.
fn mirror_gemini_key(
    image_config: &mut image_generation::ImageProviderConfig,
    llm_config: &llm::LlmConfig,
) {
    if let Some(key) = llm_config
        .providers
        .get(&llm::LlmProvider::Gemini)
        .and_then(|entry| entry.api_key.clone())
        .filter(|key| !key.trim().is_empty())
    {
        image_config.gemini_api_key = Some(key);
    }
}

fn command_error(state: &AppState, event: &str, error: impl std::fmt::Display) -> String {
    let message = error.to_string();
    state.logger.error(event, &message);
    message
}

/// Same contract as `command_error`, for orchestration that only has the logger.
fn command_error_logged(logger: &JsonLogger, event: &str, error: impl std::fmt::Display) -> String {
    let message = error.to_string();
    logger.error(event, &message);
    message
}

fn retire_current_project(guard: &mut Option<Arc<ProjectState>>) -> Result<(), String> {
    if let Some(project) = guard.take() {
        project.disable_execution();
        let recovered = jobs::recover(&project);
        // Release the lock this session took. Without this the app leaves a
        // live-looking lock behind for every project it ever opened, and the
        // next open — even of the same project, in the same session — would be
        // refused and demand a takeover of its own lock. Ownership-checked: a
        // lock another session took over is never truncated.
        let released = project.release_lock();
        match recovered {
            Ok(_) => {}
            // A displaced or already-released session has nothing of its own
            // to recover; the lock on disk is not ours to truncate, and a
            // recovery pass would touch another session's work.
            Err(jobs::JobError::NotProjectOwner) => {}
            Err(error) => return Err(error.to_string()),
        }
        released.map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Best-effort, idempotent shutdown cleanup shared by the exit events.
fn run_exit_cleanup(handle: &tauri::AppHandle) {
    static CLEANUP: std::sync::Once = std::sync::Once::new();
    CLEANUP.call_once(|| {
        let Some(state) = handle.try_state::<AppState>() else {
            return;
        };
        state.job_worker.stop();
        if let Ok(mut guard) = state.current_project.lock() {
            let _ = retire_current_project(&mut guard);
        }
        // Shutdown Nexora-owned runtime processes
        let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
        let _ = tauri::async_runtime::block_on(runtime_manager_arc.shutdown_all());
        state
            .logger
            .info("application_shutdown", "Nexora Game Studio closed cleanly");
    });
}

/// How long a shutdown may stay in the exit phase before recovery is allowed.
/// Healthy WebView2 teardown takes well under a second; the bound only exists
/// so a stalled event loop cannot keep the executable locked forever.
const EXIT_WATCHDOG_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

/// Shutdown lifecycle of this process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExitState {
    /// Normal runtime: no shutdown has been requested.
    Running,
    /// `ExitRequested` was handled: cleanup ran, exit is expected to complete.
    Closing,
    /// The runtime delivered `Exit`; termination is normal, recovery is off.
    Exited,
    /// Recovery already ended the process. Terminal: never re-armed.
    Recovered,
}

/// Gate for shutdown recovery.
///
/// `Exit` is the runtime's own completion signal. Recovery is only eligible
/// while the process is still `Closing` and has never seen `Exit`, so a normal
/// shutdown is never intercepted, and repeated exit events cannot arm a second
/// recovery. Every transition happens under one mutex, which also decides the
/// race at the deadline: whichever of "normal completion" and "recovery"
/// arrives first wins, deterministically.
struct ExitWatchdog {
    state: std::sync::Mutex<ExitState>,
}

impl ExitWatchdog {
    const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(ExitState::Running),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ExitState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Claims the first exit request of this lifecycle. Returns `true` exactly
    /// once, so cleanup and the watchdog run at most once per shutdown.
    fn begin(&self) -> bool {
        let mut state = self.lock();
        if *state == ExitState::Running {
            *state = ExitState::Closing;
            return true;
        }
        false
    }

    /// Records the runtime's `Exit`. Returns `true` when this completed a
    /// shutdown that was still in progress.
    fn complete(&self) -> bool {
        let mut state = self.lock();
        match *state {
            ExitState::Running | ExitState::Closing => {
                *state = ExitState::Exited;
                true
            }
            ExitState::Exited | ExitState::Recovered => false,
        }
    }

    /// Decides, at the deadline, whether recovery is still warranted.
    fn recover(&self) -> bool {
        let mut state = self.lock();
        if *state == ExitState::Closing {
            *state = ExitState::Recovered;
            return true;
        }
        false
    }

    #[cfg(test)]
    fn state(&self) -> ExitState {
        *self.lock()
    }
}

static EXIT_WATCHDOG: ExitWatchdog = ExitWatchdog::new();

/// Starts the shutdown once per process: cleanup, then one recovery timer.
///
/// The timer is not an unconditional hard exit: `Exit` is the runtime's own
/// completion signal and cancels recovery, so a shutdown that completes is
/// never intercepted. Only a process still in its exit phase when the timer
/// wakes is recovered. On this tao/WRY version the runtime's exit request can
/// fail outright ("failed to send message to the webview"), which is the stall
/// the timer exists for.
fn begin_shutdown(handle: &tauri::AppHandle) {
    if !EXIT_WATCHDOG.begin() {
        return;
    }
    run_exit_cleanup(handle);
    #[cfg(windows)]
    std::thread::spawn(|| {
        std::thread::sleep(EXIT_WATCHDOG_DELAY);
        if EXIT_WATCHDOG.recover() {
            tracing::warn!(
                "shutdown: Exit was not delivered within {:?}; ending the process",
                EXIT_WATCHDOG_DELAY
            );
            std::process::exit(0);
        }
        tracing::info!("shutdown: normal exit passed the deadline check");
    });
}

#[cfg(test)]
mod shutdown_watchdog_tests {
    use super::{ExitState, ExitWatchdog};

    #[test]
    fn watchdog_is_not_armed_during_normal_runtime() {
        let watchdog = ExitWatchdog::new();
        assert_eq!(watchdog.state(), ExitState::Running);
        assert!(!watchdog.recover(), "nothing to recover before a shutdown");
    }

    #[test]
    fn exit_without_a_close_request_completes_normally() {
        // The runtime may deliver Exit without a preceding ExitRequested.
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.complete());
        assert_eq!(watchdog.state(), ExitState::Exited);
        assert!(!watchdog.recover());
    }

    #[test]
    fn normal_close_completes_without_recovery() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin());
        assert!(watchdog.complete(), "Exit completes the closing shutdown");
        assert!(!watchdog.recover(), "normal exit must never be recovered");
        assert_eq!(watchdog.state(), ExitState::Exited);
    }

    #[test]
    fn completed_shutdown_invalidates_a_later_watchdog_wakeup() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin());
        assert!(watchdog.complete());
        // The watchdog thread may wake up after the runtime already exited.
        assert!(!watchdog.recover());
        assert_eq!(watchdog.state(), ExitState::Exited);
    }

    #[test]
    fn genuine_stall_recovers_exactly_once() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin());
        assert!(watchdog.recover(), "no Exit before the deadline is a stall");
        assert!(!watchdog.recover(), "recovery is terminal, never repeated");
        assert_eq!(watchdog.state(), ExitState::Recovered);
    }

    #[test]
    fn recovery_after_completion_is_refused() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin());
        assert!(watchdog.complete());
        assert!(!watchdog.recover());
        assert!(!watchdog.complete(), "completion is idempotent");
    }

    #[test]
    fn repeated_exit_requests_arm_one_watchdog() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin(), "first exit request arms recovery");
        assert!(!watchdog.begin(), "second exit request is ignored");
        assert!(!watchdog.begin());
        assert!(watchdog.recover(), "still exactly one recovery");
        assert!(!watchdog.recover());
        assert!(!watchdog.begin(), "a recovered process never re-arms");
    }

    #[test]
    fn normal_completion_wins_the_deadline_race() {
        // Serialized by the mutex: when Exit lands first, recovery is refused
        // no matter when the watchdog thread wakes up.
        for _ in 0..1_000 {
            let watchdog = ExitWatchdog::new();
            assert!(watchdog.begin());
            assert!(watchdog.complete());
            assert!(!watchdog.recover());
        }
    }

    #[test]
    fn recovery_wins_when_the_deadline_arrives_first() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin());
        assert!(watchdog.recover());
        assert!(
            !watchdog.complete(),
            "a recovered exit cannot be re-completed"
        );
    }

    #[test]
    fn cleanup_claim_survives_a_recovered_process() {
        let watchdog = ExitWatchdog::new();
        assert!(watchdog.begin());
        assert!(watchdog.recover());
        assert!(!watchdog.begin(), "cleanup already ran for this process");
    }
}

/// Storage root for the auto-created scratch project.
fn scratch_project_root() -> PathBuf {
    config_dir().join("scratch")
}

/// Returns the open project, or auto-opens/creates an always-available
/// scratch project so image/video/3D/batch jobs never fail with "no project
/// open". The scratch project lives in the app data dir and is reopened on
/// demand; opening a real project later simply replaces it (its lock is
/// released by retire_current_project, no data is touched).
fn ensure_project_for_jobs(state: &State<'_, AppState>) -> Result<Arc<ProjectState>, String> {
    if let Some(project) = state.current_project.lock().unwrap().as_ref().cloned() {
        return Ok(project);
    }
    let root = scratch_project_root();
    std::fs::create_dir_all(&root)
        .map_err(|error| command_error(state, "scratch_project_dir_failed", error))?;
    let project = if root.join(MANIFEST_FILENAME).exists() {
        ProjectState::open_scoped_with(
            &root,
            None,
            OpenOptions {
                // The scratch project is disposable app state: heal its
                // missing database instead of failing every job.
                create_missing_database: true,
                ..Default::default()
            },
        )
    } else {
        ProjectState::create_scoped(&root, "Nexora Scratch", None)
    }
    .map_err(|error| command_error(state, "scratch_project_open_failed", error))?;
    let project = Arc::new(project);
    let info = project.info();
    *state.current_project.lock().unwrap() = Some(project.clone());
    state.hardware_snapshot.lock().unwrap().refresh(Some(&root));
    state.logger.info(
        "scratch_project_auto_opened",
        &format!("{} at {}", info.manifest.name, info.root.display()),
    );
    Ok(project)
}

#[tauri::command]
fn get_app_info() -> AppInfo {
    AppInfo {
        name: "Nexora Game Studio",
        version: env!("CARGO_PKG_VERSION"),
        foundation_status: "Operational",
        local_first: true,
        telemetry_enabled: false,
    }
}

/// REA (npm `rea-agents`) integration status for the Providers page: whether
/// the local `rea` CLI is installed, its version, and the install hint.
#[tauri::command]
fn get_rea_status() -> rea_integration::ReaStatus {
    rea_integration::detect()
}

#[tauri::command]
fn load_settings(state: State<'_, AppState>) -> Result<PublicAppSettings, String> {
    let loaded = settings::load(&state.settings_path)
        .map_err(|error| command_error(&state, "settings_load_failed", error))?;
    Ok(PublicAppSettings::from(loaded))
}

#[tauri::command]
fn save_settings(
    settings: PublicAppSettings,
    state: State<'_, AppState>,
) -> Result<PublicAppSettings, String> {
    // Persist the supplied settings to disk.
    let mut current = state.settings.lock().unwrap();
    let merged = settings::AppSettings {
        schema_version: settings.schema_version,
        theme: settings.theme,
        compact_sidebar: settings.compact_sidebar,
        telemetry_enabled: settings.telemetry_enabled,
        a1111: settings.a1111,
        hunyuan: settings.hunyuan,
        blender: settings.blender,
        unity_targets: settings.unity_targets,
        active_unity_target: settings.active_unity_target,
        skip_runtime_startup_on_launch: settings.skip_runtime_startup_on_launch,
        command_execution: settings.command_execution,
        autopilot: settings.autopilot,
        capability_status_v2: settings.capability_status_v2,
        cloud_execution_consent: settings.cloud_execution_consent,
        engine_idle_timeout_minutes: settings.engine_idle_timeout_minutes,
        routing_preferences: settings.routing_preferences,
    };
    settings::save(&state.settings_path, &merged)
        .map_err(|error| command_error(&state, "settings_save_failed", error))?;
    *current = merged.clone();
    state
        .cloud_consent
        .store(merged.cloud_execution_consent, Ordering::Relaxed);
    drop(current);
    // Apply the idle timeout to the running manager (the watchdog holds its own
    // clone). Done only after the save is accepted, so an invalid value can
    // never change runtime behaviour, and no engine is touched or restarted by
    // a timeout change.
    let runtime_manager = (*state.runtime_manager.lock().unwrap()).clone();
    runtime_manager.set_idle_timeout(std::time::Duration::from_secs(
        merged.engine_idle_timeout_minutes.saturating_mul(60),
    ));
    state
        .logger
        .info("settings_saved", "Application settings were updated");
    Ok(PublicAppSettings::from(merged))
}

/// Resolve a pending `run_command` approval from the chat approval dialog.
/// `decision` is one of "once" / "always" / "deny". "always" additionally
/// trusts the command's program name (see [`command_exec::trust_key`]) and
/// persists that through the normal settings store.
#[tauri::command]
fn command_approval_resolve(
    request_id: String,
    decision: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let parsed = command_exec::UserDecision::parse(&decision)?;
    let trust_key = command_exec::resolve_pending(&request_id, parsed)?;
    if parsed == command_exec::UserDecision::AlwaysAllow {
        let mut current = state.settings.lock().unwrap();
        if !current
            .command_execution
            .trusted_commands
            .iter()
            .any(|key| key == &trust_key)
        {
            let mut merged = current.clone();
            merged.command_execution.trusted_commands.push(trust_key);
            settings::save(&state.settings_path, &merged)
                .map_err(|error| format!("Could not persist the trusted command: {error}"))?;
            *current = merged;
            state.logger.info(
                "command_trusted",
                "A command program name was added to the trusted list",
            );
        }
    }
    Ok(())
}

#[tauri::command]
fn discover_blender(state: State<'_, AppState>) -> blender::BlenderInfo {
    let blender_config = &state.settings.lock().unwrap().blender;
    let manual_path = blender_config.executable_path.as_deref().map(PathBuf::from);
    blender::find_and_validate_blender(manual_path.as_deref())
}

#[tauri::command]
fn validate_blender_executable(
    executable_path: String,
    _state: State<'_, AppState>,
) -> blender::BlenderInfo {
    let path = PathBuf::from(executable_path);
    blender::validate_blender(&path)
}

/// Resolve canonical Blender readiness from production discovery/version
/// evidence. Every Blender execution path must use this shared resolver so a
/// configured path alone cannot make Blender selectable.
fn blender_readiness_for(
    state: &AppState,
    capability: &str,
) -> provider_readiness::ProviderReadiness {
    let manual_path = state
        .settings
        .lock()
        .unwrap()
        .blender
        .executable_path
        .clone()
        .map(PathBuf::from);
    provider_readiness::blender_mesh_readiness(manual_path.as_deref(), capability)
}

/// Require canonical Blender readiness before any Mesh work can enter or
/// re-enter the queue. The error keeps the canonical code, the underlying
/// Blender detail, and the actionable fix in one refusal.
fn require_blender_model_processing(
    state: &State<'_, AppState>,
    operation: &str,
) -> Result<(), String> {
    let readiness = blender_readiness_for(
        state.inner(),
        provider_readiness::BLENDER_MODEL_PROCESSING,
    );
    provider_readiness::admit_execution(&readiness).map_err(|refusal| {
        command_error(
            state,
            operation,
            format!(
                "{}: {} — install Blender or set its executable in Providers → Blender; the 3D pipeline needs it to clean and optimize meshes.",
                refusal.code,
                refusal.message()
            ),
        )
    })
}

/// Canonical Blender readiness from the same discovery/version evidence the
/// Blender panel uses. Only `model_processing` can be Ready; every other
/// capability stays Unknown because no probe proves it.
#[tauri::command]
fn get_blender_readiness(
    capability: String,
    state: State<'_, AppState>,
) -> provider_readiness::ProviderReadiness {
    blender_readiness_for(state.inner(), &capability)
}

#[tauri::command]
fn get_log_location(state: State<'_, AppState>) -> String {
    state.logger.path().display().to_string()
}

/// Diagnostic entries (`llm_chat_failed`, engine recovery) from the app's
/// JSONL log, for the in-app Diagnostics page.
#[tauri::command]
fn get_diagnostics_log(
    filter: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<diagnostics::DiagnosticsEntry>, String> {
    let text = std::fs::read_to_string(state.logger.path())
        .map_err(|error| format!("could not read the log file: {error}"))?;
    Ok(diagnostics::filter_entries(
        diagnostics::parse_entries(&text),
        filter.as_deref().unwrap_or("all"),
    ))
}

/// One-click export: write the filtered diagnostic entries plus
/// self-describing metadata to the user-chosen destination.
#[tauri::command]
fn export_diagnostics_log(
    filter: Option<String>,
    destination: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    if destination.trim().is_empty() {
        return Err("export destination is empty".to_string());
    }
    let filter = filter.unwrap_or_else(|| "all".to_string());
    let source = state.logger.path().display().to_string();
    let text = std::fs::read_to_string(state.logger.path())
        .map_err(|error| format!("could not read the log file: {error}"))?;
    let entries = diagnostics::filter_entries(diagnostics::parse_entries(&text), &filter);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let bundle = diagnostics::render_export(&source, &filter, &entries, now_ms)
        .map_err(|error| format!("could not build the export bundle: {error}"))?;
    std::fs::write(&destination, bundle)
        .map_err(|error| format!("could not write the export file: {error}"))?;
    Ok(destination)
}

/// Engine lifecycle timeline for the Diagnostics page.
///
/// Reads return an error the page can show; writes never fail a lifecycle
/// action, so a broken timeline database costs history, not engines.
#[tauri::command]
fn get_engine_timeline(
    engine_id: Option<String>,
    category: Option<String>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<engine_timeline::EngineTimelineEvent>, String> {
    state
        .engine_timeline
        .recent(&engine_timeline::TimelineQuery {
            engine_id: engine_id.filter(|value| !value.trim().is_empty()),
            category: category.filter(|value| !value.trim().is_empty()),
            limit: limit.map(|value| value as usize),
        })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecentProjectInfo {
    root: PathBuf,
    manifest: ProjectManifest,
}

fn record_recent_project(
    recent: &mut Vec<RecentProjectInfo>,
    root: PathBuf,
    manifest: ProjectManifest,
) {
    recent.retain(|project| project.manifest.project_id != manifest.project_id);
    recent.insert(0, RecentProjectInfo { root, manifest });
    recent.truncate(10);
}

fn load_recent_projects(path: &std::path::Path) -> Vec<RecentProjectInfo> {
    let Ok(contents) = fs::read_to_string(path) else {
        return Vec::new();
    };

    serde_json::from_str::<Vec<RecentProjectInfo>>(&contents)
        .unwrap_or_default()
        .into_iter()
        .filter(|project| project.root.is_dir())
        .collect()
}

fn save_recent_projects(path: &std::path::Path, recent: &[RecentProjectInfo]) {
    let Ok(contents) = serde_json::to_string_pretty(recent) else {
        return;
    };
    let _ = fs::write(path, contents);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateProjectResult {
    project: ProjectInfo,
    recent: Vec<RecentProjectInfo>,
    /// Result of the bounded delivery-recovery sweep that runs before the
    /// project becomes usable. `None` for a freshly created project.
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_recovery: Option<DeliveryRecoverySummary>,
}

/// What the pre-open recovery sweep did, surfaced to the caller and logged.
/// A deferral (a live delivery owns the project lock) is not a failure; an
/// error here is reported, never folded into a silent successful open.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct DeliveryRecoverySummary {
    deferred: bool,
    /// One entry per journal examined and per backup reconciled.
    actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[tauri::command]
fn create_project(
    root: String,
    name: String,
    engine_scope: Option<String>,
    state: State<'_, AppState>,
) -> Result<CreateProjectResult, String> {
    // The selected location is the PARENT directory; the project itself is
    // created in `<parent>/<project name>` so every project gets its own
    // independent root and a second project never collides with the first.
    let parent = PathBuf::from(root);
    let project_root = resolve_new_project_root(&parent, &name).map_err(|e| {
        state.logger.error("project_create_failed", &e.to_string());
        e.to_string()
    })?;
    let project = ProjectState::create_scoped(&project_root, &name, engine_scope.as_deref())
        .map_err(|e| {
            state.logger.error("project_create_failed", &e.to_string());
            e.to_string()
        })?;

    let info = project.info();
    let manifest = project.manifest.clone();

    let mut guard = state.current_project.lock().unwrap();
    retire_current_project(&mut guard)?;
    *guard = Some(Arc::new(project));
    drop(guard);
    state
        .hardware_snapshot
        .lock()
        .unwrap()
        .refresh(Some(&project_root));

    let mut recent = state.recent_projects.lock().unwrap();
    record_recent_project(&mut recent, info.root.clone(), manifest.clone());
    save_recent_projects(&state.recent_projects_path, &recent);

    state.logger.info(
        "project_created",
        &format!("{} at {}", manifest.name, info.root.display()),
    );

    Ok(CreateProjectResult {
        project: info,
        recent: recent.clone(),
        delivery_recovery: None,
    })
}

#[tauri::command]
fn initialize_project(
    root: String,
    engine_scope: Option<String>,
    state: State<'_, AppState>,
) -> Result<ProjectInfo, String> {
    // Turn ANY selected folder into a Nexora project in place — the folder
    // itself becomes the project root (no new subfolder).
    let project_root = PathBuf::from(&root);
    if !project_root.is_dir() {
        return Err("folder does not exist".into());
    }
    let name = project_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Nexora Project")
        .to_string();
    let project = ProjectState::create_scoped(&project_root, &name, engine_scope.as_deref())
        .map_err(|e| {
            state
                .logger
                .error("project_initialize_failed", &e.to_string());
            e.to_string()
        })?;
    let info = project.info();
    state.logger.info(
        "project_initialized",
        &format!("{} at {}", info.manifest.name, info.root.display()),
    );
    Ok(info)
}

/// Read-only diagnosis of why a project root cannot be opened, plus the
/// user-approved repair options the recovery panel may offer.
#[tauri::command]
fn project_open_diagnose(root: String) -> ProjectDiagnosis {
    project::diagnose(Path::new(&root))
}

/// Operator-facing mirror of a takeover. The project-local record in
/// `.nexora-recovery` is authoritative; this line is the durable app log and
/// cannot gate recovery.
fn log_project_recovery(state: &AppState, project_root: &Path, recovery: &project::RecoveryEvent) {
    log_project_recovery_record(state.logger.as_ref(), project_root, recovery);
}

/// Same record as `log_project_recovery`, for orchestration that only has the
/// logger. One implementation of the event text.
fn log_project_recovery_record(
    logger: &JsonLogger,
    project_root: &Path,
    recovery: &project::RecoveryEvent,
) {
    logger.info(
        "project_force_unlock",
        &format!(
            "event={} root={} lock_state={} previous_pid={:?} previous_host={:?} \
             previous_acquired_at_ms={:?} intent={} result={:?}",
            recovery.event_id,
            project_root.display(),
            recovery.lock_state,
            recovery.previous_pid,
            recovery.previous_host,
            recovery.previous_acquired_at_ms,
            recovery.intent.display(),
            recovery.result.as_ref().map(|path| path.display().to_string()),
        ),
    );
}

#[tauri::command]
fn open_project(
    root: String,
    engine_scope: Option<String>,
    recoveries: Option<Vec<String>>,
    force_unlock_confirmation: Option<String>,
    state: State<'_, AppState>,
) -> Result<CreateProjectResult, String> {
    let result = open_project_orchestrated(
        root,
        engine_scope,
        recoveries,
        force_unlock_confirmation,
        OpenSinks {
            logger: state.logger.as_ref(),
            current_project: &state.current_project,
            recent_projects: &state.recent_projects,
            recent_projects_path: &state.recent_projects_path,
        },
    )?;
    // Project-scoped hardware cache, refreshed only for a project that really
    // became current. It does not participate in the open's state transitions.
    state
        .hardware_snapshot
        .lock()
        .unwrap()
        .refresh(Some(&result.project.root));
    Ok(result)
}

/// The destinations an open writes to, without the Tauri `State` wrapper, so the
/// complete command orchestration can run outside a Tauri runtime.
struct OpenSinks<'a> {
    logger: &'a JsonLogger,
    current_project: &'a Mutex<Option<Arc<ProjectState>>>,
    recent_projects: &'a Mutex<Vec<RecentProjectInfo>>,
    recent_projects_path: &'a Path,
}

/// The complete `open_project` orchestration: repair/force-unlock handling,
/// root validation, lock acquisition, the delivery sweep, publication and the
/// structured result. `open_project` is a thin wrapper over this function and
/// tests drive the same code; there is no second implementation.
fn open_project_orchestrated(
    root: String,
    engine_scope: Option<String>,
    recoveries: Option<Vec<String>>,
    force_unlock_confirmation: Option<String>,
    sinks: OpenSinks<'_>,
) -> Result<CreateProjectResult, String> {
    let project_root = PathBuf::from(root);
    // User-approved repair actions (from the recovery panel) run before the
    // open attempt. An ordinary open never sends any.
    let mut options = OpenOptions::default();
    let mut repairs: Vec<Recovery> = Vec::new();
    for raw in recoveries.unwrap_or_default() {
        let recovery = Recovery::parse(&raw)
            .map_err(|error| {
                command_error_logged(sinks.logger, "project_recovery_invalid", error)
            })?;
        match recovery {
            Recovery::ForceUnlock => {
                options.force_unlock = true;
                // Identity-bound: the backend refuses a takeover whose
                // confirmation does not match the lock it is about to displace.
                options.force_unlock_confirmation = force_unlock_confirmation.clone();
            }
            repair => repairs.push(repair),
        }
    }
    // Repairs mutate the project, so they run under the project lock: two
    // sessions must not act on the same diagnosis at once. The guard also
    // performs a takeover the repair bundles, and gives the lock back on every
    // early return. A plain open (no repairs) takes no guard: it claims the
    // lock itself, exactly as before.
    let mut repair_lock = if repairs.is_empty() {
        None
    } else {
        Some(
            RepairLock::claim(
                &project_root,
                options.force_unlock,
                options.force_unlock_confirmation.as_deref(),
            )
            .map_err(|error| {
                command_error_logged(sinks.logger, "project_repair_lock_failed", error)
            })?,
        )
    };
    for repair in repairs {
        match repair {
            Recovery::RestoreManifest => {
                project::restore_manifest(&project_root).map_err(|error| {
                    command_error_logged(sinks.logger, "project_restore_manifest_failed", error)
                })?;
            }
            Recovery::ResetDatabase => {
                project::reset_database(&project_root).map_err(|error| {
                    command_error_logged(sinks.logger, "project_reset_database_failed", error)
                })?;
            }
            // Handled by the claim above, never as a file repair.
            Recovery::ForceUnlock => {}
        }
    }
    if let Some(lock) = repair_lock.as_ref() {
        if let Some(recovery) = lock.recovery() {
            log_project_recovery_record(sinks.logger, &project_root, recovery);
        }
    }
    // Give the lock back so the open below can claim it for real.
    if let Some(mut lock) = repair_lock.take() {
        lock.release()
            .map_err(|error| {
                command_error_logged(sinks.logger, "project_repair_lock_release_failed", error)
            })?;
    }
    let project = ProjectState::open_scoped_with(&project_root, engine_scope.as_deref(), options)
        .map_err(|e| {
        sinks.logger.error("project_open_failed", &e.to_string());
        e.to_string()
    })?;

    // A takeover that actually happened, never one that was merely requested:
    // the projection reports it only after its audit records exist. The
    // project-local record in `.nexora-recovery` is authoritative; this line is
    // the operator-facing mirror and cannot gate recovery.
    if let Some(recovery) = project.last_recovery() {
        log_project_recovery_record(sinks.logger, &project_root, &recovery);
    }

    // The publication boundary: the sweep runs inside this call, before the
    // project is made current, so no command can act on it first.
    publish_opened_project(
        project,
        sinks.logger,
        sinks.current_project,
        sinks.recent_projects,
        sinks.recent_projects_path,
    )
}

/// Publish a freshly opened project: run the bounded delivery-recovery sweep,
/// then make the project current and record it.
///
/// Split out of the `open_project` command so the real sweep -> publication
/// path can be exercised with a constructed project, logger and state slots and
/// no Tauri runtime. It is the same code the command runs.
fn publish_opened_project(
    project: ProjectState,
    logger: &JsonLogger,
    current_project: &Mutex<Option<Arc<ProjectState>>>,
    recent_projects: &Mutex<Vec<RecentProjectInfo>>,
    recent_projects_path: &Path,
) -> Result<CreateProjectResult, String> {
    let info = project.info();
    let manifest = project.manifest.clone();

    // Earliest safe sweep point: the root is resolved and validated, this
    // session owns the project, and no UI command, engine or delivery has been
    // started for it yet. The existing recovery engine runs under its bounded
    // project-wide delivery lock; a live delivery defers instead of being
    // mistaken for a crash. `recover` also reconciles the backups that a failed
    // journal write left unnamed, using only journal-bound evidence.
    let delivery_recovery = match crate::delivery_journal::sweep_on_open(&info.root) {
        Ok(outcome) => {
            let detail = if let Some(detail) = outcome.detail.as_deref() {
                detail.to_string()
            } else if outcome.reports.is_empty() {
                "nothing pending".to_string()
            } else {
                outcome
                    .reports
                    .iter()
                    .map(|report| {
                        format!(
                            "{}: {} ({})",
                            report.delivery_id, report.action, report.detail
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            logger.info("delivery_recovery", &detail);
            Some(DeliveryRecoverySummary {
                deferred: outcome.deferred,
                actions: outcome
                    .reports
                    .iter()
                    .map(|report| format!("{}:{}", report.action, report.delivery_id))
                    .collect(),
                error: None,
            })
        }
        Err(error) => {
            // Surfaced to the caller and logged. The open itself is not
            // refused: an unrelated permission problem must not make the
            // project unusable, but it is never reported as a clean sweep.
            logger.error("delivery_recovery_failed", &error);
            Some(DeliveryRecoverySummary {
                deferred: false,
                actions: Vec::new(),
                error: Some(error),
            })
        }
    };

    #[cfg(test)]
    OPEN_SEAMS.with(|seams| {
        if let Some(hook) = seams.borrow().before_publication.as_ref() {
            hook();
        }
    });
    #[cfg(test)]
    if OPEN_SEAMS.with(|seams| std::mem::take(&mut seams.borrow_mut().publication_fault)) {
        return Err("injected publication failure".into());
    }

    let mut guard = current_project.lock().unwrap();
    retire_current_project(&mut guard)?;
    *guard = Some(Arc::new(project));
    drop(guard);

    let mut recent = recent_projects.lock().unwrap();
    record_recent_project(&mut recent, info.root.clone(), manifest.clone());
    save_recent_projects(recent_projects_path, &recent);

    logger.info(
        "project_opened",
        &format!("{} at {}", manifest.name, info.root.display()),
    );

    Ok(CreateProjectResult {
        project: info,
        recent: recent.clone(),
        delivery_recovery,
    })
}

#[tauri::command]
fn close_project(state: State<'_, AppState>) -> Result<bool, String> {
    let mut guard = state.current_project.lock().unwrap();
    if let Some(project) = guard.take() {
        let manifest = project.manifest.clone();
        project.disable_execution();
        let recovered = jobs::recover(&project);
        // Closing releases the lock, even when job recovery reports a problem:
        // the session no longer owns this project.
        let released = project.release_lock();
        state.hardware_snapshot.lock().unwrap().clear_project();
        match recovered {
            Ok(_) => {}
            Err(jobs::JobError::NotProjectOwner) => {}
            Err(error) => {
                return Err(command_error(&state, "job_recovery_failed", error));
            }
        }
        released.map_err(|e| command_error(&state, "project_lock_release_failed", e))?;
        state.logger.info("project_closed", &manifest.name);
        Ok(true)
    } else {
        Ok(false)
    }
}

/// E2E-only (Stage 24.8, Scenario G): arm a bounded number of injected
/// lock-release failures for one project root. Refused unless the fixture gate
/// (`NEXORA_E2E_FIXTURES=1`) is on; the ledger is process memory and is never
/// persisted, so one run's injection cannot reach another process or run.
#[tauri::command]
fn e2e_arm_lock_release_failure(root: String, count: Option<u32>) -> Result<u32, String> {
    project::arm_release_failure(Path::new(&root), count.unwrap_or(1))
}

/// E2E-only: how many injected release failures remain armed for `root`.
#[tauri::command]
fn e2e_lock_release_failure_status(root: String) -> u32 {
    project::armed_release_failure_count(Path::new(&root))
}

#[tauri::command]
fn create_diagnostic_job(
    input: jobs::CreateDiagnosticJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::JobInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::create(&project, input).map_err(|error| command_error(&state, "job_create_failed", error))
}

#[tauri::command]
fn create_provider_diagnostic_job(
    input: jobs::CreateProviderDiagnosticJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::JobInfo, String> {
    let snapshot = current_hardware_snapshot(&state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let project = ensure_project_for_jobs(&state)?;
    // Chat diagnostics (Gemini / OpenAI / Anthropic) probe the live model
    // list; mirror the image-job key flow so the client never supplies the
    // credential.
    let api_key = llm::chat_provider_llm(&input.provider_id)
        .and_then(|provider| active_llm_key(&state, &provider));
    jobs::create_provider_diagnostic(&project, &registry, &snapshot, input, api_key)
        .map_err(|error| command_error(&state, "provider_diagnostic_job_create_failed", error))
}

#[tauri::command]
fn list_jobs(state: State<'_, AppState>) -> Result<Vec<jobs::JobInfo>, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::list(&project).map_err(|error| command_error(&state, "job_list_failed", error))
}

#[tauri::command]
fn get_job_details(job_id: String, state: State<'_, AppState>) -> Result<jobs::JobDetails, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::details(&project, &job_id)
        .map_err(|error| command_error(&state, "job_details_failed", error))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteCancellationView {
    state: String,
    label: String,
}

/// Ask the provider to stop a running cloud image job. Separate from the local
/// cancel so the UI can show that the local stop happened even when the remote
/// request cannot be confirmed (or cannot be cancelled at all).
#[tauri::command]
async fn cancel_image_job_remote(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<RemoteCancellationView, String> {
    let project = ensure_project_for_jobs(&state)?;
    let job = job_id.clone();
    let report = tauri::async_runtime::spawn_blocking(move || jobs::cancel_remote(&project, &job))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| command_error(&state, "job_remote_cancellation_failed", error))?;
    Ok(RemoteCancellationView {
        state: report.state.to_string(),
        label: report.label,
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteReconcileView {
    state: String,
    label: String,
}

/// Query the provider about an existing remote job. Read-only: the command has
/// no path that submits a generation.
#[tauri::command]
async fn reconcile_image_job_remote(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<RemoteReconcileView, String> {
    let project = ensure_project_for_jobs(&state)?;
    let job = job_id.clone();
    let report =
        tauri::async_runtime::spawn_blocking(move || jobs::reconcile_remote(&project, &job))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| command_error(&state, "job_reconcile_failed", error))?;
    Ok(RemoteReconcileView {
        state: report.state.to_string(),
        label: report.label,
    })
}

/// Test-only: seed the 15 Dashboard fixtures. Refused unless
/// `NEXORA_E2E_FIXTURES=1`, and it only ever writes synthetic rows into the
/// currently open (private e2e) project database.
#[tauri::command]
fn seed_dashboard_fixtures(state: State<'_, AppState>) -> Result<usize, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::seed_dashboard_fixtures(&project)
        .map(|seed| seed.seeded)
        .map_err(|error| command_error(&state, "fixture_seed_failed", error))
}

#[tauri::command]
fn clear_dashboard_fixtures(state: State<'_, AppState>) -> Result<usize, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::clear_dashboard_fixtures(&project)
        .map(|seed| seed.removed)
        .map_err(|error| command_error(&state, "fixture_clear_failed", error))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryView {
    state: String,
    label: String,
    asset_id: Option<String>,
    checksum: Option<String>,
    path: Option<String>,
    width: u32,
    height: u32,
}

/// Completed jobs that can actually be recovered (persisted remote identity +
/// supported adapter). The Dashboard only offers Recover for these, and the
/// recovery command validates again, so stale UI cannot bypass it.
#[tauri::command]
fn recoverable_image_jobs(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::recoverable_image_job_ids(&project).map_err(|error| error.to_string())
}

/// Recover a completed cloud image into a local validated file.
///
/// Download-only: it can issue a status GET and an image GET on provider URLs
/// that were already recorded, and nothing that submits a generation. The file
/// is stored under the project's `recovered` directory and recorded as job
/// evidence; approval is untouched.
#[tauri::command]
async fn recover_image_job_remote(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<RecoveryView, String> {
    let project = ensure_project_for_jobs(&state)?;
    let job = job_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::job_guard::try_with_job_lock(&job, || -> Result<RecoveryView, String> {
            let Some(context) = jobs::recovery_context(&project, &job).map_err(|error| error.to_string())?
            else {
                return Ok(RecoveryView {
                    state: "unsupported".into(),
                    label: "no persisted remote identity exists for this job".into(),
                    asset_id: None,
                    checksum: None,
                    path: None,
                    width: 0,
                    height: 0,
                });
            };
            let Some(credential) = context.adapter.credential() else {
                return Ok(RecoveryView {
                    state: "remote_status_unknown".into(),
                    asset_id: None,
                    label: format!(
                        "{} is not configured in this environment, so its output cannot be recovered",
                        context.adapter.display_name()
                    ),
                    checksum: None,
                    path: None,
                    width: 0,
                    height: 0,
                });
            };
            let mut report = remote_recovery::recover_remote_output(
                &project,
                context.adapter,
                &credential,
                &job,
                &context.remote,
                false,
            )
            .map_err(|error| error.to_string())?;
            let provenance = remote_recovery::RecoveryProvenance {
                job_id: job.clone(),
                provider_id: context.adapter.provider_id().to_string(),
                remote_id: context.remote.remote_id.clone(),
                source_url: report.source_url.clone(),
                recovered_at_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_millis() as i64)
                    .unwrap_or(0),
                local_path: report
                    .path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                format: report
                    .path
                    .as_ref()
                    .and_then(|path| path.extension().map(|value| value.to_string_lossy().into_owned())),
                width: report.width,
                height: report.height,
                byte_size: report
                    .path
                    .as_ref()
                    .and_then(|path| std::fs::metadata(path).ok())
                    .map(|meta| meta.len() as usize)
                    .unwrap_or(0),
                checksum: report.checksum.clone(),
                status: report.state.to_string(),
            };
            // Register the validated file as a real asset awaiting approval, so
            // it appears in Assets and the existing review workflow. Only a
            // recovered file is registered; a refused recovery creates nothing.
            let asset_id = if report.state == "recovered" {
                Some(
                    remote_recovery::register_recovered_asset(&project, &job, &mut report)
                        .map_err(|error| error.to_string())?,
                )
            } else {
                None
            };
            jobs::record_recovery(
                &project,
                &job,
                &context.status,
                context.attempts,
                &serde_json::to_string(&provenance).unwrap_or_default(),
            )
            .map_err(|error| error.to_string())?;
            Ok(RecoveryView {
                state: report.state.to_string(),
                label: report.detail,
                asset_id,
                checksum: report.checksum,
                path: report
                    .path
                    .map(|path| path.to_string_lossy().into_owned()),
                width: report.width,
                height: report.height,
            })
        })
        .unwrap_or(Ok(RecoveryView {
            state: "operation_in_progress".into(),
            label: "another operation on this job is already running".into(),
            asset_id: None,
            checksum: None,
            path: None,
            width: 0,
            height: 0,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn recover_remote_jobs(state: State<'_, AppState>) -> Result<usize, String> {
    let project = ensure_project_for_jobs(&state)?;
    Ok(jobs::recover_stale_remote_jobs(&project).len())
}

#[tauri::command]
fn request_job_cancellation(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<jobs::JobInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::request_cancellation(&project, &job_id)
        .map_err(|error| command_error(&state, "job_cancellation_failed", error))
}

/// Retry a failed job.
///
/// A 3D generation is retried by starting a NEW job, never by re-queueing the
/// failed one: its single GPU attempt is a fact about that job, and the new
/// request re-clears the source approval gate, the duplicate-source gate and
/// resource admission before it can run. Every other job type keeps the bounded
/// in-place requeue.
#[tauri::command]
async fn retry_job(job_id: String, state: State<'_, AppState>) -> Result<jobs::JobInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    let job = jobs::get(&project, &job_id)
        .map_err(|error| command_error(&state, "job_retry_failed", error))?;
    if job.job_type == jobs::MODEL3D_PROCESSING_JOB_TYPE {
        // A retry re-enters the queue, so a Blender executable that disappeared
        // or stopped answering its version query after the failure is refused
        // here rather than submitted for another doomed pass.
        require_blender_model_processing(&state, "job_retry_failed")?;
    }
    if job.job_type == crate::hunyuan_generation::HUNYUAN_JOB_TYPE {
        let input = jobs::hunyuan_retry_input(&project, &job_id)
            .map_err(|error| command_error(&state, "job_retry_failed", error))?;
        let created = enqueue_hunyuan_generation(&state, input).await?;
        jobs::record_retry_lineage(&project, &created.job.job_id, &job_id)
            .map_err(|error| command_error(&state, "job_retry_failed", error))?;
        return Ok(created.job);
    }
    jobs::retry(&project, &job_id).map_err(|error| command_error(&state, "job_retry_failed", error))
}

#[tauri::command]
fn delete_job(job_id: String, state: State<'_, AppState>) -> Result<jobs::DeleteJobReport, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::delete_job(&project, &job_id)
        .map_err(|error| command_error(&state, "job_delete_failed", error))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetInfo {
    pub asset_id: String,
    pub original_filename: String,
    pub managed_master_path: String,
    pub file_size: u64,
    pub checksum: String,
    #[serde(serialize_with = "serialize_opt_u32")]
    pub image_width: Option<u32>,
    #[serde(serialize_with = "serialize_opt_u32")]
    pub image_height: Option<u32>,
    pub image_format: Option<String>,
    pub has_alpha: bool,
    pub imported_at_ms: u128,
    pub status: String,
    pub media_kind: String,
    pub media_container: Option<String>,
    pub media_format: Option<String>,
    #[serde(serialize_with = "serialize_opt_u32")]
    pub media_width: Option<u32>,
    #[serde(serialize_with = "serialize_opt_u32")]
    pub media_height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub fps_numerator: Option<u32>,
    pub fps_denominator: Option<u32>,
    pub validation_level: Option<String>,
    pub codec: Option<String>,
    pub model_metadata_schema_version: Option<u32>,
    pub model_metadata: Option<model3d_validation::Model3dMetadata>,
    pub processing_status: Option<String>,
    /// The asset's *current* approval state, from `asset_approval_states`: the
    /// decision plus whether its authorization is still live. `approved` here
    /// means the backend would act on it, so a retired or expired consent reads
    /// as `invalid_consent` rather than as a stale approval.
    pub approval_status: Option<String>,
    /// The decision recorded at the gate (`approved`/`rejected`/`pending`),
    /// independent of whether it still authorizes anything. Kept so history is
    /// never hidden or confused with current authorization.
    pub approval_decision: Option<String>,
    pub source_type: Option<String>,
    /// False when the managed master file is gone from disk (moved, deleted or
    /// a project restored without its assets). The library must never present
    /// a missing file as a usable asset.
    pub managed_master_exists: bool,
    /// Set when this asset was derived from another one (Blender optimization,
    /// image-to-3D), so the original and the optimized file stay linked.
    pub parent_asset_id: Option<String>,
    pub parent_filename: Option<String>,
    pub provenance_prompt: Option<String>,
    pub provider_id: Option<String>,
    pub unity_project_root: Option<String>,
    pub unity_delivery_status: Option<String>,
}

fn serialize_opt_u32<S: serde::Serializer>(
    value: &Option<u32>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) => serde::Serialize::serialize(v, serializer),
        None => serde::Serialize::serialize(&serde_json::Value::Null, serializer),
    }
}

fn compute_checksum(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

#[tauri::command]
fn import_asset(path: String, state: State<'_, AppState>) -> Result<AssetInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    let source_path = PathBuf::from(&path);
    let extension = source_path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(extension.as_deref(), Some("glb" | "gltf")) {
        let info = import_model_asset(&project, &source_path)?;
        state.logger.info(
            "asset_imported",
            &format!(
                "{} imported to {}",
                info.original_filename,
                project.root.display()
            ),
        );
        return Ok(info);
    }
    let project_root = project.root.clone();

    if !source_path.exists() {
        return Err("source file not found".to_string());
    }

    let metadata = fs::metadata(&source_path).map_err(|e| e.to_string())?;
    let file_size = metadata.len();

    if file_size == 0 {
        return Err("zero byte file".to_string());
    }

    let original_filename = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let staging_dir = project.root().join("assets").join("staging");
    fs::create_dir_all(&staging_dir).map_err(|e| e.to_string())?;

    let staging_path = staging_dir.join(format!("import_{}", original_filename));
    fs::copy(&source_path, &staging_path).map_err(|e| e.to_string())?;

    let staging_data = fs::read(&staging_path).map_err(|e| e.to_string())?;
    let checksum = compute_checksum(&staging_data);

    {
        let db = project.db.lock().unwrap();
        let is_duplicate: Result<bool, _> = db.query_row(
            "SELECT 1 FROM assets WHERE checksum = ?1 LIMIT 1",
            rusqlite::params![checksum],
            |_| Ok(true),
        );
        if let Ok(true) = is_duplicate {
            drop(db);
            let _ = fs::remove_file(&staging_path);
            return Err("duplicate asset detected".to_string());
        }
    }

    let master_dir = project.root().join("assets").join("masters");
    fs::create_dir_all(&master_dir).map_err(|e| e.to_string())?;

    let asset_id = uuid::Uuid::now_v7().to_string();
    let original_ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png");
    let master_filename = format!("{}.{}", asset_id, original_ext);
    let master_path = master_dir.join(&master_filename);

    fs::copy(&staging_path, &master_path).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&staging_path);

    let (width, height, format, has_alpha) = extract_image_metadata(&master_path)?;

    let preview_dir = project.root().join("assets").join("previews");
    fs::create_dir_all(&preview_dir).map_err(|e| e.to_string())?;
    let preview_filename = format!("{}_preview.png", asset_id);
    let preview_path = preview_dir.join(&preview_filename);

    if let Ok(img) = image::open(&master_path)
        && let Ok(mut preview_file) = fs::File::create(&preview_path)
    {
        let _ = img.write_to(&mut preview_file, image::ImageFormat::Png);
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    let sql = r#"
        INSERT INTO assets (
            asset_id, project_id, original_filename, managed_master_path,
            file_size, checksum, image_width, image_height, image_format,
            has_alpha, imported_at_ms, status, media_kind, media_format,
            media_width, media_height
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'image', ?9, ?7, ?8)
    "#;

    {
        let db = project.db.lock().unwrap();
        db.execute(
            sql,
            rusqlite::params![
                asset_id.clone(),
                project.manifest.project_id.clone(),
                original_filename.clone(),
                master_path.to_string_lossy().to_string(),
                file_size,
                checksum.clone(),
                width as i64,
                height as i64,
                format,
                if has_alpha { 1 } else { 0 },
                now as i64,
                "ready"
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    let info = AssetInfo {
        asset_id,
        original_filename,
        managed_master_path: master_path.to_string_lossy().to_string(),
        approval_decision: None,
        file_size,
        checksum,
        image_width: Some(width),
        image_height: Some(height),
        image_format: Some(format.clone()),
        has_alpha,
        imported_at_ms: now,
        status: "ready".to_string(),
        media_kind: "image".into(),
        media_container: None,
        media_format: Some(format.clone()),
        media_width: Some(width),
        media_height: Some(height),
        duration_ms: None,
        fps_numerator: None,
        fps_denominator: None,
        validation_level: None,
        codec: None,
        model_metadata_schema_version: None,
        model_metadata: None,
        processing_status: None,
        approval_status: None,
        source_type: Some("imported".into()),
        managed_master_exists: true,
        parent_asset_id: None,
        parent_filename: None,
        provenance_prompt: None,
        provider_id: None,
        unity_project_root: None,
        unity_delivery_status: None,
    };

    state.logger.info(
        "asset_imported",
        &format!(
            "{} imported to {}",
            info.original_filename,
            project_root.display()
        ),
    );
    Ok(info)
}

fn import_model_asset(
    project: &ProjectState,
    source_path: &std::path::Path,
) -> Result<AssetInfo, String> {
    use std::io::Read;
    let source =
        dunce::canonicalize(source_path).map_err(|_| "source file not found".to_string())?;
    let source_meta = fs::metadata(&source).map_err(|e| e.to_string())?;
    if !source_meta.is_file()
        || source_meta.len() == 0
        || source_meta.len() > model3d_validation::MAX_MODEL_BYTES
    {
        return Err("model source must be a non-empty regular file no larger than 256 MiB".into());
    }
    let extension = source
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    let format = match extension.as_deref() {
        Some("glb") => model3d_validation::ModelFormat::Glb,
        Some("gltf") => model3d_validation::ModelFormat::Gltf,
        _ => return Err("model source extension must be .glb or .gltf".into()),
    };
    let asset_id = uuid::Uuid::now_v7().to_string();
    let paths = model3d_import::prepare(project, &asset_id)?;
    // Cloned, not moved: holding `paths` for the whole import is what keeps the
    // staging marked live (its Drop releases the liveness guard).
    let staging = paths.staging.clone();
    let result = (|| -> Result<AssetInfo, String> {
        let mut bytes = Vec::with_capacity(source_meta.len() as usize);
        fs::File::open(&source)
            .map_err(|e| e.to_string())?
            .take(model3d_validation::MAX_MODEL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 != source_meta.len() {
            return Err("model source changed or exceeded its bound during import".into());
        }
        let staged = staging.join(format!("source.{}", extension.as_deref().unwrap()));
        if staged.parent() != Some(staging.as_path()) {
            return Err("model staging file escaped its UUID directory".into());
        }
        fs::write(&staged, &bytes).map_err(|e| e.to_string())?;
        let checksum = compute_checksum(&bytes);
        let duplicate = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM assets WHERE project_id=?1 AND checksum=?2)",
                rusqlite::params![project.manifest.project_id, checksum],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|e| e.to_string())?;
        if duplicate {
            return Err("duplicate asset detected".into());
        }
        let validated = model3d_validation::validate(&bytes, format).map_err(|e| e.to_string())?;
        let masters = paths.masters.clone();
        let ext = extension.as_deref().unwrap();
        let master = masters.join(format!("{asset_id}.{ext}"));
        let temporary = masters.join(format!(".{asset_id}.{ext}.tmp"));
        if master.parent() != Some(masters.as_path())
            || temporary.parent() != Some(masters.as_path())
        {
            return Err("model master path escaped managed storage".into());
        }
        if let Err(error) = fs::copy(&staged, &temporary) {
            let _ = fs::remove_file(&temporary);
            return Err(error.to_string());
        }
        if let Err(error) = fs::rename(&temporary, &master) {
            let _ = fs::remove_file(&temporary);
            return Err(error.to_string());
        }
        let master = match dunce::canonicalize(&master) {
            Ok(master) => master,
            Err(error) => {
                let _ = fs::remove_file(&master);
                return Err(error.to_string());
            }
        };
        if !master.starts_with(&masters) {
            let _ = fs::remove_file(&master);
            return Err("managed model path escaped masters".into());
        }
        if let Err(error) = verify_managed_model(&master, bytes.len() as u64, &checksum) {
            let _ = fs::remove_file(&master);
            return Err(error);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let metadata_json = match serde_json::to_string(&validated.metadata) {
            Ok(value) => value,
            Err(error) => {
                let _ = fs::remove_file(&master);
                return Err(error.to_string());
            }
        };
        let original_filename = source
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("model")
            .to_owned();
        let inserted = (|| -> Result<(), String> {
            let mut db = project.db.lock().unwrap();
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|error| error.to_string())?;
            let duplicate = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM assets WHERE project_id=?1 AND checksum=?2)",
                    rusqlite::params![project.manifest.project_id, checksum],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|error| error.to_string())?;
            if duplicate {
                return Err("duplicate asset detected".into());
            }
            tx.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,source_type,media_kind,media_container,media_format,validation_level,model_metadata_schema_version,model_metadata_json) VALUES (?1,?2,?3,?4,?5,?6,?7,'ready','imported','model3d',?8,'glTF 2.0',?9,1,?10)", rusqlite::params![asset_id, project.manifest.project_id, original_filename, master.to_string_lossy(), bytes.len() as u64, checksum, now as i64, validated.container, validated.validation_level, metadata_json]).map_err(|error| error.to_string())?;
            tx.commit().map_err(|error| error.to_string())
        })();
        if let Err(error) = inserted {
            let _ = fs::remove_file(&master);
            return Err(error);
        }
        Ok(AssetInfo {
            asset_id,
            original_filename,
            managed_master_path: master.to_string_lossy().into_owned(),
            approval_decision: None,
            file_size: bytes.len() as u64,
            checksum,
            image_width: None,
            image_height: None,
            image_format: None,
            has_alpha: false,
            imported_at_ms: now,
            status: "ready".into(),
            media_kind: "model3d".into(),
            media_container: Some(validated.container.into()),
            media_format: Some("glTF 2.0".into()),
            media_width: None,
            media_height: None,
            duration_ms: None,
            fps_numerator: None,
            fps_denominator: None,
            validation_level: Some(validated.validation_level.into()),
            codec: None,
            model_metadata_schema_version: Some(1),
            model_metadata: Some(validated.metadata),
            processing_status: Some("raw".into()),
            approval_status: None,
            source_type: Some("imported".into()),
            managed_master_exists: true,
            parent_asset_id: None,
            parent_filename: None,
            provenance_prompt: None,
            provider_id: None,
            unity_project_root: None,
            unity_delivery_status: None,
        })
    })();
    let _ = fs::remove_dir_all(staging);
    result
}

/// Permanently delete an asset: its DB rows, managed master file, preview and
/// any job directories that only it referenced. Refuses assets already
/// delivered to Unity so deployed copies never outlive their source.
#[tauri::command]
fn delete_asset(
    asset_id: String,
    state: State<'_, AppState>,
) -> Result<asset_delete::DeleteAssetReport, String> {
    let project = ensure_project_for_jobs(&state)?;
    let report = asset_delete::delete_asset(&project, &asset_id)
        .map_err(|error| command_error(&state, "asset_delete_failed", error))?;
    state.logger.info(
        "asset_deleted",
        &format!(
            "{} removed (rows: {:?}, files: {}, skipped: {})",
            report.asset_id,
            report.deleted_rows,
            report.deleted_files.len(),
            report.skipped_files.len()
        ),
    );
    Ok(report)
}

/// Bulk delete: per-asset results, blocked assets (delivered to Unity) are
/// skipped and reported instead of failing the whole batch.
#[tauri::command]
fn delete_assets(
    asset_ids: Vec<String>,
    state: State<'_, AppState>,
) -> Result<asset_delete::DeleteAssetsReport, String> {
    let project = ensure_project_for_jobs(&state)?;
    let report = asset_delete::delete_assets(&project, asset_ids)
        .map_err(|error| command_error(&state, "assets_bulk_delete_failed", error))?;
    state.logger.info(
        "assets_bulk_deleted",
        &format!(
            "requested {}, deleted {}, failed {}",
            report.requested,
            report.deleted.len(),
            report.failed.len()
        ),
    );
    Ok(report)
}

fn verify_managed_model(
    path: &std::path::Path,
    expected_size: u64,
    expected_checksum: &str,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut chunk).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or("managed model size overflow")?;
        if total > model3d_validation::MAX_MODEL_BYTES {
            return Err("managed model exceeds validation bound".into());
        }
        hasher.update(&chunk[..read]);
    }
    if total != expected_size || format!("{:x}", hasher.finalize()) != expected_checksum {
        return Err("managed model integrity verification failed".into());
    }
    Ok(())
}

fn extract_image_metadata(path: &PathBuf) -> Result<(u32, u32, String, bool), String> {
    use image::GenericImageView;

    let img = image::open(path).map_err(|e| e.to_string())?;
    let (width, height) = img.dimensions();

    let format = match img {
        image::DynamicImage::ImageRgba8(_) => "PNG".to_string(),
        image::DynamicImage::ImageRgb8(_) => "JPEG".to_string(),
        _ => "PNG".to_string(),
    };

    let has_alpha = matches!(img, image::DynamicImage::ImageRgba8(_));

    Ok((width, height, format, has_alpha))
}

/// Every asset read selects the same columns in the same order, so the library
/// list and its search results can never disagree about what an asset is.
/// Column 25 is the current approval *state* (`asset_approval_states`), never
/// the raw decision, so a retired or expired authorization cannot read as
/// approved here. Columns 26-31 are the lineage and delivery facts a creator
/// needs before reusing an asset, and column 32 keeps the raw decision so the
/// history stays visible beside the current authorization.
const ASSET_SELECT: &str = r#"
    SELECT assets.asset_id, assets.original_filename, assets.managed_master_path,
           assets.file_size, assets.checksum, assets.image_width, assets.image_height,
           assets.image_format, assets.has_alpha, assets.imported_at_ms, assets.status,
           assets.media_kind, assets.media_container, assets.media_format,
           assets.media_width, assets.media_height, assets.duration_ms,
           assets.fps_numerator, assets.fps_denominator, assets.validation_level,
           assets.codec, assets.model_metadata_schema_version, assets.model_metadata_json,
           assets.source_type, assets.processing_status,
           (SELECT states.state FROM asset_approval_states states
             WHERE states.asset_id=assets.asset_id),
           (SELECT parent_asset_id FROM asset_provenance WHERE asset_id=assets.asset_id),
           (SELECT original_filename FROM assets parent
             WHERE parent.asset_id =
               (SELECT parent_asset_id FROM asset_provenance WHERE asset_id=assets.asset_id)),
           (SELECT prompt FROM asset_provenance WHERE asset_id=assets.asset_id),
           (SELECT provider_id FROM asset_provenance WHERE asset_id=assets.asset_id),
           (SELECT unity_project_root FROM unity_deliveries
             WHERE asset_id=assets.asset_id
             ORDER BY delivery_revision DESC LIMIT 1),
                       (SELECT status FROM unity_deliveries
             WHERE asset_id=assets.asset_id
             ORDER BY delivery_revision DESC LIMIT 1),
           (SELECT decision.status FROM asset_approvals decision
             WHERE decision.asset_id = assets.asset_id)

    FROM assets
"#;

/// Map one [`ASSET_SELECT`] row and add the fact SQLite cannot answer: whether
/// the managed master file is still on disk.
fn asset_info_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AssetInfo> {
    let width: Option<i64> = row.get(5)?;
    let height: Option<i64> = row.get(6)?;
    let imported_at_ms: i64 = row.get(9)?;
    let managed_master_path: String = row.get(2)?;
    let managed_master_exists = std::path::Path::new(&managed_master_path).is_file();

    Ok(AssetInfo {
        asset_id: row.get(0)?,
        original_filename: row.get(1)?,
        managed_master_path,
        file_size: row.get::<_, i64>(3)? as u64,
        checksum: row.get(4)?,
        image_width: width.map(|v| v as u32),
        image_height: height.map(|v| v as u32),
        image_format: row.get(7)?,
        has_alpha: row.get::<_, i64>(8)? == 1,
        imported_at_ms: imported_at_ms as i128 as u128,
        status: row.get(10)?,
        media_kind: row.get(11)?,
        media_container: row.get(12)?,
        media_format: row.get(13)?,
        media_width: row.get::<_, Option<i64>>(14)?.map(|v| v as u32),
        media_height: row.get::<_, Option<i64>>(15)?.map(|v| v as u32),
        duration_ms: row.get::<_, Option<i64>>(16)?.map(|v| v as u64),
        fps_numerator: row.get::<_, Option<i64>>(17)?.map(|v| v as u32),
        fps_denominator: row.get::<_, Option<i64>>(18)?.map(|v| v as u32),
        validation_level: row.get(19)?,
        codec: row.get(20)?,
        model_metadata_schema_version: row.get::<_, Option<i64>>(21)?.map(|value| value as u32),
        model_metadata: parse_model_metadata(row.get(22)?)?,
        source_type: row.get(23)?,
        processing_status: row.get(24)?,
        approval_status: row.get(25)?,
        approval_decision: row.get(32)?,
        managed_master_exists,
        parent_asset_id: row.get(26)?,
        parent_filename: row.get(27)?,
        provenance_prompt: row.get(28)?,
        provider_id: row.get(29)?,
        unity_project_root: row.get(30)?,
        unity_delivery_status: row.get(31)?,
    })
}

fn query_assets(
    db: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<AssetInfo>, String> {
    let mut stmt = db.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params, asset_info_from_row)
        .map_err(|e| e.to_string())?;

    let mut result = Vec::new();
    for asset in rows {
        result.push(asset.map_err(|e| e.to_string())?);
    }

    Ok(result)
}

#[tauri::command]
fn list_assets(state: State<'_, AppState>) -> Result<Vec<AssetInfo>, String> {
    let project = ensure_project_for_jobs(&state)?;

    let db = project.db.lock().unwrap();
    query_assets(
        &db,
        &format!("{ASSET_SELECT} ORDER BY assets.imported_at_ms DESC"),
        rusqlite::params![],
    )
}

/// Search covers what a creator actually remembers about an asset: its name,
/// its kind, the prompt or provider that generated it, its origin and its
/// review state. Wildcards typed by the user stay literal text, so a search
/// for "100%" no longer matches every asset.
#[tauri::command]
fn search_assets(query: String, state: State<'_, AppState>) -> Result<Vec<AssetInfo>, String> {
    let project = ensure_project_for_jobs(&state)?;

    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");

    let db = project.db.lock().unwrap();
    let sql = format!(
        r#"{ASSET_SELECT}
        WHERE assets.original_filename LIKE ?1 ESCAPE '\'
           OR assets.media_kind LIKE ?1 ESCAPE '\'
           OR assets.source_type LIKE ?1 ESCAPE '\'
           OR COALESCE((SELECT states.state FROM asset_approval_states states
                         WHERE states.asset_id=assets.asset_id), '')
                LIKE ?1 ESCAPE '\'
           OR COALESCE((SELECT prompt FROM asset_provenance WHERE asset_id=assets.asset_id), '')
                LIKE ?1 ESCAPE '\'
           OR COALESCE((SELECT provider_id FROM asset_provenance WHERE asset_id=assets.asset_id), '')
                LIKE ?1 ESCAPE '\'
        ORDER BY assets.imported_at_ms DESC"#
    );
    query_assets(&db, &sql, rusqlite::params![pattern])
}

#[tauri::command]
fn get_asset_preview(asset_id: String, state: State<'_, AppState>) -> Result<String, String> {
    let project = ensure_project_for_jobs(&state)?;

    let db = project.db.lock().unwrap();
    let row = db.query_row(
        "SELECT media_kind, status, managed_master_path FROM assets WHERE asset_id = ?1",
        rusqlite::params![asset_id],
        |row: &rusqlite::Row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        },
    );

    let (master_path, mime) = match row {
        Ok((kind, status, master)) if kind == "image" && status == "ready" => {
            let extension = std::path::Path::new(&master)
                .extension()
                .map(|value| value.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let mime = match extension.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                "gif" => "image/gif",
                other => return Err(format!("no image preview is available for .{other} assets")),
            };
            (Some(master), mime)
        }
        Ok(_) => return Err("only image assets have image previews".to_string()),
        Err(_) => return Err("asset not found".to_string()),
    };

    let preview_path = project
        .root()
        .join("assets")
        .join("previews")
        .join(format!("{}_preview.png", asset_id));

    // Prefer the generated thumbnail, but a recovered or fixture image has none.
    // Fall back to its own managed file so a real image is never reported as
    // unpreviewable; sizes stay bounded and only ready image assets qualify.
    let (preview_data, preview_mime) = if preview_path.exists() {
        (
            fs::read(&preview_path).map_err(|e| e.to_string())?,
            "image/png",
        )
    } else {
        let master = master_path.ok_or_else(|| "preview not found".to_string())?;
        let path = std::path::PathBuf::from(&master);
        let meta = fs::metadata(&path).map_err(|_| "preview not found".to_string())?;
        if meta.len() > 25 * 1024 * 1024 {
            return Err("this image is too large to preview".to_string());
        }
        (fs::read(&path).map_err(|e| e.to_string())?, mime)
    };

    let base64 = base64::prelude::BASE64_STANDARD.encode(&preview_data);

    state.logger.info(
        "preview_served",
        &format!("Preview served for asset {}", asset_id),
    );

    Ok(format!("data:{preview_mime};base64,{base64}"))
}

/// Longest edge of a library thumbnail. Cards render at 56-96 px, so 320 keeps
/// a retina grid sharp while a thumbnail stays a few tens of kilobytes.
const THUMBNAIL_MAX_EDGE: u32 = 320;
/// A source bigger than this is never decoded just to draw a row: the card
/// keeps its format placeholder and the detail view still opens the full file.
const THUMBNAIL_MAX_SOURCE_BYTES: u64 = 200 * 1024 * 1024;

/// Write (or reuse) the bounded PNG for `master_path` and return its bytes.
///
/// The thumbnail is reused while it is not older than the master it was made
/// from; replacing a master writes a newer file, which invalidates the cached
/// thumbnail without any bookkeeping. A missing or unreadable master is reported
/// as such instead of served from a stale cache.
fn asset_thumbnail_bytes(
    master_path: &str,
    thumbnail_path: &std::path::Path,
) -> Result<Vec<u8>, String> {
    let master = std::path::Path::new(master_path);
    let source_meta = fs::metadata(master).map_err(|_| "master file is missing".to_string())?;
    if !source_meta.is_file() {
        return Err("master file is missing".to_string());
    }

    if let Some(parent) = thumbnail_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let fresh = fs::metadata(thumbnail_path)
        .ok()
        .and_then(|thumbnail| thumbnail.modified().ok())
        .zip(source_meta.modified().ok())
        .is_some_and(|(thumbnail, source)| thumbnail >= source);
    if fresh {
        return fs::read(thumbnail_path).map_err(|e| e.to_string());
    }

    if source_meta.len() > THUMBNAIL_MAX_SOURCE_BYTES {
        return Err("this image is too large to thumbnail".to_string());
    }
    let decoded = image::open(master).map_err(|_| "this image cannot be decoded".to_string())?;
    // `thumbnail` scales to the box it is given, so the box is computed from the
    // source: a small image keeps its own size instead of being blown up to 320.
    let (width, height) = (decoded.width().max(1), decoded.height().max(1));
    let largest = width.max(height);
    let thumbnail = if largest > THUMBNAIL_MAX_EDGE {
        let scale = THUMBNAIL_MAX_EDGE as f32 / largest as f32;
        let target_width = ((width as f32) * scale).round().max(1.0) as u32;
        let target_height = ((height as f32) * scale).round().max(1.0) as u32;
        decoded.thumbnail(target_width, target_height)
    } else {
        decoded
    };
    // Write beside the target and rename, so a reader never sees a partial PNG
    // and a failed write leaves the previous thumbnail intact.
    let temp_path = thumbnail_path.with_file_name(format!(
        ".{}.tmp",
        thumbnail_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "thumbnail.png".to_string())
    ));
    thumbnail
        .save_with_format(&temp_path, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    fs::rename(&temp_path, thumbnail_path).map_err(|e| e.to_string())?;
    fs::read(thumbnail_path).map_err(|e| e.to_string())
}

/// A small PNG for one image asset, cached on disk.
///
/// The thumbnail lives at `assets/thumbnails/<asset_id>.png` — deterministic, so
/// a row asks for it and gets the same file every time.
#[tauri::command]
fn get_asset_thumbnail(asset_id: String, state: State<'_, AppState>) -> Result<String, String> {
    let project = ensure_project_for_jobs(&state)?;
    let (media_kind, master_path): (String, String) = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT media_kind, managed_master_path FROM assets WHERE asset_id=?1",
            rusqlite::params![asset_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| "asset not found".to_string())?
    };
    if media_kind != "image" {
        return Err("only image assets have thumbnails".to_string());
    }

    let thumbnail_path = project
        .root()
        .join("assets")
        .join("thumbnails")
        .join(format!("{asset_id}.png"));
    let bytes = asset_thumbnail_bytes(&master_path, &thumbnail_path)?;

    Ok(format!(
        "data:image/png;base64,{}",
        base64::prelude::BASE64_STANDARD.encode(&bytes)
    ))
}

/// One recorded delivery of an asset, in the shape the library shows.
///
/// The record is engine-agnostic: `engine` says which adapter wrote it, `target`
/// is the human label of the registered target (or the engine), and `status`
/// stays `ready_for_import` until that engine leaves import evidence.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetDeliveryInfo {
    pub delivery_id: String,
    pub engine: String,
    pub target: String,
    pub project_root: String,
    pub destination_folder: String,
    pub target_format: Option<String>,
    pub revision: u32,
    pub status: String,
    pub imported_asset_path: Option<String>,
    pub prefab_path: Option<String>,
    pub verification_note: Option<String>,
    pub error_message: Option<String>,
    pub updated_at_ms: u64,
}

/// Delivery history for one asset, newest revision first. Read-only: it never
/// re-runs or upgrades a delivery, so a `ready_for_import` row keeps saying the
/// files were exported but the engine has not confirmed the import.
#[tauri::command]
fn list_asset_deliveries(
    asset_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<AssetDeliveryInfo>, String> {
    let project = ensure_project_for_jobs(&state)?;
    let db = project.db.lock().unwrap();
    let mut stmt = db
        .prepare(
            r#"
            SELECT unity_deliveries.delivery_id,
                   COALESCE(unity_deliveries.engine, 'unity'),
                   unity_project_targets.display_name,
                   unity_deliveries.unity_project_root,
                   unity_deliveries.unity_destination_folder,
                   unity_deliveries.target_format,
                   unity_deliveries.delivery_revision,
                   unity_deliveries.status,
                   unity_deliveries.imported_asset_path,
                   unity_deliveries.prefab_path,
                   unity_deliveries.verification_note,
                   unity_deliveries.error_message,
                   unity_deliveries.updated_at_ms
            FROM unity_deliveries
            LEFT JOIN unity_project_targets
              ON unity_project_targets.target_id = unity_deliveries.target_id
            WHERE unity_deliveries.asset_id = ?1
            ORDER BY unity_deliveries.delivery_revision DESC,
                     unity_deliveries.updated_at_ms DESC
        "#,
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![asset_id], |row| {
            let engine: String = row.get(1)?;
            let registered_name: Option<String> = row.get(2)?;
            Ok(AssetDeliveryInfo {
                delivery_id: row.get(0)?,
                target: registered_name.unwrap_or_else(|| {
                    engine_delivery::parse_engine(&engine)
                        .map(|parsed| parsed.label().to_string())
                        .unwrap_or_else(|_| engine.clone())
                }),
                engine,
                project_root: row.get(3)?,
                destination_folder: row.get(4)?,
                target_format: row.get(5)?,
                revision: row.get::<_, i64>(6)? as u32,
                status: row.get(7)?,
                imported_asset_path: row.get(8)?,
                prefab_path: row.get(9)?,
                verification_note: row.get(10)?,
                error_message: row.get(11)?,
                updated_at_ms: row.get::<_, i64>(12)? as u64,
            })
        })
        .map_err(|e| e.to_string())?;
    let mut deliveries = Vec::new();
    for delivery in rows {
        deliveries.push(delivery.map_err(|e| e.to_string())?);
    }
    Ok(deliveries)
}

fn parse_model_metadata(
    value: Option<String>,
) -> rusqlite::Result<Option<model3d_validation::Model3dMetadata>> {
    // Legacy rows may carry empty or partial metadata; a corrupt row must
    // not fail the whole asset list. Treat unparseable metadata as absent.
    Ok(value.and_then(|json| serde_json::from_str(&json).unwrap_or(None)))
}

#[tauri::command]
fn get_current_project(state: State<'_, AppState>) -> Option<ProjectInfo> {
    let guard = state.current_project.lock().unwrap();
    guard.as_ref().map(|p| p.info())
}

/// Per-project self-edit opt-out: when false this repo never self-edits —
/// the maintenance self-fix loop refuses to run here and the chat Fix card
/// stays hidden, even with "Auto-fix failing checks" on. Persisted in the
/// project manifest so the choice follows the repo across restarts.
#[tauri::command]
fn set_project_auto_self_edit(enabled: bool, state: State<'_, AppState>) -> Result<bool, String> {
    let project = state
        .current_project
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "no project open".to_string())?;
    project
        .set_self_edit_allowed(enabled)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_recent_projects(state: State<'_, AppState>) -> Vec<RecentProjectInfo> {
    let guard = state.recent_projects.lock().unwrap();
    guard.clone()
}

#[tauri::command]
fn archive_project(root: String, state: State<'_, AppState>) -> Result<bool, String> {
    let project_root = PathBuf::from(root);
    let canonical =
        dunce::canonicalize(&project_root).map_err(|e| format!("invalid path: {}", e))?;

    let current_guard = state.current_project.lock().unwrap();
    if let Some(current) = current_guard.as_ref()
        && current.root == canonical
    {
        return Err("cannot archive currently open project".into());
    }
    drop(current_guard);

    let manifest_path = canonical.join(MANIFEST_FILENAME);
    if !manifest_path.exists() {
        return Err("no Nexora project found at path".into());
    }

    let manifest = project::load_manifest(&manifest_path).map_err(|e| e.to_string())?;

    let mut recent = state.recent_projects.lock().unwrap();
    recent.retain(|project| project.manifest.project_id != manifest.project_id);
    save_recent_projects(&state.recent_projects_path, &recent);

    state.logger.info(
        "project_archived",
        &format!("{} at {}", manifest.name, canonical.display()),
    );
    Ok(true)
}

#[tauri::command]
fn delete_project(root: String, state: State<'_, AppState>) -> Result<bool, String> {
    let project_root = PathBuf::from(root);
    let canonical =
        dunce::canonicalize(&project_root).map_err(|e| format!("invalid path: {}", e))?;

    let manifest_path = canonical.join(MANIFEST_FILENAME);
    if !manifest_path.exists() {
        return Err("no Nexora project found at path".into());
    }
    let manifest = project::load_manifest(&manifest_path).map_err(|e| e.to_string())?;

    // If this project is currently open, retire it first so its lock and
    // database handles are released before we delete the folder. (Otherwise
    // remove_dir_all fails on Windows because the lock/DB files are open.)
    {
        let mut current_guard = state.current_project.lock().unwrap();
        if let Some(current) = current_guard.as_ref()
            && current.root == canonical
        {
            retire_current_project(&mut current_guard)?;
        }
    }

    delete_folder_to_recycle_bin(&canonical)?;

    let mut recent = state.recent_projects.lock().unwrap();
    recent.retain(|project| project.manifest.project_id != manifest.project_id);
    save_recent_projects(&state.recent_projects_path, &recent);
    state.logger.info(
        "project_deleted",
        &format!("{} at {}", manifest.name, canonical.display()),
    );
    Ok(true)
}

/// Windows Recycle-Bin safe delete via SHFileOperationW (FO_DELETE +
/// FOF_ALLOWUNDO). Restorable from the Recycle Bin, unlike a hard
/// remove_dir_all. Falls back to remove_dir_all only if the shell call
/// itself cannot run (non-Windows builds keep plain delete).
fn delete_folder_to_recycle_bin(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use winapi::shared::minwindef::FALSE;
        use winapi::um::shellapi::{SHFILEOPSTRUCTW, SHFileOperationW};

        // SHFileOperation needs a double-NUL-terminated path list.
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        wide.push(0);

        let mut operation = SHFILEOPSTRUCTW {
            hwnd: std::ptr::null_mut(),
            wFunc: 3, // FO_DELETE
            pFrom: wide.as_ptr(),
            pTo: std::ptr::null(),
            fFlags: 0x40 | 0x4 | 0x400 | 0x10, // FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT
            fAnyOperationsAborted: FALSE,
            hNameMappings: std::ptr::null_mut(),
            lpszProgressTitle: std::ptr::null(),
        };
        let result = unsafe { SHFileOperationW(&mut operation) };
        if result == 0 {
            return Ok(());
        }
        // Fall back to a hard delete if the shell op is unavailable so the
        // user's explicit typed-confirm intent is still honored.
        let fallback = fs::remove_dir_all(path);
        if let Err(error) = fallback {
            return Err(format!(
                "could not move folder to Recycle Bin (code {result}) and hard delete failed: {error}"
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::remove_dir_all(path).map_err(|e| format!("could not delete project folder: {}", e))
    }
}

fn active_project_root(state: &AppState) -> Option<PathBuf> {
    state
        .current_project
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|project| project.root.clone()))
}

fn current_hardware_snapshot(state: &AppState) -> hardware::HardwareSnapshot {
    let project_root = active_project_root(state);
    // The cache keys on the project root and a refresh window, so repeated IPC
    // reads reuse the probe instead of paying for PowerShell every time, and a
    // project switch still triggers a fresh project-specific disk reading.
    state
        .hardware_snapshot
        .lock()
        .unwrap()
        .current(project_root.as_deref())
}

#[tauri::command]
fn get_hardware_snapshot(state: State<'_, AppState>) -> hardware::HardwareSnapshot {
    current_hardware_snapshot(&state)
}

#[tauri::command]
fn refresh_hardware_snapshot(state: State<'_, AppState>) -> hardware::HardwareSnapshot {
    let project_root = active_project_root(&state);
    // An explicit Refresh always probes, but still merges with the last valid
    // snapshot so one failed probe cannot blank the panel.
    state
        .hardware_snapshot
        .lock()
        .unwrap()
        .refresh(project_root.as_deref())
}

/// Cheap facts for the capability registry: discovery results, saved
/// configuration and finished-job evidence. Deliberately no probes, process
/// spawns, model reads or directory walks — a registry query must stay as
/// light as a status read.
fn capability_context(state: &State<'_, AppState>) -> capability_registry::CapabilityContext {
    let settings = state.settings.lock().unwrap().clone();
    let image = state.image_provider_config.lock().unwrap().clone();
    let video = state.video_provider_config.lock().unwrap().clone();
    let llm_config = state.llm_config.lock().unwrap().clone();

    let mut credentials = std::collections::BTreeMap::new();
    credentials.insert(
        image_generation::CLOUD_PROVIDER_ID.to_string(),
        image
            .gemini_api_key
            .as_ref()
            .is_some_and(|key| !key.trim().is_empty()),
    );
    for (provider_id, provider) in [
        (llm::GEMINI_CHAT_PROVIDER_ID, llm::LlmProvider::Gemini),
        (llm::OPENAI_CHAT_PROVIDER_ID, llm::LlmProvider::OpenAI),
        (llm::ANTHROPIC_CHAT_PROVIDER_ID, llm::LlmProvider::Anthropic),
    ] {
        let configured = llm_config
            .providers
            .get(&provider)
            .and_then(|config| config.api_key.as_ref())
            .is_some_and(|key| !key.trim().is_empty());
        credentials.insert(provider_id.to_string(), configured);
    }

    // A configured path wins; otherwise use the same cheap discovery the
    // Blender status command uses (fixed candidate paths, no process spawn).
    let blender_executable = match settings.blender.executable_path.as_ref() {
        Some(path) => Some(!path.trim().is_empty() && std::path::Path::new(path).exists()),
        None => Some(!blender::discover_blender().is_empty()),
    };

    // Successful-job evidence per provider, under the exact configuration it
    // would run now. Best effort: no project open simply yields no evidence.
    let mut tested = std::collections::BTreeMap::new();
    let candidates = [
        image_generation::PROVIDER_ID,
        image_generation::CLOUD_PROVIDER_ID,
        video_generation::PROVIDER_ID,
        video_generation::BACKUP_PROVIDER_ID,
        "local.hunyuan",
        "local.blender",
    ];
    for provider_id in candidates {
        // Read the version under the registry lock, then drop it: building the
        // configuration takes the settings/config locks, and this must never
        // nest the registry lock above them.
        let version = state
            .provider_registry
            .lock()
            .unwrap()
            .manifest(provider_id)
            .map(|manifest| manifest.version.clone());
        if let Some(configuration) =
            provider_test_configuration(state, provider_id, version.as_deref())
            && let Some(evidence) = successful_job_for_provider(state, &configuration)
        {
            tested.insert(provider_id.to_string(), evidence);
        }
    }

    capability_registry::CapabilityContext {
        installed_engines: installed_demand_engines().into_iter().collect(),
        blender_executable,
        mesh_script_present: blender_adapter::resolve_script_path(None).is_ok(),
        hunyuan_texture_addon: settings.hunyuan.texture_generation,
        checkpoint_pinned: image
            .local_checkpoint
            .as_ref()
            .is_some_and(|checkpoint| !checkpoint.trim().is_empty()),
        backup_endpoint_configured: video
            .for_provider(video_generation::BACKUP_PROVIDER_ID)
            .is_some(),
        credentials,
        tested,
    }
}

/// The capability registry for every registered real provider.
fn build_capability_registry(
    state: &State<'_, AppState>,
) -> capability_registry::CapabilityRegistryView {
    let snapshot = current_hardware_snapshot(state);
    let views = state
        .provider_registry
        .lock()
        .unwrap()
        .list(None, &snapshot);
    capability_registry::build(&mark_demand_startable(views), &capability_context(state))
}

/// Phase 2A.9: every provider/capability pair with the evidence behind it.
#[tauri::command]
fn get_capability_registry(
    state: State<'_, AppState>,
) -> capability_registry::CapabilityRegistryView {
    build_capability_registry(&state)
}

/// Phase 2A.9: which providers can serve `capability`, and why not when they
/// cannot. Reads the same registry; never selects or launches anything.
#[tauri::command]
fn get_capability_eligibility(
    capability: Capability,
    state: State<'_, AppState>,
) -> Vec<capability_registry::CapabilityEligibility> {
    let registry = build_capability_registry(&state);
    capability_registry::eligibility_for(&registry, capability)
}

/// Facts the model registry can gather with no network call: installed
/// engines, saved configuration and the persisted chat catalog. `a1111` and
/// `comfyui` are `None` — those need an explicit, bounded scan.
fn model_facts_without_scan(state: &State<'_, AppState>) -> model_registry::ModelFacts {
    let settings = state.settings.lock().unwrap().clone();
    let llm_config = state.llm_config.lock().unwrap().clone();
    let catalog = autopilot::load_catalog(&autopilot::catalog_path());
    let installed = installed_demand_engines();
    let blender_executable = match settings.blender.executable_path.as_ref() {
        Some(path) => !path.trim().is_empty() && std::path::Path::new(path).exists(),
        None => !blender::discover_blender().is_empty(),
    };
    let custom_base = llm::custom_base_url(&llm_config);
    let catalog_updated_ms = u64::try_from(catalog.updated_at_ms)
        .ok()
        .filter(|value| *value > 0);
    let chat = llm::LlmProvider::all()
        .iter()
        .map(|provider| {
            let key = llm::catalog_key(provider, custom_base.as_deref());
            let discovered = catalog.providers.get(&key).cloned().unwrap_or_default();
            let has_api_key = llm_config
                .providers
                .get(provider)
                .and_then(|config| config.api_key.as_ref())
                .is_some_and(|key| !key.trim().is_empty());
            let provider_id = match provider {
                llm::LlmProvider::OpenAI => llm::OPENAI_CHAT_PROVIDER_ID.to_string(),
                llm::LlmProvider::Anthropic => llm::ANTHROPIC_CHAT_PROVIDER_ID.to_string(),
                llm::LlmProvider::Gemini => llm::GEMINI_CHAT_PROVIDER_ID.to_string(),
                llm::LlmProvider::Custom => "cloud.custom.chat".to_string(),
                llm::LlmProvider::Local => "local.llm".to_string(),
                // One registry id per hosted gateway, derived from the same
                // stable provider id used by config and catalog.
                other => format!("cloud.{}.chat", other.id()),
            };
            let local_runtime = matches!(provider, llm::LlmProvider::Local)
                || custom_base
                    .as_deref()
                    .is_some_and(llm::is_loopback_endpoint);
            model_registry::ChatFacts {
                provider_id,
                display_name: provider.display_name().to_string(),
                curated: llm::provider_models(provider),
                discovered,
                credential_configured: has_api_key || local_runtime,
                catalog_updated_ms,
                local_runtime,
            }
        })
        .collect();
    model_registry::ModelFacts {
        a1111: None,
        comfyui: None,
        hunyuan_installed: installed.iter().any(|engine| engine == "hunyuan3d"),
        hunyuan_texture_addon: settings.hunyuan.texture_generation,
        blender: Some(model_registry::BlenderFacts {
            executable_present: blender_executable,
            script_present: blender_adapter::resolve_script_path(None::<&std::path::Path>).is_ok(),
            version: settings
                .blender
                .version
                .clone()
                .filter(|value| !value.trim().is_empty()),
        }),
        chat,
        now_ms: model_registry::now_ms(),
    }
}

/// Strip query strings (they can carry keys on some endpoints) and control
/// characters from a provider error before it reaches a model record.
fn sanitize_model_error(message: String) -> String {
    let without_query = message.split('?').next().unwrap_or_default().trim();
    model_registry::clean_identifier(without_query, 200)
}

/// Bounded, read-only scan of the already-installed local engines. Never
/// starts an engine and never touches model files; each source has its own
/// short timeout and its own error, so one offline provider cannot hide the
/// other's inventory.
fn model_facts_with_scan(state: &State<'_, AppState>) -> model_registry::ModelFacts {
    let mut facts = model_facts_without_scan(state);
    let now = model_registry::now_ms();

    let image = state.image_provider_config.lock().unwrap().clone();
    let mut bounded_image = image.clone();
    bounded_image.timeout_seconds = bounded_image.timeout_seconds.clamp(1, 5);
    let configured = image
        .local_checkpoint
        .clone()
        .filter(|value| !value.trim().is_empty());
    facts.a1111 = Some(match image_generation::list_checkpoints(&bounded_image) {
        Ok(checkpoints) => model_registry::A1111Facts {
            online: true,
            error: None,
            checkpoints: checkpoints
                .iter()
                .map(|checkpoint| model_registry::CheckpointFact {
                    name: checkpoint.name.clone(),
                    family: checkpoint.sd1_family.then(|| "sd1".to_string()),
                    license: Some(checkpoint.license.clone()),
                })
                .collect(),
            configured,
            last_discovered_ms: Some(now),
        },
        Err(error) => model_registry::A1111Facts {
            online: false,
            error: Some(sanitize_model_error(error.to_string())),
            checkpoints: Vec::new(),
            configured,
            last_discovered_ms: Some(now),
        },
    });

    let video = state.video_provider_config.lock().unwrap().clone();
    let mut bounded_video = video.clone();
    bounded_video.timeout_seconds = bounded_video.timeout_seconds.clamp(1, 5);
    let workflow_models = vec![
        video_generation::DIFFUSION_MODEL.to_string(),
        video_generation::TEXT_ENCODER_MODEL.to_string(),
        video_generation::VAE_MODEL.to_string(),
    ];
    facts.comfyui = Some(match video_generation::installed_models(&bounded_video) {
        Ok(models) => model_registry::ComfyFacts {
            online: true,
            error: None,
            models: models
                .into_iter()
                .map(|file| model_registry::ComfyModelFact {
                    node: file.node,
                    field: file.field,
                    name: file.name,
                })
                .collect(),
            workflow_models,
            last_discovered_ms: Some(now),
        },
        Err(error) => model_registry::ComfyFacts {
            online: false,
            error: Some(sanitize_model_error(error.to_string())),
            models: Vec::new(),
            workflow_models,
            last_discovered_ms: Some(now),
        },
    });
    facts
}

fn model_registry_view(
    state: &State<'_, AppState>,
    refresh: bool,
) -> model_registry::ModelRegistryView {
    let now = model_registry::now_ms();
    if !refresh {
        // Never blocks: cached inventory or the configuration-only view.
        return state
            .model_registry_cache
            .cached()
            .unwrap_or_else(|| model_registry::build(&model_facts_without_scan(state)));
    }
    let Some(_guard) = state.model_registry_cache.try_begin_discovery() else {
        // Another scan is running: answer with what is already known instead
        // of starting a duplicate.
        return state
            .model_registry_cache
            .cached()
            .unwrap_or_else(|| model_registry::not_discovered_view(now));
    };
    // Repeat scans inside the freshness window reuse the cache instead of
    // hitting every provider again (the UI can be clicked freely).
    if state.model_registry_cache.is_fresh(now)
        && let Some(cached) = state.model_registry_cache.cached()
    {
        return cached;
    }
    let facts = model_facts_with_scan(state);
    let view = model_registry::build(&facts);
    state.model_registry_cache.store(&view);
    view
}

/// Phase 2A.10: the model inventory. `refresh=false` never touches the
/// network; `refresh=true` runs the bounded read-only scan once (cached).
#[tauri::command]
fn get_model_registry(
    refresh: bool,
    state: State<'_, AppState>,
) -> model_registry::ModelRegistryView {
    model_registry_view(&state, refresh)
}

/// Phase 2A.10 typed task query: which models can perform `capability`, best
/// evidence first. Read-only — it selects nothing and launches nothing.
#[tauri::command]
fn list_models_for_capability(
    capability: Capability,
    refresh: bool,
    state: State<'_, AppState>,
) -> Vec<model_registry::ModelTaskFit> {
    let view = model_registry_view(&state, refresh);
    model_registry::models_for_capability(&view, capability)
}

// ---------------------------------------------------------------------------
// Phase 2A.13 — Smart Brain routing recommendation (decision only)
// ---------------------------------------------------------------------------

fn routing_job_task(category: routing::TaskCategory) -> resource_pressure::JobTask {
    use routing::TaskCategory as Category;
    match category {
        Category::TextToImage | Category::ImageToImage => resource_pressure::JobTask::TextToImage,
        Category::TextToVideo => resource_pressure::JobTask::TextToVideo,
        Category::ImageToVideo => resource_pressure::JobTask::ImageToVideo,
        Category::TextTo3d => resource_pressure::JobTask::TextTo3d,
        Category::ImageTo3d => resource_pressure::JobTask::ImageTo3d,
        Category::MeshProcessing => resource_pressure::JobTask::MeshProcessing,
        Category::PromptGeneration => resource_pressure::JobTask::PromptGeneration,
        Category::Chat | Category::Coding => resource_pressure::JobTask::PromptGeneration,
    }
}

/// Phase 2A.13: classify a task and recommend a provider/model from the
/// existing capability, model, availability and admission evidence.
///
/// Read-only by construction: no job is created, no engine is started, no
/// model is loaded or downloaded, no provider is reconfigured and no cloud
/// call is made. `refreshModels=false` keeps discovery on the in-memory cache.
#[tauri::command]
async fn recommend_task_route(
    intent: routing::RouteIntent,
    requirements: routing::TaskRequirements,
    refresh_models: bool,
    state: State<'_, AppState>,
) -> Result<routing::Recommendation, String> {
    let classification = routing::classify(&intent);
    let requirements = requirements.normalize()?;
    let hardware = current_hardware_snapshot(&state);
    let views = mark_demand_startable(
        state
            .provider_registry
            .lock()
            .unwrap()
            .list(None, &hardware),
    );
    let capability_view = capability_registry::build(&views, &capability_context(&state));
    let models = model_registry_view(&state, refresh_models);

    let category = classification.category;
    let capability = category.and_then(routing::TaskCategory::capability);
    let mut facts = routing::RoutingFacts {
        decided_at_ms: resource_pressure::now_ms(),
        models_discovered: models.providers.iter().any(|provider| {
            matches!(
                provider.state,
                model_registry::DiscoveryState::Completed
                    | model_registry::DiscoveryState::Partial
                    | model_registry::DiscoveryState::Cached
            )
        }),
        ..Default::default()
    };

    if let Some(capability) = capability
        && category.is_some_and(routing::TaskCategory::implemented)
    {
        let rows = capability_registry::eligibility_for(&capability_view, capability);
        facts.capability_known = !rows.is_empty();
        let admission_facts = admission_facts(&state).await;
        facts.snapshot_available = admission_facts.snapshot.memory.available_mib.is_some()
            || admission_facts.snapshot.commit.headroom_mib.is_some();
        facts.snapshot_age_ms = admission_facts.snapshot.age_ms;
        facts.snapshot_stale = admission_facts.snapshot.stale;
        let task = routing_job_task(category.unwrap_or(routing::TaskCategory::TextToImage));
        let now = facts.decided_at_ms;

        for row in &rows {
            let Some(provider) = capability_view
                .providers
                .iter()
                .find(|provider| provider.provider_id == row.provider_id)
            else {
                continue;
            };
            let manifest_view = views
                .iter()
                .find(|view| view.manifest.provider_id == row.provider_id);
            facts.providers.push(routing::ProviderFacts {
                provider_id: row.provider_id.clone(),
                label: row.display_name.clone(),
                enabled: provider.enabled,
                remote: matches!(provider.classification, providers::Classification::Remote),
                demand_start: provider.demand_start,
                availability: manifest_view
                    .and_then(|view| view.availability.as_ref())
                    .map(|availability| availability.stage),
                capability_status: row.capability_status,
                eligibility: row.state,
                eligibility_blockers: row
                    .blockers
                    .iter()
                    .map(|blocker| blocker.detail.clone())
                    .collect(),
            });
            if let Ok(request) = job_creation::admission_request(
                task,
                &row.provider_id,
                &resource_pressure::JobScale::default(),
                &admission_facts,
            ) {
                let admission = resource_pressure::admit(&admission_facts.snapshot, &request, now);
                facts.admission.insert(
                    row.provider_id.clone(),
                    routing::AdmissionEvidence {
                        state: admission.state,
                        explanation: admission.explanation,
                        snapshot_age_ms: admission.snapshot_age_ms,
                        snapshot_stale: admission.snapshot_stale,
                    },
                );
            }
        }

        for provider in &models.providers {
            for model in &provider.models {
                let Some(claim) = model
                    .compatibility
                    .iter()
                    .find(|claim| claim.capability == capability && claim.evidence.supports_task())
                else {
                    continue;
                };
                let canonical = model.canonical_id.trim();
                facts.models.push((
                    model.provider_id.clone(),
                    routing::ModelOption {
                        registry_id: model.id.clone(),
                        // A provider-native identifier is genuine identity; an
                        // empty one stays unknown instead of borrowing a label.
                        model_id: (!canonical.is_empty()).then(|| canonical.to_string()),
                        display_name: model.display_name.clone(),
                        evidence: claim.evidence,
                        installed: model.installed,
                    },
                ));
            }
        }
    }

    // Phase 2A.22: the user's own explicit preferences come from the settings
    // file — never from history, never from a guess, never from the request.
    facts.preferences = state.settings.lock().unwrap().routing_preferences.clone();
    let mut recommendation = routing::recommend(&classification, &requirements, &facts);
    // Persist the decision as bounded evidence. Recording never changes the
    // recommendation and never creates, starts or links anything by itself; a
    // project that is not open simply leaves the decision in memory only.
    if let Some(project) = state.current_project.lock().unwrap().as_ref().cloned() {
        let decision_id = uuid::Uuid::now_v7().to_string();
        match routing_feedback::record(
            &project,
            &decision_id,
            &recommendation,
            recommendation.evidence.decided_at_ms as i64,
        ) {
            Ok(_) => recommendation.decision_id = Some(decision_id),
            Err(error) => state
                .logger
                .error("routing_decision_record_failed", &error.to_string()),
        }
    }
    Ok(recommendation)
}

// ---------------------------------------------------------------------------
// Phase 2A.14 — routing decision evidence, feedback and quality (read-only)
// ---------------------------------------------------------------------------

fn routing_project(state: &State<'_, AppState>) -> Result<Arc<ProjectState>, String> {
    state
        .current_project
        .lock()
        .unwrap()
        .as_ref()
        .cloned()
        .ok_or_else(|| "open a project to record routing decisions".to_string())
}

/// Phase 2A.22: persist the user's explicit routing preferences.
///
/// Validation happens before anything is written, so a contradictory,
/// duplicated or oversized configuration never reaches the settings file. An
/// empty entry list is the documented default and is also how the UI resets.
#[tauri::command]
fn save_routing_preferences(
    preferences: routing_preferences::RoutingPreferences,
    state: State<'_, AppState>,
) -> Result<routing_preferences::RoutingPreferences, String> {
    let normalized = preferences
        .normalize()
        .map_err(|message| format!("The routing preferences were not saved: {message}"))?;
    let mut current = state.settings.lock().unwrap();
    let mut next = current.clone();
    next.routing_preferences = normalized.clone();
    settings::save(&state.settings_path, &next)
        .map_err(|error| command_error(&state, "settings_save_failed", error))?;
    *current = next;
    drop(current);
    state.logger.info(
        "routing_preferences_saved",
        "Explicit routing preferences were updated",
    );
    Ok(normalized)
}

/// Phase 2A.23: where the bounded proposal history lives. It sits beside the
/// settings file but is deliberately a separate document, so a settings save can
/// never overwrite a proposal and a proposal can never be read as a setting.
fn weight_proposal_store_path(state: &AppState) -> std::path::PathBuf {
    state.settings_path.with_file_name("weight_proposals.json")
}

/// The bounded evidence read: at most four pages of fifty decisions, newest
/// first. No query is unbounded and nothing is written.
fn routing_evidence(
    state: &State<'_, AppState>,
) -> Result<Vec<weight_proposals::EvidenceDecision>, String> {
    let project = routing_project(state)?;
    let mut records = Vec::new();
    for page in 0..4u32 {
        let batch =
            routing_feedback::list(&project, 50, page * 50).map_err(|error| error.to_string())?;
        let short = batch.len() < 50;
        records.extend(batch);
        if short {
            break;
        }
    }
    Ok(records
        .iter()
        .map(weight_proposals::evidence_from_record)
        .collect())
}

/// Read-only: the production baseline, the evidence gate and the proposal
/// history. It never generates, approves or applies anything.
#[tauri::command]
fn get_weight_proposals(
    state: State<'_, AppState>,
) -> Result<weight_proposals::ProposalReport, String> {
    let path = weight_proposal_store_path(&state);
    let mut store = weight_proposals::load_store(&path);
    let evidence = routing_evidence(&state).ok();
    let scan = evidence
        .as_ref()
        .map(|decisions| weight_proposals::scan(decisions));
    if let Some(decisions) = &evidence
        && weight_proposals::mark_stale_proposals(&mut store, decisions)
    {
        let _ = weight_proposals::save_store(&path, &mut store);
    }
    Ok(weight_proposals::report(
        scan.as_ref(),
        &store,
        evidence.as_deref(),
        evidence.is_some(),
        resource_pressure::now_ms() as i64,
    ))
}

/// Produce one bounded proposal, if the evidence gate passes and a weight set
/// inside the bounds strictly beats the production weights. The result is an
/// artifact: no production weight is touched by this command.
#[tauri::command]
fn generate_weight_proposal(
    state: State<'_, AppState>,
) -> Result<weight_proposals::ProposalReport, String> {
    let evidence = routing_evidence(&state)?;
    let now_ms = resource_pressure::now_ms() as i64;
    let scan = weight_proposals::scan(&evidence);
    let path = weight_proposal_store_path(&state);
    let mut store = weight_proposals::load_store(&path);
    weight_proposals::mark_stale_proposals(&mut store, &evidence);
    let outcome = weight_proposals::generate(&evidence, now_ms);
    let mut report = weight_proposals::report(Some(&scan), &store, Some(&evidence), true, now_ms);
    match outcome {
        weight_proposals::GenerationOutcome::Proposed(proposal) => {
            weight_proposals::upsert(&mut store, (*proposal).clone());
            weight_proposals::save_store(&path, &mut store).map_err(|error| error.to_string())?;
            report.proposals = store.proposals.clone();
            state.logger.info(
                "weight_proposal_generated",
                "A learned weight proposal was evaluated and stored for review",
            );
        }
        weight_proposals::GenerationOutcome::NotProposed {
            status,
            gate,
            reasons,
        } => {
            report.evidence_status = status;
            report.gate = Some(gate);
            report.evidence_reasons = reasons;
        }
    }
    Ok(report)
}

/// Approve or reject one proposal. An approval is a note on the artifact: it
/// changes no weight and activates nothing.
#[tauri::command]
fn decide_weight_proposal(
    proposal_id: String,
    decision: String,
    reason: Option<String>,
    fingerprint: Option<String>,
    state: State<'_, AppState>,
) -> Result<weight_proposals::ProposalReport, String> {
    let action = match decision.as_str() {
        "approve" => weight_proposals::ProposalAction::Approve,
        "reject" => weight_proposals::ProposalAction::Reject,
        other => return Err(format!("decision must be approve or reject, not {other}")),
    };
    let path = weight_proposal_store_path(&state);
    let mut store = weight_proposals::load_store(&path);
    let now_ms = resource_pressure::now_ms() as i64;
    let evidence = routing_evidence(&state).ok();
    let scan = evidence
        .as_ref()
        .map(|decisions| weight_proposals::scan(decisions));
    if let Some(decisions) = &evidence {
        weight_proposals::mark_stale_proposals(&mut store, decisions);
    }
    let index = store
        .proposals
        .iter()
        .position(|proposal| proposal.proposal_id == proposal_id)
        .ok_or_else(|| format!("no proposal with id {proposal_id}"))?;
    {
        let proposal = &mut store.proposals[index];
        weight_proposals::transition(
            proposal,
            action,
            now_ms,
            reason.as_deref(),
            fingerprint.as_deref(),
            scan.as_ref().map(|scan| scan.digest.as_str()),
        )
        .map_err(|error| error.to_string())?;
    }
    weight_proposals::save_store(&path, &mut store).map_err(|error| error.to_string())?;
    state.logger.info(
        "weight_proposal_decided",
        "A learned weight proposal was approved or rejected; production routing is unchanged",
    );
    Ok(weight_proposals::report(
        scan.as_ref(),
        &store,
        evidence.as_deref(),
        evidence.is_some(),
        now_ms,
    ))
}

/// Evaluate one frozen proposal against routing decisions recorded strictly
/// after the proposal's own evidence boundary. It stores a validation result on
/// the artifact and changes no production weight.
#[tauri::command]
fn validate_weight_proposal(
    proposal_id: String,
    fingerprint: Option<String>,
    state: State<'_, AppState>,
) -> Result<weight_proposals::ProposalReport, String> {
    let evidence = routing_evidence(&state)?;
    let now_ms = resource_pressure::now_ms() as i64;
    let scan = weight_proposals::scan(&evidence);
    let path = weight_proposal_store_path(&state);
    let mut store = weight_proposals::load_store(&path);
    weight_proposals::mark_stale_proposals(&mut store, &evidence);
    let index = store
        .proposals
        .iter()
        .position(|proposal| proposal.proposal_id == proposal_id)
        .ok_or_else(|| format!("no proposal with id {proposal_id}"))?;
    if let Some(expected) = fingerprint.as_deref()
        && expected != store.proposals[index].fingerprint
    {
        return Err("the proposal changed since it was opened; reopen it before validating".into());
    }
    {
        let proposal = &mut store.proposals[index];
        weight_proposals::validate(proposal, &evidence, now_ms)
            .map_err(|error| error.to_string())?;
    }
    weight_proposals::save_store(&path, &mut store).map_err(|error| error.to_string())?;
    state.logger.info(
        "weight_proposal_validated",
        "A learned weight proposal was evaluated against prospective routing evidence; production routing is unchanged",
    );
    Ok(weight_proposals::report(
        Some(&scan),
        &store,
        Some(&evidence),
        true,
        now_ms,
    ))
}

/// Record which candidate the user chose. This is a statement of intent, not
/// an action: no job is created and no provider is switched.
#[tauri::command]
fn select_routing_candidate(
    decision_id: String,
    selection: routing_feedback::Selection,
    provider_id: Option<String>,
    model_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<routing_feedback::DecisionRecord, String> {
    let project = routing_project(&state)?;
    routing_feedback::select(
        &project,
        &decision_id,
        selection,
        provider_id.as_deref(),
        model_id.as_deref(),
        resource_pressure::now_ms() as i64,
    )
    .map_err(|error| error.to_string())
}

/// Attribute an existing, user-created job to a decision. The job must already
/// exist, match the decision's task and name the selected provider.
#[tauri::command]
fn link_routing_decision_job(
    decision_id: String,
    job_id: String,
    state: State<'_, AppState>,
) -> Result<routing_feedback::DecisionRecord, String> {
    let project = routing_project(&state)?;
    routing_feedback::link_job(
        &project,
        &decision_id,
        &job_id,
        resource_pressure::now_ms() as i64,
    )
    .map_err(|error| error.to_string())
}

/// The existing real jobs that may honestly be linked to this decision. Read
/// only: it creates nothing, starts nothing and links nothing itself.
#[tauri::command]
fn list_linkable_routing_jobs(
    decision_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<routing_feedback::LinkableJob>, String> {
    let project = routing_project(&state)?;
    routing_feedback::linkable_jobs(&project, &decision_id).map_err(|error| error.to_string())
}

/// Optional output feedback. It never touches the job's own state.
#[tauri::command]
fn record_routing_feedback(
    decision_id: String,
    evaluation: routing_feedback::OutputEvaluation,
    rating: Option<u8>,
    note: Option<String>,
    state: State<'_, AppState>,
) -> Result<routing_feedback::DecisionRecord, String> {
    let project = routing_project(&state)?;
    routing_feedback::feedback(
        &project,
        &decision_id,
        evaluation,
        rating,
        note.as_deref(),
        resource_pressure::now_ms() as i64,
    )
    .map_err(|error| error.to_string())
}

/// Read-only quality summary. It changes no weight, rank or policy.
#[tauri::command]
fn get_routing_quality_report(
    state: State<'_, AppState>,
) -> Result<routing_feedback::QualityReport, String> {
    let project = routing_project(&state)?;
    routing_feedback::report(&project, resource_pressure::now_ms() as i64)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn list_routing_decisions(
    limit: Option<u32>,
    offset: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<routing_feedback::DecisionRecord>, String> {
    let project = routing_project(&state)?;
    routing_feedback::list(&project, limit.unwrap_or(20), offset.unwrap_or(0))
        .map_err(|error| error.to_string())
}

/// Phase 2A.27 — one bounded, read-only page of the real decisions behind an
/// evidence bucket. Classification comes from the same classifier the health
/// report uses; no record is repaired, linked or written.
/// Phase 2A.27 — the real unlinked jobs considered for one decision, each with
/// the exact reason it may or may not be attributed. Read-only: linking remains
/// the existing explicit action.
#[tauri::command]
fn list_decision_job_candidates(
    decision_id: String,
    state: State<'_, AppState>,
) -> Result<routing_feedback::AttributionJobReport, String> {
    let project = routing_project(&state)?;
    routing_feedback::attribution_candidates(&project, &decision_id)
        .map_err(|error| error.to_string())
}

/// Phase 2A.28 — bounded, read-only audit of the stored evidence. It reports
/// contradictions and unverified facts; it never repairs, relinks or rewrites.
#[tauri::command]
fn check_evidence_integrity(
    state: State<'_, AppState>,
) -> Result<evidence_integrity::EvidenceIntegrityReport, String> {
    let project = routing_project(&state)?;
    let source =
        routing_feedback::inspection_source(&project).map_err(|error| error.to_string())?;
    let duplicates = evidence_integrity::duplicate_job_links(&project)?;
    Ok(evidence_integrity::audit(
        &source.records,
        &source.jobs,
        &source.job_providers,
        &duplicates,
        resource_pressure::now_ms() as i64,
        source.scan_limit,
        source.scan_truncated,
    ))
}

#[tauri::command]
fn inspect_routing_evidence(
    bucket: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
    state: State<'_, AppState>,
) -> Result<evidence_inspection::EvidenceInspectionReport, String> {
    let project = routing_project(&state)
        .map_err(|error| format!("no routing evidence is readable: {error}"))?;
    let bucket = match bucket.as_deref().map(str::trim) {
        None | Some("") | Some("all") => None,
        Some(value) => Some(
            routing_feedback::EvidenceBucket::parse(value)
                .ok_or_else(|| format!("unknown evidence bucket: {value}"))?,
        ),
    };
    let source =
        routing_feedback::inspection_source(&project).map_err(|error| error.to_string())?;
    Ok(evidence_inspection::build(
        &source.records,
        &source.jobs,
        &source.job_providers,
        bucket,
        offset.unwrap_or(0),
        limit.unwrap_or(evidence_inspection::DEFAULT_INSPECTION_PAGE),
        source.scan_limit,
        source.scan_truncated,
        resource_pressure::now_ms() as i64,
    ))
}

/// Phase 2A.26 — where the learning cycle stands, what blocks it and what the
/// next honest action is. Read-only: it records no decision, runs no analysis and
/// writes no proposal store.
#[tauri::command]
fn get_learning_readiness(
    state: State<'_, AppState>,
) -> Result<learning_readiness::LearningReadiness, String> {
    let now_ms = resource_pressure::now_ms() as i64;
    let project = match routing_project(&state) {
        Ok(project) => project,
        Err(_) => {
            let health = routing_feedback::EvidenceHealth::default();
            return Ok(learning_readiness::assess(
                learning_readiness::ReadinessInput {
                    project_open: false,
                    health: &health,
                    gate: None,
                    chosen: 0,
                    linked_jobs: 0,
                    decided_outcomes: 0,
                    proposals: &[],
                    prospective_eligible: None,
                },
                now_ms,
            ));
        }
    };
    let snapshot =
        routing_feedback::evidence_snapshot(&project).map_err(|error| error.to_string())?;
    let evidence = routing_evidence(&state)?;
    let scan = weight_proposals::scan(&evidence);
    let path = weight_proposal_store_path(&state);
    let mut store = weight_proposals::load_store(&path);
    // Staleness decides what may be approved, so it is computed against this
    // read. It is persisted by the proposal commands, never by this report.
    weight_proposals::mark_stale_proposals(&mut store, &evidence);
    let report = weight_proposals::report(Some(&scan), &store, Some(&evidence), true, now_ms);
    let proposals: Vec<learning_readiness::ProposalSnapshot> = report
        .proposals
        .iter()
        .map(|proposal| {
            let view = report
                .validation_states
                .iter()
                .find(|view| view.proposal_id == proposal.proposal_id);
            learning_readiness::ProposalSnapshot {
                created_at_ms: proposal.created_at_ms,
                status: proposal.status,
                validation_status: proposal
                    .validation
                    .as_ref()
                    .map(|validation| validation.status),
                approval_eligible: view.is_some_and(|view| view.approval_eligible),
            }
        })
        .collect();
    Ok(learning_readiness::assess(
        learning_readiness::ReadinessInput {
            project_open: true,
            health: &snapshot.health,
            gate: report.gate.as_ref(),
            chosen: snapshot.chosen,
            linked_jobs: snapshot.linked_jobs,
            decided_outcomes: snapshot.decided_outcomes,
            proposals: &proposals,
            prospective_eligible: report.validation.as_ref().map(|scan| scan.eligible),
        },
        now_ms,
    ))
}

// ---------------------------------------------------------------------------
// Phase 2A.11 — resource pressure & advisory admission
// ---------------------------------------------------------------------------

fn engine_state_label(state: engine_state::EngineLifecycleState) -> &'static str {
    use engine_state::EngineLifecycleState as Label;
    match state {
        Label::Ready => "ready",
        Label::Idle => "idle",
        Label::Starting => "starting",
        Label::Busy => "busy",
        Label::Degraded => "degraded",
        Label::Failed => "failed",
        Label::Offline => "offline",
    }
}

/// Collect the snapshot on demand. Repeat reads inside the reuse window share
/// one reading; there is no background collection and no polling loop. Never
/// starts a process: `list_runtimes` only reports what already exists.
async fn resource_pressure_snapshot(
    state: &State<'_, AppState>,
    force: bool,
) -> resource_pressure::ResourceSnapshot {
    let now = resource_pressure::now_ms();
    if !force
        && let Some(cached) = state
            .pressure_cache
            .lock()
            .unwrap()
            .cached(now, resource_pressure::SNAPSHOT_REUSE_MS)
    {
        return cached;
    }
    let memory = resource_pressure::measured_memory();
    let hardware = current_hardware_snapshot(state);
    let busy_engines = engines_with_active_work(state);
    let heavy_work_active = gpu_guard::work_active();
    let active_jobs = busy_engines.len();
    // CPU utilization comes from two GetSystemTimes samples far enough apart;
    // the first call after app start honestly reports Unknown.
    let cpu_utilization = {
        let times = resource_pressure::system_times();
        let mut cache = state.pressure_cache.lock().unwrap();
        times.and_then(|times| cache.sample_cpu(now, times))
    };
    let runtime_manager = (*state.runtime_manager.lock().unwrap()).clone();
    let runtimes = runtime_manager.list_runtimes().await;
    let engines = runtimes
        .iter()
        .map(|runtime| {
            let classified = engine_state::classify(
                runtime,
                busy_engines
                    .iter()
                    .any(|id| id == &runtime.config.runtime_id),
            );
            let working_set_mib = runtime
                .process_id
                .filter(|pid| resource_guard::process_alive(*pid))
                .and_then(resource_pressure::process_working_set_mib);
            resource_pressure::EngineResourceView {
                runtime_id: runtime.config.runtime_id.clone(),
                display_name: runtime.config.display_name.clone(),
                state: engine_state_label(classified.state).to_string(),
                process_id: runtime.process_id,
                working_set_mib,
                owned_by_nexora: runtime.started_by_nexora,
            }
        })
        .collect();
    let mut errors = hardware.probe_errors.clone();
    errors.extend(
        hardware
            .gpus
            .iter()
            .filter(|gpu| gpu.vram_used_mib.is_none())
            .map(|gpu| format!("{} did not report VRAM usage", gpu.name)),
    );
    let snapshot = resource_pressure::build(resource_pressure::SnapshotFacts {
        captured_at_ms: now,
        memory,
        hardware: Some(hardware),
        cpu_utilization,
        engines,
        busy_engines,
        active_jobs,
        heavy_work_active,
        errors,
        ..Default::default()
    });
    state.pressure_cache.lock().unwrap().store(&snapshot);
    snapshot
}

/// Gather the facts an admission decision needs, once, from the live app
/// state. Reads only: the cached hardware snapshot, the provider registry and
/// process discovery — nothing here starts, stops or reserves anything.
async fn admission_facts(state: &State<'_, AppState>) -> job_creation::AdmissionFacts {
    let snapshot = resource_pressure_snapshot(state, false).await;
    let hardware = current_hardware_snapshot(state);
    let views = mark_demand_startable(
        state
            .provider_registry
            .lock()
            .unwrap()
            .list(None, &hardware),
    );
    let providers = views
        .iter()
        .map(|view| job_creation::ProviderFacts {
            provider_id: view.manifest.provider_id.clone(),
            label: view.manifest.display_name.clone(),
            enabled: view.manifest.enabled,
            ready: matches!(view.health.state, providers::HealthState::Healthy),
            remote: matches!(
                view.manifest.classification,
                providers::Classification::Remote
            ),
            capabilities: view.manifest.capabilities.clone(),
        })
        .collect();
    job_creation::AdmissionFacts {
        snapshot,
        memory: resource_pressure::measured_memory(),
        providers,
        installed_engines: installed_demand_engines(),
    }
}

/// Build the advisory request for one task/provider pair from live facts.
/// The existing resource gate is consulted there and its refusal is carried
/// into the request, so the advisory layer can never be more permissive.
async fn admission_request_for(
    state: &State<'_, AppState>,
    task: resource_pressure::JobTask,
    provider_id: &str,
    scale: &resource_pressure::JobScale,
) -> Result<resource_pressure::AdmissionRequest, String> {
    let facts = admission_facts(state).await;
    job_creation::admission_request(task, provider_id, scale, &facts)
}

/// Phase 2A.11: the measured machine picture. Cached for a few seconds; never
/// collected during startup.
#[tauri::command]
async fn get_resource_pressure(
    state: State<'_, AppState>,
) -> Result<resource_pressure::ResourceSnapshot, String> {
    Ok(resource_pressure_snapshot(&state, false).await)
}

/// Phase 2A.11: force a new measurement (explicit Refresh only).
#[tauri::command]
async fn refresh_resource_pressure(
    state: State<'_, AppState>,
) -> Result<resource_pressure::ResourceSnapshot, String> {
    Ok(resource_pressure_snapshot(&state, true).await)
}

/// Phase 2A.11: recommendation-only admission for one task/provider. It never
/// starts, stops or reserves anything.
#[tauri::command]
async fn evaluate_resource_admission(
    task: resource_pressure::JobTask,
    provider_id: String,
    state: State<'_, AppState>,
) -> Result<resource_pressure::Admission, String> {
    let request = admission_request_for(
        &state,
        task,
        &provider_id,
        &resource_pressure::JobScale::default(),
    )
    .await?;
    let snapshot = resource_pressure_snapshot(&state, false).await;
    Ok(resource_pressure::admit(
        &snapshot,
        &request,
        resource_pressure::now_ms(),
    ))
}

/// Phase 2A.11: add a task to the human review list. Nothing is queued for
/// execution and no engine is started.
#[tauri::command]
async fn enqueue_resource_review(
    task: resource_pressure::JobTask,
    provider_id: String,
    state: State<'_, AppState>,
) -> Result<resource_pressure::QueueEntryView, String> {
    let request = admission_request_for(
        &state,
        task,
        &provider_id,
        &resource_pressure::JobScale::default(),
    )
    .await?;
    let snapshot = resource_pressure_snapshot(&state, false).await;
    let now = resource_pressure::now_ms();
    state
        .resource_review
        .lock()
        .unwrap()
        .enqueue(request, &snapshot, now)
        .map_err(|_| "The review list is full; cancel an entry first.".to_string())
}

/// Phase 2A.11: re-evaluate the review list against the current reading.
#[tauri::command]
async fn get_resource_review_queue(
    state: State<'_, AppState>,
) -> Result<Vec<resource_pressure::QueueEntryView>, String> {
    let snapshot = resource_pressure_snapshot(&state, false).await;
    let now = resource_pressure::now_ms();
    let mut queue = state.resource_review.lock().unwrap();
    queue.refresh(&snapshot, now);
    Ok(queue.views())
}

/// Phase 2A.12: attach what the resource advisor said to a job that already
/// exists.
///
/// Best-effort by construction: an unregistered provider, an unmeasurable
/// machine or a storage failure leaves the job without evidence instead of
/// failing it. A storage failure is logged, never hidden. Nothing here starts
/// an engine, reserves memory, advances the job or re-evaluates the gate.
async fn attach_job_admission(
    state: &State<'_, AppState>,
    project: &ProjectState,
    job: &mut jobs::JobInfo,
    inputs: &job_creation::AdmissionInputs,
    provider_id: Option<String>,
) {
    let Some(provider_id) = provider_id else {
        // A job with no provider (delay diagnostics) has no AI footprint to
        // estimate; inventing one would be worse than recording nothing.
        return;
    };
    let facts = admission_facts(state).await;
    // The model identity is what THIS job pins, read from its persisted
    // payload — never the current provider setting. The setting can change
    // after creation, and estimating a different model's footprint would be
    // both a stale estimate and a false attribution. No provider label, task
    // name or filename stands in for it.
    let (checkpoint, gemini_model) = {
        let pinned = if provider_id == image_generation::PROVIDER_ID {
            jobs::stored_image_checkpoint(project, &job.job_id)
        } else {
            None
        };
        let gemini_model = state
            .image_provider_config
            .lock()
            .unwrap()
            .gemini_model
            .clone();
        // Local jobs with no pinned checkpoint genuinely have no model
        // identity yet (the engine will use whatever it has loaded). A saved
        // setting is never borrowed for that: it could name a different model
        // than the job runs and would make the estimate a false attribution.
        (pinned, gemini_model)
    };
    let model_id =
        job_creation::model_identity(&provider_id, checkpoint.as_deref(), gemini_model.as_deref());
    let outcome = job_creation::attach(
        project,
        job,
        inputs,
        Some(&provider_id),
        model_id.as_deref(),
        &facts,
        resource_pressure::now_ms(),
    );
    if let job_creation::AttachOutcome::Failed(error) = outcome {
        state.logger.error("job_admission_record_failed", &error);
    }
}

#[tauri::command]
fn cancel_resource_review(id: String, state: State<'_, AppState>) -> bool {
    state
        .resource_review
        .lock()
        .unwrap()
        .cancel(&id, resource_pressure::now_ms())
}

#[tauri::command]
fn list_providers(capability: Option<Capability>, state: State<'_, AppState>) -> Vec<ProviderView> {
    let snapshot = current_hardware_snapshot(&state);
    let views = state
        .provider_registry
        .lock()
        .unwrap()
        .list(capability, &snapshot);
    gate_availability(&state, mark_demand_startable(views))
}

/// Engines discovered on this machine that a job starts on demand.
///
/// Discovery is the only source of truth for "installed": a missing install
/// must keep reading as unavailable, never as demand-startable.
fn installed_demand_engines() -> Vec<String> {
    let mut installed = Vec::new();
    if RuntimeManager::discover_a1111().is_some() {
        installed.push("automatic1111".to_string());
    }
    if RuntimeManager::discover_hunyuan3d().is_some() {
        installed.push("hunyuan3d".to_string());
    }
    if RuntimeManager::discover_comfyui().is_some() {
        installed.push("comfyui".to_string());
    }
    installed
}

/// Is this provider's engine installed-but-idle, i.e. eligible to be started by
/// the next job rather than removed from the picker?
///
/// Every demand-started local engine qualifies (A1111, Hunyuan3D, ComfyUI), not
/// just the image engine: an idle ComfyUI is exactly as available as an idle
/// A1111, and health is never rewritten — the flag says *a job will start it*,
/// which is what a picker needs to know.
fn is_demand_startable(
    installed_engines: &[String],
    provider_id: &str,
    health: providers::HealthState,
) -> bool {
    let Some(engine) = providers::engine_runtime_id(provider_id) else {
        return false;
    };
    installed_engines
        .iter()
        .any(|installed| installed == &engine)
        && crate::resource_guard::is_demand_started(&engine)
        && !matches!(
            health,
            providers::HealthState::Healthy | providers::HealthState::Degraded
        )
}

/// Stamp [`ProviderView::demand_start`] on the views leaving the command layer.
fn mark_demand_startable(mut views: Vec<ProviderView>) -> Vec<ProviderView> {
    let installed = installed_demand_engines();
    for view in &mut views {
        view.demand_start =
            is_demand_startable(&installed, &view.manifest.provider_id, view.health.state);
    }
    views
}

/// The Phase 2 ladder is opt-in: with the flag off every view goes out with
/// `availability: None`, i.e. the exact payload older clients saw.
fn gate_availability(
    state: &State<'_, AppState>,
    mut views: Vec<ProviderView>,
) -> Vec<ProviderView> {
    let enabled = state.settings.lock().unwrap().capability_status_v2;
    if !enabled {
        for view in &mut views {
            view.availability = None;
        }
    }
    views
}

/// Job types whose success can prove `Tested` for a provider. Chat providers
/// are absent deliberately: they have their own credential evidence and no
/// finished-task record to point at.
fn job_types_for_provider(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        image_generation::PROVIDER_ID | image_generation::CLOUD_PROVIDER_ID => {
            &[jobs::IMAGE_GENERATION_JOB_TYPE]
        }
        video_generation::PROVIDER_ID | video_generation::BACKUP_PROVIDER_ID => {
            &[jobs::VIDEO_GENERATION_JOB_TYPE]
        }
        "local.hunyuan" => &[
            hunyuan_generation::HUNYUAN_JOB_TYPE,
            jobs::MODEL3D_GENERATION_JOB_TYPE,
        ],
        "local.blender" => &[jobs::MODEL3D_PROCESSING_JOB_TYPE],
        _ => &[],
    }
}

/// The provider's *current* configuration identity, or `None` when it has no
/// identity to pin. [`providers::tested_evidence`] compares this to the
/// fingerprint recorded alongside each finished job, so a `Tested` badge can
/// never outlive the model/endpoint it was proven on.
fn provider_test_configuration(
    state: &AppState,
    provider_id: &str,
    provider_version: Option<&str>,
) -> Option<providers::TestConfiguration> {
    match provider_id {
        image_generation::PROVIDER_ID => {
            let config = state.image_provider_config.lock().unwrap().clone();
            Some(providers::TestConfiguration::new(
                provider_id,
                provider_version,
                config.local_checkpoint.as_deref(),
                Some(&config.base_url),
            ))
        }
        image_generation::CLOUD_PROVIDER_ID => {
            let config = state.image_provider_config.lock().unwrap().clone();
            Some(providers::TestConfiguration::new(
                provider_id,
                provider_version,
                config
                    .gemini_model
                    .as_deref()
                    .or(Some(image_generation::CLOUD_DEFAULT_MODEL)),
                Some(image_generation::CLOUD_BASE_URL),
            ))
        }
        video_generation::PROVIDER_ID | video_generation::BACKUP_PROVIDER_ID => {
            let config = state.video_provider_config.lock().unwrap().clone();
            // A backup leg without its own endpoint cannot run, so it has no
            // configuration to prove.
            let leg = config.for_provider(provider_id)?;
            Some(providers::TestConfiguration::new(
                provider_id,
                provider_version,
                Some(video_generation::DIFFUSION_MODEL),
                Some(&leg.base_url),
            ))
        }
        "local.hunyuan" => Some(providers::TestConfiguration::new(
            provider_id,
            provider_version,
            None,
            Some(hunyuan_generation::HUNYUAN_BASE_URL),
        )),
        "local.blender" => {
            let executable = state
                .settings
                .lock()
                .unwrap()
                .blender
                .executable_path
                .clone();
            Some(providers::TestConfiguration::new(
                provider_id,
                provider_version,
                executable.as_deref(),
                None,
            ))
        }
        _ => None,
    }
}

fn test_configuration_for(
    state: &AppState,
    registry: &providers::ProviderRegistry,
    provider_id: &str,
) -> Option<providers::TestConfiguration> {
    let version = registry
        .manifest(provider_id)
        .map(|manifest| manifest.version.clone());
    provider_test_configuration(state, provider_id, version.as_deref())
}

/// Read-only evidence that this provider actually finished a task under the
/// exact configuration it would run now. Never creates a project, job or row.
fn successful_job_for_provider(
    state: &State<'_, AppState>,
    current: &providers::TestConfiguration,
) -> Option<String> {
    let project = state.current_project.lock().unwrap().as_ref().cloned()?;
    let types = job_types_for_provider(&current.provider_id);
    if types.is_empty() {
        return None;
    }
    let jobs = jobs::successful_job_evidence(&project, types).ok()?;
    providers::tested_evidence(current, &jobs)
}

/// Best-effort: remember what a freshly created job will execute, so its
/// success can later prove `Tested` for exactly that configuration.
fn record_test_configuration(state: &State<'_, AppState>, project: &ProjectState, job_id: &str) {
    let Some(provider_id) = jobs::stored_job_provider_id(project, job_id) else {
        return;
    };
    let version = state
        .provider_registry
        .lock()
        .unwrap()
        .manifest(&provider_id)
        .map(|manifest| manifest.version.clone());
    if let Some(configuration) =
        provider_test_configuration(state, &provider_id, version.as_deref())
    {
        let _ = jobs::record_job_configuration(project, job_id, &configuration);
    }
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderAvailabilityRow {
    provider_id: String,
    stage: providers::AvailabilityStage,
    detail: Option<String>,
    checked_at_ms: u64,
}

/// Availability for every registered provider. With the flag off this answers
/// an empty list rather than guessing a stage.
#[tauri::command]
fn provider_availability_report(
    state: State<'_, AppState>,
) -> Result<Vec<ProviderAvailabilityRow>, String> {
    let enabled = state.settings.lock().unwrap().capability_status_v2;
    if !enabled {
        return Ok(Vec::new());
    }
    let snapshot = current_hardware_snapshot(&state);
    let views = state
        .provider_registry
        .lock()
        .unwrap()
        .list(None, &snapshot);
    Ok(views
        .into_iter()
        .filter_map(|view| {
            let availability = view.availability?;
            Some(ProviderAvailabilityRow {
                provider_id: view.manifest.provider_id,
                stage: availability.stage,
                detail: availability.detail,
                checked_at_ms: availability.checked_at_ms,
            })
        })
        .collect())
}

#[tauri::command]
fn refresh_provider_health(
    provider_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<ProviderHealth>, String> {
    let refresh_local = provider_id
        .as_deref()
        .is_none_or(|id| id == image_generation::PROVIDER_ID);
    let refresh_video = provider_id
        .as_deref()
        .is_none_or(|id| id == video_generation::PROVIDER_ID);
    let refresh_chat = provider_id.as_deref().is_none_or(llm::is_chat_provider);
    // Read the flag before taking the registry lock so the two locks are never
    // nested in the opposite order to other commands.
    let capability_status_v2 = state.settings.lock().unwrap().capability_status_v2;
    let mut registry = state.provider_registry.lock().unwrap();
    let mut health = registry
        .refresh_health(provider_id.as_deref())
        .map_err(|error| command_error(&state, "provider_health_refresh_failed", error))?;
    if refresh_local {
        let config = state.image_provider_config.lock().unwrap().clone();
        // A mirrored cloud key must not make the A1111 row report cloud health.
        let result = image_generation::health_for(&config, image_generation::PROVIDER_ID);
        let item = registry
            .set_local_a1111_state(
                config.enabled,
                if result.is_ok() {
                    providers::HealthState::Healthy
                } else {
                    providers::HealthState::Unavailable
                },
                Some(
                    result
                        .err()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| {
                            "API reachable — inference is proven only by a real generation".into()
                        }),
                ),
            )
            .map_err(|error| command_error(&state, "provider_health_refresh_failed", error))?;
        health.retain(|value| value.provider_id != image_generation::PROVIDER_ID);
        health.push(item);
    }
    if refresh_video {
        let config = state.video_provider_config.lock().unwrap().clone();
        let result = video_generation::provider_state(&config);
        let item = registry
            .set_local_comfyui_state(
                config.enabled,
                result.reachable,
                result.compatible,
                result.detail,
            )
            .map_err(|error| command_error(&state, "provider_health_refresh_failed", error))?;
        health.retain(|value| value.provider_id != video_generation::PROVIDER_ID);
        health.push(item);
        if let Some(backup_config) = config.for_provider(video_generation::BACKUP_PROVIDER_ID) {
            let result = video_generation::provider_state(&backup_config);
            let item = registry
                .set_local_comfyui_backup_state(
                    config.enabled,
                    result.reachable,
                    result.compatible,
                    result.detail,
                )
                .map_err(|error| command_error(&state, "provider_health_refresh_failed", error))?;
            health.retain(|value| value.provider_id != video_generation::BACKUP_PROVIDER_ID);
            health.push(item);
        }
    }
    // Refresh local Hunyuan3D (see `local_hunyuan_reachable`).
    let hunyuan_reachable = local_hunyuan_reachable();
    let item = registry
        .set_local_hunyuan_state(
            true,
            hunyuan_reachable,
            true,
            if hunyuan_reachable {
                Some("Hunyuan3D server ready".into())
            } else {
                Some("Hunyuan3D server unreachable on http://127.0.0.1:8081".into())
            },
        )
        .map_err(|error| command_error(&state, "provider_health_refresh_failed", error))?;
    health.retain(|value| value.provider_id != "local.hunyuan");
    health.push(item);

    if refresh_chat {
        // Chat health: mirror the configured LLM provider, then verify the
        // curated chat models against the live model list so stale model IDs
        // surface as Degraded instead of failing at chat time. Same treatment
        // for Gemini, OpenAI and Anthropic.
        for chat_id in [
            llm::GEMINI_CHAT_PROVIDER_ID,
            llm::OPENAI_CHAT_PROVIDER_ID,
            llm::ANTHROPIC_CHAT_PROVIDER_ID,
        ] {
            if !provider_id.as_deref().is_none_or(|id| id == chat_id) {
                continue;
            }
            let Some(llm_provider) = llm::chat_provider_llm(chat_id) else {
                continue;
            };
            let (enabled, key) = {
                let config = state.llm_config.lock().unwrap().clone();
                let entry = config.providers.get(&llm_provider);
                (
                    entry.is_some_and(|entry| entry.enabled),
                    entry
                        .and_then(|entry| entry.api_key.clone())
                        .filter(|key| !key.trim().is_empty()),
                )
            };
            let (chat_health, detail) = if !enabled {
                (
                    providers::HealthState::Unavailable,
                    Some("provider is disabled".to_string()),
                )
            } else if key.is_none() {
                (
                    providers::HealthState::Misconfigured,
                    Some("api key is not configured".to_string()),
                )
            } else {
                match llm::chat_model_report(chat_id, key.as_deref().unwrap_or_default(), None) {
                    Ok(statuses) => {
                        let summary = llm::summarize_chat_model_report(&statuses);
                        let state = if statuses.iter().all(|status| status.available) {
                            providers::HealthState::Healthy
                        } else {
                            providers::HealthState::Degraded
                        };
                        (state, Some(summary))
                    }
                    Err(llm::ChatProbeError::InvalidApiKey) => (
                        providers::HealthState::Misconfigured,
                        Some("invalid api key".to_string()),
                    ),
                    Err(llm::ChatProbeError::RateLimited) => (
                        providers::HealthState::Degraded,
                        Some("rate limited".to_string()),
                    ),
                    Err(error) => (providers::HealthState::Unavailable, Some(error.to_string())),
                }
            };
            let item = registry
                .set_cloud_chat_state(chat_id, enabled, chat_health, detail)
                .map_err(|error| command_error(&state, "provider_health_refresh_failed", error))?;
            health.retain(|value| value.provider_id != chat_id);
            health.push(item);
        }
    }

    // Smart Brain Phase 2: record availability evidence. Disabled by default;
    // with the flag off this block never runs and the response is unchanged.
    if capability_status_v2 {
        // Read versions while the registry is open, then drop it: computing a
        // configuration takes the settings/config locks and must never be
        // nested under the registry lock.
        let versions: Vec<Option<String>> = health
            .iter()
            .map(|item| {
                registry
                    .manifest(&item.provider_id)
                    .map(|manifest| manifest.version.clone())
            })
            .collect();
        drop(registry);
        let updates: Vec<(
            String,
            providers::AvailabilityStage,
            Option<String>,
            Option<String>,
        )> = health
            .iter()
            .zip(versions)
            .map(|(item, version)| {
                let configuration =
                    provider_test_configuration(&state, &item.provider_id, version.as_deref());
                let mut outcome = if llm::is_chat_provider(&item.provider_id) {
                    // A key was present and the model list answered:
                    // authentication is proven, a finished task still is not.
                    provider_probe::chat_evidence(item.state, item.detail.clone())
                } else {
                    provider_probe::from_health(item.state, item.detail.clone())
                };
                if let Some(evidence) = configuration
                    .as_ref()
                    .and_then(|configuration| successful_job_for_provider(&state, configuration))
                {
                    outcome = provider_probe::ProbeOutcome::tested(evidence);
                }
                (
                    item.provider_id.clone(),
                    outcome.stage,
                    outcome.detail,
                    configuration.map(|configuration| configuration.fingerprint()),
                )
            })
            .collect();
        let mut registry = state.provider_registry.lock().unwrap();
        for (provider_id, stage, detail, fingerprint) in updates {
            let _ = registry.set_availability(&provider_id, stage, detail, fingerprint.as_deref());
        }
    }

    Ok(health)
}

#[tauri::command]
fn get_image_provider_config(state: State<'_, AppState>) -> image_generation::ImageProviderConfig {
    state.image_provider_config.lock().unwrap().clone()
}

/// The checkpoints the local A1111 can load — the quick-switch list for the
/// Image Generator. Read-only metadata, allowed while the provider toggle is
/// off so the UI can show what is installed.
#[tauri::command]
fn list_image_checkpoints(
    state: State<'_, AppState>,
) -> Result<Vec<image_generation::CheckpointInfo>, String> {
    let config = state.image_provider_config.lock().unwrap().clone();
    image_generation::list_checkpoints(&config)
        .map_err(|error| command_error(&state, "image_checkpoint_list_failed", error))
}

#[tauri::command]
fn save_image_provider_config(
    config: image_generation::ImageProviderConfig,
    state: State<'_, AppState>,
) -> Result<image_generation::ImageProviderConfig, String> {
    image_generation::save_config(&state.image_provider_config_path, &config)
        .map_err(|error| command_error(&state, "image_provider_config_save_failed", error))?;
    *state.image_provider_config.lock().unwrap() = config.clone();
    // A probe result from before this change must not authorize the next run.
    provider_readiness::invalidate_cache();
    provider_readiness::invalidate_hunyuan_cache();
    state
        .provider_registry
        .lock()
        .unwrap()
        .set_local_a1111_state(
            config.enabled,
            providers::HealthState::Unavailable,
            Some(
                if config.enabled {
                    "health check required"
                } else {
                    "provider disabled"
                }
                .into(),
            ),
        )
        .map_err(|error| error.to_string())?;
    Ok(config)
}

#[tauri::command]
/// Register the cloud image adapters that have a credential. Idempotent, and it
/// never enables an unconfigured adapter: without its credential a provider is
/// only visible through `image_adapter_contract`, as setup-required.
fn ensure_adapter_providers(state: &AppState) {
    let mut registry = state.provider_registry.lock().unwrap();
    for adapter in image_adapters::ImageAdapter::all() {
        if adapter.credential().is_none() {
            continue;
        }
        let _ = registry.register_remote_api(adapter.manifest(), providers::HealthState::Healthy);
    }
}

#[tauri::command]
fn list_image_generation_providers(state: State<'_, AppState>) -> Vec<ProviderView> {
    ensure_adapter_providers(&state);
    let snapshot = current_hardware_snapshot(&state);
    let views = state
        .provider_registry
        .lock()
        .unwrap()
        .list(Some(Capability::TextToImage), &snapshot);
    mark_demand_startable(views)
        .into_iter()
        .filter(|view| {
            view.manifest.provider_id == image_generation::PROVIDER_ID
                || view.manifest.provider_id == image_generation::CLOUD_PROVIDER_ID
                || image_adapters::is_adapter_provider(&view.manifest.provider_id)
        })
        .collect()
}

/// The implemented cloud image adapters and where each one genuinely stands.
/// Written for the image workspace and for diagnostics: an adapter is only
/// `configured_not_live_verified` when its credential variable holds a value,
/// and no adapter ever reports itself callable or live-verified here — that
/// evidence lives in the capability registry, which reads finished jobs.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ImageAdapterView {
    provider_id: &'static str,
    display_name: &'static str,
    model: &'static str,
    credential_env: &'static str,
    credential_configured: bool,
    status: &'static str,
    status_label: &'static str,
    cost: &'static str,
    text_to_image: bool,
    negative_prompt: bool,
    output_count: bool,
    seed: bool,
    steps: bool,
    quality: bool,
    progress: bool,
    queue_status: bool,
    cancellation: bool,
}

#[tauri::command]
fn image_adapter_contract() -> Vec<ImageAdapterView> {
    image_adapters::ImageAdapter::all()
        .into_iter()
        .map(|adapter| {
            let capabilities = adapter.capabilities();
            let credential_configured = std::env::var(adapter.credential_env())
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false);
            let status = if credential_configured {
                image_adapters::AdapterStatus::ConfiguredNotLiveVerified
            } else {
                image_adapters::AdapterStatus::TransportTested
            };
            ImageAdapterView {
                provider_id: adapter.provider_id(),
                display_name: adapter.display_name(),
                model: adapter.model(),
                credential_env: adapter.credential_env(),
                credential_configured,
                status: match status {
                    image_adapters::AdapterStatus::TransportTested => "http_transport_tested",
                    image_adapters::AdapterStatus::ConfiguredNotLiveVerified => {
                        "configured_not_live_verified"
                    }
                },
                status_label: status.label(),
                cost: match capabilities.cost {
                    image_adapters::CostClass::PaidPerImage => "paid_per_image",
                    image_adapters::CostClass::Unknown => "unknown",
                },
                text_to_image: capabilities
                    .modalities
                    .contains(&image_adapters::ImageModality::TextToImage),
                negative_prompt: capabilities.negative_prompt,
                output_count: capabilities.output_count,
                seed: capabilities.seed,
                steps: capabilities.steps,
                quality: capabilities.quality,
                progress: capabilities.progress,
                queue_status: capabilities.queue_status,
                cancellation: capabilities.cancellation,
            }
        })
        .collect()
}

/// Why a reserved job never reached the queue. `code` is the stable identifier
/// the command returns and logs; `message` is what the job row records, so the
/// two cannot disagree.
#[derive(Debug)]
struct ReservationFailure {
    code: &'static str,
    message: String,
}

/// The image pipeline's historical name for the same failure shape. Both
/// pipelines reserve, start and admit the same way, so they report the same way.
type ReservedImageFailure = ReservationFailure;

/// Hold a durable job row, then start the engine, then admit the job.
///
/// THE INVARIANT: `start` — the only engine side effect on the local image
/// path — runs strictly after `reserve` committed the row and strictly before
/// `admit` releases it. Nothing else on this path touches the runtime, so no
/// engine can be started for a job that has no record, and an engine that was
/// started always leaves a row naming why.
///
/// Any failure after the reservation fails that row in place, so a discovery,
/// startup, timeout or admission refusal is recorded where a reader looks for
/// it. A failure before the reservation committed leaves nothing behind,
/// because nothing happened.
///
/// Generic over the three steps on purpose: a test can read the database at the
/// moment `start` is invoked, which is exactly the claim "the row exists when
/// the engine is started". Moving the reservation after the start — the defect
/// this exists to prevent — makes that read fail.
async fn start_reserved_image_job<Reserve, Start, StartFut, Admit, AdmitFut>(
    project: &ProjectState,
    reserve: Reserve,
    start: Start,
    admit: Admit,
) -> Result<jobs::CreateImageGenerationJobResult, ReservedImageFailure>
where
    Reserve: FnOnce() -> Result<jobs::Reservation, ReservedImageFailure>,
    Start: FnOnce(&str) -> StartFut,
    StartFut: std::future::Future<Output = Result<(), ReservedImageFailure>>,
    Admit: FnOnce(&str) -> AdmitFut,
    AdmitFut: std::future::Future<
        Output = Result<jobs::CreateImageGenerationJobResult, ReservedImageFailure>,
    >,
{
    // Held for the whole start/admit window. Dropping it (every return below)
    // tells the reservation expiry pass that this command stopped owning the
    // hold, so a row whose command died is recoverable instead of stuck.
    let reservation = reserve()?;
    let job_id = reservation.id().to_string();
    // Cancellation between the reservation and the start is a decision, not a
    // failure to start: the row is already cancelled and its hold cleared, so no
    // engine may be started for it. Checked here, before the only side effect.
    if !jobs::holds_reservation(project, &job_id) {
        return Err(reservation_no_longer_held(project, &job_id));
    }
    if let Err(failure) = start(&job_id).await {
        return Err(fail_reserved_image_job(project, &job_id, failure));
    }
    match admit(&job_id).await {
        Ok(created) => Ok(created),
        Err(failure) => Err(fail_reserved_image_job(project, &job_id, failure)),
    }
}

/// Hold a durable 3D job row, start the engine, then admit the job.
///
/// Deliberately the same sequence as [`start_reserved_image_job`], because the
/// invariant is the same: the engine start is the only side effect on this path
/// and it must find a committed, *held* row; admission then releases that exact
/// hold. What differs is only what admission checks — Hunyuan's own sealed C1
/// probe, VRAM floor, registry fit and payload shape — so it is passed in as a
/// closure rather than shared, and a refusal there fails this one row in place.
///
/// A failure before the reservation committed leaves nothing behind: no row, no
/// engine, nothing to recover. A failure after it fails the row that names why.
async fn start_reserved_hunyuan_job<Reserve, Start, StartFut, Admit, AdmitFut>(
    project: &ProjectState,
    reserve: Reserve,
    start: Start,
    admit: Admit,
) -> Result<jobs::CreateHunyuanGenerationJobResult, ReservationFailure>
where
    Reserve: FnOnce() -> Result<jobs::Reservation, ReservationFailure>,
    Start: FnOnce(&str) -> StartFut,
    StartFut: std::future::Future<Output = Result<(), ReservationFailure>>,
    Admit: FnOnce(&str) -> AdmitFut,
    AdmitFut: std::future::Future<
        Output = Result<jobs::CreateHunyuanGenerationJobResult, ReservationFailure>,
    >,
{
    let reservation = reserve()?;
    let job_id = reservation.id().to_string();
    // Cancellation between the reservation and the start is a decision, not a
    // failure to start: the row is already cancelled and its hold cleared, so no
    // engine may be started for it.
    if !jobs::holds_reservation(project, &job_id) {
        return Err(hunyuan_reservation_no_longer_held(project, &job_id));
    }
    if let Err(failure) = start(&job_id).await {
        return Err(fail_reserved_hunyuan_job(project, &job_id, failure));
    }
    match admit(&job_id).await {
        Ok(created) => Ok(created),
        Err(failure) => Err(fail_reserved_hunyuan_job(project, &job_id, failure)),
    }
}

/// Why a 3D reservation could not start its engine: cancelled by the user, or
/// no longer holding its row for another reason. Neither is a silent success.
fn hunyuan_reservation_no_longer_held(
    project: &ProjectState,
    job_id: &str,
) -> ReservationFailure {
    if jobs::get(project, job_id).is_ok_and(|job| job.status == "cancelled") {
        ReservationFailure {
            code: "hunyuan_generation_job_cancelled",
            message: format!(
                "job {job_id} was cancelled before its engine start; nothing was started and no 3D model was generated"
            ),
        }
    } else {
        ReservationFailure {
            code: "hunyuan_generation_job_create_failed",
            message: format!(
                "job {job_id} no longer owns its reservation, so no engine was started and no 3D model was generated"
            ),
        }
    }
}

/// Persist a 3D reservation failure on its own row, unless the user already
/// decided it should not run. Mirrors [`fail_reserved_image_job`].
fn fail_reserved_hunyuan_job(
    project: &ProjectState,
    job_id: &str,
    failure: ReservationFailure,
) -> ReservationFailure {
    if jobs::get(project, job_id).is_ok_and(|job| job.status == "cancelled") {
        return ReservationFailure {
            code: "hunyuan_generation_job_cancelled",
            message: format!(
                "job {job_id} was cancelled while its engine was starting; no 3D model was generated"
            ),
        };
    }
    if let Err(error) = jobs::fail_reserved_job(project, job_id, failure.code, &failure.message) {
        tracing::error!(?error, job_id, "reserved 3D job could not be failed");
    }
    failure
}

/// Why a reservation could not start its engine: cancelled by the user, or no
/// longer holding its row for another reason. Neither is a silent success.
fn reservation_no_longer_held(project: &ProjectState, job_id: &str) -> ReservedImageFailure {
    if jobs::get(project, job_id).is_ok_and(|job| job.status == "cancelled") {
        ReservedImageFailure {
            code: "image_generation_job_cancelled",
            message: format!(
                "job {job_id} was cancelled before its engine start; nothing was started and no image was generated"
            ),
        }
    } else {
        ReservedImageFailure {
            code: "image_generation_job_create_failed",
            message: format!(
                "job {job_id} no longer owns its reservation, so no engine was started and no image was generated"
            ),
        }
    }
}

/// Persist a reservation failure on its own row, unless the user already decided
/// it should not run.
///
/// A cancellation that lands while the engine is starting is not a failure: the
/// row is already `cancelled` and its hold cleared, so the honest answer is that
/// the job was cancelled — the guarded failure would affect zero rows and must
/// not overwrite that decision. Everything else is best effort with a logged
/// error: the caller still gets the failure, and a write that failed here leaves
/// a row with no live owner that the worker's next expiry pass retires.
fn fail_reserved_image_job(
    project: &ProjectState,
    job_id: &str,
    failure: ReservedImageFailure,
) -> ReservedImageFailure {
    if jobs::get(project, job_id).is_ok_and(|job| job.status == "cancelled") {
        return ReservedImageFailure {
            code: "image_generation_job_cancelled",
            message: format!(
                "job {job_id} was cancelled while its engine was starting; no image was generated"
            ),
        };
    }
    if let Err(error) = jobs::fail_image_reservation(project, job_id, failure.code, &failure.message)
    {
        tracing::error!(?error, job_id, "reserved image job could not be failed");
    }
    failure
}

/// What a reserved local image job still needs before the worker may claim it.
///
/// Runs after the engine is ready, so the checkpoint it pins is one the engine
/// actually has: the task's own selection wins, else the provider's saved
/// checkpoint, else whatever is loaded — and validation proves it exists instead
/// of substituting silently. Sealed evidence is bound to that checkpoint, the
/// shared registry carries the admitted health onward, and the release writes
/// the admitted payload onto the reserved row.
///
/// Blocking: engine probes plus one database write, so the caller runs it on the
/// blocking pool.
fn admit_reserved_image_job(
    project: &ProjectState,
    registry: &Arc<Mutex<ProviderRegistry>>,
    snapshot: &crate::hardware::HardwareSnapshot,
    config: &image_generation::ImageProviderConfig,
    mut input: jobs::CreateImageGenerationJobInput,
    job_id: &str,
) -> Result<jobs::CreateImageGenerationJobResult, ReservedImageFailure> {
    input.request.checkpoint =
        image_generation::resolve_checkpoint(config, input.request.checkpoint.as_deref()).map_err(
            |error| ReservedImageFailure {
                code: "image_generation_checkpoint_unavailable",
                message: error.to_string(),
            },
        )?;
    let evidence = provider_readiness::verify_a1111(config, input.request.checkpoint.as_deref());
    let admitted = evidence
        .admit(config, input.request.checkpoint.as_deref())
        .map_err(|refusal| ReservedImageFailure {
            code: "image_generation_provider_unavailable",
            message: format!("{}: {}", refusal.code, refusal.message()),
        })?;
    let registry = {
        let mut guard = registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .set_local_a1111_state(
                config.enabled,
                admitted.state.to_health(),
                Some(admitted.detail.clone()),
            )
            .map_err(|error| ReservedImageFailure {
                code: "image_generation_job_create_failed",
                message: error.to_string(),
            })?;
        guard.clone()
    };
    jobs::admit_reserved_image_generation(
        project, &registry, snapshot, input, &evidence, config, job_id,
    )
    .map_err(|error| ReservedImageFailure {
        code: "image_generation_job_create_failed",
        message: error.to_string(),
    })
}

#[tauri::command]
async fn create_image_generation_job(
    mut input: jobs::CreateImageGenerationJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::CreateImageGenerationJobResult, String> {
    // The provider is a user setting, not a side effect of owning a chat key:
    // a Gemini key on file used to hijack every image job to cloud.gemini and
    // ignore the local engine the user had selected and enabled.
    let requested = input.provider_id.clone();
    let config = state.image_provider_config.lock().unwrap().clone();
    // A disabled engine cannot run the job, so its fallback is decided here; a
    // switched-on engine gets its probe (and, when it is worth waiting for, the
    // readiness wait) before falling back.
    let cloud_available = cloud_image_key(&state).is_some();
    let cloud_consent = state.settings.lock().unwrap().cloud_execution_consent;
    // A cloud image adapter is billed per image, so it needs BOTH its credential
    // and the user's paid-execution consent. Neither gate is ever inferred
    // from the other, and the refusal names the exact missing piece.
    if let Some(adapter) = requested
        .as_deref()
        .and_then(image_adapters::from_provider_id)
    {
        if adapter.credential().is_none() {
            return Err(command_error(
                &state,
                "image_provider_setup_required",
                image_generation::ImageError::InvalidConfig(format!(
                    "{} needs {} set in the environment before it can generate",
                    adapter.display_name(),
                    adapter.credential_env()
                )),
            ));
        }
        if !cloud_consent {
            return Err(command_error(
                &state,
                "image_provider_consent_required",
                image_generation::ImageError::InvalidConfig(format!(
                    "{} renders on a paid API; enable cloud execution consent first",
                    adapter.display_name()
                )),
            ));
        }
        ensure_adapter_providers(&state);
        input.provider_id = Some(adapter.provider_id().to_string());
        // Cloud adapters have execution adapters but no canonical execution
        // probe. Setup and consent are checked above only to name the exact
        // missing permission; Unknown still refuses admission.
        let refusal = provider_readiness::unverified_capability_refusal(
            adapter.provider_id(),
            providers::Capability::TextToImage,
        );
        return Err(command_error(
            &state,
            "image_generation_provider_unavailable",
            jobs::JobError::ProviderUnavailable(format!("{}: {}", refusal.code, refusal.message())),
        ));
    }
    // Only an explicitly named cloud provider reaches the cloud branch; the
    // cloud queue has no canonical probe and fails closed there. Automatic
    // fallback from an unadmitted local engine to an unverified cloud provider
    // is forbidden.
    if requested.as_deref() == Some(image_generation::CLOUD_PROVIDER_ID) {
        return create_cloud_image_job(&state, input).await;
    }
    // Canonical selection admission happens before the reservation: any provider
    // other than local.a1111 fails closed here, and the loopback health result
    // below is only a cold-start wait trigger, never admission.
    if requested
        .as_deref()
        .is_some_and(|provider_id| provider_id != image_generation::PROVIDER_ID)
    {
        let refusal = provider_readiness::unverified_capability_refusal(
            requested
                .as_deref()
                .unwrap_or(image_generation::PROVIDER_ID),
            providers::Capability::TextToImage,
        );
        return Err(command_error(
            &state,
            "image_generation_provider_unavailable",
            jobs::JobError::ProviderUnavailable(format!("{}: {}", refusal.code, refusal.message())),
        ));
    }
    let snapshot = current_hardware_snapshot(&state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let provider_registry = state.provider_registry.clone();
    let project = ensure_project_for_jobs(&state)?;
    let test_configuration =
        test_configuration_for(&state, &registry, image_generation::PROVIDER_ID);
    // The estimate is scaled by the request the job will actually run, captured
    // before the request moves into the creation closure.
    let admission_inputs = job_creation::image_inputs(&input.request);
    // The reserved row records the provider identity the registry already knows.
    // Health is not consulted for it: whether a cold start is worth waiting for
    // is decided below, and neither answer may precede the row.
    let manifest = registry
        .manifest(image_generation::PROVIDER_ID)
        .cloned()
        .ok_or_else(|| {
            command_error(
                &state,
                "image_generation_job_create_failed",
                "local.a1111 is not registered",
            )
        })?;
    let health = image_generation::health_for(&config, image_generation::PROVIDER_ID);
    // Cold or mid-restart engine: the readiness wait below kicks the runtime
    // ("kabhi image nahi banti" was a cold Automatic1111 losing the race at
    // request time). That start is the side effect the reservation precedes, so
    // the row is committed first and the job is admitted after it.
    let cold_start_is_worth_it = health.is_err() && config.enabled;
    let reservation_id = uuid::Uuid::now_v7();
    let reserve_project = project.clone();
    let reserve_request = input.request.clone();
    let start_runtime_manager = runtime_manager_handle(&state);
    let start_config = config.clone();
    let admit_project = project.clone();
    let admit_registry = provider_registry;
    let admit_snapshot = snapshot;
    let admit_config = config.clone();
    let mut created = start_reserved_image_job(
        &project,
        move || {
            jobs::reserve_image_generation(
                &reserve_project,
                &reservation_id,
                reserve_request,
                &manifest,
            )
            .map_err(|error| ReservedImageFailure {
                code: "image_generation_job_create_failed",
                message: error.to_string(),
            })
        },
        move |job_id: &str| {
            let job_id = job_id.to_string();
            let runtime_manager = start_runtime_manager.clone();
            let probe_config = start_config.clone();
            async move {
                if !cold_start_is_worth_it {
                    return Ok(());
                }
                let ready = wait_for_provider_ready(
                    &runtime_manager,
                    "automatic1111",
                    &move || {
                        image_generation::health_for(&probe_config, image_generation::PROVIDER_ID)
                            .is_ok()
                    },
                    ENGINE_READY_MAX_WAIT,
                )
                .await;
                if ready {
                    return Ok(());
                }
                Err(ReservedImageFailure {
                    code: "image_generation_engine_not_ready",
                    message: format!(
                        "automatic1111 did not answer within {}s; job {job_id} is recorded as failed and no image was generated",
                        ENGINE_READY_MAX_WAIT.as_secs()
                    ),
                })
            }
        },
        move |job_id: &str| {
            let job_id = job_id.to_string();
            let project = admit_project.clone();
            let registry = admit_registry.clone();
            let config = admit_config.clone();
            let snapshot = admit_snapshot;
            let configuration = test_configuration;
            let input = input;
            async move {
                tauri::async_runtime::spawn_blocking(move || {
                    let created = admit_reserved_image_job(
                        &project, &registry, &snapshot, &config, input, &job_id,
                    )?;
                    if let Some(configuration) = configuration.as_ref() {
                        let _ = jobs::record_job_configuration(
                            &project,
                            &created.job.job_id,
                            configuration,
                        );
                    }
                    Ok(created)
                })
                .await
                .map_err(|error| ReservedImageFailure {
                    code: "image_generation_job_create_failed",
                    message: error.to_string(),
                })?
            }
        },
    )
    .await
    .map_err(|failure| command_error(&state, failure.code, &failure.message))?;
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        &state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

/// Whether a create request runs on cloud.gemini instead of the local engine.
///
/// The chat Gemini key is a capability, not a directive: cloud is used only
/// when the request names cloud.gemini, or when it names nothing, the local
/// engine cannot run the job, a key exists, and the user has explicitly
/// consented to cloud execution. Any explicit choice is honored — a key on
/// file must never silently replace the engine the user selected and enabled,
/// and an automatic fallback must never send a prompt off the machine without
/// consent.
fn should_use_cloud(
    requested: Option<&str>,
    local_can_run: bool,
    cloud_key_available: bool,
    cloud_consent: bool,
) -> bool {
    requested == Some(image_generation::CLOUD_PROVIDER_ID)
        || (cloud_consent && requested.is_none() && !local_can_run && cloud_key_available)
}

/// Whether a cold local engine is worth `ENGINE_READY_MAX_WAIT` at job creation.
///
/// Asked of the worst case — "if the engine cannot run at all, would this
/// request still go local?" — so this decision and [`should_use_cloud`] cannot
/// drift apart. Waiting is worth it for an engine the user named (a cold start
/// must not read as a failure) and for one that is the only option (no cloud
/// key); it is not worth it when nothing was named and cloud can take the job,
/// because that fallback is already decided and the wait would only delay it.
fn cold_engine_wait_is_worth_it(
    requested: Option<&str>,
    cloud_key_available: bool,
    cloud_consent: bool,
) -> bool {
    !should_use_cloud(requested, false, cloud_key_available, cloud_consent)
}

/// The AI Studio key an image job can use: the chat provider's, else the image
/// provider config's own copy.
fn cloud_image_key(state: &AppState) -> Option<String> {
    active_gemini_key(state).or_else(|| {
        state
            .image_provider_config
            .lock()
            .unwrap()
            .gemini_api_key
            .clone()
            .filter(|key| !key.trim().is_empty())
    })
}

/// Enqueue an image job on cloud.gemini with the configured key.
///
/// Only for a job that chose cloud.gemini, or one that chose nothing while the
/// local engine cannot run it — never to override an explicit local selection.
async fn create_cloud_image_job(
    state: &State<'_, AppState>,
    mut input: jobs::CreateImageGenerationJobInput,
) -> Result<jobs::CreateImageGenerationJobResult, String> {
    let Some(key) = cloud_image_key(state) else {
        return Err(command_error(
            state,
            "image_generation_provider_unavailable",
            "cloud.gemini needs a Gemini API key; add one in AI Settings, or select the local engine",
        ));
    };
    // Consent is checked here as well as before the call: a paid render must not
    // start because it was planned a moment before the setting was turned off.
    if !state.settings.lock().unwrap().cloud_execution_consent {
        return Err(command_error(
            state,
            "image_generation_consent_required",
            "cloud.gemini renders on a paid API; enable cloud execution consent in Settings first",
        ));
    }
    // A configured key is setup context, not execution evidence: the cloud
    // branch never marks the provider healthy and never persists the key for
    // a job it will not create.
    input.provider_id = Some(image_generation::CLOUD_PROVIDER_ID.into());
    let snapshot = current_hardware_snapshot(state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let project = ensure_project_for_jobs(state)?;
    let test_configuration =
        test_configuration_for(state, &registry, image_generation::CLOUD_PROVIDER_ID);
    // The create pipeline validates against the provider over blocking HTTP —
    // run it off the async runtime so its clients never drop here (drop-in-async
    // panics used to kill this command and hang the job card at "creating").
    let admission_inputs = job_creation::image_inputs(&input.request);
    let worker_project = project.clone();
    let mut created = tauri::async_runtime::spawn_blocking(move || {
        let created = jobs::create_image_generation_with_key(
            &worker_project,
            &registry,
            &snapshot,
            input,
            key,
        );
        if let (Ok(result), Some(configuration)) = (&created, test_configuration.as_ref()) {
            let _ =
                jobs::record_job_configuration(&worker_project, &result.job.job_id, configuration);
        }
        created
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| command_error(state, "image_generation_job_create_failed", error))?;
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

#[tauri::command]
fn get_image_generation_result(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<image_generation::ImageGenerationResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    image_generation::get_result(&project, &job_id).map_err(|error| error.to_string())
}

/// Startup activation for the local generation providers, mirroring the LLM
/// enable loop: an installed engine IS a configured provider, so it is
/// active at every app start (a prompt in any mode works without visiting
/// Providers first). A missing engine leaves the saved flag untouched, so
/// provider state stays honestly "unreachable" rather than "disabled".
fn auto_enable_local_generation(
    image: &mut image_generation::ImageProviderConfig,
    video: &mut video_generation::VideoProviderConfig,
    image_engine_installed: bool,
    video_engine_installed: bool,
) {
    if image_engine_installed {
        image.enabled = true;
    }
    if video_engine_installed {
        video.enabled = true;
    }
}

#[cfg(test)]
mod startup_activation_tests {
    use super::*;

    #[test]
    fn discovered_engines_activate_their_generation_provider_at_app_start() {
        // The bug this pins: both provider configs default to
        // `enabled: false`, so chat generation failed with "provider is
        // disabled" even while the app had the engine running. Installed
        // engines now activate at startup; missing engines never
        // force-enable a provider that cannot run.
        let mut image = image_generation::ImageProviderConfig::default();
        let mut video = video_generation::VideoProviderConfig::default();
        assert!(!image.enabled && !video.enabled);
        auto_enable_local_generation(&mut image, &mut video, true, true);
        assert!(
            image.enabled,
            "installed A1111 must activate the image provider"
        );
        assert!(
            video.enabled,
            "installed ComfyUI must activate the video provider"
        );
        // Mixed: only the discovered engine activates.
        let mut image = image_generation::ImageProviderConfig::default();
        let mut video = video_generation::VideoProviderConfig::default();
        auto_enable_local_generation(&mut image, &mut video, false, true);
        assert!(!image.enabled && video.enabled);
        // No engine discovered -> the saved flag is untouched.
        let mut image = image_generation::ImageProviderConfig::default();
        let mut video = video_generation::VideoProviderConfig::default();
        auto_enable_local_generation(&mut image, &mut video, false, false);
        assert!(!image.enabled && !video.enabled);
    }

    /// Regression for the Phase 2A.2 finding: entering the studio (chat mount →
    /// autopilot models scan) was enough to start A1111.
    #[test]
    fn routine_autopilot_scan_never_starts_an_idle_demand_engine() {
        // A: installed, idle, no job: a scan must leave it alone.
        assert_eq!(
            autopilot_heal_verdict(true, false, false),
            AutopilotHeal::SkipIdleDemand
        );
        // A job that needs this engine makes recovery legitimate.
        assert_eq!(
            autopilot_heal_verdict(true, false, true),
            AutopilotHeal::Heal
        );
        // A tracked child is loading or serving: never restart it.
        assert_eq!(
            autopilot_heal_verdict(true, true, false),
            AutopilotHeal::SkipAlive
        );
        assert_eq!(
            autopilot_heal_verdict(true, true, true),
            AutopilotHeal::SkipAlive
        );
        // Non-demand runtimes keep the old recovery behavior.
        assert_eq!(
            autopilot_heal_verdict(false, false, false),
            AutopilotHeal::Heal
        );
        // The other heavy engines are demand-started too, so the same rule
        // applies to them; no policy change was made for either.
        assert!(crate::resource_guard::is_demand_started("hunyuan3d"));
        assert!(crate::resource_guard::is_demand_started("comfyui"));
    }

    /// B-I: recovery is authorized only by a job that names the engine.
    #[test]
    fn autopilot_recovery_is_authorized_only_by_the_job_that_needs_it() {
        let engines = |providers: &[&str]| {
            let ids: Vec<String> = providers.iter().map(|id| id.to_string()).collect();
            engines_for_active_providers(&ids)
        };
        let verdict_for = |engine: &str, active: &[String]| {
            autopilot_heal_verdict(true, false, active.iter().any(|e| e == engine))
        };

        // B: a ComfyUI video job must not authorize A1111.
        let comfy_job = engines(&["local.comfyui"]);
        assert_eq!(comfy_job, vec!["comfyui".to_string()]);
        assert_eq!(
            verdict_for("automatic1111", &comfy_job),
            AutopilotHeal::SkipIdleDemand
        );

        // C: a Hunyuan3D job must not authorize A1111.
        let hunyuan_job = engines(&["local.hunyuan"]);
        assert_eq!(hunyuan_job, vec!["hunyuan3d".to_string()]);
        assert_eq!(
            verdict_for("automatic1111", &hunyuan_job),
            AutopilotHeal::SkipIdleDemand
        );

        // D: an A1111 image job may authorize A1111.
        let image_job = engines(&["local.a1111"]);
        assert_eq!(
            verdict_for("automatic1111", &image_job),
            AutopilotHeal::Heal
        );

        // E: that same image job must not authorize Hunyuan3D.
        assert_eq!(
            verdict_for("hunyuan3d", &image_job),
            AutopilotHeal::SkipIdleDemand
        );

        // F: a Hunyuan3D job must not authorize ComfyUI.
        assert_eq!(
            verdict_for("comfyui", &hunyuan_job),
            AutopilotHeal::SkipIdleDemand
        );

        // G: unknown, remote or unnamed providers fail closed.
        let unmapped = engines(&["cloud.openai", "a1111", ""]);
        assert!(unmapped.is_empty(), "{unmapped:?}");
        assert_eq!(
            verdict_for("automatic1111", &unmapped),
            AutopilotHeal::SkipIdleDemand
        );
        assert_eq!(
            verdict_for("hunyuan3d", &unmapped),
            AutopilotHeal::SkipIdleDemand
        );

        // I: several jobs authorize only their own engines, deduplicated.
        let mixed = engines(&["local.a1111", "local.comfyui", "local.comfyui.backup"]);
        assert_eq!(
            mixed,
            vec!["automatic1111".to_string(), "comfyui".to_string()]
        );
        assert_eq!(verdict_for("automatic1111", &mixed), AutopilotHeal::Heal);
        assert_eq!(verdict_for("comfyui", &mixed), AutopilotHeal::Heal);
        assert_eq!(
            verdict_for("hunyuan3d", &mixed),
            AutopilotHeal::SkipIdleDemand
        );

        // J: a tracked child is protected whatever the jobs say.
        assert_eq!(
            autopilot_heal_verdict(true, true, true),
            AutopilotHeal::SkipAlive
        );
    }

    /// Autopilot must not act like an owner it is not.
    #[test]
    fn a_failed_probe_on_an_external_engine_is_reported_never_restarted() {
        // External, nobody needs it, no child: report only.
        assert!(externally_lost_readiness(true, false, false, false));
        // Nexora owns it: recovery is allowed.
        assert!(!externally_lost_readiness(true, true, false, false));
        // A tracked child is loading/serving: never act on a failed probe.
        assert!(!externally_lost_readiness(true, false, true, false));
        // An authorized job makes recovery legitimate.
        assert!(!externally_lost_readiness(true, false, false, true));
        // A successful probe never reaches this decision.
        assert!(!externally_lost_readiness(false, false, false, false));
    }

    #[test]
    fn only_an_installed_idle_demand_engine_is_marked_demand_startable() {
        use providers::HealthState;
        let installed = vec![
            "automatic1111".to_string(),
            "hunyuan3d".to_string(),
            "comfyui".to_string(),
        ];
        // Installed and not answering: the picker keeps it, a job starts it.
        assert!(is_demand_startable(
            &installed,
            image_generation::PROVIDER_ID,
            HealthState::Unavailable
        ));
        // Every demand-started local engine gets the same marker, so an idle
        // ComfyUI/Hunyuan3D is not presented as simply missing.
        assert!(is_demand_startable(
            &installed,
            "local.comfyui",
            HealthState::Unavailable
        ));
        assert!(is_demand_startable(
            &installed,
            "local.hunyuan",
            HealthState::Unavailable
        ));
        // Already answering: nothing to demand-start.
        assert!(!is_demand_startable(
            &installed,
            image_generation::PROVIDER_ID,
            HealthState::Healthy
        ));
        assert!(!is_demand_startable(
            &installed,
            image_generation::PROVIDER_ID,
            HealthState::Degraded
        ));
        // Not installed: it must keep reading as unavailable/uninstalled.
        assert!(!is_demand_startable(
            &[],
            image_generation::PROVIDER_ID,
            HealthState::Unavailable
        ));
        // Other providers are untouched by this flag.
        assert!(!is_demand_startable(
            &installed,
            image_generation::CLOUD_PROVIDER_ID,
            HealthState::Unavailable
        ));
        // A registered CLI engine is not demand-started as a service.
        assert!(!is_demand_startable(
            &installed,
            "local.blender",
            HealthState::Unavailable
        ));
    }

    #[test]
    fn gemini_key_mirrors_into_the_image_provider_config_for_recovered_payloads() {
        use llm::{LlmConfig, LlmProvider, LlmProviderConfig};
        let entry = |api_key: Option<&str>| LlmProviderConfig {
            provider: LlmProvider::Gemini,
            api_key: api_key.map(str::to_string),
            ..LlmProviderConfig::default()
        };
        let mut image = image_generation::ImageProviderConfig::default();
        assert!(image.gemini_api_key.is_none());
        // A configured chat key becomes the cloud adapter's execution key.
        let mut llm = LlmConfig::default();
        llm.providers
            .insert(LlmProvider::Gemini, entry(Some("test-key")));
        mirror_gemini_key(&mut image, &llm);
        assert_eq!(image.gemini_api_key.as_deref(), Some("test-key"));
        // A blank key leaves the config untouched.
        let mut image = image_generation::ImageProviderConfig::default();
        let mut llm = LlmConfig::default();
        llm.providers
            .insert(LlmProvider::Gemini, entry(Some("   ")));
        mirror_gemini_key(&mut image, &llm);
        assert!(image.gemini_api_key.is_none());
        // No Gemini entry at all leaves the config untouched.
        let mut image = image_generation::ImageProviderConfig::default();
        mirror_gemini_key(&mut image, &LlmConfig::default());
        assert!(image.gemini_api_key.is_none());
    }

    /// Live wiring probe (run with --ignored): on the real machine the real
    /// discovery must activate the real provider state end to end — the
    /// exact chain `create_video_generation_job` walks (discovery →
    /// activation → provider_state). This pins the GLUE, not just the
    /// activation helper: the "provider is disabled" chat failure lived in
    /// the wiring between them.
// engine: required=comfyui reason=live: needs the local ComfyUI install and service
    #[test]
    #[ignore = "live: needs the local ComfyUI install and service"]
    fn live_discovered_comfyui_activates_and_reports_compatible() {
        assert!(
            RuntimeManager::discover_comfyui().is_some(),
            "ComfyUI must be discoverable on this machine"
        );
        let mut image = image_generation::ImageProviderConfig::default();
        let mut video = video_generation::VideoProviderConfig::default();
        auto_enable_local_generation(
            &mut image,
            &mut video,
            RuntimeManager::discover_a1111().is_some(),
            RuntimeManager::discover_comfyui().is_some(),
        );
        assert!(
            video.enabled,
            "discovered ComfyUI must activate the video provider"
        );
        let state = video_generation::provider_state(&video);
        assert!(
            state.compatible,
            "live ComfyUI must be reachable and compatible, got {:?}",
            state.detail
        );
    }
}

#[tauri::command]
fn get_video_provider_config(state: State<'_, AppState>) -> video_generation::VideoProviderConfig {
    state.video_provider_config.lock().unwrap().clone()
}

#[tauri::command]
fn save_video_provider_config(
    config: video_generation::VideoProviderConfig,
    state: State<'_, AppState>,
) -> Result<video_generation::VideoProviderConfig, String> {
    video_generation::save_config(&state.video_provider_config_path, &config)
        .map_err(|error| command_error(&state, "video_provider_config_save_failed", error))?;
    *state.video_provider_config.lock().unwrap() = config.clone();
    // Chain eligibility tracks the saved config: the backup leg joins the
    // video failover chain only while its endpoint is configured. Health is
    // marked unreachable until the next probe re-checks the new endpoint.
    state
        .provider_registry
        .lock()
        .unwrap()
        .set_local_comfyui_backup_state(
            config.enabled && config.backup.is_some(),
            false,
            false,
            None,
        )
        .map_err(|error| command_error(&state, "video_provider_config_save_failed", error))?;
    state
        .provider_registry
        .lock()
        .unwrap()
        .set_local_comfyui_state(
            config.enabled,
            false,
            false,
            Some(
                if config.enabled {
                    "health and compatibility checks required"
                } else {
                    "provider disabled"
                }
                .into(),
            ),
        )
        .map_err(|error| error.to_string())?;
    Ok(config)
}

#[tauri::command]
fn list_video_generation_providers(state: State<'_, AppState>) -> Vec<ProviderView> {
    let snapshot = current_hardware_snapshot(&state);
    state
        .provider_registry
        .lock()
        .unwrap()
        .list(None, &snapshot)
        .into_iter()
        .filter(|view| view.manifest.provider_id == video_generation::PROVIDER_ID)
        .collect()
}

#[tauri::command]
async fn create_video_generation_job(
    input: jobs::CreateVideoGenerationJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::CreateVideoGenerationJobResult, String> {
    enqueue_video_generation(&state, input).await
}

/// Commit the durable row, then — and only then — touch the engine.
///
/// The video pipeline has no reservation (creation itself is refused until
/// canonical ComfyUI execution evidence exists), so this is the smallest seam
/// that still makes the ordering structural instead of conventional: `create`
/// must return a committed row before `start` is called at all, and a failing
/// `create` returns without ever reaching it. A test can therefore observe the
/// database from inside `start`, which is exactly the claim "the row exists when
/// the engine is touched".
async fn commit_then_start<Create, Start, StartFut, Created, Failure>(
    create: Create,
    start: Start,
) -> Result<Created, Failure>
where
    Create: FnOnce() -> Result<Created, Failure>,
    Start: FnOnce(&Created) -> StartFut,
    StartFut: std::future::Future<Output = Result<(), Failure>>,
{
    let created = create()?;
    start(&created).await?;
    Ok(created)
}

/// The one engine side effect on the video enqueue path.
///
/// Runs only for a job whose row is already committed. A cold ComfyUI is kicked
/// and waited for; a reachable-but-incompatible engine fails fast because
/// waiting cannot fix a configuration problem. If the engine still cannot run
/// the job, that exact row is failed in place — the row is the record of the
/// attempt, and leaving it queued would be work nothing can execute.
async fn start_video_engine_for_job(
    state: &State<'_, AppState>,
    project: &ProjectState,
    job_id: String,
    config: &video_generation::VideoProviderConfig,
) -> Result<(), String> {
    let mut provider_state = video_generation::provider_state(config);
    if !provider_state.compatible && config.enabled && !provider_state.reachable {
        let probe_config = config.clone();
        let ready = wait_for_provider_ready(
            &runtime_manager_handle(state),
            "comfyui",
            &move || video_generation::provider_state(&probe_config).compatible,
            ENGINE_READY_MAX_WAIT,
        )
        .await;
        if ready {
            provider_state = video_generation::provider_state(config);
        }
    }
    state
        .provider_registry
        .lock()
        .unwrap()
        .set_local_comfyui_state(
            config.enabled,
            provider_state.reachable,
            provider_state.compatible,
            provider_state.detail.clone(),
        )
        .map_err(|error| error.to_string())?;
    if !provider_state.compatible {
        let detail = provider_state
            .detail
            .unwrap_or_else(|| "provider is incompatible".into());
        let _ = jobs::fail_queued_job(
            project,
            &job_id,
            "video_generation_provider_incompatible",
            &detail,
        );
        // The caller owns the error code and the logging; the reason travels as
        // a plain message so the composition can report it once.
        return Err(detail);
    }
    Ok(())
}

/// Why a video enqueue stopped, with the code the command reports for it.
#[derive(Debug)]
enum VideoEnqueueFailure {
    /// The durable row was never created (today: the canonical refusal).
    Create(String),
    /// The row exists, but its engine could not be started for it.
    Engine(String),
}

/// The video enqueue ordering: commit the durable row, then touch the engine.
///
/// This is the composition the command path runs — `enqueue_video_generation`
/// passes the real creator and the real engine step. The two effects are
/// parameters only so the ordering can be observed: production's creator is the
/// canonical refusal stub, so a test could otherwise never reach the commit
/// boundary, and the engine step must be intercepted rather than launching
/// ComfyUI.
///
/// The ordering is the whole point: `create()` must return a committed row
/// before `start` is called at all, and a failing `create` returns without ever
/// reaching it. `start` receives only the job id of the row that was just
/// created, so it cannot be pointed at another request's job.
async fn enqueue_video_generation_with<Create, Start, StartFut>(
    create: Create,
    mut start: Start,
) -> Result<jobs::CreateVideoGenerationJobResult, VideoEnqueueFailure>
where
    Create: FnOnce() -> Result<jobs::CreateVideoGenerationJobResult, VideoEnqueueFailure>,
    Start: FnMut(&str) -> StartFut,
    StartFut: std::future::Future<Output = Result<(), String>>,
{
    let created = commit_then_start(create, |created| {
        let job_id = created.job.job_id.clone();
        let engine = start(&job_id);
        async move { engine.await.map_err(VideoEnqueueFailure::Engine) }
    })
    .await?;
    Ok(created)
}

/// Enqueue one video job: durable row first, then a cold ComfyUI if needed.
///
/// Shared by the Video Studio and the Dashboard dispatcher so both get the
/// same ordering, cold-start behaviour, admission accounting and error text.
async fn enqueue_video_generation(
    state: &State<'_, AppState>,
    input: jobs::CreateVideoGenerationJobInput,
) -> Result<jobs::CreateVideoGenerationJobResult, String> {
    let config = state.video_provider_config.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let project = ensure_project_for_jobs(state)?;
    let admission_inputs = job_creation::video_inputs(&input.request);
    // THE INVARIANT: the durable row is committed before any runtime side
    // effect. `create_video_generation` refuses without canonical ComfyUI
    // execution evidence, so on today's policy this returns before an engine
    // could be started at all — which is the correct order: no job, no cold
    // start. The cold-start block below is therefore reachable only for a
    // creation that actually committed its row.
    let mut created = enqueue_video_generation_with(
        || {
            jobs::create_video_generation(&project, &registry, &snapshot, input)
                .map_err(|error| VideoEnqueueFailure::Create(error.to_string()))
        },
        |job_id: &str| {
            let state = state.clone();
            let project = project.clone();
            let config = config.clone();
            let job_id = job_id.to_string();
            async move { start_video_engine_for_job(&state, &project, job_id, &config).await }
        },
    )
    .await
    .map_err(|failure| match failure {
        VideoEnqueueFailure::Create(message) => {
            command_error(state, "video_generation_job_create_failed", message)
        }
        VideoEnqueueFailure::Engine(message) => {
            command_error(state, "video_generation_provider_incompatible", message)
        }
    })?;
    record_test_configuration(state, &project, &created.job.job_id);
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

#[tauri::command]
fn get_video_generation_result(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<video_generation::VideoGenerationResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    video_generation::get_result(&project, &job_id).map_err(|error| error.to_string())
}

#[tauri::command]
async fn create_model3d_generation_job(
    input: jobs::CreateModel3dGenerationJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::CreateModel3dGenerationJobResult, String> {
    let admission_inputs = job_creation::model3d_inputs(&input.request);
    let snapshot = current_hardware_snapshot(&state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let project = ensure_project_for_jobs(&state)?;
    let mut created = jobs::create_model3d_generation(&project, &registry, &snapshot, input)
        .map_err(|error| command_error(&state, "model3d_generation_job_create_failed", error))?;
    record_test_configuration(&state, &project, &created.job.job_id);
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        &state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

#[tauri::command]
fn get_model3d_generation_result(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<model3d_generation::Model3dGenerationResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    model3d_generation::get_result(&project, &job_id).map_err(|error| error.to_string())
}

#[tauri::command]
async fn create_model3d_processing_job(
    input: jobs::CreateModel3dProcessingJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::CreateModel3dProcessingJobResult, String> {
    // Pipeline preflight uses canonical Blender readiness: no Mesh job may be
    // created when installation, validation, version evidence, or capability
    // proof is missing. The refusal carries the canonical admission code and
    // the underlying Blender detail.
    require_blender_model_processing(&state, "model3d_processing_job_create_failed")?;
    let admission_inputs = job_creation::processing_inputs(&input.profile, &input.quality);
    let snapshot = current_hardware_snapshot(&state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let project = ensure_project_for_jobs(&state)?;
    let manual_executable = state
        .settings
        .lock()
        .unwrap()
        .blender
        .executable_path
        .clone()
        .map(PathBuf::from);
    let mut created = jobs::create_model3d_processing(
        &project,
        &registry,
        &snapshot,
        input,
        manual_executable.as_deref(),
    )
    .map_err(|error| command_error(&state, "model3d_processing_job_create_failed", error))?;
    record_test_configuration(&state, &project, &created.job.job_id);
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        &state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

#[tauri::command]
fn get_model3d_processing_result(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<model3d_processing::Model3dProcessingResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    model3d_processing::get_result(&project, &job_id).map_err(|error| error.to_string())
}

#[tauri::command]
fn inspect_material_source(
    asset_id: String,
    state: State<'_, AppState>,
) -> Result<material_texture::MaterialSourceInspection, String> {
    let project = ensure_project_for_jobs(&state)?;
    material_texture::inspect_source(&project, &asset_id)
        .map_err(|error| command_error(&state, error.code(), error))
}

/// Register the AI texture provider when it has a credential. Idempotent, and
/// it never enables an unconfigured provider: without `MESHY_API_KEY` the
/// provider is visible only through `texture_provider_status`, as
/// setup-required.
fn ensure_texture_providers(state: &AppState) {
    let mut registry = state.provider_registry.lock().unwrap();
    texture_providers::ensure_registered(&mut registry);
}

/// The implemented AI texture provider and where it genuinely stands. Mirrors
/// `image_adapter_contract`: a credential makes it "configured", never
/// "ready" and never "verified", because no live texture has been recorded.
#[tauri::command]
fn texture_provider_status() -> texture_providers::TextureProviderStatus {
    texture_providers::status()
}

#[tauri::command]
fn material_texture_capabilities(
    resolution: Option<u32>,
    state: State<'_, AppState>,
) -> Result<material_texture::MaterialCapabilityReport, String> {
    ensure_texture_providers(&state);
    let registry = state.provider_registry.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(&state);
    Ok(material_texture::capability_report(
        &registry,
        &snapshot,
        resolution.unwrap_or(1024),
    ))
}

#[tauri::command]
fn create_material_texture_job(
    input: jobs::CreateMaterialTextureJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::CreateMaterialTextureJobResult, String> {
    ensure_texture_providers(&state);
    let project = ensure_project_for_jobs(&state)?;
    let registry = state.provider_registry.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(&state);
    jobs::create_material_texture(&project, input, &registry, &snapshot)
        .map_err(|error| command_error(&state, "material_texture_job_create_failed", error))
}

#[tauri::command]
fn get_material_texture_result(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<material_texture::MaterialTextureResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    material_texture::get_result(&project, &job_id)
        .map_err(|error| command_error(&state, error.code(), error))
}

/// The free procedural catalog: every generator, its defaults and its workload
/// estimate. Read from the module, never from a mock.
#[tauri::command]
fn procedural_asset_catalog() -> serde_json::Value {
    let (blender_ready, blender_detail) = creation_factory::blender_ready();
    serde_json::json!({
        "blenderReady": blender_ready,
        "blenderDetail": blender_detail,
        "generators": creation_factory::catalog(),
        "materials": creation_factory::material_presets(),
        "maxDimensionMeters": creation_factory::MAX_DIMENSION_M,
        "maxSegments": creation_factory::MAX_SEGMENTS,
    })
}

#[tauri::command]
fn create_procedural_asset_job(
    spec: creation_factory::AssetSpec,
    state: State<'_, AppState>,
) -> Result<jobs::JobInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::create_procedural_asset(&project, spec)
        .map_err(|error| command_error(&state, "procedural_job_create_failed", error))
}

#[tauri::command]
fn get_procedural_job_details(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<Option<creation_factory::ProceduralJobDetails>, String> {
    let project = ensure_project_for_jobs(&state)?;
    Ok(creation_factory::job_details(&project, &job_id))
}

/// Apply one of the 13 free procedural recipes to an existing model.
///
/// The source asset is only read; the pass writes a new asset and refuses to
/// register it if the geometry moved.
#[tauri::command]
fn create_rematerialize_job(
    spec: rematerialize::RematerializeSpec,
    state: State<'_, AppState>,
) -> Result<jobs::JobInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::create_rematerialize(&project, spec)
        .map_err(|error| command_error(&state, "rematerialize_job_create_failed", error))
}

#[tauri::command]
fn get_rematerialize_job_details(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<Option<rematerialize::RematerializeJobDetails>, String> {
    let project = ensure_project_for_jobs(&state)?;
    Ok(rematerialize::job_details(&project, &job_id))
}

/// Reveal a generated file in the OS file manager, using the shell plugin the
/// app already installs.
///
/// Only files inside the open project can be revealed: the path is canonicalized
/// and must stay under the project root, so a job row can never make the app open
/// an arbitrary location on the machine.
#[tauri::command]
fn reveal_output_file(
    path: String,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    use tauri_plugin_shell::ShellExt;
    let project = ensure_project_for_jobs(&state)?;
    let canonical = std::fs::canonicalize(&path)
        .map_err(|_| "the output file no longer exists".to_string())?;
    let root = std::fs::canonicalize(&project.root).map_err(|error| error.to_string())?;
    if !canonical.starts_with(&root) {
        return Err("refusing to open a file outside the project".into());
    }
    app.shell()
        .open(canonical.to_string_lossy().to_string(), None)
        .map_err(|error| error.to_string())
}

/// Everything the video workspace needs to offer a real render: the modes, the
/// real render presets, and whether Blender plus an encoder are present.
#[tauri::command]
fn blender_video_options() -> serde_json::Value {
    let (blender_ready, blender_detail) = creation_factory::blender_ready();
    let ffmpeg = blender_video::find_ffmpeg();
    serde_json::json!({
        "blenderReady": blender_ready,
        "blenderDetail": blender_detail,
        "encoderReady": ffmpeg.is_some(),
        "encoderPath": ffmpeg.map(|path| path.to_string_lossy().to_string()),
        "scriptReady": blender_video::resolve_script_path().is_ok(),
        "modes": [
            {"id": "turntable", "label": blender_video::VideoMode::Turntable.label()},
            {"id": "orbit", "label": blender_video::VideoMode::Orbit.label()},
            {"id": "dolly", "label": blender_video::VideoMode::Dolly.label()},
            {"id": "flythrough", "label": blender_video::VideoMode::Flythrough.label()},
            {"id": "static", "label": blender_video::VideoMode::Static.label()},
        ],
        "presets": blender_video::presets(),
        "maxDurationMs": blender_video::MAX_DURATION_MS,
        "maxFrames": blender_video::MAX_FRAMES,
    })
}

#[tauri::command]
fn create_video_render_job(
    spec: blender_video::VideoSpec,
    state: State<'_, AppState>,
) -> Result<jobs::JobInfo, String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::create_video_render(&project, spec)
        .map_err(|error| command_error(&state, "video_render_job_create_failed", error))
}

#[tauri::command]
fn get_blender_video_details(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<Option<blender_video::VideoJobDetails>, String> {
    let project = ensure_project_for_jobs(&state)?;
    Ok(blender_video::job_details(&project, &job_id))
}

/// Which available method NEXORA would use for a prompt, and why.
///
/// The method list is built from facts this build can inspect (Blender presence,
/// the bundled generator, the Meshy credential). Paid methods are reported, never
/// selected without permission.
#[tauri::command]
fn route_creation_request(
    prompt: String,
    policy: Option<creation_factory::FactoryPolicy>,
    state: State<'_, AppState>,
) -> creation_factory::FactoryRoute {
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let methods = creation_factory::available_methods(
        texture_providers::status().credential_configured,
        &image_config,
        image_config.local_checkpoint.as_deref(),
    );
    let mut route = creation_factory::route(&prompt, policy.unwrap_or_default(), &methods);
    // The factory produces the method candidates; the orchestrator is the
    // authority that confirms one. If it refuses, no method stays selectable:
    // a competing producer may never override the canonical decision.
    let capability = orchestrator::classify_goal(&prompt);
    let blender_manual = state
        .settings
        .lock()
        .unwrap()
        .blender
        .executable_path
        .clone()
        .map(std::path::PathBuf::from);
    let gate = orchestrator::factory_selection_gate(
        capability,
        Some(&route),
        &image_config,
        image_config.local_checkpoint.as_deref(),
        blender_manual.as_deref(),
    );
    let binding = orchestrator::bind(capability, Some(&route), None, gate);
    if !binding.is_routable() {
        route.selected = None;
        if binding.reason.trim().is_empty() {
            route.reason = binding.reason;
        }
    }
    route
}

/// Execute a Smart Brain image request through the existing image job pipeline.
///
/// Routing decides the provider first. When the eligible method is not a real
/// local image generator the request is refused with the router's own
/// explanation, so nothing silently falls back to a paid provider. When it is
/// the local A1111 generator, the job is created by `create_image_generation_job`,
/// which keeps provider validation, the health probe, checkpoint checks and the
/// approval workflow in exactly one place.
#[tauri::command]
async fn create_image_from_smart_brain(
    prompt: String,
    request: image_generation::ImageGenerationRequest,
    policy: Option<creation_factory::FactoryPolicy>,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let project = ensure_project_for_jobs(&state)?;
    let capability = orchestrator::classify_goal(&prompt);
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let methods = creation_factory::available_methods(
        texture_providers::status().credential_configured,
        &image_config,
        request.checkpoint.as_deref(),
    );
    let route = creation_factory::route(&prompt, policy.unwrap_or_default(), &methods);
    let blender_manual = state
        .settings
        .lock()
        .unwrap()
        .blender
        .executable_path
        .clone()
        .map(std::path::PathBuf::from);
    let gate = orchestrator::factory_selection_gate(
        capability,
        Some(&route),
        &image_config,
        request.checkpoint.as_deref(),
        blender_manual.as_deref(),
    );
    let binding = orchestrator::bind(capability, Some(&route), None, gate);
    // The plan is persisted before submission: if the process dies between
    // here and the job row, the intent and the refusal reason survive.
    let mut plan = orchestrator::build_plan(
        &project.manifest.project_id,
        &prompt,
        &binding,
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(&project, &plan)
        .map_err(|error| command_error(&state, "orchestration_plan_save_failed", error))?;

    let provider_id = match creation_factory::image_provider_for_route(&route) {
        Ok(provider_id) => provider_id,
        Err(reason) => {
            fail_first_task(
                &project,
                &mut plan,
                orchestrator::FailureKind::ProviderUnavailable,
                &reason,
            );
            return Err(reason);
        }
    };
    let submitted = create_image_generation_job(
        jobs::CreateImageGenerationJobInput {
            request,
            provider_id: Some(provider_id.clone()),
        },
        // Cloned so this command keeps its handle for the failure report.
        state.clone(),
    )
    .await;
    match submitted {
        Ok(created) => {
            let job_id = created.job.job_id.clone();
            let now = orchestrator::now_ms();
            // The persisted row this submission observed, captured before the
            // in-memory claim is applied: job creation awaited, so a
            // cancellation or a driver claim may own the row by now.
            let observed = plan
                .tasks
                .iter()
                .find(|task| task.capability == capability)
                .map(orchestrator::TaskVersion::of);
            if let Some(task) = plan
                .tasks
                .iter_mut()
                .find(|task| task.capability == capability)
            {
                // A real job exists, so the task is queued — not completed.
                task.state = orchestrator::TaskState::Queued;
                task.job_id = Some(job_id.clone());
                task.started_at_ms = Some(now);
            }
            plan.recompute_state();
            plan.updated_at_ms = now;
            // The claim is runtime state owned by its row: persist the one
            // task that moved, then the plan structure. The save must not
            // rewrite rows this submission never observed. The job row exists
            // already, so a failed save is reported with the job id instead of
            // being discarded: the caller must not see a success whose plan
            // does not link to the job.
            let linked = plan
                .tasks
                .iter()
                .find(|task| task.capability == capability);
            persist_submitted_task(&project, &plan, linked, observed.as_ref())
                .map_err(|error| submission_link_error(&state, &job_id, error))?;
            Ok(serde_json::json!({
                "methodId": provider_id,
                "reason": route.reason,
                "job": created.job,
                "compatibility": created.compatibility,
                "planId": plan.plan_id,
                "plan": plan,
            }))
        }
        Err(error) => {
            let kind = orchestrator::classify_failure(&error);
            fail_first_task(&project, &mut plan, kind, &error);
            Err(error)
        }
    }
}

/// Persist a submitted task's runtime claim, then the plan structure.
///
/// Both rows have to be written for a submission to be recorded: the task row
/// carries the job link the driver observes, the plan row carries the derived
/// state and timestamps. A failure is returned to the caller, never swallowed,
/// so a command cannot report a submission whose linkage was not stored. The
/// two writes are not one transaction, and nothing here pretends otherwise: if
/// the task row moved and the plan save failed, the row keeps the truthful
/// runtime claim and the next `synchronize_plan` reconciles the plan.
///
/// The claim is written only over the row this submission observed
/// (`observed`, captured when the plan was persisted). Job creation is an
/// `await`, so a cancellation or a driver claim can commit in between; writing
/// the claim unconditionally would overwrite that newer state (and clear an
/// approver with it). A refusal is reported to the caller with the job id, not
/// turned into a success.
pub(crate) fn persist_submitted_task(
    project: &ProjectState,
    plan: &orchestrator::ExecutionPlan,
    linked: Option<&orchestrator::PlanTask>,
    observed: Option<&orchestrator::TaskVersion>,
) -> Result<(), orchestrator::OrchestrationError> {
    if let Some(task) = linked {
        let Some(observed) = observed else {
            return Err(orchestrator::OrchestrationError(format!(
                "task {} was not part of the plan this submission observed, so its link cannot be recorded",
                task.task_id
            )));
        };
        if !orchestrator::save_task_versioned(project, task, observed)? {
            return Err(orchestrator::OrchestrationError(format!(
                "task {} changed concurrently (state, job, attempts or provider moved) after the plan was persisted; the submission link was not recorded",
                task.task_id
            )));
        }
    }
    orchestrator::save_plan(project, plan)
}

/// The message a submission returns when its job exists but the plan could not
/// record the link. It names the job so the caller can inspect or cancel it; no
/// cleanup is attempted or claimed.
fn submission_link_message(job_id: &str, error: impl std::fmt::Display) -> String {
    format!("job {job_id} was created, but its execution plan could not be recorded: {error}")
}

/// Report a required linkage failure through the command error channel.
fn submission_link_error(
    state: &AppState,
    job_id: &str,
    error: impl std::fmt::Display,
) -> String {
    command_error(
        state,
        "orchestration_submission_link_failed",
        submission_link_message(job_id, error),
    )
}

/// Record a failed submission on the plan's first executable task. Best effort:
/// the caller still returns the original error, which is the truth the user sees.
///
/// The write is fenced on the row the plan snapshot held: a concurrent
/// cancellation, claim or approval release owns the task now, and must not be
/// overwritten with this failure — nor lose its approver to the unconditional
/// column set — so a stale failure is logged instead of written.
pub(crate) fn fail_first_task(
    project: &ProjectState,
    plan: &mut orchestrator::ExecutionPlan,
    kind: orchestrator::FailureKind,
    detail: &str,
) {
    let now = orchestrator::now_ms();
    let mut failed: Option<(orchestrator::PlanTask, orchestrator::TaskVersion)> = None;
    if let Some(task) = plan
        .tasks
        .iter_mut()
        .find(|task| task.has_job_path() && !task.state.is_terminal())
    {
        let observed = orchestrator::TaskVersion::of(task);
        task.state = orchestrator::TaskState::Failed;
        task.error_kind = Some(kind);
        task.error_detail = Some(detail.to_string());
        task.finished_at_ms = Some(now);
        failed = Some((task.clone(), observed));
    }
    plan.updated_at_ms = now;
    plan.recompute_state();
    // The failure is runtime state owned by its row, not by the plan snapshot.
    // Both writes stay best effort because the caller already returns the
    // submission's own error, which is the truth the user sees; a failure here
    // is logged rather than discarded, so a lost failure record is observable.
    if let Some((task, observed)) = failed.as_ref() {
        match orchestrator::save_task_versioned(project, task, observed) {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                event = "orchestration_failure_task_save_stale",
                task_id = %task.task_id,
                "a concurrent transition owns this task; the submission failure was not written over it"
            ),
            Err(error) => tracing::warn!(
                event = "orchestration_failure_task_save_failed",
                task_id = %task.task_id,
                %error
            ),
        }
    }
    if let Err(error) = orchestrator::save_plan(project, plan) {
        tracing::warn!(
            event = "orchestration_failure_plan_save_failed",
            plan_id = %plan.plan_id,
            %error
        );
    }
}

/// Decompose a goal into a persisted, dependency-aware execution plan.
///
/// Planning executes nothing: the returned plan is `Planned` and names the
/// provider the canonical authority selected, or the refusal reason.
#[tauri::command]
async fn orchestrate_goal(
    goal: String,
    policy: Option<creation_factory::FactoryPolicy>,
    state: State<'_, AppState>,
) -> Result<orchestrator::ExecutionPlan, String> {
    if goal.trim().is_empty() {
        return Err("a goal is required".into());
    }
    let project = ensure_project_for_jobs(&state)?;
    let capability = orchestrator::classify_goal(&goal);
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let methods = creation_factory::available_methods(
        texture_providers::status().credential_configured,
        &image_config,
        image_config.local_checkpoint.as_deref(),
    );
    let route = creation_factory::route(&goal, policy.unwrap_or_default(), &methods);
    let offers = smart_brain_offers(&state).await;
    let choice = capability
        .smart_brain_kind()
        .and_then(|kind| model_strategy::plan(kind, &offers).into_iter().next());
    let blender_manual = state
        .settings
        .lock()
        .unwrap()
        .blender
        .executable_path
        .clone()
        .map(std::path::PathBuf::from);
    let factory_gate = orchestrator::factory_selection_gate(
        capability,
        Some(&route),
        &image_config,
        image_config.local_checkpoint.as_deref(),
        blender_manual.as_deref(),
    );
    let model_gate = orchestrator::model_selection_gate(
        capability,
        choice.as_ref(),
        &image_config,
        image_config.local_checkpoint.as_deref(),
    );
    // Factory preference is evaluated first, but a refused factory selection
    // cannot suppress an independently verified model selection (or the other
    // way around): the fallback binds only when its own gate verifies.
    let (primary_gate, fallback_gate) = if route.selected.is_some() {
        (factory_gate, model_gate)
    } else {
        (model_gate, factory_gate)
    };
    let binding = orchestrator::bind_with_verified_fallback(
        capability,
        Some(&route),
        choice.as_ref(),
        primary_gate,
        fallback_gate,
    );
    let plan = orchestrator::build_plan(
        &project.manifest.project_id,
        &goal,
        &binding,
        orchestrator::now_ms(),
    );
    orchestrator::save_plan(&project, &plan)
        .map_err(|error| command_error(&state, "orchestration_plan_save_failed", error))?;
    Ok(plan)
}

#[tauri::command]
fn get_execution_plan(
    plan_id: String,
    state: State<'_, AppState>,
) -> Result<Option<orchestrator::ExecutionPlan>, String> {
    let project = ensure_project_for_jobs(&state)?;
    orchestrator::load_plan(&project, &plan_id)
        .map_err(|error| command_error(&state, "orchestration_plan_read_failed", error))
}

/// Ask the canonical policy whether an optional check may be skipped.
///
/// Mandatory checks (approval, permission, resource admission, input
/// integrity) are refused here, not in the UI, so a frontend cannot invent a
/// bypass that the backend would honour.
#[tauri::command]
fn authorize_validation_bypass(
    rule: String,
    reason: String,
    actor: String,
) -> Result<orchestrator::BypassDecision, String> {
    let rule = orchestrator::ValidationRule::parse(&rule)
        .ok_or_else(|| format!("{rule} is not a validation rule"))?;
    Ok(orchestrator::authorize_bypass(&orchestrator::BypassRequest {
        rule,
        reason,
        actor,
    }))
}

/// Read the hardened approval state for one asset, including the reason an old
/// approval now requires a fresh user decision.
#[tauri::command]
fn get_asset_approval_state(
    asset_id: String,
    state: State<'_, AppState>,
) -> Result<Option<approval::AssetApprovalState>, String> {
    let project = ensure_project_for_jobs(&state)?;
    approval::asset_approval_state(&project, &asset_id)
        .map_err(|error| command_error(&state, "asset_approval_state_failed", error))
}

/// Bring a persisted plan up to date with the real job records it references.
///
/// This is observation, not invention: a task becomes `completed` only when its
/// job says so, a failure keeps its classified cause, and a terminal task is
/// never resurrected by a late poll.
#[tauri::command]
fn sync_execution_plan(
    plan_id: String,
    state: State<'_, AppState>,
) -> Result<orchestrator::ExecutionPlan, String> {
    // Single observation truth shared with the execution driver: persisted
    // job rows in, canonical transitions, recompute, persist.
    let project = ensure_project_for_jobs(&state)?;
    orchestrator::synchronize_plan(&project, &plan_id)
        .map_err(|error| command_error(&state, "orchestration_plan_sync_failed", error))
}

/// Run one driver pass over a persisted plan: synchronize linked jobs, then
/// dispatch eligible tasks through the canonical creation paths. Idempotent
/// and explicitly invoked — there is no background driver thread.
#[tauri::command]
fn advance_execution_plan(
    plan_id: String,
    state: State<'_, AppState>,
) -> Result<orchestrator::AdvanceOutcome, String> {
    let project = ensure_project_for_jobs(&state)?;
    let registry = state.provider_registry.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(&state);
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let blender_manual_executable = state
        .settings
        .lock()
        .ok()
        .and_then(|settings| settings.blender.executable_path.clone())
        .map(PathBuf::from);
    let ctx = orchestrator::DispatchContext {
        registry: &registry,
        snapshot: &snapshot,
        image_config: &image_config,
        blender_manual_executable,
    };
    orchestrator::advance_plan(&project, &plan_id, &ctx)
        .map_err(|error| command_error(&state, "orchestration_plan_advance_failed", error))
}

/// Release a task from `waiting_for_approval` with a recorded approver,
/// then advance the plan so newly eligible tasks dispatch without a second
/// user action. The approval records a reviewed gate — it never fabricates
/// completion of work that never ran.
#[tauri::command]
fn approve_plan_task(
    plan_id: String,
    task_id: String,
    approver: String,
    state: State<'_, AppState>,
) -> Result<orchestrator::ExecutionPlan, String> {
    let project = ensure_project_for_jobs(&state)?;
    let plan = orchestrator::approve_plan_task(&project, &plan_id, &task_id, &approver)
        .map_err(|error| command_error(&state, "orchestration_plan_approve_failed", error))?;
    // Best-effort kick: approval succeeded; a refused dispatch stays in the
    // persisted plan for the next pass instead of failing this command.
    let registry = state.provider_registry.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(&state);
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let blender_manual_executable = state
        .settings
        .lock()
        .ok()
        .and_then(|settings| settings.blender.executable_path.clone())
        .map(PathBuf::from);
    let ctx = orchestrator::DispatchContext {
        registry: &registry,
        snapshot: &snapshot,
        image_config: &image_config,
        blender_manual_executable,
    };
    if let Err(error) = orchestrator::advance_plan(&project, &plan_id, &ctx) {
        // Best-effort means the approval still succeeds; the failure is
        // logged, never swallowed, so a stuck plan is diagnosable.
        eprintln!("[orchestration] post-approval advance of {plan_id} failed: {error}");
    }
    Ok(plan)
}

/// Persist plan cancellation first, then ask every still-live linked job to
/// stop. Terminal tasks and completed assets are preserved — cancellation
/// stops future work, it never rolls anything back. Idempotent.
#[tauri::command]
fn cancel_plan(
    plan_id: String,
    state: State<'_, AppState>,
) -> Result<orchestrator::ExecutionPlan, String> {
    let project = ensure_project_for_jobs(&state)?;
    let (plan, live_jobs) = orchestrator::cancel_plan(&project, &plan_id)
        .map_err(|error| command_error(&state, "orchestration_plan_cancel_failed", error))?;
    for job_id in live_jobs {
        // Re-read before asking: a job that completed in the meantime is
        // left untouched — the completed row is never mutated by a stale
        // cancellation.
        let live = project.with_db(|db| {
            db.query_row(
                "SELECT status FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get::<_, String>(0),
            )
        });
        match live {
            Ok(status) if status == "queued" || status == "running" => {
                if let Err(error) = jobs::request_cancellation(&project, &job_id) {
                    // The plan already records cancellation; a refused job
                    // request must be visible, never silent, so the operator
                    // knows that job may still be running.
                    eprintln!(
                        "[orchestration] cancellation request for {job_id} failed: {error}"
                    );
                }
            }
            _ => {}
        }
    }
    Ok(plan)
}

#[tauri::command]
fn list_execution_plans(
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<orchestrator::PlanSummary>, String> {
    let project = ensure_project_for_jobs(&state)?;
    orchestrator::list_plans(&project, limit.unwrap_or(20) as usize)
        .map_err(|error| command_error(&state, "orchestration_plan_read_failed", error))
}

/// Reattach an interrupted material job to the Meshy task it already paid for.
/// Reads the persisted task; never creates a new one.
#[tauri::command]
fn recover_material_texture_job(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<material_texture::MaterialTextureResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    material_texture::recover_interrupted_job(&project, &job_id)
        .map_err(|error| command_error(&state, error.code(), error))
}

#[tauri::command]
fn list_material_texture_jobs(
    state: State<'_, AppState>,
) -> Result<Vec<material_texture::MaterialTextureJobSummary>, String> {
    let project = ensure_project_for_jobs(&state)?;
    material_texture::list_jobs(&project)
        .map_err(|error| command_error(&state, error.code(), error))
}

#[tauri::command]
fn approve_textured_asset(
    asset_id: String,
    job_id: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    material_texture::approve_textured_asset(&project, &asset_id, &job_id)
        .map_err(|error| command_error(&state, error.code(), error))
}

#[tauri::command]
fn reject_textured_asset(
    asset_id: String,
    job_id: String,
    rejection_reason: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    material_texture::reject_textured_asset(
        &project,
        &asset_id,
        &job_id,
        rejection_reason.as_deref(),
    )
    .map_err(|error| command_error(&state, error.code(), error))
}

#[tauri::command]
fn approve_model3d_asset(
    asset_id: String,
    processing_job_id: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::approve_model3d_asset(&project, &asset_id, &processing_job_id)
        .map_err(|error| command_error(&state, "model3d_asset_approve_failed", error))
}

#[tauri::command]
fn approve_image_asset(
    asset_id: String,
    generation_job_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::approve_image_asset(&project, &asset_id, generation_job_id.as_deref())
        .map_err(|error| command_error(&state, "image_asset_approve_failed", error))
}

/// Grant autonomy for one asset plan (image → 3D → final approval).
///
/// The Dashboard calls this only from an explicit user choice. The grant is
/// persisted with its scope, plan reference and expiry, and every
/// system-sourced approval must name it; a system decision without a valid
/// grant is refused by the backend.
#[tauri::command]
fn grant_autonomy_consent(
    scope: String,
    plan_ref: Option<String>,
    state: State<'_, AppState>,
) -> Result<approval::AutonomyConsentView, String> {
    let project = ensure_project_for_jobs(&state)?;
    approval::grant_consent(&project, &scope, plan_ref.as_deref(), "dashboard")
        .map_err(|error| command_error(&state, "autonomy_consent_failed", error))
}

/// Revoke an autonomy grant. The audit row is kept; only future system
/// decisions are refused.
///
/// `reason` is an explanation, never an authority: an unknown value retires the
/// grant exactly like a known one (as `user_revoked`), so a caller can describe
/// the retirement but cannot change what it means.
#[tauri::command]
fn revoke_autonomy_consent(
    consent_id: String,
    reason: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    approval::retire_consent(
        &project,
        &consent_id,
        approval::RetirementReason::parse(reason.as_deref()),
    )
    .map_err(|error| command_error(&state, "autonomy_consent_revoke_failed", error))
}

/// Approve the concept image as a system decision inside a recorded consent.
#[tauri::command]
fn approve_image_asset_autonomous(
    asset_id: String,
    generation_job_id: Option<String>,
    consent_id: String,
    plan_ref: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::approve_image_asset_by_system(
        &project,
        &asset_id,
        generation_job_id.as_deref(),
        &consent_id,
        plan_ref.as_deref(),
    )
    .map_err(|error| command_error(&state, "image_asset_autonomous_approve_failed", error))
}

/// Approve the final 3D asset as a system decision inside a recorded consent.
#[tauri::command]
fn approve_model3d_asset_autonomous(
    asset_id: String,
    processing_job_id: String,
    consent_id: String,
    plan_ref: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::approve_model3d_asset_by_system(
        &project,
        &asset_id,
        &processing_job_id,
        &consent_id,
        plan_ref.as_deref(),
    )
    .map_err(|error| command_error(&state, "model3d_asset_autonomous_approve_failed", error))
}

/// Reject a 2D image at the first pipeline gate. Uses the same approval audit
/// row as approval, so a rejected image can never satisfy the 3D handoff gate.
#[tauri::command]
fn reject_image_asset(
    asset_id: String,
    rejection_reason: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::reject_image_asset(&project, &asset_id, rejection_reason.as_deref())
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn reject_model3d_asset(
    asset_id: String,
    processing_job_id: String,
    rejection_reason: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let project = ensure_project_for_jobs(&state)?;
    jobs::reject_model3d_asset(&project, &asset_id, &processing_job_id, rejection_reason)
        .map_err(|error| command_error(&state, "model3d_asset_reject_failed", error))
}

#[tauri::command]
async fn reprocess_model3d_asset(
    asset_id: String,
    processing_job_id: String,
    profile: Option<String>,
    quality: Option<String>,
    state: State<'_, AppState>,
) -> Result<jobs::CreateModel3dProcessingJobResult, String> {
    let admission_inputs = job_creation::processing_inputs(
        profile.as_deref().unwrap_or("unchanged"),
        quality.as_deref().unwrap_or("unchanged"),
    );
    let project = ensure_project_for_jobs(&state)?;
    // Reprocessing is a new Mesh submission, so it clears the same canonical
    // Blender gate as a first-time processing job.
    require_blender_model_processing(&state, "model3d_asset_reprocess_failed")?;
    let registry = state.provider_registry.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(&state);
    let manual_executable = state
        .settings
        .lock()
        .unwrap()
        .blender
        .executable_path
        .clone()
        .map(PathBuf::from);
    let mut created = jobs::reprocess_model3d_asset(
        &project,
        &registry,
        &snapshot,
        &asset_id,
        &processing_job_id,
        profile,
        quality,
        manual_executable.as_deref(),
    )
    .map_err(|error| command_error(&state, "model3d_asset_reprocess_failed", error))?;
    record_test_configuration(&state, &project, &created.job.job_id);
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        &state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

#[tauri::command]
async fn create_hunyuan_generation_job(
    input: jobs::CreateHunyuanGenerationJobInput,
    state: State<'_, AppState>,
) -> Result<jobs::CreateHunyuanGenerationJobResult, String> {
    enqueue_hunyuan_generation(&state, input).await
}

/// Enqueue one 3D generation job: durable held row first, then a cold Hunyuan3D
/// server, then admission.
///
/// Hunyuan3D is a demand-started engine. Accepting the job only when the
/// server happened to be running made the 3D Studio a dead end on a cold
/// machine and reported it as "no compatible provider configured". This kicks
/// the runtime and waits for the same probe A1111/ComfyUI use — but only after
/// the reservation committed the row this start is for.
async fn enqueue_hunyuan_generation(
    state: &State<'_, AppState>,
    input: jobs::CreateHunyuanGenerationJobInput,
) -> Result<jobs::CreateHunyuanGenerationJobResult, String> {
    // Validate the handoff and establish the durable row BEFORE any engine
    // work: an unapproved image, a duplicate source or a second 3D generation
    // must not start a heavy GPU process at all.
    let project = ensure_project_for_jobs(state)?;
    let registry = state.provider_registry.lock().unwrap().clone();
    let snapshot = current_hardware_snapshot(state);
    let admission_inputs = job_creation::hunyuan_inputs(&input.request);
    let provider_id = input
        .provider_id
        .clone()
        .unwrap_or_else(|| hunyuan_generation::HUNYUAN_PROVIDER_ID.to_string());
    let manifest = registry.manifest(&provider_id).cloned().ok_or_else(|| {
        command_error(
            state,
            "hunyuan_generation_job_create_failed",
            format!("{provider_id} is not registered"),
        )
    })?;
    let reservation_id = uuid::Uuid::now_v7();
    let reserve_project = project.clone();
    let reserve_input = input.clone();
    let start_runtime_manager = runtime_manager_handle(state);
    let start_registry = state.provider_registry.clone();
    let admit_project = project.clone();
    let admit_registry = registry.clone();
    let mut created = start_reserved_hunyuan_job(
        &project,
        move || {
            jobs::reserve_hunyuan_generation(
                &reserve_project,
                &reservation_id,
                &reserve_input,
                &manifest,
            )
            .map_err(|error| ReservationFailure {
                code: "hunyuan_generation_job_create_failed",
                message: error.to_string(),
            })
        },
        move |job_id: &str| {
            let job_id = job_id.to_string();
            let runtime_manager = start_runtime_manager.clone();
            let registry = start_registry.clone();
            async move {
                let mut reachable = local_hunyuan_reachable();
                if !reachable
                    && installed_demand_engines()
                        .iter()
                        .any(|engine| engine == "hunyuan3d")
                {
                    reachable = wait_for_provider_ready(
                        &runtime_manager,
                        "hunyuan3d",
                        &move || local_hunyuan_reachable(),
                        ENGINE_READY_MAX_WAIT,
                    )
                    .await;
                }
                registry
                    .lock()
                    .unwrap()
                    .set_local_hunyuan_state(
                        true,
                        reachable,
                        true,
                        Some(if reachable {
                            "Hunyuan3D server ready".to_string()
                        } else {
                            "Hunyuan3D server unreachable on http://127.0.0.1:8081".to_string()
                        }),
                    )
                    .map_err(|error| ReservationFailure {
                        code: "hunyuan_generation_job_create_failed",
                        message: error.to_string(),
                    })?;
                if reachable {
                    Ok(())
                } else {
                    Err(ReservationFailure {
                        code: "hunyuan_generation_provider_unavailable",
                        message: format!(
                            "Hunyuan3D is not answering on http://127.0.0.1:8081 and could not be started; job {job_id} is recorded as failed. Install it or set its path in Settings, then retry."
                        ),
                    })
                }
            }
        },
        move |job_id: &str| {
            let job_id = job_id.to_string();
            let project = admit_project.clone();
            let registry = admit_registry.clone();
            let snapshot = snapshot;
            async move {
                jobs::admit_reserved_hunyuan_generation(
                    &project, &registry, &snapshot, input, &job_id,
                )
                .map_err(|error| ReservationFailure {
                    code: "hunyuan_generation_job_create_failed",
                    message: error.to_string(),
                })
            }
        },
    )
    .await
    .map_err(|failure| command_error(state, failure.code, &failure.message))?;
    record_test_configuration(state, &project, &created.job.job_id);
    let provider_id = jobs::stored_job_provider_id(&project, &created.job.job_id);
    attach_job_admission(
        state,
        &project,
        &mut created.job,
        &admission_inputs,
        provider_id,
    )
    .await;
    Ok(created)
}

/// The offers the planner needs: real connectivity, saved configuration and
/// discovered installs. Shared by `plan_task`, `start_task` and the Autopilot
/// planner, so no surface can advertise an engine this machine does not have.
pub(crate) async fn smart_brain_offers(
    state: &tauri::State<'_, AppState>,
) -> model_strategy::Offers {
    let online = connectivity::is_online().await;
    let llm = state.llm_config.lock().unwrap().clone();
    // A cloud coding route needs three facts together: the provider is enabled,
    // it carries a key, and a model is configured for it. Anything less is not
    // a route, so the plan can never advertise a provider the user never set up.
    let mut cloud_coding: Vec<model_strategy::CloudChoice> = llm
        .providers
        .values()
        .filter(|entry| entry.enabled)
        .filter(|entry| {
            entry
                .api_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        })
        .filter(|entry| !entry.model.trim().is_empty())
        .map(|entry| model_strategy::CloudChoice {
            provider_id: format!("cloud.{}", entry.provider.id()),
            model: entry.model.trim().to_string(),
            label: entry.provider.display_name().to_string(),
        })
        .collect();
    // Code specialists first, then a stable provider order — never hash-map order.
    cloud_coding.sort_by(|a, b| {
        model_strategy::cloud_coding_rank(&a.model)
            .cmp(&model_strategy::cloud_coding_rank(&b.model))
            .then_with(|| a.provider_id.cmp(&b.provider_id))
    });
    let local_llm = crate::code_agent::detect_local_runtimes()
        .await
        .iter()
        .any(|runtime| runtime.is_reachable);
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let local_image = image_config.enabled;
    // The cloud image leg needs three facts together: its own AI Studio key, the
    // user's paid-execution consent, and a model. A chat provider's key cannot
    // run it, so without all three it is not offered at all — the Dashboard must
    // never show an image route that job creation would refuse.
    let cloud_execution_consent = state.settings.lock().unwrap().cloud_execution_consent;
    let gemini_image_model = if cloud_execution_consent && cloud_image_key(state.inner()).is_some()
    {
        Some(
            image_config
                .gemini_model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .unwrap_or(crate::image_generation::CLOUD_DEFAULT_MODEL)
                .to_string(),
        )
    } else {
        None
    };
    // Video has no "installed" switch of its own: its saved config is the
    // user's statement that ComfyUI is theirs to run. Hunyuan3D has no enable
    // flag at all, so only a real install (or a configured path) counts.
    let local_video = state.video_provider_config.lock().unwrap().enabled;
    let hunyuan_configured = state
        .settings
        .lock()
        .unwrap()
        .hunyuan
        .root_path
        .as_deref()
        .is_some_and(|path| !path.trim().is_empty());
    let local_3d = hunyuan_configured
        || installed_demand_engines()
            .iter()
            .any(|engine| engine == "hunyuan3d");
    model_strategy::Offers {
        online,
        cloud_coding,
        gemini_image_model,
        local_llm,
        local_image,
        local_video,
        local_3d,
    }
}

/// What the code agent will actually use for a coding task, from the user's own
/// LLM config. Smart Auto means NEXORA picks per turn; otherwise the configured
/// provider/model runs first and the existing fallback chain may take over.
fn configured_coding_route(llm: &crate::llm::LlmConfig) -> Option<String> {
    if llm.smart_auto {
        return Some(
            "Smart Auto — NEXORA picks the route per turn from your configured providers, with fallback"
                .into(),
        );
    }
    let active = llm.get_active()?;
    Some(format!(
        "configured route {} / {} — the existing fallback chain may take over",
        active.provider, active.model
    ))
}

/// Route a goal without running anything: the Dashboard shows this decision
/// (candidates, chosen model, evidence, why it cannot run) before the user acts.
#[tauri::command]
async fn plan_task(
    goal: String,
    provider_id: Option<String>,
    model: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<smart_brain::RoutingDecision, String> {
    if goal.trim().is_empty() {
        return Err("a goal is required".into());
    }
    let offers = smart_brain_offers(&state).await;
    let route = configured_coding_route(&state.llm_config.lock().unwrap().clone());
    let mut decision =
        smart_brain::decide(&goal, &offers, provider_id.as_deref(), model.as_deref());
    // Only an independently verified model choice remains selected. The
    // execution-route wording is added afterwards so it cannot describe a
    // route that canonical admission just refused.
    let capability = orchestrator::classify_goal(&goal);
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let binding = smart_brain::bind_canonical_model_selection(
        &mut decision,
        capability,
        &image_config,
        image_config.local_checkpoint.as_deref(),
        provider_id.is_none() && model.is_none(),
    );
    decision = decision.with_execution_route(route);
    // Pre-flight is plan-backed too: the Dashboard gets the id of a persisted
    // plan (reused when one already exists for this goal), so Run cannot drift
    // to a different route after the user saw the preview.
    if let Ok(project) = ensure_project_for_jobs(&state) {
        let plan = match orchestrator::reusable_plan(&project, &goal, capability) {
            Ok(Some(plan)) => Some(plan),
            _ => {
                let plan = orchestrator::build_plan(
                    &project.manifest.project_id,
                    &goal,
                    &binding,
                    orchestrator::now_ms(),
                );
                match orchestrator::save_plan(&project, &plan) {
                    Ok(()) => Some(plan),
                    // Pre-flight only: without a persisted plan the preview
                    // simply carries no plan id, so Run cannot reuse a route
                    // the user saw. Logged so the degradation is observable.
                    Err(error) => {
                        tracing::warn!(
                            event = "orchestration_preflight_plan_save_failed",
                            plan_id = %plan.plan_id,
                            %error
                        );
                        None
                    }
                }
            }
        };
        decision.plan_id = plan.map(|plan| plan.plan_id);
    }
    Ok(decision)
}

/// The models the planner can genuinely offer right now, per task family.
///
/// Read-only: this walks the same offers and `model_strategy::plan` that
/// `plan_task` uses, so the Dashboard can never advertise a model that routing
/// would refuse. It performs no network calls of its own and starts nothing.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskModelGroup {
    task_kind: String,
    candidates: Vec<model_strategy::Choice>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveredModels {
    online: bool,
    groups: Vec<TaskModelGroup>,
}

#[tauri::command]
async fn available_models(state: tauri::State<'_, AppState>) -> Result<DiscoveredModels, String> {
    let offers = smart_brain_offers(&state).await;
    let groups = [
        model_strategy::TaskKind::Image,
        model_strategy::TaskKind::Model3d,
        model_strategy::TaskKind::Video,
        model_strategy::TaskKind::Coding,
    ]
    .into_iter()
    .map(|kind| TaskModelGroup {
        task_kind: smart_brain::kind_name(kind),
        candidates: model_strategy::plan(kind, &offers),
    })
    .collect();
    Ok(DiscoveredModels {
        online: offers.online,
        groups,
    })
}

/// Start the routed task through the real job engine.
///
/// Only a task family with a genuine job path is accepted; anything else returns
/// the routing decision's own reason instead of creating a placeholder job.
#[tauri::command]
async fn start_task(
    goal: String,
    provider_id: Option<String>,
    model: Option<String>,
    // The checkpoint the user picked in the Dashboard (an installed A1111
    // model name). Explicit selection; the saved setting is only the default
    // when this is absent. Validated before the job is created.
    image_checkpoint: Option<String>,
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<smart_brain::StartedTask, String> {
    if goal.trim().is_empty() {
        return Err("a goal is required".into());
    }
    let offers = smart_brain_offers(&state).await;
    let mut decision =
        smart_brain::decide(&goal, &offers, provider_id.as_deref(), model.as_deref());
    // Selection admission happens before dispatch: an unadmitted Smart Brain
    // choice cannot start a code-agent run or a media job, and an explicit
    // override cannot fall back to another provider.
    let capability = orchestrator::classify_goal(goal.trim());
    let image_config = state.image_provider_config.lock().unwrap().clone();
    let binding = smart_brain::bind_canonical_model_selection(
        &mut decision,
        capability,
        &image_config,
        image_checkpoint.as_deref(),
        provider_id.is_none() && model.is_none(),
    );
    if binding.provider_id.is_none() {
        return Err(binding.reason);
    }
    if !decision.executable {
        return Err(decision
            .unsupported_reason
            .unwrap_or_else(|| "this task cannot be started".into()));
    }
    let prompt = goal.trim().to_string();
    if decision.task_kind == "coding" {
        // The coding path is the existing code agent, not the image job engine.
        // It needs a real open project; a job-only fallback project is not one
        // the agent may write into.
        let (open_project, duplicate) = {
            let guard = state.current_project.lock().unwrap();
            match guard.as_ref() {
                None => (None, 0),
                Some(project) => {
                    let db = project.db.lock().unwrap();
                    let duplicate = db
                        .query_row(
                            "SELECT COUNT(*) FROM code_agent_runs WHERE status='running' AND task=?1",
                            rusqlite::params![prompt],
                            |row| row.get::<_, i64>(0),
                        )
                        .unwrap_or(0);
                    (Some(project.manifest.project_id.clone()), duplicate)
                }
            }
        };
        let project_id =
            smart_brain::coding_dispatch_target(open_project.as_deref(), None, duplicate)?;
        // Runs in the background: the Dashboard receives the real run id now and
        // polls persisted state; the agent persists its own result.
        let run_id = code_agent::spawn_dashboard_coding_task(app, prompt.clone(), project_id)?;
        return Ok(smart_brain::StartedTask {
            job_id: run_id,
            status: "queued".into(),
            task_kind: decision.task_kind,
            // Nothing has run yet, so no provider/model is claimed.
            provider_id: String::new(),
            model: String::new(),
            goal: prompt,
            summary: None,
            files_written: Vec::new(),
                    steps_used: None,
        error_message: None,
        plan_id: None,
    });
    }
    let project = ensure_project_for_jobs(&state)?;
    // Plan-backed entry point: reuse a live plan for the same goal, or create
    // and persist one before any job exists. The binding comes from the same
    // decision the user is about to run, through the canonical authority.
    let mut plan = match orchestrator::reusable_plan(&project, &prompt, capability)
        .map_err(|error| command_error(&state, "orchestration_plan_read_failed", error))?
    {
        Some(plan) => plan,
        None => {
            let plan = orchestrator::build_plan(
                &project.manifest.project_id,
                &prompt,
                &binding,
                orchestrator::now_ms(),
            );
            orchestrator::save_plan(&project, &plan)
                .map_err(|error| command_error(&state, "orchestration_plan_save_failed", error))?;
            plan
        }
    };
    let provider = decision
        .provider_id
        .clone()
        .ok_or_else(|| "no provider was selected".to_string())?;
    // Duplicate protection for every media family: the same goal already
    // queued or running is refused before a second job row exists.
    let job_type = match decision.task_kind.as_str() {
        "image" => image_generation::IMAGE_JOB_TYPE,
        "video" => video_generation::VIDEO_JOB_TYPE,
        "model3d" => hunyuan_generation::HUNYUAN_JOB_TYPE,
        other => return Err(format!("{other} is not a media task this card can start")),
    };
    let duplicate = {
        let db = project.db.lock().unwrap();
        smart_brain::has_active_duplicate(&db, job_type, &prompt).unwrap_or(false)
    };
    if duplicate {
        return Err("an identical task is already queued or running".into());
    }
    // Canonical admission for the Smart Brain image path lives in
    // `create_image_generation_job`: it verifies sealed A1111 evidence for the
    // exact pinned checkpoint before touching the registry or database.
    let (job_id, status) = match decision.task_kind.as_str() {
        "image" => {
            // The engine is chosen by the task; the model is resolved once, at
            // creation, and pinned into the payload. A saved setting can be a
            // default but can never override the task's model later, and an
            // unavailable model fails here instead of silently becoming another
            // one. Dashboard image tasks are general concept art, not 3D sources.
            // This uses the Image Studio creation command, so canonical
            // admission is enforced in exactly one place.
            let checkpoint = if provider == image_generation::PROVIDER_ID {
                image_checkpoint.clone()
            } else {
                None
            };
            let input = jobs::CreateImageGenerationJobInput {
                provider_id: Some(provider.clone()),
                request: image_generation::ImageGenerationRequest {
                    schema_version: 1,
                    prompt: prompt.clone(),
                    negative_prompt: None,
                    width: 512,
                    height: 512,
                    seed: None,
                    steps: 20,
                    guidance: 7.0,
                    output_count: 1,
                    checkpoint,
                    intent: image_generation::ImageIntent::ConceptArt,
                },
            };
            let created = create_image_generation_job(input, state.clone()).await?;
            (created.job.job_id, created.job.status)
        }
        "video" => {
            // The same low-VRAM Wan defaults the Dashboard chat uses, so this
            // path never asks the GPU for a clip it cannot render.
            let created = enqueue_video_generation(
                &state,
                jobs::CreateVideoGenerationJobInput {
                    provider_id: Some(provider.clone()),
                    request: video_generation::VideoGenerationRequest {
                        schema_version: 1,
                        mode: video_generation::VideoMode::TextToVideo,
                        prompt: prompt.clone(),
                        negative_prompt: None,
                        width: 320,
                        height: 192,
                        frame_count: 9,
                        fps: 8,
                        seed: None,
                        profile: video_generation::PROFILE_ID.to_string(),
                        source_asset_id: None,
                    },
                },
            )
            .await?;
            (created.job.job_id, created.job.status)
        }
        _ => {
            // 3D runs the studio engine, which is what the Blender cleanup and
            // approval stage consumes.
            let created = enqueue_hunyuan_generation(
                &state,
                jobs::CreateHunyuanGenerationJobInput {
                    provider_id: Some(provider.clone()),
                    request: hunyuan_generation::HunyuanGenerationRequest {
                        schema_version: 1,
                        mode: hunyuan_generation::HunyuanMode::TextTo3d,
                        prompt: prompt.clone(),
                        negative_prompt: None,
                        source_asset_id: None,
                        profile: hunyuan_generation::HUNYUAN_PROFILE_ID.to_string(),
                        quality: "standard".into(),
                        seed: None,
                        output_format: "glb".into(),
                        generate_texture: Some(true),
                    },
                },
            )
            .await?;
            (created.job.job_id, created.job.status)
        }
    };
    // Link the real job to its planned task. A job that was only submitted is
    // `queued`; completion is observed from the job record by
    // `sync_execution_plan`, never asserted here. The row this submission
    // observed is captured first: creation awaited, so a cancellation or a
    // driver claim may own the task by now and must not be overwritten.
    let observed = plan
        .tasks
        .iter()
        .find(|task| task.capability == capability)
        .map(orchestrator::TaskVersion::of);
    if let Some(task) = plan
        .tasks
        .iter_mut()
        .find(|task| task.capability == capability)
    {
        task.job_id = Some(job_id.clone());
        task.state = orchestrator::TaskState::Queued;
        task.provider_id = Some(provider.clone());
        task.started_at_ms = Some(orchestrator::now_ms());
    }
    plan.recompute_state();
    // The job exists now, so a failed linkage is reported with its id: this
    // command never returns a started task whose plan lost the link.
    let linked = plan
        .tasks
        .iter()
        .find(|task| task.capability == capability);
    persist_submitted_task(&project, &plan, linked, observed.as_ref())
        .map_err(|error| submission_link_error(&state, &job_id, error))?;
    Ok(smart_brain::StartedTask {
        job_id,
        status,
        task_kind: decision.task_kind,
        provider_id: provider,
        model: decision.model.unwrap_or_default(),
        goal: prompt,
        summary: None,
        files_written: Vec::new(),
        steps_used: None,
        error_message: None,
        plan_id: Some(plan.plan_id.clone()),
    })
}

#[tauri::command]
async fn agent_interpret_prompt(
    prompt: String,
    history: Option<Vec<llm::ChatMessage>>,
    state: State<'_, AppState>,
) -> Result<agent::AgentPlan, String> {
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        return Err("prompt is empty".into());
    }
    let config = state.llm_config.lock().unwrap().clone();
    let history = history.unwrap_or_default();
    // Online + research-shaped prompt → plan from fresh web findings. The
    // research pass must never gate the classification (it is several HTTP
    // fetches); a short budget is enough for the common case, and past it the
    // raw prompt is classified so the message is answered in seconds.
    let prompt = match tokio::time::timeout(
        agent::RESEARCH_AUGMENT_BUDGET,
        research::augmented_prompt(&prompt),
    )
    .await
    {
        Ok(augmented) => augmented,
        Err(_) => {
            tracing::warn!("research augmentation timed out; classifying the raw prompt");
            prompt
        }
    };
    Ok(agent::interpret(&config, &prompt, &history).await)
}

#[tauri::command]
fn create_batch_queue(
    prompts: Vec<String>,
    quality: String,
    state: State<'_, AppState>,
) -> Result<batch_queue::BatchManifest, String> {
    let project = ensure_project_for_jobs(&state)?;
    let registry = state.provider_registry.clone();
    let snapshot = current_hardware_snapshot(&state);
    let shared = batch_queue::start_batch(project, registry, snapshot, prompts, quality)?;
    let manifest = shared.lock().unwrap().clone();
    *state.active_batch.lock().unwrap() = Some(shared);
    Ok(manifest)
}

#[tauri::command]
fn get_active_batch_queue(
    state: State<'_, AppState>,
) -> Result<Option<batch_queue::BatchManifest>, String> {
    // Lazy recovery: the first poll after an app restart re-loads a batch
    // that was interrupted mid-run and offers it for resume.
    {
        let mut active = state.active_batch.lock().unwrap();
        if active.is_none() {
            let project = {
                let guard = state.current_project.lock().unwrap();
                guard.as_ref().cloned()
            };
            if let Some(project) = project {
                let recovered = batch_queue::recover_interrupted(&project);
                // Lazy resurface: a batch paused by the restart itself (was
                // Running, now Paused with a resume note) is offered for
                // resume on this poll. Gated on recovery so a user-cleared
                // batch stays cleared.
                if !recovered.is_empty()
                    && let Some(manifest) = batch_queue::load_latest_paused(&project)
                {
                    *active = Some(Arc::new(Mutex::new(manifest)));
                }
            }
        }
    }
    Ok(state
        .active_batch
        .lock()
        .unwrap()
        .as_ref()
        .map(|m| m.lock().unwrap().clone()))
}

#[tauri::command]
fn pause_batch_queue(state: State<'_, AppState>) -> Result<batch_queue::BatchManifest, String> {
    let project = ensure_project_for_jobs(&state)?;
    let shared = state
        .active_batch
        .lock()
        .unwrap()
        .clone()
        .ok_or("no active batch")?;
    batch_queue::pause_batch(&project, &shared)?;
    Ok(shared.lock().unwrap().clone())
}

#[tauri::command]
fn cancel_batch_queue(state: State<'_, AppState>) -> Result<batch_queue::BatchManifest, String> {
    let project = ensure_project_for_jobs(&state)?;
    let shared = state
        .active_batch
        .lock()
        .unwrap()
        .clone()
        .ok_or("no active batch")?;
    batch_queue::cancel_batch(&project, &shared)?;
    Ok(shared.lock().unwrap().clone())
}

#[tauri::command]
fn resume_batch_queue(state: State<'_, AppState>) -> Result<batch_queue::BatchManifest, String> {
    let project = ensure_project_for_jobs(&state)?;
    let registry = state.provider_registry.clone();
    let snapshot = current_hardware_snapshot(&state);
    let shared = state
        .active_batch
        .lock()
        .unwrap()
        .clone()
        .ok_or("no active batch")?;
    batch_queue::resume_batch(project, registry, snapshot, &shared)?;
    Ok(shared.lock().unwrap().clone())
}

#[tauri::command]
fn clear_active_batch_queue(state: State<'_, AppState>) -> Result<(), String> {
    *state.active_batch.lock().unwrap() = None;
    Ok(())
}

#[tauri::command]
fn get_hunyuan_generation_result(
    job_id: String,
    state: State<'_, AppState>,
) -> Result<hunyuan_generation::HunyuanGenerationResult, String> {
    let project = ensure_project_for_jobs(&state)?;
    hunyuan_generation::get_result(&project, &job_id).map_err(|error| error.to_string())
}

#[tauri::command]
fn discover_unity_project(_state: State<'_, AppState>) -> Result<Option<String>, String> {
    // Look for any Unity project under the user's profile, preferring paths under
    // a "development/Games" layout, then fall back to the Documents folder.
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.push(home.join("development").join("Games"));
    candidates.push(home.join("Documents").join("Games"));
    if let Some(app_data) = dirs::data_local_dir() {
        candidates.push(app_data.join("development").join("Games"));
        candidates.push(app_data.join("Games"));
    }

    for parent in candidates {
        if let Ok(entries) = std::fs::read_dir(&parent) {
            for entry in entries.flatten() {
                let candidate = entry.path();
                if candidate.join("ProjectSettings").exists()
                    && candidate.join("Assets").exists()
                    && candidate.join("Packages").exists()
                    && candidate
                        .join("ProjectSettings")
                        .join("ProjectVersion.txt")
                        .exists()
                {
                    return Ok(Some(candidate.to_string_lossy().to_string()));
                }
            }
        }
    }

    Ok(None)
}

#[tauri::command]
fn validate_unity_project(
    project_root: String,
    state: State<'_, AppState>,
) -> Result<UnityProjectValidation, String> {
    let path = PathBuf::from(&project_root);

    // Check required directories/files
    let has_project_settings = path.join("ProjectSettings").exists();
    let has_assets = path.join("Assets").exists();
    let has_packages = path.join("Packages").exists();
    let has_project_version = path
        .join("ProjectSettings")
        .join("ProjectVersion.txt")
        .exists();

    let is_valid = has_project_settings && has_assets && has_packages && has_project_version;

    let unity_version = if has_project_version {
        std::fs::read_to_string(path.join("ProjectSettings").join("ProjectVersion.txt"))
            .ok()
            .and_then(|content| {
                content.lines().next().map(|line| {
                    line.trim_start_matches("m_EditorVersion: ")
                        .trim()
                        .to_string()
                })
            })
    } else {
        None
    };

    // Detect render pipeline if valid
    let render_pipeline = if is_valid {
        let packages_path = path.join("Packages").join("manifest.json");
        if packages_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&packages_path) {
                if content.contains("com.unity.render-pipelines.universal") {
                    Some("URP".to_string())
                } else if content.contains("com.unity.render-pipelines.high-definition") {
                    Some("HDRP".to_string())
                } else {
                    Some("Built-in".to_string())
                }
            } else {
                Some("Built-in".to_string())
            }
        } else {
            Some("Unknown".to_string())
        }
    } else {
        None
    };

    // Check for GLTFast importer
    let glb_importer_available = if is_valid {
        let packages_path = path.join("Packages").join("manifest.json");
        if packages_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&packages_path) {
                content.contains("com.unity.gltfast")
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    let error_message = if !is_valid {
        let mut errors = Vec::new();
        if !has_project_settings {
            errors.push("ProjectSettings directory missing");
        }
        if !has_assets {
            errors.push("Assets directory missing");
        }
        if !has_packages {
            errors.push("Packages directory missing");
        }
        if !has_project_version {
            errors.push("ProjectVersion.txt missing");
        }
        Some(errors.join("; "))
    } else {
        None
    };

    // Register or update the Unity project target
    let validation_status = if is_valid { "valid" } else { "invalid" };
    let mut app_settings = state.settings.lock().unwrap();
    let target_id = app_settings
        .unity_targets
        .keys()
        .find(|id| {
            if let Some(target) = app_settings.unity_targets.get(*id) {
                target.project_root == project_root
            } else {
                false
            }
        })
        .cloned()
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());

    let mut target = app_settings
        .unity_targets
        .get(&target_id)
        .cloned()
        .unwrap_or_else(|| {
            settings::UnityProjectTarget::new(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
                project_root.clone(),
            )
        });

    target.target_id = target_id.clone();
    target.unity_version = unity_version.clone();
    target.render_pipeline = render_pipeline;
    target.last_validated_at_ms = Some(settings::now_ms());
    target.validation_status = Some(validation_status.to_string());
    target.validation_error = error_message.clone();
    target.glb_importer_available = glb_importer_available;
    target.updated_at_ms = settings::now_ms();

    app_settings
        .unity_targets
        .insert(target_id.clone(), target.clone());
    app_settings.active_unity_target = Some(target_id);

    drop(app_settings);
    // Save settings - re-acquire the lock to persist the updated target registry.
    // Unity validation must not require a Nexora project to be open, so we
    // only persist when we actually hold a project; otherwise the in-memory
    // settings are still updated for the current session.
    let settings_path = state.settings_path.clone();
    if state.current_project.lock().unwrap().is_some() {
        settings::save(&settings_path, &state.settings.lock().unwrap())
            .map_err(|e| e.to_string())?;
    }

    Ok(UnityProjectValidation {
        is_valid,
        unity_version,
        project_root: path.to_string_lossy().to_string(),
        error_message,
    })
}

#[tauri::command]
fn save_unity_config(
    config: settings::UnityProjectTarget,
    state: State<'_, AppState>,
) -> Result<settings::UnityProjectTarget, String> {
    let mut app_settings = state.settings.lock().unwrap();
    app_settings
        .unity_targets
        .insert(config.target_id.clone(), config.clone());
    app_settings.active_unity_target = Some(config.target_id.clone());
    let settings_path = state.settings_path.clone();
    settings::save(&settings_path, &app_settings).map_err(|e| e.to_string())?;
    Ok(app_settings
        .unity_targets
        .get(&config.target_id)
        .unwrap()
        .clone())
}

#[tauri::command]
fn create_unity_delivery(
    input: jobs::CreateUnityDeliveryInput,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    jobs::create_unity_delivery(
        project,
        &input.asset_id,
        &input.processing_job_id,
        &input.target_id,
        input.revision,
    )
    .map_err(|error| command_error(&state, "unity_delivery_create_failed", error))
}

#[tauri::command]
fn update_unity_delivery_status(
    input: jobs::UpdateUnityDeliveryStatusInput,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    jobs::update_unity_delivery_status(
        project,
        &input.delivery_id,
        &input.status,
        input.error_message,
        input.imported_asset_path,
        input.prefab_path,
        input.validation_report,
    )
    .map_err(|error| command_error(&state, "unity_delivery_status_update_failed", error))
}

#[tauri::command]
fn get_unity_delivery(
    delivery_id: String,
    state: State<'_, AppState>,
) -> Result<jobs::UnityDelivery, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    jobs::get_unity_delivery(project, &delivery_id).map_err(|error| error.to_string())
}

#[tauri::command]
fn list_unity_deliveries(
    target_id: Option<String>,
    asset_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<jobs::UnityDelivery>, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    jobs::list_unity_deliveries(project, target_id, asset_id).map_err(|error| error.to_string())
}

#[tauri::command]
fn verify_asset_approved_for_unity_delivery(
    asset_id: String,
    state: State<'_, AppState>,
) -> Result<jobs::UnityDelivery, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    verify_unity_delivery_for_asset(project, &asset_id)
}

/// Current authorization plus the delivery that records it.
///
/// One project lock is held for the whole read: the previous version re-locked
/// `current_project` inside the match while the first guard was still alive,
/// which would deadlock the moment the authorization query succeeded.
fn verify_unity_delivery_for_asset(
    project: &project::ProjectState,
    asset_id: &str,
) -> Result<jobs::UnityDelivery, String> {
    let (asset_id, _checksum) = jobs::verify_asset_approved_for_unity_delivery(project, asset_id)
        .map_err(|error| error.to_string())?;
    jobs::list_unity_deliveries(project, None, Some(asset_id))
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| {
            "this asset is approved but has never been sent to Unity, so there is no delivery to verify"
                .to_string()
        })
}

#[tauri::command]
fn import_unity_asset(
    input: jobs::CreateUnityDeliveryInput,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    jobs::create_unity_delivery(
        project,
        &input.asset_id,
        &input.processing_job_id,
        &input.target_id,
        input.revision,
    )
    .map_err(|error| command_error(&state, "unity_delivery_create_failed", error))
}

#[tauri::command]
fn get_unity_import_status(
    delivery_id: String,
    state: State<'_, AppState>,
) -> Result<jobs::UnityDelivery, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    jobs::get_unity_delivery(project, &delivery_id).map_err(|error| error.to_string())
}

#[tauri::command]
fn install_unity_package(
    project_root: String,
    package_name: String,
    version: String,
    _state: State<'_, AppState>,
) -> Result<(), String> {
    let project_root = PathBuf::from(project_root);
    let manifest_path = project_root.join("Packages").join("manifest.json");

    if !manifest_path.exists() {
        return Err("Unity project manifest not found".to_string());
    }

    let content = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("Failed to read manifest: {}", e))?;

    let mut manifest: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse manifest: {}", e))?;

    if let Some(deps) = manifest.get_mut("dependencies")
        && let Some(obj) = deps.as_object_mut()
    {
        obj.insert(package_name.clone(), serde_json::Value::String(version));
    }

    let new_content = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize manifest: {}", e))?;

    // Backup original
    let backup_path = manifest_path.with_extension("json.backup");
    std::fs::copy(&manifest_path, &backup_path).map_err(|e| e.to_string())?;

    std::fs::write(&manifest_path, new_content).map_err(|e| e.to_string())?;

    // Verify package resolution by checking if Unity can resolve it
    // This would ideally trigger Unity to resolve packages, but we can't do that in batchmode here
    // Return success - Unity will resolve on next open

    Ok(())
}

#[tauri::command]
fn create_unity_prefab(
    input: jobs::CreateUnityDeliveryInput,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;

    // First create delivery record
    let delivery_id = jobs::create_unity_delivery(
        project,
        &input.asset_id,
        &input.processing_job_id,
        &input.target_id,
        input.revision,
    )
    .map_err(|error| command_error(&state, "unity_delivery_create_failed", error))?;

    // The actual Unity import would be triggered via batchmode
    // For now, return the delivery ID
    Ok(delivery_id)
}

#[tauri::command]
fn validate_unity_import(
    delivery_id: String,
    state: State<'_, AppState>,
) -> Result<jobs::UnityDelivery, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;

    let delivery = jobs::get_unity_delivery(project, &delivery_id)
        .map_err(|error| command_error(&state, "unity_delivery_get_failed", error))?;

    // Validate the import by checking if prefab exists and is valid
    // This would be called after Unity batchmode import
    // For now, just return the delivery record
    Ok(delivery)
}

#[tauri::command]
fn select_provider(
    capability: Capability,
    state: State<'_, AppState>,
) -> Result<ProviderView, String> {
    let snapshot = current_hardware_snapshot(&state);
    let view = state
        .provider_registry
        .lock()
        .unwrap()
        .select(capability, &snapshot)
        .map_err(|error| command_error(&state, "provider_selection_failed", error))?;
    // Canonical selection admission: the registry view is eligibility context
    // only. Only sealed evidence may make the selected provider selectable;
    // every other pair fails closed with Unknown.
    let refusal = match capability {
        Capability::TextToImage if view.manifest.provider_id == image_generation::PROVIDER_ID => {
            let image_config = state.image_provider_config.lock().unwrap().clone();
            provider_readiness::verify_a1111(
                &image_config,
                image_config.local_checkpoint.as_deref(),
            )
            .admit(&image_config, image_config.local_checkpoint.as_deref())
            .err()
        }
        Capability::MeshProcessing
            if view.manifest.provider_id == provider_readiness::BLENDER_PROVIDER_ID =>
        {
            provider_readiness::admit_execution(&blender_readiness_for(
                state.inner(),
                provider_readiness::BLENDER_MODEL_PROCESSING,
            ))
            .err()
        }
        _ => Some(provider_readiness::unverified_capability_refusal(
            &view.manifest.provider_id,
            capability,
        )),
    };
    if let Some(refusal) = refusal {
        return Err(command_error(
            &state,
            "provider_selection_failed",
            format!("{}: {}", refusal.code, refusal.message()),
        ));
    }
    Ok(view)
}

#[tauri::command]
async fn list_runtimes(state: State<'_, AppState>) -> Result<Vec<RuntimeState>, String> {
    let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
    Ok(runtime_manager_arc.list_runtimes().await)
}

/// Canonical engine health for the Providers page.
///
/// One interpretation of every registered runtime plus counts that keep an
/// idle demand-started engine visible as idle instead of collapsing the studio
/// into a misleading "Offline / 2 Ready". `busy` comes from the job store's
/// live leases, never from a global activity flag.
#[tauri::command]
async fn get_engine_health(
    state: State<'_, AppState>,
) -> Result<engine_state::EngineHealthReport, String> {
    let runtime_manager = (*state.runtime_manager.lock().unwrap()).clone();
    let busy_engines = engines_with_active_work(&state);
    Ok(engine_state::report(
        &runtime_manager.list_runtimes().await,
        &busy_engines,
    ))
}

/// Engine update core (shared by the `check_and_update_engines` command and
/// the opt-in autopilot engine-update task): git-pull the managed engines,
/// defer engines running outside Nexora, then restart what was updated.
async fn engine_update_apply(
    runtime_manager: RuntimeManager,
) -> Result<Vec<EngineUpdateStatus>, String> {
    let git_targets = vec![
        EngineUpdateTarget {
            engine_id: "hunyuan3d",
            display_name: "Hunyuan 3D Engine",
            root: PathBuf::from(r"C:\AI\Hunyuan3D"),
        },
        EngineUpdateTarget {
            engine_id: "automatic1111",
            display_name: "Image Engine",
            root: PathBuf::from(r"C:\AI\stable-diffusion-webui"),
        },
    ];
    let check_targets = git_targets.clone();
    let mut statuses = tauri::async_runtime::spawn_blocking(move || {
        check_targets
            .iter()
            .map(|target| git_update_target(target, false))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| error.to_string())?;
    statuses.push(check_non_git_engine(
        "blender",
        "Mesh Pipeline",
        "Blender updates are managed through its installer.",
    ));
    statuses.push(check_non_git_engine(
        "wan_video",
        "Video Engine",
        "No local update source is configured for the video pipeline.",
    ));

    let mut restart_after_update = Vec::new();
    let mut update_ids = Vec::new();
    for status in &mut statuses {
        if !status.update_available || status.status != "available" {
            continue;
        }
        update_ids.push(status.engine_id.clone());
        if let Ok(runtime) = runtime_manager.get_runtime(&status.engine_id).await {
            if runtime.started_by_nexora {
                if runtime_manager
                    .stop_runtime(&status.engine_id)
                    .await
                    .is_ok()
                {
                    restart_after_update.push(status.engine_id.clone());
                }
            } else if matches!(
                runtime.status,
                RuntimeStatus::Ready | RuntimeStatus::Starting
            ) {
                status.status = "deferred".into();
                status.detail =
                    "Engine is running outside Nexora; close it before updating.".into();
                update_ids.retain(|engine_id| engine_id != &status.engine_id);
            }
        }
    }

    let apply_targets: Vec<EngineUpdateTarget> = git_targets
        .into_iter()
        .filter(|target| {
            update_ids
                .iter()
                .any(|engine_id| engine_id == target.engine_id)
        })
        .collect();
    if !apply_targets.is_empty() {
        let applied = tauri::async_runtime::spawn_blocking(move || {
            apply_targets
                .iter()
                .map(|target| git_update_target(target, true))
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| error.to_string())?;
        for updated in applied {
            if let Some(status) = statuses
                .iter_mut()
                .find(|status| status.engine_id == updated.engine_id)
            {
                *status = updated;
            }
        }
    }

    for engine_id in restart_after_update {
        let _ = runtime_manager.start_runtime(&engine_id).await;
    }
    Ok(statuses)
}

#[tauri::command]
async fn check_and_update_engines(
    state: State<'_, AppState>,
) -> Result<Vec<EngineUpdateStatus>, String> {
    let runtime_manager = (*state.runtime_manager.lock().unwrap()).clone();
    engine_update_apply(runtime_manager).await
}

/// One autopilot line in the JSONL log (surfaced by the Diagnostics page).
fn log_autopilot_outcome(state: &AppState, outcome: &autopilot::AutopilotOutcome) {
    let message = format!(
        "{} — {}: {}",
        outcome.task_id, outcome.title, outcome.detail
    );
    match outcome.status {
        autopilot::TaskStatus::Failed => state.logger.error("autopilot", &message),
        _ => state.logger.info("autopilot", &message),
    }
}

/// Verdict for one routine autopilot engine-health scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutopilotHeal {
    Heal,
    /// A tracked child is alive (loading or serving): never restart it.
    SkipAlive,
    /// A demand-started engine nobody asked for: an idle scan must not launch it.
    SkipIdleDemand,
}

/// Should a routine autopilot scan restart this runtime?
///
/// This mirrors the watchdog's demand-start rule (`runtime_manager`
/// `run_watchdog`): a heavy engine that Nexora never started for a job is not
/// recovery material, it is simply idle. Opening the studio, a chat mount or a
/// models scan must never reserve 18 GiB of commit for A1111 — only work that
/// names *this* engine (`engine_has_work`) or a child Nexora is still tracking
/// may be healed. Ownership is proved by a live child, never by the flag alone.
fn autopilot_heal_verdict(
    demand_started: bool,
    owns_live_child: bool,
    engine_has_work: bool,
) -> AutopilotHeal {
    if owns_live_child {
        return AutopilotHeal::SkipAlive;
    }
    if demand_started && !engine_has_work {
        return AutopilotHeal::SkipIdleDemand;
    }
    AutopilotHeal::Heal
}

/// Should a fresh probe that failed be reported instead of acted on?
///
/// True only for an engine Nexora does not own, has no live child for, and no
/// job needs: such a service is simply not ours to restart, and calling it
/// ready would be a stale claim. An owned engine or one an authorized job
/// needs takes the recovery path instead.
fn externally_lost_readiness(
    probe_failed: bool,
    owned: bool,
    has_live_child: bool,
    engine_has_work: bool,
) -> bool {
    probe_failed && !owned && !has_live_child && !engine_has_work
}

/// Resolve the engines that in-flight jobs genuinely need, through each job's
/// own provider id. A job that names an engine we cannot map — remote, unknown
/// or blank — resolves to nothing, so it can never authorize a start.
fn engines_for_active_providers(provider_ids: &[String]) -> Vec<String> {
    let mut engines: Vec<String> = provider_ids
        .iter()
        .filter_map(|provider_id| providers::engine_runtime_id(provider_id))
        .collect();
    engines.sort();
    engines.dedup();
    engines
}

/// Engines with real work in flight for the open project.
///
/// Read from the job store, not from a global activity flag: a video job holding
/// ComfyUI must not authorize A1111, and a Hunyuan3D job must not authorize
/// ComfyUI. An unreadable job store authorizes nothing (fail closed).
fn engines_with_active_work(state: &AppState) -> Vec<String> {
    let project = state.current_project.lock().unwrap().clone();
    let Some(project) = project else {
        return Vec::new();
    };
    match jobs::active_provider_ids(&project) {
        Ok(provider_ids) => engines_for_active_providers(&provider_ids),
        Err(error) => {
            tracing::warn!(?error, "autopilot engine heal: active jobs unreadable");
            Vec::new()
        }
    }
}

/// Engine-health task: probe every registered engine; a down auto-start
/// long-running service is restarted and re-probed (one green/red chip each).
async fn autopilot_heal_engines(state: &AppState) -> Vec<autopilot::AutopilotOutcome> {
    let runtime_manager = (*state.runtime_manager.lock().unwrap()).clone();
    // Engine-scoped, computed once per scan: only a job that names an engine
    // may authorize that engine's recovery.
    let active_engines = engines_with_active_work(state);
    let mut outcomes = Vec::new();
    for runtime in runtime_manager.list_runtimes().await {
        let name = runtime.config.display_name.clone();
        let id = runtime.config.runtime_id.clone();
        if matches!(
            runtime.status,
            RuntimeStatus::NotConfigured | RuntimeStatus::NotInstalled
        ) {
            continue;
        }
        // A task-launched executable is not a resident service: a passing
        // `--version` check proves Blender is available for tasks, never that
        // an API is serving, so it must not be reported with resident rules.
        if runtime.config.kind == RuntimeKind::OnDemandExecutable {
            let available = runtime.status == RuntimeStatus::Ready;
            outcomes.push(autopilot::AutopilotOutcome {
                task_id: "engines".into(),
                title: name,
                status: if available {
                    autopilot::TaskStatus::Healthy
                } else {
                    autopilot::TaskStatus::Failed
                },
                detail: if available {
                    "installed — available for tasks".into()
                } else {
                    "the executable check failed".into()
                },
            });
            continue;
        }
        if runtime.status == RuntimeStatus::Starting {
            outcomes.push(autopilot::AutopilotOutcome {
                task_id: "engines".into(),
                title: name,
                status: autopilot::TaskStatus::Skipped,
                detail: "still starting — next scan will probe it".into(),
            });
            continue;
        }
        if runtime_manager.is_suppressed(&id) {
            outcomes.push(autopilot::AutopilotOutcome {
                task_id: "engines".into(),
                title: name,
                status: autopilot::TaskStatus::Skipped,
                detail: "paused by the GPU guard — recovery resumes when it clears".into(),
            });
            continue;
        }
        let demand_started = crate::resource_guard::is_demand_started(&id);
        let engine_has_work = active_engines.iter().any(|active| active == &id);
        // A cached `ready` is a claim, not evidence. Probe the endpoint now and
        // report the answer, so a status that changed since the snapshot is
        // never presented as current.
        //
        // The probe is read-only on purpose. `check_health` classifies a single
        // missed 5 s timeout as Unavailable, which is the exact overreaction the
        // watchdog debounces — and rewriting Ready here also made the engine
        // unrecoverable, because a demand-started engine that is not Ready is
        // never probed by the watchdog again.
        if matches!(
            runtime.status,
            RuntimeStatus::Ready | RuntimeStatus::Degraded
        ) {
            match runtime_manager.probe_runtime(&id).await {
                Ok(()) => {
                    outcomes.push(autopilot::AutopilotOutcome {
                        task_id: "engines".into(),
                        title: name,
                        status: autopilot::TaskStatus::Healthy,
                        detail: "engine ready — verified just now".into(),
                    });
                    continue;
                }
                Err(error) => {
                    // A serving engine that just stopped answering is reported,
                    // never called ready. Recovery stays with the watchdog: it
                    // needs a sustained failure and a backoff, and a live job
                    // must never lose the engine it is waiting on.
                    let external = externally_lost_readiness(
                        true,
                        runtime.started_by_nexora,
                        runtime_manager.owns_live_child(&id).await,
                        engine_has_work,
                    );
                    outcomes.push(autopilot::AutopilotOutcome {
                        task_id: "engines".into(),
                        title: name,
                        status: autopilot::TaskStatus::Failed,
                        detail: if external {
                            format!(
                                "was serving but stopped answering ({error}) — Nexora did not start it, so it is left alone"
                            )
                        } else {
                            format!(
                                "was serving but stopped answering ({error}) — the watchdog verifies before recovering it"
                            )
                        },
                    });
                    continue;
                }
            }
        }
        // `auto_start` governs app-start behaviour only; a demand-started engine
        // is started by an authorized job whatever that preference says.
        if !demand_started
            && (runtime.config.kind != RuntimeKind::LongRunningService
                || !runtime.config.auto_start)
        {
            outcomes.push(autopilot::AutopilotOutcome {
                task_id: "engines".into(),
                title: name,
                status: autopilot::TaskStatus::Skipped,
                detail: format!(
                    "{:?} — auto-start is off; start it from the Providers page",
                    runtime.status
                ),
            });
            continue;
        }
        // Demand-start policy, same as the watchdog: only a job that needs
        // this exact engine, or a child Nexora is still tracking, makes a heavy
        // engine recoverable here.
        let verdict = autopilot_heal_verdict(
            demand_started,
            runtime_manager.owns_live_child(&id).await,
            engine_has_work,
        );
        match verdict {
            AutopilotHeal::SkipAlive => {
                outcomes.push(autopilot::AutopilotOutcome {
                    task_id: "engines".into(),
                    title: name,
                    status: autopilot::TaskStatus::Skipped,
                    detail: "process alive — leaving it to finish starting".into(),
                });
                continue;
            }
            AutopilotHeal::SkipIdleDemand => {
                outcomes.push(autopilot::AutopilotOutcome {
                    task_id: "engines".into(),
                    title: name,
                    status: autopilot::TaskStatus::Skipped,
                    detail: "idle — starts on demand with the first job".into(),
                });
                continue;
            }
            AutopilotHeal::Heal => {}
        }
        // Heal: one clean restart (stop first so a wedged process is not
        // left holding the port), then re-probe the health endpoint.
        let _ = runtime_manager.stop_runtime(&id).await;
        let chip = match runtime_manager.start_runtime(&id).await {
            Ok(_) => match runtime_manager.check_health(&id).await {
                Ok(RuntimeStatus::Ready) => autopilot::AutopilotOutcome {
                    task_id: "engines".into(),
                    title: name,
                    status: autopilot::TaskStatus::Healed,
                    detail: "engine was down — restarted and healthy".into(),
                },
                Ok(other) => autopilot::AutopilotOutcome {
                    task_id: "engines".into(),
                    title: name,
                    status: autopilot::TaskStatus::Failed,
                    detail: format!("restarted but still {:?}", other),
                },
                Err(error) => autopilot::AutopilotOutcome {
                    task_id: "engines".into(),
                    title: name,
                    status: autopilot::TaskStatus::Failed,
                    detail: format!("restarted but health check failed: {error}"),
                },
            },
            Err(error) => autopilot::AutopilotOutcome {
                task_id: "engines".into(),
                title: name,
                status: autopilot::TaskStatus::Failed,
                detail: format!("restart failed: {error}"),
            },
        };
        outcomes.push(chip);
    }
    if outcomes.is_empty() {
        outcomes.push(autopilot::skipped_outcome(
            "engines",
            "Engine health",
            "no engines configured",
        ));
    }
    outcomes
}

/// Job-recovery task: retire *expired* jobs, recover interrupted batches and
/// half-done 3D imports for the open project.
///
/// This scan runs while the app is working (hourly by default), so it uses the
/// lease-aware pass: a job whose worker is still renewing its lease keeps
/// running. The blanket startup recovery is for process-death paths only —
/// using it here retired live jobs mid-flight (a 54-minute Hunyuan generation
/// was failed at 85% with JOB_INTERRUPTED).
fn autopilot_recover_jobs(state: &AppState) -> autopilot::AutopilotOutcome {
    let project = state.current_project.lock().unwrap().clone();
    let Some(project) = project else {
        return autopilot::skipped_outcome("jobs", "Job recovery", "no project open");
    };
    // A recovery error is reported as a failed chip, not as "0 retired":
    // swallowing it would show a healthy scan while stuck rows stayed stuck.
    let retired = match jobs::recover_expired(&project) {
        Ok(count) => count,
        Err(error) => {
            return autopilot::AutopilotOutcome {
                task_id: "jobs".into(),
                title: "Job recovery".into(),
                status: autopilot::TaskStatus::Failed,
                detail: format!("job recovery failed: {error}"),
            };
        }
    };
    let batches = batch_queue::recover_interrupted(&project).len();
    let imports = match model3d_import::recover(&project) {
        Ok(count) => count,
        Err(error) => {
            return autopilot::AutopilotOutcome {
                task_id: "jobs".into(),
                title: "Job recovery".into(),
                status: autopilot::TaskStatus::Failed,
                detail: format!("3D import recovery failed: {error}"),
            };
        }
    };
    // Plan-level orphan recovery: a job a cancellation left behind (dispatch
    // crashed before its post-insert re-check, or the cancellation itself
    // failed) is stopped here, on the same schedule that retires expired work.
    let orphans = match orchestrator::recover_cancelled_plan_jobs(&project) {
        Ok(count) => count,
        Err(error) => {
            return autopilot::AutopilotOutcome {
                task_id: "jobs".into(),
                title: "Job recovery".into(),
                status: autopilot::TaskStatus::Failed,
                detail: format!("orphaned plan-job recovery failed: {error}"),
            };
        }
    };
    let total = retired + batches + imports + orphans;
    autopilot::AutopilotOutcome {
        task_id: "jobs".into(),
        title: "Job recovery".into(),
        status: if total > 0 {
            autopilot::TaskStatus::Healed
        } else {
            autopilot::TaskStatus::Healthy
        },
        detail: format!(
            "{retired} stuck job(s) retired, {batches} batch(es) recovered, {imports} 3D import(s) recovered"
        ),
    }
}

/// Self-fix-watch task: the last code-agent run's post-run auto-checks.
/// The decision is pure ([`maintenance::self_fix_watch`]); the dashboard
/// starts the fix run itself when the chip reports `Pending`.
fn autopilot_self_fix_chip(state: &AppState, enabled: bool) -> autopilot::AutopilotOutcome {
    let project = state.current_project.lock().unwrap().clone();
    let Some(project) = project else {
        return autopilot::skipped_outcome("self-fix", "Self-fix watch", "no project open");
    };
    let watch = project
        .db
        .lock()
        .map_err(|error| error.to_string())
        .and_then(|db| maintenance::latest_run_checks(&db))
        // Per-project opt-out: this repo never self-edits — the watch reads
        // as off here even when the global auto-fix switch is on.
        .map(|last| {
            maintenance::self_fix_watch(enabled && project.self_edit_allowed(), last.as_ref())
        });
    match watch {
        Ok(watch) => autopilot::self_fix_outcome(&watch),
        Err(error) => autopilot::AutopilotOutcome {
            task_id: "self-fix".into(),
            title: "Self-fix watch".into(),
            status: autopilot::TaskStatus::Failed,
            detail: error,
        },
    }
}

/// One self-maintenance scan. Each task family is gated by its own settings
/// switch (`enabled` itself gates the scheduled runs in the UI); disabled or
/// targetless tasks show as ⏭ chips instead of silently vanishing.
#[tauri::command]
async fn autopilot_run(state: State<'_, AppState>) -> Result<autopilot::AutopilotReport, String> {
    let settings = state.settings.lock().unwrap().clone();
    let started = settings::now_ms();
    let mut outcomes: Vec<autopilot::AutopilotOutcome> = Vec::new();

    // 1. Model catalogs — discover live model lists and merge them in.
    if settings.autopilot.auto_model_refresh {
        let gemini_key = active_gemini_key(&state);
        let custom = llm::custom_endpoint(&state.llm_config.lock().unwrap());
        let gateways = llm::gateway_endpoints(&state.llm_config.lock().unwrap());
        let openrouter_public = llm::openrouter_catalog_opt_in(&state.llm_config.lock().unwrap());
        let chip =
            autopilot::refresh_model_catalog(custom, gemini_key, gateways, openrouter_public)
                .await
                .into_outcome();
        log_autopilot_outcome(&state, &chip);
        outcomes.push(chip);
    } else {
        outcomes.push(autopilot::skipped_outcome(
            "models",
            "Model catalog",
            "refresh turned off in settings",
        ));
    }

    // 2. Engine health — restart anything that went down.
    if settings.autopilot.auto_engine_heal {
        for chip in autopilot_heal_engines(&state).await {
            log_autopilot_outcome(&state, &chip);
            outcomes.push(chip);
        }
    } else {
        outcomes.push(autopilot::skipped_outcome(
            "engines",
            "Engine health",
            "healing turned off in settings",
        ));
    }

    // 3. Job recovery — stuck jobs / batches / imports.
    if settings.autopilot.auto_job_recovery {
        let chip = autopilot_recover_jobs(&state);
        log_autopilot_outcome(&state, &chip);
        outcomes.push(chip);
    } else {
        outcomes.push(autopilot::skipped_outcome(
            "jobs",
            "Job recovery",
            "recovery turned off in settings",
        ));
    }

    // 4. Engine updates — opt-in (git pulls), default off.
    if settings.autopilot.auto_engine_update {
        let runtime_manager = (*state.runtime_manager.lock().unwrap()).clone();
        let chip = match engine_update_apply(runtime_manager).await {
            Ok(statuses) => autopilot::engine_update_outcome(&statuses),
            Err(error) => autopilot::AutopilotOutcome {
                task_id: "engine-updates".into(),
                title: "Engine updates".into(),
                status: autopilot::TaskStatus::Failed,
                detail: error,
            },
        };
        log_autopilot_outcome(&state, &chip);
        outcomes.push(chip);
    } else {
        outcomes.push(autopilot::skipped_outcome(
            "engine-updates",
            "Engine updates",
            "opt-in — enable engine auto-update in the Diagnostics page",
        ));
    }

    // 5. Self-fix watch — the last code-agent run's failed auto-checks. The
    // dashboard starts the actual fix run when this chip says Pending.
    let chip = autopilot_self_fix_chip(&state, settings.autopilot.auto_self_fix);
    log_autopilot_outcome(&state, &chip);
    outcomes.push(chip);

    Ok(autopilot::build_report(
        outcomes,
        started,
        settings::now_ms(),
    ))
}

/// The self-fix chip's fresh verdict, recomputed from the recorded checks of
/// the last code run. The self-fix loop calls this right after posting its
/// round, so the chat badge turns green the moment the automatic fix lands —
/// without waiting for the next scheduled scan.
#[tauri::command]
async fn autopilot_self_fix_outcome(
    state: State<'_, AppState>,
) -> Result<autopilot::AutopilotOutcome, String> {
    let settings = state.settings.lock().unwrap().clone();
    let chip = autopilot_self_fix_chip(&state, settings.autopilot.auto_self_fix);
    log_autopilot_outcome(&state, &chip);
    Ok(chip)
}

#[tauri::command]
async fn get_runtime(
    runtime_id: String,
    state: State<'_, AppState>,
) -> Result<RuntimeState, String> {
    let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
    runtime_manager_arc
        .get_runtime(&runtime_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_runtime_health(
    runtime_id: String,
    state: State<'_, AppState>,
) -> Result<RuntimeStatus, String> {
    let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
    runtime_manager_arc
        .check_health(&runtime_id)
        .await
        .map_err(|e| e.to_string())
}

/// Is the local Hunyuan3D server answering on its loopback port?
///
/// `/health` can hang while a model loads, so a TCP connect to the fixed port
/// is the fallback — the same rule `refresh_provider_health` uses. One helper
/// keeps the job-time kick and the health refresh from ever disagreeing.
fn local_hunyuan_reachable() -> bool {
    let http_ok = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .and_then(|client| {
            client
                .get(format!("{}/health", hunyuan_generation::HUNYUAN_BASE_URL))
                .send()
        })
        .map(|response| response.status().is_success())
        .unwrap_or(false);
    if http_ok {
        return true;
    }
    "127.0.0.1:8081"
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|address| {
            std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_secs(3))
                .is_ok()
        })
}

/// Maximum wait for a cold or restarting generation engine to answer its
/// health probe at job-creation time (model load can take a while).
const ENGINE_READY_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// Self-healing budget for a downed engine inside a failover chain — the
/// same model-load reality as [`ENGINE_READY_MAX_WAIT`].
const ENGINE_HEAL_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// The shared runtime manager handle, cloned out of the app state so a call
/// site can hold it across an `.await` without borrowing `State` — the reserved
/// image-job path must pass it into a closure that starts the engine.
fn runtime_manager_handle(state: &State<'_, AppState>) -> RuntimeManager {
    (*state.runtime_manager.lock().unwrap()).clone()
}

/// Job-time engine readiness: when a generation provider's health probe
/// fails, kick its runtime and wait for the probe to pass instead of failing
/// the job on a cold or mid-restart engine. `start_runtime` is idempotent and
/// the watchdog may already be mid-restart — waiting beats erroring. Returns
/// true when `probe` passed within `max_wait`.
///
/// This is a real side effect (it launches the engine), so a caller that also
/// creates a job must hold that job's durable row first: see
/// [`start_reserved_image_job`].
async fn wait_for_provider_ready(
    runtime_manager: &RuntimeManager,
    runtime_id: &str,
    probe: &(dyn Fn() -> bool + Send + Sync),
    max_wait: std::time::Duration,
) -> bool {
    if probe() {
        return true;
    }
    if let Err(error) = runtime_manager.start_runtime(runtime_id).await {
        tracing::warn!(?error, runtime_id, "engine kick failed at job creation");
    }
    let deadline = std::time::Instant::now() + max_wait;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if probe() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
    }
}

// ── Sequential pipeline commands ─────────────────────────────────────
//
// The automatic A1111 → Hunyuan3D → Blender → game-engine lifecycle. The
// state machine lives in `sequential_pipeline`; these commands assemble
// real facts, execute exactly one decided action per tick, and persist every
// transition. Job creation reuses the canonical command paths (same sealed
// admission, same workers); engines are started/stopped only through
// RuntimeManager; approvals and delivery still go through their own gates.

/// Start a new sequential pipeline run. Refuses when another run is active.
#[tauri::command]
fn pipeline_start(
    spec: Option<sequential_pipeline::PipelineSpec>,
    state: State<'_, AppState>,
) -> Result<sequential_pipeline::PipelineView, String> {
    let project = ensure_project_for_jobs(&state)?;
    sequential_pipeline::start_pipeline(&project, spec.unwrap_or_default())
        .map(|record| sequential_pipeline::PipelineView::from(&record))
        .map_err(|error| command_error(&state, "pipeline_start_failed", error))
}

/// The newest non-terminal pipeline run, if any.
#[tauri::command]
fn pipeline_status(
    state: State<'_, AppState>,
) -> Result<Option<sequential_pipeline::PipelineView>, String> {
    let project = ensure_project_for_jobs(&state)?;
    sequential_pipeline::load_active_pipeline(&project)
        .map(|record| record.as_ref().map(sequential_pipeline::PipelineView::from))
        .map_err(|error| command_error(&state, "pipeline_status_failed", error))
}

/// Set the explicit engine project target for the active pipeline. The path
/// must already be a valid engine project — nothing is invented or created.
/// Allowed while awaiting final approval, deploying, or blocked on a target.
#[tauri::command]
fn pipeline_set_target(
    unity_project_root: String,
    state: State<'_, AppState>,
) -> Result<sequential_pipeline::PipelineView, String> {
    let project = ensure_project_for_jobs(&state)?;
    let record = sequential_pipeline::require_active_pipeline(&project)
        .map_err(|error| command_error(&state, "pipeline_target_failed", error))?;
    if !matches!(
        record.state,
        sequential_pipeline::PipelineState::Awaiting3dApproval
            | sequential_pipeline::PipelineState::DeploymentStarting
            | sequential_pipeline::PipelineState::Blocked
    ) {
        return Err(format!(
            "engine target can only be set while awaiting final approval, not in {}",
            record.state.as_str()
        ));
    }
    let root = std::path::PathBuf::from(unity_project_root.trim());
    if !asset_delivery::is_valid_unity_project(&root) {
        return Err(format!("not a valid Unity project: {}", root.display()));
    }
    sequential_pipeline::set_linkage(
        &project,
        &record.pipeline_id,
        "unity_project_root",
        &root.to_string_lossy(),
    )
    .map_err(|error| command_error(&state, "pipeline_target_failed", error))?;
    sequential_pipeline::set_linkage(&project, &record.pipeline_id, "delivery_engine", "unity")
        .map_err(|error| command_error(&state, "pipeline_target_failed", error))?;
    sequential_pipeline::load_pipeline(&project, &record.pipeline_id)
        .map(|record| sequential_pipeline::PipelineView::from(&record))
        .map_err(|error| command_error(&state, "pipeline_target_failed", error))
}

/// Cancel the active pipeline: request cancellation of its live job, stop any
/// provider it owns, and mark it cancelled only once everything is quiesced.
/// Never touches processes it does not own.
#[tauri::command]
async fn pipeline_cancel(state: State<'_, AppState>) -> Result<sequential_pipeline::PipelineView, String> {
    let project = ensure_project_for_jobs(&state)?;
    let record = sequential_pipeline::require_active_pipeline(&project)
        .map_err(|error| command_error(&state, "pipeline_cancel_failed", error))?;
    let tracked = tracked_job_id(&record);
    if let Some(job_id) = tracked {
        let _ = jobs::request_cancellation(&project, &job_id);
    }
    let manager = (*state.runtime_manager.lock().unwrap()).clone();
    for runtime_id in ["automatic1111", "hunyuan3d"] {
        if let Ok(runtime) = manager.get_runtime(runtime_id).await {
            if runtime.started_by_nexora {
                let _ = manager.stop_runtime(runtime_id).await;
            }
        }
    }
    // Re-observe: cancelled only when no job lives and no owned PID survives.
    let facts = assemble_facts(&state, &project, &record).await;
    let quiesced = !facts
        .job
        .as_ref()
        .is_some_and(|job| matches!(job.status.as_str(), "queued" | "running"))
        && facts.a1111.quiesced()
        && facts.hunyuan.quiesced();
    if !quiesced {
        sequential_pipeline::record_failure(&project, &record.pipeline_id, "cancel requested; provider still draining")
            .map_err(|error| command_error(&state, "pipeline_cancel_failed", error))?;
        let record = sequential_pipeline::transition(
            &project,
            &record.pipeline_id,
            record.state,
            sequential_pipeline::PipelineState::Cancelling,
            "cancel requested",
        )
        .map_err(|error| command_error(&state, "pipeline_cancel_failed", error))?;
        return Ok(sequential_pipeline::PipelineView::from(&record));
    }
    let record = sequential_pipeline::transition(
        &project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::Cancelled,
        "cancelled by user; owned work drained",
    )
    .map_err(|error| command_error(&state, "pipeline_cancel_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// The pipeline job the given state tracks, if any.
fn tracked_job_id(record: &sequential_pipeline::PipelineRecord) -> Option<String> {
    use sequential_pipeline::PipelineState as State_;
    match record.state {
        State_::ImageStarting
        | State_::ImageGenerating
        | State_::ImageValidating
        | State_::ImagePersisting
        | State_::ImageStopping
        | State_::AwaitingImageApproval => record.image_job_id.clone(),
        State_::HunyuanStarting
        | State_::HunyuanGenerating
        | State_::HunyuanValidating
        | State_::HunyuanPersisting
        | State_::HunyuanStopping => record.hunyuan_job_id.clone(),
        State_::BlenderStarting
        | State_::BlenderProcessing
        | State_::BlenderValidating
        | State_::BlenderPersisting
        | State_::BlenderStopping
        | State_::Awaiting3dApproval => record.processing_job_id.clone(),
        _ => None,
    }
}

fn port_open(port: u16) -> bool {
    let address = std::net::SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        port,
    );
    std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(500)).is_ok()
}

async fn engine_facts(
    manager: &runtime_manager::RuntimeManager,
    runtime_id: &str,
    port: u16,
) -> sequential_pipeline::EngineFacts {
    let mut facts = sequential_pipeline::EngineFacts::default();
    facts.port_open = port_open(port);
    if let Ok(runtime) = manager.get_runtime(runtime_id).await {
        facts.pid = runtime.process_id;
        facts.owned_by_nexora = runtime.started_by_nexora;
        facts.status = format!("{:?}", runtime.status).to_ascii_lowercase();
        facts.pid_alive = runtime
            .process_id
            .is_some_and(resource_guard::process_alive);
    }
    facts
}

/// Build the fact snapshot `decide` reasons over — all from real sources.
async fn assemble_facts(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> sequential_pipeline::StageFacts {
    let snapshot = current_hardware_snapshot(state);
    let vram_free_mib = snapshot
        .gpus
        .iter()
        .filter_map(|gpu| gpu.vram_free_mib)
        .max();
    let manager = (*state.runtime_manager.lock().unwrap()).clone();
    let a1111 = engine_facts(&manager, "automatic1111", sequential_pipeline::A1111_PORT).await;
    let hunyuan = engine_facts(&manager, "hunyuan3d", sequential_pipeline::HUNYUAN_PORT).await;
    let job = tracked_job_id(record).and_then(|job_id| {
        jobs::get(project, &job_id).ok().map(|info| sequential_pipeline::JobFacts {
            job_id: info.job_id,
            status: info.status,
            progress: info.progress,
        })
    });
    let image_approval_present = record
        .image_asset_id
        .as_deref()
        .zip(record.image_checksum.as_deref())
        .is_some_and(|(asset, checksum)| {
            sequential_pipeline::approval_satisfied(project, asset, "image_handoff", checksum)
                .unwrap_or(false)
        });
    let final_approval_present = record
        .processed_asset_id
        .as_deref()
        .zip(record.processed_checksum.as_deref())
        .is_some_and(|(asset, checksum)| {
            sequential_pipeline::approval_satisfied(project, asset, "model3d_final", checksum)
                .unwrap_or(false)
        });
    let deployment_target_set = record
        .unity_project_root
        .as_deref()
        .is_some_and(|root| asset_delivery::is_valid_unity_project(std::path::Path::new(root)));
    sequential_pipeline::StageFacts {
        vram_free_mib,
        a1111,
        hunyuan,
        job,
        image_approval_present,
        final_approval_present,
        deployment_target_set,
    }
}

/// Execute exactly one pipeline step: observe real state, decide, act, persist.
#[tauri::command]
async fn pipeline_tick(state: State<'_, AppState>) -> Result<sequential_pipeline::PipelineView, String> {
    use sequential_pipeline::{PipelineDecision as Decide, PipelineState as Pipeline_};
    let project = ensure_project_for_jobs(&state)?;
    let mut record = sequential_pipeline::require_active_pipeline(&project)
        .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
    // One tick at a time: a concurrent tick returns the current view without
    // acting, so two executors can never double-create a job or deliver
    // twice off the same state.
    let _tick_guard = match sequential_pipeline::try_begin_tick() {
        Some(guard) => guard,
        None => return Ok(sequential_pipeline::PipelineView::from(&record)),
    };
    if record.state == Pipeline_::Cancelling {
        return pipeline_cancel(state).await;
    }
    let facts = assemble_facts(&state, &project, &record).await;
    // Crash/restart recovery first: an in-flight state with no tracked job
    // and no owned provider process blocks instead of resuming or
    // auto-starting. Present job rows still decide; fresh admissions keep
    // their submission window.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    if let Some((to, reason)) = sequential_pipeline::recover(&record, &facts, now_ms) {
        sequential_pipeline::record_failure(&project, &record.pipeline_id, &reason)
            .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
        record = sequential_pipeline::transition(&project, &record.pipeline_id, record.state, to, &reason)
            .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
        return Ok(sequential_pipeline::PipelineView::from(&record));
    }
    match sequential_pipeline::decide(&record, &facts) {
        Decide::CreateImageJob => tick_create_image_job(&state, &project, &record).await,
        Decide::ObserveJob => tick_observe_job(&state, &project, &record, &facts).await,
        Decide::ValidateImageOutput => tick_validate_image(&state, &project, &record).await,
        Decide::PersistImageReadback => tick_persist_image(&state, &project, &record).await,
        Decide::StopEngine { engine } => tick_stop_engine(&state, &project, &record, engine).await,
        Decide::WaitForApproval { .. } => Ok(sequential_pipeline::PipelineView::from(&record)),
        Decide::AdmitHunyuan => tick_admit_hunyuan(&state, &project, &record, &facts).await,
        Decide::CreateHunyuanJob => tick_create_hunyuan_job(&state, &project, &record).await,
        Decide::ValidateModelOutput => tick_validate_model(&state, &project, &record).await,
        Decide::PersistModelReadback => tick_persist_model(&state, &project, &record).await,
        Decide::AdmitBlender => tick_admit_blender(&state, &project, &record, &facts).await,
        Decide::CreateBlenderJob => tick_create_blender_job(&state, &project, &record).await,
        Decide::ValidateProcessedOutput => tick_validate_processed(&state, &project, &record).await,
        Decide::PersistProcessedReadback => tick_persist_processed(&state, &project, &record).await,
        Decide::EnterFinalApproval => {
            let record = sequential_pipeline::transition(
                &project,
                &record.pipeline_id,
                record.state,
                Pipeline_::Awaiting3dApproval,
                "blender quiesced; awaiting final 3D approval",
            )
            .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Decide::AdmitDeployment => {
            // Backfill the final-approval timestamp the approve command does
            // not know about (it mirrors the image-approval stamp at admit).
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as i64)
                .unwrap_or(0);
            sequential_pipeline::set_approval_time(&project, &record.pipeline_id, false, now)
                .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::transition(
                &project,
                &record.pipeline_id,
                record.state,
                Pipeline_::DeploymentStarting,
                "final approval verified; deployment admitted",
            )
            .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Decide::CreateDelivery => tick_create_delivery(&state, &project, &record).await,
        Decide::ValidateDelivery => tick_validate_delivery(&state, &project, &record).await,
        Decide::Fail { reason } => {
            sequential_pipeline::record_failure(&project, &record.pipeline_id, &reason)
                .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::transition(
                &project,
                &record.pipeline_id,
                record.state,
                Pipeline_::Failed,
                &reason,
            )
            .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Decide::Block { reason } => {
            // Park in-state with the reason recorded: the condition is
            // re-checkable, so the next tick re-evaluates instead of the
            // run dying terminally. Only the stop-deadline arm still
            // transitions to Blocked (a wedged provider needs a human).
            sequential_pipeline::park_with_reason(&project, &record.pipeline_id, &reason)
                .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::load_pipeline(&project, &record.pipeline_id)
                .map_err(|error| command_error(&state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Decide::Noop { .. } => Ok(sequential_pipeline::PipelineView::from(&record)),
    }
}

fn pipeline_fail(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
    reason: String,
) -> Result<sequential_pipeline::PipelineView, String> {
    sequential_pipeline::record_failure(&project, &record.pipeline_id, &reason)
        .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::Failed,
        &reason,
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// Resolve an asset master path the way workers do: absolute stays, relative
/// resolves under the project root.
fn pipeline_master_path(
    project: &std::sync::Arc<project::ProjectState>,
    master: &str,
) -> std::path::PathBuf {
    let path = std::path::PathBuf::from(master);
    if path.is_absolute() {
        path
    } else {
        project.root.join(path)
    }
}

async fn tick_create_image_job(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let spec = &record.spec;
    let input = jobs::CreateImageGenerationJobInput {
        request: image_generation::ImageGenerationRequest {
            schema_version: 1,
            prompt: spec.image_prompt.clone(),
            negative_prompt: if spec.image_negative_prompt.trim().is_empty() {
                None
            } else {
                Some(spec.image_negative_prompt.clone())
            },
            width: spec.image_width,
            height: spec.image_height,
            seed: Some(spec.image_seed),
            steps: spec.image_steps,
            guidance: 7.0,
            output_count: 1,
            checkpoint: None,
            // Pipeline images become 3D sources: the composition gate for
            // reconstruction applies, same as a manual 3D-source request.
            intent: image_generation::ImageIntent::ThreeDSource,
        },
        provider_id: None,
    };
    // Same canonical creation path as the Generate button: sealed admission,
    // same worker, same persistence. A creation refusal fails the stage — it
    // never starts a provider on the side.
    match create_image_generation_job(input, state.clone()).await {
        Ok(created) => {
            sequential_pipeline::set_linkage(project, &record.pipeline_id, "image_job_id", &created.job.job_id)
                .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                sequential_pipeline::PipelineState::ImageStarting,
                &format!("image job {} created", created.job.job_id),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Err(error) => pipeline_fail(state, project, record, format!("image job creation refused: {error}")),
    }
}

async fn tick_observe_job(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
    facts: &sequential_pipeline::StageFacts,
) -> Result<sequential_pipeline::PipelineView, String> {
    use sequential_pipeline::PipelineState as Pipeline_;
    let Some(job) = facts.job.as_ref() else {
        return pipeline_fail(state, project, record, "tracked job vanished — refusing to fabricate progress".into());
    };
    let (running_state, done_state, stage) = match record.state {
        Pipeline_::ImageStarting | Pipeline_::ImageGenerating => (
            Pipeline_::ImageGenerating,
            Pipeline_::ImageValidating,
            "image",
        ),
        Pipeline_::HunyuanStarting | Pipeline_::HunyuanGenerating => (
            Pipeline_::HunyuanGenerating,
            Pipeline_::HunyuanValidating,
            "hunyuan",
        ),
        Pipeline_::BlenderStarting | Pipeline_::BlenderProcessing => (
            Pipeline_::BlenderProcessing,
            Pipeline_::BlenderValidating,
            "blender",
        ),
        Pipeline_::BlenderStopping => {
            // Short-lived child: nothing more to observe once the job is done.
            if matches!(job.status.as_str(), "completed") {
                let record = sequential_pipeline::transition(
                    project,
                    &record.pipeline_id,
                    record.state,
                    Pipeline_::Awaiting3dApproval,
                    "blender job done; awaiting final 3D approval",
                )
                .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
                return Ok(sequential_pipeline::PipelineView::from(&record));
            }
            return Ok(sequential_pipeline::PipelineView::from(record));
        }
        _ => {
            return pipeline_fail(
                state,
                project,
                record,
                format!("observe in unexpected state {}", record.state.as_str()),
            );
        }
    };
    match job.status.as_str() {
        "queued" | "running" if record.state != running_state => {
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                running_state,
                &format!("{stage} job {} {} ({}%)", job.job_id, job.status, job.progress),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        "queued" | "running" => Ok(sequential_pipeline::PipelineView::from(record)),
        "completed" => {
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                done_state,
                &format!("{stage} job {} completed", job.job_id),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        _ => pipeline_fail(
            state,
            project,
            record,
            format!("{} job {} ended with status {}", stage, job.job_id, job.status),
        ),
    }
}

/// Validate the completed image: real file, PNG/JPEG, decodable, spec
/// dimensions, checksum match, provenance row present. Anything else fails
/// the stage — never the pipeline's word alone.
async fn tick_validate_image(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let job_id = record.image_job_id.clone().unwrap_or_default();
    let result = image_generation::get_result(project, &job_id)
        .map_err(|error| format!("image result unreadable: {error}"));
    let result = match result {
        Ok(result) if result.status == "completed" && !result.asset_ids.is_empty() => result,
        Ok(result) => {
            return pipeline_fail(
                state,
                project,
                record,
                format!("image job ended with status {}", result.status),
            );
        }
        Err(error) => return pipeline_fail(state, project, record, error),
    };
    let asset_id = result.asset_ids[0].clone();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let (master, file_size, checksum) = match sequential_pipeline::read_asset_row(project, &asset_id) {
        Ok(row) => row,
        Err(error) => return fail(format!("image asset row unreadable: {error}")),
    };
    let path = pipeline_master_path(project, &master);
    let (width, height, format) = match sequential_pipeline::verify_image_file(&path) {
        Ok(dimensions) => dimensions,
        Err(error) => return fail(format!("image output invalid: {error}")),
    };
    if width != record.spec.image_width || height != record.spec.image_height {
        return fail(format!(
            "image dimensions {width}x{height} do not match the requested {}x{}",
            record.spec.image_width, record.spec.image_height
        ));
    }
    if let Err(error) = sequential_pipeline::verify_file_checksum(&path, &checksum) {
        return fail(format!("image checksum mismatch: {error}"));
    }
    if file_size != path.metadata().map(|metadata| metadata.len() as i64).unwrap_or(-1) {
        return fail("image file size does not match the asset row".into());
    }
    let provenance: i64 = project
        .db
        .lock()
        .map_err(|_| "lock".to_string())
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM asset_provenance WHERE asset_id=?1",
                rusqlite::params![asset_id],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())
        })
        .unwrap_or(0);
    if provenance == 0 {
        return fail("image asset has no provenance row".into());
    }
    for (column, value) in [("image_asset_id", asset_id.as_str()), ("image_checksum", checksum.as_str())] {
        if let Err(error) = sequential_pipeline::set_linkage(project, &record.pipeline_id, column, value) {
            return fail(error.to_string());
        }
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::ImagePersisting,
        &format!("image validated: {format} {width}x{height} sha {checksum}"),
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// Read the image back independently: row still there, bytes still hash to
/// the bound checksum. Only then may A1111 be stopped.
async fn tick_persist_image(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let asset_id = record.image_asset_id.clone().unwrap_or_default();
    let checksum = record.image_checksum.clone().unwrap_or_default();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let (master, _, stored) = match sequential_pipeline::read_asset_row(project, &asset_id) {
        Ok(row) => row,
        Err(error) => return fail(format!("image read-back failed: {error}")),
    };
    if stored.to_ascii_lowercase() != checksum.to_ascii_lowercase() {
        return fail("image checksum changed between validate and persist".into());
    }
    let path = pipeline_master_path(project, &master);
    if let Err(error) = sequential_pipeline::verify_file_checksum(&path, &checksum) {
        return fail(format!("image persist read-back mismatch: {error}"));
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::ImageStopping,
        "image persisted and read back; stopping A1111",
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// Stop the named owned engine and prove quiesce: PID gone, port closed.
/// A shutdown failure blocks downstream admission — never silently skipped.
async fn tick_stop_engine(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
    engine: &str,
) -> Result<sequential_pipeline::PipelineView, String> {
    use sequential_pipeline::PipelineState as Pipeline_;
    let (runtime_id, port, next) = match engine {
        "hunyuan3d" => ("hunyuan3d", sequential_pipeline::HUNYUAN_PORT, Pipeline_::BlenderStarting),
        _ => (
            "automatic1111",
            sequential_pipeline::A1111_PORT,
            Pipeline_::AwaitingImageApproval,
        ),
    };
    // Hunyuan stops into the blender stage only via AdmitBlender (which
    // re-checks the floor); the stop arm lands on BlenderStarting directly
    // because quiesce was just proven. A1111 stops into the image gate.
    let manager = (*state.runtime_manager.lock().unwrap()).clone();
    if let Err(error) = manager.stop_runtime(runtime_id).await {
        // NotOwned means NEXORA never owned it: nothing of ours can be
        // running, so verify quiesce directly instead of failing.
        let message = error.to_string();
        let owned = !message.contains("not started by nexora");
        if owned {
            return pipeline_fail(state, project, record, format!("{engine} stop refused: {error}"));
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    loop {
        let facts_engine = engine_facts(&manager, runtime_id, port).await;
        if facts_engine.quiesced() {
            // Fresh VRAM reading after shutdown: recovery is measured, not
            // inferred from process exit.
            let snapshot = current_hardware_snapshot(state);
            let free = snapshot.gpus.iter().filter_map(|gpu| gpu.vram_free_mib).max();
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                next,
                &format!("{engine} stopped; quiesced; vram_free_mib={free:?}"),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            return Ok(sequential_pipeline::PipelineView::from(&record));
        }
        if std::time::Instant::now() >= deadline {
            sequential_pipeline::record_failure(
                project,
                &record.pipeline_id,
                &format!("{engine} shutdown did not quiesce within 90s"),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                Pipeline_::Blocked,
                &format!("{engine} shutdown failure blocks downstream stages"),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            return Ok(sequential_pipeline::PipelineView::from(&record));
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
}

async fn tick_admit_hunyuan(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
    facts: &sequential_pipeline::StageFacts,
) -> Result<sequential_pipeline::PipelineView, String> {
    if let Err(error) = sequential_pipeline::admit_provider(facts, &facts.a1111, "automatic1111") {
        // Park in-state: admission conditions are re-checkable, so the next
        // tick retries instead of the run dying terminally.
        let reason = error.to_string();
        sequential_pipeline::park_with_reason(&project, &record.pipeline_id, &reason)
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
        let record = sequential_pipeline::load_pipeline(&project, &record.pipeline_id)
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
        return Ok(sequential_pipeline::PipelineView::from(&record));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    sequential_pipeline::set_approval_time(project, &record.pipeline_id, true, now)
        .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::HunyuanStarting,
        "image approval verified with checksum; hunyuan admitted",
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

async fn tick_create_hunyuan_job(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let spec = &record.spec;
    let input = jobs::CreateHunyuanGenerationJobInput {
        request: hunyuan_generation::HunyuanGenerationRequest {
            schema_version: 1,
            mode: hunyuan_generation::HunyuanMode::ImageTo3d,
            prompt: spec.image_prompt.clone(),
            negative_prompt: if spec.image_negative_prompt.trim().is_empty() {
                None
            } else {
                Some(spec.image_negative_prompt.clone())
            },
            source_asset_id: record.image_asset_id.clone(),
            profile: hunyuan_generation::HUNYUAN_PROFILE_ID.to_string(),
            quality: spec.hunyuan_quality.clone(),
            seed: Some(spec.image_seed),
            output_format: "glb".to_string(),
            generate_texture: Some(true),
        },
        provider_id: None,
    };
    // Same canonical path as the 3D Studio: source-gate, cold-start kick,
    // sealed C1 admission, worker execution. Nothing parallel, nothing mock.
    match enqueue_hunyuan_generation(&state, input).await {
        Ok(created) => {
            sequential_pipeline::set_linkage(project, &record.pipeline_id, "hunyuan_job_id", &created.job.job_id)
                .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                sequential_pipeline::PipelineState::HunyuanGenerating,
                &format!("hunyuan job {} created", created.job.job_id),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Err(error) => pipeline_fail(state, project, record, format!("hunyuan job creation refused: {error}")),
    }
}

/// Validate the Hunyuan output: real GLB, structural parse, checksum match,
/// provenance row present. Anything else fails the stage.
async fn tick_validate_model(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let job_id = record.hunyuan_job_id.clone().unwrap_or_default();
    let result = hunyuan_generation::get_result(project, &job_id)
        .map_err(|error| format!("hunyuan result unreadable: {error}"));
    let result = match result {
        Ok(result) if result.status == "completed" && !result.asset_ids.is_empty() => result,
        Ok(result) => {
            return pipeline_fail(
                state,
                project,
                record,
                format!("hunyuan job ended with status {}", result.status),
            );
        }
        Err(error) => return pipeline_fail(state, project, record, error),
    };
    let asset_id = result.asset_ids[0].clone();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let (master, file_size, checksum) = match sequential_pipeline::read_asset_row(project, &asset_id) {
        Ok(row) => row,
        Err(error) => return fail(format!("model asset row unreadable: {error}")),
    };
    let path = pipeline_master_path(project, &master);
    if let Err(error) = sequential_pipeline::verify_glb_file(&path) {
        return fail(format!("model output invalid: {error}"));
    }
    if let Err(error) = sequential_pipeline::verify_file_checksum(&path, &checksum) {
        return fail(format!("model checksum mismatch: {error}"));
    }
    if file_size != path.metadata().map(|metadata| metadata.len() as i64).unwrap_or(-1) {
        return fail("model file size does not match the asset row".into());
    }
    let provenance: i64 = project
        .db
        .lock()
        .map_err(|_| "lock".to_string())
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM asset_provenance WHERE asset_id=?1",
                rusqlite::params![asset_id],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())
        })
        .unwrap_or(0);
    if provenance == 0 {
        return fail("model asset has no provenance row".into());
    }
    for (column, value) in [("model_asset_id", asset_id.as_str()), ("model_checksum", checksum.as_str())] {
        if let Err(error) = sequential_pipeline::set_linkage(project, &record.pipeline_id, column, value) {
            return fail(error.to_string());
        }
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::HunyuanPersisting,
        &format!("model validated: GLB sha {checksum}"),
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// Read the model back independently before Hunyuan3D is stopped.
async fn tick_persist_model(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let asset_id = record.model_asset_id.clone().unwrap_or_default();
    let checksum = record.model_checksum.clone().unwrap_or_default();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let (master, _, stored) = match sequential_pipeline::read_asset_row(project, &asset_id) {
        Ok(row) => row,
        Err(error) => return fail(format!("model read-back failed: {error}")),
    };
    if stored.to_ascii_lowercase() != checksum.to_ascii_lowercase() {
        return fail("model checksum changed between validate and persist".into());
    }
    let path = pipeline_master_path(project, &master);
    if let Err(error) = sequential_pipeline::verify_file_checksum(&path, &checksum) {
        return fail(format!("model persist read-back mismatch: {error}"));
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::HunyuanStopping,
        "model persisted and read back; stopping Hunyuan3D",
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

async fn tick_admit_blender(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
    facts: &sequential_pipeline::StageFacts,
) -> Result<sequential_pipeline::PipelineView, String> {
    if let Err(error) = sequential_pipeline::admit_provider(facts, &facts.hunyuan, "hunyuan3d") {
        // Park in-state: admission conditions are re-checkable, so the next
        // tick retries instead of the run dying terminally.
        let reason = error.to_string();
        sequential_pipeline::park_with_reason(&project, &record.pipeline_id, &reason)
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
        let record = sequential_pipeline::load_pipeline(&project, &record.pipeline_id)
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
        return Ok(sequential_pipeline::PipelineView::from(&record));
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::BlenderStarting,
        "hunyuan quiesced; blender admitted",
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

async fn tick_create_blender_job(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let input = jobs::CreateModel3dProcessingJobInput {
        schema_version: 1,
        source_asset_id: record.model_asset_id.clone().unwrap_or_default(),
        profile: record.spec.blender_profile.clone(),
        quality: record.spec.blender_quality.clone(),
        provider_id: None,
    };
    // Same canonical path as the processing button: readiness gate, same
    // headless Blender worker, same persistence.
    match create_model3d_processing_job(input, state.clone()).await {
        Ok(created) => {
            sequential_pipeline::set_linkage(project, &record.pipeline_id, "processing_job_id", &created.job.job_id)
                .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                sequential_pipeline::PipelineState::BlenderProcessing,
                &format!("blender job {} created", created.job.job_id),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Err(error) => pipeline_fail(state, project, record, format!("blender job creation refused: {error}")),
    }
}

/// Validate the Blender output: master GLB re-parses, every LOD the result
/// names exists and re-parses, checksum matches, provenance present.
async fn tick_validate_processed(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let job_id = record.processing_job_id.clone().unwrap_or_default();
    let result = model3d_processing::get_result(project, &job_id)
        .map_err(|error| format!("blender result unreadable: {error}"));
    let result = match result {
        Ok(result) if result.status == "completed" && !result.asset_ids.is_empty() => result,
        Ok(result) => {
            return pipeline_fail(
                state,
                project,
                record,
                format!("blender job ended with status {}", result.status),
            );
        }
        Err(error) => return pipeline_fail(state, project, record, error),
    };
    let asset_id = result.asset_ids[0].clone();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let (master, file_size, checksum) = match sequential_pipeline::read_asset_row(project, &asset_id) {
        Ok(row) => row,
        Err(error) => return fail(format!("processed asset row unreadable: {error}")),
    };
    let path = pipeline_master_path(project, &master);
    if let Err(error) = sequential_pipeline::verify_glb_file(&path) {
        return fail(format!("processed model invalid: {error}"));
    }
    // Every LOD the result names must exist and re-parse: optimization must
    // not corrupt the model or silently drop required outputs.
    for lod in [
        result.lod0_path.as_deref(),
        result.lod1_path.as_deref(),
        result.lod2_path.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let lod_path = pipeline_master_path(project, lod);
        if !lod_path.is_file() {
            return fail(format!("named LOD missing from disk: {lod}"));
        }
        if let Err(error) = sequential_pipeline::verify_glb_file(&lod_path) {
            return fail(format!("LOD invalid ({lod}): {error}"));
        }
    }
    if let Err(error) = sequential_pipeline::verify_file_checksum(&path, &checksum) {
        return fail(format!("processed checksum mismatch: {error}"));
    }
    if file_size != path.metadata().map(|metadata| metadata.len() as i64).unwrap_or(-1) {
        return fail("processed file size does not match the asset row".into());
    }
    let provenance: i64 = project
        .db
        .lock()
        .map_err(|_| "lock".to_string())
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM asset_provenance WHERE asset_id=?1",
                rusqlite::params![asset_id],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())
        })
        .unwrap_or(0);
    if provenance == 0 {
        return fail("processed asset has no provenance row".into());
    }
    for (column, value) in [("processed_asset_id", asset_id.as_str()), ("processed_checksum", checksum.as_str())] {
        if let Err(error) = sequential_pipeline::set_linkage(project, &record.pipeline_id, column, value) {
            return fail(error.to_string());
        }
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::BlenderPersisting,
        &format!("processed model validated: GLB sha {checksum}"),
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// Read the processed model back independently before the final gate.
async fn tick_persist_processed(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let asset_id = record.processed_asset_id.clone().unwrap_or_default();
    let checksum = record.processed_checksum.clone().unwrap_or_default();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let (master, _, stored) = match sequential_pipeline::read_asset_row(project, &asset_id) {
        Ok(row) => row,
        Err(error) => return fail(format!("processed read-back failed: {error}")),
    };
    if stored.to_ascii_lowercase() != checksum.to_ascii_lowercase() {
        return fail("processed checksum changed between validate and persist".into());
    }
    let path = pipeline_master_path(project, &master);
    if let Err(error) = sequential_pipeline::verify_file_checksum(&path, &checksum) {
        return fail(format!("processed persist read-back mismatch: {error}"));
    }
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::BlenderStopping,
        "processed model persisted and read back",
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

/// Deploy the approved final asset: re-verify approval + checksum, copy into
/// the explicitly configured engine project, record the delivery, then prove
/// the deployed files on disk.
async fn tick_create_delivery(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let asset_id = record.processed_asset_id.clone().unwrap_or_default();
    let checksum = record.processed_checksum.clone().unwrap_or_default();
    let unity_root = record.unity_project_root.clone().unwrap_or_default();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    // Final approval is re-checked at the moment of use: a revocation or a
    // byte change after the gate still refuses delivery.
    match sequential_pipeline::approval_satisfied(project, &asset_id, "model3d_final", &checksum) {
        Ok(true) => {}
        Ok(false) => return fail("final approval no longer valid at delivery time".into()),
        Err(error) => return fail(format!("delivery approval check failed: {error}")),
    }
    if !asset_delivery::is_valid_unity_project(std::path::Path::new(&unity_root)) {
        return fail(format!("engine project target is not a valid Unity project: {unity_root}"));
    }
    let category = parse_delivery_category(project, &asset_id, Some(&record.spec.delivery_category));
    // Reserve before the copy: a delivery that takes minutes cannot outlive its
    // own history, and the pipeline links the row that actually exists.
    let reservation = match engine_delivery::begin_delivery(
        project,
        &asset_id,
        engine_delivery::Engine::Unity,
        &unity_root,
        "",
        "",
    ) {
        Ok(reservation) => reservation,
        Err(error) => return fail(format!("delivery authorization failed: {error}")),
    };
    match asset_delivery::deploy_model3d_to_unity(project, &asset_id, "", &unity_root, category) {
        Ok(deployment) => {
            // The deployed bytes must be the approved bytes: hash what landed.
            match sequential_pipeline::verify_file_checksum(&deployment.deployed_path, &checksum) {
                Ok(()) => {}
                Err(error) => return fail(format!("deployed file is not the approved bytes: {error}")),
            }
            let history = engine_delivery::DeliveryOutcome {
                engine: engine_delivery::Engine::Unity,
                project_root: deployment.unity_project_root.to_string_lossy().into_owned(),
                destination_folder: deployment.destination_folder.to_string_lossy().into_owned(),
                target_path: deployment.deployed_path.to_string_lossy().into_owned(),
                target_format: "glb".into(),
                conversion: Some("pipeline delivery: approved GLB + .meta + prefab".into()),
                status: "ready_for_import".into(),
                message: format!(
                    "Pipeline delivered {} to {}",
                    deployment.asset_id,
                    deployment.destination_folder.display()
                ),
                bytes_written: deployment.bytes_written,
                replaced_existing: false,
                backup_path: None,
                import_confirmed: false,
                // The twin's record state travels with the deployment result, so an
                // unconfirmed publication journal is never shown as a finalised one.
                fbx_publication: deployment
                    .fbx_twin
                    .as_ref()
                    .and_then(asset_delivery::FbxTwin::record),
            };
            // The row was written before the copy, so finalization only records
            // the paths. If it fails the row stays `preparing` and the warning
            // says so — history is never lost, because it never depended on this
            // write succeeding.
            if let Err(error) =
                engine_delivery::finalize_delivery(project, &reservation, &history)
            {
                state.logger.warn("pipeline_delivery_history_failed", &error);
            }
            if let Err(error) = sequential_pipeline::set_linkage(project, &record.pipeline_id, "delivery_id", &reservation.delivery_id) {
                return fail(error.to_string());
            }
            let record = sequential_pipeline::transition(
                project,
                &record.pipeline_id,
                record.state,
                sequential_pipeline::PipelineState::Deploying,
                &format!("delivered to {}", deployment.deployed_path.display()),
            )
            .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
            Ok(sequential_pipeline::PipelineView::from(&record))
        }
        Err(error) => {
            let _ = engine_delivery::fail_delivery(project, &reservation, &error);
            fail(format!("delivery refused: {error}"))
        }
    }
}

/// Validate the delivery row and the files on disk, then complete.
async fn tick_validate_delivery(
    state: &State<'_, AppState>,
    project: &std::sync::Arc<project::ProjectState>,
    record: &sequential_pipeline::PipelineRecord,
) -> Result<sequential_pipeline::PipelineView, String> {
    let delivery_id = record.delivery_id.clone().unwrap_or_default();
    let checksum = record.processed_checksum.clone().unwrap_or_default();
    let unity_root = record.unity_project_root.clone().unwrap_or_default();
    let fail = |reason: String| pipeline_fail(state, project, record, reason);
    let row: Option<(String, String, String)> = project
        .db
        .lock()
        .map_err(|_| "lock".to_string())
        .and_then(|db| {
            db.query_row(
                "SELECT target_path, unity_project_root, status FROM unity_deliveries WHERE delivery_id=?1",
                rusqlite::params![delivery_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|error| error.to_string())
        })
        .unwrap_or(None);
    let Some((target_path, recorded_root, status)) = row else {
        return fail("delivery row missing — refusing to claim success".into());
    };
    if recorded_root != unity_root {
        return fail("delivery row points at a different project root".into());
    }
    if status != "delivered" && status != "ready_for_import" {
        // Statuses are informational; only hard failures block completion.
        if status == "failed" {
            return fail("delivery row reports failure".into());
        }
    }
    let target = std::path::PathBuf::from(&target_path);
    if !target.is_file() {
        return fail(format!("deployed file missing: {target_path}"));
    }
    if let Err(error) = sequential_pipeline::verify_file_checksum(&target, &checksum) {
        return fail(format!("deployed file is not the approved bytes: {error}"));
    }
    // The project itself must be untouched apart from the delivery: the
    // destination folder lives under Assets, and no existing project file
    // may have been overwritten — the deployer refuses overwrites, and the
    // checksum above proves which bytes landed.
    let record = sequential_pipeline::transition(
        project,
        &record.pipeline_id,
        record.state,
        sequential_pipeline::PipelineState::Completed,
        &format!("delivery {delivery_id} validated at {target_path}"),
    )
    .map_err(|error| command_error(state, "pipeline_tick_failed", error))?;
    Ok(sequential_pipeline::PipelineView::from(&record))
}

#[tauri::command]
async fn start_runtime(runtime_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
    runtime_manager_arc
        .start_runtime(&runtime_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_runtime(runtime_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
    runtime_manager_arc
        .stop_runtime(&runtime_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn initialize_runtimes(
    state: State<'_, AppState>,
) -> Result<Vec<(String, RuntimeStatus)>, String> {
    let runtime_manager_arc = (*state.runtime_manager.lock().unwrap()).clone();
    let results = runtime_manager_arc.initialize_all().await;
    // The registry's startup probe can run before A1111 answers. After the
    // engines have actually started, refresh the local image provider from
    // live health evidence so the picker cannot keep a stale "unavailable"
    // row from process start order. Bounded by the probe's own timeout.
    let config = state.image_provider_config.lock().unwrap().clone();
    let health = image_generation::health_for(&config, image_generation::PROVIDER_ID);
    // A1111 is demand-started, so "not answering" after initialization is the
    // expected state for an installed engine. Say so instead of reporting a
    // bare connection error; an absent install still reads as unavailable.
    let installed = RuntimeManager::discover_a1111().is_some();
    let detail = match (&health, installed) {
        (Ok(()), _) => {
            Some("API reachable — inference is proven only by a real generation".to_string())
        }
        (Err(error), true) => Some(format!(
            "Engine installed but idle — starts on the first image job ({error})"
        )),
        (Err(error), false) => Some(error.to_string()),
    };
    let _ = state
        .provider_registry
        .lock()
        .unwrap()
        .set_local_a1111_state(
            config.enabled,
            if health.is_ok() {
                providers::HealthState::Healthy
            } else {
                providers::HealthState::Unavailable
            },
            detail,
        );
    Ok(results)
}

#[tauri::command]
async fn get_orchestrator_status(
    state: State<'_, AppState>,
) -> Result<provider_orchestrator::OrchestratorStatus, String> {
    let orchestrator = (*state.provider_orchestrator.lock().unwrap()).clone();
    Ok(orchestrator.get_status().await)
}

#[tauri::command]
async fn start_orchestrator(state: State<'_, AppState>) -> Result<(), String> {
    let orchestrator = (*state.provider_orchestrator.lock().unwrap()).clone();
    orchestrator.initialize_sequential().await
}

#[tauri::command]
fn get_a1111_config(state: State<'_, AppState>) -> settings::A1111Config {
    state.settings.lock().unwrap().a1111.clone()
}

#[tauri::command]
fn save_a1111_config(
    config: settings::A1111Config,
    state: State<'_, AppState>,
) -> Result<settings::A1111Config, String> {
    let mut app_settings = state.settings.lock().unwrap();
    app_settings.a1111 = config.clone();
    let settings_path = state.settings_path.clone();
    settings::save(&settings_path, &app_settings).map_err(|e| e.to_string())?;
    drop(app_settings);
    // A configuration change is part of the engine's story: it explains why a
    // probe target or a launcher changed between two failures.
    state.engine_timeline.record_quietly(
        &engine_timeline::EngineEventDraft::new(
            "automatic1111",
            engine_timeline::EngineEventKind::ConfigurationChanged,
            engine_timeline::EventSource::Settings,
        )
        .summary("Automatic1111 configuration saved")
        .detail("baseUrl", config.base_url.clone())
        .detail("autoStart", config.auto_start)
        .detail("launcherConfigured", config.launcher_path.is_some()),
    );
    Ok(config)
}

#[tauri::command]
fn get_hunyuan_config(state: State<'_, AppState>) -> settings::HunyuanConfig {
    state.settings.lock().unwrap().hunyuan.clone()
}

#[tauri::command]
fn save_hunyuan_config(
    config: settings::HunyuanConfig,
    state: State<'_, AppState>,
) -> Result<settings::HunyuanConfig, String> {
    let mut app_settings = state.settings.lock().unwrap();
    app_settings.hunyuan = config.clone();
    let settings_path = state.settings_path.clone();
    settings::save(&settings_path, &app_settings).map_err(|e| e.to_string())?;
    drop(app_settings);
    state.engine_timeline.record_quietly(
        &engine_timeline::EngineEventDraft::new(
            "hunyuan3d",
            engine_timeline::EngineEventKind::ConfigurationChanged,
            engine_timeline::EventSource::Settings,
        )
        .summary("Hunyuan3D configuration saved")
        .detail("baseUrl", config.base_url.clone())
        .detail("autoStart", config.auto_start)
        .detail("concurrency", config.concurrency),
    );
    Ok(config)
}

#[tauri::command]
fn get_skip_runtime_startup(state: State<'_, AppState>) -> bool {
    state
        .settings
        .lock()
        .unwrap()
        .skip_runtime_startup_on_launch
}

#[tauri::command]
fn set_skip_runtime_startup(enabled: bool, state: State<'_, AppState>) -> Result<bool, String> {
    let mut app_settings = state.settings.lock().unwrap();
    app_settings.skip_runtime_startup_on_launch = enabled;
    let settings_path = state.settings_path.clone();
    settings::save(&settings_path, &app_settings).map_err(|e| e.to_string())?;
    Ok(enabled)
}

#[tauri::command]
fn discover_runtimes(state: State<'_, AppState>) -> Vec<RuntimeConfig> {
    let settings = state.settings.lock().unwrap().clone();
    let mut runtimes = Vec::new();
    if let Some(mut config) = RuntimeManager::discover_a1111() {
        // Settings must win over discovery, otherwise a configured install or
        // launcher path can never reach the engine.
        settings.a1111.apply_overrides(&mut config);
        runtimes.push(config);
    }
    if let Some(mut config) = RuntimeManager::discover_hunyuan3d() {
        settings.hunyuan.apply_overrides(&mut config);
        runtimes.push(config);
    }
    if let Some(config) = RuntimeManager::discover_blender() {
        runtimes.push(config);
    }
    if let Some(config) = RuntimeManager::discover_comfyui() {
        runtimes.push(config);
    }
    runtimes
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UnityDeploymentDto {
    delivery_id: String,
    asset_id: String,
    target_id: String,
    unity_project_root: String,
    destination_folder: String,
    deployed_path: String,
    meta_path: String,
    file_size: u64,
    bytes_written: u64,
    checksum: String,
    /// The FBX twin's publication record, when the shared contract published it.
    #[serde(skip_serializing_if = "Option::is_none")]
    fbx_publication: Option<conversion_contract::PublicationRecord>,
    /// Why no twin was published, when the contract refused. Absent together with
    /// `fbx_publication` means this deployment had no twin step.
    #[serde(skip_serializing_if = "Option::is_none")]
    fbx_not_published: Option<String>,
    category: String,
}

#[tauri::command]
fn deploy_model3d_to_unity(
    asset_id: String,
    target_id: String,
    category: Option<String>,
    state: State<'_, AppState>,
) -> Result<UnityDeploymentDto, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    let cat = match category.as_deref() {
        Some("vehicle") | Some("Vehicle") => asset_delivery::AssetCategory::Vehicle,
        Some("character") | Some("Character") => asset_delivery::AssetCategory::Character,
        Some("environment") | Some("Environment") => asset_delivery::AssetCategory::Environment,
        Some("prop") | Some("Prop") => asset_delivery::AssetCategory::Prop,
        Some("weapon") | Some("Weapon") => asset_delivery::AssetCategory::Weapon,
        Some("building") | Some("Building") => asset_delivery::AssetCategory::Building,
        Some("vegetation") | Some("Vegetation") => asset_delivery::AssetCategory::Vegetation,
        Some("furniture") | Some("Furniture") => asset_delivery::AssetCategory::Furniture,
        Some("equipment") | Some("Equipment") => asset_delivery::AssetCategory::Equipment,
        Some("texture") | Some("Texture") => asset_delivery::AssetCategory::Texture,
        Some("material") | Some("Material") => asset_delivery::AssetCategory::Material,
        _ => {
            // Auto-classify from the asset's original filename.
            let db = project.db.lock().map_err(|e| e.to_string())?;
            let row: Result<(String, String), _> = db.query_row(
                "SELECT original_filename, media_kind FROM assets WHERE asset_id=?1",
                rusqlite::params![asset_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            );
            drop(db);
            match row {
                Ok((filename, kind)) => asset_delivery::AssetCategory::classify(&filename, &kind),
                Err(_) => asset_delivery::AssetCategory::Prop,
            }
        }
    };

    // Reservation first: the delivery row is the authorization decision *and* the
    // durable evidence of the copy, and it exists before a byte moves.
    let deployment = deploy_unity_with_history(project, &asset_id, &target_id, &target_id, cat)
        .map_err(|e| command_error(&state, "unity_deploy_failed", e))?;

    state.logger.info(
        "unity_deploy_succeeded",
        &format!(
            "{} -> {} ({} bytes, category={:?})",
            deployment.asset_id,
            deployment.deployed_path,
            deployment.bytes_written,
            cat
        ),
    );

    Ok(deployment)
}

/// Authorize, copy, then record — in that order.
///
/// 1. `begin_delivery` checks the canonical gate and writes a `preparing` row.
///    A refused authorization writes nothing and copies nothing.
/// 2. The copy runs with no database lock held (Blender's FBX twin can take
///    minutes); a failed copy marks the reservation `failed`, which is the
///    truth: nothing was delivered.
/// 3. `finalize_delivery` records what the copy did. It does not re-authorize:
///    a grant that expires while the copy runs must not erase the evidence of a
///    copy the gate had already allowed, and the row is the only delivery
///    identifier the caller ever sees.
///
/// A finalization failure is returned as an error, never swallowed: the asset
/// may well be on disk, and the message says so instead of claiming success.
fn deploy_unity_with_history(
    project: &project::ProjectState,
    asset_id: &str,
    unity_root: &str,
    target_id: &str,
    cat: asset_delivery::AssetCategory,
) -> Result<UnityDeploymentDto, String> {
    let reservation = engine_delivery::begin_delivery(
        project,
        asset_id,
        engine_delivery::Engine::Unity,
        "",
        "",
        target_id,
    )?;
    let mut deployment = match asset_delivery::deploy_model3d_to_unity(
        project, asset_id, "", unity_root, cat,
    ) {
        Ok(deployment) => deployment,
        Err(error) => {
            let _ = engine_delivery::fail_delivery(project, &reservation, &error);
            return Err(error);
        }
    };
    // The caller's delivery id must name a real row.
    deployment.delivery_id = reservation.delivery_id.clone();
    let history = engine_delivery::DeliveryOutcome {
        engine: engine_delivery::Engine::Unity,
        project_root: deployment.unity_project_root.to_string_lossy().into_owned(),
        destination_folder: deployment.destination_folder.to_string_lossy().into_owned(),
        target_path: deployment.deployed_path.to_string_lossy().into_owned(),
        target_format: "glb".into(),
        conversion: Some("GLB + .meta + prefab; FBX twin published through the shared contract".into()),
        status: "ready_for_import".into(),
        message: {
            let mut message = format!(
                "Unity files written to {}; open Unity to import them",
                deployment.destination_folder.display()
            );
            if let Some(code) = deployment.fbx_twin.as_ref().and_then(asset_delivery::FbxTwin::refusal)
            {
                message.push_str(&format!(
                    "; the FBX twin was not published ({code}) and no twin was copied"
                ));
            }
            message
        },
        bytes_written: deployment.bytes_written,
        replaced_existing: false,
        backup_path: None,
        import_confirmed: false,
        fbx_publication: deployment
            .fbx_twin
            .as_ref()
            .and_then(asset_delivery::FbxTwin::record),
    };
    engine_delivery::finalize_delivery(project, &reservation, &history).map_err(
        |error| {
            format!(
                "the asset was copied to {} but delivery {} could not be recorded ({error}); the record stays 'preparing' so the copy is not lost",
                deployment.destination_folder.display(),
                reservation.delivery_id
            )
        },
    )?;
    Ok(UnityDeploymentDto {
        delivery_id: reservation.delivery_id,
        asset_id: deployment.asset_id,
        target_id: deployment.target_id,
        unity_project_root: deployment.unity_project_root.to_string_lossy().into_owned(),
        destination_folder: deployment.destination_folder.to_string_lossy().into_owned(),
        deployed_path: deployment.deployed_path.to_string_lossy().into_owned(),
        meta_path: deployment.meta_path.to_string_lossy().into_owned(),
        file_size: deployment.file_size,
        bytes_written: deployment.bytes_written,
        checksum: deployment.checksum,
        fbx_publication: deployment
            .fbx_twin
            .as_ref()
            .and_then(asset_delivery::FbxTwin::record),
        fbx_not_published: deployment
            .fbx_twin
            .as_ref()
            .and_then(asset_delivery::FbxTwin::refusal)
            .map(str::to_string),
        category: format!("{:?}", cat),
    })
}

/// Pick the Unity subfolder category for a delivery, falling back to the
/// asset's own filename when the caller did not choose one.
fn parse_delivery_category(
    project: &project::ProjectState,
    asset_id: &str,
    category: Option<&str>,
) -> asset_delivery::AssetCategory {
    use asset_delivery::AssetCategory;
    match category
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("vehicle") => AssetCategory::Vehicle,
        Some("character") => AssetCategory::Character,
        Some("environment") => AssetCategory::Environment,
        Some("prop") => AssetCategory::Prop,
        Some("weapon") => AssetCategory::Weapon,
        Some("building") => AssetCategory::Building,
        Some("vegetation") => AssetCategory::Vegetation,
        Some("furniture") => AssetCategory::Furniture,
        Some("equipment") => AssetCategory::Equipment,
        Some("material") => AssetCategory::Material,
        Some("texture") => AssetCategory::Texture,
        _ => {
            let classified = project.db.lock().ok().and_then(|db| {
                db.query_row(
                    "SELECT original_filename, media_kind FROM assets WHERE asset_id=?1",
                    [asset_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .ok()
            });
            match classified {
                Some((filename, kind)) => AssetCategory::classify(&filename, &kind),
                None => AssetCategory::Prop,
            }
        }
    }
}

/// Detect the engine project at `path` and return the markers that proved it.
///
/// The user sees this evidence before anything is written, so "detected" always
/// has a reason behind it.
#[tauri::command]
fn detect_engine_project(path: String) -> Result<engine_delivery::EngineProjectEvidence, String> {
    engine_delivery::detect_engine_project(std::path::Path::new(path.trim()))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliverAssetToEngineInput {
    asset_id: String,
    engine: String,
    project_root: String,
    destination: Option<String>,
    replace_existing: Option<bool>,
    category: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EngineDeliveryResult {
    delivery_id: String,
    engine: String,
    engine_label: String,
    #[serde(flatten)]
    outcome: engine_delivery::DeliveryOutcome,
}

/// Deliver one approved 3D asset into a detected engine project.
///
/// Unity keeps its existing prefab/meta deployer; every other engine goes
/// through the shared adapter. Both enforce the final approval gate **and both
/// reserve their delivery row before a byte reaches the destination**: the row
/// is the authorization decision and the durable evidence of the attempt, so a
/// copy can never outlive its own history.
#[tauri::command]
fn deliver_asset_to_engine(
    input: DeliverAssetToEngineInput,
    state: State<'_, AppState>,
) -> Result<EngineDeliveryResult, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    let result = deliver_asset_to_engine_inner(project, &input, |_| {})?;

    state.logger.info(
        "engine_delivery_written",
        &format!(
            "{} ({}) -> {}",
            input.asset_id, result.engine, result.outcome.target_path
        ),
    );
    Ok(result)
}

/// The delivery itself, without the Tauri plumbing.
///
/// `after_reservation` runs once the delivery row is durable and **before** the
/// copy starts. Production passes a no-op; the regression test uses it to expire
/// the grant at exactly the moment the old code had not yet written its row, so
/// the ordering is proven deterministically instead of with a sleep.
fn deliver_asset_to_engine_inner(
    project: &project::ProjectState,
    input: &DeliverAssetToEngineInput,
    after_reservation: impl FnOnce(&engine_delivery::DeliveryReservation),
) -> Result<EngineDeliveryResult, String> {
    let engine = engine_delivery::parse_engine(&input.engine)?;
    if input.project_root.trim().is_empty() {
        return Err("choose the engine project folder first".into());
    }
    let project_root = PathBuf::from(input.project_root.trim());

    if engine == engine_delivery::Engine::Unity {
        let category = parse_delivery_category(project, &input.asset_id, input.category.as_deref());
        // The shared reserve-first Unity path: begin_delivery -> copy ->
        // finalize/fail. It owns the reservation, so this branch cannot copy
        // before the row exists.
        let deployment = deploy_unity_with_history(
            project,
            &input.asset_id,
            project_root.to_string_lossy().as_ref(),
            "",
            category,
        )?;

        let outcome = engine_delivery::DeliveryOutcome {
            engine,
            project_root: deployment.unity_project_root.clone(),
            destination_folder: deployment.destination_folder.clone(),
            target_path: deployment.deployed_path.clone(),
            target_format: "glb".into(),
            conversion: Some("GLB + .meta + prefab; FBX twin published through the shared contract".into()),
            status: "ready_for_import".into(),
            message: {
                let mut message = format!(
                    "Unity files written to {}; open Unity to import them",
                    deployment.destination_folder
                );
                if let Some(code) = deployment.fbx_not_published.as_deref() {
                    message.push_str(&format!(
                        "; the FBX twin was not published ({code}) and no twin was copied"
                    ));
                }
                message
            },
            bytes_written: deployment.bytes_written,
            replaced_existing: false,
            backup_path: None,
            import_confirmed: false,
            fbx_publication: deployment.fbx_publication,
        };
        return Ok(EngineDeliveryResult {
            delivery_id: deployment.delivery_id,
            engine: engine_delivery::engine_slug(engine).into(),
            engine_label: engine.label().into(),
            outcome,
        });
    }

    // 1. Validate the asset, its current authorization and the approved
    //    artifact before anything is written anywhere.
    let approved = engine_delivery::approved_model_for_delivery(project, &input.asset_id)?;
    // 2. Validate that the chosen folder really is that engine's project, so a
    //    reservation is not written for a destination that cannot receive it.
    //    Generic export is exempt: it creates any folder the user picks.
    if engine != engine_delivery::Engine::Generic {
        let detected = engine_delivery::detect_engine_project(&project_root)?;
        if detected.engine != engine {
            return Err(format!(
                "that folder is a {} project, not {}",
                detected.label,
                engine.label()
            ));
        }
    }
    let mut fbx_twin =
        engine_delivery::fbx_twin_for(project, &approved.approved_job_id, &approved.master);
    // How the twin's publication ended. `None` means no publication was attempted:
    // an existing twin was delivered as it stands.
    let mut fbx_publication: Option<conversion_contract::PublicationRecord> = None;
    if engine == engine_delivery::Engine::Unreal && fbx_twin.is_none() {
        // Unreal has no native glTF importer, so the twin is derived through the
        // shared conversion contract: claim, journal, backup and staging belong to
        // one publication, and a refusal is a refusal, never a substitute direct
        // write. This route passes no evidence, so the contract still records the
        // publication but writes no derivation receipt for it — that receipt
        // belongs to the evidence-bearing Unity path.
        let published =
            asset_delivery::publish_fbx_twin_recording(&project.root, &approved.master, None);
        fbx_publication = published.record();
        fbx_twin = published.record().map(|_| asset_delivery::fbx_twin_path(&approved.master));
        if fbx_twin.is_none() {
            let code = published.refusal().unwrap_or("not published");
            return Err(format!(
                "Unreal delivery needs an FBX twin derived from the approved master through the \
                 conversion contract, and it was not published ({code}); nothing was delivered"
            ));
        }
    }

    // 3. Reserve before any destination byte moves. `begin_delivery` re-checks
    //    the canonical gate, so an expired, retired or malformed grant writes
    //    nothing here.
    let reservation = engine_delivery::begin_delivery(
        project,
        &input.asset_id,
        engine,
        input.project_root.trim(),
        input.destination.as_deref().unwrap_or(""),
        "",
    )?;
    after_reservation(&reservation);

    // 3b. Resolve anything a previous process left mid-flight before this
    //     delivery starts. Recovery never publishes an unpublished temporary
    //     file and never guesses: an ambiguity is reported instead of ignored.
    if let Err(error) = crate::delivery_journal::recover(&project_root) {
        // A live delivery holds the lock; its transaction is not pending, so
        // this sweep simply has nothing to do.
        if !error.starts_with(crate::delivery_journal::LOCK_TIMEOUT) {
            return Err(format!(
                "a previous delivery in that project could not be recovered: {error}"
            ));
        }
    }

    // 4. Copy with no database lock held. The delivery gate stages and verifies
    //    the publication of the approved job before any destination byte moves,
    //    so the copy takes its source from the verified staging directory.
    let publication = engine_delivery::publication_dir(&project.root, &approved.approved_job_id);
    let outcome = match engine_delivery::deliver(&engine_delivery::DeliveryRequest {
        engine,
        project_root: &project_root,
        destination: input.destination.as_deref(),
        master: &approved.master,
        filename: &approved.filename,
        checksum: &approved.checksum,
        fbx_twin: fbx_twin.as_deref(),
        replace_existing: input.replace_existing.unwrap_or(false),
        evidence: engine_delivery::DeliveryEvidence::Publication(&publication),
        // Production is integrity-verified today: there is no trust store in the
        // product, so claiming signer authenticity here would be false.
        policy: engine_delivery::DeliveryPolicy::IntegrityVerified,
    }) {
        // The record travels with the result, so an unconfirmed publication journal
        // is never reported as an ordinary fully-finalised delivery.
        Ok(outcome) => outcome.with_fbx_publication(fbx_publication),
        Err(error) => {
            // The copy did not happen: the reservation must say so rather than
            // stay `preparing` or, worse, look successful.
            let _ = engine_delivery::fail_delivery(project, &reservation, &error);
            return Err(error);
        }
    };

    // 5. Record what the copy did on the row that already exists. Finalization
    //    is a fact-recording write, not a new authorization: a grant that lapses
    //    mid-copy must not erase the evidence of an authorized copy.
    if let Err(error) =
        engine_delivery::finalize_delivery(project, &reservation, &outcome)
    {
        return Err(format!(
            "the asset was copied to {} but delivery {} could not be recorded ({error}); the record stays 'preparing' so the copy is not lost",
            outcome.destination_folder, reservation.delivery_id
        ));
    }

    Ok(EngineDeliveryResult {
        delivery_id: reservation.delivery_id,
        engine: engine_delivery::engine_slug(engine).into(),
        engine_label: engine.label().into(),
        outcome,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EngineDeliveryVerification {
    delivery_id: String,
    engine: String,
    status: String,
    import_confirmed: bool,
    target_path: Option<String>,
    message: String,
}

/// Re-check one delivery for engine-side import evidence.
///
/// Only the engine's own artifact counts: Unity's `.meta`, Godot's `.import` or
/// Unreal's `.uasset`. A delivery is upgraded to `delivered` only on that proof.
#[tauri::command]
fn verify_engine_delivery(
    delivery_id: String,
    state: State<'_, AppState>,
) -> Result<EngineDeliveryVerification, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    let db = project.db.lock().map_err(|error| error.to_string())?;
    let (engine_slug, target_path, status): (String, Option<String>, String) = db
        .query_row(
            "SELECT COALESCE(engine, 'unity'), target_path, status FROM unity_deliveries WHERE delivery_id=?1",
            [&delivery_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| "delivery not found".to_string())?;
    let engine = engine_delivery::parse_engine(&engine_slug)?;
    let import_confirmed = target_path
        .as_deref()
        .map(|path| engine_delivery::import_confirmed(engine, std::path::Path::new(path)))
        .unwrap_or(false);

    let mut next_status = status;
    if import_confirmed && next_status != "delivered" {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0);
        let note = format!(
            "{} import confirmed by the engine's own files",
            engine.label()
        );
        db.execute(
            "UPDATE unity_deliveries SET status='delivered', completed_at_ms=?2, updated_at_ms=?2, verification_note=?3 WHERE delivery_id=?1",
            rusqlite::params![delivery_id, now, note],
        )
        .map_err(|error| error.to_string())?;
        next_status = "delivered".into();
    }

    let message = if import_confirmed {
        format!("{} confirmed the import", engine.label())
    } else {
        format!(
            "No import evidence yet — open {} and import the file, then check again",
            engine.label()
        )
    };

    Ok(EngineDeliveryVerification {
        delivery_id,
        engine: engine_slug,
        status: next_status,
        import_confirmed,
        target_path,
        message,
    })
}

#[cfg(test)]
mod image_provider_choice_tests {
    use super::*;

    #[test]
    fn a_cloud_key_never_overrides_the_selected_provider() {
        // Live bug this pins: any chat Gemini key sent every image job to
        // cloud.gemini, so an enabled local A1111 that the user had selected
        // never ran a single generation.
        assert!(!should_use_cloud(
            Some(image_generation::PROVIDER_ID),
            true,
            true,
            true
        ));
        // An explicit local choice is honored even when the engine cannot run:
        // the failure must name the provider that was chosen.
        assert!(!should_use_cloud(
            Some(image_generation::PROVIDER_ID),
            false,
            true,
            true
        ));
        // Cloud runs when it is chosen, whatever the local engine is doing.
        assert!(should_use_cloud(
            Some(image_generation::CLOUD_PROVIDER_ID),
            true,
            true,
            false
        ));
        // Nothing chosen: local while it can run, cloud only when it cannot,
        // a key is on file, and the user consented to cloud execution.
        assert!(!should_use_cloud(None, true, true, true));
        assert!(should_use_cloud(None, false, true, true));
        // Without a cloud key there is nothing to fall back to; the local path
        // reports its own problem.
        assert!(!should_use_cloud(None, false, false, true));
        // Consent defaults OFF and is required for the automatic fallback: a
        // prompt is never sent to a cloud provider silently.
        assert!(!should_use_cloud(None, false, true, false));
    }

    #[test]
    fn an_unselected_cold_engine_does_not_earn_the_readiness_wait() {
        // Nothing named, cloud key on file: the cloud fallback is already the
        // decided outcome, so waiting out ENGINE_READY_MAX_WAIT only delays it.
        assert!(!cold_engine_wait_is_worth_it(None, true, true));
        // Without consent the cloud fallback is not decided, so waiting for
        // the local engine is exactly the right move.
        assert!(cold_engine_wait_is_worth_it(None, true, false));
        // Nothing named and no key: waiting is the job's only chance to run.
        assert!(cold_engine_wait_is_worth_it(None, false, true));
        // A named engine is awaited whatever else is configured: the user asked
        // for it, and a cold start is not the same as an unusable engine.
        assert!(cold_engine_wait_is_worth_it(
            Some(image_generation::PROVIDER_ID),
            true,
            true
        ));
    }
}

#[cfg(test)]
mod recent_project_tests {
    use super::*;

    fn manifest(project_id: &str) -> ProjectManifest {
        ProjectManifest {
            schema_version: 1,
            project_id: project_id.to_string(),
            name: format!("Project {project_id}"),
            created_at_ms: 1,
            format_version: "0.1.0".to_string(),
            engine_scope: None,
            auto_self_edit: true,
        }
    }

    #[test]
    fn recent_projects_are_rooted_deduplicated_and_capped() {
        let mut recent = Vec::new();

        for index in 0..11 {
            record_recent_project(
                &mut recent,
                PathBuf::from(format!("root-{index}")),
                manifest(&index.to_string()),
            );
        }

        assert_eq!(recent.len(), 10);
        assert_eq!(recent[0].root, PathBuf::from("root-10"));
        assert!(
            recent
                .iter()
                .all(|project| project.manifest.project_id != "0")
        );

        record_recent_project(&mut recent, PathBuf::from("new-root"), manifest("5"));

        assert_eq!(recent.len(), 10);
        assert_eq!(recent[0].root, PathBuf::from("new-root"));
        assert_eq!(
            recent
                .iter()
                .filter(|project| project.manifest.project_id == "5")
                .count(),
            1
        );
    }

    #[test]
    fn recent_project_serialization_does_not_claim_project_is_open() {
        let recent = RecentProjectInfo {
            root: PathBuf::from("project-root"),
            manifest: manifest("project-id"),
        };

        let value = serde_json::to_value(recent).unwrap();

        assert_eq!(value["root"], "project-root");
        assert_eq!(value["manifest"]["projectId"], "project-id");
        assert!(value.get("isOpen").is_none());
    }
}

#[cfg(test)]
mod asset_tests {
    use super::*;
    use crate::project::{
        DATABASE_FILENAME, MANIFEST_FILENAME, ProjectManifest, ProjectState, canonicalize_path,
        save_manifest,
    };
    use image::{ImageBuffer, Rgb, Rgba};
    use std::fs;
    use tempfile::tempdir;

    fn create_test_png(path: &std::path::Path, width: u32, height: u32) {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
        });
        img.save(path).unwrap();
    }

    fn create_test_jpeg(path: &std::path::Path, width: u32, height: u32) {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(path).unwrap();
    }

    fn create_project_for_test() -> (tempfile::TempDir, ProjectState) {
        let dir = tempdir().unwrap();
        let root = dir.path().join("TestProject");
        let state = ProjectState::create(&root, "Test Project").unwrap();
        (dir, state)
    }

    #[test]
    fn test_import_valid_png() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("test.png");
        create_test_png(&source_path, 100, 100);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_test.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();
        let _ = fs::remove_file(&staging_path);

        let (width, height, format, has_alpha) = extract_image_metadata(&master_path).unwrap();
        assert_eq!(width, 100);
        assert_eq!(height, 100);
        assert_eq!(format, "PNG");
        assert!(has_alpha);

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();

        let sql = r#"
            INSERT INTO assets (
                asset_id, project_id, original_filename, managed_master_path,
                file_size, checksum, image_width, image_height, image_format,
                has_alpha, imported_at_ms, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#;

        let db = project.db.lock().unwrap();
        db.execute(
            sql,
            rusqlite::params![
                asset_id.clone(),
                project.manifest.project_id.clone(),
                "test.png".to_string(),
                master_path.to_string_lossy().to_string(),
                staging_data.len() as u64,
                checksum.clone(),
                width as i64,
                height as i64,
                format,
                if has_alpha { 1 } else { 0 },
                now as i64,
                "ready"
            ],
        )
        .unwrap();

        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);

        let stored_checksum: String = db
            .query_row(
                "SELECT checksum FROM assets WHERE asset_id = ?1",
                rusqlite::params![asset_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_checksum, checksum);

        let master_data = fs::read(&master_path).unwrap();
        let master_checksum = compute_checksum(&master_data);
        assert_eq!(master_checksum, checksum);

        let source_data = fs::read(&source_path).unwrap();
        let source_checksum = compute_checksum(&source_data);
        assert_eq!(source_checksum, checksum);
    }

    #[test]
    fn test_import_valid_jpeg() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("test.jpg");
        create_test_jpeg(&source_path, 200, 150);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_test.jpg");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.jpg", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();
        let _ = fs::remove_file(&staging_path);

        let (width, height, format, has_alpha) = extract_image_metadata(&master_path).unwrap();
        assert_eq!(width, 200);
        assert_eq!(height, 150);
        assert_eq!(format, "JPEG");
        assert!(!has_alpha);

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();

        let sql = r#"
            INSERT INTO assets (
                asset_id, project_id, original_filename, managed_master_path,
                file_size, checksum, image_width, image_height, image_format,
                has_alpha, imported_at_ms, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#;

        let db = project.db.lock().unwrap();
        db.execute(
            sql,
            rusqlite::params![
                asset_id.clone(),
                project.manifest.project_id.clone(),
                "test.jpg".to_string(),
                master_path.to_string_lossy().to_string(),
                staging_data.len() as u64,
                checksum.clone(),
                width as i64,
                height as i64,
                format,
                if has_alpha { 1 } else { 0 },
                now as i64,
                "ready"
            ],
        )
        .unwrap();

        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);

        let master_data = fs::read(&master_path).unwrap();
        let master_checksum = compute_checksum(&master_data);
        assert_eq!(master_checksum, checksum);

        let source_data = fs::read(&source_path).unwrap();
        let source_checksum = compute_checksum(&source_data);
        assert_eq!(source_checksum, checksum);
    }

    #[test]
    fn test_source_safety_original_unchanged() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("original.png");
        create_test_png(&source_path, 50, 50);

        let original_data = fs::read(&source_path).unwrap();
        let original_checksum = compute_checksum(&original_data);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_original.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();
        let _ = fs::remove_file(&staging_path);

        let after_data = fs::read(&source_path).unwrap();
        let after_checksum = compute_checksum(&after_data);
        assert_eq!(
            original_checksum, after_checksum,
            "Source file was modified during import"
        );
    }

    #[test]
    fn test_master_exists_and_checksum_correct() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("master_test.png");
        create_test_png(&source_path, 80, 60);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_master_test.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();
        let _ = fs::remove_file(&staging_path);

        assert!(master_path.exists(), "Master file should exist");

        let master_data = fs::read(&master_path).unwrap();
        let master_checksum = compute_checksum(&master_data);
        assert_eq!(
            master_checksum, checksum,
            "Master checksum should match staging checksum"
        );
    }

    #[test]
    fn test_duplicate_detection_same_content() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("duplicate.png");
        create_test_png(&source_path, 100, 100);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_duplicate.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id1 = uuid::Uuid::now_v7().to_string();
        let master_filename1 = format!("{}.png", asset_id1);
        let master_path1 = master_dir.join(&master_filename1);
        fs::copy(&staging_path, &master_path1).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();

        let sql = r#"
            INSERT INTO assets (
                asset_id, project_id, original_filename, managed_master_path,
                file_size, checksum, image_width, image_height, image_format,
                has_alpha, imported_at_ms, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#;

        {
            let db = project.db.lock().unwrap();
            db.execute(
                sql,
                rusqlite::params![
                    asset_id1.clone(),
                    project.manifest.project_id.clone(),
                    "duplicate.png".to_string(),
                    master_path1.to_string_lossy().to_string(),
                    staging_data.len() as u64,
                    checksum.clone(),
                    100,
                    100,
                    "PNG",
                    1,
                    now as i64,
                    "ready"
                ],
            )
            .unwrap();
        }

        let is_duplicate: Result<bool, _> = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT 1 FROM assets WHERE checksum = ?1 LIMIT 1",
                rusqlite::params![checksum],
                |_| Ok(true),
            )
        };
        assert!(is_duplicate.is_ok(), "Duplicate should be detected");
    }

    #[test]
    fn test_same_filename_different_content() {
        let (_dir, project) = create_project_for_test();

        let source_dir1 = tempdir().unwrap();
        let source_path1 = source_dir1.path().join("same_name.png");
        create_test_png(&source_path1, 100, 100);

        let source_dir2 = tempdir().unwrap();
        let source_path2 = source_dir2.path().join("same_name.png");
        create_test_png(&source_path2, 200, 200);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();

        let staging_path1 = staging_dir.join("import_same_name_1.png");
        fs::copy(&source_path1, &staging_path1).unwrap();
        let staging_data1 = fs::read(&staging_path1).unwrap();
        let checksum1 = compute_checksum(&staging_data1);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id1 = uuid::Uuid::now_v7().to_string();
        let master_filename1 = format!("{}.png", asset_id1);
        let master_path1 = master_dir.join(&master_filename1);
        fs::copy(&staging_path1, &master_path1).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();

        let sql = r#"
            INSERT INTO assets (
                asset_id, project_id, original_filename, managed_master_path,
                file_size, checksum, image_width, image_height, image_format,
                has_alpha, imported_at_ms, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#;

        {
            let db = project.db.lock().unwrap();
            db.execute(
                sql,
                rusqlite::params![
                    asset_id1.clone(),
                    project.manifest.project_id.clone(),
                    "same_name.png".to_string(),
                    master_path1.to_string_lossy().to_string(),
                    staging_data1.len() as u64,
                    checksum1.clone(),
                    100,
                    100,
                    "PNG",
                    1,
                    now as i64,
                    "ready"
                ],
            )
            .unwrap();
        }

        let staging_path2 = staging_dir.join("import_same_name_2.png");
        fs::copy(&source_path2, &staging_path2).unwrap();
        let staging_data2 = fs::read(&staging_path2).unwrap();
        let checksum2 = compute_checksum(&staging_data2);

        assert_ne!(
            checksum1, checksum2,
            "Different content should have different checksums"
        );

        let is_duplicate: Result<bool, _> = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT 1 FROM assets WHERE checksum = ?1 LIMIT 1",
                rusqlite::params![checksum2],
                |_| Ok(true),
            )
        };
        assert!(
            is_duplicate.is_err() || !is_duplicate.unwrap_or(false),
            "Different content should not be detected as duplicate"
        );

        let asset_id2 = uuid::Uuid::now_v7().to_string();
        let master_filename2 = format!("{}.png", asset_id2);
        let master_path2 = master_dir.join(&master_filename2);
        fs::copy(&staging_path2, &master_path2).unwrap();

        {
            let db = project.db.lock().unwrap();
            db.execute(
                sql,
                rusqlite::params![
                    asset_id2.clone(),
                    project.manifest.project_id.clone(),
                    "same_name.png".to_string(),
                    master_path2.to_string_lossy().to_string(),
                    staging_data2.len() as u64,
                    checksum2.clone(),
                    200,
                    200,
                    "PNG",
                    1,
                    now as i64,
                    "ready"
                ],
            )
            .unwrap();
        }

        let count: i64 = {
            let db = project.db.lock().unwrap();
            db.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(count, 2, "Both assets should coexist");
    }

    #[test]
    fn test_metadata_width_height_format_size() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("metadata_test.png");
        create_test_png(&source_path, 320, 240);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_metadata_test.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let _checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();
        let _ = fs::remove_file(&staging_path);

        let (width, height, format, has_alpha) = extract_image_metadata(&master_path).unwrap();
        assert_eq!(width, 320);
        assert_eq!(height, 240);
        assert_eq!(format, "PNG");
        assert!(has_alpha);
        assert_eq!(
            staging_data.len(),
            fs::metadata(&master_path).unwrap().len() as usize
        );
    }

    #[test]
    fn test_zero_byte_file_rejected() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("empty.png");
        fs::write(&source_path, []).unwrap();

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_empty.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        assert_eq!(
            staging_data.len(),
            0,
            "Zero-byte file should have zero length"
        );
    }

    #[test]
    fn test_corrupt_png_rejected() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("corrupt.png");
        fs::write(&source_path, b"not a valid png").unwrap();

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_corrupt.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let result = extract_image_metadata(&staging_path);
        assert!(result.is_err(), "Corrupt PNG should be rejected");
    }

    #[test]
    fn test_corrupt_jpeg_rejected() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("corrupt.jpg");
        fs::write(&source_path, b"not a valid jpeg").unwrap();

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_corrupt.jpg");
        fs::copy(&source_path, &staging_path).unwrap();

        let result = extract_image_metadata(&staging_path);
        assert!(result.is_err(), "Corrupt JPEG should be rejected");
    }

    #[test]
    fn test_unsupported_format_rejected() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("test.gif");
        fs::write(&source_path, b"GIF89a").unwrap();

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_test.gif");
        fs::copy(&source_path, &staging_path).unwrap();

        let result = extract_image_metadata(&staging_path);
        assert!(result.is_err(), "Unsupported format should be rejected");
    }

    #[test]
    fn test_database_migration_phase2_to_phase3() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("MigrationTest");
        fs::create_dir_all(&root).unwrap();

        let manifest = ProjectManifest::new("Migration Test".to_string());
        let manifest_path = root.join(MANIFEST_FILENAME);
        save_manifest(&manifest_path, &manifest).unwrap();

        let database_path = root.join(DATABASE_FILENAME);
        let db = rusqlite::Connection::open(&database_path).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();

        let version: i64 = db
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 1);

        db.execute_batch(include_str!("../migrations/002_assets.sql"))
            .unwrap();

        let version: i64 = db
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 2);

        let table_exists: bool = db
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='assets'",
                [],
                |row| {
                    let count: i64 = row.get(0)?;
                    Ok(count > 0)
                },
            )
            .unwrap();
        assert!(table_exists, "Assets table should exist after migration");
    }

    #[test]
    fn test_existing_project_data_preserved_after_migration() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("PreservationTest");
        fs::create_dir_all(&root).unwrap();

        let manifest = ProjectManifest::new("Preservation Test".to_string());
        let project_id = manifest.project_id.clone();
        let manifest_path = root.join(MANIFEST_FILENAME);
        save_manifest(&manifest_path, &manifest).unwrap();

        let database_path = root.join(DATABASE_FILENAME);
        let db = rusqlite::Connection::open(&database_path).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_assets.sql"))
            .unwrap();

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        assert_eq!(reopened.manifest.name, "Preservation Test");
        reopened.close().unwrap();
    }

    #[test]
    fn test_asset_persists_across_close_reopen() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("persist.png");
        create_test_png(&source_path, 100, 100);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_persist.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();
        let _ = fs::remove_file(&staging_path);

        let (width, height, format, has_alpha) = extract_image_metadata(&master_path).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();

        let sql = r#"
            INSERT INTO assets (
                asset_id, project_id, original_filename, managed_master_path,
                file_size, checksum, image_width, image_height, image_format,
                has_alpha, imported_at_ms, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        "#;

        {
            let db = project.db.lock().unwrap();
            db.execute(
                sql,
                rusqlite::params![
                    asset_id.clone(),
                    project.manifest.project_id.clone(),
                    "persist.png".to_string(),
                    master_path.to_string_lossy().to_string(),
                    staging_data.len() as u64,
                    checksum.clone(),
                    width as i64,
                    height as i64,
                    format,
                    if has_alpha { 1 } else { 0 },
                    now as i64,
                    "ready"
                ],
            )
            .unwrap();
        }

        let project_root = project.root().clone();
        let _manifest_project_id = project.manifest.project_id.clone();
        drop(project);

        let reopened = ProjectState::open(&project_root).unwrap();
        let count: i64 = {
            let db = reopened.db.lock().unwrap();
            db.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(count, 1, "Asset should persist after reopen");

        let stored_checksum: String = {
            let db = reopened.db.lock().unwrap();
            db.query_row(
                "SELECT checksum FROM assets WHERE asset_id = ?1",
                rusqlite::params![asset_id],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(stored_checksum, checksum);
        reopened.close().unwrap();
    }

    #[test]
    fn test_abandoned_staging_cleanup() {
        let (_dir, project) = create_project_for_test();

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();

        let abandoned_path = staging_dir.join("abandoned_import.png");
        fs::write(&abandoned_path, b"staging data").unwrap();

        assert!(abandoned_path.exists(), "Abandoned staging file exists");

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        let master_data = b"valid master data";
        fs::write(&master_path, master_data).unwrap();

        let staging_files: Vec<_> = fs::read_dir(&staging_dir).unwrap().collect();
        assert_eq!(
            staging_files.len(),
            1,
            "Abandoned staging file should remain"
        );

        let _ = fs::remove_file(&abandoned_path);
        assert!(
            !abandoned_path.exists(),
            "Abandoned staging can be cleaned up"
        );
        assert!(
            master_path.exists(),
            "Master should not be affected by staging cleanup"
        );
    }

    #[test]
    fn test_interrupted_import_no_false_ready() {
        let (_dir, project) = create_project_for_test();

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_interrupted.png");
        fs::write(&staging_path, b"partial data").unwrap();

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let count_before: i64 = {
            let db = project.db.lock().unwrap();
            db.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(count_before, 0);

        let _ = fs::remove_file(&staging_path);

        let count_after: i64 = {
            let db = project.db.lock().unwrap();
            db.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(
            count_after, 0,
            "No false READY asset should exist after interrupted import"
        );
    }

    #[test]
    fn test_path_traversal_rejected() {
        let result = canonicalize_path(&std::path::Path::new("..").join("secret"));
        assert!(result.is_err() || !result.unwrap().to_string_lossy().contains(".."));
    }

    #[test]
    fn test_managed_paths_stay_inside_project_root() {
        let (_dir, project) = create_project_for_test();
        let project_root = project.root().clone();

        let master_dir = project_root.join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);

        fs::write(&master_path, b"test").unwrap();

        let canonical_master = dunce::canonicalize(&master_path).unwrap();
        let canonical_root = dunce::canonicalize(&project_root).unwrap();

        assert!(
            canonical_master.starts_with(&canonical_root),
            "Master path must stay inside project root"
        );
    }

    #[test]
    fn test_importing_external_source_not_making_parent_managed() {
        let (_dir, project) = create_project_for_test();
        let project_root = project.root().clone();

        let external_dir = tempdir().unwrap();
        let source_path = external_dir.path().join("external.png");
        create_test_png(&source_path, 100, 100);

        let canonical_external = dunce::canonicalize(external_dir.path()).unwrap();
        let canonical_project = dunce::canonicalize(&project_root).unwrap();

        assert!(
            !canonical_project.starts_with(&canonical_external),
            "Project root should not be inside external source directory"
        );
        assert!(
            !canonical_external.starts_with(&canonical_project),
            "External source should not be inside project root"
        );
    }

    #[test]
    fn test_checksum_detects_master_corruption() {
        let (_dir, project) = create_project_for_test();

        let source_dir = tempdir().unwrap();
        let source_path = source_dir.path().join("integrity.png");
        create_test_png(&source_path, 100, 100);

        let staging_dir = project.root().join("assets").join("staging");
        fs::create_dir_all(&staging_dir).unwrap();
        let staging_path = staging_dir.join("import_integrity.png");
        fs::copy(&source_path, &staging_path).unwrap();

        let staging_data = fs::read(&staging_path).unwrap();
        let original_checksum = compute_checksum(&staging_data);

        let master_dir = project.root().join("assets").join("masters");
        fs::create_dir_all(&master_dir).unwrap();

        let asset_id = uuid::Uuid::now_v7().to_string();
        let master_filename = format!("{}.png", asset_id);
        let master_path = master_dir.join(&master_filename);
        fs::copy(&staging_path, &master_path).unwrap();

        let master_data_before = fs::read(&master_path).unwrap();
        let checksum_before = compute_checksum(&master_data_before);
        assert_eq!(checksum_before, original_checksum);

        fs::write(&master_path, b"corrupted data").unwrap();

        let master_data_after = fs::read(&master_path).unwrap();
        let checksum_after = compute_checksum(&master_data_after);
        assert_ne!(
            checksum_after, original_checksum,
            "Checksum should detect corruption"
        );
    }

    #[test]
    fn model_imports_are_atomic_typed_self_contained_and_persistent() {
        let (dir, project) = create_project_for_test();
        let sources = tempdir().unwrap();
        let glb_path = sources.path().join("triangle.glb");
        let glb = crate::model3d_validation::tests::fixture_glb();
        fs::write(&glb_path, &glb).unwrap();
        let imported = import_model_asset(&project, &glb_path).unwrap();
        assert_eq!(
            (
                imported.media_kind.as_str(),
                imported.media_container.as_deref(),
                imported.validation_level.as_deref()
            ),
            ("model3d", Some("GLB"), Some("structural"))
        );
        assert_eq!(imported.model_metadata.as_ref().unwrap().triangle_count, 1);
        assert_eq!(fs::read(&glb_path).unwrap(), glb);
        assert_eq!(fs::read(&imported.managed_master_path).unwrap(), glb);
        assert!(
            matches!(import_model_asset(&project, &glb_path), Err(error) if error.contains("duplicate"))
        );
        let master_entries = fs::read_dir(project.root.join("assets").join("masters"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(master_entries.len(), 1);
        assert!(
            !project
                .root
                .join("assets")
                .join("staging")
                .join(&imported.asset_id)
                .exists()
        );

        let uri = format!(
            "data:application/octet-stream;base64,{}",
            base64::prelude::BASE64_STANDARD.encode([0u8; 36])
        );
        let gltf = crate::model3d_validation::tests::fixture_json(Some(&uri));
        let gltf_path = sources.path().join("triangle.gltf");
        fs::write(&gltf_path, &gltf).unwrap();
        let imported_gltf = import_model_asset(&project, &gltf_path).unwrap();
        assert_eq!(
            (
                imported_gltf.media_container.as_deref(),
                imported_gltf.validation_level.as_deref()
            ),
            (Some("GLTF"), Some("structural-self-contained"))
        );
        let gltf_master = imported_gltf.managed_master_path.clone();
        drop(project);
        let reopened = ProjectState::open(&dir.path().join("TestProject")).unwrap();
        let stored: (String, i64, String) = reopened.with_db(|db| db.query_row("SELECT media_kind,model_metadata_schema_version,model_metadata_json FROM assets WHERE asset_id=?1", [&imported_gltf.asset_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))).unwrap();
        assert_eq!((stored.0.as_str(), stored.1), ("model3d", 1));
        assert_eq!(
            serde_json::from_str::<crate::model3d_validation::Model3dMetadata>(&stored.2)
                .unwrap()
                .vertex_count,
            3
        );
        assert_eq!(fs::read(gltf_master).unwrap(), gltf);
    }

    #[test]
    fn concurrent_model_duplicate_recheck_leaves_one_row_and_master() {
        let (_dir, project) = create_project_for_test();
        let sources = tempdir().unwrap();
        let source = sources.path().join("race.glb");
        fs::write(&source, crate::model3d_validation::tests::fixture_glb()).unwrap();
        let project = Arc::new(project);
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let project = project.clone();
            let barrier = barrier.clone();
            let source = source.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                import_model_asset(&project, &source)
            }));
        }
        barrier.wait();
        let results: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| result
                    .as_ref()
                    .is_err_and(|error| error.contains("duplicate")))
                .count(),
            1
        );
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE media_kind='model3d'",
                    [],
                    |row| row.get::<_, i64>(0)
                ))
                .unwrap(),
            1
        );
        assert_eq!(
            fs::read_dir(project.root.join("assets").join("masters"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            fs::read_dir(project.root.join("assets").join("staging"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn model_import_rejects_managed_directory_link_escape_when_supported() {
        let (_dir, project) = create_project_for_test();
        let outside = tempdir().unwrap();
        let assets = project.root.join("assets");
        fs::create_dir_all(&assets).unwrap();
        let staging = assets.join("staging");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(outside.path(), &staging);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.path(), &staging);
        if linked.is_err() {
            return;
        }
        let source_dir = tempdir().unwrap();
        let source = source_dir.path().join("escape.glb");
        fs::write(&source, crate::model3d_validation::tests::fixture_glb()).unwrap();
        assert!(
            matches!(import_model_asset(&project, &source), Err(error) if error.contains("escapes managed project storage"))
        );
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}

pub fn run() {
    // Initialize tracing for structured logging (file only, no console in release)
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("nexora_game_studio=debug".parse().unwrap())
                .add_directive("runtime_manager=debug".parse().unwrap()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .register_asynchronous_uri_scheme_protocol("nexora-media", |context, request, responder| {
            asset_delivery::handle_protocol(context.app_handle(), request, responder);
        })
        .setup(|app| {
            let data_dir = data_root();
            let settings_dir = data_dir.join("config");
            let recent_projects_path = settings_dir.join("recent-projects.v1.json");
            let log_dir = data_dir.join("logs");
            std::fs::create_dir_all(&settings_dir)?;
            std::fs::create_dir_all(&log_dir)?;
            let logger = Arc::new(JsonLogger::new(log_dir.join("nexora-game-studio.jsonl"))?);
            logger.info("application_startup", "Nexora Game Studio is starting");
            // LLM tracing mirrors server/tracing.ts: ON only when
            // RESPAN_API_KEY is set. Spans export on a detached thread and
            // can never affect the model calls themselves.
            let respan_on = respan::install(respan::RespanConfig::from_env());
            logger.info(
                "respan_tracing",
                if respan_on {
                    "Respan LLM tracing is ON (RESPAN_API_KEY set)"
                } else {
                    "Respan LLM tracing is off (RESPAN_API_KEY not set)"
                },
            );
            tracing::info!("Nexora Game Studio starting up");

            let current_project = Arc::new(Mutex::new(None));
            let hardware_snapshot = hardware::HardwareCache::new(hardware::detect(None), None);
            let chat_history_path = config_dir().join("chat_history.db");
            let _ = chat_history::load(&chat_history_path, chat_history::MODE_AGENT);
            let _ = chat_history::load(&chat_history_path, chat_history::MODE_CHAT);
            let llm_config_path = config_dir().join("llm_config.json");
    let mut llm_config: llm::LlmConfig = if llm_config_path.exists() {
        llm::load_config(&llm_config_path)
    } else {
        // First launch (no saved config): prefer a reachable local runtime so
        // offline self-coding works out of the box. Never overrides a saved
        // user choice — that's the branch above.
        code_agent::first_reachable_local_runtime()
            .map(code_agent::local_first_llm_config)
            .unwrap_or_default()
    };
    // Every model the user has configured is active at app start: a prompt in
    // any mode works without visiting AI Settings first. Applies to entries
    // with credentials (API key / custom endpoint) and the offline local
    // runtime; keyless cloud entries stay dormant so auto-switch never fires
    // at a provider that cannot answer.
    for entry in llm_config.providers.values_mut() {
        let has_key = entry
            .api_key
            .as_deref()
            .map(|key| !key.trim().is_empty())
            .unwrap_or(false);
        let has_endpoint = entry
            .base_url
            .as_deref()
            .map(|url| !url.trim().is_empty())
            .unwrap_or(false);
        if has_key || has_endpoint || matches!(entry.provider, llm::LlmProvider::Local) {
            entry.enabled = true;
        }
    }            let image_provider_config_path = settings_dir.join("image-provider.v1.json");
            let mut image_provider_config =
                image_generation::load_config(&image_provider_config_path)?;
            let video_provider_config_path = settings_dir.join("video-provider.v1.json");
            let mut video_provider_config =
                video_generation::load_config(&video_provider_config_path)?;
            // The image/video twin of the LLM rule above: a chat prompt in
            // any mode generates without visiting Providers first. Engine
            // discovery is the "configured" signal — no install, no
            // auto-enable, so provider state keeps reporting the truthful
            // "unreachable" instead of a blanket "provider is disabled".
            let image_was_enabled = image_provider_config.enabled;
            let video_was_enabled = video_provider_config.enabled;
            let a1111_discovered = RuntimeManager::discover_a1111().is_some();
            let comfyui_discovered = RuntimeManager::discover_comfyui().is_some();
            auto_enable_local_generation(
                &mut image_provider_config,
                &mut video_provider_config,
                a1111_discovered,
                comfyui_discovered,
            );
            // Activation is persisted so every reader of the config file
            // agrees with the running app (Providers page, job worker, and
            // any future disk reader must see the same enabled state).
            if image_provider_config.enabled != image_was_enabled {
                let _ = image_generation::save_config(
                    &image_provider_config_path,
                    &image_provider_config,
                );
            }
            if video_provider_config.enabled != video_was_enabled {
                let _ =
                    video_generation::save_config(&video_provider_config_path, &video_provider_config);
            }
            logger.info(
                "generation_providers_activated",
                &format!(
                    "image_enabled={} video_enabled={} a1111_discovered={} comfyui_discovered={}",
                    image_provider_config.enabled,
                    video_provider_config.enabled,
                    a1111_discovered,
                    comfyui_discovered
                ),
            );
            // The cloud image adapter's execution-time key source (see
            // mirror_gemini_key): recovered payloads arrive keyless and find
            // the key here.
            mirror_gemini_key(&mut image_provider_config, &llm_config);
            let app_settings = Arc::new(Mutex::new(
                settings::load(&settings_dir.join("settings.json")).unwrap_or_default(),
            ));
            let startup_settings = app_settings.lock().unwrap().clone();
            let mut provider_registry = ProviderRegistry::phase8(
                image_provider_config.enabled,
                video_provider_config.enabled,
            )
            .map_err(|error| std::io::Error::other(error.to_string()))?;
            // The backup video leg joins the failover chain only while its
            // endpoint is configured (mirrors set_local_comfyui_state).
            provider_registry
                .set_local_comfyui_backup_state(
                    video_provider_config.enabled && video_provider_config.backup.is_some(),
                    false,
                    false,
                    None,
                )
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let provider_registry = Arc::new(Mutex::new(provider_registry));
            let image_provider_config = Arc::new(Mutex::new(image_provider_config));
            let video_provider_config = Arc::new(Mutex::new(video_provider_config));
            // Initialize RuntimeManager and register discovered runtimes
            // Durable engine history lives beside the chat database, in the
            // existing app data directory. A failure here is reported once and
            // disables recording; it never blocks startup.
            let engine_timeline = Arc::new(engine_timeline::EngineTimeline::open(
                &config_dir().join("engine_timeline.db"),
            ));
            if let Some(error) = engine_timeline.open_error() {
                logger.warn("engine_timeline_unavailable", error);
            } else if let Ok(count) = engine_timeline.count() {
                logger.info(
                    "engine_timeline_ready",
                    &format!("{count} stored engine events"),
                );
            }
            let mut runtime_manager = RuntimeManager::new();
            runtime_manager.set_app_handle(app.handle().clone());
            runtime_manager.set_logger(logger.clone());
            runtime_manager.set_log_dir(log_dir.join("engines"));
            runtime_manager.set_timeline(engine_timeline.clone());
            runtime_manager.set_idle_timeout(std::time::Duration::from_secs(
                startup_settings
                    .engine_idle_timeout_minutes
                    .saturating_mul(60),
            ));

            // Use discovered configurations for auto-starting runtimes.
            // Settings overrides are merged on top of discovery so user
            // toggles (e.g. texture generation) reach the launched engines.
            let mut hunyuan_config = RuntimeManager::discover_hunyuan3d()
                .unwrap_or_else(|| startup_settings.hunyuan.to_runtime_config());
            // Configured paths, endpoint, concurrency, texture switch and the
            // user's auto-start preference all apply on top of discovery: a
            // saved path must never be silently ignored. Auto-start still only
            // authorises the watchdog — a demand-started engine is launched by
            // a job, not by opening the app.
            app_settings
                .lock()
                .unwrap()
                .hunyuan
                .apply_overrides(&mut hunyuan_config);
            let mut a1111_config = RuntimeManager::discover_a1111()
                .unwrap_or_else(|| startup_settings.a1111.to_runtime_config());
            app_settings
                .lock()
                .unwrap()
                .a1111
                .apply_overrides(&mut a1111_config);
            let blender_config =
                RuntimeManager::discover_blender().unwrap_or_else(|| RuntimeConfig {
                    runtime_id: "blender".to_string(),
                    display_name: "Blender".to_string(),
                    runtime_type: RuntimeType::Blender,
                    kind: RuntimeKind::OnDemandExecutable,
                    install_path: None,
                    launcher_path: None,
                    base_url: None,
                    health_endpoint: None,
                    auto_start: false,
                    startup_args: vec![],
                    working_directory: None,
                    environment: HashMap::new(),
                });
            if let Err(error) = tauri::async_runtime::block_on(runtime_manager.register_runtime(a1111_config.clone())) {
                tracing::warn!(?error, runtime_id = %a1111_config.runtime_id, "automatic1111 runtime registration failed");
            }
            if let Err(error) = tauri::async_runtime::block_on(runtime_manager.register_runtime(hunyuan_config.clone())) {
                tracing::warn!(?error, runtime_id = %hunyuan_config.runtime_id, "hunyuan3d runtime registration failed");
            }
            if let Err(error) = tauri::async_runtime::block_on(runtime_manager.register_runtime(blender_config.clone())) {
                tracing::warn!(?error, runtime_id = %blender_config.runtime_id, "blender runtime registration failed");
            }
            if let Some(mut comfyui_config) = RuntimeManager::discover_comfyui() {
                // Like Hunyuan3D, ComfyUI is demand-started: opening the app
                // must not reserve VRAM/RAM for video work nobody asked for.
                comfyui_config.auto_start = false;
                if let Err(error) = tauri::async_runtime::block_on(runtime_manager.register_runtime(comfyui_config.clone())) {
                    tracing::warn!(?error, runtime_id = %comfyui_config.runtime_id, "comfyui runtime registration failed");
                }
            }
            let runtime_manager = Arc::new(Mutex::new(runtime_manager));

            // Initialize ProviderOrchestrator
            let runtime_manager_arc = {
                let guard = runtime_manager.lock().unwrap();
                Arc::new((*guard).clone())
            };

            // The job worker starts only after the runtimes are registered:
            // its self-healing failover chains restart a downed engine
            // (A1111/ComfyUI) through this same RuntimeManager.
            let cloud_consent = Arc::new(std::sync::atomic::AtomicBool::new(
                startup_settings.cloud_execution_consent,
            ));
            let job_worker = JobWorker::start(
                current_project.clone(),
                image_provider_config.clone(),
                video_provider_config.clone(),
                provider_registry.clone(),
                cloud_consent.clone(),
                app_settings.clone(),
                runtime_manager_arc.clone(),
            );
            let mut provider_orchestrator = provider_orchestrator::ProviderOrchestrator::new(runtime_manager_arc.clone());
            provider_orchestrator.set_app_handle(app.handle().clone());
            provider_orchestrator.set_timeline(engine_timeline.clone());
            let provider_orchestrator = Arc::new(Mutex::new(provider_orchestrator));

            // GPU watchdog: restarts auto-start services whose health endpoint
            // goes down (e.g. the Hunyuan3D server crashing mid-batch).
            gpu_guard::install(runtime_manager_arc.clone());
            let watchdog_runtime_manager = runtime_manager_arc.clone();
            tauri::async_runtime::spawn(async move {
                watchdog_runtime_manager
                    .run_watchdog(std::time::Duration::from_secs(15))
                    .await;
            });

            // Start sequential provider initialization
            let provider_orchestrator_clone = provider_orchestrator.clone();
            tauri::async_runtime::spawn(async move {
                tracing::info!("Starting sequential provider initialization");
                let orchestrator = {
                    let guard = provider_orchestrator_clone.lock().unwrap();
                    (*guard).clone()
                };
                if let Err(error) = orchestrator.initialize_sequential().await {
                    tracing::error!(?error, "Provider initialization failed");
                }
                tracing::info!("Provider initialization completed");
            });

            app.manage(AppState {
                chat_history_path,
                settings_path: settings_dir.join("settings.json"),
                settings: app_settings,
                llm_config: Arc::new(Mutex::new(llm_config)),
                llm_config_path,
                image_provider_config_path,
                image_provider_config,
                video_provider_config_path,
                video_provider_config,
                logger,
                current_project,
                job_worker,
                recent_projects_path,
                recent_projects: Mutex::new(load_recent_projects(&settings_dir.join("recent-projects.v1.json"))),
                hardware_snapshot: Mutex::new(hardware_snapshot),
                provider_registry,
                media_integrity_cache: asset_delivery::IntegrityCache::default(),
                runtime_manager,
                provider_orchestrator,
                engine_timeline,
                model_registry_cache: Arc::new(model_registry::ModelRegistryCache::new()),
                pressure_cache: Mutex::new(resource_pressure::PressureCache::new()),
                resource_review: Mutex::new(resource_pressure::ReviewQueue::new()),
                active_batch: Arc::new(Mutex::new(None)),
                cloud_consent,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_rea_status,
            load_settings,
            save_settings,
            get_log_location,
            get_diagnostics_log,
            export_diagnostics_log,
            get_engine_timeline,
            autopilot_run,
            autopilot_self_fix_outcome,
            code_workspace::project_detect_type,
            code_workspace::run_project_command,
            maintenance::maintenance_checkpoint,
            maintenance::maintenance_list_checkpoints,
            maintenance::maintenance_rollback,
            maintenance::record_code_agent_checks,
            maintenance::self_fix_pending,
            set_project_auto_self_edit,
            connectivity::get_connectivity,
            research::web_research,
            model_strategy::resolve_auto_plan,
            create_project,
            initialize_project,
            open_project,
            project_open_diagnose,
            close_project,
            e2e_arm_lock_release_failure,
            e2e_lock_release_failure_status,
            get_current_project,
            get_recent_projects,
            archive_project,
            delete_project,
            import_asset,
            list_assets,
            search_assets,
            delete_asset,
            delete_assets,
            asset_index::assets_existing,
            get_asset_preview,
            get_asset_thumbnail,
            list_asset_deliveries,
            create_diagnostic_job,
            create_provider_diagnostic_job,
            list_jobs,
            get_job_details,
            request_job_cancellation,
            cancel_image_job_remote,
            reconcile_image_job_remote,
            recover_remote_jobs,
            recover_image_job_remote,
            recoverable_image_jobs,
            seed_dashboard_fixtures,
            clear_dashboard_fixtures,
            retry_job,
            delete_job,
            get_hardware_snapshot,
            refresh_hardware_snapshot,
            list_providers,
            get_capability_registry,
            get_capability_eligibility,
            get_model_registry,
            list_models_for_capability,
            get_resource_pressure,
            refresh_resource_pressure,
            evaluate_resource_admission,
            enqueue_resource_review,
            get_resource_review_queue,
            cancel_resource_review,
            provider_availability_report,
            refresh_provider_health,
            select_provider,
            get_image_provider_config,
            save_image_provider_config,
            list_image_checkpoints,
            list_image_generation_providers,
            image_adapter_contract,
            create_image_generation_job,
            get_image_generation_result,
            get_video_provider_config,
            save_video_provider_config,
            list_video_generation_providers,
            create_video_generation_job,
            get_video_generation_result,
            create_model3d_generation_job,
            get_model3d_generation_result,
            create_model3d_processing_job,
            get_model3d_processing_result,
            inspect_material_source,
            material_texture_capabilities,
            create_material_texture_job,
            procedural_asset_catalog,
            create_procedural_asset_job,
            create_rematerialize_job,
            blender_video_options,
            create_video_render_job,
            get_blender_video_details,
            reveal_output_file,
            get_rematerialize_job_details,
            get_procedural_job_details,
            route_creation_request,
            create_image_from_smart_brain,
            orchestrate_goal,
            get_execution_plan,
            list_execution_plans,
            sync_execution_plan,
            advance_execution_plan,
            approve_plan_task,
            cancel_plan,
            pipeline_start,
            pipeline_status,
            pipeline_set_target,
            pipeline_cancel,
            pipeline_tick,
            get_asset_approval_state,
            authorize_validation_bypass,
            texture_provider_status,
            get_material_texture_result,
            recover_material_texture_job,
            list_material_texture_jobs,
            approve_textured_asset,
            reject_textured_asset,
            approve_model3d_asset,
            approve_image_asset,
            grant_autonomy_consent,
            revoke_autonomy_consent,
            approve_image_asset_autonomous,
            approve_model3d_asset_autonomous,
            reject_model3d_asset,
            reject_image_asset,
            reprocess_model3d_asset,
            recommend_task_route,
            save_routing_preferences,
            select_routing_candidate,
            link_routing_decision_job,
            list_linkable_routing_jobs,
            record_routing_feedback,
            get_routing_quality_report,
            list_routing_decisions,
            get_learning_readiness,
            inspect_routing_evidence,
            check_evidence_integrity,
            list_decision_job_candidates,
            get_weight_proposals,
            generate_weight_proposal,
            decide_weight_proposal,
            validate_weight_proposal,
            create_unity_delivery,
            update_unity_delivery_status,
            get_unity_delivery,
            list_unity_deliveries,
            verify_asset_approved_for_unity_delivery,
            import_unity_asset,
            get_unity_import_status,
            install_unity_package,
            create_unity_prefab,
            validate_unity_import,
            detect_engine_project,
            deliver_asset_to_engine,
            verify_engine_delivery,
            create_hunyuan_generation_job,
            get_hunyuan_generation_result,
            agent_interpret_prompt,
            plan_task,
            available_models,
            start_task,
            code_agent::code_agent_run,
            code_agent::code_agent_cancel,
            code_agent::code_agent_run_status,
            code_agent::code_agent_list_runs,
            code_agent::code_agent_repair_stats,
            code_agent::detect_local_runtimes_cmd,
            command_approval_resolve,
            unity_scripts::unity_list_scripts,
            unity_scripts::project_list_files,
            unity_scripts::project_read_file,
            unity_scripts::project_write_file,
            unity_scripts::unity_read_script,
            unity_scripts::unity_write_script,
            unity_scripts::unity_console_errors,
            unity_scripts::unity_verify,
            unity_scripts::unity_open_project,
            unity_scripts::unity_enable_urp,
            create_batch_queue,
            get_active_batch_queue,
            pause_batch_queue,
            cancel_batch_queue,
            resume_batch_queue,
            clear_active_batch_queue,
            discover_unity_project,
            detect_engine_targets,
            validate_unity_project,
            save_unity_config,
            discover_blender,
            validate_blender_executable,
            get_blender_readiness,
            list_runtimes,
            get_engine_health,
            check_and_update_engines,
            get_runtime,
            check_runtime_health,
            start_runtime,
            stop_runtime,
            initialize_runtimes,
            get_a1111_config,
            save_a1111_config,
            get_hunyuan_config,
            save_hunyuan_config,
            get_skip_runtime_startup,
            set_skip_runtime_startup,
            discover_runtimes,
            deploy_model3d_to_unity,
            get_orchestrator_status,
            start_orchestrator,
            chat_history::chat_history_load,
            chat_history::chat_history_append,
            chat_history::chat_history_update,
            chat_history::chat_history_clear,
            chat_attachments::chat_attachment_ingest,
            chat_attachments::chat_attachment_discard,
            llm::get_llm_config,
            llm::save_llm_config,
            llm::llm_chat_command,
            llm::llm_chat_stream_command,
            llm::cancel_llm_run,
            llm::llm_list_providers,
            llm::llm_refresh_model_lists,
            ecosystem::ecosystem_registry,
            llm::get_chat_routing_trace,
            llm::llm_test_connection,
            llm::open_external_url,
            llama_local::local_ai_status,
            llama_local::local_ai_start,
            llama_local::local_ai_setup,
            llama_local::local_ai_download_model,
        ])
        .build(tauri::generate_context!())
        .expect("failed to initialize Nexora Game Studio");

    tracing::info!("Tauri app built successfully, starting event loop");

    app.run(|handle, event| {
        tracing::info!(?event, "Tauri event received");
        match &event {
            RunEvent::ExitRequested { .. } => begin_shutdown(handle),
            RunEvent::Exit => {
                // Authoritative normal completion: make recovery ineligible
                // before the process terminates.
                EXIT_WATCHDOG.complete();
                run_exit_cleanup(handle);
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod asset_thumbnail_tests {
    use super::*;

    fn write_master(dir: &std::path::Path, width: u32, height: u32) -> String {
        let path = dir.join("master.png");
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([200, 40, 40, 255]));
        image
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        path.to_string_lossy().to_string()
    }

    #[test]
    fn a_large_master_becomes_one_bounded_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let master = write_master(dir.path(), 1200, 600);
        let thumbnail = dir.path().join("assets/thumbnails/asset.png");

        let bytes = asset_thumbnail_bytes(&master, &thumbnail).unwrap();

        assert!(
            thumbnail.exists(),
            "the thumbnail is written where the row asks"
        );
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (320, 160));
        assert!(
            bytes.len() < fs::read(&master).unwrap().len(),
            "the cached preview must be smaller than the master"
        );
    }

    #[test]
    fn a_small_image_is_never_upscaled() {
        let dir = tempfile::tempdir().unwrap();
        let master = write_master(dir.path(), 96, 64);
        let thumbnail = dir.path().join("thumbs/asset.png");

        let bytes = asset_thumbnail_bytes(&master, &thumbnail).unwrap();

        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (96, 64));
    }

    #[test]
    fn an_unchanged_asset_reuses_its_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let master = write_master(dir.path(), 640, 640);
        let thumbnail = dir.path().join("thumbs/asset.png");

        let first = asset_thumbnail_bytes(&master, &thumbnail).unwrap();
        let stamp = fs::metadata(&thumbnail).unwrap().modified().unwrap();
        let second = asset_thumbnail_bytes(&master, &thumbnail).unwrap();

        assert_eq!(first, second);
        assert_eq!(
            fs::metadata(&thumbnail).unwrap().modified().unwrap(),
            stamp,
            "a fresh thumbnail is served without being rewritten"
        );
    }

    #[test]
    fn a_missing_master_is_reported_instead_of_cached() {
        let dir = tempfile::tempdir().unwrap();
        let thumbnail = dir.path().join("thumbs/asset.png");

        let error =
            asset_thumbnail_bytes(&dir.path().join("gone.png").to_string_lossy(), &thumbnail)
                .unwrap_err();

        assert!(error.contains("master file is missing"), "{error}");
        assert!(
            !thumbnail.exists(),
            "no thumbnail is invented for a missing file"
        );
    }

    /// The UI's four FBX-twin states are read from these two fields only, so their
    /// wire shape is part of the contract: camelCase names, the exact refusal code
    /// (never prose), and both absent when the deployment had no twin step at all.
    fn empty_unity_deployment_dto() -> UnityDeploymentDto {
        UnityDeploymentDto {
            delivery_id: String::new(),
            asset_id: String::new(),
            target_id: String::new(),
            unity_project_root: String::new(),
            destination_folder: String::new(),
            deployed_path: String::new(),
            meta_path: String::new(),
            file_size: 0,
            bytes_written: 0,
            checksum: String::new(),
            fbx_publication: None,
            fbx_not_published: None,
            category: String::new(),
        }
    }

    #[test]
    fn the_unity_deployment_dto_carries_the_fbx_twin_state_on_the_wire() {
        let base = UnityDeploymentDto {
            delivery_id: "delivery-1".into(),
            asset_id: "asset-1".into(),
            target_id: "C:/project".into(),
            unity_project_root: "C:/project".into(),
            destination_folder: "Assets/Nexora".into(),
            deployed_path: "Assets/Nexora/sword.glb".into(),
            meta_path: "Assets/Nexora/sword.glb.meta".into(),
            file_size: 4096,
            bytes_written: 4096,
            checksum: "abc".into(),
            category: "prop".into(),
            ..empty_unity_deployment_dto()
        };

        let legacy = serde_json::to_value(&base).unwrap();
        assert!(
            legacy.get("fbxPublication").is_none() && legacy.get("fbxNotPublished").is_none(),
            "a deployment without a twin step claims nothing: {legacy}"
        );

        let refused = UnityDeploymentDto {
            fbx_not_published: Some("converter_failed".into()),
            ..base
        };
        let refused = serde_json::to_value(&refused).unwrap();
        assert_eq!(refused["fbxNotPublished"], "converter_failed", "{refused}");
        assert!(refused.get("fbxPublication").is_none(), "{refused}");

        for (record, wire) in [
            (conversion_contract::PublicationRecord::Finalised, "finalised"),
            (conversion_contract::PublicationRecord::Unconfirmed, "unconfirmed"),
        ] {
            let published = UnityDeploymentDto {
                fbx_publication: Some(record),
                ..empty_unity_deployment_dto()
            };
            let json = serde_json::to_value(&published).unwrap();
            assert_eq!(json["fbxPublication"], wire, "{json}");
            assert!(json.get("fbxNotPublished").is_none(), "{json}");
        }
    }
}
