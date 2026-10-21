import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke, save } = vi.hoisted(() => ({ invoke: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save }));

import { exportDiagnosticsLog, getDiagnosticsLog, presentDiagnosticsError } from "./diagnostics";

describe("diagnostics service", () => {
  beforeEach(() => {
    invoke.mockReset();
    save.mockReset();
  });

  it("uses the exact diagnostics command contracts", async () => {
    invoke.mockResolvedValue([]);

    await getDiagnosticsLog();
    await getDiagnosticsLog("llm_chat_failed");

    expect(invoke.mock.calls).toEqual([
      ["get_diagnostics_log", { filter: "all" }],
      ["get_diagnostics_log", { filter: "llm_chat_failed" }],
    ]);
  });

  it("exports through the save dialog to the picked destination", async () => {
    const destination = "C:\\Exports\\nexora-diagnostics.json";
    save.mockResolvedValue(destination);
    invoke.mockResolvedValue(destination);

    await expect(exportDiagnosticsLog("engine_recovery")).resolves.toBe(destination);

    const saveArgs = save.mock.calls[0][0];
    expect(saveArgs.title).toBe("Export diagnostics");
    expect(saveArgs.filters).toEqual([{ name: "Diagnostics bundle", extensions: ["json"] }]);
    expect(String(saveArgs.defaultPath)).toMatch(/^nexora-diagnostics-\d{8}-\d{6}\.json$/);
    expect(invoke.mock.calls).toEqual([
      ["export_diagnostics_log", { filter: "engine_recovery", destination }],
    ]);
  });

  it("treats a cancelled save dialog as no export", async () => {
    save.mockResolvedValue(null);

    await expect(exportDiagnosticsLog()).resolves.toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("normalizes string and Error feedback", () => {
    expect(presentDiagnosticsError("could not read the log file")).toBe("could not read the log file");
    expect(presentDiagnosticsError(new Error("export failed"))).toBe("export failed");
    expect(presentDiagnosticsError({ reason: "unknown" })).toBe(
      "The diagnostics operation could not be completed.",
    );
  });
});
