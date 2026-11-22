import { describe, expect, it } from "vitest";
import type { AssetSpec, FactoryRoute, ProceduralJobDetails } from "../types/creationFactory";
import {
  clampDimension,
  describeJob,
  routeHeadline,
  routeNeedsSetup,
  specFromDraft,
  specSummary,
  stageLabel,
  suggestedKind,
  validateDraft,
} from "./proceduralFactoryOptions";

const spec = (overrides: Partial<AssetSpec> = {}): AssetSpec => ({
  schemaVersion: 1,
  kind: "crate",
  width: 1,
  height: 1,
  depth: 1,
  segments: 4,
  damage: 0,
  variation: 0,
  lowPoly: false,
  material: "wood",
  materialColor: "",
  ...overrides,
});

const route = (overrides: Partial<FactoryRoute> = {}): FactoryRoute => ({
  intent: { prompt: "wooden crate", category: "prop", style: "realistic", lowPoly: false },
  capability: "procedural_asset",
  selected: {
    id: "nexora.procedural.asset",
    label: "Blender procedural asset generator",
    kind: "procedural",
    capabilities: ["procedural_asset"],
    state: "ready",
    detail: "Blender found",
    paid: false,
    requiresModel: null,
  },
  alternatives: [],
  paidAlternative: null,
  proceduralKind: "crate",
  reason: "Blender procedural asset generator: free and local.",
  ...overrides,
});

const details = (overrides: Partial<ProceduralJobDetails> = {}): ProceduralJobDetails => ({
  jobId: "job-1",
  kind: "crate",
  stage: "generating_geometry",
  spec: spec(),
  assetId: null,
  outputGlbPath: null,
  reportPath: null,
  logPath: null,
  triangles: null,
  vertices: null,
  errorCode: null,
  errorMessage: null,
  ...overrides,
});

describe("procedural factory options", () => {
  it("accepts a bounded draft and trims the colour", () => {
    expect(validateDraft(spec())).toBeNull();
    expect(validateDraft(spec({ materialColor: " #a1b2c3 " }))).toBeNull();
    expect(specFromDraft(spec({ materialColor: " #a1b2c3 " })).materialColor).toBe("#a1b2c3");
  });

  it("refuses dimensions a typo could produce", () => {
    expect(validateDraft(spec({ width: 0 }))).toContain("Width");
    expect(validateDraft(spec({ height: 41 }))).toContain("Height");
    expect(validateDraft(spec({ depth: Number.NaN }))).toContain("Depth");
  });

  it("refuses out-of-range segments, wear and colours", () => {
    expect(validateDraft(spec({ segments: 0 }))).toContain("Segments");
    expect(validateDraft(spec({ segments: 4.5 }))).toContain("Segments");
    expect(validateDraft(spec({ segments: 49 }))).toContain("Segments");
    expect(validateDraft(spec({ damage: 1.2 }))).toContain("Wear");
    expect(validateDraft(spec({ materialColor: "red" }))).toContain("#RRGGBB");
  });

  it("summarizes the real values the user chose", () => {
    const summary = specSummary(spec({ kind: "tree", width: 1.6, depth: 1.6, height: 4, segments: 6, damage: 0.25 }));
    expect(summary).toContain("Tree");
    expect(summary).toContain("1.60 × 1.60 × 4.00 m");
    expect(summary).toContain("Wood");
    expect(summary).toContain("detailed");
    expect(summary).toContain("6 segments");
    expect(summary).toContain("25% wear");
  });

  it("says low-poly only when the draft is low-poly", () => {
    expect(specSummary(spec({ lowPoly: true }))).toContain("low-poly");
    expect(specSummary(spec({ lowPoly: false }))).toContain("detailed");
  });

  it("labels every real stage without inventing progress", () => {
    expect(stageLabel("queued")).toBe("Queued for Blender");
    expect(stageLabel("generating_geometry")).toContain("Blender");
    expect(stageLabel("validating_output")).toContain("Validating");
    expect(stageLabel("completed")).toBe("Model created");
    expect(stageLabel("failed")).toContain("failed");
    expect(stageLabel("something-else")).toBe("something-else");
  });

  it("never claims completion without real geometry statistics", () => {
    expect(describeJob(details())?.state).toBe("running");
    const emptyOutput = describeJob(details({ stage: "completed" }));
    expect(emptyOutput?.state).toBe("failed");
    const done = describeJob(details({ stage: "completed", outputGlbPath: "x.glb", triangles: 168, vertices: 112 }));
    expect(done?.state).toBe("completed");
    expect(done?.text).toContain("168");
    expect(describeJob(null)).toBeNull();
  });

  it("surfaces the recorded Blender error instead of a generic failure", () => {
    const failed = describeJob(details({ stage: "failed", errorMessage: "Blender timed out", errorCode: "PROCEDURAL_BLENDER_FAILED" }));
    expect(failed).toEqual({ state: "failed", text: "Blender timed out" });
  });

  it("describes a selected route and a blocked one honestly", () => {
    expect(routeHeadline(route())).toContain("Blender procedural asset generator");
    expect(routeNeedsSetup(route())).toBe(false);
    const blocked = route({ selected: null, reason: "no method" });
    expect(routeHeadline(blocked)).toContain("No method");
    expect(routeNeedsSetup(blocked)).toBe(true);
  });

  it("exposes the free generator a prompt maps to", () => {
    expect(suggestedKind(route())).toBe("crate");
    expect(suggestedKind(route({ proceduralKind: null }))).toBeNull();
  });

  it("clamps dimensions into the accepted range", () => {
    expect(clampDimension(-4)).toBe(0.02);
    expect(clampDimension(500)).toBe(40);
    expect(clampDimension(Number.NaN)).toBe(0.02);
    expect(clampDimension(1.5)).toBe(1.5);
  });
});
