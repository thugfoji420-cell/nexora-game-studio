import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  autopilotBadgeLine,
  autopilotChatNotice,
  autopilotChipLine,
  defaultAutopilotSettings,
  runAutopilot,
  selfFixOutcome,
} from "./autopilot";
import type { AutopilotOutcome, AutopilotReport, AutopilotSummary } from "../types/autopilot";

const outcome = (overrides: Partial<AutopilotOutcome> = {}): AutopilotOutcome => ({
  taskId: "models",
  title: "Model catalog",
  status: "healthy",
  detail: "model catalogs up to date (local)",
  ...overrides,
});

const report = (
  outcomes: AutopilotOutcome[],
  summary: Partial<AutopilotSummary> = {},
): AutopilotReport => ({
  startedAtMs: 10,
  finishedAtMs: 20,
  outcomes,
  summary: { healthy: 0, healed: 0, failed: 0, skipped: 0, verdict: "all green", ...summary },
});

describe("autopilot service", () => {
  beforeEach(() => invoke.mockReset());

  it("runs the exact backend scan command", async () => {
    invoke.mockResolvedValue(report([]));
    await expect(runAutopilot()).resolves.toEqual(report([]));
    await selfFixOutcome();
    expect(invoke.mock.calls).toEqual([["autopilot_run"], ["autopilot_self_fix_outcome"]]);
  });

  it("posts the fix run's outcome as a chat badge — green when the automatic fix lands", () => {
    const landed = outcome({
      taskId: "self-fix",
      title: "Self-fix watch",
      status: "healthy",
      detail: "the last code run's checks are green",
    });
    expect(autopilotChipLine(landed)).toBe(
      "**Autopilot:** ✅ Self-fix watch (the last code run's checks are green)",
    );
    const needs = outcome({
      taskId: "self-fix",
      title: "Self-fix watch",
      status: "failed",
      detail: "still red after the automatic fix run — retry or roll back from the chat card",
    });
    expect(autopilotChipLine(needs)).toBe(
      "**Autopilot:** ❌ Self-fix watch (still red after the automatic fix run — retry or roll back from the chat card)",
    );
  });

  it("keeps engine auto-updates opt-in in the default settings", () => {
    const settings = defaultAutopilotSettings();
    expect(settings).toEqual({
      enabled: true,
      autoModelRefresh: true,
      autoEngineHeal: true,
      autoJobRecovery: true,
      autoSelfFix: true,
      autoEngineUpdate: false,
      intervalMinutes: 60,
    });
  });

  it("formats one green/red chip per task plus the verdict", () => {
    expect(autopilotBadgeLine(report([]))).toBe("");
    expect(
      autopilotBadgeLine(
        report(
          [
            outcome({ status: "healed", detail: "models updated: custom +2" }),
            outcome({ taskId: "engines", title: "Automatic1111", status: "healthy", detail: "engine ready" }),
            outcome({ taskId: "jobs", title: "Job recovery", status: "failed", detail: "stuck" }),
            outcome({ taskId: "engine-updates", title: "Engine updates", status: "skipped", detail: "opt-in" }),
          ],
          { healed: 1, healthy: 1, failed: 1, skipped: 1, verdict: "needs attention" },
        ),
      ),
    ).toBe(
      "**Autopilot:** ✅ Model catalog (models updated: custom +2) · ✅ Automatic1111 (engine ready) · ❌ Job recovery (stuck) · ⏭️ Engine updates (opt-in) — needs attention",
    );
  });

  it("keeps quiet when a scan found nothing to heal or fix", () => {
    const clean = report([outcome()], { healthy: 1 });
    expect(autopilotChatNotice(clean)).toBeNull();

    const skippedOnly = report([outcome({ status: "skipped", detail: "off" })], { skipped: 1 });
    expect(autopilotChatNotice(skippedOnly)).toBeNull();
  });

  it("speaks up when the scan healed something or needs attention", () => {
    const healed = report([outcome({ status: "healed", detail: "restarted" })], {
      healed: 1,
      verdict: "healed and running clean",
    });
    expect(autopilotChatNotice(healed)).toBe(autopilotBadgeLine(healed));

    const failed = report([outcome({ status: "failed", detail: "down" })], {
      failed: 1,
      verdict: "needs attention",
    });
    expect(autopilotChatNotice(failed)).toBe(autopilotBadgeLine(failed));
  });
});
