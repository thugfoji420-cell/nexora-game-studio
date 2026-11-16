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

/**
 * Why a queued job is waiting, when the row knows. A job parked behind a
 * provider's quota carries the reset time in `notBeforeMs`, so the UI can say
 * when it will be tried again instead of an unexplained "queued" — the row is
 * already scheduled to resume on its own, so silence here read as stuck.
 */
export const jobWaitLabel = (job: {
  notBeforeMs?: number | null;
  errorCode?: string | null;
}): string | null => {
  if (!job.notBeforeMs) return null;
  const reset = new Date(job.notBeforeMs);
  const clock = `${String(reset.getHours()).padStart(2, "0")}:${String(reset.getMinutes()).padStart(2, "0")}`;
  return job.errorCode === "IMAGE_QUOTA_WAITING"
    ? `quota resets at ${clock}`
    : `retries at ${clock}`;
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
