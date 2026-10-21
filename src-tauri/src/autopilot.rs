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
/// `"gemini"`, `"custom"`, `"local"` — same keys the UI dropdowns use).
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

pub fn load_catalog(path: &Path) -> ModelCatalog {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str(&data).ok())
        .unwrap_or_default()
}

pub fn save_catalog(path: &Path, catalog: &ModelCatalog) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(catalog)?)?;
    std::fs::rename(temporary, path)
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

/// Curated list enriched with anything the catalog discovered for this
/// provider key. Missing catalog = curated list unchanged.
pub fn merged_models(provider_key: &str, curated: &[String]) -> Vec<String> {
    let catalog = load_catalog(&catalog_path());
    match catalog.providers.get(provider_key) {
        Some(discovered) => merge_models(curated, discovered),
        None => curated.to_vec(),
    }
}

/// OpenRouter `/models` payload → free-tier model ids (`:free`), sorted.
/// The app's philosophy is free-first (see `model_info_for`), so only free
/// models are surfaced from the (very large) live catalog.
pub fn parse_openrouter_free_models(json: &str) -> Vec<String> {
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
        .filter(|id| id.ends_with(":free"))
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
pub async fn refresh_model_catalog(gemini_key: Option<String>) -> ModelRefreshOutcome {
    let mut outcome = ModelRefreshOutcome::default();

    // Local Ollama engine — the offline model slate.
    match fetch_text("http://localhost:11434/api/tags", None).await {
        Ok(body) => {
            let models = parse_ollama_tags(&body);
            outcome.discovered.insert("local".into(), models.len());
            record_merge(&mut outcome, "local", models);
        }
        Err(error) => outcome.errors.push(format!("local: {error}")),
    }

    // OpenRouter free-tier catalog (public endpoint, no key required).
    match fetch_text("https://openrouter.ai/api/v1/models", None).await {
        Ok(body) => {
            let models = parse_openrouter_free_models(&body);
            outcome.discovered.insert("custom".into(), models.len());
            record_merge(&mut outcome, "custom", models);
        }
        Err(error) => outcome.errors.push(format!("openrouter: {error}")),
    }

    // Gemini — only when the user's key is on file.
    if let Some(key) = gemini_key.filter(|key| !key.trim().is_empty()) {
        let url = format!("https://generativelanguage.googleapis.com/v1beta/models?key={key}");
        match fetch_text(&url, None).await {
            Ok(body) => {
                let models = parse_gemini_models(&body);
                outcome.discovered.insert("gemini".into(), models.len());
                record_merge(&mut outcome, "gemini", models);
            }
            Err(error) => outcome.errors.push(format!("gemini: {error}")),
        }
    }

    outcome
}

/// Merge one source's models into the on-disk catalog and note how many were
/// new. A save failure degrades to an error note (the scan still reports).
fn record_merge(outcome: &mut ModelRefreshOutcome, key: &str, models: Vec<String>) {
    let path = catalog_path();
    let mut catalog = load_catalog(&path);
    let previous = catalog.providers.get(key).cloned().unwrap_or_default();
    let merged = merge_models(&previous, &models);
    let added = merged.len().saturating_sub(previous.len());
    catalog.providers.insert(key.to_string(), merged);
    catalog.updated_at_ms = crate::settings::now_ms();
    if let Err(error) = save_catalog(&path, &catalog) {
        outcome
            .errors
            .push(format!("{key}: catalog not saved ({error})"));
        return;
    }
    outcome.added.insert(key.to_string(), added);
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
