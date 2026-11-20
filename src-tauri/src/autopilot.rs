//! Autopilot — the app's self-maintenance brain.
//!
//! One scan runs the maintenance tasks the app can safely do for itself and
//! reports each as a green/red chip (the dashboard badge renders these):
//!
//! 1. **Model catalog refresh** — discovers live model lists (local Ollama
//!    tags, OpenRouter free models, Gemini API) and merges them over the
//!    curated lists so every provider dropdown stays current by itself.
//! 2. **Engine heal** — a down auto-start engine is restarted and re-probed.
//! 3. **Job recovery** — stuck jobs / interrupted batches / half-done imports
//!    are retired or requeued (same recovery the app runs at startup).
//! 4. **Engine updates** — opt-in: git-based engines are pulled and restarted.
//! 5. **Self-fix watch** — the last code-agent run's failed auto-checks
//!    (Build/Test/Lint) are spotted and an automatic maintenance fix run is
//!    started for them (git checkpoint first, one-click rollback after).
//!
//! Everything report-shaped here is pure (merge, parse, summarize) so the
//! behaviour is unit-tested without touching the network or a real engine.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Settings (persisted inside AppSettings)
// ---------------------------------------------------------------------------

/// Per-task autopilot switches. `enabled` is the master switch; the
/// `auto_*` flags gate each task family. Engine updates default OFF on
/// purpose — pulling engine code is the one action worth opting into.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutopilotSettings {
    pub enabled: bool,
    pub auto_model_refresh: bool,
    pub auto_engine_heal: bool,
    pub auto_job_recovery: bool,
    /// Watch the last code-agent run's auto-checks and start fix runs.
    pub auto_self_fix: bool,
    pub auto_engine_update: bool,
    /// How often the dashboard re-runs a scan while the app is open.
    pub interval_minutes: u32,
}

impl Default for AutopilotSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_model_refresh: true,
            auto_engine_heal: true,
            auto_job_recovery: true,
            auto_self_fix: true,
            auto_engine_update: false,
            interval_minutes: 60,
        }
    }
}

// ---------------------------------------------------------------------------
// Outcomes + report
// ---------------------------------------------------------------------------

/// One task's verdict. `Healthy` = nothing to fix, `Healed` = the scan fixed
/// something, `Failed` = needs attention, `Skipped` = turned off / no target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Healthy,
    Healed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutopilotOutcome {
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutopilotSummary {
    pub healthy: usize,
    pub healed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub verdict: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutopilotReport {
    pub started_at_ms: u128,
    pub finished_at_ms: u128,
    pub outcomes: Vec<AutopilotOutcome>,
    pub summary: AutopilotSummary,
}

/// Counts + a short verdict line for the badge. Failures win over heals,
/// heals win over "nothing to do".
pub fn summarize(outcomes: &[AutopilotOutcome]) -> AutopilotSummary {
    let mut summary = AutopilotSummary {
        healthy: 0,
        healed: 0,
        failed: 0,
        skipped: 0,
        verdict: String::new(),
    };
    for outcome in outcomes {
        match outcome.status {
            TaskStatus::Healthy => summary.healthy += 1,
            TaskStatus::Healed => summary.healed += 1,
            TaskStatus::Failed => summary.failed += 1,
            TaskStatus::Skipped => summary.skipped += 1,
        }
    }
    summary.verdict = if summary.failed > 0 {
        "needs attention".into()
    } else if summary.healed > 0 {
        "healed and running clean".into()
    } else {
        "all green".into()
    };
    summary
}

/// Assemble the report in task order with the derived summary.
pub fn build_report(
    outcomes: Vec<AutopilotOutcome>,
    started_at_ms: u128,
    finished_at_ms: u128,
) -> AutopilotReport {
    let summary = summarize(&outcomes);
    AutopilotReport {
        started_at_ms,
        finished_at_ms,
        outcomes,
        summary,
    }
}

/// The chip shown when a task did not run (switch off, no project open, …).
pub fn skipped_outcome(task_id: &str, title: &str, reason: &str) -> AutopilotOutcome {
    AutopilotOutcome {
        task_id: task_id.to_string(),
        title: title.to_string(),
        status: TaskStatus::Skipped,
        detail: reason.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Model catalog (auto-updated provider model lists)
// ---------------------------------------------------------------------------

/// Discovered model ids per provider key (`"openai"`, `"anthropic"`,
/// `"gemini"`, `"local"`, and endpoint-scoped `"custom@<base-url>"` keys —
/// see [`custom_catalog_key`]).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelCatalog {
    pub updated_at_ms: u128,
    pub providers: BTreeMap<String, Vec<String>>,
}

/// Catalog lives next to the other app config in the local app-data dir.
pub fn catalog_path() -> PathBuf {
    crate::config_dir().join("model-catalog.json")
}

/// Test-only read counter: proves a slate build reads the catalog once instead
/// of once per provider. Not compiled into release builds.
#[cfg(test)]
pub(crate) static CATALOG_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Reads performed so far (tests only).
#[cfg(test)]
pub(crate) fn catalog_reads() -> usize {
    CATALOG_READS.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn load_catalog(path: &Path) -> ModelCatalog {
    #[cfg(test)]
    CATALOG_READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut catalog: ModelCatalog = std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str(&data).ok())
        .unwrap_or_default();
    // Pre-endpoint-aware catalogs filed every discovery under the bare
    // `"custom"` key, and the only source that ever wrote that key is the
    // OpenRouter free list — so those ids belong to the OpenRouter endpoint
    // (they are exactly the `:free` ids that leaked into NVIDIA NIM
    // dropdowns). Adopt them there and drop the ambiguous legacy key.
    if let Some(legacy) = catalog.providers.remove("custom") {
        let key = custom_catalog_key(Some(OPENROUTER_BASE_URL));
        let previous = catalog.providers.get(&key).cloned().unwrap_or_default();
        catalog
            .providers
            .insert(key, merge_models(&previous, &legacy));
    }
    catalog
}

pub fn save_catalog(path: &Path, catalog: &ModelCatalog) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(catalog)?)?;
    std::fs::rename(temporary, path)?;
    // A refresh inside the same filesystem tick can leave the mtime stamp
    // unchanged, so invalidate explicitly rather than relying on the stamp.
    invalidate_catalog_cache();
    Ok(())
}

/// One parsed catalog per process, re-read only when the file changes.
///
/// Before this cache every provider in the slate re-read and re-parsed
/// `model-catalog.json` (`merged_models` per provider), so opening the Providers
/// page did ~24 reads and the ecosystem registry did ~48. The cache keeps one
/// clone-able snapshot, keyed on the file's (modified, len) stamp so an external
/// writer invalidates it, with an explicit invalidation from `save_catalog`.
struct CatalogCache {
    stamp: Option<(u128, u64)>,
    catalog: ModelCatalog,
}

static CATALOG_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CatalogCache>>> =
    std::sync::OnceLock::new();

fn cache_slot() -> &'static std::sync::Mutex<Option<CatalogCache>> {
    CATALOG_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Drop the cached snapshot so the next read hits the file.
pub fn invalidate_catalog_cache() {
    let mut guard = cache_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

fn file_stamp(path: &Path) -> Option<(u128, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((modified, metadata.len()))
}

/// The shared, cached catalog. Callers that need several providers' models
/// should call this once and use [`merged_models_with`].
pub fn load_catalog_cached() -> ModelCatalog {
    let path = catalog_path();
    let stamp = file_stamp(&path);
    let mut guard = cache_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = guard.as_ref() {
        // `None == None` means "absent both times": still a valid cache hit, and
        // creating the file changes the stamp back to `Some`, invalidating it.
        if entry.stamp == stamp {
            return entry.catalog.clone();
        }
    }
    let catalog = load_catalog(&path);
    *guard = Some(CatalogCache {
        stamp,
        catalog: catalog.clone(),
    });
    catalog
}

/// Merge a discovered list over the curated one: curated order first (the
/// human-curated defaults stay the top picks), then new discovered ids in
/// sorted order. Duplicates collapse onto the first occurrence.
pub fn merge_models(curated: &[String], discovered: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = Vec::with_capacity(curated.len() + discovered.len());
    for model in curated.iter().chain(discovered.iter()) {
        if !merged.iter().any(|existing| existing == model) {
            merged.push(model.clone());
        }
    }
    merged
}

/// Curated list enriched from an already-loaded catalog — the form every
/// multi-provider caller uses, so one file read serves the whole slate.
pub fn merged_models_with(
    catalog: &ModelCatalog,
    provider_key: &str,
    curated: &[String],
) -> Vec<String> {
    merge_discovered(catalog, provider_key, curated)
}

/// The pure merge behind [`merged_models`] — separated so tests can exercise
/// endpoint scoping without touching the on-disk catalog.
pub fn merge_discovered(
    catalog: &ModelCatalog,
    provider_key: &str,
    curated: &[String],
) -> Vec<String> {
    match catalog.providers.get(provider_key) {
        Some(discovered) => {
            merge_models(curated, &chat_capable_discovered(provider_key, discovered))
        }
        None => curated.to_vec(),
    }
}

/// A catalog written before the chat filter existed can still hold embeddings
/// and rerankers for a Custom endpoint — drop them on the way out so an old
/// catalog heals without waiting for the next refresh. Other providers keep
/// their ids untouched: their discovery sources decide what belongs there.
fn chat_capable_discovered(provider_key: &str, discovered: &[String]) -> Vec<String> {
    let custom = provider_key.starts_with("custom@") || provider_key == "custom";
    if !custom {
        return discovered.to_vec();
    }
    discovered
        .iter()
        .filter(|id| crate::llm::is_chat_model(id))
        .cloned()
        .collect()
}

/// The OpenRouter endpoint — the source of the free-tier (`:free`) catalog
/// and the home of every id discovered under the legacy `"custom"` key.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// OpenRouter's public catalog endpoint (no key required).
pub const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";

/// Endpoint-scoped catalog key for the Custom provider. Custom can point at
/// any OpenAI-compatible server, and each serves its own model ids (an
/// OpenRouter `:free` id is meaningless on NVIDIA NIM), so discoveries are
/// stored per endpoint and only ever merged into that endpoint's dropdown.
/// `None`/blank resolves to the provider default (NVIDIA NIM).
pub fn custom_catalog_key(base_url: Option<&str>) -> String {
    let default = crate::llm::LlmProvider::Custom.default_base_url();
    let url = base_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or(default);
    format!("custom@{}", url.trim_end_matches('/'))
}

/// Models discovered for the Custom provider's configured endpoint — empty
/// when the catalog has nothing for it.
pub fn discovered_for_custom(catalog: &ModelCatalog, base_url: Option<&str>) -> Vec<String> {
    catalog
        .providers
        .get(&custom_catalog_key(base_url))
        .cloned()
        .unwrap_or_default()
}

/// OpenRouter `/models` payload → free-tier model ids (`:free`), sorted.
/// The app's philosophy is free-first (see `model_info_for`), so only free
/// models are surfaced from the (very large) live catalog.
pub fn parse_openrouter_free_models(json: &str) -> Vec<String> {
    parse_openrouter_models(json)
        .into_iter()
        .filter(|id| id.ends_with(":free"))
        .collect()
}

/// OpenRouter `/models` payload → *every* chat-capable id it serves (free and
/// paid), sorted.
///
/// This is the complete public catalog: the endpoint needs no key, which is why
/// the whole slate can be listed. Free variants keep their `:free` suffix — that
/// suffix is exactly what `llm::model_info_for` keys the free class off — so a
/// paid id merged in from here can never enter automatic routing without the
/// user's explicit paid approval.
pub fn parse_openrouter_models(json: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Models {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    let parsed: Models = match serde_json::from_str(json) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    let mut ids: Vec<String> = parsed
        .data
        .into_iter()
        .map(|model| model.id)
        .filter(|id| crate::llm::is_chat_model(id))
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Ollama `/api/tags` payload → installed model names, sorted.
pub fn parse_ollama_tags(json: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Tags {
        models: Vec<Tag>,
    }
    #[derive(Deserialize)]
    struct Tag {
        name: String,
    }
    let parsed: Tags = match serde_json::from_str(json) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    let mut names: Vec<String> = parsed.models.into_iter().map(|model| model.name).collect();
    names.sort();
    names.dedup();
    names
}

/// Gemini `v1beta/models` payload → chat model ids (the `models/` prefix
/// stripped, embeddings/AQA models filtered out), sorted.
pub fn parse_gemini_models(json: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Models {
        models: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        name: String,
    }
    let parsed: Models = match serde_json::from_str(json) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    let mut ids: Vec<String> = parsed
        .models
        .into_iter()
        .map(|model| model.name.trim_start_matches("models/").to_string())
        .filter(|id| id.contains("gemini") && !id.contains("embedding") && !id.contains("aqa"))
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// The Custom provider's configured OpenAI-compatible endpoint — what the
/// model-catalog refresh discovers from.
#[derive(Debug, Clone)]
pub struct CustomEndpoint {
    pub base_url: String,
    pub api_key: Option<String>,
}

/// What one catalog refresh found and changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRefreshOutcome {
    /// source → models seen this run
    pub discovered: BTreeMap<String, usize>,
    /// source → models newly appended to the catalog
    pub added: BTreeMap<String, usize>,
    /// per-source failure details (offline engine, bad key, …)
    pub errors: Vec<String>,
}

impl ModelRefreshOutcome {
    pub fn total_added(&self) -> usize {
        self.added.values().sum()
    }

    /// Badge chip for the refresh: healed when new models landed, healthy
    /// when everything is already current, failed when no source answered.
    pub fn into_outcome(self) -> AutopilotOutcome {
        let sources: Vec<String> = self.discovered.keys().cloned().collect();
        let (status, detail) = if sources.is_empty() {
            (
                TaskStatus::Failed,
                if self.errors.is_empty() {
                    "no model source reachable".to_string()
                } else {
                    format!("no model source reachable ({})", self.errors.join("; "))
                },
            )
        } else if self.total_added() > 0 {
            let added: Vec<String> = self
                .added
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(source, count)| format!("{source} +{count}"))
                .collect();
            (
                TaskStatus::Healed,
                format!(
                    "models updated: {} new ({})",
                    added.join(", "),
                    sources.join(", ")
                ),
            )
        } else {
            let mut detail = format!("model catalogs up to date ({})", sources.join(", "));
            if !self.errors.is_empty() {
                detail.push_str(&format!(" — {}", self.errors.join("; ")));
            }
            (TaskStatus::Healthy, detail)
        };
        AutopilotOutcome {
            task_id: "models".into(),
            title: "Model catalog".into(),
            status,
            detail,
        }
    }
}

/// One live discovery pass over every reachable model source, merged into the
/// persisted catalog. Best-effort per source: a dead engine or bad key just
/// becomes an error note, never a failed scan.
pub async fn refresh_model_catalog(
    custom: Option<CustomEndpoint>,
    gemini_key: Option<String>,
    gateways: Vec<GatewayEndpoint>,
    openrouter_public: bool,
) -> ModelRefreshOutcome {
    let mut outcome = ModelRefreshOutcome::default();

    // OpenRouter publishes its catalog publicly, so its *whole* slate (free and
    // paid) is discoverable without a key. Only fetched when the user enabled
    // the provider: no request is made for a provider they have not opted into.
    if openrouter_public {
        match fetch_text(OPENROUTER_MODELS_URL, None).await {
            Ok(body) => {
                let models = parse_openrouter_models(&body);
                if !models.is_empty() {
                    outcome.discovered.insert("openrouter".into(), models.len());
                    record_merge(&mut outcome, "openrouter", "openrouter", models);
                }
            }
            Err(error) => outcome.errors.push(format!("openrouter: {error}")),
        }
    }

    // Local Ollama engine — the offline model slate.
    match fetch_text("http://localhost:11434/api/tags", None).await {
        Ok(body) => {
            let models = parse_ollama_tags(&body);
            outcome.discovered.insert("local".into(), models.len());
            record_merge(&mut outcome, "local", "local", models);
        }
        Err(error) => outcome.errors.push(format!("local: {error}")),
    }

    // Custom (OpenAI-compatible) endpoint — discover what the *configured*
    // endpoint actually serves and file it under that endpoint's key. One
    // endpoint's ids can then never merge into another's dropdown (the old
    // shared "custom" key mixed OpenRouter `:free` ids into NVIDIA NIM lists).
    if let Some(endpoint) = custom {
        let base = endpoint.base_url.trim().trim_end_matches('/').to_string();
        let key = endpoint
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty());
        // A remote endpoint without a key can't be listed — except OpenRouter's
        // public catalog and loopback servers, which need no key at all.
        if key.is_some() || is_openrouter_base(&base) || crate::llm::is_loopback_endpoint(&base) {
            let url = format!("{base}/models");
            match fetch_text(&url, key).await {
                Ok(body) => {
                    // OpenRouter's full catalog is enormous and mostly paid —
                    // the free-first philosophy surfaces only its `:free` ids.
                    // Every other endpoint lists exactly what it serves.
                    // An endpoint's `/models` lists everything it hosts —
                    // embeddings, rerankers, speech. Those ids can never answer
                    // a prompt, so they never enter the chat catalog (and the
                    // "N new" count stays truthful).
                    let models: Vec<String> = if is_openrouter_base(&base) {
                        parse_openrouter_free_models(&body)
                    } else {
                        crate::llm::parse_openai_model_list(&body)
                    }
                    .into_iter()
                    .filter(|id| crate::llm::is_chat_model(id))
                    .collect();
                    outcome.discovered.insert("custom".into(), models.len());
                    record_merge(
                        &mut outcome,
                        "custom",
                        &custom_catalog_key(Some(&base)),
                        models,
                    );
                }
                Err(error) => outcome.errors.push(format!("custom: {error}")),
            }
        }
    }

    // Gemini — only when the user's key is on file.
    if let Some(key) = gemini_key.filter(|key| !key.trim().is_empty()) {
        let url = format!("https://generativelanguage.googleapis.com/v1beta/models?key={key}");
        match fetch_text(&url, None).await {
            Ok(body) => {
                let models = parse_gemini_models(&body);
                outcome.discovered.insert("gemini".into(), models.len());
                record_merge(&mut outcome, "gemini", "gemini", models);
            }
            Err(error) => outcome.errors.push(format!("gemini: {error}")),
        }
    }

    // Hosted OpenAI-compatible gateways (Groq, Cerebras, OpenRouter, Mistral,
    // DeepSeek, xAI, Together, Fireworks, DeepInfra, SiliconFlow, Novita,
    // Hyperbolic, Moonshot, Zhipu, MiniMax, Qwen, Hugging Face, Perplexity,
    // SambaNova). Only a provider the user enabled *with a key* is probed: a
    // catalog is never invented from nothing, and no unauthenticated request
    // is made on the user's behalf.
    for gateway in gateways {
        let base = gateway.base_url.trim().trim_end_matches('/').to_string();
        let key = gateway
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty());
        let Some(key) = key else { continue };
        if base.is_empty() {
            continue;
        }
        match fetch_text(&format!("{base}/models"), Some(key)).await {
            Ok(body) => {
                let models: Vec<String> = crate::llm::parse_openai_model_list(&body)
                    .into_iter()
                    .filter(|id| crate::llm::is_chat_model(id))
                    .collect();
                if models.is_empty() {
                    continue;
                }
                outcome
                    .discovered
                    .insert(gateway.provider_id.clone(), models.len());
                record_merge(
                    &mut outcome,
                    &gateway.provider_id,
                    &gateway.provider_id,
                    models,
                );
            }
            Err(error) => outcome
                .errors
                .push(format!("{}: {error}", gateway.provider_id)),
        }
    }

    outcome
}

/// One hosted OpenAI-compatible provider to probe for its live model list.
/// `provider_id` is also its catalog key.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayEndpoint {
    pub provider_id: String,
    pub base_url: String,
    pub api_key: Option<String>,
}

/// True for the OpenRouter endpoint (its own host or a mirror subdomain).
fn is_openrouter_base(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "openrouter.ai" || host.ends_with(".openrouter.ai"))
}

/// Merge one source's models into the on-disk catalog and note how many were
/// new. `label` names the source in the outcome chip; `catalog_key` is where
/// they are stored (endpoint-scoped for Custom). A save failure degrades to an
/// error note (the scan still reports).
fn record_merge(
    outcome: &mut ModelRefreshOutcome,
    label: &str,
    catalog_key: &str,
    models: Vec<String>,
) {
    let path = catalog_path();
    let mut catalog = load_catalog(&path);
    let previous = catalog
        .providers
        .get(catalog_key)
        .cloned()
        .unwrap_or_default();
    // Prune as we store, so a catalog written before the chat filter existed
    // heals on the next refresh instead of carrying dead ids forever.
    let merged = chat_capable_discovered(catalog_key, &merge_models(&previous, &models));
    let added = merged.len().saturating_sub(previous.len());
    catalog.providers.insert(catalog_key.to_string(), merged);
    catalog.updated_at_ms = crate::settings::now_ms();
    if let Err(error) = save_catalog(&path, &catalog) {
        outcome
            .errors
            .push(format!("{label}: catalog not saved ({error})"));
        return;
    }
    outcome.added.insert(label.to_string(), added);
}

/// Tiny GET helper with a hard timeout — discovery must never hang a scan.
async fn fetch_text(url: &str, api_key: Option<&str>) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client.get(url);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    response.text().await.map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Engine-update chip
// ---------------------------------------------------------------------------

/// Summarize the git-based engine update scan into one chip:
/// any `update-failed` → failed; any `updated` → healed; else healthy.
pub fn engine_update_outcome(statuses: &[crate::EngineUpdateStatus]) -> AutopilotOutcome {
    let updated = statuses
        .iter()
        .filter(|status| status.status == "updated")
        .count();
    let failed = statuses
        .iter()
        .filter(|status| status.status == "update-failed" || status.status == "check-failed")
        .count();
    let current = statuses
        .iter()
        .filter(|status| status.status == "up-to-date")
        .count();
    let (status, detail) = if failed > 0 {
        (
            TaskStatus::Failed,
            format!(
                "{failed} engine(s) could not be updated, {updated} updated, {current} current"
            ),
        )
    } else if updated > 0 {
        (
            TaskStatus::Healed,
            format!("{updated} engine(s) updated, {current} already current"),
        )
    } else {
        (
            TaskStatus::Healthy,
            format!("{current} engine(s) already current"),
        )
    };
    AutopilotOutcome {
        task_id: "engine-updates".into(),
        title: "Engine updates".into(),
        status,
        detail,
    }
}

// ---------------------------------------------------------------------------
// Self-fix watch chip
// ---------------------------------------------------------------------------

/// Chip for the self-fix watch: what the scan does about the last code-agent
/// run's post-run auto-checks (decision made by
/// [`crate::maintenance::self_fix_watch`]).
pub fn self_fix_outcome(watch: &crate::maintenance::SelfFixWatch) -> AutopilotOutcome {
    use crate::maintenance::{PendingSelfFix, SelfFixWatch};

    /// Red check labels of a pending fix list — the chip names only the red
    /// ones (the list itself carries every check of the run).
    fn red_labels(pending: &PendingSelfFix) -> String {
        pending
            .checks
            .iter()
            .filter(|check| !check.ok)
            .map(|check| check.label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    let (status, detail) = match watch {
        SelfFixWatch::Disabled => (
            TaskStatus::Skipped,
            "watch turned off in settings".to_string(),
        ),
        SelfFixWatch::Idle => (
            TaskStatus::Skipped,
            "no auto-check results for the last code run".to_string(),
        ),
        SelfFixWatch::Green => (
            TaskStatus::Healthy,
            "the last code run's checks are green".to_string(),
        ),
        SelfFixWatch::Pending(pending) => (
            TaskStatus::Failed,
            format!(
                "{} red after the last code run — automatic fix run starting",
                red_labels(pending)
            ),
        ),
        SelfFixWatch::Retry(pending) => (
            TaskStatus::Failed,
            format!(
                "{} still red after the first fix pass — one backoff retry runs on the next scan",
                red_labels(pending)
            ),
        ),
        SelfFixWatch::NeedsAttention => (
            TaskStatus::Failed,
            "still red after the backoff retry — retry or roll back from the chat card".to_string(),
        ),
    };
    AutopilotOutcome {
        task_id: "self-fix".into(),
        title: "Self-fix watch".into(),
        status,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineUpdateStatus;
    use crate::maintenance::{CheckRecord, PendingSelfFix, SelfFixWatch};

    fn outcome(status: TaskStatus) -> AutopilotOutcome {
        AutopilotOutcome {
            task_id: "test".into(),
            title: "Test".into(),
            status,
            detail: String::new(),
        }
    }

    #[test]
    fn merge_models_keeps_curated_first_and_appends_new_discoveries() {
        let curated = vec!["a".to_string(), "b".to_string()];
        let discovered = vec![
            "c".to_string(),
            "a".to_string(),
            "b".to_string(),
            "d".to_string(),
        ];
        assert_eq!(
            merge_models(&curated, &discovered),
            vec![
                "a".to_string(),
                "b".to_string(),
                "c".to_string(),
                "d".to_string()
            ]
        );
    }

    #[test]
    fn merge_models_handles_empty_sides() {
        assert!(merge_models(&[], &[]).is_empty());
        assert_eq!(merge_models(&[], &["x".to_string()]), vec!["x".to_string()]);
        assert_eq!(merge_models(&["x".to_string()], &[]), vec!["x".to_string()]);
    }

    #[test]
    fn summarize_counts_statuses_and_picks_the_verdict() {
        assert_eq!(summarize(&[]).verdict, "all green");
        let clean = summarize(&[outcome(TaskStatus::Healthy), outcome(TaskStatus::Skipped)]);
        assert_eq!(
            (clean.healthy, clean.skipped, clean.verdict.as_str()),
            (1, 1, "all green")
        );

        let healed = summarize(&[outcome(TaskStatus::Healthy), outcome(TaskStatus::Healed)]);
        assert_eq!(healed.verdict, "healed and running clean");

        // A failure outranks a heal — the badge must not look green.
        let mixed = summarize(&[outcome(TaskStatus::Healed), outcome(TaskStatus::Failed)]);
        assert_eq!(
            (mixed.healed, mixed.failed, mixed.verdict.as_str()),
            (1, 1, "needs attention")
        );
    }

    #[test]
    fn build_report_summarizes_in_task_order() {
        let report = build_report(
            vec![
                AutopilotOutcome {
                    task_id: "models".into(),
                    title: "Model catalog".into(),
                    status: TaskStatus::Healed,
                    detail: "models updated: custom +2".into(),
                },
                skipped_outcome("engine-updates", "Engine updates", "opt-in"),
            ],
            10,
            20,
        );
        assert_eq!(report.started_at_ms, 10);
        assert_eq!(report.finished_at_ms, 20);
        assert_eq!(report.outcomes[0].task_id, "models");
        assert_eq!(report.outcomes[1].status, TaskStatus::Skipped);
        assert_eq!(report.summary.healed, 1);
        assert_eq!(report.summary.skipped, 1);
        assert_eq!(report.summary.verdict, "healed and running clean");
    }

    #[test]
    fn openrouter_parser_keeps_only_free_models() {
        let models = parse_openrouter_free_models(
            r#"{"data":[{"id":"openai/gpt-6"},{"id":"nvidia/nemotron-3-super-120b-a12b:free"},{"id":"google/gemma-4:free"}]}"#,
        );
        assert_eq!(
            models,
            vec![
                "google/gemma-4:free",
                "nvidia/nemotron-3-super-120b-a12b:free"
            ]
        );
        assert!(parse_openrouter_free_models("not json").is_empty());
    }

    #[test]
    fn openrouter_full_parser_keeps_free_and_paid_but_drops_non_chat() {
        let models = parse_openrouter_models(
            r#"{"data":[{"id":"openai/gpt-6"},{"id":"nvidia/nemotron-3-super-120b-a12b:free"},{"id":"google/gemma-4:free"},{"id":"openai/text-embedding-3-large"}]}"#,
        );
        // Paid ids are part of the catalog the user asked for; the free suffix
        // is what keeps them out of automatic routing until paid use is approved.
        assert_eq!(
            models,
            vec![
                "google/gemma-4:free",
                "nvidia/nemotron-3-super-120b-a12b:free",
                "openai/gpt-6"
            ]
        );
        // An embedding id cannot answer a prompt, so it never enters the chat slate.
        assert!(!models.iter().any(|id| id.contains("embedding")));
        assert!(parse_openrouter_models("not json").is_empty());
    }

    #[test]
    fn merged_models_with_uses_the_callers_catalog_snapshot() {
        let mut catalog = ModelCatalog::default();
        catalog
            .providers
            .insert("gemini".into(), vec!["live-discovered-model".into()]);
        let merged = merged_models_with(&catalog, "gemini", &["gemini-3.5-flash".to_string()]);
        assert_eq!(merged[0], "gemini-3.5-flash");
        assert!(merged.contains(&"live-discovered-model".to_string()));
    }

    #[test]
    fn invalidating_the_cache_forces_a_fresh_read() {
        let _ = load_catalog_cached();
        invalidate_catalog_cache();
        let before = catalog_reads();
        let _ = load_catalog_cached();
        assert!(
            catalog_reads() > before,
            "an invalidated cache must hit the file again"
        );
    }

    #[test]
    fn ollama_parser_lists_installed_model_tags() {
        let models = parse_ollama_tags(
            r#"{"models":[{"name":"qwen2.5-coder:14b"},{"name":"phi3.5:3.8b"}]}"#,
        );
        assert_eq!(models, vec!["phi3.5:3.8b", "qwen2.5-coder:14b"]);
        assert!(parse_ollama_tags("{}").is_empty());
    }

    #[test]
    fn gemini_parser_strips_prefix_and_filters_non_chat_models() {
        let models = parse_gemini_models(
            r#"{"models":[{"name":"models/gemini-3.5-flash"},{"name":"models/text-embedding-004"},{"name":"models/gemini-3.1-pro-preview"},{"name":"models/aqa"}]}"#,
        );
        assert_eq!(models, vec!["gemini-3.1-pro-preview", "gemini-3.5-flash"]);
        assert!(parse_gemini_models("[]").is_empty());
    }

    #[test]
    fn catalog_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model-catalog.json");
        let mut catalog = ModelCatalog {
            updated_at_ms: 42,
            ..Default::default()
        };
        catalog
            .providers
            .insert("local".into(), vec!["qwen2.5-coder:14b".into()]);
        save_catalog(&path, &catalog).unwrap();
        assert_eq!(load_catalog(&path), catalog);
        // Missing file degrades to an empty catalog, never an error.
        assert_eq!(
            load_catalog(&dir.path().join("absent.json")),
            ModelCatalog::default()
        );
    }

    #[test]
    fn merged_models_appends_discovered_ids_after_the_curated_slate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model-catalog.json");
        let mut catalog = ModelCatalog::default();
        catalog
            .providers
            .insert("local".into(), vec!["fresh-model:7b".into()]);
        save_catalog(&path, &catalog).unwrap();

        // `merged_models` reads the real catalog path; exercise the pure
        // merge the same way with the loaded catalog instead.
        let loaded = load_catalog(&path);
        let curated = vec!["qwen2.5-coder:7b".to_string()];
        assert_eq!(
            merge_models(&curated, loaded.providers.get("local").unwrap()),
            vec!["qwen2.5-coder:7b".to_string(), "fresh-model:7b".to_string()]
        );
    }

    #[test]
    fn custom_catalog_key_is_endpoint_scoped_and_normalized() {
        let nim = custom_catalog_key(Some("https://integrate.api.nvidia.com/v1"));
        // Blank/None = the provider default (NVIDIA NIM).
        assert_eq!(custom_catalog_key(None), nim);
        assert_eq!(custom_catalog_key(Some("   ")), nim);
        // Trailing slashes must not fork the key.
        assert_eq!(
            custom_catalog_key(Some("https://integrate.api.nvidia.com/v1/")),
            nim
        );
        assert_ne!(custom_catalog_key(Some(OPENROUTER_BASE_URL)), nim);
    }

    #[test]
    fn openrouter_free_ids_stay_out_of_other_endpoint_slates() {
        let mut catalog = ModelCatalog::default();
        catalog.providers.insert(
            custom_catalog_key(Some(OPENROUTER_BASE_URL)),
            vec!["qwen/qwen3-coder:free".into()],
        );
        catalog.providers.insert(
            custom_catalog_key(Some("https://integrate.api.nvidia.com/v1")),
            vec!["openai/gpt-oss-20b".into()],
        );
        let curated = vec!["z-ai/glm-5.3".to_string()];

        // The NVIDIA NIM dropdown: curated + NIM discoveries only — no `:free`.
        assert_eq!(
            merge_discovered(&catalog, &custom_catalog_key(None), &curated),
            vec!["z-ai/glm-5.3".to_string(), "openai/gpt-oss-20b".to_string()]
        );
        // The OpenRouter dropdown keeps its own `:free` discoveries.
        assert_eq!(
            merge_discovered(
                &catalog,
                &custom_catalog_key(Some(OPENROUTER_BASE_URL)),
                &curated
            ),
            vec![
                "z-ai/glm-5.3".to_string(),
                "qwen/qwen3-coder:free".to_string()
            ]
        );
    }

    /// Regression: an OpenAI-compatible `/models` lists embeddings and
    /// rerankers alongside chat models, and those ids used to reach the model
    /// dropdown — where picking one failed at chat time.
    #[test]
    fn custom_dropdown_drops_embeddings_and_rerankers() {
        let mut catalog = ModelCatalog::default();
        let key = custom_catalog_key(Some("https://integrate.api.nvidia.com/v1"));
        catalog.providers.insert(
            key.clone(),
            vec![
                "openai/gpt-oss-20b".into(),
                "nvidia/nv-embed-v1".into(),
                "nvidia/llama-3.2-nv-embedqa-1b-v2".into(),
                "cohere/rerank-4-pro".into(),
            ],
        );
        let curated = vec!["z-ai/glm-5.3".to_string()];
        assert_eq!(
            merge_discovered(&catalog, &key, &curated),
            vec!["z-ai/glm-5.3".to_string(), "openai/gpt-oss-20b".to_string()]
        );
    }

    /// The filter is scoped to Custom: other providers' catalogs are written by
    /// their own discovery sources and must not be pruned by a guess.
    #[test]
    fn other_providers_keep_their_discovered_ids_untouched() {
        let mut catalog = ModelCatalog::default();
        catalog
            .providers
            .insert("local".into(), vec!["nomic-embed-text:latest".into()]);
        assert_eq!(
            merge_discovered(&catalog, "local", &[]),
            vec!["nomic-embed-text:latest".to_string()]
        );
    }

    #[test]
    fn legacy_custom_entries_are_adopted_by_the_openrouter_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model-catalog.json");
        let mut catalog = ModelCatalog::default();
        catalog
            .providers
            .insert("custom".into(), vec!["qwen/qwen3-coder:free".into()]);
        save_catalog(&path, &catalog).unwrap();

        let loaded = load_catalog(&path);
        assert!(!loaded.providers.contains_key("custom"));
        assert_eq!(
            discovered_for_custom(&loaded, Some(OPENROUTER_BASE_URL)),
            vec!["qwen/qwen3-coder:free".to_string()]
        );
        // The legacy ids must NOT resurface under the NVIDIA NIM default
        // endpoint — that resurfacing was the bug.
        assert!(discovered_for_custom(&loaded, None).is_empty());
    }

    #[test]
    fn openrouter_hosts_are_recognized_for_the_free_catalog_filter() {
        assert!(is_openrouter_base(OPENROUTER_BASE_URL));
        assert!(is_openrouter_base("https://openrouter.ai/api/v1/"));
        assert!(!is_openrouter_base("https://integrate.api.nvidia.com/v1"));
        assert!(!is_openrouter_base("not a url"));
    }

    #[test]
    fn model_refresh_reports_heal_healthy_and_failure() {
        let healed = ModelRefreshOutcome {
            discovered: BTreeMap::from([("local".to_string(), 3)]),
            added: BTreeMap::from([("local".to_string(), 2)]),
            errors: Vec::new(),
        }
        .into_outcome();
        assert_eq!(healed.status, TaskStatus::Healed);
        assert!(healed.detail.contains("local +2"));

        let healthy = ModelRefreshOutcome {
            discovered: BTreeMap::from([("custom".to_string(), 30)]),
            added: BTreeMap::from([("custom".to_string(), 0)]),
            errors: Vec::new(),
        }
        .into_outcome();
        assert_eq!(healthy.status, TaskStatus::Healthy);
        assert!(healthy.detail.contains("up to date"));

        let failed = ModelRefreshOutcome {
            discovered: BTreeMap::new(),
            added: BTreeMap::new(),
            errors: vec!["local: connection refused".into()],
        }
        .into_outcome();
        assert_eq!(failed.status, TaskStatus::Failed);
        assert!(failed.detail.contains("connection refused"));
    }

    fn engine_status(status: &str) -> EngineUpdateStatus {
        EngineUpdateStatus {
            engine_id: "e".into(),
            display_name: "Engine".into(),
            current_version: None,
            available_version: None,
            update_available: status == "updated",
            status: status.into(),
            detail: String::new(),
        }
    }

    #[test]
    fn engine_update_chip_reflects_updates_and_failures() {
        let healed =
            engine_update_outcome(&[engine_status("updated"), engine_status("up-to-date")]);
        assert_eq!(healed.status, TaskStatus::Healed);
        assert!(healed.detail.contains("1 engine(s) updated"));

        let failed = engine_update_outcome(&[engine_status("update-failed")]);
        assert_eq!(failed.status, TaskStatus::Failed);

        let healthy =
            engine_update_outcome(&[engine_status("up-to-date"), engine_status("manual")]);
        assert_eq!(healthy.status, TaskStatus::Healthy);
    }

    #[test]
    fn settings_default_keeps_self_maintenance_on_and_engine_pulls_opt_in() {
        let settings = AutopilotSettings::default();
        assert!(settings.enabled);
        assert!(settings.auto_model_refresh);
        assert!(settings.auto_engine_heal);
        assert!(settings.auto_job_recovery);
        // The self-fix watch is self-maintenance — on by default (the fix
        // itself still needs edits enabled and a checkpoint before it runs).
        assert!(settings.auto_self_fix);
        // Pulling engine code is deliberate — off until the user opts in.
        assert!(!settings.auto_engine_update);
    }

    #[test]
    fn self_fix_chip_reports_pending_fixes_and_the_backoff_budget() {
        let disabled = self_fix_outcome(&SelfFixWatch::Disabled);
        assert_eq!(disabled.status, TaskStatus::Skipped);
        assert_eq!(
            self_fix_outcome(&SelfFixWatch::Idle).status,
            TaskStatus::Skipped
        );
        assert_eq!(
            self_fix_outcome(&SelfFixWatch::Green).status,
            TaskStatus::Healthy
        );

        let pending = self_fix_outcome(&SelfFixWatch::Pending(PendingSelfFix {
            run_id: "run-1".into(),
            pass: 1,
            checks: vec![
                // Pending carries every check of the run (green + red) — the
                // chip names only the red ones.
                CheckRecord {
                    label: "Build".into(),
                    command: "npm run build".into(),
                    ok: true,
                    failure: None,
                },
                CheckRecord {
                    label: "Test".into(),
                    command: "npm test".into(),
                    ok: false,
                    failure: None,
                },
                CheckRecord {
                    label: "Lint".into(),
                    command: "npm run lint".into(),
                    ok: false,
                    failure: None,
                },
            ],
        }));
        assert_eq!(pending.task_id, "self-fix");
        assert_eq!(pending.status, TaskStatus::Failed);
        assert!(
            pending.detail.contains("Test, Lint red"),
            "{}",
            pending.detail
        );
        assert!(
            !pending.detail.contains("Build"),
            "green checks must not be named: {}",
            pending.detail
        );
        assert!(
            pending.detail.contains("automatic fix run"),
            "{}",
            pending.detail
        );

        // A failed first pass earns one backoff retry on the next scan.
        let retry = self_fix_outcome(&SelfFixWatch::Retry(PendingSelfFix {
            run_id: "run-1".into(),
            pass: 2,
            checks: vec![CheckRecord {
                label: "Test".into(),
                command: "npm test".into(),
                ok: false,
                failure: None,
            }],
        }));
        assert_eq!(retry.status, TaskStatus::Failed);
        assert!(retry.detail.contains("backoff retry"), "{}", retry.detail);
        assert!(retry.detail.contains("next scan"), "{}", retry.detail);
        assert!(retry.detail.contains("Test"), "{}", retry.detail);

        // A failed retry spends the budget — needs attention, no loop.
        let needs = self_fix_outcome(&SelfFixWatch::NeedsAttention);
        assert_eq!(needs.status, TaskStatus::Failed);
        assert!(needs.detail.contains("roll back"), "{}", needs.detail);
    }
}
