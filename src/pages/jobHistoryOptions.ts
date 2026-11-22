import type { MaterialTextureResult } from "../types/materialTexture";

/** What a job actually works on, derived from its persisted `jobType`. */
export type JobCategory = "all" | "image" | "video" | "model3d" | "material" | "diagnostic" | "other";

const CATEGORY_BY_JOB_TYPE: Record<string, JobCategory> = {
  "image.generate": "image",
  "video.generate": "video",
  "model3d.generate": "model3d",
  "model3d.process": "model3d",
  "hunyuan.generate": "model3d",
  "material.texture": "material",
  "procedural.asset": "model3d",
  "material.rematerialize": "material",
  "blender.video": "video",
  "diagnostic.delay": "diagnostic",
  "provider.diagnostic": "diagnostic",
};

export const jobCategoryOf = (jobType: string): JobCategory => CATEGORY_BY_JOB_TYPE[jobType] ?? "other";

export const JOB_CATEGORY_OPTIONS: { id: JobCategory; label: string }[] = [
  { id: "all", label: "All tasks" },
  { id: "image", label: "Images" },
  { id: "video", label: "Video" },
  { id: "model3d", label: "3D" },
  { id: "material", label: "Materials & texture" },
  { id: "diagnostic", label: "Diagnostics" },
  { id: "other", label: "Other" },
];

const JOB_TYPE_LABELS: Record<string, string> = {
  "diagnostic.delay": "Diagnostic delay",
  "provider.diagnostic": "Provider diagnostic",
  "image.generate": "Image generation",
  "video.generate": "Video generation",
  "model3d.generate": "3D generation",
  "model3d.process": "3D processing",
  "hunyuan.generate": "3D generation (Hunyuan3D)",
  "material.texture": "Material & texture",
  "procedural.asset": "Procedural 3D asset",
  "material.rematerialize": "Re-materialize existing model",
  "blender.video": "Blender video render",
};

export const jobTypeLabel = (jobType: string): string => JOB_TYPE_LABELS[jobType] ?? jobType;

export const JOB_STATUS_OPTIONS = [
  { id: "all", label: "Any state" },
  { id: "queued", label: "Queued" },
  { id: "running", label: "Running" },
  { id: "completed", label: "Completed" },
  { id: "failed", label: "Failed" },
  { id: "cancelled", label: "Cancelled" },
] as const;

export type JobStatusFilter = (typeof JOB_STATUS_OPTIONS)[number]["id"];

export interface JobFilterState {
  category: JobCategory;
  status: JobStatusFilter;
  query: string;
}

export const DEFAULT_JOB_FILTERS: JobFilterState = { category: "all", status: "all", query: "" };

export interface FilterableJob {
  jobId: string;
  jobType: string;
  status: string;
}

/** History filtering is pure and local: the full persisted list is already here. */
export const matchesJobFilters = (job: FilterableJob, filters: JobFilterState): boolean => {
  if (filters.category !== "all" && jobCategoryOf(job.jobType) !== filters.category) return false;
  if (filters.status !== "all" && job.status !== filters.status) return false;
  const query = filters.query.trim().toLowerCase();
  if (!query) return true;
  return job.jobId.toLowerCase().includes(query) || job.jobType.toLowerCase().includes(query);
};

export const formatJobTimestamp = (timestamp: number | null): string =>
  timestamp === null ? "Not recorded" : new Date(timestamp).toLocaleString();

/** Paid/free classification from the job's own recorded provider. */
export const materialBillingLabel = (result: {
  providerCategory: string;
  providerIsPaid: boolean;
  providerId: string | null;
}): string => {
  if (result.providerCategory === "paid_cloud") {
    return `Paid cloud${result.providerId ? ` · ${result.providerId}` : ""}`;
  }
  if (result.providerCategory === "local") return "Free · local Blender material";
  // Older rows never recorded a provider, so nothing is claimed about cost.
  return "Not recorded";
};

export type MaterialJobTone = "ok" | "warn" | "error" | "neutral";

export interface MaterialJobState {
  label: string;
  tone: MaterialJobTone;
  detail: string;
}

/**
 * The one state a user needs to understand this material job.
 *
 * Order matters: persisted lifecycle facts win over the job's queue status, so
 * a failed row that owns a remote task reads as recovery-required instead of
 * as a generic failure.
 */
export const materialJobState = (result: MaterialTextureResult): MaterialJobState => {
  if (result.outputAssetId) {
    return {
      label: "Output ready for review",
      tone: "ok",
      detail:
        "The textured asset is registered and waiting for approval. The source model keeps its file and approvals.",
    };
  }
  if (result.submissionState === "unknown") {
    return {
      label: "Submission outcome unknown",
      tone: "error",
      detail:
        "Meshy may have accepted and charged this request, but no task id was recorded. It will not be submitted again.",
    };
  }
  if (result.cancelState === "refused") {
    return {
      label: "Stopped locally · Meshy still running",
      tone: "warn",
      detail:
        "Meshy refused the cancellation because generation had started; the remote task may still finish and bill.",
    };
  }
  if (result.cancelState === "confirmed") {
    return {
      label: "Cancelled · Meshy confirmed",
      tone: "neutral",
      detail: "Meshy accepted the cancellation of the queued task.",
    };
  }
  if (result.cancelState === "local_only") {
    return {
      label: "Cancelled before submission",
      tone: "neutral",
      detail: "The job stopped before any Meshy request, so nothing was charged.",
    };
  }
  if (result.recoveryState === "remote_running") {
    return {
      label: "Meshy still generating",
      tone: "warn",
      detail: "The remote task is still running. Recover it again later; no new task is created.",
    };
  }
  if (result.recoveryState === "remote_unavailable") {
    return {
      label: "Remote task unreadable",
      tone: "error",
      detail: "The Meshy task can no longer be read. Nothing was regenerated and the charge stands.",
    };
  }
  if (result.recoveryAvailable) {
    return {
      label: "Recovery required",
      tone: "warn",
      detail:
        "This job owns a Meshy task that has not produced an asset yet. Recovery re-reads that task instead of buying a new one.",
    };
  }
  if (result.status === "failed") {
    return {
      label: "Failed",
      tone: "error",
      detail: result.errorMessage ?? "The job failed without a recorded reason.",
    };
  }
  if (result.status === "running" || result.status === "queued") {
    return {
      label: result.status === "running" ? "Running" : "Queued",
      tone: "neutral",
      detail: result.processingStage ? `Stage: ${result.processingStage}` : "Waiting for the queue.",
    };
  }
  return {
    label: result.status,
    tone: "neutral",
    detail: result.processingStage ?? "No further detail was recorded.",
  };
};

/** Recovery is only offered when reattaching to a real task can finish the job. */
export const canRecoverMaterialJob = (result: {
  recoveryAvailable: boolean;
  outputAssetId: string | null;
}): boolean => result.recoveryAvailable && result.outputAssetId === null;

export const recoveryActionLabel = (result: { remoteState: string | null }): string =>
  result.remoteState === "SUCCEEDED"
    ? "Recover finished Meshy output"
    : "Recover existing Meshy task";

export const RECOVERY_EXPLANATION =
  "Recovery re-reads the existing Meshy task with the stored task id. It never submits a new paid generation.";

export const AMBIGUOUS_SUBMISSION_GUIDANCE =
  "No task id was stored, so there is nothing to look up. Meshy may still have accepted the request: check the Meshy retexture tasks first, and only generate a new texture deliberately if none exists.";

export interface StagedFileGroups {
  model: string[];
  maps: string[];
  other: string[];
}

export const stagedFileGroups = (files: string[]): StagedFileGroups => ({
  model: files.filter((file) => file.toLowerCase().endsWith(".glb")),
  maps: files.filter((file) => file.toLowerCase().endsWith(".png")),
  other: files.filter(
    (file) => !file.toLowerCase().endsWith(".glb") && !file.toLowerCase().endsWith(".png"),
  ),
});

/** Selection survives navigation and restart; it is not component state. */
export const SELECTED_JOB_STORAGE_KEY = "nexora.jobs.selectedJobId";

export const readSelectedJobId = (storage: Pick<Storage, "getItem"> | null): string | null => {
  if (!storage) return null;
  const value = storage.getItem(SELECTED_JOB_STORAGE_KEY);
  return value && value.trim() ? value : null;
};

export const writeSelectedJobId = (
  storage: Pick<Storage, "setItem"> | null,
  jobId: string | null,
): void => {
  if (!storage) return;
  const key = SELECTED_JOB_STORAGE_KEY;
  if (jobId) storage.setItem(key, jobId);
  else storage.setItem(key, "");
};
