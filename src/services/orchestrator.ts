import { invoke } from "@tauri-apps/api/core";

/**
 * The canonical orchestration contract.
 *
 * The backend decides what runs; this module only reads and requests. Nothing
 * here computes a provider, a dependency or a readiness state — duplicating
 * that in the UI is what Phase 2 removed.
 *
 * Task states mirror `orchestrator::TaskState`: a submitted job is `queued`,
 * never `completed`.
 */
export type TaskState =
  | "planned"
  | "queued"
  | "running"
  | "waiting_for_provider"
  | "waiting_for_approval"
  | "retrying"
  | "completed"
  | "failed"
  | "cancelled";

export type AgentRole =
  | "planning"
  | "research"
  | "image"
  | "model3d"
  | "mesh"
  | "material"
  | "video"
  | "code"
  | "quality"
  | "engine_delivery";

export type TaskCapability =
  | "planning"
  | "image"
  | "model3d"
  | "mesh"
  | "material"
  | "video"
  | "code"
  | "quality"
  | "delivery";

export type FailureKind =
  | "provider_unavailable"
  | "provider_misconfigured"
  | "resource_denied"
  | "invalid_input"
  | "validation_failed"
  | "permission_denied"
  | "timeout"
  | "recoverable"
  | "permanent"
  | "upstream_failed";

export interface ProviderReadiness {
  providerId: string;
  capability: string;
  state:
    | "offline"
    | "starting"
    | "ready"
    | "degraded"
    | "unavailable"
    | "misconfigured"
    | "resource_blocked"
    | "unknown";
  detail: string;
  probe: "tcp" | "api_options" | "credential" | "unprobed";
  checkedAtMs: number;
}

export interface RouteBinding {
  capability: TaskCapability;
  providerId: string | null;
  model: string | null;
  basis: "factory_method" | "model_plan" | "none";
  reason: string;
  alternatives: string[];
  decisionAuthority: string;
  readiness: ProviderReadiness | null;
}

export interface PlanTask {
  taskId: string;
  planId: string;
  position: number;
  agent: AgentRole;
  capability: TaskCapability;
  dependsOn: string[];
  providerId: string | null;
  model: string | null;
  state: TaskState;
  attempts: number;
  maxAttempts: number;
  inputRefs: string[];
  outputRefs: string[];
  jobId: string | null;
  jobType: string | null;
  errorKind: FailureKind | null;
  errorDetail: string | null;
  startedAtMs: number | null;
  finishedAtMs: number | null;
}

export interface ExecutionPlan {
  planId: string;
  projectId: string;
  goal: string;
  taskKind: TaskCapability;
  state: TaskState;
  route: RouteBinding;
  tasks: PlanTask[];
  createdAtMs: number;
  updatedAtMs: number;
}

export interface PlanSummary {
  planId: string;
  goal: string;
  taskKind: string;
  state: TaskState;
  providerId: string | null;
  basis: string;
  createdAtMs: number;
}

export type ValidationRule =
  | "approval_checkpoint"
  | "permission"
  | "resource_admission"
  | "input_integrity"
  | "preferred_model"
  | "style_preference"
  | "retry_budget";

export type BypassDecision =
  | { decision: "Allowed"; rule: string; reason: string; actor: string; authorizedAtMs: number }
  | { decision: "Denied"; code: string; detail: string };

/** Decompose a goal into a persisted plan. Executes nothing. */
export const orchestrateGoal = (
  goal: string,
  policy?: unknown,
): Promise<ExecutionPlan> =>
  invoke<ExecutionPlan>("orchestrate_goal", { goal, policy: policy ?? null });

export const getExecutionPlan = (planId: string): Promise<ExecutionPlan | null> =>
  invoke<ExecutionPlan | null>("get_execution_plan", { planId });

export const listExecutionPlans = (limit?: number): Promise<PlanSummary[]> =>
  invoke<PlanSummary[]>("list_execution_plans", { limit: limit ?? null });

/**
 * Bring the plan up to date from the real job records it references.
 *
 * Observation only: a task can become `completed` here because its job did,
 * never because the UI asked. Calling this repeatedly creates no jobs.
 */
export const syncExecutionPlan = (planId: string): Promise<ExecutionPlan> =>
  invoke<ExecutionPlan>("sync_execution_plan", { planId });

/** The hardened approval state, including why an old approval needs re-approval. */
export interface AssetApprovalState {
  assetId: string;
  stage: string;
  state:
    | "approved"
    | "pending"
    | "rejected"
    | "revoked"
    | "invalid_consent"
    | "legacy_requires_reapproval";
  reason: string;
}

export const getAssetApprovalState = (
  assetId: string,
): Promise<AssetApprovalState | null> =>
  invoke<AssetApprovalState | null>("get_asset_approval_state", { assetId });

/**
 * Ask whether an optional check may be skipped. Mandatory checks come back
 * `Denied`; the UI shows that detail and must not proceed as if it were allowed.
 */
export const authorizeValidationBypass = (
  rule: ValidationRule,
  reason: string,
  actor: string,
): Promise<BypassDecision> =>
  invoke<BypassDecision>("authorize_validation_bypass", { rule, reason, actor });
