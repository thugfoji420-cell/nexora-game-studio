/**
 * Shape and safety rules for the Dashboard's persisted Smart Brain task.
 *
 * Kept free of Tauri and React so the restore rules can be tested directly.
 * The persisted record is written by the command centre and read on mount; a
 * restored plan is never re-planned automatically, and a plan can only be run
 * for the goal it was actually made for.
 */

export type ModelSource = "local" | "online";

/** One model the planner really offered, with where it runs. */
export interface ModelChoice {
  source: ModelSource;
  providerId: string;
  model: string;
  label: string;
  reason: string;
}

/** The backend's own planning answer. Nothing here is computed in the UI. */
export interface RoutingDecision {
  goal: string;
  taskKind: string;
  candidates: ModelChoice[];
  selected: ModelChoice | null;
  providerId: string | null;
  model: string | null;
  evidence: string[];
  routingReason: string;
  requiresConfirmation: boolean;
  executable: boolean;
  executableProvider: string | null;
  executionPath: string | null;
  selectionIsAdvisory: boolean;
  executionRoute: string | null;
  unsupportedReason: string | null;
  overrideApplied: boolean;
}

export interface StartedTask {
  jobId: string;
  status: string;
  taskKind: string;
  providerId: string;
  model: string;
  goal: string;
  summary: string | null;
  filesWritten: string[];
  stepsUsed: number | null;
  errorMessage: string | null;
}

export interface PersistedTask {
  goal: string;
  /** The model the user picked before planning, when they picked one. */
  selected: ModelChoice | null;
  /** The plan to restore; null when the user has not planned or re-planned. */
  decision: RoutingDecision | null;
  started: StartedTask | null;
  resultAssetIds: string[];
  approvedIds: string[];
  rejectedIds: string[];
}

export const TASK_STORAGE_KEY = "nexora.dashboard.task.v1";

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null;

const asString = (value: unknown): string | null =>
  typeof value === "string" ? value : null;

const asStringArray = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((entry): entry is string => typeof entry === "string") : [];

const modelChoice = (value: unknown): ModelChoice | null => {
  if (!isRecord(value)) return null;
  const source = value.source === "local" || value.source === "online" ? value.source : null;
  const providerId = asString(value.providerId);
  const model = asString(value.model);
  const label = asString(value.label);
  if (!source || !providerId || !model || !label) return null;
  return {
    source,
    providerId,
    model,
    label,
    reason: asString(value.reason) ?? "",
  };
};

const routingDecision = (value: unknown): RoutingDecision | null => {
  if (!isRecord(value)) return null;
  const goal = asString(value.goal);
  const taskKind = asString(value.taskKind);
  if (!goal || !taskKind || !Array.isArray(value.candidates)) return null;
  return {
    goal,
    taskKind,
    candidates: value.candidates
      .map(modelChoice)
      .filter((candidate): candidate is ModelChoice => candidate !== null),
    selected: modelChoice(value.selected),
    providerId: asString(value.providerId),
    model: asString(value.model),
    evidence: asStringArray(value.evidence),
    routingReason: asString(value.routingReason) ?? "",
    requiresConfirmation: value.requiresConfirmation === true,
    executable: value.executable === true,
    executableProvider: asString(value.executableProvider),
    executionPath: asString(value.executionPath),
    selectionIsAdvisory: value.selectionIsAdvisory === true,
    executionRoute: asString(value.executionRoute),
    unsupportedReason: asString(value.unsupportedReason),
    overrideApplied: value.overrideApplied === true,
  };
};

const startedTask = (value: unknown): StartedTask | null => {
  if (!isRecord(value)) return null;
  const jobId = asString(value.jobId);
  const taskKind = asString(value.taskKind);
  if (!jobId || !taskKind) return null;
  return {
    jobId,
    status: asString(value.status) ?? "queued",
    taskKind,
    providerId: asString(value.providerId) ?? "",
    model: asString(value.model) ?? "",
    goal: asString(value.goal) ?? "",
    summary: asString(value.summary),
    filesWritten: asStringArray(value.filesWritten),
    stepsUsed: typeof value.stepsUsed === "number" ? value.stepsUsed : null,
    errorMessage: asString(value.errorMessage),
  };
};

/**
 * Read a stored task. Returns null for anything that cannot be trusted, so a
 * corrupted record can never make the card run something it did not plan.
 *
 * Older records (before plans were persisted) still restore their goal and
 * started run; they simply have no plan, and are never re-planned on load.
 */
export function parsePersistedTask(raw: string | null): PersistedTask | null {
  if (!raw) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!isRecord(parsed)) return null;
  const goal = asString(parsed.goal);
  if (goal === null) return null;
  return {
    goal,
    selected: modelChoice(parsed.selected),
    decision: routingDecision(parsed.decision),
    started: startedTask(parsed.started),
    resultAssetIds: asStringArray(parsed.resultAssetIds),
    approvedIds: asStringArray(parsed.approvedIds),
    rejectedIds: asStringArray(parsed.rejectedIds),
  };
}

/** A restored plan may only be executed for the exact goal it was made for. */
export function planMatchesGoal(
  decision: RoutingDecision | null,
  goal: string,
): boolean {
  return Boolean(decision) && decision?.goal.trim() === goal.trim();
}

/**
 * Why a chosen model cannot be used for this plan, in the user's words, or
 * null when it was applied. A refused override leaves no selection, which is
 * how the backend reports it — never a silent substitution.
 */
export function overrideRefusal(
  decision: RoutingDecision | null,
  selected: ModelChoice | null,
): string | null {
  if (!decision || !selected) return null;
  if (decision.overrideApplied) return null;
  return `Your chosen model (${selected.label} · ${selected.model}) is not available for this request. Choose Automatic or another available model.`;
}

/** A1111 names differ by a ` [hash]` display suffix and file extension. */
const checkpointStem = (value: string | null | undefined): string =>
  (value ?? "")
    .trim()
    .toLowerCase()
    .split(" [")[0]
    .replace(/\.(safetensors|ckpt|pt)$/, "");

/** True when two checkpoint names refer to the same provider model. */
export const sameCheckpoint = (
  left: string | null | undefined,
  right: string | null | undefined,
): boolean => {
  const stem = checkpointStem(left);
  return Boolean(stem) && stem === checkpointStem(right);
};

/**
 * The checkpoint shown before Create. A previous choice wins when it is still
 * installed; otherwise the saved default; otherwise the first installed model.
 * Never invents a name: an empty list answers "" and the UI blocks Create.
 */
export const pickImageCheckpoint = (
  available: string[],
  configured?: string | null,
  previous?: string | null,
): string => {
  if (previous && available.some((name) => sameCheckpoint(name, previous))) {
    return previous;
  }
  const configuredName = available.find((name) => sameCheckpoint(name, configured));
  return configuredName ?? available[0] ?? "";
};
