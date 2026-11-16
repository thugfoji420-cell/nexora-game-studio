import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { renderToStaticMarkup } from "react-dom/server";
import { RepairStatsCard } from "./DiagnosticsPage";
import type { CodeAgentRepairStats } from "../services/codeAgent";

const stats = (overrides: Partial<CodeAgentRepairStats> = {}): CodeAgentRepairStats => ({
  runs: 20,
  runsWithRepairs: 4,
  repairs: 9,
  recoveredRuns: 3,
  recoveryRate: 75,
  ...overrides,
});

describe("RepairStatsCard (Diagnostics → code agent repairs)", () => {
  it("shows repairs attempted, how many runs needed one, and the recovery rate", () => {
    const html = renderToStaticMarkup(<RepairStatsCard stats={stats({})} message="" />);
    expect(html).toContain("Code agent repairs");
    expect(html).toContain("Repairs attempted");
    expect(html).toContain(">9<");
    // 4 of 20 runs needed a nudge.
    expect(html).toContain("4 <span>of 20</span>");
    // 3 of those 4 recovered.
    expect(html).toContain("3 <span>(75%)</span>");
    expect(html).toContain("9 repair nudges across 4 of 20 runs — 3 recovered (75%).");
  });

  it("counts nothing for a project that has not run the agent yet", () => {
    const html = renderToStaticMarkup(
      <RepairStatsCard stats={stats({ runs: 0, runsWithRepairs: 0, repairs: 0, recoveredRuns: 0, recoveryRate: 0 })} message="" />,
    );
    expect(html).toContain("No code agent runs recorded in this project yet.");
    expect(html).not.toContain("Recovered");
  });

  it("stays honest for a clean project instead of reporting a 0% recovery rate", () => {
    const html = renderToStaticMarkup(
      <RepairStatsCard stats={stats({ runs: 6, runsWithRepairs: 0, repairs: 0, recoveredRuns: 0, recoveryRate: 0 })} message="" />,
    );
    expect(html).toContain("No repairs needed yet — all 6 runs produced a usable tool call.");
    // No "0 (0%)" tile to misread as a failure rate.
    expect(html).not.toContain("Recovered");
  });

  it("explains a closed project rather than showing zeros", () => {
    const html = renderToStaticMarkup(
      <RepairStatsCard stats={null} message="Open a project to see its code agent repair history." />,
    );
    expect(html).toContain("Open a project to see its code agent repair history.");
    expect(html).not.toContain("Repairs attempted");
  });
});
