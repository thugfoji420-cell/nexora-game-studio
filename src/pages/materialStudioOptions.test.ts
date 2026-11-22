import { describe, expect, it } from "vitest";
import {
  MATERIAL_MODES,
  describeMaterialStage,
  generateReadiness,
  isTerminalJobStatus,
  materialMapOptions,
  resolutionNote,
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

const base = {
  mode: "texture_apply" as const,
  sourceAssetId: "model",
  textureAssetId: "img" as string | null,
  prompt: "",
  uv: uv(),
  providerAvailable: false,
  providerConfigured: false,
  providerId: "cloud.meshy",
  credentialEnv: "MESHY_API_KEY",
};

const ai = {
  ...base,
  mode: "ai_generate" as const,
  textureAssetId: null,
  prompt: "weathered oak planks",
  providerAvailable: true,
  providerConfigured: true,
};

describe("material studio readiness", () => {
  it("needs a model with mesh primitives in both modes", () => {
    expect(generateReadiness({ ...base, sourceAssetId: null }).blocked).toBe(true);
    expect(generateReadiness({ ...base, textureAssetId: null }).blocked).toBe(true);
    expect(generateReadiness(base).blocked).toBe(false);
    expect(generateReadiness({ ...ai, uv: uv({ primitiveCount: 0 }) }).blocked).toBe(true);
  });

  it("does not require a texture image for AI generation", () => {
    expect(generateReadiness(ai).blocked).toBe(false);
    expect(generateReadiness(ai).reason).toBeNull();
  });

  it("blocks AI generation without a credential and names the variable", () => {
    const blocked = generateReadiness({ ...ai, providerAvailable: false, providerConfigured: false });
    expect(blocked.blocked).toBe(true);
    expect(blocked.reason).toContain("MESHY_API_KEY");
    expect(blocked.reason).toContain("cloud.meshy");
  });

  it("distinguishes a configured provider that is not available from a missing credential", () => {
    const blocked = generateReadiness({ ...ai, providerAvailable: false, providerConfigured: true });
    expect(blocked.blocked).toBe(true);
    expect(blocked.reason).not.toContain("MESHY_API_KEY");
    expect(blocked.reason).toContain("not available");
  });

  it("requires a prompt for AI generation", () => {
    const blocked = generateReadiness({ ...ai, prompt: "  " });
    expect(blocked.blocked).toBe(true);
    expect(blocked.reason).toContain("prompt");
  });

  it("offers exactly the maps each mode can actually produce", () => {
    const apply = materialMapOptions({ mode: "texture_apply", aiAvailable: false, aiMaps: [] });
    expect(apply.filter(option => option.available).map(option => option.id)).toEqual(["base_color"]);

    const generated = materialMapOptions({
      mode: "ai_generate",
      aiAvailable: true,
      aiMaps: ["base_color", "normal", "roughness", "metallic"],
    });
    expect(generated.filter(option => option.available).map(option => option.id)).toEqual([
      "base_color",
      "normal",
      "roughness",
      "metallic",
    ]);
    // Ambient occlusion and height stay visible but unavailable, with a reason.
    for (const id of ["ambient_occlusion", "height"] as const) {
      const option = generated.find(entry => entry.id === id);
      expect(option?.available).toBe(false);
      expect(option?.note.length).toBeGreaterThan(0);
    }

    const unconfigured = materialMapOptions({ mode: "ai_generate", aiAvailable: false, aiMaps: [] });
    expect(unconfigured.every(option => !option.available)).toBe(true);
    expect(unconfigured.every(option => option.note.length > 0)).toBe(true);
  });

  it("explains how a provider resolution reaches the requested size", () => {
    expect(resolutionNote({ mode: "texture_apply", resolution: 1024, providerResolution: 2048 })).toBeNull();
    expect(resolutionNote({ mode: "ai_generate", resolution: 2048, providerResolution: 2048 })).toContain(
      "kept",
    );
    const downscaled = resolutionNote({ mode: "ai_generate", resolution: 512, providerResolution: 2048 });
    expect(downscaled).toContain("resamples to 512px");
    expect(downscaled).toContain("records both sizes");
  });

  it("keeps both texture modes available in the UI", () => {
    expect(MATERIAL_MODES.map(mode => mode.id)).toEqual(["texture_apply", "ai_generate"]);
  });

  it("names real job stages and terminal states", () => {
    expect(describeMaterialStage("blender_material_apply")).toBe("Applying material in Blender");
    expect(describeMaterialStage("provider_generating")).toBe("Provider is painting the mesh");
    expect(describeMaterialStage(null)).toBe("Provider selection");
    expect(isTerminalJobStatus("completed")).toBe(true);
    expect(isTerminalJobStatus("failed")).toBe(true);
    expect(isTerminalJobStatus("cancelled")).toBe(true);
    expect(isTerminalJobStatus("running")).toBe(false);
  });
});
