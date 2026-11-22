//! Unified LLM client supporting multiple AI providers.
//!
//! Provides a single `chat` interface that dispatches to the configured
//! provider: three native protocols (OpenAI, Anthropic, Google Gemini), any
//! OpenAI-compatible endpoint (NVIDIA NIM, LM Studio, Ollama, vLLM, a
//! self-hosted server), and the hosted gateways and inference platforms that
//! speak that same dialect (Groq, Cerebras, OpenRouter, Mistral, DeepSeek,
//! xAI, Together, Fireworks, DeepInfra, SiliconFlow, Novita, Hyperbolic,
//! Moonshot, Zhipu, MiniMax, Qwen/DashScope, Hugging Face, Perplexity,
//! SambaNova). One adapter serves every OpenAI-compatible gateway; each only
//! supplies its endpoint and catalog. This is the app's own AI brain: no
//! external aggregator service is required.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

// ---------------------------------------------------------------------------
// Provider definitions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum LlmProvider {
    #[default]
    OpenAI,
    Anthropic,
    Gemini,
    /// Any OpenAI-compatible /chat/completions endpoint: Nvidia NIM,
    /// LM Studio, Ollama, vLLM, or a self-hosted server.
    Custom,
    /// Fully offline local runtime: Ollama / llama.cpp `llama-server` /
    /// LM Studio on this machine. No API key, no internet — the app can
    /// chat and self-code with zero cloud dependencies.
    Local,
    // --- OpenAI-compatible hosted gateways / inference platforms ---
    Groq,
    Cerebras,
    OpenRouter,
    Mistral,
    DeepSeek,
    Xai,
    Together,
    Fireworks,
    DeepInfra,
    SiliconFlow,
    Novita,
    Hyperbolic,
    Moonshot,
    Zhipu,
    Minimax,
    Qwen,
    HuggingFace,
    Perplexity,
    SambaNova,
}

impl LlmProvider {
    /// Stable lowercase id — the config key, the catalog key and the frontend
    /// id are all this one string, so they can never drift apart.
    pub fn id(&self) -> &'static str {
        match self {
            LlmProvider::OpenAI => "openai",
            LlmProvider::Anthropic => "anthropic",
            LlmProvider::Gemini => "gemini",
            LlmProvider::Custom => "custom",
            LlmProvider::Local => "local",
            LlmProvider::Groq => "groq",
            LlmProvider::Cerebras => "cerebras",
            LlmProvider::OpenRouter => "openrouter",
            LlmProvider::Mistral => "mistral",
            LlmProvider::DeepSeek => "deepseek",
            LlmProvider::Xai => "xai",
            LlmProvider::Together => "together",
            LlmProvider::Fireworks => "fireworks",
            LlmProvider::DeepInfra => "deepinfra",
            LlmProvider::SiliconFlow => "siliconflow",
            LlmProvider::Novita => "novita",
            LlmProvider::Hyperbolic => "hyperbolic",
            LlmProvider::Moonshot => "moonshot",
            LlmProvider::Zhipu => "zhipu",
            LlmProvider::Minimax => "minimax",
            LlmProvider::Qwen => "qwen",
            LlmProvider::HuggingFace => "huggingface",
            LlmProvider::Perplexity => "perplexity",
            LlmProvider::SambaNova => "sambanova",
        }
    }

    /// Does this endpoint speak the OpenAI chat-completions dialect? Every
    /// gateway below does, which is why one adapter serves them all.
    pub fn is_openai_compatible(&self) -> bool {
        matches!(self, LlmProvider::Custom | LlmProvider::Local) || self.is_hosted_gateway()
    }

    /// A hosted (non-native, non-local) OpenAI-compatible platform: it has a
    /// fixed public base URL and needs an API key.
    pub fn is_hosted_gateway(&self) -> bool {
        !matches!(
            self,
            LlmProvider::OpenAI
                | LlmProvider::Anthropic
                | LlmProvider::Gemini
                | LlmProvider::Custom
                | LlmProvider::Local
        )
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            LlmProvider::OpenAI => "OpenAI",
            LlmProvider::Anthropic => "Anthropic",
            LlmProvider::Gemini => "Google Gemini",
            LlmProvider::Custom => "Custom (OpenAI-compatible)",
            LlmProvider::Local => "Offline local model",
            LlmProvider::Groq => "Groq",
            LlmProvider::Cerebras => "Cerebras",
            LlmProvider::OpenRouter => "OpenRouter",
            LlmProvider::Mistral => "Mistral AI",
            LlmProvider::DeepSeek => "DeepSeek",
            LlmProvider::Xai => "xAI (Grok)",
            LlmProvider::Together => "Together AI",
            LlmProvider::Fireworks => "Fireworks AI",
            LlmProvider::DeepInfra => "DeepInfra",
            LlmProvider::SiliconFlow => "SiliconFlow",
            LlmProvider::Novita => "Novita AI",
            LlmProvider::Hyperbolic => "Hyperbolic",
            LlmProvider::Moonshot => "Moonshot (Kimi)",
            LlmProvider::Zhipu => "Zhipu (GLM)",
            LlmProvider::Minimax => "MiniMax",
            LlmProvider::Qwen => "Alibaba Qwen (DashScope)",
            LlmProvider::HuggingFace => "Hugging Face",
            LlmProvider::Perplexity => "Perplexity",
            LlmProvider::SambaNova => "SambaNova",
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            LlmProvider::OpenAI => "gpt-5.6-sol",
            LlmProvider::Anthropic => "claude-opus-5-5",
            LlmProvider::Gemini => "gemini-3.5-flash",
            // gpt-oss-20b responds reliably on the free tier (verified 2026-10-08);
            // some larger NIM models (deepseek-v4.1-flash, kimi-k3) hang in queue.
            LlmProvider::Custom => "openai/gpt-oss-20b",
            // 7B coding model — best quality/size balance for an offline
            // 'self coding' brain (Apache-2.0). Smaller sizes remain listed.
            LlmProvider::Local => "qwen2.5-coder:7b",
            // Fast free-tier model on Groq; every other gateway seeds its own
            // strongest documented chat model (see `provider_models`).
            LlmProvider::Groq => "openai/gpt-oss-120b",
            LlmProvider::Cerebras => "llama3.3-70b",
            LlmProvider::OpenRouter => "nvidia/nemotron-3-super-120b-a12b:free",
            LlmProvider::Mistral => "mistral-large-latest",
            LlmProvider::DeepSeek => "deepseek-chat",
            LlmProvider::Xai => "grok-4",
            LlmProvider::Together => "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            LlmProvider::Fireworks => "accounts/fireworks/models/llama-v3p3-70b-instruct",
            LlmProvider::DeepInfra => "meta-llama/Llama-3.3-70B-Instruct",
            LlmProvider::SiliconFlow => "Qwen/Qwen3-8B",
            LlmProvider::Novita => "deepseek/deepseek-v3",
            LlmProvider::Hyperbolic => "deepseek-ai/DeepSeek-V3",
            LlmProvider::Moonshot => "kimi-k2-0905-preview",
            LlmProvider::Zhipu => "glm-4.6",
            LlmProvider::Minimax => "MiniMax-M2",
            LlmProvider::Qwen => "qwen3-max",
            LlmProvider::HuggingFace => "deepseek-ai/DeepSeek-V3-0324",
            LlmProvider::Perplexity => "sonar",
            LlmProvider::SambaNova => "Meta-Llama-3.3-70B-Instruct",
        }
    }

    pub fn default_base_url(&self) -> &'static str {
        match self {
            LlmProvider::OpenAI => "https://api.openai.com/v1",
            LlmProvider::Anthropic => "https://api.anthropic.com/v1",
            LlmProvider::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            LlmProvider::Custom => "https://integrate.api.nvidia.com/v1",
            // Ollama's OpenAI-compatible endpoint. llama.cpp/LM Studio on
            // another port can be entered in AI Settings.
            LlmProvider::Local => "http://localhost:11434/v1",
            LlmProvider::Groq => "https://api.groq.com/openai/v1",
            LlmProvider::Cerebras => "https://api.cerebras.ai/v1",
            LlmProvider::OpenRouter => "https://openrouter.ai/api/v1",
            LlmProvider::Mistral => "https://api.mistral.ai/v1",
            LlmProvider::DeepSeek => "https://api.deepseek.com/v1",
            LlmProvider::Xai => "https://api.x.ai/v1",
            LlmProvider::Together => "https://api.together.xyz/v1",
            LlmProvider::Fireworks => "https://api.fireworks.ai/inference/v1",
            LlmProvider::DeepInfra => "https://api.deepinfra.com/v1/openai",
            LlmProvider::SiliconFlow => "https://api.siliconflow.cn/v1",
            LlmProvider::Novita => "https://api.novita.ai/v3/openai",
            LlmProvider::Hyperbolic => "https://api.hyperbolic.xyz/v1",
            LlmProvider::Moonshot => "https://api.moonshot.ai/v1",
            LlmProvider::Zhipu => "https://open.bigmodel.cn/api/paas/v4",
            LlmProvider::Minimax => "https://api.minimax.io/v1",
            // International DashScope endpoint (the mainland one is
            // dashscope.aliyuncs.com — set it in AI Settings if you need it).
            LlmProvider::Qwen => "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            LlmProvider::HuggingFace => "https://router.huggingface.co/v1",
            LlmProvider::Perplexity => "https://api.perplexity.ai",
            LlmProvider::SambaNova => "https://api.sambanova.ai/v1",
        }
    }

    pub fn all() -> &'static [LlmProvider] {
        &[
            LlmProvider::OpenAI,
            LlmProvider::Anthropic,
            LlmProvider::Gemini,
            LlmProvider::Custom,
            LlmProvider::Local,
            LlmProvider::Groq,
            LlmProvider::Cerebras,
            LlmProvider::OpenRouter,
            LlmProvider::Mistral,
            LlmProvider::DeepSeek,
            LlmProvider::Xai,
            LlmProvider::Together,
            LlmProvider::Fireworks,
            LlmProvider::DeepInfra,
            LlmProvider::SiliconFlow,
            LlmProvider::Novita,
            LlmProvider::Hyperbolic,
            LlmProvider::Moonshot,
            LlmProvider::Zhipu,
            LlmProvider::Minimax,
            LlmProvider::Qwen,
            LlmProvider::HuggingFace,
            LlmProvider::Perplexity,
            LlmProvider::SambaNova,
        ]
    }
}

impl std::fmt::Display for LlmProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LlmProviderConfig {
    pub provider: LlmProvider,
    /// Serialized as `apiKey` (frontend + disk); `api_key` (legacy disk) still accepted.
    #[serde(alias = "api_key")]
    pub api_key: Option<String>,
    pub model: String,
    pub enabled: bool,
    /// Base URL for the Custom provider (OpenAI-compatible), e.g.
    /// `https://integrate.api.nvidia.com/v1` or `http://localhost:1234/v1`.
    /// Serialized as `baseUrl`; `base_url` (legacy disk) still accepted.
    #[serde(alias = "base_url")]
    pub base_url: Option<String>,
}

impl Default for LlmProviderConfig {
    fn default() -> Self {
        Self {
            provider: LlmProvider::default(),
            api_key: None,
            model: LlmProvider::default().default_model().to_string(),
            enabled: false,
            base_url: None,
        }
    }
}

fn default_auto_switch_on_quota_hit() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LlmConfig {
    /// Serialized as `activeProvider`; `active_provider` (legacy disk) still accepted.
    #[serde(alias = "active_provider")]
    pub active_provider: LlmProvider,
    pub providers: HashMap<LlmProvider, LlmProviderConfig>,
    /// Auto-switch to the next best provider when the active model's limit
    /// trips (429 / quota) or it hangs. Defaults ON — also for older config
    /// files where the field is missing (`serde(default = ...)`).
    #[serde(default = "default_auto_switch_on_quota_hit")]
    pub auto_switch_on_quota_hit: bool,
    /// Smart Auto: the user did not pin a model, so NEXORA Smart Brain picks the
    /// route for every turn (capability, cost class, recorded health) instead of
    /// the configured provider staying in front. Serialized as `smartAuto`;
    /// missing on older config files means a pinned model (`false`).
    #[serde(default)]
    pub smart_auto: bool,
    /// Paid consent for *automatic* routing. A model the user pinned in the
    /// selector is always allowed (they confirmed its price); every other paid
    /// route stays out of Smart Auto and of fallback unless this is on. Default
    /// off: NEXORA must never spend credit because a free tier ran out.
    #[serde(default)]
    pub paid_fallback_approved: bool,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            active_provider: LlmProvider::default(),
            providers: HashMap::new(),
            auto_switch_on_quota_hit: true,
            smart_auto: false,
            paid_fallback_approved: false,
        }
    }
}

impl LlmConfig {
    pub fn get_active(&self) -> Option<&LlmProviderConfig> {
        self.providers.get(&self.active_provider)
    }

    pub fn get_active_base_url(&self) -> String {
        self.get_active()
            .and_then(|c| c.base_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.active_provider.default_base_url().to_string())
    }
}

// ---------------------------------------------------------------------------
// Chat types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
}

/// One image attached to the current user turn (base64, no data-URI prefix).
/// Vision-capable providers receive it alongside the text; adapters that do
/// not support images are never sent one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatImage {
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    /// Images for the last user message. Empty for text-only turns.
    #[serde(default)]
    pub images: Vec<ChatImage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub content: String,
    pub model: String,
    pub provider: String,
    pub tokens_used: Option<u32>,
    pub finish_reason: Option<String>,
    /// True when auto-switch answered on a non-active provider (quota hit).
    #[serde(default)]
    pub is_fallback: bool,
    /// Provider that was originally requested (the active one) when a
    /// fallback answered; `None` when no switch happened.
    #[serde(default)]
    pub fallback_from: Option<String>,
}

// ---------------------------------------------------------------------------
// Unified chat function
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatError {
    pub message: String,
    pub provider: String,
    pub error_type: String,
}

// ---------------------------------------------------------------------------
// Unified chat function
// ---------------------------------------------------------------------------

const MAX_LLM_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

async fn bounded_response_bytes(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|n| n > MAX_LLM_RESPONSE_BYTES as u64)
    {
        return Err("Model response exceeds the 2 MB limit".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > MAX_LLM_RESPONSE_BYTES.saturating_sub(bytes.len()) {
            return Err("Model response exceeds the 2 MB limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn bounded_response_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, String> {
    serde_json::from_slice(&bounded_response_bytes(response).await?).map_err(|e| e.to_string())
}

async fn bounded_response_error(response: reqwest::Response) -> String {
    match bounded_response_bytes(response).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).chars().take(2048).collect(),
        Err(error) => error,
    }
}

/// "Please retry in 13h31m24.547s." → "13h31m" (coarse, human).
pub fn extract_retry_delay(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find("retry in ")? + "retry in ".len();
    let token: String = lower[at..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, 'h' | 'm' | 's' | '.'))
        .collect();
    let token = token.trim_end_matches('.');
    if token.is_empty() {
        return None;
    }
    // Coarse-grained: hours+minutes read better than second-precision noise.
    if let Some(h) = token.find('h') {
        let minutes: String = token[h + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !minutes.is_empty() {
            return Some(format!("{}h{}m", &token[..h], minutes));
        }
    }
    Some(token.to_string())
}

/// Human, actionable text for a failed API call. The raw bodies are JSON
/// walls (Gemini's quota dump is ~2 KB) that made every "Test connection"
/// look like the KEY failed when the key was perfectly fine.
pub fn friendly_api_error(provider: &str, model: &str, status: u16, body: &str) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(body.trim()).ok();
    let inner = parsed.as_ref().and_then(|value| value.get("error"));
    let inner_message = inner
        .and_then(|error| error.get("message").and_then(|m| m.as_str()))
        .unwrap_or("");
    let inner_status = inner
        .and_then(|error| error.get("status").and_then(|s| s.as_str()))
        .unwrap_or("");
    let detail = if inner_message.is_empty() {
        body.trim()
    } else {
        inner_message
    };
    let lower = format!(
        "{} {}",
        detail.to_ascii_lowercase(),
        inner_status.to_ascii_lowercase()
    );

    // Quota / rate limit — the key itself is fine.
    if status == 429
        || lower.contains("quota")
        || lower.contains("resource_exhausted")
        || lower.contains("rate limit")
    {
        let retry = extract_retry_delay(detail)
            .map(|delay| format!(", retry in {delay}"))
            .unwrap_or_default();
        // The status stays in the text on purpose: transient-error
        // classification matches on it (see code_agent's rate-limit test).
        // This is the fallback TEXT: the app acts first — quota auto-pick
        // retries the provider's best free-quota model before this message
        // ever reaches the user.
        return format!(
            "API key accepted, but the free quota for {model} is exhausted ({status}{retry}). The app auto-retries on {provider}'s best free-quota model when one is available; otherwise pick another model in AI Settings or use the local setup."
        );
    }
    // Rejected credentials — this is what a bad key actually looks like.
    if status == 401
        || status == 403
        || (lower.contains("api key") && lower.contains("invalid"))
        || lower.contains("unauthorized")
    {
        return format!("API key rejected ({status}) — check the key for {provider}.");
    }
    // 404: either the route is wrong (bad Base URL) or the model is missing.
    if status == 404 {
        if lower.contains("model") && lower.contains("not found") {
            // Wording keeps "model … not found" so the installed-model
            // fallback detector still recognizes it.
            return format!(
                "model '{model}' was not found on this endpoint ({status}) — pick a model this endpoint serves."
            );
        }
        return "endpoint returned 404 — the Base URL path does not exist. For OpenRouter use https://openrouter.ai/api/v1 (no extra path); for local runtimes use the preset buttons.".to_string();
    }
    // Anything else: a short summary, never a JSON wall.
    let summary: String = detail.chars().take(200).collect();
    let summary = summary.trim();
    if summary.is_empty() {
        format!("API error ({status}).")
    } else {
        format!("API error ({status}): {summary}")
    }
}

pub(crate) fn is_loopback_endpoint(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|u| {
        u.scheme() == "http"
            && u.username().is_empty()
            && u.password().is_none()
            && matches!(
                u.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
            )
    })
}

/// One LLM invocation: wraps the raw-HTTP call below in a Respan span
/// (inert when tracing is off — see `respan`) and returns the result
/// unchanged. Every caller — agent, code agent, UI chat — is traced
/// through here.
pub async fn chat(config: &LlmConfig, request: ChatRequest) -> Result<ChatResponse, ChatError> {
    let mut span = crate::respan::LlmSpan::start("llm.chat");
    if let Some(provider) = config.get_active() {
        span.attr("llm.provider", &provider.provider.to_string());
        span.attr("llm.model_name", &provider.model);
    }
    if let Ok(input) = serde_json::to_string(&request.messages) {
        span.attr("input.value", &input);
    }
    let result = chat_quota_autopick(config, request).await;
    match &result {
        Ok(response) => {
            span.attr("llm.model_name", &response.model);
            span.attr("llm.provider", &response.provider);
            if response.is_fallback {
                span.attr("llm.is_fallback", "true");
            }
            span.end_ok(&response.content, response.tokens_used);
        }
        Err(error) => {
            span.end_err(&format!("{}: {}", error.error_type, error.message));
        }
    }
    result
}

async fn chat_inner(config: &LlmConfig, request: ChatRequest) -> Result<ChatResponse, ChatError> {
    // One attempt, one health record — whether it is the first call, a quota
    // auto-pick, or a router leg.
    let attempted = config.get_active().map(|entry| {
        (
            entry.provider.clone(),
            entry.model.clone(),
            config.get_active_base_url(),
        )
    });
    let had_images = !request.images.is_empty();
    let result = chat_inner_raw(config, request).await;
    if let Some((provider, model, base)) = attempted {
        let model = result
            .as_ref()
            .map(|response| response.model.clone())
            .unwrap_or(model);
        crate::chat_router::record_call(&provider, &model, &base, had_images, &result);
    }
    result
}

/// One raw chat invocation against the configured key/endpoint. Chat has no
/// execution probe: autonomous turns and the manual connection test share
/// this path, and the manual test clears its cooldown afterwards so it never
/// shapes later routing.
async fn chat_inner_raw(
    config: &LlmConfig,
    request: ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let provider_config = config.get_active().ok_or_else(|| ChatError {
        message: "No active LLM provider configured".into(),
        provider: "none".into(),
        error_type: "configuration".into(),
    })?;

    if !provider_config.enabled {
        return Err(ChatError {
            message: "Active LLM provider is disabled".into(),
            provider: provider_config.provider.to_string(),
            error_type: "configuration".into(),
        });
    }

    // Local provider runs without any key and without the internet.
    let api_key = if matches!(provider_config.provider, LlmProvider::Local)
        || (matches!(provider_config.provider, LlmProvider::Custom)
            && is_loopback_endpoint(&config.get_active_base_url()))
    {
        // A local endpoint may still require a user-configured token.
        provider_config.api_key.as_deref().unwrap_or("")
    } else {
        provider_config
            .api_key
            .as_ref()
            .filter(|k| !k.is_empty())
            .map(String::as_str)
            .ok_or_else(|| ChatError {
                message: "No API key configured for active provider".into(),
                provider: provider_config.provider.to_string(),
                error_type: "configuration".into(),
            })?
    };

    let model = provider_config.model.clone();

    // Hard capability gate, before any request is built. An image is never
    // handed to a model whose image support is unknown or absent — that is what
    // produced "Received multimodal data but multimodal processing is not
    // enabled" from a text-only endpoint.
    if !request.images.is_empty() {
        let capability = crate::chat_router::capability_for(
            &provider_config.provider,
            &model,
            &config.get_active_base_url(),
            false,
        );
        if !capability.vision.accepts_images() {
            return Err(ChatError {
                message: format!(
                    "{} cannot read images (vision support: {}). The image was not sent to this model.",
                    provider_config.provider.display_name(),
                    capability.vision.label()
                ),
                provider: provider_config.provider.to_string(),
                error_type: "unsupported_capability".into(),
            });
        }
    }

    match &provider_config.provider {
        LlmProvider::OpenAI => call_openai(api_key, &model, &request).await,
        LlmProvider::Anthropic => call_anthropic(api_key, &model, &request).await,
        LlmProvider::Gemini => call_gemini(api_key, &model, &request).await,
        // Local runtime never needs a key: the empty string is by design.
        LlmProvider::Local => {
            // The saved base URL can go stale (provider defaults to Ollama's
            // 11434 while the bundled engine serves on 8080, or the runtime
            // restarted on another port). Resolve a live endpoint before the
            // call: saved endpoint first, then the known loopback sweep.
            let saved = config.get_active_base_url();
            let endpoint = crate::llama_local::resolve_local_endpoint(Some(&saved))
                .await
                .ok_or_else(|| ChatError {
                    message: "Local AI runtime not reachable — open AI Settings > Offline local model and click 🚀 Set up offline AI.".into(),
                    provider: "Local".into(),
                    error_type: "network".into(),
                })?;
            call_with_installed_model_fallback(&endpoint, &model, |chosen| {
                let endpoint = endpoint.clone();
                let request = request.clone();
                async move { call_local(endpoint, &chosen, &request).await }
            })
            .await
        }
        // Custom and every hosted OpenAI-compatible gateway share one adapter:
        // same request shape, same `/chat/completions`, same streaming SSE.
        provider if provider.is_openai_compatible() => {
            let base = config.get_active_base_url();
            if is_loopback_endpoint(&base) {
                // Loopback (Ollama / LM Studio / llama.cpp): a missing model
                // is recoverable — retry with an installed one.
                call_with_installed_model_fallback(&base, &model, |chosen| {
                    let base = base.clone();
                    let request = request.clone();
                    async move { call_custom(base, api_key, &chosen, &request).await }
                })
                .await
            } else {
                call_custom(base, api_key, &model, &request).await
            }
        }
        _ => unreachable!("every provider is handled above"),
    }
}

// -----------------------------------------------------------------------
// Installed-model recovery for local runtimes
// -----------------------------------------------------------------------

/// Does this error mean "the model is not installed on the runtime"?
/// (Ollama answers 404 `not_found_error`; llama.cpp / LM Studio say
/// "model ... not found" / "no such model".)
pub fn is_model_not_found(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("not_found_error")
        || lower.contains("no such model")
        || (lower.contains("model") && lower.contains("not found"))
        || (lower.contains("model") && lower.contains("not installed"))
}

/// OpenAI-style `/models` payload → model ids, sorted.
pub fn parse_openai_model_list(json: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Models {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    let Ok(parsed) = serde_json::from_str::<Models>(json) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = parsed.data.into_iter().map(|m| m.id).collect();
    ids.sort();
    ids.dedup();
    ids
}

/// True when a discovered model id can answer a chat prompt.
///
/// An OpenAI-compatible `/models` endpoint lists everything the server hosts —
/// embeddings, rerankers, speech — and those ids are useless in the chat model
/// dropdown (picking one fails at chat time). Only the unambiguous non-chat
/// families are dropped; an unknown id stays selectable, so a genuinely new
/// chat model is never hidden by a guess.
pub fn is_chat_model(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    if id.is_empty() {
        return false;
    }
    const NON_CHAT_MARKERS: &[&str] = &[
        "embed",   // text-embedding-3-small, nv-embed-v1, nomic-embed-text
        "rerank",  // cohere/rerank-4-pro, bge-reranker
        "re-rank", // vendor spellings of the same capability
        "bge-",    // BAAI bge embedding families
        "gte-",    // Alibaba gte embeddings
        "e5-",     // intfloat multilingual-e5
    ];
    !NON_CHAT_MARKERS.iter().any(|marker| id.contains(marker))
}

#[cfg(test)]
mod chat_model_filter_tests {
    use super::is_chat_model;

    #[test]
    fn drops_embedding_and_reranker_ids() {
        for id in [
            "text-embedding-3-small",
            "nvidia/nv-embed-v1",
            "nvidia/llama-3.2-nv-embedqa-1b-v2",
            "cohere/rerank-4-pro",
            "BAAI/bge-reranker-v2-m3",
            "BAAI/bge-m3",
            "nomic-embed-text:latest",
            "Alibaba-NLP/gte-large",
            "intfloat/multilingual-e5-large",
        ] {
            assert!(!is_chat_model(id), "{id} cannot answer a chat prompt");
        }
    }

    #[test]
    fn keeps_chat_ids_and_unknown_families() {
        for id in [
            "openai/gpt-oss-20b",
            "nvidia/llama-3.3-nemotron-super-49b-v1",
            "meta-llama/llama-3.1-8b-instruct",
            "gemini-3.5-flash",
            "qwen2.5-coder:7b",
            "deepseek-ai/deepseek-v4",
            "some-future-model-v9", // unknown → never hidden by a guess
        ] {
            assert!(is_chat_model(id), "{id} must stay selectable");
        }
        assert!(!is_chat_model("   "), "a blank id is never a model");
    }
}

/// Model-list URLs to try on a local runtime, most specific first. Works for
/// endpoints with or without a trailing `/v1`.
pub fn model_list_urls(base: &str) -> Vec<String> {
    let base = base.trim_end_matches('/');
    if let Some(root) = base.strip_suffix("/v1") {
        vec![
            format!("{base}/models"),
            format!("{root}/api/tags"),
            format!("{root}/v1/models"),
        ]
    } else {
        vec![
            format!("{base}/api/tags"),
            format!("{base}/v1/models"),
            format!("{base}/models"),
        ]
    }
}

/// Installed models on a local runtime (Ollama `/api/tags` or any
/// OpenAI-compatible `/models`). Empty when unreachable.
pub(crate) async fn installed_local_models(endpoint: &str) -> Vec<String> {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    else {
        return Vec::new();
    };
    for url in model_list_urls(endpoint) {
        let Ok(resp) = client.get(&url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(text) = resp.text().await else {
            continue;
        };
        let models = if url.ends_with("/api/tags") {
            crate::autopilot::parse_ollama_tags(&text)
        } else {
            parse_openai_model_list(&text)
        };
        if !models.is_empty() {
            return models;
        }
    }
    Vec::new()
}

/// Pick the replacement for a missing model: same family first (the user's
/// `qwen2.5-coder:14b` → installed `qwen2.5-coder:7b`), then the best coding
/// model installed.
pub fn substitute_local_model(configured: &str, installed: &[String]) -> Option<String> {
    if installed.is_empty() {
        return None;
    }
    let family = configured
        .split(':')
        .next()
        .unwrap_or(configured)
        .trim()
        .to_ascii_lowercase();
    installed
        .iter()
        .find(|m| m.to_ascii_lowercase().starts_with(&family))
        .cloned()
        .or_else(|| crate::model_strategy::best_coding_model(installed))
}

/// Honest error for a missing local model: what is installed and how to get
/// the requested one — never a cloud hint for a local problem.
pub fn model_not_found_hint(model: &str, installed: &[String]) -> String {
    if installed.is_empty() {
        format!(
            "model '{model}' is not installed on the local runtime (and no installed models could be listed) — run `ollama pull {model}` in a terminal, or open AI Settings → Offline local model."
        )
    } else {
        format!(
            "model '{model}' is not installed on the local runtime. Installed: {}. Pick one in the Model dropdown / AI Settings, or run `ollama pull {model}`.",
            installed.join(", ")
        )
    }
}

/// One call to a local runtime with model-level recovery: when the saved
/// model is not installed (404), retry once with the best installed model
/// instead of failing the whole task.
async fn call_with_installed_model_fallback<F, Fut>(
    endpoint: &str,
    model: &str,
    call: F,
) -> Result<ChatResponse, ChatError>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<ChatResponse, ChatError>>,
{
    match call(model.to_string()).await {
        Err(error) if is_model_not_found(&error.message) => {
            let installed = installed_local_models(endpoint).await;
            let Some(substitute) = substitute_local_model(model, &installed) else {
                return Err(ChatError {
                    message: model_not_found_hint(model, &installed),
                    provider: error.provider,
                    error_type: error.error_type,
                });
            };
            let mut response = call(substitute.clone())
                .await
                .map_err(|retry_error| ChatError {
                    message: format!(
                        "{} (also tried installed model '{}': {})",
                        error.message, substitute, retry_error.message
                    ),
                    provider: retry_error.provider,
                    error_type: retry_error.error_type,
                })?;
            response.model = substitute;
            // The run happened on a different model than configured — flag it
            // the same way provider failover does.
            response.is_fallback = true;
            Ok(response)
        }
        other => other,
    }
}

#[cfg(test)]
mod installed_model_tests {
    use super::*;

    #[test]
    fn detects_the_model_not_found_shapes() {
        assert!(is_model_not_found(
            "Local runtime error (404 Not Found): {\"error\":{\"message\":\"model 'qwen2.5-coder:14b' not found\",\"type\":\"not_found_error\"}}"
        ));
        assert!(is_model_not_found("no such model: foo"));
        assert!(is_model_not_found("The model is not installed"));
        assert!(!is_model_not_found("Local runtime error (500): boom"));
        assert!(!is_model_not_found("connection refused"));
    }

    #[test]
    fn substitutes_the_same_model_family_first_then_the_best_coder() {
        let installed = vec![
            "phi3.5:3.8b".to_string(),
            "qwen2.5-coder:7b".to_string(),
            "qwen2.5-coder:14b-instruct".to_string(),
        ];
        assert_eq!(
            substitute_local_model("qwen2.5-coder:14b", &installed).as_deref(),
            Some("qwen2.5-coder:7b")
        );
        // No family match → the best coding model installed.
        assert_eq!(
            substitute_local_model("mistral:7b", &installed).as_deref(),
            Some("qwen2.5-coder:7b")
        );
        assert_eq!(substitute_local_model("x", &[]), None);
    }

    #[test]
    fn model_listing_parses_both_payload_shapes() {
        let openai = parse_openai_model_list(
            r#"{"object":"list","data":[{"id":"b-model"},{"id":"a-model"}]}"#,
        );
        assert_eq!(openai, vec!["a-model", "b-model"]);
        assert!(parse_openai_model_list("not json").is_empty());
        assert_eq!(
            model_list_urls("http://localhost:11434/v1"),
            vec![
                "http://localhost:11434/v1/models",
                "http://localhost:11434/api/tags",
                "http://localhost:11434/v1/models"
            ]
        );
        assert_eq!(
            model_list_urls("http://127.0.0.1:8080/")[0],
            "http://127.0.0.1:8080/api/tags"
        );
    }

    #[test]
    fn missing_model_error_is_local_and_actionable_never_a_cloud_hint() {
        let hint = model_not_found_hint("qwen2.5-coder:14b", &["qwen2.5-coder:7b".into()]);
        assert!(hint.contains("ollama pull qwen2.5-coder:14b"), "{hint}");
        assert!(hint.contains("qwen2.5-coder:7b"), "{hint}");
        assert!(!hint.contains("Gemini"), "{hint}");
        let empty = model_not_found_hint("m", &[]);
        assert!(empty.contains("ollama pull m"), "{empty}");
    }
}

/// Canonicalize any incoming config JSON into a clean [`LlmConfig`].
/// (Supersedes the former `normalize_legacy_provider` helper — legacy
/// openrouter/camelCase shaping happens here in one pass.)
///
/// Tolerates every shape seen in the wild:
/// - camelCase (`activeProvider`/`apiKey`/`baseUrl`) from the frontend, snake
///   (`active_provider`/`api_key`/`base_url`) from old disk files — **or both
///   at once**, which plain serde would reject as a duplicate field.
/// - provider entries missing `provider`/`model` (older UI bug dropped them).
/// - a provider tag that contradicts its map key (e.g. `openai` inside the
///   `gemini` slot) — the map key wins and the model is reset to that
///   provider's default.
/// - legacy `openrouter` map keys/tags, remapped to `custom`.
fn canonical_config_value(raw: serde_json::Value) -> Result<LlmConfig, String> {
    let Some(obj) = raw.as_object() else {
        return Ok(LlmConfig::default());
    };

    let mut clean = serde_json::Map::new();
    let active = obj
        .get("activeProvider")
        .or_else(|| obj.get("active_provider"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    if let Some(active) = active {
        clean.insert(
            "activeProvider".to_string(),
            serde_json::Value::String(active),
        );
    }

    if let Some(providers) = obj.get("providers").and_then(|p| p.as_object()) {
        let mut clean_providers = serde_json::Map::new();
        for (key, entry) in providers {
            // `openrouter` is a first-class provider now (it used to be an
            // alias of Custom). Its stored key, model and Base URL carry over
            // unchanged, so nothing a user configured is lost.
            let pid = key.to_string();
            let provider_enum: LlmProvider =
                serde_json::from_value(serde_json::Value::String(pid.clone()))
                    .unwrap_or(LlmProvider::Custom);
            let Some(entry_obj) = entry.as_object() else {
                continue;
            };

            let first_non_empty = |names: &[&str]| -> Option<String> {
                names
                    .iter()
                    .find_map(|name| {
                        entry_obj
                            .get(*name)
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    })
                    .filter(|s| !s.trim().is_empty())
            };
            let api_key = first_non_empty(&["apiKey", "api_key"]);
            let base_url = first_non_empty(&["baseUrl", "base_url"]);
            let model = first_non_empty(&["model"]);
            let enabled = entry_obj
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let provider_tag = entry_obj
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            // A tag that contradicts the map key means the entry was written
            // by the field-dropping bug — distrust its model as well.
            let tag_mismatch = !provider_tag.is_empty() && provider_tag != pid;

            let model = match model {
                Some(model) if !tag_mismatch => model,
                _ => provider_enum.default_model().to_string(),
            };

            let mut clean_entry = serde_json::Map::new();
            clean_entry.insert(
                "provider".to_string(),
                serde_json::Value::String(pid.clone()),
            );
            if let Some(api_key) = api_key {
                clean_entry.insert("apiKey".to_string(), serde_json::Value::String(api_key));
            }
            clean_entry.insert("model".to_string(), serde_json::Value::String(model));
            clean_entry.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
            let base_url = base_url.or_else(|| {
                if matches!(provider_enum, LlmProvider::Custom | LlmProvider::Local) {
                    Some(provider_enum.default_base_url().to_string())
                } else {
                    None
                }
            });
            if let Some(base_url) = base_url {
                clean_entry.insert("baseUrl".to_string(), serde_json::Value::String(base_url));
            }
            clean_providers.insert(pid, serde_json::Value::Object(clean_entry));
        }
        clean.insert(
            "providers".to_string(),
            serde_json::Value::Object(clean_providers),
        );
    }

    // Routing switches are part of the config too. Canonicalizing used to keep
    // only the provider slate, so every save silently reset these to their
    // defaults — Smart Auto never survived a restart (caught live, not in unit
    // tests: the file was written with `smartAuto: false` right after the picker
    // set it to true).
    for (names, key) in [
        (
            &["autoSwitchOnQuotaHit", "auto_switch_on_quota_hit"][..],
            "autoSwitchOnQuotaHit",
        ),
        (&["smartAuto", "smart_auto"][..], "smartAuto"),
        (
            &["paidFallbackApproved", "paid_fallback_approved"][..],
            "paidFallbackApproved",
        ),
    ] {
        if let Some(value) = names
            .iter()
            .find_map(|name| obj.get(*name).and_then(|v| v.as_bool()))
        {
            clean.insert(key.to_string(), serde_json::Value::Bool(value));
        }
    }

    serde_json::from_value(serde_json::Value::Object(clean)).map_err(|e| e.to_string())
}

/// Loads LLM config from disk, canonicalizing legacy/mixed spellings.
pub fn load_config(path: &std::path::Path) -> LlmConfig {
    let data = std::fs::read_to_string(path).unwrap_or_default();
    match serde_json::from_str::<serde_json::Value>(&data) {
        Ok(value) => canonical_config_value(value).unwrap_or_default(),
        Err(_) => LlmConfig::default(),
    }
}

// ---------------------------------------------------------------------------
// OpenAI-compatible provider (used by OpenAI and Custom endpoints)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct OpenAiRequest {
    model: String,
    messages: Vec<serde_json::Value>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
}

fn openai_role(role: &MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
    }
}

/// OpenAI-compatible turns. Images ride on the last user message as standard
/// `image_url` data URLs; everything else stays a plain string so local
/// runtimes that only understand text keep working unchanged.
fn openai_request_messages(request: &ChatRequest) -> Vec<serde_json::Value> {
    let last_user = request
        .messages
        .iter()
        .rposition(|message| matches!(message.role, MessageRole::User));
    request
        .messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let content = if Some(index) == last_user && !request.images.is_empty() {
                let mut parts = vec![serde_json::json!({
                    "type": "text",
                    "text": message.content,
                })];
                for image in &request.images {
                    parts.push(serde_json::json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", image.mime_type, image.data_base64),
                        },
                    }));
                }
                serde_json::Value::Array(parts)
            } else {
                serde_json::Value::String(message.content.clone())
            };
            serde_json::json!({
                "role": openai_role(&message.role),
                "content": content,
            })
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
struct OpenAiMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct OpenAiResponse {
    choices: Vec<OpenAiChoice>,
    model: String,
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiUsage {
    total_tokens: Option<u32>,
}

async fn call_openai(
    api_key: &str,
    model: &str,
    request: &ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let messages = openai_request_messages(request);

    let body = OpenAiRequest {
        model: model.to_string(),
        messages,
        max_tokens: request.max_tokens,
        temperature: request.temperature,
    };

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(180))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ChatError {
            message: format!("failed to build HTTP client: {}", e),
            provider: "network".into(),
            error_type: "network".into(),
        })?;
    let resp = client
        .post("https://api.openai.com/v1/chat/completions")
        .header("Authorization", format!("Bearer {}", api_key))
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| ChatError {
            message: format!("Request failed: {}", e),
            provider: "OpenAI".into(),
            error_type: "network".into(),
        })?;

    let status = resp.status();
    if !status.is_success() {
        let text = bounded_response_error(resp).await;
        return Err(ChatError {
            message: friendly_api_error("OpenAI", model, status.as_u16(), &text),
            provider: "OpenAI".into(),
            error_type: "api".into(),
        });
    }

    let data: OpenAiResponse = bounded_response_json(resp).await.map_err(|e| ChatError {
        message: format!("Failed to parse response: {}", e),
        provider: "OpenAI".into(),
        error_type: "parse".into(),
    })?;

    let content = data
        .choices
        .first()
        .map(|c| c.message.content.clone())
        .unwrap_or_default();

    let finish_reason = data.choices.first().and_then(|c| c.finish_reason.clone());

    Ok(ChatResponse {
        content,
        model: data.model,
        provider: "OpenAI".into(),
        tokens_used: data.usage.and_then(|u| u.total_tokens),
        finish_reason,
        is_fallback: false,
        fallback_from: None,
    })
}

// ---------------------------------------------------------------------------
// Custom OpenAI-compatible provider (Nvidia NIM, LM Studio, Ollama, vLLM, ...)
// ---------------------------------------------------------------------------

async fn call_custom(
    base_url: String,
    api_key: &str,
    model: &str,
    request: &ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let messages = openai_request_messages(request);

    let body = OpenAiRequest {
        model: model.to_string(),
        messages,
        max_tokens: request.max_tokens,
        temperature: request.temperature,
    };

    let endpoint = reqwest::Url::parse(&base_url).map_err(|_| ChatError {
        message: "Invalid custom provider URL".into(),
        provider: "Custom".into(),
        error_type: "configuration".into(),
    })?;
    if !(endpoint.scheme() == "https" || is_loopback_endpoint(&base_url))
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(ChatError { message: "Custom providers require HTTPS (HTTP only on loopback), with no URL credentials, query or fragment.".into(),
            provider: "Custom".into(), error_type: "configuration".into() });
    }
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/chat/completions");
    // Loopback runtimes (Ollama / LM Studio / local mock servers) must bypass
    // the system HTTP proxy: a configured HTTP_PROXY routes 127.0.0.1 traffic
    // off-box, so the request never reaches the local listener.
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(180))
        .connect_timeout(std::time::Duration::from_secs(30));
    if is_loopback_endpoint(&base_url) {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| ChatError {
        message: format!("failed to build HTTP client: {}", e),
        provider: "network".into(),
        error_type: "network".into(),
    })?;
    let mut req = client.post(&url).header("Content-Type", "application/json");
    if !api_key.is_empty() {
        req = req.header("Authorization", format!("Bearer {}", api_key));
    }
    let resp = req.json(&body).send().await.map_err(|e| ChatError {
        message: format!("Request failed: {}", e),
        provider: "Custom".into(),
        error_type: "network".into(),
    })?;

    let status = resp.status();
    if !status.is_success() {
        let text = bounded_response_error(resp).await;
        return Err(ChatError {
            message: friendly_api_error("the custom endpoint", model, status.as_u16(), &text),
            provider: "Custom".into(),
            error_type: "api".into(),
        });
    }

    let data: OpenAiResponse = bounded_response_json(resp).await.map_err(|e| ChatError {
        message: format!("Failed to parse response: {}", e),
        provider: "Custom".into(),
        error_type: "parse".into(),
    })?;

    let content = data
        .choices
        .first()
        .map(|c| c.message.content.clone())
        .unwrap_or_default();

    let finish_reason = data.choices.first().and_then(|c| c.finish_reason.clone());

    Ok(ChatResponse {
        content,
        model: data.model,
        provider: "Custom".into(),
        tokens_used: data.usage.and_then(|u| u.total_tokens),
        finish_reason,
        is_fallback: false,
        fallback_from: None,
    })
}

// ---------------------------------------------------------------------------
// Offline local runtime (Ollama / llama.cpp llama-server / LM Studio).
// Sends the same OpenAI-compatible payload to a localhost endpoint — no API
// key, no DNS, no internet. Kept separate from `call_custom` so its error
// messages can point at runtime setup instead of cloud keys.
// ---------------------------------------------------------------------------

async fn call_local(
    base_url: String,
    model: &str,
    request: &ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let messages = openai_request_messages(request);

    let body = OpenAiRequest {
        model: model.to_string(),
        messages,
        max_tokens: request.max_tokens,
        temperature: request.temperature,
    };

    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/chat/completions");
    // Local inference is slower than a cloud API (CPU fallback especially) —
    // long timeout, short connect timeout so a dead runtime fails fast and
    // the fallback chain can take over.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(600))
        .connect_timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| ChatError {
            message: format!("failed to build HTTP client: {}", e),
            provider: "network".into(),
            error_type: "network".into(),
        })?;
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Authorization", "Bearer local") // some clients demand one
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            let msg = e.to_string();
            ChatError {
                message: if msg.contains("timed out") || msg.contains("connect") {
                    "Local AI runtime not reachable — start Ollama (or llama-server / LM Studio) or open AI Settings > Offline local model to set it up.".into()
                } else {
                    format!("Local runtime request failed: {}", e)
                },
                provider: "Local".into(),
                error_type: "network".into(),
            }
        })?;

    let status = resp.status();
    if !status.is_success() {
        let text = bounded_response_error(resp).await;
        return Err(ChatError {
            message: format!("Local runtime error ({}): {}", status, text),
            provider: "Local".into(),
            error_type: "api".into(),
        });
    }

    let data: OpenAiResponse = bounded_response_json(resp).await.map_err(|e| ChatError {
        message: format!("Failed to parse local runtime response: {}", e),
        provider: "Local".into(),
        error_type: "parse".into(),
    })?;

    let content = data
        .choices
        .first()
        .map(|c| c.message.content.clone())
        .unwrap_or_default();

    let finish_reason = data.choices.first().and_then(|c| c.finish_reason.clone());

    Ok(ChatResponse {
        content,
        model: data.model,
        provider: "Local".into(),
        tokens_used: data.usage.and_then(|u| u.total_tokens),
        finish_reason,
        is_fallback: false,
        fallback_from: None,
    })
}

// ---------------------------------------------------------------------------
// Anthropic provider
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct AnthropicRequest {
    model: String,
    max_tokens: u32,
    system: Option<String>,
    messages: Vec<AnthropicMessage>,
    temperature: Option<f32>,
}

#[derive(Serialize, Deserialize)]
struct AnthropicMessage {
    role: String,
    content: serde_json::Value,
}

#[derive(Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicContentBlock>,
    model: String,
    usage: Option<AnthropicUsage>,
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct AnthropicContentBlock {
    text: String,
    #[serde(rename = "type")]
    block_type: String,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
}

async fn call_anthropic(
    api_key: &str,
    model: &str,
    request: &ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let (system_prompt, messages) =
        anthropic_messages_with_images(&request.messages, &request.images);

    let body = AnthropicRequest {
        model: model.to_string(),
        max_tokens: request.max_tokens.unwrap_or(4096),
        system: system_prompt,
        messages,
        temperature: request.temperature,
    };

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(180))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ChatError {
            message: format!("failed to build HTTP client: {}", e),
            provider: "network".into(),
            error_type: "network".into(),
        })?;
    let resp = client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| ChatError {
            message: format!("Request failed: {}", e),
            provider: "Anthropic".into(),
            error_type: "network".into(),
        })?;

    let status = resp.status();
    if !status.is_success() {
        let text = bounded_response_error(resp).await;
        return Err(ChatError {
            message: friendly_api_error("Anthropic", model, status.as_u16(), &text),
            provider: "Anthropic".into(),
            error_type: "api".into(),
        });
    }

    let data: AnthropicResponse = bounded_response_json(resp).await.map_err(|e| ChatError {
        message: format!("Failed to parse response: {}", e),
        provider: "Anthropic".into(),
        error_type: "parse".into(),
    })?;

    let content = data
        .content
        .iter()
        .filter(|b| b.block_type == "text")
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("");

    let tokens_used = data
        .usage
        .as_ref()
        .and_then(|u| u.input_tokens.zip(u.output_tokens))
        .map(|(i, o)| i + o);

    Ok(ChatResponse {
        content,
        model: data.model,
        provider: "Anthropic".into(),
        tokens_used,
        finish_reason: data.stop_reason,
        is_fallback: false,
        fallback_from: None,
    })
}

// ---------------------------------------------------------------------------
// Google Gemini provider
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct GeminiRequest {
    contents: Vec<GeminiContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<GeminiContent>,
    generation_config: Option<GeminiGenerationConfig>,
}

#[derive(Serialize, Deserialize)]
struct GeminiContent {
    parts: Vec<GeminiPart>,
    role: String,
}

#[derive(Serialize, Deserialize)]
struct GeminiPart {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    text: String,
    #[serde(rename = "inlineData", skip_serializing_if = "Option::is_none")]
    inline_data: Option<GeminiInlineData>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiInlineData {
    mime_type: String,
    data: String,
}

#[derive(Serialize)]
struct GeminiGenerationConfig {
    max_output_tokens: Option<u32>,
    temperature: Option<f32>,
}

#[derive(Deserialize)]
struct GeminiResponse {
    candidates: Vec<GeminiCandidate>,
    usage_metadata: Option<GeminiUsage>,
}

#[derive(Deserialize)]
struct GeminiCandidate {
    content: Option<GeminiContent>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct GeminiUsage {
    total_token_count: Option<u32>,
}

async fn call_gemini(
    api_key: &str,
    model: &str,
    request: &ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let (contents, system_instruction) = gemini_contents(&request.messages, &request.images);

    let body = GeminiRequest {
        contents,
        system_instruction,
        generation_config: Some(GeminiGenerationConfig {
            max_output_tokens: request.max_tokens,
            temperature: request.temperature,
        }),
    };

    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
        model
    );

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(180))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ChatError {
            message: format!("failed to build HTTP client: {}", e),
            provider: "network".into(),
            error_type: "network".into(),
        })?;
    // Free-tier Gemini frequently returns 429 (quota) / 503 (high demand).
    // Retry those with a short backoff instead of failing the first time.
    let mut last_error: Option<ChatError> = None;
    for attempt in 0..2u32 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1500 * u64::from(attempt))).await;
        }
        let resp = match client
            .post(&url)
            .header("x-goog-api-key", api_key)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                last_error = Some(ChatError {
                    message: format!("Request failed: {}", e),
                    provider: "Gemini".into(),
                    error_type: "network".into(),
                });
                continue;
            }
        };

        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 503 {
            let text = bounded_response_error(resp).await;
            let error = ChatError {
                message: friendly_api_error("Gemini", model, status.as_u16(), &text),
                provider: "Gemini".into(),
                error_type: "rate_limit".into(),
            };
            // An exhausted quota does not refill during this turn: return at
            // once and let the router choose another model or provider instead
            // of burning the same exhausted model three times. A 503 ("high
            // demand") is transient and worth one quick retry.
            if matches!(
                crate::chat_router::classify(&error),
                crate::chat_router::FailureClass::QuotaExhausted
            ) {
                return Err(error);
            }
            last_error = Some(error);
            continue;
        }
        if !status.is_success() {
            let text = bounded_response_error(resp).await;
            return Err(ChatError {
                message: friendly_api_error("Gemini", model, status.as_u16(), &text),
                provider: "Gemini".into(),
                error_type: "api".into(),
            });
        }

        let data: GeminiResponse = match bounded_response_json(resp).await {
            Ok(data) => data,
            Err(e) => {
                return Err(ChatError {
                    message: format!("Failed to parse response: {}", e),
                    provider: "Gemini".into(),
                    error_type: "parse".into(),
                });
            }
        };

        let content = data
            .candidates
            .first()
            .and_then(|c| c.content.as_ref())
            .and_then(|c| c.parts.first())
            .map(|p| p.text.clone())
            .unwrap_or_default();

        let finish_reason = data
            .candidates
            .first()
            .and_then(|c| c.finish_reason.clone());

        return Ok(ChatResponse {
            content,
            model: model.to_string(),
            provider: "Gemini".into(),
            tokens_used: data.usage_metadata.and_then(|u| u.total_token_count),
            finish_reason,
            is_fallback: false,
            fallback_from: None,
        });
    }

    Err(last_error.unwrap_or(ChatError {
        message: "Gemini request failed after retries".into(),
        provider: "Gemini".into(),
        error_type: "network".into(),
    }))
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tauri command wrappers matching frontend expectations
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) fn get_llm_config(state: tauri::State<'_, crate::AppState>) -> LlmConfig {
    state.llm_config.lock().unwrap().clone()
}

/// Persist config JSON, creating parent directories when missing.
fn write_config_file(path: &std::path::Path, config: &LlmConfig) -> Result<(), String> {
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create config dir: {e}"))?;
    }
    std::fs::write(path, json).map_err(|e| format!("failed to write config: {e}"))
}

#[tauri::command]
pub(crate) fn save_llm_config(
    state: tauri::State<'_, crate::AppState>,
    config: serde_json::Value,
) -> Result<LlmConfig, String> {
    // Accept any payload shape (camelCase, snake_case, or both at once) and
    // canonicalize before persisting — never fail on duplicate spellings.
    let config: LlmConfig = canonical_config_value(config)?;
    write_config_file(&state.llm_config_path, &config)?;
    *state.llm_config.lock().unwrap() = config.clone();
    Ok(config)
}

/// Chat with automatic, capability-aware recovery (direct replies).
///
/// Routes come from [`crate::chat_router::plan`]: the configured active provider
/// first while it is healthy, then the best remaining compatible route by
/// capability, cost class and recorded evidence. A route that is cooling down
/// after a classified failure is skipped instead of being hammered again, and
/// an image is never planned onto a model that does not accept images.
///
/// The trial config is rebuilt per route, so each provider's own adapter builds
/// its own request format (OpenAI messages, Anthropic blocks, Gemini contents).
pub async fn chat_with_fallback(
    config: &LlmConfig,
    request: ChatRequest,
) -> Result<ChatResponse, ChatError> {
    let health = crate::chat_router::snapshot();
    chat_chain_with(
        config,
        request,
        &health,
        crate::chat_router::now_ms(),
        |trial, req| async move { chat(&trial, req).await },
    )
    .await
}

/// The recovery loop with the call injected, so tests can script failures and
/// assert recovery without a live provider — the production path is this exact
/// function with [`chat`] as `run`.
pub async fn chat_chain_with<F, Fut>(
    config: &LlmConfig,
    request: ChatRequest,
    health: &crate::chat_router::ChatHealth,
    now: u64,
    run: F,
) -> Result<ChatResponse, ChatError>
where
    F: Fn(LlmConfig, ChatRequest) -> Fut,
    Fut: std::future::Future<Output = Result<ChatResponse, ChatError>>,
{
    use crate::chat_router::{
        FailureClass, all_failed_error, classify, plan_with, vision_unavailable_error,
    };
    // `no_route_error` is called through the module path below.

    let vision_turn = !request.images.is_empty();
    let plan = plan_with(config, &request, health, now, !config.smart_auto);
    if plan.routes.is_empty() {
        let error = match plan.vision_blocked.as_deref() {
            Some(reason) => vision_unavailable_error(reason),
            None => crate::chat_router::no_route_error(&plan),
        };
        crate::chat_router::trace_turn(
            &plan,
            config,
            "no_route",
            None,
            Some(error.message.clone()),
        );
        return Err(error);
    }

    let active_id = config.active_provider.clone();
    let mut failures: Vec<(String, FailureClass, String)> = Vec::new();
    for route in &plan.routes {
        let trial = LlmConfig {
            // The gate already ran on the real plan; carry the decision so a
            // single-route trial config never re-litigates it.
            paid_fallback_approved: config.paid_fallback_approved,
            active_provider: route.config.provider.clone(),
            providers: {
                let mut map = HashMap::new();
                map.insert(route.config.provider.clone(), route.config.clone());
                map
            },
            auto_switch_on_quota_hit: config.auto_switch_on_quota_hit,
            smart_auto: config.smart_auto,
        };
        match run(trial, request.clone()).await {
            // An empty reply is not an answer: treat it as a failed route so a
            // working model gets the turn instead of an empty bubble.
            Ok(response) if response.content.trim().is_empty() => {
                let error = ChatError {
                    message: "The model returned an empty reply.".into(),
                    provider: route.config.provider.to_string(),
                    error_type: "empty_response".into(),
                };
                failures.push((
                    error.provider.clone(),
                    classify(&error),
                    error.message.clone(),
                ));
            }
            Ok(mut response) => {
                if !route.is_active {
                    response.is_fallback = true;
                    response.fallback_from = Some(active_id.to_string());
                }
                crate::chat_router::trace_turn(
                    &plan,
                    config,
                    "answered",
                    Some(format!(
                        "{} · {}",
                        route.capability.provider.display_name(),
                        response.model
                    )),
                    None,
                );
                return Ok(response);
            }
            Err(error) => {
                let class = classify(&error);
                if matches!(class, FailureClass::Cancelled) {
                    return Err(error);
                }
                tracing::warn!(
                    "chat_chain route failed: provider={provider} model={model} class={class:?}",
                    provider = error.provider,
                    model = route.config.model,
                    class = class,
                );
                failures.push((error.provider.clone(), class, error.message.clone()));
            }
        }
    }

    let error = all_failed_error(&failures, vision_turn);
    crate::chat_router::trace_turn(&plan, config, "failed", None, Some(error.message.clone()));
    Err(error)
}

/// Recovery-path tests. `chat_chain_with` is the production loop; only the
/// provider call is scripted here, so routing, classification, request
/// preservation and the retry budget are all the real code.
#[cfg(test)]
mod chat_chain_tests {
    use super::*;
    use crate::chat_router::{ChatHealth, MAX_ROUTES};
    use std::pin::Pin;
    use std::sync::Mutex;

    type Script = Arc<Mutex<Vec<Result<ChatResponse, ChatError>>>>;
    type Seen = Arc<Mutex<Vec<(String, String, usize)>>>;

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

    fn custom_entry() -> LlmProviderConfig {
        entry(
            LlmProvider::Custom,
            "nvidia/nemotron-3-ultra-550b-a55b",
            Some("nim"),
            Some("https://integrate.api.nvidia.com/v1"),
        )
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
            data_base64: "QUJD".into(),
        }];
        request
    }

    fn ok(provider: &str, model: &str, content: &str) -> ChatResponse {
        ChatResponse {
            content: content.into(),
            model: model.into(),
            provider: provider.into(),
            tokens_used: None,
            finish_reason: Some("stop".into()),
            is_fallback: false,
            fallback_from: None,
        }
    }

    fn fail(provider: &str, message: &str, error_type: &str) -> ChatError {
        ChatError {
            message: message.into(),
            provider: provider.into(),
            error_type: error_type.into(),
        }
    }

    #[allow(clippy::type_complexity)]
    fn executor(
        script: Script,
        seen: Seen,
    ) -> impl Fn(
        LlmConfig,
        ChatRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ChatResponse, ChatError>>>> {
        move |trial, request| {
            let script = script.clone();
            let seen = seen.clone();
            Box::pin(async move {
                let model = trial
                    .get_active()
                    .map(|entry| entry.model.clone())
                    .unwrap_or_default();
                seen.lock().unwrap().push((
                    trial.active_provider.to_string(),
                    model,
                    request.images.len(),
                ));
                script
                    .lock()
                    .unwrap()
                    .pop()
                    .expect("the router planned more routes than the script allowed")
            })
        }
    }

    fn health_with_quota_cooldown(provider: LlmProvider, model: &str, base: &str) -> ChatHealth {
        let mut health = ChatHealth::default();
        health.apply_failure(
            &crate::chat_router::route_key(&provider, model, base),
            crate::chat_router::FailureClass::QuotaExhausted,
            Some(3600),
            1_000,
        );
        health
    }

    #[tokio::test]
    async fn a_healthy_first_choice_answers_without_a_fallback_badge() {
        let config = config(LlmProvider::Custom, vec![custom_entry()]);
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![Ok(ok(
            "Custom",
            "nvidia/nemotron",
            "An engine.",
        ))]));
        let result = chat_chain_with(
            &config,
            text_request("Explain what a game engine is."),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect("a healthy provider answers");
        assert_eq!(result.content, "An engine.");
        assert!(!result.is_fallback, "no unnecessary fallback");
        assert!(result.fallback_from.is_none());
        assert_eq!(seen.lock().unwrap().len(), 1, "exactly one call");
    }

    #[tokio::test]
    async fn an_exhausted_quota_recovers_on_the_next_compatible_route() {
        let config = config(
            LlmProvider::Custom,
            vec![
                custom_entry(),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
            ],
        );
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![
            Ok(ok("Gemini", "gemini-3.5-flash", "Recovered answer.")),
            Err(fail(
                "Custom",
                "API key accepted, but the free quota for nvidia/nemotron is exhausted (429, retry in 17h14m).",
                "rate_limit",
            )),
        ]));
        let result = chat_chain_with(
            &config,
            text_request("hello"),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect("the alternative answers");
        assert_eq!(result.content, "Recovered answer.");
        assert_eq!(result.provider, "Gemini");
        assert!(result.is_fallback);
        assert_eq!(
            result.fallback_from.as_deref(),
            Some("Custom (OpenAI-compatible)")
        );
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0].0, "Custom (OpenAI-compatible)",
            "the active provider gets the first try"
        );
        assert_eq!(calls[1].0, "Google Gemini");
    }

    #[tokio::test]
    async fn an_image_survives_the_switch_to_another_vision_provider() {
        // The paid fallback leg is only eligible because the user approved
        // paid use in automatic routing; without that it is skipped.
        let mut config = config(
            LlmProvider::Gemini,
            vec![
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
                entry(LlmProvider::OpenAI, "gpt-5", Some("o"), None),
            ],
        );
        config.paid_fallback_approved = true;
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![
            Ok(ok("OpenAI", "gpt-5", "A red square.")),
            Err(fail(
                "Gemini",
                "API key accepted, but the free quota for gemini-3.5-flash is exhausted (429).",
                "rate_limit",
            )),
        ]));
        let result = chat_chain_with(
            &config,
            image_request(),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect("the second vision provider answers");
        assert_eq!(result.content, "A red square.");
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert!(
            calls.iter().all(|(_, _, images)| *images == 1),
            "the attachment must reach every leg, not be dropped on retry"
        );
    }

    #[tokio::test]
    async fn an_image_turn_never_calls_a_text_only_endpoint() {
        let config = config(LlmProvider::Custom, vec![custom_entry()]);
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![Ok(ok("Custom", "x", "impossible"))]));
        let error = chat_chain_with(
            &config,
            image_request(),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect_err("no vision route exists");
        assert_eq!(error.error_type, "vision_unavailable");
        assert!(
            error.message.contains("attached and preserved"),
            "{}",
            error.message
        );
        assert!(seen.lock().unwrap().is_empty(), "the image was never sent");
    }

    #[tokio::test]
    async fn a_multimodal_rejection_moves_to_the_next_vision_route() {
        let mut config = config(
            LlmProvider::Gemini,
            vec![
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
                entry(LlmProvider::OpenAI, "gpt-5", Some("o"), None),
            ],
        );
        config.paid_fallback_approved = true;
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![
            Ok(ok("OpenAI", "gpt-5", "A cat on a mat.")),
            Err(fail(
                "Gemini",
                "API error (400): Received multimodal data but multimodal processing is not enabled.",
                "api",
            )),
        ]));
        let result = chat_chain_with(
            &config,
            image_request(),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect("the compatible route answers");
        assert_eq!(result.content, "A cat on a mat.");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    /// Without approval, a paid model is not even attempted: the failure is
    /// reported, not paid for.
    #[tokio::test]
    async fn an_unapproved_paid_route_is_never_called_automatically() {
        let config = config(
            LlmProvider::Gemini,
            vec![
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
                entry(LlmProvider::OpenAI, "gpt-5", Some("o"), None),
            ],
        );
        assert!(!config.paid_fallback_approved);
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![Err(fail(
            "Gemini",
            "API key accepted, but the free quota for gemini-3.5-flash is exhausted (429).",
            "rate_limit",
        ))]));
        let error = chat_chain_with(
            &config,
            text_request("Say hi"),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect_err("no approved route remains");
        assert_eq!(error.error_type, "all_routes_failed");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "the paid provider must not be called without approval"
        );
    }

    #[tokio::test]
    async fn a_cooling_route_is_not_retried_on_the_next_turn() {
        let config = config(
            LlmProvider::Custom,
            vec![
                custom_entry(),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
            ],
        );
        let health = health_with_quota_cooldown(
            LlmProvider::Custom,
            "nvidia/nemotron-3-ultra-550b-a55b",
            "https://integrate.api.nvidia.com/v1",
        );
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![Ok(ok("Gemini", "gemini-3.5-flash", "ok"))]));
        chat_chain_with(
            &config,
            text_request("hello again"),
            &health,
            2_000,
            executor(script, seen.clone()),
        )
        .await
        .expect("the healthy route answers");
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "Google Gemini");
    }

    #[tokio::test]
    async fn an_empty_reply_falls_through_to_a_working_model() {
        let config = config(
            LlmProvider::Custom,
            vec![
                custom_entry(),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
            ],
        );
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![
            Ok(ok("Gemini", "gemini-3.5-flash", "A real answer.")),
            Ok(ok("Custom", "nvidia/nemotron", "   ")),
        ]));
        let result = chat_chain_with(
            &config,
            text_request("hello"),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect("the second model answers");
        assert_eq!(result.content, "A real answer.");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn every_route_failing_yields_one_honest_error() {
        let config = config(
            LlmProvider::Custom,
            vec![
                custom_entry(),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
            ],
        );
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![
            Err(fail("Gemini", "API error (503): high demand", "rate_limit")),
            Err(fail(
                "Custom",
                "API key accepted, but the free quota is exhausted (429).",
                "rate_limit",
            )),
        ]));
        let error = chat_chain_with(
            &config,
            text_request("hello"),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await
        .expect_err("nothing answered");
        assert_eq!(error.error_type, "all_routes_failed");
        assert!(error.message.contains("quota"), "{}", error.message);
        assert!(
            error.message.contains("Also tried: Gemini"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("the provider is overloaded"),
            "the second failure is summarised, not dumped: {}",
            error.message
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_retry_budget_is_finite() {
        let config = config(
            LlmProvider::Custom,
            vec![
                custom_entry(),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
                entry(LlmProvider::OpenAI, "gpt-5", Some("o"), None),
                entry(LlmProvider::Anthropic, "claude-haiku-5-5", Some("a"), None),
                entry(
                    LlmProvider::Local,
                    "qwen2.5-coder:7b",
                    None,
                    Some("http://localhost:8080/v1"),
                ),
            ],
        );
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(
            (0..8)
                .map(|_| {
                    Err(fail(
                        "x",
                        "Request failed: error sending request",
                        "network",
                    ))
                })
                .collect(),
        ));
        let _ = chat_chain_with(
            &config,
            text_request("hello"),
            &ChatHealth::default(),
            1_000,
            executor(script, seen.clone()),
        )
        .await;
        let calls = seen.lock().unwrap().len();
        assert!(
            calls <= MAX_ROUTES,
            "the budget must be finite, got {calls}"
        );
        assert!(calls >= 1);
    }

    #[tokio::test]
    async fn the_user_prompt_and_history_reach_every_recovered_attempt() {
        let config = config(
            LlmProvider::Custom,
            vec![
                custom_entry(),
                entry(LlmProvider::Gemini, "gemini-3.5-flash", Some("g"), None),
            ],
        );
        let health = ChatHealth::default();
        let mut request = text_request("the original prompt");
        request.messages.insert(
            0,
            ChatMessage {
                role: MessageRole::Assistant,
                content: "earlier answer".into(),
            },
        );
        let expected = request.messages.len();
        let seen_messages: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(Mutex::new(vec![
            Ok(ok("Gemini", "gemini-3.5-flash", "answer")),
            Err(fail("Custom", "API error (400): invalid request", "api")),
        ]));
        let capture = seen_messages.clone();
        let result = chat_chain_with(&config, request, &health, 1_000, |trial, req| {
            let script = script.clone();
            let capture = capture.clone();
            async move {
                capture.lock().unwrap().push(req.messages.len());
                let _ = trial;
                script.lock().unwrap().pop().unwrap()
            }
        })
        .await
        .expect("recovered");
        assert_eq!(result.content, "answer");
        let lengths = seen_messages.lock().unwrap().clone();
        assert_eq!(
            lengths,
            vec![expected, expected],
            "history survives retries"
        );
    }
}

// ---------------------------------------------------------------------------
// Streaming replies
// ---------------------------------------------------------------------------

/// One message of a streamed reply, sent to the composer over a Tauri channel.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ChatStreamEvent {
    Delta {
        text: String,
    },
    Done {
        content: String,
        provider: String,
        model: String,
        // `rename_all` on an enum renames the variants, not their fields —
        // without these the composer read `undefined` and silently dropped the
        // "another model answered" badge.
        #[serde(rename = "isFallback")]
        is_fallback: bool,
        #[serde(rename = "fallbackFrom")]
        fallback_from: Option<String>,
        /// Smart Auto answered: name the model the planner chose.
        #[serde(rename = "smartAuto")]
        smart_auto: bool,
    },
    /// A route failed and the next compatible one is being tried. The UI may
    /// show this, but it is never the final answer.
    Recovering {
        from: String,
        to: String,
        model: String,
        reason: String,
    },
    Error {
        message: String,
        provider: String,
        #[serde(rename = "errorType")]
        error_type: String,
    },
}

#[cfg(test)]
mod config_canonicalization_tests {
    use super::*;

    /// Smart Auto and the quota switch are user settings, not disposable
    /// fields: canonicalizing (every save goes through it) must carry them.
    #[test]
    fn canonical_config_keeps_the_router_switches() {
        let raw = serde_json::json!({
            "activeProvider": "gemini",
            "smartAuto": true,
            "autoSwitchOnQuotaHit": false,
            "providers": {
                "gemini": { "provider": "gemini", "apiKey": "k", "model": "gemini-3.5-flash", "enabled": true }
            }
        });
        let config = canonical_config_value(raw).unwrap();
        assert!(config.smart_auto, "Smart Auto must survive a save");
        assert!(
            !config.auto_switch_on_quota_hit,
            "an explicit quota switch must not flip back on"
        );

        // Legacy snake_case payloads are accepted too (older builds wrote them).
        let legacy = serde_json::json!({
            "active_provider": "gemini",
            "smart_auto": true,
            "providers": {}
        });
        assert!(canonical_config_value(legacy).unwrap().smart_auto);
    }
}

#[cfg(test)]
mod chat_stream_event_tests {
    use super::*;

    /// The composer reads `isFallback`/`fallbackFrom`; the wire names are part
    /// of the frontend contract, so they are asserted directly.
    #[test]
    fn stream_event_fields_keep_the_camel_case_names_the_composer_reads() {
        let done = ChatStreamEvent::Done {
            smart_auto: false,
            content: "answer".into(),
            provider: "Custom (OpenAI-compatible)".into(),
            model: "nvidia/nemotron".into(),
            is_fallback: true,
            fallback_from: Some("Google Gemini".into()),
        };
        let json = serde_json::to_value(&done).unwrap();
        assert_eq!(json["type"], "done");
        assert_eq!(json["content"], "answer");
        assert_eq!(json["isFallback"], true);
        assert_eq!(json["fallbackFrom"], "Google Gemini");

        let recovering = ChatStreamEvent::Recovering {
            from: "Google Gemini".into(),
            to: "Custom (OpenAI-compatible)".into(),
            model: "nvidia/nemotron".into(),
            reason: "the free quota is exhausted".into(),
        };
        let json = serde_json::to_value(&recovering).unwrap();
        assert_eq!(json["type"], "recovering");
        assert_eq!(json["reason"], "the free quota is exhausted");

        let error = ChatStreamEvent::Error {
            message: "x".into(),
            provider: "Gemini".into(),
            error_type: "vision_unavailable".into(),
        };
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["errorType"], "vision_unavailable");
    }
}

/// Text carried by one SSE `data:` frame. Each provider names the same thing
/// differently, and every other provider here speaks the OpenAI shape.
pub fn sse_delta(provider: &LlmProvider, data: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(data).ok()?;
    let text = match provider {
        LlmProvider::Anthropic => value.pointer("/delta/text").and_then(|v| v.as_str())?,
        LlmProvider::Gemini => value
            .pointer("/candidates/0/content/parts/0/text")
            .and_then(|v| v.as_str())?,
        _ => value
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())?,
    };
    (!text.is_empty()).then(|| text.to_string())
}

struct StreamRoute {
    provider: LlmProvider,
    key: String,
    model: String,
    base: String,
}

/// The same validation `chat_inner` applies, so streaming cannot bypass a
/// disabled provider or a missing key.
fn stream_route(config: &LlmConfig) -> Result<StreamRoute, ChatError> {
    let provider_config = config.get_active().ok_or_else(|| ChatError {
        message: "No active LLM provider configured".into(),
        provider: "none".into(),
        error_type: "configuration".into(),
    })?;
    if !provider_config.enabled {
        return Err(ChatError {
            message: "Active LLM provider is disabled".into(),
            provider: provider_config.provider.to_string(),
            error_type: "configuration".into(),
        });
    }
    let local = matches!(provider_config.provider, LlmProvider::Local)
        || (matches!(provider_config.provider, LlmProvider::Custom)
            && is_loopback_endpoint(&config.get_active_base_url()));
    let key = if local {
        provider_config.api_key.clone().unwrap_or_default()
    } else {
        provider_config
            .api_key
            .clone()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| ChatError {
                message: "No API key configured for active provider".into(),
                provider: provider_config.provider.to_string(),
                error_type: "configuration".into(),
            })?
    };
    Ok(StreamRoute {
        provider: provider_config.provider.clone(),
        key,
        model: provider_config.model.clone(),
        base: config.get_active_base_url(),
    })
}

/// Stream one provider's reply, calling `on_delta` as text arrives.
///
/// Errors before any text let the caller fall back to the blocking path (the
/// server may not support SSE — some local runtimes ignore `stream: true`);
/// `emitted` reports whether text was already shown, so a mid-stream failure
/// keeps what the user can see instead of pretending nothing happened.
/// Streams that a `cancel_llm_run` call can stop, keyed by the run id the
/// frontend generated for the turn.
fn active_streams() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static STREAMS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Abort a reply that is still streaming. The next chunk read sees the flag and
/// drops the HTTP response, so the provider stops generating instead of the UI
/// merely ignoring it.
#[tauri::command]
pub fn cancel_llm_run(run_id: String) {
    if let Some(flag) = active_streams()
        .lock()
        .ok()
        .and_then(|runs| runs.get(&run_id).cloned())
    {
        flag.store(true, Ordering::Relaxed);
    }
}

pub async fn chat_stream<F>(
    config: &LlmConfig,
    request: ChatRequest,
    on_delta: &mut F,
    emitted: &mut bool,
    cancel: Option<&AtomicBool>,
) -> Result<ChatResponse, ChatError>
where
    F: FnMut(&str),
{
    // Recorded once, here, so the routing health table learns from every
    // streamed attempt without the chain loop counting it twice.
    let attempted = config.get_active().map(|entry| {
        (
            entry.provider.clone(),
            entry.model.clone(),
            config.get_active_base_url(),
        )
    });
    let had_images = !request.images.is_empty();
    let result = chat_stream_raw(config, request, on_delta, emitted, cancel).await;
    if let Some((provider, model, base)) = attempted {
        let model = result
            .as_ref()
            .map(|response| response.model.clone())
            .unwrap_or(model);
        crate::chat_router::record_call(&provider, &model, &base, had_images, &result);
    }
    result
}

async fn chat_stream_raw<F>(
    config: &LlmConfig,
    request: ChatRequest,
    on_delta: &mut F,
    emitted: &mut bool,
    cancel: Option<&AtomicBool>,
) -> Result<ChatResponse, ChatError>
where
    F: FnMut(&str),
{
    let route = stream_route(config)?;
    // The same hard gate the blocking path applies: no image ever reaches a
    // model that is not known to read images.
    if !request.images.is_empty() {
        let capability =
            crate::chat_router::capability_for(&route.provider, &route.model, &route.base, false);
        if !capability.vision.accepts_images() {
            return Err(ChatError {
                message: format!(
                    "{} cannot read images (vision support: {}). The image was not sent to this model.",
                    route.provider.display_name(),
                    capability.vision.label()
                ),
                provider: route.provider.to_string(),
                error_type: "unsupported_capability".into(),
            });
        }
    }
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(ChatError {
            message: "reply cancelled".into(),
            provider: route.provider.to_string(),
            error_type: "cancelled".into(),
        });
    }
    let (url, headers, body) = stream_request(&route, &request)?;

    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(180))
        .connect_timeout(std::time::Duration::from_secs(15));
    if is_loopback_endpoint(&route.base) {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| ChatError {
        message: format!("failed to build HTTP client: {}", e),
        provider: route.provider.to_string(),
        error_type: "network".into(),
    })?;
    let mut request_builder = client.post(&url).json(&body);
    for (name, value) in headers {
        request_builder = request_builder.header(name, value);
    }
    let mut resp = request_builder.send().await.map_err(|e| ChatError {
        message: format!("Request failed: {}", e),
        provider: route.provider.to_string(),
        error_type: "network".into(),
    })?;

    let status = resp.status();
    if !status.is_success() {
        let text = bounded_response_error(resp).await;
        return Err(ChatError {
            message: friendly_api_error(
                &route.provider.to_string(),
                &route.model,
                status.as_u16(),
                &text,
            ),
            provider: route.provider.to_string(),
            error_type: "api".into(),
        });
    }
    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("event-stream"));
    if !is_sse {
        return Err(ChatError {
            message: "provider answered without a stream".into(),
            provider: route.provider.to_string(),
            error_type: "stream_unsupported".into(),
        });
    }

    let mut buffer = String::new();
    let mut content = String::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| ChatError {
        message: format!("stream interrupted: {}", e),
        provider: route.provider.to_string(),
        error_type: "network".into(),
    })? {
        // Stop means stop: drop the response and let the provider notice the
        // closed connection, instead of reading the rest and discarding it.
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(ChatError {
                message: "reply cancelled".into(),
                provider: route.provider.to_string(),
                error_type: "cancelled".into(),
            });
        }
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(newline) = buffer.find('\n') {
            let line = buffer[..newline].trim_end_matches('\r').to_string();
            buffer.drain(..=newline);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                buffer.clear();
                break;
            }
            if let Some(text) = sse_delta(&route.provider, data) {
                content.push_str(&text);
                *emitted = true;
                on_delta(&text);
            }
        }
    }
    if content.is_empty() {
        return Err(ChatError {
            message: "the stream ended without any text".into(),
            provider: route.provider.to_string(),
            error_type: "api".into(),
        });
    }
    Ok(ChatResponse {
        content,
        model: route.model,
        provider: route.provider.to_string(),
        tokens_used: None,
        finish_reason: Some("stop".into()),
        is_fallback: false,
        fallback_from: None,
    })
}

/// URL, headers and body for a streaming call: `stream: true` where the API
/// takes a flag, and the `alt=sse` endpoint for Gemini, whose streaming is a
/// different method rather than a parameter.
type StreamRequest = (String, Vec<(String, String)>, serde_json::Value);

fn stream_request(route: &StreamRoute, request: &ChatRequest) -> Result<StreamRequest, ChatError> {
    let base = route.base.trim_end_matches('/');
    match route.provider {
        LlmProvider::Anthropic => {
            let (system, messages) =
                anthropic_messages_with_images(&request.messages, &request.images);
            let mut body = serde_json::json!({
                "model": route.model,
                "messages": messages,
                "max_tokens": request.max_tokens.unwrap_or(2048),
                "stream": true,
            });
            if let Some(system) = system {
                body["system"] = serde_json::json!(system);
            }
            if let Some(temperature) = request.temperature {
                body["temperature"] = serde_json::json!(temperature);
            }
            Ok((
                "https://api.anthropic.com/v1/messages".into(),
                vec![
                    ("x-api-key".into(), route.key.clone()),
                    ("anthropic-version".into(), "2023-06-01".into()),
                ],
                body,
            ))
        }
        LlmProvider::Gemini => {
            let (contents, system_instruction) =
                gemini_contents(&request.messages, &request.images);
            let mut body = serde_json::json!({ "contents": contents });
            if let Some(system) = system_instruction {
                body["system_instruction"] = serde_json::json!(system);
            }
            if request.max_tokens.is_some() || request.temperature.is_some() {
                body["generationConfig"] = serde_json::json!({
                    "maxOutputTokens": request.max_tokens,
                    "temperature": request.temperature,
                });
            }
            Ok((
                format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent?alt=sse",
                    route.model
                ),
                vec![("x-goog-api-key".into(), route.key.clone())],
                body,
            ))
        }
        LlmProvider::OpenAI => Ok((
            "https://api.openai.com/v1/chat/completions".into(),
            vec![("Authorization".into(), format!("Bearer {}", route.key))],
            openai_body(route, request),
        )),
        // Custom, the offline runtime and every hosted OpenAI-compatible
        // gateway stream through the same SSE shape.
        _ if route.provider.is_openai_compatible() => {
            let mut headers = Vec::new();
            if !route.key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {}", route.key)));
            }
            Ok((
                format!("{base}/chat/completions"),
                headers,
                openai_body(route, request),
            ))
        }
        _ => Err(ChatError {
            message: format!("{} cannot stream chat.", route.provider.display_name()),
            provider: route.provider.display_name().into(),
            error_type: "unsupported_capability".into(),
        }),
    }
}

/// Anthropic splits the system prompt out of the turn list; both the blocking
/// and streaming calls build their bodies from this.
fn anthropic_messages_with_images(
    messages: &[ChatMessage],
    images: &[ChatImage],
) -> (Option<String>, Vec<AnthropicMessage>) {
    let mut system_prompt: Option<String> = None;
    let mut turns: Vec<AnthropicMessage> = Vec::new();
    let last_user = messages
        .iter()
        .rposition(|msg| matches!(msg.role, MessageRole::User));
    for (index, msg) in messages.iter().enumerate() {
        match msg.role {
            MessageRole::System => system_prompt = Some(msg.content.clone()),
            MessageRole::User => turns.push(AnthropicMessage {
                role: "user".into(),
                content: if Some(index) == last_user && !images.is_empty() {
                    let mut blocks = vec![serde_json::json!({
                        "type": "text",
                        "text": msg.content,
                    })];
                    for image in images {
                        blocks.push(serde_json::json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": image.mime_type,
                                "data": image.data_base64,
                            },
                        }));
                    }
                    serde_json::Value::Array(blocks)
                } else {
                    serde_json::Value::String(msg.content.clone())
                },
            }),
            MessageRole::Assistant => turns.push(AnthropicMessage {
                role: "assistant".into(),
                content: serde_json::Value::String(msg.content.clone()),
            }),
        }
    }
    (system_prompt, turns)
}

/// Gemini calls the assistant role `model` and keeps the system prompt apart.
fn gemini_contents(
    messages: &[ChatMessage],
    images: &[ChatImage],
) -> (Vec<GeminiContent>, Option<GeminiContent>) {
    let mut system_instruction: Option<GeminiContent> = None;
    let mut contents: Vec<GeminiContent> = Vec::new();
    let last_user = messages
        .iter()
        .rposition(|msg| matches!(msg.role, MessageRole::User));
    for (index, msg) in messages.iter().enumerate() {
        let role = match msg.role {
            MessageRole::System => {
                system_instruction = Some(GeminiContent {
                    parts: vec![GeminiPart {
                        text: msg.content.clone(),
                        inline_data: None,
                    }],
                    role: "user".into(),
                });
                continue;
            }
            MessageRole::User => "user",
            MessageRole::Assistant => "model",
        };
        let mut parts = vec![GeminiPart {
            text: msg.content.clone(),
            inline_data: None,
        }];
        if Some(index) == last_user {
            for image in images {
                parts.push(GeminiPart {
                    text: String::new(),
                    inline_data: Some(GeminiInlineData {
                        mime_type: image.mime_type.clone(),
                        data: image.data_base64.clone(),
                    }),
                });
            }
        }
        contents.push(GeminiContent {
            parts,
            role: role.into(),
        });
    }
    (contents, system_instruction)
}

fn openai_body(route: &StreamRoute, request: &ChatRequest) -> serde_json::Value {
    let messages = openai_request_messages(request);
    let mut body = serde_json::json!({
        "model": route.model,
        "messages": messages,
        "stream": true,
    });
    if let Some(max_tokens) = request.max_tokens {
        body["max_tokens"] = serde_json::json!(max_tokens);
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = serde_json::json!(temperature);
    }
    body
}

/// Research findings for a question, appended to the last user message.
/// Shared by the blocking and streaming chat paths so both answer with the
/// same context.
async fn augment_with_research(messages: &mut [ChatMessage]) {
    let query = messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, MessageRole::User))
        .map(|m| m.content.clone())
        .filter(|text| crate::research::is_research_query(text));
    let Some(query) = query else { return };
    if !crate::connectivity::is_online().await {
        return;
    }
    let note = crate::research::render_for_prompt(
        &crate::research::research(&query, crate::research::MAX_SOURCES).await,
    );
    if note.is_empty() {
        return;
    }
    if let Some(last_user) = messages
        .iter_mut()
        .rev()
        .find(|m| matches!(m.role, MessageRole::User))
    {
        last_user.content = format!("{}\n\n---\n{}", last_user.content, note);
    }
}

/// Stream a reply over a channel, walking the same provider chain as
/// `chat_with_fallback` and degrading to the blocking call per provider when a
/// server will not stream. Text already shown is never retracted: a failure
/// after the first delta ends the turn with an error instead of restarting.
#[tauri::command]
pub(crate) async fn llm_chat_stream_command(
    messages: Vec<ChatMessage>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    images: Option<Vec<ChatImage>>,
    run_id: String,
    on_event: tauri::ipc::Channel<ChatStreamEvent>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), ChatError> {
    // Registered before the first request so Stop works from the very first
    // millisecond of the turn; removed on every exit path below.
    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut runs) = active_streams().lock() {
        runs.insert(run_id.clone(), cancel.clone());
    }
    let config_path = crate::config_dir().join("llm_config.json");
    let config: LlmConfig = if config_path.exists() {
        load_config(&config_path)
    } else {
        LlmConfig::default()
    };
    let mut messages = messages;
    augment_with_research(&mut messages).await;
    let request = ChatRequest {
        messages,
        max_tokens,
        temperature,
        images: images.unwrap_or_default(),
    };

    let active_id = config.active_provider.clone();
    // Same planner as the blocking path: capability-gated, health-aware and
    // bounded. This is where the Dashboard's replies actually go.
    let health = crate::chat_router::snapshot();
    let plan = crate::chat_router::plan_with(
        &config,
        &request,
        &health,
        crate::chat_router::now_ms(),
        // Smart Auto: nothing is pinned, so the planner's own ranking decides
        // which provider answers. A pinned model keeps its front position.
        !config.smart_auto,
    );

    if plan.routes.is_empty() {
        let error = match plan.vision_blocked.as_deref() {
            Some(reason) => crate::chat_router::vision_unavailable_error(reason),
            // Cooling routes are a different problem from a missing key, and
            // the composer repeats this text verbatim.
            None => crate::chat_router::no_route_error(&plan),
        };
        // Why nothing was usable is diagnostics, not chat: every excluded
        // route and its reason lands in the log for the Diagnostics view.
        let excluded: Vec<String> = plan
            .skipped
            .iter()
            .map(|entry| {
                format!(
                    "{} {}: {:?} ({})",
                    entry.provider.display_name(),
                    entry.model,
                    entry.reason,
                    entry.detail
                )
            })
            .collect();
        state.logger.info(
            "llm_chat_route",
            &format!("no usable route — {}", excluded.join("; ")),
        );
        if let Ok(mut runs) = active_streams().lock() {
            runs.remove(&run_id);
        }
        crate::chat_router::trace_turn(
            &plan,
            &config,
            "no_route",
            None,
            Some(error.message.clone()),
        );
        state.logger.error(
            "llm_stream_failed",
            &format!("{} ({})", error.message, error.provider),
        );
        let _ = on_event.send(ChatStreamEvent::Error {
            message: error.message.clone(),
            provider: error.provider.clone(),
            error_type: error.error_type.clone(),
        });
        return Err(error);
    }

    let mut failures: Vec<(String, crate::chat_router::FailureClass, String)> = Vec::new();
    let mut previous: Option<String> = None;
    for route in &plan.routes {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // Tell the composer a recovery is happening, so a slow second model
        // does not look like a hang and the raw first error never becomes the
        // visible answer.
        if let Some(from) = previous.clone() {
            let reason = failures
                .last()
                .map(|(_, class, _)| class.summary())
                .unwrap_or("the previous model failed");
            let _ = on_event.send(ChatStreamEvent::Recovering {
                from,
                to: route.config.provider.to_string(),
                model: route.config.model.clone(),
                reason: reason.to_string(),
            });
        }
        tracing::debug!(
            "chat route selected: provider={provider} model={model} note={note}",
            provider = route.capability.provider.display_name(),
            model = route.capability.model,
            note = route.note,
        );
        let trial = LlmConfig {
            // The gate already ran on the real plan; carry the decision so a
            // single-route trial config never re-litigates it.
            paid_fallback_approved: config.paid_fallback_approved,
            active_provider: route.config.provider.clone(),
            providers: {
                let mut map = std::collections::HashMap::new();
                map.insert(route.config.provider.clone(), route.config.clone());
                map
            },
            auto_switch_on_quota_hit: config.auto_switch_on_quota_hit,
            smart_auto: config.smart_auto,
        };
        let mut emitted = false;
        let mut send = |text: &str| {
            let _ = on_event.send(ChatStreamEvent::Delta {
                text: text.to_string(),
            });
        };
        match chat_stream(
            &trial,
            request.clone(),
            &mut send,
            &mut emitted,
            Some(&cancel),
        )
        .await
        {
            Ok(response) if response.content.trim().is_empty() => {
                let error = ChatError {
                    message: "The model returned an empty reply.".into(),
                    provider: route.config.provider.to_string(),
                    error_type: "empty_response".into(),
                };
                failures.push((
                    error.provider.clone(),
                    crate::chat_router::classify(&error),
                    error.message.clone(),
                ));
                previous = Some(route.config.provider.to_string());
            }
            Ok(response) => {
                // Under Smart Auto nothing was pinned, so answering on a
                // different provider is the plan, not a recovery: claiming
                // "X se jawab nahi mila" there would be a lie.
                let switched = !route.is_active && !config.smart_auto;
                let _ = on_event.send(ChatStreamEvent::Done {
                    content: response.content.clone(),
                    provider: response.provider.clone(),
                    model: response.model.clone(),
                    is_fallback: switched,
                    fallback_from: switched.then(|| active_id.to_string()),
                    smart_auto: config.smart_auto,
                });
                crate::chat_router::trace_turn(
                    &plan,
                    &config,
                    "answered",
                    Some(format!(
                        "{} · {}",
                        route.capability.provider.display_name(),
                        response.model
                    )),
                    None,
                );
                if let Ok(mut runs) = active_streams().lock() {
                    runs.remove(&run_id);
                }
                return Ok(());
            }
            Err(error) => {
                if error.error_type == "cancelled" {
                    // The user stopped this turn: no error bubble, no retry on
                    // another provider. Whatever they can see stays.
                    let _ = on_event.send(ChatStreamEvent::Error {
                        message: error.message.clone(),
                        provider: error.provider.clone(),
                        error_type: error.error_type.clone(),
                    });
                    if let Ok(mut runs) = active_streams().lock() {
                        runs.remove(&run_id);
                    }
                    return Err(error);
                }
                if emitted {
                    // Part of the reply is already on screen; restarting on
                    // another provider would duplicate it.
                    let _ = on_event.send(ChatStreamEvent::Error {
                        message: error.message.clone(),
                        provider: error.provider.clone(),
                        error_type: error.error_type.clone(),
                    });
                    return Err(error);
                }
                if error.error_type == "stream_unsupported" {
                    // The server answered normally instead of streaming: use
                    // the blocking call and show the reply in one piece.
                    match chat(&trial, request.clone()).await {
                        Ok(response) if !response.content.trim().is_empty() => {
                            let _ = on_event.send(ChatStreamEvent::Delta {
                                text: response.content.clone(),
                            });
                            let switched = !route.is_active && !config.smart_auto;
                            let _ = on_event.send(ChatStreamEvent::Done {
                                content: response.content,
                                provider: response.provider,
                                model: response.model,
                                is_fallback: switched,
                                fallback_from: switched.then(|| active_id.to_string()),
                                smart_auto: config.smart_auto,
                            });
                            if let Ok(mut runs) = active_streams().lock() {
                                runs.remove(&run_id);
                            }
                            return Ok(());
                        }
                        Ok(_) => {
                            let error = ChatError {
                                message: "The model returned an empty reply.".into(),
                                provider: route.config.provider.to_string(),
                                error_type: "empty_response".into(),
                            };
                            failures.push((
                                error.provider.clone(),
                                crate::chat_router::classify(&error),
                                error.message.clone(),
                            ));
                            previous = Some(route.config.provider.to_string());
                            continue;
                        }
                        Err(retry_error) => {
                            failures.push((
                                retry_error.provider.clone(),
                                crate::chat_router::classify(&retry_error),
                                retry_error.message.clone(),
                            ));
                            previous = Some(route.config.provider.to_string());
                            continue;
                        }
                    }
                }
                let class = crate::chat_router::classify(&error);
                tracing::warn!(
                    "llm_stream route failed: provider={provider} model={model} class={class:?}",
                    provider = error.provider,
                    model = route.config.model,
                    class = class,
                );
                failures.push((error.provider.clone(), class, error.message.clone()));
                previous = Some(route.config.provider.to_string());
            }
        }
    }

    if let Ok(mut runs) = active_streams().lock() {
        runs.remove(&run_id);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(ChatError {
            message: "reply cancelled".into(),
            provider: active_id.to_string(),
            error_type: "cancelled".into(),
        });
    }
    // One honest explanation of what actually blocked the turn — never the raw
    // body of whichever provider happened to fail last.
    let error = crate::chat_router::all_failed_error(&failures, !request.images.is_empty());
    crate::chat_router::trace_turn(&plan, &config, "failed", None, Some(error.message.clone()));
    state.logger.error(
        "llm_stream_failed",
        &format!("{} ({})", error.message, error.provider),
    );
    let _ = on_event.send(ChatStreamEvent::Error {
        message: error.message.clone(),
        provider: error.provider.clone(),
        error_type: error.error_type.clone(),
    });
    Err(error)
}

/// Why the last turns went where they did: the task the planner understood, the
/// routes it could use with their scores, what it excluded and why, and who
/// answered. Grounded in the recorded plan — nothing is rebuilt afterwards.
#[tauri::command]
pub(crate) fn get_chat_routing_trace() -> Vec<crate::chat_router::ChatDecisionTrace> {
    crate::chat_router::recent_decisions()
}

#[tauri::command]
pub(crate) async fn llm_chat_command(
    messages: Vec<ChatMessage>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    images: Option<Vec<ChatImage>>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<ChatResponse, ChatError> {
    // Load config from the default path, migrating legacy openrouter entries.
    let config_path = crate::config_dir().join("llm_config.json");
    let config: LlmConfig = if config_path.exists() {
        load_config(&config_path)
    } else {
        LlmConfig::default()
    };
    // "Search → good research → reply": when online and the message is a
    // question or anything time-sensitive, read the web first and hand the
    // model the findings (with sources to cite). Offline or a plain task →
    // no research, no delay.
    let mut messages = messages;
    augment_with_research(&mut messages).await;
    let request = ChatRequest {
        messages,
        max_tokens,
        temperature,
        images: images.unwrap_or_default(),
    };
    let result = chat_with_fallback(&config, request).await;
    // Observability: chat failures used to vanish without a trace, which made
    // "sometimes it answers badly" impossible to diagnose after the fact.
    if let Err(error) = &result {
        state.logger.error(
            "llm_chat_failed",
            &format!(
                "{:?} (active provider: {:?})",
                error, config.active_provider
            ),
        );
    }
    result
}

/// Central, single source of truth for LLM provider model lists.
/// Kept here (not duplicated in frontend) so the app can refresh it at runtime
/// and so every dropdown/card reads from one place.
///
/// Add or reorder models here and every UI that calls `llm_list_providers`
/// picks them up automatically — no frontend hardcoded list to keep in sync.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmProviderInfo {
    pub id: String,
    pub name: String,
    pub default_model: String,
    pub api_base_url: String,
    pub models: Vec<String>,
    pub icon: String,
    /// Per-model metadata for auto-selection (cost, speed, capability).
    pub model_metadata: Vec<ModelInfo>,
}

impl LlmProviderInfo {
    pub fn from_provider(provider: &LlmProvider, models: Vec<String>) -> Self {
        let icon = match provider {
            LlmProvider::OpenAI => "🤖",
            LlmProvider::Anthropic => "🧠",
            LlmProvider::Gemini => "✨",
            LlmProvider::Custom => "🛠️",
            LlmProvider::Local => "🏠",
            LlmProvider::Groq => "⚡",
            LlmProvider::Cerebras => "🧩",
            LlmProvider::OpenRouter => "🔀",
            LlmProvider::Mistral => "🌬️",
            LlmProvider::DeepSeek => "🐋",
            LlmProvider::Xai => "✖️",
            LlmProvider::Together => "🤝",
            LlmProvider::Fireworks => "🎆",
            LlmProvider::DeepInfra => "🏗️",
            LlmProvider::SiliconFlow => "🌊",
            LlmProvider::Novita => "🆕",
            LlmProvider::Hyperbolic => "📐",
            LlmProvider::Moonshot => "🌙",
            LlmProvider::Zhipu => "🀄",
            LlmProvider::Minimax => "🔺",
            LlmProvider::Qwen => "🐉",
            LlmProvider::HuggingFace => "🤗",
            LlmProvider::Perplexity => "🔎",
            LlmProvider::SambaNova => "🥑",
        };
        let metadata = models.iter().map(|m| model_info_for(provider, m)).collect();
        Self {
            id: provider.id().to_string(),
            name: provider.display_name().to_string(),
            default_model: provider.default_model().to_string(),
            api_base_url: provider.default_base_url().to_string(),
            models,
            icon: icon.to_string(),
            model_metadata: metadata,
        }
    }
}

/// Per-model metadata used by the auto-select fallback.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub name: String,
    /// Approx cost per 1M output tokens in USD. `None` = unknown/free-ish.
    pub cost_per_1m_tokens: Option<f64>,
    /// Relative speed class: lower = faster.
    pub speed_class: u8,
    /// Relative capability tier: higher = smarter.
    pub capability_tier: u8,
    /// Whether the model is usually available on a free / no-credit tier.
    pub free_tier_available: bool,
}

/// Metadata for every curated model. Costs are approximations for ranking,
/// not billing data; unknown cost = `None` (treated as free in ranking).
pub fn model_info_for(provider: &LlmProvider, model: &str) -> ModelInfo {
    let (cost, speed, tier, free) = match provider {
        LlmProvider::OpenAI => match model {
            "gpt-6-astra" => (Some(60.0), 3, 10, false),
            "gpt-6.1-sol" | "gpt-6-luna" => (Some(12.0), 2, 9, false),
            "gpt-5.6-sol" => (Some(8.0), 2, 8, false),
            "gpt-5.5" => (Some(5.0), 2, 8, false),
            "gpt-5.4" => (Some(2.5), 2, 7, false),
            "gpt-5.4-mini" | "gpt-5-mini" => (Some(0.4), 1, 6, false),
            "gpt-5" => (Some(2.0), 2, 7, false),
            "gpt-4.1" => (Some(2.0), 2, 6, false),
            "gpt-4o-mini" => (Some(0.6), 1, 5, false),
            _ => (None, 2, 6, false),
        },
        LlmProvider::Anthropic => match model {
            "claude-fable-5-1" => (Some(25.0), 3, 10, false),
            "claude-opus-5-5" => (Some(25.0), 3, 10, false),
            "claude-sonnet-5-5" => (Some(9.0), 2, 9, false),
            "claude-haiku-5-5" => (Some(1.0), 1, 7, false),
            "claude-opus-4-7" => (Some(15.0), 3, 8, false),
            "claude-sonnet-4-6" => (Some(3.0), 2, 7, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Gemini => match model {
            "gemini-3.8-flash" => (None, 1, 9, true),
            "gemini-3.6-flash" | "gemini-3.5-flash" => (None, 1, 8, true),
            "gemini-3.5-flash-lite" | "gemini-3.1-flash-lite" => (None, 1, 6, true),
            "gemini-flash-lite-latest" | "gemini-flash-latest" => (None, 1, 7, true),
            "gemini-3-flash-preview" => (None, 2, 7, true),
            "gemini-3.1-pro-preview" => (None, 3, 9, true),
            _ => (None, 2, 7, true),
        },
        LlmProvider::Custom => match model {
            // NVIDIA NIM free tier — everything here is free.
            "openai/gpt-oss-20b" => (None, 1, 7, true),
            "z-ai/glm-5.3" => (None, 1, 8, true),
            "meta/llama-3.2-90b-vision-instruct" => (None, 2, 7, true),
            "mistralai/mistral-large-2-instruct" => (None, 2, 8, true),
            "nvidia/llama-3.1-nemotron-ultra-253b-v1" => (None, 3, 8, true),
            "nvidia/nemotron-3-super-120b-a12b" => (None, 2, 8, true),
            "deepseek-ai/deepseek-v3.2" => (None, 2, 8, true),
            "moonshotai/kimi-2.5" => (None, 2, 8, true),
            _ => (None, 2, 6, true),
        },
        LlmProvider::Local => match model {
            // All offline: cost 0, ranking prefers the biggest coder.
            "qwen2.5-coder:14b" => (None, 3, 8, true),
            "qwen2.5-coder:7b" => (None, 2, 7, true),
            "qwen2.5-coder:3b" => (None, 1, 5, true),
            "qwen2.5-coder:1.5b" => (None, 1, 4, true),
            "phi3.5:3.8b" => (None, 1, 5, true),
            "deepseek-coder-v2:16b-lite-instruct-q4_K_M" => (None, 3, 6, true),
            _ => (None, 2, 5, true),
        },
        // Hosted gateways. `free` is only ever true where the provider
        // documents no-card free access (Groq/Cerebras free tier, OpenRouter
        // `:free` ids, SambaNova free tier, single free models on Together /
        // SiliconFlow / Zhipu / Mistral). Everything else is paid, and a paid
        // route needs the user's approval before automatic routing may use it.
        LlmProvider::Groq => match model {
            "openai/gpt-oss-120b" => (None, 1, 8, true),
            "llama-3.3-70b-versatile" => (None, 1, 7, true),
            "llama-3.1-8b-instant" => (None, 1, 5, true),
            "qwen/qwen3-32b" => (None, 1, 6, true),
            _ => (None, 1, 6, true),
        },
        LlmProvider::Cerebras => match model {
            "llama3.3-70b" => (None, 1, 7, true),
            "qwen-3-32b" => (None, 1, 6, true),
            "gpt-oss-120b" => (None, 1, 8, true),
            "llama3.1-8b" => (None, 1, 5, true),
            _ => (None, 1, 6, true),
        },
        LlmProvider::OpenRouter => {
            if model.ends_with(":free") {
                (None, 1, 7, true)
            } else {
                match model {
                    "anthropic/claude-sonnet-4.5" => (Some(9.0), 2, 9, false),
                    "openai/gpt-5" => (Some(2.0), 2, 8, false),
                    "deepseek/deepseek-chat-v3.2" => (Some(0.3), 2, 8, false),
                    _ => (None, 2, 7, false),
                }
            }
        }
        LlmProvider::Mistral => match model {
            "mistral-large-latest" => (Some(2.0), 2, 8, false),
            "mistral-medium-latest" => (Some(0.4), 1, 7, false),
            "mistral-small-latest" => (None, 1, 6, true),
            "codestral-latest" => (Some(0.3), 1, 6, false),
            "pixtral-large-latest" => (Some(2.0), 2, 8, false),
            "ministral-8b-latest" => (Some(0.1), 1, 5, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::DeepSeek => match model {
            "deepseek-chat" => (Some(0.28), 2, 8, false),
            "deepseek-reasoner" => (Some(0.42), 3, 9, false),
            _ => (None, 2, 8, false),
        },
        LlmProvider::Xai => match model {
            "grok-4" => (Some(15.0), 3, 10, false),
            "grok-3" => (Some(3.0), 2, 8, false),
            "grok-3-mini" => (Some(0.3), 1, 6, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Together => match model {
            "meta-llama/Llama-3.3-70B-Instruct-Turbo" => (Some(0.88), 2, 7, false),
            "Qwen/Qwen2.5-Coder-32B-Instruct" => (Some(0.8), 2, 6, false),
            "deepseek-ai/DeepSeek-R1" => (Some(3.0), 3, 9, false),
            "meta-llama/Llama-Vision-Free" => (None, 1, 6, true),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Fireworks => match model {
            "accounts/fireworks/models/llama-v3p3-70b-instruct" => (Some(0.9), 2, 7, false),
            "accounts/fireworks/models/deepseek-v3" => (Some(0.9), 2, 8, false),
            "accounts/fireworks/models/qwen3-235b-a22b" => (Some(0.9), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::DeepInfra => match model {
            "meta-llama/Llama-3.3-70B-Instruct" => (Some(0.23), 2, 7, false),
            "deepseek-ai/DeepSeek-V3" => (Some(0.27), 2, 8, false),
            "Qwen/Qwen3-235B-A22B" => (Some(0.3), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::SiliconFlow => match model {
            "Qwen/Qwen3-8B" => (None, 1, 6, true),
            "deepseek-ai/DeepSeek-V3" => (Some(0.35), 2, 8, false),
            "THUDM/GLM-4.1V-9B-Thinking" => (Some(0.2), 2, 7, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Novita => match model {
            "deepseek/deepseek-v3" => (Some(0.27), 2, 8, false),
            "meta-llama/llama-3.3-70b-instruct" => (Some(0.4), 2, 7, false),
            "qwen/qwen3-235b-a22b-fp8" => (Some(0.3), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Hyperbolic => match model {
            "deepseek-ai/DeepSeek-V3" => (Some(0.25), 2, 8, false),
            "Qwen/Qwen3-235B-A22B" => (Some(0.4), 2, 8, false),
            "meta-llama/Llama-3.3-70B-Instruct" => (Some(0.4), 2, 7, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Moonshot => match model {
            "kimi-k2-0905-preview" => (Some(0.6), 2, 9, false),
            "kimi-k2-turbo-preview" => (Some(2.4), 3, 9, false),
            "moonshot-v1-128k" => (Some(3.0), 2, 7, false),
            "moonshot-v1-32k-vision-preview" => (Some(1.0), 2, 7, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Zhipu => match model {
            "glm-4.6" => (Some(0.6), 2, 9, false),
            "glm-4.5-air" => (Some(0.2), 1, 7, false),
            "glm-4.5-flash" => (None, 1, 6, true),
            "glm-4.5v" => (Some(0.6), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Minimax => match model {
            "MiniMax-M2" => (Some(0.3), 2, 8, false),
            "MiniMax-Text-01" => (Some(0.4), 2, 7, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Qwen => match model {
            "qwen3-max" => (Some(1.2), 2, 9, false),
            "qwen-plus" => (Some(0.4), 1, 7, false),
            "qwen-flash" => (Some(0.05), 1, 6, false),
            "qwen3-coder-plus" => (Some(1.0), 2, 8, false),
            "qwen-vl-max" => (Some(1.6), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::HuggingFace => match model {
            "deepseek-ai/DeepSeek-V3-0324" => (Some(0.9), 2, 8, false),
            "meta-llama/Llama-3.3-70B-Instruct" => (Some(0.9), 2, 7, false),
            "Qwen/Qwen3-235B-A22B" => (Some(0.9), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::Perplexity => match model {
            "sonar" => (Some(1.0), 1, 7, false),
            "sonar-pro" => (Some(3.0), 2, 8, false),
            "sonar-reasoning" => (Some(5.0), 2, 8, false),
            _ => (None, 2, 7, false),
        },
        LlmProvider::SambaNova => match model {
            "Meta-Llama-3.3-70B-Instruct" => (None, 1, 7, true),
            "Qwen3-32B" => (None, 1, 6, true),
            "DeepSeek-R1" => (Some(0.6), 3, 9, false),
            _ => (None, 2, 7, false),
        },
    };
    ModelInfo {
        name: model.to_string(),
        cost_per_1m_tokens: cost,
        speed_class: speed,
        capability_tier: tier,
        free_tier_available: free,
    }
}

/// Ordered model lists, verified / curated per provider.
/// When a provider ships new models, update this one place (or refresh from a
/// manifest at runtime via `llm_refresh_model_lists`) and the app follows.
pub fn provider_models(provider: &LlmProvider) -> Vec<String> {
    match provider {
        // OpenAI family — verified 2026-10-08 against OpenAI API docs.
        // gpt-5.6-terra / gpt-5.6-luna were placeholder names; only gpt-5.6-sol
        // is an actual OpenAI release in the 5.6 slot.
        LlmProvider::OpenAI => vec![
            "gpt-6-astra".into(),
            "gpt-6.1-sol".into(),
            "gpt-6-luna".into(),
            "gpt-5.6-sol".into(),
            "gpt-5.5".into(),
            "gpt-5.4".into(),
            "gpt-5.4-mini".into(),
            "gpt-5".into(),
            "gpt-5-mini".into(),
            "gpt-4.1".into(),
            "gpt-4o-mini".into(),
        ],
        // Anthropic family.
        LlmProvider::Anthropic => vec![
            "claude-fable-5-1".into(),
            "claude-opus-5-5".into(),
            "claude-sonnet-5-5".into(),
            "claude-haiku-5-5".into(),
            "claude-opus-4-7".into(),
            "claude-sonnet-4-6".into(),
        ],
        // Gemini family — verified 2026-10-08 against Google AI docs.
        // gemini-3.7-flash was an early placeholder; the GA releases are 3.5,
        // 3.6 and 3.8 flash variants.
        LlmProvider::Gemini => vec![
            "gemini-3.8-flash".into(),
            "gemini-3.6-flash".into(),
            "gemini-3.5-flash".into(),
            "gemini-3.5-flash-lite".into(),
            "gemini-flash-lite-latest".into(),
            "gemini-flash-latest".into(),
            "gemini-3-flash-preview".into(),
            "gemini-3.1-pro-preview".into(),
            "gemini-3.1-flash-lite".into(),
        ],
        // OpenAI-compatible / Custom family — verified 2026-10-08 against
        // NVIDIA NIM (build.nvidia.com). 80+ free models available; these are
        // the most useful chat/llm ones from that catalog.
        //
        // NOTE: deepseek-ai/deepseek-v4.1-flash and moonshotai/kimi-k3 were
        // placeholder names. Real models in that slot are deepseek-v3.2 and
        // kimi-2.5 (both on NVIDIA NIM as of 2026-10-08).
        LlmProvider::Custom => vec![
            "openai/gpt-oss-20b".into(),
            "z-ai/glm-5.3".into(),
            "meta/llama-3.2-90b-vision-instruct".into(),
            "mistralai/mistral-large-2-instruct".into(),
            "nvidia/llama-3.1-nemotron-ultra-253b-v1".into(),
            "nvidia/nemotron-3-super-120b-a12b".into(),
            "deepseek-ai/deepseek-v3.2".into(),
            "moonshotai/kimi-2.5".into(),
        ],
        // Offline local family — names follow Ollama's model tags (which are
        // equally valid as llama.cpp model names). Everything here runs on the
        // user's own hardware with zero network access. Qwen2.5-Coder is
        // Apache-2.0 across 0.5b/1.5b/7b/14b (3b is research-licensed —
        // deliberately NOT listed); phi3.5 is MIT.
        LlmProvider::Local => vec![
            "qwen2.5-coder:7b".into(),
            "qwen2.5-coder:14b".into(),
            "qwen2.5-coder:3b".into(),
            "qwen2.5-coder:1.5b".into(),
            "phi3.5:3.8b".into(),
            "deepseek-coder-v2:16b-lite-instruct-q4_K_M".into(),
        ],
        // Hosted gateways. Seeded with each platform's documented chat models
        // (refreshed live from `{base}/models` when a key is on file). A seed a
        // vendor retires is replaced by that refresh; curated order keeps the
        // strongest pick first.
        LlmProvider::Groq => vec![
            "openai/gpt-oss-120b".into(),
            "llama-3.3-70b-versatile".into(),
            "qwen/qwen3-32b".into(),
            "llama-3.1-8b-instant".into(),
        ],
        LlmProvider::Cerebras => vec![
            "gpt-oss-120b".into(),
            "llama3.3-70b".into(),
            "qwen-3-32b".into(),
            "llama3.1-8b".into(),
        ],
        LlmProvider::OpenRouter => vec![
            "nvidia/nemotron-3-super-120b-a12b:free".into(),
            "google/gemma-4-27b-it:free".into(),
            "deepseek/deepseek-chat-v3.2:free".into(),
            "anthropic/claude-sonnet-4.5".into(),
            "openai/gpt-5".into(),
            "deepseek/deepseek-chat-v3.2".into(),
        ],
        LlmProvider::Mistral => vec![
            "mistral-large-latest".into(),
            "mistral-medium-latest".into(),
            "mistral-small-latest".into(),
            "codestral-latest".into(),
            "pixtral-large-latest".into(),
            "ministral-8b-latest".into(),
        ],
        LlmProvider::DeepSeek => vec!["deepseek-chat".into(), "deepseek-reasoner".into()],
        LlmProvider::Xai => vec!["grok-4".into(), "grok-3".into(), "grok-3-mini".into()],
        LlmProvider::Together => vec![
            "meta-llama/Llama-3.3-70B-Instruct-Turbo".into(),
            "Qwen/Qwen2.5-Coder-32B-Instruct".into(),
            "deepseek-ai/DeepSeek-R1".into(),
            "meta-llama/Llama-Vision-Free".into(),
        ],
        LlmProvider::Fireworks => vec![
            "accounts/fireworks/models/llama-v3p3-70b-instruct".into(),
            "accounts/fireworks/models/deepseek-v3".into(),
            "accounts/fireworks/models/qwen3-235b-a22b".into(),
        ],
        LlmProvider::DeepInfra => vec![
            "meta-llama/Llama-3.3-70B-Instruct".into(),
            "deepseek-ai/DeepSeek-V3".into(),
            "Qwen/Qwen3-235B-A22B".into(),
        ],
        LlmProvider::SiliconFlow => vec![
            "Qwen/Qwen3-8B".into(),
            "deepseek-ai/DeepSeek-V3".into(),
            "THUDM/GLM-4.1V-9B-Thinking".into(),
        ],
        LlmProvider::Novita => vec![
            "deepseek/deepseek-v3".into(),
            "meta-llama/llama-3.3-70b-instruct".into(),
            "qwen/qwen3-235b-a22b-fp8".into(),
        ],
        LlmProvider::Hyperbolic => vec![
            "deepseek-ai/DeepSeek-V3".into(),
            "Qwen/Qwen3-235B-A22B".into(),
            "meta-llama/Llama-3.3-70B-Instruct".into(),
        ],
        LlmProvider::Moonshot => vec![
            "kimi-k2-0905-preview".into(),
            "kimi-k2-turbo-preview".into(),
            "moonshot-v1-128k".into(),
            "moonshot-v1-32k-vision-preview".into(),
        ],
        LlmProvider::Zhipu => vec![
            "glm-4.6".into(),
            "glm-4.5-air".into(),
            "glm-4.5-flash".into(),
            "glm-4.5v".into(),
        ],
        LlmProvider::Minimax => vec!["MiniMax-M2".into(), "MiniMax-Text-01".into()],
        LlmProvider::Qwen => vec![
            "qwen3-max".into(),
            "qwen-plus".into(),
            "qwen-flash".into(),
            "qwen3-coder-plus".into(),
            "qwen-vl-max".into(),
        ],
        LlmProvider::HuggingFace => vec![
            "deepseek-ai/DeepSeek-V3-0324".into(),
            "meta-llama/Llama-3.3-70B-Instruct".into(),
            "Qwen/Qwen3-235B-A22B".into(),
        ],
        LlmProvider::Perplexity => {
            vec!["sonar".into(), "sonar-pro".into(), "sonar-reasoning".into()]
        }
        LlmProvider::SambaNova => vec![
            "Meta-Llama-3.3-70B-Instruct".into(),
            "Qwen3-32B".into(),
            "DeepSeek-R1".into(),
        ],
    }
}

/// Catalog key per provider — the same ids the UI dropdowns use. Discovered
/// models land under these keys in `autopilot::ModelCatalog`. Custom is
/// endpoint-scoped: discoveries are only valid for the endpoint that served
/// them (an OpenRouter `:free` id is meaningless on NVIDIA NIM), so its key
/// embeds the configured base URL.
pub fn catalog_key(provider: &LlmProvider, custom_base: Option<&str>) -> String {
    catalog_key_for(provider, custom_base)
}

fn catalog_key_for(provider: &LlmProvider, custom_base: Option<&str>) -> String {
    match provider {
        LlmProvider::Custom => crate::autopilot::custom_catalog_key(custom_base),
        // Every other provider has a fixed endpoint, so its id is its catalog
        // key — the same string the config and the frontend use.
        provider => provider.id().into(),
    }
}

/// The Custom provider's configured base URL, if set (blank = provider
/// default). Used to scope its model catalog to the endpoint in use.
pub fn custom_base_url(config: &LlmConfig) -> Option<String> {
    config
        .providers
        .get(&LlmProvider::Custom)
        .and_then(|entry| entry.base_url.as_deref())
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

/// The Custom provider's configured endpoint for model-catalog discovery.
/// `None` only when the config has no Custom entry at all.
pub fn custom_endpoint(config: &LlmConfig) -> Option<crate::autopilot::CustomEndpoint> {
    let entry = config.providers.get(&LlmProvider::Custom)?;
    Some(crate::autopilot::CustomEndpoint {
        base_url: custom_base_url(config)
            .unwrap_or_else(|| LlmProvider::Custom.default_base_url().to_string()),
        api_key: entry.api_key.clone(),
    })
}

/// OpenRouter publishes its model catalog publicly, so the *complete* slate can
/// be read without a key — but only once the user has switched the provider on.
/// This is the opt-in gate: no catalog request for a provider they never enabled.
pub fn openrouter_catalog_opt_in(config: &LlmConfig) -> bool {
    config
        .providers
        .get(&LlmProvider::OpenRouter)
        .is_some_and(|entry| entry.enabled)
}

/// Hosted OpenAI-compatible gateways the user has actually enabled *and*
/// keyed — the only ones whose `/models` may be probed. A provider without a
/// key is not listed here: no credential, no request.
pub fn gateway_endpoints(config: &LlmConfig) -> Vec<crate::autopilot::GatewayEndpoint> {
    let mut endpoints: Vec<crate::autopilot::GatewayEndpoint> = config
        .providers
        .iter()
        .filter(|(provider, entry)| provider.is_hosted_gateway() && entry.enabled)
        .filter_map(|(provider, entry)| {
            let key = entry
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())?;
            Some(crate::autopilot::GatewayEndpoint {
                provider_id: provider.id().to_string(),
                base_url: entry
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .unwrap_or_else(|| provider.default_base_url())
                    .to_string(),
                api_key: Some(key.to_string()),
            })
        })
        .collect();
    endpoints.sort_by(|a, b| a.provider_id.cmp(&b.provider_id));
    endpoints
}

/// The provider slate: curated defaults first, then anything the catalog
/// discovered live for that provider (local engine installs, new cloud
/// models) — for Custom, only from its own configured endpoint.
fn provider_infos(custom_base: Option<&str>) -> Vec<LlmProviderInfo> {
    provider_infos_with(custom_base, &crate::autopilot::load_catalog_cached())
}

/// The slate built from an already-loaded catalog. Every provider's models come
/// from this one snapshot, so listing 24 providers costs one catalog read (or a
/// cache hit) instead of 24.
pub(crate) fn provider_infos_with(
    custom_base: Option<&str>,
    catalog: &crate::autopilot::ModelCatalog,
) -> Vec<LlmProviderInfo> {
    LlmProvider::all()
        .iter()
        .map(|p| {
            let key = catalog_key_for(p, custom_base);
            let models = crate::autopilot::merged_models_with(catalog, &key, &provider_models(p));
            let mut info = LlmProviderInfo::from_provider(p, models);
            if matches!(p, LlmProvider::Custom) {
                // Report the endpoint this list was built for, not the
                // provider default — the list and URL must agree.
                info.api_base_url = custom_base
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| p.default_base_url().to_string());
            }
            info
        })
        .collect()
}

/// `base_url` previews the model list for a Custom endpoint being edited
/// (blank/`None` = the saved endpoint) so the settings dropdown can follow
/// the Base URL field before it is saved.
#[tauri::command]
pub(crate) fn llm_list_providers(
    state: tauri::State<'_, crate::AppState>,
    base_url: Option<String>,
) -> Vec<LlmProviderInfo> {
    let custom_base = base_url.or_else(|| custom_base_url(&state.llm_config.lock().unwrap()));
    provider_infos(custom_base.as_deref())
}

#[cfg(test)]
mod endpoint_catalog_tests {
    use super::*;

    /// The Custom provider's catalog key is scoped to its configured
    /// endpoint — the fix that stops OpenRouter `:free` ids mixing into
    /// NVIDIA NIM dropdowns.
    #[test]
    fn custom_catalog_key_follows_the_endpoint_not_the_provider_default() {
        // Same endpoint, trailing-slash variant → same key.
        assert_eq!(
            catalog_key_for(&LlmProvider::Custom, Some("https://openrouter.ai/api/v1")),
            catalog_key_for(&LlmProvider::Custom, Some("https://openrouter.ai/api/v1/"))
        );
        // Different endpoint → different bucket than the NIM default.
        assert_ne!(
            catalog_key_for(&LlmProvider::Custom, Some("https://openrouter.ai/api/v1")),
            catalog_key_for(&LlmProvider::Custom, None)
        );
        // Fixed-endpoint providers ignore the override entirely.
        assert_eq!(
            catalog_key_for(&LlmProvider::Gemini, Some("https://example.com/v1")),
            "gemini"
        );
    }
}

/// Ranked fallback order for auto-selection when the active model's limit is
/// hit (429 / RESOURCE_EXHAUSTED) or it hangs.
///
/// Ranking rules (project-hisaab-se best-first):
/// 1. Providers that are actually configured (key/base URL) and enabled.
/// 2. Free-tier-capable providers before paid ones — kaam chalta rahe, bill na bane.
/// 3. Within a provider, the best model = highest capability tier among
///    free-tier models (falls back to `default_model` when nothing is free).
/// 4. The currently active provider is tried first regardless of ranking, so
///    normal behaviour is unchanged until its limit actually trips.
///
/// Returns an empty vec when auto-switching is disabled
/// (`auto_switch_on_quota_hit = false`) — callers then behave single-provider.
/// A failover leg that works without the internet: the offline provider
/// itself, or a Custom entry pointing at a loopback server (Ollama, LM
/// Studio, llama.cpp). Cloud endpoints do not count.
fn is_local_leg(entry: &LlmProviderConfig) -> bool {
    matches!(entry.provider, LlmProvider::Local)
        || (matches!(entry.provider, LlmProvider::Custom)
            && is_loopback_endpoint(
                entry
                    .base_url
                    .as_deref()
                    .unwrap_or_else(|| entry.provider.default_base_url()),
            ))
}

pub fn ranked_fallback_configs(config: &LlmConfig) -> Vec<LlmProviderConfig> {
    if !config.auto_switch_on_quota_hit {
        return Vec::new();
    }
    // Known-offline: never chain to remote providers — failover goes straight
    // to the local leg ("internet na ho to local setup"). Unknown or online
    // keeps every candidate.
    let offline = crate::connectivity::cached_online() == Some(false);
    let local_only = matches!(config.active_provider, LlmProvider::Local)
        || (matches!(config.active_provider, LlmProvider::Custom)
            && is_loopback_endpoint(&config.get_active_base_url()));
    let mut candidates: Vec<(&LlmProviderConfig, u8, String)> = config
        .providers
        .values()
        .filter(|c| {
            (!local_only || c.provider == config.active_provider)
                && c.enabled
                && (!offline || is_local_leg(c))
                && (c.api_key.as_ref().is_some_and(|k| !k.is_empty())
                    || c.base_url.as_ref().is_some_and(|u| !u.trim().is_empty())
                    // Local needs neither a key nor a URL — being enabled is
                    // enough, that's the whole point of offline mode.
                    || matches!(c.provider, LlmProvider::Local))
        })
        .map(|c| {
            let models = provider_models(&c.provider);
            let infos: Vec<ModelInfo> = models
                .iter()
                .map(|m| model_info_for(&c.provider, m))
                .collect();
            // Best free model = highest capability tier among free-tier models.
            let best_free = infos
                .iter()
                .filter(|i| i.free_tier_available)
                .max_by_key(|i| i.capability_tier)
                .cloned();
            // Rank: free tier first, then the provider's best capability.
            let tier = best_free.as_ref().map(|i| i.capability_tier).unwrap_or(0);
            let rank = u8::from(best_free.is_some()) * 100 + tier;
            let fallback_model = best_free
                .map(|i| i.name)
                .unwrap_or_else(|| c.provider.default_model().to_string());
            (c, rank, fallback_model)
        })
        .collect();

    // Highest rank first; stable so equal ranks keep insertion order.
    candidates.sort_by_key(|b| std::cmp::Reverse(b.1));

    let mut ordered: Vec<LlmProviderConfig> = candidates
        .into_iter()
        .map(|(c, _, model)| {
            let mut entry = (*c).clone();
            // Preserve explicit selections for the active and custom/local endpoints.
            // Curated cloud defaults are not valid model IDs on arbitrary servers.
            if entry.provider != config.active_provider
                && !matches!(entry.provider, LlmProvider::Custom | LlmProvider::Local)
            {
                entry.model = model;
            }
            entry
        })
        .collect();

    // Active provider always leads the chain — its own limit error is what
    // triggers this list in the first place, so it gets one clean first try.
    let active_id = config.active_provider.clone();
    if let Some(pos) = ordered.iter().position(|c| c.provider == active_id) {
        let entry = ordered.remove(pos);
        ordered.insert(0, entry);
    }
    ordered
}

/// Best-effort capability check for OpenAI-compatible custom/local servers.
/// Their model names are the only capability signal the app has without an
/// extra probe request; known vision families are accepted, text-only coders
/// are not. `chat_router::capability_for` wraps this into the full capability
/// record the route planner gates on.
pub fn model_supports_vision(model: &str) -> bool {
    let name = model.to_ascii_lowercase();
    [
        "vision",
        "llava",
        "fuyu",
        "pixtral",
        "internvl",
        "minicpm-v",
        "qwen2-vl",
        "qwen2.5-vl",
        "qwen3-vl",
        "gemma-3",
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "claude",
        "gemini",
        "llama-4",
        "molmo",
        "idefics",
    ]
    .iter()
    .any(|needle| name.contains(needle))
}

/// True when a chat failure is quota exhaustion (429 / RESOURCE_EXHAUSTED /
/// quota text) rather than an auth or config problem. The quota auto-pick
/// keys off this; friendly texts keep the status in them for the same reason.
pub fn is_quota_exhausted(error: &ChatError) -> bool {
    if error.error_type == "rate_limit" {
        return true;
    }
    let message = error.message.to_ascii_lowercase();
    message.contains("quota")
        || message.contains("resource_exhausted")
        || message.contains("rate limit")
        || message.contains("rate limited")
        || message.contains("(429")
}

/// True when the curated model catalog is authoritative for this entry's
/// endpoint. The cloud providers always call their own fixed endpoints, so
/// their catalog is the catalog. Custom is authoritative only on the default
/// NVIDIA NIM endpoint — an arbitrary or loopback server serves its own model
/// names, where a curated id would be nonsense (the same explicit-selection
/// rule `ranked_fallback_configs` follows).
fn catalog_is_authoritative(entry: &LlmProviderConfig) -> bool {
    match entry.provider {
        LlmProvider::Local => false,
        LlmProvider::Custom => entry
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(|url| {
                url.trim_end_matches('/') == entry.provider.default_base_url().trim_end_matches('/')
            })
            .unwrap_or(true),
        _ => true,
    }
}

/// The provider's best free-quota model other than the one that ran out
/// (highest capability tier among free-tier models), or `None` when there is
/// no alternative to try: nothing free left, or a catalog that does not apply
/// to this endpoint.
pub fn best_free_quota_model(failed: &LlmProviderConfig) -> Option<String> {
    if !catalog_is_authoritative(failed) {
        return None;
    }
    provider_models(&failed.provider)
        .iter()
        .map(|m| model_info_for(&failed.provider, m))
        .filter(|info| info.free_tier_available && info.name != failed.model)
        .max_by_key(|info| info.capability_tier)
        .map(|info| info.name)
}

/// Quota auto-pick: when the active model runs out of free quota, the
/// provider's best free-quota model is picked automatically and tried once
/// before the failure is reported — the app switches models itself instead of
/// only suggesting the switch in the error text. One pick, one retry, never
/// recursive; when the retry also fails, the original quota error is reported
/// (the actionable one) with the auto-pick outcome appended. Gated by
/// `auto_switch_on_quota_hit`, the user's switch for automatic quota handling.
async fn chat_quota_autopick(
    config: &LlmConfig,
    request: ChatRequest,
) -> Result<ChatResponse, ChatError> {
    chat_quota_autopick_with(config, request, |config, request| async move {
        chat_inner(&config, request).await
    })
    .await
}

/// The auto-pick machinery with the request path injected, so tests can
/// script quota failures and observe the retry without a live provider.
async fn chat_quota_autopick_with<F, Fut>(
    config: &LlmConfig,
    request: ChatRequest,
    run: F,
) -> Result<ChatResponse, ChatError>
where
    F: Fn(LlmConfig, ChatRequest) -> Fut,
    Fut: std::future::Future<Output = Result<ChatResponse, ChatError>>,
{
    let error = match run(config.clone(), request.clone()).await {
        Ok(response) => return Ok(response),
        Err(error) => error,
    };
    if !config.auto_switch_on_quota_hit || !is_quota_exhausted(&error) {
        return Err(error);
    }
    let Some(failed) = config.get_active() else {
        return Err(error);
    };
    let Some(picked) = best_free_quota_model(failed) else {
        return Err(error);
    };
    // A sibling model that is itself cooling down is no alternative — the
    // router will move to another provider instead.
    let base = failed
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| failed.provider.default_base_url().to_string());
    if crate::chat_router::snapshot()
        .cooling(
            &crate::chat_router::route_key(&failed.provider, &picked, &base),
            crate::chat_router::now_ms(),
        )
        .is_some()
    {
        return Err(error);
    }
    let mut retry_config = config.clone();
    if let Some(entry) = retry_config.providers.get_mut(&failed.provider) {
        entry.model = picked.clone();
    }
    tracing::info!(
        "quota auto-pick: provider={} {} -> {}",
        failed.provider,
        failed.model,
        picked
    );
    match run(retry_config, request).await {
        Ok(mut response) => {
            // The model moved on its own — badge the reply so it names the
            // model whose limit was hit (the UI renders fallback_from as-is).
            response.is_fallback = true;
            response.fallback_from = Some(failed.model.clone());
            Ok(response)
        }
        Err(retry_error) => {
            let mut error = error;
            error.message = format!(
                "{} Auto-pick {picked} also failed: {}",
                error.message, retry_error.message
            );
            Err(error)
        }
    }
}

/// What one manual refresh produced: the merged slate to put straight into the
/// dropdowns, plus per-source counts so the UI can say what was discovered.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRefreshReport {
    pub providers: Vec<LlmProviderInfo>,
    pub outcome: crate::autopilot::ModelRefreshOutcome,
}

/// Refresh the model catalogs from the live sources (local Ollama engine,
/// the configured Custom endpoint, Gemini API), persist what was discovered,
/// and return the merged provider slate. Curated lists stay the base —
/// discovered models are appended, so a source being offline never shrinks a
/// dropdown.
#[tauri::command]
pub(crate) async fn llm_refresh_model_lists(
    state: tauri::State<'_, crate::AppState>,
) -> Result<ModelRefreshReport, String> {
    let gemini_key = crate::active_gemini_key(&state);
    let custom = custom_endpoint(&state.llm_config.lock().unwrap());
    let gateways = gateway_endpoints(&state.llm_config.lock().unwrap());
    let openrouter_public = openrouter_catalog_opt_in(&state.llm_config.lock().unwrap());
    let outcome =
        crate::autopilot::refresh_model_catalog(custom, gemini_key, gateways, openrouter_public)
            .await;
    let chip = outcome.clone().into_outcome();
    state.logger.info(
        "autopilot",
        &format!("model catalog refresh: {}", chip.detail),
    );
    Ok(ModelRefreshReport {
        providers: provider_infos(custom_base_url(&state.llm_config.lock().unwrap()).as_deref()),
        outcome,
    })
}

#[cfg(test)]
mod model_refresh_report_tests {
    use super::*;

    /// The AI Settings "Refresh models" button reads these counts, so the
    /// payload shape is part of the frontend contract.
    #[test]
    fn report_serializes_the_per_source_counts_for_the_ui() {
        let mut outcome = crate::autopilot::ModelRefreshOutcome::default();
        outcome.discovered.insert("custom".into(), 85);
        outcome.added.insert("custom".into(), 3);
        outcome.errors.push("local: engine offline".into());
        let report = ModelRefreshReport {
            providers: Vec::new(),
            outcome,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["providers"], serde_json::json!([]));
        assert_eq!(json["outcome"]["discovered"]["custom"], 85);
        assert_eq!(json["outcome"]["added"]["custom"], 3);
        assert_eq!(json["outcome"]["errors"][0], "local: engine offline");
    }
}

#[tauri::command]
pub async fn llm_test_connection(
    provider: LlmProvider,
    api_key: String,
    model: Option<String>,
    base_url: Option<String>,
) -> Result<ChatResponse, ChatError> {
    let resolved_model = model.unwrap_or_else(|| provider.default_model().to_string());
    let resolved_base = base_url.filter(|url| !url.trim().is_empty());
    let config = LlmConfig {
        paid_fallback_approved: false,
        smart_auto: false,
        active_provider: provider.clone(),
        providers: {
            let mut m = HashMap::new();
            m.insert(
                provider.clone(),
                LlmProviderConfig {
                    provider: provider.clone(),
                    api_key: Some(api_key),
                    model: resolved_model.clone(),
                    enabled: true,
                    // The user's Base URL, not the provider default — without
                    // this the custom-endpoint test always hit NVIDIA NIM and
                    // OpenRouter/LM Studio/Ollama keys could never pass.
                    base_url: resolved_base.clone(),
                },
            );
            m
        },
        // The Test button targets exactly one provider — never auto-switch.
        auto_switch_on_quota_hit: false,
    };

    let test_messages = vec![ChatMessage {
        role: MessageRole::User,
        content: "Say 'Connection successful' and nothing else.".into(),
    }];

    let request = ChatRequest {
        messages: test_messages,
        max_tokens: Some(50),
        temperature: Some(0.0),
        images: Vec::new(),
    };

    // The Test button is explicit manual diagnostic traffic: it validates
    // one key/endpoint and never admits later turns.
    let result = chat_inner_raw(&config, request).await;
    // A manual test is not routing evidence: it must not leave a cooldown that
    // blocks the first real turn after the user fixes the key they just pasted.
    crate::chat_router::forget(
        &provider,
        &resolved_model,
        resolved_base
            .as_deref()
            .unwrap_or_else(|| provider.default_base_url()),
    );
    result
}

// ---------------------------------------------------------------------------
// Chat model diagnostics (Gemini, OpenAI, Anthropic).
//
// The curated `provider_models` list can drift as vendors retire or rename
// models. The provider-registry health check and the provider diagnostic job
// both call `chat_model_report`, so every surface reading provider health can
// show which curated chat models the configured key can actually use.
// Transport mirrors the image provider: bounded read, no proxy, and the key
// travels in a header (never a URL query).
// ---------------------------------------------------------------------------

/// Registry id of the Gemini chat provider (providers.rs manifest, jobs).
pub const GEMINI_CHAT_PROVIDER_ID: &str = "cloud.gemini.chat";
/// Registry id of the OpenAI chat provider (providers.rs manifest, jobs).
pub const OPENAI_CHAT_PROVIDER_ID: &str = "cloud.openai.chat";
/// Registry id of the Anthropic chat provider (providers.rs manifest, jobs).
pub const ANTHROPIC_CHAT_PROVIDER_ID: &str = "cloud.anthropic.chat";

/// Registry chat providers carrying the per-model health/diagnostic
/// treatment (a real model-list probe against the curated chat models).
pub fn is_chat_provider(provider_id: &str) -> bool {
    matches!(
        provider_id,
        GEMINI_CHAT_PROVIDER_ID | OPENAI_CHAT_PROVIDER_ID | ANTHROPIC_CHAT_PROVIDER_ID
    )
}

/// The LLM config entry (`LlmProvider`) behind a chat registry provider id.
pub fn chat_provider_llm(provider_id: &str) -> Option<LlmProvider> {
    match provider_id {
        GEMINI_CHAT_PROVIDER_ID => Some(LlmProvider::Gemini),
        OPENAI_CHAT_PROVIDER_ID => Some(LlmProvider::OpenAI),
        ANTHROPIC_CHAT_PROVIDER_ID => Some(LlmProvider::Anthropic),
        _ => None,
    }
}

const MODELS_MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatModelStatus {
    pub model: String,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatProbeError {
    InvalidApiKey,
    RateLimited,
    Unavailable(String),
    Malformed,
}

impl std::fmt::Display for ChatProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidApiKey => write!(f, "invalid api key"),
            Self::RateLimited => write!(f, "rate limited"),
            Self::Unavailable(detail) => write!(f, "chat model list unavailable: {detail}"),
            Self::Malformed => write!(f, "invalid chat model-list JSON"),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiChatModelsResponse {
    #[serde(default)]
    models: Vec<GeminiChatModelEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiChatModelEntry {
    name: String,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

/// OpenAI- and Anthropic-style model lists: `{ "data": [{ "id": … }] }`.
#[derive(Deserialize)]
struct ChatModelsListResponse {
    #[serde(default)]
    data: Vec<ChatModelIdEntry>,
}

#[derive(Deserialize)]
struct ChatModelIdEntry {
    id: String,
}

/// Per-model report keyed by the chat registry provider id — the entry point
/// for the health refresh and the provider diagnostic job.
pub fn chat_model_report(
    provider_id: &str,
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<ChatModelStatus>, ChatProbeError> {
    match provider_id {
        GEMINI_CHAT_PROVIDER_ID => gemini_chat_model_report(api_key, base_url),
        OPENAI_CHAT_PROVIDER_ID => openai_chat_model_report(api_key, base_url),
        ANTHROPIC_CHAT_PROVIDER_ID => anthropic_chat_model_report(api_key, base_url),
        _ => Err(ChatProbeError::Unavailable(
            "no model-list probe for this provider".into(),
        )),
    }
}

/// Fetch the live Gemini model list and mark each curated chat model
/// available or missing. `base_url` is injectable so tests can point at a
/// local mock server; `None` uses the provider's default base URL.
pub fn gemini_chat_model_report(
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<ChatModelStatus>, ChatProbeError> {
    let entries = fetch_gemini_models(api_key, base_url)?;
    Ok(chat_model_availability(&entries))
}

/// Same treatment for OpenAI: probe `GET /models` (Bearer key) and mark
/// each curated chat model available or missing.
pub fn openai_chat_model_report(
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<ChatModelStatus>, ChatProbeError> {
    let entries = fetch_openai_models(api_key, base_url)?;
    Ok(id_model_availability(&LlmProvider::OpenAI, &entries))
}

/// Same treatment for Anthropic: probe `GET /models` (`x-api-key` +
/// `anthropic-version`) and mark each curated chat model available or missing.
pub fn anthropic_chat_model_report(
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<ChatModelStatus>, ChatProbeError> {
    let entries = fetch_anthropic_models(api_key, base_url)?;
    Ok(id_model_availability(&LlmProvider::Anthropic, &entries))
}

/// Human-readable summary of a chat-model report for health detail strings.
pub fn summarize_chat_model_report(statuses: &[ChatModelStatus]) -> String {
    let missing: Vec<&str> = statuses
        .iter()
        .filter(|status| !status.available)
        .map(|status| status.model.as_str())
        .collect();
    if missing.is_empty() {
        format!(
            "{}/{} curated chat models available",
            statuses.len(),
            statuses.len()
        )
    } else {
        format!(
            "{}/{} curated chat models available; missing: {}",
            statuses.len() - missing.len(),
            statuses.len(),
            missing.join(", ")
        )
    }
}

/// Availability of every curated Gemini chat model against a live model list.
/// A model counts as available when the API lists it (with or without the
/// `models/` prefix) and it supports `generateContent`.
fn chat_model_availability(entries: &[GeminiChatModelEntry]) -> Vec<ChatModelStatus> {
    provider_models(&LlmProvider::Gemini)
        .iter()
        .map(|model| ChatModelStatus {
            model: model.clone(),
            available: entries.iter().any(|entry| {
                entry
                    .name
                    .strip_prefix("models/")
                    .unwrap_or(entry.name.as_str())
                    == model.as_str()
                    && entry
                        .supported_generation_methods
                        .iter()
                        .any(|method| method == "generateContent")
            }),
        })
        .collect()
}

/// Availability for providers whose model list carries bare model ids
/// (OpenAI, Anthropic): a curated model counts as available when the API
/// lists it.
fn id_model_availability(
    provider: &LlmProvider,
    entries: &[ChatModelIdEntry],
) -> Vec<ChatModelStatus> {
    provider_models(provider)
        .iter()
        .map(|model| ChatModelStatus {
            model: model.clone(),
            available: entries.iter().any(|entry| entry.id == *model),
        })
        .collect()
}

/// Shared model-list transport for all chat providers: bounded read, no
/// proxy, no redirects, and the credential travels in a header (never a URL
/// query).
fn fetch_model_list_body(
    provider: &LlmProvider,
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<u8>, ChatProbeError> {
    use std::io::Read;
    let base = base_url.unwrap_or_else(|| provider.default_base_url());
    let url = format!("{}/models", base.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|error| ChatProbeError::Unavailable(error.to_string()))?;
    let request = client.get(&url);
    let request = match provider {
        LlmProvider::Gemini => request.header("x-goog-api-key", api_key),
        LlmProvider::OpenAI => request.header("Authorization", format!("Bearer {api_key}")),
        LlmProvider::Anthropic => request
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01"),
        _ => {
            return Err(ChatProbeError::Unavailable(
                "unsupported chat provider".into(),
            ));
        }
    };
    let mut response = request
        .send()
        .map_err(|error| ChatProbeError::Unavailable(error.to_string()))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(ChatProbeError::InvalidApiKey);
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(ChatProbeError::RateLimited);
    }
    if !status.is_success() {
        return Err(ChatProbeError::Unavailable(format!("HTTP {status}")));
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MODELS_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ChatProbeError::Unavailable(error.to_string()))?;
    if bytes.len() as u64 > MODELS_MAX_BYTES {
        return Err(ChatProbeError::Malformed);
    }
    Ok(bytes)
}

fn fetch_gemini_models(
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<GeminiChatModelEntry>, ChatProbeError> {
    let bytes = fetch_model_list_body(&LlmProvider::Gemini, api_key, base_url)?;
    let parsed: GeminiChatModelsResponse =
        serde_json::from_slice(&bytes).map_err(|_| ChatProbeError::Malformed)?;
    Ok(parsed.models)
}

fn fetch_openai_models(
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<ChatModelIdEntry>, ChatProbeError> {
    let bytes = fetch_model_list_body(&LlmProvider::OpenAI, api_key, base_url)?;
    let parsed: ChatModelsListResponse =
        serde_json::from_slice(&bytes).map_err(|_| ChatProbeError::Malformed)?;
    Ok(parsed.data)
}

fn fetch_anthropic_models(
    api_key: &str,
    base_url: Option<&str>,
) -> Result<Vec<ChatModelIdEntry>, ChatProbeError> {
    let bytes = fetch_model_list_body(&LlmProvider::Anthropic, api_key, base_url)?;
    let parsed: ChatModelsListResponse =
        serde_json::from_slice(&bytes).map_err(|_| ChatProbeError::Malformed)?;
    Ok(parsed.data)
}

#[cfg(test)]
mod quota_autopick_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn quota_error(model: &str) -> ChatError {
        ChatError {
            message: format!(
                "API key accepted, but the free quota for {model} is exhausted (429)."
            ),
            provider: "Gemini".into(),
            error_type: "api".into(),
        }
    }

    fn gemini_entry(model: &str) -> LlmProviderConfig {
        LlmProviderConfig {
            provider: LlmProvider::Gemini,
            api_key: Some("k".into()),
            model: model.into(),
            enabled: true,
            base_url: None,
        }
    }

    fn config_for(entry: LlmProviderConfig) -> LlmConfig {
        let provider = entry.provider.clone();
        LlmConfig {
            paid_fallback_approved: false,
            smart_auto: false,
            active_provider: provider.clone(),
            providers: [(provider, entry)].into_iter().collect(),
            auto_switch_on_quota_hit: true,
        }
    }

    fn request() -> ChatRequest {
        ChatRequest {
            messages: vec![],
            max_tokens: None,
            temperature: None,
            images: Vec::new(),
        }
    }

    fn ok_response(model: &str) -> ChatResponse {
        ChatResponse {
            content: "hi".into(),
            model: model.into(),
            provider: "Gemini".into(),
            tokens_used: None,
            finish_reason: None,
            is_fallback: false,
            fallback_from: None,
        }
    }

    #[test]
    fn quota_classifier_covers_status_and_quota_text_but_not_auth() {
        assert!(is_quota_exhausted(&quota_error("gemini-3.1-pro")));
        assert!(is_quota_exhausted(&ChatError {
            message: "server says RESOURCE_EXHAUSTED".into(),
            provider: "Gemini".into(),
            error_type: "api".into(),
        }));
        assert!(is_quota_exhausted(&ChatError {
            message: "rate limited by upstream".into(),
            provider: "Custom".into(),
            error_type: "api".into(),
        }));
        assert!(is_quota_exhausted(&ChatError {
            message: "slow down".into(),
            provider: "Gemini".into(),
            error_type: "rate_limit".into(),
        }));
        assert!(!is_quota_exhausted(&ChatError {
            message: "API key rejected (401)".into(),
            provider: "Gemini".into(),
            error_type: "api".into(),
        }));
    }

    #[test]
    fn quota_pick_prefers_the_best_free_model_and_skips_the_exhausted_one() {
        // Gemini's catalog has two tier-9 free models; the pick is the other
        // one (max_by_key keeps the last of equal maxima — deterministic).
        assert_eq!(
            best_free_quota_model(&gemini_entry("gemini-3.8-flash")).as_deref(),
            Some("gemini-3.1-pro-preview")
        );
        assert_eq!(
            best_free_quota_model(&gemini_entry("gemini-3.1-pro-preview")).as_deref(),
            Some("gemini-3.8-flash")
        );
        // A model outside the curated list: the best free still wins.
        assert_eq!(
            best_free_quota_model(&gemini_entry("gemini-3.1-pro")).as_deref(),
            Some("gemini-3.1-pro-preview")
        );
    }

    #[test]
    fn no_pick_for_local_runtimes_foreign_endpoints_or_paid_only_catalogs() {
        // Offline local: the user runs their own loaded models.
        let local = LlmProviderConfig {
            provider: LlmProvider::Local,
            api_key: None,
            model: "qwen2.5-coder:7b".into(),
            enabled: true,
            base_url: None,
        };
        assert_eq!(best_free_quota_model(&local), None);

        // A loopback Custom server serves its own model names.
        let lmstudio = LlmProviderConfig {
            provider: LlmProvider::Custom,
            api_key: None,
            model: "my-loaded-coder".into(),
            enabled: true,
            base_url: Some("http://127.0.0.1:1234/v1".into()),
        };
        assert_eq!(best_free_quota_model(&lmstudio), None);

        // The default NVIDIA NIM endpoint IS the curated catalog.
        let nim = LlmProviderConfig {
            provider: LlmProvider::Custom,
            api_key: Some("k".into()),
            model: "openai/gpt-oss-20b".into(),
            enabled: true,
            base_url: None,
        };
        assert_eq!(
            best_free_quota_model(&nim).as_deref(),
            Some("moonshotai/kimi-2.5")
        );

        // OpenAI and Anthropic have no free-quota models at all.
        let openai = LlmProviderConfig {
            provider: LlmProvider::OpenAI,
            api_key: Some("k".into()),
            model: "gpt-5.6-terra".into(),
            enabled: true,
            base_url: None,
        };
        assert_eq!(best_free_quota_model(&openai), None);
    }

    #[test]
    fn quota_hit_auto_picks_the_free_model_and_retries() {
        let config = config_for(gemini_entry("gemini-3.1-pro"));
        let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let result = tauri::async_runtime::block_on(chat_quota_autopick_with(
            &config,
            request(),
            move |cfg, _request| {
                let seen = seen.clone();
                async move {
                    let model = cfg.get_active().unwrap().model.clone();
                    seen.lock().unwrap().push(model.clone());
                    if model == "gemini-3.1-pro" {
                        Err(quota_error(&model))
                    } else {
                        Ok(ok_response(&model))
                    }
                }
            },
        ))
        .expect("the auto-picked model answers");
        assert_eq!(
            calls.lock().unwrap().join(","),
            "gemini-3.1-pro,gemini-3.1-pro-preview"
        );
        assert_eq!(result.model, "gemini-3.1-pro-preview");
        assert!(result.is_fallback);
        assert_eq!(result.fallback_from.as_deref(), Some("gemini-3.1-pro"));
    }

    #[test]
    fn failed_auto_pick_reports_the_original_quota_error() {
        let config = config_for(gemini_entry("gemini-3.1-pro"));
        let calls = Arc::new(Mutex::new(0u32));
        let seen = calls.clone();
        let error = tauri::async_runtime::block_on(chat_quota_autopick_with(
            &config,
            request(),
            move |_cfg, _request| {
                let seen = seen.clone();
                async move {
                    *seen.lock().unwrap() += 1;
                    Err(quota_error("gemini-3.1-pro"))
                }
            },
        ))
        .expect_err("both legs fail");
        assert_eq!(*calls.lock().unwrap(), 2);
        assert!(
            error.message.contains("the free quota for gemini-3.1-pro"),
            "{}",
            error.message
        );
        assert!(
            error
                .message
                .contains("Auto-pick gemini-3.1-pro-preview also failed"),
            "{}",
            error.message
        );
    }

    #[test]
    fn auto_pick_stays_off_without_the_switch_a_quota_wall_or_a_pick() {
        // The user's manual control wins: auto-switch off = single try.
        let mut config = config_for(gemini_entry("gemini-3.1-pro"));
        config.auto_switch_on_quota_hit = false;
        let calls = Arc::new(Mutex::new(0u32));
        let seen = calls.clone();
        let error = tauri::async_runtime::block_on(chat_quota_autopick_with(
            &config,
            request(),
            move |_cfg, _request| {
                let seen = seen.clone();
                async move {
                    *seen.lock().unwrap() += 1;
                    Err(quota_error("gemini-3.1-pro"))
                }
            },
        ))
        .expect_err("no retry when auto-switch is off");
        assert_eq!(*calls.lock().unwrap(), 1);
        assert!(!error.message.contains("Auto-pick"), "{}", error.message);

        // No quota wall (auth failure) = no pick.
        *calls.lock().unwrap() = 0;
        let config = config_for(gemini_entry("gemini-3.1-pro"));
        let seen = calls.clone();
        let error = tauri::async_runtime::block_on(chat_quota_autopick_with(
            &config,
            request(),
            move |_cfg, _request| {
                let seen = seen.clone();
                async move {
                    *seen.lock().unwrap() += 1;
                    Err(ChatError {
                        message: "API key rejected (401)".into(),
                        provider: "Gemini".into(),
                        error_type: "api".into(),
                    })
                }
            },
        ))
        .expect_err("auth errors are terminal");
        assert_eq!(*calls.lock().unwrap(), 1);
        assert!(!error.message.contains("Auto-pick"), "{}", error.message);

        // A quota wall where no free alternative exists (OpenAI): nothing to
        // pick, the original error stands untouched.
        *calls.lock().unwrap() = 0;
        let config = config_for(LlmProviderConfig {
            provider: LlmProvider::OpenAI,
            api_key: Some("k".into()),
            model: "gpt-5.6-terra".into(),
            enabled: true,
            base_url: None,
        });
        let seen = calls.clone();
        let error = tauri::async_runtime::block_on(chat_quota_autopick_with(
            &config,
            request(),
            move |_cfg, _request| {
                let seen = seen.clone();
                async move {
                    *seen.lock().unwrap() += 1;
                    Err(quota_error("gpt-5.6-terra"))
                }
            },
        ))
        .expect_err("no free model to pick");
        assert_eq!(*calls.lock().unwrap(), 1);
        assert!(!error.message.contains("Auto-pick"), "{}", error.message);
    }
}

#[cfg(test)]
mod api_error_tests {
    use super::*;

    #[test]
    fn gemini_quota_says_the_key_is_fine_never_a_json_wall() {
        // The exact shape from the AI Settings screenshot: valid key,
        // zero free-tier quota on gemini-3.1-pro.
        let body = r#"{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details. \n* Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 0, model: gemini-3.1-pro\nPlease retry in 13h31m24.547939346s.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaMetric":"generativelanguage.googleapis.com/generate_content_free_tier_requests"}]}]}}"#;
        let message = friendly_api_error("Gemini", "gemini-3.1-pro", 429, body);
        assert!(message.contains("API key accepted"), "{message}");
        assert!(message.contains("gemini-3.1-pro"), "{message}");
        assert!(message.contains("retry in 13h31m"), "{message}");
        assert!(
            message.contains("429"),
            "status must stay in the text: {message}"
        );
        assert!(!message.contains("quotaMetric"), "no JSON wall: {message}");
        assert!(message.len() < 300, "{}", message.len());
    }

    #[test]
    fn route_404_blames_the_base_url_not_the_key() {
        // The custom-endpoint screenshot: OpenRouter key tested against the
        // wrong route answers "404 page not found".
        let message = friendly_api_error(
            "the custom endpoint",
            "nvidia/nemotron-3-super-120b-a12b:free",
            404,
            "404 page not found",
        );
        assert!(message.contains("Base URL"), "{message}");
        assert!(
            !message.contains("key"),
            "a 404 must not blame the key: {message}"
        );
    }

    #[test]
    fn model_404_names_the_model_and_stays_detectable_by_the_fallback() {
        let body = r#"{"error":{"message":"model 'qwen2.5-coder:14b' not found","type":"not_found_error"}}"#;
        let message = friendly_api_error("the custom endpoint", "qwen2.5-coder:14b", 404, body);
        assert!(message.contains("qwen2.5-coder:14b"), "{message}");
        assert!(
            is_model_not_found(&message),
            "the wording must keep the installed-model fallback working: {message}"
        );
    }

    #[test]
    fn a_rejected_key_is_called_out_as_the_key_problem() {
        let message = friendly_api_error(
            "OpenAI",
            "gpt-x",
            401,
            r#"{"error":{"message":"Invalid API key provided","type":"invalid_request_error"}}"#,
        );
        assert!(message.contains("key rejected"), "{message}");
        assert!(message.contains("OpenAI"), "{message}");
    }

    #[test]
    fn retry_delay_is_trimmed_to_hours_and_minutes() {
        assert_eq!(
            extract_retry_delay("Please retry in 13h31m24.547939346s."),
            Some("13h31m".to_string())
        );
        assert_eq!(extract_retry_delay("retry in 45s"), Some("45s".to_string()));
        assert_eq!(extract_retry_delay("no delay here"), None);
    }
}

#[cfg(test)]
mod gemini_chat_model_tests {
    use super::*;
    use test_support::{MockHttpServer, json_response};

    fn models_body(models: serde_json::Value) -> String {
        serde_json::json!({ "models": models }).to_string()
    }

    #[test]
    fn availability_requires_generate_content_with_or_without_prefix() {
        let entries: Vec<GeminiChatModelEntry> = serde_json::from_value(serde_json::json!([
            { "name": "models/gemini-3.8-flash", "supportedGenerationMethods": ["generateContent"] },
            { "name": "gemini-3.6-flash", "supportedGenerationMethods": ["generateContent", "countTokens"] },
            { "name": "models/gemini-3.5-flash", "supportedGenerationMethods": ["embedContent"] },
            { "name": "models/unknown-image-model", "supportedGenerationMethods": ["generateContent"] }
        ]))
        .unwrap();
        let statuses = chat_model_availability(&entries);
        assert_eq!(statuses.len(), provider_models(&LlmProvider::Gemini).len());
        let available = |model: &str| {
            statuses
                .iter()
                .find(|status| status.model == model)
                .unwrap()
                .available
        };
        // Listed with the models/ prefix and generative.
        assert!(available("gemini-3.8-flash"));
        // Listed bare and generative.
        assert!(available("gemini-3.6-flash"));
        // Listed but not generative.
        assert!(!available("gemini-3.5-flash"));
        // Not listed at all (retired / renamed).
        assert!(!available("gemini-3.1-pro-preview"));
    }

    #[test]
    fn report_probes_models_endpoint_with_header_key() {
        let server = MockHttpServer::serve_with(1, |_, request| {
            assert_eq!(request.request_line(), "GET /models HTTP/1.1");
            assert_eq!(request.header("x-goog-api-key"), Some("test-key"));
            json_response(
                200,
                "OK",
                &models_body(serde_json::json!([
                    { "name": "models/gemini-3.8-flash", "supportedGenerationMethods": ["generateContent"] }
                ])),
            )
        });
        let report = gemini_chat_model_report("test-key", Some(server.base_url())).unwrap();
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert!(
            report
                .iter()
                .find(|status| status.model == "gemini-3.8-flash")
                .unwrap()
                .available
        );
        assert_eq!(report.len(), provider_models(&LlmProvider::Gemini).len());
    }

    #[test]
    fn report_classifies_auth_rate_limit_and_malformed_responses() {
        let server = MockHttpServer::serve(vec![
            json_response(401, "Unauthorized", "{}"),
            json_response(429, "Too Many Requests", "{}"),
            json_response(200, "OK", "not json"),
        ]);
        assert_eq!(
            gemini_chat_model_report("k", Some(server.base_url())),
            Err(ChatProbeError::InvalidApiKey)
        );
        assert_eq!(
            gemini_chat_model_report("k", Some(server.base_url())),
            Err(ChatProbeError::RateLimited)
        );
        assert_eq!(
            gemini_chat_model_report("k", Some(server.base_url())),
            Err(ChatProbeError::Malformed)
        );
        server.join();
    }

    #[test]
    fn summary_lists_missing_models() {
        let statuses = vec![
            ChatModelStatus {
                model: "gemini-3.8-flash".into(),
                available: true,
            },
            ChatModelStatus {
                model: "gemini-3.5-flash".into(),
                available: false,
            },
        ];
        assert_eq!(
            summarize_chat_model_report(&statuses),
            "1/2 curated chat models available; missing: gemini-3.5-flash"
        );
        let all: Vec<ChatModelStatus> = statuses
            .into_iter()
            .map(|mut status| {
                status.available = true;
                status
            })
            .collect();
        assert_eq!(
            summarize_chat_model_report(&all),
            "2/2 curated chat models available"
        );
    }
}

#[cfg(test)]
mod openai_anthropic_chat_model_tests {
    use super::*;
    use test_support::{MockHttpServer, json_response};

    type ChatModelProbe = fn(&str, Option<&str>) -> Result<Vec<ChatModelStatus>, ChatProbeError>;

    #[test]
    fn chat_provider_ids_cover_the_three_vendors_and_map_to_llm_config() {
        assert!(is_chat_provider(GEMINI_CHAT_PROVIDER_ID));
        assert!(is_chat_provider(OPENAI_CHAT_PROVIDER_ID));
        assert!(is_chat_provider(ANTHROPIC_CHAT_PROVIDER_ID));
        // The Nano Banana image entry stays outside the chat treatment.
        assert!(!is_chat_provider("cloud.gemini"));
        assert!(chat_provider_llm(OPENAI_CHAT_PROVIDER_ID) == Some(LlmProvider::OpenAI));
        assert!(chat_provider_llm(ANTHROPIC_CHAT_PROVIDER_ID) == Some(LlmProvider::Anthropic));
        assert!(chat_provider_llm(GEMINI_CHAT_PROVIDER_ID) == Some(LlmProvider::Gemini));
        assert!(chat_provider_llm("cloud.gemini").is_none());
    }

    #[test]
    fn id_list_availability_matches_bare_model_ids() {
        let entries: Vec<ChatModelIdEntry> = serde_json::from_value(serde_json::json!([
            { "id": "gpt-5.6-sol" },
            { "id": "text-embedding-3-small" }
        ]))
        .unwrap();
        let statuses = id_model_availability(&LlmProvider::OpenAI, &entries);
        assert_eq!(statuses.len(), provider_models(&LlmProvider::OpenAI).len());
        let available = |model: &str| {
            statuses
                .iter()
                .find(|status| status.model == model)
                .unwrap()
                .available
        };
        // Listed in the live model list.
        assert!(available("gpt-5.6-sol"));
        // Curated but not listed (retired / renamed / not granted).
        assert!(!available("gpt-6-astra"));
    }

    #[test]
    fn openai_report_probes_models_endpoint_with_bearer_key() {
        let server = MockHttpServer::serve_with(1, |_, request| {
            assert_eq!(request.request_line(), "GET /models HTTP/1.1");
            assert_eq!(request.header("authorization"), Some("Bearer test-key"));
            json_response(
                200,
                "OK",
                &serde_json::json!({
                    "data": [
                        { "id": "gpt-5.6-sol", "object": "model" },
                        { "id": "text-embedding-3-small", "object": "model" }
                    ]
                })
                .to_string(),
            )
        });
        let report = openai_chat_model_report("test-key", Some(server.base_url())).unwrap();
        assert_eq!(server.requests().len(), 1);
        assert_eq!(report.len(), provider_models(&LlmProvider::OpenAI).len());
        let available = |model: &str| {
            report
                .iter()
                .find(|status| status.model == model)
                .unwrap()
                .available
        };
        assert!(available("gpt-5.6-sol"));
        assert!(!available("gpt-4o-mini"));
    }

    #[test]
    fn anthropic_report_probes_models_endpoint_with_api_key_and_version() {
        let server = MockHttpServer::serve_with(1, |_, request| {
            assert_eq!(request.request_line(), "GET /models HTTP/1.1");
            assert_eq!(request.header("x-api-key"), Some("test-key"));
            assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
            json_response(
                200,
                "OK",
                &serde_json::json!({
                    "data": [
                        { "id": "claude-opus-5-5", "type": "model" },
                        { "id": "claude-sonnet-4-6", "type": "model" }
                    ]
                })
                .to_string(),
            )
        });
        let report = anthropic_chat_model_report("test-key", Some(server.base_url())).unwrap();
        assert_eq!(server.requests().len(), 1);
        assert_eq!(report.len(), provider_models(&LlmProvider::Anthropic).len());
        let available = |model: &str| {
            report
                .iter()
                .find(|status| status.model == model)
                .unwrap()
                .available
        };
        assert!(available("claude-opus-5-5"));
        assert!(available("claude-sonnet-4-6"));
        assert!(!available("claude-fable-5-1"));
    }

    #[test]
    fn openai_and_anthropic_reports_classify_auth_rate_limit_and_malformed() {
        let server = MockHttpServer::serve(vec![
            json_response(401, "Unauthorized", "{}"),
            json_response(429, "Too Many Requests", "{}"),
            json_response(200, "OK", "not json"),
            json_response(403, "Forbidden", "{}"),
            json_response(429, "Too Many Requests", "{}"),
            json_response(200, "OK", "not json"),
        ]);
        let probes: [ChatModelProbe; 2] = [openai_chat_model_report, anthropic_chat_model_report];
        for probe in probes {
            assert_eq!(
                probe("k", Some(server.base_url())),
                Err(ChatProbeError::InvalidApiKey)
            );
            assert_eq!(
                probe("k", Some(server.base_url())),
                Err(ChatProbeError::RateLimited)
            );
            assert_eq!(
                probe("k", Some(server.base_url())),
                Err(ChatProbeError::Malformed)
            );
        }
        server.join();
    }

    #[test]
    fn chat_model_report_dispatches_by_registry_id() {
        let server = MockHttpServer::serve(vec![json_response(
            200,
            "OK",
            &serde_json::json!({ "data": [{ "id": "gpt-5.6-sol" }] }).to_string(),
        )]);
        let report = chat_model_report(OPENAI_CHAT_PROVIDER_ID, "k", Some(server.base_url()))
            .expect("openai dispatch must probe");
        assert!(
            report
                .iter()
                .find(|status| status.model == "gpt-5.6-sol")
                .unwrap()
                .available
        );
        assert!(matches!(
            chat_model_report("cloud.other.chat", "k", None),
            Err(ChatProbeError::Unavailable(_))
        ));
        server.join();
    }
}

#[cfg(test)]
mod provider_slate_tests {
    use super::*;

    /// The expanded slate is one enum with one id per provider: config keys,
    /// catalog keys and frontend ids are the same string, so a provider can
    /// never be addressed by three different names.
    #[test]
    fn every_provider_has_a_unique_id_an_endpoint_and_a_catalog_it_serves() {
        let mut seen = std::collections::HashSet::new();
        for provider in LlmProvider::all() {
            assert!(
                seen.insert(provider.id()),
                "duplicate provider id {}",
                provider.id()
            );
            assert!(
                provider.default_base_url().starts_with("http"),
                "{} has no usable endpoint",
                provider.id()
            );
            let models = provider_models(provider);
            assert!(!models.is_empty(), "{} ships no models", provider.id());
            assert!(
                models.iter().any(|model| model == provider.default_model()),
                "{} default model is not in its catalog",
                provider.id()
            );
        }
        assert_eq!(seen.len(), LlmProvider::all().len());
    }

    /// The slate is built from one catalog snapshot: 24 providers must not each
    /// re-read `model-catalog.json`. Measured with the test-only read counter.
    #[test]
    fn slate_build_reads_the_catalog_once() {
        let before = crate::autopilot::catalog_reads();
        let catalog = crate::autopilot::load_catalog_cached();
        let after_load = crate::autopilot::catalog_reads();
        let _slate = provider_infos_with(None, &catalog);
        let after_slate = crate::autopilot::catalog_reads();
        assert!(
            after_load - before <= 1,
            "loading the catalog must be at most one read"
        );
        assert_eq!(
            after_slate, after_load,
            "building the whole slate must not re-read the catalog"
        );
    }

    #[test]
    fn slate_includes_models_discovered_for_the_given_catalog() {
        let mut catalog = crate::autopilot::ModelCatalog::default();
        catalog
            .providers
            .insert("groq".into(), vec!["a-live-groq-model".into()]);
        let slate = provider_infos_with(None, &catalog);
        let groq = slate
            .iter()
            .find(|entry| entry.id == "groq")
            .expect("groq is in the slate");
        assert!(groq.models.iter().any(|model| model == "a-live-groq-model"));
    }

    /// Every hosted gateway rides the one OpenAI-compatible adapter and is
    /// keyed to its own catalog; the native three and the local runtime do not.
    #[test]
    fn hosted_gateways_share_the_openai_compatible_adapter() {
        for provider in LlmProvider::all() {
            if provider.is_hosted_gateway() {
                assert!(provider.is_openai_compatible(), "{}", provider.id());
                assert_eq!(catalog_key(provider, None), provider.id());
                assert!(!crate::llm::is_loopback_endpoint(
                    provider.default_base_url()
                ));
            }
        }
        for native in [
            LlmProvider::OpenAI,
            LlmProvider::Anthropic,
            LlmProvider::Gemini,
            LlmProvider::Custom,
            LlmProvider::Local,
        ] {
            assert!(!native.is_hosted_gateway(), "{}", native.id());
        }
        assert!(LlmProvider::Custom.is_openai_compatible());
        assert!(LlmProvider::Local.is_openai_compatible());
        assert!(!LlmProvider::Anthropic.is_openai_compatible());
    }

    /// A free flag is a promise that a call costs nothing. Only providers whose
    /// documented free access needs no card get it; trial credits never do.
    #[test]
    fn free_flags_are_only_set_where_access_needs_no_payment() {
        let free = [
            (LlmProvider::Groq, "openai/gpt-oss-120b"),
            (LlmProvider::Cerebras, "gpt-oss-120b"),
            (LlmProvider::SambaNova, "Qwen3-32B"),
            (LlmProvider::Together, "meta-llama/Llama-Vision-Free"),
            (LlmProvider::SiliconFlow, "Qwen/Qwen3-8B"),
            (LlmProvider::Zhipu, "glm-4.5-flash"),
            (LlmProvider::Mistral, "mistral-small-latest"),
            (LlmProvider::OpenRouter, "deepseek/deepseek-chat-v3.2:free"),
        ];
        for (provider, model) in free {
            let info = model_info_for(&provider, model);
            assert!(
                info.free_tier_available,
                "{} · {model} should be free",
                provider.id()
            );
            assert!(
                info.cost_per_1m_tokens.is_none(),
                "{} · {model}",
                provider.id()
            );
        }
        let paid = [
            (LlmProvider::DeepSeek, "deepseek-chat"),
            (LlmProvider::Xai, "grok-4"),
            (LlmProvider::Perplexity, "sonar"),
            (LlmProvider::Qwen, "qwen3-max"),
            (LlmProvider::HuggingFace, "deepseek-ai/DeepSeek-V3-0324"),
            (
                LlmProvider::Fireworks,
                "accounts/fireworks/models/deepseek-v3",
            ),
            (LlmProvider::Novita, "deepseek/deepseek-v3"),
            (LlmProvider::Hyperbolic, "deepseek-ai/DeepSeek-V3"),
            (LlmProvider::Moonshot, "kimi-k2-0905-preview"),
            (LlmProvider::Minimax, "MiniMax-M2"),
            (LlmProvider::DeepInfra, "deepseek-ai/DeepSeek-V3"),
            (LlmProvider::OpenRouter, "anthropic/claude-sonnet-4.5"),
        ];
        for (provider, model) in paid {
            let info = model_info_for(&provider, model);
            assert!(
                !info.free_tier_available,
                "{} · {model} must not look free",
                provider.id()
            );
        }
    }

    /// Only an enabled provider with a key on file may be probed for its live
    /// catalog: no credential, no request.
    #[test]
    fn only_enabled_keyed_gateways_are_probed() {
        let mut config = LlmConfig::default();
        for (provider, key, enabled) in [
            (LlmProvider::Groq, Some("g-key"), true),
            (LlmProvider::DeepSeek, Some("d-key"), false),
            (LlmProvider::Cerebras, None, true),
            (LlmProvider::OpenAI, Some("o-key"), true),
        ] {
            config.providers.insert(
                provider.clone(),
                LlmProviderConfig {
                    provider,
                    api_key: key.map(str::to_string),
                    model: String::new(),
                    enabled,
                    base_url: None,
                },
            );
        }
        let endpoints = gateway_endpoints(&config);
        assert_eq!(endpoints.len(), 1, "only Groq is enabled with a key");
        assert_eq!(endpoints[0].provider_id, "groq");
        assert_eq!(endpoints[0].base_url, LlmProvider::Groq.default_base_url());
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn legacy_openrouter_config_becomes_its_own_provider() {
        // OpenRouter used to be folded into Custom. It is a real provider now,
        // and an old config's key/model must survive the upgrade intact.
        // Keys match what save_llm_config actually writes (snake_case).
        let legacy = r#"{
            "active_provider": "openrouter",
            "providers": {
                "openrouter": {
                    "provider": "openrouter",
                    "api_key": "sk-or-test",
                    "model": "openai/gpt-4o",
                    "enabled": true
                }
            }
        }"#;
        let dir = std::env::temp_dir().join("nexora_llm_migration_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("llm_config.json");
        std::fs::write(&path, legacy).unwrap();

        let config = load_config(&path);
        let _ = std::fs::remove_file(&path);

        // The whole config must NOT have reset to defaults.
        assert_eq!(config.active_provider, LlmProvider::OpenRouter);
        let cfg = config
            .providers
            .get(&LlmProvider::OpenRouter)
            .expect("openrouter entry must survive after migration");
        assert_eq!(cfg.model, "openai/gpt-4o");
        assert!(cfg.enabled);
        // No Base URL was stored: the provider default (OpenRouter's own
        // endpoint) applies, so the call can only go to OpenRouter.
        assert_eq!(cfg.base_url, None);
        assert_eq!(
            LlmProvider::OpenRouter.default_base_url(),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(cfg.api_key.as_deref(), Some("sk-or-test"));
    }

    #[test]
    fn modern_config_loads_unchanged() {
        // Saved by the old frontend: camelCase apiKey inside the entry.
        let modern = r#"{
            "active_provider": "gemini",
            "providers": {
                "gemini": {
                    "provider": "gemini",
                    "apiKey": "g-key",
                    "model": "gemini-2.0-flash",
                    "enabled": true,
                    "base_url": null
                }
            }
        }"#;
        let dir = std::env::temp_dir().join("nexora_llm_migration_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("llm_config_modern.json");
        std::fs::write(&path, modern).unwrap();

        let config = load_config(&path);
        let _ = std::fs::remove_file(&path);

        assert_eq!(config.active_provider, LlmProvider::Gemini);
        let cfg = config
            .providers
            .get(&LlmProvider::Gemini)
            .expect("gemini entry");
        assert_eq!(cfg.api_key.as_deref(), Some("g-key"));
    }
}

// ---------------------------------------------------------------------------
// External URL opener (used by AI Settings "Get API key" links)
// ---------------------------------------------------------------------------

/// Validate that a URL is safe to hand to the OS browser handler.
///
/// Only plain `https://` URLs are accepted: this command is invoked from the
/// UI, so a crafted value could otherwise reach shell handlers (file://,
/// cmd:, javascript: and friends are rejected here).
fn validate_external_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if !trimmed.to_ascii_lowercase().starts_with("https://") {
        return Err(format!("only https:// URLs are allowed, got: {trimmed}"));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | '<' | '>'))
    {
        return Err("URL contains forbidden characters".into());
    }
    Ok(trimmed.to_string())
}

/// Open an https URL in the user's default browser ("Get API key" links).
#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let safe = validate_external_url(&url)?;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Start-Process -FilePath '{}'", safe),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("failed to open browser: {error}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("xdg-open")
            .arg(&safe)
            .spawn()
            .map_err(|error| format!("failed to open browser: {error}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod external_url_tests {
    use super::validate_external_url;

    #[test]
    fn accepts_https_url() {
        assert!(validate_external_url("https://aistudio.google.com/apikey").is_ok());
    }

    #[test]
    fn rejects_non_https_schemes() {
        assert!(validate_external_url("http://example.com").is_err());
        assert!(validate_external_url("file:///C:/Windows/System32").is_err());
        assert!(validate_external_url("cmd:/start calc").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn rejects_shell_metacharacters() {
        assert!(validate_external_url("https://example.com/?a=' quote").is_err());
        assert!(validate_external_url("https://example.com/?a=\"dquote").is_err());
        assert!(validate_external_url("https://example.com/?a=b c d").is_err());
        assert!(validate_external_url("https://example.com/<x>").is_err());
    }

    #[test]
    fn trims_surrounding_whitespace() {
        assert_eq!(
            validate_external_url("  https://aistudio.google.com  ").unwrap(),
            "https://aistudio.google.com"
        );
    }
}

#[cfg(test)]
mod config_compat_tests {
    use super::{LlmConfig, LlmProvider, load_config, write_config_file};

    /// The frontend sends camelCase keys (activeProvider / apiKey / baseUrl).
    /// Saving must accept them instead of failing on missing `active_provider`.
    #[test]
    fn frontend_camelcase_config_deserializes() {
        let payload = r#"{
            "activeProvider": "gemini",
            "providers": {
                "gemini": {
                    "provider": "gemini",
                    "apiKey": "AIza-test",
                    "model": "gemini-2.0-flash",
                    "enabled": true
                },
                "custom": {
                    "provider": "custom",
                    "apiKey": "nvapi-test",
                    "model": "meta/llama-3.1-8b-instruct",
                    "enabled": false,
                    "baseUrl": "https://integrate.api.nvidia.com/v1"
                }
            }
        }"#;
        let config: LlmConfig =
            serde_json::from_str(payload).expect("camelCase payload must parse");
        assert!(matches!(config.active_provider, LlmProvider::Gemini));
        let gemini = config
            .providers
            .get(&LlmProvider::Gemini)
            .expect("gemini entry");
        assert_eq!(gemini.api_key.as_deref(), Some("AIza-test"));
        assert!(gemini.enabled);
        let custom = config
            .providers
            .get(&LlmProvider::Custom)
            .expect("custom entry");
        assert_eq!(
            custom.base_url.as_deref(),
            Some("https://integrate.api.nvidia.com/v1")
        );
    }

    /// Saving must create missing parent directories (first-run config dir).
    #[test]
    fn save_creates_missing_parent_dirs_and_roundtrips() {
        let root = std::env::temp_dir().join("nexora_llm_save_test");
        let _ = std::fs::remove_dir_all(&root);
        let path = root.join("nested").join("deeper").join("llm_config.json");
        write_config_file(&path, &LlmConfig::default()).expect("write must create dirs");
        assert!(path.exists());
        let loaded = load_config(&path);
        let _ = std::fs::remove_dir_all(&root);
        assert!(matches!(loaded.active_provider, LlmProvider::OpenAI));
    }
}

#[cfg(test)]
mod canonical_config_tests {
    use super::{LlmProvider, canonical_config_value};

    /// The exact failure from the field: both spellings of every key in one
    /// payload (mixed legacy data + camelCase struct default_href) used to
    /// fail with `duplicate field active_provider`.
    #[test]
    fn mixed_spellings_and_duplicate_keys_parse() {
        let payload = serde_json::json!({
            "activeProvider": "gemini",
            "active_provider": "gemini",
            "providers": {
                "gemini": {
                    "provider": "gemini",
                    "apiKey": "AIza-test",
                    "api_key": "AIza-legacy",
                    "model": "gemini-2.0-flash",
                    "enabled": true
                }
            }
        });
        let config = canonical_config_value(payload).expect("mixed payload must parse");
        assert!(matches!(config.active_provider, LlmProvider::Gemini));
        let gemini = config.providers.get(&LlmProvider::Gemini).expect("gemini");
        assert_eq!(gemini.api_key.as_deref(), Some("AIza-test"));
    }

    /// The corrupted slot from the field: gemini key/container holding
    /// provider=openai + gpt-4o. Map key wins, model resets to Gemini default.
    #[test]
    fn corrupt_provider_tag_is_repaired() {
        let payload = serde_json::json!({
            "activeProvider": "gemini",
            "providers": {
                "gemini": {
                    "provider": "openai",
                    "apiKey": "AQ.test-key-placeholder-DO-NOT-COMMIT-REAL-KEYS",
                    "model": "gpt-4o",
                    "enabled": true
                }
            }
        });
        let config = canonical_config_value(payload).expect("corrupt payload must parse");
        let gemini = config.providers.get(&LlmProvider::Gemini).expect("gemini");
        assert!(matches!(gemini.provider, LlmProvider::Gemini));
        assert_eq!(gemini_model_for_test(gemini), "gemini-3.5-flash");
        assert!(gemini.enabled);
    }

    fn gemini_model_for_test(cfg: &super::LlmProviderConfig) -> &str {
        cfg.model.as_str()
    }
}

#[cfg(test)]
mod local_provider_tests {
    use super::*;

    /// A config saved with a local provider persists the exact tag, model
    /// and loopback base URL without any key requirement.
    #[test]
    fn local_provider_round_trips_through_canonical_config() {
        let payload = serde_json::json!({
            "activeProvider": "local",
            "providers": {
                "local": {
                    "provider": "local",
                    "model": "qwen2.5-coder:7b",
                    "baseUrl": "http://localhost:11434/v1",
                    "enabled": true
                }
            }
        });
        let config = canonical_config_value(payload).expect("local payload must parse");
        assert!(matches!(config.active_provider, LlmProvider::Local));
        let local = config
            .providers
            .get(&LlmProvider::Local)
            .expect("local entry");
        assert!(matches!(local.provider, LlmProvider::Local));
        assert_eq!(local.model, "qwen2.5-coder:7b");
        assert_eq!(local.base_url.as_deref(), Some("http://localhost:11434/v1"));
    }

    /// The offline provider must qualify for the fallback chain with neither
    /// an API key nor a URL — being enabled is the entire configuration.
    #[test]
    fn local_provider_enters_fallback_chain_without_key_or_url() {
        let config = LlmConfig {
            paid_fallback_approved: false,
            smart_auto: false,
            active_provider: LlmProvider::Gemini,
            providers: [
                (
                    LlmProvider::Gemini,
                    LlmProviderConfig {
                        provider: LlmProvider::Gemini,
                        api_key: Some("k".into()),
                        model: "gemini-3.5-flash".into(),
                        enabled: true,
                        base_url: None,
                    },
                ),
                (
                    LlmProvider::Local,
                    LlmProviderConfig {
                        provider: LlmProvider::Local,
                        api_key: None,
                        model: "qwen2.5-coder:7b".into(),
                        enabled: true,
                        base_url: None,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            auto_switch_on_quota_hit: true,
        };
        let chain = ranked_fallback_configs(&config);
        assert!(
            chain
                .iter()
                .any(|c| matches!(c.provider, LlmProvider::Local))
        );
    }

    #[test]
    fn loopback_custom_retains_selected_model_and_never_falls_back_to_cloud() {
        let mut config = LlmConfig {
            active_provider: LlmProvider::Custom,
            ..Default::default()
        };
        config.providers.insert(
            LlmProvider::Custom,
            LlmProviderConfig {
                provider: LlmProvider::Custom,
                api_key: None,
                model: "my-loaded-coder".into(),
                enabled: true,
                base_url: Some("http://127.0.0.1:1234/v1".into()),
            },
        );
        config.providers.insert(
            LlmProvider::Gemini,
            LlmProviderConfig {
                provider: LlmProvider::Gemini,
                api_key: Some("configured".into()),
                model: "chosen-cloud-model".into(),
                enabled: true,
                base_url: None,
            },
        );
        let chain = ranked_fallback_configs(&config);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].provider, LlmProvider::Custom);
        assert_eq!(chain[0].model, "my-loaded-coder");
        config.active_provider = LlmProvider::Gemini;
        let chain = ranked_fallback_configs(&config);
        assert_eq!(chain[0].model, "chosen-cloud-model");
    }

    #[test]
    fn image_turns_route_to_a_vision_provider_before_a_text_endpoint() {
        let mut config = LlmConfig {
            active_provider: LlmProvider::Custom,
            ..Default::default()
        };
        config.providers.insert(
            LlmProvider::Custom,
            LlmProviderConfig {
                provider: LlmProvider::Custom,
                api_key: Some("nvidia-key".into()),
                model: "nvidia/nemotron-3-ultra".into(),
                enabled: true,
                base_url: Some("https://integrate.api.nvidia.com/v1".into()),
            },
        );
        config.providers.insert(
            LlmProvider::Gemini,
            LlmProviderConfig {
                provider: LlmProvider::Gemini,
                api_key: Some("gemini-key".into()),
                model: "gemini-3.5-flash".into(),
                enabled: true,
                base_url: None,
            },
        );
        config.auto_switch_on_quota_hit = true;

        let image = ChatRequest {
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: "what is this?".into(),
            }],
            max_tokens: Some(200),
            temperature: None,
            images: vec![ChatImage {
                mime_type: "image/png".into(),
                data_base64: "QUJD".into(),
            }],
        };
        let fresh = crate::chat_router::ChatHealth::default();
        let vision = crate::chat_router::plan(&config, &image, &fresh, 1);
        assert_eq!(vision.routes[0].capability.provider, LlmProvider::Gemini);
        assert!(
            !vision
                .routes
                .iter()
                .any(|route| route.capability.provider == LlmProvider::Custom),
            "a text-only custom endpoint must not receive an image"
        );

        // Same endpoint, now serving a vision model: it is a legitimate route.
        config
            .providers
            .get_mut(&LlmProvider::Custom)
            .unwrap()
            .model = "llava:13b".into();
        let custom_vision = crate::chat_router::plan(&config, &image, &fresh, 1);
        assert!(
            custom_vision
                .routes
                .iter()
                .any(|route| route.capability.provider == LlmProvider::Custom)
        );

        let text_request = ChatRequest {
            messages: image.messages.clone(),
            max_tokens: Some(200),
            temperature: None,
            images: Vec::new(),
        };
        let text = crate::chat_router::plan(&config, &text_request, &fresh, 1);
        assert_eq!(text.routes[0].capability.provider, LlmProvider::Custom);

        // A whitespace key is not a configured provider.
        config
            .providers
            .get_mut(&LlmProvider::Gemini)
            .unwrap()
            .api_key = Some("  ".into());
        let keyless_vision = crate::chat_router::plan(&config, &image, &fresh, 1);
        assert_eq!(
            keyless_vision.routes[0].capability.provider,
            LlmProvider::Custom
        );
    }

    #[test]
    fn keyless_loopback_url_validation_rejects_remote_and_credential_urls() {
        assert!(is_loopback_endpoint("http://127.0.0.1:1234/v1"));
        assert!(is_loopback_endpoint("http://[::1]:1234/v1"));
        assert!(!is_loopback_endpoint(
            "http://127.0.0.1.attacker.example/v1"
        ));
        assert!(!is_loopback_endpoint("http://user:pass@127.0.0.1:1234/v1"));
    }

    /// Disabled local stays out of the chain.
    #[test]
    fn disabled_local_skips_fallback_chain() {
        let config = LlmConfig {
            paid_fallback_approved: false,
            smart_auto: false,
            active_provider: LlmProvider::Gemini,
            providers: [
                (
                    LlmProvider::Gemini,
                    LlmProviderConfig {
                        provider: LlmProvider::Gemini,
                        api_key: Some("k".into()),
                        model: "gemini-3.5-flash".into(),
                        enabled: true,
                        base_url: None,
                    },
                ),
                (
                    LlmProvider::Local,
                    LlmProviderConfig {
                        provider: LlmProvider::Local,
                        api_key: None,
                        model: "qwen2.5-coder:7b".into(),
                        enabled: false,
                        base_url: None,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            auto_switch_on_quota_hit: true,
        };
        let chain = ranked_fallback_configs(&config);
        assert!(
            !chain
                .iter()
                .any(|c| matches!(c.provider, LlmProvider::Local))
        );
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    fn custom_config(base_url: String) -> LlmConfig {
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            LlmProvider::Custom,
            LlmProviderConfig {
                provider: LlmProvider::Custom,
                api_key: None,
                model: "mock-streamer".into(),
                enabled: true,
                base_url: Some(base_url),
            },
        );
        LlmConfig {
            paid_fallback_approved: false,
            smart_auto: false,
            active_provider: LlmProvider::Custom,
            providers,
            auto_switch_on_quota_hit: false,
        }
    }

    fn one_turn() -> ChatRequest {
        ChatRequest {
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: "neon car?".into(),
            }],
            max_tokens: Some(64),
            temperature: Some(0.2),
            images: Vec::new(),
        }
    }

    #[test]
    fn attached_images_reach_each_vision_provider_in_its_own_shape() {
        let mut request = one_turn();
        request.images = vec![ChatImage {
            mime_type: "image/png".into(),
            data_base64: "AAAA".into(),
        }];

        let openai = openai_request_messages(&request);
        assert_eq!(openai[0]["content"][0]["text"], "neon car?");
        assert_eq!(openai[0]["content"][1]["type"], "image_url");
        assert!(
            openai[0]["content"][1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );

        let (contents, _) = gemini_contents(&request.messages, &request.images);
        assert_eq!(contents[0].parts.len(), 2);
        assert_eq!(
            contents[0].parts[1].inline_data.as_ref().unwrap().mime_type,
            "image/png"
        );

        let (_, turns) = anthropic_messages_with_images(&request.messages, &request.images);
        assert_eq!(turns[0].content[0]["text"], "neon car?");
        assert_eq!(turns[0].content[1]["type"], "image");
        assert_eq!(turns[0].content[1]["source"]["media_type"], "image/png");
    }

    /// Every provider names the same delta differently; all three shapes must
    /// be understood, and a frame without text must yield nothing (role-only
    /// and usage-only frames are normal in all three APIs).
    #[test]
    fn each_provider_delta_shape_is_understood() {
        let openai = r#"{"choices":[{"delta":{"content":"Hi"}}]}"#;
        let anthropic = r#"{"type":"content_block_delta","delta":{"text":"Hi"}}"#;
        let gemini = r#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]}}]}"#;
        for provider in [LlmProvider::OpenAI, LlmProvider::Custom, LlmProvider::Local] {
            assert_eq!(sse_delta(&provider, openai).as_deref(), Some("Hi"));
        }
        assert_eq!(
            sse_delta(&LlmProvider::Anthropic, anthropic).as_deref(),
            Some("Hi")
        );
        assert_eq!(
            sse_delta(&LlmProvider::Gemini, gemini).as_deref(),
            Some("Hi")
        );
        assert_eq!(
            sse_delta(
                &LlmProvider::OpenAI,
                r#"{"choices":[{"delta":{"role":"assistant"}}]}"#
            ),
            None
        );
        assert_eq!(sse_delta(&LlmProvider::OpenAI, "not json"), None);
    }

    /// The whole point: text is handed to the caller as it arrives, not after
    /// the reply is complete.
    #[test]
    fn a_streamed_reply_arrives_token_by_token() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Neon \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"car \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ready\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let server = test_support::MockHttpServer::serve(vec![test_support::response(
            "HTTP/1.1 200 OK",
            &[("Content-Type", "text/event-stream")],
            body.as_bytes(),
        )]);
        let config = custom_config(format!("{}/v1", server.base_url()));
        let mut seen: Vec<String> = Vec::new();
        let mut emitted = false;
        let response = tauri::async_runtime::block_on(chat_stream(
            &config,
            one_turn(),
            &mut |text: &str| seen.push(text.to_string()),
            &mut emitted,
            None,
        ))
        .expect("stream");
        assert_eq!(
            seen,
            vec!["Neon ", "car ", "ready"],
            "one callback per delta"
        );
        assert_eq!(response.content, "Neon car ready");
        assert!(emitted);
        server.join();
    }

    /// Stop must abort a reply even before the first token: the flag is
    /// checked before the request is sent, so a Stop pressed during setup does
    /// not still cost a provider call.
    #[test]
    fn a_cancelled_stream_never_reaches_the_provider() {
        let config = custom_config("http://127.0.0.1:1/v1".to_string());
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        let mut seen: Vec<String> = Vec::new();
        let mut emitted = false;
        let error = tauri::async_runtime::block_on(chat_stream(
            &config,
            one_turn(),
            &mut |text: &str| seen.push(text.to_string()),
            &mut emitted,
            Some(&cancelled),
        ))
        .expect_err("a cancelled run must not start");
        assert_eq!(error.error_type, "cancelled");
        assert!(seen.is_empty());
        assert!(!emitted);
    }

    /// `cancel_llm_run` is the stop signal the Stop button sends: it flips the
    /// flag for the registered run and nothing else.
    #[test]
    fn cancel_llm_run_flips_only_its_own_flag() {
        let mine = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        {
            let mut runs = active_streams().lock().unwrap();
            runs.insert("run-mine".into(), mine.clone());
            runs.insert("run-other".into(), other.clone());
        }
        cancel_llm_run("run-mine".into());
        assert!(mine.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!other.load(std::sync::atomic::Ordering::Relaxed));
        let mut runs = active_streams().lock().unwrap();
        runs.remove("run-mine");
        runs.remove("run-other");
    }

    /// A server that ignores `stream: true` must be reported as such, so the
    /// command can fall back to the blocking call instead of losing the reply.
    #[test]
    fn a_reply_without_a_stream_is_reported_for_fallback() {
        let server = test_support::MockHttpServer::serve(vec![test_support::json_response(
            200,
            "OK",
            r#"{"choices":[{"message":{"content":"whole answer"}}]}"#,
        )]);
        let config = custom_config(format!("{}/v1", server.base_url()));
        let mut seen: Vec<String> = Vec::new();
        let mut emitted = false;
        let error = tauri::async_runtime::block_on(chat_stream(
            &config,
            one_turn(),
            &mut |text: &str| seen.push(text.to_string()),
            &mut emitted,
            None,
        ))
        .expect_err("a JSON reply is not a stream");
        assert_eq!(error.error_type, "stream_unsupported");
        assert!(seen.is_empty(), "no delta may be invented for a non-stream");
        server.join();
    }
}
