use crate::{blender::BlenderInfo, model3d_processing, project::ProjectState};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use thiserror::Error;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlenderProcessingConfig {
    pub blender_executable: PathBuf,
    pub script_path: PathBuf,
    pub timeout_seconds: u64,
}

pub fn resolve_blender_executable(
    configured: Option<&Path>,
) -> Result<PathBuf, BlenderAdapterError> {
    let info = crate::blender::find_and_validate_blender(configured);
    if let Some(path_str) = info.executable_path {
        let p = PathBuf::from(path_str);
        if p.exists() {
            return Ok(p);
        }
    }
    Err(BlenderAdapterError::NotFound(info.error.unwrap_or_else(
        || "Blender executable could not be found".into(),
    )))
}

pub fn resolve_script_path(configured: Option<&Path>) -> Result<PathBuf, BlenderAdapterError> {
    if let Some(p) = configured
        && p.is_absolute()
        && p.exists()
    {
        return Ok(p.to_path_buf());
    }
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_mesh_processor.py"),
        PathBuf::from("blender/nexora_mesh_processor.py"),
        PathBuf::from("../src-tauri/blender/nexora_mesh_processor.py"),
        PathBuf::from("../blender/nexora_mesh_processor.py"),
        PathBuf::from("../../src-tauri/blender/nexora_mesh_processor.py"),
        PathBuf::from("../../blender/nexora_mesh_processor.py"),
    ];
    if let Ok(current) = std::env::current_dir() {
        for candidate in &candidates {
            let full = current.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in &candidates {
            let full = parent.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
        // Installed layout: the script is bundled as a Tauri resource at
        // <exe_dir>/blender/nexora_mesh_processor.py. The relative
        // candidates above already cover "blender/nexora_mesh_processor.py"
        // under exe_dir, but try an explicit resources layout too.
        let resource = parent
            .join("resources")
            .join("blender")
            .join("nexora_mesh_processor.py");
        if resource.exists() {
            return Ok(resource);
        }
    }
    for candidate in &candidates {
        if candidate.exists() {
            return Ok(candidate.clone());
        }
    }
    Err(BlenderAdapterError::NotFound(
        "Blender script nexora_mesh_processor.py not found".into(),
    ))
}

impl Default for BlenderProcessingConfig {
    fn default() -> Self {
        let blender_executable = resolve_blender_executable(None).unwrap_or_else(|_| {
            PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 5.2\blender.exe")
        });
        let script_path = resolve_script_path(None)
            .unwrap_or_else(|_| PathBuf::from("src-tauri/blender/nexora_mesh_processor.py"));
        Self {
            blender_executable,
            script_path,
            timeout_seconds: 3600,
        }
    }
}

pub struct BlenderAdapter {
    config: BlenderProcessingConfig,
}

impl BlenderAdapter {
    pub fn new(mut config: BlenderProcessingConfig) -> Result<Self, BlenderAdapterError> {
        if !config.blender_executable.exists() {
            config.blender_executable = resolve_blender_executable(None)?;
        }
        if !config.script_path.exists() {
            config.script_path = resolve_script_path(Some(&config.script_path))?;
        }
        Ok(Self { config })
    }

    /// Runs `blender --version` and reports the resolved executable + version.
    /// Not part of the hot pipeline (the adapter only needs the executable to
    /// exist); kept for the diagnostics surface.
    #[allow(dead_code)]
    pub fn validate(&self) -> Result<BlenderInfo, BlenderAdapterError> {
        let mut cmd = Command::new(&self.config.blender_executable);
        cmd.arg("--version");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let output = cmd.output()?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let version = stdout
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .map(|s| s.to_string());

            Ok(BlenderInfo {
                installed: true,
                executable_path: Some(self.config.blender_executable.to_string_lossy().to_string()),
                version,
                valid: true,
                error: None,
            })
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Ok(BlenderInfo {
                installed: true,
                executable_path: Some(self.config.blender_executable.to_string_lossy().to_string()),
                version: None,
                valid: false,
                error: Some(format!("Blender exited with error: {}", stderr)),
            })
        }
    }

    pub fn process_model(
        &self,
        project: &ProjectState,
        job_id: &str,
        owner: &str,
        source_asset_path: &Path,
        profile: &str,
        quality: &str,
    ) -> Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError> {
        let job_id = Uuid::parse_str(job_id)
            .map_err(|_| BlenderAdapterError::ValidationFailed("invalid job UUID".into()))?;

        let job_output_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing");
        fs::create_dir_all(&job_output_dir)?;

        let input_path = if source_asset_path.is_absolute() {
            source_asset_path.to_path_buf()
        } else {
            project.root.join(source_asset_path)
        };

        if !input_path.exists() {
            return Err(BlenderAdapterError::ValidationFailed(format!(
                "Source asset not found: {}",
                input_path.display()
            )));
        }

        let report_path = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing")
            .join("processing_report.json");
        let log_path = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing")
            .join("processing.log");

        let script_path = resolve_script_path(Some(&self.config.script_path))?;

        eprintln!("Starting Blender processing for job {}", job_id);
        eprintln!("Input: {}", input_path.display());
        eprintln!("Output dir: {}", job_output_dir.display());
        eprintln!("Profile: {}, Quality: {}", profile, quality);

        let mut cmd = Command::new(&self.config.blender_executable);
        cmd.arg("--background")
            .arg("--python")
            .arg(&script_path)
            .arg("--")
            .arg("--input")
            .arg(&input_path)
            .arg("--output")
            .arg(&job_output_dir)
            .arg("--profile")
            .arg(profile)
            .arg("--quality")
            .arg(quality)
            .arg("--report")
            .arg(&*report_path.to_string_lossy())
            .arg("--log")
            .arg(&*log_path.to_string_lossy())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // Debug: persist the exact invocation next to the log so failures like
        // "the following arguments are required" can be diagnosed from disk.
        {
            let debug_path = job_output_dir.join("invocation.txt");
            let debug_line = format!(
                "exe={}\nscript={}\nargs={:?}\n",
                self.config.blender_executable.display(),
                script_path.display(),
                cmd,
            );
            let _ = fs::write(&debug_path, debug_line);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let _timeout = std::time::Duration::from_secs(self.config.timeout_seconds);
        let mut child = cmd.spawn()?;
        // Drain both pipes on their own threads: the wait below polls the child
        // instead of parking in `wait_with_output()`, so nothing else would read
        // them and a chatty pass could deadlock on a full pipe buffer.
        let stdout_reader = child.stdout.take().map(spawn_pipe_reader);
        let stderr_reader = child.stderr.take().map(spawn_pipe_reader);
        let start = std::time::Instant::now();
        let job_id_text = job_id.to_string();
        // A single Blender pass can be silent for half an hour; the autopilot
        // scan retires a job whose lease went stale, so the wait renews it.
        let exit_status = wait_with_lease_heartbeat(&mut child, LEASE_RENEW_INTERVAL, || {
            if let Err(error) = crate::jobs::heartbeat_job(project, &job_id_text, owner) {
                eprintln!("[blender] lease renewal failed for job {job_id_text}: {error}");
            }
        })?;
        let elapsed = start.elapsed();

        let stdout_bytes = join_pipe_reader(stdout_reader);
        let stderr_bytes = join_pipe_reader(stderr_reader);
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);

        eprintln!(
            "Blender processing completed in {:.2}s with status: {}",
            elapsed.as_secs_f32(),
            exit_status
        );
        if !stderr.is_empty() {
            eprintln!("Blender stderr: {}", stderr);
        }
        eprintln!("Blender stdout: {}", stdout);

        if !exit_status.success() {
            return Err(BlenderAdapterError::ExecutionFailed(format!(
                "Blender exited with code {:?}: {}",
                exit_status.code(),
                stderr
            )));
        }

        // Read the processing report
        let report_path = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing")
            .join("processing_report.json");
        let report_content = fs::read_to_string(&report_path)?;
        let report: serde_json::Value = serde_json::from_str(&report_content)?;

        // Build the result
        let status = report["final_status"].as_str().unwrap_or("UNKNOWN");
        let job_output_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing");
        let asset_ids = self.collect_output_assets(&job_output_dir)?;

        Ok(model3d_processing::Model3dProcessingResult {
            job_id: job_id.to_string(),
            status: status.to_string(),
            asset_ids,
            pbr_stats: report
                .get("stages")
                .and_then(|s| s.get("pbr_materials"))
                .and_then(|s| s.get("stats"))
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            processing_stage: report["stages"]
                .get("complete")
                .and_then(|v| v["status"].as_str())
                .map(|s| s.to_string()),
            progress: report["stages"]
                .get("optimize")
                .and_then(|v| v["progress"].as_u64())
                .map(|v| v as u32)
                .unwrap_or(100),
            output_master_path: self.find_output_file(&job_output_dir, "clean_master.glb"),
            lod0_path: self.find_output_file(&job_output_dir, "vehicle_lod0.glb"),
            lod1_path: self.find_output_file(&job_output_dir, "vehicle_lod1.glb"),
            lod2_path: self.find_output_file(&job_output_dir, "vehicle_lod2.glb"),
            vehicle_analysis_path: self.find_output_file(&job_output_dir, "vehicle_analysis.json"),
            material_status: report["material_status"].as_str().map(|s| s.to_string()),
            pre_analysis_report: report["stages"]
                .get("analyze")
                .and_then(|v| v.get("analysis"))
                .and_then(|v| {
                    serde_json::from_value::<model3d_processing::ProcessingReport>(v.clone()).ok()
                }),
            post_analysis_report: {
                let mut post_report = report["stages"]
                    .get("validate")
                    .and_then(|v| v.get("validation"))
                    .and_then(|v| {
                        serde_json::from_value::<model3d_processing::ProcessingReport>(v.clone())
                            .ok()
                    });
                // Merge category analysis into post report
                if let Some(cat_analysis) = report["stages"]
                    .get("category_analysis")
                    .and_then(|v| v.get("analysis"))
                    && let Some(ref mut pr) = post_report
                {
                    pr.category_detected = cat_analysis
                        .get("profile")
                        .or(cat_analysis.get("body_object"))
                        .or(cat_analysis.get("main_object"))
                        .or(cat_analysis.get("rig_status"))
                        .map(|v| v.as_str().unwrap_or("").to_string())
                        .unwrap_or_default();
                    pr.category_confidence = cat_analysis
                        .get("confidence")
                        .or(cat_analysis.get("humanoid_confidence"))
                        .or(cat_analysis.get("modular_score"))
                        .and_then(|v| v.as_f64())
                        .map(|v| v as f32)
                        .unwrap_or(0.0);
                    pr.category_needs_review = cat_analysis
                        .get("needs_review")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    pr.category_details = cat_analysis.clone();
                }
                post_report
            },
            error_code: None,
            error_message: if report["errors"]
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(true)
            {
                None
            } else {
                Some(
                    report["errors"][0]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_string(),
                )
            },
        })
    }

    fn collect_output_assets(&self, output_dir: &Path) -> Result<Vec<String>, BlenderAdapterError> {
        let mut assets = Vec::new();
        for entry in fs::read_dir(output_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map(|e| e == "glb").unwrap_or(false) {
                assets.push(path.to_string_lossy().to_string());
            }
        }
        Ok(assets)
    }

    fn find_output_file(&self, output_dir: &Path, filename: &str) -> Option<String> {
        let path = output_dir.join(filename);
        if path.exists() {
            Some(path.to_string_lossy().to_string())
        } else {
            None
        }
    }
}

#[derive(Debug, Error)]
pub enum BlenderAdapterError {
    #[error("Blender not found: {0}")]
    NotFound(String),
    #[error("Blender validation failed: {0}")]
    ValidationFailed(String),
    #[error("Blender execution failed: {0}")]
    ExecutionFailed(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("UTF-8 error: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
}

/// How often the Blender wait renews the job lease. The lease TTL is 15 minutes
/// (`jobs::LEASE_TTL_MS`), so a minute of grace per renewal is ample and cheap:
/// one UPDATE per minute while a pass runs.
const LEASE_RENEW_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// How often the wait loop looks at the child: short enough that a finished pass
/// is noticed at once, long enough to be a rounding error.
const CHILD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Wait for a child process while renewing the job's lease.
///
/// `wait_with_output()` cannot be used here: it blocks with no hook, so a silent
/// Blender pass outliving the lease TTL would look like a dead worker to the
/// autopilot scan and get retired mid-render. Callers own the pipes and drain
/// them on their own threads (see [`spawn_pipe_reader`]).
fn wait_with_lease_heartbeat<H>(
    child: &mut std::process::Child,
    renew_every: std::time::Duration,
    mut renew_lease: H,
) -> Result<std::process::ExitStatus, BlenderAdapterError>
where
    H: FnMut(),
{
    let mut last_renewal = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if last_renewal.elapsed() >= renew_every {
            renew_lease();
            last_renewal = std::time::Instant::now();
        }
        std::thread::sleep(CHILD_POLL_INTERVAL);
    }
}

/// Read one piped stream to EOF on its own thread, so the wait loop can poll the
/// child without leaving a full pipe buffer to block it.
fn spawn_pipe_reader(
    mut pipe: impl std::io::Read + Send + 'static,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = std::io::Read::read_to_end(&mut pipe, &mut bytes);
        bytes
    })
}

fn join_pipe_reader(reader: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

pub fn run_model3d_processing(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    payload: &crate::jobs::Model3dProcessingJobPayload,
) -> Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError> {
    let config = BlenderProcessingConfig::default();

    let adapter = BlenderAdapter::new(config)?;

    let source_asset_path = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT managed_master_path FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![payload.request.source_asset_id, project.manifest.project_id],
            |row| row.get::<_, String>(0),
        )
        .map_err(|_| BlenderAdapterError::ValidationFailed("source asset not found".into()))?
    };

    adapter.process_model(
        project,
        job_id,
        owner,
        &PathBuf::from(source_asset_path),
        &payload.request.profile,
        &payload.request.quality,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = BlenderProcessingConfig::default();
        assert!(
            config
                .blender_executable
                .to_string_lossy()
                .contains("Blender")
        );
    }

    /// A child that lives for roughly a second on every platform the app ships
    /// for, so the wait loop is exercised against a real process.
    fn sleeping_child() -> std::process::Child {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "ping -n 2 127.0.0.1 >NUL"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "sleep 1"]);
            command
        };
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn test child")
    }

    /// The wait loop is what keeps a live Blender pass from being retired as a
    /// dead worker: a pass that outlives several renewal windows must renew the
    /// lease every window, not once at the start and never again.
    #[test]
    fn a_long_pass_renews_the_lease_while_it_waits() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut child = sleeping_child();
        let renewals = Arc::new(AtomicUsize::new(0));
        let counter = renewals.clone();
        let status = wait_with_lease_heartbeat(
            &mut child,
            std::time::Duration::from_millis(80),
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        )
        .expect("wait must succeed");

        assert!(status.success(), "the child must have run to completion");
        let count = renewals.load(Ordering::SeqCst);
        assert!(
            count >= 2,
            "a wait longer than several renewal windows must heartbeat repeatedly, got {count}"
        );
    }

    fn epoch_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    /// A silent pass outliving the lease TTL must keep its job alive against the
    /// scan that would otherwise retire it. The previous test counts renewals on
    /// a dummy closure; this one renews a real row and asks the recovery scan
    /// what it makes of the result.
    #[test]
    fn a_long_silent_pass_keeps_its_job_lease_alive() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let stale_lease = epoch_ms() - crate::jobs::LEASE_TTL_MS - 60_000;
        project
            .with_db(|db| {
                for (job_id, updated_at) in [("live-pass", epoch_ms()), ("stale-pass", stale_lease)]
                {
                    db.execute(
                        "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,owner_token) VALUES (?1,'model3d.generate','running','{}',1,?2,?3,2,'blender')",
                        rusqlite::params![job_id, updated_at, updated_at],
                    )?;
                }
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap();

        // The child lives ~1 s, so a 100 ms window renews the lease many times
        // while the pass stays completely silent.
        let mut child = sleeping_child();
        let status =
            wait_with_lease_heartbeat(&mut child, std::time::Duration::from_millis(100), || {
                crate::jobs::heartbeat_job(&project, "live-pass", "blender")
                    .expect("the renewal must reach the job row");
            })
            .expect("wait must succeed");
        assert!(status.success(), "the child must have run to completion");

        // Renewed to the end of the pass, not once at the start.
        let last_renewal: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT updated_at_ms FROM jobs WHERE job_id='live-pass'",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        let age = epoch_ms() - last_renewal;
        assert!(
            age < 500,
            "a silent pass must keep renewing its lease; the last renewal was {age}ms ago"
        );

        // What the periodic scan sees: the unrenewed row is retired, the
        // renewed one is left to its still-running pass.
        assert_eq!(
            crate::jobs::recover_expired(&project).unwrap(),
            1,
            "only the job whose lease expired may be retired"
        );
        let live_status: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT status FROM jobs WHERE job_id='live-pass'",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(live_status, "running");
    }
}
