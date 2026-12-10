use base64::Engine;
use image::{GenericImageView, ImageFormat, ImageReader};
use reqwest::{StatusCode, Url, blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    project::ProjectState,
    providers::{Classification, LicenseMetadata, ProviderManifest, valid_version},
};

pub const PROVIDER_ID: &str = "local.a1111";
pub const CLOUD_PROVIDER_ID: &str = "cloud.gemini";
/// Preferred Gemini image model (REST `generateContent`). Model availability
/// varies by API key, so cloud jobs resolve this preference against Models.list.
pub const CLOUD_DEFAULT_MODEL: &str = "gemini-nano-banana-2.1";
const CLOUD_IMAGE_MODEL_FALLBACKS: &[&str] = &[
    "gemini-nano-banana-2.1",
    "gemini-3.1-flash-image",
    "gemini-3-pro-image",
    "gemini-3.1-flash-lite-image",
    "gemini-2.5-flash-image",
];
pub const CLOUD_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// An image job may take a while on the free tier; 300 s is the config cap.
pub const CLOUD_TIMEOUT_SECONDS: u64 = 300;

// ── Live remote submission registry ─────────────────────────────────────────
//
// A queue adapter learns its request id (and its provider's cancel URL) only
// after submitting. The worker records it here so an in-flight cancellation can
// reach the provider instead of only stopping the local job. Entries hold no
// credential and are dropped when the job finishes; a restart therefore cannot
// cancel a job that was already running (that needs persisted reattachment).
thread_local! {
    static CURRENT_REMOTE_JOB: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

fn remote_jobs()
-> &'static std::sync::Mutex<std::collections::HashMap<String, crate::image_adapters::RemoteJob>> {
    static REMOTE_JOBS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, crate::image_adapters::RemoteJob>>,
    > = std::sync::OnceLock::new();
    REMOTE_JOBS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Run `body` with the current job id published to the adapter layer.
pub fn with_job_context<T>(job_id: &str, body: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT_REMOTE_JOB.with(|slot| *slot.borrow_mut() = None);
        }
    }
    CURRENT_REMOTE_JOB.with(|slot| *slot.borrow_mut() = Some(job_id.to_string()));
    let _restore = Restore;
    body()
}

/// Called by the adapter as soon as a submission is accepted.
pub(crate) fn observe_remote_submission(
    adapter: crate::image_adapters::ImageAdapter,
    submission: &crate::image_adapters::Submission,
) {
    let Some(job_id) = CURRENT_REMOTE_JOB.with(|slot| slot.borrow().clone()) else {
        return;
    };
    let record = crate::image_adapters::RemoteJob::from_submission(adapter, submission);
    if let Ok(mut jobs) = remote_jobs().lock() {
        jobs.insert(job_id, record);
    }
}

pub fn remote_job_for(job_id: &str) -> Option<crate::image_adapters::RemoteJob> {
    remote_jobs().lock().ok()?.get(job_id).cloned()
}

/// The record for this job if the database has not been told yet. The worker
/// flushes it within one poll tick, so a crash or shutdown cannot leave the
/// remote identity only in memory.
pub fn unpersisted_remote_job(job_id: &str) -> Option<crate::image_adapters::RemoteJob> {
    let persisted = persisted_remote_jobs();
    if persisted.lock().ok()?.contains(job_id) {
        return None;
    }
    remote_job_for(job_id)
}

fn persisted_remote_jobs() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static PERSISTED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    PERSISTED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

pub fn mark_remote_job_persisted(job_id: &str) {
    if let Ok(mut set) = persisted_remote_jobs().lock() {
        set.insert(job_id.to_string());
    }
}

pub fn forget_remote_job(job_id: &str) {
    if let Ok(mut jobs) = remote_jobs().lock() {
        jobs.remove(job_id);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiModelsResponse {
    #[serde(default)]
    models: Vec<GeminiModel>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiModel {
    name: String,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

#[derive(Deserialize)]
struct GeminiApiErrorEnvelope {
    error: Option<GeminiApiError>,
}

#[derive(Deserialize)]
struct GeminiApiError {
    message: Option<String>,
    /// A quota rejection carries `google.rpc.RetryInfo` here, whose
    /// `retryDelay` is the provider's own answer to "when can I try again?".
    #[serde(default)]
    details: Vec<GeminiErrorDetail>,
}

#[derive(Deserialize)]
struct GeminiErrorDetail {
    #[serde(default, rename = "@type")]
    kind: String,
    #[serde(default, rename = "retryDelay")]
    retry_delay: Option<String>,
}

#[derive(Deserialize)]
struct GeminiImageResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiContent>,
}

#[derive(Deserialize)]
struct GeminiContent {
    #[serde(default)]
    parts: Vec<GeminiPart>,
}

#[derive(Deserialize)]
struct GeminiPart {
    #[serde(rename = "inlineData", alias = "inline_data")]
    inline_data: Option<GeminiInlineData>,
}

#[derive(Deserialize)]
struct GeminiInlineData {
    #[serde(default)]
    data: String,
}
pub const IMAGE_JOB_TYPE: &str = "image.generate";
const CONFIG_SCHEMA_VERSION: u32 = 1;
const REQUEST_SCHEMA_VERSION: u32 = 1;
const MAX_RESPONSE_BYTES: u64 = 40 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// Commercial-safe fallback checkpoint: SDXL base 1.0 ships under the
/// CreativeML OpenRAIL++-M license, which allows commercial use. Kept next
/// to the primary checkpoint in the A1111 models folder; both the in-request
/// fallback and the Image Generator quick switch name it as the A1111
/// checkpoint filename (`sd_model_checkpoint` resolves title or filename).
pub const SDXL_BASE_CHECKPOINT: &str = "sd_xl_base_1.0.safetensors";
/// License reference surfaced with [`SDXL_BASE_CHECKPOINT`] listings.
pub const SDXL_BASE_LICENSE: &str = "CreativeML OpenRAIL++-M (commercial use allowed)";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageProviderConfig {
    pub schema_version: u32,
    pub enabled: bool,
    pub provider_id: String,
    pub base_url: String,
    pub timeout_seconds: u64,
    /// AI Studio key for the cloud Gemini (Nano Banana) image provider.
    /// Present only when that provider is active; local.a1111 ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_api_key: Option<String>,
    /// Image model id for the cloud provider (e.g. "gemini-nano-banana-2.1").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_model: Option<String>,
    /// Local A1111 checkpoint to select for generation (an SDXL checkpoint
    /// name such as "Juggernaut-XI-byRunDiffusion-Lightning"). Sent as
    /// `override_settings.sd_model_checkpoint`; when absent A1111 keeps its
    /// currently loaded checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_checkpoint: Option<String>,
}

impl Default for ImageProviderConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            enabled: false,
            provider_id: PROVIDER_ID.into(),
            base_url: "http://127.0.0.1:7860".into(),
            timeout_seconds: 60,
            gemini_api_key: None,
            gemini_model: None,
            local_checkpoint: None,
        }
    }
}

impl ImageProviderConfig {
    pub fn validate(&self) -> Result<Url, ImageError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION || self.provider_id != PROVIDER_ID {
            return Err(ImageError::InvalidConfig(
                "unsupported schema or provider id".into(),
            ));
        }
        if !(1..=300).contains(&self.timeout_seconds) {
            return Err(ImageError::InvalidConfig(
                "timeoutSeconds must be 1..300".into(),
            ));
        }
        let url = Url::parse(&self.base_url)
            .map_err(|_| ImageError::InvalidConfig("baseUrl is invalid".into()))?;
        if url.scheme() != "http"
            || !matches!(url.host_str(), Some("127.0.0.1" | "::1" | "[::1]"))
            || url.port().is_none()
            || url.username() != ""
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return Err(ImageError::InvalidConfig(
                "baseUrl must be loopback HTTP with an explicit port and no path, credentials, query, or fragment".into(),
            ));
        }
        Ok(url)
    }
}

/// Test-only access to a genuine sealed Automatic1111 probe.
///
/// The helper starts a mock options endpoint and runs [`verify_a1111`]
/// against it, so callers receive evidence that really answered. Nothing here
/// manufactures admission from configuration or a health enum; the mock server
/// owns the only evidence the function can observe.
#[cfg(test)]
pub(crate) fn verified_local_probe_for_tests(
    checkpoint: Option<&str>,
) -> (
    test_support::MockHttpServer,
    ImageProviderConfig,
    crate::provider_readiness::VerifiedA1111,
) {
    // Serialize the probe against the shared test lock: this helper is the
    // funnel for direct (non-worker-path) test probes, so holding the lock
    // here closes the isolation gap for exact-count cache tests without
    // touching call sites. The guard drops before returning, so it can
    // never overlap a join in the caller.
    let _cache_serial = crate::provider_readiness::probe_cache_test_lock();
    let answer = test_support::ok_response(
        &serde_json::to_vec(&serde_json::json!({
            "sd_model_checkpoint": "fixture.safetensors",
            "sd_models": [],
        }))
        .unwrap(),
    );
    // A caller may re-verify the same endpoint while building a gate, then use
    // the sealed evidence for admission; serve that shape twice.
    let server = test_support::MockHttpServer::serve(vec![answer.clone(), answer]);
    let config = ImageProviderConfig {
        enabled: true,
        base_url: server.base_url().to_string(),
        timeout_seconds: 5,
        ..ImageProviderConfig::default()
    };
    let evidence = crate::provider_readiness::verify_a1111(&config, checkpoint);
    (server, config, evidence)
}

pub fn load_config(path: &Path) -> Result<ImageProviderConfig, ImageError> {
    if !path.exists() {
        let config = ImageProviderConfig::default();
        save_config(path, &config)?;
        return Ok(config);
    }
    let config: ImageProviderConfig = serde_json::from_slice(&fs::read(path)?)?;
    config.validate()?;
    Ok(config)
}

pub fn save_config(path: &Path, config: &ImageProviderConfig) -> Result<(), ImageError> {
    config.validate()?;
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| ImageError::InvalidConfig("config path has no parent".into()))?,
    )?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(config)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// What the generated image is for. Only a 3D source image owns the
/// isolated-subject composition contract; general concept art (environments,
/// landscapes, characters, props) is the whole frame and must never be judged
/// by it.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageIntent {
    #[default]
    ConceptArt,
    ThreeDSource,
}

impl ImageIntent {
    /// True only for images that will be reconstructed into geometry.
    pub fn requires_composition_gate(self) -> bool {
        matches!(self, Self::ThreeDSource)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageGenerationRequest {
    pub schema_version: u32,
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub width: u32,
    pub height: u32,
    pub seed: Option<i64>,
    pub steps: u32,
    pub guidance: f32,
    pub output_count: u32,
    /// The model this image must be generated with, decided when the task is
    /// created. Precedence: this explicit selection, else the provider's saved
    /// checkpoint setting, else whatever the provider already has loaded.
    /// Once a job is created this value is pinned into the payload, so a later
    /// settings change can never silently replace the model a job runs with.
    #[serde(default)]
    pub checkpoint: Option<String>,
    /// Defaults to general concept art: no 3D reconstruction contract, so no
    /// automatic regeneration for composition reasons.
    #[serde(default)]
    pub intent: ImageIntent,
}

impl ImageGenerationRequest {
    pub fn normalize(mut self) -> Result<Self, ImageError> {
        let prompt_chars = self.prompt.chars().count();
        let negative_chars = self
            .negative_prompt
            .as_deref()
            .map(str::chars)
            .map(Iterator::count)
            .unwrap_or(0);
        if self.schema_version != REQUEST_SCHEMA_VERSION
            || !(1..=2000).contains(&prompt_chars)
            || negative_chars > 2000
            || !(256..=1024).contains(&self.width)
            || !(256..=1024).contains(&self.height)
            || !self.width.is_multiple_of(64)
            || !self.height.is_multiple_of(64)
            || u64::from(self.width) * u64::from(self.height) * u64::from(self.output_count)
                > 2 * 1024 * 1024
            || !(1..=50).contains(&self.steps)
            || !self.guidance.is_finite()
            || !(1.0..=20.0).contains(&self.guidance)
            || !(1..=2).contains(&self.output_count)
            || self.seed.is_some_and(|seed| seed < 0)
        {
            return Err(ImageError::InvalidRequest(
                "request is outside image generation bounds".into(),
            ));
        }
        if self.seed.is_none() {
            let bytes = Uuid::now_v7().into_bytes();
            self.seed = Some(i64::from_be_bytes(bytes[..8].try_into().unwrap()) & i64::MAX);
        }
        if let Some(checkpoint) = self.checkpoint.as_deref() {
            self.checkpoint = Some(normalize_checkpoint_name(checkpoint)?);
        }
        Ok(self)
    }
}

/// Validates a checkpoint name without touching the filesystem: a provider
/// model file name, never a path. A1111 resolves names inside its own models
/// directory, so separators, traversal segments and absolute paths are
/// rejected here instead of being handed to the engine.
pub fn normalize_checkpoint_name(name: &str) -> Result<String, ImageError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > 256
        || name.chars().any(char::is_control)
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
        || !name.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    ' ' | '-' | '_' | '.' | '(' | ')' | '[' | ']' | '+'
                )
        })
    {
        return Err(ImageError::InvalidRequest(format!(
            "checkpoint {name:?} is not a provider model file name"
        )));
    }
    Ok(name.to_string())
}

/// Comparison key for a checkpoint name: A1111 titles and filenames differ by
/// their ` [hash]` display suffix and `.safetensors`/`.ckpt` extension.
fn checkpoint_stem(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let stem = lower.split(" [").next().unwrap_or(&lower).trim();
    stem.strip_suffix(".safetensors")
        .or_else(|| stem.strip_suffix(".ckpt"))
        .or_else(|| stem.strip_suffix(".pt"))
        .unwrap_or(stem)
        .to_string()
}

/// True when both names refer to the same provider checkpoint.
pub fn checkpoint_matches(left: &str, right: &str) -> bool {
    checkpoint_stem(left) == checkpoint_stem(right)
}

/// Resolves the checkpoint a new job will use and proves it is installed.
///
/// Precedence: the explicit task selection, else the provider's saved
/// checkpoint. `None` means "keep whatever the provider has loaded" — never a
/// substitute model. An unavailable selection is an actionable error listing
/// what the provider actually offers; it is never silently swapped.
pub fn resolve_checkpoint(
    config: &ImageProviderConfig,
    explicit: Option<&str>,
) -> Result<Option<String>, ImageError> {
    let requested = explicit
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            config
                .local_checkpoint
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
        });
    let Some(requested) = requested else {
        return Ok(None);
    };
    let requested = normalize_checkpoint_name(requested)?;
    let available = list_checkpoints(config).map_err(|error| {
        ImageError::Unavailable(format!(
            "could not verify checkpoint {requested:?} against Automatic1111: {error}"
        ))
    })?;
    if let Some(found) = available
        .iter()
        .find(|checkpoint| checkpoint_matches(&checkpoint.name, &requested))
    {
        return Ok(Some(found.name.clone()));
    }
    let names = available
        .iter()
        .map(|checkpoint| checkpoint.name.as_str())
        .take(10)
        .collect::<Vec<_>>();
    Err(ImageError::InvalidRequest(format!(
        "requested checkpoint {requested:?} is not available in Automatic1111; available: {}",
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    )))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageJobPayload {
    pub provider_id: String,
    pub provider_version: String,
    pub provider_license: LicenseMetadata,
    pub request: ImageGenerationRequest,
    /// Cloud-only: AI Studio key captured at job creation so the worker
    /// thread can call generateContent without reading the LLM config.
    /// None for local.a1111 jobs. NEVER serialized: payload JSON is
    /// persisted to the project database (and rewritten on crop-retry
    /// reseeding), so serializing this would leak the credential to disk.
    /// `execute_cloud_at` falls back to the provider config's key whenever
    /// this is absent (e.g. a payload recovered from the database).
    #[serde(default, skip_serializing)]
    pub gemini_api_key: Option<String>,
}

impl ImageJobPayload {
    /// The same request as a command for `manifest`'s provider, run by the
    /// failover chain when an earlier leg is rate limited. The manifest
    /// drives the provenance metadata (id, version, license) and the API
    /// key never travels to another provider; promotion records whichever
    /// provider actually generated the output.
    pub fn as_fallback_for(&self, manifest: &ProviderManifest) -> ImageJobPayload {
        ImageJobPayload {
            provider_id: manifest.provider_id.clone(),
            provider_version: manifest.version.clone(),
            provider_license: manifest.license.clone(),
            request: self.request.clone(),
            gemini_api_key: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GeneratedOutput {
    pub staging_path: PathBuf,
    pub bytes: Vec<u8>,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub checksum: String,
    pub actual_seed: i64,
}

#[derive(Clone, Debug)]
pub struct AdapterResult {
    pub outputs: Vec<GeneratedOutput>,
    pub model_identifier: Option<String>,
}

#[derive(Debug, Error)]
pub enum ImageError {
    #[error("invalid image provider config: {0}")]
    InvalidConfig(String),
    #[error("invalid image generation request: {0}")]
    InvalidRequest(String),
    #[error("image provider unavailable: {0}")]
    Unavailable(String),
    #[error("image provider timed out")]
    Timeout,
    #[error("image provider returned retryable status {0}")]
    Server(u16),
    /// Every command in the failover chain failed. `failures` records each
    /// provider with its reason in order — structured, so per-provider
    /// failure metrics never parse prose. The display message derives from
    /// the records via `render_trail` + `recovery_hint`, e.g. "cloud.gemini
    /// (429 rate limited) → local.a1111 (image provider unavailable: ...)
    /// Recovery: ...".
    #[error(
        "image provider failover exhausted: {}{}",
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
    #[error(
        "generated concept was cropped (subject touches the image edge); retrying with a fresh seed"
    )]
    CroppedComposition,
    #[error(
        "model selection failed: requested {requested:?} but the provider generated with {reported:?}"
    )]
    ModelMismatch { requested: String, reported: String },
    #[error(
        "generated concept still failed the 3D-safety gate after all retries (subject too large in frame or cropped)"
    )]
    CompositionRejected,
    #[error("local image provider rejected request with status {0}")]
    Rejected(u16),
    #[error("Gemini image provider rejected request (HTTP {status}): {message}")]
    CloudRejected { status: u16, message: String },
    /// The Gemini image API refused the request because this key's quota is
    /// exhausted (HTTP 429). `retry_after_seconds` is the provider's own hint
    /// (`RetryInfo.retryDelay`, else `Retry-After`), so the scheduler can wait
    /// for the quota window instead of burning every attempt inside a second.
    #[error("{message}")]
    QuotaExhausted {
        retry_after_seconds: Option<u64>,
        message: String,
    },
    #[error("malformed local image provider output: {0}")]
    Malformed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("http client error: {0}")]
    Http(String),
}

impl ImageError {
    /// This attempt was refused for rate/quota reasons: the provider asked for
    /// time, not for a different request. A limited provider is worth stepping
    /// past in a failover chain, and the scheduler waits out its window instead
    /// of retrying into a wall.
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

    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Unavailable(_)
                | Self::Timeout
                | Self::Server(_)
                // A quota window resets on its own; the scheduler honors the
                // provider's delay before trying again.
                | Self::QuotaExhausted { .. }
                // A failover chain is only entered through a transient 429;
                // a later attempt may find cloud quota restored or the
                // offline fallback running.
                | Self::FailoverExhausted { .. }
        )
    }

    /// True when the request payload should be mutated before the next
    /// explicitly authorized attempt. Automatic retries never happen for
    /// composition verdicts: one Create is one inference.
    pub fn needs_reseed(&self) -> bool {
        false
    }
}

/// Checks the model the provider reports against the model the job requested.
/// A provider that generated with a different checkpoint than the one asked
/// for is a failure, not a silent substitution; an unreported model is left
/// unknown rather than invented.
pub fn verify_model(requested: Option<&str>, reported: Option<&str>) -> Result<(), ImageError> {
    match (requested, reported) {
        (Some(requested), Some(reported)) if !checkpoint_matches(requested, reported) => {
            Err(ImageError::ModelMismatch {
                requested: requested.to_string(),
                reported: reported.to_string(),
            })
        }
        _ => Ok(()),
    }
}

fn client(config: &ImageProviderConfig) -> Result<Client, ImageError> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(config.timeout_seconds.min(10)))
        .timeout(Duration::from_secs(config.timeout_seconds))
        .build()
        .map_err(|error| ImageError::Http(error.to_string()))
}

fn endpoint(config: &ImageProviderConfig, path: &str) -> Result<Url, ImageError> {
    let mut url = config.validate()?;
    url.set_path(path);
    Ok(url)
}

/// Provider probe — safe from ANY caller context. The body runs on its own
/// OS thread because `reqwest::blocking` clients own an internal runtime that
/// panics when created or dropped inside an async runtime ("Cannot drop a
/// runtime in a context where blocking is not allowed"). This used to kill
/// the async create command mid-flight and hang the job card at "creating".
/// Probe one provider by id and ignore every other configured provider.
///
/// Callers that are about a specific provider must ask for it: the local
/// engine's readiness and the registry's A1111 state used to come from `health`,
/// which switches to the cloud as soon as a Gemini key is mirrored into the
/// config — so the local path was gated on cloud health and never ran.
pub fn health_for(config: &ImageProviderConfig, provider_id: &str) -> Result<(), ImageError> {
    let config = config.clone();
    let provider_id = provider_id.to_string();
    std::thread::spawn(move || health_blocking(&config, &provider_id))
        .join()
        .unwrap_or_else(|_| Err(ImageError::Unavailable("health probe panicked".into())))
}

fn health_blocking(config: &ImageProviderConfig, provider_id: &str) -> Result<(), ImageError> {
    if provider_id == CLOUD_PROVIDER_ID {
        // Cloud Gemini: the key itself is the only requirement (the local
        // engine toggle does not gate it). A cheap models.list call proves the
        // key actually works.
        if config
            .gemini_api_key
            .as_deref()
            .map(str::trim)
            .is_none_or(|key| key.is_empty())
        {
            return Err(ImageError::InvalidConfig(
                "geminiApiKey missing for cloud.gemini health check".into(),
            ));
        }
        let url = format!("{}/v1/models", crate::image_generation::CLOUD_BASE_URL);
        let response = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|error| ImageError::Http(error.to_string()))?
            .get(&url)
            .header(
                "x-goog-api-key",
                config.gemini_api_key.clone().unwrap_or_default(),
            )
            .send()
            .map_err(classify_transport)?;
        return classify_status(response.status());
    }
    if !config.enabled {
        return Err(ImageError::Unavailable(
            "provider is not configured or enabled".into(),
        ));
    }
    let response = client(config)?
        .get(endpoint(config, "/sdapi/v1/options")?)
        .send()
        .map_err(classify_transport)?;
    classify_status(response.status())?;
    Ok(())
}

/// One live read of the engine's own progress endpoint.
///
/// `fraction` comes straight from A1111 (`0.0..=1.0`), never from elapsed
/// time, so the bar can only move when the engine actually advances.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EngineProgress {
    pub fraction: f64,
    pub step: u32,
    pub steps: u32,
    pub eta_seconds: f64,
}

/// Ask A1111 how far the running generation is.
///
/// `None` means the engine did not answer usefully (idle, starting, busy past
/// the 700 ms budget, or a non-local provider): callers must keep the previous
/// value and show an indeterminate state instead of inventing a number.
///
/// The query has to be set as a query: `Url::set_path` percent-encodes `?`, so
/// folding it into the path turned this request into
/// `/sdapi/v1/progress%3Fskip_current_image=true` — a 404 that made every poll
/// answer `None` and left the job bar at its claim mark for the whole run.
fn progress_endpoint(config: &ImageProviderConfig) -> Result<Url, ImageError> {
    let mut url = endpoint(config, "/sdapi/v1/progress")?;
    url.set_query(Some("skip_current_image=true"));
    Ok(url)
}

pub fn engine_progress(config: &ImageProviderConfig) -> Option<EngineProgress> {
    if config.provider_id != PROVIDER_ID {
        return None;
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(700))
        .connect_timeout(Duration::from_millis(700))
        .build()
        .ok()?;
    let url = progress_endpoint(config).ok()?;
    let body: serde_json::Value = client.get(url).send().ok()?.json().ok()?;
    progress_from_json(&body)
}

/// Pure parser for A1111's `/sdapi/v1/progress` payload.
pub fn progress_from_json(body: &serde_json::Value) -> Option<EngineProgress> {
    let fraction = body.get("progress")?.as_f64()?;
    if !fraction.is_finite() {
        return None;
    }
    let state = body.get("state");
    let steps = state
        .and_then(|state| state.get("sampling_steps"))
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u32;
    let step = state
        .and_then(|state| state.get("sampling_step"))
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u32;
    let eta_seconds = body
        .get("eta_relative")
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0)
        .max(0.0);
    Some(EngineProgress {
        fraction: fraction.clamp(0.0, 1.0),
        step,
        steps,
        eta_seconds,
    })
}

/// Map engine evidence onto the job's generation band.
///
/// The claim writes 5 %, the provider response writes 60 %, so generation owns
/// 10..=55: real step progress moves inside that band and a retry that restarts
/// sampling can never look like it went backwards past the claim mark.
pub fn progress_percent(engine: EngineProgress) -> u32 {
    let scaled = 10.0 + engine.fraction * 45.0;
    (scaled.round() as u32).clamp(10, 55)
}

/// The A1111 txt2img body for one request. The checkpoint override comes only
/// from the request's pinned selection; with none, the provider keeps whatever
/// it has loaded instead of being switched to a stale setting.
fn local_txt2img_body(request: &ImageGenerationRequest) -> serde_json::Value {
    let checkpoint = request
        .checkpoint
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let mut body = serde_json::json!({
        "prompt": request.prompt,
        "negative_prompt": request.negative_prompt.as_deref().unwrap_or(""),
        "width": request.width,
        "height": request.height,
        "seed": request.seed.unwrap(),
        "steps": request.steps,
        "cfg_scale": request.guidance,
        "sampler_name": sampler_for_model(checkpoint),
        "batch_size": request.output_count,
        "n_iter": 1,
        "send_images": true,
        "save_images": false
    });
    if let Some(checkpoint) = checkpoint {
        // Select the pinned checkpoint for this request and keep it loaded
        // afterwards (swapping models per request would be pure overhead).
        body["override_settings"] = serde_json::json!({ "sd_model_checkpoint": checkpoint });
        body["override_settings_restore_afterwards"] = serde_json::json!(false);
    }
    body
}

pub fn execute_http(
    payload: &ImageJobPayload,
    config: &ImageProviderConfig,
) -> Result<Vec<u8>, ImageError> {
    validate_payload(payload)?;
    let request = &payload.request;
    // Cloud adapters carry no key in the payload: the worker reads their
    // documented environment variable at execution time, so a credential is
    // never persisted to the project database.
    if let Some(adapter) = crate::image_adapters::from_provider_id(&payload.provider_id) {
        let credential = adapter.credential().ok_or_else(|| {
            ImageError::InvalidConfig(format!(
                "{} needs {} set in the environment",
                adapter.display_name(),
                adapter.credential_env()
            ))
        })?;
        return crate::image_adapters::execute(adapter, request, &credential);
    }
    if payload.provider_id == CLOUD_PROVIDER_ID {
        // Cloud jobs carry their own key and must not depend on the separate
        // local A1111 provider toggle being enabled.
        return execute_cloud(request, config, payload.gemini_api_key.as_deref());
    }
    if !config.enabled {
        return Err(ImageError::Unavailable("provider is disabled".into()));
    }
    // No health probe runs here. A previous version submitted a 64×64 one-step
    // txt2img before every generation to detect a wedged engine; that was real,
    // hidden GPU inference and an unauthorized attempt. Generation now makes
    // exactly one provider request: the authorized one. Whether the engine can
    // actually render is proven by that request succeeding, never by a probe.
    // Reachability/model availability are checked over GET endpoints only.
    // The job's own pinned checkpoint is the selection of record. The saved
    // provider setting is only a default applied (and validated) when the job
    // was created, so editing it later cannot redirect a queued job.
    let body = local_txt2img_body(request);
    let mut response = client(config)?
        .post(endpoint(config, "/sdapi/v1/txt2img")?)
        .json(&body)
        .send()
        .map_err(classify_transport)?;
    classify_status(response.status())?;
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(classify_body_io)?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(ImageError::Malformed("response exceeds 40 MiB".into()));
    }
    Ok(bytes)
}

/// SD1.x-family checkpoint name markers. Those models are trained at
/// 512×512 and generate structurally broken outputs above it — the model
/// stitches several partial subjects together (a wheel inside a body panel,
/// the subject cut mid-frame). Positive identification only: an
/// unrecognized checkpoint name keeps the requested size.
const SD1_FAMILY_MARKERS: [&str; 10] = [
    "v1-5",
    "v1_5",
    "v1.5",
    "sd15",
    "sd-1.5",
    "sd-v1",
    "v1-4",
    "v1_4",
    "v1.4",
    "1-5-pruned",
];

/// True when `model` names an SD1.x checkpoint (see [`SD1_FAMILY_MARKERS`]).
fn is_sd1_family(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    SD1_FAMILY_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Fits `width × height` into the model's native ceiling, rounded onto the
/// 64px grid A1111 requires. Unchanged when the model is not SD1-family or
/// the size already fits.
fn adapt_size_to_model(model: &str, width: u32, height: u32) -> (u32, u32) {
    const SD1_MAX_SIDE: u32 = 512;
    if !is_sd1_family(model) {
        return (width, height);
    }
    let longest = width.max(height);
    if longest <= SD1_MAX_SIDE {
        return (width, height);
    }
    let scale = SD1_MAX_SIDE as f32 / longest as f32;
    let shrink = |side: u32| (((side as f32 * scale / 64.0).round() as u32) * 64).clamp(256, 1024);
    (shrink(width), shrink(height))
}

/// SD1.x outputs melt above their native resolution — rewrite the request
/// size in place so the A1111 body, the response dimension check and the
/// recorded provenance settings all agree on the size actually generated.
fn adapt_request_to_model(request: &mut ImageGenerationRequest, model: &str) {
    (request.width, request.height) = adapt_size_to_model(model, request.width, request.height);
}

/// Few-step distilled checkpoint families (Lightning/Turbo/Hyper/LCM). Their
/// published recipes assume a single-digit step budget and near-1 guidance —
/// standard SD1/SDXL schedules burn the image to a crisp.
const FEW_STEP_MARKERS: [&str; 4] = ["lightning", "turbo", "hyper", "lcm"];

/// True when `model` names a few-step distilled checkpoint.
fn is_few_step_family(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    FEW_STEP_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// True when `name` names the commercial-safe SDXL base 1.0 checkpoint
/// (filename with or without extension, any case, optional A1111 hash
/// suffix). Exact match only — "sd_xl_base_1.0_refiner" is a different model.
fn is_sdxl_base_checkpoint(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let stem = lower.split(" [").next().unwrap_or(&lower).trim();
    let stem = stem.strip_suffix(".safetensors").unwrap_or(stem);
    stem == "sd_xl_base_1.0"
}

/// Clamp the request to a few-step checkpoint's recipe (Juggernaut XI
/// Lightning publishes 5–7 steps at CFG 1.5–2.0). Longer schedules or higher
/// guidance overcook the output; 8/2.0 keeps the ceiling of the family.
fn adapt_request_to_few_step(request: &mut ImageGenerationRequest) {
    request.steps = request.steps.min(8);
    request.guidance = request.guidance.min(2.0);
}

/// Sampler pairings: few-step checkpoints are distilled for DPM++ SDE;
/// everything else keeps A1111's default ("Euler a") explicitly so the body
/// is deterministic regardless of what the A1111 UI was left on.
fn sampler_for_model(model: Option<&str>) -> &'static str {
    if model.is_some_and(is_few_step_family) {
        "DPM++ SDE Karras"
    } else {
        "Euler a"
    }
}

/// Reads the loaded checkpoint name from an A1111 `/sdapi/v1/options`
/// response; unknown shapes answer `None` (no adaptation).
fn checkpoint_from_options(options: &serde_json::Value) -> Option<String> {
    options
        .get("sd_model_checkpoint")
        .or_else(|| options.get("sd_checkpoint_name"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .map(str::to_string)
}

/// Probes which checkpoint A1111 has loaded. Any failure answers `None`:
/// size adaptation is an optimization, never a precondition for generating.
fn probe_checkpoint(config: &ImageProviderConfig) -> Option<String> {
    let response = client(config)
        .ok()?
        .get(endpoint(config, "/sdapi/v1/options").ok()?)
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().ok()?;
    checkpoint_from_options(&body)
}

/// A checkpoint A1111 can load, from its live `/sdapi/v1/sd-models` list.
/// `name` is the A1111 checkpoint filename — the exact value a quick switch
/// should pin as `localCheckpoint` (title or filename both resolve).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointInfo {
    pub name: String,
    pub few_step: bool,
    pub sd1_family: bool,
    pub commercial_safe: bool,
    pub license: String,
}

/// Family and license classification for one checkpoint name. Only SDXL
/// base 1.0 is claimed commercial-safe (CreativeML OpenRAIL++-M); anything
/// else is honestly "unknown" rather than assumed safe.
fn checkpoint_info_for(name: &str) -> CheckpointInfo {
    let commercial_safe = is_sdxl_base_checkpoint(name);
    CheckpointInfo {
        name: name.to_string(),
        few_step: is_few_step_family(name),
        sd1_family: is_sd1_family(name),
        commercial_safe,
        license: if commercial_safe {
            SDXL_BASE_LICENSE.to_string()
        } else {
            "Unknown — verify before commercial use".to_string()
        },
    }
}

/// The checkpoints A1111 can currently load, in its listing order. Read-only
/// metadata for the Image Generator quick switch.
pub fn list_checkpoints(config: &ImageProviderConfig) -> Result<Vec<CheckpointInfo>, ImageError> {
    let response = client(config)?
        .get(endpoint(config, "/sdapi/v1/sd-models")?)
        .send()
        .map_err(classify_transport)?;
    classify_status(response.status())?;
    let models: Vec<serde_json::Value> = response
        .json()
        .map_err(|error| ImageError::Malformed(format!("invalid model list: {error}")))?;
    Ok(models
        .iter()
        .filter_map(checkpoint_name)
        .map(|name| checkpoint_info_for(&name))
        .collect())
}

/// A1111 model-list entry → the override-safe checkpoint name: the file
/// basename (what `get_closet_checkpoint_match` resolves), falling back to
/// the title with its display-hash suffix stripped.
fn checkpoint_name(entry: &serde_json::Value) -> Option<String> {
    let name = entry
        .get("filename")
        .and_then(|value| value.as_str())
        .map(|path| path.rsplit(['/', '\\']).next().unwrap_or(path).to_string())
        .or_else(|| {
            entry
                .get("title")
                .and_then(|value| value.as_str())
                .map(|title| title.split(" [").next().unwrap_or(title).trim().to_string())
        })?
        .trim()
        .to_string();
    (!name.is_empty() && name.len() <= 256).then_some(name)
}

/// Providers with an execution adapter in this module. Chain membership
/// needs BOTH a manifest and an adapter: a manifest-declared provider
/// without one cannot be executed here, and running it through the wrong
/// wire protocol under its own label would falsify provenance. Adding
/// provider N means registering its manifest AND adding the adapter arm in
/// `execute_http`.
fn has_adapter(provider_id: &str) -> bool {
    // The cloud adapters added in image_adapters execute through this same
    // pipeline (staging, validation, promotion), so their ids are adapters.
    if crate::image_adapters::is_adapter_provider(provider_id) {
        return true;
    }
    matches!(provider_id, PROVIDER_ID | CLOUD_PROVIDER_ID)
}

/// Fallback leg label in the failover trail; offline providers say so.
fn fallback_label(manifest: &ProviderManifest) -> String {
    let suffix = match manifest.classification {
        Classification::Local => "offline fallback",
        Classification::Remote => "fallback",
    };
    format!("{} ({suffix})", manifest.provider_id)
}

/// The structured trail records live in `providers` — one shape shared by
/// the image and video failover chains (and their `provider_failed` job
/// events). Re-exported here so image-side call sites read naturally.
pub use crate::providers::{ProviderFailure, ProviderFailureKind, recovery_hint, render_trail};

/// Canonical admission for one failover leg. Only a verified A1111 leg may
/// execute, under the exact endpoint/configuration and pinned checkpoint it
/// will use. Every adapter and cloud leg stays Unknown, even when configured,
/// and ends the chain without a request.
fn admit_failover_leg(
    payload: &ImageJobPayload,
    config: &ImageProviderConfig,
) -> Result<(), ImageError> {
    if payload.provider_id != PROVIDER_ID {
        let refusal = crate::provider_readiness::unverified_capability_refusal(
            &payload.provider_id,
            crate::providers::Capability::TextToImage,
        );
        return Err(ImageError::Unavailable(format!(
            "{}: {}",
            refusal.code,
            refusal.message()
        )));
    }
    let evidence =
        crate::provider_readiness::verify_a1111(config, payload.request.checkpoint.as_deref());
    evidence
        .admit(config, payload.request.checkpoint.as_deref())
        .map_err(|refusal| {
            ImageError::Unavailable(format!("{}: {}", refusal.code, refusal.message()))
        })?;
    Ok(())
}

/// One provider attempt in a failover chain: `label` names the provider in
/// the failover trail, `payload` is the command the provider executes.
#[derive(Clone, Debug)]
pub struct FailoverCommand {
    pub label: String,
    pub payload: ImageJobPayload,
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
    pub payload: ImageJobPayload,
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

/// Executes image-generation commands in order and fails over to the next
/// command when the current one is rate limited (HTTP 429). This is the auto
/// provider fallback: a quota hit on one provider runs the next chain
/// command inside the SAME attempt instead of spending the attempt waiting
/// out the quota window. The chain is N-provider and manifest-driven — see
/// `for_payload` and `ProviderRegistry::failover_candidates`.
///
/// Any non-429 error is terminal for the chain — permanent rejections are
/// request-shaped (they reject on every provider) and other transient errors
/// belong to the job-level auto-retry loop. When no failover happened the
/// provider error is returned unchanged, so single-command chains keep their
/// exact error classification.
pub struct FailoverCommandExecutor {
    commands: Vec<FailoverCommand>,
    engine_healer: Option<std::sync::Arc<crate::providers::EngineHealer>>,
    /// Providers whose quota window is shut, with the seconds left. Their legs
    /// are recorded as refused and skipped without a request.
    closed: Vec<(String, u64)>,
}

impl FailoverCommandExecutor {
    pub fn new(command: FailoverCommand) -> Self {
        Self {
            commands: vec![command],
            engine_healer: None,
            closed: Vec::new(),
        }
    }

    /// Providers whose stated window is still shut: the chain skips their legs
    /// instead of submitting into a quota the provider already closed on the
    /// queue. The remaining seconds feed the same quota hint as a live 429, so
    /// the job parks rather than spending its attempts.
    pub fn with_closed_providers(mut self, closed: Vec<(String, u64)>) -> Self {
        self.closed = closed;
        self
    }

    pub fn then(mut self, command: FailoverCommand) -> Self {
        self.commands.push(command);
        self
    }

    /// Self-healing hook: when a local engine is unreachable, the chain
    /// restarts it (via the runtime manager, behind this hook) and retries
    /// that leg once before abandoning it.
    pub fn with_engine_healer(
        mut self,
        heal: std::sync::Arc<crate::providers::EngineHealer>,
    ) -> Self {
        self.engine_healer = Some(heal);
        self
    }

    /// The manifest-driven image-job chain: the job's own provider first
    /// (its payload verbatim — a cloud job's API key rides only on this
    /// leg), then every `candidates` entry with an execution adapter here,
    /// in the registry's chain order and de-duplicated against the primary.
    /// Candidates come from
    /// `ProviderRegistry::failover_candidates(Capability::TextToImage)`;
    /// each fallback leg carries its manifest's provenance metadata and no
    /// key.
    pub fn for_payload(payload: &ImageJobPayload, candidates: &[ProviderManifest]) -> Self {
        let mut chain = Self::new(FailoverCommand {
            label: payload.provider_id.clone(),
            payload: payload.clone(),
        });
        for manifest in candidates {
            if manifest.provider_id == payload.provider_id || !has_adapter(&manifest.provider_id) {
                continue;
            }
            chain = chain.then(FailoverCommand {
                label: fallback_label(manifest),
                payload: payload.as_fallback_for(manifest),
            });
        }
        chain
    }

    pub fn execute(self, config: &ImageProviderConfig) -> Result<FailoverOutcome, ImageError> {
        self.execute_with_probe(config, execute_http, probe_checkpoint, true)
    }

    /// Test seam: `run` replaces the HTTP adapter and the checkpoint probe
    /// is inert, while every leg still passes production canonical admission.
    #[cfg(test)]
    fn execute_with(
        self,
        config: &ImageProviderConfig,
        run: impl Fn(&ImageJobPayload, &ImageProviderConfig) -> Result<Vec<u8>, ImageError>,
    ) -> Result<FailoverOutcome, ImageError> {
        self.execute_with_probe(config, run, |_| None, true)
    }

    /// Test-only chain-state harness. This intentionally does not perform
    /// production admission: the leg labels and provider IDs below are chain
    /// fixtures for ordering, healing, quota and trail behavior, not evidence
    /// that unverified providers may execute in production. Production uses
    /// [`Self::execute`] or [`Self::execute_with`], both of which admit legs.
    #[cfg(test)]
    fn execute_chain_graph_for_tests(
        self,
        config: &ImageProviderConfig,
        run: impl Fn(&ImageJobPayload, &ImageProviderConfig) -> Result<Vec<u8>, ImageError>,
    ) -> Result<FailoverOutcome, ImageError> {
        self.execute_with_probe(config, run, |_| None, false)
    }

    fn execute_with_probe(
        self,
        config: &ImageProviderConfig,
        run: impl Fn(&ImageJobPayload, &ImageProviderConfig) -> Result<Vec<u8>, ImageError>,
        probe: impl Fn(&ImageProviderConfig) -> Option<String>,
        admission: bool,
    ) -> Result<FailoverOutcome, ImageError> {
        let healer = self.engine_healer.clone();
        let total = self.commands.len();
        let mut commands = self.commands.into_iter();
        let mut current = commands
            .next()
            .ok_or_else(|| ImageError::InvalidConfig("failover chain is empty".into()))?;
        let mut failures: Vec<ProviderFailure> = Vec::new();
        // The chain outlives each leg's error, but the reset a limited leg named
        // must survive it: see `FailoverExhausted::retry_after_seconds`.
        let mut quota_hint: Option<u64> = None;
        let mut healed_leg = false;
        loop {
            let last = failures.len() + 1 >= total;
            if admission && let Err(error) = admit_failover_leg(&current.payload, config) {
                // Canonical admission failure never fails over: an unverified
                // provider is not an alternative route.
                if failures.is_empty() {
                    return Err(error);
                }
                failures.push(current.failure(ProviderFailureKind::Terminal, &error.to_string()));
                return Err(ImageError::FailoverExhausted {
                    failures,
                    retry_after_seconds: quota_hint,
                });
            }
            // SD1.x checkpoints melt above their native 512px (wheels inside
            // body panels, subjects cut mid-frame) — adapt the leg's request
            // to the loaded checkpoint before executing it. The mutated
            // request travels with the outcome so the response dimension
            // check and the recorded provenance settings both see the size
            // actually generated.
            let mut payload = current.payload.clone();
            if payload.provider_id == PROVIDER_ID {
                // The job's pinned checkpoint is what override_settings will
                // load; without one, size adaptation follows whatever A1111
                // already has loaded (read-only probe).
                let model = payload
                    .request
                    .checkpoint
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .or_else(|| probe(config));
                if let Some(model) = model {
                    adapt_request_to_model(&mut payload.request, &model);
                    if is_few_step_family(&model) {
                        adapt_request_to_few_step(&mut payload.request);
                    }
                }
            }
            if let Some(&(_, seconds)) = self
                .closed
                .iter()
                .find(|(provider, _)| *provider == payload.provider_id)
            {
                quota_hint = quota_hint.max(Some(seconds));
                failures.push(current.failure(
                    ProviderFailureKind::RateLimited,
                    &format!("quota window still shut ({seconds}s left)"),
                ));
                if last {
                    return Err(ImageError::FailoverExhausted {
                        failures,
                        retry_after_seconds: quota_hint,
                    });
                }
                current = commands.next().expect("chain length pre-checked");
                healed_leg = false;
                continue;
            }
            match run(&payload, config) {
                Ok(bytes) => {
                    return Ok(FailoverOutcome {
                        payload,
                        bytes,
                        failures,
                    });
                }
                Err(error) if !last && error.rate_limited() => {
                    // The trail keeps the honest reason: a cloud quota rejection
                    // carries the provider's own reset hint, a local 429 does not.
                    quota_hint = quota_hint.max(error.retry_after_seconds());
                    let detail = match &error {
                        ImageError::Server(_) => "429 rate limited".to_string(),
                        other => other.to_string(),
                    };
                    failures.push(current.failure(ProviderFailureKind::RateLimited, &detail));
                    current = commands.next().expect("chain length pre-checked");
                    healed_leg = false;
                }
                Err(error) => {
                    // Self-healing failover: an unreachable local engine is
                    // restarted through the runtime manager and its leg
                    // retried once before the chain abandons it. A refused or
                    // failed heal falls through to the normal handling below.
                    if !healed_leg
                        && matches!(
                            error,
                            ImageError::Unavailable(_) | ImageError::Timeout | ImageError::Http(_)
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
                    // No checkpoint-level fallback: replacing the requested
                    // model with another one is exactly the silent
                    // substitution this contract forbids. A model-attributable
                    // failure surfaces to the user with the requested name.
                    if failures.is_empty() {
                        return Err(error);
                    }
                    quota_hint = quota_hint.max(error.retry_after_seconds());
                    failures
                        .push(current.failure(ProviderFailureKind::Terminal, &error.to_string()));
                    return Err(ImageError::FailoverExhausted {
                        failures,
                        retry_after_seconds: quota_hint,
                    });
                }
            }
        }
    }
}

/// Cloud Gemini (Nano Banana) text-to-image. Returns raw JSON so the
/// existing parse path can stage/promote outputs unchanged.
fn execute_cloud(
    request: &ImageGenerationRequest,
    config: &ImageProviderConfig,
    payload_key: Option<&str>,
) -> Result<Vec<u8>, ImageError> {
    execute_cloud_at(request, config, payload_key, CLOUD_BASE_URL)
}

fn execute_cloud_at(
    request: &ImageGenerationRequest,
    config: &ImageProviderConfig,
    payload_key: Option<&str>,
    base_url: &str,
) -> Result<Vec<u8>, ImageError> {
    let key = payload_key
        .or(config.gemini_api_key.as_deref())
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            ImageError::InvalidConfig("geminiApiKey missing for cloud.gemini job".into())
        })?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(CLOUD_TIMEOUT_SECONDS))
        .build()
        .map_err(|error| ImageError::Http(error.to_string()))?;
    let models_url = format!("{}/v1/models", base_url.trim_end_matches('/'));
    let mut models_response = client
        .get(&models_url)
        .header("x-goog-api-key", key)
        .send()
        .map_err(|error| classify_cloud_transport(error, base_url))?;
    classify_cloud_status(&mut models_response)?;
    let mut models_bytes = Vec::new();
    models_response
        .by_ref()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut models_bytes)
        .map_err(classify_body_io)?;
    if models_bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(ImageError::Malformed(
            "Gemini model list exceeds 40 MiB".into(),
        ));
    }
    let models: GeminiModelsResponse = serde_json::from_slice(&models_bytes)
        .map_err(|_| ImageError::Malformed("invalid Gemini model-list JSON".into()))?;
    let preferred_model = config
        .gemini_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(CLOUD_DEFAULT_MODEL);
    let model = resolve_cloud_image_model(&models, preferred_model)?;
    let url = format!(
        "{}/v1/models/{}:generateContent",
        base_url.trim_end_matches('/'),
        model
    );
    // When two variants are requested we ask twice — Nano Banana always
    // returns exactly one image per call.
    let mut encoded = Vec::new();
    for index in 0..request.output_count {
        if index > 0 {
            std::thread::sleep(Duration::from_secs(2));
        }
        let body = serde_json::json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": request.prompt}]
            }],
            "generationConfig": {
                "responseModalities": ["TEXT", "IMAGE"]
            }
        });
        let mut response = client
            .post(&url)
            .header("x-goog-api-key", key)
            .json(&body)
            .send()
            .map_err(|error| classify_cloud_transport(error, base_url))?;
        classify_cloud_status(&mut response)?;
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(classify_body_io)?;
        if bytes.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(ImageError::Malformed("response exceeds 40 MiB".into()));
        }
        let parsed: GeminiImageResponse = serde_json::from_slice(&bytes)
            .map_err(|_| ImageError::Malformed("invalid Gemini response JSON".into()))?;
        let data = parsed
            .candidates
            .iter()
            .filter_map(|c| c.content.as_ref())
            .flat_map(|c| c.parts.iter())
            .find_map(|p| p.inline_data.as_ref())
            .ok_or_else(|| ImageError::Malformed("no image data in Gemini response".into()))?;
        encoded.push(data.data.clone());
    }
    // A1111-style wrapper: parse_response reads images[] + optional info.
    let wrapper = serde_json::json!({
        "images": encoded,
        "info": serde_json::json!({ "model": model })
    })
    .to_string()
    .into_bytes();
    Ok(wrapper)
}

fn resolve_cloud_image_model(
    models: &GeminiModelsResponse,
    preferred_model: &str,
) -> Result<String, ImageError> {
    let has_generate_content = |model_id: &str| {
        models.models.iter().any(|model| {
            model.name.strip_prefix("models/").unwrap_or(&model.name) == model_id
                && model
                    .supported_generation_methods
                    .iter()
                    .any(|method| method == "generateContent")
        })
    };

    if has_generate_content(preferred_model) {
        return Ok(preferred_model.to_string());
    }
    CLOUD_IMAGE_MODEL_FALLBACKS
        .iter()
        .copied()
        .find(|model_id| has_generate_content(model_id))
        .map(str::to_string)
        .ok_or_else(|| {
            ImageError::InvalidConfig(
                "this Gemini API key has no supported image-generation model; enable Gemini image generation for the key in Google AI Studio".into(),
            )
        })
}

fn classify_cloud_status(response: &mut reqwest::blocking::Response) -> Result<(), ImageError> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    // A 429 is a quota statement, not a transient hiccup: Google states when
    // the key may try again, and dropping that hint is what made five attempts
    // burn in ~130 ms on a quota window 10 hours wide.
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        const MAX_QUOTA_BYTES: u64 = 16 * 1024;
        let mut bytes = Vec::new();
        let _ = response
            .by_ref()
            .take(MAX_QUOTA_BYTES + 1)
            .read_to_end(&mut bytes);
        let body = (bytes.len() as u64 <= MAX_QUOTA_BYTES).then_some(bytes.as_slice());
        return Err(quota_rejection(body, retry_after.as_deref()));
    }
    if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
        return classify_status(status);
    }

    const MAX_ERROR_BYTES: u64 = 8 * 1024;
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_ERROR_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(classify_body_io)?;
    let message = if bytes.len() as u64 > MAX_ERROR_BYTES {
        "provider error details exceeded the size limit".to_string()
    } else {
        serde_json::from_slice::<GeminiApiErrorEnvelope>(&bytes)
            .ok()
            .and_then(|body| body.error)
            .and_then(|error| error.message)
            .map(|message| message.chars().take(500).collect::<String>())
            .filter(|message| !message.trim().is_empty())
            .unwrap_or_else(|| "the model or request is not available to this API key".into())
    };
    Err(ImageError::CloudRejected {
        status: status.as_u16(),
        message,
    })
}

/// The honest reading of a Gemini 429: quota exhausted, and when it resets.
///
/// Pure so the parsing is testable without an HTTP round trip. The hint comes
/// from `error.details[].retryDelay` (a Google duration string such as
/// `"38447s"`), falling back to the `Retry-After` header.
fn quota_rejection(body: Option<&[u8]>, retry_after_header: Option<&str>) -> ImageError {
    let parsed = body
        .and_then(|bytes| serde_json::from_slice::<GeminiApiErrorEnvelope>(bytes).ok())
        .and_then(|envelope| envelope.error);
    let detail_hint = parsed.as_ref().and_then(|error| {
        error
            .details
            .iter()
            .find(|detail| detail.kind.ends_with("RetryInfo"))
            .and_then(|detail| detail.retry_delay.as_deref())
            .and_then(parse_retry_delay)
    });
    let retry_after_seconds =
        detail_hint.or_else(|| retry_after_header.and_then(parse_retry_delay));
    let detail = parsed
        .and_then(|error| error.message)
        .map(|message| message.trim().chars().take(500).collect::<String>())
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| "this API key's quota is exhausted".into());
    let wait = match retry_after_seconds {
        Some(seconds) => format!(
            " The provider asked to wait {} ({}s) before the next attempt.",
            human_retry_delay(seconds),
            seconds
        ),
        None => " The provider did not say when the quota resets.".to_string(),
    };
    ImageError::QuotaExhausted {
        retry_after_seconds,
        message: format!(
            "Gemini image quota exhausted (HTTP 429 for this API key): {detail}.{wait}"
        ),
    }
}

/// A Google duration string (`"38447s"`, `"1.5s"`, or a bare `Retry-After`
/// number) as whole seconds, rounded up so a hint is never under-waited.
pub(crate) fn parse_retry_delay(value: &str) -> Option<u64> {
    let seconds: f64 = value.trim().trim_end_matches('s').parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| seconds.ceil() as u64)
}

pub(crate) fn human_retry_delay(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

fn classify_body_io(error: std::io::Error) -> ImageError {
    match error.kind() {
        std::io::ErrorKind::TimedOut => ImageError::Timeout,
        std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::UnexpectedEof => ImageError::Unavailable(error.to_string()),
        _ => ImageError::Io(error),
    }
}

fn classify_transport(error: reqwest::Error) -> ImageError {
    if error.is_timeout() {
        ImageError::Timeout
    } else {
        ImageError::Unavailable(error.to_string())
    }
}

/// Cloud transport failure, named honestly.
///
/// reqwest's own text ("error sending request for url (https://…)") names no
/// provider and no cause, so a transport failure in the middle of a quota
/// incident reads like a verdict on the request. This says which endpoint was
/// unreachable and what kind of failure it was; the 429 path above is what
/// reports quota state when the API actually answers.
fn classify_cloud_transport(error: reqwest::Error, base_url: &str) -> ImageError {
    if error.is_timeout() {
        return ImageError::Timeout;
    }
    let kind = if error.is_connect() {
        "the connection could not be established"
    } else if error.is_body() || error.is_decode() {
        "the response could not be read"
    } else {
        "the request was cut off before the API answered"
    };
    ImageError::Unavailable(format!(
        "could not reach the Gemini image API at {base_url} ({kind})"
    ))
}

fn classify_status(status: StatusCode) -> Result<(), ImageError> {
    if status.is_success() {
        Ok(())
    } else if status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
    {
        Err(ImageError::Server(status.as_u16()))
    } else {
        Err(ImageError::Rejected(status.as_u16()))
    }
}

#[derive(Deserialize)]
struct A1111Response {
    images: Vec<String>,
    #[serde(default)]
    info: serde_json::Value,
}

pub(crate) fn parse_response(
    project: &ProjectState,
    job_id: &str,
    request: &ImageGenerationRequest,
    bytes: &[u8],
) -> Result<AdapterResult, ImageError> {
    let response: A1111Response = serde_json::from_slice(bytes)
        .map_err(|_| ImageError::Malformed("invalid response JSON".into()))?;
    if response.images.len() != request.output_count as usize {
        return Err(ImageError::Malformed("wrong output count".into()));
    }
    let info = response
        .info
        .as_str()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .or_else(|| response.info.is_object().then_some(response.info.clone()));
    let seeds = output_seeds(info.as_ref(), request)?;
    let staging = generation_staging(project, job_id)?;
    let mut outputs = Vec::with_capacity(response.images.len());
    for (index, encoded) in response.images.iter().enumerate() {
        let encoded = encoded
            .rsplit_once(',')
            .map_or(encoded.as_str(), |(_, value)| value);
        let decoded = base64::prelude::BASE64_STANDARD
            .decode(encoded)
            .map_err(|_| ImageError::Malformed("invalid base64 image".into()))?;
        if decoded.is_empty() || decoded.len() > MAX_OUTPUT_BYTES {
            return Err(ImageError::Malformed(
                "image is empty or exceeds 16 MiB".into(),
            ));
        }
        let format = image::guess_format(&decoded)
            .map_err(|_| ImageError::Malformed("unknown image format".into()))?;
        if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
            return Err(ImageError::Malformed(
                "only PNG and JPEG outputs are accepted".into(),
            ));
        }
        let reader = ImageReader::with_format(Cursor::new(&decoded), format);
        let (width, height) = reader
            .into_dimensions()
            .map_err(|_| ImageError::Malformed("corrupt image header".into()))?;
        if width != request.width
            || height != request.height
            || u64::from(width) * u64::from(height) > 1024 * 1024
        {
            return Err(ImageError::Malformed(
                "image dimensions do not match request".into(),
            ));
        }
        let image = image::load_from_memory_with_format(&decoded, format)
            .map_err(|_| ImageError::Malformed("corrupt image".into()))?;
        debug_assert_eq!(image.dimensions(), (width, height));
        let extension = if format == ImageFormat::Png {
            "png"
        } else {
            "jpg"
        };
        let path = staging.join(format!("output-{index}.{extension}"));
        fs::write(&path, &decoded)?;
        let canonical = dunce::canonicalize(&path)?;
        if !canonical.starts_with(&staging) {
            return Err(ImageError::Malformed("unsafe staging path".into()));
        }
        let checksum = format!("{:x}", Sha256::digest(&decoded));
        outputs.push(GeneratedOutput {
            staging_path: canonical,
            bytes: decoded,
            format,
            width,
            height,
            checksum,
            actual_seed: seeds[index],
        });
    }
    let model_identifier = info
        .and_then(|info| {
            info.get("sd_model_name")
                .or_else(|| info.get("model"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .filter(|value| value.len() <= 256);
    Ok(AdapterResult {
        outputs,
        model_identifier,
    })
}

fn output_seeds(
    info: Option<&serde_json::Value>,
    request: &ImageGenerationRequest,
) -> Result<Vec<i64>, ImageError> {
    if let Some(values) = info
        .and_then(|value| value.get("all_seeds").or_else(|| value.get("allSeeds")))
        .and_then(serde_json::Value::as_array)
    {
        let seeds = values
            .iter()
            .map(|value| value.as_i64().filter(|seed| *seed >= 0))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| ImageError::Malformed("invalid all_seeds metadata".into()))?;
        if seeds.len() != request.output_count as usize {
            return Err(ImageError::Malformed("wrong all_seeds count".into()));
        }
        return Ok(seeds);
    }
    if request.output_count == 1 {
        return Ok(vec![request.seed.unwrap()]);
    }
    Err(ImageError::Malformed(
        "multi-output response is missing all_seeds metadata".into(),
    ))
}

pub fn validate_payload(payload: &ImageJobPayload) -> Result<(), ImageError> {
    // Provider ids are restricted to providers with an execution adapter;
    // the version follows the manifest grammar (manifests are data, so
    // versions move with them) instead of one pinned constant.
    if !has_adapter(&payload.provider_id)
        || !valid_version(&payload.provider_version)
        || payload.request.seed.is_none()
    {
        return Err(ImageError::InvalidRequest(
            "invalid persisted provider metadata".into(),
        ));
    }
    payload.request.clone().normalize().map(|_| ())
}

pub fn generation_staging(project: &ProjectState, job_id: &str) -> Result<PathBuf, ImageError> {
    let id =
        Uuid::parse_str(job_id).map_err(|_| ImageError::InvalidRequest("invalid job id".into()))?;
    if id.to_string() != job_id {
        return Err(ImageError::InvalidRequest("invalid job id".into()));
    }
    let root = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job_id)
        .join("generation-staging");
    fs::create_dir_all(&root)?;
    let root = dunce::canonicalize(root)?;
    let project_root = dunce::canonicalize(&project.root)?;
    if !root.starts_with(project_root) {
        return Err(ImageError::InvalidRequest("unsafe staging path".into()));
    }
    Ok(root)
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
    payload: &ImageJobPayload,
    result: &AdapterResult,
) -> Result<bool, ImageError> {
    if !project.execution_enabled() {
        return Ok(false);
    }
    let master_dir = project.root.join("assets").join("masters");
    let preview_dir = project.root.join("assets").join("previews");
    fs::create_dir_all(&master_dir)?;
    fs::create_dir_all(&preview_dir)?;
    let mut files = Vec::new();
    for output in &result.outputs {
        let asset_id = Uuid::now_v7().to_string();
        let extension = if output.format == ImageFormat::Png {
            "png"
        } else {
            "jpg"
        };
        let master = master_dir.join(format!("{asset_id}.{extension}"));
        let preview = preview_dir.join(format!("{asset_id}_preview.png"));
        let master_temp = master_dir.join(format!(".{asset_id}.{extension}.tmp"));
        let preview_temp = preview_dir.join(format!(".{asset_id}_preview.png.tmp"));
        files.push((asset_id, master, preview, master_temp, preview_temp, output));
        let (_, master, preview, master_temp, preview_temp, _) = files.last().unwrap();
        if let Err(error) = fs::copy(&output.staging_path, master_temp) {
            cleanup_promoted_files(&files);
            return Err(error.into());
        }
        let image = image::load_from_memory_with_format(&output.bytes, output.format)
            .map_err(|_| ImageError::Malformed("validated image could not be reopened".into()))?;
        if let Err(error) = image.save_with_format(preview_temp, ImageFormat::Png) {
            cleanup_promoted_files(&files);
            return Err(ImageError::Io(std::io::Error::other(error)));
        }
        if let Err(error) = fs::rename(master_temp, master) {
            cleanup_promoted_files(&files);
            return Err(error.into());
        }
        if let Err(error) = fs::rename(preview_temp, preview) {
            cleanup_promoted_files(&files);
            return Err(error.into());
        }
    }

    // Files must precede their DB rows. A process crash here can leave orphan files; normal
    // failures are cleaned below, while startup orphan reconciliation remains future work.
    let transaction_result = (|| -> Result<bool, ImageError> {
        let mut db = project.db.lock().unwrap();
        if !project.execution_enabled() {
            return Ok(false);
        }
        let tx = db
            .transaction()
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        let (status, cancelled, attempt_number, max_attempts): (String, bool, u32, u32) = tx
            .query_row(
                "SELECT status, cancellation_requested, attempt_count, max_attempts FROM jobs WHERE job_id=?1 AND owner_token=?2",
                rusqlite::params![job_id, owner],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        if status != "running" || cancelled {
            if status == "running" && cancelled {
                let now = now_ms();
                tx.execute("UPDATE jobs SET status='cancelled', updated_at_ms=?1, completed_at_ms=?1, owner_token=NULL WHERE job_id=?2 AND status='running'", rusqlite::params![now, job_id])
                    .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
                tx.execute("INSERT INTO job_events (job_id,event_type,from_status,to_status,message,attempt_count,created_at_ms) SELECT job_id,'cancelled','running','cancelled','output discarded after cancellation',attempt_count,?1 FROM jobs WHERE job_id=?2", rusqlite::params![now, job_id])
                    .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
                tx.commit()
                    .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
            }
            return Ok(false);
        }
        let now = now_ms();
        let settings = serde_json::to_string(&payload.request)?;
        let model_metadata = model_metadata_json(
            &payload.request,
            &payload.provider_id,
            &payload.provider_version,
            result.model_identifier.as_deref(),
            attempt_number,
            max_attempts,
            job_id,
            now,
        );
        let model_metadata = serde_json::to_string(&model_metadata)?;
        for (index, (asset_id, master, _, _, _, output)) in files.iter().enumerate() {
            let format = if output.format == ImageFormat::Png {
                "PNG"
            } else {
                "JPEG"
            };
            let has_alpha = image::load_from_memory(&output.bytes)
                .map(|image| image.color().has_alpha())
                .unwrap_or(false);
            tx.execute(
                "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,image_width,image_height,image_format,has_alpha,imported_at_ms,status,source_type,media_kind,media_format,media_width,media_height,model_metadata_schema_version,model_metadata_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'ready','generated','image',?9,?7,?8,1,?12)",
                rusqlite::params![asset_id, project.manifest.project_id, format!("generated-{}.{}", index + 1, if output.format == ImageFormat::Png { "png" } else { "jpg" }), master.to_string_lossy(), output.bytes.len() as i64, output.checksum, output.width, output.height, format, has_alpha, now, model_metadata],
            ).map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
            tx.execute(
                "INSERT INTO asset_provenance (asset_id,source_type,provider_id,provider_version,model_identifier,provider_license_state,provider_license_ref,model_license_state,model_license_ref,commercial_use_allowed,prompt,negative_prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES (?1,'generated',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,1,?13,?14,?15)",
                rusqlite::params![asset_id, payload.provider_id, payload.provider_version, result.model_identifier, format!("{:?}", payload.provider_license.status).to_ascii_lowercase(), payload.provider_license.source_reference, payload.provider_license.model_license.as_ref().map(|_| "known"), payload.provider_license.model_license, payload.provider_license.commercial_use_allowed, payload.request.prompt, payload.request.negative_prompt, output.actual_seed, settings, job_id, now],
            ).map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        }
        tx.execute("UPDATE jobs SET status='completed',updated_at_ms=?1,completed_at_ms=?1,progress=100,owner_token=NULL WHERE job_id=?2 AND status='running' AND owner_token=?3", rusqlite::params![now, job_id, owner])
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        tx.execute("INSERT INTO job_events (job_id,event_type,from_status,to_status,attempt_count,created_at_ms) SELECT job_id,'completed','running','completed',attempt_count,?1 FROM jobs WHERE job_id=?2", rusqlite::params![now, job_id])
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        tx.commit()
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        Ok(true)
    })();
    if !matches!(transaction_result, Ok(true)) {
        for (_, master, preview, master_temp, preview_temp, _) in &files {
            let _ = fs::remove_file(master);
            let _ = fs::remove_file(preview);
            let _ = fs::remove_file(master_temp);
            let _ = fs::remove_file(preview_temp);
        }
    }
    transaction_result
}

fn cleanup_promoted_files(
    files: &[(String, PathBuf, PathBuf, PathBuf, PathBuf, &GeneratedOutput)],
) {
    for (_, master, preview, master_temp, preview_temp, _) in files {
        let _ = fs::remove_file(master);
        let _ = fs::remove_file(preview);
        let _ = fs::remove_file(master_temp);
        let _ = fs::remove_file(preview_temp);
    }
}

/// Verified provenance for one promoted image. Records what was requested,
/// what the provider said it actually generated with, and which of the two is
/// the effective model. An unreported model is `null` — never guessed.
#[allow(clippy::too_many_arguments)]
pub fn model_metadata_json(
    request: &ImageGenerationRequest,
    provider_id: &str,
    provider_version: &str,
    reported_model: Option<&str>,
    attempt_number: u32,
    max_attempts: u32,
    job_id: &str,
    generated_at_ms: i64,
) -> serde_json::Value {
    let requested = request.checkpoint.as_deref();
    let verified = requested
        .zip(reported_model)
        .map(|(requested, reported)| checkpoint_matches(requested, reported))
        .unwrap_or(reported_model.is_some());
    serde_json::json!({
        "schemaVersion": 1,
        "providerId": provider_id,
        "providerType": if provider_id.starts_with("local.") { "local" } else { "remote" },
        "providerVersion": provider_version,
        "requestedModel": requested,
        "providerReportedModel": reported_model,
        // Without a provider-reported model the effective model is unknown;
        // the requested name is kept separately, never promoted to fact.
        "effectiveModel": reported_model,
        "modelVerified": verified,
        "intent": request.intent,
        "generation": {
            "width": request.width,
            "height": request.height,
            "steps": request.steps,
            "cfgScale": request.guidance,
            "sampler": sampler_for_model(requested),
            "seed": request.seed,
            "outputCount": request.output_count,
        },
        "attemptNumber": attempt_number,
        "maxAttempts": max_attempts,
        "jobId": job_id,
        "generatedAtMs": generated_at_ms,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Best-of-N composition-gate verdict for one generated candidate, judged on
/// the candidate as generated (before any repair).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariantGate {
    /// Passed the composition gate untouched.
    Clean,
    /// Failed as generated but was repaired onto a margined canvas.
    Repaired,
    /// Failed and could not be repaired.
    Failed,
}

/// Best-of-N selection: surface the first clean candidate, else the first
/// repaired one. `None` only when every candidate failed the gate.
pub fn select_winning_variant(verdicts: &[VariantGate]) -> Option<usize> {
    verdicts
        .iter()
        .position(|v| *v == VariantGate::Clean)
        .or_else(|| verdicts.iter().position(|v| *v == VariantGate::Repaired))
}

/// True only when the whole batch failed the gate: only then is a reseeded
/// retry better than surfacing what we have. One bad variant never sinks a
/// batch that contains a passing one.
pub fn variants_need_requeue(verdicts: &[VariantGate]) -> bool {
    !verdicts.is_empty() && verdicts.iter().all(|v| *v == VariantGate::Failed)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageGenerationResult {
    pub job_id: String,
    pub status: String,
    pub asset_ids: Vec<String>,
    /// Best-of-N: the asset that passes the composition gate — surfaced and
    /// pre-selected in the variant selector. `None` when no variant passed.
    pub selected_asset_id: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    /// Non-fatal findings about the accepted image (e.g. the composition check
    /// for a 3D-source image): shown to the user, never a hidden retry.
    pub warnings: Vec<String>,
    /// Verified model/generation metadata of the surfaced asset, when stored.
    pub model_metadata: Option<serde_json::Value>,
}

pub fn get_result(
    project: &ProjectState,
    job_id: &str,
) -> Result<ImageGenerationResult, ImageError> {
    Uuid::parse_str(job_id).map_err(|_| ImageError::InvalidRequest("invalid job id".into()))?;
    let db = project.db.lock().unwrap();
    let (status, error_code, error_message): (String, Option<String>, Option<String>) = db
        .query_row(
            "SELECT status, error_code, error_message FROM jobs WHERE job_id=?1 AND job_type='image.generate'",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
    let assets = {
        let mut statement = db
            .prepare(
                "SELECT p.asset_id, a.managed_master_path FROM asset_provenance p JOIN assets a ON a.asset_id = p.asset_id WHERE p.generating_job_id=?1 ORDER BY p.asset_id",
            )
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        statement
            .query_map([job_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?
            .collect::<Result<Vec<(String, String)>, _>>()
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?
    };
    let warnings = {
        let mut statement = db
            .prepare(
                "SELECT message FROM job_events WHERE job_id=?1 AND event_type='warning' ORDER BY event_id",
            )
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?;
        statement
            .query_map([job_id], |row| row.get::<_, String>(0))
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|error| ImageError::InvalidRequest(error.to_string()))?
    };
    let model_metadata = assets.first().and_then(|(asset_id, _)| {
        db.query_row(
            "SELECT model_metadata_json FROM assets WHERE asset_id=?1",
            [asset_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
    });
    drop(db);
    // Best-of-N surfacing: the variant whose stored master passes the
    // composition gate. Assets are promoted winner-first (the worker reorders
    // the batch), so the first passing one is the surfaced candidate.
    let selected_asset_id = assets
        .iter()
        .find(|(_, master_path)| {
            fs::read(master_path)
                .map(|bytes| !crate::source_normalization::subject_touches_border(&bytes))
                .unwrap_or(false)
        })
        .map(|(asset_id, _)| asset_id.clone());
    Ok(ImageGenerationResult {
        job_id: job_id.into(),
        status,
        asset_ids: assets.into_iter().map(|(asset_id, _)| asset_id).collect(),
        selected_asset_id,
        error_code,
        error_message,
        warnings,
        model_metadata,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{
        Capability, Classification, ExecutionMode, HardwareRequirements, HealthCheckType,
        LicenseStatus, Permission, ProviderManifest, ProviderNature, ProviderRegistry,
        ProviderType, ResourceClass,
    };
    use image::{DynamicImage, ImageBuffer, Rgb, Rgba};
    use std::io::Cursor;
    use tempfile::tempdir;
    use test_support::{MockHttpServer, ok_response, response};

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Images").unwrap();
        (dir, project)
    }

    fn request(output_count: u32) -> ImageGenerationRequest {
        ImageGenerationRequest {
            schema_version: 1,
            prompt: "fixture".into(),
            negative_prompt: None,
            width: 256,
            height: 256,
            seed: Some(7),
            steps: 10,
            guidance: 7.0,
            output_count,
            checkpoint: None,
            intent: ImageIntent::ConceptArt,
        }
    }

    fn encoded(format: ImageFormat) -> String {
        let image = if format == ImageFormat::Png {
            DynamicImage::ImageRgba8(ImageBuffer::<Rgba<u8>, _>::from_pixel(
                256,
                256,
                Rgba([1, 2, 3, 255]),
            ))
        } else {
            DynamicImage::ImageRgb8(ImageBuffer::<Rgb<u8>, _>::from_pixel(
                256,
                256,
                Rgb([1, 2, 3]),
            ))
        };
        let mut cursor = Cursor::new(Vec::new());
        image.write_to(&mut cursor, format).unwrap();
        base64::prelude::BASE64_STANDARD.encode(cursor.into_inner())
    }

    fn payload() -> ImageJobPayload {
        ImageJobPayload {
            provider_id: PROVIDER_ID.into(),
            // Job payloads are stamped from the provider manifest at
            // creation (see jobs.rs); this matches the built-in manifests.
            provider_version: "1.0.0".into(),
            provider_license: LicenseMetadata {
                status: LicenseStatus::Unknown,
                name: None,
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            request: request(1),
            gemini_api_key: None,
        }
    }

    // Thin adapters over the shared mock endpoint (see the test-support
    // crate): canned raw responses, captured requests for assertions.
    fn http_fixture(response: Vec<u8>) -> (String, MockHttpServer) {
        let server = MockHttpServer::serve(vec![response]);
        (server.base_url().to_string(), server)
    }

    fn http_fixture_sequence(responses: Vec<Vec<u8>>) -> (String, MockHttpServer) {
        let server = MockHttpServer::serve(responses);
        (server.base_url().to_string(), server)
    }

    #[test]
    fn health_check_is_read_only_and_never_starts_a_generation() {
        // The health check proves SERVICE RESPONDS and API IS HEALTHY only.
        // It must never submit txt2img (a real GPU render), and this server
        // accepts exactly one exchange, so any extra request would fail here.
        let (base_url, captured) = http_fixture(response(
            "HTTP/1.1 200 OK",
            &[("Content-Type", "application/json")],
            b"{}",
        ));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            ..ImageProviderConfig::default()
        };
        health_for(&config, PROVIDER_ID).expect("a reachable API is health");
        let request = captured.next_request();
        assert!(request.head().starts_with("GET /sdapi/v1/options HTTP/1.1"));
        assert!(!request.head().contains("txt2img"));
        assert!(request.body().is_empty(), "a health check sends no prompt");
        // Inference health is not proven by this answer; only a real
        // generation can establish it.
    }

    #[test]
    fn health_probe_is_safe_to_call_from_an_async_context() {
        // Regression: reqwest::blocking clients panic when created or dropped
        // on an async runtime worker ("Cannot drop a runtime in a context
        // where blocking is not allowed") — this killed the async create
        // command and hung the job card at "creating". The probe must survive
        // an async caller and answer with a plain error for a dead engine.
        let config = ImageProviderConfig {
            enabled: true,
            base_url: "http://127.0.0.1:1".into(),
            timeout_seconds: 2,
            ..Default::default()
        };
        let verdict = tauri::async_runtime::block_on(async move {
            tauri::async_runtime::spawn(async move { health_for(&config, PROVIDER_ID) })
                .await
                .expect("health probe must not panic the async runtime")
        });
        assert!(verdict.is_err(), "dead engine must be a plain error");
    }

    #[test]
    fn local_health_probe_ignores_a_configured_cloud_key() {
        // A mirrored Gemini key used to redirect the A1111 probe to the cloud,
        // so the registry reported cloud health as local health and the local
        // engine was never gated, waited for or selected.
        let (base_url, captured) = http_fixture(response("HTTP/1.1 200 OK", &[], &[]));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            gemini_api_key: Some("test-api-key".into()),
            ..ImageProviderConfig::default()
        };
        health_for(&config, PROVIDER_ID).expect("the local probe must reach the local engine");
        let request = captured.next_request();
        assert!(
            request.head().starts_with("GET /sdapi/v1/options HTTP/1.1"),
            "unexpected probe: {}",
            request.head()
        );
        assert!(
            !request
                .head()
                .to_ascii_lowercase()
                .contains("x-goog-api-key"),
            "a local probe must not carry the cloud key"
        );
    }

    #[test]
    fn config_is_versioned_persistent_and_strictly_loopback() {
        let directory = tempdir().unwrap();
        let path = directory
            .path()
            .join("config")
            .join("image-provider.v1.json");
        let mut config = load_config(&path).unwrap();
        config.enabled = true;
        config.base_url = "http://[::1]:8188".into();
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap(), config);
        for invalid in [
            "https://127.0.0.1:7860",
            "http://127.0.0.1",
            "http://evil.test:7860",
            "http://localhost:7860/path",
            "http://user@localhost:7860",
            "http://localhost:7860?x=1",
            "http://127.0.0.1.evil.test:7860",
            "http://localhost:7860",
        ] {
            let mut bad = config.clone();
            bad.base_url = invalid.into();
            assert!(bad.validate().is_err(), "accepted {invalid}");
        }
    }

    #[test]
    fn request_bounds_unknown_fields_and_random_seed_normalization() {
        let mut value = serde_json::to_value(request(1)).unwrap();
        value["command"] = "evil".into();
        assert!(serde_json::from_value::<ImageGenerationRequest>(value).is_err());
        let mut valid = request(2);
        valid.seed = None;
        assert!(valid.normalize().unwrap().seed.is_some());
        for invalid in [request(0), request(3)] {
            assert!(invalid.normalize().is_err());
        }
        let mut invalid = request(1);
        invalid.width = 257;
        assert!(invalid.normalize().is_err());
        let mut invalid = request(1);
        invalid.guidance = f32::NAN;
        assert!(invalid.normalize().is_err());
    }

    #[test]
    fn png_and_jpeg_fixtures_are_validated_with_controlled_paths() {
        let (_dir, project) = project();
        for (index, format) in [ImageFormat::Png, ImageFormat::Jpeg]
            .into_iter()
            .enumerate()
        {
            let id = Uuid::now_v7().to_string();
            let body = serde_json::to_vec(&serde_json::json!({
                "images": [encoded(format)],
                "info": "{\"sd_model_name\":\"fixture-model\"}"
            }))
            .unwrap();
            let result = parse_response(&project, &id, &request(1), &body).unwrap();
            assert_eq!(result.outputs[0].format, format);
            assert_eq!(result.model_identifier.as_deref(), Some("fixture-model"));
            assert_eq!(
                result.outputs[0].staging_path.file_stem().unwrap(),
                "output-0"
            );
            assert!(
                result.outputs[0]
                    .staging_path
                    .starts_with(generation_staging(&project, &id).unwrap())
            );
            assert_eq!(index, if format == ImageFormat::Png { 0 } else { 1 });
        }
    }

    #[test]
    fn multi_output_seeds_are_exact_and_missing_metadata_is_rejected() {
        let (_dir, project) = project();
        let body = serde_json::to_vec(&serde_json::json!({
            "images": [encoded(ImageFormat::Png), encoded(ImageFormat::Png)],
            "info": {"all_seeds": [101, 202]}
        }))
        .unwrap();
        let result =
            parse_response(&project, &Uuid::now_v7().to_string(), &request(2), &body).unwrap();
        assert_eq!(
            result
                .outputs
                .iter()
                .map(|output| output.actual_seed)
                .collect::<Vec<_>>(),
            vec![101, 202]
        );

        let body = serde_json::to_vec(&serde_json::json!({
            "images": [encoded(ImageFormat::Png), encoded(ImageFormat::Png)]
        }))
        .unwrap();
        assert!(matches!(
            parse_response(&project, &Uuid::now_v7().to_string(), &request(2), &body),
            Err(ImageError::Malformed(message)) if message.contains("all_seeds")
        ));
    }

    #[test]
    fn malformed_corrupt_zero_and_wrong_count_outputs_are_permanent() {
        let (_dir, project) = project();
        for images in [
            serde_json::json!([]),
            serde_json::json!([""]),
            serde_json::json!([base64::prelude::BASE64_STANDARD.encode(b"not-image")]),
            serde_json::json!([encoded(ImageFormat::Png), encoded(ImageFormat::Png)]),
        ] {
            let body = serde_json::to_vec(&serde_json::json!({"images": images})).unwrap();
            let error = parse_response(&project, &Uuid::now_v7().to_string(), &request(1), &body)
                .unwrap_err();
            assert!(!error.retryable());
        }
    }

    #[test]
    fn http_status_and_transport_classes_control_retry() {
        assert!(matches!(
            classify_status(StatusCode::SERVICE_UNAVAILABLE),
            Err(ImageError::Server(503))
        ));
        assert!(matches!(
            classify_status(StatusCode::BAD_REQUEST),
            Err(ImageError::Rejected(400))
        ));
        assert!(classify_status(StatusCode::OK).is_ok());
        assert!(matches!(
            classify_status(StatusCode::REQUEST_TIMEOUT),
            Err(ImageError::Server(408))
        ));
        assert!(matches!(
            classify_status(StatusCode::TOO_MANY_REQUESTS),
            Err(ImageError::Server(429))
        ));
        assert!(
            classify_body_io(std::io::Error::from(std::io::ErrorKind::ConnectionReset)).retryable()
        );
        assert!(ImageError::Timeout.retryable());
        assert!(ImageError::Unavailable("offline".into()).retryable());
        assert!(!ImageError::Malformed("bad image".into()).retryable());
    }
    #[test]
    fn cloud_image_job_discovers_key_available_model_and_works_when_local_provider_is_disabled() {
        let image_data = encoded(ImageFormat::Png);
        let models = serde_json::to_vec(&serde_json::json!({
            "models": [
                {"name": "models/gemini-2.5-flash-image", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/gemini-3.1-flash-image", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/gemini-nano-banana-2.1", "supportedGenerationMethods": ["countTokens"]}
            ]
        })).unwrap();
        let generated = serde_json::to_vec(&serde_json::json!({
            "candidates": [{"content": {"parts": [
                {"text": "A test image"},
                {"inlineData": {"mimeType": "image/png", "data": image_data}}
            ]}}]
        }))
        .unwrap();
        let (base_url, captured) =
            http_fixture_sequence(vec![ok_response(&models), ok_response(&generated)]);
        let config = ImageProviderConfig {
            enabled: false,
            gemini_model: Some(CLOUD_DEFAULT_MODEL.into()),
            ..ImageProviderConfig::default()
        };
        let mut cloud_payload = payload();
        cloud_payload.provider_id = CLOUD_PROVIDER_ID.into();
        cloud_payload.gemini_api_key = Some("test-api-key".into());
        let bytes = execute_cloud_at(
            &cloud_payload.request,
            &config,
            cloud_payload.gemini_api_key.as_deref(),
            &base_url,
        )
        .unwrap();
        let wrapper: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(wrapper["info"]["model"], "gemini-3.1-flash-image");
        assert_eq!(wrapper["images"].as_array().unwrap().len(), 1);

        let list_request = captured.next_request();
        assert!(list_request.head().starts_with("GET /v1/models HTTP/1.1"));
        assert_eq!(list_request.header("x-goog-api-key"), Some("test-api-key"));
        let generate_request = captured.next_request();
        assert!(
            generate_request
                .head()
                .starts_with("POST /v1/models/gemini-3.1-flash-image:generateContent HTTP/1.1")
        );
        let request_json: serde_json::Value =
            serde_json::from_slice(generate_request.body()).unwrap();
        assert_eq!(request_json["contents"][0]["parts"][0]["text"], "fixture");
    }

    #[test]
    fn cloud_model_selection_prefers_configured_available_model_and_requires_generation_method() {
        let models: GeminiModelsResponse = serde_json::from_value(serde_json::json!({
            "models": [
                {"name": "models/custom-image-model", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/gemini-3.1-flash-image", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/gemini-nano-banana-2.1", "supportedGenerationMethods": ["countTokens"]}
            ]
        })).unwrap();
        assert_eq!(
            resolve_cloud_image_model(&models, "custom-image-model").unwrap(),
            "custom-image-model"
        );
        assert_eq!(
            resolve_cloud_image_model(&models, CLOUD_DEFAULT_MODEL).unwrap(),
            "gemini-3.1-flash-image"
        );
        let unavailable = GeminiModelsResponse { models: vec![] };
        assert!(
            matches!(resolve_cloud_image_model(&unavailable, CLOUD_DEFAULT_MODEL), Err(ImageError::InvalidConfig(message)) if message.contains("no supported image-generation model"))
        );
    }

    #[test]
    fn cloud_errors_preserve_google_reason_without_retrying_permanent_404s() {
        // Content-Length must match the real body size — a lying header would
        // make reqwest short-read and lose the parsed error message.
        let body = b"{\"error\":{\"message\":\"Not found.\"}}".to_vec();
        let (base_url, _captured) = http_fixture(response("HTTP/1.1 404 Not Found", &[], &body));
        let client = Client::builder().no_proxy().build().unwrap();
        let mut response = client.get(format!("{base_url}/missing")).send().unwrap();
        let error = classify_cloud_status(&mut response).unwrap_err();
        assert!(
            matches!(error, ImageError::CloudRejected { status: 404, ref message } if message.contains("Not found"))
        );
        assert!(!error.retryable());
        assert!(error.to_string().contains("Gemini image provider"));
    }

    #[test]
    fn cloud_model_fallback_skips_candidates_without_generate_content() {
        // Regression guard (docs/notes/image-fallback-failure-patterns.md,
        // pattern 1): the fallback walk must skip candidates whose
        // supportedGenerationMethods lack generateContent and keep
        // CLOUD_IMAGE_MODEL_FALLBACKS order. Accepting a countTokens-only
        // model or reordering the list brings back "this Gemini API key has
        // no supported image-generation model" failures for keys whose
        // configured model is unavailable.
        let models: GeminiModelsResponse = serde_json::from_value(serde_json::json!({
            "models": [
                {"name": "models/gemini-nano-banana-2.1", "supportedGenerationMethods": ["countTokens"]},
                {"name": "models/gemini-3.1-flash-image", "supportedGenerationMethods": ["countTokens"]},
                {"name": "models/gemini-3-pro-image", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/gemini-2.5-flash-image", "supportedGenerationMethods": ["generateContent"]}
            ]
        }))
        .unwrap();
        // Preferred and the first fallback are countTokens-only: the walk must
        // skip both, then keep list order (3-pro before 2.5-flash).
        assert_eq!(
            resolve_cloud_image_model(&models, CLOUD_DEFAULT_MODEL).unwrap(),
            "gemini-3-pro-image"
        );
    }

    #[test]
    fn quota_rejection_reads_the_retry_info_delay_and_names_the_quota() {
        // The live body shape: RESOURCE_EXHAUSTED with a RetryInfo detail. The
        // delay is the only actionable fact in it, and it used to be dropped.
        let body = br#"{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaMetric":"generate_content_free_tier_requests"}]},{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"38447s"}]}}"#;
        let error = quota_rejection(Some(body), None);
        match &error {
            ImageError::QuotaExhausted {
                retry_after_seconds,
                message,
            } => {
                assert_eq!(*retry_after_seconds, Some(38_447));
                assert!(message.contains("quota exhausted"), "{message}");
                assert!(
                    message.contains("exceeded your current quota"),
                    "the provider's own reason must survive: {message}"
                );
                assert!(message.contains("10h 40m"), "{message}");
            }
            other => panic!("expected a quota rejection, got {other:?}"),
        }
        assert!(error.retryable());
        assert!(!error.to_string().contains("error sending request"));

        // Retry-After is the fallback when the body carries no RetryInfo.
        assert!(matches!(
            quota_rejection(Some(b"{\"error\":{\"message\":\"quota\"}}"), Some("120")),
            ImageError::QuotaExhausted {
                retry_after_seconds: Some(120),
                ..
            }
        ));
        // An unreadable body still reports the quota state honestly.
        assert!(matches!(
            quota_rejection(None, None),
            ImageError::QuotaExhausted {
                retry_after_seconds: None,
                ..
            }
        ));
        assert_eq!(parse_retry_delay("1.5s"), Some(2));
        assert_eq!(parse_retry_delay("38447s"), Some(38_447));
        assert_eq!(parse_retry_delay("120"), Some(120));
        assert_eq!(parse_retry_delay("soon"), None);
    }

    #[test]
    fn cloud_client_errors_are_permanent_but_transient_statuses_stay_retryable() {
        // Regression guard (docs/notes/image-fallback-failure-patterns.md,
        // pattern 2): the cloud status split must stay exact — 5xx/408/429
        // remain transient auto-retry material while every other rejection is
        // permanent and keeps Google's reason so the user can act on it. A
        // blanket "cloud errors are permanent" fix strands recoverable jobs;
        // a blanket retryable fix burns attempts on permanent 403/404s.
        let client = Client::builder().no_proxy().build().unwrap();
        for status_line in [
            "HTTP/1.1 500 Internal Server Error",
            "HTTP/1.1 503 Service Unavailable",
            "HTTP/1.1 408 Request Timeout",
            "HTTP/1.1 429 Too Many Requests",
        ] {
            let (base_url, _captured) = http_fixture(response(status_line, &[], &[]));
            let mut response = client.get(format!("{base_url}/models")).send().unwrap();
            let error = classify_cloud_status(&mut response).unwrap_err();
            assert!(
                error.retryable(),
                "{status_line} must stay retryable, got: {}",
                error
            );
        }
        // Client errors are permanent but must keep Google's reason verbatim.
        let body = b"{\"error\":{\"message\":\"Quota exceeded for this key.\"}}".to_vec();
        let (base_url, _captured) = http_fixture(response("HTTP/1.1 403 Forbidden", &[], &body));
        let mut response = client.get(format!("{base_url}/models")).send().unwrap();
        let error = classify_cloud_status(&mut response).unwrap_err();
        assert!(matches!(
            &error,
            ImageError::CloudRejected { status: 403, message } if message.contains("Quota exceeded")
        ));
        assert!(!error.retryable(), "403 must be permanent, got: {}", error);
    }

    // ---- auto provider fallback (failover command executor) ----------------
    // Contract: production admits each leg independently before any request.
    // A 429 on an admitted chain leg runs the next manifest-declared and
    // independently admitted provider in the SAME attempt and returns ITS
    // payload, while any other error stops the chain with the provider error
    // unchanged. `execute_chain_graph_for_tests` exercises the ordering,
    // healing, quota and trail state machine with fixture legs that have no
    // production evidence; it must never be confused with production
    // admission. Chain membership and order come from the manifest registry.

    fn cloud_payload() -> ImageJobPayload {
        let mut payload = payload();
        payload.provider_id = CLOUD_PROVIDER_ID.into();
        payload.gemini_api_key = Some("test-api-key".into());
        payload
    }

    /// Failover legs re-verify canonical admission per attempt: an unverified
    /// fallback leg refuses with the canonical Unknown code even when it
    /// carries a key, and a verified local leg admits only under the exact
    /// endpoint it was probed with. Degraded changes nothing here — the leg
    /// probe below answers with a named checkpoint, which the collector
    /// couples to Ready, so no degraded-or-worse leg can be manufactured.
    #[test]
    fn failover_leg_admission_refuses_unverified_providers() {
        let offline = ImageProviderConfig {
            enabled: true,
            base_url: "http://127.0.0.1:9".into(),
            ..ImageProviderConfig::default()
        };
        let error = admit_failover_leg(&cloud_payload(), &offline)
            .expect_err("a cloud fallback leg must refuse without a probe");
        let message = error.to_string();
        assert!(
            message.contains("provider_readiness_unknown"),
            "fallback refusal must stay canonical: {message}"
        );
        let body = serde_json::to_vec(&serde_json::json!({
            "sd_model_checkpoint": "leg.safetensors",
            "sd_models": [],
        }))
        .unwrap();
        let server = MockHttpServer::serve(vec![ok_response(&body)]);
        let config = ImageProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            ..ImageProviderConfig::default()
        };
        admit_failover_leg(&payload(), &config).expect("verified local leg admits");
        server.join();
    }

    /// Fixture manifest for chain-building tests. Distinctive version and
    /// license prove that fallback provenance comes from the manifest data,
    /// not from module constants.
    fn chain_manifest(id: &str, classification: Classification) -> ProviderManifest {
        ProviderManifest {
            schema_version: crate::providers::PROVIDER_MANIFEST_SCHEMA_VERSION,
            provider_id: id.into(),
            display_name: id.into(),
            version: "2.0.0".into(),
            provider_type: ProviderType::ImageGeneration,
            execution_mode: match classification {
                Classification::Local => ExecutionMode::LocalHttp,
                Classification::Remote => ExecutionMode::RemoteApi,
            },
            nature: ProviderNature::Real,
            classification,
            enabled: true,
            capabilities: vec![Capability::TextToImage],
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

    fn standard_candidates() -> [ProviderManifest; 2] {
        [
            chain_manifest(PROVIDER_ID, Classification::Local),
            chain_manifest(CLOUD_PROVIDER_ID, Classification::Remote),
        ]
    }

    #[test]
    fn failover_chain_is_built_from_the_provider_manifest_and_never_leaks_the_key() {
        let mut candidates = standard_candidates().to_vec();
        candidates.push(chain_manifest("cloud.other", Classification::Remote));
        let chain = FailoverCommandExecutor::for_payload(&cloud_payload(), &candidates);
        // Primary first (de-duplicated from the candidates), then the
        // manifest candidates in registry order. `cloud.other` has no
        // execution adapter here, so it cannot join the chain — running it
        // through the wrong wire protocol would falsify provenance.
        assert_eq!(chain.commands.len(), 2);
        assert_eq!(chain.commands[0].label, "cloud.gemini");
        assert_eq!(chain.commands[0].payload.provider_id, CLOUD_PROVIDER_ID);
        assert!(chain.commands[0].payload.gemini_api_key.is_some());
        assert_eq!(chain.commands[1].label, "local.a1111 (offline fallback)");
        let fallback = &chain.commands[1].payload;
        assert_eq!(fallback.provider_id, PROVIDER_ID);
        // Fallback provenance metadata comes from the manifest data.
        assert_eq!(fallback.provider_version, "2.0.0");
        assert_eq!(
            fallback.provider_license.name.as_deref(),
            Some("local.a1111-license")
        );
        assert!(fallback.gemini_api_key.is_none());
        assert_eq!(
            fallback.request.seed,
            chain.commands[0].payload.request.seed
        );
    }

    #[test]
    fn failover_chain_gives_local_jobs_the_remaining_manifest_providers() {
        // N-provider generalization: a local job is no longer a dead-end
        // single command — the manifest registry supplies the remaining
        // providers, so a local 429 can be absorbed by a remote leg. The
        // remote leg carries no key of its own.
        let chain = FailoverCommandExecutor::for_payload(&payload(), &standard_candidates());
        assert_eq!(chain.commands.len(), 2);
        assert_eq!(chain.commands[0].label, PROVIDER_ID);
        assert_eq!(chain.commands[1].label, "cloud.gemini (fallback)");
        assert_eq!(chain.commands[1].payload.provider_id, CLOUD_PROVIDER_ID);
        assert!(chain.commands[1].payload.gemini_api_key.is_none());
    }

    #[test]
    fn self_healing_retries_the_local_leg_once_when_the_engine_recovers() {
        // "The failover chain hits an unreachable local engine": the healer
        // (runtime manager) brings A1111 back and the SAME leg runs again
        // before the chain abandons it — no failure recorded, no fallback.
        let heal_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::Unavailable(
                "error sending request for url (http://127.0.0.1:7860/sdapi/v1/txt2img)".into(),
            )),
            Ok(b"generated".to_vec()),
        ]);
        let recorder = heal_calls.clone();
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: PROVIDER_ID.into(),
            payload: payload(),
        })
        .with_engine_healer(std::sync::Arc::new(move |runtime_id: &str| {
            recorder.lock().unwrap().push(runtime_id.to_string());
            true
        }));
        let outcome = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                outcomes.borrow_mut().remove(0)
            })
            .expect("the healed leg must succeed");
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        assert_eq!(outcome.payload.provider_id, PROVIDER_ID);
        assert_eq!(
            *heal_calls.lock().unwrap(),
            vec!["automatic1111".to_string()]
        );
    }

    #[test]
    fn failed_heal_falls_through_to_the_regular_chain_behavior() {
        // The healer says the engine could not be brought back: the leg is
        // NOT retried and the chain keeps its exact error classification.
        let heal_calls = std::sync::Arc::new(std::sync::Mutex::new(0u32));
        let recorder = heal_calls.clone();
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: PROVIDER_ID.into(),
            payload: payload(),
        })
        .with_engine_healer(std::sync::Arc::new(move |_runtime_id: &str| {
            *recorder.lock().unwrap() += 1;
            false
        }));
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                Err(ImageError::Unavailable(
                    "error sending request for url".into(),
                ))
            })
            .unwrap_err();
        assert!(matches!(error, ImageError::Unavailable(_)));
        assert_eq!(*heal_calls.lock().unwrap(), 1, "one heal per leg");
    }

    #[test]
    fn remote_legs_are_never_healed() {
        // Cloud providers have no engine to start — and, separately, an
        // unverified cloud leg is refused before it can execute, so the
        // healer must not run.
        let heal_calls = std::sync::Arc::new(std::sync::Mutex::new(0u32));
        let recorder = heal_calls.clone();
        let executor =
            FailoverCommandExecutor::for_payload(&cloud_payload(), &standard_candidates())
                .with_engine_healer(std::sync::Arc::new(move |_runtime_id: &str| {
                    *recorder.lock().unwrap() += 1;
                    true
                }));
        let error = executor
            .execute_with(&ImageProviderConfig::default(), |_command, _config| {
                panic!("an unverified cloud leg must not reach its adapter")
            })
            .unwrap_err();
        assert!(matches!(error, ImageError::Unavailable(_)));
        assert_eq!(*heal_calls.lock().unwrap(), 0);
    }

    #[test]
    fn failover_chain_without_candidates_stays_a_single_command() {
        let chain = FailoverCommandExecutor::for_payload(&payload(), &[]);
        assert_eq!(chain.commands.len(), 1);
        assert_eq!(chain.commands[0].payload.provider_id, PROVIDER_ID);
    }

    #[test]
    fn failover_executor_runs_offline_fallback_on_429_and_returns_its_payload() {
        // Regression guard: the cloud 429 case must not burn the attempt on
        // the quota window — the offline command runs immediately and its
        // payload (not the cloud one) is what promotion records.
        let bytes = b"generated".to_vec();
        let calls = std::cell::RefCell::new(Vec::new());
        let outcomes =
            std::cell::RefCell::new(vec![Err(ImageError::Server(429)), Ok(bytes.clone())]);
        let executor =
            FailoverCommandExecutor::for_payload(&cloud_payload(), &standard_candidates());
        let outcome = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |command, _config| {
                calls.borrow_mut().push(command.provider_id.clone());
                outcomes.borrow_mut().remove(0)
            })
            .unwrap();
        assert_eq!(
            calls.into_inner(),
            vec![CLOUD_PROVIDER_ID.to_string(), PROVIDER_ID.to_string()]
        );
        assert_eq!(outcome.payload.provider_id, PROVIDER_ID);
        assert_eq!(outcome.bytes, bytes);
        assert_eq!(
            outcome.failed_over_from().as_deref(),
            Some("cloud.gemini (429 rate limited)")
        );
    }

    #[test]
    fn failover_executor_stops_on_non_429_errors_without_running_the_fallback() {
        // A permanent rejection is request-shaped — running it on the offline
        // provider would only duplicate the failure and muddy the error.
        let calls = std::cell::RefCell::new(Vec::new());
        let executor =
            FailoverCommandExecutor::for_payload(&cloud_payload(), &standard_candidates());
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |command, _config| {
                calls.borrow_mut().push(command.provider_id.clone());
                Err(ImageError::Rejected(403))
            })
            .unwrap_err();
        assert!(matches!(error, ImageError::Rejected(403)));
        assert_eq!(calls.into_inner(), vec![CLOUD_PROVIDER_ID.to_string()]);
    }

    #[test]
    fn failover_executor_reports_the_full_trail_and_stays_retryable() {
        let executor =
            FailoverCommandExecutor::for_payload(&cloud_payload(), &standard_candidates());
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::Server(429)),
            Err(ImageError::Unavailable("provider is disabled".into())),
        ]);
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                outcomes.borrow_mut().remove(0)
            })
            .unwrap_err();
        let ImageError::FailoverExhausted { failures, .. } = &error else {
            panic!("unexpected error: {error:?}");
        };
        let trail = render_trail(failures);
        assert!(trail.contains("cloud.gemini (429 rate limited)"), "{trail}");
        assert!(trail.contains("local.a1111 (offline fallback)"), "{trail}");
        assert!(trail.contains("provider is disabled"), "{trail}");
        // The chain was entered through a transient 429 — retrying can find
        // cloud quota restored or the offline provider running.
        assert!(error.retryable(), "{error}");
    }

    #[test]
    fn failover_executor_keeps_single_command_errors_verbatim() {
        // A local-only job must keep its exact error classification: the
        // finish path decides permanent vs transient from the variant.
        let outcomes =
            std::cell::RefCell::new(vec![Err(ImageError::Malformed("bad image".into()))]);
        let error = FailoverCommandExecutor::for_payload(&payload(), &[])
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                outcomes.borrow_mut().remove(0)
            })
            .unwrap_err();
        assert!(matches!(error, ImageError::Malformed(_)), "{error:?}");
    }

    #[test]
    fn failover_executor_runs_every_leg_of_an_n_provider_chain_in_order() {
        // The chain machinery is N-ary end to end: three legs, rate limits
        // between them, success on the last. Provenance records the leg that
        // actually produced the bytes and the trail lists the abandoned legs
        // in order.
        let calls = std::cell::RefCell::new(Vec::new());
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::Server(429)),
            Err(ImageError::Server(429)),
            Ok(b"generated".to_vec()),
        ]);
        let mut second = payload();
        second.provider_version = "2.0.0".into();
        let mut third = payload();
        third.provider_version = "3.0.0".into();
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: "one".into(),
            payload: payload(),
        })
        .then(FailoverCommand {
            label: "two".into(),
            payload: second,
        })
        .then(FailoverCommand {
            label: "three".into(),
            payload: third,
        });
        let outcome = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |command, _config| {
                calls.borrow_mut().push(command.provider_version.clone());
                outcomes.borrow_mut().remove(0)
            })
            .unwrap();
        assert_eq!(
            calls.into_inner(),
            vec![
                "1.0.0".to_string(),
                "2.0.0".to_string(),
                "3.0.0".to_string()
            ]
        );
        assert_eq!(outcome.bytes, b"generated".to_vec());
        assert_eq!(outcome.payload.provider_version, "3.0.0");
        assert_eq!(
            outcome.failed_over_from().as_deref(),
            Some("one (429 rate limited) → two (429 rate limited)")
        );
    }

    /// A leg whose provider already stated its window is shut is skipped: no
    /// request is made to it, its refusal enters the trail, and the remaining
    /// seconds feed the quota hint so the job parks instead of spending
    /// attempts on the same closed window.
    #[test]
    fn a_chain_skips_a_leg_whose_window_is_shut() {
        let calls = std::cell::RefCell::new(Vec::new());
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: "local.a1111".into(),
            payload: payload(),
        })
        .then(FailoverCommand {
            label: "cloud.gemini".into(),
            payload: cloud_payload(),
        })
        .with_closed_providers(vec![("local.a1111".into(), 600)]);
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |command, _config| {
                calls.borrow_mut().push(command.provider_id.clone());
                // The cloud leg is the only one that may run, and it 429s.
                Err(ImageError::QuotaExhausted {
                    retry_after_seconds: Some(120),
                    message: "cloud quota exhausted".into(),
                })
            })
            .unwrap_err();
        assert_eq!(
            calls.into_inner(),
            vec!["cloud.gemini".to_string()],
            "the shut leg must not be submitted to"
        );
        let ImageError::FailoverExhausted {
            failures,
            retry_after_seconds,
        } = &error
        else {
            panic!("unexpected error: {error:?}");
        };
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(
            failures[0].detail.contains("quota window still shut"),
            "{}",
            failures[0].detail
        );
        // The longer of the two statements wins: the local window (600s) is
        // longer than the 429's own hint.
        assert_eq!(*retry_after_seconds, Some(600));
        assert_eq!(error.retry_after_seconds(), Some(600));
    }

    /// The terminal leg is whichever provider fell last — an offline fallback
    /// states no window at all — so a 10-hour reset named by the cloud leg has
    /// to survive the chain. Dropping it makes the scheduler burn attempts
    /// inside a quota window that will not open for hours.
    #[test]
    fn a_chain_carries_the_longest_quota_reset_it_saw() {
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::QuotaExhausted {
                retry_after_seconds: Some(38_447),
                message: "Gemini image quota exhausted (HTTP 429 for this API key)".into(),
            }),
            Err(ImageError::Unavailable("provider is disabled".into())),
        ]);
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: "cloud.gemini".into(),
            payload: payload(),
        })
        .then(FailoverCommand {
            label: "local.a1111".into(),
            payload: payload(),
        });
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                outcomes.borrow_mut().remove(0)
            })
            .unwrap_err();
        let ImageError::FailoverExhausted {
            failures,
            retry_after_seconds,
        } = &error
        else {
            panic!("unexpected error: {error:?}");
        };
        // The terminal leg knows nothing about the window; the chain still does.
        assert_eq!(*retry_after_seconds, Some(38_447));
        assert_eq!(error.retry_after_seconds(), Some(38_447));
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert_eq!(failures[0].kind, ProviderFailureKind::RateLimited);
        assert!(error.retryable(), "{error}");
    }

    #[test]
    fn failover_executor_exhausts_an_n_provider_chain_with_the_full_trail() {
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::Server(429)),
            Err(ImageError::Server(429)),
            Err(ImageError::Unavailable("provider is disabled".into())),
        ]);
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: "one".into(),
            payload: payload(),
        })
        .then(FailoverCommand {
            label: "two".into(),
            payload: payload(),
        })
        .then(FailoverCommand {
            label: "three".into(),
            payload: payload(),
        });
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                outcomes.borrow_mut().remove(0)
            })
            .unwrap_err();
        let ImageError::FailoverExhausted { failures, .. } = &error else {
            panic!("unexpected error: {error:?}");
        };
        assert_eq!(
            render_trail(failures),
            "one (429 rate limited) → two (429 rate limited) → three (image provider unavailable: provider is disabled)"
        );
        assert!(error.retryable(), "{error}");
    }

    #[test]
    fn failover_trail_is_structured_per_provider_records_with_derived_display() {
        // The trail is machine-readable: every abandoned provider is a
        // ProviderFailure record (id, label, kind, detail) and the display
        // string is DERIVED from those records — so per-provider failure
        // metrics never parse prose. Covers both trail surfaces: the
        // exhausted chain and the success-after-failover outcome.
        let mut second = payload();
        second.provider_id = CLOUD_PROVIDER_ID.into();
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::Server(429)),
            Err(ImageError::Server(429)),
            Err(ImageError::Unavailable("provider is disabled".into())),
        ]);
        let executor = FailoverCommandExecutor::new(FailoverCommand {
            label: "local.a1111 (offline fallback)".into(),
            payload: payload(),
        })
        .then(FailoverCommand {
            label: "cloud.gemini (fallback)".into(),
            payload: second,
        })
        .then(FailoverCommand {
            label: "cloud.other (fallback)".into(),
            payload: ImageJobPayload {
                provider_id: "cloud.other".into(),
                ..payload()
            },
        });
        let error = executor
            .execute_chain_graph_for_tests(&ImageProviderConfig::default(), |_command, _config| {
                outcomes.borrow_mut().remove(0)
            })
            .unwrap_err();
        let ImageError::FailoverExhausted { failures, .. } = &error else {
            panic!("unexpected error: {error:?}");
        };
        // Per-provider records: id and display label stay separate fields,
        // kind distinguishes failed-over legs from the terminal one, and
        // detail is the exact trail reason.
        assert_eq!(
            failures,
            &vec![
                ProviderFailure {
                    provider_id: PROVIDER_ID.into(),
                    label: "local.a1111 (offline fallback)".into(),
                    kind: ProviderFailureKind::RateLimited,
                    detail: "429 rate limited".into(),
                },
                ProviderFailure {
                    provider_id: CLOUD_PROVIDER_ID.into(),
                    label: "cloud.gemini (fallback)".into(),
                    kind: ProviderFailureKind::RateLimited,
                    detail: "429 rate limited".into(),
                },
                ProviderFailure {
                    provider_id: "cloud.other".into(),
                    label: "cloud.other (fallback)".into(),
                    kind: ProviderFailureKind::Terminal,
                    detail: "image provider unavailable: provider is disabled".into(),
                },
            ]
        );
        // The display string is derived from the records — the pinned trail
        // format plus the derived recovery guidance, never an independently
        // stored string. This chain rate-limited twice and hit a disabled
        // provider; the local leg answered (429), so no engine-start hint.
        assert_eq!(
            error.to_string(),
            "image provider failover exhausted: local.a1111 (offline fallback) (429 rate limited) → cloud.gemini (fallback) (429 rate limited) → cloud.other (fallback) (image provider unavailable: provider is disabled) Recovery: a provider is rate limited — wait a few minutes for its quota to reset, then retry; a provider is disabled — enable it in AI Settings → Providers."
        );
        // Records serialize camelCase for metrics consumers and survive a
        // JSON round trip (the durable trail persists them as JSON).
        let json = serde_json::to_value(&failures[0]).unwrap();
        assert_eq!(json["providerId"], PROVIDER_ID);
        assert_eq!(json["label"], "local.a1111 (offline fallback)");
        assert_eq!(json["kind"], "rateLimited");
        assert_eq!(json["detail"], "429 rate limited");
        let round_trip: ProviderFailure =
            serde_json::from_str(&serde_json::to_string(&failures[2]).unwrap()).unwrap();
        assert_eq!(round_trip, failures[2]);
        // The success-after-failover outcome carries the same records and
        // derives its display trail from them.
        let outcomes = std::cell::RefCell::new(vec![
            Err(ImageError::Server(429)),
            Ok(b"generated".to_vec()),
        ]);
        let outcome =
            FailoverCommandExecutor::for_payload(&cloud_payload(), &standard_candidates())
                .execute_chain_graph_for_tests(
                    &ImageProviderConfig::default(),
                    |_command, _config| outcomes.borrow_mut().remove(0),
                )
                .unwrap();
        assert_eq!(
            outcome.failures,
            vec![ProviderFailure {
                provider_id: CLOUD_PROVIDER_ID.into(),
                label: "cloud.gemini".into(),
                kind: ProviderFailureKind::RateLimited,
                detail: "429 rate limited".into(),
            }]
        );
        assert_eq!(
            outcome.failed_over_from().as_deref(),
            Some("cloud.gemini (429 rate limited)")
        );
    }

    #[test]
    fn validate_payload_follows_the_manifest_version_grammar() {
        // Manifests are data: versions move with them, so the persisted-
        // metadata check validates the version shape instead of pinning one
        // constant. Provider ids stay restricted to providers with an
        // execution adapter.
        let mut accepted = payload();
        accepted.provider_version = "2.3.4".into();
        assert!(validate_payload(&accepted).is_ok());
        for version in ["banana", "1.0", "1.0.0.0", ""] {
            let mut rejected = payload();
            rejected.provider_version = version.into();
            assert!(validate_payload(&rejected).is_err(), "{version:?}");
        }
        let mut foreign = payload();
        foreign.provider_id = "cloud.other".into();
        assert!(validate_payload(&foreign).is_err());
    }

    // ---- live 429 failover validation (real Gemini + real A1111) ----------
    // Requires a live Gemini key in the app's llm_config.json and a running
    // local A1111 API. A quota burner keeps the live Gemini bucket exhausted
    // so the job's cloud leg meets an AUTHENTIC HTTP 429 on the wire, and the
    // same attempt must switch over to A1111 and finish. Evidence: the
    // structured provider_failed record, the derived trail in job progress,
    // provenance naming the fallback, and attempt_count == 1.

    fn live_gemini_key() -> String {
        let path = dirs::data_local_dir()
            .expect("no local data dir")
            .join("com.nexora.gamestudio")
            .join("llm_config.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let value: serde_json::Value =
            serde_json::from_str(&raw).expect("llm_config.json is not valid JSON");
        let key = value
            .get("providers")
            .and_then(|providers| providers.get("gemini"))
            .and_then(|gemini| gemini.get("apiKey"))
            .and_then(|key| key.as_str())
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .expect("no live Gemini key in llm_config.json (providers.gemini.apiKey)");
        key.to_string()
    }

// engine: required=gemini reason=live validation: burns real Gemini quota to induce an authentic 429 and generates one real A1111 image
    #[test]
    #[ignore = "live validation: burns real Gemini quota to induce an authentic 429 and generates one real A1111 image; set NEXORA_REAL_FAILOVER_PROJECT to a new evidence project path"]
    fn real_gemini_429_fails_over_to_local_a1111_in_one_attempt() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let project_root = std::env::var("NEXORA_REAL_FAILOVER_PROJECT")
            .expect("set NEXORA_REAL_FAILOVER_PROJECT to a new evidence project path");
        let project_root = std::path::PathBuf::from(project_root);
        assert!(
            !project_root.exists(),
            "evidence project path must not already exist"
        );
        let burn_budget: usize = std::env::var("NEXORA_LIVE_BURN_BUDGET")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(20);

        let api_key = live_gemini_key();
        eprintln!("[live] Gemini key loaded from app config (value never printed)");

        // The local leg config exactly as the app ships it (shared config —
        // the documented gap; the cloud leg ignores base_url).
        let config = ImageProviderConfig {
            enabled: true,
            base_url: "http://127.0.0.1:7860".into(),
            timeout_seconds: 300,
            ..ImageProviderConfig::default()
        };
        health_for(&config, PROVIDER_ID).expect("A1111 health validation failed");
        eprintln!("[live] local A1111 healthy at {}", config.base_url);

        let project =
            crate::project::ProjectState::create(&project_root, "Live 429 Failover Evidence")
                .expect("evidence project creation failed");
        let mut registry = crate::providers::ProviderRegistry::phase8(true, false).unwrap();
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        registry
            .set_cloud_gemini_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let candidates = registry.failover_candidates(crate::providers::Capability::TextToImage);
        assert_eq!(candidates.len(), 2, "{candidates:?}");

        // Quota burner: rapid parallel calls to the SAME live model the job
        // will use, until the rate limiter answers with an authentic 429.
        // Accepted calls are real (discarded) generations — burn_budget
        // bounds the spend. It keeps running through the job's cloud call so
        // the switchover window cannot slip past a quota reset.
        let stop = Arc::new(AtomicBool::new(false));
        let burner = {
            let key = api_key.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut budget = burn_budget;
                let mut saw_429 = false;
                while budget > 0 && !stop.load(Ordering::Relaxed) {
                    let wave = budget.min(5);
                    budget -= wave;
                    let mut handles = Vec::new();
                    for _ in 0..wave {
                        let key = key.clone();
                        handles.push(std::thread::spawn(move || {
                            execute_cloud_at(
                                &request(1),
                                &ImageProviderConfig::default(),
                                Some(&key),
                                CLOUD_BASE_URL,
                            )
                            .err()
                        }));
                    }
                    for handle in handles {
                        if let Some(ImageError::Server(429)) = handle.join().unwrap_or(None) {
                            saw_429 = true;
                        }
                    }
                    if saw_429 {
                        eprintln!("[live] authentic 429 on the wire — bucket exhausted");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
                saw_429
            })
        };

        // The job exactly as the app creates it: cloud.gemini primary, live
        // key stamped on the payload (it never travels to the fallback).
        let created = crate::jobs::create_image_generation_with_key(
            &project,
            &registry,
            &crate::hardware::HardwareSnapshot::unknown(),
            crate::jobs::CreateImageGenerationJobInput {
                request: ImageGenerationRequest {
                    schema_version: 1,
                    // Center-weighted with generous margins so the app's
                    // edge-crop quality gate lets a good fallback output
                    // through (the switchover is the subject here, not art).
                    prompt: "a single small glowing blue crystal centered on a plain dark background, large empty margins, minimalist".into(),
                    negative_prompt: Some("blurry, low quality, text, watermark, logo, crowded, frame-filling".into()),
                    width: 512,
                    height: 512,
                    seed: None,
                    steps: 20,
                    guidance: 7.0,
                    output_count: 1,
                    checkpoint: None,
                    intent: ImageIntent::ConceptArt,
                },
                provider_id: Some(CLOUD_PROVIDER_ID.into()),
            },
            api_key,
        )
        .expect("durable image job creation failed")
        .job;

        let started = std::time::Instant::now();
        assert!(
            crate::jobs::tick_with_configs(
                &project,
                "live-429-failover",
                crate::jobs::TickInputs {
                    image_config: Some(&config),
                    image_failover: Some(&candidates),
                    ..Default::default()
                },
            )
            .expect("worker execution failed")
        );
        let elapsed = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        let burner_observed_429 = burner.join().unwrap_or(false);

        let completed = crate::jobs::get(&project, &created.job_id).unwrap();
        // Same-attempt switchover: the failover must not cost an attempt.
        assert_eq!(
            completed.attempt_count, 1,
            "the switchover must not cost an attempt: {completed:?}"
        );

        let details = crate::jobs::details(&project, &created.job_id).unwrap();
        // Evidence 1: structured per-provider failure record for the
        // abandoned cloud leg (machine-readable, kind = rateLimited).
        let records: Vec<crate::providers::ProviderFailure> = details
            .events
            .iter()
            .filter(|event| event.event_type == "provider_failed")
            .map(|event| serde_json::from_str(event.message.as_deref().unwrap()).unwrap())
            .collect();
        assert_eq!(records.len(), 1, "{:?}", details.events);
        assert_eq!(records[0].provider_id, CLOUD_PROVIDER_ID);
        assert_eq!(
            records[0].kind,
            crate::providers::ProviderFailureKind::RateLimited
        );
        assert_eq!(records[0].detail, "429 rate limited");

        // Evidence 2: the derived display trail in job progress.
        let progress: Vec<String> = details
            .events
            .iter()
            .filter(|event| event.event_type == "progress")
            .filter_map(|event| event.message.clone())
            .collect();
        assert!(
            progress
                .iter()
                .any(|message| message.contains("failed over: cloud.gemini (429 rate limited)")),
            "{progress:?}"
        );

        // Evidence 3 — the same-attempt claim itself: inside attempt 1 the
        // cloud leg started, met the authentic 429, and the fallback leg
        // then produced VALIDATED output before any attempt boundary.
        let timeline: Vec<String> = details
            .events
            .iter()
            .filter(|event| event.attempt_count == 1)
            .map(|event| {
                format!(
                    "{}:{}",
                    event.event_type,
                    event.message.as_deref().unwrap_or("")
                )
            })
            .collect();
        let request_started = timeline
            .iter()
            .position(|entry| entry.contains("provider request started"))
            .expect("no provider request start event");
        let switched_over = timeline
            .iter()
            .position(|entry| entry.contains("\"providerId\":\"cloud.gemini\""))
            .expect("no cloud 429 failure record");
        let fallback_validated = timeline
            .iter()
            .position(|entry| entry.contains("provider output validated"))
            .expect("fallback leg never produced validated output");
        assert!(
            request_started < switched_over && switched_over < fallback_validated,
            "switchover order broken: {timeline:?}"
        );

        // Printed evidence timeline for the live validation report.
        eprintln!("== live 429 failover evidence ==");
        eprintln!("burner observed an authentic 429: {burner_observed_429}");
        eprintln!(
            "switchover + validated fallback output finished in {elapsed:?}, attempt_count=1"
        );
        for event in &details.events {
            eprintln!(
                "{}ms [{}] {}",
                event.created_at_ms,
                event.event_type,
                event.message.as_deref().unwrap_or("")
            );
        }

        // The image quality gate may re-roll the finished fallback output
        // (documented failure pattern: "cropped ... retrying with a fresh
        // seed"). That is orthogonal to the switchover, so both outcomes
        // are accepted — but each must be exactly what it claims to be.
        match completed.status.as_str() {
            "completed" => {
                // The delivered output came from the fallback — provenance
                // must name it (contract 2 of the failover executor).
                let provenance_provider: String = project
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT provider_id FROM asset_provenance WHERE generating_job_id=?1",
                        [&created.job_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(provenance_provider, PROVIDER_ID);
                let result = get_result(&project, &created.job_id).unwrap();
                assert_eq!(result.asset_ids.len(), 1);
                eprintln!("job completed; provenance.provider_id = {provenance_provider}");
            }
            "queued" => {
                // Documented quality-gate reroll — NOT the failover costing
                // an attempt (asserted above).
                assert_eq!(
                    completed.error_code.as_deref(),
                    Some("IMAGE_PROVIDER_TRANSIENT"),
                    "{completed:?}"
                );
                assert!(
                    details
                        .events
                        .iter()
                        .any(|event| event.event_type == "auto_retry" && event.attempt_count == 1),
                    "{:?}",
                    details.events
                );
                eprintln!(
                    "quality gate re-rolled the output: {}",
                    completed.error_message.as_deref().unwrap_or("")
                );
            }
            other => panic!("unexpected job status after the switchover: {other} ({completed:?})"),
        }
    }

    #[test]
    fn sd1_checkpoints_generate_at_native_size() {
        assert!(is_sd1_family(
            "v1-5-pruned-emaonly.safetensors [6ce0161689]"
        ));
        assert!(is_sd1_family("anything-v1-5.safetensors"));
        assert!(is_sd1_family("My_SD15_Merge"));
        assert!(!is_sd1_family("sd_xl_base_1.0_pruned"));
        assert!(!is_sd1_family("flux1-dev.safetensors"));
        assert!(!is_sd1_family("unknown-checkpoint"));
        // 768×768 melts SD1.x — shrink onto A1111's 64px grid, keeping ratio.
        assert_eq!(
            adapt_size_to_model("v1-5-pruned-emaonly", 768, 768),
            (512, 512)
        );
        assert_eq!(
            adapt_size_to_model("v1-5-pruned-emaonly", 1024, 768),
            (512, 384)
        );
        assert_eq!(
            adapt_size_to_model("v1-5-pruned-emaonly", 512, 512),
            (512, 512)
        );
        // Non-SD1 checkpoints keep the requested size.
        assert_eq!(
            adapt_size_to_model("sd_xl_base_1.0", 1024, 1024),
            (1024, 1024)
        );
        assert_eq!(
            adapt_size_to_model("unknown-checkpoint", 768, 768),
            (768, 768)
        );
    }

    #[test]
    fn checkpoint_name_comes_from_the_options_probe() {
        let named =
            serde_json::json!({ "sd_model_checkpoint": "v1-5-pruned-emaonly [6ce0161689]" });
        assert_eq!(
            checkpoint_from_options(&named).as_deref(),
            Some("v1-5-pruned-emaonly [6ce0161689]")
        );
        let hash_only =
            serde_json::json!({ "sd_checkpoint_name": "v1-5-pruned-emaonly.safetensors" });
        assert_eq!(
            checkpoint_from_options(&hash_only).as_deref(),
            Some("v1-5-pruned-emaonly.safetensors")
        );
        assert_eq!(checkpoint_from_options(&serde_json::json!({})), None);
    }

    #[test]
    fn sd1_legs_run_with_a_native_sized_request() {
        let (_server, config, _evidence) = verified_local_probe_for_tests(None);
        let mut source = payload();
        source.request.width = 768;
        source.request.height = 768;
        let chain = FailoverCommandExecutor::for_payload(&source, &[]);
        let ran = std::cell::RefCell::new(None);
        let outcome = chain
            .execute_with_probe(
                &config,
                |leg, _config| {
                    *ran.borrow_mut() = Some(leg.request.clone());
                    Ok(Vec::new())
                },
                |_| Some("v1-5-pruned-emaonly".into()),
                true,
            )
            .unwrap();
        let ran = ran.into_inner().expect("adapter must run");
        assert_eq!((ran.width, ran.height), (512, 512));
        // The outcome carries the adapted request, so the response
        // dimension check and the recorded provenance settings both see the
        // size actually generated.
        assert_eq!(
            (
                outcome.payload.request.width,
                outcome.payload.request.height
            ),
            (512, 512)
        );
    }

    #[test]
    fn job_payload_json_never_carries_the_gemini_key() {
        let payload = cloud_payload();
        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            !json.contains("test-api-key"),
            "payload JSON leaked the key: {json}"
        );
        assert!(
            !json.contains("geminiApiKey"),
            "payload JSON leaked the key field: {json}"
        );
        // A recovered payload keeps executing: the cloud adapter falls back
        // to the provider config's key when the payload's is absent.
        let recovered: ImageJobPayload = serde_json::from_str(&json).unwrap();
        assert!(recovered.gemini_api_key.is_none());
    }

    /// End to end through the worker: the leg writes its assets and the single
    /// `completed` transition in one transaction, and the worker's dispatch must
    /// not report it again. That second `running -> completed` would be an
    /// illegal transition and would fail the tick after every success, the way
    /// the hunyuan module once did before it stopped completing its own row.
    #[test]
    fn the_worker_completes_a_promoted_image_job_exactly_once() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase6(true).unwrap();
        let mut registry = registry;
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) = verified_local_probe_for_tests(None);
        let created = crate::jobs::create_image_generation(
            &project,
            &registry,
            &crate::hardware::HardwareSnapshot::unknown(),
            crate::jobs::CreateImageGenerationJobInput {
                request: request(1),
                provider_id: None,
            },
            &probe_evidence,
            &probe_config,
        )
        .unwrap();
        let job_id = created.job.job_id;
        let body = serde_json::to_vec(&serde_json::json!({
            "images": [encoded(ImageFormat::Png)],
            "info": {"all_seeds": [7]}
        }))
        .unwrap();
        let options = serde_json::to_vec(&serde_json::json!({
            "sd_model_checkpoint": "fixture.safetensors",
            "sd_models": [],
        }))
        .unwrap();
        // The execution-claim probe revalidates the local endpoint before the
        // adapter runs, so it gets options evidence; any other preflight gets
        // an empty JSON answer, while generation itself gets the fixture.
        let server = MockHttpServer::serve_with(4, move |_index, request| {
            if request.request_line().contains("txt2img") {
                ok_response(&body)
            } else if request.request_line().contains("options") {
                ok_response(&options)
            } else {
                ok_response(b"{}")
            }
        });
        let config = ImageProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            local_checkpoint: Some("fixture.safetensors".into()),
            ..ImageProviderConfig::default()
        };
        let ran = crate::jobs::tick_with_configs(
            &project,
            "worker",
            crate::jobs::TickInputs {
                image_config: Some(&config),
                ..Default::default()
            },
        )
        .expect("a promoted image job must not fail its tick");
        assert!(ran, "the queued image job must be claimed and run");
        drop(server);

        let (status, completions, error_code): (String, i64, Option<String>) =
            project
                .with_db(|db| {
                    Ok((
                    db.query_row("SELECT status FROM jobs WHERE job_id=?1", [&job_id], |row| {
                        row.get(0)
                    })?,
                    db.query_row(
                        "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row("SELECT error_code FROM jobs WHERE job_id=?1", [&job_id], |row| {
                        row.get(0)
                    })?,
                ))
                })
                .unwrap();
        assert_eq!(
            (status.as_str(), completions, error_code.is_none()),
            ("completed", 1, true),
            "a successful image generation is completed exactly once"
        );
    }

    #[test]
    fn real_adapter_maps_request_and_refuses_redirects() {
        let body = serde_json::to_vec(&serde_json::json!({
            "images": [encoded(ImageFormat::Png)],
            "info": {"all_seeds": [7]}
        }))
        .unwrap();
        let (base_url, captured) = http_fixture(ok_response(&body));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            ..ImageProviderConfig::default()
        };
        let bytes = execute_http(&payload(), &config).unwrap();
        assert!(!bytes.is_empty());
        let request = captured.next_request();
        assert!(
            request
                .head()
                .starts_with("POST /sdapi/v1/txt2img HTTP/1.1")
        );
        let json: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
        assert_eq!(json["batch_size"], 1);
        assert_eq!(json["seed"], 7);
        assert_eq!(json["save_images"], false);
        // The server serves exactly one exchange: a hidden probe before or
        // after the real request would have needed another connection and
        // failed this call. The prompt proves this request is the real one.
        assert_eq!(json["prompt"], "fixture");

        let (base_url, _captured) = http_fixture(response(
            "HTTP/1.1 302 Found",
            &[("Location", "http://127.0.0.1:1/elsewhere")],
            &[],
        ));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            ..ImageProviderConfig::default()
        };
        let redirect = execute_http(&payload(), &config);
        assert!(
            matches!(redirect, Err(ImageError::Rejected(302))),
            "unexpected redirect result: {redirect:?}"
        );
    }

    #[test]
    fn jobs_pinned_checkpoint_wins_over_the_saved_setting() {
        // The job's own model is authoritative. A stale provider setting is a
        // default for NEW jobs only; it must never redirect an existing one.
        let job_checkpoint = "v1-5-pruned-emaonly.safetensors";
        let (_server, mut config, _evidence) = verified_local_probe_for_tests(Some(job_checkpoint));
        config.local_checkpoint = Some("Juggernaut-XI-byRunDiffusion-Lightning".into());
        let mut command = payload();
        command.request.checkpoint = Some(job_checkpoint.into());
        let outcome = FailoverCommandExecutor::new(FailoverCommand {
            label: PROVIDER_ID.into(),
            payload: command,
        })
        .execute_with(&config, |command, _config| {
            assert_eq!(
                command.request.checkpoint.as_deref(),
                Some("v1-5-pruned-emaonly.safetensors")
            );
            assert_eq!(command.request.steps, 10, "SD1.5 keeps its own schedule");
            assert_eq!(command.request.guidance, 7.0);
            Ok(b"images".to_vec())
        })
        .unwrap();
        assert_eq!(
            outcome.payload.request.checkpoint.as_deref(),
            Some("v1-5-pruned-emaonly.safetensors")
        );
    }

    #[test]
    fn unconfigured_checkpoint_keeps_a1111_defaults() {
        let (base_url, captured) = http_fixture(response(
            "HTTP/1.1 200 OK",
            &[("Content-Type", "application/json")],
            br#"{"images":["abc"],"info":"{}"}"#,
        ));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            ..ImageProviderConfig::default()
        };
        execute_http(&payload(), &config).unwrap();
        let request = captured.next_request();
        let json: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
        assert!(json.get("override_settings").is_none());
        assert_eq!(json["sampler_name"], "Euler a");
    }

    #[test]
    fn few_step_checkpoints_get_their_published_recipe() {
        let mut request = request(1);
        request.steps = 30;
        request.guidance = 7.0;
        adapt_request_to_few_step(&mut request);
        assert_eq!(request.steps, 8);
        assert_eq!(request.guidance, 2.0);

        assert!(is_few_step_family("Juggernaut-XI-byRunDiffusion-Lightning"));
        assert!(is_few_step_family("sdxl_turbo"));
        assert!(!is_few_step_family("v1-5-pruned-emaonly"));
        assert_eq!(
            sampler_for_model(Some("Juggernaut-XI-byRunDiffusion-Lightning")),
            "DPM++ SDE Karras"
        );
        assert_eq!(sampler_for_model(Some("v1-5-pruned-emaonly")), "Euler a");
        assert_eq!(sampler_for_model(None), "Euler a");
    }

    #[test]
    fn provider_config_without_local_checkpoint_stays_compatible() {
        let config: ImageProviderConfig = serde_json::from_str(
            r#"{"schemaVersion":1,"enabled":true,"providerId":"local.a1111","baseUrl":"http://127.0.0.1:7860","timeoutSeconds":120}"#,
        )
        .unwrap();
        assert_eq!(config.local_checkpoint, None);
    }

    #[test]
    fn rate_limits_never_switch_checkpoints() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // 429 belongs to the provider failover chain: retrying another
        // checkpoint inside the leg would hide the quota signal.
        let (_server, config, _evidence) = verified_local_probe_for_tests(None);
        let calls = AtomicUsize::new(0);
        let error = FailoverCommandExecutor::new(FailoverCommand {
            label: PROVIDER_ID.into(),
            payload: payload(),
        })
        .execute_with(&config, |_command, _config| {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(ImageError::Server(429))
        })
        .unwrap_err();
        assert!(matches!(error, ImageError::Server(429)), "{error:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sdxl_base_is_the_known_commercial_safe_checkpoint() {
        assert!(is_sdxl_base_checkpoint("sd_xl_base_1.0.safetensors"));
        assert!(is_sdxl_base_checkpoint("SD_XL_Base_1.0"));
        assert!(is_sdxl_base_checkpoint(
            "sd_xl_base_1.0.safetensors [31e35c80fc]"
        ));
        assert!(!is_sdxl_base_checkpoint(
            "Juggernaut-XI-byRunDiffusion-Lightning"
        ));
        assert!(!is_sdxl_base_checkpoint("sd_xl_base_1.0_refiner"));
        let info = checkpoint_info_for("sd_xl_base_1.0.safetensors");
        assert!(info.commercial_safe);
        assert!(!info.few_step && !info.sd1_family);
        assert_eq!(info.license, SDXL_BASE_LICENSE);
        let info = checkpoint_info_for("Juggernaut-XI-byRunDiffusion-Lightning");
        assert!(!info.commercial_safe, "unlicensed models stay unknown");
        assert!(info.few_step);
    }

    #[test]
    fn list_checkpoints_reads_the_a1111_model_list() {
        let body = serde_json::json!([
            {
                "title": "sd_xl_base_1.0.safetensors [31e35c80fc]",
                "filename": "C:\\AI\\stable-diffusion-webui\\models\\Stable-diffusion\\sd_xl_base_1.0.safetensors"
            },
            {
                "title": "Juggernaut-XI-byRunDiffusion-Lightning.safetensors",
                "filename": "C:\\AI\\stable-diffusion-webui\\models\\Stable-diffusion\\Juggernaut-XI-byRunDiffusion-Lightning.safetensors"
            }
        ]);
        let server = MockHttpServer::serve_with(1, move |request_number, request| {
            assert_eq!(request_number, 0);
            assert_eq!(request.request_line(), "GET /sdapi/v1/sd-models HTTP/1.1");
            ok_response(&serde_json::to_vec(&body).unwrap())
        });
        let config = ImageProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 5,
            ..ImageProviderConfig::default()
        };
        let list = list_checkpoints(&config).unwrap();
        server.join();
        assert_eq!(list.len(), 2);
        // Names are the override-safe filenames (basename), not display
        // titles with hash suffixes.
        assert_eq!(list[0].name, "sd_xl_base_1.0.safetensors");
        assert!(list[0].commercial_safe);
        assert_eq!(list[0].license, SDXL_BASE_LICENSE);
        assert_eq!(
            list[1].name,
            "Juggernaut-XI-byRunDiffusion-Lightning.safetensors"
        );
        assert!(!list[1].commercial_safe);
        assert!(list[1].few_step);
    }

    /// Synthetic best-of-N candidate: white studio canvas with a dark subject
    /// rectangle at the given span — `(0, 0, 40, 40)` bleeds to the frame
    /// edge (fails the gate), `(20, 20, 24, 24)` sits centered (passes).
    fn gate_candidate(project: &ProjectState, rect: (u32, u32, u32, u32)) -> GeneratedOutput {
        let mut img = image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 255, 255, 255]));
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            let (rx, ry, rw, rh) = rect;
            if x >= rx && x < rx + rw && y >= ry && y < ry + rh {
                *pixel = image::Rgba([20, 20, 20, 255]);
            }
        }
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let png = cursor.into_inner();
        let path = project.root.join(format!("variant-{}.png", Uuid::now_v7()));
        std::fs::write(&path, &png).unwrap();
        GeneratedOutput {
            staging_path: dunce::canonicalize(&path).unwrap(),
            checksum: format!("{:x}", Sha256::digest(&png)),
            bytes: png,
            format: ImageFormat::Png,
            width: 64,
            height: 64,
            actual_seed: 7,
        }
    }

    #[test]
    fn result_surfaces_the_gate_passing_variant() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase6(true).unwrap();
        let mut registry = registry;
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) = verified_local_probe_for_tests(None);
        let created = crate::jobs::create_image_generation(
            &project,
            &registry,
            &crate::hardware::HardwareSnapshot::unknown(),
            crate::jobs::CreateImageGenerationJobInput {
                request: request(1),
                provider_id: None,
            },
            &probe_evidence,
            &probe_config,
        )
        .unwrap();
        let job_id = created.job.job_id;
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running',owner_token='worker',attempt_count=1 WHERE job_id=?1",
                    [&job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let result = AdapterResult {
            outputs: vec![
                gate_candidate(&project, (0, 0, 40, 40)),
                gate_candidate(&project, (20, 20, 24, 24)),
            ],
            model_identifier: Some("fixture".into()),
        };
        assert!(promote(&project, &job_id, "worker", &payload(), &result).unwrap());
        let generated = get_result(&project, &job_id).unwrap();
        assert_eq!(generated.asset_ids.len(), 2);
        // Assets are ordered by creation, so variant A (edge-bleeding, failed
        // the gate) is first; the surfaced variant is B — the second asset.
        assert_eq!(
            generated.selected_asset_id,
            Some(generated.asset_ids[1].clone())
        );
    }

    #[test]
    fn best_of_n_prefers_clean_then_repaired_candidates() {
        assert_eq!(
            select_winning_variant(&[VariantGate::Clean, VariantGate::Failed]),
            Some(0)
        );
        assert_eq!(
            select_winning_variant(&[VariantGate::Failed, VariantGate::Repaired]),
            Some(1)
        );
        assert_eq!(
            select_winning_variant(&[VariantGate::Repaired, VariantGate::Clean]),
            Some(1)
        );
        assert_eq!(
            select_winning_variant(&[VariantGate::Failed, VariantGate::Failed]),
            None
        );
        assert_eq!(select_winning_variant(&[]), None);
    }

    #[test]
    fn a_single_bad_variant_never_sinks_the_batch() {
        assert!(!variants_need_requeue(&[
            VariantGate::Failed,
            VariantGate::Clean
        ]));
        assert!(!variants_need_requeue(&[
            VariantGate::Repaired,
            VariantGate::Failed
        ]));
        assert!(!variants_need_requeue(&[]));
        assert!(variants_need_requeue(&[VariantGate::Failed]));
        assert!(variants_need_requeue(&[
            VariantGate::Failed,
            VariantGate::Failed
        ]));
    }

    #[test]
    fn promotion_is_atomic_immutable_and_records_provenance() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase6(true).unwrap();
        let mut registry = registry;
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) = verified_local_probe_for_tests(None);
        let created = crate::jobs::create_image_generation(
            &project,
            &registry,
            &crate::hardware::HardwareSnapshot::unknown(),
            crate::jobs::CreateImageGenerationJobInput {
                request: request(1),
                provider_id: None,
            },
            &probe_evidence,
            &probe_config,
        )
        .unwrap();
        let command_result = serde_json::to_value(&created).unwrap();
        assert!(command_result.get("compatibility").is_some());
        assert!(command_result.get("fitWarning").is_none());
        let job_id = created.job.job_id;
        project.with_db(|db| db.execute("UPDATE jobs SET status='running',owner_token='worker',attempt_count=1 WHERE job_id=?1", [&job_id]).map(|_| ())).unwrap();
        let body = serde_json::to_vec(&serde_json::json!({"images": [encoded(ImageFormat::Png)], "info": {"model":"fixture"}})).unwrap();
        let result = parse_response(&project, &job_id, &request(1), &body).unwrap();
        assert!(promote(&project, &job_id, "worker", &payload(), &result).unwrap());
        let generated = get_result(&project, &job_id).unwrap();
        assert_eq!(
            (generated.status.as_str(), generated.asset_ids.len()),
            ("completed", 1)
        );
        // The leg completes the row inside the same transaction that inserts its
        // assets — that atomicity is the point of the leg owning the write — so
        // the completion must exist exactly once. The worker must not repeat it:
        // a second `running -> completed` would find no running row and fail.
        let completions: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(completions, 1, "a promoted image job is completed once");
        // The worker finds nothing to claim for a finished row, and must not
        // report the leg's completion a second time: that second
        // `running -> completed` is the illegal transition the hunyuan leg
        // produced when its module completed the row and the worker repeated it.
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
        let (source, checksum, path, provenance): (String, String, String, i64) = project.with_db(|db| db.query_row(
            "SELECT a.source_type,a.checksum,a.managed_master_path,(SELECT COUNT(*) FROM asset_provenance p WHERE p.asset_id=a.asset_id AND p.actual_seed=7 AND p.provider_id='local.a1111') FROM assets a WHERE a.asset_id=?1",
            [&generated.asset_ids[0]], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))).unwrap();
        assert_eq!((source.as_str(), provenance), ("generated", 1));
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(path).unwrap())),
            checksum
        );
        assert!(
            project
                .root
                .join("assets/previews")
                .join(format!("{}_preview.png", generated.asset_ids[0]))
                .exists()
        );
    }

    #[test]
    fn promotion_persists_each_outputs_actual_seed() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7().to_string();
        project.with_db(|db| db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'image.generate','running','{}',1,1,1,1,'worker')", [&job_id]).map(|_| ())).unwrap();
        let body = serde_json::to_vec(&serde_json::json!({
            "images": [encoded(ImageFormat::Png), encoded(ImageFormat::Png)],
            "info": {"all_seeds": [101, 202], "sd_model_name": "fixture-model"}
        }))
        .unwrap();
        let mut request = request(2);
        request.checkpoint = Some("fixture-model.safetensors".into());
        let result = parse_response(&project, &job_id, &request, &body).unwrap();
        let mut payload = payload();
        payload.request = request;
        assert!(promote(&project, &job_id, "worker", &payload, &result).unwrap());
        let seeds = project
            .with_db(|db| {
                let mut statement = db.prepare(
                    "SELECT actual_seed FROM asset_provenance WHERE generating_job_id=?1 ORDER BY actual_seed",
                )?;
                statement
                    .query_map([&job_id], |row| row.get(0))?
                    .collect::<Result<Vec<i64>, _>>()
            })
            .unwrap();
        assert_eq!(seeds, [101, 202]);

        // Real provenance travels with the asset: requested vs provider
        // reported model, verification, attempt accounting and job id.
        let metadata: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT model_metadata_json FROM assets ORDER BY asset_id LIMIT 1",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        let metadata: serde_json::Value = serde_json::from_str(&metadata).unwrap();
        assert_eq!(metadata["requestedModel"], "fixture-model.safetensors");
        assert_eq!(metadata["providerReportedModel"], "fixture-model");
        assert_eq!(metadata["effectiveModel"], "fixture-model");
        assert_eq!(metadata["modelVerified"], true);
        assert_eq!(metadata["jobId"], job_id.as_str());
        assert_eq!(metadata["attemptNumber"], 1);
        assert_eq!(metadata["maxAttempts"], 1);
        assert_eq!(metadata["generation"]["outputCount"], 2);
    }

    #[test]
    fn cancellation_before_promotion_discards_files_and_assets() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7().to_string();
        project.with_db(|db| db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token,cancellation_requested) VALUES (?1,'image.generate','running','{}',1,1,2,1,'worker',1)", [&job_id]).map(|_| ())).unwrap();
        let body = serde_json::to_vec(&serde_json::json!({"images": [encoded(ImageFormat::Png)]}))
            .unwrap();
        let result = parse_response(&project, &job_id, &request(1), &body).unwrap();
        assert!(!promote(&project, &job_id, "worker", &payload(), &result).unwrap());
        let (status, assets): (String, i64) = project
            .with_db(|db| {
                Ok((
                    db.query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!((status.as_str(), assets), ("cancelled", 0));
    }

    #[test]
    fn promotion_failure_cleans_destination_files_and_registers_no_assets() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7().to_string();
        project.with_db(|db| db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'image.generate','running','{}',1,1,2,1,'worker')", [&job_id]).map(|_| ())).unwrap();
        let body = serde_json::to_vec(&serde_json::json!({
            "images": [encoded(ImageFormat::Png)],
            "info": {"all_seeds": [7]}
        }))
        .unwrap();
        let result = parse_response(&project, &job_id, &request(1), &body).unwrap();
        let preview_dir = project.root.join("assets/previews");
        fs::create_dir_all(preview_dir.parent().unwrap()).unwrap();
        fs::write(&preview_dir, b"not a directory").unwrap();

        assert!(promote(&project, &job_id, "worker", &payload(), &result).is_err());
        let assets: i64 = project
            .with_db(|db| db.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(assets, 0);
        let masters = project.root.join("assets/masters");
        assert!(
            !masters.exists() || fs::read_dir(masters).unwrap().next().is_none(),
            "failed promotion left destination files"
        );
    }
    #[test]
    fn checkpoint_names_are_provider_files_not_paths() {
        for valid in [
            "v1-5-pruned-emaonly.safetensors",
            "Juggernaut-XI-byRunDiffusion-Lightning.safetensors",
            "model-v1.5 [6ce0161689]",
        ] {
            assert!(normalize_checkpoint_name(valid).is_ok(), "rejected {valid}");
        }
        let long = "a".repeat(257);
        for invalid in [
            "../models/x.safetensors",
            "C:\\models\\x.safetensors",
            "/etc/passwd",
            "models/x.safetensors",
            ".hidden",
            " ",
            long.as_str(),
        ] {
            assert!(
                normalize_checkpoint_name(invalid).is_err(),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn checkpoint_identity_tolerates_title_hash_and_extension() {
        assert!(checkpoint_matches(
            "v1-5-pruned-emaonly.safetensors",
            "v1-5-pruned-emaonly"
        ));
        assert!(checkpoint_matches(
            "Juggernaut-XI-byRunDiffusion-Lightning.safetensors",
            "juggernaut-xi-byrundiffusion-lightning [7782222e93]"
        ));
        assert!(!checkpoint_matches("v1-5-pruned-emaonly", "sd_xl_base_1.0"));
    }

    #[test]
    fn installed_checkpoint_resolves_to_its_provider_name() {
        let listing = serde_json::to_vec(&serde_json::json!([
            {"filename": "v1-5-pruned-emaonly.safetensors"},
            {"filename": "sd_xl_base_1.0.safetensors"}
        ]))
        .unwrap();
        let (base_url, _captured) = http_fixture(ok_response(&listing));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            local_checkpoint: Some("v1-5-pruned-emaonly".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_checkpoint(&config, None).unwrap().as_deref(),
            Some("v1-5-pruned-emaonly.safetensors")
        );
    }

    #[test]
    fn unavailable_checkpoint_is_an_error_listing_installed_models() {
        let listing = serde_json::to_vec(&serde_json::json!([
            {"filename": "v1-5-pruned-emaonly.safetensors"},
            {"filename": "sd_xl_base_1.0.safetensors"}
        ]))
        .unwrap();
        let (base_url, _captured) = http_fixture(ok_response(&listing));
        let config = ImageProviderConfig {
            enabled: true,
            base_url,
            local_checkpoint: Some("missing-model.safetensors".into()),
            ..Default::default()
        };
        let error = resolve_checkpoint(&config, None).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("missing-model.safetensors"), "{message}");
        assert!(
            message.contains("v1-5-pruned-emaonly.safetensors"),
            "{message}"
        );
        assert!(matches!(error, ImageError::InvalidRequest(_)));
    }

    #[test]
    fn request_body_pins_only_the_jobs_checkpoint() {
        let mut request = request(1);
        request.checkpoint = Some("v1-5-pruned-emaonly.safetensors".into());
        let body = local_txt2img_body(&request);
        assert_eq!(
            body["override_settings"]["sd_model_checkpoint"],
            "v1-5-pruned-emaonly.safetensors"
        );
        assert_eq!(body["override_settings_restore_afterwards"], false);

        request.checkpoint = None;
        assert!(
            local_txt2img_body(&request)
                .get("override_settings")
                .is_none()
        );
    }

    #[test]
    fn provider_model_must_match_the_requested_checkpoint() {
        assert!(
            verify_model(
                Some("v1-5-pruned-emaonly.safetensors"),
                Some("v1-5-pruned-emaonly")
            )
            .is_ok()
        );
        assert!(matches!(
            verify_model(
                Some("v1-5-pruned-emaonly.safetensors"),
                Some("Juggernaut-XI-byRunDiffusion-Lightning")
            ),
            Err(ImageError::ModelMismatch { .. })
        ));
        assert!(
            !ImageError::ModelMismatch {
                requested: "a".into(),
                reported: "b".into()
            }
            .retryable()
        );
        // An unreported model is unknown, not a mismatch to invent.
        assert!(verify_model(Some("v1-5-pruned-emaonly.safetensors"), None).is_ok());
    }

    #[test]
    fn provenance_distinguishes_requested_reported_and_unknown_models() {
        let mut request = request(1);
        request.checkpoint = Some("v1-5-pruned-emaonly.safetensors".into());
        let verified = model_metadata_json(
            &request,
            PROVIDER_ID,
            "1.0.0",
            Some("v1-5-pruned-emaonly"),
            1,
            1,
            "job-1",
            42,
        );
        assert_eq!(
            verified["requestedModel"],
            "v1-5-pruned-emaonly.safetensors"
        );
        assert_eq!(verified["providerReportedModel"], "v1-5-pruned-emaonly");
        assert_eq!(verified["effectiveModel"], "v1-5-pruned-emaonly");
        assert_eq!(verified["modelVerified"], true);
        assert_eq!(verified["attemptNumber"], 1);
        assert_eq!(verified["maxAttempts"], 1);
        assert_eq!(verified["providerType"], "local");

        let unknown = model_metadata_json(&request, PROVIDER_ID, "1.0.0", None, 1, 1, "job-1", 42);
        assert!(unknown["providerReportedModel"].is_null());
        assert!(unknown["effectiveModel"].is_null());
        assert_eq!(unknown["modelVerified"], false);
    }

    #[test]
    fn only_3d_source_images_require_the_composition_gate() {
        assert!(!ImageIntent::ConceptArt.requires_composition_gate());
        assert!(ImageIntent::ThreeDSource.requires_composition_gate());
    }

    #[test]
    fn composition_verdicts_never_trigger_automatic_retries() {
        assert!(!ImageError::CroppedComposition.retryable());
        assert!(!ImageError::CroppedComposition.needs_reseed());
    }

    #[test]
    fn existing_image_requests_without_model_fields_still_parse() {
        let request: ImageGenerationRequest = serde_json::from_value(serde_json::json!({
            "schemaVersion": 1,
            "prompt": "fixture",
            "negativePrompt": null,
            "width": 512,
            "height": 512,
            "seed": 7,
            "steps": 20,
            "guidance": 7.0,
            "outputCount": 1
        }))
        .unwrap();
        assert!(request.checkpoint.is_none());
        assert_eq!(request.intent, ImageIntent::ConceptArt);
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    fn engine_body(progress: f64, step: u32, steps: u32, eta: f64) -> serde_json::Value {
        serde_json::json!({
            "progress": progress,
            "eta_relative": eta,
            "state": { "sampling_step": step, "sampling_steps": steps, "job_count": 1 }
        })
    }

    #[test]
    fn parses_the_engines_own_progress() {
        let parsed = progress_from_json(&engine_body(0.42, 12, 28, 9.5)).unwrap();
        assert_eq!(parsed.step, 12);
        assert_eq!(parsed.steps, 28);
        assert!((parsed.fraction - 0.42).abs() < 1e-9);
        assert!((parsed.eta_seconds - 9.5).abs() < 1e-9);
    }

    #[test]
    fn clamps_a_fraction_outside_the_unit_interval() {
        assert_eq!(
            progress_from_json(&engine_body(1.7, 30, 30, 0.0))
                .unwrap()
                .fraction,
            1.0
        );
        assert_eq!(
            progress_from_json(&engine_body(-0.2, 0, 30, 0.0))
                .unwrap()
                .fraction,
            0.0
        );
    }

    #[test]
    fn a_response_without_progress_is_not_evidence() {
        assert!(progress_from_json(&serde_json::json!({ "state": {} })).is_none());
        assert!(progress_from_json(&serde_json::json!({ "progress": "soon" })).is_none());
    }

    #[test]
    fn missing_eta_reads_zero_rather_than_nan() {
        let body = serde_json::json!({ "progress": 0.5, "state": { "sampling_steps": 20 } });
        assert_eq!(progress_from_json(&body).unwrap().eta_seconds, 0.0);
    }

    #[test]
    fn maps_into_the_generation_band_never_the_claim_mark() {
        let start = progress_from_json(&engine_body(0.0, 0, 28, 0.0)).unwrap();
        let middle = progress_from_json(&engine_body(0.5, 14, 28, 5.0)).unwrap();
        let end = progress_from_json(&engine_body(1.0, 28, 28, 0.0)).unwrap();
        assert_eq!(progress_percent(start), 10);
        assert!((11..=55).contains(&progress_percent(middle)));
        assert_eq!(progress_percent(end), 55);
    }

    #[test]
    fn progress_request_keeps_its_query_string() {
        let config = ImageProviderConfig {
            base_url: "http://127.0.0.1:7860".into(),
            ..ImageProviderConfig::default()
        };
        let url = progress_endpoint(&config).unwrap();
        assert_eq!(url.path(), "/sdapi/v1/progress");
        assert_eq!(url.query(), Some("skip_current_image=true"));
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:7860/sdapi/v1/progress?skip_current_image=true"
        );
    }
}
