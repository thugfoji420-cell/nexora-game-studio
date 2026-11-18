import { invoke } from "@tauri-apps/api/core";
import type { CreateDiagnosticJobInput, DeleteJobReport, JobDetails, JobInfo, JobStatus } from "../types/core";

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

export const canRetryJob = (job: JobInfo): boolean =>
  job.status === "failed" && job.retryable && !job.cancellationRequested && job.maxAttempts < 5;

export const canDeleteJob = (job: JobInfo): boolean =>
  job.status === "completed" || job.status === "failed" || job.status === "cancelled";

export const presentJobFailure = (job: JobInfo): string | null => {
  if (job.status !== "failed") return null;
  if (job.errorCode && job.errorMessage) return `${job.errorCode}: ${job.errorMessage}`;
  return job.errorMessage ?? job.errorCode ?? "Job failed without error details.";
};

export const presentJobServiceError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "The job operation could not be completed.";
};
