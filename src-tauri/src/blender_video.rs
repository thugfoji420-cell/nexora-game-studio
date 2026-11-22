//! Blender video pipeline.
//!
//! Motion is real Blender animation around an existing model; this build of
//! Blender has no FFmpeg output format, so frames are rendered as PNG and
//! encoded with the ffmpeg on PATH. A pass only completes when the final file is
//! a non-empty MP4 whose report matches the requested settings.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::blender_adapter::{self, BlenderProcessingConfig};
use crate::project::ProjectState;

pub const VIDEO_JOB_TYPE: &str = "blender.video";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoMode {
    Turntable,
    Orbit,
    Dolly,
    Flythrough,
    Static,
}

impl VideoMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Turntable => "Turntable (model rotates)",
            Self::Orbit => "Orbit (camera circles)",
            Self::Dolly => "Dolly (camera pushes in)",
            Self::Flythrough => "Flythrough (camera travels past)",
            Self::Static => "Static cinematic shot",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoPreset {
    Preview,
    Standard,
    High,
}

impl VideoPreset {
    /// Real render settings, not labels: dimensions and samples actually used.
    pub fn settings(self) -> (u32, u32, u32) {
        match self {
            Self::Preview => (320, 180, 8),
            Self::Standard => (640, 360, 16),
            Self::High => (1280, 720, 32),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "Preview 320×180",
            Self::Standard => "Standard 640×360",
            Self::High => "High 1280×720",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoSpec {
    pub schema_version: u32,
    pub source_asset_id: String,
    pub mode: VideoMode,
    pub preset: VideoPreset,
    pub duration_ms: u32,
    pub fps: u32,
}

impl VideoSpec {
    pub fn frames(&self) -> u32 {
        ((self.duration_ms as f32 / 1000.0) * self.fps as f32).round() as u32
    }
}

pub const MAX_DURATION_MS: u32 = 20_000;
pub const MAX_FRAMES: u32 = 300;

pub fn validate_spec(spec: &VideoSpec) -> Result<(), String> {
    if spec.schema_version != SCHEMA_VERSION {
        return Err("spec schemaVersion must be 1".into());
    }
    if spec.source_asset_id.trim().is_empty() {
        return Err("choose a 3D asset to animate".into());
    }
    if !(500..=MAX_DURATION_MS).contains(&spec.duration_ms) {
        return Err(format!("duration must be between 0.5 s and {} s", MAX_DURATION_MS / 1000));
    }
    if !(6..=30).contains(&spec.fps) {
        return Err("fps must be between 6 and 30".into());
    }
    let frames = spec.frames();
    if !(2..=MAX_FRAMES).contains(&frames) {
        return Err(format!("the render would produce {frames} frames; keep it at or below {MAX_FRAMES}"));
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum VideoError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("Blender is not available: {0}")]
    BlenderUnavailable(String),
    #[error("ffmpeg is required to encode the rendered frames and was not found")]
    EncoderMissing,
    #[error("the render failed: {0}")]
    RenderFailed(String),
    #[error("the render produced no usable video: {0}")]
    InvalidOutput(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl VideoError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "VIDEO_INVALID_INPUT",
            Self::BlenderUnavailable(_) => "VIDEO_BLENDER_UNAVAILABLE",
            Self::EncoderMissing => "VIDEO_ENCODER_MISSING",
            Self::RenderFailed(_) => "VIDEO_RENDER_FAILED",
            Self::InvalidOutput(_) => "VIDEO_INVALID_OUTPUT",
            Self::Database(_) => "VIDEO_DATABASE_ERROR",
            Self::Io(_) => "VIDEO_IO_ERROR",
            Self::Json(_) => "VIDEO_INVALID_SPEC",
        }
    }

    /// A failed render is local and free, so a retry cannot duplicate paid work.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::RenderFailed(_))
    }
}

pub fn resolve_script_path() -> Result<PathBuf, VideoError> {
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_video.py"),
        PathBuf::from("blender/nexora_video.py"),
        PathBuf::from("../src-tauri/blender/nexora_video.py"),
        PathBuf::from("../../src-tauri/blender/nexora_video.py"),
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
        let resource = parent.join("resources").join("blender").join("nexora_video.py");
        if resource.exists() {
            return Ok(resource);
        }
    }
    Err(VideoError::BlenderUnavailable(
        "nexora_video.py was not found beside the application".into(),
    ))
}

/// The ffmpeg this machine actually has, searched on PATH.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in ["ffmpeg.exe", "ffmpeg"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn source_path(project: &ProjectState, asset_id: &str) -> Result<PathBuf, VideoError> {
    let db = project.db.lock().unwrap();
    let (path, kind) = db
        .query_row(
            "SELECT managed_master_path, media_kind FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(|_| VideoError::InvalidInput("source asset not found".into()))?;
    if kind != "model3d" {
        return Err(VideoError::InvalidInput(
            "video creation animates a 3D model asset".into(),
        ));
    }
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err(VideoError::InvalidInput(
            "the source model file is missing from the project".into(),
        ));
    }
    Ok(path)
}

pub fn record_failure(project: &ProjectState, job_id: &str, error: &VideoError) {
    let db = project.db.lock().unwrap();
    let now = crate::material_texture::now_ms();
    let _ = db.execute(
        "UPDATE blender_video_jobs SET stage='failed', error_code=?2, error_message=?3, \
                updated_at_ms=?4 WHERE job_id=?1",
        rusqlite::params![job_id, error.code(), error.to_string(), now],
    );
}

fn stage(project: &ProjectState, job_id: &str, value: &str, progress: u32) {
    let db = project.db.lock().unwrap();
    let now = crate::material_texture::now_ms();
    let _ = db.execute(
        "UPDATE jobs SET progress=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, progress as i64, now],
    );
    let _ = db.execute(
        "UPDATE blender_video_jobs SET stage=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, value, now],
    );
}

/// Render one video and record its real statistics.
pub fn execute(project: &ProjectState, job_id: &str, spec: &VideoSpec) -> Result<(), VideoError> {
    validate_spec(spec).map_err(VideoError::InvalidInput)?;
    let source = source_path(project, &spec.source_asset_id)?;
    let ffmpeg = find_ffmpeg().ok_or(VideoError::EncoderMissing)?;
    let job = uuid::Uuid::parse_str(job_id)
        .map_err(|_| VideoError::InvalidInput("invalid job id".into()))?;
    let dir = project.root.join(".nexora").join("jobs").join(job.to_string()).join("video");
    let frames_dir = dir.join("frames");
    std::fs::create_dir_all(&frames_dir)?;
    let output = dir.join("scene.mp4");
    let report_path = dir.join("video_report.json");
    let log_path = dir.join("render.log");
    let spec_path = dir.join("spec.json");
    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&report_path);
    let (width, height, samples) = spec.preset.settings();
    std::fs::write(
        &spec_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "assetPath": source,
            "mode": match spec.mode {
                VideoMode::Turntable => "turntable",
                VideoMode::Orbit => "orbit",
                VideoMode::Dolly => "dolly",
                VideoMode::Flythrough => "flythrough",
                VideoMode::Static => "static",
            },
            "frames": spec.frames(),
            "fps": spec.fps,
            "width": width,
            "height": height,
            "samples": samples,
            "output": output,
            "framesDir": frames_dir,
            "ffmpegPath": ffmpeg,
        }))?,
    )?;

    stage(project, job_id, "rendering", 10);
    let config = BlenderProcessingConfig::default();
    let blender = blender_adapter::resolve_blender_executable(Some(&config.blender_executable))
        .map_err(|error| VideoError::BlenderUnavailable(error.to_string()))?;
    let script = resolve_script_path()?;
    let mut cmd = Command::new(&blender);
    cmd.arg("--background")
        .arg("--factory-startup")
        .arg("--python")
        .arg(&script)
        .arg("--")
        .arg("--spec")
        .arg(&spec_path)
        .arg("--report")
        .arg(&report_path)
        .arg("--log")
        .arg(&log_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    let deadline = std::time::Duration::from_secs(config.timeout_seconds.min(900));
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let report = std::fs::read_to_string(&report_path).unwrap_or_default();
                let detail = serde_json::from_str::<serde_json::Value>(&report)
                    .ok()
                    .and_then(|value| {
                        value["errors"]
                            .as_array()
                            .and_then(|errors| errors.first())
                            .and_then(|first| first.as_str())
                            .map(|text| text.to_string())
                    })
                    .unwrap_or_else(|| format!("Blender exited with {status:?}"));
                return Err(VideoError::RenderFailed(detail));
            }
            break;
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VideoError::RenderFailed("the render exceeded its deadline".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    stage(project, job_id, "validating_output", 85);

    let report: serde_json::Value = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    if report["status"].as_str() != Some("COMPLETED") {
        return Err(VideoError::RenderFailed(
            report["errors"]
                .as_array()
                .and_then(|errors| errors.first())
                .and_then(|value| value.as_str())
                .unwrap_or("the render did not report COMPLETED")
                .to_string(),
        ));
    }
    let bytes = std::fs::read(&output)?;
    if bytes.len() < 1024 || &bytes[4..8] != b"ftyp" {
        return Err(VideoError::InvalidOutput("the output is not a readable MP4".into()));
    }
    if report["width"].as_u64() != Some(width as u64)
        || report["height"].as_u64() != Some(height as u64)
        || report["fps"].as_u64() != Some(spec.fps as u64)
        || report["frames"].as_u64() != Some(spec.frames() as u64)
    {
        return Err(VideoError::InvalidOutput(
            "the rendered video does not match the requested settings".into(),
        ));
    }
    let now = crate::material_texture::now_ms();
    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE blender_video_jobs SET stage='completed', output_path=?2, report_path=?3, \
                    log_path=?4, frames=?5, fps=?6, width=?7, height=?8, bytes=?9, \
                    duration_ms=?10, updated_at_ms=?11 WHERE job_id=?1",
            rusqlite::params![
                job_id,
                output.to_string_lossy(),
                report_path.to_string_lossy(),
                log_path.to_string_lossy(),
                spec.frames() as i64,
                spec.fps as i64,
                width as i64,
                height as i64,
                bytes.len() as i64,
                spec.duration_ms as i64,
                now,
            ],
        )?;
        tx.commit()?;
    }
    stage(project, job_id, "completed", 100);
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoJobDetails {
    pub job_id: String,
    pub source_asset_id: String,
    pub mode: String,
    pub preset: String,
    pub stage: String,
    pub output_path: Option<String>,
    pub report_path: Option<String>,
    pub log_path: Option<String>,
    pub frames: Option<u64>,
    pub fps: Option<u64>,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub bytes: Option<u64>,
    pub duration_ms: Option<u64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

pub fn job_details(project: &ProjectState, job_id: &str) -> Option<VideoJobDetails> {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT source_asset_id, mode, preset, stage, output_path, report_path, log_path, frames, \
                fps, width, height, bytes, duration_ms, error_code, error_message \
         FROM blender_video_jobs WHERE job_id=?1",
        [job_id],
        |row| {
            Ok(VideoJobDetails {
                job_id: job_id.to_string(),
                source_asset_id: row.get(0)?,
                mode: row.get(1)?,
                preset: row.get(2)?,
                stage: row.get(3)?,
                output_path: row.get(4)?,
                report_path: row.get(5)?,
                log_path: row.get(6)?,
                frames: row.get::<_, Option<i64>>(7)?.map(|value| value as u64),
                fps: row.get::<_, Option<i64>>(8)?.map(|value| value as u64),
                width: row.get::<_, Option<i64>>(9)?.map(|value| value as u64),
                height: row.get::<_, Option<i64>>(10)?.map(|value| value as u64),
                bytes: row.get::<_, Option<i64>>(11)?.map(|value| value as u64),
                duration_ms: row.get::<_, Option<i64>>(12)?.map(|value| value as u64),
                error_code: row.get(13)?,
                error_message: row.get(14)?,
            })
        },
    )
    .ok()
}

pub fn presets() -> Vec<(VideoPreset, &'static str)> {
    [VideoPreset::Preview, VideoPreset::Standard, VideoPreset::High]
        .into_iter()
        .map(|preset| (preset, preset.label()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> VideoSpec {
        VideoSpec {
            schema_version: 1,
            source_asset_id: "asset-1".into(),
            mode: VideoMode::Turntable,
            preset: VideoPreset::Preview,
            duration_ms: 2000,
            fps: 12,
        }
    }

    #[test]
    fn a_safe_preview_spec_is_accepted() {
        assert!(validate_spec(&spec()).is_ok());
        assert_eq!(spec().frames(), 24);
    }

    #[test]
    fn refuses_durations_and_rates_outside_the_safe_render_window() {
        let mut invalid = spec();
        invalid.duration_ms = 100;
        assert!(validate_spec(&invalid).is_err());
        invalid.duration_ms = MAX_DURATION_MS + 1;
        assert!(validate_spec(&invalid).is_err());
        let mut invalid = spec();
        invalid.fps = 60;
        assert!(validate_spec(&invalid).is_err());
        let mut invalid = spec();
        invalid.fps = 0;
        assert!(validate_spec(&invalid).is_err());
    }

    #[test]
    fn refuses_a_render_with_too_many_frames() {
        let mut long = spec();
        long.duration_ms = 20_000;
        long.fps = 30;
        assert!(validate_spec(&long).is_err());
    }

    #[test]
    fn refuses_an_empty_source_or_wrong_schema() {
        let mut invalid = spec();
        invalid.source_asset_id = " ".into();
        assert!(validate_spec(&invalid).is_err());
        let mut invalid = spec();
        invalid.schema_version = 3;
        assert!(validate_spec(&invalid).is_err());
    }

    #[test]
    fn presets_are_real_render_settings() {
        assert_eq!(VideoPreset::Preview.settings(), (320, 180, 8));
        assert_eq!(VideoPreset::Standard.settings(), (640, 360, 16));
        assert_eq!(VideoPreset::High.settings(), (1280, 720, 32));
        assert_ne!(VideoPreset::Preview.settings(), VideoPreset::High.settings());
        assert_eq!(presets().len(), 3);
    }

    #[test]
    fn a_render_failure_is_the_only_retryable_video_error() {
        assert!(VideoError::RenderFailed("crash".into()).retryable());
        assert!(!VideoError::EncoderMissing.retryable());
        assert!(!VideoError::InvalidOutput("x".into()).retryable());
        assert_eq!(VideoError::EncoderMissing.code(), "VIDEO_ENCODER_MISSING");
    }

    #[test]
    fn every_mode_has_a_label() {
        for mode in [
            VideoMode::Turntable,
            VideoMode::Orbit,
            VideoMode::Dolly,
            VideoMode::Flythrough,
            VideoMode::Static,
        ] {
            assert!(!mode.label().is_empty());
        }
    }
}
