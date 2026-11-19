import type { OrchestratorStatus, ProviderInfo, ProviderState } from "./providers";

/**
 * Startup completion policy.
 *
 * Application startup and engine readiness are different questions. The
 * orchestrator's sequential pass is finished once every engine has been
 * *settled*: ready, degraded, failed (a result, not a wait), or idle (a
 * demand-started engine nobody asked for, which is a normal resting state) — or
 * once its startup budget is spent.
 *
 * Being idle is never rewritten to ready: the label says idle, the progress is
 * counted from settled engines, and `readyCount` stays the number of engines
 * that actually answer.
 *
 * Phase 2A.8 adds a budget. An engine still being evaluated when the pass ends
 * is *background* work: the studio may open, the progress bar does not claim
 * 100 %, and the engine keeps its real state until it settles.
 */

export const settledStates: readonly ProviderState[] = [
  "ready",
  "degraded",
  "failed",
  "idle",
  "stopped",
];

export const inProgressStates: readonly ProviderState[] = [
  "queued",
  "starting",
  "initializing",
  "health_checking",
  "stopping",
];

export const isSettledState = (state: ProviderState): boolean =>
  settledStates.includes(state);

export const isInProgressState = (state: ProviderState): boolean =>
  inProgressStates.includes(state);

export type StartupPhase = "waiting" | "starting" | "complete";

export interface StartupProgress {
  /** Engines the pass is finished with (including intentional idle). */
  settledCount: number;
  /** Engines that actually answer right now. */
  readyCount: number;
  /** Installed demand-started engines waiting for their first job. */
  idleCount: number;
  failedCount: number;
  totalCount: number;
  percent: number;
  phase: StartupPhase;
  /** The studio may open; nothing is still blocking it. */
  complete: boolean;
  /** Provider ids still blocking the studio (not background work). */
  blockingProviders: string[];
  /** Every engine is evaluated: the only state in which 100 % is honest. */
  allSettled: boolean;
  /** Engines still being evaluated after the pass ended. */
  backgroundProviders: string[];
  /** The total startup budget ran out before every engine was evaluated. */
  budgetExpired: boolean;
  /** Total startup budget this pass ran under. */
  budgetMs: number;
  /** Time the pass actually took. */
  elapsedMs: number;
}

export const emptyProgress: StartupProgress = {
  settledCount: 0,
  readyCount: 0,
  idleCount: 0,
  failedCount: 0,
  totalCount: 0,
  percent: 0,
  phase: "waiting",
  complete: false,
  blockingProviders: [],
  allSettled: false,
  backgroundProviders: [],
  budgetExpired: false,
  budgetMs: 0,
  elapsedMs: 0,
};

function providersOf(status: OrchestratorStatus | null): ProviderInfo[] {
  return status?.providers ?? [];
}

export function computeStartupProgress(
  status: OrchestratorStatus | null,
): StartupProgress {
  const providers = providersOf(status);
  if (!status || providers.length === 0) {
    return emptyProgress;
  }

  const totalCount = status.totalCount || providers.length;
  const settledCount = providers.filter((provider) =>
    isSettledState(provider.state),
  ).length;
  const readyCount = providers.filter(
    (provider) => provider.state === "ready" || provider.state === "degraded",
  ).length;
  const idleCount = providers.filter(
    (provider) => provider.state === "idle",
  ).length;
  const failedCount = providers.filter(
    (provider) => provider.state === "failed",
  ).length;
  const blockingProviders = providers
    .filter((provider) => isInProgressState(provider.state) && !provider.background)
    .map((provider) => provider.providerId);
  const backgroundProviders = providers
    .filter((provider) => provider.background)
    .map((provider) => provider.providerId);

  const allSettled = settledCount === totalCount && blockingProviders.length === 0;

  // The backend's completion flag is authoritative; the settled-count rule
  // keeps the screen usable if an older backend sends no flag at all.
  const complete =
    status.startupComplete === true ||
    (blockingProviders.length === 0 && settledCount === totalCount);

  // 100 % only when nothing is left to evaluate. A deferred engine is real work
  // still running, so the bar stops at the evaluated share and the text says so.
  const percent = allSettled
    ? 100
    : totalCount > 0
      ? Math.round((settledCount / totalCount) * 100)
      : 0;

  return {
    settledCount,
    readyCount,
    idleCount,
    failedCount,
    totalCount,
    percent,
    phase: complete ? "complete" : "starting",
    complete,
    blockingProviders,
    allSettled,
    backgroundProviders,
    budgetExpired: status.startupBudgetExpired === true,
    budgetMs: status.budgetMs ?? 0,
    elapsedMs: status.elapsedMs ?? 0,
  };
}

/**
 * Keep the highest status revision.
 *
 * Progress events are emitted from concurrent tasks, so two snapshots can
 * arrive out of order (or twice). A late older snapshot must not regress the
 * screen; an equal revision is the same snapshot and is harmless.
 */
export function isNewerStatus(
  current: OrchestratorStatus | null,
  next: OrchestratorStatus,
): boolean {
  if (!current) return true;
  if (typeof current.sequence !== "number" || typeof next.sequence !== "number") {
    return true;
  }
  return next.sequence >= current.sequence;
}

/** Label for one engine, kept truthful: idle is idle. */
export function startupStateLabel(state: ProviderState): string {
  switch (state) {
    case "idle":
      return "IDLE";
    case "queued":
      return "QUEUED";
    case "starting":
      return "STARTING";
    case "initializing":
      return "INITIALIZING";
    case "health_checking":
      return "CHECKING";
    case "ready":
      return "READY";
    case "degraded":
      return "DEGRADED";
    case "failed":
      return "FAILED";
    case "stopping":
      return "STOPPING";
    case "stopped":
      return "STOPPED";
    default:
      return "UNKNOWN";
  }
}

/**
 * Progress line: evaluated vs genuinely ready are separate numbers, so "3 of 4
 * engines ready" can never be the only thing said about an idle engine.
 */
export function startupStatusText(progress: StartupProgress): string {
  if (progress.totalCount === 0) return "Waiting for the engine queue…";
  const parts = [
    `${progress.settledCount} of ${progress.totalCount} engines evaluated`,
    `${progress.readyCount} ready`,
  ];
  if (progress.idleCount > 0) {
    parts.push(`${progress.idleCount} on demand`);
  }
  if (progress.backgroundProviders.length > 0) {
    parts.push(
      `${progress.backgroundProviders.length} still checking in the background`,
    );
  }
  if (progress.failedCount > 0) {
    parts.push(`${progress.failedCount} failed`);
  }
  return parts.join(" · ");
}

const seconds = (ms: number): string => {
  if (!Number.isFinite(ms) || ms <= 0) return "0s";
  const value = ms / 1000;
  return value >= 10 ? `${Math.round(value)}s` : `${value.toFixed(1)}s`;
};

/**
 * One honest sentence about startup timing. Never claims a 100 % pass while an
 * engine is still being evaluated.
 */
export function startupBudgetText(progress: StartupProgress): string {
  if (progress.totalCount === 0) return "";
  const background = progress.backgroundProviders.length;
  if (background > 0) {
    return progress.budgetExpired
      ? `Startup budget reached (${seconds(progress.budgetMs)}) — ${background} engine${
          background === 1 ? "" : "s"
        } still checking in the background`
      : `${background} engine${background === 1 ? "" : "s"} still checking in the background after ${seconds(
          progress.elapsedMs,
        )}`;
  }
  if (progress.budgetMs > 0 && progress.elapsedMs > 0) {
    return `Evaluated in ${seconds(progress.elapsedMs)} of a ${seconds(progress.budgetMs)} budget`;
  }
  // Before the pass has finished there is no elapsed figure yet, but the budget
  // it is running under is already meaningful to show.
  if (progress.budgetMs > 0) {
    return `Startup budget ${seconds(progress.budgetMs)}`;
  }
  return "";
}
