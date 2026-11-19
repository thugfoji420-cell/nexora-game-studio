/** Phase 2A.13 — Smart Brain routing payloads (decision only, nothing runs). */

export type RoutingTaskCategory =
  | "chat"
  | "coding"
  | "text_to_image"
  | "image_to_image"
  | "text_to_video"
  | "image_to_video"
  | "text_to_3d"
  | "image_to_3d"
  | "mesh_processing"
  | "prompt_generation";

export type RoutingOutcome =
  | "recommended"
  | "multiple_suitable_candidates"
  | "needs_user_choice"
  | "needs_more_information"
  | "needs_review"
  | "no_compatible_provider"
  | "resource_blocked"
  | "unsupported_task";

export type RoutingConfidence = "high" | "medium" | "low" | "unknown";

export type ClassificationConfidence = "explicit" | "inferred" | "ambiguous" | "missing";

export type CandidateEligibility = "eligible" | "blocked";

export interface RouteClassification {
  category: RoutingTaskCategory | null;
  supported: boolean;
  confidence: ClassificationConfidence;
  evidence: string[];
  alternatives: RoutingTaskCategory[];
  missingInformation: string[];
  needsClarification: boolean;
}

export interface CandidateScore {
  compatibility: number;
  availability: number;
  admission: number;
  preference: number;
  total: number;
}

export interface CandidateBlocker {
  kind: string;
  detail: string;
}

export interface RouteCandidate {
  providerId: string;
  providerLabel: string;
  modelId: string | null;
  registryId: string | null;
  capability: string | null;
  capabilityStatus: string | null;
  eligibility: CandidateEligibility;
  admission: string | null;
  availability: string | null;
  remote: boolean;
  score: CandidateScore | null;
  confidence: RoutingConfidence;
  rank: number | null;
  advantages: string[];
  limitations: string[];
  missingEvidence: string[];
  blockers: CandidateBlocker[];
}

export interface RouteRequirements {
  quality?: "higher" | "balanced" | "lower";
  speed?: "higher" | "balanced" | "lower";
  cost?: "higher" | "balanced" | "lower";
  privacy?: "local_only" | "cloud_allowed";
  allowCloud?: boolean;
  requiredModelFeatures?: string[];
  preferredProvider?: string;
  preferredModel?: string;
}

export interface RouteEvidenceFreshness {
  snapshotAgeMs: number;
  snapshotStale: boolean;
  snapshotAvailable: boolean;
  modelsDiscovered: boolean;
  decidedAtMs: number;
}

export interface RouteRecommendation {
  schemaVersion: number;
  classification: RouteClassification;
  requirements: RouteRequirements;
  outcome: RoutingOutcome;
  recommended: RouteCandidate | null;
  alternatives: RouteCandidate[];
  blocked: RouteCandidate[];
  reasons: string[];
  tradeOffs: string[];
  unknowns: string[];
  confidence: RoutingConfidence;
  evidence: RouteEvidenceFreshness;
  advisory: string;
}

export interface RouteIntent {
  category?: RoutingTaskCategory;
  description?: string;
  inputHasImage?: boolean;
  inputHasVideo?: boolean;
}
