import { describe, expect, it } from "vitest";
import {
  candidateBlockerLines,
  candidateMissingLines,
  candidateScoreLine,
  candidateStatusLabel,
  candidateTitle,
  evidenceFreshnessLine,
  presentRoutingError,
  routingConfidenceLabel,
  routingOutcomeLabel,
  routingOutcomeTone,
  taskCategoryLabel,
} from "./routing";
import type { RouteCandidate, RouteRecommendation } from "../types/routing";

const candidate = (overrides: Partial<RouteCandidate> = {}): RouteCandidate => ({
  providerId: "local.a1111",
  providerLabel: "Local Automatic1111",
  modelId: "sdxl.safetensors",
  registryId: "local.a1111:sdxl.safetensors",
  capability: "text_to_image",
  capabilityStatus: "discovered",
  eligibility: "eligible",
  admission: "safe",
  availability: "authenticated",
  remote: false,
  score: { compatibility: 3, availability: 2, admission: 3, preference: 0, total: 19 },
  confidence: "high",
  rank: 1,
  advantages: ["task compatibility is backed by the provider's own model listing"],
  limitations: [],
  missingEvidence: [],
  blockers: [],
  ...overrides,
});

const recommendation = (overrides: Partial<RouteRecommendation> = {}): RouteRecommendation => ({
  schemaVersion: 1,
  classification: {
    category: "text_to_image",
    supported: true,
    confidence: "explicit",
    evidence: ["the caller named text to image"],
    alternatives: [],
    missingInformation: [],
    needsClarification: false,
  },
  requirements: {},
  outcome: "recommended",
  recommended: candidate(),
  alternatives: [],
  blocked: [],
  reasons: ["sdxl.safetensors matches text to image"],
  tradeOffs: [],
  unknowns: [],
  confidence: "high",
  evidence: {
    snapshotAgeMs: 400,
    snapshotStale: false,
    snapshotAvailable: true,
    modelsDiscovered: true,
    decidedAtMs: 1_700_000_000_000,
  },
  advisory: "Recommendation only. NEXORA has not started an engine, loaded a model, spent credit or created a job.",
  ...overrides,
});

describe("routing presenters", () => {
  it("labels every outcome without softening it", () => {
    expect(routingOutcomeLabel("recommended")).toBe("RECOMMENDED");
    expect(routingOutcomeLabel("resource_blocked")).toBe("RESOURCE BLOCKED");
    expect(routingOutcomeLabel("unsupported_task")).toBe("UNSUPPORTED");
    expect(routingOutcomeLabel("needs_user_choice")).toBe("NEEDS YOUR CHOICE");
    expect(routingOutcomeLabel("no_compatible_provider")).toBe("NO COMPATIBLE PROVIDER");
    expect(routingOutcomeLabel("something_new")).toBe("SOMETHING NEW");
  });

  it("gives blocked and recommended visually distinct tones", () => {
    expect(routingOutcomeTone("recommended")).toBe("recommended");
    expect(routingOutcomeTone("resource_blocked")).toBe("blocked");
    expect(routingOutcomeTone("unsupported_task")).toBe("unsupported");
    expect(routingOutcomeTone("needs_user_choice")).toBe("choice");
    expect(routingOutcomeTone("needs_review")).toBe("unknown");
  });

  it("shows confidence as a word, never as a number", () => {
    expect(routingConfidenceLabel("high")).toBe("HIGH CONFIDENCE");
    expect(routingConfidenceLabel("unknown")).toBe("UNKNOWN CONFIDENCE");
  });

  it("names an unknown model as unknown instead of borrowing the provider's name", () => {
    expect(candidateTitle(candidate())).toBe("sdxl.safetensors");
    const unknown = candidate({ modelId: null, registryId: null });
    expect(candidateTitle(unknown)).toContain("model unknown");
    expect(candidateTitle(unknown)).toContain("Local Automatic1111");
  });

  it("labels eligibility and rank separately", () => {
    expect(candidateStatusLabel(candidate())).toBe("RECOMMENDED");
    expect(candidateStatusLabel(candidate({ rank: 2 }))).toBe("ALTERNATIVE #2");
    expect(candidateStatusLabel(candidate({ rank: null }))).toBe("ELIGIBLE");
    expect(candidateStatusLabel(candidate({ eligibility: "blocked", rank: null }))).toBe("BLOCKED");
  });

  it("prints the recorded score components, or nothing when unscored", () => {
    expect(candidateScoreLine(candidate())).toBe(
      "score 19 (compat 3 · availability 2 · admission 3 · preference 0)",
    );
    expect(candidateScoreLine(candidate({ score: null }))).toBeNull();
  });

  it("keeps missing evidence and blockers in their own lists", () => {
    const partial = candidate({
      missingEvidence: ["no resource admission was computed", "installed state is unknown"],
      blockers: [{ kind: "privacy", detail: "the request is local-only and this provider is a cloud service" }],
    });
    expect(candidateMissingLines(partial)).toHaveLength(2);
    expect(candidateBlockerLines(partial)[0]).toContain("local-only");
    expect(candidateBlockerLines(candidate())).toHaveLength(0);
  });

  it("reports unmeasured evidence honestly in the freshness line", () => {
    expect(evidenceFreshnessLine(recommendation())).toBe("snapshot 0s old · models discovered");
    expect(
      evidenceFreshnessLine(
        recommendation({
          evidence: {
            snapshotAgeMs: 90_000,
            snapshotStale: true,
            snapshotAvailable: true,
            modelsDiscovered: false,
            decidedAtMs: 1,
          },
        }),
      ),
    ).toBe("stale snapshot · models not discovered");
    expect(
      evidenceFreshnessLine(
        recommendation({
          evidence: {
            snapshotAgeMs: 0,
            snapshotStale: false,
            snapshotAvailable: false,
            modelsDiscovered: false,
            decidedAtMs: 1,
          },
        }),
      ),
    ).toContain("no machine measurement");
  });

  it("explains an unsupported task in the task label", () => {
    expect(taskCategoryLabel("image_to_image")).toBe("Image to image (unsupported)");
    expect(taskCategoryLabel("mesh_processing")).toBe("Mesh processing");
    expect(taskCategoryLabel(null)).toBe("Unclassified task");
  });

  it("surfaces routing errors as readable text", () => {
    expect(presentRoutingError("allowCloud=false conflicts")).toContain("conflicts");
    expect(presentRoutingError(new Error("boom"))).toBe("boom");
    expect(presentRoutingError({})).toBe("Routing failed");
  });

  it("keeps the advisory boundary visible", () => {
    expect(recommendation().advisory).toContain("Recommendation only");
    expect(recommendation().advisory).toContain("has not started an engine");
  });
});
