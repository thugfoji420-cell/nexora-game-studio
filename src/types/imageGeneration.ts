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
  /** Local A1111 checkpoint to select per request (an A1111 model name such
   * as "sd_xl_base_1.0.safetensors" or "Juggernaut-XI-byRunDiffusion-Lightning").
   * Empty keeps A1111's loaded one. When the named checkpoint fails for a
   * model-attributable reason, the request retries once on the commercial-safe
   * SDXL base 1.0 fallback. */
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
}
