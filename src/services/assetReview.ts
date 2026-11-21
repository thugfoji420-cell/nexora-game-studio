import type { AssetInfo } from "../types/assets";

export type AssetReviewTone = "approved" | "rejected" | "review" | "none";

export interface AssetReviewState {
  tone: AssetReviewTone;
  label: string;
}

const REVIEW_LABELS: Record<Exclude<AssetReviewTone, "none">, string> = {
  approved: "Approved",
  rejected: "Rejected",
  review: "Awaiting review",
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
  asset: Pick<AssetInfo, "approvalStatus" | "processingStatus">,
): AssetReviewState => {
  switch (asset.approvalStatus) {
    case "approved":
      return { tone: "approved", label: REVIEW_LABELS.approved };
    case "rejected":
      return { tone: "rejected", label: REVIEW_LABELS.rejected };
    case "pending":
      return { tone: "review", label: REVIEW_LABELS.review };
    default:
      break;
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

/** Latest Unity delivery of an asset, or null when it was never delivered. */
export const describeUnityDelivery = (
  asset: Pick<AssetInfo, "unityDeliveryStatus" | "unityProjectRoot">,
): string | null => {
  if (!asset.unityDeliveryStatus) return null;
  const status =
    asset.unityDeliveryStatus === "delivered"
      ? "Delivered"
      : asset.unityDeliveryStatus === "needs_review"
        ? "Delivered — needs review"
        : asset.unityDeliveryStatus === "failed"
          ? "Delivery failed"
          : asset.unityDeliveryStatus === "not_delivered"
            ? "Not delivered yet"
            : `Delivery ${asset.unityDeliveryStatus.replace(/_/g, " ")}`;
  return asset.unityProjectRoot ? `${status} to ${asset.unityProjectRoot}` : status;
};
