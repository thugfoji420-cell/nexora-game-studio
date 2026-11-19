import { invoke } from "@tauri-apps/api/core";

import type { Capability } from "../types/providers";

/**
 * Phase 2A.9 capability registry (Rust `capability_registry`).
 *
 * The backend owns every claim: which provider implements which capability,
 * the evidence behind it, which requirements are satisfied, and whether a
 * provider is eligible right now. The UI only renders that answer — it never
 * keeps its own capability list.
 */
export type CapabilityStatus =
  | "verified"
  | "discovered"
  | "configuration_dependent"
  | "unavailable"
  | "unsupported"
  | "unknown";

export type EvidenceSource =
  | "successful_job"
  | "installed_engine"
  | "executable"
  | "bundled_script"
  | "configuration"
  | "workflow_definition"
  | "integration_implementation"
  | "provider_metadata"
  | "none";

export type CapabilityRequirement =
  | "engine_installed"
  | "checkpoint_pinned"
  | "video_workflow_models"
  | "blender_executable"
  | "mesh_script"
  | "texture_addon"
  | "api_credential";

export interface RequirementCheck {
  requirement: CapabilityRequirement;
  /** true = satisfied, false = known missing, null = not inspectable. */
  satisfied: boolean | null;
  required: boolean;
  detail: string;
}

export interface CapabilityEntry {
  capability: Capability;
  status: CapabilityStatus;
  evidence: EvidenceSource;
  detail: string;
  configurationDependent: boolean;
  requirements: RequirementCheck[];
}

export interface ProviderCapabilities {
  providerId: string;
  displayName: string;
  classification: "local" | "remote";
  executionMode: string;
  enabled: boolean;
  health: string;
  compatibility: string;
  resourceClass: "minimal" | "standard" | "heavy";
  /** Installed but idle: the next job that needs it starts it. */
  demandStart: boolean;
  capabilities: CapabilityEntry[];
}

export interface CapabilityRegistry {
  schemaVersion: number;
  providers: ProviderCapabilities[];
}

export type EligibilityState = "eligible" | "eligible_when_idle" | "blocked";

export type EligibilityBlockerKind =
  | "not_registered"
  | "disabled"
  | "unsupported"
  | "unavailable"
  | "unverified"
  | "requirement"
  | "resource"
  | "runtime_offline";

export interface EligibilityBlocker {
  kind: EligibilityBlockerKind;
  detail: string;
}

export interface CapabilityEligibility {
  providerId: string;
  displayName: string;
  capability: Capability;
  capabilityStatus: CapabilityStatus;
  state: EligibilityState;
  blockers: EligibilityBlocker[];
}

export const loadCapabilityRegistry = (): Promise<CapabilityRegistry> =>
  invoke<CapabilityRegistry>("get_capability_registry");

export const loadCapabilityEligibility = (
  capability: Capability,
): Promise<CapabilityEligibility[]> =>
  invoke<CapabilityEligibility[]>("get_capability_eligibility", { capability });

export const EVIDENCE_LABELS: Record<EvidenceSource, string> = {
  successful_job: "a finished job",
  installed_engine: "installed engine",
  executable: "executable found",
  bundled_script: "bundled script",
  configuration: "configuration",
  workflow_definition: "NEXORA workflow",
  integration_implementation: "implemented integration",
  provider_metadata: "provider manifest",
  none: "no evidence",
};

export const evidenceLabel = (source: EvidenceSource): string =>
  EVIDENCE_LABELS[source] ?? source;

export const CAPABILITY_STATUS_LABELS: Record<CapabilityStatus, string> = {
  verified: "Verified",
  discovered: "Supported",
  configuration_dependent: "Needs setup",
  unavailable: "Unavailable",
  unsupported: "Not implemented",
  unknown: "Unknown",
};

export const statusLabel = (status: CapabilityStatus): string =>
  CAPABILITY_STATUS_LABELS[status] ?? status;

export type CapabilityTone = "good" | "warning" | "bad" | "muted";

/** Verified is green, supported is neutral-good, setup/missing is amber/red. */
export const statusTone = (status: CapabilityStatus): CapabilityTone => {
  switch (status) {
    case "verified":
      return "good";
    case "discovered":
      return "good";
    case "configuration_dependent":
      return "warning";
    case "unavailable":
      return "bad";
    case "unsupported":
      return "muted";
    default:
      return "muted";
  }
};

/** Deferred is not a failure: an idle engine that a job starts is normal. */
export const eligibilityTone = (state: EligibilityState): CapabilityTone => {
  switch (state) {
    case "eligible":
      return "good";
    case "eligible_when_idle":
      return "muted";
    default:
      return "bad";
  }
};

/** Provider health in plain words, never the raw enum spelling. */
export const healthLabel = (health: string): string => {
  switch (health) {
    case "healthy":
      return "ready";
    case "degraded":
      return "degraded";
    case "misconfigured":
      return "needs setup";
    case "unavailable":
      return "not running";
    default:
      return "not configured";
  }
};

/** Required facts with their state, so a claim is never a bare badge. */
export const requirementSummary = (entry: CapabilityEntry): string[] =>
  entry.requirements
    .filter((check) => check.required)
    .map(
      (check) =>
        `${check.detail} ${check.satisfied === true ? "✓" : check.satisfied === false ? "✗" : "?"}`,
    );

export const eligibilityLabel = (state: EligibilityState): string => {
  switch (state) {
    case "eligible":
      return "Ready now";
    case "eligible_when_idle":
      return "Starts on demand";
    default:
      return "Not eligible";
  }
};

/** What this provider can actually do, for the section header. */
export const supportedCount = (provider: ProviderCapabilities): number =>
  provider.capabilities.filter(
    (entry) =>
      entry.status === "verified" ||
      entry.status === "discovered" ||
      entry.status === "configuration_dependent",
  ).length;

/** Distinct capabilities at least one provider claims support for. */
export const registryCapabilities = (registry: CapabilityRegistry): Capability[] => {
  const seen = new Set<Capability>();
  for (const provider of registry.providers) {
    for (const entry of provider.capabilities) {
      if (entry.status !== "unsupported" && entry.status !== "unavailable") {
        seen.add(entry.capability);
      }
    }
  }
  return [...seen].sort((left, right) => left.localeCompare(right));
};

export const presentCapabilityError = (error: unknown): string => {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "The capability registry could not be loaded.";
};
