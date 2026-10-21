import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { getReaStatus } from "./reaIntegration";

describe("REA integration service", () => {
  beforeEach(() => invoke.mockReset());

  it("uses the exact rea status command contract", async () => {
    const status = {
      available: true,
      version: "1.4.2",
      nodeAvailable: true,
      npmAvailable: true,
      installHint: "",
    };
    invoke.mockResolvedValue(status);

    await expect(getReaStatus()).resolves.toEqual(status);
    expect(invoke.mock.calls).toEqual([["get_rea_status"]]);
  });
});
