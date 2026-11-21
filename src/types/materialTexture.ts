export type MaterialStyle =
  | "realistic"
  | "stylized"
  | "hand_painted"
  | "low_poly"
  | "cartoon"
  | "anime"
  | "pbr"
  | "custom";

export type MaterialQuality = "draft" | "standard" | "high";

export type MaterialMapType =
  | "base_color"
  | "roughness"
  | "metallic"
  | "normal"
  | "ambient_occlusion"
  | "height";

export interface UvInspection {
  meshCount: number;
  primitiveCount: number;
  primitivesWithUv: number;
  primitivesWithoutUv: number;
  hasUsableUvs: boolean;
  requiresUnwrap: boolean;
  existingMaterials: number;
  existingTextures: number;
  uvOverlapChecked: boolean;
  notes: string[];
}

export interface MaterialSourceInspection {
  assetId: string;
  filename: string;
  mediaKind: string;
  fileSize: number;
  uv: UvInspection;
}

export interface MaterialTextureRequest {
  schemaVersion: 1;
  sourceAssetId: string;
  textureAssetId?: string | null;
  prompt: string;
  style: MaterialStyle;
  resolution: number;
  quality: MaterialQuality;
  maps: MaterialMapType[];
}

export interface CreateMaterialTextureJobInput {
  request: MaterialTextureRequest;
}

export interface CreateMaterialTextureJobResult {
  job: { jobId: string; jobType: string; status: string; progress: number };
  uv: UvInspection;
}

export interface TextureProviderDecision {
  selectedProviderId: string | null;
  selectedKind: "uv_aware_texture" | "image_generation" | null;
  blockedReason: string | null;
}

export interface ProviderOptionReport {
  providerId: string;
  capability: string;
  uvAware: boolean;
  available: boolean;
  note: string;
}

export interface MaterialCapabilityReport {
  options: ProviderOptionReport[];
  decision: TextureProviderDecision;
  supportedResolutions: number[];
  supportedMaps: string[];
  meshFfiNote: string;
}

export interface MaterialTextureResult {
  jobId: string;
  status: string;
  processingStage: string | null;
  sourceAssetId: string;
  textureAssetId: string | null;
  outputAssetId: string | null;
  mode: string;
  prompt: string | null;
  style: string;
  resolution: number;
  quality: string;
  appliedMaps: string[];
  missingMaps: string[];
  uv: UvInspection | null;
  uvMethod: string | null;
  outputGlbPath: string | null;
  blenderLogPath: string | null;
  reportPath: string | null;
  errorCode: string | null;
  errorMessage: string | null;
  createdAtMs: number;
  completedAtMs: number | null;
}

export interface MaterialTextureJobSummary {
  jobId: string;
  status: string;
  sourceAssetId: string;
  outputAssetId: string | null;
  style: string;
  resolution: number;
  createdAtMs: number;
}
