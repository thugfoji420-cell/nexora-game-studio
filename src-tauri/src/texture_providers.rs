//! The real AI texture provider NEXORA implements: Meshy's Retexture API.
//!
//! Why this provider: it is the only documented, officially supported HTTP API
//! that textures an *existing* 3D model (GLB / glTF / OBJ / FBX / STL) from a
//! text prompt, keeps the uploaded model's UV layout when asked to, and returns
//! base colour plus metallic / roughness / normal maps. Text-to-3D endpoints are
//! deliberately not used: they build a new mesh, which would replace the game
//! assets NEXORA already owns.
//!
//! Official contract (https://docs.meshy.ai/en/api/retexture):
//!
//! * `POST /openapi/v1/retexture` with `model_url` — a public URL **or** a
//!   `data:application/octet-stream;base64,…` URI up to 100 MB. The data URI is
//!   what makes this usable from a desktop app: nothing is published, the asset
//!   leaves the machine only to the provider the user configured.
//! * `GET /openapi/v1/retexture/:id` returns `status` (`PENDING`,
//!   `IN_PROGRESS`, `SUCCEEDED`, `FAILED`, `CANCELED`), `progress`,
//!   `model_urls.glb`, `texture_urls[0].{base_color,metallic,normal,roughness}`
//!   and `consumed_credits`.
//! * `DELETE /openapi/v1/retexture/:id` cancels a `PENDING` task (credits are
//!   refunded only while the task has not started).
//!
//! Honesty rules encoded here, mirroring `image_adapters`:
//!
//! * The manifest is registered **only** when a credential exists, so an
//!   unconfigured provider can never be selected into a job.
//! * `enable_pbr` is requested only when the user asked for PBR maps, and only
//!   the maps the response actually contained are wired. Nothing is invented.
//! * A submit is never retried — a paid task may already be running. Only
//!   status polls (idempotent reads) and downloads retry.
//! * Every capability below is one the documented API really exposes; there is
//!   no ambient-occlusion, height or emission claim, and no "texture at 512px"
//!   claim (the provider's smallest base colour is 2048, and NEXORA resamples).

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::image_adapters::HttpRequest;
use crate::providers::{
    Capability, Classification, ExecutionMode, HardwareRequirements, HealthCheckType,
    LicenseMetadata, LicenseStatus, Permission, ProviderManifest, ProviderNature, ProviderRegistry,
    ProviderType, ResourceClass,
};

pub const MESHY_PROVIDER_ID: &str = "cloud.meshy";
pub const MESHY_DISPLAY_NAME: &str = "Meshy";
/// The credential variable the provider documents. The name is public; the
/// value is only ever read here and sent in an `Authorization` header.
pub const MESHY_API_KEY_ENV: &str = "MESHY_API_KEY";
pub const MESHY_API_BASE: &str = "https://api.meshy.ai";
pub const MESHY_MODEL: &str = "meshy-7";
/// Recorded in provenance so a textured asset names the adapter semantics that
/// produced it, not just the vendor.
pub const MESHY_ADAPTER_VERSION: &str = "1.0.0";

/// The provider's smallest base-colour output. NEXORA's 512/1024 targets are
/// produced by a real resample in this module and reported as such.
pub const PROVIDER_TEXTURE_RESOLUTION: u32 = 2048;
/// Meshy's documented limit for a base64 data-URI model.
pub const MAX_MODEL_BYTES: usize = 100 * 1024 * 1024;
const MAX_GLB_BYTES: usize = 400 * 1024 * 1024;
const MAX_MAP_BYTES: usize = 40 * 1024 * 1024;
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
/// The provider documents 800 characters for `text_style_prompt`.
const MAX_PROMPT_CHARS: usize = 800;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// 2K retextures typically finish in 40–110 s; a 15 minute ceiling leaves room
/// for provider queues without letting a job hang forever.
const TASK_DEADLINE: Duration = Duration::from_secs(900);
const FIRST_POLL_DELAY: Duration = Duration::from_secs(3);
const MAX_POLL_DELAY: Duration = Duration::from_secs(8);
const MAX_CONSECUTIVE_POLL_ERRORS: u32 = 5;

/// Maps this adapter can request and wire. Ambient occlusion and height are
/// absent because the Retexture API does not return them.
pub const PROVIDER_MAPS: [&str; 4] = ["base_color", "normal", "roughness", "metallic"];
/// Maps NEXORA's material pipeline knows but this provider cannot produce.
pub const UNSUPPORTED_BY_PROVIDER: [&str; 2] = ["ambient_occlusion", "height"];

#[derive(Debug, Error)]
pub enum TextureProviderError {
    #[error(
        "Meshy is not configured: set the {MESHY_API_KEY_ENV} environment variable to your Meshy API key"
    )]
    NotConfigured,
    #[error("Meshy rejected the credential (HTTP {0}): {1}")]
    Unauthorized(u16, String),
    #[error(
        "Meshy needs a paid plan or more credits for this request (HTTP 402): {0}"
    )]
    PaymentRequired(String),
    #[error("Meshy blocked or refused the request (HTTP {0}): {1}")]
    Rejected(u16, String),
    #[error("Meshy rate limit reached (HTTP 429): {0}")]
    RateLimited(String),
    #[error("Meshy task failed: {0}")]
    TaskFailed(String),
    #[error("the Meshy task was cancelled; the source asset is unchanged")]
    Cancelled,
    #[error("Meshy did not finish the task within {} seconds", TASK_DEADLINE.as_secs())]
    Timeout,
    #[error("network error talking to Meshy: {0}")]
    Transport(String),
    #[error("invalid Meshy response: {0}")]
    Malformed(String),
    #[error("provider returned no {0} download URL")]
    MissingMap(String),
    #[error("the {map} map was not a usable image: {detail}")]
    InvalidMap { map: String, detail: String },
    #[error("the model is not a GLB file Meshy can texture: {0}")]
    InvalidModel(String),
    /// The POST may have created (and billed) a task even though NEXORA never
    /// saw the answer. Never retried automatically.
    #[error(
        "the Meshy submission outcome is unknown: the request may have created a paid task ({0})"
    )]
    SubmissionUnknown(String),
    #[error("the Meshy task can no longer be read: {0}")]
    TaskUnavailable(String),
}

impl TextureProviderError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "TEXTURE_PROVIDER_NOT_CONFIGURED",
            Self::Unauthorized(..) => "TEXTURE_PROVIDER_UNAUTHORIZED",
            Self::PaymentRequired(_) => "TEXTURE_PROVIDER_PAYMENT_REQUIRED",
            Self::Rejected(..) => "TEXTURE_PROVIDER_REJECTED",
            Self::RateLimited(_) => "TEXTURE_PROVIDER_RATE_LIMITED",
            Self::TaskFailed(_) => "TEXTURE_PROVIDER_TASK_FAILED",
            Self::Cancelled => "TEXTURE_PROVIDER_CANCELLED",
            Self::Timeout => "TEXTURE_PROVIDER_TIMEOUT",
            Self::Transport(_) => "TEXTURE_PROVIDER_TRANSPORT",
            Self::Malformed(_) => "TEXTURE_PROVIDER_MALFORMED_RESPONSE",
            Self::MissingMap(_) => "TEXTURE_PROVIDER_MISSING_MAP",
            Self::InvalidMap { .. } => "TEXTURE_PROVIDER_INVALID_MAP",
                        Self::InvalidModel(_) => "TEXTURE_PROVIDER_INVALID_MODEL",
            Self::SubmissionUnknown(_) => "TEXTURE_PROVIDER_SUBMISSION_UNKNOWN",
            Self::TaskUnavailable(_) => "TEXTURE_PROVIDER_TASK_UNAVAILABLE",
        }
    }

    /// A submission that may have been accepted is the one thing this adapter
    /// must never do twice.
    pub fn may_have_created_task(&self) -> bool {
        matches!(self, Self::SubmissionUnknown(_))
    }
}

// ── Provider status ─────────────────────────────────────────────────────────

pub fn credential() -> Option<String> {
    std::env::var(MESHY_API_KEY_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn is_configured() -> bool {
    credential().is_some()
}

/// The registry manifest. `enabled` is true only when a credential exists;
/// registration validates a disabled copy, exactly like the cloud image
/// adapters, so an unconfigured provider is visible but never selectable.
pub fn manifest() -> ProviderManifest {
    ProviderManifest {
        schema_version: crate::providers::PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: MESHY_PROVIDER_ID.to_string(),
        display_name: MESHY_DISPLAY_NAME.to_string(),
        version: MESHY_ADAPTER_VERSION.to_string(),
        provider_type: ProviderType::MaterialProcessing,
        execution_mode: ExecutionMode::RemoteApi,
        nature: ProviderNature::Real,
        classification: Classification::Remote,
        enabled: is_configured(),
        capabilities: vec![Capability::TextureGeneration],
        health_check: HealthCheckType::Manual,
        requirements: HardwareRequirements {
            min_ram_mib: Some(512),
            recommended_ram_mib: Some(1024),
            min_vram_mib: None,
            recommended_vram_mib: None,
            gpu_required: false,
            supported_gpu_vendors: Vec::new(),
            cpu_fallback: true,
            min_disk_mib: Some(256),
            exclusive: false,
            resource_class: ResourceClass::Minimal,
        },
        license: LicenseMetadata {
            status: LicenseStatus::Known,
            name: Some("Meshy API terms".to_string()),
            model_license: Some(MESHY_MODEL.to_string()),
            // The API terms govern usage; this build does not assert a
            // commercial-use grant it cannot verify from the docs.
            commercial_use_allowed: None,
            source_reference: Some("https://docs.meshy.ai/en/api/retexture".to_string()),
        },
        permissions: vec![
            Permission::Network,
            Permission::InputAssetsRead,
            Permission::OutputStagingWrite,
        ],
    }
}

/// Insert the provider into a registry when it has a credential. Idempotent:
/// a second registration is a duplicate error that is deliberately ignored.
pub fn ensure_registered(registry: &mut ProviderRegistry) {
    if !is_configured() {
        return;
    }
    let _ = registry.register_remote_api(manifest(), crate::providers::HealthState::Healthy);
}

/// What the Material Studio may say about this provider. Every field is a
/// documented fact or a locally detected condition — never a readiness claim.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextureProviderStatus {
    pub provider_id: &'static str,
    pub display_name: &'static str,
    pub model: &'static str,
    pub adapter_version: &'static str,
    pub credential_env: &'static str,
    pub credential_configured: bool,
    pub status: &'static str,
    pub status_label: &'static str,
    pub task_texture_resolution: u32,
    pub supported_maps: Vec<&'static str>,
    pub unsupported_maps: Vec<&'static str>,
    pub accepted_formats: Vec<&'static str>,
    pub max_model_bytes: u64,
    pub credits_per_retexture: u32,
    pub endpoint: &'static str,
    pub documentation: &'static str,
    pub note: String,
}

pub fn status() -> TextureProviderStatus {
    let configured = is_configured();
    TextureProviderStatus {
        provider_id: MESHY_PROVIDER_ID,
        display_name: MESHY_DISPLAY_NAME,
        model: MESHY_MODEL,
        adapter_version: MESHY_ADAPTER_VERSION,
        credential_env: MESHY_API_KEY_ENV,
        credential_configured: configured,
        status: if configured {
            "configured_not_live_verified"
        } else {
            "requires_configuration"
        },
        status_label: if configured {
            "credential configured — no live texture has been generated in this build yet"
        } else {
            "requires configuration — set MESHY_API_KEY to enable AI texturing"
        },
        task_texture_resolution: PROVIDER_TEXTURE_RESOLUTION,
        supported_maps: PROVIDER_MAPS.to_vec(),
        unsupported_maps: UNSUPPORTED_BY_PROVIDER.to_vec(),
        accepted_formats: vec!["glb", "gltf", "obj", "fbx", "stl"],
        max_model_bytes: MAX_MODEL_BYTES as u64,
        credits_per_retexture: 10,
        endpoint: "https://api.meshy.ai/openapi/v1/retexture",
        documentation: "https://docs.meshy.ai/en/api/retexture",
        note: if configured {
            "Meshy retextures the uploaded mesh. NEXORA keeps the source asset untouched, verifies \
             the returned geometry against the source, and registers the textured GLB as a new \
             asset that still needs approval."
                .to_string()
        } else {
            "AI texturing is unavailable until a Meshy API key is configured. Applying an existing \
             texture image from the asset library keeps working without it."
                .to_string()
        },
    }
}

// ── Request building ────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct RetexturePlan {
    pub prompt: String,
    pub style: String,
    pub resolution: u32,
    /// Material map ids the user asked for (`base_color`, `normal`,
    /// `roughness`, `metallic`).
    pub maps: Vec<String>,
    /// `true` when the source mesh already has a usable UV layout that the
    /// provider must keep.
    pub keep_uv: bool,
}

pub fn wants_pbr(maps: &[String]) -> bool {
    maps.iter()
        .any(|map| matches!(map.as_str(), "normal" | "roughness" | "metallic"))
}

fn style_phrase(style: &str) -> Option<&'static str> {
    match style {
        "realistic" => Some("photorealistic PBR material, realistic wear"),
        "stylized" => Some("stylized game-ready texture"),
        "hand_painted" => Some("hand-painted texture with visible brushwork"),
        "low_poly" => Some("flat low-poly game texture, clean colour blocks"),
        "cartoon" => Some("cartoon texture with bold colour separation"),
        "anime" => Some("anime texture with soft gradients and crisp accents"),
        "pbr" => Some("physically based material maps"),
        _ => None,
    }
}

/// The prompt actually sent. The style preset is appended when it adds
/// information, and the result is truncated on a character boundary so a long
/// prompt cannot turn into a documented `400`.
pub fn compose_prompt(prompt: &str, style: &str) -> String {
    let trimmed = prompt.trim();
    let composed = match style_phrase(style) {
        Some(phrase) if !trimmed.is_empty() => format!("{trimmed}. {phrase}"),
        Some(phrase) => phrase.to_string(),
        None => trimmed.to_string(),
    };
    if composed.chars().count() <= MAX_PROMPT_CHARS {
        return composed;
    }
    composed.chars().take(MAX_PROMPT_CHARS).collect()
}

fn data_uri(model: &[u8]) -> String {
    format!(
        "data:application/octet-stream;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(model)
    )
}

pub fn is_glb(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"glTF"
}

/// Build the `POST /openapi/v1/retexture` plan. Pure: no I/O, so every field
/// below is unit-tested against the documented contract.
pub fn build_retexture_request(
    model: &[u8],
    plan: &RetexturePlan,
    credential: &str,
) -> Result<HttpRequest, TextureProviderError> {
    if !is_glb(model) {
        return Err(TextureProviderError::InvalidModel(
            "the file does not start with the glTF binary header".into(),
        ));
    }
    if model.len() > MAX_MODEL_BYTES {
        return Err(TextureProviderError::InvalidModel(format!(
            "{} bytes exceeds Meshy's {} MB base64 data-URI limit",
            model.len(),
            MAX_MODEL_BYTES / (1024 * 1024)
        )));
    }
    if plan.prompt.trim().is_empty() {
        return Err(TextureProviderError::Rejected(
            0,
            "a texture prompt is required".into(),
        ));
    }
    if plan.resolution == 0 || plan.resolution > PROVIDER_TEXTURE_RESOLUTION {
        return Err(TextureProviderError::Rejected(
            0,
            format!(
                "{0}px is not supported by this provider",
                plan.resolution
            ),
        ));
    }
    let mut body = json!({
        "model_url": data_uri(model),
        "text_style_prompt": compose_prompt(&plan.prompt, &plan.style),
        "ai_model": MESHY_MODEL,
        "enable_original_uv": plan.keep_uv,
        "enable_pbr": wants_pbr(&plan.maps),
        "texture_resolution": "2k",
        "target_formats": ["glb"],
    });
    if !plan.keep_uv {
        // The documented way to phrase "this mesh has no usable UVs".
        body["enable_original_uv"] = json!(false);
    }
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {credential}"),
    );
    headers.insert("Content-Type".to_string(), "application/json".to_string());
    Ok(HttpRequest {
        method: "POST",
        url: format!("{MESHY_API_BASE}/openapi/v1/retexture"),
        headers,
        body: Some(body),
    })
}

pub fn poll_request(task_id: &str, credential: &str) -> HttpRequest {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {credential}"),
    );
    HttpRequest {
        method: "GET",
        url: format!("{MESHY_API_BASE}/openapi/v1/retexture/{task_id}"),
        headers,
        body: None,
    }
}

pub fn delete_request(task_id: &str, credential: &str) -> HttpRequest {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {credential}"),
    );
    HttpRequest {
        method: "DELETE",
        url: format!("{MESHY_API_BASE}/openapi/v1/retexture/{task_id}"),
        headers,
        body: None,
    }
}

// ── Response parsing ────────────────────────────────────────────────────────

pub fn parse_submission(bytes: &[u8]) -> Result<String, TextureProviderError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| TextureProviderError::Malformed(error.to_string()))?;
    value
        .get("result")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            TextureProviderError::Malformed("the create response had no task id".into())
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct RetextureTask {
    pub status: String,
    pub progress: u32,
    pub glb_url: Option<String>,
    pub maps: BTreeMap<String, String>,
    pub map_order: Vec<String>,
    pub consumed_credits: Option<u64>,
    pub error_message: Option<String>,
    pub preceding_tasks: Option<u64>,
}

pub fn parse_task(bytes: &[u8]) -> Result<RetextureTask, TextureProviderError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| TextureProviderError::Malformed(error.to_string()))?;
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| TextureProviderError::Malformed("the task had no status".into()))?
        .to_string();
    let progress = value
        .get("progress")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(100) as u32;
    let glb_url = value
        .get("model_urls")
        .and_then(|urls| urls.get("glb"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut maps = BTreeMap::new();
    let mut map_order = Vec::new();
    for entry in value
        .get("texture_urls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for field in ["base_color", "normal", "roughness", "metallic"] {
            if let Some(url) = entry.get(field).and_then(Value::as_str)
                && !url.is_empty()
            {
                maps.insert(field.to_string(), url.to_string());
                map_order.push(field.to_string());
            }
        }
        // Only the first texture set is used: the pipeline wires one material.
        break;
    }
    let error_message = value.get("task_error").and_then(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .map(str::to_string)
    });
    Ok(RetextureTask {
        status,
        progress,
        glb_url,
        maps,
        map_order,
        consumed_credits: value.get("consumed_credits").and_then(Value::as_u64),
        error_message,
        preceding_tasks: value.get("preceding_tasks").and_then(Value::as_u64),
    })
}

/// Classify an HTTP failure with the provider's own message preserved.
pub fn classify_api_error(
    status: u16,
    body: &[u8],
    retry_after: Option<&str>,
) -> TextureProviderError {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("task_error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
                .or_else(|| value.get("detail").and_then(Value::as_str))
                .or_else(|| {
                    value
                        .get("error")
                        .and_then(|error| error.get("message").and_then(Value::as_str))
                })
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(body).trim().to_string();
            if text.is_empty() {
                format!("Meshy returned HTTP {status}")
            } else {
                text.chars().take(400).collect()
            }
        });
    match status {
        401 | 403 => TextureProviderError::Unauthorized(status, message),
        402 => TextureProviderError::PaymentRequired(message),
        429 => TextureProviderError::RateLimited(match retry_after {
            Some(value) if !value.trim().is_empty() => {
                format!("{message} (retry after {value}s)")
            }
            _ => message,
        }),
        500..=599 => TextureProviderError::Transport(format!("Meshy returned HTTP {status}: {message}")),
        _ => TextureProviderError::Rejected(status, message),
    }
}

// ── Transport ───────────────────────────────────────────────────────────────

fn transport_client() -> Result<reqwest::blocking::Client, TextureProviderError> {
    reqwest::blocking::Client::builder()
        // Provider API traffic must never be intercepted by a local proxy, the
        // same choice the cloud image adapters make.
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| TextureProviderError::Transport(error.to_string()))
}

struct RawResponse {
    status: u16,
    retry_after: Option<String>,
    body: Vec<u8>,
}

fn send(
    client: &reqwest::blocking::Client,
    plan: &HttpRequest,
    limit: u64,
) -> Result<RawResponse, TextureProviderError> {
    let method = reqwest::Method::from_bytes(plan.method.as_bytes())
        .map_err(|_| TextureProviderError::Transport("unsupported method".into()))?;
    let mut builder = client.request(method, &plan.url);
    for (name, value) in &plan.headers {
        builder = builder.header(name, value);
    }
    if let Some(body) = &plan.body {
        builder = builder.json(body);
    }
    let mut response = builder
        .send()
        .map_err(|error| TextureProviderError::Transport(format!("{error} ({})", plan.url)))?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let mut body = Vec::new();
    response
        .by_ref()
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|error| TextureProviderError::Transport(error.to_string()))?;
    if body.len() as u64 > limit {
        return Err(TextureProviderError::Malformed(format!(
            "Meshy response exceeded the {limit} byte limit"
        )));
    }
    Ok(RawResponse {
        status,
        retry_after,
        body,
    })
}

fn send_json(
    client: &reqwest::blocking::Client,
    plan: &HttpRequest,
) -> Result<Vec<u8>, TextureProviderError> {
    let response = send(client, plan, MAX_JSON_BYTES)?;
    if !(200..300).contains(&response.status) {
        return Err(classify_api_error(
            response.status,
            &response.body,
            response.retry_after.as_deref(),
        ));
    }
    Ok(response.body)
}

/// Fetch a provider-hosted file (the textured GLB or one map). Downloads are
/// idempotent reads, so they retry a few times; every retry re-reads the same
/// signed URL.
fn download(
    client: &reqwest::blocking::Client,
    url: &str,
    limit: usize,
) -> Result<Vec<u8>, TextureProviderError> {
    let mut last = TextureProviderError::Transport("download did not start".into());
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500 * attempt as u64));
        }
        let plan = HttpRequest {
            method: "GET",
            url: url.to_string(),
            headers: BTreeMap::new(),
            body: None,
        };
        match send(client, &plan, limit as u64) {
            Ok(response) if (200..300).contains(&response.status) => {
                if response.body.is_empty() {
                    last = TextureProviderError::Malformed(format!(
                        "the download for {url} was empty"
                    ));
                    continue;
                }
                return Ok(response.body);
            }
            Ok(response) => {
                return Err(classify_api_error(
                    response.status,
                    &response.body,
                    response.retry_after.as_deref(),
                ));
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

// ── Execution ───────────────────────────────────────────────────────────────

/// Download URLs a finished task reports. Kept separate from the bytes so a
/// finished task can be re-read later without another paid generation.
#[derive(Clone, Debug, PartialEq)]
pub struct RetextureUrls {
    pub task_id: String,
    pub glb_url: String,
    pub maps: BTreeMap<String, String>,
    pub map_order: Vec<String>,
    pub consumed_credits: Option<u64>,
    pub polls: u32,
}

/// What the provider said about a cancellation. Only `Confirmed` may be shown
/// to the user as a cancelled remote task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Meshy accepted the delete; a queued task is refunded.
    Confirmed,
    /// Meshy refused (the task already started), so it keeps running.
    Refused,
    /// The request never reached the provider; nothing is known.
    NotReached,
}

impl CancelOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Refused => "refused",
            Self::NotReached => "not_reached",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Confirmed => "Meshy accepted the cancellation of the queued task",
            Self::Refused => {
                "Meshy is already running this task, so it was not cancelled and may still finish"
            }
            Self::NotReached => {
                "the cancellation request did not reach Meshy, so the remote task state is unknown"
            }
        }
    }
}

#[derive(Debug)]
pub struct RetextureDownload {
    pub task_id: String,
    pub glb: Vec<u8>,
    /// Material map id to PNG bytes as the provider returned them (2K).
    pub maps: BTreeMap<String, Vec<u8>>,
    /// Map ids the provider actually produced, in response order.
    pub provider_maps: Vec<String>,
    pub consumed_credits: Option<u64>,
    pub polls: u32,
}

/// Create the paid task. One attempt, never retried.
///
/// A transport failure, or a 5xx after the body was sent, cannot prove the
/// provider did not accept and bill the request, so those become
/// [`TextureProviderError::SubmissionUnknown`]. Client errors are definitive:
/// nothing was created.
pub fn submit_retexture(
    model: &[u8],
    plan: &RetexturePlan,
    credential: &str,
    base: Option<&str>,
) -> Result<String, TextureProviderError> {
    if credential.trim().is_empty() {
        return Err(TextureProviderError::NotConfigured);
    }
    let client = transport_client()?;
    let mut request = build_retexture_request(model, plan, credential)?;
    if let Some(base) = base {
        request.url = format!("{}/openapi/v1/retexture", base.trim_end_matches('/'));
    }
    let response = send(&client, &request, MAX_JSON_BYTES).map_err(|error| {
        TextureProviderError::SubmissionUnknown(format!("the create request failed: {error}"))
    })?;
    if !(200..300).contains(&response.status) {
        let error = classify_api_error(
            response.status,
            &response.body,
            response.retry_after.as_deref(),
        );
        return Err(match error {
            TextureProviderError::Transport(message) => {
                TextureProviderError::SubmissionUnknown(message)
            }
            other => other,
        });
    }
    parse_submission(&response.body)
}

/// Poll a task that already exists. Never creates anything.
pub fn poll_until_ready(
    task_id: &str,
    credential: &str,
    base: Option<&str>,
    cancelled: &mut dyn FnMut() -> bool,
    progress: &mut dyn FnMut(&str, u32),
) -> Result<RetextureUrls, TextureProviderError> {
    if credential.trim().is_empty() {
        return Err(TextureProviderError::NotConfigured);
    }
    let client = transport_client()?;
    let base = base.map(|value| value.trim_end_matches('/').to_string());
    let mut plan = poll_request(task_id, credential);
    if let Some(base) = base.as_deref() {
        plan.url = format!("{base}/openapi/v1/retexture/{task_id}");
    }

    let deadline = Instant::now() + TASK_DEADLINE;
    let mut delay = FIRST_POLL_DELAY;
    let mut errors = 0u32;
    let mut polls = 0u32;
    let mut last_progress = 12u32;
    loop {
        if Instant::now() >= deadline {
            return Err(TextureProviderError::Timeout);
        }
        // Cancellation is observed before each poll. The caller performs the
        // remote cancellation so it can record what the provider answered.
        if cancelled() {
            return Err(TextureProviderError::Cancelled);
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(MAX_POLL_DELAY);
        polls += 1;
        let body = match send_json(&client, &plan) {
            Ok(body) => {
                errors = 0;
                body
            }
            Err(error)
                if matches!(error, TextureProviderError::Transport(_))
                    && errors < MAX_CONSECUTIVE_POLL_ERRORS =>
            {
                errors += 1;
                continue;
            }
            Err(error) => return Err(error),
        };
        let task = parse_task(&body)?;
        let percent = 15 + (task.progress * 55 / 100);
        if percent > last_progress {
            last_progress = percent;
            let stage = if task.status == "PENDING" {
                "provider_queued"
            } else {
                "provider_generating"
            };
            progress(stage, percent);
        }
        match task.status.as_str() {
            "SUCCEEDED" => {
                return urls_from_task(&task).map(|urls| RetextureUrls { polls, ..urls });
            }
            "FAILED" => {
                return Err(TextureProviderError::TaskFailed(
                    task.error_message
                        .unwrap_or_else(|| "Meshy reported the task as failed".into()),
                ));
            }
            "CANCELED" => return Err(TextureProviderError::Cancelled),
            _ => {}
        }
    }
}

/// Read one task without touching its lifecycle. Used by recovery, never to
/// create anything.
pub fn fetch_task(
    task_id: &str,
    credential: &str,
    base: Option<&str>,
) -> Result<RetextureTask, TextureProviderError> {
    if credential.trim().is_empty() {
        return Err(TextureProviderError::NotConfigured);
    }
    let client = transport_client()?;
    let mut plan = poll_request(task_id, credential);
    if let Some(base) = base.map(|value| value.trim_end_matches('/')) {
        plan.url = format!("{base}/openapi/v1/retexture/{task_id}");
    }
    match send_json(&client, &plan) {
        Ok(body) => parse_task(&body),
        Err(TextureProviderError::Rejected(status, message)) if status == 404 => {
            // The documented result window has passed, or the task was deleted.
            Err(TextureProviderError::TaskUnavailable(message))
        }
        Err(error) => Err(error),
    }
}

/// The download URLs of a finished task.
pub fn urls_from_task(task: &RetextureTask) -> Result<RetextureUrls, TextureProviderError> {
    let glb_url = task.glb_url.clone().ok_or_else(|| {
        TextureProviderError::Malformed("the finished task returned no GLB download URL".into())
    })?;
    Ok(RetextureUrls {
        task_id: String::new(),
        glb_url,
        maps: task.maps.clone(),
        map_order: task.map_order.clone(),
        consumed_credits: task.consumed_credits,
        polls: 0,
    })
}

/// Download a task's output. Free and repeatable: no task is created.
pub fn download_urls(urls: &RetextureUrls) -> Result<RetextureDownload, TextureProviderError> {
    let client = transport_client()?;
    let glb = download(&client, &urls.glb_url, MAX_GLB_BYTES)?;
    if !is_glb(&glb) {
        return Err(TextureProviderError::Malformed(
            "the downloaded model is not a GLB".into(),
        ));
    }
    let mut maps = BTreeMap::new();
    let mut provider_maps = Vec::new();
    for map in &urls.map_order {
        let url = urls
            .maps
            .get(map)
            .cloned()
            .ok_or_else(|| TextureProviderError::MissingMap(map.clone()))?;
        let bytes = download(&client, &url, MAX_MAP_BYTES)?;
        provider_maps.push(map.clone());
        maps.insert(map.clone(), bytes);
    }
    if !maps.contains_key("base_color") {
        return Err(TextureProviderError::MissingMap("base_color".into()));
    }
    Ok(RetextureDownload {
        task_id: urls.task_id.clone(),
        glb,
        maps,
        provider_maps,
        consumed_credits: urls.consumed_credits,
        polls: urls.polls,
    })
}

/// Ask the provider to cancel a task and report what it actually said.
///
/// The documented refund only covers a `PENDING` task; an `IN_PROGRESS` task
/// keeps running and answers `409`, which is reported as
/// [`CancelOutcome::Refused`] instead of being shown as a cancellation.
pub fn cancel_task(task_id: &str, credential: &str, base: Option<&str>) -> CancelOutcome {
    if credential.trim().is_empty() {
        return CancelOutcome::NotReached;
    }
    let Ok(client) = transport_client() else {
        return CancelOutcome::NotReached;
    };
    let mut plan = delete_request(task_id, credential);
    if let Some(base) = base.map(|value| value.trim_end_matches('/')) {
        plan.url = format!("{base}/openapi/v1/retexture/{task_id}");
    }
    match send(&client, &plan, MAX_JSON_BYTES) {
        Ok(response) if (200..300).contains(&response.status) => CancelOutcome::Confirmed,
        Ok(_) => CancelOutcome::Refused,
        Err(_) => CancelOutcome::NotReached,
    }
}

/// Submit, poll and download one retexture task.
///
/// `on_task_id` is called the moment the provider returns a task id and before
/// the first poll, so the paid task is recorded even if the process dies during
/// generation. Cancellation is checked before submitting, so cancelling before
/// the request costs nothing.
pub fn execute_retexture(
    model: &[u8],
    plan: &RetexturePlan,
    credential: &str,
    base: Option<&str>,
    on_task_id: &mut dyn FnMut(&str) -> Result<(), String>,
    cancelled: &mut dyn FnMut() -> bool,
    progress: &mut dyn FnMut(&str, u32),
) -> Result<RetextureDownload, TextureProviderError> {
    if cancelled() {
        return Err(TextureProviderError::Cancelled);
    }
    progress("provider_submitted", 12);
    let task_id = submit_retexture(model, plan, credential, base)?;
    if let Err(detail) = on_task_id(&task_id) {
        return Err(TextureProviderError::SubmissionUnknown(format!(
            "task {task_id} was accepted but could not be recorded locally: {detail}"
        )));
    }
    let urls = poll_until_ready(&task_id, credential, base, cancelled, progress)?;
    progress("provider_download", 72);
    download_urls(&RetextureUrls { task_id, ..urls })
}

// ── Map preparation ─────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedMap {
    pub map: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub resampled: bool,
    pub filter: &'static str,
}

/// Validate a downloaded map and resample it to the resolution the user asked
/// for. The provider's own 2048 is recorded separately, so a 1024 output is
/// never described as provider-native.
pub fn prepare_map(
    map: &str,
    bytes: &[u8],
    resolution: u32,
) -> Result<PreparedMap, TextureProviderError> {
    if bytes.is_empty() {
        return Err(TextureProviderError::InvalidMap {
            map: map.to_string(),
            detail: "empty file".into(),
        });
    }
    let decoded = image::load_from_memory(bytes).map_err(|error| {
        TextureProviderError::InvalidMap {
            map: map.to_string(),
            detail: error.to_string(),
        }
    })?;
    let (source_width, source_height) = (decoded.width(), decoded.height());
    if source_width < 16 || source_height < 16 {
        return Err(TextureProviderError::InvalidMap {
            map: map.to_string(),
            detail: format!("image is only {source_width}x{source_height}"),
        });
    }
    if u64::from(source_width) * u64::from(source_height) > 8192 * 8192 {
        return Err(TextureProviderError::InvalidMap {
            map: map.to_string(),
            detail: format!("image is implausibly large ({source_width}x{source_height})"),
        });
    }
    let target = resolution.max(16);
    let (prepared, resampled) = if source_width == target && source_height == target {
        (decoded, false)
    } else {
        // Linear filtering: the standard choice for resampling normal and
        // roughness maps without over-sharpening them.
        (
            decoded.resize_exact(target, target, image::imageops::FilterType::Triangle),
            true,
        )
    };
    let mut png = Vec::new();
    prepared
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| TextureProviderError::InvalidMap {
            map: map.to_string(),
            detail: error.to_string(),
        })?;
    Ok(PreparedMap {
        map: map.to_string(),
        bytes: png,
        width: target,
        height: target,
        source_width,
        source_height,
        resampled,
        filter: if resampled { "triangle" } else { "none" },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glb() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&12u32.to_le_bytes());
        bytes
    }

    fn plan() -> RetexturePlan {
        RetexturePlan {
            prompt: "weathered oak planks".into(),
            style: "realistic".into(),
            resolution: 1024,
            maps: vec!["base_color".into(), "normal".into()],
            keep_uv: true,
        }
    }

    #[test]
    fn manifest_declares_only_real_capabilities_and_follows_the_credential() {
        let manifest = manifest();
        assert_eq!(manifest.provider_id, MESHY_PROVIDER_ID);
        assert_eq!(manifest.capabilities, vec![Capability::TextureGeneration]);
        assert_eq!(manifest.execution_mode, ExecutionMode::RemoteApi);
        assert_eq!(manifest.nature, ProviderNature::Real);
        assert_eq!(manifest.classification, Classification::Remote);
        // `enabled` mirrors the credential, and registration validates a
        // disabled copy so an enabled remote manifest is still registrable.
        assert_eq!(manifest.enabled, is_configured());
        let mut disabled = manifest.clone();
        disabled.enabled = false;
        assert!(disabled.validate().is_ok());
        assert!(manifest.permissions.contains(&Permission::Network));
        assert!(!manifest.capabilities.contains(&Capability::TextToImage));
    }

    #[test]
    fn status_never_claims_readiness_without_a_credential() {
        let status = status();
        if is_configured() {
            assert_eq!(status.status, "configured_not_live_verified");
        } else {
            assert_eq!(status.status, "requires_configuration");
            assert!(status.status_label.contains("MESHY_API_KEY"));
        }
        assert!(!status.supported_maps.contains(&"ambient_occlusion"));
        assert!(status.unsupported_maps.contains(&"height"));
    }

    #[test]
    fn request_body_matches_the_documented_retexture_contract() {
        let request = build_retexture_request(&glb(), &plan(), "key-123").unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, "https://api.meshy.ai/openapi/v1/retexture");
        assert_eq!(
            request.headers.get("Authorization").map(String::as_str),
            Some("Bearer key-123")
        );
        let body = request.body.unwrap();
        assert_eq!(body["ai_model"], MESHY_MODEL);
        assert_eq!(body["enable_original_uv"], json!(true));
        assert_eq!(body["enable_pbr"], json!(true));
        assert_eq!(body["texture_resolution"], "2k");
        assert_eq!(body["target_formats"], json!(["glb"]));
        let model_url = body["model_url"].as_str().unwrap();
        assert!(model_url.starts_with("data:application/octet-stream;base64,"));
        let encoded = model_url
            .trim_start_matches("data:application/octet-stream;base64,");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, glb());
        assert!(!body.to_string().contains("key-123"));
    }

    #[test]
    fn request_disables_pbr_and_original_uv_honestly() {
        let mut bare = plan();
        bare.maps = vec!["base_color".into()];
        bare.keep_uv = false;
        let body = build_retexture_request(&glb(), &bare, "k").unwrap().body.unwrap();
        assert_eq!(body["enable_pbr"], json!(false));
        assert_eq!(body["enable_original_uv"], json!(false));
    }

    #[test]
    fn request_rejects_non_glb_oversized_and_unsupported_resolutions() {
        assert!(matches!(
            build_retexture_request(b"not a glb", &plan(), "k"),
            Err(TextureProviderError::InvalidModel(_))
        ));
        let mut big = glb();
        big.resize(MAX_MODEL_BYTES + 1, 0);
        assert!(matches!(
            build_retexture_request(&big, &plan(), "k"),
            Err(TextureProviderError::InvalidModel(_))
        ));
        let mut high = plan();
        high.resolution = 4096;
        assert!(matches!(
            build_retexture_request(&glb(), &high, "k"),
            Err(TextureProviderError::Rejected(..))
        ));
        let mut empty = plan();
        empty.prompt = "   ".into();
        assert!(matches!(
            build_retexture_request(&glb(), &empty, "k"),
            Err(TextureProviderError::Rejected(..))
        ));
    }

    #[test]
    fn prompt_composition_appends_style_and_truncates_to_the_documented_limit() {
        assert_eq!(
            compose_prompt("oak planks", "realistic"),
            "oak planks. photorealistic PBR material, realistic wear"
        );
        assert_eq!(compose_prompt("custom direction", "custom"), "custom direction");
        assert_eq!(compose_prompt("", "stylized"), "stylized game-ready texture");
        let long = compose_prompt(&"a".repeat(1200), "realistic");
        assert_eq!(long.chars().count(), MAX_PROMPT_CHARS);
        assert!(compose_prompt(&"é".repeat(1200), "custom").chars().count() <= MAX_PROMPT_CHARS);
    }

    #[test]
    fn parses_a_succeeded_task_with_every_documented_map_field() {
        let body = json!({
            "id": "task-1",
            "type": "retexture",
            "status": "SUCCEEDED",
            "progress": 100,
            "model_urls": {"glb": "https://assets.meshy.ai/x/model.glb?Expires=1"},
            "texture_urls": [{
                "base_color": "https://assets.meshy.ai/x/texture_0.png",
                "metallic": "https://assets.meshy.ai/x/texture_0_metallic.png",
                "normal": "https://assets.meshy.ai/x/texture_0_normal.png",
                "roughness": "https://assets.meshy.ai/x/texture_0_roughness.png",
                "emission": "https://assets.meshy.ai/x/texture_0_emission.png"
            }],
            "consumed_credits": 10,
            "task_error": null
        });
        let task = parse_task(body.to_string().as_bytes()).unwrap();
        assert_eq!(task.status, "SUCCEEDED");
        assert_eq!(
            task.glb_url.as_deref(),
            Some("https://assets.meshy.ai/x/model.glb?Expires=1")
        );
        assert_eq!(
            task.maps.keys().cloned().collect::<Vec<_>>(),
            vec!["base_color", "metallic", "normal", "roughness"]
        );
        assert!(!task.maps.contains_key("emission"));
        assert_eq!(task.consumed_credits, Some(10));
    }

    #[test]
    fn parses_pending_progress_and_failed_tasks() {
        let pending = parse_task(
            json!({"status": "PENDING", "progress": 0, "preceding_tasks": 3})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(pending.status, "PENDING");
        assert_eq!(pending.preceding_tasks, Some(3));

        let failed = parse_task(
            json!({
                "status": "FAILED",
                "progress": 40,
                "task_error": {"type": "invalid", "message": "prompt violated content policy"}
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!("FAILED", failed.status);
        assert_eq!(
            failed.error_message.as_deref(),
            Some("prompt violated content policy")
        );

        assert!(matches!(
            parse_task(b"{}"),
            Err(TextureProviderError::Malformed(_))
        ));
        assert!(matches!(
            parse_submission(b"{}"),
            Err(TextureProviderError::Malformed(_))
        ));
        assert_eq!(
            parse_submission(br#"{"result":"018a210d"}"#).unwrap(),
            "018a210d"
        );
    }

    #[test]
    fn classifies_provider_errors_from_the_documented_status_codes() {
        let body = br#"{"message":"Insufficient credits"}"#;
        assert!(matches!(
            classify_api_error(401, body, None),
            TextureProviderError::Unauthorized(401, _)
        ));
        assert!(matches!(
            classify_api_error(402, body, None),
            TextureProviderError::PaymentRequired(message) if message.contains("Insufficient")
        ));
        assert!(matches!(
            classify_api_error(429, body, Some("7")),
            TextureProviderError::RateLimited(message) if message.contains("retry after 7s")
        ));
        assert!(matches!(
            classify_api_error(503, b"", None),
            TextureProviderError::Transport(_)
        ));
        assert!(matches!(
            classify_api_error(400, body, None),
            TextureProviderError::Rejected(400, _)
        ));
        // Six codes, all distinct, so the job trail stays diagnosable.
        let codes = [
            TextureProviderError::NotConfigured.code(),
            TextureProviderError::Timeout.code(),
            TextureProviderError::Cancelled.code(),
            TextureProviderError::TaskFailed("x".into()).code(),
            TextureProviderError::Malformed("x".into()).code(),
            TextureProviderError::MissingMap("normal".into()).code(),
        ];
        let unique: std::collections::BTreeSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), codes.len());
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn prepares_maps_at_the_requested_resolution_without_claiming_provider_native() {
        let source = png(2048, 2048);
        let prepared = prepare_map("base_color", &source, 1024).unwrap();
        assert!(prepared.resampled);
        assert_eq!((prepared.width, prepared.height), (1024, 1024));
        assert_eq!((prepared.source_width, prepared.source_height), (2048, 2048));
        assert_eq!(prepared.filter, "triangle");
        let decoded = image::load_from_memory(&prepared.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1024, 1024));

        let native = prepare_map("base_color", &png(2048, 2048), 2048).unwrap();
        assert!(!native.resampled);
        assert_eq!(native.filter, "none");
    }

    #[test]
    fn rejects_corrupt_empty_and_tiny_maps() {
        assert!(matches!(
            prepare_map("base_color", b"", 1024),
            Err(TextureProviderError::InvalidMap { .. })
        ));
        assert!(matches!(
            prepare_map("normal", b"\x89PNG\r\n\x1a\ncorrupt", 1024),
            Err(TextureProviderError::InvalidMap { .. })
        ));
        assert!(matches!(
            prepare_map("roughness", &png(8, 8), 1024),
            Err(TextureProviderError::InvalidMap { .. })
        ));
    }

    /// A deterministic stand-in for api.meshy.ai: canned responses for the three
    /// documented endpoints plus the two asset downloads, so the submit → poll →
    /// download loop runs against real sockets without touching the provider.
    /// Counters so a test can prove the mock never saw a second paid create.
    #[derive(Default)]
    struct MockStats {
        posts: std::sync::atomic::AtomicU32,
        polls: std::sync::atomic::AtomicU32,
        deletes: std::sync::atomic::AtomicU32,
    }

    impl MockStats {
        fn posts(&self) -> u32 {
            self.posts.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn polls(&self) -> u32 {
            self.polls.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn deletes(&self) -> u32 {
            self.deletes.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// A port that is bound and released: connections are refused, which is the
    /// transport failure a real submission timeout looks like.
    fn closed_port_base() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    fn spawn_mock_meshy() -> (String, std::sync::Arc<MockStats>) {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let asset_base = base.clone();
        let stats = std::sync::Arc::new(MockStats::default());
        let shared = stats.clone();
        std::thread::spawn(move || {
            use std::sync::atomic::Ordering;
            let mut polls = 0u32;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 2048];
                loop {
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    if let Some(index) = text.find("\r\n\r\n") {
                        let length = text[..index]
                            .lines()
                            .find_map(|line| {
                                let lower = line.to_ascii_lowercase();
                                lower
                                    .strip_prefix("content-length:")
                                    .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buffer.len() >= index + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buffer).to_string();
                let line = request.lines().next().unwrap_or_default().to_string();
                if line.starts_with("POST /openapi/v1/retexture") {
                    shared.posts.fetch_add(1, Ordering::SeqCst);
                }
                if line.starts_with("DELETE /openapi/v1/retexture") {
                    shared.deletes.fetch_add(1, Ordering::SeqCst);
                }
                let (status, content_type, body): (&str, &str, Vec<u8>) = if line
                    .starts_with("POST /openapi/v1/retexture")
                {
                    (
                        "202 Accepted",
                        "application/json",
                        br#"{"result":"task-1"}"#.to_vec(),
                    )
                } else if line.starts_with("DELETE /openapi/v1/retexture/task-busy") {
                    (
                        "409 Conflict",
                        "application/json",
                        br#"{"message":"task is already in progress"}"#.to_vec(),
                    )
                } else if line.starts_with("DELETE /openapi/v1/retexture/") {
                    (
                        "200 OK",
                        "application/json",
                        br#"{"success":true}"#.to_vec(),
                    )
                } else if line.starts_with("GET /openapi/v1/retexture/task-1") {
                    shared.polls.fetch_add(1, Ordering::SeqCst);
                    polls += 1;
                    if polls == 1 {
                        (
                            "200 OK",
                            "application/json",
                            br#"{"id":"task-1","status":"PENDING","progress":0,"preceding_tasks":2}"#
                                .to_vec(),
                        )
                    } else {
                        let body = json!({
                            "id": "task-1",
                            "status": "SUCCEEDED",
                            "progress": 100,
                            "model_urls": {"glb": format!("{asset_base}/files/model.glb")},
                            "texture_urls": [{
                                "base_color": format!("{asset_base}/files/base.png"),
                                "normal": format!("{asset_base}/files/normal.png")
                            }],
                            "consumed_credits": 10,
                            "task_error": null
                        });
                        ("200 OK", "application/json", body.to_string().into_bytes())
                    }
                } else if line.starts_with("GET /files/model.glb") {
                    ("200 OK", "model/gltf-binary", glb())
                } else if line.starts_with("GET /files/base.png")
                    || line.starts_with("GET /files/normal.png")
                {
                    ("200 OK", "image/png", png(32, 32))
                } else {
                    ("404 Not Found", "application/json", br#"{"message":"missing"}"#.to_vec())
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (base, stats)
    }

    #[test]
    fn executes_the_documented_task_lifecycle_against_a_local_mock() {
        let (base, stats) = spawn_mock_meshy();
        let mut stages: Vec<String> = Vec::new();
        let mut recorded: Vec<String> = Vec::new();
        let mut on_task_id = |task: &str| {
            recorded.push(task.to_string());
            Ok(())
        };
        let mut cancelled = || false;
        let mut progress = |stage: &str, _percent: u32| stages.push(stage.to_string());
        let output = execute_retexture(
            &glb(),
            &plan(),
            "test-key",
            Some(&base),
            &mut on_task_id,
            &mut cancelled,
            &mut progress,
        )
        .expect("the mock provider implements the documented lifecycle");
        // The paid task id is handed to the caller the moment it exists, and the
        // create request is sent exactly once.
        assert_eq!(recorded, vec!["task-1".to_string()]);
        assert_eq!(stats.posts(), 1);
        assert_eq!(output.task_id, "task-1");
        assert!(is_glb(&output.glb));
        assert_eq!(output.consumed_credits, Some(10));
        assert_eq!(output.polls, 2);
        assert_eq!(output.provider_maps, vec!["base_color", "normal"]);
        assert_eq!(output.maps.len(), 2);
        assert!(output.maps.contains_key("base_color"));
        // Progress is monotonic in stage order and never claims a provider that
        // was not contacted.
        assert_eq!(stages.first().map(String::as_str), Some("provider_submitted"));
        assert!(stages.contains(&"provider_queued".to_string()));
        assert!(stages.contains(&"provider_generating".to_string()));
        assert!(stages.contains(&"provider_download".to_string()));
    }

    #[test]
    fn reports_a_missing_credential_before_any_request() {
        let mut cancelled = || false;
        let mut progress = |_stage: &str, _percent: u32| {};
        // An empty credential cannot be used even if an environment variable is
        // present on the build machine.
        let mut on_task_id = |_task: &str| Ok(());
        let result = execute_retexture(
            &glb(),
            &plan(),
            "   ",
            None,
            &mut on_task_id,
            &mut cancelled,
            &mut progress,
        );
        assert!(result.is_err());
    }

    #[test]
    fn an_unrecordable_task_id_is_an_unknown_submission_and_is_not_retried() {
        let (base, stats) = spawn_mock_meshy();
        let mut on_task_id = |_task: &str| Err::<(), String>("database is locked".into());
        let mut cancelled = || false;
        let mut progress = |_stage: &str, _percent: u32| {};
        let error = execute_retexture(
            &glb(),
            &plan(),
            "test-key",
            Some(&base),
            &mut on_task_id,
            &mut cancelled,
            &mut progress,
        )
        .unwrap_err();
        // The provider accepted and billed the task; losing the id locally must
        // never look like a clean failure that invites a resubmit.
        assert!(error.may_have_created_task());
        assert_eq!(error.code(), "TEXTURE_PROVIDER_SUBMISSION_UNKNOWN");
        assert_eq!(stats.posts(), 1, "a create request is never replayed");
        assert_eq!(stats.polls(), 0, "polling without the id is impossible");
    }

    #[test]
    fn a_lost_submission_response_is_reported_unknown_rather_than_failed() {
        let base = closed_port_base();
        let error = submit_retexture(&glb(), &plan(), "test-key", Some(&base)).unwrap_err();
        assert!(error.may_have_created_task());
        assert_eq!(error.code(), "TEXTURE_PROVIDER_SUBMISSION_UNKNOWN");
    }

    #[test]
    fn cancelling_before_submission_sends_nothing() {
        let (base, stats) = spawn_mock_meshy();
        let mut on_task_id = |_task: &str| Ok(());
        let mut cancelled = || true;
        let mut progress = |_stage: &str, _percent: u32| {};
        let error = execute_retexture(
            &glb(),
            &plan(),
            "test-key",
            Some(&base),
            &mut on_task_id,
            &mut cancelled,
            &mut progress,
        )
        .unwrap_err();
        assert!(matches!(error, TextureProviderError::Cancelled));
        assert_eq!(stats.posts(), 0, "a cancelled job costs nothing");
        assert_eq!(stats.deletes(), 0);
    }

    #[test]
    fn cancellation_reports_what_meshy_answered() {
        let (base, _stats) = spawn_mock_meshy();
        assert_eq!(
            cancel_task("task-1", "test-key", Some(&base)),
            CancelOutcome::Confirmed
        );
        assert_eq!(
            cancel_task("task-busy", "test-key", Some(&base)),
            CancelOutcome::Refused
        );
        assert_eq!(
            cancel_task("task-1", "   ", Some(&base)),
            CancelOutcome::NotReached
        );
        // The wording follows the outcome instead of promising a refund.
        assert_ne!(
            CancelOutcome::Refused.detail(),
            CancelOutcome::Confirmed.detail()
        );
        assert!(CancelOutcome::Refused.detail().contains("may still finish"));
    }

    #[test]
    fn a_finished_task_is_read_and_downloaded_without_creating_another() {
        let (base, stats) = spawn_mock_meshy();
        assert_eq!(
            fetch_task("task-1", "test-key", Some(&base)).unwrap().status,
            "PENDING"
        );
        let done = fetch_task("task-1", "test-key", Some(&base)).unwrap();
        assert_eq!(done.status, "SUCCEEDED");
        let urls = urls_from_task(&done).unwrap();
        let download = download_urls(&RetextureUrls {
            task_id: "task-1".into(),
            polls: 0,
            ..urls
        })
        .unwrap();
        assert_eq!(download.task_id, "task-1");
        assert_eq!(download.consumed_credits, Some(10));
        assert!(download.maps.contains_key("base_color"));
        assert!(is_glb(&download.glb));
        assert_eq!(
            stats.posts(),
            0,
            "recovering an existing task must never buy a new one"
        );
    }

    #[test]
    fn an_unreadable_task_is_reported_unavailable_not_resubmitted() {
        let (base, stats) = spawn_mock_meshy();
        let error = fetch_task("does-not-exist", "test-key", Some(&base)).unwrap_err();
        assert!(matches!(error, TextureProviderError::TaskUnavailable(_)));
        assert_eq!(error.code(), "TEXTURE_PROVIDER_TASK_UNAVAILABLE");
        assert_eq!(stats.posts(), 0);
    }

    #[test]
    fn provider_map_vocabulary_stays_honest() {
        assert!(!PROVIDER_MAPS.contains(&"ambient_occlusion"));
        assert!(!PROVIDER_MAPS.contains(&"height"));
        assert!(UNSUPPORTED_BY_PROVIDER.contains(&"ambient_occlusion"));
        // `enable_pbr` is only requested when a PBR map was asked for.
        assert!(!wants_pbr(&["base_color".into()]));
        assert!(wants_pbr(&["base_color".into(), "normal".into()]));
        assert!(wants_pbr(&["roughness".into()]));
        assert!(wants_pbr(&["metallic".into()]));
    }
}
