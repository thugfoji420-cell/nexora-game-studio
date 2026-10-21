/** Autopilot — the app's self-maintenance scan (Rust `autopilot::autopilot_run`).
 *
 *  Each task family (model catalogs, engine heal, job recovery, engine
 *  updates, self-fix watch) reports one chip: green/red/⏭ in the dashboard
 *  badge. */

export type AutopilotTaskStatus = "healthy" | "healed" | "failed" | "skipped";

export interface AutopilotOutcome {
  taskId: string;
  title: string;
  status: AutopilotTaskStatus;
  detail: string;
}

export interface AutopilotSummary {
  healthy: number;
  healed: number;
  failed: number;
  skipped: number;
  /** "all green" | "healed and running clean" | "needs attention" */
  verdict: string;
}

export interface AutopilotReport {
  startedAtMs: number;
  finishedAtMs: number;
  outcomes: AutopilotOutcome[];
  summary: AutopilotSummary;
}

/** Per-task switches, persisted inside AppSettings (Rust `AutopilotSettings`). */
export interface AutopilotSettings {
  /** Master switch — gates the scheduled scans. */
  enabled: boolean;
  /** Discover live provider model lists and merge them into the catalogs. */
  autoModelRefresh: boolean;
  /** Restart a down auto-start engine and re-probe it. */
  autoEngineHeal: boolean;
  /** Retire stuck jobs / recover interrupted batches and imports. */
  autoJobRecovery: boolean;
  /** Watch the last code run's auto-checks and auto-start fix runs. */
  autoSelfFix: boolean;
  /** Git-pull the managed engines (opt-in — default off). */
  autoEngineUpdate: boolean;
  /** Re-scan cadence while the dashboard is open. */
  intervalMinutes: number;
}
