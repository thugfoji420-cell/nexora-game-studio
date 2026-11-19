import type { OrchestratorStatus, ProviderInfo, ProviderState } from "./providers";

/**
 * Startup completion policy.
 *
 * Application startup and engine readiness are different questions. The
 * orchestrator's sequential pass is finished once every engine has been
 * *settled*: ready, degraded, failed (a result, not a wait), or idle (a
 * demand-started engine nobody asked for, which is a normal resting state).
 *
 * An engine that is genuinely `starting` keeps the pass open while it is being
 * initialized, but it must never be the only thing between the user and the
 * studio forever — the backend reports `startupComplete` when its pass ends,
 * and engines that are still starting continue in the background.
 *
 * Being idle is never rewritten to ready: the label says idle, the progress is
 * counted from settled engines, and `readyCount` stays the number of engines
 * that actually answer.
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
  /** The studio may open; nothing is still being initialized for it. */
  complete: boolean;
  /** Provider ids still being initialized (why the studio is not open). */
  blockingProviders: string[];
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
    .filter((provider) => isInProgressState(provider.state))
    .map((provider) => provider.providerId);

  // The backend's completion flag is authoritative; the settled-count rule
  // keeps the screen usable if an older backend sends no flag at all.
  const complete =
    status.startupComplete === true ||
    (blockingProviders.length === 0 && settledCount === totalCount);

  const percent = complete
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
  if (progress.failedCount > 0) {
    parts.push(`${progress.failedCount} failed`);
  }
  return parts.join(" · ");
}
