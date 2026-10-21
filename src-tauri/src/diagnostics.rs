//! Diagnostics log surface for the in-app Diagnostics page.
//!
//! The app writes a JSONL log (`nexora-game-studio.jsonl`); this module
//! parses it, filters it down to the high-signal troubleshooting events
//! (`llm_chat_failed`, engine recovery), and renders the one-click export
//! bundle users attach to bug reports.

use serde::{Deserialize, Serialize};

/// Chat failure trace — one line per failed LLM chat call.
pub const LLM_CHAT_FAILED_EVENT: &str = "llm_chat_failed";
/// Engine recovery lifecycle — watchdog restarts of local AI engines.
pub const ENGINE_RECOVERY_EVENT: &str = "engine_recovery";
/// Autopilot self-maintenance — model refresh, engine heal, job recovery.
pub const AUTOPILOT_EVENT: &str = "autopilot";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsEntry {
    pub timestamp_ms: u64,
    pub level: String,
    pub event: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct RawLogLine {
    timestamp_ms: u64,
    level: String,
    event: String,
    message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsExport {
    pub app: String,
    pub version: String,
    pub exported_at_ms: u64,
    pub source: String,
    pub filter: String,
    pub entry_count: usize,
    pub entries: Vec<DiagnosticsEntry>,
}

/// A log event the Diagnostics page surfaces.
pub fn is_diagnostic_event(event: &str) -> bool {
    event == LLM_CHAT_FAILED_EVENT
        || event.starts_with(ENGINE_RECOVERY_EVENT)
        || event.starts_with(AUTOPILOT_EVENT)
}

/// Parse JSONL log text into entries. Malformed lines (for example a line
/// truncated by a crash mid-write) are skipped, never fatal.
pub fn parse_entries(log_text: &str) -> Vec<DiagnosticsEntry> {
    log_text
        .lines()
        .filter_map(|line| serde_json::from_str::<RawLogLine>(line).ok())
        .map(|raw| DiagnosticsEntry {
            timestamp_ms: raw.timestamp_ms,
            level: raw.level,
            event: raw.event,
            message: raw.message,
        })
        .collect()
}

/// Apply the user-facing filter: one event family, or both (`"all"` and any
/// unknown value fall back to both diagnostic families — never the whole log).
pub fn filter_entries(entries: Vec<DiagnosticsEntry>, filter: &str) -> Vec<DiagnosticsEntry> {
    entries
        .into_iter()
        .filter(|entry| match filter {
            LLM_CHAT_FAILED_EVENT => entry.event == LLM_CHAT_FAILED_EVENT,
            ENGINE_RECOVERY_EVENT => entry.event.starts_with(ENGINE_RECOVERY_EVENT),
            AUTOPILOT_EVENT => entry.event.starts_with(AUTOPILOT_EVENT),
            _ => is_diagnostic_event(&entry.event),
        })
        .collect()
}

/// Render the export bundle: metadata first so a pasted file is
/// self-describing, then the filtered entries in log order.
pub fn render_export(
    source: &str,
    filter: &str,
    entries: &[DiagnosticsEntry],
    now_ms: u64,
) -> Result<String, serde_json::Error> {
    let bundle = DiagnosticsExport {
        app: "Nexora Game Studio".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        exported_at_ms: now_ms,
        source: source.to_string(),
        filter: filter.to_string(),
        entry_count: entries.len(),
        entries: entries.to_vec(),
    };
    serde_json::to_string_pretty(&bundle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const SAMPLE: &str = concat!(
        "{\"timestamp_ms\":1,\"level\":\"INFO\",\"event\":\"application_startup\",\"message\":\"starting\"}\n",
        "{\"timestamp_ms\":2,\"level\":\"ERROR\",\"event\":\"llm_chat_failed\",\"message\":\"boom (active provider: Gemini)\"}\n",
        "not json at all\n",
        "{\"timestamp_ms\":3,\"level\":\"WARN\",\"event\":\"engine_recovery\",\"message\":\"[watchdog] A1111 unhealthy — restarting\"}\n",
        "{\"timestamp_ms\":4,\"level\":\"ERROR\",\"event\":\"engine_recovery\",\"message\":\"[watchdog] A1111 restart failed: timeout\"}\n",
        "{\"timestamp_ms\":5,\"level\":\"INFO\",\"event\":\"engine_recovery\",\"message\":\"[watchdog] A1111 restarted\"}\n",
        "{\"timestamp_ms\":6,\"level\":\"ERROR\",\"event\":\"project_open_failed\",\"message\":\"missing manifest\"}\n",
        "{\"truncated\":",
    );

    #[test]
    fn parse_entries_skips_malformed_lines_and_keeps_valid_ones() {
        let entries = parse_entries(SAMPLE);
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[1].event, LLM_CHAT_FAILED_EVENT);
        assert_eq!(entries[1].level, "ERROR");
    }

    #[test]
    fn filter_selects_each_surface_and_unknown_falls_back_to_both_families() {
        let entries = parse_entries(SAMPLE);

        let chat = filter_entries(entries.clone(), LLM_CHAT_FAILED_EVENT);
        assert_eq!(chat.len(), 1);
        assert!(chat.iter().all(|e| e.event == LLM_CHAT_FAILED_EVENT));

        let engine = filter_entries(entries.clone(), ENGINE_RECOVERY_EVENT);
        assert_eq!(engine.len(), 3);
        assert!(
            engine
                .iter()
                .all(|e| e.event.starts_with(ENGINE_RECOVERY_EVENT))
        );

        for filter in ["all", "", "something-else"] {
            let all = filter_entries(entries.clone(), filter);
            assert_eq!(all.len(), 4, "filter {filter:?} should show both families");
        }
    }

    #[test]
    fn render_export_bundles_self_describing_metadata_and_entries() {
        let entries = filter_entries(parse_entries(SAMPLE), "all");
        let json =
            render_export("C:\\logs\\nexora-game-studio.jsonl", "all", &entries, 42).unwrap();
        let bundle: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(bundle["app"], "Nexora Game Studio");
        assert_eq!(bundle["exportedAtMs"], 42);
        assert_eq!(bundle["filter"], "all");
        assert_eq!(bundle["entryCount"], 4);
        assert_eq!(bundle["source"], "C:\\logs\\nexora-game-studio.jsonl");
        assert_eq!(bundle["entries"][0]["event"], LLM_CHAT_FAILED_EVENT);
    }

    #[test]
    fn autopilot_events_surface_as_their_own_family() {
        let text = concat!(
            "{\"timestamp_ms\":1,\"level\":\"INFO\",\"event\":\"autopilot\",\"message\":\"models: updated\"}\n",
            "{\"timestamp_ms\":2,\"level\":\"ERROR\",\"event\":\"autopilot\",\"message\":\"engines: restart failed\"}\n",
            "{\"timestamp_ms\":3,\"level\":\"INFO\",\"event\":\"application_shutdown\",\"message\":\"bye\"}\n",
        );
        let entries = parse_entries(text);

        let family = filter_entries(entries.clone(), AUTOPILOT_EVENT);
        assert_eq!(family.len(), 2);
        assert!(family.iter().all(|e| e.event.starts_with(AUTOPILOT_EVENT)));

        // "all" shows every diagnostic family, autopilot included.
        assert_eq!(filter_entries(entries, "all").len(), 2);
    }

    #[test]
    fn json_logger_lines_round_trip_through_parse_and_filter() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("nested").join("app.jsonl");
        let logger = crate::logging::JsonLogger::new(log_path.clone()).unwrap();
        logger.info("application_startup", "starting");
        logger.error("llm_chat_failed", "boom");
        logger.warn(
            "engine_recovery",
            "[watchdog] ComfyUI unhealthy — restarting",
        );
        logger.info("engine_recovery", "[watchdog] ComfyUI restarted");
        logger.error("project_create_failed", "unrelated");

        let text = std::fs::read_to_string(&log_path).unwrap();
        let surfaced = filter_entries(parse_entries(&text), "all");
        assert_eq!(surfaced.len(), 3);
        assert_eq!(
            surfaced
                .iter()
                .map(|entry| entry.event.as_str())
                .collect::<Vec<_>>(),
            vec![
                LLM_CHAT_FAILED_EVENT,
                ENGINE_RECOVERY_EVENT,
                ENGINE_RECOVERY_EVENT
            ]
        );
    }
}
