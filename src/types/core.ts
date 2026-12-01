import type { RoutingPreferences } from "./routing";

export type ThemePreference = "dark" | "system";


export interface BlenderConfig {
  executablePath: string | null;
  version: string | null;
  validatedAtMs: number | null;
}

export interface A1111Config {
  installPath: string | null;
  launcherPath: string | null;
  baseUrl: string;
  autoStart: boolean;
  startupArgs: string[];
  workingDirectory: string | null;
}

export interface HunyuanConfig {
  rootPath: string | null;
  pythonExecutable: string | null;
  serverEntrypoint: string | null;
  baseUrl: string;
  autoStart: boolean;
  concurrency: number;
  textureGeneration: boolean;
}

export interface UnityProjectTarget {
  targetId: string;
  displayName: string;
  projectRoot: string;
  unityVersion: string | null;
  renderPipeline: string | null;
  destinationRoot: string | null;
  lastValidatedAtMs: number | null;
  validationStatus: string | null;
  validationError: string | null;
  glbImporterAvailable: boolean;
  fbxNativeSupport: boolean;
  editorAutomationAvailable: boolean;
  preferredDestination: string | null;
  materialCompatibility: string | null;
  prefabCapability: boolean;
  createdAtMs: number;
  updatedAtMs: number;
}

export interface UnityProjectValidation {
  isValid: boolean;
  unityVersion: string | null;
  projectRoot: string;
  errorMessage: string | null;
}

import type { AutopilotSettings } from "./autopilot";

export type CommandExecutionMode = "off" | "ask" | "always";

export interface CommandExecutionSettings {
  /** "ask" (default) prompts per new command; "always" skips prompts;
   *  "off" disables command execution entirely. */
  mode: CommandExecutionMode;
  /** Program names the user chose to "Always allow"
   *  (Rust `command_exec::trust_key` granularity). */
  trustedCommands: string[];
}

export interface AppSettings {
  schemaVersion: number;
  theme: ThemePreference;
  compactSidebar: boolean;
  telemetryEnabled: boolean;
  a1111: A1111Config;
  hunyuan: HunyuanConfig;
  blender: BlenderConfig;
  unityTargets: Record<string, UnityProjectTarget>;
  activeUnityTarget: string | null;
  skipRuntimeStartupOnLaunch: boolean;
  commandExecution: CommandExecutionSettings;
  /** Self-maintenance switches (Rust `AutopilotSettings`). */
  autopilot: AutopilotSettings;
  /** Smart Brain Phase 2 availability ladder; defaults to off. */
  capabilityStatusV2?: boolean;
  /** Permission for cloud prompt execution; defaults to off. */
  cloudExecutionConsent?: boolean;
  /** Minutes an idle demand-started engine may stay resident; 0 disables. */
  engineIdleTimeoutMinutes?: number;
  /** Phase 2A.22: the user's own explicit routing preferences (never learned). */
  routingPreferences?: RoutingPreferences;
}

export type { AssetInfo, DuplicateAssetResult, AssetStatus, IntegrityResult, Model3dMetadata, PreviewInfo } from "./assets";
export type {
  AdmissionBlocker,
  AdmissionBlockerKind,
  AdmissionConfidence,
  AdmissionParameter,
  AdmissionSnapshotEvidence,
  AdmissionState,
  AdmissionTask,
  CreateDiagnosticJobInput,
  DecisionAvailability,
  DeleteJobReport,
  DiagnosticFailureMode,
  JobDetails,
  JobEvent,
  JobInfo,
  JobOutcome,
  JobOutcomeKind,
  JobResourceAdmission,
  JobRoutingDecision,
  JobRoutingDecisionState,
  JobStatus,
  JobType,
  ResourceAdmission,
  ResourceEstimate,
} from "./jobs";
export type {
  CreateImageGenerationJobInput,
  CreateImageGenerationJobResult,
  ImageCheckpointInfo,
  ImageGenerationRequest,
  ImageGenerationResult,
  ImageProviderConfig,
} from "./imageGeneration";
export {
  VIDEO_GENERATION_MAX_WORKLOAD,
  VIDEO_GENERATION_PROFILE_ID,
  VIDEO_PROVIDER_ID,
} from "./videoGeneration";
export type {
  CreateVideoGenerationJobInput,
  CreateVideoGenerationJobResult,
  VideoGenerationMode,
  VideoGenerationRequest,
  VideoGenerationResult,
  VideoProviderConfig,
} from "./videoGeneration";
export {
  MODEL3D_GENERATION_PROFILE_ID,
  MODEL3D_OUTPUT_FORMAT,
  MODEL3D_GENERATION_QUALITIES,
  MODEL3D_DEFAULT_QUALITY,
} from "./model3dGeneration";
export type { Model3dGenerationQuality } from "./model3dGeneration";
export {
  HUNYUAN_GENERATION_PROFILE_ID,
  HUNYUAN_OUTPUT_FORMAT,
  HUNYUAN_GENERATION_QUALITIES,
  HUNYUAN_DEFAULT_QUALITY,
} from "./hunyuanGeneration";
export type { HunyuanGenerationQuality } from "./hunyuanGeneration";
export {
  MODEL3D_PROCESSING_PROFILE_ID,
  type Model3dProcessingProfile,
  type Model3dProcessingQuality,
  type Model3dProcessingRequest,
  type CreateModel3dProcessingJobInput,
  type CreateModel3dProcessingJobResult,
  type Model3dProcessingStatus,
  type ProcessingReport,
  type Model3dProcessingResult,
  type AssetProcessingStatus,
  type AssetApproval,
  type ApproveModel3dAssetInput,
  type RejectModel3dAssetInput,
  type ReprocessModel3dAssetInput,
  type CreateUnityDeliveryInput,
  type UpdateUnityDeliveryStatusInput,
  type UnityDelivery,
  type UnityDeliveryStatus,
  type UnityDeploymentDto,
} from "./model3dProcessing";
export type {
  CreateModel3dGenerationJobInput,
  CreateModel3dGenerationJobResult,
  Model3dGenerationMode,
  Model3dGenerationRequest,
  Model3dGenerationResult,
} from "./model3dGeneration";
export type {
  CreateHunyuanGenerationJobInput,
  CreateHunyuanGenerationJobResult,
  HunyuanGenerationMode,
  HunyuanGenerationRequest,
  HunyuanGenerationResult,
} from "./hunyuanGeneration";

export { createHunyuanGenerationJob, getHunyuanGenerationResult, validateHunyuanGenerationRequest, isEligibleHunyuanProvider, recoverLatestHunyuanGenerationJob, completedHunyuanAssetIds, shouldPollHunyuanGenerationJob, presentHunyuanGenerationError } from "../services/hunyuanGeneration";
export { createModel3dProcessingJob, getModel3dProcessingResult, approveModel3dAsset, approveImageAsset, rejectModel3dAsset, reprocessModel3dAsset, formatProcessingReport, formatProcessingStatus, canApproveAsset, canRejectAsset, canReprocessAsset, discoverUnityProject, validateUnityProject, deployModel3dToUnity } from "../services/model3dProcessing";

export { capabilities } from "./providers";
export type {
  Capability,
  CompatibilityReasonCode,
  CompatibilityStatus,
  Confidence,
  CreateProviderDiagnosticJobInput,
  EngineHealthReport,
  EngineHealthSummary,
  EngineLifecycleState,
  EngineStatusView,
  GpuSnapshot,
  HardwareRequirements,
  HardwareSnapshot,
  HardwareSource,
  HealthState,
  LicenseMetadata,
  LicenseStatus,
  ProviderDiagnosticJob,
  ProviderFit,
  ProviderHealth,
  ProviderManifest,
  ProviderView,
  RuntimeType,
  RuntimeStatus,
  RuntimeKind,
  RuntimeConfig,
  RuntimeState,
} from "./providers";

export interface AppInfo {
  name: string;
  version: string;
  foundationStatus: string;
  localFirst: boolean;
  telemetryEnabled: boolean;
}

export interface EngineTargetInfo {
  targetId: string;
  displayName: string;
  detected: boolean;
  executablePath: string | null;
  projectRoot: string | null;
  deploymentSupported: boolean;
}

export type EngineProjectScope = "image" | "video" | "3d" | "studio";

export interface ProjectManifest {
  schemaVersion: number;
  projectId: string;
  name: string;
  createdAtMs: number;
  formatVersion: string;
  engineScope: EngineProjectScope | null;
  /** Per-project self-edit opt-out: false = this repo never self-edits (no
   *  automatic self-fix loop, no Fix card). Stored in the project manifest. */
  autoSelfEdit: boolean;
}

export interface ProjectInfo {
  root: string;
  manifest: ProjectManifest;
  databasePath: string;
  isOpen: boolean;
}

export interface RecentProjectInfo {
  root: string;
  manifest: ProjectManifest;
}

/** Pre-open delivery recovery. `deferred` means a live delivery holds the
 *  project-wide delivery lock, so the sweep changed nothing; `error` means the
 *  sweep could not run (surfaced instead of a silent clean open). */
export interface DeliveryRecoverySummary {
  deferred: boolean;
  actions: string[];
  error?: string;
}

export interface CreateProjectResult {
  project: ProjectInfo;
  recent: RecentProjectInfo[];
  deliveryRecovery?: DeliveryRecoverySummary;
}

// ---- project-open diagnosis & recovery (repair panel) ----

/** User-approved repair applied just before an open attempt
 *  (Rust `project::Recovery`). */
export type ProjectRecoveryAction = "force_unlock" | "restore_manifest" | "reset_database";

/** How the backend classified the project lock when it was diagnosed. */
export type ProjectLockState = "live" | "stale" | "corrupt" | "unverifiable" | "unavailable";

export interface ProjectLockDiagnosis {
  pid: number | null;
  host: string | null;
  acquiredAtMs: number | null;
  /** Lock content could not be parsed or read — holder cannot be verified. */
  corrupt: boolean;
  /** True when this lock would refuse an ordinary open (recoverable via
   *  `force_unlock`). False for stale locks, which auto-recover. An
   *  `unavailable` lock blocks but cannot safely be taken over. */
  blocking: boolean;
  state: ProjectLockState;
  /** Identity digest a takeover must echo back — binds it to this exact lock. */
  confirmation: string;
  /** Why the lock is in this state, straight from the backend. */
  detail: string;
}

/** Read-only diagnosis of why a project root cannot be opened. */
export interface ProjectDiagnosis {
  root: string;
  rootExists: boolean;
  manifestPresent: boolean;
  manifestOk: boolean;
  databasePresent: boolean;
  databaseOk: boolean;
  lock: ProjectLockDiagnosis | null;
  /** Lock state even when there is no holder: `free`, `unavailable`, … */
  lockState: "free" | ProjectLockState;
  /** Project id the database records — what a manifest restore would use, so
   *  existing asset rows stay linked. */
  recoverableProjectId: string | null;
  /** Available repair actions, in UI-priority order. */
  recoveries: ProjectRecoveryAction[];
}

/** One user-facing "how to fix & open this project" choice. */
export interface ProjectRecoveryOption {
  /** Primary action (stable key). */
  action: ProjectRecoveryAction;
  /** The full repair set sent to `open_project` (may add `force_unlock`). */
  actions: ProjectRecoveryAction[];
  label: string;
  detail: string;
  /** Destructive-ish repair (archives the old database aside). */
  danger: boolean;
  /** Identity of the lock this option would displace (set when the option
   *  takes the lock over). The backend refuses a takeover without it. */
  confirmation?: string;
}

// ---- OpenRouter re-exports (AI Design page) — restored after merge ----
export type {
  MaskedOpenRouterConfig,
  OpenRouterChatChoice,
  OpenRouterChatMessage,
  OpenRouterChatRequest,
  OpenRouterChatResponse,
  OpenRouterChatUsage,
  OpenRouterModel,
} from "./providers";
