import { invoke } from "@tauri-apps/api/core";

import type { Capability } from "../types/providers";

/**
 * Phase 2A.10 model discovery & compatibility registry (Rust `model_registry`).
 *
 * The backend owns identity, discovery and every compatibility claim. This
 * module mirrors its contract and turns it into labels; it never invents a
 * model, a requirement or a capability.
 *
 * `loadModelRegistry(false)` never touches the network — it returns the cached
 * inventory or a configuration-only view. Only `loadModelRegistry(true)` asks
 * the installed engines for their metadata (bounded, read-only, cached).
 */
export type ModelKind =
  | "checkpoint"
  | "video_model"
  | "three_d_model"
  | "mesh_tool"
  | "chat_model";

export type ModelPlatform = "local" | "cloud";

export type CompatibilityEvidence =
  | "verified"
  | "provider_verified"
  | "configuration_verified"
  | "workflow_verified"
  | "discovered"
  | "estimated"
  | "unknown"
  | "unsupported";

export type ResourceConfidence = "reported" | "estimated" | "unknown";

export type DiscoveryState =
  | "not_discovered"
  | "discovering"
  | "completed"
  | "partial"
  | "failed"
  | "unavailable"
  | "cached";

export interface ModelResourceProfile {
  sizeMib: number | null;
  parameters: string | null;
  quantization: string | null;
  precision: string | null;
  minVramMib: number | null;
  recommendedVramMib: number | null;
  confidence: ResourceConfidence;
  evidence: string;
}

export interface ModelCompatibility {
  capability: Capability;
  evidence: CompatibilityEvidence;
  detail: string;
}

export interface ModelDiscovery {
  source: string;
  state: DiscoveryState;
  lastDiscoveredMs: number | null;
  detail: string | null;
}

export interface ModelRecord {
  /** `<provider-id>:<lowercased canonical id>` — provider-scoped, stable. */
  id: string;
  providerId: string;
  canonicalId: string;
  displayName: string;
  family: string | null;
  kind: ModelKind;
  platform: ModelPlatform;
  /** true listed as installed, false known absent, null not inspectable. */
  installed: boolean | null;
  configured: boolean;
  discoverable: boolean;
  available: boolean | null;
  compatibility: ModelCompatibility[];
  resource: ModelResourceProfile;
  requirements: string[];
  discovery: ModelDiscovery;
}

export interface ProviderModelInventory {
  providerId: string;
  displayName: string;
  platform: ModelPlatform;
  state: DiscoveryState;
  source: string;
  detail: string | null;
  lastDiscoveredMs: number | null;
  error: string | null;
  models: ModelRecord[];
}

export interface ModelRegistryView {
  schemaVersion: number;
  generatedAtMs: number;
  fromCache: boolean;
  providers: ProviderModelInventory[];
}

export interface ModelTaskFit {
  modelId: string;
  providerId: string;
  displayName: string;
  installed: boolean | null;
  evidence: CompatibilityEvidence;
  detail: string;
}

export const loadModelRegistry = (refresh = false): Promise<ModelRegistryView> =>
  invoke<ModelRegistryView>("get_model_registry", { refresh });

/** Typed query for later routing phases: models that can perform a task. */
export const loadModelsForCapability = (
  capability: Capability,
  refresh = false,
): Promise<ModelTaskFit[]> =>
  invoke<ModelTaskFit[]>("list_models_for_capability", { capability, refresh });

export const MODEL_KIND_LABELS: Record<ModelKind, string> = {
  checkpoint: "Checkpoint",
  video_model: "Video model",
  three_d_model: "3D model",
  mesh_tool: "Mesh tool",
  chat_model: "Chat model",
};

export const modelKindLabel = (kind: ModelKind): string =>
  MODEL_KIND_LABELS[kind] ?? kind;

export const DISCOVERY_STATE_LABELS: Record<DiscoveryState, string> = {
  not_discovered: "Not scanned",
  discovering: "Scanning…",
  completed: "Discovered",
  partial: "Partial",
  failed: "Scan failed",
  unavailable: "Unavailable",
  cached: "From cache",
};

export const discoveryStateLabel = (state: DiscoveryState): string =>
  DISCOVERY_STATE_LABELS[state] ?? state;

export type RegistryTone = "good" | "warning" | "bad" | "muted";

export const discoveryTone = (state: DiscoveryState): RegistryTone => {
  switch (state) {
    case "completed":
    case "cached":
      return "good";
    case "partial":
    case "discovering":
      return "warning";
    case "failed":
    case "unavailable":
      return "bad";
    default:
      return "muted";
  }
};

export const EVIDENCE_LABELS: Record<CompatibilityEvidence, string> = {
  verified: "Job-verified",
  provider_verified: "Provider list",
  configuration_verified: "Configured",
  workflow_verified: "Workflow",
  discovered: "Discovered",
  estimated: "Estimated",
  unknown: "Unknown",
  unsupported: "Not supported",
};

export const evidenceLabel = (evidence: CompatibilityEvidence): string =>
  EVIDENCE_LABELS[evidence] ?? evidence;

/** Strong claims are green; estimates are amber; unknown/unsupported are muted. */
export const evidenceTone = (evidence: CompatibilityEvidence): RegistryTone => {
  switch (evidence) {
    case "verified":
    case "provider_verified":
    case "workflow_verified":
    case "discovered":
      return "good";
    case "configuration_verified":
    case "estimated":
      return "warning";
    default:
      return "muted";
  }
};

const formatMib = (value: number): string =>
  value >= 1024 ? `${(value / 1024).toFixed(value % 1024 === 0 ? 0 : 1)} GB` : `${value} MB`;

/**
 * Resource facts as the provider reported them. When nothing is known the list
 * says so instead of showing a plausible-looking number.
 */
export const resourceSummary = (profile: ModelResourceProfile): string[] => {
  const facts: string[] = [];
  if (profile.sizeMib !== null && Number.isFinite(profile.sizeMib) && profile.sizeMib > 0) {
    facts.push(formatMib(profile.sizeMib));
  }
  if (profile.parameters) facts.push(profile.parameters);
  if (profile.quantization) facts.push(profile.quantization);
  if (profile.precision) facts.push(profile.precision);
  if (profile.minVramMib !== null && profile.minVramMib > 0) {
    facts.push(`${formatMib(profile.minVramMib)} VRAM min`);
  }
  if (profile.recommendedVramMib !== null && profile.recommendedVramMib > 0) {
    facts.push(`${formatMib(profile.recommendedVramMib)} VRAM recommended`);
  }
  return facts.length > 0 ? facts : ["Unknown — the provider reports no sizes"];
};

/**
 * Claims strong enough to say "this model can do the task". An estimate is
 * shown nowhere as support: the backend's task query drops it too.
 */
export const supportedClaims = (model: ModelRecord): ModelCompatibility[] =>
  model.compatibility.filter(
    (claim) =>
      claim.evidence !== "unknown" &&
      claim.evidence !== "unsupported" &&
      claim.evidence !== "estimated",
  );

/** Claims that explicitly say the model cannot do a task. */
export const blockedClaims = (model: ModelRecord): ModelCompatibility[] =>
  model.compatibility.filter((claim) => claim.evidence === "unsupported");

/** Installation is tri-state, so "unknown" is never rendered as "not installed". */
export const installedLabel = (installed: boolean | null): string => {
  if (installed === true) return "installed";
  if (installed === false) return "not installed";
  return "installation unknown";
};

export const providerModelSummary = (
  provider: ProviderModelInventory,
): { total: number; supported: number; unknown: number } => ({
  total: provider.models.length,
  supported: provider.models.filter((model) => supportedClaims(model).length > 0).length,
  unknown: provider.models.filter((model) => supportedClaims(model).length === 0).length,
});

export const formatScanTime = (timestampMs: number): string => {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "never";
  return new Date(timestampMs).toLocaleString();
};

export const presentModelRegistryError = (error: unknown): string => {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "The model registry could not be loaded.";
};
