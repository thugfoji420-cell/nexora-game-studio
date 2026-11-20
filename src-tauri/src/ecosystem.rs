//! The universal AI ecosystem registry.
//!
//! `llm.rs` calls 24 chat providers through one adapter. The rest of the world's
//! AI is not one adapter: coding agents, local runtimes, image/video/audio/3D
//! generators and search tools each speak their own protocol. This module is the
//! single honest inventory of both — platforms *and* the individual models they
//! publish — so the Providers page can show what exists, what NEXORA can really
//! call today, and what it cannot (yet).
//!
//! Non-negotiable rules for every entry here:
//!  * `FullyIntegrated` is reserved for routes this app can actually send a
//!    request on today — the chat providers, through `llm.rs`.
//!  * Media models are *cataloged*, never routed. NEXORA has no image/video/
//!    audio/3D request pipeline yet, so `chat_selectable` is false for them and
//!    their integration status says so.
//!  * `LiveRequestVerified` is only ever written for a route this app has
//!    genuinely exercised. Everything researched from official documentation is
//!    `DeclaredCapability`; a version we could not pin down is
//!    `SeededUnverified`.
//!  * No price is invented: unknown terms are `Unknown`, never `Free`.
//!  * A subscription-only product with no public API (Midjourney, Udio, Suno)
//!    is listed as exactly that, with no invented models.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::llm::{self, LlmProvider};

// ---------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------

/// What kind of thing a platform is. A coding agent is not a model provider, a
/// local runtime is not a hosted API, and an image generator is not a chat
/// endpoint — the category is what keeps the UI from implying otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EcosystemCategory {
    ChatProvider,
    Gateway,
    CodingAgent,
    LocalRuntime,
    ImageGeneration,
    VideoGeneration,
    AudioSpeech,
    ThreeD,
    SearchResearch,
    Document,
}

impl EcosystemCategory {
    pub fn label(self) -> &'static str {
        match self {
            EcosystemCategory::ChatProvider => "Model provider",
            EcosystemCategory::Gateway => "Gateway / router",
            EcosystemCategory::CodingAgent => "Coding agent",
            EcosystemCategory::LocalRuntime => "Local runtime",
            EcosystemCategory::ImageGeneration => "Image generation",
            EcosystemCategory::VideoGeneration => "Video generation",
            EcosystemCategory::AudioSpeech => "Audio & speech",
            EcosystemCategory::ThreeD => "3D generation",
            EcosystemCategory::SearchResearch => "Search & research",
            EcosystemCategory::Document => "Document & OCR",
        }
    }
}

/// The Phase-12 integration classes (A–J), verbatim in spirit: what NEXORA has
/// actually built for this platform, not what the platform could theoretically
/// do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationStatus {
    /// A — a real request path exists and is used by the app.
    FullyIntegrated,
    /// B — real catalog discovery, inference connection not complete.
    CatalogIntegrated,
    /// C — authentication/endpoint connection verified.
    ConnectionVerified,
    /// D — a permitted live request completed.
    LiveRequestVerified,
    /// E — only some functionality implemented.
    PartiallyIntegrated,
    /// F — discovered, correct adapter not written yet.
    AvailableForIntegration,
    /// G — an application/client, not a provider API.
    UiCliPlatform,
    /// H — a generation service that needs its own media adapter.
    SpecializedService,
    /// I — a specific technical/access blocker.
    Blocked,
    /// J — no legitimate integration path identified.
    Unsupported,
}

impl IntegrationStatus {
    pub fn label(self) -> &'static str {
        match self {
            IntegrationStatus::FullyIntegrated => "Integrated",
            IntegrationStatus::CatalogIntegrated => "Catalog only",
            IntegrationStatus::ConnectionVerified => "Connection verified",
            IntegrationStatus::LiveRequestVerified => "Live request verified",
            IntegrationStatus::PartiallyIntegrated => "Partially integrated",
            IntegrationStatus::AvailableForIntegration => "Available for integration",
            IntegrationStatus::UiCliPlatform => "App / CLI (not an API)",
            IntegrationStatus::SpecializedService => "Specialized media API",
            IntegrationStatus::Blocked => "Blocked",
            IntegrationStatus::Unsupported => "No public API",
        }
    }
}

/// The one status the UI shows. It consolidates the integration class into the
/// only question a user asks — *can NEXORA actually execute something here?*
///
/// This exists because counting "integrated" by integration class overstated
/// reach: a documented media API (catalog-only) is not an integration. One
/// vocabulary, derived, so the badge and the count can never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    /// A real request path exists in NEXORA today and can be executed.
    LiveCallable,
    /// A real API, cataloged only — no adapter is written yet.
    CatalogOnly,
    /// An application/CLI, not a callable API.
    PlatformOnly,
    /// Reachable API but nothing is wired on our side (setup needed).
    NeedsSetup,
    /// Access or policy blocker.
    Blocked,
    /// No public API / retired.
    Unavailable,
}

impl Availability {
    pub fn label(self) -> &'static str {
        match self {
            Availability::LiveCallable => "Live callable",
            Availability::CatalogOnly => "Catalog only",
            Availability::PlatformOnly => "App / CLI only",
            Availability::NeedsSetup => "Needs setup",
            Availability::Blocked => "Blocked",
            Availability::Unavailable => "No public API",
        }
    }

    /// Map the integration class onto the one user-facing status.
    pub fn of(integration: IntegrationStatus) -> Self {
        match integration {
            IntegrationStatus::FullyIntegrated
            | IntegrationStatus::ConnectionVerified
            | IntegrationStatus::LiveRequestVerified
            | IntegrationStatus::PartiallyIntegrated => Availability::LiveCallable,
            IntegrationStatus::CatalogIntegrated | IntegrationStatus::SpecializedService => {
                Availability::CatalogOnly
            }
            IntegrationStatus::UiCliPlatform => Availability::PlatformOnly,
            IntegrationStatus::AvailableForIntegration => Availability::NeedsSetup,
            IntegrationStatus::Blocked => Availability::Blocked,
            IntegrationStatus::Unsupported => Availability::Unavailable,
        }
    }
}

/// Phase-5 verification taxonomy. Deliberately separate from the integration
/// class: a platform can be integrated while its live route is still unverified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    LiveRequestVerified,
    ConnectionVerified,
    OfficialCatalogVerified,
    DeclaredCapability,
    SeededUnverified,
    Unavailable,
    InvalidModel,
    AuthRequired,
    Cooldown,
    Blocked,
    Deprecated,
}

impl Verification {
    pub fn label(self) -> &'static str {
        match self {
            Verification::LiveRequestVerified => "live request verified",
            Verification::ConnectionVerified => "connection verified",
            Verification::OfficialCatalogVerified => "official catalog",
            Verification::DeclaredCapability => "documented capability",
            Verification::SeededUnverified => "seeded — unverified",
            Verification::Unavailable => "unavailable",
            Verification::InvalidModel => "invalid model id",
            Verification::AuthRequired => "needs credentials",
            Verification::Cooldown => "cooling down",
            Verification::Blocked => "blocked",
            Verification::Deprecated => "deprecated",
        }
    }
}

/// What a model costs *per the source we have*. Trial credits and signup
/// balances are not a free tier, so they land in `Paid`/`Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostClass {
    Free,
    FreeTier,
    Paid,
    Unknown,
}

impl CostClass {
    pub fn label(self) -> &'static str {
        match self {
            CostClass::Free => "free",
            CostClass::FreeTier => "free tier",
            CostClass::Paid => "paid",
            CostClass::Unknown => "price unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    Video,
    Audio,
    ThreeD,
    Search,
    Document,
    Embedding,
}

impl Modality {
    pub fn label(self) -> &'static str {
        match self {
            Modality::Text => "Text & reasoning",
            Modality::Image => "Image",
            Modality::Video => "Video",
            Modality::Audio => "Audio & speech",
            Modality::ThreeD => "3D",
            Modality::Search => "Search & research",
            Modality::Document => "Document",
            Modality::Embedding => "Embedding & rerank",
        }
    }
}

// ---------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------

/// One platform / product / service in the ecosystem.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformEntry {
    pub id: String,
    pub name: String,
    pub category: EcosystemCategory,
    pub category_label: String,
    pub subcategory: String,
    pub description: String,
    pub website: String,
    pub docs_url: Option<String>,
    pub integration: IntegrationStatus,
    pub integration_label: String,
    /// Derived, single user-facing status (see [`Availability`]).
    pub availability: Availability,
    pub availability_label: String,
    pub api_available: bool,
    pub api_protocol: Option<String>,
    pub endpoint: Option<String>,
    pub auth: Option<String>,
    pub catalog_source: Option<String>,
    pub free_tier: bool,
    pub cost: CostClass,
    pub verification: Verification,
    pub verification_label: String,
    pub local: bool,
    /// Set only for the 24 providers `llm.rs` can actually chat with.
    pub chat_provider_id: Option<String>,
    pub capabilities: Vec<String>,
    pub notes: Option<String>,
}

impl PlatformEntry {
    fn new(
        id: &str,
        name: &str,
        category: EcosystemCategory,
        subcategory: &str,
        description: &str,
        website: &str,
        integration: IntegrationStatus,
    ) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            category,
            category_label: category.label().to_string(),
            subcategory: subcategory.to_string(),
            description: description.to_string(),
            website: website.to_string(),
            docs_url: None,
            integration,
            integration_label: integration.label().to_string(),
            availability: Availability::of(integration),
            availability_label: Availability::of(integration).label().to_string(),
            api_available: false,
            api_protocol: None,
            endpoint: None,
            auth: None,
            catalog_source: None,
            free_tier: false,
            cost: CostClass::Unknown,
            verification: Verification::DeclaredCapability,
            verification_label: Verification::DeclaredCapability.label().to_string(),
            local: false,
            chat_provider_id: None,
            capabilities: Vec::new(),
            notes: None,
        }
    }

    fn docs(mut self, url: &str) -> Self {
        self.docs_url = Some(url.to_string());
        self
    }

    /// The platform has a real, documented HTTP API.
    fn api(mut self, protocol: &str, endpoint: &str, auth: &str) -> Self {
        self.api_available = true;
        self.api_protocol = Some(protocol.to_string());
        self.endpoint = Some(endpoint.to_string());
        self.auth = Some(auth.to_string());
        self
    }

    fn catalog(mut self, source: &str) -> Self {
        self.catalog_source = Some(source.to_string());
        self
    }

    fn free_tier(mut self, evidence: &str) -> Self {
        self.free_tier = true;
        self.cost = CostClass::FreeTier;
        self.notes = Some(match self.notes {
            Some(note) => format!("{note} Free access: {evidence}."),
            None => format!("Free access: {evidence}."),
        });
        self
    }

    fn cost(mut self, cost: CostClass) -> Self {
        self.cost = cost;
        self
    }

    fn verify(mut self, verification: Verification) -> Self {
        self.verification = verification;
        self.verification_label = verification.label().to_string();
        self
    }

    fn caps(mut self, capabilities: &[&str]) -> Self {
        self.capabilities = capabilities.iter().map(|cap| cap.to_string()).collect();
        self
    }

    fn note(mut self, note: &str) -> Self {
        self.notes = Some(note.to_string());
        self
    }

    fn local(mut self) -> Self {
        self.local = true;
        self
    }

    /// Link the platform to the `LlmProvider` id `llm.rs` chats through.
    fn chat(mut self, provider_id: &str) -> Self {
        self.chat_provider_id = Some(provider_id.to_string());
        self
    }
}

/// One model (or model family) a platform publishes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub provider_id: String,
    pub provider_name: String,
    pub modality: Modality,
    pub modality_label: String,
    /// What the model can actually do — "coding", "text-to-video", "stt", ...
    pub tasks: Vec<String>,
    pub cost: CostClass,
    pub cost_label: String,
    pub free_evidence: Option<String>,
    pub price_note: Option<String>,
    pub verification: Verification,
    pub verification_label: String,
    /// Where this row came from: curated slate, official docs, live discovery.
    pub source: String,
    pub api: String,
    pub endpoint: Option<String>,
    /// True only for ids the Dashboard model selector can route a chat to.
    pub chat_selectable: bool,
    pub note: Option<String>,
}

/// Everything the Providers page needs for its ecosystem view.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EcosystemSnapshot {
    pub platforms: Vec<PlatformEntry>,
    pub models: Vec<ModelEntry>,
    pub counts: EcosystemCounts,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EcosystemCounts {
    pub platforms: usize,
    pub chat_providers: usize,
    pub gateways: usize,
    pub coding_agents: usize,
    pub local_runtimes: usize,
    pub specialized_platforms: usize,
    /// Platforms with a request path NEXORA can really execute today.
    pub live_callable_platforms: usize,
    /// Real API, cataloged only — no adapter written yet.
    pub catalog_only_platforms: usize,
    /// Applications/CLIs that are not a callable API.
    pub platform_only_platforms: usize,
    /// Reachable API, nothing wired on our side.
    pub needs_setup_platforms: usize,
    pub blocked_platforms: usize,
    pub unavailable_platforms: usize,
    pub models: usize,
    pub chat_models: usize,
    pub media_models: usize,
    pub free_models: usize,
    pub paid_models: usize,
    pub free_tier_models: usize,
    pub unknown_cost_models: usize,
}

// ---------------------------------------------------------------------------
// Chat providers — generated, so the registry can never drift from llm.rs
// ---------------------------------------------------------------------------

/// Free, no-card API access per provider, as the provider documents it. This is
/// the same conservative view `model_info_for` encodes per model.
fn chat_platform(provider: &LlmProvider) -> PlatformEntry {
    let free_models: Vec<String> = llm::provider_models(provider)
        .into_iter()
        .filter(|model| llm::model_info_for(provider, model).free_tier_available)
        .collect();

    let subcategory = match provider {
        LlmProvider::Local => "offline engine",
        LlmProvider::Custom => "any OpenAI-compatible endpoint",
        provider if provider.is_hosted_gateway() => "hosted gateway",
        _ => "direct provider",
    };

    let description = match provider {
        LlmProvider::OpenRouter => {
            "Aggregator: one key, hundreds of models from every major lab. Its public /models catalog is read without a key, so the full free + paid slate is discoverable."
        }
        LlmProvider::Custom => {
            "Any OpenAI-compatible endpoint: NVIDIA NIM, LiteLLM, OmniRoute, Kilo/Cline gateways, LM Studio, vLLM, your own server."
        }
        LlmProvider::Local => {
            "Bundled llama.cpp engine (or Ollama) running a coding model on this PC — no key, no network."
        }
        _ => "OpenAI-compatible chat provider called directly from NEXORA.",
    };

    let website = match provider {
        LlmProvider::OpenAI => "https://platform.openai.com",
        LlmProvider::Anthropic => "https://console.anthropic.com",
        LlmProvider::Gemini => "https://aistudio.google.com",
        LlmProvider::Custom => "https://platform.openai.com/docs/api-reference",
        LlmProvider::Local => "https://github.com/ggml-org/llama.cpp",
        LlmProvider::Groq => "https://console.groq.com",
        LlmProvider::Cerebras => "https://cloud.cerebras.ai",
        LlmProvider::OpenRouter => "https://openrouter.ai",
        LlmProvider::Mistral => "https://console.mistral.ai",
        LlmProvider::DeepSeek => "https://platform.deepseek.com",
        LlmProvider::Xai => "https://console.x.ai",
        LlmProvider::Together => "https://api.together.ai",
        LlmProvider::Fireworks => "https://fireworks.ai",
        LlmProvider::DeepInfra => "https://deepinfra.com",
        LlmProvider::SiliconFlow => "https://cloud.siliconflow.cn",
        LlmProvider::Novita => "https://novita.ai",
        LlmProvider::Hyperbolic => "https://hyperbolic.xyz",
        LlmProvider::Moonshot => "https://platform.moonshot.ai",
        LlmProvider::Zhipu => "https://open.bigmodel.cn",
        LlmProvider::Minimax => "https://platform.minimax.io",
        LlmProvider::Qwen => "https://bailian.console.alibabacloud.com",
        LlmProvider::HuggingFace => "https://huggingface.co",
        LlmProvider::Perplexity => "https://www.perplexity.ai",
        LlmProvider::SambaNova => "https://cloud.sambanova.ai",
    };

    // Live-verified only where NEXORA has genuinely run the route: the Custom
    // endpoint (NVIDIA NIM), Gemini and the offline engine. Everything else needs
    // a credential we do not have, so it says so instead of claiming health.
    let verification = match provider {
        LlmProvider::Gemini | LlmProvider::Custom => Verification::LiveRequestVerified,
        LlmProvider::Local => Verification::ConnectionVerified,
        _ => Verification::AuthRequired,
    };
    // Every provider in this list has a real request path through `llm.rs`.
    let integration = IntegrationStatus::FullyIntegrated;

    let catalog_source = match provider {
        LlmProvider::OpenRouter => {
            "public GET /api/v1/models (no key) — free ':free' ids and the full paid slate"
        }
        LlmProvider::Custom => "GET <your endpoint>/models (endpoint-scoped)",
        LlmProvider::Local => "local runtime /api/tags + /v1/models",
        LlmProvider::Gemini => "GET /v1beta/models?key=…",
        LlmProvider::OpenAI | LlmProvider::Anthropic => {
            "curated from official docs — no public discovery endpoint"
        }
        _ => "GET {base}/models (key required)",
    };

    let mut entry = PlatformEntry::new(
        provider.id(),
        provider.display_name(),
        EcosystemCategory::ChatProvider,
        subcategory,
        description,
        website,
        integration,
    )
    .docs(provider.default_base_url())
    .catalog(catalog_source)
    .verify(verification)
    .caps(&["chat", "streaming", "openai-compatible"])
    .chat(provider.id());

    if provider.is_hosted_gateway() {
        entry = entry.api(
            "OpenAI-compatible chat completions",
            provider.default_base_url(),
            "API key (Bearer)",
        );
    } else {
        entry = match provider {
            LlmProvider::Gemini => entry.api(
                "Gemini generateContent (+ OpenAI-compatible mode)",
                provider.default_base_url(),
                "API key",
            ),
            LlmProvider::Anthropic => entry.api(
                "Anthropic messages",
                provider.default_base_url(),
                "x-api-key",
            ),
            LlmProvider::OpenAI => entry.api(
                "OpenAI chat completions",
                provider.default_base_url(),
                "Bearer key",
            ),
            LlmProvider::Custom => entry.api(
                "OpenAI-compatible chat completions",
                provider.default_base_url(),
                "Bearer key, or none on a loopback endpoint",
            ),
            LlmProvider::Local => entry
                .api(
                    "OpenAI-compatible local HTTP",
                    provider.default_base_url(),
                    "none",
                )
                .local(),
            _ => entry,
        };
        // OpenAI has no free tier; Anthropic has none for the API either.
        if matches!(provider, LlmProvider::OpenAI | LlmProvider::Anthropic) {
            entry = entry
                .cost(CostClass::Paid)
                .note("Paid API only — no documented free tier. NEXORA never calls it automatically without your approval.");
        }
    }

    if !free_models.is_empty() {
        let evidence = match provider {
            LlmProvider::Gemini => "Google AI Studio free tier (rate-limited, no card)",
            LlmProvider::OpenRouter => "permanently free ':free' variants published in its catalog",
            LlmProvider::Groq => "Groq free tier (rate-limited)",
            LlmProvider::Cerebras => "Cerebras free tier (rate-limited)",
            LlmProvider::SambaNova => "SambaNova free tier (rate-limited)",
            LlmProvider::Together => "free models published alongside its paid ones",
            LlmProvider::SiliconFlow => "free models published alongside its paid ones",
            LlmProvider::Zhipu => "its flash model is free to call",
            LlmProvider::Mistral => "free experiment tier (rate-limited)",
            LlmProvider::Local => "runs on this PC — no meter at all",
            LlmProvider::Custom => {
                "the configured endpoint is free (NVIDIA NIM free tier / loopback server)"
            }
            _ => "documented free access",
        };
        entry = entry.free_tier(evidence);
    } else if matches!(provider, LlmProvider::Local) {
        entry = entry.cost(CostClass::Free);
    }

    if matches!(provider, LlmProvider::Gemini) {
        entry = entry.caps(&["chat", "streaming", "vision", "image-generation"]);
    }

    let mut note = format!(
        "{} model{} in the curated slate{}.",
        llm::provider_models(provider).len(),
        if llm::provider_models(provider).len() == 1 {
            ""
        } else {
            "s"
        },
        if free_models.is_empty() {
            String::new()
        } else {
            format!(", {} free-classified", free_models.len())
        }
    );
    if matches!(provider, LlmProvider::Gemini) {
        note.push_str(
            " Also drives cloud.gemini image generation (Nano Banana) with the same key — a separate capability path; these chat models never generate images.",
        );
    }
    entry.note(&note)
}

// ---------------------------------------------------------------------------
// Static platform inventory
// ---------------------------------------------------------------------------

/// One discovered model provider that NEXORA has not built an adapter for.
/// Honest by construction: "available for integration", documented protocol only.
fn discovered_provider(
    id: &str,
    name: &str,
    protocol: &str,
    website: &str,
    docs: &str,
    note: &str,
) -> PlatformEntry {
    PlatformEntry::new(
        id,
        name,
        EcosystemCategory::ChatProvider,
        "cloud provider",
        note,
        website,
        IntegrationStatus::AvailableForIntegration,
    )
    .docs(docs)
    .api(protocol, "", "provider account key")
    .catalog("official docs (no adapter in NEXORA yet)")
    .note(note)
}

fn static_platforms() -> Vec<PlatformEntry> {
    vec![
        // ---------------- Gateways & routers ----------------
        PlatformEntry::new(
            "litellm",
            "LiteLLM",
            EcosystemCategory::Gateway,
            "self-hosted proxy",
            "One OpenAI-compatible proxy in front of 100+ providers, with budgets and keys per team.",
            "https://www.litellm.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.litellm.ai/docs/proxy/quick_start")
        .api(
            "OpenAI-compatible (proxy)",
            "http://localhost:4000/v1",
            "LITELLM_MASTER_KEY",
        )
        .catalog("GET /v1/models (live, from the proxy)")
        .local()
        .caps(&["gateway", "routing", "budgets", "openai-compatible"])
        .note("Add it as the Custom endpoint preset — NEXORA then sees every model the proxy serves."),
        PlatformEntry::new(
            "omniroute",
            "OmniRoute",
            EcosystemCategory::Gateway,
            "self-hosted router",
            "Open-source AI router/proxy that exposes one OpenAI-compatible API over many upstream providers.",
            "https://omniroute.online",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/cheaper-inference/OmniRoute")
        .api(
            "OpenAI-compatible (router)",
            "http://localhost:20128/v1",
            "Bearer key",
        )
        .catalog("GET /v1/models (live, from the router)")
        .local()
        .caps(&["gateway", "routing", "openai-compatible"])
        .note("Real local endpoint: http://localhost:20128/v1. Pick it from the Custom presets."),
        PlatformEntry::new(
            "kilo-gateway",
            "Kilo AI Gateway",
            EcosystemCategory::Gateway,
            "hosted gateway",
            "Kilo's hosted OpenAI-compatible API, separate from its coding agent. Needs a Kilo account key.",
            "https://kilo.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://kilo.ai/docs/gateway/api-reference")
        .api(
            "OpenAI-compatible",
            "https://ai-gateway.kilo.ai/api/v1",
            "Kilo account key (Bearer)",
        )
        .catalog("GET /models with a Kilo key")
        .caps(&["gateway", "openai-compatible"])
        .note("Use the Custom presets: no model ids are seeded, they come from the gateway itself once a key is set."),
        PlatformEntry::new(
            "cline-api",
            "Cline API",
            EcosystemCategory::Gateway,
            "hosted gateway",
            "Cline's hosted OpenAI-compatible chat-completions service (distinct from the editor extension).",
            "https://cline.bot",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.cline.bot/api/chat-completions")
        .api(
            "OpenAI-compatible",
            "https://api.cline.bot",
            "Cline API key",
        )
        .catalog("GET /models with a Cline key")
        .caps(&["gateway", "openai-compatible"]),
        PlatformEntry::new(
            "portkey",
            "Portkey",
            EcosystemCategory::Gateway,
            "hosted gateway",
            "AI gateway with routing, fallbacks, caching and observability in front of 1600+ models.",
            "https://portkey.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://portkey.ai/docs")
        .api("OpenAI-compatible (+ own headers)", "https://api.portkey.ai/v1", "x-portkey-api-key")
        .caps(&["gateway", "routing", "observability"]),
        PlatformEntry::new(
            "requesty",
            "Requesty",
            EcosystemCategory::Gateway,
            "hosted router",
            "Model router with one OpenAI-compatible endpoint across providers.",
            "https://requesty.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.requesty.ai")
        .api("OpenAI-compatible", "https://router.requesty.ai/v1", "Bearer key")
        .caps(&["gateway", "routing"]),
        PlatformEntry::new(
            "vercel-ai-gateway",
            "Vercel AI Gateway",
            EcosystemCategory::Gateway,
            "hosted gateway",
            "One endpoint for hundreds of models with spend controls, on Vercel's infrastructure.",
            "https://vercel.com/ai-gateway",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://vercel.com/docs/ai-gateway")
        .api("OpenAI-compatible", "https://ai-gateway.vercel.sh/v1", "Bearer key")
        .caps(&["gateway", "openai-compatible"]),
        PlatformEntry::new(
            "cloudflare-ai-gateway",
            "Cloudflare AI Gateway",
            EcosystemCategory::Gateway,
            "hosted gateway",
            "Proxy/cache/rate-limit layer in front of Workers AI and third-party providers.",
            "https://developers.cloudflare.com/ai-gateway",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://developers.cloudflare.com/ai-gateway/")
        .api("Provider-specific paths under one base URL", "", "Cloudflare account token")
        .caps(&["gateway", "caching", "rate-limits"]),
        PlatformEntry::new(
            "helicone",
            "Helicone",
            EcosystemCategory::Gateway,
            "observability proxy",
            "Observability and caching proxy you point an existing OpenAI-compatible client at.",
            "https://helicone.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.helicone.ai")
        .api("Proxy in front of any OpenAI-compatible API", "https://oai.helicone.ai/v1", "Helicone-Auth header")
        .caps(&["gateway", "observability", "caching"]),
        PlatformEntry::new(
            "baseten",
            "Baseten",
            EcosystemCategory::Gateway,
            "model hosting",
            "Deploy and call open models on dedicated infrastructure; OpenAI-compatible model APIs.",
            "https://www.baseten.co",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.baseten.co")
        .api("OpenAI-compatible per-model endpoint", "", "Bearer key")
        .caps(&["hosting", "openai-compatible"]),
        PlatformEntry::new(
            "modal",
            "Modal",
            EcosystemCategory::Gateway,
            "serverless GPU",
            "Serverless GPU platform; you deploy the model and get an HTTP endpoint back.",
            "https://modal.com",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://modal.com/docs")
        .api("Your deployed web endpoint", "", "your own auth")
        .caps(&["hosting", "serverless-gpu"]),
        PlatformEntry::new(
            "lepton",
            "Lepton AI",
            EcosystemCategory::Gateway,
            "serverless GPU",
            "Hosted open-model inference with OpenAI-compatible endpoints.",
            "https://www.lepton.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://www.lepton.ai/docs")
        .api("OpenAI-compatible", "", "Bearer key")
        .caps(&["hosting", "openai-compatible"]),

        // ---------------- Discovered model providers (no adapter yet) ----------------
        discovered_provider(
            "cohere",
            "Cohere",
            "REST (chat + embed + rerank)",
            "https://cohere.com",
            "https://docs.cohere.com",
            "Enterprise-focused chat, embeddings and reranking. Trial keys exist but are time-limited — not a free tier.",
        ),
        discovered_provider(
            "ai21",
            "AI21 Labs",
            "REST (Jamba)",
            "https://www.ai21.com",
            "https://docs.ai21.com",
            "Jamba model family with a long-context hybrid architecture.",
        ),
        discovered_provider(
            "azure-openai",
            "Azure OpenAI",
            "Azure OpenAI REST (api-key header)",
            "https://azure.microsoft.com/products/ai-services/openai-service",
            "https://learn.microsoft.com/azure/ai-services/openai/",
            "Same models as OpenAI behind your own Azure resource, deployment name and region.",
        ),
        discovered_provider(
            "bedrock",
            "Amazon Bedrock",
            "AWS Bedrock Converse API (SigV4)",
            "https://aws.amazon.com/bedrock",
            "https://docs.aws.amazon.com/bedrock/",
            "Many labs' models through AWS IAM; Claude, Llama, Mistral, Titan and more.",
        ),
        discovered_provider(
            "watsonx",
            "IBM watsonx",
            "watsonx REST (IAM token)",
            "https://www.ibm.com/watsonx",
            "https://www.ibm.com/docs/en/watsonx",
            "Granite and third-party models with enterprise governance.",
        ),
        discovered_provider(
            "aleph-alpha",
            "Aleph Alpha",
            "REST (Pharia)",
            "https://aleph-alpha.com",
            "https://docs.aleph-alpha.com",
            "European sovereign-AI provider.",
        ),
        discovered_provider(
            "reka",
            "Reka AI",
            "REST (multimodal)",
            "https://www.reka.ai",
            "https://docs.reka.ai",
            "Multimodal models with video understanding.",
        ),
        discovered_provider(
            "writer",
            "Writer (Palmyra)",
            "REST",
            "https://writer.com",
            "https://dev.writer.com",
            "Enterprise Palmyra models with knowledge-graph tooling.",
        ),
        discovered_provider(
            "inflection",
            "Inflection AI",
            "REST (Pi API)",
            "https://inflection.ai",
            "https://developers.inflection.ai",
            "Pi assistant models; enterprise-focused API access.",
        ),
        discovered_provider(
            "baidu-ernie",
            "Baidu ERNIE",
            "REST (Qianfan)",
            "https://cloud.baidu.com/product/wenxinworkshop",
            "https://cloud.baidu.com/doc/WENXINWORKSHOP/index.html",
            "ERNIE family. Account and region requirements apply (mainland-China console).",
        ),
        discovered_provider(
            "tencent-hunyuan",
            "Tencent Hunyuan",
            "Tencent Cloud API (signed requests)",
            "https://hunyuan.tencent.com",
            "https://cloud.tencent.com/document/product/1729",
            "Hunyuan chat + 3D. Tencent Cloud SecretId/SecretKey signing.",
        ),
        discovered_provider(
            "bytedance-doubao",
            "ByteDance Doubao",
            "REST (Volcengine Ark)",
            "https://www.volcengine.com/product/doubao",
            "https://www.volcengine.com/docs/82379",
            "Doubao models on Volcengine; mainland-China account required.",
        ),
        discovered_provider(
            "huawei-pangu",
            "Huawei Pangu",
            "REST (Huawei Cloud)",
            "https://www.huaweicloud.com/product/pangu.html",
            "https://support.huaweicloud.com/pangu",
            "Enterprise models on Huawei Cloud.",
        ),
        discovered_provider(
            "01-ai",
            "01.AI (Yi)",
            "REST (OpenAI-compatible)",
            "https://www.01.ai",
            "https://platform.01.ai/docs",
            "Yi model family with an OpenAI-compatible endpoint.",
        ),
        discovered_provider(
            "internlm",
            "InternLM",
            "OpenAI-compatible (self-host or API)",
            "https://internlm.intern-ai.org.cn",
            "https://github.com/InternLM/InternLM",
            "Open-weight models; run locally or through the hosted API.",
        ),
        discovered_provider(
            "stepfun",
            "StepFun",
            "REST (OpenAI-compatible)",
            "https://www.stepfun.com",
            "https://platform.stepfun.com/docs",
            "Step series, strong multimodal and audio models.",
        ),
        discovered_provider(
            "sensetime",
            "SenseTime SenseNova",
            "REST",
            "https://www.sensetime.com",
            "https://platform.sensenova.cn/doc",
            "SenseNova models; mainland-China console.",
        ),
        discovered_provider(
            "baichuan",
            "Baichuan",
            "REST (OpenAI-compatible)",
            "https://www.baichuan-ai.com",
            "https://platform.baichuan-ai.com/docs",
            "Baichuan model family.",
        ),
        discovered_provider(
            "databricks",
            "Databricks Foundation Models",
            "OpenAI-compatible (workspace)",
            "https://www.databricks.com",
            "https://docs.databricks.com/machine-learning/foundation-models/",
            "Models served inside your Databricks workspace.",
        ),
        discovered_provider(
            "snowflake-cortex",
            "Snowflake Cortex",
            "Snowflake SQL/REST",
            "https://www.snowflake.com",
            "https://docs.snowflake.com/en/user-guide/snowflake-cortex/",
            "LLM functions called from Snowflake rather than a chat endpoint.",
        ),
        discovered_provider(
            "oracle-oci",
            "Oracle OCI Generative AI",
            "OCI REST (signed)",
            "https://www.oracle.com/artificial-intelligence/generative-ai/",
            "https://docs.oracle.com/en-us/iaas/Content/generative-ai/home.htm",
            "Cohere/Llama/Meta models inside OCI tenancy.",
        ),
        discovered_provider(
            "nvidia-nim",
            "NVIDIA NIM",
            "OpenAI-compatible",
            "https://build.nvidia.com",
            "https://docs.nvidia.com/nim/",
            "80+ models with a free, rate-limited API key — the default Custom endpoint in NEXORA.",
        ),
        discovered_provider(
            "github-models",
            "GitHub Models",
            "OpenAI-compatible",
            "https://github.com/marketplace/models",
            "https://docs.github.com/en/github-models",
            "Model playground + API with GitHub-account rate limits.",
        ),

        // ---------------- Coding agents & development AI ----------------
        PlatformEntry::new(
            "kilo",
            "Kilo Code",
            EcosystemCategory::CodingAgent,
            "VS Code extension · CLI · JetBrains",
            "Open-source coding agent (fork lineage of Roo/Cline) that drives any OpenAI-compatible provider and MCP servers.",
            "https://kilo.ai",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://github.com/Kilo-Org/kilocode")
        .caps(&["coding-agent", "openai-compatible", "mcp", "cli", "byok"])
        .note("Not a chat API itself: NEXORA can point Kilo at its own gateway or a local runtime. CLI package: @kilocode/cli."),
        PlatformEntry::new(
            "cline",
            "Cline",
            EcosystemCategory::CodingAgent,
            "VS Code/editor extension · CLI",
            "Open-source autonomous coding agent with plan/act modes, MCP support and any OpenAI-compatible provider.",
            "https://cline.bot",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://github.com/cline/cline")
        .caps(&["coding-agent", "openai-compatible", "mcp", "cli", "byok"])
        .note("The extension exposes no local API; its hosted Cline API is a separate gateway entry."),
        PlatformEntry::new(
            "roo-code",
            "Roo Code",
            EcosystemCategory::CodingAgent,
            "VS Code extension",
            "Cline-lineage agent with custom modes and a large provider list.",
            "https://roocode.com",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://github.com/RooCodeInc/Roo-Code")
        .caps(&["coding-agent", "openai-compatible", "mcp", "byok"]),
        PlatformEntry::new(
            "continue",
            "Continue",
            EcosystemCategory::CodingAgent,
            "IDE extension + CLI",
            "Open-source IDE assistant with a config file listing any model/provider.",
            "https://continue.dev",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://docs.continue.dev")
        .caps(&["coding-agent", "openai-compatible", "cli", "byok"]),
        PlatformEntry::new(
            "aider",
            "Aider",
            EcosystemCategory::CodingAgent,
            "terminal CLI",
            "Git-native pair-programming CLI; talks to OpenAI-compatible endpoints directly.",
            "https://aider.chat",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://aider.chat/docs/")
        .caps(&["coding-agent", "cli", "openai-compatible", "byok"]),
        PlatformEntry::new(
            "openhands",
            "OpenHands",
            EcosystemCategory::CodingAgent,
            "self-hosted agent + API",
            "Open-source software-engineering agent (Docker sandbox) with its own REST/WebSocket API.",
            "https://www.all-hands.dev",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.all-hands.dev")
        .api("REST + WebSocket (agent server)", "http://localhost:3000", "session token")
        .caps(&["coding-agent", "api", "sandbox", "byok"])
        .note("The only coding agent on this list that exposes an agent API worth driving from NEXORA later."),
        PlatformEntry::new(
            "swe-agent",
            "SWE-agent",
            EcosystemCategory::CodingAgent,
            "research CLI",
            "Princeton's issue-fixing agent, run as a CLI over a model of your choice.",
            "https://swe-agent.com",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://github.com/SWE-agent/SWE-agent")
        .caps(&["coding-agent", "cli", "byok"]),
        PlatformEntry::new(
            "claude-code",
            "Claude Code",
            EcosystemCategory::CodingAgent,
            "terminal CLI",
            "Anthropic's terminal agent. Runs on a Claude subscription or an Anthropic API key — no OpenAI-compatible byo-key.",
            "https://www.anthropic.com/claude-code",
            IntegrationStatus::Blocked,
        )
        .docs("https://docs.anthropic.com/en/docs/claude-code")
        .caps(&["coding-agent", "cli", "subscription"])
        .note("Blocked for NEXORA routing: it requires a Claude subscription or Anthropic key and exposes no provider-agnostic API."),
        PlatformEntry::new(
            "codex-cli",
            "OpenAI Codex CLI",
            EcosystemCategory::CodingAgent,
            "terminal CLI",
            "OpenAI's coding CLI; authenticated with a ChatGPT plan or an OpenAI key.",
            "https://openai.com/codex",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://github.com/openai/codex")
        .caps(&["coding-agent", "cli", "subscription"])
        .note("Consumes OpenAI responses models directly; not a neutral provider interface."),
        PlatformEntry::new(
            "gemini-cli",
            "Gemini CLI",
            EcosystemCategory::CodingAgent,
            "terminal CLI (open source)",
            "Google's open-source terminal agent, free-tier Gemini quota with a personal Google account.",
            "https://github.com/google-gemini/gemini-cli",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://github.com/google-gemini/gemini-cli")
        .caps(&["coding-agent", "cli", "mcp", "free-tier"]),
        PlatformEntry::new(
            "cursor",
            "Cursor",
            EcosystemCategory::CodingAgent,
            "IDE (proprietary)",
            "AI-first editor with its own agent. No public model API for third parties.",
            "https://cursor.com",
            IntegrationStatus::Unsupported,
        )
        .docs("https://docs.cursor.com")
        .caps(&["ide", "coding-agent", "subscription"])
        .note("No provider API to integrate: the editor is the product."),
        PlatformEntry::new(
            "windsurf",
            "Windsurf",
            EcosystemCategory::CodingAgent,
            "IDE (proprietary)",
            "Agentic editor with its own model routing.",
            "https://windsurf.com",
            IntegrationStatus::Unsupported,
        )
        .docs("https://docs.windsurf.com")
        .caps(&["ide", "coding-agent", "subscription"])
        .note("No public provider API; byo-key exists inside the editor only."),
        PlatformEntry::new(
            "zed",
            "Zed",
            EcosystemCategory::CodingAgent,
            "editor + agent panel",
            "Fast editor with an agent panel that accepts OpenAI-compatible providers.",
            "https://zed.dev",
            IntegrationStatus::UiCliPlatform,
        )
        .docs("https://zed.dev/docs/ai/configuration")
        .caps(&["ide", "coding-agent", "openai-compatible"]),
        PlatformEntry::new(
            "github-copilot",
            "GitHub Copilot",
            EcosystemCategory::CodingAgent,
            "IDE extension + CLI",
            "GitHub's assistant. Multi-model, but consumed through a Copilot subscription, not an open provider API.",
            "https://github.com/features/copilot",
            IntegrationStatus::Unsupported,
        )
        .docs("https://docs.github.com/en/copilot")
        .caps(&["ide", "coding-agent", "subscription"]),
        PlatformEntry::new(
            "amazon-q",
            "Amazon Q Developer",
            EcosystemCategory::CodingAgent,
            "IDE + CLI",
            "AWS's coding assistant tied to AWS accounts and IAM.",
            "https://aws.amazon.com/q/developer",
            IntegrationStatus::Unsupported,
        )
        .docs("https://docs.aws.amazon.com/amazonq/")
        .caps(&["ide", "coding-agent", "aws"]),
        PlatformEntry::new(
            "jetbrains-ai",
            "JetBrains AI",
            EcosystemCategory::CodingAgent,
            "IDE plugin",
            "IDE-integrated assistant with multi-model access through a JetBrains subscription.",
            "https://www.jetbrains.com/ai",
            IntegrationStatus::Unsupported,
        )
        .docs("https://www.jetbrains.com/help/ai-assistant/")
        .caps(&["ide", "coding-agent", "subscription"]),
        PlatformEntry::new(
            "cody",
            "Sourcegraph Cody",
            EcosystemCategory::CodingAgent,
            "IDE extension + enterprise",
            "Codebase-aware assistant aimed at enterprises.",
            "https://sourcegraph.com/cody",
            IntegrationStatus::Unsupported,
        )
        .docs("https://sourcegraph.com/docs/cody")
        .caps(&["ide", "coding-agent", "enterprise"]),
        PlatformEntry::new(
            "tabby",
            "Tabby",
            EcosystemCategory::CodingAgent,
            "self-hosted completion server",
            "Self-hosted coding assistant with an OpenAI-compatible server you run yourself.",
            "https://tabby.tabbyml.com",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://tabby.tabbyml.com/docs/")
        .api("OpenAI-compatible (self-hosted)", "http://localhost:8080/v1", "optional token")
        .local()
        .caps(&["coding-agent", "self-hosted", "openai-compatible"]),

        // ---------------- Local runtimes ----------------
        PlatformEntry::new(
            "ollama",
            "Ollama",
            EcosystemCategory::LocalRuntime,
            "local model manager",
            "Pulls GGUF models and serves them on an OpenAI-compatible port; NEXORA's local provider already uses it.",
            "https://ollama.com",
            IntegrationStatus::FullyIntegrated,
        )
        .docs("https://github.com/ollama/ollama/blob/main/docs/api.md")
        .api("OpenAI-compatible + native /api", "http://localhost:11434/v1", "none")
        .catalog("/api/tags — live installed models")
        .local()
        .caps(&["local", "gguf", "openai-compatible"])
        .cost(CostClass::Free)
        .verify(Verification::ConnectionVerified),
        PlatformEntry::new(
            "lm-studio",
            "LM Studio",
            EcosystemCategory::LocalRuntime,
            "desktop app + server",
            "Desktop model runner with a local OpenAI-compatible server.",
            "https://lmstudio.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://lmstudio.ai/docs/app/api")
        .api("OpenAI-compatible", "http://localhost:1234/v1", "none")
        .catalog("/v1/models")
        .local()
        .caps(&["local", "gguf", "mlx", "openai-compatible"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "llama-cpp",
            "llama.cpp",
            EcosystemCategory::LocalRuntime,
            "engine (llama-server)",
            "The engine NEXORA bundles. llama-server exposes an OpenAI-compatible API over a GGUF file.",
            "https://github.com/ggml-org/llama.cpp",
            IntegrationStatus::FullyIntegrated,
        )
        .docs("https://github.com/ggml-org/llama.cpp/tree/master/tools/server")
        .api("OpenAI-compatible", "http://localhost:8080/v1", "none")
        .catalog("/v1/models")
        .local()
        .caps(&["local", "gguf", "cpu", "cuda"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "vllm",
            "vLLM",
            EcosystemCategory::LocalRuntime,
            "GPU serving engine",
            "High-throughput serving for open models; OpenAI-compatible from the start.",
            "https://docs.vllm.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.vllm.ai/en/latest/serving/openai_compatible_server.html")
        .api("OpenAI-compatible", "http://localhost:8000/v1", "optional key")
        .local()
        .caps(&["local", "gpu", "openai-compatible"])
        .note("Needs substantially more VRAM than this PC's 4 GB for useful models."),
        PlatformEntry::new(
            "localai",
            "LocalAI",
            EcosystemCategory::LocalRuntime,
            "self-hosted engine",
            "Drop-in OpenAI replacement for local models, including image and audio endpoints.",
            "https://localai.io",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://localai.io/basics/getting_started/")
        .api("OpenAI-compatible (+ images/audio)", "http://localhost:8080/v1", "none")
        .local()
        .caps(&["local", "openai-compatible", "images", "audio"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "jan",
            "Jan",
            EcosystemCategory::LocalRuntime,
            "desktop app",
            "Open-source ChatGPT-style desktop app with a local API server.",
            "https://jan.ai",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://jan.ai/docs")
        .api("OpenAI-compatible", "http://localhost:1337/v1", "none")
        .local()
        .caps(&["local", "gguf", "openai-compatible"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "gpt4all",
            "GPT4All",
            EcosystemCategory::LocalRuntime,
            "desktop app",
            "Desktop runner for small quantized models; also serves an OpenAI-compatible API.",
            "https://www.nomic.ai/gpt4all",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.gpt4all.io")
        .api("OpenAI-compatible", "http://localhost:4891/v1", "none")
        .local()
        .caps(&["local", "gguf"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "koboldcpp",
            "KoboldCpp",
            EcosystemCategory::LocalRuntime,
            "single-file server",
            "llama.cpp front-end with its own API and an OpenAI-compatible shim.",
            "https://github.com/LostRuins/koboldcpp",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/LostRuins/koboldcpp/wiki")
        .api("OpenAI-compatible + native", "http://localhost:5001/v1", "none")
        .local()
        .caps(&["local", "gguf"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "text-gen-webui",
            "text-generation-webui",
            EcosystemCategory::LocalRuntime,
            "web UI",
            "Multi-backend local UI (llama.cpp, ExLlama, Transformers) with an OpenAI-compatible extension.",
            "https://github.com/oobabooga/text-generation-webui",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/oobabooga/text-generation-webui/wiki")
        .api("OpenAI-compatible (extension)", "http://localhost:5000/v1", "none")
        .local()
        .caps(&["local", "gguf", "exllama"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "open-webui",
            "Open WebUI",
            EcosystemCategory::LocalRuntime,
            "web UI",
            "Self-hosted chat UI that fronts Ollama/OpenAI-compatible endpoints.",
            "https://openwebui.com",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://docs.openwebui.com")
        .api("REST (/api) + OpenAI-compatible (/api)", "http://localhost:3000/api", "API key")
        .local()
        .caps(&["local", "ui", "openai-compatible"]),
        PlatformEntry::new(
            "mlx",
            "MLX",
            EcosystemCategory::LocalRuntime,
            "Apple-silicon runtime",
            "Apple's array framework + mlx-lm; runs models on Apple silicon only.",
            "https://github.com/ml-explore/mlx",
            IntegrationStatus::Blocked,
        )
        .docs("https://ml-explore.github.io/mlx/")
        .local()
        .caps(&["local", "apple-silicon"])
        .note("Blocked on this machine: requires Apple silicon (this PC is Windows + NVIDIA)."),
        PlatformEntry::new(
            "exllama",
            "ExLlamaV2",
            EcosystemCategory::LocalRuntime,
            "GPU quantized engine",
            "Very fast GPU inference for EXL2 quants; used through text-generation-webui or TabbyAPI.",
            "https://github.com/turboderp-org/exllamav2",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/turboderp-org/exllamav2/wiki")
        .local()
        .caps(&["local", "gpu", "exl2"]),

        // ---------------- Image generation ----------------
        PlatformEntry::new(
            "black-forest-labs",
            "Black Forest Labs (FLUX)",
            EcosystemCategory::ImageGeneration,
            "image models",
            "FLUX family: state-of-the-art text-to-image and instruction-based editing.",
            "https://bfl.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.bfl.ai")
        .api("REST, async submit/poll", "https://api.bfl.ai/v1", "x-key header")
        .caps(&["text-to-image", "image-edit", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "stability",
            "Stability AI",
            EcosystemCategory::ImageGeneration,
            "image + audio + 3D",
            "Stable Diffusion / Stable Image, Stable Audio and Stable Fast 3D behind one platform key.",
            "https://stability.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://platform.stability.ai/docs/api-reference")
        .api("REST", "https://api.stability.ai", "Bearer key")
        .caps(&["text-to-image", "image-edit", "upscale", "audio", "3d", "api"])
        .cost(CostClass::Paid)
        .note("Signup includes one-time credits — a trial balance, not a standing free tier."),
        PlatformEntry::new(
            "ideogram",
            "Ideogram",
            EcosystemCategory::ImageGeneration,
            "image models",
            "Strong text rendering in images; typography and logo generation.",
            "https://ideogram.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://developer.ideogram.ai")
        .api("REST (sync, async option)", "https://api.ideogram.ai", "Api-Key header")
        .caps(&["text-to-image", "typography", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "recraft",
            "Recraft",
            EcosystemCategory::ImageGeneration,
            "design models",
            "Vector/illustration-focused generation and editing with brand style control.",
            "https://www.recraft.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://www.recraft.ai/docs/api-reference")
        .api("REST", "https://external.api.recraft.ai/v1", "Bearer key")
        .caps(&["text-to-image", "vector", "style", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "fal",
            "fal.ai",
            EcosystemCategory::ImageGeneration,
            "model hosting (image/video/audio)",
            "Fast inference host for hundreds of open and commercial media models, with a queue API.",
            "https://fal.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://fal.ai/docs/api-reference/inference-api")
        .api("REST + queue jobs", "https://queue.fal.run", "Authorization: Key <key>")
        .caps(&["text-to-image", "video", "audio", "queue", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "replicate",
            "Replicate",
            EcosystemCategory::ImageGeneration,
            "model hosting (all media)",
            "Runs community models (image, video, audio, 3D) as versioned predictions with polling or webhooks.",
            "https://replicate.com",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://replicate.com/docs/reference/http")
        .api("REST predictions (poll/webhook)", "https://api.replicate.com/v1", "Bearer key")
        .caps(&["text-to-image", "video", "audio", "3d", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "comfyui",
            "ComfyUI",
            EcosystemCategory::ImageGeneration,
            "local workflow engine",
            "Node-graph engine for local image/video/3D workflows, with an HTTP + WebSocket API. NEXORA submits its own Wan text-to-video graph.",
            "https://www.comfy.org",
            IntegrationStatus::PartiallyIntegrated,
        )
        .docs("https://docs.comfy.org/development/comfyui-server/comms_overview")
        .api("Local REST + WebSocket (prompt graph)", "http://127.0.0.1:8188", "none by default")
        .local()
        .caps(&["local", "workflow", "video"])
        .cost(CostClass::Free)
        .note("Only the shipped Wan video graph runs; no image graph is implemented, so text-to-image here stays catalog-only."),
        PlatformEntry::new(
            "automatic1111",
            "AUTOMATIC1111",
            EcosystemCategory::ImageGeneration,
            "local web UI",
            "NEXORA's local image engine: it submits /sdapi/v1/txt2img and polls real progress. txt2img only — img2img, inpaint and upscale are not implemented.",
            "https://github.com/AUTOMATIC1111/stable-diffusion-webui",
            IntegrationStatus::FullyIntegrated,
        )
        .docs("https://github.com/AUTOMATIC1111/stable-diffusion-webui/wiki/API")
        .api("Local REST (/sdapi/v1)", "http://127.0.0.1:7860", "none, or --api-auth")
        .catalog("/sdapi/v1/sd-models — the checkpoints actually installed")
        .local()
        .caps(&["local", "text-to-image", "txt2img", "checkpoints"])
        .cost(CostClass::Free)
        .verify(Verification::ConnectionVerified)
        .note("Execution is real (txt2img). Inpainting/upscaling stay catalog-only because no code path submits them."),
        PlatformEntry::new(
            "invokeai",
            "InvokeAI",
            EcosystemCategory::ImageGeneration,
            "local studio",
            "Local image studio with a queue-based API and control over SD pipelines.",
            "https://invoke-ai.github.io/InvokeAI",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://invoke-ai.github.io/InvokeAI/develop/nodes/")
        .api("Local REST + queue", "http://127.0.0.1:9090", "none")
        .local()
        .caps(&["local", "text-to-image", "controlnet"])
        .cost(CostClass::Free),
        PlatformEntry::new(
            "leonardo",
            "Leonardo AI",
            EcosystemCategory::ImageGeneration,
            "image platform",
            "Game-asset-oriented image generation with a production REST API.",
            "https://leonardo.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.leonardo.ai")
        .api("REST, async generations", "https://cloud.leonardo.ai/api/rest/v1", "Bearer key")
        .caps(&["text-to-image", "game-assets", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "adobe-firefly",
            "Adobe Firefly Services",
            EcosystemCategory::ImageGeneration,
            "enterprise media API",
            "Adobe's commercial-safe generation API (image + video), OAuth via Adobe IMS.",
            "https://developer.adobe.com/firefly-services",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://developer.adobe.com/firefly-services/docs/")
        .api("REST, async jobs", "https://firefly-api.adobe.io", "Adobe IMS OAuth token")
        .caps(&["text-to-image", "video", "commercial-safe", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "midjourney",
            "Midjourney",
            EcosystemCategory::ImageGeneration,
            "subscription app",
            "Image generation through Discord and its own web app only.",
            "https://www.midjourney.com",
            IntegrationStatus::Unsupported,
        )
        .docs("https://docs.midjourney.com")
        .caps(&["text-to-image", "subscription"])
        .note("No public API. Any third-party 'Midjourney API' is unofficial and violates its terms; NEXORA will not fake one."),

        // ---------------- Video generation ----------------
        PlatformEntry::new(
            "runway",
            "Runway",
            EcosystemCategory::VideoGeneration,
            "video models",
            "Gen-series video generation and editing via an async task API.",
            "https://runwayml.com",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.dev.runwayml.com")
        .api("REST, async tasks + polling", "https://api.dev.runwayml.com/v1", "Bearer key")
        .caps(&["text-to-video", "image-to-video", "video-edit", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "luma",
            "Luma AI (Dream Machine)",
            EcosystemCategory::VideoGeneration,
            "video models",
            "Ray-series video generation with an async REST API.",
            "https://lumalabs.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.lumalabs.ai")
        .api("REST, async generations", "https://api.lumalabs.ai/dream-machine/v1", "Bearer key")
        .caps(&["text-to-video", "image-to-video", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "kling",
            "Kling AI",
            EcosystemCategory::VideoGeneration,
            "video models",
            "Kuaishou's Kling video models; JWT-signed async job API.",
            "https://kling.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://kling.ai/document-api/guides/get-started/quick-start")
        .api("REST, async jobs", "https://api.klingai.com", "JWT signed with access/secret key")
        .caps(&["text-to-video", "image-to-video", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "google-veo",
            "Google Veo",
            EcosystemCategory::VideoGeneration,
            "video models",
            "Veo video generation through the Gemini API's long-running operations.",
            "https://deepmind.google/models/veo",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://ai.google.dev/gemini-api/docs/video")
        .api("Gemini API long-running operation", "https://generativelanguage.googleapis.com/v1beta", "API key")
        .caps(&["text-to-video", "image-to-video", "audio", "api"])
        .cost(CostClass::Paid)
        .note("Uses the same Google AI Studio key as the Gemini chat provider, but a different endpoint — not a chat model."),
        PlatformEntry::new(
            "sora",
            "OpenAI Sora",
            EcosystemCategory::VideoGeneration,
            "video models",
            "OpenAI's video generation, exposed as an asynchronous videos API.",
            "https://openai.com/sora",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://platform.openai.com/docs/guides/video-generation")
        .api("REST, async video jobs", "https://api.openai.com/v1/videos", "Bearer key")
        .caps(&["text-to-video", "image-to-video", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "minimax-video",
            "MiniMax Hailuo",
            EcosystemCategory::VideoGeneration,
            "video models",
            "Hailuo video generation on MiniMax's platform (separate from its chat endpoint).",
            "https://platform.minimax.io",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://platform.minimax.io/docs/api-reference/video-generation-v2-create")
        .api("REST, async job + query", "https://api.minimax.io/v1", "Bearer key")
        .caps(&["text-to-video", "image-to-video", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "pika",
            "Pika",
            EcosystemCategory::VideoGeneration,
            "video models",
            "Pika video generation; own API plus availability through fal.ai.",
            "https://pika.art",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://dev.pika.art/models/quick-start")
        .api("REST, async jobs", "https://dev.pika.art", "X-API-Key")
        .caps(&["text-to-video", "image-to-video", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "wan-video",
            "Wan (Alibaba)",
            EcosystemCategory::VideoGeneration,
            "open-weight video models",
            "Open-weight Wan text-to-video / image-to-video models; run locally or via hosted providers.",
            "https://github.com/Wan-Video/Wan2.2",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/Wan-Video/Wan2.2")
        .local()
        .caps(&["open-weights", "text-to-video", "image-to-video"])
        .cost(CostClass::Free)
        .note("Open weights are free to download; the 14B video models need far more than this PC's 4 GB VRAM."),

        // ---------------- Audio & speech ----------------
        PlatformEntry::new(
            "elevenlabs",
            "ElevenLabs",
            EcosystemCategory::AudioSpeech,
            "TTS + voice cloning",
            "High-quality speech synthesis, voice cloning and dubbing.",
            "https://elevenlabs.io",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://elevenlabs.io/docs/api-reference/authentication")
        .api("REST + streaming", "https://api.elevenlabs.io/v1", "xi-api-key")
        .caps(&["tts", "voice-clone", "dubbing", "stt", "api"])
        .free_tier("Free plan includes a monthly API character allowance"),
        PlatformEntry::new(
            "deepgram",
            "Deepgram",
            EcosystemCategory::AudioSpeech,
            "speech-to-text",
            "Fast ASR (Nova family) over REST and WebSocket streaming.",
            "https://deepgram.com",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://developers.deepgram.com/reference")
        .api("REST + WebSocket", "https://api.deepgram.com/v1", "Authorization: Token")
        .caps(&["stt", "streaming", "diarization", "api"])
        .cost(CostClass::Paid)
        .note("Signup credit is a one-time trial balance, not a recurring free tier."),
        PlatformEntry::new(
            "assemblyai",
            "AssemblyAI",
            EcosystemCategory::AudioSpeech,
            "speech-to-text",
            "Async transcription with speaker labels, summaries and audio intelligence.",
            "https://www.assemblyai.com",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://www.assemblyai.com/docs/api-reference")
        .api("REST, async transcript jobs", "https://api.assemblyai.com/v2", "Authorization: <key>")
        .caps(&["stt", "transcription", "summarization", "api"])
        .cost(CostClass::Paid)
        .note("Signup credit is a one-time trial balance."),
        PlatformEntry::new(
            "cartesia",
            "Cartesia",
            EcosystemCategory::AudioSpeech,
            "low-latency TTS",
            "Sonic TTS built for real-time voice agents.",
            "https://cartesia.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.cartesia.ai")
        .api("REST + WebSocket", "https://api.cartesia.ai", "Bearer key + Cartesia-Version")
        .caps(&["tts", "voice-clone", "realtime", "api"])
        .free_tier("Free plan with a monthly credit allowance"),
        PlatformEntry::new(
            "google-speech",
            "Google Cloud Speech",
            EcosystemCategory::AudioSpeech,
            "speech-to-text",
            "Chirp speech recognition and Cloud TTS on Google Cloud.",
            "https://cloud.google.com/speech-to-text",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://cloud.google.com/speech-to-text/docs")
        .api("REST + gRPC", "https://speech.googleapis.com/v1", "Google Cloud OAuth / API key")
        .caps(&["stt", "tts", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "azure-speech",
            "Azure AI Speech",
            EcosystemCategory::AudioSpeech,
            "speech-to-text + TTS",
            "Microsoft speech services with a free F0 tier.",
            "https://azure.microsoft.com/products/ai-services/ai-speech",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://learn.microsoft.com/azure/ai-services/speech-service/")
        .api("REST + SDK", "https://<region>.api.cognitive.microsoft.com", "Ocp-Apim-Subscription-Key")
        .caps(&["stt", "tts", "translation", "api"])
        .free_tier("F0 free tier with monthly limits"),
        PlatformEntry::new(
            "musicgen",
            "MusicGen / AudioCraft",
            EcosystemCategory::AudioSpeech,
            "open-weight music models",
            "Meta's open music-generation models; run locally on your own GPU.",
            "https://github.com/facebookresearch/audiocraft",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/facebookresearch/audiocraft")
        .local()
        .caps(&["open-weights", "music", "local"])
        .cost(CostClass::Free)
        .note("Weights are MIT-licensed; the unquantized models are heavy for 4 GB VRAM."),
        PlatformEntry::new(
            "whisper-local",
            "Whisper (local)",
            EcosystemCategory::AudioSpeech,
            "open-weight ASR",
            "OpenAI's open ASR weights, runnable locally (whisper.cpp / faster-whisper).",
            "https://github.com/openai/whisper",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/openai/whisper")
        .local()
        .caps(&["open-weights", "stt", "local"])
        .cost(CostClass::Free)
        .note("A small/medium Whisper model is practical on this hardware; large-v3 is slow on 4 GB VRAM."),
        PlatformEntry::new(
            "playht",
            "PlayHT",
            EcosystemCategory::AudioSpeech,
            "TTS (status unverified)",
            "Voice synthesis platform whose public API documentation could not be confirmed as current.",
            "https://play.ht",
            IntegrationStatus::Blocked,
        )
        .docs("https://docs.play.ht")
        .caps(&["tts"])
        .note("Blocked: could not verify a currently working public API, so NEXORA will not claim one."),
        PlatformEntry::new(
            "suno",
            "Suno",
            EcosystemCategory::AudioSpeech,
            "music generation (proprietary)",
            "Music generation product; a self-serve public API is not documented.",
            "https://suno.com",
            IntegrationStatus::Unsupported,
        )
        .docs("https://suno.com")
        .caps(&["music", "subscription"])
        .note("No public technical API documentation found. Third-party 'Suno APIs' are unofficial."),
        PlatformEntry::new(
            "udio",
            "Udio",
            EcosystemCategory::AudioSpeech,
            "music generation (proprietary)",
            "Music generation product that states it does not offer a public API.",
            "https://www.udio.com",
            IntegrationStatus::Unsupported,
        )
        .docs("https://help.udio.com/en/articles/10756277-udio-public-api")
        .caps(&["music", "subscription"])
        .note("Udio's own help centre says no public API is offered."),

        // ---------------- 3D generation ----------------
        PlatformEntry::new(
            "meshy",
            "Meshy",
            EcosystemCategory::ThreeD,
            "text/image-to-3D",
            "Game-ready 3D asset generation with texturing and re-meshing, async task API.",
            "https://www.meshy.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.meshy.ai/en/api/quick-start")
        .api("REST, async tasks (poll/SSE)", "https://api.meshy.ai", "Bearer key")
        .caps(&["text-to-3d", "image-to-3d", "texture", "rigging", "glb", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "tripo",
            "Tripo AI",
            EcosystemCategory::ThreeD,
            "text/image-to-3D",
            "Fast 3D generation with quad meshes and rigging, async task API.",
            "https://www.tripo3d.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://developers.tripo3d.ai/en/docs/introduction")
        .api("REST, async tasks", "https://api.tripo3d.ai/v2/openapi", "Bearer key")
        .caps(&["text-to-3d", "image-to-3d", "rigging", "glb", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "hyper3d",
            "Rodin (Hyper3D)",
            EcosystemCategory::ThreeD,
            "text/image-to-3D",
            "High-fidelity 3D generation with a task API.",
            "https://hyper3d.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.hyper3d.ai/en/get-started/quick-start")
        .api("REST, async tasks", "https://api.hyper3d.com/api/v2", "Bearer key")
        .caps(&["text-to-3d", "image-to-3d", "pbr", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "hunyuan3d",
            "Hunyuan3D",
            EcosystemCategory::ThreeD,
            "open-weight 3D",
            "Tencent's open 3D generation models (shape + texture). NEXORA drives a local Hunyuan text-to-3D path and hands the mesh to Blender.",
            "https://github.com/Tencent-Hunyuan/Hunyuan3D-2",
            IntegrationStatus::FullyIntegrated,
        )
        .docs("https://github.com/Tencent-Hunyuan/Hunyuan3D-2")
        .local()
        .caps(&["open-weights", "text-to-3d", "texture", "local"])
        .cost(CostClass::Free)
        .note("NEXORA's own text-to-3d path (image-to-3d is not part of it); the existing Blender cleanup/approval pipeline stays in charge."),
        PlatformEntry::new(
            "trellis",
            "TRELLIS",
            EcosystemCategory::ThreeD,
            "open-weight 3D",
            "Microsoft's structured 3D generation model (image-to-3D), runnable locally.",
            "https://github.com/microsoft/TRELLIS",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://github.com/microsoft/TRELLIS")
        .local()
        .caps(&["open-weights", "image-to-3d", "local"])
        .cost(CostClass::Free)
        .note("Needs a CUDA GPU with more VRAM than 4 GB for practical runtimes."),
        PlatformEntry::new(
            "blender-ai",
            "Blender + AI add-ons",
            EcosystemCategory::ThreeD,
            "DCC workflow",
            "NEXORA already drives Blender for the asset pipeline; AI add-ons feed generated meshes into it.",
            "https://www.blender.org",
            IntegrationStatus::FullyIntegrated,
        )
        .docs("https://docs.blender.org/api/current/")
        .local()
        .caps(&["dcc", "mesh", "export", "glb", "fbx"])
        .cost(CostClass::Free),

        // ---------------- Search & research ----------------
        PlatformEntry::new(
            "tavily",
            "Tavily",
            EcosystemCategory::SearchResearch,
            "search API for LLMs",
            "Search + extraction API designed to ground LLM answers, with citations.",
            "https://tavily.com",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.tavily.com")
        .api("REST", "https://api.tavily.com", "Bearer key")
        .caps(&["web-search", "extract", "citations", "api"])
        .free_tier("1,000 free credits per month"),
        PlatformEntry::new(
            "exa",
            "Exa",
            EcosystemCategory::SearchResearch,
            "neural search API",
            "Embedding-based web search and page content retrieval.",
            "https://exa.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://exa.ai/docs")
        .api("REST", "https://api.exa.ai", "x-api-key")
        .caps(&["web-search", "contents", "research", "api"])
        .free_tier("monthly free credit allowance"),
        PlatformEntry::new(
            "brave-search",
            "Brave Search API",
            EcosystemCategory::SearchResearch,
            "web search API",
            "Independent web index with a documented search API.",
            "https://brave.com/search/api",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://api-dashboard.search.brave.com/app/documentation")
        .api("REST", "https://api.search.brave.com/res/v1", "X-Subscription-Token")
        .caps(&["web-search", "api"])
        .free_tier("free monthly Search credits"),
        PlatformEntry::new(
            "serpapi",
            "SerpAPI",
            EcosystemCategory::SearchResearch,
            "SERP scraping API",
            "Structured Google/Bing results as JSON.",
            "https://serpapi.com",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://serpapi.com/search-api")
        .api("REST GET", "https://serpapi.com/search", "api_key query param")
        .caps(&["web-search", "serp", "api"])
        .free_tier("250 free searches per month"),
        PlatformEntry::new(
            "firecrawl",
            "Firecrawl",
            EcosystemCategory::SearchResearch,
            "crawl + extract",
            "Crawls sites and returns clean markdown for retrieval pipelines.",
            "https://www.firecrawl.dev",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.firecrawl.dev")
        .api("REST", "https://api.firecrawl.dev/v1", "Bearer key")
        .caps(&["crawl", "scrape", "extract", "api"])
        .free_tier("free monthly credit allowance"),
        PlatformEntry::new(
            "jina",
            "Jina AI",
            EcosystemCategory::SearchResearch,
            "reader + search + embeddings",
            "URL-to-markdown reader (works without a key at lower limits), search and embedding models.",
            "https://jina.ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://jina.ai/reader")
        .api("HTTP GET/POST", "https://r.jina.ai", "optional Bearer key")
        .caps(&["reader", "markdown", "search", "embeddings", "api"])
        .free_tier("keyless reader at lower rate limits"),
        PlatformEntry::new(
            "you",
            "You.com API",
            EcosystemCategory::SearchResearch,
            "search + research API",
            "Search and research endpoints for grounding.",
            "https://you.com",
            IntegrationStatus::AvailableForIntegration,
        )
        .docs("https://documentation.you.com")
        .api("REST", "https://api.you.com", "X-API-Key")
        .caps(&["web-search", "research", "api"])
        .cost(CostClass::Paid),
        PlatformEntry::new(
            "bing-search",
            "Bing Web Search API",
            EcosystemCategory::SearchResearch,
            "retired search API",
            "Microsoft retired the Bing Search APIs in August 2025.",
            "https://www.microsoft.com/bing/apis",
            IntegrationStatus::Blocked,
        )
        .caps(&["web-search"])
        .verify(Verification::Deprecated)
        .note("Retired by Microsoft (2025-08). New signups are not possible — use Brave, Tavily, Exa or SerpAPI."),

        // ---------------- Document & OCR ----------------
        PlatformEntry::new(
            "azure-doc-intel",
            "Azure AI Document Intelligence",
            EcosystemCategory::Document,
            "document extraction",
            "Read/layout/prebuilt document models with an async analyze API and an F0 free tier.",
            "https://azure.microsoft.com/products/ai-services/ai-document-intelligence",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://learn.microsoft.com/azure/ai-services/document-intelligence/")
        .api("REST async analyze", "https://<region>.api.cognitive.microsoft.com", "Ocp-Apim-Subscription-Key")
        .caps(&["ocr", "layout", "tables", "api"])
        .free_tier("F0 free tier with page limits"),
        PlatformEntry::new(
            "google-document-ai",
            "Google Document AI",
            EcosystemCategory::Document,
            "document extraction",
            "OCR and specialised parsers as long-running operations.",
            "https://cloud.google.com/document-ai",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://cloud.google.com/document-ai/docs")
        .api("REST long-running operations", "https://documentai.googleapis.com/v1", "Google Cloud OAuth")
        .caps(&["ocr", "parsing", "api"])
        .free_tier("first 1,000 pages of Enterprise OCR per month"),
        PlatformEntry::new(
            "unstructured",
            "Unstructured",
            EcosystemCategory::Document,
            "document ETL",
            "Partitions PDFs/Office files into clean elements for RAG.",
            "https://unstructured.io",
            IntegrationStatus::SpecializedService,
        )
        .docs("https://docs.unstructured.io")
        .api("REST (direct or async jobs)", "https://api.unstructuredapp.io", "unstructured-api-key")
        .caps(&["partition", "rag", "api"])
        .free_tier("free page allowance to start"),
    ]
}

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

/// Does the model name read as a coding model? Explicit family markers only —
/// a generic flagship model is not relabelled as "coding".
fn chat_tasks(provider: &LlmProvider, model: &str) -> Vec<String> {
    let lower = model.to_ascii_lowercase();
    let mut tasks = vec!["chat".to_string()];
    const CODING: &[&str] = &[
        "coder",
        "codestral",
        "codex",
        "devstral",
        "-code",
        "code-",
        "swe",
    ];
    if CODING.iter().any(|marker| lower.contains(marker)) {
        tasks.push("coding".to_string());
    }
    const REASONING: &[&str] = &[
        "reason", "thinking", "o1", "o3", "o4", "-r1", "r1-", "think",
    ];
    if REASONING.iter().any(|marker| lower.contains(marker)) {
        tasks.push("reasoning".to_string());
    }
    if llm::model_supports_vision(model) {
        tasks.push("vision".to_string());
    }
    // Perplexity's sonar models are search-grounded: every answer is web-backed,
    // which is a genuinely different capability from a plain chat model.
    if matches!(provider, LlmProvider::Perplexity) {
        tasks.push("web-search".to_string());
    }
    tasks
}

/// The chat slate as marketplace rows — curated ids merged with whatever the
/// live catalog discovered for that provider (so OpenRouter's full public slate
/// appears once its catalog has been refreshed).
fn chat_models(catalog: &crate::autopilot::ModelCatalog) -> Vec<ModelEntry> {
    let mut rows = Vec::new();
    for provider in LlmProvider::all() {
        let key = llm::catalog_key(provider, None);
        let curated = llm::provider_models(provider);
        let models = crate::autopilot::merged_models_with(catalog, &key, &curated);
        // Decided once per provider: the old code re-merged the catalog just to
        // ask this question, doubling its own reads.
        let has_discovered = models.len() > curated.len();
        for model in models {
            let info = llm::model_info_for(provider, &model);
            let (cost, evidence) = if info.free_tier_available {
                (
                    CostClass::FreeTier,
                    Some("free-classified by the provider's documented no-card access".to_string()),
                )
            } else {
                (CostClass::Paid, None)
            };
            rows.push(ModelEntry {
                id: model.clone(),
                name: model.clone(),
                provider_id: provider.id().to_string(),
                provider_name: provider.display_name().to_string(),
                modality: Modality::Text,
                modality_label: Modality::Text.label().to_string(),
                tasks: chat_tasks(provider, &model),
                cost,
                cost_label: cost.label().to_string(),
                free_evidence: evidence,
                price_note: info
                    .cost_per_1m_tokens
                    .map(|cost| format!("≈${cost:.2} / 1M output tokens (curated estimate)")),
                verification: Verification::DeclaredCapability,
                verification_label: Verification::DeclaredCapability.label().to_string(),
                source: if has_discovered {
                    "live catalog + curated slate".to_string()
                } else {
                    "curated slate (official docs)".to_string()
                },
                api: "OpenAI-compatible chat".to_string(),
                endpoint: Some(provider.default_base_url().to_string()),
                chat_selectable: true,
                note: None,
            });
        }
    }
    rows
}

/// Build one media/other model row, inheriting provider name, endpoint, auth and
/// protocol from the platform table so the two can never disagree. The cost /
/// verification class is applied by one of the three wrappers below.
fn model_row(
    names: &BTreeMap<String, (String, Option<String>, Option<String>)>,
    platform_id: &str,
    id: &str,
    name: &str,
    modality: Modality,
    tasks: &[&str],
) -> ModelEntry {
    let (provider_name, endpoint, protocol) = names
        .get(platform_id)
        .cloned()
        .unwrap_or_else(|| (platform_id.to_string(), None, None));
    ModelEntry {
        id: id.to_string(),
        name: name.to_string(),
        provider_id: platform_id.to_string(),
        provider_name,
        modality,
        modality_label: modality.label().to_string(),
        tasks: tasks.iter().map(|task| task.to_string()).collect(),
        cost: CostClass::Unknown,
        cost_label: CostClass::Unknown.label().to_string(),
        free_evidence: None,
        price_note: None,
        verification: Verification::DeclaredCapability,
        verification_label: Verification::DeclaredCapability.label().to_string(),
        source: "official docs (seeded)".to_string(),
        api: protocol.unwrap_or_else(|| "no public API".to_string()),
        endpoint,
        chat_selectable: false,
        note: None,
    }
}

/// Stamp the trust class onto a row: what it costs, how well the id is
/// verified, the evidence behind a free class, and the optional note.
fn finish(row: ModelEntry, cost: CostClass, verification: Verification, note: &str) -> ModelEntry {
    ModelEntry {
        cost,
        cost_label: cost.label().to_string(),
        free_evidence: match cost {
            CostClass::Free => Some("open weights / local runtime — no per-call meter".to_string()),
            CostClass::FreeTier => {
                Some("provider documents a recurring free allowance".to_string())
            }
            _ => None,
        },
        verification,
        verification_label: verification.label().to_string(),
        note: if note.is_empty() {
            None
        } else {
            Some(note.to_string())
        },
        ..row
    }
}

/// A paid, documented model — the default for hosted media APIs.
fn paid_model(
    names: &BTreeMap<String, (String, Option<String>, Option<String>)>,
    platform_id: &str,
    id: &str,
    name: &str,
    modality: Modality,
    tasks: &[&str],
    note: &str,
) -> ModelEntry {
    finish(
        model_row(names, platform_id, id, name, modality, tasks),
        CostClass::Paid,
        Verification::DeclaredCapability,
        note,
    )
}

/// Open weights / local runtime: free to run, no per-call meter.
fn free_model(
    names: &BTreeMap<String, (String, Option<String>, Option<String>)>,
    platform_id: &str,
    id: &str,
    name: &str,
    modality: Modality,
    tasks: &[&str],
    note: &str,
) -> ModelEntry {
    finish(
        model_row(names, platform_id, id, name, modality, tasks),
        CostClass::Free,
        Verification::DeclaredCapability,
        note,
    )
}

/// A paid model whose exact id could not be confirmed from a source we trust:
/// listed, never claimed as verified.
fn seeded_model(
    names: &BTreeMap<String, (String, Option<String>, Option<String>)>,
    platform_id: &str,
    id: &str,
    name: &str,
    modality: Modality,
    tasks: &[&str],
    note: &str,
) -> ModelEntry {
    finish(
        model_row(names, platform_id, id, name, modality, tasks),
        CostClass::Paid,
        Verification::SeededUnverified,
        note,
    )
}

fn media_models(
    names: &BTreeMap<String, (String, Option<String>, Option<String>)>,
) -> Vec<ModelEntry> {
    use Modality::{Audio, Document, Embedding, Image, Search, ThreeD, Video};

    let mut rows: Vec<ModelEntry> = Vec::with_capacity(64);

    // ---- Image ----
    rows.push(paid_model(
        names,
        "black-forest-labs",
        "flux-pro-1.1",
        "FLUX 1.1 [pro]",
        Image,
        &["text-to-image", "photorealistic"],
        "Flagship FLUX model on BFL's async API.",
    ));
    rows.push(paid_model(
        names,
        "black-forest-labs",
        "flux-kontext-pro",
        "FLUX.1 Kontext [pro]",
        Image,
        &["image-edit", "reference-image", "character-consistency"],
        "Instruction-based editing that keeps characters consistent.",
    ));
    rows.push(free_model(
        names,
        "black-forest-labs",
        "flux-dev",
        "FLUX.1 [dev]",
        Image,
        &["text-to-image", "open-weights"],
        "Open weights (non-commercial licence) — free to self-host, paid via BFL's API.",
    ));
    rows.push(free_model(
        names,
        "black-forest-labs",
        "flux-schnell",
        "FLUX.1 [schnell]",
        Image,
        &["text-to-image", "open-weights", "fast"],
        "Apache-2.0, 4-step distilled — a rare image model that fits small GPUs.",
    ));
    rows.push(free_model(
        names,
        "stability",
        "sd3.5-large",
        "Stable Diffusion 3.5 Large",
        Image,
        &["text-to-image", "open-weights"],
        "Open weights for self-hosting; the hosted API version is paid.",
    ));
    rows.push(paid_model(
        names,
        "stability",
        "stable-image-ultra",
        "Stable Image Ultra",
        Image,
        &["text-to-image"],
        "",
    ));
    rows.push(free_model(
        names,
        "stability",
        "stable-diffusion-xl-1024-v1",
        "SDXL 1.0",
        Image,
        &["text-to-image", "open-weights", "inpaint"],
        "Older but well supported; the realistic choice for 4 GB VRAM.",
    ));
    rows.push(paid_model(
        names,
        "ideogram",
        "ideogram-v2",
        "Ideogram 2.0",
        Image,
        &["text-to-image", "typography"],
        "",
    ));
    rows.push(paid_model(
        names,
        "ideogram",
        "ideogram-v2-turbo",
        "Ideogram 2.0 Turbo",
        Image,
        &["text-to-image", "typography", "fast"],
        "",
    ));
    rows.push(paid_model(
        names,
        "recraft",
        "recraft-v3",
        "Recraft V3",
        Image,
        &["text-to-image", "vector", "brand-style"],
        "",
    ));
    rows.push(paid_model(
        names,
        "openai",
        "gpt-image-1",
        "gpt-image-1",
        Image,
        &["text-to-image", "image-edit"],
        "Same OpenAI key as the chat provider, different endpoint — never a chat model.",
    ));
    rows.push(seeded_model(
        names,
        "openai",
        "dall-e-3",
        "DALL·E 3",
        Image,
        &["text-to-image"],
        "Older image endpoint still served by OpenAI.",
    ));
    rows.push(seeded_model(names, "google-veo", "imagen-4.0-generate-001", "Imagen 4", Image,
        &["text-to-image"],
        "Imagen lives on the Gemini/Vertex API; the exact suffix should be confirmed against the live model list."));
    rows.push(seeded_model(
        names,
        "leonardo",
        "leonardo-phoenix",
        "Leonardo Phoenix",
        Image,
        &["text-to-image", "game-assets"],
        "",
    ));
    rows.push(seeded_model(
        names,
        "adobe-firefly",
        "firefly-image-4",
        "Firefly Image 4",
        Image,
        &["text-to-image", "commercial-safe"],
        "",
    ));
    rows.push(free_model(
        names,
        "comfyui",
        "comfy-workflow",
        "ComfyUI workflow (any local model)",
        Image,
        &["local", "workflow", "image", "video", "3d"],
        "Not a model id: you POST a workflow graph, so the model is whatever the graph loads.",
    ));
    rows.push(free_model(
        names,
        "automatic1111",
        "a1111-sd-model",
        "A1111 loaded checkpoint",
        Image,
        &["local", "text-to-image", "txt2img"],
        "Callable: NEXORA posts /sdapi/v1/txt2img to whatever checkpoint A1111 has loaded; the installed list comes from /sdapi/v1/sd-models. Inpaint/upscale are not wired.",
    ));

    // ---- Video ----
    rows.push(paid_model(
        names,
        "runway",
        "gen4_turbo",
        "Runway Gen-4 Turbo",
        Video,
        &["text-to-video", "image-to-video"],
        "",
    ));
    rows.push(seeded_model(
        names,
        "runway",
        "gen3a_turbo",
        "Runway Gen-3 Alpha Turbo",
        Video,
        &["text-to-video", "image-to-video"],
        "",
    ));
    rows.push(paid_model(
        names,
        "luma",
        "ray-2",
        "Luma Ray 2",
        Video,
        &["text-to-video", "image-to-video"],
        "",
    ));
    rows.push(paid_model(
        names,
        "kling",
        "kling-v2-master",
        "Kling 2.0 Master",
        Video,
        &["text-to-video", "image-to-video", "motion-control"],
        "",
    ));
    rows.push(seeded_model(
        names,
        "google-veo",
        "veo-3.0-generate-preview",
        "Veo 3",
        Video,
        &["text-to-video", "image-to-video", "native-audio"],
        "Long-running operation; preview ids change — verify against the Gemini model list.",
    ));
    rows.push(seeded_model(
        names,
        "sora",
        "sora-2",
        "Sora 2",
        Video,
        &["text-to-video", "image-to-video"],
        "",
    ));
    rows.push(paid_model(
        names,
        "minimax-video",
        "MiniMax-Hailuo-02",
        "Hailuo 02",
        Video,
        &["text-to-video", "image-to-video"],
        "",
    ));
    rows.push(seeded_model(
        names,
        "pika",
        "pika-2.2",
        "Pika 2.2",
        Video,
        &["text-to-video", "image-to-video"],
        "",
    ));
    rows.push(free_model(
        names,
        "wan-video",
        "Wan2.2-T2V-A14B",
        "Wan 2.2 T2V 14B",
        Video,
        &["open-weights", "text-to-video"],
        "Open weights, but 14B video needs far more than 4 GB VRAM.",
    ));
    rows.push(seeded_model(
        names,
        "fal",
        "fal-ai/kling-video",
        "Kling video (via fal)",
        Video,
        &["text-to-video", "image-to-video", "queue"],
        "fal exposes third-party video models under its own endpoint namespace.",
    ));

    // ---- Audio ----
    rows.push(paid_model(
        names,
        "elevenlabs",
        "eleven_multilingual_v2",
        "Eleven Multilingual v2",
        Audio,
        &["tts", "voice-clone"],
        "Paid per character; free plan has a monthly allowance.",
    ));
    rows.push(paid_model(
        names,
        "elevenlabs",
        "eleven_flash_v2_5",
        "Eleven Flash v2.5",
        Audio,
        &["tts", "realtime"],
        "",
    ));
    rows.push(paid_model(
        names,
        "openai",
        "whisper-1",
        "Whisper (hosted)",
        Audio,
        &["stt", "transcription"],
        "",
    ));
    rows.push(paid_model(
        names,
        "openai",
        "gpt-4o-mini-tts",
        "gpt-4o-mini-tts",
        Audio,
        &["tts"],
        "",
    ));
    rows.push(paid_model(
        names,
        "deepgram",
        "nova-3",
        "Deepgram Nova-3",
        Audio,
        &["stt", "streaming", "diarization"],
        "",
    ));
    rows.push(paid_model(
        names,
        "assemblyai",
        "universal",
        "AssemblyAI Universal",
        Audio,
        &["stt", "transcription", "summarization"],
        "",
    ));
    rows.push(paid_model(
        names,
        "cartesia",
        "sonic-2",
        "Cartesia Sonic 2",
        Audio,
        &["tts", "realtime", "voice-clone"],
        "",
    ));
    rows.push(paid_model(
        names,
        "stability",
        "stable-audio-2",
        "Stable Audio 2",
        Audio,
        &["music", "sound-effects"],
        "",
    ));
    rows.push(seeded_model(
        names,
        "google-speech",
        "chirp_3",
        "Google Chirp 3",
        Audio,
        &["stt"],
        "",
    ));
    rows.push(paid_model(
        names,
        "azure-speech",
        "azure-neural-tts",
        "Azure Neural TTS",
        Audio,
        &["tts"],
        "F0 free tier exists for the speech resource.",
    ));
    rows.push(free_model(
        names,
        "whisper-local",
        "whisper-large-v3",
        "Whisper Large v3 (local)",
        Audio,
        &["local", "stt", "open-weights"],
        "faster-whisper / whisper.cpp run a smaller model comfortably on this PC.",
    ));
    rows.push(free_model(
        names,
        "musicgen",
        "musicgen-large",
        "MusicGen Large",
        Audio,
        &["local", "music", "open-weights"],
        "",
    ));

    // ---- 3D ----
    rows.push(paid_model(
        names,
        "meshy",
        "meshy-5",
        "Meshy 5",
        ThreeD,
        &["text-to-3d", "image-to-3d", "texture", "rigging", "glb"],
        "",
    ));
    rows.push(paid_model(
        names,
        "tripo",
        "v2.5",
        "Tripo v2.5",
        ThreeD,
        &["text-to-3d", "image-to-3d", "rigging", "glb"],
        "",
    ));
    rows.push(seeded_model(
        names,
        "hyper3d",
        "rodin-gen-2",
        "Rodin Gen-2",
        ThreeD,
        &["text-to-3d", "image-to-3d", "pbr"],
        "",
    ));
    rows.push(paid_model(
        names,
        "stability",
        "stable-fast-3d",
        "Stable Fast 3D",
        ThreeD,
        &["image-to-3d", "fast", "glb"],
        "Reconstructs a mesh from a single image; output is GLB.",
    ));
    rows.push(free_model(
        names,
        "hunyuan3d",
        "hunyuan3d-2",
        "Hunyuan3D 2.0",
        ThreeD,
        &["local", "image-to-3d", "texture", "open-weights"],
        "",
    ));
    rows.push(free_model(
        names,
        "trellis",
        "trellis-image-large",
        "TRELLIS image-large",
        ThreeD,
        &["local", "image-to-3d", "open-weights"],
        "",
    ));

    // ---- Search & research ----
    rows.push(paid_model(
        names,
        "tavily",
        "tavily-search",
        "Tavily Search",
        Search,
        &["web-search", "citations"],
        "Free monthly credit allowance.",
    ));
    rows.push(paid_model(
        names,
        "exa",
        "exa-search",
        "Exa Search",
        Search,
        &["web-search", "neural", "contents"],
        "",
    ));
    rows.push(paid_model(
        names,
        "brave-search",
        "brave-web-search",
        "Brave Web Search",
        Search,
        &["web-search"],
        "",
    ));
    rows.push(paid_model(
        names,
        "serpapi",
        "google-search",
        "Google results (SerpAPI)",
        Search,
        &["web-search", "serp"],
        "",
    ));
    rows.push(paid_model(
        names,
        "firecrawl",
        "firecrawl-scrape",
        "Firecrawl Scrape",
        Search,
        &["crawl", "markdown"],
        "",
    ));
    rows.push(free_model(
        names,
        "jina",
        "jina-reader",
        "Jina Reader",
        Search,
        &["reader", "markdown"],
        "Keyless use is rate-limited; a key raises the limits.",
    ));
    rows.push(paid_model(
        names,
        "perplexity",
        "perplexity-search",
        "Perplexity Search API",
        Search,
        &["web-search", "research", "citations"],
        "Perplexity's /search endpoint is a separate product from the Sonar chat models, which appear under text.",
    ));

    // ---- Document & OCR ----
    rows.push(paid_model(
        names,
        "mistral",
        "mistral-ocr-latest",
        "Mistral OCR",
        Document,
        &["ocr", "document"],
        "Uses the same Mistral key as the chat provider, different endpoint.",
    ));
    rows.push(paid_model(
        names,
        "azure-doc-intel",
        "prebuilt-layout",
        "Document Intelligence Layout",
        Document,
        &["ocr", "tables", "layout"],
        "F0 free tier exists.",
    ));
    rows.push(paid_model(
        names,
        "google-document-ai",
        "document-ocr",
        "Document AI OCR",
        Document,
        &["ocr", "parsing"],
        "",
    ));
    rows.push(paid_model(
        names,
        "unstructured",
        "unstructured-partition",
        "Unstructured Partition",
        Document,
        &["partition", "rag"],
        "",
    ));

    // ---- Embeddings & rerank ----
    rows.push(paid_model(
        names,
        "openai",
        "text-embedding-3-large",
        "text-embedding-3-large",
        Embedding,
        &["embedding"],
        "",
    ));
    rows.push(paid_model(
        names,
        "cohere",
        "embed-v4.0",
        "Cohere Embed v4",
        Embedding,
        &["embedding", "multilingual"],
        "",
    ));
    rows.push(paid_model(
        names,
        "cohere",
        "rerank-v3.5",
        "Cohere Rerank 3.5",
        Embedding,
        &["reranking"],
        "",
    ));
    rows.push(paid_model(
        names,
        "jina",
        "jina-embeddings-v4",
        "Jina Embeddings v4",
        Embedding,
        &["embedding"],
        "",
    ));

    rows
}

// ---------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------

/// The whole registry: chat providers generated from `llm.rs`, the static
/// platform inventory, and every model row (chat + media).
pub fn snapshot() -> EcosystemSnapshot {
    let mut platforms: Vec<PlatformEntry> = LlmProvider::all().iter().map(chat_platform).collect();
    platforms.extend(static_platforms());
    platforms.sort_by(|a, b| {
        a.category_label
            .cmp(&b.category_label)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    // One catalog snapshot for the whole registry (the cache serves it).
    let catalog = crate::autopilot::load_catalog_cached();
    let mut models = chat_models(&catalog);
    let names: BTreeMap<String, (String, Option<String>, Option<String>)> = platforms
        .iter()
        .map(|platform| {
            (
                platform.id.clone(),
                (
                    platform.name.clone(),
                    platform.endpoint.clone(),
                    platform.api_protocol.clone(),
                ),
            )
        })
        .collect();
    models.extend(media_models(&names));

    let mut counts = EcosystemCounts {
        platforms: platforms.len(),
        models: models.len(),
        ..Default::default()
    };
    for platform in &platforms {
        match platform.category {
            EcosystemCategory::ChatProvider => counts.chat_providers += 1,
            EcosystemCategory::Gateway => counts.gateways += 1,
            EcosystemCategory::CodingAgent => counts.coding_agents += 1,
            EcosystemCategory::LocalRuntime => counts.local_runtimes += 1,
            _ => counts.specialized_platforms += 1,
        }
        match platform.availability {
            Availability::LiveCallable => counts.live_callable_platforms += 1,
            Availability::CatalogOnly => counts.catalog_only_platforms += 1,
            Availability::PlatformOnly => counts.platform_only_platforms += 1,
            Availability::NeedsSetup => counts.needs_setup_platforms += 1,
            Availability::Blocked => counts.blocked_platforms += 1,
            Availability::Unavailable => counts.unavailable_platforms += 1,
        }
    }
    for model in &models {
        if model.chat_selectable {
            counts.chat_models += 1;
        } else {
            counts.media_models += 1;
        }
        match model.cost {
            CostClass::Free => counts.free_models += 1,
            CostClass::FreeTier => counts.free_tier_models += 1,
            CostClass::Paid => counts.paid_models += 1,
            CostClass::Unknown => counts.unknown_cost_models += 1,
        }
    }

    EcosystemSnapshot {
        platforms,
        models,
        counts,
    }
}

/// Tauri command: the Providers page's ecosystem view.
#[tauri::command]
pub fn ecosystem_registry() -> EcosystemSnapshot {
    snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn snapshot_data() -> EcosystemSnapshot {
        snapshot()
    }

    #[test]
    fn platform_ids_are_unique() {
        let platforms = snapshot_data().platforms;
        let mut seen = BTreeSet::new();
        for platform in &platforms {
            assert!(
                seen.insert(platform.id.clone()),
                "duplicate platform id: {}",
                platform.id
            );
        }
    }

    #[test]
    fn every_chat_provider_appears_exactly_once() {
        let platforms = snapshot_data().platforms;
        for provider in LlmProvider::all() {
            let matches: Vec<_> = platforms
                .iter()
                .filter(|platform| platform.chat_provider_id.as_deref() == Some(provider.id()))
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "{} must appear exactly once as a chat provider",
                provider.id()
            );
            assert_eq!(matches[0].integration, IntegrationStatus::FullyIntegrated);
            assert!(
                matches[0].api_available,
                "{} has an API path",
                provider.id()
            );
            assert!(
                matches[0].endpoint.is_some(),
                "{} must report its endpoint",
                provider.id()
            );
        }
    }

    #[test]
    fn model_rows_are_unique_per_provider_and_have_real_providers() {
        let data = snapshot_data();
        let platform_ids: BTreeSet<_> = data.platforms.iter().map(|p| p.id.clone()).collect();
        let mut seen = BTreeSet::new();
        for model in &data.models {
            assert!(
                platform_ids.contains(&model.provider_id),
                "model {} points at unknown platform {}",
                model.id,
                model.provider_id
            );
            assert!(
                seen.insert(format!("{}|{}", model.provider_id, model.id)),
                "duplicate model row {}/{}",
                model.provider_id,
                model.id
            );
        }
    }

    #[test]
    fn only_chat_provider_models_are_selectable_in_the_dashboard() {
        let data = snapshot_data();
        let chat_ids: BTreeSet<_> = data
            .platforms
            .iter()
            .filter_map(|p| p.chat_provider_id.clone())
            .collect();
        for model in data.models.iter().filter(|m| m.chat_selectable) {
            assert!(
                chat_ids.contains(&model.provider_id),
                "{} is not a chat provider but its model is selectable",
                model.provider_id
            );
            assert_eq!(model.modality, Modality::Text);
        }
        // The reverse direction matters just as much: a media model listing must
        // never look like something the composer can route to.
        for model in data.models.iter().filter(|m| !m.chat_selectable) {
            assert!(model.modality != Modality::Text || !chat_ids.contains(&model.provider_id));
        }
    }

    #[test]
    fn free_rows_carry_evidence_and_unknown_prices_are_never_free() {
        for model in snapshot_data().models {
            if matches!(model.cost, CostClass::Free | CostClass::FreeTier) {
                assert!(
                    model.free_evidence.is_some(),
                    "{} is free with no evidence",
                    model.id
                );
            }
        }
    }

    #[test]
    fn media_rows_are_not_claimed_as_live_verified() {
        for model in snapshot_data().models {
            if !model.chat_selectable {
                assert!(
                    !matches!(model.verification, Verification::LiveRequestVerified),
                    "{} is a cataloged media model and cannot be live-verified",
                    model.id
                );
            }
        }
    }

    #[test]
    fn subscription_only_products_are_not_given_fake_apis() {
        let platforms = snapshot_data().platforms;
        for id in ["midjourney", "udio", "suno", "cursor", "windsurf"] {
            let platform = platforms
                .iter()
                .find(|p| p.id == id)
                .unwrap_or_else(|| panic!("{id} must be cataloged"));
            assert!(
                !platform.api_available,
                "{id} has no public API and must not claim one"
            );
            assert_ne!(platform.integration, IntegrationStatus::FullyIntegrated);
        }
    }

    #[test]
    fn counts_match_the_collections() {
        let data = snapshot_data();
        assert_eq!(data.counts.platforms, data.platforms.len());
        assert_eq!(data.counts.models, data.models.len());
        assert_eq!(
            data.counts.chat_models + data.counts.media_models,
            data.models.len()
        );
        assert_eq!(
            data.counts.free_models
                + data.counts.free_tier_models
                + data.counts.paid_models
                + data.counts.unknown_cost_models,
            data.models.len()
        );
        assert!(data.counts.chat_providers >= LlmProvider::all().len());
        assert!(data.counts.media_models >= 60, "media catalog is broad");
        assert!(data.counts.coding_agents >= 15);
        assert!(data.counts.gateways >= 8);
        // Every platform lands in exactly one availability bucket.
        assert_eq!(
            data.counts.live_callable_platforms
                + data.counts.catalog_only_platforms
                + data.counts.platform_only_platforms
                + data.counts.needs_setup_platforms
                + data.counts.blocked_platforms
                + data.counts.unavailable_platforms,
            data.platforms.len()
        );
        // "Live callable" must be a small, honest number: adapters that exist,
        // not every documented API in the catalog.
        assert!(
            data.counts.live_callable_platforms < data.platforms.len() / 2,
            "live-callable count must not include catalog-only platforms"
        );
        assert!(
            data.counts.live_callable_platforms >= LlmProvider::all().len(),
            "every chat provider is callable"
        );
    }

    #[test]
    fn catalog_only_platforms_are_never_counted_as_callable() {
        let data = snapshot_data();
        for platform in &data.platforms {
            let callable = platform.availability == Availability::LiveCallable;
            assert_eq!(callable, platform.availability_label == "Live callable");
            if platform.integration == IntegrationStatus::SpecializedService {
                assert!(!callable, "{} is catalog-only, not callable", platform.id);
                assert_eq!(platform.availability, Availability::CatalogOnly);
            }
            if platform.integration == IntegrationStatus::UiCliPlatform {
                assert_eq!(platform.availability, Availability::PlatformOnly);
            }
        }
        // The local engines NEXORA really drives are callable, and the app-only
        // clients are not.
        let by_id = |id: &str| data.platforms.iter().find(|p| p.id == id).unwrap();
        assert_eq!(
            by_id("automatic1111").availability,
            Availability::LiveCallable
        );
        assert_eq!(by_id("ollama").availability, Availability::LiveCallable);
        assert_eq!(by_id("runway").availability, Availability::CatalogOnly);
        assert_eq!(by_id("kilo").availability, Availability::PlatformOnly);
        assert_eq!(by_id("midjourney").availability, Availability::Unavailable);
    }

    #[test]
    fn labels_never_disagree_with_their_enum() {
        for platform in snapshot_data().platforms {
            assert_eq!(platform.integration_label, platform.integration.label());
            assert_eq!(platform.verification_label, platform.verification.label());
            assert_eq!(platform.category_label, platform.category.label());
        }
    }
}
