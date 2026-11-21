import type { AssetInfo } from "../types/assets";
import type { AssetDeliveryInfo } from "./assets";

export type DeliveryTone = "good" | "warning" | "bad" | "neutral";

export interface DeliveryPresentation {
  label: string;
  tone: DeliveryTone;
  /** What the status means for a person deciding whether the asset is usable. */
  detail: string;
}

const PRESENTATIONS: Record<string, DeliveryPresentation> = {
  delivered: {
    label: "Deployed",
    tone: "good",
    detail: "The engine confirmed the import; the asset is available in its project.",
  },
  ready_for_import: {
    label: "Exported",
    tone: "warning",
    detail: "Files were exported into the project, but the engine has not confirmed the import yet.",
  },
  importing: {
    label: "Importing",
    tone: "warning",
    detail: "The engine is importing the exported files.",
  },
  preparing: {
    label: "Preparing",
    tone: "neutral",
    detail: "Files are being prepared for export.",
  },
  needs_review: {
    label: "Needs review",
    tone: "warning",
    detail: "The delivery needs a person to review it before the asset is used.",
  },
  failed: {
    label: "Failed",
    tone: "bad",
    detail: "The export or import failed; the engine's own error is shown with it.",
  },
  not_delivered: {
    label: "Not delivered",
    tone: "neutral",
    detail: "A delivery was recorded, but no files were exported yet.",
  },
};

/** Honest wording for a delivery row: exported is never called deployed. */
export const presentDeliveryStatus = (status: string): DeliveryPresentation =>
  PRESENTATIONS[status] ?? {
    label: status.replace(/_/g, " "),
    tone: "neutral",
    detail: "This delivery state is not one the library knows how to describe.",
  };

/** The status-badge modifier that matches a delivery tone. */
export const deliveryBadgeClass = (tone: DeliveryTone): string =>
  ({ good: "ready", warning: "warning", bad: "failed", neutral: "pending" })[tone];

const formatDestination = (delivery: Pick<AssetDeliveryInfo, "projectRoot" | "destinationFolder">): string => {
  const root = delivery.projectRoot.trim().replace(/[\\/]+$/, "");
  const folder = delivery.destinationFolder.trim().replace(/^[\\/]+/, "");
  return folder ? `${root}/${folder}` : root;
};

/** Where the files of one delivery went, target engine first. */
export const describeDeliveryDestination = (
  delivery: Pick<AssetDeliveryInfo, "target" | "projectRoot" | "destinationFolder"> & {
    targetFormat?: string | null;
  },
): string => {
  const destination = `${delivery.target}: ${formatDestination(delivery)}`;
  return delivery.targetFormat
    ? `${destination} · ${delivery.targetFormat.toUpperCase()}`
    : destination;
};

/** The latest delivery of an asset, in one line for the detail summary. */
export const summarizeLatestDelivery = (
  asset: Pick<AssetInfo, "unityDeliveryStatus" | "unityProjectRoot">,
): string | null => {
  if (!asset.unityDeliveryStatus) return null;
  const presentation = presentDeliveryStatus(asset.unityDeliveryStatus);
  return asset.unityProjectRoot
    ? `${presentation.label} · ${asset.unityProjectRoot}`
    : presentation.label;
};
