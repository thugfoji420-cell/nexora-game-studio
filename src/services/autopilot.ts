import { invoke } from "@tauri-apps/api/core";
import type {
  AutopilotOutcome,
  AutopilotReport,
  AutopilotSettings,
  AutopilotTaskStatus,
} from "../types/autopilot";

/** Run one self-maintenance scan (model catalogs, engines, jobs, updates). */
export const runAutopilot = (): Promise<AutopilotReport> =>
  invoke<AutopilotReport>("autopilot_run");

/** Mirrors Rust `AutopilotSettings::default` (engine pulls stay opt-in). */
export function defaultAutopilotSettings(): AutopilotSettings {
  return {
    enabled: true,
    autoModelRefresh: true,
    autoEngineHeal: true,
    autoJobRecovery: true,
    autoSelfFix: true,
    autoEngineUpdate: false,
    intervalMinutes: 60,
  };
}

const STATUS_ICON: Record<AutopilotTaskStatus, string> = {
  healthy: "✅",
  healed: "✅",
  failed: "❌",
  skipped: "⏭️",
};

/**
 * Green/red badge line for the dashboard chat (same shape as the auto
 * build/test badge): one chip per task plus the scan's verdict. Empty when
 * nothing ran.
 */
export function autopilotBadgeLine(report: AutopilotReport): string {
  if (report.outcomes.length === 0) return "";
  const chips = report.outcomes.map(
    (outcome) =>
      `${STATUS_ICON[outcome.status]} ${outcome.title}${outcome.detail ? ` (${outcome.detail})` : ""}`,
  );
  return `**Autopilot:** ${chips.join(" · ")} — ${report.summary.verdict}`;
}

/** The self-fix chip's fresh verdict (recomputed from the recorded checks of
 *  the last code run) — what the Autopilot badge says right now. */
export const selfFixOutcome = (): Promise<AutopilotOutcome> =>
  invoke<AutopilotOutcome>("autopilot_self_fix_outcome");

/** One chip line for a single task — the self-fix loop posts its outcome
 *  through this so the chat badge turns green the moment the automatic fix
 *  lands, without waiting for the next scan. */
export function autopilotChipLine(outcome: AutopilotOutcome): string {
  return `**Autopilot:** ${STATUS_ICON[outcome.status]} ${outcome.title}${outcome.detail ? ` (${outcome.detail})` : ""}`;
}

/**
 * What the dashboard chat should say about a scan, or null to stay silent:
 * a scan that only found everything healthy/skipped is good news that does
 * not need a message — the Diagnostics page still holds the full report.
 */
export function autopilotChatNotice(report: AutopilotReport): string | null {
  return report.summary.healed > 0 || report.summary.failed > 0
    ? autopilotBadgeLine(report)
    : null;
}
