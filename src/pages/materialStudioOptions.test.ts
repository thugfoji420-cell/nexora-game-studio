import { describe, expect, it } from "vitest";
import {
  MATERIAL_MAPS,
  describeMaterialStage,
  generateReadiness,
  isTerminalJobStatus,
} from "./materialStudioOptions";
import type { UvInspection } from "../types/materialTexture";

const uv = (overrides: Partial<UvInspection> = {}): UvInspection => ({
  meshCount: 1,
  primitiveCount: 1,
  primitivesWithUv: 1,
  primitivesWithoutUv: 0,
  hasUsableUvs: true,
  requiresUnwrap: false,
  existingMaterials: 1,
  existingTextures: 0,
  uvOverlapChecked: false,
  notes: [],
  ...overrides,
});

describe("material studio readiness", () => {
  it("requires a model, a mesh and a texture image", () => {
    expect(generateReadiness({ sourceAssetId: null, textureAssetId: "img", uv: uv() }).blocked).toBe(true);
    expect(
      generateReadiness({ sourceAssetId: "model", textureAssetId: "img", uv: uv({ primitiveCount: 0 }) }).blocked,
    ).toBe(true);
    const missingTexture = generateReadiness({ sourceAssetId: "model", textureAssetId: null, uv: uv() });
    expect(missingTexture.blocked).toBe(true);
    expect(missingTexture.reason).toContain("texture-capable provider");
    expect(generateReadiness({ sourceAssetId: "model", textureAssetId: "img", uv: uv() }).blocked).toBe(false);
  });

  it("only offers the maps the pipeline can actually produce", () => {
    const available = MATERIAL_MAPS.filter(map => map.available).map(map => map.id);
    expect(available).toEqual(["base_color"]);
    // Missing maps carry the reason instead of pretending to be generated.
    expect(MATERIAL_MAPS.filter(map => !map.available).every(map => map.note.length > 0)).toBe(true);
  });

  it("names real job stages and terminal states", () => {
    expect(describeMaterialStage("blender_material_apply")).toBe("Applying material in Blender");
    expect(describeMaterialStage(null)).toBe("Provider selection");
    expect(isTerminalJobStatus("completed")).toBe(true);
    expect(isTerminalJobStatus("failed")).toBe(true);
    expect(isTerminalJobStatus("cancelled")).toBe(true);
    expect(isTerminalJobStatus("running")).toBe(false);
  });
});
