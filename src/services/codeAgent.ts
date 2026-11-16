// Frontend wrapper for the Rust `code_agent_*` commands and the local-runtime
// probe. The frontend never touches the database — the Rust side persists
// every step and file write, so all the audit-trail rows come back through
// the result struct here.
//
// The agent is intentionally synchronous from the user's perspective: the
// caller passes a `task` and awaits a `CodeAgentResult` with the full transcript.
// Long-running agent loops yield back to the Tauri event loop (the Rust
// command is `async`) so the UI stays responsive.

import { invoke } from "@tauri-apps/api/core";

export interface CodeAgentFileWrite {
  relPath: string;
  bytesWritten: number;
  syntaxChecked: boolean;
  syntaxCheckPassed: boolean | null;
  syntaxError: string | null;
}

export interface CodeAgentStep {
  stepIndex: number;
  intent: string;
  summary: string;
  filesInvolved: string[];
  durationMs: number;
  errorMessage: string | null;
}

export interface CodeAgentResult {
  runId: string;
  status: "succeeded" | "failed" | "needs_input" | "cancelled" | string;
  providerId: string;
  model: string;
  isFallback: boolean;
  startedAtMs: number;
  finishedAtMs: number;
  stepsUsed: number;
  filesWritten: CodeAgentFileWrite[];
  steps: CodeAgentStep[];
  summary: string;
  errorMessage: string | null;
  /** The run this result replaced, when the agent retried itself after the
   *  model's replies could not be read. The failed attempt keeps its own audit
   *  row, so the history shows both. */
  retriedFromRunId?: string | null;
}

/** One line for the chat when this result came from the agent's own
 *  parse-failure retry, or "" for an ordinary run. The retry is silent in the
 *  audit trail, so the chat has to say it happened. */
export function parseRetryNote(
  result: Pick<CodeAgentResult, "retriedFromRunId">,
): string {
  const firstRunId = result.retriedFromRunId;
  if (!firstRunId) return "";
  return `The first attempt's model replies were unreadable — the agent retried once (failed run ${firstRunId.slice(0, 8)}…, kept in the run history).`;
}

export interface CodeAgentRequest {
  schemaVersion: 1;
  task: string;
  maxSteps?: number;
  focusFiles?: string[];
  allowWrites: boolean;
  requestId: string;
  expectedProjectId: string;
}

export interface CodeAgentRunSummary {
  runId: string;
  task: string;
  status: string;
  providerId: string;
  model: string;
  startedAtMs: number;
  finishedAtMs: number | null;
  stepsUsed: number;
  filesWritten: number;
  summary: string;
  errorMessage: string | null;
}

export interface DetectedLocalRuntime {
  id: "ollama" | "lm-studio" | "llamacpp" | string;
  displayName: string;
  baseUrl: string;
  isReachable: boolean;
}

/** Run a coding task against the currently opened Nexora project.
 *  Returns failed/cancelled/needs_input runs too; throws on IPC or setup errors. */
export function runCodeAgent(request: CodeAgentRequest): Promise<CodeAgentResult> {
  return invoke<CodeAgentResult>("code_agent_run", { request });
}

/** Cancel only the run started by this caller. Already saved changes are retained. */
export function cancelCodeAgent(requestId: string): Promise<void> {
  return invoke<void>("code_agent_cancel", { requestId });
}

/** Recent runs for the UI's history panel. */
export function listCodeAgentRuns(limit = 20): Promise<CodeAgentRunSummary[]> {
  return invoke<CodeAgentRunSummary[]>("code_agent_list_runs", { limit });
}

/** Repair-retry history of the open project's code-agent runs, from its audit
 *  trail (every nudge is a persisted `repair` step). */
export interface CodeAgentRepairStats {
  runs: number;
  runsWithRepairs: number;
  repairs: number;
  recoveredRuns: number;
  /** Share of nudged runs that still finished, 0-100. */
  recoveryRate: number;
}

/** Statistics for the Diagnostics page. Throws `"no project open"` when no
 *  project is open — the caller shows an open-a-project hint, not an error. */
export function getCodeAgentRepairStats(): Promise<CodeAgentRepairStats> {
  return invoke<CodeAgentRepairStats>("code_agent_repair_stats");
}

const plural = (count: number, noun: string): string => `${count} ${noun}${count === 1 ? "" : "s"}`;

/**
 * One honest sentence for the Diagnostics repair card, or null when the project
 * has no runs yet. A clean run is not part of the recovery ratio, so a project
 * that never needed a nudge says so instead of reporting a meaningless 0%.
 */
export function describeRepairStats(stats: CodeAgentRepairStats): string | null {
  if (stats.runs === 0) return null;
  if (stats.runsWithRepairs === 0) {
    return `No repairs needed yet — all ${plural(stats.runs, "run")} produced a usable tool call.`;
  }
  return (
    `${plural(stats.repairs, "repair nudge")} across ` +
    `${stats.runsWithRepairs} of ${plural(stats.runs, "run")} — ` +
    `${stats.recoveredRuns} recovered (${stats.recoveryRate}%).`
  );
}

/** Probe Ollama / LM Studio / llama.cpp on loopback so the UI can offer a
 *  one-click switch when a local model is running. ALWAYS loopback only. */
export function detectLocalRuntimes(): Promise<DetectedLocalRuntime[]> {
  return invoke<DetectedLocalRuntime[]>("detect_local_runtimes_cmd");
}

/** Pretty-print a byte count for the audit UI. */
export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MB`;
}

/** An human-readable label for an agent step intent. */
export function stepIntentLabel(intent: string): string {
  switch (intent) {
    case "read_files":
      return "Read existing files";
    case "write_files":
      return "Wrote files";
    case "repair":
      return "Repairing model output";
    case "finalize":
      return "Finalized";
    case "fail":
      return "Failed step";
    case "plan":
      return "Planned";
    default:
      return intent;
  }
}

/**
 * Why an intent is not obvious from its summary line, or null when the step
 * speaks for itself. A `repair` step looks like a failure in the run history
 * (the model's reply had no readable tool call) but it is the agent recovering
 * — the row label says so, and this is the hover text that explains it.
 */
export function stepIntentTooltip(intent: string): string | null {
  if (intent === "repair") {
    return (
      "The model's reply wasn't a readable tool call (malformed JSON, or cut off " +
      "at the output limit), so the agent re-asked it with the error and carried " +
      "on instead of failing the run. Nothing written before this step was lost."
    );
  }
  return null;
}

/**
 * One row of the code-agent run history: the friendly label for intents whose
 * summary reads like a failure (`repair`), plus the hover text. Every other
 * intent keeps its own summary as the label, exactly as audited.
 */
export function codeAgentStepRow(
  step: Pick<CodeAgentStep, "intent" | "summary" | "durationMs">
): { label: string; title?: string } {
  const duration = `${step.durationMs} ms`;
  const tooltip = stepIntentTooltip(step.intent);
  if (!tooltip) return { label: `${step.summary} (${duration})` };
  return {
    label: `${stepIntentLabel(step.intent)} (${duration})`,
    title: `${tooltip}\n\nThis step: ${step.summary}`,
  };
}

/** Steps a useful keyboard hint to display in the input area. */
export const CODE_AGENT_RUNNING_HINT =
  "Type a coding task — e.g. \"add a brake-light toggle to CarController.cs\" — and the local agent will read, edit, and verify files inside your project. No API keys required if a local LLM (Ollama, LM Studio) is running.";
