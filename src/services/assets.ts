import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type { AssetInfo, DuplicateAssetResult } from "../types/core";

export const importAsset = (path: string): Promise<AssetInfo> =>
  invoke<AssetInfo>("import_asset", { path });

export const pickAssetFile = async (): Promise<string | null> => {
  const result = await open({
    multiple: false,
    filters: [{ name: "Images and 3D Models", extensions: ["png", "jpg", "jpeg", "glb", "gltf"] }],
  });
  return result || null;
};

export const listAssets = (): Promise<AssetInfo[]> =>
  invoke<AssetInfo[]>("list_assets");

export const searchAssets = (query: string): Promise<AssetInfo[]> =>
  invoke<AssetInfo[]>("search_assets", { query });

export interface AssetExistence {
  /** Ids the open project still has. */
  existing: string[];
  /** Ids that are gone — deleted since the card was written, or never here. */
  missing: string[];
}

/** Which of these asset ids still exist in the open project. Chat history keeps
 *  its cards long after an asset can be deleted, so the restore path asks this
 *  to stop offering actions (Approve / Make 3D / Send to Unity) on a dead
 *  reference. Throws `"no project open"` when none is open. */
export const splitExistingAssets = (assetIds: string[]): Promise<AssetExistence> =>
  invoke<AssetExistence>("assets_existing", { assetIds });

export interface DeleteAssetResult {
  assetId: string;
  deletedRows: {
    assets: number;
    approvals: number;
    provenance: number;
    processingJobs: number;
    unityDeliveries: number;
  };
  deletedFiles: string[];
  skippedFiles: string[];
}

/** Permanently deletes an asset: DB rows, master file, preview and job
 *  directories only it used. Rejected for assets already delivered to Unity. */
export const deleteAsset = (assetId: string): Promise<DeleteAssetResult> =>
  invoke<DeleteAssetResult>("delete_asset", { assetId });

export interface FailedAssetDelete {
  assetId: string;
  error: string;
}

export interface DeleteAssetsResult {
  requested: number;
  deleted: DeleteAssetResult[];
  failed: FailedAssetDelete[];
}

/** Bulk delete: each asset is attempted independently; Unity-delivered and
 *  missing assets come back in `failed` with their reason. */
export const deleteAssets = (assetIds: string[]): Promise<DeleteAssetsResult> =>
  invoke<DeleteAssetsResult>("delete_assets", { assetIds });

export const isDuplicateError = (error: unknown): boolean => {
  if (typeof error === "string") {
    return error.includes("duplicate asset detected");
  }
  if (error && typeof error === "object" && "message" in error) {
    return String((error as { message: unknown }).message).includes("duplicate asset detected");
  }
  return false;
};

export type AssetTab = "all" | "image" | "video" | "model3d";

export interface AssetTabDef {
  id: AssetTab;
  label: string;
}

/** Asset Library tabs: one per media kind plus an "All" overview. */
export const ASSET_TABS: AssetTabDef[] = [
  { id: "all", label: "All" },
  { id: "image", label: "Images" },
  { id: "video", label: "Videos" },
  { id: "model3d", label: "3D Assets" },
];

/** Assets shown under a tab: the tab's media kind, or everything for "all". */
export const assetsForTab = (assets: AssetInfo[], tab: AssetTab): AssetInfo[] =>
  tab === "all" ? assets : assets.filter((asset) => asset.mediaKind === tab);

/** Per-tab counts for the tab-bar badges. */
export const assetTabCounts = (assets: AssetInfo[]): Record<AssetTab, number> => ({
  all: assets.length,
  image: assets.filter((asset) => asset.mediaKind === "image").length,
  video: assets.filter((asset) => asset.mediaKind === "video").length,
  model3d: assets.filter((asset) => asset.mediaKind === "model3d").length,
});

export const formatFileSize = (bytes: number): string => {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
};

export const formatTimestamp = (ms: number): string => {
  const date = new Date(ms);
  return date.toLocaleString();
};

export const getAssetPreview = (assetId: string): Promise<string> =>
  invoke<string>("get_asset_preview", { assetId });

/** A small cached PNG for one image asset, as a data URL. The backend keeps it
 *  at `assets/thumbnails/<asset_id>.png` and only re-renders it when the master
 *  is newer, so a row never decodes the full-resolution file. */
export const getAssetThumbnail = (assetId: string): Promise<string> =>
  invoke<string>("get_asset_thumbnail", { assetId });

/** One recorded delivery of an asset to a game engine project. */
export interface AssetDeliveryInfo {
  deliveryId: string;
  /** Which engine adapter wrote this delivery: unity, unreal, godot, blender, generic. */
  engine: string;
  /** Registered target name, or the engine label when no target is registered. */
  target: string;
  projectRoot: string;
  destinationFolder: string;
  targetFormat: string | null;
  revision: number;
  status: string;
  importedAssetPath: string | null;
  prefabPath: string | null;
  verificationNote: string | null;
  errorMessage: string | null;
  updatedAtMs: number;
}

/** Delivery history for one asset, newest revision first. Read-only: a row that
 *  only exported its files keeps saying so. */
export const listAssetDeliveries = (assetId: string): Promise<AssetDeliveryInfo[]> =>
  invoke<AssetDeliveryInfo[]>("list_asset_deliveries", { assetId });
