import { describe, expect, it } from "vitest";

import {
  blockedClaims,
  discoveryStateLabel,
  discoveryTone,
  evidenceLabel,
  evidenceTone,
  formatScanTime,
  installedLabel,
  modelKindLabel,
  presentModelRegistryError,
  providerModelSummary,
  resourceSummary,
  supportedClaims,
  type ModelRecord,
  type ProviderModelInventory,
} from "./modelRegistry";

const model = (overrides: Partial<ModelRecord> = {}): ModelRecord => ({
  id: "local.a1111:juggernaut.safetensors",
  providerId: "local.a1111",
  canonicalId: "juggernaut.safetensors",
  displayName: "juggernaut.safetensors",
  family: null,
  kind: "checkpoint",
  platform: "local",
  installed: true,
  configured: false,
  discoverable: true,
  available: true,
  compatibility: [
    {
      capability: "text_to_image",
      evidence: "provider_verified",
      detail: "A1111 listed this checkpoint.",
    },
  ],
  resource: {
    sizeMib: null,
    parameters: null,
    quantization: null,
    precision: null,
    minVramMib: null,
    recommendedVramMib: null,
    confidence: "unknown",
    evidence: "",
  },
  requirements: ["Automatic1111 must be running"],
  discovery: {
    source: "a1111.sd-models",
    state: "completed",
    lastDiscoveredMs: 1_800_000_000_000,
    detail: null,
  },
  ...overrides,
});

describe("model registry presentation", () => {
  it("labels discovery states without pretending a missing scan is empty", () => {
    expect(discoveryStateLabel("not_discovered")).toBe("Not scanned");
    expect(discoveryStateLabel("cached")).toBe("From cache");
    expect(discoveryStateLabel("partial")).toBe("Partial");
    expect(discoveryStateLabel("unavailable")).toBe("Unavailable");
    expect(discoveryTone("completed")).toBe("good");
    expect(discoveryTone("partial")).toBe("warning");
    expect(discoveryTone("failed")).toBe("bad");
    expect(discoveryTone("not_discovered")).toBe("muted");
  });

  it("keeps evidence strength visible instead of a single supported badge", () => {
    expect(evidenceLabel("provider_verified")).toBe("Provider list");
    expect(evidenceLabel("workflow_verified")).toBe("Workflow");
    expect(evidenceLabel("estimated")).toBe("Estimated");
    expect(evidenceTone("provider_verified")).toBe("good");
    expect(evidenceTone("configuration_verified")).toBe("warning");
    expect(evidenceTone("estimated")).toBe("warning");
    expect(evidenceTone("unsupported")).toBe("muted");
  });

  it("says unknown when no resource figures were reported", () => {
    expect(resourceSummary(model().resource)).toEqual([
      "Unknown — the provider reports no sizes",
    ]);
  });

  it("formats reported resource figures and never adds a VRAM guess", () => {
    const facts = resourceSummary({
      sizeMib: 4096,
      parameters: "7B",
      quantization: "Q4_K_M",
      precision: null,
      minVramMib: 6144,
      recommendedVramMib: 8192,
      confidence: "reported",
      evidence: "ollama.api.tags",
    });
    expect(facts).toEqual([
      "4 GB",
      "7B",
      "Q4_K_M",
      "6 GB VRAM min",
      "8 GB VRAM recommended",
    ]);
    expect(
      resourceSummary({
        ...model().resource,
        sizeMib: 2048,
        confidence: "reported",
      }),
    ).toEqual(["2 GB"]);
  });

  it("separates supported claims from explicit blockers", () => {
    const row = model({
      compatibility: [
        { capability: "text_to_image", evidence: "provider_verified", detail: "listed" },
        { capability: "inpainting", evidence: "unknown", detail: "not observed" },
        { capability: "upscaling", evidence: "unsupported", detail: "no upscale path" },
      ],
    });
    expect(supportedClaims(row).map((claim) => claim.capability)).toEqual([
      "text_to_image",
    ]);
    expect(blockedClaims(row).map((claim) => claim.capability)).toEqual(["upscaling"]);
  });

  it("never renders an unknown installation as not installed", () => {
    expect(installedLabel(true)).toBe("installed");
    expect(installedLabel(false)).toBe("not installed");
    expect(installedLabel(null)).toBe("installation unknown");
  });

  it("labels model kinds and counts supported versus unknown models", () => {
    expect(modelKindLabel("video_model")).toBe("Video model");
    const provider: ProviderModelInventory = {
      providerId: "local.comfyui",
      displayName: "ComfyUI",
      platform: "local",
      state: "completed",
      source: "comfyui.object_info",
      detail: null,
      lastDiscoveredMs: null,
      error: null,
      models: [
        model({ id: "local.comfyui:a", providerId: "local.comfyui" }),
        model({
          id: "local.comfyui:b",
          providerId: "local.comfyui",
          compatibility: [{ capability: "text_to_video", evidence: "unknown", detail: "unused" }],
        }),
      ],
    };
    expect(providerModelSummary(provider)).toEqual({
      total: 2,
      supported: 1,
      unknown: 1,
    });
  });

  it("formats scan time and failed loads as sentences", () => {
    expect(formatScanTime(0)).toBe("never");
    expect(formatScanTime(Number.NaN)).toBe("never");
    expect(formatScanTime(1_800_000_000_000)).not.toBe("never");
    expect(presentModelRegistryError("timed out")).toBe("timed out");
    expect(presentModelRegistryError(undefined)).toBe(
      "The model registry could not be loaded.",
    );
  });
});
