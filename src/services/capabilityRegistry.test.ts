import { describe, expect, it } from "vitest";

import {
  eligibilityLabel,
  healthLabel,
  presentCapabilityError,
  requirementSummary,
  statusLabel,
  statusTone,
  supportedCount,
  type CapabilityEntry,
  type ProviderCapabilities,
} from "./capabilityRegistry";

const entry = (overrides: Partial<CapabilityEntry> = {}): CapabilityEntry => ({
  capability: "text_to_image",
  status: "discovered",
  evidence: "integration_implementation",
  detail: "NEXORA calls A1111's txt2img endpoint.",
  configurationDependent: false,
  requirements: [
    {
      requirement: "engine_installed",
      satisfied: true,
      required: true,
      detail: "automatic1111 is installed on this machine",
    },
  ],
  ...overrides,
});

const provider = (
  overrides: Partial<ProviderCapabilities> = {},
): ProviderCapabilities => ({
  providerId: "local.a1111",
  displayName: "Local Automatic1111",
  classification: "local",
  executionMode: "localHttp",
  enabled: true,
  health: "healthy",
  compatibility: "compatible",
  resourceClass: "standard",
  demandStart: false,
  capabilities: [entry()],
  ...overrides,
});

describe("capability registry presentation", () => {
  it("labels every status truthfully, never collapsing setup into ready", () => {
    expect(statusLabel("verified")).toBe("Verified");
    expect(statusLabel("discovered")).toBe("Supported");
    expect(statusLabel("configuration_dependent")).toBe("Needs setup");
    expect(statusLabel("unavailable")).toBe("Unavailable");
    expect(statusLabel("unsupported")).toBe("Not implemented");
    expect(statusLabel("unknown")).toBe("Unknown");
  });

  it("tones evidence levels separately from provider health", () => {
    expect(statusTone("verified")).toBe("good");
    expect(statusTone("configuration_dependent")).toBe("warning");
    expect(statusTone("unavailable")).toBe("bad");
    expect(statusTone("unsupported")).toBe("muted");
  });

  it("counts supported capabilities and skips unimplemented ones", () => {
    const row = provider({
      capabilities: [
        entry({ capability: "text_to_image", status: "verified" }),
        entry({ capability: "image_to_image", status: "configuration_dependent" }),
        entry({ capability: "inpainting", status: "unsupported" }),
        entry({ capability: "upscaling", status: "unavailable" }),
      ],
    });
    expect(supportedCount(row)).toBe(2);
  });

  it("states each required fact with satisfied / missing / unknown", () => {
    const checks = entry({
      requirements: [
        {
          requirement: "video_workflow_models",
          satisfied: null,
          required: true,
          detail: "the Wan model set is checked when ComfyUI next answers",
        },
        {
          requirement: "engine_installed",
          satisfied: true,
          required: true,
          detail: "comfyui is installed on this machine",
        },
        {
          requirement: "checkpoint_pinned",
          satisfied: false,
          required: false,
          detail: "no checkpoint pinned",
        },
      ],
    });
    expect(requirementSummary(checks)).toEqual([
      "the Wan model set is checked when ComfyUI next answers ?",
      "comfyui is installed on this machine ✓",
    ]);
    expect(requirementSummary(entry())).toEqual([
      "automatic1111 is installed on this machine ✓",
    ]);
  });

  it("translates provider health instead of showing enum spellings", () => {
    expect(healthLabel("healthy")).toBe("ready");
    expect(healthLabel("unavailable")).toBe("not running");
    expect(healthLabel("misconfigured")).toBe("needs setup");
    expect(healthLabel("unknown")).toBe("not configured");
  });

  it("describes eligibility without inventing readiness", () => {
    expect(eligibilityLabel("eligible")).toBe("Ready now");
    expect(eligibilityLabel("eligible_when_idle")).toBe("Starts on demand");
    expect(eligibilityLabel("blocked")).toBe("Not eligible");
  });

  it("presents a failed registry load as a sentence", () => {
    expect(presentCapabilityError("timed out")).toBe("timed out");
    expect(presentCapabilityError(new Error("locked"))).toBe("locked");
    expect(presentCapabilityError(undefined)).toBe(
      "The capability registry could not be loaded.",
    );
  });
});
