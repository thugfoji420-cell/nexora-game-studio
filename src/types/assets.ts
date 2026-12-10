export interface Model3dMetadata {
  gltfVersion: string;
  vertexCount: number;
  triangleCount: number;
  meshCount: number;
  primitiveCount: number;
  materialCount: number;
  textureCount: number;
  animationCount: number;
  hasSkin: boolean;
  boundsMin: [number, number, number] | null;
  boundsMax: [number, number, number] | null;
}

export type AssetApprovalStateName =
  | "pending"
  | "approved"
  | "rejected"
  | "revoked"
  | "invalid_consent"
  | "legacy_requires_reapproval";

export interface AssetInfo {
  assetId: string;
  originalFilename: string;
  managedMasterPath: string;
  fileSize: number;
  checksum: string;
  imageWidth: number | null;
  imageHeight: number | null;
  imageFormat: string | null;
  hasAlpha: boolean;
  importedAtMs: number;
  status: string;
  mediaKind: "image" | "video" | "model3d";
  mediaContainer: string | null;
  mediaFormat: string | null;
  mediaWidth: number | null;
  mediaHeight: number | null;
  durationMs: number | null;
  fpsNumerator: number | null;
  fpsDenominator: number | null;
  validationLevel: string | null;
  codec: string | null;
  modelMetadataSchemaVersion: number | null;
  modelMetadata?: Model3dMetadata | null;
  processingStatus?: string | null;
  /**
   * The asset's *current* approval state, from the backend's lifecycle view:
   * `approved` means the backend would act on it. A retired or expired consent
   * reads as `invalid_consent`, never as a stale approval.
   */
  approvalStatus?: AssetApprovalStateName | null;
  /**
   * The decision recorded at the gate, independent of whether it still
   * authorizes anything. Kept apart so history is never hidden.
   */
  approvalDecision?: "pending" | "approved" | "rejected" | null;
  sourceType?: string | null;
  /** False when the managed master file is gone from disk. */
  managedMasterExists?: boolean;
  /** Set when this asset was derived from another one (optimized output). */
  parentAssetId?: string | null;
  parentFilename?: string | null;
  provenancePrompt?: string | null;
  providerId?: string | null;
  unityProjectRoot?: string | null;
  unityDeliveryStatus?: string | null;
}

export interface DuplicateAssetResult {
  assetId: string;
  originalFilename: string;
  checksum: string;
  message: string;
}

export type AssetStatus = "ready" | "staging" | "failed";

export interface PreviewInfo {
  assetId: string;
  previewPath: string;
  width: number;
  height: number;
  format: string;
}

export interface IntegrityResult {
  assetId: string;
  valid: boolean;
  expectedChecksum: string;
  actualChecksum: string;
  message: string;
}
