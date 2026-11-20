//! Chat route planning: what the app should actually call, in what order, and
//! what a failure means.
//!
//! The Smart Brain (`routing.rs`) deliberately delegates chat and coding to
//! "the LLM planner" — it routes image/video/3D *jobs*, never a chat turn. This
//! module is that planner for the chat leg and nothing else. It does not
//! replace the Smart Brain; it answers the one question the brain leaves open:
//!
//! > For this request, with these capabilities, this provider health and this
//! > failure history, which routes are worth calling — and why not the others?
//!
//! Three problems motivated it, all of them real in the old chat path:
//!
//! 1. **Capability was guessed, not gated.** An image turn fell through to
//!    whatever provider was active when no vision provider answered. A
//!    text-only endpoint then received `image_url` content and rejected the
//!    whole turn ("multimodal processing is not enabled" — NVIDIA NIM /
//!    TensorRT-LLM's answer to an image sent to a text model). Capability is
//!    now checked *before* the request is built, and a model whose vision
//!    support is unknown is never treated as vision-capable.
//! 2. **Failures were not remembered.** A quota-exhausted model was tried first
//!    on every single turn, forever. Failures are now classified into the
//!    categories below, and a route that is cooling down is skipped until its
//!    window ends.
//! 3. **Recovery was one hardcoded list.** "Gemini first for images" ignored
//!    health, and the plain fallback picked the provider's *most capable free*
//!    model — which was the exhausted one. Routes are now scored from real
//!    capability, cost class and recorded evidence, with a bounded budget.
//!
//! Nothing here fabricates health: an unproven capability is
//! [`VisionSupport::Unknown`] (never "supported"), and `Verified` only exists
//! after an image turn actually succeeded on that exact route.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use crate::llm::{
    ChatError, ChatRequest, ChatResponse, LlmConfig, LlmProvider, LlmProviderConfig,
    is_loopback_endpoint, model_info_for, model_supports_vision, provider_models,
};

/// How many routes one turn may try. Bounded on purpose: a chat turn must never
/// become an open-ended quota-burning loop.
pub const MAX_ROUTES: usize = 4;

// ---------------------------------------------------------------------------
// Capability
// ---------------------------------------------------------------------------

/// What is actually known about one model's visual input support.
///
/// Only the first three accept an image. `Unknown` is a statement ("nothing
/// proves this model reads images"), never a soft yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionSupport {
    /// An image turn already succeeded on this exact route.
    Verified,
    /// The provider documents this model family as multimodal.
    Declared,
    /// The model name belongs to a known vision family on a self-hosted
    /// OpenAI-compatible server — strong, but not provider-confirmed.
    Inferred,
    /// Nothing established it either way.
    Unknown,
    /// Known text-only: images are never sent here.
    Unsupported,
}

impl VisionSupport {
    pub fn accepts_images(self) -> bool {
        matches!(
            self,
            VisionSupport::Verified | VisionSupport::Declared | VisionSupport::Inferred
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            VisionSupport::Verified => "verified",
            VisionSupport::Declared => "provider-declared",
            VisionSupport::Inferred => "inferred",
            VisionSupport::Unknown => "unknown",
            VisionSupport::Unsupported => "unsupported",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ModelCapability {
    pub provider: LlmProvider,
    pub model: String,
    pub vision: VisionSupport,
    /// Local engines are the offline safety net, never the first pick online.
    pub local: bool,
    /// Relative capability tier from the shared model table (higher = smarter).
    pub tier: u8,
    /// Relative speed class (lower = faster), straight from the model table.
    pub speed: u8,
    /// Usually available on a free / no-credit tier.
    pub free_tier: bool,
}

/// Capability of `provider` + `model` on the endpoint actually configured.
///
/// Cloud providers call their own fixed endpoints, so their documented model
/// families are authoritative. A self-hosted OpenAI-compatible server serves
/// whatever it was started with: only a known vision model *name* counts, and
/// only as `Inferred`.
pub fn capability_for(
    provider: &LlmProvider,
    model: &str,
    base_url: &str,
    verified: bool,
) -> ModelCapability {
    let loopback = is_loopback_endpoint(base_url);
    let vision = if verified {
        VisionSupport::Verified
    } else {
        match provider {
            // Every current Gemini generation accepts inline image data.
            LlmProvider::Gemini => VisionSupport::Declared,
            LlmProvider::Anthropic => {
                if model.to_ascii_lowercase().contains("claude") {
                    VisionSupport::Declared
                } else {
                    VisionSupport::Unknown
                }
            }
            LlmProvider::OpenAI => {
                if model_supports_vision(model) {
                    VisionSupport::Declared
                } else {
                    VisionSupport::Unsupported
                }
            }
            // A NIM / OpenRouter / Groq / LM Studio / Ollama / llama.cpp model:
            // the name is the only signal, and a text-only one is a hard no.
            // Every OpenAI-compatible gateway lands here, so a new provider
            // can never silently claim vision it does not have.
            _ => {
                if model_supports_vision(model) {
                    if loopback {
                        VisionSupport::Inferred
                    } else {
                        VisionSupport::Declared
                    }
                } else if loopback || matches!(provider, LlmProvider::Local) {
                    VisionSupport::Unsupported
                } else {
                    VisionSupport::Unknown
                }
            }
        }
    };
    let info = model_info_for(provider, model);
    ModelCapability {
        provider: provider.clone(),
        model: model.to_string(),
        vision,
        local: matches!(provider, LlmProvider::Local) || loopback,
        tier: info.capability_tier,
        speed: info.speed_class,
        free_tier: info.free_tier_available,
    }
}

// ---------------------------------------------------------------------------
// Failure classification
// ---------------------------------------------------------------------------

/// The failure taxonomy the recovery path acts on. Every variant carries a
/// decision: whether the same route may be retried, and how long it sits out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// A — bad or missing credentials.
    Authentication,
    /// B — the key itself is rejected.
    InvalidApiKey,
    /// C — the key is valid but has no access to this model.
    Permission,
    /// D — the provider says this model is not serving right now.
    ModelUnavailable,
    /// E — the endpoint does not know this model id.
    ModelNotFound,
    /// F — the model cannot do what was asked at all.
    UnsupportedCapability,
    /// G — the endpoint cannot accept image input (text-only runtime).
    UnsupportedMultimodal,
    /// H — quota used up (free tier exhausted).
    QuotaExhausted,
    /// I — short-window rate limit.
    RateLimited,
    /// J — provider overload / high demand.
    ProviderOverload,
    /// K — request timed out.
    Timeout,
    /// L — network / DNS / transport failure.
    Network,
    /// M — malformed request.
    InvalidRequest,
    /// N — prompt + history exceed the context window.
    ContextOverflow,
    /// O — a tool call failed.
    ToolFailure,
    /// P — content policy / safety rejection.
    ContentRejected,
    /// Q — provider-side internal error.
    Internal,
    /// R — nothing identifiable.
    Unknown,
    /// The user pressed Stop; not a failure and never retried.
    Cancelled,
}

impl FailureClass {
    pub fn id(self) -> &'static str {
        match self {
            FailureClass::Authentication => "authentication",
            FailureClass::InvalidApiKey => "invalid_api_key",
            FailureClass::Permission => "permission",
            FailureClass::ModelUnavailable => "model_unavailable",
            FailureClass::ModelNotFound => "model_not_found",
            FailureClass::UnsupportedCapability => "unsupported_capability",
            FailureClass::UnsupportedMultimodal => "unsupported_multimodal",
            FailureClass::QuotaExhausted => "quota_exhausted",
            FailureClass::RateLimited => "rate_limited",
            FailureClass::ProviderOverload => "provider_overload",
            FailureClass::Timeout => "timeout",
            FailureClass::Network => "network",
            FailureClass::InvalidRequest => "invalid_request",
            FailureClass::ContextOverflow => "context_overflow",
            FailureClass::ToolFailure => "tool_failure",
            FailureClass::ContentRejected => "content_rejected",
            FailureClass::Internal => "internal",
            FailureClass::Unknown => "unknown",
            FailureClass::Cancelled => "cancelled",
        }
    }

    /// A one-line, user-safe description. Never a key, a credential-bearing URL
    /// or a raw provider body.
    pub fn summary(self) -> &'static str {
        match self {
            FailureClass::Authentication => "the provider rejected the credentials",
            FailureClass::InvalidApiKey => "the API key is invalid",
            FailureClass::Permission => "the key has no access to this model",
            FailureClass::ModelUnavailable => "the model is not serving right now",
            FailureClass::ModelNotFound => "the endpoint does not serve this model",
            FailureClass::UnsupportedCapability => "the model does not support this request",
            FailureClass::UnsupportedMultimodal => "the endpoint does not accept images",
            FailureClass::QuotaExhausted => "the free quota is exhausted",
            FailureClass::RateLimited => "the provider is rate limiting",
            FailureClass::ProviderOverload => "the provider is overloaded",
            FailureClass::Timeout => "the request timed out",
            FailureClass::Network => "the network request failed",
            FailureClass::InvalidRequest => "the request was rejected as invalid",
            FailureClass::ContextOverflow => "the conversation is larger than the context window",
            FailureClass::ToolFailure => "a tool call failed",
            FailureClass::ContentRejected => "the provider rejected the content",
            FailureClass::Internal => "the provider reported an internal error",
            FailureClass::Unknown => "an unrecognised error occurred",
            FailureClass::Cancelled => "the reply was cancelled",
        }
    }

    /// A retry on the *same* route is only worth it for faults that are not
    /// about the request. Everything else moves to another route instead.
    pub fn retry_same_route(self) -> bool {
        matches!(
            self,
            FailureClass::ProviderOverload | FailureClass::Timeout | FailureClass::Network
        )
    }

    /// How long this failure keeps the route out of selection. `None` = no
    /// cooldown: the request was the problem, not the model.
    fn default_cooldown_ms(self) -> Option<u64> {
        match self {
            // Long enough to stop a burning retry loop inside one turn, short
            // enough that fixing the key self-heals within a minute.
            FailureClass::Authentication
            | FailureClass::InvalidApiKey
            | FailureClass::Permission => Some(60_000),
            FailureClass::QuotaExhausted => Some(15 * 60_000),
            FailureClass::RateLimited => Some(60_000),
            FailureClass::ModelUnavailable => Some(5 * 60_000),
            FailureClass::ModelNotFound
            | FailureClass::UnsupportedCapability
            | FailureClass::UnsupportedMultimodal => Some(60 * 60_000),
            FailureClass::ProviderOverload => Some(2 * 60_000),
            FailureClass::Timeout => Some(60_000),
            FailureClass::Network => Some(20_000),
            FailureClass::Internal => Some(30_000),
            FailureClass::Unknown => Some(30_000),
            FailureClass::InvalidRequest
            | FailureClass::ContextOverflow
            | FailureClass::ContentRejected
            | FailureClass::ToolFailure
            | FailureClass::Cancelled => None,
        }
    }
}

/// Pull a status code back out of a friendly error string. `friendly_api_error`
/// and the local adapter both keep it in parentheses, which is why they must.
fn status_in(message: &str) -> Option<u16> {
    for code in [
        400u16, 401, 402, 403, 404, 408, 413, 422, 429, 500, 502, 503, 504,
    ] {
        if message.contains(&format!("({}", code)) {
            return Some(code);
        }
    }
    None
}

/// Classify a chat failure from what the adapters actually return. The order is
/// deliberate: a specific message outranks a generic status code.
pub fn classify(error: &ChatError) -> FailureClass {
    let lower = error.message.to_ascii_lowercase();
    let status = status_in(&error.message);

    if error.error_type == "cancelled" {
        return FailureClass::Cancelled;
    }
    // A text-only runtime handed an image. This is the exact NVIDIA
    // TensorRT-LLM / NIM wording; llama.cpp and vLLM say close variants.
    if lower.contains("multimodal processing is not enabled")
        || lower.contains("multimodal is not enabled")
        || lower.contains("does not support multimodal")
        || lower.contains("multimodal not supported")
        || lower.contains("image input is not supported")
    {
        return FailureClass::UnsupportedMultimodal;
    }
    if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("prompt is too long")
    {
        return FailureClass::ContextOverflow;
    }
    if lower.contains("content policy")
        || lower.contains("content filter")
        || lower.contains("safety")
        || lower.contains("flagged")
        || lower.contains("blocked by")
    {
        return FailureClass::ContentRejected;
    }
    if lower.contains("not_found_error")
        || lower.contains("no such model")
        || (lower.contains("model") && lower.contains("not found"))
        || (lower.contains("model") && lower.contains("not installed"))
    {
        return FailureClass::ModelNotFound;
    }
    if lower.contains("quota")
        || lower.contains("resource_exhausted")
        || lower.contains("exhausted")
    {
        return FailureClass::QuotaExhausted;
    }
    if status == Some(429) || lower.contains("rate limit") || lower.contains("rate limited") {
        return FailureClass::RateLimited;
    }
    // The status is authoritative for credentials: 401 = bad/absent auth,
    // 403 = authenticated but not allowed. Only fall back to the wording when
    // no status survived in the message.
    if status == Some(401) {
        return FailureClass::Authentication;
    }
    if status == Some(403) {
        return FailureClass::Permission;
    }
    if lower.contains("api key rejected")
        || (lower.contains("api key") && lower.contains("invalid"))
        || (lower.contains("api key") && lower.contains("not valid"))
    {
        return FailureClass::InvalidApiKey;
    }
    if lower.contains("unauthorized") {
        return FailureClass::Authentication;
    }
    if lower.contains("permission") || lower.contains("not authorized") {
        return FailureClass::Permission;
    }
    if status == Some(404) {
        // 404 without a model complaint: the Base URL path, not the model.
        return FailureClass::InvalidRequest;
    }
    if status == Some(503)
        || lower.contains("high demand")
        || lower.contains("overloaded")
        || lower.contains("temporarily unavailable")
    {
        return FailureClass::ProviderOverload;
    }
    if error.error_type == "stream_unsupported" || error.error_type == "unsupported_capability" {
        return FailureClass::UnsupportedCapability;
    }
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
        return FailureClass::Timeout;
    }
    if error.error_type == "network"
        || lower.contains("error sending request")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("dns")
        || lower.contains("not reachable")
    {
        return FailureClass::Network;
    }
    if lower.contains("model is not available")
        || lower.contains("model unavailable")
        || lower.contains("not currently serving")
    {
        return FailureClass::ModelUnavailable;
    }
    if lower.contains("tool") && lower.contains("fail") {
        return FailureClass::ToolFailure;
    }
    if matches!(status, Some(500 | 502 | 504)) {
        return FailureClass::Internal;
    }
    if error.error_type == "configuration" {
        return FailureClass::Authentication;
    }
    if error.error_type == "parse" || lower.contains("empty") {
        return FailureClass::Unknown;
    }
    if matches!(status, Some(400 | 422)) {
        return FailureClass::InvalidRequest;
    }
    FailureClass::Unknown
}

/// Seconds in a duration token like `17h14m`, `45s`, `1h30m`.
fn duration_token_secs(token: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut digits = String::new();
    for ch in token.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        let value: u64 = digits.parse().ok()?;
        digits.clear();
        total = total.saturating_add(match ch {
            'h' => value.saturating_mul(3600),
            'm' => value.saturating_mul(60),
            's' => value,
            _ => return None,
        });
    }
    // A bare number (`retry-after: 30`) is seconds.
    if !digits.is_empty() {
        total = total.saturating_add(digits.parse().ok()?);
    }
    (total > 0).then_some(total)
}

/// Seconds encoded in a provider's retry hint ("retry in 17h14m", `"retryDelay":
/// "45s"`, `retry-after: 30`). Capped at a day: a longer hint than that is not
/// actionable inside one session.
pub fn parse_retry_secs(message: &str) -> Option<u64> {
    let lower = message.to_ascii_lowercase();
    let mut best: Option<u64> = None;
    for marker in ["retry in ", "retrydelay", "retry delay", "retry-after"] {
        let Some(at) = lower.find(marker) else {
            continue;
        };
        let rest = lower[at + marker.len()..].trim_start_matches(|c: char| {
            c == '"' || c == '\'' || c == ':' || c == ' ' || c == '=' || c == '\t'
        });
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, 'h' | 'm' | 's'))
            .collect();
        let Some(secs) = duration_token_secs(&token) else {
            continue;
        };
        if best.is_none_or(|current| secs > current) {
            best = Some(secs.min(24 * 3600));
        }
    }
    best.map(|secs| secs.max(1))
}

// ---------------------------------------------------------------------------
// Health store
// ---------------------------------------------------------------------------

/// What one route (provider + model + endpoint) has done lately.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RouteHealth {
    pub failures: u32,
    /// Epoch ms; `0` = healthy.
    pub cooldown_until_ms: u64,
    pub last_class: Option<String>,
    pub last_failure_ms: u64,
    pub last_success_ms: u64,
    /// Set only after an image turn actually completed on this route.
    pub vision_verified_ms: Option<u64>,
}

impl RouteHealth {
    pub fn cooling(&self, now: u64) -> bool {
        self.cooldown_until_ms > now
    }

    pub fn remaining_ms(&self, now: u64) -> u64 {
        self.cooldown_until_ms.saturating_sub(now)
    }
}

/// Persisted route health. Keyed per provider + model + endpoint so changing
/// the model or Base URL in AI Settings starts from a clean slate instead of
/// inheriting a cooldown from a different configuration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChatHealth {
    pub routes: BTreeMap<String, RouteHealth>,
}

/// Stable tag for storage — the same lowercase names serde uses on the wire.
pub fn provider_tag(provider: &LlmProvider) -> &'static str {
    provider.id()
}

pub fn route_key(provider: &LlmProvider, model: &str, base_url: &str) -> String {
    format!(
        "{}|{}|{}",
        provider_tag(provider),
        model.trim(),
        base_url.trim_end_matches('/').to_ascii_lowercase()
    )
}

const MAX_HEALTH_ROUTES: usize = 64;

impl ChatHealth {
    pub fn entry(&self, key: &str) -> Option<&RouteHealth> {
        self.routes.get(key)
    }

    pub fn cooling(&self, key: &str, now: u64) -> Option<&RouteHealth> {
        self.routes.get(key).filter(|entry| entry.cooling(now))
    }

    /// An auth-level failure takes the whole provider out, not just the model
    /// that happened to be configured when the key went bad.
    ///
    /// Only credentials/permission classes qualify: a quota or rate-limit is
    /// per model, so its sibling models must stay selectable.
    pub fn provider_cooling(&self, provider: &LlmProvider, now: u64) -> Option<&RouteHealth> {
        let prefix = format!("{}|", provider_tag(provider));
        self.routes
            .iter()
            .find(|(key, entry)| {
                key.starts_with(&prefix)
                    && entry.cooling(now)
                    && matches!(
                        entry.last_class.as_deref(),
                        Some("authentication" | "invalid_api_key" | "permission")
                    )
            })
            .map(|(_, entry)| entry)
    }

    pub fn is_vision_verified(&self, key: &str) -> bool {
        self.routes
            .get(key)
            .and_then(|entry| entry.vision_verified_ms)
            .is_some()
    }

    pub fn apply_success(&mut self, key: &str, had_images: bool, now: u64) {
        let entry = self.routes.entry(key.to_string()).or_default();
        entry.failures = 0;
        entry.cooldown_until_ms = 0;
        entry.last_success_ms = now;
        if had_images {
            entry.vision_verified_ms = Some(now);
        }
    }

    pub fn apply_failure(
        &mut self,
        key: &str,
        class: FailureClass,
        retry_hint_secs: Option<u64>,
        now: u64,
    ) {
        let entry = self.routes.entry(key.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        entry.last_class = Some(class.id().to_string());
        entry.last_failure_ms = now;
        if let Some(base_ms) = class.default_cooldown_ms() {
            // Repeated failures on the same route back off further, but never
            // past eight times the base window.
            let repeated = u64::from(entry.failures.min(4).saturating_sub(1));
            let hint_ms = retry_hint_secs.map(|secs| secs.saturating_mul(1000));
            let mut cooldown = base_ms.saturating_mul(1 + repeated);
            if let Some(hint) = hint_ms {
                // The provider's own "retry in …" is the only trustworthy
                // number for a quota window, so it may exceed the backoff cap.
                cooldown = cooldown.max(hint);
            }
            let cap = base_ms
                .saturating_mul(8)
                .max(3_600_000)
                .max(hint_ms.unwrap_or(0));
            entry.cooldown_until_ms = now.saturating_add(cooldown.min(cap));
        } else {
            entry.cooldown_until_ms = 0;
        }
        prune(&mut self.routes);
    }

    pub fn forget(&mut self, provider: &LlmProvider, model: &str, base_url: &str) {
        self.routes.remove(&route_key(provider, model, base_url));
    }
}

fn prune(routes: &mut BTreeMap<String, RouteHealth>) {
    if routes.len() <= MAX_HEALTH_ROUTES {
        return;
    }
    let mut aged: Vec<(String, u64)> = routes
        .iter()
        .map(|(key, entry)| {
            (
                key.clone(),
                entry.last_success_ms.max(entry.last_failure_ms),
            )
        })
        .collect();
    aged.sort_by_key(|(_, at)| *at);
    for (key, _) in aged.into_iter().take(routes.len() - MAX_HEALTH_ROUTES) {
        routes.remove(&key);
    }
}

fn store_path() -> PathBuf {
    crate::config_dir().join("chat_route_health.json")
}

fn store() -> &'static Mutex<ChatHealth> {
    static STORE: OnceLock<Mutex<ChatHealth>> = OnceLock::new();
    STORE.get_or_init(|| {
        let loaded = std::fs::read_to_string(store_path())
            .ok()
            .and_then(|raw| serde_json::from_str::<ChatHealth>(&raw).ok())
            .unwrap_or_default();
        Mutex::new(loaded)
    })
}

fn persist(health: &ChatHealth) {
    let path = store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(health) {
        let _ = std::fs::write(path, json);
    }
}

/// Epoch milliseconds, saturating at 0 on a clock before 1970.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn snapshot() -> ChatHealth {
    store()
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

fn mutate<F: FnOnce(&mut ChatHealth)>(change: F) {
    if let Ok(mut guard) = store().lock() {
        change(&mut guard);
        persist(&guard);
    }
}

/// Record a completed call. `had_images` is what makes vision `Verified`.
pub fn note_success(provider: &LlmProvider, model: &str, base_url: &str, had_images: bool) {
    let key = route_key(provider, model, base_url);
    let now = now_ms();
    mutate(|health| health.apply_success(&key, had_images, now));
}

/// Classify and record a failed call.
pub fn note_error(provider: &LlmProvider, model: &str, base_url: &str, error: &ChatError) {
    let class = classify(error);
    if matches!(class, FailureClass::Cancelled) {
        return;
    }
    let key = route_key(provider, model, base_url);
    let now = now_ms();
    let hint = parse_retry_secs(&error.message);
    mutate(|health| health.apply_failure(&key, class, hint, now));
}

/// A manual "Test connection" is not routing evidence — it must not cool a
/// provider down after the user typed a key they are still editing.
pub fn forget(provider: &LlmProvider, model: &str, base_url: &str) {
    mutate(|health| health.forget(provider, model, base_url));
}

/// Record one attempt's outcome. Called from the single place each call path
/// (blocking and streaming) goes through, so evidence is written exactly once.
pub fn record_call(
    provider: &LlmProvider,
    model: &str,
    base_url: &str,
    had_images: bool,
    result: &Result<ChatResponse, ChatError>,
) {
    match result {
        Ok(_) => note_success(provider, model, base_url, had_images),
        Err(error) => note_error(provider, model, base_url, error),
    }
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/// What kind of work the turn actually is. Deliberately small and explainable:
/// the category only ever changes *requirements and emphasis*, never a
/// fabricated claim about which model is better at something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskIntent {
    #[default]
    Conversation,
    Coding,
    Debugging,
    CodeReview,
    Architecture,
    Reasoning,
    Math,
    Translation,
    Summarization,
    Research,
    Design,
    Image,
    Video,
    ThreeD,
}

impl TaskIntent {
    pub fn id(self) -> &'static str {
        match self {
            TaskIntent::Conversation => "conversation",
            TaskIntent::Coding => "coding",
            TaskIntent::Debugging => "debugging",
            TaskIntent::CodeReview => "code_review",
            TaskIntent::Architecture => "architecture",
            TaskIntent::Reasoning => "reasoning",
            TaskIntent::Math => "math",
            TaskIntent::Translation => "translation",
            TaskIntent::Summarization => "summarization",
            TaskIntent::Research => "research",
            TaskIntent::Design => "design",
            TaskIntent::Image => "image",
            TaskIntent::Video => "video",
            TaskIntent::ThreeD => "3d",
        }
    }

    /// Deep work: the strongest reasoning model is worth the extra latency.
    pub fn deep(self) -> bool {
        matches!(
            self,
            TaskIntent::Coding
                | TaskIntent::Debugging
                | TaskIntent::CodeReview
                | TaskIntent::Architecture
                | TaskIntent::Reasoning
                | TaskIntent::Math
                | TaskIntent::Research
                | TaskIntent::Design
        )
    }

    /// Quick rewriting work: the fastest free model is the better answer.
    pub fn quick(self) -> bool {
        matches!(self, TaskIntent::Translation | TaskIntent::Summarization)
    }

    pub fn needs_code(self) -> bool {
        matches!(
            self,
            TaskIntent::Coding | TaskIntent::Debugging | TaskIntent::CodeReview
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestNeeds {
    pub vision: bool,
    pub coding: bool,
    pub intent: TaskIntent,
}

/// A code fence or a project file name is a stronger signal than a stray word,
/// so the needle sets stay short and ordered rather than exhaustive.
fn intent_for_text(lower: &str, has_images: bool) -> TaskIntent {
    if has_images {
        return TaskIntent::Image;
    }
    let any = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if any(&[
        "code review",
        "review this code",
        "review my code",
        "critique this",
    ]) {
        TaskIntent::CodeReview
    } else if any(&[
        "stack trace",
        "traceback",
        "debug",
        "not working",
        "why does this fail",
        "fix this",
        "bug in",
        "typeerror",
        "exception",
    ]) {
        TaskIntent::Debugging
    } else if any(&[
        "architecture",
        "system design",
        "project structure",
        "folder structure",
    ]) {
        TaskIntent::Architecture
    } else if any(&[
        "```",
        "function",
        "class ",
        "compile",
        "refactor",
        "shader",
        "unity",
        "typescript",
        "python",
        "rust ",
        "unit test",
        "code",
    ]) {
        TaskIntent::Coding
    } else if any(&[
        "translate",
        "translation",
        "in urdu",
        "in hindi",
        "in spanish",
        "in french",
    ]) {
        TaskIntent::Translation
    } else if any(&["summarize", "summary", "tl;dr", "shorten this"]) {
        TaskIntent::Summarization
    } else if any(&[
        "solve",
        "equation",
        "derivative",
        "integral",
        "probability",
        "calculate",
        "math",
    ]) {
        TaskIntent::Math
    } else if any(&[
        "why ",
        "explain",
        "compare",
        "reason",
        "prove",
        "analyz",
        "analys",
        "trade-off",
        "tradeoff",
    ]) {
        TaskIntent::Reasoning
    } else if any(&["research", "latest", "sources", "look up", "find out"]) {
        TaskIntent::Research
    } else if any(&[
        "game design",
        "level design",
        "mechanic",
        "balance",
        "pacing",
    ]) {
        TaskIntent::Design
    } else if any(&["video", "animation", "animate"]) {
        TaskIntent::Video
    } else if any(&["3d", "glb", "fbx", "blender", "mesh"]) {
        TaskIntent::ThreeD
    } else {
        TaskIntent::Conversation
    }
}

/// What this turn actually needs: modalities, code, and the task category that
/// decides whether depth or speed is the better trade.
pub fn needs_for(request: &ChatRequest) -> RequestNeeds {
    let lower = request
        .messages
        .iter()
        .rev()
        .find(|message| matches!(message.role, crate::llm::MessageRole::User))
        .map(|message| message.content.to_ascii_lowercase())
        .unwrap_or_default();
    let intent = intent_for_text(&lower, !request.images.is_empty());
    RequestNeeds {
        vision: !request.images.is_empty(),
        coding: intent.needs_code()
            || ["code", "compile", "bug", "refactor", "shader", "error"]
                .iter()
                .any(|needle| lower.contains(needle)),
        intent,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// The model cannot accept what this request needs (e.g. an image).
    Capability,
    /// Recorded failure still cooling down.
    Cooldown,
    /// The provider itself is out (auth failure) or disabled.
    ProviderUnavailable,
    /// No usable key / Base URL for this endpoint.
    NotConfigured,
    /// A paid model kept out of automatic routing: only a pinned selection or
    /// an explicit approval may spend credit.
    PaidConsent,
}

#[derive(Clone, Debug)]
pub struct SkippedRoute {
    pub provider: LlmProvider,
    pub model: String,
    pub reason: SkipReason,
    pub detail: String,
}

/// One selectable route with the reasoning that put it here.
#[derive(Clone, Debug)]
pub struct PlannedRoute {
    pub config: LlmProviderConfig,
    pub capability: ModelCapability,
    pub key: String,
    pub is_active: bool,
    /// Why this route, in a form safe to show in diagnostics.
    pub note: String,
    /// Ranking basis (see [`score`]); recorded so a decision can be explained
    /// instead of guessed at afterwards.
    pub score: i32,
}

#[derive(Clone, Debug, Default)]
pub struct RoutePlan {
    pub routes: Vec<PlannedRoute>,
    pub skipped: Vec<SkippedRoute>,
    /// Set when the turn needed vision and no configured route can read images.
    pub vision_blocked: Option<String>,
    /// What the turn was understood to need — the same value the ranking used.
    pub needs: RequestNeeds,
}

fn human_remaining(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{}s", secs.max(1))
    }
}

fn effective_base(entry: &LlmProviderConfig) -> String {
    entry
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| entry.provider.default_base_url().to_string())
}

fn is_configured(entry: &LlmProviderConfig) -> bool {
    match entry.provider {
        LlmProvider::Local => true,
        _ => {
            entry
                .api_key
                .as_ref()
                .is_some_and(|key| !key.trim().is_empty())
                || entry
                    .base_url
                    .as_ref()
                    .is_some_and(|url| !url.trim().is_empty())
        }
    }
}

/// Other models this provider's curated catalog offers, best first, limited to
/// models that satisfy the request. Only curated cloud providers get this:
/// inventing a model id for an arbitrary endpoint would just burn a call.
fn curated_alternates(
    provider: &LlmProvider,
    configured: &str,
    needs: RequestNeeds,
    health: &ChatHealth,
    now: u64,
) -> Vec<String> {
    if matches!(provider, LlmProvider::Custom | LlmProvider::Local) {
        return Vec::new();
    }
    let base = provider.default_base_url();
    let mut ranked: Vec<(u8, String)> = provider_models(provider)
        .into_iter()
        .filter(|model| model != configured)
        .filter_map(|model| {
            let key = route_key(provider, &model, base);
            if health.cooling(&key, now).is_some() {
                return None;
            }
            let capability = capability_for(provider, &model, base, false);
            if needs.vision && !capability.vision.accepts_images() {
                return None;
            }
            Some((capability.tier, model))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().map(|(_, model)| model).collect()
}

/// Build the ordered route list for one chat turn.
///
/// Order: the configured active provider first (normal behaviour is unchanged
/// while it is healthy), then everything else by evidence: verified vision for
/// image turns, free tier before paid, capability tier, and a penalty for
/// routes that failed recently. Cooling routes are skipped until their window
/// ends. Duplicate provider+model+endpoint pairs never appear twice.
/// Test-side shorthand for the pinned-model behaviour: production always calls
/// [`plan_with`] because Smart Auto decides whether anything is pinned.
#[cfg(test)]
pub fn plan(config: &LlmConfig, request: &ChatRequest, health: &ChatHealth, now: u64) -> RoutePlan {
    plan_with(config, request, health, now, true)
}

/// [`plan`] with the pinned-model preference made explicit. `prefer_active` is
/// false under Smart Auto: nothing is pinned, so the planner's evidence ranking
/// alone decides who answers.
pub fn plan_with(
    config: &LlmConfig,
    request: &ChatRequest,
    health: &ChatHealth,
    now: u64,
    prefer_active: bool,
) -> RoutePlan {
    let needs = needs_for(request);
    let mut candidates: Vec<PlannedRoute> = Vec::new();
    let mut skipped: Vec<SkippedRoute> = Vec::new();

    let mut entries: Vec<LlmProviderConfig> = config.providers.values().cloned().collect();
    // Deterministic order before scoring, so equal scores never flap.
    entries.sort_by_key(|entry| provider_tag(&entry.provider).to_string());

    for entry in entries {
        if !entry.enabled {
            skipped.push(SkippedRoute {
                provider: entry.provider.clone(),
                model: entry.model.clone(),
                reason: SkipReason::ProviderUnavailable,
                detail: "disabled in AI Settings".into(),
            });
            continue;
        }
        if !is_configured(&entry) {
            skipped.push(SkippedRoute {
                provider: entry.provider.clone(),
                model: entry.model.clone(),
                reason: SkipReason::NotConfigured,
                detail: "no API key or Base URL configured".into(),
            });
            continue;
        }
        let base = effective_base(&entry);
        if let Some(provider_health) = health.provider_cooling(&entry.provider, now) {
            skipped.push(SkippedRoute {
                provider: entry.provider.clone(),
                model: entry.model.clone(),
                reason: SkipReason::ProviderUnavailable,
                detail: format!(
                    "{} — unavailable for {}",
                    provider_health
                        .last_class
                        .clone()
                        .unwrap_or_else(|| "provider failure".into()),
                    human_remaining(provider_health.remaining_ms(now))
                ),
            });
            continue;
        }

        let configured_key = route_key(&entry.provider, &entry.model, &base);
        let configured_cooling = health.cooling(&configured_key, now).cloned();
        let mut models: Vec<String> = Vec::new();
        if configured_cooling.is_none() {
            models.push(entry.model.clone());
        } else if let Some(cooling) = configured_cooling.as_ref() {
            skipped.push(SkippedRoute {
                provider: entry.provider.clone(),
                model: entry.model.clone(),
                reason: SkipReason::Cooldown,
                detail: format!(
                    "{} — retrying in {}",
                    cooling
                        .last_class
                        .clone()
                        .unwrap_or_else(|| "failure".into()),
                    human_remaining(cooling.remaining_ms(now))
                ),
            });
        }
        // A cooled or unusable configured model does not condemn the provider:
        // quota is model-specific, so the sibling models get a turn.
        let configured_capability = capability_for(
            &entry.provider,
            &entry.model,
            &base,
            health.is_vision_verified(&configured_key),
        );
        let wants_alternates = configured_cooling.is_some()
            || (needs.vision && !configured_capability.vision.accepts_images());
        if wants_alternates {
            models.extend(curated_alternates(
                &entry.provider,
                &entry.model,
                needs,
                health,
                now,
            ));
        }

        for model in models {
            let key = route_key(&entry.provider, &model, &base);
            if health.cooling(&key, now).is_some() {
                continue;
            }
            let capability = capability_for(
                &entry.provider,
                &model,
                &base,
                health.is_vision_verified(&key),
            );
            // The gate that stops an image from reaching a text-only model.
            if needs.vision && !capability.vision.accepts_images() {
                skipped.push(SkippedRoute {
                    provider: entry.provider.clone(),
                    model: model.clone(),
                    reason: SkipReason::Capability,
                    detail: format!(
                        "image input is {} for this model — an image is never sent here",
                        capability.vision.label()
                    ),
                });
                continue;
            }
            let mut route_config = entry.clone();
            route_config.model = model.clone();
            let is_active = entry.provider == config.active_provider
                && model
                    == config
                        .providers
                        .get(&config.active_provider)
                        .map(|active| active.model.clone())
                        .unwrap_or_default();
            // A *pinned* model is one the user selected while pinning was in
            // effect. Under Smart Auto nothing is pinned, even though the config
            // still names a last-used provider.
            let pinned = is_active && prefer_active;
            // Paid consent. A pinned model is an explicit choice — the model
            // selector makes the user confirm its price — so it may answer.
            // Anything else paid is opt-in: Smart Auto and fallback must never
            // spend credit because a free tier ran out.
            if !capability.free_tier && !pinned && !config.paid_fallback_approved {
                skipped.push(SkippedRoute {
                    provider: entry.provider.clone(),
                    model: model.clone(),
                    reason: SkipReason::PaidConsent,
                    detail: "paid model — automatic routing needs paid approval in AI Settings"
                        .into(),
                });
                continue;
            }
            let note = if capability.model == entry.model {
                if pinned {
                    if capability.free_tier {
                        format!("pinned model ({})", entry.provider.display_name())
                    } else {
                        format!(
                            "pinned paid model ({}) — chosen by the user, price confirmed",
                            entry.provider.display_name()
                        )
                    }
                } else {
                    format!("configured provider ({})", entry.provider.display_name())
                }
            } else {
                format!(
                    "alternative model on {} (configured model unavailable)",
                    capability.provider.display_name()
                )
            };
            candidates.push(PlannedRoute {
                config: route_config,
                capability,
                key,
                is_active,
                note,
                score: 0,
            });
        }
    }

    // Score, then put the active route back in front when it survived.
    let mut scored: Vec<(i32, usize, PlannedRoute)> = candidates
        .into_iter()
        .enumerate()
        .map(|(index, route)| (score(&route, needs, health, now), index, route))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut routes: Vec<PlannedRoute> = scored
        .into_iter()
        .map(|(value, _, mut route)| {
            route.score = value;
            route
        })
        .collect();
    let pinned_index = if prefer_active {
        routes.iter().position(|route| route.is_active)
    } else {
        None
    };
    if let Some(at) = pinned_index {
        let active = routes.remove(at);
        routes.insert(0, active);
    }
    routes.truncate(MAX_ROUTES);

    let vision_blocked = if needs.vision && routes.is_empty() {
        let reasons: Vec<String> = skipped
            .iter()
            .filter(|entry| {
                matches!(
                    entry.reason,
                    SkipReason::Capability | SkipReason::Cooldown | SkipReason::ProviderUnavailable
                )
            })
            .take(3)
            .map(|entry| {
                format!(
                    "{} {}: {}",
                    entry.provider.display_name(),
                    entry.model,
                    entry.detail
                )
            })
            .collect();
        Some(if reasons.is_empty() {
            "no configured provider accepts image input".to_string()
        } else {
            reasons.join("; ")
        })
    } else {
        None
    };

    RoutePlan {
        routes,
        skipped,
        vision_blocked,
        needs,
    }
}

fn score(route: &PlannedRoute, needs: RequestNeeds, health: &ChatHealth, now: u64) -> i32 {
    let mut score = 0i32;
    if needs.vision {
        score += match route.capability.vision {
            VisionSupport::Verified => 40,
            VisionSupport::Declared => 30,
            VisionSupport::Inferred => 20,
            _ => 0,
        };
    }
    if route.capability.free_tier {
        score += 6;
    }
    score += i32::from(route.capability.tier);
    // Task-aware emphasis. Only real metadata is used: the model's documented
    // capability tier and its relative speed class. A deep task values the
    // stronger model; a rewrite task values the faster one. Neither can jump
    // the health, capability or paid gates above, which are hard filters.
    if needs.intent.deep() {
        score += i32::from(route.capability.tier) / 2;
    } else if needs.intent.quick() {
        let speed = route.capability.speed.min(4);
        score += (5 - i32::from(speed)) * 2;
    }
    if let Some(entry) = health.entry(&route.key) {
        if entry.last_success_ms > 0 {
            score += 4;
        }
        if entry.failures > 0 {
            score -= entry.failures.min(5) as i32;
        }
        // A route that failed in the last minute is a poor first choice even
        // when its cooldown already lapsed.
        if entry.last_failure_ms > 0 && now.saturating_sub(entry.last_failure_ms) < 60_000 {
            score -= 5;
        }
    }
    if route.capability.local {
        // Online, a local 7B is the offline safety net, not the first pick.
        score -= 12;
    }
    score
}

// ---------------------------------------------------------------------------
// User-facing outcome text
// ---------------------------------------------------------------------------

/// The honest answer when a turn carried an image and nothing can read it. The
/// image is never sent to a text-only model and no claim of analysis is made.
pub fn vision_unavailable_error(reason: &str) -> ChatError {
    ChatError {
        message: format!(
            "I received your image, but no configured AI model can analyze images right now. {reason}. Your image is attached and preserved — send the text part of your request without the image and I'll answer it right away, or free up a vision model in AI Settings."
        ),
        provider: "none".into(),
        error_type: "vision_unavailable".into(),
    }
}

/// The honest message when planning produced no route at all. "Nothing is
/// configured" and "everything is cooling down after a failure" are different
/// problems with different fixes, so they never share one sentence.
pub fn no_route_error(plan: &RoutePlan) -> ChatError {
    let cooling: Vec<&SkippedRoute> = plan
        .skipped
        .iter()
        .filter(|entry| matches!(entry.reason, SkipReason::Cooldown))
        .collect();
    let missing_key = plan
        .skipped
        .iter()
        .filter(|entry| matches!(entry.reason, SkipReason::NotConfigured))
        .count();
    let paid: Vec<&SkippedRoute> = plan
        .skipped
        .iter()
        .filter(|entry| matches!(entry.reason, SkipReason::PaidConsent))
        .collect();
    if missing_key == 0 && (!cooling.is_empty() || !paid.is_empty()) {
        let label =
            |entry: &SkippedRoute| format!("{} · {}", entry.provider.display_name(), entry.model);
        let mut parts: Vec<String> = Vec::new();
        if !cooling.is_empty() {
            parts.push(format!(
                "cooling down after a recent failure: {}",
                cooling
                    .iter()
                    .take(2)
                    .map(|entry| format!("{} ({})", label(entry), entry.detail))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if !paid.is_empty() {
            parts.push(format!(
                "only paid models remain ({}), and they are not approved for automatic use — pick one yourself from the model selector or enable “Allow paid models in automatic routing” in AI Settings",
                paid
                    .iter()
                    .take(2)
                    .map(|entry| label(entry))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        return ChatError {
            message: format!(
                "No model can answer this request right now — {}.",
                parts.join("; ")
            ),
            provider: "none".into(),
            error_type: if cooling.is_empty() {
                "paid_not_approved".into()
            } else {
                "cooldown".into()
            },
        };
    }
    ChatError {
        message: "No usable AI model is configured. Open AI Settings and add a provider key or start the offline engine.".into(),
        provider: "none".into(),
        error_type: "configuration".into(),
    }
}

// ---------------------------------------------------------------------------
// Decision trace
// ---------------------------------------------------------------------------

/// Turns kept. A ring, not a history: the question it answers is "why did that
/// last turn go there", and it must never grow without bound.
pub const TRACE_LIMIT: usize = 12;

fn trace_path() -> std::path::PathBuf {
    crate::config_dir().join("chat_route_trace.json")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceCandidate {
    /// "Provider · model" — never an endpoint URL or a key.
    pub route: String,
    pub eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One grounded decision record: the task it understood, the routes it could
/// use with their scores, the ones it excluded with reasons, and what happened.
/// Written from the plan that actually ran — never reconstructed afterwards.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatDecisionTrace {
    pub at_ms: u64,
    pub smart_auto: bool,
    pub intent: String,
    pub vision: bool,
    pub paid_approved: bool,
    pub candidates: Vec<TraceCandidate>,
    pub chosen: Option<String>,
    pub outcome: String,
    pub detail: Option<String>,
}

fn route_label(provider: &LlmProvider, model: &str) -> String {
    format!("{} · {}", provider.display_name(), model)
}

/// Build the trace for one turn from its real plan.
pub fn decision_trace(
    plan: &RoutePlan,
    config: &LlmConfig,
    outcome: &str,
    chosen: Option<String>,
    detail: Option<String>,
) -> ChatDecisionTrace {
    let mut candidates: Vec<TraceCandidate> = plan
        .routes
        .iter()
        .map(|route| TraceCandidate {
            route: route_label(&route.capability.provider, &route.capability.model),
            eligible: true,
            score: Some(route.score),
            reason: Some(route.note.clone()),
        })
        .collect();
    for entry in plan.skipped.iter().take(8) {
        candidates.push(TraceCandidate {
            route: route_label(&entry.provider, &entry.model),
            eligible: false,
            score: None,
            reason: Some(format!("{:?}: {}", entry.reason, entry.detail)),
        });
    }
    ChatDecisionTrace {
        at_ms: now_ms(),
        smart_auto: config.smart_auto,
        intent: plan.needs.intent.id().to_string(),
        vision: plan.needs.vision,
        paid_approved: config.paid_fallback_approved,
        candidates: candidates.into_iter().take(10).collect(),
        chosen,
        outcome: outcome.to_string(),
        detail,
    }
}

/// Newest first. A missing or unreadable file is simply no decisions yet.
pub fn recent_decisions() -> Vec<ChatDecisionTrace> {
    recent_decisions_at(&trace_path())
}

pub fn recent_decisions_at(path: &std::path::Path) -> Vec<ChatDecisionTrace> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<ChatDecisionTrace>>(&raw).ok())
        .unwrap_or_default()
}

/// Persist one decision, newest first, capped at [`TRACE_LIMIT`]. One small
/// write per turn — no streaming of decision data, no unbounded history.
pub fn record_decision(trace: ChatDecisionTrace) {
    // A test turn is not a user decision: it must never land in the real store
    // (which would also show up in that user's Diagnostics panel).
    if cfg!(test) {
        return;
    }
    record_decision_at(&trace_path(), trace)
}

pub fn record_decision_at(path: &std::path::Path, trace: ChatDecisionTrace) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut all = recent_decisions_at(path);
    all.insert(0, trace);
    all.truncate(TRACE_LIMIT);
    if let Ok(json) = serde_json::to_string_pretty(&all) {
        let _ = std::fs::write(path, json);
    }
}

/// Record the outcome of a turn against the plan that produced it.
pub fn trace_turn(
    plan: &RoutePlan,
    config: &LlmConfig,
    outcome: &str,
    chosen: Option<String>,
    detail: Option<String>,
) {
    record_decision(decision_trace(plan, config, outcome, chosen, detail));
}

/// One clear explanation after every route failed. Keeps the first (active)
/// failure as the headline — that is the one the user can act on — and names
/// the alternatives briefly instead of dumping raw provider bodies.
pub fn all_failed_error(
    failures: &[(String, FailureClass, String)],
    vision_turn: bool,
) -> ChatError {
    if failures.is_empty() {
        return ChatError {
            message: "No AI model was available to answer this request.".into(),
            provider: "none".into(),
            error_type: "configuration".into(),
        };
    }
    let (first_provider, class, message) = &failures[0];
    let mut text = format!("Every suitable AI model failed. {message}");
    let others: Vec<String> = failures
        .iter()
        .skip(1)
        .take(2)
        .map(|(provider, class, _)| format!("{provider} ({})", class.summary()))
        .collect();
    if !others.is_empty() {
        text.push_str(&format!(
            " Also tried: {}. The first error is the one to fix.",
            others.join(", ")
        ));
    }
    if vision_turn {
        text.push_str(" The image was not analyzed by a text-only model.");
    } else if matches!(class, FailureClass::QuotaExhausted) {
        text.push_str(" Every other configured model is unavailable or cooling down too.");
    }
    ChatError {
        message: text,
        provider: first_provider.clone(),
        error_type: "all_routes_failed".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{ChatImage, ChatMessage, MessageRole};

    fn entry(
        provider: LlmProvider,
        model: &str,
        key: Option<&str>,
        base: Option<&str>,
    ) -> LlmProviderConfig {
        LlmProviderConfig {
            provider,
            api_key: key.map(str::to_string),
            model: model.to_string(),
            enabled: true,
            base_url: base.map(str::to_string),
        }
    }

    fn config(active: LlmProvider, entries: Vec<LlmProviderConfig>) -> LlmConfig {
        LlmConfig {
            paid_fallback_approved: false,
            smart_auto: false,
            active_provider: active,
            providers: entries
                .into_iter()
                .map(|entry| (entry.provider.clone(), entry))
                .collect(),
            auto_switch_on_quota_hit: true,
        }
    }

    fn text_request(text: &str) -> ChatRequest {
        ChatRequest {
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: text.into(),
            }],
            max_tokens: Some(900),
            temperature: Some(0.7),
            images: Vec::new(),
        }
    }

    fn image_request() -> ChatRequest {
        let mut request = text_request("Describe this image in one sentence.");
        request.images = vec![ChatImage {
            mime_type: "image/png".into(),
            data_base64: "AAAA".into(),
        }];
        request
    }

    /// The real configuration this app shipped with when chat broke: active
    /// NVIDIA NIM (text-only), Gemini key present, local coder on loopback.
    fn production_config() -> LlmConfig {
        config(
            LlmProvider::Custom,
            vec![
                entry(
                    LlmProvider::Custom,
                    "nvidia/nemotron-3-ultra-550b-a55b",
                    Some("nim-key"),
                    Some("https://integrate.api.nvidia.com/v1"),
                ),
                entry(
                    LlmProvider::Gemini,
                    "gemini-3.1-pro-preview",
                    Some("google-key"),
                    None,
                ),
                entry(
                    LlmProvider::Local,
                    "qwen2.5-coder:7b",
                    None,
                    Some("http://localhost:8080/v1"),
                ),
            ],
        )
    }

    /// "Everything is cooling down" must not masquerade as "nothing is
    /// configured": the first is retryable in seconds, the second needs a key.
    #[test]
    fn an_all_cooling_plan_reports_cooldowns_not_a_missing_configuration() {
        let plan = RoutePlan {
            routes: Vec::new(),
            skipped: vec![SkippedRoute {
                provider: LlmProvider::Gemini,
                model: "gemini-3.5-flash".into(),
                reason: SkipReason::Cooldown,
                detail: "quota_exhausted — retrying in 42s".into(),
            }],
            vision_blocked: None,
            needs: RequestNeeds::default(),
        };
        let error = no_route_error(&plan);
        assert_eq!(error.error_type, "cooldown");
        assert!(error.message.contains("cooling down"), "{}", error.message);
        assert!(error.message.contains("42s"), "{}", error.message);

        // A genuinely unconfigured install keeps the setup message.
        let empty = no_route_error(&RoutePlan::default());
        assert_eq!(empty.error_type, "configuration");
    }

    /// Smart Auto has no pinned model, so the planner's ranking decides.
    /// Pinned, the configured provider stays in front; unpinned, a healthy free
    /// provider wins — and the paid one is excluded, because nobody approved
    /// spending on it.
    #[test]
    fn smart_auto_lets_the_planner_rank_instead_of_pinning_the_active_provider() {
        let cfg = config(
            LlmProvider::OpenAI,
            vec![
                entry(LlmProvider::OpenAI, "gpt-6-astra", Some("sk-key"), None),
                entry(
                    LlmProvider::Gemini,
                    "gemini-3.5-flash",
                    Some("google-key"),
                    None,
                ),
            ],
        );
        let request = text_request("Say hello in one short sentence.");

        // Pinned: the user chose this paid model, so it leads.
        let pinned = plan_with(&cfg, &request, &ChatHealth::default(), 1_000, true);
        assert!(pinned.routes[0].is_active);
        assert_eq!(pinned.routes[0].capability.provider, LlmProvider::OpenAI);
        assert!(pinned.routes[0].note.contains("pinned paid model"));

        // Unpinned: the free provider answers and the paid route is skipped for
        // want of approval — never spent silently.
        let smart = plan_with(&cfg, &request, &ChatHealth::default(), 1_000, false);
        assert_eq!(smart.routes[0].capability.provider, LlmProvider::Gemini);
        assert!(!smart.routes[0].is_active);
        assert!(
            smart
                .routes
                .iter()
                .all(|route| route.capability.provider != LlmProvider::OpenAI),
            "an unapproved paid route must not be planned"
        );
        assert!(
            smart
                .skipped
                .iter()
                .any(|skip| skip.reason == SkipReason::PaidConsent)
        );
    }

    /// Approving paid automatic routing is what lets the paid route in.
    #[test]
    fn paid_models_enter_automatic_routing_only_with_approval() {
        let mut cfg = config(
            LlmProvider::OpenAI,
            vec![
                entry(LlmProvider::OpenAI, "gpt-6-astra", Some("sk-key"), None),
                entry(
                    LlmProvider::Gemini,
                    "gemini-3.5-flash",
                    Some("google-key"),
                    None,
                ),
            ],
        );
        cfg.paid_fallback_approved = true;
        let plan = plan_with(
            &cfg,
            &text_request("Say hello in one short sentence."),
            &ChatHealth::default(),
            1_000,
            false,
        );
        assert!(
            plan.routes
                .iter()
                .any(|route| route.capability.provider == LlmProvider::OpenAI),
            "approved paid routes are eligible again"
        );
        assert!(
            !plan
                .skipped
                .iter()
                .any(|skip| skip.reason == SkipReason::PaidConsent)
        );
    }

    /// With only paid models left and no approval, the message must say so and
    /// name the real fix instead of pretending nothing is configured.
    #[test]
    fn an_unapproved_paid_only_plan_explains_the_consent_gate() {
        let cfg = config(
            LlmProvider::OpenAI,
            vec![entry(
                LlmProvider::OpenAI,
                "gpt-6-astra",
                Some("sk-key"),
                None,
            )],
        );
        let plan = plan_with(
            &cfg,
            &text_request("Say hi"),
            &ChatHealth::default(),
            1_000,
            false,
        );
        assert!(plan.routes.is_empty());
        let error = no_route_error(&plan);
        assert_eq!(error.error_type, "paid_not_approved");
        assert!(
            error
                .message
                .contains("Allow paid models in automatic routing"),
            "{}",
            error.message
        );
    }

    /// Smart Auto with a free gateway and a stronger paid one connected: the
    /// free provider answers, the paid route is skipped for want of approval,
    /// and no paid model can appear in the plan even for deep work.
    #[test]
    fn smart_auto_stays_on_a_free_gateway_and_never_reaches_a_paid_one() {
        let cfg = config(
            LlmProvider::Groq,
            vec![
                entry(LlmProvider::Groq, "openai/gpt-oss-120b", Some("g"), None),
                entry(LlmProvider::DeepSeek, "deepseek-reasoner", Some("d"), None),
            ],
        );
        for prompt in [
            "Say hello in one short sentence.",
            "Debug this stack trace and explain the fix.",
        ] {
            let plan = plan_with(
                &cfg,
                &text_request(prompt),
                &ChatHealth::default(),
                1_000,
                false,
            );
            assert!(!plan.routes.is_empty(), "the free gateway must be planned");
            assert!(
                plan.routes
                    .iter()
                    .all(|route| route.capability.provider == LlmProvider::Groq),
                "no paid gateway may enter automatic routing without approval"
            );
            assert!(plan.routes[0].capability.free_tier);
            assert!(
                plan.skipped
                    .iter()
                    .any(|skip| skip.reason == SkipReason::PaidConsent)
            );
        }
    }

    /// The classifier names the work, and only real metadata decides what that
    /// means: depth for deep tasks, speed for rewrite tasks.
    #[test]
    fn task_intent_is_named_from_the_request_and_drives_emphasis() {
        use TaskIntent::*;
        let cases: [(&str, TaskIntent); 9] = [
            ("Fix this TypeError in my Unity script", Debugging),
            ("Please review my code for race conditions", CodeReview),
            ("```rust\nfn main() {}\n```", Coding),
            ("Summarize this article in 3 bullets", Summarization),
            ("Translate this paragraph into Urdu", Translation),
            ("Why does a token bucket allow bursts?", Reasoning),
            ("Solve this integral for x", Math),
            ("Design the game balance for a boss fight", Design),
            ("Hello, how are you?", Conversation),
        ];
        for (text, expected) in cases {
            assert_eq!(
                needs_for(&text_request(text)).intent,
                expected,
                "text: {text}"
            );
        }
        assert_eq!(needs_for(&image_request()).intent, Image);
        assert!(needs_for(&image_request()).vision);
        assert!(Debugging.deep() && !Debugging.quick());
        assert!(Summarization.quick() && !Summarization.deep());
    }

    /// Two healthy free providers: one strong-but-slower, one weak-but-fast.
    /// A deep task picks the strong model; a rewrite task picks the fast one.
    #[test]
    fn deep_and_quick_tasks_rank_the_same_candidates_differently() {
        let cfg = config(
            LlmProvider::Gemini,
            vec![
                entry(
                    LlmProvider::Gemini,
                    "gemini-3.1-pro-preview",
                    Some("k"),
                    None,
                ),
                entry(
                    LlmProvider::Custom,
                    "openai/gpt-oss-20b",
                    Some("k"),
                    Some("https://integrate.api.nvidia.com/v1"),
                ),
            ],
        );
        let deep = plan_with(
            &cfg,
            &text_request("Why does this scheduler starve low-priority tasks?"),
            &ChatHealth::default(),
            1_000,
            false,
        );
        let quick = plan_with(
            &cfg,
            &text_request("Translate this sentence into French"),
            &ChatHealth::default(),
            1_000,
            false,
        );
        assert_eq!(deep.needs.intent, TaskIntent::Reasoning);
        assert_eq!(quick.needs.intent, TaskIntent::Translation);
        assert_eq!(
            deep.routes[0].capability.model, "gemini-3.1-pro-preview",
            "deep work prefers the stronger tier"
        );
        assert_eq!(
            quick.routes[0].capability.model, "openai/gpt-oss-20b",
            "rewrite work prefers the faster model"
        );
    }

    /// The trace is built from the plan that ran and capped, never unbounded.
    #[test]
    fn the_decision_trace_records_the_real_plan_and_stays_capped() {
        let cfg = production_config();
        let plan = plan(
            &cfg,
            &text_request("Explain what a game engine is."),
            &ChatHealth::default(),
            1_000,
        );
        let trace = decision_trace(
            &plan,
            &cfg,
            "answered",
            Some("Custom (OpenAI-compatible) · nvidia/nemotron-3-ultra-550b-a55b".into()),
            None,
        );
        assert_eq!(trace.intent, plan.needs.intent.id());
        assert!(trace.chosen.is_some());
        assert!(
            trace
                .candidates
                .iter()
                .any(|candidate| candidate.eligible && candidate.score.is_some())
        );
        assert!(trace.candidates.len() <= 10);

        let dir = std::env::temp_dir().join(format!("nexora-trace-{}", std::process::id()));
        let path = dir.join("trace.json");
        let _ = std::fs::remove_file(&path);
        for index in 0..(TRACE_LIMIT + 3) {
            let mut item = trace.clone();
            item.detail = Some(format!("turn {index}"));
            record_decision_at(&path, item);
        }
        let all = recent_decisions_at(&path);
        assert_eq!(all.len(), TRACE_LIMIT, "the ring must stay bounded");
        assert_eq!(all[0].detail.as_deref(), Some("turn 14"), "newest first");
        let _ = std::fs::remove_file(&path);
    }

    fn gemini_key(model: &str) -> String {
        route_key(
            &LlmProvider::Gemini,
            model,
            LlmProvider::Gemini.default_base_url(),
        )
    }

    #[test]
    fn a_healthy_text_turn_leads_with_the_configured_active_provider() {
        let plan = plan(
            &production_config(),
            &text_request("Explain what a game engine is in simple language."),
            &ChatHealth::default(),
            1_000,
        );
        assert!(plan.vision_blocked.is_none());
        assert!(plan.routes[0].is_active);
        assert_eq!(plan.routes[0].capability.provider, LlmProvider::Custom);
        assert!(!plan.routes[0].capability.vision.accepts_images());
        assert!(
            plan.routes[0].note.starts_with("pinned model"),
            "{}",
            plan.routes[0].note
        );
    }

    #[test]
    fn an_image_turn_never_plans_a_text_only_route() {
        let plan = plan(
            &production_config(),
            &image_request(),
            &ChatHealth::default(),
            1_000,
        );
        assert!(
            plan.routes
                .iter()
                .all(|route| route.capability.vision.accepts_images()),
            "a text-only route must never be planned for an image"
        );
        assert_eq!(plan.routes.len(), 1);
        assert_eq!(plan.routes[0].capability.provider, LlmProvider::Gemini);
        assert!(plan.skipped.iter().any(|entry| {
            entry.reason == SkipReason::Capability
                && entry.provider == LlmProvider::Custom
                && entry.detail.contains("never sent")
        }));
        assert!(plan.skipped.iter().any(|entry| {
            entry.reason == SkipReason::Capability && entry.provider == LlmProvider::Local
        }));
    }

    #[test]
    fn an_exhausted_vision_provider_blocks_the_image_turn_instead_of_leaking_it() {
        let config = production_config();
        let mut health = ChatHealth::default();
        // Every Gemini model out of quota — the only vision provider is dead.
        for model in provider_models(&LlmProvider::Gemini) {
            health.apply_failure(
                &gemini_key(&model),
                FailureClass::QuotaExhausted,
                Some(17 * 3600),
                1_000,
            );
        }
        let plan = plan(&config, &image_request(), &health, 2_000);
        assert!(plan.routes.is_empty(), "nothing can read the image");
        assert!(
            plan.skipped
                .iter()
                .filter(|entry| entry.provider != LlmProvider::Gemini)
                .all(|entry| entry.reason == SkipReason::Capability),
            "the text-only endpoints are skipped for capability, not health"
        );
        let blocked = plan
            .vision_blocked
            .expect("vision must be reported blocked");
        assert!(blocked.contains("Gemini"), "{blocked}");
        assert!(blocked.contains("quota"), "{blocked}");
    }

    #[test]
    fn a_quota_hit_on_one_gemini_model_prefers_a_sibling_vision_model() {
        let config = production_config();
        let mut health = ChatHealth::default();
        health.apply_failure(
            &gemini_key("gemini-3.1-pro-preview"),
            FailureClass::QuotaExhausted,
            Some(3600),
            1_000,
        );
        let plan = plan(&config, &image_request(), &health, 2_000);
        assert!(!plan.routes.is_empty(), "a sibling model must be planned");
        assert!(plan.vision_blocked.is_none());
        assert!(
            plan.routes
                .iter()
                .all(|route| route.capability.provider == LlmProvider::Gemini),
            "only Gemini can read images in this configuration"
        );
        assert!(
            plan.routes
                .iter()
                .all(|route| route.capability.model != "gemini-3.1-pro-preview"),
            "the exhausted model must not be retried"
        );
        assert!(
            plan.routes
                .iter()
                .all(|route| route.capability.vision.accepts_images()),
            "each sibling still has to read images"
        );
    }

    #[test]
    fn a_cooling_route_is_not_selected_until_its_window_ends() {
        let config = production_config();
        let custom_key = route_key(
            &LlmProvider::Custom,
            "nvidia/nemotron-3-ultra-550b-a55b",
            "https://integrate.api.nvidia.com/v1",
        );
        let mut health = ChatHealth::default();
        health.apply_failure(&custom_key, FailureClass::QuotaExhausted, Some(600), 1_000);

        let during = plan(&config, &text_request("hello"), &health, 2_000);
        assert!(
            during
                .routes
                .iter()
                .all(|route| route.capability.provider != LlmProvider::Custom),
            "a quota-exhausted provider must not be called again during its cooldown"
        );
        assert!(!during.routes.is_empty(), "an alternative must be planned");

        // The quota cooldown is the larger of the 15-minute default and the
        // provider's 600 s hint, so it ends 900 s after the failure.
        let after = plan(
            &config,
            &text_request("hello"),
            &health,
            1_000 + 900_000 + 1,
        );
        assert_eq!(after.routes[0].capability.provider, LlmProvider::Custom);
        assert!(after.routes[0].is_active);
    }

    #[test]
    fn an_auth_failure_cools_the_whole_provider_not_only_one_model() {
        let mut health = ChatHealth::default();
        health.apply_failure(
            &gemini_key("gemini-3.5-flash"),
            FailureClass::InvalidApiKey,
            None,
            1_000,
        );
        assert!(
            health
                .provider_cooling(&LlmProvider::Gemini, 2_000)
                .is_some(),
            "a bad key disqualifies every model on that provider"
        );
        let plan = plan(&production_config(), &image_request(), &health, 2_000);
        assert!(plan.vision_blocked.is_some());
    }

    #[test]
    fn repeated_failures_back_off_further_and_stay_bounded() {
        let key = gemini_key("gemini-3.5-flash");
        let mut health = ChatHealth::default();
        health.apply_failure(&key, FailureClass::RateLimited, None, 0);
        let first = health.entry(&key).unwrap().cooldown_until_ms;
        health.apply_failure(&key, FailureClass::RateLimited, None, first);
        let second = health.entry(&key).unwrap().cooldown_until_ms - first;
        assert!(second > first, "{second} must exceed {first}");
        for _ in 0..20 {
            health.apply_failure(&key, FailureClass::RateLimited, None, 0);
        }
        let entry = health.entry(&key).unwrap();
        assert!(
            entry.cooldown_until_ms <= 3_600_000,
            "backoff is capped, never unbounded"
        );
    }

    #[test]
    fn a_provider_retry_hint_wins_over_the_default_quota_window() {
        let key = gemini_key("gemini-3.1-pro-preview");
        let mut health = ChatHealth::default();
        health.apply_failure(&key, FailureClass::QuotaExhausted, Some(17 * 3600), 0);
        assert!(
            health.entry(&key).unwrap().cooldown_until_ms >= 17 * 3600 * 1000,
            "the provider's own window is the only trustworthy quota number"
        );
    }

    #[test]
    fn planning_is_bounded_and_never_repeats_a_route() {
        let config = config(
            LlmProvider::Custom,
            vec![
                entry(
                    LlmProvider::Custom,
                    "openai/gpt-oss-20b",
                    Some("k"),
                    Some("https://integrate.api.nvidia.com/v1"),
                ),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("k"), None),
                entry(LlmProvider::OpenAI, "gpt-5.4-mini", Some("k"), None),
                entry(LlmProvider::Anthropic, "claude-haiku-5-5", Some("k"), None),
                entry(
                    LlmProvider::Local,
                    "qwen2.5-coder:7b",
                    None,
                    Some("http://localhost:8080/v1"),
                ),
            ],
        );
        let plan = plan(&config, &text_request("hello"), &ChatHealth::default(), 1);
        assert!(plan.routes.len() <= MAX_ROUTES, "{}", plan.routes.len());
        let mut keys: Vec<&str> = plan.routes.iter().map(|route| route.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(
            keys.len(),
            plan.routes.len(),
            "no route may be planned twice"
        );
    }

    #[test]
    fn an_unconfigured_or_disabled_provider_is_skipped_with_a_reason() {
        let mut disabled = entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("k"), None);
        disabled.enabled = false;
        let config = config(
            LlmProvider::Gemini,
            vec![
                disabled,
                entry(LlmProvider::OpenAI, "gpt-5", None, None),
                entry(
                    LlmProvider::Custom,
                    "openai/gpt-oss-20b",
                    Some("k"),
                    Some("https://integrate.api.nvidia.com/v1"),
                ),
            ],
        );
        let plan = plan(&config, &text_request("hello"), &ChatHealth::default(), 1);
        assert_eq!(plan.routes.len(), 1);
        assert_eq!(plan.routes[0].capability.provider, LlmProvider::Custom);
        assert!(
            plan.skipped
                .iter()
                .any(|entry| entry.reason == SkipReason::ProviderUnavailable)
        );
        assert!(
            plan.skipped
                .iter()
                .any(|entry| entry.reason == SkipReason::NotConfigured)
        );
    }

    #[test]
    fn verification_comes_only_from_a_real_image_turn() {
        let key = gemini_key("gemini-3.5-flash");
        let mut health = ChatHealth::default();
        health.apply_success(&key, false, 10);
        assert!(
            !health.is_vision_verified(&key),
            "a text turn proves nothing about vision"
        );
        assert_eq!(
            capability_for(
                &LlmProvider::Gemini,
                "gemini-3.5-flash",
                LlmProvider::Gemini.default_base_url(),
                health.is_vision_verified(&key)
            )
            .vision,
            VisionSupport::Declared
        );
        health.apply_success(&key, true, 20);
        assert_eq!(
            capability_for(
                &LlmProvider::Gemini,
                "gemini-3.5-flash",
                LlmProvider::Gemini.default_base_url(),
                health.is_vision_verified(&key)
            )
            .vision,
            VisionSupport::Verified
        );
    }

    #[test]
    fn unknown_capability_is_never_reported_as_supported() {
        let capability = capability_for(
            &LlmProvider::Custom,
            "nvidia/nemotron-3-ultra-550b-a55b",
            "https://integrate.api.nvidia.com/v1",
            false,
        );
        assert_eq!(capability.vision, VisionSupport::Unknown);
        assert!(!capability.vision.accepts_images());
        assert_eq!(
            capability_for(
                &LlmProvider::Local,
                "qwen2.5-coder:7b",
                "http://localhost:8080/v1",
                false
            )
            .vision,
            VisionSupport::Unsupported
        );
        assert_eq!(
            capability_for(
                &LlmProvider::Custom,
                "meta/llama-3.2-90b-vision-instruct",
                "https://integrate.api.nvidia.com/v1",
                false
            )
            .vision,
            VisionSupport::Declared
        );
    }

    #[test]
    fn the_classifier_recognises_every_failure_category() {
        let cases: Vec<(ChatError, FailureClass)> = vec![
            (
                ChatError {
                    message: "No API key configured for active provider".into(),
                    provider: "Gemini".into(),
                    error_type: "configuration".into(),
                },
                FailureClass::Authentication,
            ),
            (
                ChatError {
                    message: "API key rejected (401) — check the key for Gemini.".into(),
                    provider: "Gemini".into(),
                    error_type: "api".into(),
                },
                FailureClass::Authentication,
            ),
            (
                ChatError {
                    message: "API key rejected (403) — check the key for OpenAI.".into(),
                    provider: "OpenAI".into(),
                    error_type: "api".into(),
                },
                FailureClass::Permission,
            ),
            (
                ChatError {
                    message: "API error (400): Received multimodal data but multimodal processing is not enabled. Use --enable-multimodal flag to enable multimodal processing.".into(),
                    provider: "Custom".into(),
                    error_type: "api".into(),
                },
                FailureClass::UnsupportedMultimodal,
            ),
            (
                ChatError {
                    message: "model 'x' was not found on this endpoint (404) — pick a model this endpoint serves.".into(),
                    provider: "Custom".into(),
                    error_type: "api".into(),
                },
                FailureClass::ModelNotFound,
            ),
            (
                ChatError {
                    message: "API key accepted, but the free quota for gemini-3.1-pro-preview is exhausted (429, retry in 17h14m).".into(),
                    provider: "Gemini".into(),
                    error_type: "rate_limit".into(),
                },
                FailureClass::QuotaExhausted,
            ),
            (
                ChatError {
                    message: "API error (429): rate limited, slow down".into(),
                    provider: "OpenAI".into(),
                    error_type: "api".into(),
                },
                FailureClass::RateLimited,
            ),
            (
                ChatError {
                    message: "API error (503): high demand".into(),
                    provider: "Gemini".into(),
                    error_type: "rate_limit".into(),
                },
                FailureClass::ProviderOverload,
            ),
            (
                ChatError {
                    message: "Request failed: operation timed out".into(),
                    provider: "OpenAI".into(),
                    error_type: "network".into(),
                },
                FailureClass::Timeout,
            ),
            (
                ChatError {
                    message: "Request failed: error sending request for url".into(),
                    provider: "Custom".into(),
                    error_type: "network".into(),
                },
                FailureClass::Network,
            ),
            (
                ChatError {
                    message: "API error (400): invalid request: messages is required".into(),
                    provider: "OpenAI".into(),
                    error_type: "api".into(),
                },
                FailureClass::InvalidRequest,
            ),
            (
                ChatError {
                    message: "API error (400): this model's maximum context length is 8192 tokens"
                        .into(),
                    provider: "Custom".into(),
                    error_type: "api".into(),
                },
                FailureClass::ContextOverflow,
            ),
            (
                ChatError {
                    message: "tool execution failed: write_file".into(),
                    provider: "OpenAI".into(),
                    error_type: "api".into(),
                },
                FailureClass::ToolFailure,
            ),
            (
                ChatError {
                    message: "API error (400): content policy violation".into(),
                    provider: "OpenAI".into(),
                    error_type: "api".into(),
                },
                FailureClass::ContentRejected,
            ),
            (
                ChatError {
                    message: "API error (500): internal error".into(),
                    provider: "Anthropic".into(),
                    error_type: "api".into(),
                },
                FailureClass::Internal,
            ),
            (
                ChatError {
                    message: "the stream ended without any text".into(),
                    provider: "Gemini".into(),
                    error_type: "api".into(),
                },
                FailureClass::Unknown,
            ),
            (
                ChatError {
                    message: "reply cancelled".into(),
                    provider: "Gemini".into(),
                    error_type: "cancelled".into(),
                },
                FailureClass::Cancelled,
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(classify(&error), expected, "{}", error.message);
        }
    }

    #[test]
    fn only_transient_classes_may_retry_the_same_route() {
        for class in [
            FailureClass::QuotaExhausted,
            FailureClass::RateLimited,
            FailureClass::Authentication,
            FailureClass::InvalidApiKey,
            FailureClass::ModelNotFound,
            FailureClass::UnsupportedMultimodal,
            FailureClass::ContextOverflow,
            FailureClass::ContentRejected,
        ] {
            assert!(
                !class.retry_same_route(),
                "{class:?} must move on, not retry"
            );
        }
        for class in [
            FailureClass::Timeout,
            FailureClass::Network,
            FailureClass::ProviderOverload,
        ] {
            assert!(class.retry_same_route(), "{class:?} is transient");
        }
    }

    #[test]
    fn a_context_overflow_never_cools_the_model_down() {
        let key = route_key(
            &LlmProvider::OpenAI,
            "gpt-5.4",
            LlmProvider::OpenAI.default_base_url(),
        );
        let mut health = ChatHealth::default();
        health.apply_failure(&key, FailureClass::ContextOverflow, None, 1_000);
        assert!(
            health.cooling(&key, 1_001).is_none(),
            "the prompt was too long; the model is fine"
        );
    }

    #[test]
    fn retry_hints_are_parsed_from_every_shipped_shape() {
        assert_eq!(
            parse_retry_secs("retry in 17h14m"),
            Some(17 * 3600 + 14 * 60)
        );
        assert_eq!(parse_retry_secs("Please retry in 30s."), Some(30));
        assert_eq!(parse_retry_secs("\"retryDelay\": \"45s\""), Some(45));
        assert_eq!(parse_retry_secs("retry-after: 30"), Some(30));
        assert_eq!(parse_retry_secs("no hint here"), None);
        assert_eq!(parse_retry_secs("retry in 900s"), Some(900));
    }

    #[test]
    fn the_final_failure_is_one_message_that_names_what_to_fix() {
        let error = all_failed_error(
            &[
                (
                    "Gemini".into(),
                    FailureClass::QuotaExhausted,
                    "API key accepted, but the free quota for gemini-3.1-pro-preview is exhausted (429).".into(),
                ),
                (
                    "Custom".into(),
                    FailureClass::UnsupportedMultimodal,
                    "API error (400): multimodal not enabled".into(),
                ),
            ],
            true,
        );
        assert_eq!(error.error_type, "all_routes_failed");
        assert!(error.message.contains("quota"), "{}", error.message);
        assert!(
            error.message.contains("Also tried: Custom"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("not analyzed"),
            "the UI must never imply the image was seen: {}",
            error.message
        );
        assert!(
            !error.message.contains("multimodal not enabled"),
            "raw bodies stay out of the headline"
        );
    }

    #[test]
    fn the_vision_blocker_says_what_is_attached_and_what_to_do() {
        let error = vision_unavailable_error("Gemini gemini-3.1-pro-preview: quota exhausted");
        assert_eq!(error.error_type, "vision_unavailable");
        assert!(
            error.message.contains("attached and preserved"),
            "{}",
            error.message
        );
        assert!(error.message.contains("quota"), "{}", error.message);
    }

    #[test]
    fn a_coding_prompt_still_leads_with_the_active_provider() {
        let config = config(
            LlmProvider::Custom,
            vec![
                entry(
                    LlmProvider::Custom,
                    "openai/gpt-oss-20b",
                    Some("k"),
                    Some("https://integrate.api.nvidia.com/v1"),
                ),
                entry(LlmProvider::OpenAI, "gpt-5.4-mini", Some("k"), None),
            ],
        );
        let plan = plan(
            &config,
            &text_request("fix the bug in this function and compile it"),
            &ChatHealth::default(),
            1,
        );
        assert_eq!(plan.routes[0].capability.provider, LlmProvider::Custom);
        assert!(plan.routes.iter().any(|route| route.capability.tier >= 6));
    }
}
