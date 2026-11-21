import { describe, expect, it } from "vitest";
import { describeAssetOrigin, describeAssetReview, describeUnityDelivery } from "./assetReview";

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

describe("describeUnityDelivery", () => {
  it("is null until an asset is delivered", () => {
    expect(describeUnityDelivery({ unityDeliveryStatus: null, unityProjectRoot: null })).toBeNull();
  });

  it("names the destination project", () => {
    expect(
      describeUnityDelivery({
        unityDeliveryStatus: "delivered",
        unityProjectRoot: "D:/Game",
      }),
    ).toBe("Delivered to D:/Game");
    expect(
      describeUnityDelivery({ unityDeliveryStatus: "not_delivered", unityProjectRoot: null }),
    ).toBe("Not delivered yet");
  });
});
