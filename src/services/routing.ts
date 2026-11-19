import { invoke } from "@tauri-apps/api/core";
import type {
  RouteCandidate,
  RouteIntent,
  RouteRecommendation,
  RouteRequirements,
  RoutingConfidence,
  RoutingOutcome,
  RoutingTaskCategory,
} from "../types/routing";

/**
 * Phase 2A.13 — ask for a routing recommendation.
 *
 * Decision only: the backend classifies the task, reads the existing
 * capability/model/availability/admission evidence and explains its ranking.
 * It never creates a job, starts an engine or spends credit, so this call is
 * safe to make freely. `refreshModels` runs the existing read-only model scan;
 * the default keeps everything on the in-memory cache.
 */
export const recommendRoute = (
  intent: RouteIntent,
  requirements: RouteRequirements = {},
  refreshModels = false,
): Promise<RouteRecommendation> =>
  invoke<RouteRecommendation>("recommend_task_route", { intent, requirements, refreshModels });

export const ROUTING_TASKS: { value: RoutingTaskCategory; label: string }[] = [
  { value: "text_to_image", label: "Text to image" },
  { value: "text_to_video", label: "Text to video" },
  { value: "image_to_video", label: "Image to video" },
  { value: "text_to_3d", label: "Text to 3D" },
  { value: "image_to_3d", label: "Image to 3D" },
  { value: "mesh_processing", label: "Mesh processing" },
  { value: "image_to_image", label: "Image to image (unsupported)" },
];

const outcomeLabels: Record<RoutingOutcome, string> = {
  recommended: "RECOMMENDED",
  multiple_suitable_candidates: "MULTIPLE SUITABLE",
  needs_user_choice: "NEEDS YOUR CHOICE",
  needs_more_information: "NEEDS MORE INFO",
  needs_review: "NEEDS REVIEW",
  no_compatible_provider: "NO COMPATIBLE PROVIDER",
  resource_blocked: "RESOURCE BLOCKED",
  unsupported_task: "UNSUPPORTED",
};

export const routingOutcomeLabel = (outcome: RoutingOutcome | string): string =>
  outcomeLabels[outcome as RoutingOutcome] ?? String(outcome).toUpperCase().replace(/_/g, " ");

/** A tone per outcome so "blocked" and "recommended" can never look alike. */
export const routingOutcomeTone = (outcome: RoutingOutcome | string): string => {
  switch (outcome) {
    case "recommended":
      return "recommended";
    case "multiple_suitable_candidates":
    case "needs_user_choice":
      return "choice";
    case "resource_blocked":
    case "no_compatible_provider":
      return "blocked";
    case "unsupported_task":
      return "unsupported";
    default:
      return "unknown";
  }
};

const confidenceLabels: Record<RoutingConfidence, string> = {
  high: "HIGH CONFIDENCE",
  medium: "MEDIUM CONFIDENCE",
  low: "LOW CONFIDENCE",
  unknown: "UNKNOWN CONFIDENCE",
};

export const routingConfidenceLabel = (confidence: RoutingConfidence | string): string =>
  confidenceLabels[confidence as RoutingConfidence] ?? "UNKNOWN CONFIDENCE";

export const taskCategoryLabel = (category: RoutingTaskCategory | null | undefined): string => {
  if (!category) return "Unclassified task";
  return (
    ROUTING_TASKS.find((task) => task.value === category)?.label ??
    category.replace(/_/g, " ").replace(/\b\w/g, (letter) => letter.toUpperCase())
  );
};

/**
 * A candidate's title. A model id is shown only when the registry genuinely
 * holds one; otherwise the provider is named and the model stays unknown.
 */
export const candidateTitle = (candidate: RouteCandidate): string =>
  candidate.modelId ?? `${candidate.providerLabel} (model unknown)`;

export const candidateStatusLabel = (candidate: RouteCandidate): string => {
  if (candidate.eligibility === "blocked") return "BLOCKED";
  if (candidate.rank === 1) return "RECOMMENDED";
  return candidate.rank ? `ALTERNATIVE #${candidate.rank}` : "ELIGIBLE";
};

/** Facts the backend recorded, verbatim — never re-worded into a claim. */
export const candidateReasonLines = (candidate: RouteCandidate): string[] => [
  ...candidate.advantages,
  ...candidate.limitations,
];

export const candidateMissingLines = (candidate: RouteCandidate): string[] =>
  candidate.missingEvidence;

export const candidateBlockerLines = (candidate: RouteCandidate): string[] =>
  candidate.blockers.map((blocker) => `${blocker.kind}: ${blocker.detail}`);

export const candidateScoreLine = (candidate: RouteCandidate): string | null => {
  if (!candidate.score) return null;
  const score = candidate.score;
  return `score ${score.total} (compat ${score.compatibility} · availability ${score.availability} · admission ${score.admission} · preference ${score.preference})`;
};

export const evidenceFreshnessLine = (recommendation: RouteRecommendation): string => {
  const evidence = recommendation.evidence;
  const snapshot = !evidence.snapshotAvailable
    ? "no machine measurement"
    : evidence.snapshotStale
      ? "stale snapshot"
      : `snapshot ${Math.max(0, Math.round(evidence.snapshotAgeMs / 1000))}s old`;
  const models = evidence.modelsDiscovered ? "models discovered" : "models not discovered";
  return `${snapshot} · ${models}`;
};

export const presentRoutingError = (error: unknown): string =>
  typeof error === "string" ? error : error instanceof Error ? error.message : "Routing failed";
