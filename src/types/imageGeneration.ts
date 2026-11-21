import type { JobInfo } from "./jobs";
import type { ProviderFit } from "./providers";

export interface ImageProviderConfig {
  schemaVersion: 1;
  enabled: boolean;
  providerId: "local.a1111";
  baseUrl: string;
  timeoutSeconds: number;
  /** AI Studio key for the cloud Gemini (Nano Banana) image provider. The
   * backend mirrors the chat's Gemini key here; its presence is what lets the
   * cloud provider appear in the picker and route a cloud job. */
  geminiApiKey?: string;
  /** Image model id for the cloud provider (e.g. "gemini-nano-banana-2.1"). */
  geminiModel?: string;
  /** Default local A1111 checkpoint for NEW jobs (an installed model file such
   * as "v1-5-pruned-emaonly.safetensors"). Empty keeps A1111's loaded one.
   * Validated against the engine's model list at job creation; an unavailable
   * name is an error, never a silent substitute. Once a job exists, its own
   * pinned checkpoint is authoritative and this setting cannot redirect it. */
  localCheckpoint?: string;
}

/** A checkpoint the local A1111 can load (from its live model list). */
export interface ImageCheckpointInfo {
  /** A1111 checkpoint filename — what a quick switch pins as localCheckpoint. */
  name: string;
  /** Few-step distilled family (Lightning/Turbo/Hyper/LCM). */
  fewStep: boolean;
  /** SD1.x family — request size is capped at 512px by the backend. */
  sd1Family: boolean;
  /** Known commercial-use licensing (SDXL base 1.0: CreativeML OpenRAIL++-M). */
  commercialSafe: boolean;
  license: string;
}

export interface ImageGenerationRequest {
  schemaVersion: 1;
  prompt: string;
  negativePrompt: string | null;
  width: number;
  height: number;
  seed: number | null;
  steps: number;
  guidance: number;
  outputCount: number;
  /** Explicit model selection for this job. Omitted = provider default. */
  checkpoint?: string;
  /** `conceptArt` (default; whole frame, no 3D contract) or `threeDSource`
   * (isolated-subject composition gate applies). */
  intent?: "conceptArt" | "threeDSource";
}

export interface CreateImageGenerationJobInput {
  request: ImageGenerationRequest;
  providerId?: string;
}

export interface CreateImageGenerationJobResult {
  job: JobInfo;
  compatibility: ProviderFit;
}

export interface ImageGenerationResult {
  jobId: string;
  status: JobInfo["status"];
  assetIds: string[];
  /** Best-of-N: the variant that passes the composition gate (surfaced first).
   * Null when no variant passed — the user picks manually. */
  selectedAssetId: string | null;
  /** Non-fatal findings about the accepted image (e.g. a 3D-source composition
   * check). Shown to the user; never a hidden retry. */
  warnings?: string[];
  /** Verified model/generation provenance of the surfaced asset. */
  modelMetadata?: ImageModelMetadata | null;
}

export interface ImageModelMetadata {
  schemaVersion: number;
  providerId: string;
  providerType?: "local" | "remote";
  requestedModel: string | null;
  providerReportedModel: string | null;
  effectiveModel: string | null;
  modelVerified: boolean;
  intent?: "conceptArt" | "threeDSource";
  attemptNumber?: number;
  maxAttempts?: number;
}
