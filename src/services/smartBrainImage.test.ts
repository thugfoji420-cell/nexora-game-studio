import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import { createImageFromSmartBrain } from "./smartBrainImage";

describe("createImageFromSmartBrain", () => {
  beforeEach(() => invoke.mockReset());

  it("passes the prompt, settings and policy straight through to the existing command", async () => {
    invoke.mockResolvedValue({ methodId: "local.a1111", reason: "local", job: { jobId: "job-1", status: "queued" } });
    const request = { prompt: "a harbour at dusk", width: 512, height: 512, steps: 20 };
    const policy = { freeFirst: true, preferLocal: true, allowCloud: true, allowPaid: false };

    const result = await createImageFromSmartBrain({ prompt: "a harbour at dusk", request, policy });

    // The router's prompt and the Image Generator's own settings must not be
    // rewritten on the way in, and the policy must reach the router unchanged.
    expect(invoke.mock.calls).toEqual([
      ["create_image_from_smart_brain", { prompt: "a harbour at dusk", request, policy }],
    ]);
    expect(result.methodId).toBe("local.a1111");
    // A queued job is returned as queued: nothing here may imply completion.
    expect(result.job).toEqual({ jobId: "job-1", status: "queued" });
  });

  it("sends an explicit null policy when the caller has none", async () => {
    invoke.mockResolvedValue({ methodId: "local.a1111", reason: "local", job: { jobId: "job-2", status: "queued" } });
    await createImageFromSmartBrain({ prompt: "a rock", request: { prompt: "a rock" } });
    expect(invoke.mock.calls[0][1]).toMatchObject({ policy: null });
  });

});
