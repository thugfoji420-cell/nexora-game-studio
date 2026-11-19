import { describe, expect, it } from "vitest";
import type { OrchestratorStatus, ProviderInfo, ProviderState } from "./providers";
import {
  computeStartupProgress,
  isNewerStatus,
  startupBudgetText,
  startupStateLabel,
  startupStatusText,
} from "./startupLifecycle";

function provider(
  id: string,
  state: ProviderState,
  overrides: Partial<ProviderInfo> = {},
): ProviderInfo {
  return {
    providerId: id,
    displayName: id,
    state,
    error: state === "failed" ? "boom" : null,
    startedAt: null,
    readyAt: null,
    healthCheckCount: 0,
    elapsedMs: 0,
    evaluatedAtMs: null,
    background: false,
    probeFailureKind: null,
    ...overrides,
  };
}

function status(
  providers: ProviderInfo[],
  overrides: Partial<OrchestratorStatus> = {},
): OrchestratorStatus {
  return {
    state: "ready",
    currentProvider: null,
    providers,
    startupOrder: providers.map((p) => p.providerId),
    completedCount: providers.filter(
      (p) => p.state === "ready" || p.state === "degraded",
    ).length,
    settledCount: providers.length,
    totalCount: providers.length,
    startupComplete: true,
    startupBudgetExpired: false,
    deferredEngineIds: [],
    backgroundCount: 0,
    budgetMs: 45_000,
    elapsedMs: 12_000,
    sequence: 1,
    ...overrides,
  };
}

describe("computeStartupProgress", () => {
  it("completes when every engine is ready", () => {
    const progress = computeStartupProgress(
      status([
        provider("automatic1111", "ready"),
        provider("hunyuan3d", "ready"),
        provider("comfyui", "ready"),
        provider("blender", "ready"),
      ]),
    );
    expect(progress.complete).toBe(true);
    expect(progress.percent).toBe(100);
    expect(progress.readyCount).toBe(4);
    expect(progress.phase).toBe("complete");
  });

  it("completes when demand-start engines are intentionally idle", () => {
    const progress = computeStartupProgress(
      status([
        provider("automatic1111", "ready"),
        provider("hunyuan3d", "idle"),
        provider("comfyui", "ready"),
        provider("blender", "ready"),
      ]),
    );
    expect(progress.complete).toBe(true);
    // Idle is counted as evaluated, never as ready.
    expect(progress.readyCount).toBe(3);
    expect(progress.idleCount).toBe(1);
    expect(progress.settledCount).toBe(4);
    expect(startupStatusText(progress)).toContain("1 on demand");
    expect(startupStatusText(progress)).not.toContain("4 ready");
  });

  it("completes for a mix of ready and idle without faking readiness", () => {
    const providers = [
      provider("automatic1111", "idle"),
      provider("hunyuan3d", "idle"),
      provider("comfyui", "ready"),
      provider("blender", "idle"),
    ];
    const progress = computeStartupProgress(status(providers));
    expect(progress.complete).toBe(true);
    expect(progress.readyCount).toBe(1);
    expect(progress.idleCount).toBe(3);
    expect(providers.map((p) => startupStateLabel(p.state))).toEqual([
      "IDLE",
      "IDLE",
      "READY",
      "IDLE",
    ]);
  });

  it("lets a legitimately starting engine continue in the background", () => {
    // The backend ended its pass while one engine was still starting, and
    // handed it to background evaluation: the studio opens, but 100 % would be
    // a lie about work that is still running.
    const progress = computeStartupProgress(
      status(
        [
          provider("automatic1111", "ready"),
          provider("hunyuan3d", "starting", { background: true, elapsedMs: 20_000 }),
          provider("blender", "ready"),
        ],
        {
          startupComplete: true,
          settledCount: 2,
          totalCount: 3,
          deferredEngineIds: ["hunyuan3d"],
          backgroundCount: 1,
        },
      ),
    );
    expect(progress.complete).toBe(true);
    expect(progress.percent).toBe(67);
    expect(progress.allSettled).toBe(false);
    expect(progress.blockingProviders).toEqual([]);
    expect(progress.backgroundProviders).toEqual(["hunyuan3d"]);
    expect(startupStatusText(progress)).toContain("1 still checking in the background");
    expect(startupBudgetText(progress)).toContain("1 engine still checking in the background");
  });

  it("reports budget expiry without pretending the pass completed", () => {
    const progress = computeStartupProgress(
      status(
        [
          provider("automatic1111", "idle"),
          provider("hunyuan3d", "idle"),
          provider("blender", "idle"),
          provider("comfyui", "health_checking", { background: true }),
        ],
        {
          startupComplete: true,
          startupBudgetExpired: true,
          settledCount: 3,
          totalCount: 4,
          backgroundCount: 1,
          deferredEngineIds: ["comfyui"],
        },
      ),
    );
    expect(progress.complete).toBe(true);
    expect(progress.budgetExpired).toBe(true);
    expect(progress.percent).toBe(75);
    expect(startupBudgetText(progress)).toContain("Startup budget reached");
  });

  it("shows a truthful timing line when everything settled inside the budget", () => {
    const progress = computeStartupProgress(
      status([
        provider("automatic1111", "idle", { elapsedMs: 4000 }),
        provider("blender", "ready", { elapsedMs: 900 }),
      ]),
    );
    expect(progress.percent).toBe(100);
    expect(progress.allSettled).toBe(true);
    expect(startupBudgetText(progress)).toBe("Evaluated in 12s of a 45s budget");
    expect(progress.backgroundProviders).toEqual([]);
  });

  it("waits while the pass is still running", () => {
    const progress = computeStartupProgress(
      status(
        [
          provider("automatic1111", "ready"),
          provider("hunyuan3d", "health_checking"),
          provider("blender", "queued"),
        ],
        { startupComplete: false, settledCount: 1, totalCount: 3, sequence: 4 },
      ),
    );
    expect(progress.complete).toBe(false);
    expect(progress.phase).toBe("starting");
    expect(progress.percent).toBe(33);
    expect(progress.blockingProviders).toEqual(["hunyuan3d", "blender"]);
  });

  it("settles a genuine failure instead of waiting for it", () => {
    const progress = computeStartupProgress(
      status([
        provider("automatic1111", "failed"),
        provider("hunyuan3d", "idle"),
        provider("blender", "ready"),
      ]),
    );
    expect(progress.complete).toBe(true);
    expect(progress.failedCount).toBe(1);
    expect(progress.readyCount).toBe(1);
    expect(startupStatusText(progress)).toContain("1 failed");
  });

  it("does not claim completion before any status has arrived", () => {
    expect(computeStartupProgress(null).complete).toBe(false);
    expect(computeStartupProgress(null).phase).toBe("waiting");
    const empty = status([], { totalCount: 0, settledCount: 0 });
    expect(computeStartupProgress(empty).complete).toBe(false);
  });

  it("ignores a duplicate snapshot without changing the verdict", () => {
    const snapshot = status(
      [provider("automatic1111", "ready"), provider("hunyuan3d", "idle")],
      { sequence: 7 },
    );
    const first = computeStartupProgress(snapshot);
    const second = computeStartupProgress(snapshot);
    expect(second).toEqual(first);
    expect(isNewerStatus(snapshot, snapshot)).toBe(true);
  });

  it("drops a late older event so the screen cannot regress", () => {
    const newer = status([provider("automatic1111", "ready")], {
      sequence: 9,
      startupComplete: true,
    });
    const older = status([provider("automatic1111", "health_checking")], {
      sequence: 4,
      startupComplete: false,
    });
    expect(isNewerStatus(newer, older)).toBe(false);
    expect(isNewerStatus(newer, newer)).toBe(true);
    // An older backend without revisions must not lock the screen forever.
    const legacy = { ...newer, sequence: undefined as unknown as number };
    expect(isNewerStatus(legacy, older)).toBe(true);
  });

  it("shows the budget while the pass is still running", () => {
    const progress = computeStartupProgress(
      status(
        [provider("automatic1111", "health_checking"), provider("blender", "idle")],
        { startupComplete: false, settledCount: 1, totalCount: 2, elapsedMs: 0 },
      ),
    );
    expect(progress.complete).toBe(false);
    expect(startupBudgetText(progress)).toBe("Startup budget 45s");
  });

  it("reports waiting text rather than a misleading 0% claim", () => {
    expect(startupStatusText(computeStartupProgress(null))).toContain(
      "Waiting for the engine queue",
    );
  });
});
