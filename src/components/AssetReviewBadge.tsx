import type { AssetInfo } from "../types/core";
import { describeAssetReview } from "../services/assetReview";

/** Review state (approved / rejected / awaiting review) as a badge. Renders
 *  nothing for assets that have never been through a review gate. */
export function AssetReviewBadge({
  asset,
}: {
  asset: Pick<AssetInfo, "approvalStatus" | "processingStatus">;
}) {
  const review = describeAssetReview(asset);
  if (!review.label) return null;
  return (
    <span
      className={`status-badge status-badge--approval-${review.tone}`}
      title="Review state"
    >
      {review.label.toUpperCase()}
    </span>
  );
}
