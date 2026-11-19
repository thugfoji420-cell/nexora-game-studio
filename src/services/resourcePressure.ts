import { invoke } from "@tauri-apps/api/core";

/**
 * Phase 2A.11 resource pressure & advisory admission (Rust `resource_pressure`).
 *
 * The backend measures, estimates and explains. This module mirrors that
 * contract and renders it; it never invents a value. `null` always means
 * "not measured", and an estimate is always labelled as one.
 *
 * Nothing here executes a task: `enqueueReview` adds an entry to a human
 * checklist, and `ReadyForReview` means a person may authorize it later.
 */
export type PressureLevel = "normal" | "moderate" | "high" | "critical" | "unknown";

export type MeasurementSource =
  | "global_memory_status"
  | "nvidia_smi"
  | "windows_cim"
  | "system_times"
  | "process_table"
  | "none";

export type MeasurementConfidence = "reported" | "estimated" | "unknown";

export interface MemoryPressure {
  totalMib: number | null;
  availableMib: number | null;
  usedMib: number | null;
  pressurePercent: number | null;
  level: PressureLevel;
  source: MeasurementSource;
  confidence: MeasurementConfidence;
  error: string | null;
}

export interface CommitPressure {
  usedMib: number | null;
  limitMib: number | null;
  headroomMib: number | null;
  pressurePercent: number | null;
  level: PressureLevel;
  source: MeasurementSource;
  confidence: MeasurementConfidence;
  error: string | null;
}

export interface GpuPressure {
  name: string;
  vendor: string;
  dedicatedTotalMib: number | null;
  dedicatedUsedMib: number | null;
  dedicatedFreeMib: number | null;
  /** Windows shared GPU memory — never the same thing as dedicated VRAM. */
  sharedTotalMib: number | null;
  sharedUsedMib: number | null;
  utilizationPercent: number | null;
  level: PressureLevel;
  source: MeasurementSource;
  confidence: MeasurementConfidence;
  error: string | null;
}

export interface CpuPressure {
  model: string | null;
  logicalCount: number | null;
  utilizationPercent: number | null;
  level: PressureLevel;
  source: MeasurementSource;
  confidence: MeasurementConfidence;
}

export interface EngineResourceView {
  runtimeId: string;
  displayName: string;
  state: string;
  processId: number | null;
  workingSetMib: number | null;
  ownedByNexora: boolean;
}

export interface ResourceSnapshot {
  schemaVersion: number;
  capturedAtMs: number;
  ageMs: number;
  stale: boolean;
  memory: MemoryPressure;
  commit: CommitPressure;
  gpus: GpuPressure[];
  cpu: CpuPressure;
  engines: EngineResourceView[];
  busyEngines: string[];
  activeJobs: number;
  heavyWorkActive: boolean;
  confidence: MeasurementConfidence;
  errors: string[];
}

export type JobTask =
  | "text_to_image"
  | "image_to_image"
  | "text_to_video"
  | "image_to_video"
  | "text_to_3d"
  | "image_to_3d"
  | "texture_generation"
  | "mesh_processing"
  | "blender_cleanup"
  | "lod_generation"
  | "prompt_generation";

export const JOB_TASKS: { value: JobTask; label: string }[] = [
  { value: "text_to_image", label: "Text to image" },
  { value: "image_to_image", label: "Image to image" },
  { value: "text_to_video", label: "Text to video" },
  { value: "image_to_video", label: "Image to video" },
  { value: "text_to_3d", label: "Text to 3D" },
  { value: "image_to_3d", label: "Image to 3D" },
  { value: "texture_generation", label: "Texture generation" },
  { value: "mesh_processing", label: "Mesh processing" },
  { value: "blender_cleanup", label: "Blender cleanup" },
  { value: "lod_generation", label: "LOD generation" },
  { value: "prompt_generation", label: "Prompt generation" },
];

export const taskLabel = (task: JobTask): string =>
  JOB_TASKS.find((entry) => entry.value === task)?.label ?? task;

export type EstimateConfidence = "reported" | "estimated" | "unknown";

export interface ResourceEstimate {
  ramMib: number | null;
  commitMib: number | null;
  vramMib: number | null;
  confidence: EstimateConfidence;
  sources: string[];
  missingInputs: string[];
  explanation: string;
}

export type AdmissionState =
  | "safe"
  | "safe_with_warning"
  | "wait_for_resources"
  | "blocked"
  | "unknown"
  | "already_running"
  | "unsupported";

export type BlockerKind =
  | "task_unsupported"
  | "existing_gate_rejected"
  | "provider_not_configured"
  | "provider_offline"
  | "provider_busy"
  | "heavy_workload_active"
  | "snapshot_stale"
  | "measurement_unavailable"
  | "insufficient_physical_ram"
  | "insufficient_commit"
  | "insufficient_vram"
  | "model_requirements_unknown"
  | "pressure_high"
  | "pressure_critical";

export interface AdmissionBlocker {
  kind: BlockerKind;
  detail: string;
  requiredMib: number | null;
  availableMib: number | null;
}

export interface Admission {
  state: AdmissionState;
  task: JobTask;
  providerId: string;
  providerLabel: string;
  estimate: ResourceEstimate;
  blockers: AdmissionBlocker[];
  explanation: string;
  snapshotAgeMs: number;
  snapshotStale: boolean;
  decidedAtMs: number;
}

export type QueueState =
  | "pending"
  | "waiting_for_resources"
  | "waiting_for_provider"
  | "ready_for_review"
  | "blocked"
  | "cancelled";

export interface QueueEntryView {
  id: string;
  task: JobTask;
  providerId: string;
  providerLabel: string;
  state: QueueState;
  admissionState: AdmissionState;
  estimate: ResourceEstimate;
  blockers: AdmissionBlocker[];
  explanation: string;
  createdAtMs: number;
}

export const loadResourcePressure = (): Promise<ResourceSnapshot> =>
  invoke<ResourceSnapshot>("get_resource_pressure");

export const refreshResourcePressure = (): Promise<ResourceSnapshot> =>
  invoke<ResourceSnapshot>("refresh_resource_pressure");

export const evaluateAdmission = (
  task: JobTask,
  providerId: string,
): Promise<Admission> =>
  invoke<Admission>("evaluate_resource_admission", { task, providerId });

export const enqueueReview = (
  task: JobTask,
  providerId: string,
): Promise<QueueEntryView> =>
  invoke<QueueEntryView>("enqueue_resource_review", { task, providerId });

export const loadReviewQueue = (): Promise<QueueEntryView[]> =>
  invoke<QueueEntryView[]>("get_resource_review_queue");

export const cancelReview = (id: string): Promise<boolean> =>
  invoke<boolean>("cancel_resource_review", { id });

export type PressureTone = "good" | "warning" | "bad" | "muted";

export const PRESSURE_LABELS: Record<PressureLevel, string> = {
  normal: "Normal",
  moderate: "Moderate",
  high: "High",
  critical: "Critical",
  unknown: "Unknown",
};

export const pressureLabel = (level: PressureLevel): string =>
  PRESSURE_LABELS[level] ?? level;

/** Unknown is deliberately muted, never green: it is not a clean bill. */
export const pressureTone = (level: PressureLevel): PressureTone => {
  switch (level) {
    case "normal":
      return "good";
    case "moderate":
      return "warning";
    case "high":
    case "critical":
      return "bad";
    default:
      return "muted";
  }
};

export const ADMISSION_LABELS: Record<AdmissionState, string> = {
  safe: "Safe to admit",
  safe_with_warning: "Safe with warning",
  wait_for_resources: "Wait for resources",
  blocked: "Blocked",
  unknown: "Unknown",
  already_running: "Already running",
  unsupported: "Not implemented",
};

export const admissionLabel = (state: AdmissionState): string =>
  ADMISSION_LABELS[state] ?? state;

export const admissionTone = (state: AdmissionState): PressureTone => {
  switch (state) {
    case "safe":
      return "good";
    case "safe_with_warning":
      return "warning";
    case "already_running":
      return "muted";
    case "wait_for_resources":
    case "blocked":
      return "bad";
    default:
      return "muted";
  }
};

export const QUEUE_LABELS: Record<QueueState, string> = {
  pending: "Pending",
  waiting_for_resources: "Waiting for resources",
  waiting_for_provider: "Waiting for provider",
  ready_for_review: "Ready for review",
  blocked: "Blocked",
  cancelled: "Cancelled",
};

export const queueLabel = (state: QueueState): string =>
  QUEUE_LABELS[state] ?? state;

export const queueTone = (state: QueueState): PressureTone => {
  switch (state) {
    case "ready_for_review":
      return "good";
    case "waiting_for_resources":
    case "waiting_for_provider":
    case "pending":
      return "warning";
    case "blocked":
      return "bad";
    default:
      return "muted";
  }
};

export const formatMib = (value: number | null): string => {
  if (value === null || !Number.isFinite(value)) return "Unknown";
  if (value >= 1024) {
    // Two decimals at most, without noisy trailing zeros ("1.5 GB", "4 GB").
    return `${Number((value / 1024).toFixed(2))} GB`;
  }
  return `${Math.round(value)} MB`;
};

export const formatPercent = (value: number | null): string =>
  value === null || !Number.isFinite(value) ? "Unknown" : `${Math.round(value)}%`;

export const memoryLine = (memory: MemoryPressure): string =>
  memory.totalMib === null
    ? "Not measured"
    : `${formatMib(memory.usedMib)} used of ${formatMib(memory.totalMib)} · ${formatMib(memory.availableMib)} free`;

export const commitLine = (commit: CommitPressure): string =>
  commit.limitMib === null
    ? "Not measured"
    : `${formatMib(commit.usedMib)} committed of ${formatMib(commit.limitMib)} · ${formatMib(commit.headroomMib)} headroom`;

export const gpuLine = (gpu: GpuPressure): string =>
  gpu.dedicatedTotalMib === null
    ? "Dedicated VRAM not reported"
    : `${formatMib(gpu.dedicatedUsedMib)} used of ${formatMib(gpu.dedicatedTotalMib)} · ${formatMib(gpu.dedicatedFreeMib)} free`;

export const cpuLine = (cpu: CpuPressure): string =>
  cpu.utilizationPercent === null
    ? "Utilization not measured yet"
    : `${formatPercent(cpu.utilizationPercent)} across ${cpu.logicalCount ?? "?"} logical cores`;

/** The primary adapter is the first with a real dedicated-VRAM reading. */
export const primaryGpu = (snapshot: ResourceSnapshot): GpuPressure | null =>
  snapshot.gpus.find(
    (gpu) => gpu.dedicatedTotalMib !== null && gpu.dedicatedTotalMib > 0,
  ) ?? null;

export const confidenceLabel = (confidence: MeasurementConfidence | EstimateConfidence): string => {
  switch (confidence) {
    case "reported":
      return "measured/reported";
    case "estimated":
      return "estimated";
    default:
      return "unknown";
  }
};

export const snapshotAgeLabel = (snapshot: ResourceSnapshot): string => {
  const seconds = Math.round(snapshot.ageMs / 1000);
  if (snapshot.stale) return `${seconds} s old — stale`;
  if (seconds < 2) return "just now";
  return `${seconds} s ago`;
};

/** Estimate as a sentence; missing figures say Unknown, never 0. */
export const estimateLines = (estimate: ResourceEstimate): string[] => [
  `RAM ${formatMib(estimate.ramMib)}`,
  `Commit ${formatMib(estimate.commitMib)}`,
  `VRAM ${formatMib(estimate.vramMib)}`,
  `Confidence ${confidenceLabel(estimate.confidence)}`,
];

export const blockerText = (blocker: AdmissionBlocker): string => blocker.detail;

export const hasBlockingEvidence = (admission: Admission): boolean =>
  admission.blockers.length > 0;

export const presentPressureError = (error: unknown): string => {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "Resource information could not be loaded.";
};
