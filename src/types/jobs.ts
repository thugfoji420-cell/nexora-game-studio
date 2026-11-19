export type JobStatus = "queued" | "running" | "completed" | "failed" | "cancelled";

export type JobType = "diagnostic.delay" | "provider.diagnostic" | "image.generate" | "video.generate" | "model3d.generate" | (string & {});

export type DiagnosticFailureMode = "none" | "retryable" | "permanent";

export interface CreateDiagnosticJobInput {
  durationMs: number;
  failureMode: DiagnosticFailureMode;
  maxAttempts: number;
}

/** Phase 2A.12: what the resource advisor recommended when a job was created.
 *  This is historical evidence — never a live reading of the machine. */
export type AdmissionState =
  | "safe"
  | "safe_with_warning"
  | "wait_for_resources"
  | "blocked"
  | "unknown"
  | "already_running"
  | "unsupported";

export type AdmissionConfidence = "reported" | "estimated" | "unknown";

export type AdmissionTask =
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

export type AdmissionBlockerKind =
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

export interface ResourceEstimate {
  /** MiB the task is expected to touch; null when unknown, never 0. */
  ramMib: number | null;
  commitMib: number | null;
  vramMib: number | null;
  confidence: AdmissionConfidence;
  sources: string[];
  missingInputs: string[];
  explanation: string;
}

export interface AdmissionBlocker {
  kind: AdmissionBlockerKind;
  detail: string;
  requiredMib: number | null;
  availableMib: number | null;
}

export interface ResourceAdmission {
  state: AdmissionState;
  task: AdmissionTask;
  providerId: string;
  providerLabel: string;
  estimate: ResourceEstimate;
  blockers: AdmissionBlocker[];
  explanation: string;
  snapshotAgeMs: number;
  snapshotStale: boolean;
  decidedAtMs: number;
}

export interface AdmissionSnapshotEvidence {
  capturedAtMs: number;
  ageMs: number;
  stale: boolean;
  confidence: AdmissionConfidence;
  errors: string[];
}

export interface DecisionAvailability {
  physicalFreeMib: number | null;
  commitHeadroomMib: number | null;
  vramFreeMib: number | null;
  cpuUtilizationPercent: number | null;
}

export interface AdmissionParameter {
  key: string;
  value: string;
}

export interface JobResourceAdmission {
  schemaVersion: number;
  recordedAtMs: number;
  jobType: string;
  task: AdmissionTask;
  providerId: string | null;
  modelId: string | null;
  scale: { batch: number | null; width: number | null; height: number | null; frames: number | null };
  parameters: AdmissionParameter[];
  admission: ResourceAdmission;
  snapshot: AdmissionSnapshotEvidence;
  availability: DecisionAvailability;
  missingMeasurements: string[];
  truncated: boolean;
}

export type JobOutcomeKind = "queued" | "running" | "completed" | "failed" | "cancelled";

/** Derived from the job's own lifecycle row, never persisted separately. */
export interface JobOutcome {
  kind: JobOutcomeKind;
  status: string;
  startedAtMs: number | null;
  completedAtMs: number | null;
  durationMs: number | null;
  attemptCount: number;
  maxAttempts: number;
  cancellationRequested: boolean;
  errorCode: string | null;
}

/** Phase 2A.14.1: whether a Smart Routing decision is recorded for a job.
 *  "none" is legacy/untracked; "unknown" means the lookup itself failed, so
 *  the two are never conflated. */
export type JobRoutingDecisionState = "recorded" | "none" | "unknown";

export interface JobRoutingDecision {
  state: JobRoutingDecisionState;
  decisionId: string | null;
  selection: string | null;
}

export interface JobInfo {
  jobId: string;
  jobType: JobType;
  status: JobStatus;
  createdAtMs: number;
  updatedAtMs: number;
  startedAtMs: number | null;
  completedAtMs: number | null;
  progress: number;
  attemptCount: number;
  maxAttempts: number;
  errorCode: string | null;
  errorMessage: string | null;
  cancellationRequested: boolean;
  payloadVersion: number;
  retryable: boolean;
  /** Jobs that must finish before this queued job is claimed (0 = next in
   *  line); null for anything not queued. Computed from the jobs table. */
  queuePosition?: number | null;
  /** Provider reset time for a quota-parked queued job; null when the row is
   *  not waiting on a window (claim and retry both clear it). */
  notBeforeMs?: number | null;
  /** Historical resource decision for this job; null for jobs created before
   *  the record existed. Never means "safe" when absent. */
  resourceAdmission?: JobResourceAdmission | null;
  /** Routing-decision link read live from the decision store. Absent from an
   *  older payload, which reads as unknown rather than as "no decision". */
  routingDecision?: JobRoutingDecision | null;
}

export interface JobEvent {
  eventId: number;
  eventType: string;
  fromStatus: string | null;
  toStatus: string | null;
  message: string | null;
  attemptCount: number;
  createdAtMs: number;
}

export interface JobDetails extends JobInfo {
  events: JobEvent[];
  /** Present only when the job carries a resource admission record. */
  resourceOutcome?: JobOutcome | null;
}

export interface DeleteJobReport {
  jobId: string;
  deletedEvents: number;
}
