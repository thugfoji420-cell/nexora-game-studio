// @vitest-environment jsdom
/**
 * F-06 — the autonomy retirement must refresh the right asset's lifecycle.
 *
 * These tests mount the real `StudioChatPage`, restore a real consent card from
 * chat history, click its "Run autonomously" button, and let the real
 * `handleAutonomyChoice` orchestration retire the grant and refresh the card.
 * Only the IPC boundary (`invoke`) is mocked, so the callback wiring, the
 * await ordering and the state ownership under test are the production ones.
 *
 * No timers are used to synchronise: every wait is a microtask flush until an
 * observable condition holds, or an explicit deferred promise resolved by the
 * test.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke,
  Channel: class {
    onmessage: (message: unknown) => void = () => undefined;
  },
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => undefined) }));

import { StudioChatPage } from "./StudioChatPage";
import type { AssetApprovalState } from "../services/orchestrator";

// ---------------------------------------------------------------- fixtures ---

const PLAN = {
  intent: "asset_pack",
  summary: "",
  subject: "neon crate",
  negativePrompt: null,
  quality: "standard",
  count: 1,
  steps: [],
  fileName: null,
  source: "heuristic",
};

interface Row {
  id: string;
  role: string;
  text: string;
  time: number;
  card?: unknown;
}

/** A plain turn so the page is past its "empty thread" panels. */
const plainRow = (id: string, time: number): Row => ({
  id,
  role: "agent",
  text: "ready",
  time,
});

/** A consent card exactly as the backend stores it. */
const consentRow = (id: string, label: string, time: number): Row => ({
  id,
  role: "agent",
  text: "This asset pack can run autonomously (image → 3D → final approval).",
  time,
  card: {
    kind: "consent",
    status: "ready",
    label,
    consent: { flow: "asset_pack", plan: PLAN },
  },
});

/** An approved 3D card restored from history — a card whose own `status` says
 *  "approved" long after the backend may have retired the consent. */
const model3dRow = (id: string, assetId: string, time: number): Row => ({
  id,
  role: "agent",
  text: "3D asset ready",
  time,
  card: {
    kind: "model3d",
    status: "approved",
    label: "hero",
    assetId,
    processingJobId: "proc-1",
  },
});

const approvalState = (
  assetId: string,
  overrides: Partial<AssetApprovalState> = {},
): AssetApprovalState => ({
  assetId,
  stage: "model3d_final",
  state: "approved",
  reason: "",
  consentState: "active",
  consentExpiresAtMs: null,
  consentRetiredAtMs: null,
  consentRetiredReason: null,
  nextAction: "none",
  delivery: null,
  ...overrides,
});

const retiredState = (assetId: string): AssetApprovalState =>
  approvalState(assetId, {
    state: "invalid_consent",
    consentState: "revoked",
    consentRetiredReason: "flow_completed",
    consentRetiredAtMs: 1_000,
    reason:
      "the autonomy consent that authorized this approval was retired when the autonomous run finished (2026-11-29 12:00 UTC); the run's asset and any delivery it made stay recorded, but a new deployment needs a fresh approval",
    nextAction: "approve_again",
  });

const job = (jobId: string) => ({
  jobId,
  status: "queued",
  progress: 0,
  queuePosition: null,
  notBeforeMs: null,
  errorCode: null,
  errorMessage: null,
});

const deferred = <T,>() => {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

// ----------------------------------------------------------------- harness ---

type Routes = Record<string, (args: Record<string, unknown>) => unknown>;

let timeline: string[] = [];
let routes: Routes = {};
let rows: Row[] = [];
let containers: HTMLElement[] = [];
let roots: Root[] = [];
let rejections: unknown[] = [];
const onRejection = (reason: unknown) => rejections.push(reason);

/**
 * The IPC surface one autonomous asset-pack run touches, with the asset ids the
 * backend would mint. `prefix` keeps runs distinct; every call is recorded in
 * `timeline` so ordering is asserted rather than eyeballed.
 */
const flow = (
  prefix: string,
  options: {
    revoke?: () => Promise<void>;
    state?: (assetId: string) => unknown;
  } = {},
): Routes => ({
  grant_autonomy_consent: () => {
    timeline.push("grant");
    return {
      consentId: `${prefix}-consent`,
      scope: "asset_pipeline",
      planRef: null,
      surface: "chat",
      grantedAtMs: 1,
      expiresAtMs: 2,
    };
  },
  list_image_generation_providers: () => [],
  create_image_generation_job: () => {
    timeline.push("image-job");
    return { job: job(`${prefix}-image-job`) };
  },
  get_image_generation_result: () => ({
    jobId: `${prefix}-image-job`,
    status: "completed",
    assetIds: [`${prefix}-concept`],
    progress: 100,
  }),
  get_asset_preview: () => "preview.png",
  approve_image_asset_autonomous: () => {
    timeline.push("approve-image");
    return null;
  },
  create_hunyuan_generation_job: () => {
    timeline.push("mesh-job");
    return { job: job(`${prefix}-mesh-job`) };
  },
  get_hunyuan_generation_result: () => ({
    jobId: `${prefix}-mesh-job`,
    status: "completed",
    assetIds: [`${prefix}-mesh`],
    progress: 100,
  }),
  create_model3d_processing_job: () => {
    timeline.push("process-job");
    return { job: job(`${prefix}-processor-job`) };
  },
  get_model3d_processing_result: () => ({
    jobId: `${prefix}-processor-job`,
    status: "completed",
    assetIds: [`${prefix}-final`],
    processingStage: "completed",
    progress: 100,
  }),
  approve_model3d_asset_autonomous: () => {
    timeline.push("approve-3d");
    return null;
  },
  discover_unity_project: () => {
    timeline.push("discover");
    return null;
  },
  revoke_autonomy_consent: () => {
    timeline.push("revoke");
    return options.revoke ? options.revoke() : Promise.resolve();
  },
  get_asset_approval_state: (args) => {
    const assetId = String(args.assetId);
    timeline.push(`state:${assetId}`);
    return options.state ? options.state(assetId) : Promise.resolve(retiredState(assetId));
  },
});

const flush = async (rounds = 30) => {
  await act(async () => {
    for (let index = 0; index < rounds; index += 1) await Promise.resolve();
  });
};

/** Flush microtasks until the condition holds. Never a wall-clock sleep. */
const flushUntil = async (condition: () => boolean, rounds = 200) => {
  for (let index = 0; index < rounds; index += 1) {
    if (condition()) return;
    await flush(4);
  }
  throw new Error("the expected condition never became true");
};

const renderPage = async () => {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  containers.push(container);
  roots.push(root);
  await act(async () => {
    root.render(<StudioChatPage />);
  });
  await flush();
  return { container, root };
};

const unmount = async (root: Root) => {
  await act(async () => {
    root.unmount();
  });
  roots = roots.filter((entry) => entry !== root);
};

const buttons = (container: HTMLElement) => [...container.querySelectorAll("button")];

const autonomousButtons = (container: HTMLElement) =>
  buttons(container).filter((button) => button.textContent?.includes("Run autonomously"));

const click = async (element: Element) => {
  await act(async () => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
};

const hasButton = (container: HTMLElement, label: string) =>
  buttons(container).some((button) => button.textContent?.includes(label));

beforeEach(() => {
  timeline = [];
  rows = [plainRow("m-plain", 0)];
  routes = flow("pack-1");
  containers = [];
  roots = [];
  rejections = [];
  process.on("unhandledRejection", onRejection);

  (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  // The page only treats itself as a browser preview when Tauri is absent, and
  // the preview path skips history (and therefore its cards) entirely.
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};

  if (!window.matchMedia) {
    Object.defineProperty(window, "matchMedia", {
      writable: true,
      value: (query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addListener: () => undefined,
        removeListener: () => undefined,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        dispatchEvent: () => false,
      }),
    });
  }
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  globalThis.IntersectionObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof IntersectionObserver;
  // jsdom ships layout-free elements: the page's scroll bookkeeping is a no-op
  // here, not a behaviour under test.
  Element.prototype.scrollIntoView = () => undefined;
  Element.prototype.scrollTo = () => undefined;
  window.confirm = () => true;

  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "chat_history_load") {
      return args?.mode === "agent" ? rows : [];
    }
    if (command === "assets_existing") {
      return { existing: rows.map((row) => (row.card as { assetId?: string } | undefined)?.assetId).filter(Boolean), missing: [] };
    }
    if (command === "get_llm_config") return null;
    if (command === "llm_list_providers") return [];
    if (command === "local_ai_status") {
      return {
        reachable: false,
        endpoint: null,
        runtimeFound: "",
        engineBundled: false,
        modelReady: false,
        modelDownloading: false,
        installedModels: [],
        hint: "",
      };
    }
    const handler = routes[command];
    if (handler) return handler(args ?? {});
    // Any other mount-time query: nothing to report.
    return null;
  });
});

afterEach(async () => {
  process.off("unhandledRejection", onRejection);
  for (const root of [...roots]) {
    await act(async () => {
      root.unmount();
    });
  }
  roots = [];
  for (const container of containers) container.remove();
  containers = [];
  invoke.mockReset();
  // Let Node surface any rejections that escaped a `.catch`.
  await new Promise((resolve) => setImmediate(resolve));
  expect(rejections).toEqual([]);
});

// ------------------------------------------------------------------- tests ---

describe("F-06: autonomy retirement refreshes the affected asset's lifecycle", () => {
  it("refreshes with the asset id the run returned, and only after retirement completed", async () => {
    rows = [plainRow("m-plain", 0), consentRow("m-consent", "Asset pack", 1)];
    const revoke = deferred<void>();
    routes = flow("pack-1", { revoke: () => revoke.promise });

    const { container } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 1);
    await click(autonomousButtons(container)[0]);

    // The run reached retirement and is blocked on it.
    await flushUntil(() => timeline.includes("revoke"));
    expect(timeline.filter((entry) => entry.startsWith("state:"))).toEqual([]);
    // Nothing in the UI claims the backend state yet.
    expect(container.textContent).not.toContain("Authorized");
    expect(container.textContent).not.toContain("Not currently authorized");

    await act(async () => {
      revoke.resolve();
    });

    // One read, for the asset the run minted — not the concept or mesh id.
    await flushUntil(() => timeline.includes("state:pack-1-final"));
    expect(timeline.filter((entry) => entry.startsWith("state:"))).toEqual(["state:pack-1-final"]);
    expect(timeline.indexOf("revoke")).toBeLessThan(timeline.indexOf("state:pack-1-final"));

    // The card renders the backend's answer, not the run's optimistic approval.
    await flushUntil(() => container.textContent?.includes("Not currently authorized") ?? false);
    expect(hasButton(container, "Send to Unity")).toBe(false);
    expect(hasButton(container, "Approve again")).toBe(true);
  });

  it("retires and refreshes only the card that was clicked", async () => {
    rows = [
      plainRow("m-plain", 0),
      consentRow("m-a", "Asset pack A", 1),
      consentRow("m-b", "Asset pack B", 2),
    ];
    let minted = 0;
    const multi: Routes = {
      grant_autonomy_consent: () => {
        timeline.push("grant");
        return { consentId: "consent-shared", scope: "asset_pipeline", planRef: null, surface: "chat", grantedAtMs: 1, expiresAtMs: 2 };
      },
      list_image_generation_providers: () => [],
      create_image_generation_job: () => {
        minted += 1;
        return { job: job(`image-job-${minted}`) };
      },
      get_image_generation_result: (args) => ({
        jobId: args.jobId,
        status: "completed",
        assetIds: [`asset-${String(args.jobId).replace("image-job-", "")}-concept`],
        progress: 100,
      }),
      get_asset_preview: () => "preview.png",
      approve_image_asset_autonomous: () => null,
      create_hunyuan_generation_job: (args) => ({
        job: job(
          `mesh-job-${String((args.input as { request?: { sourceAssetId?: string } }).request?.sourceAssetId)}`,
        ),
      }),
      get_hunyuan_generation_result: (args) => ({
        jobId: args.jobId,
        status: "completed",
        assetIds: [String(args.jobId).replace("mesh-job-", "").replace("-concept", "-mesh")],
        progress: 100,
      }),
      create_model3d_processing_job: (args) => ({
        job: job(`processor-job-${String((args.input as { sourceAssetId?: string }).sourceAssetId)}`),
      }),
      get_model3d_processing_result: (args) => ({
        jobId: args.jobId,
        status: "completed",
        assetIds: [String(args.jobId).replace("processor-job-", "").replace("-mesh", "-final")],
        processingStage: "completed",
        progress: 100,
      }),
      approve_model3d_asset_autonomous: () => null,
      discover_unity_project: () => {
    timeline.push("discover");
    return null;
  },
      revoke_autonomy_consent: () => {
        timeline.push("revoke");
        return Promise.resolve();
      },
      get_asset_approval_state: (args) => {
        const assetId = String(args.assetId);
        timeline.push(`state:${assetId}`);
        return Promise.resolve(retiredState(assetId));
      },
    };
    routes = multi;

    const { container } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 2);
    const [cardA, cardB] = autonomousButtons(container);
    await click(cardA);

    await flushUntil(() => timeline.includes("state:asset-1-final"));
    // Only A's asset was read, and B was never started (its button stays live).
    expect(timeline.filter((entry) => entry.startsWith("state:"))).toEqual(["state:asset-1-final"]);
    expect(autonomousButtons(container)).toHaveLength(1);
    expect((autonomousButtons(container)[0] as HTMLButtonElement).disabled).toBe(false);

    await click(autonomousButtons(container)[0]);
    await flushUntil(() => timeline.includes("state:asset-2-final"));
    expect(timeline.filter((entry) => entry.startsWith("state:"))).toEqual([
      "state:asset-1-final",
      "state:asset-2-final",
    ]);
  });

  it("a stale in-flight read cannot restore an approved card after retirement", async () => {
    // A restored 3D card and a consent run that mints the same asset id: the
    // mount-time read of that card is still in flight when the retirement
    // refresh answers, and resolves later with the pre-retirement snapshot.
    rows = [
      plainRow("m-plain", 0),
      model3dRow("m-model", "pack-1-final", 1),
      consentRow("m-consent", "Asset pack", 2),
    ];
    const staleMountRead = deferred<AssetApprovalState>();
    let reads = 0;
    routes = flow("pack-1", {
      state: (assetId) => {
        reads += 1;
        if (reads === 1) return staleMountRead.promise;
        return Promise.resolve(retiredState(assetId));
      },
    });

    const { container } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 1);
    expect(timeline.filter((entry) => entry === "state:pack-1-final")).toHaveLength(1);

    await click(autonomousButtons(container)[0]);
    await flushUntil(() => container.textContent?.includes("Not currently authorized") ?? false);
    expect(hasButton(container, "Send to Unity")).toBe(false);

    // The delayed pre-retirement answer arrives last. It must not win.
    await act(async () => {
      staleMountRead.resolve(approvalState("pack-1-final"));
    });
    await flush();

    expect(container.textContent).toContain("Not currently authorized");
    expect(container.textContent).not.toContain("Authorized. This approval is current.");
    expect(hasButton(container, "Send to Unity")).toBe(false);
  });

  it("never lands one asset's delayed answer on another asset's card", async () => {
    rows = [
      plainRow("m-plain", 0),
      model3dRow("m-one", "asset-one", 1),
      model3dRow("m-two", "asset-two", 2),
    ];
    const first = deferred<AssetApprovalState>();
    routes = {
      get_asset_approval_state: (args) => {
        const assetId = String(args.assetId);
        timeline.push(`state:${assetId}`);
        return assetId === "asset-one" ? first.promise : Promise.resolve(retiredState(assetId));
      },
    };

    const { container } = await renderPage();
    // asset-two answered first and is not authorized.
    await flushUntil(() => container.textContent?.includes("Not currently authorized") ?? false);
    await act(async () => {
      first.resolve(approvalState("asset-one"));
    });
    await flush();

    // asset-one's answer applied only to its own card.
    expect(container.textContent).toContain("Authorized. This approval is current.");
    const unauthorized = (container.textContent?.match(/Not currently authorized/g) ?? []).length;
    expect(unauthorized).toBe(1);
  });

  it("does not present a rejected retirement as a completed one", async () => {
    rows = [plainRow("m-plain", 0), consentRow("m-consent", "Asset pack", 1)];
    routes = flow("pack-1", {
      revoke: () => Promise.reject(new Error("project database is locked")),
      // The grant was never retired, so the backend still reports it live.
      state: (assetId) => Promise.resolve(approvalState(assetId)),
    });

    const { container } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 1);
    await click(autonomousButtons(container)[0]);

    await flushUntil(() => container.textContent?.includes("Authorized") ?? false);
    // The failed retirement is not described as a retirement, and the card
    // reports the backend's real answer (still authorized).
    expect(container.textContent).not.toContain("retired");
    expect(container.textContent).not.toContain("revoked");
    expect(container.textContent).toContain("This approval is current.");
    expect(timeline).toContain("state:pack-1-final");
  });

  it("never claims an approval when the post-retirement refresh fails", async () => {
    rows = [plainRow("m-plain", 0), consentRow("m-consent", "Asset pack", 1)];
    routes = flow("pack-1", {
      state: () => Promise.reject(new Error("get_asset_approval_state failed")),
    });

    const { container } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 1);
    await click(autonomousButtons(container)[0]);

    await flushUntil(() => timeline.includes("state:pack-1-final"));
    await flush();

    expect(container.textContent).not.toContain("Authorized");
    expect(container.textContent).not.toContain("Not currently authorized");
    expect(container.textContent).not.toContain("retired");
    // Residual, documented: with no lifecycle answer the card behaves exactly as
    // it did before the read existed. The backend still refuses the click.
    expect(hasButton(container, "Send to Unity")).toBe(true);
  });

  it("survives unmounting while retirement is still pending", async () => {
    rows = [plainRow("m-plain", 0), consentRow("m-consent", "Asset pack", 1)];
    const revoke = deferred<void>();
    routes = flow("pack-1", {
      revoke: () => revoke.promise,
      state: (assetId) => Promise.resolve(retiredState(assetId)),
    });

    const first = await renderPage();
    await flushUntil(() => autonomousButtons(first.container).length === 1);
    await click(autonomousButtons(first.container)[0]);
    await flushUntil(() => timeline.includes("revoke"));

    await unmount(first.root);
    expect(first.container.textContent).toBe("");

    // Completing the retirement after unmount must not throw or leak a state
    // update; the deferred refresh resolves after the component is gone.
    await act(async () => {
      revoke.resolve();
    });
    await flush();

    // A page mounted afterwards is unaffected by the unmounted flow.
    rows = [plainRow("m-plain", 0), consentRow("m-consent", "Asset pack", 1)];
    routes = flow("pack-2", { state: (assetId) => Promise.resolve(approvalState(assetId)) });
    const second = await renderPage();
    await flushUntil(() => autonomousButtons(second.container).length === 1);
    expect(second.container.textContent).toContain("Asset pack");
    expect(second.container.textContent).not.toContain("Not currently authorized");
  });

  it("survives unmounting while the post-retirement refresh is pending", async () => {
    rows = [plainRow("m-plain", 0), consentRow("m-consent", "Asset pack", 1)];
    const read = deferred<AssetApprovalState>();
    routes = flow("pack-1", { state: () => read.promise });

    const { container, root } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 1);
    await click(autonomousButtons(container)[0]);
    await flushUntil(() => timeline.includes("state:pack-1-final"));

    await unmount(root);
    expect(container.textContent).toBe("");

    await act(async () => {
      read.resolve(approvalState("pack-1-final"));
    });
    await flush();
  });
});

describe("F-06b: a full-game run with no Unity project still refreshes the asset", () => {
  /** A consent card for the full-game flow (image → 3D → code → Unity). */
  const gameConsentRow = (id: string, time: number): Row => ({
    id,
    role: "agent",
    text: "This game can be built autonomously (image → 3D → code → Unity).",
    time,
    card: {
      kind: "consent",
      status: "ready",
      label: "Full game",
      consent: { flow: "full_game", plan: PLAN, prompt: "a neon crate game", highEnd: false },
    },
  });

  /** The game-code model: one well-formed, runtime-only file per pass. */
  const gameBuilder = () => ({
    content: "// FILE: Assets/Scripts/Nexora/NexoraGameBootstrap.cs\npublic class Boot { }",
  });

  it("reads the approved asset once after retirement when no Unity project is found", async () => {
    rows = [plainRow("m-plain", 0), gameConsentRow("m-game", 1)];
    routes = { ...flow("pack-1"), llm_chat_command: gameBuilder };

    const { container } = await renderPage();
    await flushUntil(() => autonomousButtons(container).length === 1);
    // Nothing is read before the run: the consent card owns no asset yet.
    expect(timeline.filter((entry) => entry.startsWith("state:"))).toEqual([]);

    await click(autonomousButtons(container)[0]);

    // The run ends on the no-Unity branch, whose message is unchanged.
    await flushUntil(() => container.textContent?.includes("No Unity project found") ?? false);
    expect(container.textContent).toContain("the hero asset is safe in the Assets library");

    // ...and the lifecycle is still refreshed, exactly once, after retirement.
    await flushUntil(() => timeline.includes("state:pack-1-final"));
    expect(timeline.filter((entry) => entry.startsWith("state:"))).toEqual(["state:pack-1-final"]);
    expect(timeline.filter((entry) => entry === "state:pack-1-final")).toHaveLength(1);
    expect(timeline.indexOf("revoke")).toBeLessThan(timeline.indexOf("state:pack-1-final"));
    // Unity discovery happened once for the run and is not repeated by the refresh.
    expect(timeline.filter((entry) => entry === "discover")).toHaveLength(1);
  });
});
