use reqwest::{StatusCode, Url, blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    project::ProjectState,
    providers::{
        Classification, LicenseMetadata, ProviderFailure, ProviderFailureKind, ProviderManifest,
        recovery_hint, render_trail, valid_version,
    },
    video_validation::{self, VideoMetadata},
};

pub const PROVIDER_ID: &str = "local.comfyui";
/// The backup chain leg: the same stock Wan wire protocol against its own
/// endpoint. "A manifest alone does not put a provider in the chain" — it
/// also needs this id in `has_adapter` AND a configured endpoint
/// (`VideoProviderConfig::for_provider`).
pub const BACKUP_PROVIDER_ID: &str = "local.comfyui.backup";
pub const VIDEO_JOB_TYPE: &str = "video.generate";
pub const PROFILE_ID: &str = "stock.wan2.1.t2v.1.3b.lowvram.v1";
pub const DIFFUSION_MODEL: &str = "wan2.1_t2v_1.3B_fp16.safetensors";
pub const TEXT_ENCODER_MODEL: &str = "umt5_xxl_fp8_e4m3fn_scaled.safetensors";
pub const VAE_MODEL: &str = "wan_2.1_vae.safetensors";
const MODEL_SHIFT: f64 = 8.0;
const STEPS: u32 = 4;
const CFG: f64 = 6.0;
const SAMPLER: &str = "uni_pc";
const SCHEDULER: &str = "simple";
const DENOISE: f64 = 1.0;
const BATCH_SIZE: u32 = 1;
const TEXT_ENCODER_DEVICE: &str = "cpu";
const OUTPUT_FORMAT: &str = "mp4";
const OUTPUT_CODEC: &str = "h264";
const CONFIG_SCHEMA_VERSION: u32 = 1;
const REQUEST_SCHEMA_VERSION: u32 = 1;
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_VIDEO_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SOURCE_BYTES: u64 = 40 * 1024 * 1024;
const OUTPUT_NODE_ID: &str = "11";
const MAX_WORKLOAD: u64 = 832 * 480 * 25;
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Endpoint of an additional failover-chain leg that speaks the same stock
/// Wan wire protocol (`BACKUP_PROVIDER_ID`). Per-leg config plumbing: each
/// leg runs against its own endpoint — the image chain's shared-config gap
/// is closed here from the start.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoProviderEndpoint {
    pub base_url: String,
    pub timeout_seconds: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoProviderConfig {
    pub schema_version: u32,
    pub enabled: bool,
    pub provider_id: String,
    pub base_url: String,
    pub timeout_seconds: u64,
    /// The backup chain leg's endpoint. `None` keeps the chain
    /// single-command — the backup never joins without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<VideoProviderEndpoint>,
}

impl Default for VideoProviderConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            enabled: false,
            provider_id: PROVIDER_ID.into(),
            base_url: "http://127.0.0.1:8188".into(),
            timeout_seconds: 120,
            backup: None,
        }
    }
}

impl VideoProviderConfig {
    pub fn validate(&self) -> Result<Url, VideoError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION
            || !matches!(self.provider_id.as_str(), PROVIDER_ID | BACKUP_PROVIDER_ID)
        {
            return Err(VideoError::InvalidConfig(
                "unsupported schema or provider id".into(),
            ));
        }
        let primary = checked_endpoint(&self.base_url, self.timeout_seconds)?;
        if let Some(backup) = &self.backup {
            checked_endpoint(&backup.base_url, backup.timeout_seconds)?;
        }
        Ok(primary)
    }

    /// The per-leg config for `provider_id`: the primary endpoint for the
    /// main provider, the backup endpoint for the backup leg. `None` when
    /// the leg has no configured endpoint — such a leg cannot run and never
    /// joins the failover chain (the per-leg mirror of the adapter gate).
    pub fn for_provider(&self, provider_id: &str) -> Option<VideoProviderConfig> {
        match provider_id {
            PROVIDER_ID => Some(Self {
                backup: None,
                ..self.clone()
            }),
            BACKUP_PROVIDER_ID => self.backup.as_ref().map(|backup| VideoProviderConfig {
                schema_version: self.schema_version,
                enabled: self.enabled,
                provider_id: BACKUP_PROVIDER_ID.into(),
                base_url: backup.base_url.clone(),
                timeout_seconds: backup.timeout_seconds,
                backup: None,
            }),
            _ => None,
        }
    }
}

/// Loopback-HTTP endpoint rules shared by the primary and backup legs.
fn checked_endpoint(base_url: &str, timeout_seconds: u64) -> Result<Url, VideoError> {
    if !(1..=300).contains(&timeout_seconds) {
        return Err(VideoError::InvalidConfig(
            "timeoutSeconds must be 1..300".into(),
        ));
    }
    let url =
        Url::parse(base_url).map_err(|_| VideoError::InvalidConfig("baseUrl is invalid".into()))?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("127.0.0.1" | "::1" | "[::1]"))
        || url.port().is_none()
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(VideoError::InvalidConfig("baseUrl must be numeric loopback HTTP with an explicit port and no path, credentials, query, or fragment".into()));
    }
    Ok(url)
}

pub fn load_config(path: &Path) -> Result<VideoProviderConfig, VideoError> {
    if !path.exists() {
        let value = VideoProviderConfig::default();
        save_config(path, &value)?;
        return Ok(value);
    }
    let value: VideoProviderConfig = serde_json::from_slice(&fs::read(path)?)?;
    value.validate()?;
    Ok(value)
}

pub fn save_config(path: &Path, config: &VideoProviderConfig) -> Result<(), VideoError> {
    config.validate()?;
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| VideoError::InvalidConfig("config path has no parent".into()))?,
    )?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(config)?)?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(temporary, path)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoMode {
    TextToVideo,
    ImageToVideo,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoGenerationRequest {
    pub schema_version: u32,
    pub mode: VideoMode,
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub width: u32,
    pub height: u32,
    pub frame_count: u32,
    pub fps: u32,
    pub seed: Option<i64>,
    pub profile: String,
    pub source_asset_id: Option<String>,
}

impl VideoGenerationRequest {
    pub fn normalize(mut self) -> Result<Self, VideoError> {
        let source_shape = matches!(
            (&self.mode, &self.source_asset_id),
            (VideoMode::TextToVideo, None) | (VideoMode::ImageToVideo, Some(_))
        );
        if self.schema_version != REQUEST_SCHEMA_VERSION
            || self.profile != PROFILE_ID
            || !source_shape
            || !(1..=2000).contains(&self.prompt.chars().count())
            || self
                .negative_prompt
                .as_deref()
                .map(str::chars)
                .map(Iterator::count)
                .unwrap_or(0)
                > 2000
            || !(256..=832).contains(&self.width)
            || !(128..=480).contains(&self.height)
            || !self.width.is_multiple_of(16)
            || !self.height.is_multiple_of(16)
            || !(1..=81).contains(&self.frame_count)
            || !(self.frame_count - 1).is_multiple_of(4)
            || !(1..=24).contains(&self.fps)
            || u64::from(self.width) * u64::from(self.height) * u64::from(self.frame_count)
                > MAX_WORKLOAD
            || self.seed.is_some_and(|seed| seed < 0)
            || self.source_asset_id.as_deref().is_some_and(|id| {
                Uuid::parse_str(id)
                    .map(|uuid| uuid.to_string() != id)
                    .unwrap_or(true)
            })
        {
            return Err(VideoError::InvalidRequest(
                "request is outside video generation bounds".into(),
            ));
        }
        if self.seed.is_none() {
            let bytes = Uuid::now_v7().into_bytes();
            self.seed = Some(i64::from_be_bytes(bytes[..8].try_into().unwrap()) & i64::MAX);
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoJobPayload {
    pub provider_id: String,
    pub provider_version: String,
    pub provider_license: LicenseMetadata,
    pub request: VideoGenerationRequest,
}

impl VideoJobPayload {
    /// The same request as a command for `manifest`'s provider, run by the
    /// failover chain when an earlier leg is abandoned. The manifest drives
    /// the provenance metadata (id, version, license) and promotion records
    /// whichever provider actually generated the output.
    pub fn as_fallback_for(&self, manifest: &ProviderManifest) -> VideoJobPayload {
        VideoJobPayload {
            provider_id: manifest.provider_id.clone(),
            provider_version: manifest.version.clone(),
            provider_license: manifest.license.clone(),
            request: self.request.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SourceAsset {
    /// Decoded source image bytes. Currently only asserted by tests (the
    /// HTTP path streams from the managed file directly); kept so callers can
    /// verify the validated asset without a second disk read.
    #[allow(dead_code)]
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct GeneratedVideo {
    pub staging_path: PathBuf,
    pub bytes_len: u64,
    pub checksum: String,
    pub metadata: VideoMetadata,
    pub model_identifier: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoProviderState {
    pub reachable: bool,
    pub compatible: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Error)]
pub enum VideoError {
    #[error("invalid video provider config: {0}")]
    InvalidConfig(String),
    #[error("invalid video generation request: {0}")]
    InvalidRequest(String),
    #[error("local video provider unavailable: {0}")]
    Unavailable(String),
    #[error("local video provider is incompatible: {0}")]
    Incompatible(String),
    #[error("local video provider timed out")]
    Timeout,
    #[error("local video provider returned retryable status {0}")]
    Server(u16),
    #[error("local video provider rejected request with status {0}")]
    Rejected(u16),
    /// Every command in the failover chain failed. `failures` records each
    /// provider with its reason in order — structured, so per-provider
    /// failure metrics never parse prose. The display message derives from
    /// the records via `render_trail` + `recovery_hint`, e.g. "local.comfyui
    /// (429 rate limited) → local.comfyui.backup (local video provider
    /// unavailable: ...) Recovery: ...".
    #[error(
        "video provider failover exhausted: {}{}",
        render_trail(.failures),
        recovery_hint(.failures)
    )]
    FailoverExhausted {
        failures: Vec<ProviderFailure>,
        /// The longest quota reset the chain saw. The terminal error is the leg
        /// that ended the chain (an offline local fallback, say) and knows
        /// nothing about the window, so the wait is carried here or the job
        /// retries into a closed quota instead of waiting it out.
        retry_after_seconds: Option<u64>,
    },
    /// The provider refused the request because its quota is exhausted (HTTP
    /// 429). `retry_after_seconds` is the provider's own hint (a `Retry-After`
    /// header), so the scheduler can wait out the window instead of failing a
    /// generation whose quota comes back later.
    #[error("{message}")]
    QuotaExhausted {
        retry_after_seconds: Option<u64>,
        message: String,
    },
    #[error("malformed local video provider output: {0}")]
    Malformed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("http client error: {0}")]
    Http(String),
}

impl VideoError {
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Unavailable(_)
                | Self::Timeout
                | Self::Server(_)
                // A quota window resets on its own; the scheduler waits it out.
                | Self::QuotaExhausted { .. }
                // The chain is only entered through transient failures
                // (rate limit or availability), so a later manual retry may
                // find the primary restored or the backup running.
                | Self::FailoverExhausted { .. }
        )
    }

    /// True when the provider refused the request outright, so nothing ran.
    pub fn rate_limited(&self) -> bool {
        matches!(self, Self::Server(429) | Self::QuotaExhausted { .. })
    }

    /// The wait the provider named for itself, when it named one.
    pub fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::QuotaExhausted {
                retry_after_seconds,
                ..
            }
            | Self::FailoverExhausted {
                retry_after_seconds,
                ..
            } => *retry_after_seconds,
            _ => None,
        }
    }
}

fn client(config: &VideoProviderConfig) -> Result<Client, VideoError> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(config.timeout_seconds.min(10)))
        .timeout(Duration::from_secs(config.timeout_seconds))
        .build()
        .map_err(|e| VideoError::Http(e.to_string()))
}
fn endpoint(config: &VideoProviderConfig, path: &str) -> Result<Url, VideoError> {
    let mut url = config.validate()?;
    url.set_path(path);
    Ok(url)
}
/// Read the provider's own answer to "when may I try again?" — a `Retry-After`
/// in seconds (a bare number or a duration string), never inferred.
fn retry_after_hint(response: &reqwest::blocking::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(crate::image_generation::parse_retry_delay)
}

/// The honest reading of a video provider's 429: quota exhausted, and — when the
/// provider said so — when it resets. A bare 429 states no window; the caller
/// falls back to the scheduler's default park.
fn quota_rejection(retry_after_seconds: Option<u64>) -> VideoError {
    let wait = match retry_after_seconds {
        Some(seconds) => format!(
            " The provider asked to wait {} ({}s) before the next attempt.",
            crate::image_generation::human_retry_delay(seconds),
            seconds
        ),
        None => " The provider did not say when the quota resets.".to_string(),
    };
    VideoError::QuotaExhausted {
        retry_after_seconds,
        message: format!("video provider quota exhausted (HTTP 429).{wait}"),
    }
}

fn status(response: &reqwest::blocking::Response) -> Result<(), VideoError> {
    let value = response.status();
    if value.is_success() {
        return Ok(());
    }
    // A 429 is a quota statement, not a transient hiccup: the provider states
    // when the key may try again, and dropping that hint burns the job's
    // attempts on a window that was never going to open yet.
    if value == StatusCode::TOO_MANY_REQUESTS {
        return Err(quota_rejection(retry_after_hint(response)));
    }
    if value.is_server_error() || value == StatusCode::REQUEST_TIMEOUT {
        return Err(VideoError::Server(value.as_u16()));
    }
    Err(VideoError::Rejected(value.as_u16()))
}
fn transport(error: reqwest::Error) -> VideoError {
    if error.is_timeout() {
        VideoError::Timeout
    } else {
        VideoError::Unavailable(error.to_string())
    }
}

fn get_json(config: &VideoProviderConfig, path: &str) -> Result<serde_json::Value, VideoError> {
    let mut response = client(config)?
        .get(endpoint(config, path)?)
        .send()
        .map_err(transport)?;
    status(&response)?;
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(VideoError::Malformed("JSON response exceeds 4 MiB".into()));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| VideoError::Malformed("invalid JSON response".into()))
}

/// One model file ComfyUI reports in a loader node's combo list.
///
/// A name in `/object_info` means the file is installed on the ComfyUI side —
/// it does not mean the shipped Wan workflow uses it, and it is not a task
/// capability claim. The registry records both facts separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyModelFile {
    /// Loader node that lists it (`UNETLoader`, `CLIPLoader`, `VAELoader`).
    pub node: String,
    /// Loader input the list belongs to (`unet_name`, `clip_name`, `vae_name`).
    pub field: String,
    pub name: String,
}

/// Installed model files as reported by ComfyUI's read-only `/object_info`.
///
/// Never executes a workflow and never asks for a model to be loaded: this is
/// the same endpoint `compatibility` already reads. The caller supplies a
/// short-timeout config clone so a hung engine cannot stall the UI.
pub fn installed_models(config: &VideoProviderConfig) -> Result<Vec<ComfyModelFile>, VideoError> {
    let value = get_json(config, "/object_info")?;
    let mut files: Vec<ComfyModelFile> = Vec::new();
    for (node, field) in [
        ("UNETLoader", "unet_name"),
        ("CLIPLoader", "clip_name"),
        ("VAELoader", "vae_name"),
    ] {
        let Some(list) = value
            .get(node)
            .and_then(|entry| entry.get("input"))
            .and_then(|input| input.get("required"))
            .and_then(|required| required.get(field))
            .and_then(|spec| spec.get(0))
            .and_then(|options| options.as_array())
        else {
            continue;
        };
        for item in list {
            let Some(name) = item.as_str().map(str::trim).filter(|name| !name.is_empty()) else {
                continue;
            };
            if name.len() > 200 || name.chars().any(char::is_control) {
                continue;
            }
            files.push(ComfyModelFile {
                node: node.to_string(),
                field: field.to_string(),
                name: name.to_string(),
            });
        }
    }
    files.sort_by(|left, right| {
        (left.node.clone(), left.name.clone()).cmp(&(right.node.clone(), right.name.clone()))
    });
    files.dedup();
    Ok(files)
}

fn response_json(
    mut response: reqwest::blocking::Response,
) -> Result<serde_json::Value, VideoError> {
    status(&response)?;
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(VideoError::Malformed("JSON response exceeds 4 MiB".into()));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| VideoError::Malformed("invalid JSON response".into()))
}

pub fn health(config: &VideoProviderConfig) -> Result<(), VideoError> {
    if !config.enabled {
        return Err(VideoError::Unavailable("provider is disabled".into()));
    }
    let value = get_json(config, "/system_stats")?;
    if !value
        .get("system")
        .is_some_and(serde_json::Value::is_object)
        || !value
            .get("devices")
            .is_some_and(serde_json::Value::is_array)
    {
        return Err(VideoError::Unavailable(
            "system_stats does not identify a compatible ComfyUI service".into(),
        ));
    }
    Ok(())
}

pub fn compatibility(config: &VideoProviderConfig) -> Result<(), VideoError> {
    health(config)?;
    let value = get_json(config, "/object_info")?;
    check_node_schema(
        &value,
        "UNETLoader",
        &[("unet_name", "COMBO"), ("weight_dtype", "COMBO")],
        &["MODEL"],
        false,
    )?;
    require_combo(
        &value,
        "UNETLoader",
        "required",
        "unet_name",
        DIFFUSION_MODEL,
    )?;
    require_combo(&value, "UNETLoader", "required", "weight_dtype", "default")?;
    check_node_schema(
        &value,
        "CLIPLoader",
        &[("clip_name", "COMBO"), ("type", "COMBO")],
        &["CLIP"],
        false,
    )?;
    require_combo(
        &value,
        "CLIPLoader",
        "required",
        "clip_name",
        TEXT_ENCODER_MODEL,
    )?;
    require_combo(&value, "CLIPLoader", "required", "type", "wan")?;
    require_combo(&value, "CLIPLoader", "optional", "device", "default")?;
    require_combo(
        &value,
        "CLIPLoader",
        "optional",
        "device",
        TEXT_ENCODER_DEVICE,
    )?;
    check_node_schema(
        &value,
        "VAELoader",
        &[("vae_name", "COMBO")],
        &["VAE"],
        false,
    )?;
    require_combo(&value, "VAELoader", "required", "vae_name", VAE_MODEL)?;
    check_node_schema(
        &value,
        "CLIPTextEncode",
        &[("text", "STRING"), ("clip", "CLIP")],
        &["CONDITIONING"],
        false,
    )?;
    check_node_schema(
        &value,
        "ModelSamplingSD3",
        &[("model", "MODEL"), ("shift", "FLOAT")],
        &["MODEL"],
        false,
    )?;
    check_node_schema(
        &value,
        "EmptyHunyuanLatentVideo",
        &[
            ("width", "INT"),
            ("height", "INT"),
            ("length", "INT"),
            ("batch_size", "INT"),
        ],
        &["LATENT"],
        false,
    )?;
    check_node_schema(
        &value,
        "KSampler",
        &[
            ("model", "MODEL"),
            ("seed", "INT"),
            ("steps", "INT"),
            ("cfg", "FLOAT"),
            ("sampler_name", "COMBO"),
            ("scheduler", "COMBO"),
            ("positive", "CONDITIONING"),
            ("negative", "CONDITIONING"),
            ("latent_image", "LATENT"),
            ("denoise", "FLOAT"),
        ],
        &["LATENT"],
        false,
    )?;
    require_combo(&value, "KSampler", "required", "sampler_name", SAMPLER)?;
    require_combo(&value, "KSampler", "required", "scheduler", SCHEDULER)?;
    check_node_schema(
        &value,
        "VAEDecode",
        &[("samples", "LATENT"), ("vae", "VAE")],
        &["IMAGE"],
        false,
    )?;
    check_node_schema(
        &value,
        "CreateVideo",
        &[("images", "IMAGE"), ("fps", "FLOAT")],
        &["VIDEO"],
        false,
    )?;
    check_node_schema(
        &value,
        "SaveVideo",
        &[
            ("video", "VIDEO"),
            ("filename_prefix", "STRING"),
            ("format", "COMBO"),
            ("codec", "COMFY_DYNAMICCOMBO_V3"),
        ],
        &["VIDEO"],
        true,
    )?;
    require_combo(&value, "SaveVideo", "required", "format", OUTPUT_FORMAT)?;
    require_dynamic_combo(&value, "SaveVideo", "codec", OUTPUT_CODEC)?;
    Ok(())
}

fn check_node_schema(
    object_info: &serde_json::Value,
    class: &str,
    inputs: &[(&str, &str)],
    outputs: &[&str],
    output_node: bool,
) -> Result<(), VideoError> {
    let node = object_info
        .get(class)
        .and_then(|value| value.as_object())
        .ok_or_else(|| VideoError::Incompatible(format!("stock node {class} is absent")))?;
    if node
        .get("output_node")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
        != output_node
    {
        return Err(VideoError::Incompatible(format!(
            "stock node {class} has an invalid output role"
        )));
    }
    let required = node
        .get("input")
        .and_then(|value| value.get("required"))
        .and_then(|value| value.as_object())
        .ok_or_else(|| {
            VideoError::Incompatible(format!("stock node {class} has no required input schema"))
        })?;
    for (name, kind) in inputs {
        let actual = required.get(*name).and_then(input_kind);
        if actual.as_deref() != Some(*kind) {
            return Err(VideoError::Incompatible(format!(
                "stock node {class} input {name} is not {kind}"
            )));
        }
    }
    let actual_outputs = node
        .get("output")
        .and_then(|value| value.as_array())
        .ok_or_else(|| {
            VideoError::Incompatible(format!("stock node {class} has no output schema"))
        })?;
    if actual_outputs.len() != outputs.len()
        || actual_outputs
            .iter()
            .zip(outputs)
            .any(|(actual, expected)| actual.as_str() != Some(expected))
    {
        return Err(VideoError::Incompatible(format!(
            "stock node {class} has an invalid output schema"
        )));
    }
    Ok(())
}

fn input_kind(value: &serde_json::Value) -> Option<String> {
    let kind = value.as_array()?.first()?;
    if kind.is_array() {
        Some("COMBO".into())
    } else {
        kind.as_str().map(str::to_owned)
    }
}

fn require_combo(
    object_info: &serde_json::Value,
    class: &str,
    group: &str,
    input: &str,
    expected: &str,
) -> Result<(), VideoError> {
    let schema = object_info
        .get(class)
        .and_then(|v| v.get("input"))
        .and_then(|v| v.get(group))
        .and_then(|v| v.get(input))
        .and_then(|v| v.as_array());
    let offered = schema.is_some_and(|schema| {
        schema
            .first()
            .and_then(|value| value.as_array())
            .is_some_and(|options| options.iter().any(|value| value.as_str() == Some(expected)))
            || (schema.first().and_then(|value| value.as_str()) == Some("COMBO")
                && schema
                    .get(1)
                    .and_then(|value| value.get("options"))
                    .and_then(|value| value.as_array())
                    .is_some_and(|options| {
                        options.iter().any(|value| value.as_str() == Some(expected))
                    }))
    });
    if !offered {
        return Err(VideoError::Incompatible(format!(
            "stock node {class} input {input} does not offer {expected}"
        )));
    }
    Ok(())
}

fn require_dynamic_combo(
    object_info: &serde_json::Value,
    class: &str,
    input: &str,
    expected: &str,
) -> Result<(), VideoError> {
    let schema = object_info
        .get(class)
        .and_then(|value| value.get("input"))
        .and_then(|value| value.get("required"))
        .and_then(|value| value.get(input))
        .and_then(|value| value.as_array());
    let valid = schema.is_some_and(|schema| {
        schema.first().and_then(|value| value.as_str()) == Some("COMFY_DYNAMICCOMBO_V3")
            && schema
                .get(1)
                .and_then(|value| value.get("options"))
                .and_then(|value| value.as_array())
                .is_some_and(|options| {
                    options.iter().any(|value| {
                        value.get("key").and_then(|key| key.as_str()) == Some(expected)
                    })
                })
    });
    if !valid {
        return Err(VideoError::Incompatible(format!(
            "stock node {class} input {input} does not offer {expected}"
        )));
    }
    Ok(())
}

pub fn provider_state(config: &VideoProviderConfig) -> VideoProviderState {
    match health(config) {
        Err(error) => VideoProviderState {
            reachable: false,
            compatible: false,
            detail: Some(error.to_string()),
        },
        Ok(()) => match compatibility(config) {
            Ok(()) => VideoProviderState {
                reachable: true,
                compatible: true,
                detail: None,
            },
            Err(error) => VideoProviderState {
                reachable: true,
                compatible: false,
                detail: Some(error.to_string()),
            },
        },
    }
}

pub fn validate_source(
    project: &ProjectState,
    request: &VideoGenerationRequest,
) -> Result<Option<SourceAsset>, VideoError> {
    let Some(id) = request.source_asset_id.as_deref() else {
        return Ok(None);
    };
    let (path, stored_checksum): (String, String) = project.db.lock().unwrap().query_row(
        "SELECT managed_master_path,checksum FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready' AND media_kind='image'",
        rusqlite::params![id, project.manifest.project_id], |row| Ok((row.get(0)?, row.get(1)?))
    ).map_err(|_| VideoError::InvalidRequest("source asset must be a ready managed image in this project".into()))?;
    let canonical = dunce::canonicalize(path)
        .map_err(|_| VideoError::InvalidRequest("source asset master is unavailable".into()))?;
    let masters = dunce::canonicalize(project.root.join("assets").join("masters"))?;
    if !canonical.starts_with(&masters) || !canonical.is_file() {
        return Err(VideoError::InvalidRequest(
            "source asset is outside managed project storage".into(),
        ));
    }
    if fs::metadata(&canonical)?.len() > MAX_SOURCE_BYTES {
        return Err(VideoError::InvalidRequest(
            "source image exceeds 40 MiB".into(),
        ));
    }
    let mut file = fs::File::open(&canonical)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(VideoError::InvalidRequest(
            "source image is empty or exceeds 40 MiB".into(),
        ));
    }
    let checksum = format!("{:x}", Sha256::digest(&bytes));
    if stored_checksum.len() != 64 || !stored_checksum.eq_ignore_ascii_case(&checksum) {
        return Err(VideoError::InvalidRequest(
            "source image checksum does not match the managed asset".into(),
        ));
    }
    image::load_from_memory(&bytes).map_err(|_| {
        VideoError::InvalidRequest("source asset is not a fully decodable image".into())
    })?;
    Ok(Some(SourceAsset { bytes }))
}

/// A provider joins the video chain only when it has BOTH an execution
/// adapter here (the stock Wan wire protocol drives ComfyUI) AND a
/// configured endpoint (`VideoProviderConfig::for_provider`). Running a
/// provider through the wrong wire protocol under its own label would
/// falsify provenance.
fn has_adapter(provider_id: &str) -> bool {
    matches!(provider_id, PROVIDER_ID | BACKUP_PROVIDER_ID)
}

/// Fallback leg label in the failover trail; offline providers say so.
fn fallback_label(manifest: &ProviderManifest) -> String {
    let suffix = match manifest.classification {
        Classification::Local => "offline fallback",
        Classification::Remote => "fallback",
    };
    format!("{} ({suffix})", manifest.provider_id)
}

/// Video failover trigger — the fresh decision the image contract reserved
/// ("widening the trigger deserves a fresh decision, not a silent change").
/// Rate limits AND availability failures fail over inside the same attempt:
/// local video runners fail by availability, not quota, and a down primary
/// is exactly what the offline backup absorbs. Everything else is terminal:
/// request-shaped rejections would fail on every leg, and other 5xx belong
/// to the job-level retry path, mirroring the image contract.
fn failover_eligible(error: &VideoError) -> bool {
    matches!(
        error,
        VideoError::Server(429)
            | VideoError::QuotaExhausted { .. }
            | VideoError::Unavailable(_)
            | VideoError::Timeout
    )
}

fn failure_kind(error: &VideoError) -> ProviderFailureKind {
    match error {
        VideoError::Server(429) | VideoError::QuotaExhausted { .. } => {
            ProviderFailureKind::RateLimited
        }
        _ => ProviderFailureKind::Availability,
    }
}

fn failure_detail(error: &VideoError) -> String {
    match error {
        VideoError::Server(429) => "429 rate limited".to_string(),
        other => other.to_string(),
    }
}

/// One provider attempt in a failover chain: `label` names the provider in
/// the failover trail, `payload` is the command the provider executes and
/// `config` is that leg's own endpoint config (per-leg plumbing).
#[derive(Clone, Debug)]
pub struct FailoverCommand {
    pub label: String,
    pub payload: VideoJobPayload,
    pub config: VideoProviderConfig,
}

impl FailoverCommand {
    /// Structured record of this leg failing, for the chain trail.
    fn failure(&self, kind: ProviderFailureKind, detail: &str) -> ProviderFailure {
        ProviderFailure {
            provider_id: self.payload.provider_id.clone(),
            label: self.label.clone(),
            kind,
            detail: detail.to_string(),
        }
    }
}

/// Success of a failover chain: the raw provider bytes plus the command that
/// actually produced them — promotion must record THAT provider (provenance),
/// not the chain's primary.
#[derive(Clone, Debug)]
pub struct FailoverOutcome {
    pub payload: VideoJobPayload,
    pub bytes: Vec<u8>,
    /// Structured records of the legs abandoned before the successful one,
    /// in order (empty = no failover). The display trail derives from these.
    pub failures: Vec<ProviderFailure>,
}

impl FailoverOutcome {
    /// Display trail of the abandoned providers (`None` = no failover).
    /// Derived from `failures` — never a separately stored string.
    pub fn failed_over_from(&self) -> Option<String> {
        (!self.failures.is_empty()).then(|| render_trail(&self.failures))
    }
}

/// Executes video-generation commands in order and fails over to the next
/// command when the current one is rate limited (429) or unavailable
/// (unreachable, timed out) — see `failover_eligible`. This mirrors the
/// image `FailoverCommandExecutor`: manifest-driven N-provider chain,
/// structured per-provider failure records, provenance from the leg that
/// produced the bytes. Each command carries its OWN endpoint config.
///
/// Any other error is terminal for the chain and is returned unchanged when
/// no failover happened, so single-command chains keep their exact error
/// classification.
/// Canonical admission for one failover leg. Video has no canonical execution
/// probe, so every leg stays Unknown and ends the chain without a request.
/// This also prevents one unavailable local leg from silently becoming the
/// backup ComfyUI endpoint.
fn admit_failover_leg(payload: &VideoJobPayload) -> Result<(), VideoError> {
    let capability = match payload.request.mode {
        VideoMode::TextToVideo => crate::providers::Capability::TextToVideo,
        VideoMode::ImageToVideo => crate::providers::Capability::ImageToVideo,
    };
    let refusal =
        crate::provider_readiness::unverified_capability_refusal(&payload.provider_id, capability);
    Err(VideoError::Unavailable(format!(
        "{}: {}",
        refusal.code,
        refusal.message()
    )))
}

pub struct FailoverCommandExecutor {
    commands: Vec<FailoverCommand>,
    engine_healer: Option<std::sync::Arc<crate::providers::EngineHealer>>,
}

impl FailoverCommandExecutor {
    pub fn new(command: FailoverCommand) -> Self {
        Self {
            commands: vec![command],
            engine_healer: None,
        }
    }

    pub fn then(mut self, command: FailoverCommand) -> Self {
        self.commands.push(command);
        self
    }

    /// Self-healing hook (mirrors the image executor): an unreachable local
    /// engine is restarted through the runtime manager and its leg retried
    /// once before the chain abandons it.
    pub fn with_engine_healer(
        mut self,
        heal: std::sync::Arc<crate::providers::EngineHealer>,
    ) -> Self {
        self.engine_healer = Some(heal);
        self
    }

    /// The manifest-driven video-job chain: the job's own provider first
    /// (its payload and endpoint config verbatim), then every `candidates`
    /// entry with an execution adapter AND a configured endpoint, in the
    /// registry's chain order and de-duplicated against the primary. Every
    /// production leg must still pass its own canonical admission verdict
    /// before it may execute; chain tests use the graph-only harness.
    /// Candidates come from
    /// `ProviderRegistry::failover_candidates(Capability::TextToVideo)`;
    /// each fallback leg carries its manifest's provenance metadata.
    pub fn for_payload(
        payload: &VideoJobPayload,
        candidates: &[ProviderManifest],
        config: &VideoProviderConfig,
    ) -> Self {
        let primary_config = config
            .for_provider(&payload.provider_id)
            .unwrap_or_else(|| config.clone());
        let mut chain = Self::new(FailoverCommand {
            label: payload.provider_id.clone(),
            payload: payload.clone(),
            config: primary_config,
        });
        for manifest in candidates {
            if manifest.provider_id == payload.provider_id || !has_adapter(&manifest.provider_id) {
                continue;
            }
            // Per-leg config: a leg without a configured endpoint cannot
            // run (the per-leg mirror of the adapter gate).
            let Some(leg_config) = config.for_provider(&manifest.provider_id) else {
                continue;
            };
            chain = chain.then(FailoverCommand {
                label: fallback_label(manifest),
                payload: payload.as_fallback_for(manifest),
                config: leg_config,
            });
        }
        chain
    }

    /// Runs the chain with [`execute_http_with_progress`] on each leg's own
    /// config, streaming live ComfyUI queue progress into `sink` while each
    /// leg generates (`None` streams nothing). Failover semantics are
    /// unchanged; the sink receives the job-band generation percent that
    /// the jobs runner drains into the Jobs panel.
    pub fn execute_with_progress(
        self,
        job_id: &str,
        source: Option<&SourceAsset>,
        sink: Option<crate::comfy_progress::ProgressSink>,
    ) -> Result<FailoverOutcome, VideoError> {
        self.execute_with(move |payload, config| {
            execute_http_with_progress(job_id, payload, source, config, sink.clone())
        })
    }

    fn execute_with(
        self,
        run: impl Fn(&VideoJobPayload, &VideoProviderConfig) -> Result<Vec<u8>, VideoError>,
    ) -> Result<FailoverOutcome, VideoError> {
        self.execute_chain(run, true)
    }

    /// Test-only chain-state harness. It does not perform production
    /// admission because fixture legs have no canonical video execution
    /// evidence; chain ordering, healing, quota and trail behavior are
    /// proved here, while production refusal is proved through job creation
    /// and dispatch. It must never be used as execution authority.
    #[cfg(test)]
    fn execute_chain_graph_for_tests(
        self,
        run: impl Fn(&VideoJobPayload, &VideoProviderConfig) -> Result<Vec<u8>, VideoError>,
    ) -> Result<FailoverOutcome, VideoError> {
        self.execute_chain(run, false)
    }

    fn execute_chain(
        self,
        run: impl Fn(&VideoJobPayload, &VideoProviderConfig) -> Result<Vec<u8>, VideoError>,
        admission: bool,
    ) -> Result<FailoverOutcome, VideoError> {
        let healer = self.engine_healer.clone();
        let total = self.commands.len();
        let mut commands = self.commands.into_iter();
        let mut current = commands
            .next()
            .ok_or_else(|| VideoError::InvalidConfig("failover chain is empty".into()))?;
        let mut failures: Vec<ProviderFailure> = Vec::new();
        // The chain outlives each leg's error, but the reset a limited leg named
        // must survive it: see `FailoverExhausted::retry_after_seconds`.
        let mut quota_hint: Option<u64> = None;
        let mut healed_leg = false;
        loop {
            let last = failures.len() + 1 >= total;
            if admission && let Err(error) = admit_failover_leg(&current.payload) {
                // Canonical admission failure never fails over: an unverified
                // provider is not an alternative route.
                if failures.is_empty() {
                    return Err(error);
                }
                failures.push(current.failure(ProviderFailureKind::Terminal, &error.to_string()));
                return Err(VideoError::FailoverExhausted {
                    failures,
                    retry_after_seconds: quota_hint,
                });
            }
            let error = match run(&current.payload, &current.config) {
                Ok(bytes) => {
                    return Ok(FailoverOutcome {
                        payload: current.payload,
                        bytes,
                        failures,
                    });
                }
                Err(error) => error,
            };
            // Self-healing: an unreachable local engine is restarted through
            // the runtime manager and its leg retried once before the chain
            // abandons it. A refused or failed heal falls through.
            if !healed_leg
                && matches!(
                    error,
                    VideoError::Unavailable(_) | VideoError::Timeout | VideoError::Http(_)
                )
                && let (Some(runtime_id), Some(heal)) = (
                    crate::providers::engine_runtime_id(&current.payload.provider_id),
                    healer.as_ref(),
                )
            {
                healed_leg = true;
                if heal(&runtime_id) {
                    continue;
                }
            }
            quota_hint = quota_hint.max(error.retry_after_seconds());
            if !last && failover_eligible(&error) {
                failures.push(current.failure(failure_kind(&error), &failure_detail(&error)));
                current = commands.next().expect("chain length pre-checked");
                healed_leg = false;
                continue;
            }
            if failures.is_empty() {
                return Err(error);
            }
            failures.push(current.failure(ProviderFailureKind::Terminal, &error.to_string()));
            return Err(VideoError::FailoverExhausted {
                failures,
                retry_after_seconds: quota_hint,
            });
        }
    }
}

/// Runs the stock Wan wire protocol against one provider endpoint. While
/// the submitted prompt is generating, ComfyUI's WebSocket events are
/// folded into `sink` (see [`crate::comfy_progress`]); a provider without
/// WebSocket support loses only the streaming — the render flow is
/// unchanged.
pub fn execute_http_with_progress(
    job_id: &str,
    payload: &VideoJobPayload,
    source: Option<&SourceAsset>,
    config: &VideoProviderConfig,
    progress: Option<crate::comfy_progress::ProgressSink>,
) -> Result<Vec<u8>, VideoError> {
    validate_payload(payload)?;
    let client_id = Uuid::parse_str(job_id)
        .map_err(|_| VideoError::InvalidRequest("invalid job identity".into()))?;
    if client_id.to_string() != job_id {
        return Err(VideoError::InvalidRequest("invalid job identity".into()));
    }
    compatibility(config)?;
    if !matches!(payload.request.mode, VideoMode::TextToVideo) || source.is_some() {
        return Err(VideoError::InvalidRequest(
            "stock Wan profile supports text-to-video only".into(),
        ));
    }
    let request = &payload.request;
    let prompt = stock_graph(job_id, request);
    // Graph node count — the denominator of the streamed queue percent
    // (cached nodes count as done, the running node contributes its
    // value/max fraction).
    let total_nodes = prompt
        .as_object()
        .map(|nodes| nodes.len() as u32)
        .unwrap_or(0);
    let http = client(config)?;
    let history = response_json(
        http.get(endpoint(config, "/history")?)
            .send()
            .map_err(transport)?,
    )?;
    let prompt = match existing_prompt(&history, job_id)? {
        Some(prompt) => prompt,
        None => {
            let submitted = response_json(
                http.post(endpoint(config, "/prompt")?)
                    .json(
                        &serde_json::json!({"prompt": prompt, "client_id": client_id.to_string()}),
                    )
                    .send()
                    .map_err(transport)?,
            )?;
            let prompt_id = submitted
                .get("prompt_id")
                .and_then(|value| value.as_str())
                .filter(|value| safe_prompt_id(value))
                .ok_or_else(|| {
                    VideoError::Malformed("prompt response has no safe prompt_id".into())
                })?
                .to_owned();
            ExistingPrompt::Pending(prompt_id)
        }
    };
    // Live queue progress: while this prompt generates, a background reader
    // folds ComfyUI's WebSocket events into the sink so the Jobs panel shows
    // a real percent instead of sitting at the request-started milestone.
    let progress_stream = match (&prompt, &progress) {
        (ExistingPrompt::Pending(prompt_id), Some(sink)) => {
            ws_target(config).map(|(host, port)| {
                crate::comfy_progress::spawn_stream(
                    &host,
                    port,
                    job_id,
                    prompt_id,
                    total_nodes,
                    sink.clone(),
                )
            })
        }
        _ => None,
    };
    let descriptor = resolve_prompt(&http, config, prompt);
    // History confirms the prompt is done (or failed): stop the progress
    // reader before downloading so the helper thread cannot outlive the
    // attempt.
    drop(progress_stream);
    let descriptor = descriptor?;
    download_video(&http, config, &descriptor)
}

/// Host/port of the provider's WebSocket on the same endpoint as the HTTP
/// API. `checked_endpoint` pins config endpoints to loopback HTTP with an
/// explicit port, so the progress reader speaks plain `ws://` — there is no
/// TLS case to handle.
fn ws_target(config: &VideoProviderConfig) -> Option<(String, u16)> {
    let url = config.validate().ok()?;
    Some((url.host_str()?.to_owned(), url.port()?))
}

enum ExistingPrompt {
    Complete(serde_json::Value),
    Pending(String),
}

fn existing_prompt(
    history: &serde_json::Value,
    job_id: &str,
) -> Result<Option<ExistingPrompt>, VideoError> {
    let entries = history
        .as_object()
        .ok_or_else(|| VideoError::Malformed("history response is not an object".into()))?;
    let mut complete = None;
    let mut pending = None;
    let mut rejected = false;
    for (key, entry) in entries {
        if entry
            .get("prompt")
            .and_then(|value| value.get(3))
            .and_then(|value| value.get("client_id"))
            .and_then(|value| value.as_str())
            != Some(job_id)
        {
            continue;
        }
        let prompt_id = entry
            .get("prompt")
            .and_then(|value| value.get(1))
            .and_then(|value| value.as_str())
            .filter(|value| *value == key && safe_prompt_id(value))
            .ok_or_else(|| VideoError::Malformed("history has an unsafe prompt_id".into()))?;
        let completed = entry
            .get("status")
            .and_then(|value| value.get("completed"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let state = entry
            .get("status")
            .and_then(|value| value.get("status_str"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if completed && state == "success" {
            complete.get_or_insert_with(|| stock_video_descriptor(entry));
        } else if completed || matches!(state, "error" | "failed") {
            rejected = true;
        } else {
            pending.get_or_insert_with(|| prompt_id.to_owned());
        }
    }
    if let Some(descriptor) = complete {
        return Ok(Some(ExistingPrompt::Complete(descriptor?)));
    }
    if rejected {
        return Err(VideoError::Rejected(422));
    }
    if let Some(prompt_id) = pending {
        return Ok(Some(ExistingPrompt::Pending(prompt_id)));
    }
    Ok(None)
}

fn resolve_prompt(
    http: &Client,
    config: &VideoProviderConfig,
    prompt: ExistingPrompt,
) -> Result<serde_json::Value, VideoError> {
    let prompt_id = match prompt {
        ExistingPrompt::Complete(descriptor) => return Ok(descriptor),
        ExistingPrompt::Pending(prompt_id) => prompt_id,
    };
    let started = Instant::now();
    loop {
        if started.elapsed() >= Duration::from_secs(config.timeout_seconds) {
            return Err(VideoError::Timeout);
        }
        let history = response_json(
            http.get(endpoint(config, &format!("/history/{prompt_id}"))?)
                .send()
                .map_err(transport)?,
        )?;
        if let Some(entry) = history.get(&prompt_id) {
            let completed = entry
                .get("status")
                .and_then(|value| value.get("completed"))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let state = entry
                .get("status")
                .and_then(|value| value.get("status_str"))
                .and_then(|value| value.as_str())
                .unwrap_or("");
            if completed && state == "success" {
                return stock_video_descriptor(entry);
            }
            if completed || matches!(state, "error" | "failed") {
                return Err(VideoError::Rejected(422));
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn download_video(
    http: &Client,
    config: &VideoProviderConfig,
    descriptor: &serde_json::Value,
) -> Result<Vec<u8>, VideoError> {
    let filename = descriptor
        .get("filename")
        .and_then(|value| value.as_str())
        .filter(|value| safe_filename(value))
        .ok_or_else(|| VideoError::Malformed("video output has an unsafe filename".into()))?;
    let subfolder = descriptor
        .get("subfolder")
        .and_then(|value| value.as_str())
        .ok_or_else(|| VideoError::Malformed("video output has no subfolder".into()))?;
    if !safe_subfolder(subfolder) {
        return Err(VideoError::Malformed(
            "video output has an unsafe subfolder".into(),
        ));
    }
    let output_type = descriptor
        .get("type")
        .and_then(|value| value.as_str())
        .filter(|value| matches!(*value, "output" | "temp"))
        .ok_or_else(|| VideoError::Malformed("video output has an invalid type".into()))?;
    let mut view = endpoint(config, "/view")?;
    view.query_pairs_mut()
        .append_pair("filename", filename)
        .append_pair("subfolder", subfolder)
        .append_pair("type", output_type);
    let mut response = http.get(view).send().map_err(transport)?;
    status(&response)?;
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_VIDEO_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_VIDEO_BYTES {
        return Err(VideoError::Malformed(
            "video is empty or exceeds 256 MiB".into(),
        ));
    }
    Ok(bytes)
}

fn stock_graph(job_id: &str, request: &VideoGenerationRequest) -> serde_json::Value {
    serde_json::json!({
        "1": {"class_type":"UNETLoader","inputs":{"unet_name":DIFFUSION_MODEL,"weight_dtype":"default"}},
        "2": {"class_type":"ModelSamplingSD3","inputs":{"model":["1",0],"shift":MODEL_SHIFT}},
        "3": {"class_type":"CLIPLoader","inputs":{"clip_name":TEXT_ENCODER_MODEL,"type":"wan","device":TEXT_ENCODER_DEVICE}},
        "4": {"class_type":"VAELoader","inputs":{"vae_name":VAE_MODEL}},
        "5": {"class_type":"CLIPTextEncode","inputs":{"text":request.prompt,"clip":["3",0]}},
        "6": {"class_type":"CLIPTextEncode","inputs":{"text":request.negative_prompt.as_deref().unwrap_or(""),"clip":["3",0]}},
        "7": {"class_type":"EmptyHunyuanLatentVideo","inputs":{"width":request.width,"height":request.height,"length":request.frame_count,"batch_size":BATCH_SIZE}},
        "8": {"class_type":"KSampler","inputs":{"model":["2",0],"seed":request.seed.unwrap(),"steps":STEPS,"cfg":CFG,"sampler_name":SAMPLER,"scheduler":SCHEDULER,"positive":["5",0],"negative":["6",0],"latent_image":["7",0],"denoise":DENOISE}},
        "9": {"class_type":"VAEDecode","inputs":{"samples":["8",0],"vae":["4",0]}},
        "10": {"class_type":"CreateVideo","inputs":{"images":["9",0],"fps":request.fps as f64}},
        OUTPUT_NODE_ID: {"class_type":"SaveVideo","inputs":{"video":["10",0],"filename_prefix":format!("nexora-{job_id}"),"format":OUTPUT_FORMAT,"codec":OUTPUT_CODEC}}
    })
}

fn stock_video_descriptor(entry: &serde_json::Value) -> Result<serde_json::Value, VideoError> {
    let output = entry
        .get("outputs")
        .and_then(|v| v.get(OUTPUT_NODE_ID))
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            VideoError::Malformed("completed prompt has no fixed SaveVideo output".into())
        })?;
    let descriptors = output.get("images").and_then(|value| value.as_array());
    if !descriptors.is_some_and(|values| values.len() == 1 && values[0].is_object()) {
        return Err(VideoError::Malformed(
            "completed prompt has no unambiguous stock SaveVideo descriptor".into(),
        ));
    }
    let descriptor = &descriptors.unwrap()[0];
    let safe = descriptor
        .get("filename")
        .and_then(|value| value.as_str())
        .is_some_and(safe_filename)
        && descriptor
            .get("subfolder")
            .and_then(|value| value.as_str())
            .is_some_and(safe_subfolder)
        && descriptor
            .get("type")
            .and_then(|value| value.as_str())
            .is_some_and(|value| matches!(value, "output" | "temp"));
    if !safe {
        return Err(VideoError::Malformed(
            "completed prompt has an unsafe stock SaveVideo descriptor".into(),
        ));
    }
    Ok(descriptor.clone())
}

fn safe_prompt_id(value: &str) -> bool {
    (Uuid::parse_str(value).is_ok() && value.len() <= 36)
        || (value.len() >= 8
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
}

fn safe_filename(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value != "."
        && value != ".."
        && !value.bytes().any(|byte| matches!(byte, b'/' | b'\\' | 0))
}

fn safe_subfolder(value: &str) -> bool {
    value.is_empty()
        || (value.len() <= 512
            && !value.starts_with('/')
            && !value.starts_with('\\')
            && value.split(['/', '\\']).all(|part| {
                !part.is_empty()
                    && part != "."
                    && part != ".."
                    && part.len() <= 255
                    && !part.bytes().any(|byte| byte == 0 || byte == b':')
            }))
}

pub fn validate_payload(payload: &VideoJobPayload) -> Result<(), VideoError> {
    // Mirrors the image chain: job payloads are stamped from the manifest at
    // creation and fallback legs carry their manifest's metadata, so the
    // persisted-metadata check validates the version GRAMMAR rather than
    // pinning one version constant. Provider ids stay restricted to
    // providers with an execution adapter.
    if !has_adapter(&payload.provider_id)
        || !valid_version(&payload.provider_version)
        || payload.request.seed.is_none()
    {
        return Err(VideoError::InvalidRequest(
            "invalid persisted provider metadata".into(),
        ));
    }
    payload.request.clone().normalize().map(|_| ())
}

pub fn generation_staging(project: &ProjectState, job_id: &str) -> Result<PathBuf, VideoError> {
    let id =
        Uuid::parse_str(job_id).map_err(|_| VideoError::InvalidRequest("invalid job id".into()))?;
    if id.to_string() != job_id {
        return Err(VideoError::InvalidRequest("invalid job id".into()));
    }
    let path = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job_id)
        .join("video-staging");
    fs::create_dir_all(&path)?;
    let path = dunce::canonicalize(path)?;
    if !path.starts_with(dunce::canonicalize(&project.root)?) {
        return Err(VideoError::InvalidRequest("unsafe staging path".into()));
    }
    Ok(path)
}

pub fn stage_and_validate(
    project: &ProjectState,
    job_id: &str,
    request: &VideoGenerationRequest,
    bytes: &[u8],
) -> Result<GeneratedVideo, VideoError> {
    let metadata =
        video_validation::validate_mp4(bytes).map_err(|e| VideoError::Malformed(e.to_string()))?;
    validate_requested_video(&metadata, request)?;
    let path = generation_staging(project, job_id)?.join("output.mp4");
    fs::write(&path, bytes)?;
    let canonical = dunce::canonicalize(path)?;
    if !canonical.starts_with(generation_staging(project, job_id)?) || !canonical.is_file() {
        return Err(VideoError::InvalidRequest(
            "unsafe staged video path".into(),
        ));
    }
    Ok(GeneratedVideo {
        staging_path: canonical,
        bytes_len: bytes.len() as u64,
        checksum: format!("{:x}", Sha256::digest(bytes)),
        metadata,
        model_identifier: Some(DIFFUSION_MODEL.into()),
    })
}

fn validate_requested_video(
    metadata: &VideoMetadata,
    request: &VideoGenerationRequest,
) -> Result<(), VideoError> {
    let fps_matches = u64::from(metadata.fps_numerator)
        == u64::from(request.fps) * u64::from(metadata.fps_denominator);
    let expected_duration_ms = (u64::from(request.frame_count) * 1000 + u64::from(request.fps) / 2)
        / u64::from(request.fps);
    let maximum_duration_ms = (u64::from(request.frame_count + 1) * 1000
        + u64::from(request.fps) / 2)
        / u64::from(request.fps);
    // Stock CreateVideo may retain one final frame interval in the MP4 track duration.
    if metadata.width != request.width
        || metadata.height != request.height
        || metadata.frame_count != u64::from(request.frame_count)
        || !fps_matches
        || metadata.duration_ms + 2 < expected_duration_ms
        || metadata.duration_ms > maximum_duration_ms + 2
    {
        return Err(VideoError::Malformed(format!(
            "video metadata does not match request: actual={}x{},{} frames,{}/{},{}ms requested={}x{},{} frames,{}/1,{}ms",
            metadata.width,
            metadata.height,
            metadata.frame_count,
            metadata.fps_numerator,
            metadata.fps_denominator,
            metadata.duration_ms,
            request.width,
            request.height,
            request.frame_count,
            request.fps,
            expected_duration_ms
        )));
    }
    Ok(())
}

pub fn purge_staging(project: &ProjectState, job_id: &str) {
    if let Ok(path) = generation_staging(project, job_id) {
        let _ = fs::remove_dir_all(path);
    }
}

pub fn promote(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    payload: &VideoJobPayload,
    output: &GeneratedVideo,
) -> Result<bool, VideoError> {
    if !project.execution_enabled() {
        return Ok(false);
    }
    let asset_id = Uuid::now_v7().to_string();
    let masters = project.root.join("assets").join("masters");
    fs::create_dir_all(&masters)?;
    let master = masters.join(format!("{asset_id}.mp4"));
    let temporary = masters.join(format!(".{asset_id}.mp4.tmp"));
    fs::copy(&output.staging_path, &temporary)?;
    fs::rename(&temporary, &master)?;
    let result = (|| -> Result<bool, VideoError> {
        let mut db = project.db.lock().unwrap();
        let tx = db
            .transaction()
            .map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        let (state, cancelled): (String, bool) = tx
            .query_row(
                "SELECT status,cancellation_requested FROM jobs WHERE job_id=?1 AND owner_token=?2",
                rusqlite::params![job_id, owner],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        if state != "running" || cancelled {
            return Ok(false);
        }
        let now = now_ms();
        let settings = serde_json::to_string(&serde_json::json!({
            "request": &payload.request,
            "profile": {
                "id": PROFILE_ID,
                "comfyuiVersion": "0.33.0",
                "diffusionModel": DIFFUSION_MODEL,
                "textEncoderModel": TEXT_ENCODER_MODEL,
                "vaeModel": VAE_MODEL,
                "textEncoderDevice": TEXT_ENCODER_DEVICE,
                "shift": MODEL_SHIFT,
                "steps": STEPS,
                "cfg": CFG,
                "sampler": SAMPLER,
                "scheduler": SCHEDULER,
                "denoise": DENOISE,
                "batchSize": BATCH_SIZE,
                "outputFormat": OUTPUT_FORMAT,
                "outputCodec": OUTPUT_CODEC,
                "validatedFrameCount": output.metadata.frame_count
            }
        }))?;
        let meta = &output.metadata;
        tx.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,source_type,media_kind,media_container,media_format,media_width,media_height,duration_ms,fps_numerator,fps_denominator,validation_level,codec) VALUES (?1,?2,'generated-video.mp4',?3,?4,?5,?6,'ready','generated','video',?7,?8,?9,?10,?11,?12,?13,?14,?15)", rusqlite::params![asset_id, project.manifest.project_id, master.to_string_lossy(), output.bytes_len, output.checksum, now, meta.container, meta.format, meta.width, meta.height, meta.duration_ms, meta.fps_numerator, meta.fps_denominator, meta.validation_level, meta.codec]).map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        tx.execute("INSERT INTO asset_provenance (asset_id,parent_asset_id,source_type,provider_id,provider_version,model_identifier,provider_license_state,provider_license_ref,model_license_state,model_license_ref,commercial_use_allowed,prompt,negative_prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES (?1,?2,'generated',?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,1,?14,?15,?16)", rusqlite::params![asset_id, payload.request.source_asset_id, payload.provider_id, payload.provider_version, output.model_identifier, format!("{:?}", payload.provider_license.status).to_ascii_lowercase(), payload.provider_license.source_reference, payload.provider_license.model_license.as_ref().map(|_| "known"), payload.provider_license.model_license, payload.provider_license.commercial_use_allowed, payload.request.prompt, payload.request.negative_prompt, payload.request.seed, settings, job_id, now]).map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        tx.execute("UPDATE jobs SET status='completed',updated_at_ms=?1,completed_at_ms=?1,progress=100,owner_token=NULL WHERE job_id=?2 AND status='running' AND owner_token=?3", rusqlite::params![now, job_id, owner]).map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        tx.execute("INSERT INTO job_events (job_id,event_type,from_status,to_status,attempt_count,created_at_ms) SELECT job_id,'completed','running','completed',attempt_count,?1 FROM jobs WHERE job_id=?2", rusqlite::params![now, job_id]).map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        tx.commit()
            .map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&master);
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoGenerationResult {
    pub job_id: String,
    pub status: String,
    pub asset_ids: Vec<String>,
}

pub fn get_result(
    project: &ProjectState,
    job_id: &str,
) -> Result<VideoGenerationResult, VideoError> {
    Uuid::parse_str(job_id).map_err(|_| VideoError::InvalidRequest("invalid job id".into()))?;
    let db = project.db.lock().unwrap();
    let status = db
        .query_row(
            "SELECT status FROM jobs WHERE job_id=?1 AND job_type='video.generate'",
            [job_id],
            |row| row.get(0),
        )
        .map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
    let mut statement = db
        .prepare(
            "SELECT asset_id FROM asset_provenance WHERE generating_job_id=?1 ORDER BY asset_id",
        )
        .map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
    let ids = statement
        .query_map([job_id], |row| row.get(0))
        .map_err(|e| VideoError::InvalidRequest(e.to_string()))?
        .collect::<Result<Vec<String>, _>>()
        .map_err(|e| VideoError::InvalidRequest(e.to_string()))?;
    Ok(VideoGenerationResult {
        job_id: job_id.into(),
        status,
        asset_ids: ids,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{
        Capability, ExecutionMode, HardwareRequirements, HealthCheckType, LicenseStatus,
        Permission, ProviderNature, ProviderRegistry, ProviderType, ResourceClass,
    };
    use std::io::{Cursor, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use tempfile::tempdir;
    use tungstenite::Message;

    fn png_bytes() -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn request(mode: VideoMode, source_asset_id: Option<String>) -> VideoGenerationRequest {
        VideoGenerationRequest {
            schema_version: 1,
            mode,
            prompt: "test".into(),
            negative_prompt: None,
            width: 320,
            height: 192,
            frame_count: 9,
            fps: 8,
            seed: Some(1),
            profile: PROFILE_ID.into(),
            source_asset_id,
        }
    }

    fn payload(request: VideoGenerationRequest) -> VideoJobPayload {
        VideoJobPayload {
            provider_id: PROVIDER_ID.into(),
            provider_version: "1.0.0".into(),
            provider_license: LicenseMetadata {
                status: LicenseStatus::Unknown,
                name: None,
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            request,
        }
    }

    // ---- video failover chain (mirrors the image executor) -----------------
    // Contract: a rate limit (429) or availability failure (unreachable,
    // timed out) on a chain leg runs the next manifest-declared provider in
    // the SAME attempt and returns ITS payload so promotion records the
    // provider that actually generated the output; any other error stops
    // the chain with the provider error unchanged. Chain membership and
    // order come from the provider manifest registry; each leg runs against
    // its own endpoint config.

    /// Fixture manifest for chain-building tests. Distinctive version and
    /// license prove that fallback provenance comes from the manifest data,
    /// not from module constants.
    fn chain_manifest(id: &str, classification: Classification) -> ProviderManifest {
        ProviderManifest {
            schema_version: crate::providers::PROVIDER_MANIFEST_SCHEMA_VERSION,
            provider_id: id.into(),
            display_name: id.into(),
            version: "2.0.0".into(),
            provider_type: ProviderType::VideoGeneration,
            execution_mode: match classification {
                Classification::Local => ExecutionMode::LocalHttp,
                Classification::Remote => ExecutionMode::RemoteApi,
            },
            nature: ProviderNature::Real,
            classification,
            enabled: true,
            capabilities: vec![Capability::TextToVideo],
            health_check: HealthCheckType::Manual,
            requirements: HardwareRequirements {
                min_ram_mib: None,
                recommended_ram_mib: None,
                min_vram_mib: None,
                recommended_vram_mib: None,
                gpu_required: false,
                supported_gpu_vendors: Vec::new(),
                cpu_fallback: false,
                min_disk_mib: None,
                exclusive: false,
                resource_class: ResourceClass::Minimal,
            },
            license: LicenseMetadata {
                status: LicenseStatus::Unknown,
                name: Some(format!("{id}-license")),
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            permissions: vec![Permission::Network],
        }
    }

    /// Primary endpoint plus a configured backup leg on its own port.
    fn chain_config() -> VideoProviderConfig {
        VideoProviderConfig {
            backup: Some(VideoProviderEndpoint {
                base_url: "http://127.0.0.1:8189".into(),
                timeout_seconds: 60,
            }),
            ..VideoProviderConfig::default()
        }
    }

    fn chain_candidates() -> Vec<ProviderManifest> {
        vec![
            chain_manifest(PROVIDER_ID, Classification::Local),
            chain_manifest(BACKUP_PROVIDER_ID, Classification::Local),
            chain_manifest("cloud.other", Classification::Remote),
        ]
    }

    #[test]
    fn failover_chain_is_manifest_driven_with_per_leg_endpoint_configs() {
        // The backup leg needs three things: a manifest, an execution
        // adapter, and a configured endpoint. Per-leg config plumbing: every
        // leg runs against its OWN endpoint — the image chain's
        // shared-config gap is closed here from the start.
        let chain = FailoverCommandExecutor::for_payload(
            &payload(request(VideoMode::TextToVideo, None)),
            &chain_candidates(),
            &chain_config(),
        );
        assert_eq!(chain.commands.len(), 2);
        assert_eq!(chain.commands[0].label, PROVIDER_ID);
        assert_eq!(chain.commands[0].config.base_url, "http://127.0.0.1:8188");
        assert_eq!(
            chain.commands[1].label,
            "local.comfyui.backup (offline fallback)"
        );
        // Fallback provenance metadata comes from the manifest data.
        let fallback = &chain.commands[1].payload;
        assert_eq!(fallback.provider_id, BACKUP_PROVIDER_ID);
        assert_eq!(fallback.provider_version, "2.0.0");
        assert_eq!(
            fallback.provider_license.name.as_deref(),
            Some("local.comfyui.backup-license")
        );
        // The backup leg runs against its own endpoint, not the primary's.
        let leg = &chain.commands[1].config;
        assert_eq!(leg.provider_id, BACKUP_PROVIDER_ID);
        assert_eq!(leg.base_url, "http://127.0.0.1:8189");
        assert_eq!(leg.timeout_seconds, 60);
        // `cloud.other` has no execution adapter here — running it through
        // the wrong wire protocol would falsify provenance.
        // Without a configured backup endpoint the chain stays a single
        // command even though the manifest exists.
        let chain = FailoverCommandExecutor::for_payload(
            &payload(request(VideoMode::TextToVideo, None)),
            &chain_candidates(),
            &VideoProviderConfig::default(),
        );
        assert_eq!(chain.commands.len(), 1);
        assert_eq!(chain.commands[0].payload.provider_id, PROVIDER_ID);
    }

    #[test]
    fn per_leg_endpoint_configs_resolve_and_validate() {
        // Per-leg config resolution: each provider id maps to its own
        // endpoint, unconfigured legs resolve to None (and never join the
        // chain), and backup endpoints obey the same loopback rules as the
        // primary.
        let config = chain_config();
        let primary = config.for_provider(PROVIDER_ID).unwrap();
        assert_eq!(primary.base_url, "http://127.0.0.1:8188");
        let backup = config.for_provider(BACKUP_PROVIDER_ID).unwrap();
        assert_eq!(backup.provider_id, BACKUP_PROVIDER_ID);
        assert_eq!(backup.base_url, "http://127.0.0.1:8189");
        assert_eq!(backup.timeout_seconds, 60);
        assert!(config.for_provider("cloud.other").is_none());
        assert!(
            VideoProviderConfig::default()
                .for_provider(BACKUP_PROVIDER_ID)
                .is_none()
        );
        let mut bad = chain_config();
        bad.backup = Some(VideoProviderEndpoint {
            base_url: "https://example.com".into(),
            timeout_seconds: 60,
        });
        assert!(bad.validate().is_err());
        let foreign = VideoProviderConfig {
            provider_id: "cloud.other".into(),
            ..VideoProviderConfig::default()
        };
        assert!(foreign.validate().is_err());
    }

    #[test]
    fn self_healing_retries_the_local_leg_once_when_the_engine_recovers() {
        // Mirror of the image guard: a downed local engine is restarted
        // through the runtime manager and its leg retried once before the
        // chain moves on to the backup.
        let heal_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let outcomes = std::cell::RefCell::new(vec![
            Err(VideoError::Unavailable("connection refused".into())),
            Ok(b"video".to_vec()),
        ]);
        let recorder = heal_calls.clone();
        let chain = FailoverCommandExecutor::for_payload(
            &payload(request(VideoMode::TextToVideo, None)),
            &chain_candidates(),
            &chain_config(),
        )
        .with_engine_healer(std::sync::Arc::new(move |runtime_id: &str| {
            recorder.lock().unwrap().push(runtime_id.to_string());
            true
        }));
        let outcome = chain
            .execute_chain_graph_for_tests(|_leg, _config| outcomes.borrow_mut().remove(0))
            .expect("the healed leg must succeed");
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        // Exactly one heal, on the retried leg's mapped runtime id.
        assert_eq!(
            *heal_calls.lock().unwrap(),
            vec![crate::providers::engine_runtime_id(&outcome.payload.provider_id).unwrap()]
        );
    }

    #[test]
    fn failover_trigger_covers_rate_limits_and_availability_but_not_rejections() {
        // The fresh decision the image contract reserved: local video
        // runners fail by availability, so the widened trigger is 429 +
        // Unavailable + Timeout — a down primary is exactly what the offline
        // backup absorbs. Request-shaped rejections and other 5xx stay
        // terminal: they would fail on every leg / belong to the job-level
        // retry path.
        let run = |outcomes: std::cell::RefCell<Vec<Result<Vec<u8>, VideoError>>>,
                   calls: &std::cell::RefCell<Vec<String>>| {
            let chain = FailoverCommandExecutor::for_payload(
                &payload(request(VideoMode::TextToVideo, None)),
                &chain_candidates(),
                &chain_config(),
            );
            chain.execute_chain_graph_for_tests(|leg, _config| {
                calls.borrow_mut().push(leg.provider_id.clone());
                outcomes.borrow_mut().remove(0)
            })
        };
        for error in [
            VideoError::Server(429),
            VideoError::Unavailable("connection refused".into()),
            VideoError::Timeout,
        ] {
            let calls = std::cell::RefCell::new(Vec::new());
            let outcomes = std::cell::RefCell::new(vec![Err(error), Ok(b"video".to_vec())]);
            let outcome = run(outcomes, &calls).unwrap();
            assert_eq!(
                calls.into_inner(),
                vec![PROVIDER_ID.to_string(), BACKUP_PROVIDER_ID.to_string()]
            );
            assert_eq!(outcome.payload.provider_id, BACKUP_PROVIDER_ID);
        }
        for error in [
            VideoError::Rejected(403),
            VideoError::Server(500),
            VideoError::Malformed("bad output".into()),
        ] {
            let calls = std::cell::RefCell::new(Vec::new());
            let outcomes = std::cell::RefCell::new(vec![Err(error), Ok(b"video".to_vec())]);
            let returned = run(outcomes, &calls).unwrap_err();
            assert_eq!(calls.into_inner(), vec![PROVIDER_ID.to_string()]);
            assert!(!matches!(returned, VideoError::FailoverExhausted { .. }));
        }
    }

    #[test]
    fn failover_executor_runs_every_leg_with_its_own_endpoint_config() {
        // Three legs with distinct endpoints: availability on the first,
        // rate limit on the second, success on the third. Provenance records
        // the leg that produced the bytes and every run call received ITS
        // leg's endpoint config.
        let calls = std::cell::RefCell::new(Vec::new());
        let outcomes = std::cell::RefCell::new(vec![
            Err(VideoError::Timeout),
            Err(VideoError::Server(429)),
            Ok(b"video".to_vec()),
        ]);
        let leg = |id: &str, port: u16| FailoverCommand {
            label: id.into(),
            payload: VideoJobPayload {
                provider_id: id.into(),
                ..payload(request(VideoMode::TextToVideo, None))
            },
            config: VideoProviderConfig {
                base_url: format!("http://127.0.0.1:{port}"),
                ..VideoProviderConfig::default()
            },
        };
        let executor = FailoverCommandExecutor::new(leg("one", 8188))
            .then(leg("two", 8189))
            .then(leg("three", 8190));
        let outcome = executor
            .execute_chain_graph_for_tests(|payload, config| {
                calls
                    .borrow_mut()
                    .push(format!("{}@{}", payload.provider_id, config.base_url));
                outcomes.borrow_mut().remove(0)
            })
            .unwrap();
        assert_eq!(
            calls.into_inner(),
            vec![
                "one@http://127.0.0.1:8188".to_string(),
                "two@http://127.0.0.1:8189".to_string(),
                "three@http://127.0.0.1:8190".to_string(),
            ]
        );
        assert_eq!(outcome.bytes, b"video".to_vec());
        assert_eq!(outcome.payload.provider_id, "three");
        assert_eq!(
            outcome.failed_over_from().as_deref(),
            Some("one (local video provider timed out) → two (429 rate limited)")
        );
    }

    #[test]
    fn a_quota_hint_survives_the_failover_chain() {
        // The chain is tried first, and the reset a limited leg named must
        // outlive it: the terminal error is whichever leg fell last and knows
        // nothing about the window. Without the carried hint the scheduler
        // would park for its default instead of the provider's own reset.
        let outcomes = std::cell::RefCell::new(vec![
            Err(VideoError::QuotaExhausted {
                retry_after_seconds: Some(40),
                message: "video provider quota exhausted (HTTP 429).".into(),
            }),
            Err(VideoError::QuotaExhausted {
                retry_after_seconds: Some(900),
                message: "video provider quota exhausted (HTTP 429).".into(),
            }),
        ]);
        let leg = |id: &str| FailoverCommand {
            label: id.into(),
            payload: VideoJobPayload {
                provider_id: id.into(),
                ..payload(request(VideoMode::TextToVideo, None))
            },
            config: VideoProviderConfig::default(),
        };
        let error = FailoverCommandExecutor::new(leg("one"))
            .then(leg("two"))
            .execute_chain_graph_for_tests(|_payload, _config| outcomes.borrow_mut().remove(0))
            .unwrap_err();
        assert_eq!(error.retry_after_seconds(), Some(900));
        // The terminal error is the last leg, which may not be the limited one;
        // the scheduler reads the quota state from the trail for that reason.
        assert!(!error.rate_limited());
        assert!(error.retryable());
        let VideoError::FailoverExhausted {
            failures,
            retry_after_seconds,
        } = &error
        else {
            panic!("unexpected error: {error:?}");
        };
        assert_eq!(*retry_after_seconds, Some(900));
        assert_eq!(
            failures.first().map(|failure| failure.kind),
            Some(ProviderFailureKind::RateLimited),
            "a refused leg is a failover step, not a terminal error"
        );
        // The chain stepped past the refusal to the next provider.
        assert_eq!(failures.len(), 2);
    }

    #[test]
    fn a_video_429_becomes_a_quota_refusal_with_the_providers_wait() {
        // A bare 429 states no window, so the error says so instead of
        // inventing a wait; the scheduler then parks for its default.
        let bare = quota_rejection(None);
        assert!(bare.rate_limited());
        assert_eq!(bare.retry_after_seconds(), None);
        assert!(
            bare.to_string()
                .contains("did not say when the quota resets")
        );

        let stated = quota_rejection(Some(45));
        assert_eq!(stated.retry_after_seconds(), Some(45));
        assert!(stated.to_string().contains("45s"), "{stated}");
        assert!(
            stated
                .to_string()
                .contains("video provider quota exhausted")
        );
        // A refusal is never a generic 5xx, so nothing treats it as transient.
        assert!(!matches!(stated, VideoError::Server(_)));
    }

    #[test]
    fn failover_executor_exhausts_the_chain_with_structured_records() {
        // The trail is machine-readable on video too: one ProviderFailure
        // record per abandoned provider (id, label, kind, detail), display
        // derived from the records, and the exhausted chain stays retryable.
        let outcomes = std::cell::RefCell::new(vec![
            Err(VideoError::Server(429)),
            Err(VideoError::Timeout),
            Err(VideoError::Unavailable("service is disabled".into())),
        ]);
        let leg = |id: &str| FailoverCommand {
            label: id.into(),
            payload: VideoJobPayload {
                provider_id: id.into(),
                ..payload(request(VideoMode::TextToVideo, None))
            },
            config: VideoProviderConfig::default(),
        };
        let error = FailoverCommandExecutor::new(leg("one"))
            .then(leg("two"))
            .then(leg("three"))
            .execute_chain_graph_for_tests(|_payload, _config| outcomes.borrow_mut().remove(0))
            .unwrap_err();
        let VideoError::FailoverExhausted { failures, .. } = &error else {
            panic!("unexpected error: {error:?}");
        };
        assert_eq!(
            failures,
            &vec![
                ProviderFailure {
                    provider_id: "one".into(),
                    label: "one".into(),
                    kind: ProviderFailureKind::RateLimited,
                    detail: "429 rate limited".into(),
                },
                ProviderFailure {
                    provider_id: "two".into(),
                    label: "two".into(),
                    kind: ProviderFailureKind::Availability,
                    detail: "local video provider timed out".into(),
                },
                ProviderFailure {
                    provider_id: "three".into(),
                    label: "three".into(),
                    kind: ProviderFailureKind::Terminal,
                    detail: "local video provider unavailable: service is disabled".into(),
                },
            ]
        );
        // Display is derived from the records — the pinned trail format plus
        // the derived recovery guidance (rate limit + unreachable offline
        // engine + disabled provider, in record order).
        assert_eq!(
            error.to_string(),
            "video provider failover exhausted: one (429 rate limited) → two (local video provider timed out) → three (local video provider unavailable: service is disabled) Recovery: a provider is rate limited — wait a few minutes for its quota to reset, then retry; the offline engine is not reachable — start it from the Providers page; a provider is disabled — enable it in AI Settings → Providers."
        );
        assert!(error.retryable(), "{error}");
    }

    #[test]
    fn video_payload_validation_follows_the_manifest_version_grammar() {
        // Mirrors the image chain: versions move with manifests, so the
        // persisted-metadata check validates the version shape instead of
        // pinning one constant. Provider ids stay restricted to providers
        // with an execution adapter.
        let mut accepted = payload(request(VideoMode::TextToVideo, None));
        accepted.provider_version = "2.3.4".into();
        assert!(validate_payload(&accepted).is_ok());
        let mut backup = payload(request(VideoMode::TextToVideo, None));
        backup.provider_id = BACKUP_PROVIDER_ID.into();
        assert!(validate_payload(&backup).is_ok());
        for version in ["banana", "1.0", "1.0.0.0", ""] {
            let mut rejected = payload(request(VideoMode::TextToVideo, None));
            rejected.provider_version = version.into();
            assert!(validate_payload(&rejected).is_err(), "{version:?}");
        }
        let mut foreign = payload(request(VideoMode::TextToVideo, None));
        foreign.provider_id = "cloud.other".into();
        assert!(validate_payload(&foreign).is_err());
    }
    #[test]
    fn endpoint_and_request_are_strict() {
        let config = VideoProviderConfig::default();
        for value in [
            "https://127.0.0.1:8188",
            "http://localhost:8188",
            "http://127.0.0.1",
            "http://127.0.0.1:8188/x",
            "http://u@127.0.0.1:8188",
            "http://127.0.0.1:8188?q=1",
        ] {
            let mut bad = config.clone();
            bad.base_url = value.into();
            assert!(bad.validate().is_err(), "accepted {value}");
        }
        let request = VideoGenerationRequest {
            schema_version: 1,
            mode: VideoMode::TextToVideo,
            prompt: "test".into(),
            negative_prompt: None,
            width: 320,
            height: 192,
            frame_count: 9,
            fps: 8,
            seed: Some(1),
            profile: PROFILE_ID.into(),
            source_asset_id: None,
        };
        assert!(request.clone().normalize().is_ok());
        let mut bad_frames = request.clone();
        bad_frames.frame_count = 8;
        assert!(bad_frames.normalize().is_err());
        let mut excessive_workload = request.clone();
        excessive_workload.width = 832;
        excessive_workload.height = 480;
        excessive_workload.frame_count = 81;
        assert!(excessive_workload.normalize().is_err());
        let mut bad = request.clone();
        bad.mode = VideoMode::ImageToVideo;
        assert!(bad.normalize().is_err());
        let mut value = serde_json::to_value(request).unwrap();
        value["workflow"] = serde_json::json!({});
        assert!(serde_json::from_value::<VideoGenerationRequest>(value).is_err());
        assert!(safe_prompt_id("018f47d2-9b8c-7a11-8000-123456789abc"));
        assert!(!safe_prompt_id("../../history"));
        assert!(safe_filename("clip.mp4"));
        assert!(!safe_filename("../clip.mp4"));
        assert!(safe_subfolder("safe/nested"));
        assert!(!safe_subfolder("safe/../nested"));
        assert!(!safe_subfolder("safe//nested"));
    }
    #[test]
    fn disabled_provider_is_neither_reachable_nor_compatible() {
        let state = provider_state(&VideoProviderConfig::default());
        assert!(!state.reachable && !state.compatible);
    }

    #[test]
    fn reachable_comfyui_without_owned_nodes_is_incompatible() {
        // Shared mock endpoint (see the test-support crate), routed by
        // request line exactly like the old inline stub.
        let server = test_support::MockHttpServer::serve_with(3, |_index, request| {
            let body = if request.request_line().starts_with("GET /system_stats ") {
                r#"{"system":{},"devices":[]}"#
            } else {
                "{}"
            };
            test_support::ok_response(body.as_bytes())
        });
        let config = VideoProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            ..VideoProviderConfig::default()
        };
        let state = provider_state(&config);
        assert!(state.reachable);
        assert!(!state.compatible);
        assert!(state.detail.unwrap().contains("stock node"));
    }

    #[test]
    fn source_validation_is_read_only_managed_and_image_only() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Video").unwrap();
        let masters = project.root.join("assets/masters");
        fs::create_dir_all(&masters).unwrap();
        let id = Uuid::now_v7().to_string();
        let path = masters.join(format!("{id}.png"));
        let png = png_bytes();
        fs::write(&path, &png).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&png));
        project.with_db(|db| db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind) VALUES (?1,?2,'source.png',?3,?4,?5,1,'ready','image')", rusqlite::params![id, project.manifest.project_id, path.to_string_lossy(), png.len(), checksum]).map(|_| ())).unwrap();
        let before = fs::read(&path).unwrap();
        let source = validate_source(
            &project,
            &request(VideoMode::ImageToVideo, Some(id.clone())),
        )
        .unwrap()
        .unwrap();
        assert_eq!(source.bytes, before);
        assert_eq!(fs::read(&path).unwrap(), before);
        project
            .with_db(|db| {
                db.execute("UPDATE assets SET checksum='00' WHERE asset_id=?1", [&id])
                    .map(|_| ())
            })
            .unwrap();
        assert!(
            validate_source(
                &project,
                &request(VideoMode::ImageToVideo, Some(id.clone()))
            )
            .is_err()
        );
        fs::write(&path, b"corrupt").unwrap();
        let corrupt_checksum = format!("{:x}", Sha256::digest(b"corrupt"));
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE assets SET checksum=?1 WHERE asset_id=?2",
                    rusqlite::params![corrupt_checksum, id],
                )
                .map(|_| ())
            })
            .unwrap();
        assert!(
            validate_source(
                &project,
                &request(VideoMode::ImageToVideo, Some(id.clone()))
            )
            .is_err()
        );
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE assets SET media_kind='video' WHERE asset_id=?1",
                    [&id],
                )
                .map(|_| ())
            })
            .unwrap();
        assert!(validate_source(&project, &request(VideoMode::ImageToVideo, Some(id))).is_err());
        assert!(generation_staging(&project, "../escape").is_err());
    }

    #[test]
    fn comfyui_absent_history_submits_polls_and_downloads() {
        const PROMPT_ID: &str = "018f47d2-9b8c-7a11-8000-123456789abc";
        let video = crate::video_validation::structural_fixture();
        let expected_video = video.clone();
        let job_id = Uuid::now_v7().to_string();
        let expected_job_id = job_id.clone();
        // Shared mock endpoint (see the test-support crate): one canned
        // response per scripted ComfyUI call, with the same per-request
        // assertions the old inline stub made.
        let server = test_support::MockHttpServer::serve_with(6, move |request_number, request| {
            let response = match request_number {
                0 => {
                    assert_eq!(request.request_line(), "GET /system_stats HTTP/1.1");
                    br#"{"system":{},"devices":[]}"#.to_vec()
                }
                1 => {
                    assert_eq!(request.request_line(), "GET /object_info HTTP/1.1");
                    serde_json::to_vec(&object_info_fixture()).unwrap()
                }
                2 => {
                    assert_eq!(request.request_line(), "GET /history HTTP/1.1");
                    b"{}".to_vec()
                }
                3 => {
                    assert_eq!(request.request_line(), "POST /prompt HTTP/1.1");
                    let value: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
                    assert_eq!(value["client_id"], expected_job_id);
                    assert_eq!(value["prompt"], expected_graph(&expected_job_id));
                    format!(r#"{{"prompt_id":"{PROMPT_ID}"}}"#).into_bytes()
                }
                4 => {
                    assert_eq!(
                        request.request_line(),
                        format!("GET /history/{PROMPT_ID} HTTP/1.1")
                    );
                    format!(r#"{{"{PROMPT_ID}":{{"status":{{"completed":true,"status_str":"success"}},"outputs":{{"11":{{"images":[{{"filename":"clip.mp4","subfolder":"nexora/jobs","type":"output"}}]}}}}}}}}"#).into_bytes()
                }
                _ => {
                    assert_eq!(
                        request.request_line(),
                        "GET /view?filename=clip.mp4&subfolder=nexora%2Fjobs&type=output HTTP/1.1"
                    );
                    expected_video.clone()
                }
            };
            test_support::ok_response(&response)
        });
        let config = VideoProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 5,
            ..VideoProviderConfig::default()
        };
        let result = execute_http_with_progress(
            &job_id,
            &payload(request(VideoMode::TextToVideo, None)),
            None,
            &config,
            None,
        )
        .unwrap();
        assert_eq!(result, video);
        server.join();
    }

    /// End to end through the worker's claim boundary: a queued video payload
    /// is refused before dispatch because there is no canonical ComfyUI
    /// execution evidence. Configuration and procedural compatibility checks
    /// remain diagnostic and cannot admit it.
    #[test]
    fn the_worker_refuses_video_without_canonical_execution_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Video").unwrap();
        let job_id = uuid::Uuid::now_v7().to_string();
        let payload_json =
            serde_json::to_string(&payload(request(VideoMode::TextToVideo, None))).unwrap();
        let stamp = now_ms();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts,attempt_count) VALUES (?1,'video.generate','queued',?2,?3,?3,2,0)",
                    rusqlite::params![job_id, payload_json, stamp],
                )
                .map(|_| ())
            })
            .unwrap();
        let ran = crate::jobs::tick_with_configs(
            &project,
            "worker",
            crate::jobs::TickInputs {
                video_config: Some(&VideoProviderConfig::default()),
                ..Default::default()
            },
        )
        .expect("an unadmitted video job must receive a mapped refusal");
        assert!(ran, "the queued video job must be claimed and refused");

        let (status, completions, error): (String, i64, Option<String>) = project
            .with_db(|db| {
                Ok((
                    db.query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT error_code || ': ' || error_message FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(status.as_str(), "failed");
        assert_eq!(completions, 0);
        let error = error.unwrap_or_default();
        assert!(
            error.contains("provider_readiness_unknown"),
            "the worker refusal must stay canonical: {error}"
        );
    }

    #[test]
    fn comfyui_completed_matching_history_skips_submit_and_downloads() {
        const PROMPT_ID: &str = "6c6f528f-da84-4a47-a7d3-5c575b9dbc0a";
        let video = crate::video_validation::structural_fixture();
        let expected_video = video.clone();
        let job_id = "01a00019-98e0-7a40-be92-d64cc2f752f4".to_owned();
        let expected_job_id = job_id.clone();
        // Shared mock endpoint (see the test-support crate): one canned
        // response per scripted ComfyUI call, with the same per-request
        // assertions the old inline stub made.
        let server = test_support::MockHttpServer::serve_with(4, move |request_number, request| {
            let response = match request_number {
                0 => {
                    assert_eq!(request.request_line(), "GET /system_stats HTTP/1.1");
                    br#"{"system":{},"devices":[]}"#.to_vec()
                }
                1 => {
                    assert_eq!(request.request_line(), "GET /object_info HTTP/1.1");
                    serde_json::to_vec(&object_info_fixture()).unwrap()
                }
                2 => {
                    assert_eq!(request.request_line(), "GET /history HTTP/1.1");
                    serde_json::to_vec(&serde_json::json!({
                        (PROMPT_ID): {
                            "prompt": [17, PROMPT_ID, {}, {"client_id":expected_job_id}, [OUTPUT_NODE_ID]],
                            "status":{"completed":true,"status_str":"success"},
                            "outputs":{"11":{"images":[{"filename":"clip.mp4","subfolder":"","type":"output"}]}}
                        }
                    }))
                    .unwrap()
                }
                _ => {
                    assert_eq!(
                        request.request_line(),
                        "GET /view?filename=clip.mp4&subfolder=&type=output HTTP/1.1"
                    );
                    expected_video.clone()
                }
            };
            test_support::ok_response(&response)
        });
        let config = VideoProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 5,
            ..VideoProviderConfig::default()
        };
        let result = execute_http_with_progress(
            &job_id,
            &payload(request(VideoMode::TextToVideo, None)),
            None,
            &config,
            None,
        )
        .unwrap();
        assert_eq!(result, video);
        server.join();
    }

    // ---- live ComfyUI queue progress --------------------------------------
    // Contract: while a submitted prompt generates, its queue progress
    // streams into the progress sink (ComfyUI exposes no percent over REST —
    // the WebSocket is the only source), the render flow is untouched, and a
    // provider whose /ws is missing or broken degrades to milestone-only
    // progress without failing the job.

    struct CapturedRequest {
        request_line: String,
        body: Vec<u8>,
    }

    impl CapturedRequest {
        fn request_line(&self) -> &str {
            &self.request_line
        }

        fn body(&self) -> &[u8] {
            &self.body
        }
    }

    /// One scripted ComfyUI HTTP exchange: matched on the exact request
    /// line, consumed once, answering with the raw body.
    type ScriptEntry = Option<(
        &'static str,
        Box<dyn FnOnce(&CapturedRequest) -> Vec<u8> + Send>,
    )>;

    fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let count = stream.read(&mut buffer).expect("mock request read failed");
            assert!(count > 0, "connection closed before a full request arrived");
            request.extend_from_slice(&buffer[..count]);
            if let Some(header_end) = request.windows(4).position(|value| value == b"\r\n\r\n") {
                let content_length = String::from_utf8_lossy(&request[..header_end])
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>())
                            .and_then(Result::ok)
                    })
                    .unwrap_or(0);
                if request.len() >= header_end + 4 + content_length {
                    let request_line = String::from_utf8_lossy(&request)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    return CapturedRequest {
                        request_line,
                        body: request[header_end + 4..].to_vec(),
                    };
                }
            }
        }
    }

    fn is_ws_upgrade(stream: &TcpStream) -> bool {
        let mut probe = [0_u8; 16];
        for _ in 0..50 {
            match stream.peek(&mut probe) {
                Ok(0) => return false,
                Ok(count) if count >= 7 => return probe[..count].starts_with(b"GET /ws"),
                Ok(_) => thread::sleep(Duration::from_millis(2)),
                Err(_) => return false,
            }
        }
        false
    }

    /// Dual-protocol ComfyUI mock on ONE port: the WebSocket upgrade (which
    /// lands on the same base URL as the HTTP API) and the scripted HTTP
    /// exchanges interleave in any order — peek-routing sends `/ws` to a
    /// real tungstenite server that pushes `frames` and then holds the
    /// connection, everything else is served from `entries`. Entries match
    /// on the exact request line and are consumed once, so a script
    /// mismatch surfaces as "mock endpoint never received ...".
    fn serve_comfyui_with_stream(
        entries: Vec<ScriptEntry>,
        frames: Vec<String>,
        gate: Option<std::sync::mpsc::Sender<()>>,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let total = entries.len() + 1;
            let entries = std::sync::Arc::new(std::sync::Mutex::new(entries));
            let mut frames = Some(frames);
            let mut gate = Some(gate);
            // Every connection is served on its OWN thread. The gated history
            // handler blocks until the WebSocket frames are sent, so serving
            // connections sequentially deadlocked whenever the history
            // request was accepted before the WS upgrade — the accept order
            // is scheduler-dependent and the frames then never arrived (the
            // flake). Per-connection threads make the interleave irrelevant.
            let mut workers = Vec::new();
            for _ in 0..total {
                let (mut stream, _) = listener.accept().expect("mock endpoint accept failed");
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                if is_ws_upgrade(&stream) {
                    let mut socket = tungstenite::accept(stream).unwrap();
                    let frames = frames.take().expect("second websocket upgrade");
                    let gate = gate.take().expect("second websocket upgrade");
                    workers.push(thread::spawn(move || {
                        for frame in frames {
                            socket.send(Message::text(frame)).unwrap();
                        }
                        if let Some(gate) = gate {
                            gate.send(()).unwrap();
                        }
                        while socket.read().is_ok() {}
                    }));
                    continue;
                }
                let entries = entries.clone();
                workers.push(thread::spawn(move || {
                    let captured = read_http_request(&mut stream);
                    let (_, call) = entries
                        .lock()
                        .unwrap()
                        .iter_mut()
                        .find(|slot| {
                            slot.as_ref()
                                .is_some_and(|(needle, _)| *needle == captured.request_line())
                        })
                        .and_then(Option::take)
                        .unwrap_or_else(|| {
                            panic!("unexpected request: {}", captured.request_line())
                        });
                    let response = test_support::ok_response(&call(&captured));
                    stream.write_all(&response).unwrap();
                }));
            }
            for worker in workers {
                worker.join().unwrap();
            }
            if let Some((needle, _)) = entries.lock().unwrap().iter().flatten().next() {
                panic!("script entry never served: {needle}");
            }
        });
        (base_url, handle)
    }

    /// History's completed-entry shape for `prompt_id` (mirrors the HTTP-only
    /// fixtures above).
    fn completed_history(prompt_id: &str) -> String {
        format!(
            r#"{{"{prompt_id}":{{"status":{{"completed":true,"status_str":"success"}},"outputs":{{"11":{{"images":[{{"filename":"clip.mp4","subfolder":"nexora/jobs","type":"output"}}]}}}}}}}}"#
        )
    }

    #[test]
    fn comfyui_queue_progress_streams_while_history_completes() {
        // End-to-end wiring: the submitted prompt's ComfyUI WebSocket events
        // land in the sink DURING the render (the first history lookup is
        // gated until the frames arrive), and the normal download flow is
        // untouched.
        const PROMPT_ID: &str = "018f47d2-9b8c-7a11-8000-fedcba987654";
        let video = crate::video_validation::structural_fixture();
        let expected_video = video.clone();
        let job_id = Uuid::now_v7().to_string();
        let expected_job_id = job_id.clone();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        let history_gate = gate_rx;
        let prompt_body_id = expected_job_id.clone();
        let entries: Vec<ScriptEntry> = vec![
            Some((
                "GET /system_stats HTTP/1.1",
                Box::new(|_| br#"{"system":{},"devices":[]}"#.to_vec()),
            )),
            Some((
                "GET /object_info HTTP/1.1",
                Box::new(|_| serde_json::to_vec(&object_info_fixture()).unwrap()),
            )),
            Some(("GET /history HTTP/1.1", Box::new(|_| b"{}".to_vec()))),
            Some((
                "POST /prompt HTTP/1.1",
                Box::new(move |request: &CapturedRequest| {
                    let value: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
                    assert_eq!(value["client_id"], prompt_body_id);
                    assert_eq!(value["prompt"], expected_graph(&prompt_body_id));
                    format!(r#"{{"prompt_id":"{PROMPT_ID}"}}"#).into_bytes()
                }),
            )),
            Some((
                // Gated: the history lookup that completes the render waits
                // until the WebSocket frames have been delivered, so the
                // streamed percent is provably live before the guard drops.
                "GET /history/018f47d2-9b8c-7a11-8000-fedcba987654 HTTP/1.1",
                Box::new(move |_: &CapturedRequest| {
                    // Hang failsafe only — the claim under test is the
                    // ORDERING (history completion waits for the WebSocket
                    // frames), which the gate itself proves. The bound just
                    // stops a broken run from hanging the suite, so it must
                    // tolerate OS scheduling stalls under parallel load
                    // (observed: a 5s bound expired while the frames were
                    // still in flight and failed the test spuriously).
                    history_gate
                        .recv_timeout(Duration::from_secs(30))
                        .expect("queue progress frames never arrived");
                    completed_history(PROMPT_ID).into_bytes()
                }),
            )),
            Some((
                "GET /view?filename=clip.mp4&subfolder=nexora%2Fjobs&type=output HTTP/1.1",
                Box::new(move |_: &CapturedRequest| expected_video.clone()),
            )),
        ];
        // Same wire messages the ComfyUI docs define: `executing` marks the
        // running node, `progress` carries its value/max fraction.
        let frames = vec![
            serde_json::json!({"type":"executing","data":{"prompt_id":PROMPT_ID,"node":"8"}})
                .to_string(),
            serde_json::json!({"type":"progress","data":{"prompt_id":PROMPT_ID,"node":"8","value":2,"max":4}})
                .to_string(),
        ];
        let (base_url, server) = serve_comfyui_with_stream(entries, frames, Some(gate_tx));
        // The gated history request deliberately outlives the WebSocket
        // frames, so the per-request timeout must not race their delivery:
        // under parallel test load the frames can arrive seconds late, and a
        // 5s client timeout then failed the test with VideoError::Timeout
        // (the observed flake). No claim here is about the timeout value —
        // the timeout behaviour has its own tests — so give the scenario
        // generous headroom and let the gate (30s) bound the run.
        let config = VideoProviderConfig {
            enabled: true,
            base_url,
            timeout_seconds: 60,
            ..VideoProviderConfig::default()
        };
        let sink = crate::comfy_progress::ProgressSink::new();
        let result = execute_http_with_progress(
            &job_id,
            &payload(request(VideoMode::TextToVideo, None)),
            None,
            &config,
            Some(sink.clone()),
        )
        .unwrap();
        assert_eq!(result, video);
        // 0 finished + (2/4) of node 8 out of 11 nodes = 5% generation,
        // mapped into the job band as 5 + 5*50/100 = 7.
        assert_eq!(sink.get(), 7);
        server.join().unwrap();
    }

    #[test]
    fn comfyui_without_progress_socket_keeps_milestone_progress_only() {
        // Degradation contract: a provider whose /ws answers with anything
        // but a WebSocket handshake must not disturb the render — the job
        // completes with its bytes and the sink never moves. (The mock's
        // request-line matching is order-independent because the upgrade
        // request races the script.)
        const PROMPT_ID: &str = "6c6f528f-da84-4a47-a7d3-5c575b9dbc0a";
        let video = crate::video_validation::structural_fixture();
        let expected_video = video.clone();
        let job_id = Uuid::now_v7().to_string();
        let expected_job_id = job_id.clone();
        let server = test_support::MockHttpServer::serve_with(7, move |_, request| {
            let response = match request.request_line() {
                "GET /system_stats HTTP/1.1" => br#"{"system":{},"devices":[]}"#.to_vec(),
                "GET /object_info HTTP/1.1" => serde_json::to_vec(&object_info_fixture()).unwrap(),
                "GET /history HTTP/1.1" => b"{}".to_vec(),
                "POST /prompt HTTP/1.1" => {
                    let value: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
                    assert_eq!(value["client_id"], expected_job_id);
                    format!(r#"{{"prompt_id":"{PROMPT_ID}"}}"#).into_bytes()
                }
                line if line.starts_with("GET /ws") => {
                    // No WebSocket here: an HTTP error, like any provider
                    // without queue-event support.
                    return test_support::response("HTTP/1.1 400 Bad Request", &[], b"");
                }
                line if line.starts_with("GET /history/") => {
                    completed_history(PROMPT_ID).into_bytes()
                }
                "GET /view?filename=clip.mp4&subfolder=nexora%2Fjobs&type=output HTTP/1.1" => {
                    expected_video.clone()
                }
                line => panic!("unexpected request: {line}"),
            };
            test_support::ok_response(&response)
        });
        let config = VideoProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 5,
            ..VideoProviderConfig::default()
        };
        let sink = crate::comfy_progress::ProgressSink::new();
        let result = execute_http_with_progress(
            &job_id,
            &payload(request(VideoMode::TextToVideo, None)),
            None,
            &config,
            Some(sink.clone()),
        )
        .unwrap();
        assert_eq!(result, video);
        assert_eq!(sink.get(), 0, "no queue events — no streamed progress");
        server.join();
    }

    fn object_info_fixture() -> serde_json::Value {
        let types = |values: &[(&str, &str)]| {
            values
                .iter()
                .map(|(name, kind)| ((*name).to_string(), serde_json::json!([kind])))
                .collect::<serde_json::Map<_, _>>()
        };
        serde_json::json!({
            "UNETLoader": {"output_node":false,"output":["MODEL"],"input":{"required":{"unet_name":[[DIFFUSION_MODEL]],"weight_dtype":[["default","fp8_e4m3fn"]]}}},
            "CLIPLoader": {"output_node":false,"output":["CLIP"],"input":{"required":{"clip_name":[[TEXT_ENCODER_MODEL]],"type":[["stable_diffusion","wan"]]},"optional":{"device":[["default","cpu"]]}}},
            "VAELoader": {"output_node":false,"output":["VAE"],"input":{"required":{"vae_name":[[VAE_MODEL]]}}},
            "CLIPTextEncode": {"output_node":false,"output":["CONDITIONING"],"input":{"required":types(&[("text","STRING"),("clip","CLIP")])}},
            "ModelSamplingSD3": {"output_node":false,"output":["MODEL"],"input":{"required":types(&[("model","MODEL"),("shift","FLOAT")])}},
            "EmptyHunyuanLatentVideo": {"output_node":false,"output":["LATENT"],"input":{"required":types(&[("width","INT"),("height","INT"),("length","INT"),("batch_size","INT")])}},
            "KSampler": {"output_node":false,"output":["LATENT"],"input":{"required":{
                "model":["MODEL"],"seed":["INT"],"steps":["INT"],"cfg":["FLOAT"],
                "sampler_name":[["euler","uni_pc"]],"scheduler":[["normal","simple"]],
                "positive":["CONDITIONING"],"negative":["CONDITIONING"],"latent_image":["LATENT"],"denoise":["FLOAT"]}}},
            "VAEDecode": {"output_node":false,"output":["IMAGE"],"input":{"required":types(&[("samples","LATENT"),("vae","VAE")])}},
            "CreateVideo": {"output_node":false,"output":["VIDEO"],"input":{"required":types(&[("images","IMAGE"),("fps","FLOAT")])}},
            "SaveVideo": {"output_node":true,"output":["VIDEO"],"input":{"required":{
                "video":["VIDEO"],"filename_prefix":["STRING"],"format":["COMBO",{"options":["auto","mp4"]}],"codec":["COMFY_DYNAMICCOMBO_V3",{"options":[{"key":"auto","inputs":{"required":{}}},{"key":"h264","inputs":{"required":{}}}]}]}}}
        })
    }

    fn expected_graph(job_id: &str) -> serde_json::Value {
        serde_json::json!({
            "1":{"class_type":"UNETLoader","inputs":{"unet_name":DIFFUSION_MODEL,"weight_dtype":"default"}},
            "2":{"class_type":"ModelSamplingSD3","inputs":{"model":["1",0],"shift":8.0}},
            "3":{"class_type":"CLIPLoader","inputs":{"clip_name":TEXT_ENCODER_MODEL,"type":"wan","device":"cpu"}},
            "4":{"class_type":"VAELoader","inputs":{"vae_name":VAE_MODEL}},
            "5":{"class_type":"CLIPTextEncode","inputs":{"text":"test","clip":["3",0]}},
            "6":{"class_type":"CLIPTextEncode","inputs":{"text":"","clip":["3",0]}},
            "7":{"class_type":"EmptyHunyuanLatentVideo","inputs":{"width":320,"height":192,"length":9,"batch_size":1}},
            "8":{"class_type":"KSampler","inputs":{"model":["2",0],"seed":1,"steps":4,"cfg":6.0,"sampler_name":"uni_pc","scheduler":"simple","positive":["5",0],"negative":["6",0],"latent_image":["7",0],"denoise":1.0}},
            "9":{"class_type":"VAEDecode","inputs":{"samples":["8",0],"vae":["4",0]}},
            "10":{"class_type":"CreateVideo","inputs":{"images":["9",0],"fps":8.0}},
            "11":{"class_type":"SaveVideo","inputs":{"video":["10",0],"filename_prefix":format!("nexora-{job_id}"),"format":"mp4","codec":"h264"}}
        })
    }

    #[test]
    fn valid_structural_video_promotes_with_checksum_provenance_and_reopens() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("project");
        let project = ProjectState::create(&root, "Video").unwrap();
        let source_id = Uuid::now_v7().to_string();
        let source_path = project
            .root
            .join("assets/masters")
            .join(format!("{source_id}.png"));
        fs::create_dir_all(source_path.parent().unwrap()).unwrap();
        fs::write(&source_path, b"source").unwrap();
        project.with_db(|db| db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind) VALUES (?1,?2,'source.png',?3,6,'source',1,'ready','image')", rusqlite::params![source_id, project.manifest.project_id, source_path.to_string_lossy()]).map(|_| ())).unwrap();
        let job_id = Uuid::now_v7().to_string();
        project.with_db(|db| db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'video.generate','running','{}',1,1,2,1,'worker')", [&job_id]).map(|_| ())).unwrap();
        let bytes = crate::video_validation::structural_fixture();
        let generation_request = request(VideoMode::ImageToVideo, Some(source_id.clone()));
        let output = stage_and_validate(&project, &job_id, &generation_request, &bytes).unwrap();
        let wrong_fps = VideoGenerationRequest {
            fps: 9,
            ..generation_request.clone()
        };
        assert!(stage_and_validate(&project, &job_id, &wrong_fps, &bytes).is_err());
        assert!(
            promote(
                &project,
                &job_id,
                "worker",
                &payload(generation_request),
                &output
            )
            .unwrap()
        );
        purge_staging(&project, &job_id);
        let result = get_result(&project, &job_id).unwrap();
        assert_eq!(result.asset_ids.len(), 1);
        // The leg writes the asset rows and the `completed` transition in one
        // transaction; the worker must not report it again.
        let completions: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(completions, 1, "a promoted video job is completed once");
        // Same guard as the image leg: the worker repeats nothing after the leg
        // wrote its single completion (a second one is an illegal transition).
        assert!(!crate::jobs::tick(&project, "worker").unwrap());
        let completions_after: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            completions_after, 1,
            "the worker must not complete an already-completed row again"
        );
        let asset_id = result.asset_ids[0].clone();
        let stored: (String, String, String, i64, i64, i64) = project.with_db(|db| db.query_row("SELECT media_kind,validation_level,checksum,media_width,media_height,(SELECT COUNT(*) FROM asset_provenance WHERE asset_id=assets.asset_id AND generating_job_id=?2 AND parent_asset_id=?3) FROM assets WHERE asset_id=?1", rusqlite::params![asset_id, job_id, source_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)))).unwrap();
        assert_eq!(
            (
                stored.0.as_str(),
                stored.1.as_str(),
                stored.3,
                stored.4,
                stored.5
            ),
            ("video", "structural", 320, 192, 1)
        );
        assert_eq!(stored.2, format!("{:x}", Sha256::digest(&bytes)));
        let (model, settings): (String, String) = project.with_db(|db| db.query_row(
            "SELECT model_identifier,generation_settings_json FROM asset_provenance WHERE asset_id=?1",
            [&asset_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )).unwrap();
        let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(model, DIFFUSION_MODEL);
        assert_eq!(settings["request"]["frameCount"], 9);
        assert_eq!(settings["profile"]["id"], PROFILE_ID);
        assert_eq!(settings["profile"]["validatedFrameCount"], 9);
        assert!(
            !project
                .root
                .join("assets/previews")
                .join(format!("{asset_id}_preview.png"))
                .exists()
        );
        project.close().unwrap();
        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(
            get_result(&reopened, &job_id).unwrap().asset_ids,
            [asset_id]
        );
    }

    #[test]
    fn registry_does_not_claim_video_capability_from_enablement_alone() {
        let registry = ProviderRegistry::phase7(false, true).unwrap();
        assert!(
            registry
                .validate_video_generation(
                    PROVIDER_ID,
                    crate::providers::Capability::TextToVideo,
                    &crate::hardware::HardwareSnapshot::unknown()
                )
                .is_err()
        );

        let mut registry = ProviderRegistry::phase7(false, true).unwrap();
        registry
            .set_local_comfyui_state(true, true, true, None)
            .unwrap();
        assert!(
            registry
                .validate_video_generation(
                    PROVIDER_ID,
                    crate::providers::Capability::ImageToVideo,
                    &crate::hardware::HardwareSnapshot::unknown()
                )
                .is_err()
        );
    }
}
