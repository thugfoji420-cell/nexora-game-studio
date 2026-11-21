import { invoke } from "@tauri-apps/api/core";
import type {
  AdmissionConfidence,
  AdmissionState,
  CreateDiagnosticJobInput,
  DeleteJobReport,
  JobDetails,
  JobInfo,
  JobResourceAdmission,
  JobRoutingDecision,
  JobStatus,
} from "../types/core";

export const createDiagnosticJob = (input: CreateDiagnosticJobInput): Promise<JobInfo> =>
  invoke<JobInfo>("create_diagnostic_job", { input });

export const listJobs = (): Promise<JobInfo[]> =>
  invoke<JobInfo[]>("list_jobs");

export const getJobDetails = (jobId: string): Promise<JobDetails> =>
  invoke<JobDetails>("get_job_details", { jobId });

export const requestJobCancellation = (jobId: string): Promise<JobInfo> =>
  invoke<JobInfo>("request_job_cancellation", { jobId });

export const retryJob = (jobId: string): Promise<JobInfo> =>
  invoke<JobInfo>("retry_job", { jobId });

export const deleteJob = (jobId: string): Promise<DeleteJobReport> =>
  invoke<DeleteJobReport>("delete_job", { jobId });

const statusLabels: Record<JobStatus, string> = {
  queued: "Queued",
  running: "Running",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
};

export const renderJobStatus = (status: JobStatus): string => statusLabels[status];

export const formatJobProgress = (progress: number): string => {
  const bounded = Number.isFinite(progress) ? Math.min(100, Math.max(0, progress)) : 0;
  return `${Math.round(bounded)}%`;
};

/** The fields a queued job's wait is read from: a row, or a card standing in
 *  for one before its job details load. */
export type JobWaitState = {
  status?: string | null;
  notBeforeMs?: number | null;
  errorCode?: string | null;
  errorMessage?: string | null;
};

/**
 * Why a queued job is waiting, when the row knows. A job parked behind a
 * provider's quota carries the reset time in `notBeforeMs`, so the UI can say
 * when it will be tried again instead of an unexplained "queued" — the row is
 * already scheduled to resume on its own, so silence here read as stuck.
 */
export const jobWaitLabel = (job: JobWaitState): string | null => {
  if (!job.notBeforeMs) return null;
  const reset = new Date(job.notBeforeMs);
  const clock = `${String(reset.getHours()).padStart(2, "0")}:${String(reset.getMinutes()).padStart(2, "0")}`;
  // Every leg parks behind the same kind of gate and codes it the same way
  // (IMAGE_/VIDEO_QUOTA_WAITING), so the wording is chosen by suffix.
  return job.errorCode?.endsWith("_QUOTA_WAITING")
    ? `waiting until ${clock} for provider quota`
    : `retries at ${clock}`;
};

/**
 * Why a queued job is waiting, in the row's own words.
 *
 * A job parked behind a quota window stores the reason it stopped — the
 * provider's message, or the whole failover trail when a chain was refused —
 * next to its reset time. Neither is a failure (`presentJobFailure` says
 * nothing for a queued row), so without this the job reads as a silent 0%
 * queue entry with no explanation for why nothing is happening.
 */
export const jobWaitReason = (job: JobWaitState): string | null => {
  if (job.status !== "queued" || !job.notBeforeMs) return null;
  return job.errorMessage?.trim() || null;
};

export const canCancelJob = (job: JobInfo): boolean =>
  (job.status === "queued" || job.status === "running") && !job.cancellationRequested;

/** A 3D generation job. One job buys one GPU inference. */
export const isHunyuanJob = (job: JobInfo): boolean => job.jobType === "hunyuan.generate";

/** Retry wording: a 3D retry starts a NEW job, so the label says so. */
export const retryLabel = (job: JobInfo): string =>
  isHunyuanJob(job) ? "Retry (new generation)" : "Retry";

/** What Retry will actually do, so a GPU run is never started by surprise. */
export const retryHint = (job: JobInfo): string =>
  isHunyuanJob(job)
    ? "Starts a NEW 3D generation job with the same approved image and settings. It runs the GPU again; this failed job keeps its spent attempt."
    : "Queue this failed job again.";

export const canRetryJob = (job: JobInfo): boolean =>
  job.status === "failed"
  && job.retryable
  && !job.cancellationRequested
  // A 3D retry is a new request, so the same-job attempt cap does not apply to
  // it; every other job type is re-queued and keeps its bounded budget.
  && (isHunyuanJob(job) || job.maxAttempts < 5);

export const canDeleteJob = (job: JobInfo): boolean =>
  job.status === "completed" || job.status === "failed" || job.status === "cancelled";

export const presentJobFailure = (job: JobInfo): string | null => {
  if (job.status !== "failed") return null;
  if (job.errorCode && job.errorMessage) return `${job.errorCode}: ${job.errorMessage}`;
  return job.errorMessage ?? job.errorCode ?? "Job failed without error details.";
};

// ---- Phase 2A.12: resource admission evidence on a job ---------------------

const admissionStateLabels: Record<AdmissionState, string> = {
  safe: "SAFE",
  safe_with_warning: "SAFE WITH WARNING",
  wait_for_resources: "WAIT FOR RESOURCES",
  blocked: "BLOCKED",
  unknown: "UNKNOWN",
  already_running: "ALREADY RUNNING",
  unsupported: "UNSUPPORTED",
};

/** Badge text for a recorded decision. The backend enum is the source of
 *  truth; an unseen value renders as itself rather than as "safe". */
export const admissionStateLabel = (state: AdmissionState | string): string =>
  admissionStateLabels[state as AdmissionState] ?? String(state).toUpperCase().replace(/_/g, " ");

/** Estimates are labelled; an Unknown estimate is never dressed as a number. */
export const admissionConfidenceLabel = (confidence: AdmissionConfidence | string): string => {
  if (confidence === "reported") return "REPORTED";
  if (confidence === "estimated") return "ESTIMATE";
  return "UNKNOWN";
};

/** MiB as a short human figure; `null` stays the word Unknown. */
export const formatResourceMib = (mib: number | null | undefined): string => {
  if (mib === null || mib === undefined || !Number.isFinite(mib)) return "Unknown";
  if (mib >= 1024) {
    const gb = mib / 1024;
    return `${gb >= 10 ? gb.toFixed(1) : gb.toFixed(2)} GB`;
  }
  return `${Math.round(mib)} MB`;
};

/** One compact line: the three estimated figures and how they were obtained. */
export const admissionEstimateLine = (record: JobResourceAdmission): string => {
  const estimate = record.admission.estimate;
  return [
    `RAM ${formatResourceMib(estimate.ramMib)}`,
    `Commit ${formatResourceMib(estimate.commitMib)}`,
    `VRAM ${formatResourceMib(estimate.vramMib)}`,
    admissionConfidenceLabel(estimate.confidence),
  ].join(" · ");
};

/** No figure at all was available: the decision is Unknown, not zero cost. */
export const admissionHasNoNumbers = (record: JobResourceAdmission): boolean => {
  const estimate = record.admission.estimate;
  return estimate.ramMib === null && estimate.commitMib === null && estimate.vramMib === null;
};

/** The machine reading a decision was based on is only labelled stale when it
 *  really was stale at decision time. */
export const admissionSnapshotLabel = (record: JobResourceAdmission): string => {
  if (record.snapshot.stale || record.admission.snapshotStale) return "STALE SNAPSHOT";
  const ageMs = Math.max(record.snapshot.ageMs, record.admission.snapshotAgeMs);
  if (ageMs < 1000) return "fresh snapshot";
  return `snapshot ${Math.round(ageMs / 1000)}s old`;
};

/** When the decision was made, so a reader can tell it from the present. */
export const admissionDecidedLabel = (record: JobResourceAdmission): string => {
  const at = record.admission.decidedAtMs || record.recordedAtMs;
  return `Decided ${new Date(at).toLocaleString()}`;
};

/** A model id is shown only when the request really named one, and a long
 *  checkpoint path is shortened for the row while the full value stays in the
 *  tooltip. An absent id is not replaced with a provider name. */
export const ADMISSION_MODEL_MAX_CHARS = 64;

export const admissionModelLabel = (record: JobResourceAdmission): string | null => {
  const modelId = record.modelId?.trim();
  if (!modelId) return null;
  const short =
    modelId.length > ADMISSION_MODEL_MAX_CHARS
      ? `${modelId.slice(0, 30)}…${modelId.slice(-30)}`
      : modelId;
  return `Model ${short}`;
};

/** Blocker lines, bounded for display. */
export const admissionBlockerLines = (record: JobResourceAdmission): string[] =>
  record.admission.blockers.slice(0, 4).map((blocker) => {
    const numbers =
      blocker.requiredMib !== null || blocker.availableMib !== null
        ? ` (needs ${formatResourceMib(blocker.requiredMib)}, ${formatResourceMib(blocker.availableMib)} available)`
        : "";
    return `${blocker.detail}${numbers}`;
  });

/** The job's own outcome, phrased as history rather than as a live state. */
export const jobOutcomeLabel = (job: JobInfo): string => {
  const labels: Record<JobStatus, string> = {
    queued: "QUEUED",
    running: "RUNNING",
    completed: "COMPLETED",
    failed: "FAILED",
    cancelled: "CANCELLED",
  };
  return labels[job.status] ?? String(job.status).toUpperCase();
};

/** Duration from the lifecycle timestamps, when both exist. */
export const formatJobDuration = (durationMs: number | null | undefined): string | null => {
  if (durationMs === null || durationMs === undefined || !Number.isFinite(durationMs)) {
    return null;
  }
  if (durationMs < 1000) return `${Math.max(0, Math.round(durationMs))} ms`;
  const seconds = durationMs / 1000;
  if (seconds < 60) return `${seconds.toFixed(1)} s`;
  const minutes = Math.floor(seconds / 60);
  return `${minutes} min ${Math.round(seconds % 60)} s`;
};

/** Non-negotiable copy: a recorded decision never authorizes a start. */
export const ADMISSION_ADVISORY_NOTE =
  "Advisory only — the existing resource gate still decides at execution, and per-job usage is not measured.";

export const presentJobServiceError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "The job operation could not be completed.";
};

// ---- Phase 2A.14.1: routing-decision visibility on a job -------------------

export interface JobRoutingBadge {
  label: string;
  tone: "recorded" | "none" | "unknown";
  title: string;
}

/**
 * How a job's routing evidence is shown. "No routing record" and "could not
 * read the record" are deliberately different badges: a legacy job must not be
 * reported as a failed recommendation, and a lookup failure must not be
 * reported as a legacy job.
 */
export const jobRoutingBadge = (job: Pick<JobInfo, "routingDecision">): JobRoutingBadge => {
  const decision: JobRoutingDecision | null | undefined = job.routingDecision;
  if (decision?.state === "recorded") {
    const selection = decision.selection ? decision.selection.toUpperCase() : "RECORDED";
    return {
      label: "ROUTING RECORDED",
      tone: "recorded",
      title: `Smart Routing decision recorded · ${selection}${
        decision.decisionId ? ` · ${decision.decisionId.slice(0, 8)}` : ""
      }`,
    };
  }
  if (decision?.state === "none") {
    return {
      label: "NO ROUTING RECORD",
      tone: "none",
      title:
        "This job has no Smart Routing decision: it was started outside the router or predates decision tracking. That is history, not a failed recommendation.",
    };
  }
  return {
    label: "ROUTING UNKNOWN",
    tone: "unknown",
    title: "The routing-decision record could not be read, so this job's association is unknown.",
  };
};
