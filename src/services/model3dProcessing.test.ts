import { describe, expect, it } from "vitest";
import { isProcessingJobReviewable, modelAssetReviewStatus } from "./model3dProcessing";

describe("isProcessingJobReviewable", () => {
  it("marks a completed processing job even though the worker never writes errorCode", () => {
    // Regression: the worker completes a model3d.processing job with a null
    // error_code, so the old errorCode-only gate left every finished job
    // unmarked in 3D Review.
    expect(isProcessingJobReviewable({ status: "completed", errorCode: null })).toBe(true);
  });

  it("keeps the explicit review codes working", () => {
    expect(isProcessingJobReviewable({ status: "completed", errorCode: "READY_FOR_REVIEW" })).toBe(true);
    expect(isProcessingJobReviewable({ status: "failed", errorCode: "NEEDS_REVIEW" })).toBe(true);
  });

  it("does not mark a job that is still running or failed without a review code", () => {
    expect(isProcessingJobReviewable({ status: "running", errorCode: null })).toBe(false);
    expect(isProcessingJobReviewable({ status: "failed", errorCode: "PROCESSING_FAILED" })).toBe(false);
  });
});

describe("modelAssetReviewStatus", () => {
  it("reads the cleaned model asset's own status", () => {
    expect(modelAssetReviewStatus({ mediaKind: "model3d", processingStatus: "ready_for_review" })).toBe(
      "ready_for_review",
    );
    expect(modelAssetReviewStatus({ mediaKind: "model3d", processingStatus: "rejected" })).toBe("rejected");
  });

  it("refuses anything that is not a model asset with a status", () => {
    // A job id or an image asset must never satisfy a model approval gate.
    expect(modelAssetReviewStatus({ mediaKind: "image", processingStatus: "ready_for_review" })).toBeNull();
    expect(modelAssetReviewStatus({ mediaKind: "model3d", processingStatus: null })).toBeNull();
    expect(modelAssetReviewStatus(null)).toBeNull();
    expect(modelAssetReviewStatus(undefined)).toBeNull();
  });
});
