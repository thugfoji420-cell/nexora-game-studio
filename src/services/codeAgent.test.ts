import { beforeEach, describe, expect, it, vi } from "vitest";
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import {
  cancelCodeAgent,
  runCodeAgent,
  listCodeAgentRuns,
  formatBytes,
  stepIntentLabel,
  stepIntentTooltip,
  codeAgentStepRow,
  describeRepairStats,
  parseRetryNote,
} from "./codeAgent";

describe("code-agent IPC contracts", () => {
  beforeEach(() => { invoke.mockReset(); });
  it("forwards explicit permissions and project/run identity without defaults", async () => {
    invoke.mockResolvedValue({ status: "cancelled" });
    const request = { schemaVersion: 1 as const, task: "Inspect source", allowWrites: false,
      requestId: "3bc95936-861a-47bc-8624-751921ca126a", expectedProjectId: "project-1" };
    expect(await runCodeAgent(request)).toEqual({ status: "cancelled" });
    await cancelCodeAgent(request.requestId);
    await listCodeAgentRuns(10);
    expect(invoke.mock.calls).toEqual([
      ["code_agent_run", { request }],
      ["code_agent_cancel", { requestId: request.requestId }],
      ["code_agent_list_runs", { limit: 10 }],
    ]);
  });
  it("propagates permission failures without attempting another command", async () => {
    invoke.mockRejectedValue("Project changed");
    await expect(runCodeAgent({ schemaVersion: 1, task: "Edit", allowWrites: true,
      requestId: "run", expectedProjectId: "project" })).rejects.toBe("Project changed");
    expect(invoke).toHaveBeenCalledTimes(1);
  });
});

// The invoke wrapper itself is mock-tested at integration time — here we
// cover the pure helpers and the type-shape contracts that have to stay
// in sync with the Rust `CodeAgentResult` struct.

describe("formatBytes", () => {
  it("renders sub-1 KB values as B", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1023)).toBe("1023 B");
  });

  it("renders KB above 1 KB", () => {
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatBytes(2048)).toBe("2.0 KB");
    expect(formatBytes(1536)).toBe("1.5 KB");
  });

  it("renders MB above 1 MB", () => {
    expect(formatBytes(1024 * 1024)).toBe("1.00 MB");
    expect(formatBytes(5 * 1024 * 1024)).toBe("5.00 MB");
    expect(formatBytes(1024 * 1024 + 1024 * 512)).toBe("1.50 MB");
  });
});

describe("stepIntentLabel", () => {
  it("maps known intents to friendly labels", () => {
    expect(stepIntentLabel("read_files")).toBe("Read existing files");
    expect(stepIntentLabel("write_files")).toBe("Wrote files");
    expect(stepIntentLabel("finalize")).toBe("Finalized");
    expect(stepIntentLabel("fail")).toBe("Failed step");
    expect(stepIntentLabel("plan")).toBe("Planned");
  });

  it("names a repair step as model-output repair, not a file operation", () => {
    expect(stepIntentLabel("repair")).toBe("Repairing model output");
  });

  it("returns the raw token for unknown intents", () => {
    expect(stepIntentLabel("tool_call")).toBe("tool_call");
    expect(stepIntentLabel("")).toBe("");
  });
});

describe("describeRepairStats (Diagnostics repair card)", () => {
  const base = { runs: 20, runsWithRepairs: 4, repairs: 9, recoveredRuns: 3, recoveryRate: 75 };

  it("summarises nudges spent, affected runs and the recovery rate", () => {
    expect(describeRepairStats(base)).toBe(
      "9 repair nudges across 4 of 20 runs — 3 recovered (75%).",
    );
  });

  it("singularises a single nudge and a single run", () => {
    expect(
      describeRepairStats({
        runs: 1,
        runsWithRepairs: 1,
        repairs: 1,
        recoveredRuns: 1,
        recoveryRate: 100,
      }),
    ).toBe("1 repair nudge across 1 of 1 run — 1 recovered (100%).");
  });

  it("says nothing before the project has any runs", () => {
    expect(
      describeRepairStats({
        runs: 0,
        runsWithRepairs: 0,
        repairs: 0,
        recoveredRuns: 0,
        recoveryRate: 0,
      }),
    ).toBeNull();
  });

  it("never reports a meaningless 0% for a project that needed no repair", () => {
    expect(
      describeRepairStats({
        runs: 6,
        runsWithRepairs: 0,
        repairs: 0,
        recoveredRuns: 0,
        recoveryRate: 0,
      }),
    ).toBe("No repairs needed yet — all 6 runs produced a usable tool call.");
  });
});

describe("parseRetryNote (the agent's own parse-failure retry)", () => {
  it("names the failed run it replaced", () => {
    expect(parseRetryNote({ retriedFromRunId: "01a1687e-fa97-73b0-9c8b" })).toBe(
      "The first attempt's model replies were unreadable — the agent retried once (failed run 01a1687e…, kept in the run history).",
    );
  });

  it("stays silent for an ordinary run", () => {
    expect(parseRetryNote({ retriedFromRunId: null })).toBe("");
    expect(parseRetryNote({})).toBe("");
  });
});

describe("code agent run-history rows", () => {
  const repairStep = {
    intent: "repair",
    summary: "Unparseable model reply — repair retry 1/2",
    durationMs: 1450,
  };

  it("explains a repair step in its tooltip", () => {
    const tooltip = stepIntentTooltip("repair");
    expect(tooltip).toContain("wasn't a readable tool call");
    expect(tooltip).toContain("re-asked");
    expect(stepIntentTooltip("write_files")).toBeNull();
  });

  it("gives a repair step the friendly label and keeps the audit detail in the tooltip", () => {
    const row = codeAgentStepRow(repairStep);
    expect(row.label).toBe("Repairing model output (1450 ms)");
    expect(row.title).toContain("re-asked");
    expect(row.title).toContain("Unparseable model reply — repair retry 1/2");
  });

  it("leaves other intents on their audited summary with no tooltip", () => {
    expect(
      codeAgentStepRow({ intent: "write_files", summary: "Wrote CarController.cs", durationMs: 320 }),
    ).toEqual({ label: "Wrote CarController.cs (320 ms)" });
  });
});
