import { beforeEach, describe, expect, it, vi } from "vitest";

const { spies, RespanMock } = vi.hoisted(() => {
  const spies = {
    constructed: vi.fn(),
    initialize: vi.fn(async () => {}),
    flush: vi.fn(async () => {}),
    shutdown: vi.fn(async () => {}),
  };
  class RespanMock {
    constructor() {
      spies.constructed();
    }
    initialize = spies.initialize;
    flush = spies.flush;
    shutdown = spies.shutdown;
  }
  return { spies, RespanMock };
});

vi.mock("@respan/respan", () => ({ Respan: RespanMock }));

// The bootstrap keeps a module-level singleton, so every test gets a fresh
// module instance via vi.resetModules().
async function loadTracing() {
  return await import("./tracing.ts");
}

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
  delete process.env.RESPAN_API_KEY;
});

describe("Respan tracing bootstrap", () => {
  it("stays off with no RESPAN_API_KEY: no Respan is ever created", async () => {
    const tracing = await loadTracing();

    await expect(tracing.initRespanTracing()).resolves.toBeNull();
    expect(spies.constructed).not.toHaveBeenCalled();
    expect(tracing.getRespan()).toBeNull();

    // The off state is inert: flush/shutdown stay safe no-ops.
    await tracing.flushRespanTracing();
    await tracing.shutdownRespanTracing();
    expect(spies.flush).not.toHaveBeenCalled();
    expect(spies.shutdown).not.toHaveBeenCalled();
  });

  it("initializes exactly once and reuses the instance across calls", async () => {
    process.env.RESPAN_API_KEY = "test-key";
    const tracing = await loadTracing();

    const first = await tracing.initRespanTracing();
    const second = await tracing.initRespanTracing();

    expect(first).not.toBeNull();
    expect(second).toBe(first);
    expect(tracing.getRespan()).toBe(first);
    expect(spies.constructed).toHaveBeenCalledTimes(1);
    expect(spies.initialize).toHaveBeenCalledTimes(1);
  });

  it("creates a fresh instance after shutdownRespanTracing()", async () => {
    process.env.RESPAN_API_KEY = "test-key";
    const tracing = await loadTracing();

    const first = await tracing.initRespanTracing();
    await tracing.shutdownRespanTracing();
    expect(spies.shutdown).toHaveBeenCalledTimes(1);
    expect(tracing.getRespan()).toBeNull();

    const second = await tracing.initRespanTracing();
    expect(second).not.toBeNull();
    expect(second).not.toBe(first);
    expect(spies.constructed).toHaveBeenCalledTimes(2);
  });
});
