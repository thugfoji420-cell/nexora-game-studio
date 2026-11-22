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
  /** Present for an image-library job. Absent means the prompt is sent to the
   * configured texture provider. */
  textureAssetId?: string | null;
  prompt: string;
  style: MaterialStyle;
  resolution: number;
  quality: MaterialQuality;
  maps: MaterialMapType[];
}

export interface GeometryCheck {
  sourceMeshes: number;
  outputMeshes: number;
  sourcePrimitives: number;
  outputPrimitives: number;
  sourceVertices: number;
  outputVertices: number;
  sourceTriangles: number;
  outputTriangles: number;
  positionsCompared: boolean;
  maxPositionDelta: number | null;
  positionsReordered: boolean;
  tolerance: number;
  detail: string;
}

/** The implemented AI texture provider and where it actually stands. */
export interface TextureProviderStatus {
  providerId: string;
  displayName: string;
  model: string;
  adapterVersion: string;
  credentialEnv: string;
  credentialConfigured: boolean;
  status: "requires_configuration" | "configured_not_live_verified";
  statusLabel: string;
  taskTextureResolution: number;
  supportedMaps: string[];
  unsupportedMaps: string[];
  acceptedFormats: string[];
  maxModelBytes: number;
  creditsPerRetexture: number;
  endpoint: string;
  documentation: string;
  note: string;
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
  configured: boolean;
  note: string;
}

export interface MaterialCapabilityReport {
  options: ProviderOptionReport[];
  decision: TextureProviderDecision;
  supportedResolutions: number[];
  supportedMaps: string[];
  aiMaps: string[];
  textureProvider: TextureProviderStatus;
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
  generatedMaps: string[];
  providerId: string | null;
  providerModel: string | null;
  providerTaskId: string | null;
  /** How this output was produced, from the job's recorded provider. */
  providerCategory: "local" | "paid_cloud" | "unknown";
  providerIsPaid: boolean;
  /** True when the job owns a remote task that never produced an asset, so
   * reattaching to it is the right action. */
  recoveryAvailable: boolean;
  /** Provider files already staged on disk (GLB and maps). */
  stagedFiles: string[];
  providerResolution: number | null;
  deliveredResolution: number | null;
  consumedCredits: number | null;
  /** Paid-task lifecycle recorded by the provider path, or null for a
   * library-image job. `unknown` means a create request was sent and never
   * acknowledged, so Meshy may already have charged for it. */
  submissionState: "requested" | "accepted" | "unknown" | "rejected" | null;
  submissionAtMs: number | null;
  remoteState: string | null;
  /** `local_only` means the job stopped before Meshy was ever asked. */
  cancelState: "local_only" | "confirmed" | "refused" | "not_reached" | null;
  recoveryState:
    | "submission_unknown"
    | "not_submitted"
    | "remote_running"
    | "remote_unavailable"
    | "recovered"
    | "failed"
    | null;
  geometryCheck: GeometryCheck | null;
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
  /** Persisted remote task, when the job owns one. */
  providerTaskId: string | null;
  processingStage: string | null;
  /** True when reattaching to that task is possible and no asset exists yet. */
  recoveryAvailable: boolean;
}
