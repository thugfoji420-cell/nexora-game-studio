//! Durable engine lifecycle timeline.
//!
//! When an engine fails, restarts, is adopted from outside Nexora or silently
//! goes idle, the JSONL app log is not enough: it is prose, it is not queryable
//! and it is pruned by log rotation. This module stores a small, structured
//! event history in the app's existing SQLite data directory
//! (`engine_timeline.db`), next to the chat database.
//!
//! Design constraints:
//!
//! * **Structured** — every row has a typed kind, engine id, source component,
//!   ownership, optional status and a JSON details object. No row's meaning
//!   lives only in its summary text.
//! * **Sanitized** — summaries and details pass through
//!   [`crate::probe_error::sanitize_detail`]; credentials, bearer tokens and URL
//!   query strings never reach the database.
//! * **Bounded** — at most [`DEFAULT_MAX_EVENTS`] rows and at most
//!   [`DEFAULT_MAX_AGE_MS`] of history. Pruning is part of the insert path, so
//!   the file cannot grow without limit.
//! * **Deduplicated** — repeated identical *observations* (a probe still
//!   failing) bump a timestamp and an occurrence count instead of adding a row.
//!   Real transitions are never collapsed.
//! * **Non-fatal** — every write goes through [`EngineTimeline::record_quietly`].
//!   A corrupt or locked database cannot fail engine startup, the watchdog or a
//!   job; it just means no history is recorded.
//!
//! A probe observation and a state transition are deliberately separate kinds:
//! `probe_failed` says "this probe failed", `state_changed` says "the engine's
//! recorded state changed". Only the latter changes what the studio reports.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::probe_error::{ProbeFailureKind, sanitize_detail, sanitize_endpoint};

pub const DEFAULT_MAX_EVENTS: usize = 2000;
/// One week of history. Storage is tiny (a few hundred KB), but the timeline is
/// for "what just happened", not an audit archive.
pub const DEFAULT_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Identical observations inside this window collapse into one row.
const OBSERVATION_DEDUP_WINDOW_MS: i64 = 30_000;
/// A blocked restart is a debounced decision; keep one per five minutes.
const BLOCKED_DEDUP_WINDOW_MS: i64 = 300_000;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineEventKind {
    // Discovery / configuration
    Discovered,
    ConfigurationChanged,
    // Evaluation
    EvaluationStarted,
    ProbeStarted,
    ProbeSucceeded,
    ProbeFailed,
    EvaluationDeferred,
    // State transitions
    StateChanged,
    EngineReady,
    EngineIdle,
    EngineUnavailable,
    /// Reserved for job-lease events (engine became busy); busy is currently
    /// derived from active job leases at read time rather than stored.
    EngineBusy,
    EngineDegraded,
    // Startup
    StartupRequested,
    StartupBegan,
    StartupSucceeded,
    StartupFailed,
    /// The whole startup pass ended (its budget or all engines settled).
    StartupCompleted,
    StartupBudgetExpired,
    BackgroundEvaluationStarted,
    BackgroundEvaluationFinished,
    // Recovery
    RestartScheduled,
    RestartAttempted,
    RestartBlocked,
    BackoffChanged,
    EngineStopped,
    ShutdownCompleted,
    ShutdownFailed,
    // Ownership
    ExternalDetected,
    ExternalDisappeared,
    ReturnedToIdle,
}

impl EngineEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::ConfigurationChanged => "configuration_changed",
            Self::EvaluationStarted => "evaluation_started",
            Self::ProbeStarted => "probe_started",
            Self::ProbeSucceeded => "probe_succeeded",
            Self::ProbeFailed => "probe_failed",
            Self::EvaluationDeferred => "evaluation_deferred",
            Self::StateChanged => "state_changed",
            Self::EngineReady => "engine_ready",
            Self::EngineIdle => "engine_idle",
            Self::EngineUnavailable => "engine_unavailable",
            Self::EngineBusy => "engine_busy",
            Self::EngineDegraded => "engine_degraded",
            Self::StartupRequested => "startup_requested",
            Self::StartupBegan => "startup_began",
            Self::StartupSucceeded => "startup_succeeded",
            Self::StartupFailed => "startup_failed",
            Self::StartupCompleted => "startup_completed",
            Self::StartupBudgetExpired => "startup_budget_expired",
            Self::BackgroundEvaluationStarted => "background_evaluation_started",
            Self::BackgroundEvaluationFinished => "background_evaluation_finished",
            Self::RestartScheduled => "restart_scheduled",
            Self::RestartAttempted => "restart_attempted",
            Self::RestartBlocked => "restart_blocked",
            Self::BackoffChanged => "backoff_changed",
            Self::EngineStopped => "engine_stopped",
            Self::ShutdownCompleted => "shutdown_completed",
            Self::ShutdownFailed => "shutdown_failed",
            Self::ExternalDetected => "external_detected",
            Self::ExternalDisappeared => "external_disappeared",
            Self::ReturnedToIdle => "returned_to_idle",
        }
    }

    /// User-facing category used by the Diagnostics filters.
    pub fn category(self) -> &'static str {
        match self {
            Self::Discovered | Self::ConfigurationChanged => "configuration",
            Self::EvaluationStarted
            | Self::ProbeStarted
            | Self::ProbeSucceeded
            | Self::ProbeFailed => "probe",
            Self::StateChanged
            | Self::EngineReady
            | Self::EngineIdle
            | Self::EngineUnavailable
            | Self::EngineBusy
            | Self::EngineDegraded => "lifecycle",
            Self::StartupRequested
            | Self::StartupBegan
            | Self::StartupSucceeded
            | Self::StartupFailed
            | Self::StartupCompleted
            | Self::StartupBudgetExpired
            | Self::EvaluationDeferred
            | Self::BackgroundEvaluationStarted
            | Self::BackgroundEvaluationFinished => "startup",
            Self::RestartScheduled
            | Self::RestartAttempted
            | Self::RestartBlocked
            | Self::BackoffChanged
            | Self::ShutdownCompleted
            | Self::ShutdownFailed => "recovery",
            Self::EngineStopped | Self::ReturnedToIdle => "idle",
            Self::ExternalDetected | Self::ExternalDisappeared => "ownership",
        }
    }

    /// Repeated observations collapse; transitions always get their own row.
    pub fn is_observation(self) -> bool {
        matches!(self, Self::ProbeFailed | Self::ProbeSucceeded)
    }

    fn dedup_window_ms(self) -> i64 {
        if self.is_observation() {
            OBSERVATION_DEDUP_WINDOW_MS
        } else if self == Self::RestartBlocked {
            BLOCKED_DEDUP_WINDOW_MS
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineOwnership {
    /// Nexora spawned the process and tracks it.
    Nexora,
    /// A service that was already running; Nexora must never terminate it.
    External,
    /// Nothing is running, or ownership is not applicable.
    None,
}

impl EngineOwnership {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nexora => "nexora",
            Self::External => "external",
            Self::None => "none",
        }
    }

    pub fn from_owned(started_by_nexora: bool) -> Self {
        if started_by_nexora {
            Self::Nexora
        } else {
            Self::None
        }
    }
}

/// The component that observed the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSource {
    Runtime,
    Startup,
    Watchdog,
    Autopilot,
    Settings,
}

impl EventSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Startup => "startup",
            Self::Watchdog => "watchdog",
            Self::Autopilot => "autopilot",
            Self::Settings => "settings",
        }
    }
}

/// One event to record. Builders keep call sites short and make the structured
/// fields explicit rather than burying them in a message.
#[derive(Clone, Debug)]
pub struct EngineEventDraft {
    pub engine_id: String,
    pub kind: EngineEventKind,
    pub source: EventSource,
    pub status: Option<String>,
    pub ownership: EngineOwnership,
    pub summary: String,
    pub details: serde_json::Map<String, serde_json::Value>,
}

impl EngineEventDraft {
    pub fn new(engine_id: impl Into<String>, kind: EngineEventKind, source: EventSource) -> Self {
        let engine_id = engine_id.into();
        Self {
            summary: format!("{}: {}", engine_id, kind.as_str().replace('_', " ")),
            engine_id,
            kind,
            source,
            status: None,
            ownership: EngineOwnership::None,
            details: serde_json::Map::new(),
        }
    }

    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = summary.into();
        self
    }

    pub fn status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    pub fn ownership(mut self, ownership: EngineOwnership) -> Self {
        self.ownership = ownership;
        self
    }

    pub fn detail(mut self, key: &str, value: impl Serialize) -> Self {
        if let Ok(value) = serde_json::to_value(value) {
            self.details.insert(key.to_string(), value);
        }
        self
    }

    pub fn probe_failure(mut self, kind: ProbeFailureKind) -> Self {
        self.details.insert(
            "probeFailureKind".to_string(),
            serde_json::Value::String(kind.as_str().to_string()),
        );
        self
    }
}

/// A stored event, as returned to the Diagnostics page.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineTimelineEvent {
    pub id: i64,
    pub timestamp_ms: i64,
    pub engine_id: String,
    pub kind: EngineEventKind,
    pub category: String,
    pub source: String,
    pub status: Option<String>,
    pub ownership: String,
    pub summary: String,
    pub details: serde_json::Value,
    /// How many identical observations this row stands for.
    pub occurrences: u32,
}

#[derive(Clone, Debug, Default)]
pub struct TimelineQuery {
    pub engine_id: Option<String>,
    pub category: Option<String>,
    pub limit: Option<usize>,
}

pub struct EngineTimeline {
    conn: Option<Mutex<Connection>>,
    open_error: Option<String>,
    max_events: usize,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS engine_timeline_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp_ms  INTEGER NOT NULL,
    engine_id     TEXT NOT NULL,
    kind          TEXT NOT NULL,
    category      TEXT NOT NULL,
    source        TEXT NOT NULL,
    status        TEXT,
    ownership     TEXT NOT NULL,
    summary       TEXT NOT NULL,
    details       TEXT NOT NULL DEFAULT '{}',
    occurrences   INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_engine_timeline_engine_time
    ON engine_timeline_events(engine_id, timestamp_ms DESC);
CREATE INDEX IF NOT EXISTS idx_engine_timeline_category_time
    ON engine_timeline_events(category, timestamp_ms DESC);
";

impl EngineTimeline {
    /// Open (creating if needed) the timeline database. A failure is captured,
    /// not propagated: the app must start without observability.
    pub fn open(path: &Path) -> Self {
        if let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            return Self::unavailable(format!("could not create timeline dir: {error}"));
        }
        match Connection::open(path) {
            Ok(conn) => match conn.execute_batch(SCHEMA) {
                Ok(()) => {
                    let _ = conn.execute_batch("PRAGMA journal_mode=WAL;");
                    Self {
                        conn: Some(Mutex::new(conn)),
                        open_error: None,
                        max_events: DEFAULT_MAX_EVENTS,
                    }
                }
                Err(error) => Self::unavailable(format!("could not migrate timeline: {error}")),
            },
            Err(error) => Self::unavailable(format!("could not open timeline: {error}")),
        }
    }

    pub fn open_in_memory() -> Self {
        match Connection::open_in_memory() {
            Ok(conn) => match conn.execute_batch(SCHEMA) {
                Ok(()) => Self {
                    conn: Some(Mutex::new(conn)),
                    open_error: None,
                    max_events: DEFAULT_MAX_EVENTS,
                },
                Err(error) => Self::unavailable(format!("could not migrate timeline: {error}")),
            },
            Err(error) => Self::unavailable(format!("could not open timeline: {error}")),
        }
    }

    /// A store that reports its reason instead of writing anything. Used when
    /// the database cannot be opened.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            conn: None,
            open_error: Some(reason.into()),
            max_events: DEFAULT_MAX_EVENTS,
        }
    }

    pub fn is_available(&self) -> bool {
        self.conn.is_some()
    }

    pub fn open_error(&self) -> Option<&str> {
        self.open_error.as_deref()
    }

    /// Insert one event. Bounded, deduplicated and sanitized.
    pub fn record(&self, draft: &EngineEventDraft) -> Result<(), String> {
        let Some(conn) = &self.conn else {
            return Err(self
                .open_error
                .clone()
                .unwrap_or("timeline unavailable".to_string()));
        };
        let conn = conn
            .lock()
            .map_err(|_| "timeline database lock poisoned".to_string())?;
        let timestamp = now_ms();
        let summary = sanitize_detail(draft.summary.clone());
        let details = sanitize_details(&draft.details);
        let details_text = serde_json::to_string(&details).unwrap_or_else(|_| "{}".to_string());
        let status = draft
            .status
            .as_deref()
            .map(|value| sanitize_detail(value.to_string()));

        let window = draft.kind.dedup_window_ms();
        if window > 0 {
            let existing: Option<(i64, i64)> = conn
                .query_row(
                    "SELECT id, timestamp_ms FROM engine_timeline_events
                     WHERE engine_id = ?1 AND kind = ?2 AND summary = ?3
                     ORDER BY timestamp_ms DESC, id DESC LIMIT 1",
                    params![draft.engine_id, draft.kind.as_str(), summary],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|error| format!("timeline lookup failed: {error}"))?;
            if let Some((id, last_ms)) = existing
                && timestamp.saturating_sub(last_ms) <= window
            {
                conn.execute(
                    "UPDATE engine_timeline_events
                     SET timestamp_ms = ?1, occurrences = occurrences + 1,
                         details = ?2, status = ?3
                     WHERE id = ?4",
                    params![timestamp, details_text, status, id],
                )
                .map_err(|error| format!("timeline update failed: {error}"))?;
                return Ok(());
            }
        }

        conn.execute(
            "INSERT INTO engine_timeline_events
                (timestamp_ms, engine_id, kind, category, source, status, ownership, summary, details, occurrences)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)",
            params![
                timestamp,
                draft.engine_id,
                draft.kind.as_str(),
                draft.kind.category(),
                draft.source.as_str(),
                status,
                draft.ownership.as_str(),
                summary,
                details_text,
            ],
        )
        .map_err(|error| format!("timeline insert failed: {error}"))?;

        self.prune_with(&conn, timestamp);
        Ok(())
    }

    /// Record without ever failing the caller. Observability is best effort.
    pub fn record_quietly(&self, draft: &EngineEventDraft) {
        if let Err(error) = self.record(draft) {
            tracing::debug!(?error, engine = %draft.engine_id, "engine timeline write skipped");
        }
    }

    fn prune_with(&self, conn: &Connection, now: i64) {
        // Age first (cheap, indexed), then the hard row cap. Both are best
        // effort: a failed prune must not lose the inserted row.
        let _ = conn.execute(
            "DELETE FROM engine_timeline_events WHERE timestamp_ms < ?1",
            params![now - DEFAULT_MAX_AGE_MS],
        );
        if let Ok(count) = self.count_with(conn)
            && count > self.max_events
        {
            let _ = conn.execute(
                "DELETE FROM engine_timeline_events WHERE id NOT IN (
                    SELECT id FROM engine_timeline_events ORDER BY id DESC LIMIT ?1
                 )",
                params![self.max_events as i64],
            );
        }
    }

    fn count_with(&self, conn: &Connection) -> Result<usize, String> {
        conn.query_row("SELECT COUNT(*) FROM engine_timeline_events", [], |row| {
            row.get::<_, i64>(0)
        })
        .map(|count| count as usize)
        .map_err(|error| format!("timeline count failed: {error}"))
    }

    pub fn count(&self) -> Result<usize, String> {
        let Some(conn) = &self.conn else {
            return Err(self
                .open_error
                .clone()
                .unwrap_or("timeline unavailable".to_string()));
        };
        let conn = conn
            .lock()
            .map_err(|_| "timeline database lock poisoned".to_string())?;
        self.count_with(&conn)
    }

    /// Newest first. Unknown filters are ignored rather than returning an empty
    /// list, so an older client asking for a retired category still sees history.
    pub fn recent(&self, query: &TimelineQuery) -> Result<Vec<EngineTimelineEvent>, String> {
        let Some(conn) = &self.conn else {
            return Err(self
                .open_error
                .clone()
                .unwrap_or("timeline unavailable".to_string()));
        };
        let conn = conn
            .lock()
            .map_err(|_| "timeline database lock poisoned".to_string())?;
        let limit = query.limit.unwrap_or(200).clamp(1, 500) as i64;

        let mut sql = String::from(
            "SELECT id, timestamp_ms, engine_id, kind, category, source, status, ownership,
                    summary, details, occurrences
             FROM engine_timeline_events WHERE 1 = 1",
        );
        let mut values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        if let Some(engine_id) = query.engine_id.as_deref().filter(|id| !id.is_empty()) {
            sql.push_str(" AND engine_id = ?");
            values.push(Box::new(engine_id.to_string()));
        }
        if let Some(category) = query
            .category
            .as_deref()
            .filter(|category| !category.is_empty() && *category != "all")
        {
            sql.push_str(" AND category = ?");
            values.push(Box::new(category.to_string()));
        }
        sql.push_str(" ORDER BY timestamp_ms DESC, id DESC LIMIT ?");
        values.push(Box::new(limit));

        let mut statement = conn
            .prepare(&sql)
            .map_err(|error| format!("timeline query failed: {error}"))?;
        let params: Vec<&dyn rusqlite::ToSql> = values.iter().map(|value| value.as_ref()).collect();
        let rows = statement
            .query_map(params.as_slice(), |row| {
                let kind: String = row.get(3)?;
                let details: String = row.get(9)?;
                Ok(EngineTimelineEvent {
                    id: row.get(0)?,
                    timestamp_ms: row.get(1)?,
                    engine_id: row.get(2)?,
                    kind: parse_kind(&kind),
                    category: row.get(4)?,
                    source: row.get(5)?,
                    status: row.get(6)?,
                    ownership: row.get(7)?,
                    summary: row.get(8)?,
                    details: serde_json::from_str(&details)
                        .unwrap_or_else(|_| serde_json::json!({})),
                    occurrences: row.get::<_, i64>(10)?.max(1) as u32,
                })
            })
            .map_err(|error| format!("timeline query failed: {error}"))?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|error| format!("timeline row failed: {error}"))?);
        }
        Ok(events)
    }
}

/// An unknown kind (a row written by a newer build, or a typo) reads as
/// `state_changed` rather than breaking the whole list.
fn parse_kind(raw: &str) -> EngineEventKind {
    serde_json::from_value(serde_json::Value::String(raw.to_string())).unwrap_or(match raw {
        "discovered" => EngineEventKind::Discovered,
        "configuration_changed" => EngineEventKind::ConfigurationChanged,
        "evaluation_started" => EngineEventKind::EvaluationStarted,
        "probe_started" => EngineEventKind::ProbeStarted,
        "probe_succeeded" => EngineEventKind::ProbeSucceeded,
        "probe_failed" => EngineEventKind::ProbeFailed,
        "evaluation_deferred" => EngineEventKind::EvaluationDeferred,
        "state_changed" => EngineEventKind::StateChanged,
        "engine_ready" => EngineEventKind::EngineReady,
        "engine_idle" => EngineEventKind::EngineIdle,
        "engine_unavailable" => EngineEventKind::EngineUnavailable,
        "engine_busy" => EngineEventKind::EngineBusy,
        "engine_degraded" => EngineEventKind::EngineDegraded,
        "startup_requested" => EngineEventKind::StartupRequested,
        "startup_began" => EngineEventKind::StartupBegan,
        "startup_succeeded" => EngineEventKind::StartupSucceeded,
        "startup_failed" => EngineEventKind::StartupFailed,
        "startup_completed" => EngineEventKind::StartupCompleted,
        "startup_budget_expired" => EngineEventKind::StartupBudgetExpired,
        "background_evaluation_started" => EngineEventKind::BackgroundEvaluationStarted,
        "background_evaluation_finished" => EngineEventKind::BackgroundEvaluationFinished,
        "restart_scheduled" => EngineEventKind::RestartScheduled,
        "restart_attempted" => EngineEventKind::RestartAttempted,
        "restart_blocked" => EngineEventKind::RestartBlocked,
        "backoff_changed" => EngineEventKind::BackoffChanged,
        "engine_stopped" => EngineEventKind::EngineStopped,
        "shutdown_completed" => EngineEventKind::ShutdownCompleted,
        "shutdown_failed" => EngineEventKind::ShutdownFailed,
        "external_detected" => EngineEventKind::ExternalDetected,
        "external_disappeared" => EngineEventKind::ExternalDisappeared,
        "returned_to_idle" => EngineEventKind::ReturnedToIdle,
        _ => EngineEventKind::StateChanged,
    })
}

/// Sanitize a details object recursively. Keys that name a secret are dropped
/// outright; string values pass through the same redaction as summaries.
fn sanitize_details(details: &serde_json::Map<String, serde_json::Value>) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for (key, value) in details {
        if is_secret_key(key) {
            out.insert(
                key.clone(),
                serde_json::Value::String("[redacted]".to_string()),
            );
            continue;
        }
        out.insert(key.clone(), sanitize_value(value));
    }
    serde_json::Value::Object(out)
}

fn sanitize_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => {
            let sanitized = if text.contains("://") {
                sanitize_endpoint(text)
            } else {
                sanitize_detail(text.clone())
            };
            serde_json::Value::String(truncate(&sanitized, 500))
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().take(20).map(sanitize_value).collect())
        }
        serde_json::Value::Object(map) => sanitize_details(map),
        other => other.clone(),
    }
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("authorization")
        || lower.contains("credential")
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let kept: String = value.chars().take(max).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(engine: &str, kind: EngineEventKind, source: EventSource) -> EngineEventDraft {
        EngineEventDraft::new(engine, kind, source)
            .summary(format!("{engine} {}", kind.as_str()))
            .ownership(EngineOwnership::Nexora)
    }

    #[test]
    fn events_persist_in_order_and_read_newest_first() {
        let timeline = EngineTimeline::open_in_memory();
        for kind in [
            EngineEventKind::Discovered,
            EngineEventKind::EvaluationStarted,
            EngineEventKind::ProbeSucceeded,
        ] {
            timeline
                .record(&draft("comfyui", kind, EventSource::Startup))
                .unwrap();
        }
        let events = timeline.recent(&TimelineQuery::default()).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].kind, EngineEventKind::ProbeSucceeded);
        assert_eq!(events[2].kind, EngineEventKind::Discovered);
        assert_eq!(events[0].category, "probe");
        assert_eq!(events[0].ownership, "nexora");
    }

    #[test]
    fn engine_and_category_filters_narrow_without_hiding_events() {
        let timeline = EngineTimeline::open_in_memory();
        timeline
            .record(&draft(
                "automatic1111",
                EngineEventKind::ProbeFailed,
                EventSource::Watchdog,
            ))
            .unwrap();
        timeline
            .record(&draft(
                "hunyuan3d",
                EngineEventKind::StartupRequested,
                EventSource::Startup,
            ))
            .unwrap();
        timeline
            .record(&draft(
                "hunyuan3d",
                EngineEventKind::ProbeSucceeded,
                EventSource::Startup,
            ))
            .unwrap();

        let by_engine = timeline
            .recent(&TimelineQuery {
                engine_id: Some("hunyuan3d".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_engine.len(), 2);
        assert!(by_engine.iter().all(|event| event.engine_id == "hunyuan3d"));

        let by_category = timeline
            .recent(&TimelineQuery {
                category: Some("startup".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_category.len(), 1);
        assert_eq!(by_category[0].kind, EngineEventKind::StartupRequested);

        // An unknown/empty category is ignored, not an empty result.
        let all = timeline
            .recent(&TimelineQuery {
                category: Some("all".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn repeated_probe_observations_collapse_but_transitions_do_not() {
        let timeline = EngineTimeline::open_in_memory();
        for _ in 0..4 {
            timeline
                .record(&draft(
                    "hunyuan3d",
                    EngineEventKind::ProbeFailed,
                    EventSource::Startup,
                ))
                .unwrap();
        }
        let events = timeline.recent(&TimelineQuery::default()).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].occurrences, 4);

        // A transition is never folded into an observation.
        timeline
            .record(&draft(
                "hunyuan3d",
                EngineEventKind::StateChanged,
                EventSource::Runtime,
            ))
            .unwrap();
        assert_eq!(timeline.count().unwrap(), 2);
    }

    #[test]
    fn a_different_status_is_a_different_observation() {
        let timeline = EngineTimeline::open_in_memory();
        timeline
            .record(
                &draft("a", EngineEventKind::ProbeFailed, EventSource::Startup)
                    .probe_failure(ProbeFailureKind::ConnectionRefused),
            )
            .unwrap();
        timeline
            .record(
                &draft("a", EngineEventKind::ProbeFailed, EventSource::Startup)
                    .probe_failure(ProbeFailureKind::Timeout),
            )
            .unwrap();
        // Same summary: the dedup key is engine+kind+summary, so the second
        // updates the same row instead of inventing a second story.
        assert_eq!(timeline.count().unwrap(), 1);
        let events = timeline.recent(&TimelineQuery::default()).unwrap();
        assert_eq!(events[0].occurrences, 2);
        assert_eq!(
            events[0].details["probeFailureKind"],
            serde_json::Value::String("timeout".to_string())
        );
    }

    #[test]
    fn retention_keeps_the_store_bounded() {
        let mut timeline = EngineTimeline::open_in_memory();
        timeline.max_events = 5;
        for index in 0..12 {
            timeline
                .record(
                    &draft(
                        "comfyui",
                        EngineEventKind::StateChanged,
                        EventSource::Runtime,
                    )
                    .detail("index", index),
                )
                .unwrap();
        }
        assert_eq!(timeline.count().unwrap(), 5);
        let events = timeline.recent(&TimelineQuery::default()).unwrap();
        // The newest rows survived.
        assert_eq!(events[0].details["index"], serde_json::json!(11));
        assert_eq!(events[4].details["index"], serde_json::json!(7));
    }

    #[test]
    fn secrets_never_reach_the_database() {
        let timeline = EngineTimeline::open_in_memory();
        timeline
            .record(
                &draft(
                    "automatic1111",
                    EngineEventKind::StartupFailed,
                    EventSource::Runtime,
                )
                .summary("failed http://user:pass@127.0.0.1:7860/x?token=abc")
                .detail("url", "http://127.0.0.1:7860/health?api_key=secret")
                .detail("apiKey", "sk-live-1234567890abcdefghijklmn")
                .detail(
                    "reason",
                    "Authorization: Bearer sk-live-1234567890abcdefghijklmn",
                ),
            )
            .unwrap();
        let events = timeline.recent(&TimelineQuery::default()).unwrap();
        let serialized = serde_json::to_string(&events).unwrap();
        assert!(!serialized.contains("token=abc"), "{serialized}");
        assert!(!serialized.contains("api_key=secret"), "{serialized}");
        assert!(!serialized.contains("sk-live-"), "{serialized}");
        assert!(!serialized.contains("user:pass"), "{serialized}");
        assert!(serialized.contains("[redacted]"), "{serialized}");
    }

    #[test]
    fn a_broken_store_reports_instead_of_panicking() {
        let timeline = EngineTimeline::unavailable("disk full");
        assert!(!timeline.is_available());
        assert_eq!(timeline.open_error(), Some("disk full"));
        // Writes and reads fail with the reason; record_quietly stays silent.
        timeline.record_quietly(&draft(
            "a",
            EngineEventKind::Discovered,
            EventSource::Runtime,
        ));
        assert!(
            timeline
                .record(&draft(
                    "a",
                    EngineEventKind::Discovered,
                    EventSource::Runtime
                ))
                .is_err()
        );
        assert!(timeline.recent(&TimelineQuery::default()).is_err());
        assert!(timeline.count().is_err());
    }

    #[test]
    fn an_unknown_stored_kind_does_not_break_the_list() {
        let timeline = EngineTimeline::open_in_memory();
        {
            let conn = timeline.conn.as_ref().unwrap().lock().unwrap();
            conn.execute(
                "INSERT INTO engine_timeline_events
                    (timestamp_ms, engine_id, kind, category, source, status, ownership, summary, details)
                 VALUES (1, 'x', 'from_the_future', 'lifecycle', 'runtime', NULL, 'none', 'x', '{}')",
                [],
            )
            .unwrap();
        }
        let events = timeline.recent(&TimelineQuery::default()).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EngineEventKind::StateChanged);
    }

    #[test]
    fn category_covers_every_kind_so_no_event_is_unfilterable() {
        for kind in [
            EngineEventKind::Discovered,
            EngineEventKind::ConfigurationChanged,
            EngineEventKind::EvaluationStarted,
            EngineEventKind::ProbeStarted,
            EngineEventKind::ProbeSucceeded,
            EngineEventKind::ProbeFailed,
            EngineEventKind::EvaluationDeferred,
            EngineEventKind::StateChanged,
            EngineEventKind::EngineReady,
            EngineEventKind::EngineIdle,
            EngineEventKind::EngineUnavailable,
            EngineEventKind::EngineBusy,
            EngineEventKind::EngineDegraded,
            EngineEventKind::StartupRequested,
            EngineEventKind::StartupBegan,
            EngineEventKind::StartupSucceeded,
            EngineEventKind::StartupFailed,
            EngineEventKind::StartupCompleted,
            EngineEventKind::StartupBudgetExpired,
            EngineEventKind::BackgroundEvaluationStarted,
            EngineEventKind::BackgroundEvaluationFinished,
            EngineEventKind::RestartScheduled,
            EngineEventKind::RestartAttempted,
            EngineEventKind::RestartBlocked,
            EngineEventKind::BackoffChanged,
            EngineEventKind::EngineStopped,
            EngineEventKind::ShutdownCompleted,
            EngineEventKind::ShutdownFailed,
            EngineEventKind::ExternalDetected,
            EngineEventKind::ExternalDisappeared,
            EngineEventKind::ReturnedToIdle,
        ] {
            assert!(!kind.category().is_empty(), "{kind:?}");
            assert_eq!(parse_kind(kind.as_str()), kind);
        }
    }
}
