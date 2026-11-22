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
        let deadline = std::time::Duration::from_secs(self.config.timeout_seconds);
        let mut child = cmd.spawn()?;
        // Drain both pipes on their own threads: the wait below polls the child
        // instead of parking in `wait_with_output()`, so nothing else would read
        // them and a chatty pass could deadlock on a full pipe buffer.
        let stdout_reader = child.stdout.take().map(spawn_pipe_reader);
        let stderr_reader = child.stderr.take().map(spawn_pipe_reader);
        let start = std::time::Instant::now();
        let exit_status = wait_for_child(&mut child, deadline)?;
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
        let master_path = self.find_output_file(&job_output_dir, "clean_master.glb");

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
            output_master_path: master_path.clone(),
            // The processor's LOD0 *is* the cleaned master (`lod0: "master"` in
            // the report); reporting it as missing hid the highest-detail mesh.
            lod0_path: self
                .find_output_file(&job_output_dir, "vehicle_lod0.glb")
                .or_else(|| master_path.clone()),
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
    /// The pass outlived its deadline and was killed. Its own variant because
    /// it is recoverable: a retry may render fine, while a Blender error usually
    /// repeats.
    #[error("Blender pass exceeded its {0:?} deadline and was killed")]
    TimedOut(std::time::Duration),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("UTF-8 error: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
}

/// How often the wait loop looks at the child: short enough that a finished pass
/// is noticed at once, long enough to be a rounding error.
const CHILD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Wait for a child process to exit, polling it rather than parking in
/// `wait_with_output()`: callers own the pipes and drain them on their own
/// threads (see [`spawn_pipe_reader`]), so nothing here can block on a buffer.
///
/// Liveness is not this function's job. `jobs::run_claimed` renews the job's
/// lease every 5 s for as long as the body runs (`with_lease_keepalive`), so a
/// silent 30-minute pass keeps its job without a renewal here — and a second
/// renewal path would only hide a broken keeper.
fn wait_for_child(
    child: &mut std::process::Child,
    deadline: std::time::Duration,
) -> Result<std::process::ExitStatus, BlenderAdapterError> {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= deadline {
            // Nothing else can end this pass: the keeper renews the job's lease
            // for as long as the body runs, so a hung child would hold both its
            // lease and the single worker forever. Kill and reap it here.
            let _ = child.kill();
            let _ = child.wait();
            return Err(BlenderAdapterError::TimedOut(deadline));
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

// The run a test's Blender would have produced.
//
// A real Blender is not installed where the tests run, yet the worker's
// processing leg — persist, then its single `completed` transition — is exactly
// what a double write (the hunyuan leg's old bug) would break. Tests install the
// outcome their Blender would have returned; there is no production path into
// this slot (see [`stub_next_processing_run`]).
#[cfg(test)]
thread_local! {
    static STUBBED_RUN: std::cell::RefCell<
        Option<Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError>>,
    > = const { std::cell::RefCell::new(None) };
}

/// Install the result this thread's next Blender pass would return, in place of
/// spawning Blender. Test-only: it lets the worker's completion be exercised.
#[cfg(test)]
pub(crate) fn stub_next_processing_run(
    result: Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError>,
) {
    STUBBED_RUN.with(|slot| *slot.borrow_mut() = Some(result));
}

pub fn run_model3d_processing(
    project: &ProjectState,
    job_id: &str,
    payload: &crate::jobs::Model3dProcessingJobPayload,
    manual_executable: Option<&Path>,
) -> Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError> {
    #[cfg(test)]
    if let Some(result) = STUBBED_RUN.with(|slot| slot.borrow_mut().take()) {
        return result;
    }
    // Use the same executable the canonical dispatch check just validated.
    // Falling back to unrelated discovery here could run a different Blender
    // than admission approved, so an explicit manual path stays explicit.
    let config = match manual_executable {
        Some(path) => BlenderProcessingConfig {
            blender_executable: resolve_blender_executable(Some(path))?,
            script_path: resolve_script_path(None).unwrap_or_else(|_| {
                PathBuf::from("src-tauri/blender/nexora_mesh_processor.py")
            }),
            timeout_seconds: 3600,
        },
        None => BlenderProcessingConfig::default(),
    };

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
        &PathBuf::from(source_asset_path),
        &payload.request.profile,
        &payload.request.quality,
    )
}

#[derive(Clone, Debug)]
pub struct MaterialApplyOutcome {
    pub report: serde_json::Value,
    pub report_path: PathBuf,
    pub log_path: PathBuf,
    pub output_glb: PathBuf,
}

/// Locate the material-application script (bundled beside the mesh processor).
pub fn resolve_material_script_path(
    configured: Option<&Path>,
) -> Result<PathBuf, BlenderAdapterError> {
    if let Some(path) = configured
        && path.is_absolute()
        && path.exists()
    {
        return Ok(path.to_path_buf());
    }
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_material_apply.py"),
        PathBuf::from("blender/nexora_material_apply.py"),
        PathBuf::from("../src-tauri/blender/nexora_material_apply.py"),
        PathBuf::from("../blender/nexora_material_apply.py"),
        PathBuf::from("../../src-tauri/blender/nexora_material_apply.py"),
        PathBuf::from("../../blender/nexora_material_apply.py"),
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
        let resource = parent
            .join("resources")
            .join("blender")
            .join("nexora_material_apply.py");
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
        "nexora_material_apply.py was not found beside the application".into(),
    ))
}

/// The map files one material pass wires. Only `base_color` is mandatory; every
/// other map is wired only when the provider really produced it.
#[derive(Clone, Debug, Default)]
pub struct MaterialMapPaths {
    pub base_color: PathBuf,
    pub normal: Option<PathBuf>,
    pub roughness: Option<PathBuf>,
    pub metallic: Option<PathBuf>,
}

/// Apply one texture image to a model as a glTF-compatible PBR material.
///
/// Nothing is written over the source GLB: the pass reads it and writes a new
/// file under the job directory, which the material pipeline registers as its
/// own asset.
#[allow(clippy::too_many_arguments)]
pub fn apply_material_texture(
    project: &ProjectState,
    job_id: &str,
    source_path: &Path,
    texture_path: &Path,
    style: &str,
    resolution: u32,
    roughness: f32,
    metallic: f32,
    uv_mode: &str,
) -> Result<MaterialApplyOutcome, BlenderAdapterError> {
    let paths = MaterialMapPaths {
        base_color: texture_path.to_path_buf(),
        ..Default::default()
    };
    apply_material_maps(
        project, job_id, source_path, &paths, style, resolution, roughness, metallic, uv_mode,
    )
}

/// Apply a full map set (base colour plus whatever PBR maps exist) to a model.
/// Geometry is read-only: the script imports the GLB, wires materials and
/// exports a new file, and reports the mesh counts before and after.
#[allow(clippy::too_many_arguments)]
pub fn apply_material_maps(
    project: &ProjectState,
    job_id: &str,
    source_path: &Path,
    maps: &MaterialMapPaths,
    style: &str,
    resolution: u32,
    roughness: f32,
    metallic: f32,
    uv_mode: &str,
) -> Result<MaterialApplyOutcome, BlenderAdapterError> {
    let job_id = Uuid::parse_str(job_id)
        .map_err(|_| BlenderAdapterError::ValidationFailed("invalid job UUID".into()))?;
    let job_dir = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job_id.to_string())
        .join("material_texture");
    fs::create_dir_all(&job_dir)?;
    let output_glb = job_dir.join("textured_master.glb");
    let report_path = job_dir.join("material_report.json");
    let log_path = job_dir.join("material_apply.log");

    let config = BlenderProcessingConfig::default();
    let blender = resolve_blender_executable(Some(&config.blender_executable))?;
    let script = resolve_material_script_path(None)?;

    let mut cmd = Command::new(&blender);
    cmd.arg("--background")
        .arg("--python")
        .arg(&script)
        .arg("--")
        .arg("--input")
        .arg(source_path)
        .arg("--base-color")
        .arg(&maps.base_color)
        .arg("--output")
        .arg(&output_glb)
        .arg("--resolution")
        .arg(resolution.to_string())
        .arg("--style")
        .arg(style)
        .arg("--roughness")
        .arg(format!("{roughness:.3}"))
        .arg("--metallic")
        .arg(format!("{metallic:.3}"))
        .arg("--uv-mode")
        .arg(uv_mode)
        .arg("--report")
        .arg(&report_path)
        .arg("--log")
        .arg(&log_path);
    for (flag, path) in [
        ("--normal", maps.normal.as_ref()),
        ("--roughness-map", maps.roughness.as_ref()),
        ("--metallic-map", maps.metallic.as_ref()),
    ] {
        if let Some(path) = path {
            cmd.arg(flag).arg(path);
        }
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let deadline = std::time::Duration::from_secs(config.timeout_seconds);
    let mut child = cmd.spawn()?;
    let stdout_reader = child.stdout.take().map(spawn_pipe_reader);
    let stderr_reader = child.stderr.take().map(spawn_pipe_reader);
    let exit_status = wait_for_child(&mut child, deadline)?;
    let _stdout = join_pipe_reader(stdout_reader);
    let stderr = String::from_utf8_lossy(&join_pipe_reader(stderr_reader)).to_string();

    let report_text = fs::read_to_string(&report_path).unwrap_or_default();
    let report: serde_json::Value = serde_json::from_str(&report_text).unwrap_or_default();
    if !exit_status.success() || report["status"].as_str() != Some("COMPLETED") {
        let detail = report["errors"]
            .as_array()
            .and_then(|errors| errors.first())
            .and_then(|value| value.as_str())
            .map(|value| value.to_string())
            .unwrap_or_else(|| stderr.trim().to_string());
        return Err(BlenderAdapterError::ExecutionFailed(if detail.is_empty() {
            format!("Blender material pass failed with {exit_status:?}")
        } else {
            detail
        }));
    }
    if !output_glb.exists() || fs::metadata(&output_glb)?.len() == 0 {
        return Err(BlenderAdapterError::ValidationFailed(
            "the material pass reported success but produced no GLB".into(),
        ));
    }
    Ok(MaterialApplyOutcome {
        report,
        report_path,
        log_path,
        output_glb,
    })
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

    /// The wait still returns the child's real exit status: it replaced
    /// `wait_with_output()`, so a regression here would report a finished pass
    /// as a failure or return before the pass ended.
    #[test]
    fn a_pass_is_waited_for_until_its_child_exits() {
        let mut child = sleeping_child();
        let started = std::time::Instant::now();
        let status = wait_for_child(&mut child, std::time::Duration::from_secs(30))
            .expect("wait must succeed");
        assert!(status.success(), "the child must have run to completion");
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(500),
            "a wait must not return before its child exits"
        );
    }

    /// A wedged pass has to be ended here, because the job's lease is renewable
    /// for as long as the body runs: without this deadline the worker would wait
    /// on a dead child forever and the queue behind it would never move.
    /// A child that lives far longer than the deadline, so "returned at the
    /// deadline" and "returned when the child exited" are unmistakably
    /// different facts even on a loaded machine.
    fn long_running_child() -> std::process::Child {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            // ~5 s: ping sends one echo per second.
            command.args(["/C", "ping -n 6 127.0.0.1 >NUL"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "sleep 5"]);
            command
        };
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn test child")
    }

    #[test]
    fn a_pass_that_outlives_its_deadline_is_killed() {
        let deadline = std::time::Duration::from_millis(300);
        let mut child = long_running_child();
        let started = std::time::Instant::now();
        let error = wait_for_child(&mut child, deadline).expect_err("the pass must time out");
        let elapsed = started.elapsed();

        assert!(
            matches!(error, BlenderAdapterError::TimedOut(given) if given == deadline),
            "a deadline overrun must be reported as a timeout, got {error:?}"
        );
        // The child would run for ~5 s, so finishing well inside that window
        // proves the wait ended at its deadline rather than at the child's exit.
        // The bound is deliberately generous: a thread that sleeps 250 ms per
        // poll can be descheduled for seconds on a machine running the whole
        // suite, and the fact under test is "did not wait for the child", not
        // the scheduler's latency. The old 900 ms bound asserted the clock, not
        // the behaviour, and failed when the suite saturated the CPU.
        assert!(
            elapsed >= deadline && elapsed < std::time::Duration::from_millis(2_500),
            "the wait must end at its deadline, not when the child exits, took {elapsed:?}"
        );
        // Killed and reaped: no child left running, no zombie.
        assert!(
            child.try_wait().unwrap().is_some(),
            "the timed-out child must be reaped, not left running"
        );
    }

    /// The deadline is a policy value, not a wall-clock estimate: the error
    /// must report exactly the deadline the caller configured, and the child
    /// must be terminated and reaped immediately afterwards. This is separate
    /// from the timing bound above, so a slow machine can never hide a wrong
    /// deadline being used.
    #[test]
    fn the_configured_deadline_is_reported_and_its_child_is_terminated() {
        let deadline = std::time::Duration::from_millis(1);
        let mut child = long_running_child();
        let error = wait_for_child(&mut child, deadline).expect_err("a 1 ms deadline must time out");
        assert!(
            matches!(error, BlenderAdapterError::TimedOut(given) if given == deadline),
            "the reported deadline must be the configured one, got {error:?}"
        );
        // Reaped means the process handle observes an exit; a child left
        // running would return None here.
        assert!(
            child.try_wait().unwrap().is_some(),
            "a timed-out child must be terminated and reaped"
        );
        // Waiting again is not an error and does not hang: the handle is done.
        assert!(child.try_wait().is_ok());
    }
}
