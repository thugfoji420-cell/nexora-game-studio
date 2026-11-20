import { useCallback, useEffect, useMemo, useState } from "react";
import {
  ENGINE_TIMELINE_CATEGORIES,
  KNOWN_ENGINES,
  categoryLabel,
  detailLabel,
  engineLabel,
  eventTone,
  formatDetailValue,
  formatDurationMs,
  formatEventTime,
  getEngineTimeline,
  ownershipLabel,
  presentTimelineError,
  type EngineEventCategory,
  type EngineTimelineEvent,
} from "../services/engineTimeline";
import {
  exportDiagnosticsLog,
  getDiagnosticsLog,
  presentDiagnosticsError,
  type DiagnosticsEntry,
  type DiagnosticsFilter,
} from "../services/diagnostics";
import { runAutopilot } from "../services/autopilot";
import { getChatRoutingTrace } from "../services/llm";
import type { ChatDecisionTrace } from "../types/llm";
import {
  describeRepairStats,
  getCodeAgentRepairStats,
  type CodeAgentRepairStats,
} from "../services/codeAgent";
import type { AutopilotReport, AutopilotSettings, AutopilotTaskStatus } from "../types/autopilot";
import type { AppSettings } from "../types/core";

const FILTERS: { id: DiagnosticsFilter; label: string }[] = [
  { id: "all", label: "All" },
  { id: "llm_chat_failed", label: "Chat failures" },
  { id: "engine_recovery", label: "Engine recovery" },
  { id: "autopilot", label: "Autopilot" },
];

const STATUS_LABEL: Record<AutopilotTaskStatus, string> = {
  healthy: "OK",
  healed: "HEALED",
  failed: "FAILED",
  skipped: "SKIPPED",
};

const formatTimestamp = (timestampMs: number): string => new Date(timestampMs).toLocaleString();

interface AutopilotCardProps {
  settings: AppSettings;
  onSettingsChange: (next: AppSettings) => void;
  /** Called after a scan so the log list below picks up its `autopilot` lines. */
  onRan: () => void;
}

/** Self-maintenance controls: per-task switches, one-click scan, and the
 *  green/red chips of the last scan run from this page. */
function AutopilotCard({ settings, onSettingsChange, onRan }: AutopilotCardProps) {
  const [report, setReport] = useState<AutopilotReport | null>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState("");
  const autopilot = settings.autopilot;

  const setAutopilot = (patch: Partial<AutopilotSettings>) =>
    onSettingsChange({ ...settings, autopilot: { ...autopilot, ...patch } });

  const handleRun = async () => {
    setRunning(true);
    setError("");
    try {
      setReport(await runAutopilot());
      onRan();
    } catch (err) {
      setError(presentDiagnosticsError(err));
    } finally {
      setRunning(false);
    }
  };

  return (
    <section className="settings-card">
      <div className="health-line">
        <span className="status-dot" />
        <div>
          <strong>Self-maintenance (Autopilot)</strong>
          <p>
            The app maintains itself: it refreshes AI model catalogs from live sources, restarts
            down engines, retires stuck jobs, and reports every scan here as green/red chips.
          </p>
        </div>
      </div>

      <div className="setting-row">
        <div>
          <strong>Autopilot</strong>
          <p>Run maintenance scans automatically while the dashboard is open.</p>
        </div>
        <button
          type="button"
          className={autopilot.enabled ? "toggle toggle--on" : "toggle"}
          onClick={() => setAutopilot({ enabled: !autopilot.enabled })}
          aria-pressed={autopilot.enabled}
        >
          <span />
        </button>
      </div>
      <div className="setting-row">
        <div>
          <strong>Model catalog refresh</strong>
          <p>Discover new provider models (local engine, OpenRouter free tier, Gemini) and merge them into the model lists.</p>
        </div>
        <button
          type="button"
          className={autopilot.autoModelRefresh ? "toggle toggle--on" : "toggle"}
          onClick={() => setAutopilot({ autoModelRefresh: !autopilot.autoModelRefresh })}
          aria-pressed={autopilot.autoModelRefresh}
        >
          <span />
        </button>
      </div>
      <div className="setting-row">
        <div>
          <strong>Engine self-heal</strong>
          <p>Restart an auto-start engine that went down and verify its health endpoint.</p>
        </div>
        <button
          type="button"
          className={autopilot.autoEngineHeal ? "toggle toggle--on" : "toggle"}
          onClick={() => setAutopilot({ autoEngineHeal: !autopilot.autoEngineHeal })}
          aria-pressed={autopilot.autoEngineHeal}
        >
          <span />
        </button>
      </div>
      <div className="setting-row">
        <div>
          <strong>Job recovery</strong>
          <p>Retire stuck jobs and recover interrupted batches and 3D imports for the open project.</p>
        </div>
        <button
          type="button"
          className={autopilot.autoJobRecovery ? "toggle toggle--on" : "toggle"}
          onClick={() => setAutopilot({ autoJobRecovery: !autopilot.autoJobRecovery })}
          aria-pressed={autopilot.autoJobRecovery}
        >
          <span />
        </button>
      </div>
      <div className="setting-row">
        <div>
          <strong>Self-fix watch</strong>
          <p>
            Watch the last code run's Build/Test/Lint results and start an automatic fix run —
            git checkpoint first, one-click rollback after — when they are red.
          </p>
        </div>
        <button
          type="button"
          className={autopilot.autoSelfFix ? "toggle toggle--on" : "toggle"}
          onClick={() => setAutopilot({ autoSelfFix: !autopilot.autoSelfFix })}
          aria-pressed={autopilot.autoSelfFix}
        >
          <span />
        </button>
      </div>
      <div className="setting-row">
        <div>
          <strong>Engine auto-update</strong>
          <p>
            Let the scan git-update managed engines and restart them. Off by default — engine code
            only changes when you opt in.
          </p>
        </div>
        <button
          type="button"
          className={autopilot.autoEngineUpdate ? "toggle toggle--on" : "toggle"}
          onClick={() => setAutopilot({ autoEngineUpdate: !autopilot.autoEngineUpdate })}
          aria-pressed={autopilot.autoEngineUpdate}
        >
          <span />
        </button>
      </div>

      <div className="diag-actions">
        <button
          type="button"
          className="btn btn--primary"
          onClick={() => void handleRun()}
          disabled={running}
        >
          {running ? "Maintaining…" : "Run maintenance now"}
        </button>
      </div>

      {error && <p className="muted">{error}</p>}

      {report && (
        <div className="autopilot-report">
          <p
            className={`autopilot-verdict autopilot-verdict--${
              report.summary.failed > 0 ? "bad" : report.summary.healed > 0 ? "heal" : "ok"
            }`}
          >
            <strong>{report.summary.verdict}</strong>{" "}
            <span className="muted">
              ({report.summary.healthy} healthy · {report.summary.healed} healed ·{" "}
              {report.summary.failed} failed · {report.summary.skipped} skipped ·{" "}
              {formatTimestamp(report.startedAtMs)})
            </span>
          </p>
          <div className="diag-list">
            {report.outcomes.map((outcome, index) => (
              <article
                key={`${outcome.taskId}-${index}`}
                className={`autopilot-outcome autopilot-outcome--${outcome.status}`}
              >
                <span className={`autopilot-chip autopilot-chip--${outcome.status}`}>
                  {STATUS_LABEL[outcome.status]}
                </span>
                <strong>{outcome.title}</strong>
                <span className="muted"> — {outcome.detail}</span>
              </article>
            ))}
          </div>
        </div>
      )}
    </section>
  );
}

/** Repair-retry history of this project's code agent: how many nudges the
 *  model cost, and how many of the affected runs still finished. */
export function RepairStatsCard({
  stats,
  message,
}: {
  stats: CodeAgentRepairStats | null;
  message: string;
}) {
  const summary = stats ? describeRepairStats(stats) : null;
  return (
    <section className="settings-card">
      <div className="health-line">
        <span className="status-dot" />
        <div>
          <strong>Code agent repairs</strong>
          <p>
            When the model's reply is not a usable tool call the agent nudges it and retries the same
            step. This counts those nudges from the open project's run audit — and how many of the
            runs that needed one still finished.
          </p>
        </div>
      </div>

      {stats && summary ? (
        <>
          <dl className="repair-stats">
            <div>
              <dt>Repairs attempted</dt>
              <dd>{stats.repairs}</dd>
            </div>
            <div>
              <dt>Runs that needed one</dt>
              <dd>
                {stats.runsWithRepairs} <span>of {stats.runs}</span>
              </dd>
            </div>
            {/* A project that never needed a nudge has no recovery rate to
                report — a 0% tile would read like the agent is failing. */}
            {stats.runsWithRepairs > 0 && (
              <div>
                <dt>Recovered</dt>
                <dd>
                  {stats.recoveredRuns} <span>({stats.recoveryRate}%)</span>
                </dd>
              </div>
            )}
          </dl>
          <p className="muted">{summary}</p>
        </>
      ) : (
        <p className="muted">
          {message ||
            (stats ? "No code agent runs recorded in this project yet." : "Loading repair stats…")}
        </p>
      )}
    </section>
  );
}

/**
 * Durable engine lifecycle history.
 *
 * Separate from the log list on purpose: these rows are structured records
 * (kind, category, ownership, typed probe failure) written to SQLite, not
 * parsed prose. Newest first, filterable by engine and category, expandable for
 * the sanitized detail the backend stored.
 */
export function EngineTimelineCard() {
  const [events, setEvents] = useState<EngineTimelineEvent[]>([]);
  const [engineId, setEngineId] = useState("all");
  const [category, setCategory] = useState<EngineEventCategory | "all">("all");
  const [expanded, setExpanded] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const next = await getEngineTimeline({ engineId, category });
      setEvents(next);
      setError("");
    } catch (err) {
      setEvents([]);
      setError(presentTimelineError(err));
    } finally {
      setLoading(false);
    }
  }, [engineId, category]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // The filter must list an engine even before its first event exists.
  const engineOptions = useMemo(() => {
    const seen = new Set(events.map((event) => event.engineId));
    const known = KNOWN_ENGINES.map((engine) => ({ id: engine.id, label: engine.label }));
    const extra = [...seen]
      .filter((id) => !known.some((engine) => engine.id === id))
      .sort()
      .map((id) => ({ id, label: engineLabel(id) }));
    return [...known, ...extra];
  }, [events]);

  return (
    <section className="diagnostic-card engine-timeline">
      <div className="health-line">
        <span className="status-dot" />
        <div>
          <strong>Engine timeline</strong>
          <p>
            Durable history of what each engine did: probes, state transitions, startup budget
            deferrals, watchdog restarts and why a recovery was blocked. Stored locally and bounded;
            secrets and URL query strings are removed before anything is written.
          </p>
        </div>
      </div>

      <div className="diag-toolbar timeline-toolbar">
        <div className="timeline-filters">
          <label className="timeline-filter">
            <span>Engine</span>
            <select
              value={engineId}
              onChange={(event) => setEngineId(event.target.value)}
              aria-label="Filter the engine timeline by engine"
            >
              <option value="all">All engines</option>
              {engineOptions.map((engine) => (
                <option key={engine.id} value={engine.id}>
                  {engine.label}
                </option>
              ))}
            </select>
          </label>
          <label className="timeline-filter">
            <span>Category</span>
            <select
              value={category}
              onChange={(event) => setCategory(event.target.value as EngineEventCategory | "all")}
              aria-label="Filter the engine timeline by category"
            >
              <option value="all">All events</option>
              {ENGINE_TIMELINE_CATEGORIES.map((entry) => (
                <option key={entry.id} value={entry.id}>
                  {entry.label}
                </option>
              ))}
            </select>
          </label>
        </div>
        <div className="diag-actions">
          <button type="button" className="btn" onClick={() => void refresh()} disabled={loading}>
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </div>

      {error && <p className="muted">Engine timeline unavailable: {error}</p>}

      <div className="timeline-list">
        {loading && events.length === 0 ? (
          <p className="muted">Loading engine events…</p>
        ) : events.length === 0 && !error ? (
          <p className="muted">
            {engineId === "all" && category === "all"
              ? "No engine events recorded yet. Probes from the next startup will appear here."
              : "No engine events match these filters."}
          </p>
        ) : (
          events.map((event) => {
            const isOpen = expanded === event.id;
            const details = Object.entries(event.details ?? {});
            return (
              <article
                key={event.id}
                className={`timeline-row timeline-row--${eventTone(event.kind)}`}
              >
                <button
                  type="button"
                  className="timeline-row__head"
                  onClick={() => setExpanded(isOpen ? null : event.id)}
                  aria-expanded={isOpen}
                >
                  <span className={`timeline-chip timeline-chip--${eventTone(event.kind)}`}>
                    {categoryLabel(event.category)}
                  </span>
                  <strong className="timeline-row__engine">{engineLabel(event.engineId)}</strong>
                  <span className="timeline-row__summary">{event.summary}</span>
                  {event.occurrences > 1 && (
                    <span className="timeline-row__count">×{event.occurrences}</span>
                  )}
                  <time
                    className="timeline-row__time"
                    dateTime={new Date(event.timestampMs).toISOString()}
                  >
                    {formatEventTime(event.timestampMs)}
                  </time>
                  <span className="timeline-row__toggle" aria-hidden="true">
                    {isOpen ? "−" : "+"}
                  </span>
                </button>
                {isOpen && (
                  <div className="timeline-details">
                    <div className="timeline-details__meta">
                      <span>{ownershipLabel(event.ownership)}</span>
                      <span>source: {event.source}</span>
                      {event.status && <span>state: {event.status}</span>}
                      {typeof event.details?.elapsedMs === "number" && (
                        <span>took {formatDurationMs(event.details.elapsedMs)}</span>
                      )}
                    </div>
                    <code className="timeline-details__kind">{event.kind}</code>
                    {details.length > 0 ? (
                      <dl className="timeline-details__list">
                        {details.map(([key, value]) => (
                          <div key={key}>
                            <dt>{detailLabel(key)}</dt>
                            <dd>{formatDetailValue(value)}</dd>
                          </div>
                        ))}
                      </dl>
                    ) : (
                      <p className="muted">No additional details were recorded.</p>
                    )}
                  </div>
                )}
              </article>
            );
          })
        )}
      </div>
    </section>
  );
}

export function DiagnosticsPage({
  logLocation,
  settings,
  onSettingsChange,
}: {
  logLocation: string;
  settings: AppSettings;
  onSettingsChange: (next: AppSettings) => void;
}) {
  const [entries, setEntries] = useState<DiagnosticsEntry[]>([]);
  const [filter, setFilter] = useState<DiagnosticsFilter>("all");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [exporting, setExporting] = useState(false);
  const [exportMessage, setExportMessage] = useState("");
  const [repairStats, setRepairStats] = useState<CodeAgentRepairStats | null>(null);
  const [repairMessage, setRepairMessage] = useState("");
  const [trace, setTrace] = useState<ChatDecisionTrace[]>([]);

  const refresh = useCallback(async () => {
    setLoading(true);
    // The log and the repair counts are independent: a closed project must not
    // blank the log list, and a missing log must not hide the stats.
    const [logResult, statsResult, traceResult] = await Promise.allSettled([
      getDiagnosticsLog("all"),
      getCodeAgentRepairStats(),
      getChatRoutingTrace(),
    ]);
    // A missing trace file just means no turn has been routed yet.
    setTrace(traceResult.status === "fulfilled" ? traceResult.value : []);
    if (logResult.status === "fulfilled") {
      setEntries(logResult.value);
      setError("");
    } else {
      setError(presentDiagnosticsError(logResult.reason));
    }
    if (statsResult.status === "fulfilled") {
      setRepairStats(statsResult.value);
      setRepairMessage("");
    } else {
      setRepairStats(null);
      setRepairMessage(
        String(statsResult.reason) === "no project open"
          ? "Open a project to see its code agent repair history."
          : `Repair stats unavailable: ${presentDiagnosticsError(statsResult.reason)}`,
      );
    }
    setLoading(false);
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const chatFailures = entries.filter((entry) => entry.event === "llm_chat_failed");
  const engineRecoveries = entries.filter((entry) => entry.event.startsWith("engine_recovery"));
  const autopilotRuns = entries.filter((entry) => entry.event.startsWith("autopilot"));
  const countFor = (id: DiagnosticsFilter): number =>
    id === "llm_chat_failed"
      ? chatFailures.length
      : id === "engine_recovery"
        ? engineRecoveries.length
        : id === "autopilot"
          ? autopilotRuns.length
          : entries.length;
  const visible =
    filter === "llm_chat_failed"
      ? chatFailures
      : filter === "engine_recovery"
        ? engineRecoveries
        : filter === "autopilot"
          ? autopilotRuns
          : entries;
  // Newest first — the tail of the log is what a support conversation needs.
  const ordered = [...visible].reverse();

  const handleExport = async () => {
    setExporting(true);
    setExportMessage("");
    try {
      const destination = await exportDiagnosticsLog(filter);
      setExportMessage(destination ? `Exported to ${destination}` : "Export cancelled.");
    } catch (err) {
      setExportMessage(`Export failed: ${presentDiagnosticsError(err)}`);
    } finally {
      setExporting(false);
    }
  };

  return (
    <>
      <AutopilotCard settings={settings} onSettingsChange={onSettingsChange} onRan={() => void refresh()} />
      <RepairStatsCard stats={repairStats} message={repairMessage} />
      <EngineTimelineCard />
      <SmartBrainCard trace={trace} />
      <section className="diagnostic-card">
        <div className="health-line">
          <span className="status-dot" />
          <div>
            <strong>Application core available</strong>
            <p>Chat failures, engine-recovery and autopilot events from the local application log.</p>
          </div>
        </div>

        <div className="diag-toolbar">
          <div className="diag-filters" role="tablist" aria-label="Diagnostic log filters">
            {FILTERS.map(({ id, label }) => (
              <button
                key={id}
                type="button"
                role="tab"
                aria-selected={filter === id}
                className={`diag-filter ${filter === id ? "diag-filter--active" : ""}`}
                onClick={() => setFilter(id)}
              >
                {label}
                <span className="diag-filter-count">{countFor(id)}</span>
              </button>
            ))}
          </div>
          <div className="diag-actions">
            <button type="button" className="btn" onClick={() => void refresh()} disabled={loading}>
              {loading ? "Refreshing…" : "Refresh"}
            </button>
            <button
              type="button"
              className="btn btn--primary"
              onClick={() => void handleExport()}
              disabled={exporting}
            >
              {exporting ? "Exporting…" : "Export"}
            </button>
          </div>
        </div>

        {exportMessage && <p className="diag-export-message">{exportMessage}</p>}
        {error && <p className="muted">{error}</p>}

        <div className="diag-list">
          {ordered.length === 0 ? (
            <p className="muted">
              {loading
                ? "Loading diagnostic entries…"
                : filter === "llm_chat_failed"
                  ? "No chat failures recorded yet."
                  : filter === "engine_recovery"
                    ? "No engine recoveries recorded yet."
                    : filter === "autopilot"
                      ? "No autopilot maintenance runs recorded yet."
                      : "No chat failures, engine recoveries or autopilot runs recorded yet."}
            </p>
          ) : (
            ordered.map((entry, index) => (
              <article
                key={`${entry.timestampMs}-${index}`}
                className={`diag-entry diag-entry--${entry.level.toLowerCase()}`}
              >
                <header className="diag-entry-head">
                  <span className={`diag-badge diag-badge--${entry.level.toLowerCase()}`}>
                    {entry.level}
                  </span>
                  <code className="diag-entry-event">{entry.event}</code>
                  <time className="diag-entry-time" dateTime={new Date(entry.timestampMs).toISOString()}>
                    {formatTimestamp(entry.timestampMs)}
                  </time>
                </header>
                <p className="diag-entry-message">{entry.message}</p>
              </article>
            ))
          )}
        </div>

        <div className="path-block">
          <span>ACTIVE LOG</span>
          <code>{logLocation}</code>
        </div>
        <p className="muted">
          Logs use JSON Lines format and remain on this Windows account. Export writes the filtered
          entries and their metadata to a JSON file you choose.
        </p>
      </section>
    </>
  );
}

/**
 * Compact, grounded view of the last chat decisions: the task the planner
 * understood, the routes it could use with their scores, and what it excluded
 * and why. Only the last few turns — a support aid, not another dashboard.
 */
export function SmartBrainCard({ trace }: { trace: ChatDecisionTrace[] }) {
  return (
    <section className="diagnostic-card">
      <div className="health-line">
        <span className="status-dot" />
        <div>
          <strong>Smart Brain decisions</strong>
          <p>
            The last few chat turns: the task as understood, eligible routes with their scores,
            and what was excluded and why.
          </p>
        </div>
      </div>
      {trace.length === 0 ? (
        <p className="muted">No chat turn has been routed yet.</p>
      ) : (
        <div>
          {trace.slice(0, 5).map((entry, index) => {
            const eligible = entry.candidates.filter((candidate) => candidate.eligible);
            const excluded = entry.candidates.filter((candidate) => !candidate.eligible);
            return (
              <article key={`${entry.atMs}-${index}`} className="diag-entry diag-entry--info">
                <header className="diag-entry-head">
                  <span className="diag-badge">{entry.outcome}</span>
                  <code className="diag-entry-event">{entry.intent}</code>
                  <time className="diag-entry-time" dateTime={new Date(entry.atMs).toISOString()}>
                    {formatTimestamp(entry.atMs)}
                  </time>
                </header>
                <p className="diag-entry-message">
                  {entry.chosen ? `answered by ${entry.chosen}` : (entry.detail ?? "no route")}
                  {entry.smartAuto ? " · Smart Auto" : " · pinned model"}
                  {entry.vision ? " · image" : ""}
                  {entry.paidApproved ? " · paid allowed" : ""}
                </p>
                {eligible.length > 0 && (
                  <p className="muted" style={{ fontSize: 12 }}>
                    eligible:{" "}
                    {eligible
                      .map((candidate) => `${candidate.route} (score ${candidate.score ?? "—"})`)
                      .join(" · ")}
                  </p>
                )}
                {excluded.length > 0 && (
                  <p className="muted" style={{ fontSize: 12 }}>
                    excluded:{" "}
                    {excluded
                      .slice(0, 4)
                      .map((candidate) => `${candidate.route} — ${candidate.reason ?? "not eligible"}`)
                      .join(" · ")}
                  </p>
                )}
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}
