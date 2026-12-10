import { describe, expect, it } from "vitest";
import { describeAssetOrigin, describeAssetReview } from "./assetReview";

describe("describeAssetReview", () => {
  it("prefers the approval audit row over processing status", () => {
    expect(
      describeAssetReview({ approvalStatus: "approved", processingStatus: "raw" }),
    ).toMatchObject({ tone: "approved", label: "Approved" });
    expect(
      describeAssetReview({ approvalStatus: "rejected", processingStatus: "approved" }),
    ).toMatchObject({ tone: "rejected", label: "Rejected" });
  });

  it("falls back to processing status for assets without an approval row", () => {
    expect(
      describeAssetReview({ approvalStatus: null, processingStatus: "ready_for_review" }),
    ).toMatchObject({ tone: "review", label: "Awaiting review" });
    expect(
      describeAssetReview({ approvalStatus: null, processingStatus: "approved" }),
    ).toMatchObject({ tone: "approved" });
  });

  it("reports no state for an asset that never entered a gate", () => {
    expect(
      describeAssetReview({ approvalStatus: null, processingStatus: "raw" }).label,
    ).toBe("");
  });
});

describe("describeAssetOrigin", () => {
  const base = {
    assetId: "asset-b",
    parentAssetId: null,
    parentFilename: null,
    providerId: null,
    sourceType: null,
  };

  it("names the asset an optimized output came from", () => {
    expect(
      describeAssetOrigin({
        ...base,
        parentAssetId: "asset-a",
        parentFilename: "raw.glb",
        providerId: "foundation.processing",
      }),
    ).toBe("Derived from raw.glb · foundation.processing");
  });

  it("distinguishes generated from imported assets", () => {
    expect(describeAssetOrigin({ ...base, sourceType: "generated", providerId: "local.hunyuan" })).toBe(
      "Generated · local.hunyuan",
    );
    expect(describeAssetOrigin({ ...base, sourceType: "imported" })).toBe("Imported by the user");
  });

  it("never claims an asset derived from itself", () => {
    expect(
      describeAssetOrigin({ ...base, assetId: "same", parentAssetId: "same", sourceType: "generated" }),
    ).toBe("Generated");
  });
});

describe("describeAssetReview (current authorization, not the historical decision)", () => {
  it("reports an approval whose consent lapsed as not authorized", () => {
    expect(
      describeAssetReview({ approvalStatus: "invalid_consent", processingStatus: "approved" }),
    ).toMatchObject({ tone: "review", label: "Not authorized" });
  });

  it("never falls back to a stale processing status when an approval row exists", () => {
    const retired = describeAssetReview({
      approvalStatus: "invalid_consent",
      approvalDecision: "approved",
      processingStatus: "approved",
    });
    expect(retired.label).toBe("Not authorized");
    expect(retired.label).not.toBe("Approved");
  });

  it("reports legacy provenance and a revoked decision the same way", () => {
    for (const approvalStatus of ["legacy_requires_reapproval", "revoked"] as const) {
      expect(describeAssetReview({ approvalStatus, processingStatus: null }).label).toBe(
        "Not authorized",
      );
    }
  });

  it("still reports a live human approval as approved", () => {
    expect(
      describeAssetReview({ approvalStatus: "approved", approvalDecision: "approved" }),
    ).toMatchObject({ tone: "approved", label: "Approved" });
  });
});
