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

/**
 * One engine delivery that actually happened. History, not eligibility: the row
 * survives the retirement of the grant that authorized it, and it never makes
 * an asset deployable again.
 */
export interface AssetDeliverySummary {
  status: string;
  revision: number;
  createdAtMs: number;
  completedAtMs: number | null;
  unityProjectRoot: string;
  destinationFolder: string;
  importedAssetPath: string | null;
}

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
  /** Why the authorization is (in)valid — the backend's own classification. */
  consentState: "active" | "expired" | "revoked" | "missing" | "not_applicable";
  consentExpiresAtMs: number | null;
  consentRetiredAtMs: number | null;
  /** `flow_completed` | `flow_failed` | `user_revoked` (null when unrecorded). */
  consentRetiredReason: string | null;
  /** The only action the backend would accept next, or `none`. */
  nextAction: "approve_again" | "none";
  delivery: AssetDeliverySummary | null;
}

export const getAssetApprovalState = (
  assetId: string,
): Promise<AssetApprovalState | null> =>
  invoke<AssetApprovalState | null>("get_asset_approval_state", { assetId });

/** The last millisecond this UI will print as a date: 9999-12-31T23:59:59.999Z.
 *  The consent contract (migration 042) ends at the same instant, so anything
 *  larger is corrupt data rather than a date — and `new Date(1e18).toISOString()`
 *  throws a RangeError, which used to break that asset's whole lifecycle card. */
const MAX_RENDERABLE_MS = 253402300799999;

/** A deterministic UTC label for a stored millisecond timestamp, or `null` when
 *  the value is not one this UI can honestly print. Callers say something true
 *  instead; no malformed database value or IPC payload is ever formatted as a
 *  date, whatever shape it arrives in. */
const lifecycleWhen = (ms: unknown): string | null => {
  if (typeof ms !== "number" || !Number.isInteger(ms)) return null;
  if (ms < 0 || ms > MAX_RENDERABLE_MS) return null;
  const at = new Date(ms);
  if (Number.isNaN(at.getTime())) return null;
  return `${at.toISOString().slice(0, 16).replace("T", " ")} UTC`;
};

const deliveryStatusLabel = (status: string): string => {
  switch (status) {
    case "delivered":
      return "imported into Unity";
    case "ready_for_import":
      return "files staged, waiting for Unity to import";
    case "needs_review":
      return "staged, needs review";
    case "failed":
      return "delivery failed";
    case "preparing":
      return "being prepared";
    case "importing":
      return "importing";
    default:
      return status.replace(/_/g, " ");
  }
};

/**
 * Pure: one truthful account of an asset's authorization *and* its delivery
 * history.
 *
 * It never presents a retired authorization as current, never implies the asset
 * failed or vanished, and never hides a delivery that actually happened. The
 * head-line names which lifecycle event ended the authorization, because
 * "revoked", "expired" and "the run finished" are different stories.
 */
export const describeApprovalLifecycle = (
  state: AssetApprovalState,
): { tone: "ok" | "warning" | "muted"; headline: string; text: string } => {
  const deliveredAt = state.delivery
    ? lifecycleWhen(state.delivery.completedAtMs) ?? lifecycleWhen(state.delivery.createdAtMs)
    : null;
  const delivered = state.delivery
    ? `Delivery on record: ${deliveryStatusLabel(state.delivery.status)} on ${
        deliveredAt ?? "an unrecorded time"
      } (revision ${state.delivery.revision}).`
    : "No engine delivery has been recorded for this asset.";
  const join = (...parts: string[]) => parts.filter((part) => part.length > 0).join(" ");

  switch (state.state) {
    case "approved":
      return { tone: "ok", headline: "Authorized", text: join("This approval is current.", delivered) };
    case "invalid_consent": {
      // The expiry is only named when it is a timestamp that can be shown; a
      // malformed one reads as "expired" rather than inventing a date.
      const expiredOn = lifecycleWhen(state.consentExpiresAtMs);
      const why =
        state.consentState === "expired"
          ? `expired${expiredOn ? ` on ${expiredOn}` : ""}`
          : state.consentState === "revoked" && state.consentRetiredReason === "flow_completed"
            ? "was retired when the autonomous run finished"
            : state.consentState === "revoked" && state.consentRetiredReason === "flow_failed"
              ? "was retired because the autonomous run stopped"
              : state.consentState === "revoked"
                ? "was revoked"
                : state.consentState === "missing"
                  ? "is missing"
                  : "is no longer live";
      return {
        tone: "warning",
        headline: `Not currently authorized — the autonomy consent ${why}`,
        text: join(state.reason, delivered),
      };
    }
    case "legacy_requires_reapproval":
      return {
        tone: "warning",
        headline: "Not currently authorized — this approval predates provenance",
        text: join(state.reason, delivered),
      };
    case "revoked":
      return {
        tone: "warning",
        headline: "Not currently authorized — the approval was revoked",
        text: join(state.reason, delivered),
      };
    case "rejected":
      return { tone: "muted", headline: "Rejected", text: join(state.reason, delivered) };
    default:
      return { tone: "muted", headline: "No approval decision yet", text: join(state.reason, delivered) };
  }
};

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
