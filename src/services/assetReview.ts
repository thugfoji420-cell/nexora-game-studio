import type { AssetInfo } from "../types/assets";

export type AssetReviewTone = "approved" | "rejected" | "review" | "unauthorized" | "none";

export interface AssetReviewState {
  tone: AssetReviewTone;
  label: string;
}

const REVIEW_LABELS: Record<Exclude<AssetReviewTone, "none">, string> = {
  approved: "Approved",
  rejected: "Rejected",
  review: "Awaiting review",
  unauthorized: "Not authorized",
};

/**
 * Human review state of a library asset.
 *
 * `asset_approvals` is the audit record that both the image gate and the 3D
 * review write, so it wins. `processing_status` only fills the gap for assets
 * that were registered without an approval row (raw imports, freshly processed
 * meshes), and an asset that never reached a gate reports no state at all.
 */
export const describeAssetReview = (
  // `approvalDecision` is accepted so callers can pass the whole asset, but it
  // never decides anything here: the decision is history, `approvalStatus` is
  // the current authorization.
  asset: Pick<AssetInfo, "approvalStatus" | "approvalDecision" | "processingStatus">,
): AssetReviewState => {
  switch (asset.approvalStatus) {
    case "approved":
      return { tone: "approved", label: REVIEW_LABELS.approved };
    case "rejected":
      return { tone: "rejected", label: REVIEW_LABELS.rejected };
    case "pending":
      return { tone: "review", label: REVIEW_LABELS.review };
    // The gate recorded a decision but its authorization is gone (consent
    // expired, was revoked, was retired, or the row predates provenance). The
    // decision is history; it is never shown as current permission.
    case "invalid_consent":
    case "legacy_requires_reapproval":
    case "revoked":
      return { tone: "review", label: REVIEW_LABELS.unauthorized };
    case null:
    case undefined:
      // No lifecycle row at all: processing history is the only thing known.
      break;
    default:
      // A lifecycle value this build does not know — a newer backend, or a
      // malformed row. The authorization is unknown, so the raw token is never
      // shown and processing history is never used to imply approval.
      return { tone: "review", label: "Approval state unknown" };
  }
  switch (asset.processingStatus) {
    case "approved":
      return { tone: "approved", label: REVIEW_LABELS.approved };
    case "rejected":
      return { tone: "rejected", label: REVIEW_LABELS.rejected };
    case "ready_for_review":
    case "needs_review":
      return { tone: "review", label: REVIEW_LABELS.review };
    default:
      return { tone: "none", label: "" };
  }
};

/** Where an asset came from, using the lineage recorded at registration. */
export const describeAssetOrigin = (
  asset: Pick<
    AssetInfo,
    "assetId" | "parentAssetId" | "parentFilename" | "providerId" | "sourceType"
  >,
): string => {
  const provider = asset.providerId ? ` · ${asset.providerId}` : "";
  if (asset.parentFilename) return `Derived from ${asset.parentFilename}${provider}`;
  if (asset.parentAssetId && asset.parentAssetId !== asset.assetId) {
    return `Derived from asset ${asset.parentAssetId.slice(0, 8)}${provider}`;
  }
  if (asset.sourceType === "generated") return `Generated${provider}`;
  if (asset.sourceType === "imported") return "Imported by the user";
  return asset.providerId ? `Generated${provider}` : "Unknown origin";
};
