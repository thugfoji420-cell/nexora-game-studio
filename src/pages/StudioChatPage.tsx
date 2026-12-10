import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { FbxTwinNote } from "../components/FbxTwinNote";
import { presentUnityFbxTwin, type UnityFbxTwinPresentation } from "../services/engineDelivery";
import { StudioOperationsPanel } from "../components/StudioOperationsPanel";
import { SmartBrainImagePanel } from "../components/SmartBrainImagePanel";
import {
  AUTONOMY_SCOPE_ASSET_PIPELINE,
  approveImageAssetAutonomously,
  approveModel3dAssetAutonomously,
  grantAutonomyConsent,
  revokeAutonomyConsent,
} from "../services/approval";
import {
  describeApprovalLifecycle,
  getAssetApprovalState,
  type AssetApprovalState,
} from "../services/orchestrator";
import {
  chatImageProvider,
  cloudSwitchPrompt,
  createImageGenerationJob,
  getImageGenerationResult,
  listImageGenerationProviders,
  presentImageGenerationError,
} from "../services/imageGeneration";
import {
  createVideoGenerationJob,
  getVideoGenerationResult,
} from "../services/videoGeneration";
import { listen } from "@tauri-apps/api/event";
import {
  alwaysAllowLabel,
  COMMAND_APPROVAL_EVENT,
  commandExecutionHint,
  resolveCommandApproval,
  type CommandApprovalDecision,
  type CommandApprovalRequest,
} from "../services/commandExecution";
import type { AppSettings } from "../types/core";
import {
  createHunyuanGenerationJob,
  getHunyuanGenerationResult,
} from "../services/hunyuanGeneration";
import {
  approveImageAsset,
  approveModel3dAsset,
  createModel3dProcessingJob,
  deployModel3dToUnity,
  discoverUnityProject,
  getModel3dProcessingResult,
} from "../services/model3dProcessing";
import { getAssetPreview, splitExistingAssets } from "../services/assets";
import { parseInline, parseMarkdown } from "../services/markdown";
import { runCodeAgent, cancelCodeAgent, formatBytes, codeAgentStepRow, parseRetryNote } from "../services/codeAgent";
import {
  detectProjectType,
  enableUnityUrp,
  presentCodeWorkspaceError,
  runProjectCommand,
  UNITY_CHECK_COMMAND,
  verifyUnityCompile,
} from "../services/codeWorkspace";
import {
  createMaintenanceCheckpoint,
  recordCodeAgentChecks,
  rollbackToCheckpoint,
  selfFixPending,
  type CheckRecord,
  type MaintenanceCheckpoint,
  type PendingSelfFix,
} from "../services/maintenance";
import type { CommandRunResult, UnityVerifyReport } from "../services/codeWorkspace";
import { CodeStudioPage } from "./CodeStudioPage";
import type { MdSpan } from "../services/markdown";
import { getLlmConfig,
  saveLlmConfig,
  listLlmProviders,
  refreshLlmModelLists,
  openExternalUrl,
  API_KEY_URLS,
  providerDisplayName,
  localAiStatus,
} from "../services/llm";
import ModelPicker from "../components/ModelPicker";
import { buildModelCatalog } from "../services/modelCatalog";
import {
  loadChatHistory,
  appendChatHistory,
  updateChatHistory,
  clearChatHistory,
} from "../services/chatHistory";
import {
  formatJobProgress,
  getJobDetails,
  jobWaitLabel,
  jobWaitReason,
  presentJobFailure,
  presentJobServiceError,
  requestJobCancellation,
  retryJob,
} from "../services/jobs";
import {
  autopilotChatNotice,
  autopilotChipLine,
  runAutopilot,
  selfFixOutcome,
} from "../services/autopilot";
import { localAiStart } from "../services/llm";
import type {
  ChatImage,
  ChatMessage,
  LlmConfig,
  LlmProviderConfig,
  LlmProviderId,
  LlmProviderInfo,
  ChatResponse,
} from "../types/llm";
import {
  attachmentImages,
  attachmentMeta,
  buildAttachmentContext,
  discardAttachment,
  formatAttachmentBytes,
  ingestAttachment,
  MAX_ATTACHMENTS,
  MAX_TOTAL_ATTACHMENT_BYTES,
  pickAttachmentPaths,
  type ChatAttachment,
  type ChatAttachmentMeta,
} from "../services/chatAttachments";
import {
  HUNYUAN_GENERATION_PROFILE_ID,
  HUNYUAN_OUTPUT_FORMAT,
  type EngineProjectScope,
  type JobInfo,
  type ProjectInfo,
} from "../types/core";
import {
  VIDEO_GENERATION_PROFILE_ID,
  VIDEO_PROVIDER_ID,
} from "../types/videoGeneration";
import type { Model3dProcessingProfile } from "../types/model3dProcessing";

/**
 * Final text handed to the image model. Short raw requests ("an image of
 * soport car") get a quality + full-frame tail: SD1.x has a strong close-up
 * prior that cuts subjects at the frame edge without one (and edge contact
 * then trips the composition gate). Longer prompts — LLM-polished art
 * prompts, Midjourney-mode lines — pass through unchanged.
 */
/** Max height (px) for the auto-sizing chat composer before it scrolls. */
export const COMPOSER_MAX_HEIGHT_PX = 200;

/** Auto-size policy for the chat composer: grow with the content up to the
 * cap, then keep the cap and scroll instead. */
export function composerBoxFor(
  desiredHeightPx: number,
  maxHeightPx: number = COMPOSER_MAX_HEIGHT_PX,
): { heightPx: number; overflowY: "hidden" | "auto" } {
  const heightPx = Math.min(Math.max(desiredHeightPx, 0), maxHeightPx);
  return { heightPx, overflowY: desiredHeightPx > maxHeightPx ? "auto" : "hidden" };
}

/** Where ArrowUp/ArrowDown should take the composer's sent-message history:
 * `recall` = show history entry `index`, `draft` = restore the in-progress
 * text the user had before navigating, `none` = keep the caret put. */
export type ComposerHistoryStep =
  | { kind: "recall"; index: number }
  | { kind: "draft" }
  | { kind: "none" };

export function composerHistoryStep(
  historyLength: number,
  currentPos: number | null,
  direction: -1 | 1,
): ComposerHistoryStep {
  if (historyLength === 0) return { kind: "none" };
  if (currentPos === null) {
    return direction === -1 ? { kind: "recall", index: historyLength - 1 } : { kind: "none" };
  }
  const next = currentPos + direction;
  if (next >= historyLength) return { kind: "draft" };
  if (next < 0) return { kind: "none" };
  return { kind: "recall", index: next };
}

/** True when the caret sits on the first/last logical line — only then may
 * ArrowUp/ArrowDown leave the textarea for history navigation. */
export function caretOnFirstLine(value: string, caret: number): boolean {
  return !value.slice(0, caret).includes("\n");
}

export function caretOnLastLine(value: string, caret: number): boolean {
  return !value.slice(caret).includes("\n");
}

/** One keyboard step in the chat log (px) for ArrowUp/ArrowDown. */
export const CHAT_LOG_LINE_STEP_PX = 48;

/**
 * Where a key press should take the chat log's scroll position. Returns
 * `null` for keys the log must not claim (typing, shortcuts, Tab...) so the
 * caller can leave the event alone. Pure so the scrolling rules are
 * unit-testable without a DOM.
 */
export function chatLogScrollTop(
  key: string,
  metrics: { scrollTop: number; scrollHeight: number; clientHeight: number },
): number | null {
  const maxTop = Math.max(0, metrics.scrollHeight - metrics.clientHeight);
  const clamp = (value: number) => Math.min(Math.max(value, 0), maxTop);
  switch (key) {
    case "ArrowUp": return clamp(metrics.scrollTop - CHAT_LOG_LINE_STEP_PX);
    case "ArrowDown": return clamp(metrics.scrollTop + CHAT_LOG_LINE_STEP_PX);
    case "PageUp": return clamp(metrics.scrollTop - metrics.clientHeight * 0.9);
    case "PageDown": return clamp(metrics.scrollTop + metrics.clientHeight * 0.9);
    case "Home": return 0;
    case "End": return maxTop;
    default: return null;
  }
}

/**
 * Thumb geometry for the chat log's scroll-position indicator (pure, like
 * `chatLogScrollTop`). `topPct`/`heightPct` place a thumb inside the
 * indicator track: height mirrors the visible fraction of the log, top
 * maps scrollTop linearly onto the remaining travel. Content that fits on
 * one screen yields a full-height thumb — nothing to indicate.
 */
export function chatScrollThumb(metrics: {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
}): { topPct: number; heightPct: number } {
  const { scrollTop, scrollHeight, clientHeight } = metrics;
  if (scrollHeight <= clientHeight || clientHeight <= 0) {
    return { topPct: 0, heightPct: 100 };
  }
  const heightPct = Math.min(100, (clientHeight / scrollHeight) * 100);
  const maxTop = scrollHeight - clientHeight;
  // Clamp overscroll (rubber-banding / mid-animation frames) to 0…1.
  const progress = Math.min(1, Math.max(0, scrollTop / maxTop));
  return { topPct: progress * (100 - heightPct), heightPct };
}

/** True when a key event is aimed at a text field (or contenteditable) and
 * must keep its normal caret behavior instead of scrolling the log. */
export function isTypingTarget(target: EventTarget | null): boolean {
  const el = target as { tagName?: string; isContentEditable?: boolean } | null;
  if (!el) return false;
  const tag = el.tagName?.toLowerCase();
  return tag === "input" || tag === "textarea" || tag === "select" || el.isContentEditable === true;
}

export const composeImagePrompt = (subject: string, quality: "draft" | "standard" | "high"): string => {
  const clean = subject.trim().replace(/\s+/g, " ");
  if (quality === "draft" || clean.split(" ").length > 12) return clean;
  return `${clean}, full view, entire subject in frame, sharp focus, highly detailed`;
};

interface AgentPlan {
  intent: "image" | "video" | "model3d" | "full_pipeline" | "asset_pack" | "full_game" | "code" | "chat";
  summary: string;
  subject: string;
  negativePrompt: string | null;
  quality: "draft" | "standard" | "high";
  count: number;
  /** Autonomous chain for asset_pack: e.g. ["image","model3d"]. */
  steps: string[];
  /** For code plans: target .cs file name. */
  fileName: string | null;
  source: "llm" | "heuristic";
  /** Provider that actually generated the plan (absent on heuristic fallback). */
  planProvider?: string | null;
  /** Model that actually generated the plan. */
  planModel?: string | null;
  /** True when auto-switch answered on a non-active provider (quota hit). */
  planIsFallback?: boolean;
}

/** Retry-now context for a failed image job (chat error bubble). */
interface ImageRetryContext {
  /** The exact plan the failed job ran with — a retry re-runs it unchanged. */
  plan: AgentPlan;
  /** Last failed job id: an eligible job goes through the real `retry_job` re-queue. */
  jobId?: string;
  /** Which success continuation to restore once the retry completes. */
  mode: "agent" | "midjourney";
}

interface ResultCard {
  kind: "image" | "video" | "model3d" | "code" | "maintenance" | "game_preview" | "unity_launcher" | "consent";
  status: "working" | "ready" | "approved" | "deployed" | "error";
  /** What the deployment reported about its FBX twin, shown under the Unity line. */
  fbxNote?: UnityFbxTwinPresentation | null;
  label: string;
  assetId?: string;
  jobId?: string;
  /** The job row this card mirrors: status, progress and queue position come
   *  from the database, never from what the turn hopes is happening, so the
   *  card cannot report a state the row does not have. */
  jobStatus?: string;
  jobProgress?: number;
  queuePosition?: number | null;
  /** Provider reset time while the job waits on a quota window. */
  notBeforeMs?: number | null;
  jobErrorCode?: string | null;
  /** The row's stored reason for a non-terminal wait (the quota message, or the
   *  failover trail that ended in one). */
  jobErrorMessage?: string | null;
  processingJobId?: string;
  previewUrl?: string;
  unityRoot?: string;
  /** code cards: generated C# payload */
  fileName?: string;
  content?: string;
  /** game_preview cards: the extracted scene look for the 2D mockup panel. */
  look?: SceneLook;
  error?: string;
  busy?: boolean;
  /** error cards: re-run the failed image job (Retry now button). */
  retry?: ImageRetryContext;
  /** maintenance cards: failing self-checks the code agent can fix.
   *  `pass` is the automatic pass a Fix click runs next (default 1): 2 is the
   *  one backoff retry a failed first pass earns. `escalated` marks the card
   *  whose fix budget ran out — it carries the latest failure evidence and
   *  suggested next steps. */
  selfFix?: { checks: SelfFixCheck[]; pass?: number; escalated?: boolean };
  /** maintenance cards: one-click rollback to the pre-fix git checkpoint. */
  rollback?: { sha: string; label: string };
  /** consent cards: an autonomous flow waiting for an explicit user choice.
   *  Approvals are never manufactured — the buttons below are the decision. */
  consent?: {
    flow: ConsentFlow;
    plan: AgentPlan;
    /** A full game build needs the original prompt and the graphics choice to
     *  resume after the user has answered the consent card. */
    prompt?: string;
    highEnd?: boolean;
  };
}

type ConsentFlow = "asset_pack" | "full_pipeline" | "full_game";

/** Copy for an autonomy consent card. Every autonomous flow is listed here so a
 *  new one cannot reach execution without asking the user first. */
const AUTONOMY_CONSENT_COPY: Record<ConsentFlow, { text: string; label: string }> = {
  asset_pack: {
    text: "This asset pack can run autonomously (image → 3D → final approval). NEXORA will not approve anything on your behalf unless you choose it here.",
    label: "Autonomous asset pack",
  },
  full_pipeline: {
    text: "This full pipeline can run autonomously (concept → 3D → optimization). NEXORA will not approve anything on your behalf unless you choose it here.",
    label: "Full pipeline",
  },
  full_game: {
    text: "This full game build can run autonomously (concept → 3D approval → gameplay code → Unity assembly). NEXORA will not approve anything on your behalf unless you choose it here.",
    label: "Full game build",
  },
};

export type WorkStepStatus = "running" | "done" | "error" | "queued";
type WorkStepIcon = "think" | "read" | "search" | "write" | "run" | "check";
export interface WorkStep {
  id: string;
  icon: WorkStepIcon;
  label: string;
  /** Live command report — shown ONLY while the step runs, hidden on completion. */
  command?: string;
  /** Short outcome — shown after the step finishes (e.g. "3 files", "image ready"). */
  result?: string;
  /** Live percent (0-100) driving the subtle bar behind the step row. */
  progress?: number;
  /** Hover explanation for a step whose label needs one (e.g. a `repair` step
   *  in the code-agent run history — it is a recovery, not a failure). */
  title?: string;
  status: WorkStepStatus;
}

/** Progress-bar fill for a work step: done steps are complete, running/error
 *  steps track their live percent (0 before the first one arrives). */
export function stepBarPercent(status: WorkStepStatus, progress?: number | null): number {
  if (status === "done") return 100;
  // A queued pass has not started — no fill regardless of any stale percent.
  if (status === "queued") return 0;
  const value = typeof progress === "number" && Number.isFinite(progress) ? progress : 0;
  return Math.min(100, Math.max(0, value));
}

/** Early-stage shimmer gate: a running step below 10% has a fill so thin it
 *  reads as dead — the bar shimmers until real progress arrives (the CSS
 *  min-width floor keeps the sweep visible even at 0). */
export function stepBarShimmer(status: WorkStepStatus, progress?: number | null): boolean {
  return status === "running" && stepBarPercent(status, progress) < 10;
}

/** Overall plan progress for the work-timeline header: the mean of every
 *  step's live percent (done steps count as 100, an errored step keeps the
 *  percent it reached). An empty plan reads as 0. */
export function overallStepProgress(steps: Pick<WorkStep, "status" | "progress">[]): number {
  if (steps.length === 0) return 0;
  const total = steps.reduce((sum, step) => sum + stepBarPercent(step.status, step.progress), 0);
  return total / steps.length;
}

/** Steps that count toward the To-dos counter: finished work only — a step
 *  still running (or still waiting in the queue) is not done yet. */
export function workDoneCount(steps: Pick<WorkStep, "status">[]): number {
  return steps.filter((step) => step.status === "done" || step.status === "error").length;
}

/** Live ETA shown for intent classification — mirrors the backend budget
 *  (`agent::PLAN_TOTAL_BUDGET`): past it the plan is built-in, not model-made. */
export const PLAN_ETA_SECONDS = 25;

/** Stage label used for intent classification in the live progress line. */
export const CLASSIFY_STAGE = "Understanding your request";

/** Queue a second message typed while the agent is still replying. Nothing is
 *  dropped and the composer is never locked: prompts leave in the order sent. */
export function enqueueChatPrompt(queue: readonly string[], prompt: string): string[] {
  const trimmed = prompt.trim();
  return trimmed ? [...queue, trimmed] : [...queue];
}

/** Pop the next queued prompt (null when empty) plus the remaining queue. */
export function dequeueChatPrompt(queue: readonly string[]): { prompt: string | null; rest: string[] } {
  const [prompt = null, ...rest] = queue;
  return { prompt, rest };
}

/** One line of real progress for the typing bubble: what is running, for how
 *  long, and the honest switch-over once the classification budget is spent. */
export function busyStageLine(stage: string, elapsedSeconds: number, budgetSeconds = PLAN_ETA_SECONDS): string {
  const base = elapsedSeconds > 0 ? `${stage}… ${elapsedSeconds}s` : `${stage}…`;
  return stage === CLASSIFY_STAGE && elapsedSeconds >= budgetSeconds
    ? `${base} — slow model, switching to built-in understanding`
    : base;
}
interface ChatMsg {
  id: string;
  role: "user" | "agent" | "system";
  text: string;
  /** Persisted attachment metadata for a user turn. */
  attachments?: ChatAttachmentMeta[];
  card?: ResultCard;
  time: number;
  /** UI-only (never persisted): a model switch is active in memory but its
   *  save failed — the bubble offers Retry instead of leaving it session-only. */
  modelSaveRetry?: boolean;
  /** FreeBuff-style work metadata (UI-only, not persisted to SQLite). */
  startedAt?: number;
  finishedAt?: number;
  steps?: WorkStep[];
}
const WORK_ICON: Record<WorkStepIcon, string> = {
  think: "✨",
  read: "📄",
  search: "🔍",
  write: "✍️",
  run: "⚙️",
  check: "✅",
};
/** One row of the work log (the code-agent run history among others): icon,
 *  label and progress bar. `step.title` is the hover explanation — a `repair`
 *  row needs one, because its label is a recovery rather than a file action. */
export function WorkStepRow({ step }: { step: WorkStep }) {
  return (
    <div
      className={`studio-work__step studio-work__step--${step.status}`}
      title={step.title}
    >
      <span
        className={`studio-work__step-bar${stepBarShimmer(step.status, step.progress) ? " studio-work__step-bar--shimmer" : ""}`}
        aria-hidden="true"
        style={{ width: `${stepBarPercent(step.status, step.progress)}%` }}
      />
      <span className="studio-work__step-icon" aria-hidden="true">
        {step.status === "error"
          ? "❌"
          : step.status === "done"
            ? "✅"
            : step.status === "queued"
              ? "⏳"
              : WORK_ICON[step.icon]}
      </span>
      <span className="studio-work__step-text">
        {step.label}
        {step.status === "done" && step.result ? (
          <span className="studio-work__step-detail"> — {step.result}</span>
        ) : null}
        {step.status === "error" && step.result ? (
          <span className="studio-work__step-error"> — {step.result}</span>
        ) : null}
        {step.status === "running" && step.command ? (
          <span className="studio-work__step-command">{step.command}</span>
        ) : null}
      </span>
      {step.status === "running" && <span className="studio-work__pulse" />}
    </div>
  );
}
function formatDuration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const rest = s % 60;
  if (m < 60) return rest ? `${m}m ${rest}s` : `${m}m`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}
function formatClock(time: number): string {
  try {
    return new Date(time).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  } catch {
    return "";
  }
}

/**
 * Persist an LLM config, retrying a transient failure once.
 *
 * A model switch is applied in memory before it is written to disk, so a save
 * that fails would otherwise leave the new model active for this session only,
 * with nothing the user could do about it. Two attempts cover a momentary lock
 * on the settings file; the caller surfaces a Retry bubble when both fail.
 * Returns true once the config reached disk.
 */
export async function saveConfigWithRetry(
  save: () => Promise<unknown>,
  delayMs = 400,
): Promise<boolean> {
  for (let attempt = 1; attempt <= 2; attempt += 1) {
    try {
      await save();
      return true;
    } catch {
      if (attempt === 2) return false;
      if (delayMs > 0) await new Promise((resolve) => setTimeout(resolve, delayMs));
    }
  }
  return false;
}

/**
 * Live inline status line for a running work step on the plan card:\n * the Job Monitor's exact percent (`formatJobProgress`) once the job reports
 * progress, "running" before that. Shared by the video.generate,
 * image.generate, model3d.generate and model3d.processing (Blender) steps —
 * all watch the same `jobs.progress` column the Job Monitor reads (the
 * Blender step falls back to the processing job's own stage progress).
 */
/** Honest one-liner for a card, read from the job row: a queued job says where
 *  it stands in the queue instead of pretending to run, a running one shows its
 *  percent, and a finished one its terminal status. */
export function cardJobLine(job: {
  status: string;
  progress?: number;
  queuePosition?: number | null;
  notBeforeMs?: number | null;
  errorCode?: string | null;
}): string {
  if (job.status === "queued") {
    // A job parked behind a provider's quota is queued with a known resume
    // time: say when instead of "next in line", which reads as stuck.
    const wait = jobWaitLabel(job);
    if (wait) return `queued — ${wait}`;
    const ahead = job.queuePosition ?? 0;
    return ahead > 0
      ? `queued — ${ahead} job${ahead === 1 ? "" : "s"} ahead`
      : "queued — next in line";
  }
  if (job.status === "running") {
    const percent = job.progress ?? 0;
    // 5 % is the backend's "provider request started" mark, not a measurement.
    // Until the engine reports a real step the card says what is happening
    // instead of showing a number that does not move while it works.
    if (percent <= 5) return "running — starting";
    return `running — ${formatJobProgress(percent)}`;
  }
  return job.status;
}

/** The row's own reason for a parked job, under the badge: the badge says when
 *  it will retry, this says what the provider did. A queued card with neither
 *  reads as a job that is simply doing nothing. */
function JobWaitNote({ card }: { card: ResultCard }) {
  const wait = jobWaitReason({
    status: card.jobStatus,
    notBeforeMs: card.notBeforeMs,
    errorMessage: card.jobErrorMessage,
  });
  return wait ? <div className="studio-chat-card__wait">⏳ {wait}</div> : null;
}

function jobRunCommand(
  label: string,
  jobId: string,
  progress: number | null | undefined,
  job?: { status: string; queuePosition?: number | null; notBeforeMs?: number | null; errorCode?: string | null },
): string {
  const head = `${label} ${jobId.slice(0, 8)}…`;
  // With a job row in hand the line is exactly the card's line — no separate
  // "queued" wording to keep in sync with it.
  if (job) {
    return `${head} — ${cardJobLine({ ...job, progress: progress ?? undefined })}`;
  }
  return typeof progress === "number" && Number.isFinite(progress) && progress > 0
    ? `${head} — ${formatJobProgress(progress)}`
    : `${head} — running`;
}

export function videoJobCommand(
  jobId: string,
  progress: number | null | undefined,
  job?: { status: string; queuePosition?: number | null; notBeforeMs?: number | null; errorCode?: string | null },
): string {
  return jobRunCommand("video job", jobId, progress, job);
}

export function imageJobCommand(
  jobId: string,
  progress: number | null | undefined,
  job?: { status: string; queuePosition?: number | null; notBeforeMs?: number | null; errorCode?: string | null },
): string {
  return jobRunCommand("image job", jobId, progress, job);
}

export function model3dJobCommand(
  jobId: string,
  progress: number | null | undefined,
  job?: { status: string; queuePosition?: number | null; notBeforeMs?: number | null; errorCode?: string | null },
): string {
  return jobRunCommand("3D job", jobId, progress, job);
}

export function blenderJobCommand(
  jobId: string,
  progress: number | null | undefined,
  job?: { status: string; queuePosition?: number | null; notBeforeMs?: number | null; errorCode?: string | null },
): string {
  return jobRunCommand("blender job", jobId, progress, job);
}

/**
 * Real backend error message for a non-successful image job: the job's own
 * error_code/error_message (e.g. the provider's rejection reason) instead of a
 * generic "image job failed" line.
 */
export function presentImageJobFailure(status: string, job: JobInfo | null): string {
  if (status === "failed") {
    return (job ? presentJobFailure(job) : null) ?? "The image job failed without error details.";
  }
  if (status === "cancelled") return "image job cancelled before completion";
  if (status === "completed") return "image job completed without any output asset";
  return `image job ${status}`;
}

/** One post-run self-check (build/test/lint) result. */
export interface AutoCheckResult {
  label: string;
  ok: boolean;
  detail?: string;
  /** Exact command this check ran — the self-fix loop re-runs it. */
  command?: string;
  /** Captured failure output — the evidence the fix prompt shows. */
  failure?: string;
}

/** One self-check of the run the self-fix loop verifies. Green checks come
 *  along too: every check re-runs after each fix attempt, so a fix that
 *  breaks a previously-green check is caught immediately. */
export interface SelfFixCheck {
  label: string;
  checkCommand: string;
  ok: boolean;
  /** Evidence for red checks — the fix prompt shows it. */
  failure?: string;
}

/** Attempt budget for the self-fix loop before it hands back to the user. */
export const SELF_FIX_MAX_ATTEMPTS = 2;

/** Marker every fix-run task opens with. Rust's Autopilot self-fix watch uses
 *  the same prefix (`maintenance::FIX_TASK_PREFIX`) to tell a fix run apart
 *  from a user run — keep the two in sync. */
export const SELF_FIX_TASK_PREFIX = "Maintenance self-fix";

/** Task marker for the SECOND automatic pass — the one backoff retry a failed
 *  first pass earns. Rust's watch closes the automatic budget after a red
 *  retry (`maintenance::FIX_RETRY_TASK_PREFIX`) — keep the two in sync. It
 *  also matches SELF_FIX_TASK_PREFIX, which is why the watch checks it first. */
export const SELF_FIX_RETRY_TASK_PREFIX = "Maintenance self-fix retry";

/** Automatic passes budgeted per problem: the first pass plus one backoff
 *  retry that starts on the NEXT Autopilot scan — the scan gap is the
 *  backoff; a failed pass is never retried inline. After a failed retry the
 *  manual Fix card button is the only way forward. */
export const SELF_FIX_MAX_AUTO_PASSES = 2;

/** Follow-up pass after `spentPass` failed: 1 → 2 (the single backoff retry),
 *  capped at SELF_FIX_MAX_AUTO_PASSES so the automatic budget can never loop. */
export function nextSelfFixPass(spentPass: number): number {
  return Math.min(spentPass + 1, SELF_FIX_MAX_AUTO_PASSES);
}

/** One row of the green/red re-check summary. `detail` is clamped evidence
 *  for red rows; green rows stay silent even if an old failure is recorded. */
export interface RecheckRow {
  label: string;
  ok: boolean;
  detail: string | null;
}

export interface RecheckSummary {
  rows: RecheckRow[];
  green: number;
  red: number;
  allGreen: boolean;
  verdict: string;
}

/** Green/red re-check summary for a self-fix round: every check (green ones
 *  too — a fix can break them) with its verdict, plus the short headline the
 *  card shows next to the rollback button. */
export function recheckSummary(checks: SelfFixCheck[]): RecheckSummary {
  const rows: RecheckRow[] = checks.map((check) => {
    const raw = !check.ok ? (check.failure ?? "").trim() : "";
    return {
      label: check.label,
      ok: check.ok,
      detail: raw ? (raw.length > 160 ? `${raw.slice(0, 160)}\u2026` : raw) : null,
    };
  });
  const green = rows.filter((row) => row.ok).length;
  const red = rows.length - green;
  return {
    rows,
    green,
    red,
    allGreen: rows.length > 0 && red === 0,
    verdict:
      rows.length === 0
        ? "no checks recorded"
        : red === 0
          ? "all green"
          : `${red} still red`,
  };
}

/** The green/red re-check summary card body shared by every self-fix card:
 *  one row per check (✅/❌) with the failure evidence inline. */
export function RecheckSummaryCard({ checks }: { checks: SelfFixCheck[] }) {
  const summary = recheckSummary(checks);
  return (
    <div
      className={`studio-chat-card__recheck studio-chat-card__recheck--${summary.allGreen ? "green" : "red"}`}
    >
      <div className="studio-chat-card__recheck-head">
        <span className="studio-chat-card__recheck-title">Re-check summary</span>
        <span className="studio-chat-card__recheck-verdict">{summary.verdict}</span>
      </div>
      <ul className="studio-chat-card__recheck-list">
        {summary.rows.map((row) => (
          <li
            key={row.label}
            className={`studio-chat-card__recheck-row studio-chat-card__recheck-row--${row.ok ? "ok" : "fail"}`}
          >
            <span aria-hidden>{row.ok ? "✅" : "❌"}</span>
            <span className="studio-chat-card__recheck-label">{row.label}</span>
            {row.detail && (
              <span className="studio-chat-card__recheck-detail">{row.detail}</span>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Suggested next steps for an escalated Fix card whose fix budget ran out:
 *  one-click rollback first (when a checkpoint exists), then the manual
 *  paths. `canFix` is false when the project opted out of self-editing —
 *  then the code-agent step becomes a plain re-check step. */
export function fixNextSteps(
  checks: SelfFixCheck[],
  rollback: { sha: string } | null | undefined,
  canFix = true,
): string[] {
  const labels =
    checks
      .filter((check) => !check.ok)
      .map((check) => check.label)
      .join(", ") || "the failing checks";
  const steps: string[] = [];
  if (rollback) {
    steps.push(
      `Roll back to checkpoint ${rollback.sha.slice(0, 8)} to restore the pre-fix state — one click, nothing kept from the fix passes.`,
    );
  }
  steps.push(
    `Fix ${labels} by hand — the evidence above is the latest, straight from the check output.`,
  );
  steps.push(
    canFix
      ? "Click Fix with code agent for one more pass once you have changed something, or re-run the checks from the Code workspace to confirm your fix."
      : "Re-run the checks from the Code workspace to confirm your fix — or allow self-editing in Settings to let the code agent try again.",
  );
  return steps;
}

/** Escalation block for a Fix card whose fix budget ran out: the latest
 *  failure evidence per red check (the re-check overwrote it last), then the
 *  concrete suggested next steps. */
export function FixEscalationCard({
  checks,
  rollback,
  canFix = true,
}: {
  checks: SelfFixCheck[];
  rollback?: { sha: string; label: string };
  canFix?: boolean;
}) {
  const red = checks.filter((check) => !check.ok);
  const steps = fixNextSteps(checks, rollback, canFix);
  return (
    <div className="studio-chat-card__escalation">
      <div className="studio-chat-card__escalation-head">
        ⚠️ Needs you — the fix budget ran out
      </div>
      {red.map((check) => (
        <div key={check.label} className="studio-chat-card__escalation-evidence">
          <div className="studio-chat-card__escalation-label">
            Latest failure evidence — {check.label} ({check.checkCommand})
          </div>
          <pre className="studio-chat-card__escalation-pre">
            {(check.failure ?? "no output captured").trim()}
          </pre>
        </div>
      ))}
      <div className="studio-chat-card__escalation-steps">
        <div className="studio-chat-card__escalation-steps-title">What to do next</div>
        <ol className="studio-chat-card__escalation-list">
          {steps.map((step) => (
            <li key={step}>{step}</li>
          ))}
        </ol>
      </div>
    </div>
  );
}

/** Whether red post-run checks start the self-fix loop by themselves instead
 *  of leaving the manual Fix card. The Settings option ("Auto-fix failing
 *  checks" — `autopilot.autoSelfFix`) is the only switch: the Autopilot
 *  master switch gates the scheduled scans (types/autopilot.ts), not this
 *  immediate loop. */
export function shouldAutoSelfFix(
  settings: { autopilot?: { autoSelfFix?: boolean } } | null | undefined,
  allowCodeEdits: boolean,
  projectAllowsSelfEdit = true,
): boolean {
  return Boolean(settings?.autopilot?.autoSelfFix) && allowCodeEdits && projectAllowsSelfEdit;
}

/** When the Unity re-check reads a console that never refreshed, its verdict
 *  may be stale — say so instead of blaming the fix. The automatic compile
 *  trigger makes this rare; the hint only fires when the trigger saw no
 *  refresh AND the output is identical to the previous failure. */
export function unityStaleHint(
  report: Pick<UnityVerifyReport, "source" | "output" | "refreshed">,
  previousFailure: string | undefined,
): string | null {
  if (report.source !== "console" || report.refreshed) return null;
  if (previousFailure === undefined || report.output !== previousFailure) return null;
  return " — Unity has not recompiled (the automatic trigger saw no refresh) — open the Editor once, then re-check";
}

/** Tail of a failed command's output — the fix prompt's evidence. */
export function failureText(result: CommandRunResult): string {
  const raw = [result.spawnError ? `spawn failed — ${result.spawnError}` : "", result.stderr, result.stdout]
    .filter(Boolean)
    .join("\n")
    .trim();
  return raw.length > 4000 ? raw.slice(-4000) : raw;
}

/** Task prompt for one self-fix attempt: what is red (with evidence), and
 *  which green checks must stay green. */
export function selfFixTask(checks: SelfFixCheck[], attempt: number, pass = 1): string {
  const red = checks.filter((check) => !check.ok);
  const green = checks.filter((check) => check.ok);
  const prefix = pass >= 2 ? SELF_FIX_RETRY_TASK_PREFIX : SELF_FIX_TASK_PREFIX;
  const report = red
    .map(
      (check) =>
        `### ${check.label} (command: ${check.checkCommand})\n${(check.failure ?? "no output captured").trim()}`,
    )
    .join("\n\n");
  return [
    `${prefix} (attempt ${attempt}): the previous ${pass >= 2 ? "fix pass" : "run"} left failing checks in this project.`,
    "Make the smallest change that turns every red check below green WITHOUT breaking the checks listed under \"must stay green\" — all of them re-run after your changes. Fix the real cause — do not delete or weaken tests, skip lint rules, or silence errors.",
    "Read and write project files as needed; run the check commands yourself with run_command to confirm the fix.",
    ...(checks.some((check) => check.checkCommand === UNITY_CHECK_COMMAND)
      ? [
          "The Unity console checks (command unity://console) come from Unity's own compiler — fix the C# their errors point at. You cannot run unity://console yourself; it is verified automatically after your run (a real Unity compile, or the Editor's console).",
        ]
      : []),
    ...(green.length > 0
      ? [
          `### Must stay green\n${green
            .map((check) => `- ${check.label} (command: ${check.checkCommand})`)
            .join("\n")}`,
        ]
      : []),
    report,
  ].join("\n\n");
}

/**
 * Green/red badge line for the dashboard chat after the auto build/test run:
 * one ✅/❌ chip per check plus a short verdict. Empty when nothing ran.
 */
export function checksBadgeLine(checks: AutoCheckResult[]): string {
  if (checks.length === 0) return "";
  const chips = checks.map(
    (check) => `${check.ok ? "✅" : "❌"} ${check.label}${check.detail ? ` (${check.detail})` : ""}`,
  );
  const allGreen = checks.every((check) => check.ok);
  return `**Auto checks:** ${chips.join(" · ")} — ${allGreen ? "all green" : "needs attention"}`;
}

/** Classify one command result into the badge's ok/detail pair. */
export function checkDetail(result: CommandRunResult): { ok: boolean; detail: string } {
  const seconds = `${Math.max(1, Math.round(result.durationMs / 1000))}s`;
  if (result.spawnError) return { ok: false, detail: `spawn failed — ${result.spawnError}` };
  if (result.timedOut) return { ok: false, detail: `timed out after ${seconds}` };
  if (result.exitCode === 0) return { ok: true, detail: seconds };
  return { ok: false, detail: `exit ${result.exitCode ?? "?"} in ${seconds}` };
}

/** Context-aware follow-up hint for a failed code generation. A local
 *  "model not found" gets an `ollama pull` hint; cloud quota/503 errors get
 *  the cloud hint — never blame Gemini for a local runtime problem. */
export function codeFailureHint(error: string): string {
  const lower = error.toLowerCase();
  const model = error.match(/model '([^']+)'/i)?.[1] ?? "your model";
  if (lower.includes("local") && (lower.includes("not found") || lower.includes("not installed"))) {
    return `(The model isn't installed on your local runtime — run \`ollama pull ${model}\` in a terminal, or pick an installed model in the Model dropdown / ⚙️ AI Settings.)`;
  }
  if (lower.includes("503") || lower.includes("quota") || lower.includes("rate limit")) {
    return "(A working model is needed for code — check ⚙️ AI Settings → Test. Free cloud models sometimes return 503; try again.)";
  }
  return "(A working model is needed for code — check ⚙️ AI Settings → Test.)";
}

/** Last autopilot notice posted to the chat — a persistent problem must not
 *  re-post on every dashboard mount or interval tick. Session-scoped on
 *  purpose (module state survives remounts, resets on app restart). */
let lastAutopilotNotice = "";

/** Which code run the Autopilot self-fix watch already started a fix run for —
 *  one automatic pass per run, session-scoped like the notice dedupe. */
let autoSelfFixRunId = "";

/** Job id carried by an image-job failure — enables the Retry now button. */
function imageJobIdOf(error: unknown): string | undefined {
  const jobId = (error as { jobId?: unknown } | null)?.jobId;
  return typeof jobId === "string" && jobId ? jobId : undefined;
}

function MdSpans({ spans }: { spans: MdSpan[] }) {
  return (
    <>
      {spans.map((span, i) =>
        span.type === "bold" ? (
          <strong key={i}>{span.value}</strong>
        ) : span.type === "code" ? (
          <code key={i} className="studio-chat__md-code">{span.value}</code>
        ) : span.type === "italic" ? (
          <em key={i}>{span.value}</em>
        ) : (
          <span key={i}>{span.value}</span>
        ),
      )}
    </>
  );
}

/** Renders a reply as Freebuff-style Markdown (safe data structures, no HTML). */
function MarkdownText({ text }: { text: string }) {
  const blocks = useMemo(() => parseMarkdown(text), [text]);
  return (
    <div className="studio-chat__md">
      {blocks.map((block, bi) =>
        block.type === "code" ? (
          <pre key={bi} className="studio-chat__md-pre">{block.content}</pre>
        ) : (
          <div key={bi}>
            {block.lines.map((line, li) =>
              line.type === "heading" ? (
                <div key={li} className={`studio-chat__md-h studio-chat__md-h${Math.min(line.level, 4)}`}>
                  <MdSpans spans={line.spans} />
                </div>
              ) : line.type === "bullet" ? (
                <div key={li} className="studio-chat__md-li">
                  <span className="studio-chat__md-marker">•</span>
                  <MdSpans spans={line.spans} />
                </div>
              ) : line.type === "numbered" ? (
                <div key={li} className="studio-chat__md-li">
                  <span className="studio-chat__md-marker">{line.n}.</span>
                  <MdSpans spans={line.spans} />
                </div>
              ) : (
                <div key={li}>
                  <MdSpans spans={line.spans} />
                </div>
              ),
            )}
          </div>
        ),
      )}
    </div>
  );
}

const CODE_LANGUAGES: { match: RegExp; ext: string; label: string }[] = [
  { match: /c#|csharp|unity|monobehaviour/i, ext: "cs", label: "C# (Unity / .NET)" },
  { match: /python|django|flask|\bpy\b/i, ext: "py", label: "Python" },
  { match: /flutter|\bdart\b/i, ext: "dart", label: "Dart (Flutter)" },
  { match: /kotlin|android app/i, ext: "kt", label: "Kotlin (Android)" },
  { match: /\bswift\b|\bios\b/i, ext: "swift", label: "Swift (iOS)" },
  { match: /typescript|\btsx\b|react/i, ext: "ts", label: "TypeScript" },
  { match: /javascript|\bnode\b/i, ext: "js", label: "JavaScript" },
  { match: /\bhtml\b|website|web page|web app/i, ext: "html", label: "HTML (web)" },
  { match: /\brust\b/i, ext: "rs", label: "Rust" },
  { match: /\bjava\b(?!script)/i, ext: "java", label: "Java" },
  { match: /\bgo\b|golang/i, ext: "go", label: "Go" },
  { match: /\bc\+\+|\bcpp\b/i, ext: "cpp", label: "C++" },
];

function detectLanguage(text: string): { ext: string; label: string } {
  for (const lang of CODE_LANGUAGES) {
    if (lang.match.test(text)) return { ext: lang.ext, label: lang.label };
  }
  return { ext: "js", label: "JavaScript (default)" };
}

const QUALITY_LABEL: Record<string, string> = {
  draft: "Draft (fast)",
  standard: "Standard",
  high: "AAA High",
};

const INTENT_LABEL: Record<string, string> = {
  image: "Image only",
  video: "Video only",
  model3d: "Direct 3D (text-to-3D)",
  full_pipeline: "Full pipeline (concept → 3D → optimize)",
  asset_pack: "Complete asset pack (image → 3D; you choose autonomous or review-each-step)",
  full_game: "Full game, one prompt (design → code → assets → engine)",
  code: "Code / App (any language)",
  chat: "Question / advice",
};

const QUICK_PROMPTS = [
  "Make a neon sports car, AAA quality — full pipeline",
  "Just one concept image: cyberpunk muscle car",
  "A short video: neon car racing through the city",
  "Rugged sci-fi crate 3D asset for my game",
];

const AGENT_EXAMPLE_PROMPTS = [
  "Create a realistic medieval wooden treasure chest",
  "One image: a low-poly pine tree for a mobile game",
  "An enemy creature concept for a horror game",
  "Direct 3D model: a game-ready stone axe",
  "Just a video: a misty forest at dawn",
];

const MIDJOURNEY_EXAMPLE_PROMPTS = [
  "A neon sports car, AAA quality, photoreal, cinematic",
  "Cyberpunk street bike, neon reflections, wide angle",
  "Sunset drive along the coast, moody lighting",
];

const CHAT_EXAMPLE_PROMPTS = [
  "Explain ECS architecture for a racing game",
  "Write a C# car controller with drift for Unity",
  "Brainstorm 5 mission ideas for a car heist game",
];

const MIDJOURNEY_USER_HINT_CALLOUT = "You can message me in any language — I auto-detect whether you want a quick chat answer or a real work order, then handle it.";

const AGENT_MODE_LABEL = "Agent";
const CODEX_MODE_LABEL = "Codex";
const MIDJOURNEY_MODE_LABEL = "Midjourney";
const modeOptions = [
  { id: "agent", label: AGENT_MODE_LABEL },
  { id: "codex", label: CODEX_MODE_LABEL },
  { id: "midjourney", label: MIDJOURNEY_MODE_LABEL },
];

const AGENT_WELCOME =
  "## Your next idea starts here\nAsk a question, attach a reference, or describe what to build. One prompt is enough — I choose the workflow, tools and models for you.\n\n- **Understand:** images, PDFs, code and documents can be attached to a message.\n- **Create:** images, video, 3D assets, Blender-ready meshes, complete games and applications.\n- **Work in your project:** inspect, debug, modify and verify real files when a project is open.\n- **Stay in control:** review generated output, file edits and every paid or destructive step.\n\nWrite in any language. Connect a local model or your own provider in AI Settings.";

const MIDJOURNEY_SYSTEM_PROMPT =
  "You are Nexora AI — the built-in all-rounder agent of Nexora Studio. You can create Midjourney prompts and Midjourney-ready image generation plans, and you can guide users through the whole app: images, videos, 3D, Blender, Unity, and code. You answer in markdown: short intro, then clear steps. You never lecture. You always reply in the same language the user used.";

const CHAT_SYSTEM_PROMPT =
  "You are Nexora AI — the built-in all-rounder agent of Nexora Studio. You help users build ANY application: games, desktop apps, web apps, mobile apps (Android/iOS), scripts, tools — in any language/framework, plus the app's own AI asset generation (image/video/3D, Blender, Unity deployment). Personality: like a top-tier AI coding agent — confident, warm, and concise; never preachy, never repetitive.\n" +
  "Formatting rules: always answer in Markdown — one short intro line, then bullets or numbered steps; use \`inline code\` for file/identifier names and fenced \`\`\`csharp code blocks for code. Keep answers tight: no filler, no re-stating the question.\n" +
  "Language rule (STRICT): detect the language AND script of the user's last message — English, Roman Urdu (Latin-script Urdu), Urdu (اردو script), Arabic, Hindi, Chinese, Spanish, French, German, Turkish, Indonesian, or any other — and reply ONLY in that exact language and script. Roman Urdu in → Roman Urdu out (never substitute اردو script, never English). English in → English out. Mixed Roman-Urdu-English (Hinglish/Urdlish) in → same mixed style out. This rule overrides every other formatting or style instruction.\n" +
  "You can help with Unity/C#, game design, shaders, Blender, asset pipelines, and using this app itself.\n" +
  "End substantive answers with a short 'Next steps:' list — written in the user's language — of 1-3 concrete suggestions.";

import {
  describeEditorApiRefs,
  findEditorApiRefs,
  GAME_DESIGN_SYSTEM,
  GAME_FILE_SPECS,
  gameFileSystemPrompt,
  gameFileUserPrompt,
  gamePassLabel,
  parseSingleGeneratedFile,
  runGameBuilderCall,
  UNITY_GAME_KIT,
  UNITY_URP_UPGRADE_KIT,
  type GeneratedGameFile,
} from "../services/unityGameBuilder";
import { buildGraphicsReport, formatGraphicsReport } from "../services/graphicsReport";
import { buildSceneLook } from "../services/gamePreview";
import type { SceneLook } from "../services/gamePreview";
import { GamePreviewPanel } from "../components/GamePreviewPanel";
import { UnityLauncherCard } from "../components/UnityLauncherCard";

/**
 * Split a multi-file code response into `// FILE: <path>` blocks. Exported
 * for unit tests — the full-game pipeline depends on this parsing.
 */
export function parseGeneratedFiles(content: string): { fileName: string; content: string }[] {
  const lines = content.replace(/\r\n/g, "\n").split("\n");
  const files: { fileName: string; content: string }[] = [];
  let current: { fileName: string; lines: string[] } | null = null;
  for (const line of lines) {
    const marker = line.match(/^\/\/\s*FILE:\s*(\S+)\s*$/i);
    if (marker) {
      if (current) files.push({ fileName: current.fileName, content: current.lines.join("\n") });
      current = { fileName: marker[1], lines: [] };
    } else if (current) {
      current.lines.push(line);
    }
  }
  if (current) files.push({ fileName: current.fileName, content: current.lines.join("\n") });
  return files
    .map((file) => ({
      fileName: file.fileName,
      content: file.content.replace(/^```[a-z]*\s*/i, "").replace(/```\s*$/, "").trim(),
    }))
    .filter((file) => file.content.length > 0);
}

const newId = () => `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;

const detectCategory = (subject: string): { profile: Model3dProcessingProfile; unity: string } => {
  const lower = subject.toLowerCase();
  const vehicle = /car|vehicle|bike|truck|motorcycle|sports car|supercar|muscle car/.test(lower);
  return vehicle ? { profile: "vehicle", unity: "Vehicle" } : { profile: "generic", unity: "Prop" };
};

const terminal = (status: string) => status === "completed" || status === "failed" || status === "cancelled";

/** One message of a streamed reply, mirroring `llm::ChatStreamEvent`. */
export type ChatStreamEvent =
  | { type: "delta"; text: string }
  | {
      type: "done";
      content: string;
      provider: string;
      model: string;
      isFallback: boolean;
      fallbackFrom: string | null;
      smartAuto: boolean;
    }
  | { type: "recovering"; from: string; to: string; model: string; reason: string }
  | { type: "error"; message: string; provider: string; errorType: string };

/**
 * Ask for a reply token by token, so text appears while the model is still
 * answering. `onDelta` receives the text accumulated so far.
 *
 * Every provider still answers: the backend streams where the API supports it
 * and sends a single delta when the server replies without a stream; when the
 * command itself fails before any text (or the backend predates streaming) this
 * falls back to the blocking call. A failure *after* text has arrived is thrown
 * as-is — the caller keeps what is already on screen instead of re-asking.
 */
/** The stream the Stop button aborts; null when no reply is in flight. */
let activeRunId: string | null = null;
let activeRunStopped = false;

/** Abort the reply currently streaming, if any. */
export function stopActiveChatStream(): boolean {
  if (!activeRunId) return false;
  activeRunStopped = true;
  void invoke("cancel_llm_run", { runId: activeRunId }).catch(() => {});
  return true;
}

/** Is a reply streaming right now? Drives the composer's Stop control. */
export function chatStreamInFlight(): boolean {
  return activeRunId !== null;
}

export async function invokeChatStream(
  messages: ChatMessage[],
  maxTokens: number,
  temperature: number,
  onDelta: (accumulated: string) => void,
  images: ChatImage[] = [],
  onRecovery?: (notice: { from: string; to: string; model: string; reason: string }) => void,
): Promise<ChatResponse & { content: string }> {
  const channel = new Channel<ChatStreamEvent>();
  const runId = `run-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
  activeRunId = runId;
  activeRunStopped = false;
  let accumulated = "";
  let done: Extract<ChatStreamEvent, { type: "done" }> | null = null;
  channel.onmessage = (event) => {
    if (event.type === "delta") {
      // Stopped means stopped: late deltas must not keep growing the bubble.
      if (activeRunStopped) return;
      accumulated += event.text;
      onDelta(accumulated);
    } else if (event.type === "recovering" && !accumulated) {
      // Only before any text: a switch after a partial reply would overwrite
      // what the user can already read.
      onRecovery?.(event);
    } else if (event.type === "done") {
      done = event;
    }
  };
  try {
    await invoke("llm_chat_stream_command", {
      messages,
      maxTokens,
      temperature,
      ...(images.length ? { images } : {}),
      runId,
      onEvent: channel,
    });
  } catch (err) {
    if (activeRunStopped) {
      // A stopped turn keeps the text that already arrived; it is not a
      // failure and must not trigger the blocking retry.
      return {
        content: accumulated,
        model: "",
        provider: "",
        tokensUsed: null,
        finishReason: "cancelled",
        isFallback: false,
        fallbackFrom: null,
        smartAuto: false,
      };
    }
    if (accumulated) throw err;
    // An image turn already went through the vision-first chain. Retrying the
    // same turn through the blocking path can reach a text-only endpoint that
    // cannot accept images; surface the real vision-provider error instead.
    if (images.length) throw err;
    return invokeChatGuarded(messages, maxTokens, temperature, images);
  } finally {
    if (activeRunId === runId) activeRunId = null;
  }
  if (!done) {
    return {
      content: accumulated,
      model: "",
      provider: "",
      tokensUsed: null,
      finishReason: null,
      isFallback: false,
      fallbackFrom: null,
      smartAuto: false,
    };
  }
  const finished: Extract<ChatStreamEvent, { type: "done" }> = done;
  return {
    content: finished.content,
    model: finished.model,
    provider: finished.provider,
    tokensUsed: null,
    finishReason: null,
    isFallback: finished.isFallback,
    fallbackFrom: finished.fallbackFrom,
    smartAuto: finished.smartAuto === true,
  };
}

/**
 * `llm_chat_command` wrapper that guards against EMPTY content. Free Gemini
 * models can return `""` when the token budget cuts them off before the first
 * token lands (verified live: a 10-token budget yielded empty content with
 * finishReason MAX_TOKENS). Retries ONCE with a 4× budget, then returns
 * whatever came back so each caller's own fallback (default subject,
 * listing-only context) still handles the worst case.
 */
export async function invokeChatGuarded(
  messages: ChatMessage[],
  maxTokens: number,
  temperature: number,
  images: ChatImage[] = [],
): Promise<ChatResponse & { content: string }> {
  const call = (tokens: number) =>
    invoke<ChatResponse & { content: string }>("llm_chat_command", {
      messages,
      maxTokens: tokens,
      temperature,
      ...(images.length ? { images } : {}),
    });
  const attempt = async () => {
    const response = await call(maxTokens);
    if (response.content && response.content.trim().length > 0) return response;
    return call(Math.max(maxTokens * 4, 1200));
  };
  try {
    return await attempt();
  } catch (err) {
    // Offline-engine recovery: when the LOCAL engine (llama-server / Ollama)
    // died mid-session, restart it once (idempotent) and retry before giving
    // up — "offline models kabhi fail ho jate hain" was a dead engine with no
    // recovery path. Cloud failures never match and rethrow unchanged.
    if (!isLocalEngineTransportError(err)) throw err;
    await localAiStart().catch(() => undefined);
    return attempt();
  }
}

/** True when a chat failure is a loopback-engine transport error — the local
 *  AI engine is dead or mid-restart. The error text carries the loopback URL,
 *  so cloud failures (which also say "error sending request") never trigger
 *  engine recovery. */
export function isLocalEngineTransportError(error: unknown): boolean {
  const message = error instanceof Error
    ? error.message
    : typeof error === "string"
      ? error
      : "";
  const loopback = /\b127\.0\.0\.1\b|localhost|\[::1\]/i.test(message);
  const transport =
    /(error sending request|connection refused|connection reset|failed to fetch|transport error|socket hang up|actively refused)/i.test(message);
  return loopback && transport;
}

/**
 * One readable message for a failed chat turn.
 *
 * The backend already writes a complete explanation when it recovered a route
 * or when no route could take an image, so that text is shown verbatim — adding
 * "the model call failed" or a "pick another model" hint on top of it would
 * contradict what actually happened. Bare transport/provider errors still get
 * the context that makes them actionable.
 */
export function chatFailureText(raw: string, hasImages: boolean): string {
  const trimmed = raw.trim();
  if (
    /^I received your image, but no configured AI model can analyze images/i.test(trimmed) ||
    /^Every suitable AI model failed/i.test(trimmed)
  ) {
    return trimmed;
  }
  const body = `The model call failed: ${trimmed}`;
  if (hasImages) {
    return `${body}\n🖼️ Image analysis needs a working vision model (Gemini, OpenAI or Claude). Image turns are routed to one automatically — a text-only endpoint is never sent your image.`;
  }
  if (/not reachable|runtime/i.test(trimmed)) {
    return `${body}\n🏠 Your offline engine isn't running — open ⚙️ AI Settings and click 🚀 Set up offline AI once; after that I chat fully offline.`;
  }
  return `${body}\nEvery compatible configured model was tried. Check that provider's key and quota in ⚙️ AI Settings, or open Diagnostics for the details.`;
}

export const FILE_CITATION_MARKER = "📄 **Read for this answer:**";

/** Common Urdlish/Urdu words written in Latin script (Roman Urdu markers). */
const ROMAN_URDU_MARKERS = /\b(kia|kya|hai|hein|hain|he|hena|hal|kaisa|kaise|ap|aap|tum|mera|meri|tera|kitna|kitni|acha|achha|nahi|nahin|batao|bata|chalo|chalega|theek|thik|shukriya|salam|assalam|kahan|kab|kyun|kyu|abhi|aur|main|mein|me|hum|yeh|ye|woh|wo|kuch|zara|pehle|baad|liye|wala|wali|karo|kar|karna|kare|laga|lagta|deko|dedo|dena|chahiye|chahta|chahte|psand|pasand)\b/i;
export const ROMAN_URDU_INSTRUCTION =
  "LANGUAGE OVERRIDE (highest priority): the user is writing Roman Urdu (Urdu in Latin script). You MUST reply ONLY in Roman Urdu (Latin-script Urdu + common English loanwords), NEVER in Urdu/Arabic script and NEVER in plain English. This overrides all other style rules.";
/** True when the user's text looks like Roman Urdu (Latin-script Urdu). */
export function looksLikeRomanUrdu(text: string): boolean {
  if (!text.trim()) return false;
  const markerCount = text.match(new RegExp(ROMAN_URDU_MARKERS, "gi"))?.length ?? 0;
  if (markerCount === 0) return false;
  // Pure-English sentences that legitimately contain markers like "he" or
  // "me" still read English — require either 2+ markers or a strong marker.
  const strong = /\b(kia|kya|hein|hain|hena|hal|kaisa|kaise|kitna|kitni|nahi|nahin|batao|chahiye|kaisi|kahan|shukriya|salam|assalam|kaisay)\b/i;
  return markerCount >= 2 || strong.test(text);
}

/**
 * Smalltalk / simple-question detector: greetings, one-liner questions and
 * chit-chat skip the plan-interpreter LLM call (and the work timeline) and
 * go straight to chat — the agent answers directly like a normal chatbot.
 * Work orders (make/generate/fix…) still get the full pipeline treatment.
 */
/**
 * Whether a message needs the planner at all.
 *
 * The planner is a full model round trip with a 25 s ceiling, and everything it
 * can decide for a message with no work words is "chat". Those skip it and go
 * straight to the answer, which is what makes a plain question feel instant.
 * Work words keep the planner: they need an intent, a subject and a quality.
 */
export function needsPlanning(text: string): boolean {
  const t = text.trim();
  // An order is an order wherever the work word sits in it.
  if (
    /^(make|create|generate|build|draw|render|write|banao|bana|banado|likho|fix|add|remove|update|edit|run|test|deploy|install|convert|optimize)\b/i.test(
      t,
    )
  ) {
    return true;
  }
  // A question about work is still a question: "kya tum video bana sakte ho?"
  // asks what the agent can do, it does not order a video. Answer it directly.
  if (
    /\?\s*$/.test(t) ||
    /^(what|why|how|when|where|who|which|can|could|do|does|did|is|are|should|kya|kia|kaise|kaisa|kyun|kyu|tum|aap|mujhy|mujhe)\b/i.test(
      t,
    )
  ) {
    return false;
  }
  // Anything else that names work still needs an intent, a subject and a quality.
  return /\b(make|create|generate|build|image|picture|video|3d|model|asset|pack|pipeline|game|code|script|file)\b/i.test(
    t,
  );
}

/**
 * Whether a chat question needs the project's own code in front of the model.
 *
 * Reading it is two extra steps — a listing plus a second model call that picks
 * the files — so a question that names nothing code-shaped ("tum kaise ho?")
 * is answered without them and lands sooner.
 */
export function mentionsProjectFiles(text: string): boolean {
  return /\b(code|file|files|script|scripts|class|function|method|variable|compile|error|bug|fix|unity|blender|project|assets?|api|database|schema)\b|\.(cs|ts|tsx|py|rs|js|json|md)\b|line\s*\d+/i.test(
    text,
  );
}

export function isSmallTalk(text: string): boolean {
  const t = text.trim().toLowerCase();
  if (!t || t.length > 90) return false;
  // Any creation/work words means it's a task — never smalltalk.
  if (/\b(make|create|generate|build|banao|bana|banado|banana|design|write|likho|likh|fix|update|edit|refactor|code|script|image|picture|photo|video|clip|3d|model|asset|pack|pipeline|deploy|unity|blender|explain|architecture|tutorial|optimize|convert|install)\b/.test(t)) return false;
  const words = t.split(/[^a-z0-9']+/i).filter(Boolean);
  if (words.length === 0) return false;
  const smalltalk = /^(hi+|hey+|hello+|yo+|sup|salam|assalam(,o,alaikum|o,alaikum|ualaikum)?|asalam(,o,alaikum)?|aoa|namaste|hola|greets|greetings|good(morning|afternoon|evening|night)?)\b/i;
  const smallQ = /^(how|what)\b/.test(t)
    && /\b(are|is|was)\b/.test(t)
    && /\b(you|u|it|this|that|everything|life|your|day|things)\b/.test(t)
    || /^(kaise|kaisa|kaisay|kya|kia)\b/.test(t) && words.length <= 6
    || /^(thanks?|thank,?you|shukriya|bye|ok(ay)?|nice|great|cool|awesome)\b/.test(t);
  return smalltalk.test(t) || smallQ || words.length <= 3;
}

/**
 * Citation footer for a chat answer: the project files whose contents were
 * actually injected into the model's context for this reply. Empty when the
 * answer used no files. Lives inside the message text, so it persists with
 * chat history; stripFileCitations removes it before text re-enters context.
 */
export function formatFileCitations(files: string[]): string {
  if (!files.length) return "";
  const unique = [...new Set(files)].slice(0, 8);
  return `\n\n${FILE_CITATION_MARKER} ${unique.map((rel) => `\`${rel}\``).join(", ")}`;
}

/** Drop the citation footer (and anything after it) before re-sending an
 *  assistant message to the model as conversation context. */
export function stripFileCitations(text: string): string {
  const i = text.lastIndexOf(FILE_CITATION_MARKER);
  if (i === -1) return text;
  return text.slice(0, i >= 2 ? i - 2 : i).trimEnd();
}

export type ChatMode = "agent" | "codex" | "midjourney";

/** True when a restored card points at an asset the open project no longer
 *  has. Chat history keeps its ready cards forever; the asset behind one can
 *  be deleted from the Assets page long after the card was written. */
export function cardAssetGone(
  card: { assetId?: string },
  missingAssetIds: readonly string[],
): boolean {
  return typeof card.assetId === "string" && missingAssetIds.includes(card.assetId);
}

/** A card as it comes back from saved history. `busy` never survives a
 *  restart: it only tracks a click in the current session, and a crash in the
 *  middle of a chain would otherwise leave the card's actions disabled for
 *  good (an approved image's Continue to 3D could never be clicked again). */
export function restoredCard(raw: unknown): ResultCard | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  return { ...(raw as ResultCard), busy: false };
}

/** The distinct asset ids restored cards address — the payload of the
 *  existence check that runs right after a history load. Legacy chat rows and
 *  cards without an asset (code, maintenance, plain replies) contribute
 *  nothing. */
export function uniqueCardAssetIds(messages: { card?: unknown }[]): string[] {
  const ids = messages
    .map((message) => (message.card as { assetId?: unknown } | null | undefined)?.assetId)
    .filter((id): id is string => typeof id === "string" && id.length > 0);
  return [...new Set(ids)];
}

/** The job row a card mirrors. Once the Blender processing job exists the card
 *  follows that one (its badge and Cancel button already do), else the
 *  generation job. */
export function cardJobId(card: ResultCard): string | null {
  return card.processingJobId ?? card.jobId ?? null;
}

/** How many restored cards are re-read against their job rows on load. A long
 *  thread can hold dozens of finished cards; the stale ones are the working
 *  ones, and re-reading more than this many rows on startup is not worth it. */
const MAX_RECONCILED_CARDS = 20;

/** Re-read one restored card's live state from its job row.
 *
 *  A saved card is the only place its turn's state survives a restart, so its
 *  `jobStatus`/`queuePosition` can be hours stale: the job may have finished,
 *  failed or been swept while the app was closed. Nothing here may claim a state
 *  the row does not have — `job === null` means the row is gone, and the card
 *  says so instead of showing a queue position it can no longer justify. */
export function reconcileCardWithJob(card: ResultCard, job: JobInfo | null): ResultCard {
  if (!job) {
    return {
      ...card,
      status: "error",
      jobStatus: "unknown",
      jobProgress: undefined,
      queuePosition: null,
      notBeforeMs: null,
      jobErrorCode: "JOB_ROW_MISSING",
      jobErrorMessage: null,
      busy: false,
      error:
        "This job is no longer in the project's job history, so its outcome is unknown. Ask again if you still need the asset.",
    };
  }
  const live: ResultCard = {
    ...card,
    jobStatus: job.status,
    jobProgress: job.progress,
    queuePosition: job.queuePosition,
    notBeforeMs: job.notBeforeMs,
    jobErrorCode: job.errorCode,
    jobErrorMessage: job.errorMessage,
    busy: false,
  };
  switch (job.status) {
    case "completed":
      return {
        ...live,
        status: card.status === "approved" ? "approved" : "ready",
        queuePosition: null,
        notBeforeMs: null,
        error: undefined,
      };
    case "failed":
      return {
        ...live,
        status: "error",
        error: job.errorMessage ?? card.error ?? "The job failed.",
      };
    case "cancelled":
      return {
        ...live,
        status: "error",
        queuePosition: null,
        notBeforeMs: null,
        error: "Cancelled before it finished.",
      };
    default:
      return { ...live, status: "working" };
  }
}

/** Actions of an image or 3D card — Approve, Make a 3D asset from this,
 *  Continue to 3D, Send to Unity. Approving an image does not dead-end the
 *  card: it keeps Continue to 3D, so the approved concept can still become a
 *  model. A card whose asset is gone offers NONE of them and says why instead:
 *  each one addresses an asset id the project no longer has, so the click could
 *  only fail. */
export function AssetCardActions({
  card,
  assetGone,
  lifecycle,
  onApprove,
  onMake3d,
  onDeployUnity,
}: {
  card: Pick<ResultCard, "kind" | "status" | "busy">;
  assetGone: boolean;
  /** The backend's current account of this asset — approval, authorization and
   *  deliveries that happened. Absent until the read answers, in which case the
   *  card behaves exactly as before. */
  lifecycle?: AssetApprovalState | null;
  onApprove: () => void;
  onMake3d: () => void;
  onDeployUnity: () => void;
}) {
  const assetKind = card.kind === "image" || card.kind === "model3d";
  if (assetGone && assetKind) {
    return (
      <div className="studio-chat-card__stale">
        🗑 This asset is no longer in the project — there is nothing left to approve, convert or deploy.
      </div>
    );
  }
  const described = lifecycle ? describeApprovalLifecycle(lifecycle) : null;
  const lifecycleNote = described ? (
    <div
      className={described.tone === "warning" ? "studio-chat-card__stale" : "studio-chat-card__ok"}
      role={described.tone === "warning" ? "status" : undefined}
    >
      <strong>{described.headline}.</strong> {described.text}
    </div>
  ) : null;
  // A retired authorization would make the click fail: the backend refuses a
  // deployment it no longer accepts, so the button is not offered while that is
  // the case. Re-approval stays available (that is what `nextAction` means).
  // A card that already shipped shows the deploy action again only when the
  // backend confirms the approval is still current — the card's own `deployed`
  // status says what happened once, not what is allowed now.
  const authorized = lifecycle ? lifecycle.state === "approved" : undefined;
  const deployable = card.status === "deployed" ? authorized === true : authorized !== false;
  if (card.kind === "image" && card.status === "ready") {
    return (
      <>
        <button className="btn" disabled={card.busy} onClick={onApprove}>
          ✅ Approve
        </button>
        <button className="btn btn--primary" disabled={card.busy} onClick={onMake3d}>
          🧊 Make a 3D asset from this
        </button>
        {lifecycleNote}
      </>
    );
  }
  if (card.kind === "image" && card.status === "approved") {
    // The approval is done, the concept is not: escalate re-confirms the
    // approval (idempotent) and runs the 3D chain from the same asset. Offered
    // only while the backend still accepts that re-confirmation — a retired or
    // expired authorization would make the click fail.
    return (
      <>
        {authorized !== false ? (
          <button className="btn btn--primary" disabled={card.busy} onClick={onMake3d}>
            🧊 Continue to 3D
          </button>
        ) : (
          // The approval is history, not permission. Re-approving is a human
          // decision (it needs no grant), so the honest action stays available
          // instead of leaving the card with nothing to click.
          <button className="btn" disabled={card.busy} onClick={onApprove}>
            ✅ Approve again
          </button>
        )}
        {lifecycleNote}
      </>
    );
  }
  if (
    card.kind === "model3d" &&
    (card.status === "ready" || card.status === "approved" || card.status === "deployed")
  ) {
    return (
      <>
        {(card.status === "ready" ||
          (card.status === "approved" && lifecycle?.nextAction === "approve_again")) && (
          <button className="btn" disabled={card.busy} onClick={onApprove}>
            {card.status === "ready" ? "✅ Approve" : "✅ Approve again"}
          </button>
        )}
        {deployable && (
          <button className="btn btn--primary" disabled={card.busy} onClick={onDeployUnity}>
            🎮 Send to Unity
          </button>
        )}
        {lifecycleNote}
      </>
    );
  }
  return null;
}

export function StudioChatPage({
  currentProject,
  onOpenProjectModal,
  settings,
  onClearAvailabilityChange,
}: {
  currentProject?: ProjectInfo | null;
  onOpenProjectModal?: (mode: "create" | "open", scope?: EngineProjectScope) => void;
  /** App settings (live) — the command-execution policy drives the composer
   *  hint and the approval dialog's wording. */
  settings?: AppSettings | null;
  /** Reports whether the top-bar "Clear history" action can run right now. */
  onClearAvailabilityChange?: (canClear: boolean) => void;
}) {
  const [messages, setMessages] = useState<ChatMsg[]>([]);
  /** Asset ids a restored card points at that the project no longer has.
   *  Empty until the existence check after the history load answers. */
  const [missingAssetIds, setMissingAssetIds] = useState<string[]>([]);
  /** What the backend says about each card's asset right now: the approval
   *  decision, whether its authorization is still live (and why not), and the
   *  deliveries that actually happened. A card's own `status` is only what the
   *  last click did — the two are deliberately kept apart. */
  const [approvalStates, setApprovalStates] = useState<Record<string, AssetApprovalState | null>>({});
  /** The newest lifecycle read *started* for each asset. Reads can resolve out of
   *  order — a mount-time restore, an unawaited approve, and the refresh after a
   *  retirement can all be in flight for one card — and the backend state only
   *  moves forward, so a newer read is always the truer one. Without this, a
   *  slow pre-retirement answer could land last and re-show "Authorized" (and
   *  its "Send to Unity" button) on a grant that no longer exists. Keyed by
   *  asset, so one card's answer can never be written onto another's. */
  const approvalReadSeq = useRef<Record<string, number>>({});
  const refreshApprovalState = useCallback(async (assetId?: string | null) => {
    if (!assetId) return;
    const seq = (approvalReadSeq.current[assetId] ?? 0) + 1;
    approvalReadSeq.current[assetId] = seq;
    const state = await getAssetApprovalState(assetId).catch(() => null);
    // A newer read answered while this one was in flight: its answer wins.
    if (approvalReadSeq.current[assetId] !== seq) return;
    setApprovalStates((prev) => ({ ...prev, [assetId]: state }));
  }, []);
  // Code Studio merged into the dashboard: a docked file tree/editor/build
  // workspace that auto-opens when a prompt starts coding work.
  const [codeDockOpen, setCodeDockOpen] = useState(false);
  const [codeDockKey, setCodeDockKey] = useState(0);
  const [input, setInput] = useState("");
  /** Files attached to the next message. Ingestion is backend-validated. */
  const [attachments, setAttachments] = useState<ChatAttachment[]>([]);
  const attachmentsRef = useRef<ChatAttachment[]>([]);
  const [attaching, setAttaching] = useState(false);
  const attachingRef = useRef(false);
  const [attachmentError, setAttachmentError] = useState("");
  const [dragActive, setDragActive] = useState(false);
  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);
  /** Arrow-key recall: which sent message is shown (null = typing fresh). */
  const [historyPos, setHistoryPos] = useState<number | null>(null);
  /** Text preserved while history navigation is active. */
  const draftRef = useRef("");
  /** Sent user messages, oldest first — the ArrowUp/ArrowDown history. */
  const sentHistory = useMemo(
    () => messages.filter((m) => m.role === "user").map((m) => m.text),
    [messages],
  );
  const [busy, setBusy] = useState(false);
  // A running turn holds `busy`, but it never holds the composer: further
  // messages queue here (in order) and are sent the moment the turn ends.
  const busyRef = useRef(false);
  /** Set by Stop: the turn keeps what it has and does not drain the queue. */
  const stoppedRef = useRef(false);
  const queuedRef = useRef<string[]>([]);
  const [queuedPrompts, setQueuedPrompts] = useState<string[]>([]);
  /** The single writer for the composer queue: the ref is what a turn drains
   *  synchronously, the state is what the badge renders. Writing both in one
   *  place is the only way they cannot disagree. */
  const applyQueue = useCallback((next: string[]) => {
    queuedRef.current = next;
    setQueuedPrompts(next);
  }, []);
  const [busyStage, setBusyStage] = useState("Thinking");
  const [busySeconds, setBusySeconds] = useState(0);
  const busySinceRef = useRef(0);
  const liveStepRef = useRef<{ msgId: string; stepId: string } | null>(null);
  // Write access is the default: the agent edits project files unless the
  // user opts out. Persisted intent is per-session state (checkbox in the
  // composer), so a fresh chat starts ready to write.
  // Per-project self-edit opt-out (the repo toggle in Settings): false means
  // this repo never self-edits — no auto-fix loop and no Fix card here.
  const projectSelfEditAllowed = currentProject?.manifest.autoSelfEdit !== false;
  const [allowCodeEdits, setAllowCodeEdits] = useState(true);
  // Optional high-end graphics mode: generated full games get the URP upgrade
  // pass (bloom + color grading + Shader Graph materials). Per-session opt-in
  // via the composer checkbox — the pass is only installed when it is on.
  const [highEndGraphics, setHighEndGraphics] = useState(false);
  const [activeCodeRun, setActiveCodeRun] = useState<string | null>(null);
  const activeCodeRunRef = useRef<string | null>(null);
  // Ref mirror for the autopilot scan closure (it must not restart on toggle).
  const allowCodeEditsRef = useRef(allowCodeEdits);
  useEffect(() => {
    allowCodeEditsRef.current = allowCodeEdits;
  }, [allowCodeEdits]);
  const [uiError, setUiError] = useState("");
  const [historyReady, setHistoryReady] = useState(false);
  const [followLatest, setFollowLatest] = useState(true);
  const followLatestRef = useRef(true);
  const browserPreview = !(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  useEffect(() => () => {
    if (activeCodeRunRef.current) void cancelCodeAgent(activeCodeRunRef.current).catch(() => undefined);
  }, []);
  const scrollRef = useRef<HTMLDivElement>(null);
  /** Scroll-position indicator track (thumb placed via CSS custom props). */
  const scrollbarRef = useRef<HTMLDivElement>(null);
  /**
   * Sync the indicator thumb with the log's scroll box. Imperative CSS-var
   * update on purpose: scroll fires at wheel speed and must not re-render
   * the message tree.
   */
  const syncScrollThumb = () => {
    const el = scrollRef.current;
    const bar = scrollbarRef.current;
    if (!el || !bar) return;
    const { topPct, heightPct } = chatScrollThumb({
      scrollTop: el.scrollTop,
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
    });
    bar.style.setProperty("--thumb-top", `${topPct.toFixed(2)}%`);
    bar.style.setProperty("--thumb-height", `${heightPct.toFixed(2)}%`);
  };
  const inputRef = useRef<HTMLTextAreaElement>(null);
  /** Validate and ingest picked/dropped paths. Every failure is shown; none
   *  is silently swallowed. */
  const addAttachmentPaths = useCallback(async (paths: string[]) => {
    if (attachingRef.current || paths.length === 0) return;
    const current = attachmentsRef.current;
    const room = MAX_ATTACHMENTS - current.length;
    if (room <= 0) {
      setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} files to one message.`);
      return;
    }
    attachingRef.current = true;
    setAttaching(true);
    setAttachmentError("");
    const errors: string[] = [];
    let total = current.reduce((sum, file) => sum + file.fileSize, 0);
    for (const path of paths.slice(0, room)) {
      try {
        const file = await ingestAttachment(path);
        if (total + file.fileSize > MAX_TOTAL_ATTACHMENT_BYTES) {
          await discardAttachment(file.id).catch(() => undefined);
          errors.push(`${file.originalName} would push the message over ${MAX_TOTAL_ATTACHMENT_BYTES / (1024 * 1024)} MB.`);
          continue;
        }
        total += file.fileSize;
        setAttachments((prev) => [...prev, file]);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        errors.push(message);
      }
    }
    if (paths.length > room) {
      errors.push(`Only ${room} more file${room === 1 ? "" : "s"} fit in this message.`);
    }
    if (errors.length > 0) setAttachmentError(errors.join(" "));
    attachingRef.current = false;
    setAttaching(false);
  }, []);
  const handlePickAttachments = useCallback(async () => {
    try {
      const paths = await pickAttachmentPaths();
      if (paths) await addAttachmentPaths(paths);
    } catch (error) {
      setAttachmentError(error instanceof Error ? error.message : String(error));
    }
  }, [addAttachmentPaths]);
  const removeAttachment = useCallback(async (id: string) => {
    setAttachments((prev) => prev.filter((file) => file.id !== id));
    await discardAttachment(id).catch(() => undefined);
  }, []);
  // Desktop drag-and-drop delivers absolute paths through Tauri; the file
  // never passes through a browser upload endpoint.
  useEffect(() => {
    let live = true;
    const unlisten = listen<{ paths?: string[] }>("tauri://drag-drop", (event) => {
      if (!live) return;
      setDragActive(false);
      if (event.payload?.paths?.length) void addAttachmentPaths(event.payload.paths);
    }).catch(() => () => undefined);
    const unlistenEnter = listen("tauri://drag-enter", () => { if (live) setDragActive(true); })
      .catch(() => () => undefined);
    const unlistenLeave = listen("tauri://drag-leave", () => { if (live) setDragActive(false); })
      .catch(() => () => undefined);
    return () => {
      live = false;
      unlisten.then((off) => off()).catch(() => undefined);
      unlistenEnter.then((off) => off()).catch(() => undefined);
      unlistenLeave.then((off) => off()).catch(() => undefined);
    };
  }, [addAttachmentPaths]);
  const messagesRef = useRef<ChatMsg[]>([]);
  useEffect(() => {
    messagesRef.current = messages;
  }, [messages]);

  // Auto-size the composer textarea to its content (capped at
  // COMPOSER_MAX_HEIGHT_PX) so long prompts stay readable without the box
  // taking over the conversation. Empty input falls back to the compact
  // rows=2 height because scrollHeight never drops below clientHeight.
  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.style.height = "auto";
    // scrollHeight covers content+padding; add the border so border-box
    // sizing does not clip the last line.
    const borderPx = el.offsetHeight - el.clientHeight;
    const { heightPx, overflowY } = composerBoxFor(el.scrollHeight + borderPx);
    el.style.height = `${heightPx}px`;
    el.style.overflowY = overflowY;
  }, [input]);

  const [llmConfig, setLlmConfig] = useState<LlmConfig | null>(null);
  // The mode pills are gone — one unified chat. "agent" (auto-detect intent:
  // chat / image / video / 3D / code / asset-pack) covers everything; the old
  // "codex" / "midjourney" forced paths stay available internally.
  const [mode, setMode] = useState<ChatMode>("agent");
  /** Collapsed work-timeline per message id (FreeBuff-style expand/collapse). */
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const toggleCollapsed = (id: string) =>
    setCollapsed((prev) => ({ ...prev, [id]: !prev[id] }));
  /** Pending `run_command` approval from the agent (Codex-style prompt: Allow
   *  this time / Always allow / Deny). */
  const [commandApproval, setCommandApproval] = useState<CommandApprovalRequest | null>(null);
  useEffect(() => {
    const unlistenPromise = listen<CommandApprovalRequest>(COMMAND_APPROVAL_EVENT, (event) => {
      setCommandApproval(event.payload);
    });
    return () => {
      unlistenPromise.then((unlisten) => unlisten()).catch(() => undefined);
    };
  }, []);
  const respondToCommandApproval = (decision: CommandApprovalDecision) => {
    const request = commandApproval;
    setCommandApproval(null);
    if (request) void resolveCommandApproval(request.requestId, decision).catch(() => undefined);
  };
  /** Mark all running steps done (hiding their command reports), then append
   *  a new running step. Returns step id. */
  const addWorkStep = (msgId: string, icon: WorkStepIcon, label: string, command?: string, title?: string): string => {
    const stepId = newId();
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: [
                ...(m.steps ?? []).map((s) =>
                  s.status === "running" ? { ...s, status: "done" as const, command: undefined } : s,
                ),
                { id: stepId, icon, label, command, title, status: "running" as const },
              ],
            }
          : m,
      ),
    );
    return stepId;
  };
  /** Queue a step that will run later — the per-file generation passes show
   *  the whole pipeline upfront (⏳ waiting → running → done/error). Unlike
   *  addWorkStep this leaves any running step untouched. */
  const queueWorkStep = (msgId: string, icon: WorkStepIcon, label: string): string => {
    const stepId = newId();
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: [...(m.steps ?? []), { id: stepId, icon, label, status: "queued" as const }],
            }
          : m,
      ),
    );
    return stepId;
  };
  /** Start a queued step (any other running step finishes first). */
  const startWorkStep = (msgId: string, stepId: string, command?: string) => {
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: (m.steps ?? []).map((s) =>
                s.id === stepId
                  ? { ...s, status: "running" as const, command }
                  : s.status === "running"
                    ? { ...s, status: "done" as const, command: undefined }
                    : s,
              ),
            }
          : m,
      ),
    );
  };
  /** Update the live command report (and percent bar) of a running step. */
  const setStepCommand = (msgId: string, stepId: string, command: string, progress?: number | null) => {
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: (m.steps ?? []).map((s) =>
                s.id === stepId && s.status === "running"
                  ? { ...s, command, progress: progress ?? undefined }
                  : s,
              ),
            }
          : m,
      ),
    );
  };
  /** Finish a step: command report hides, short result stays. */
  const completeWorkStep = (msgId: string, stepId: string, result?: string) => {
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: (m.steps ?? []).map((s) =>
                s.id === stepId
                  ? { ...s, status: "done" as const, command: undefined, result: result ?? s.result }
                  : s,
              ),
            }
          : m,
      ),
    );
  };
  const failWorkStep = (msgId: string, stepId: string, error?: string) => {
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: (m.steps ?? []).map((s) =>
                s.id === stepId
                  ? { ...s, status: "error" as const, command: undefined, result: error ?? s.result }
                  : s,
              ),
            }
          : m,
      ),
    );
  };
  /** Mark every still-running (or never-started) step as failed — queued
   *  passes that will never run stay honest instead of lingering grey. */
  const failRunningSteps = (msgId: string, error: string) => {
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              steps: (m.steps ?? []).map((s) =>
                s.status === "running" || s.status === "queued"
                  ? { ...s, status: "error" as const, command: undefined, result: error }
                  : s,
              ),
            }
          : m,
      ),
    );
  };
  const beginWork = (msgId: string) => {
    setMessages((prev) =>
      prev.map((m) => (m.id === msgId ? { ...m, startedAt: Date.now(), finishedAt: undefined, steps: [] } : m)),
    );
  };
  const finishWork = (msgId: string) => {
    setMessages((prev) =>
      prev.map((m) =>
        m.id === msgId
          ? {
              ...m,
              finishedAt: Date.now(),
              steps: (m.steps ?? []).map((s) =>
                s.status === "running" ? { ...s, status: "done" as const } : s,
              ),
            }
          : m,
      ),
    );
  };

  // One-second heartbeat for the live turn: elapsed time in the typing bubble
  // and on the running classification step, so a slow model reads as visible
  // progress with an ETA instead of a silent freeze.
  useEffect(() => {
    if (!busy) {
      busySinceRef.current = 0;
      setBusySeconds(0);
      return;
    }
    busySinceRef.current = Date.now();
    setBusySeconds(0);
    const timer = window.setInterval(() => {
      const seconds = Math.floor((Date.now() - busySinceRef.current) / 1000);
      setBusySeconds(seconds);
      const live = liveStepRef.current;
      if (live) setStepCommand(live.msgId, live.stepId, `agent_interpret_prompt · ${seconds}s / ${PLAN_ETA_SECONDS}s`);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [busy]);

  // Restore the unified persisted thread (agent + legacy chat-mode rows) on mount.
  useEffect(() => {
    let cancelled = false;
    const history = browserPreview ? Promise.resolve([[], []]) : Promise.all([loadChatHistory("agent"), loadChatHistory("chat")]);
    history
      .then(([agentRows, chatRows]) => {
        if (cancelled) return;
        const merged = [
          ...agentRows.map((row) => ({ row, legacyChat: false })),
          ...chatRows.map((row) => ({ row, legacyChat: true })),
        ].sort((a, b) => a.row.time - b.row.time);
        const restored: ChatMsg[] = merged.map(({ row, legacyChat }) => ({
          id: row.id,
          role: (row.role === "user" ? "user" : "agent") as ChatMsg["role"],
          text: row.text,
          ...(row.attachments?.length ? { attachments: row.attachments } : {}),
          card: legacyChat ? undefined : restoredCard(row.card),
          time: row.time,
        }));
        setMessages(
          restored.length === 0
            ? [{ id: newId(), role: "agent", text: AGENT_WELCOME, time: Date.now() }]
            : restored,
        );
        // The saved cards outlive the assets they point at: ask once which ids
        // the project still has, so a card for a deleted asset drops its
        // actions (AssetCardActions) instead of offering clicks that can only
        // fail. New cards are minted with a live asset id, so they are never
        // in this list.
        // A card's saved job state is frozen at the moment the app closed, so a
        // "queued — 2 jobs ahead" badge can outlive its job. Re-read every
        // working card's row once, and let a swept row say it is gone instead of
        // inventing a queue position.
        const stale = restored
          .filter((message) => message.card?.status === "working" && cardJobId(message.card))
          .slice(0, MAX_RECONCILED_CARDS);
        if (stale.length > 0) {
          Promise.all(
            stale.map(async (message) => ({
              id: message.id,
              job: await getJobDetails(cardJobId(message.card!)!).catch(() => null),
            })),
          )
            .then((rows) => {
              if (cancelled) return;
              // Reconciled outside the state updater: the corrected cards are
              // also written back to history, so the next restart starts from
              // the truth rather than the stale snapshot.
              const fixes = rows.flatMap((row) => {
                const message = restored.find((entry) => entry.id === row.id);
                return message?.card
                  ? [{ id: row.id, card: reconcileCardWithJob(message.card, row.job) }]
                  : [];
              });
              if (fixes.length === 0) return;
              setMessages((prev) =>
                prev.map((message) => {
                  const fix = fixes.find((entry) => entry.id === message.id);
                  return fix ? { ...message, card: fix.card } : message;
                }),
              );
              for (const fix of fixes) {
                void updateChatHistory({ mode: "agent", id: fix.id, card: fix.card }).catch(
                  () => undefined,
                );
              }
            })
            .catch(() => undefined);
        }
        const cardAssetIds = uniqueCardAssetIds(restored);
        // The saved card says "approved" or "delivered" because that is what
        // the click did at the time. Ask the backend what is true now: a retired
        // consent can have invalidated the authorization since, and a delivery
        // that happened must stay visible either way.
        for (const assetId of cardAssetIds) {
          // Through the same guarded read as every other refresh, so this
          // restore answer cannot overwrite a newer one either.
          void refreshApprovalState(assetId);
        }
        if (cardAssetIds.length > 0) {
          splitExistingAssets(cardAssetIds)
            .then((existence) => {
              if (!cancelled) setMissingAssetIds(existence.missing);
            })
            // No project open, or it closed mid-check: leave the cards as
            // history had them rather than hiding a live asset's actions.
            .catch(() => undefined);
        }
      })
      .catch(() => {
        if (cancelled) return;
        setMessages([{ id: newId(), role: "agent", text: AGENT_WELCOME, time: Date.now() }]);
        setUiError("Saved history could not be loaded. Your stored history has not been deleted.");
      })
      .finally(() => { if (!cancelled) setHistoryReady(true); });
    return () => {
      cancelled = true;
    };
  }, []);

  // The saved LlmConfig is the single source of truth for the active
  // provider + model. Nothing re-applies an older remembered selection over
  // it on startup: a model deliberately saved in AI Settings (or by the
  // offline setup flow) must survive a restart instead of being silently
  // reverted by stale per-mode memory from a previous session.
  useEffect(() => {
    getLlmConfig()
      .then(setLlmConfig)
      .catch(() => setLlmConfig(null));
  }, []);

  // Autopilot self-maintenance: one scan after the thread loads, then one per
  // interval while the dashboard is open. A scan that healed something (or
  // needs attention) posts its green/red badge here, deduped so a persistent
  // problem does not repeat itself; a clean scan stays silent. Full reports
  // live on the Diagnostics page.
  useEffect(() => {
    if (browserPreview || !historyReady) return;
    const autopilot = settings?.autopilot;
    if (!autopilot?.enabled) return;
    let cancelled = false;
    const scan = async () => {
      try {
        const report = await runAutopilot();
        if (cancelled) return;
        const notice = autopilotChatNotice(report);
        if (notice && notice !== lastAutopilotNotice) {
          lastAutopilotNotice = notice;
          pushAgent(notice);
        }
        // Self-fix watch: a red last run gets an automatic fix pass (plus
        // one backoff retry after a failed pass); skipped while a code agent
        // run is in flight.
        if (!activeCodeRunRef.current) void maybeAutoFix(true);
      } catch {
        /* self-maintenance is best-effort; details live in Diagnostics */
      }
    };
    void scan();
    const minutes = Math.max(15, autopilot.intervalMinutes || 60);
    const timer = window.setInterval(() => void scan(), minutes * 60_000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- pushAgent is stable per render; re-subscribing on it would restart the interval every message.
  }, [browserPreview, historyReady, settings]);

  /** Clear both saved histories and reset the thread to the welcome note.
   *  The button lives in App's workspace header; it triggers this handler
   *  through a window event so the chat state stays here. */
  const handleClearHistory = () => {
    if (busy || !historyReady || browserPreview) return;
    if (!window.confirm("Clear saved chat history?")) return;
    Promise.all([clearChatHistory("agent"), clearChatHistory("chat")])
      .then(() => {
        setMessages([{ id: newId(), role: "agent", text: AGENT_WELCOME, time: Date.now() }]);
      })
      .catch((error) => setUiError(`History could not be cleared: ${describeError(error)}`));
  };

  // Registered without a deps array so the listener always sees fresh state.
  useEffect(() => {
    const onClearHistory = () => handleClearHistory();
    window.addEventListener("nexora::clear-chat-history", onClearHistory);
    return () => window.removeEventListener("nexora::clear-chat-history", onClearHistory);
  });

  // Keep the top-bar button's enabled state in sync with the chat's own.
  useEffect(() => {
    onClearAvailabilityChange?.(!(busy || !historyReady || browserPreview));
  }, [busy, historyReady, browserPreview, onClearAvailabilityChange]);

  // Backend is the single source of truth for model lists (llm_list_providers):
  // the full provider slate with per-model pricing/free-tier metadata, not just
  // names — the composer picker classifies from this and nothing else.
  const [providerInfos, setProviderInfos] = useState<LlmProviderInfo[]>([]);
  useEffect(() => {
    let cancelled = false;
    listLlmProviders()
      .then((providers) => {
        if (!cancelled) setProviderInfos(providers);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);



  // The user's own local engine (Ollama / bundled llama) — the models
  // actually installed on this PC. Probed live so the dropdown shows the
  // user's own models (qwen2.5-coder:*, gemma3:1b, …) immediately, without
  // waiting for a provider-catalog scan. At call time the backend mirrors
  // this behaviour: llm.rs call_local falls back to an installed model when
  // the configured one is missing.
  const [installedLocalModels, setInstalledLocalModels] = useState<string[]>([]);
  const refreshInstalledLocalModels = useCallback(async () => {
    try {
      const info = await localAiStatus();
      setInstalledLocalModels(info.installedModels ?? []);
    } catch {
      // Engine not running / probe failed — keep the last known list.
    }
  }, []);
  useEffect(() => {
    void refreshInstalledLocalModels();
  }, [refreshInstalledLocalModels]);

  /** Re-read every live catalog (saved custom endpoint, Gemini, local engine) so
   *  the composer's FREE/PAID lists gain or lose models without a restart. */
  const [refreshingCatalog, setRefreshingCatalog] = useState(false);
  const refreshCatalog = useCallback(async () => {
    setRefreshingCatalog(true);
    try {
      const report = await refreshLlmModelLists();
      setProviderInfos(report.providers);
      await refreshInstalledLocalModels();
    } catch (error) {
      setUiError(`Model catalog could not be refreshed: ${describeError(error)}`);
    } finally {
      setRefreshingCatalog(false);
    }
  }, [refreshInstalledLocalModels]);

  const configuredModels: [LlmProviderId, LlmProviderConfig][] = llmConfig
    ? (Object.entries(llmConfig.providers) as [LlmProviderId, LlmProviderConfig][]).filter(
        ([, cfg]) =>
          cfg &&
          cfg.enabled &&
          (Boolean(cfg.apiKey && cfg.apiKey.trim()) ||
            (cfg.provider === "custom" && Boolean(cfg.baseUrl && cfg.baseUrl.trim())) ||
            // Local runs without any key — enabled is enough.
            cfg.provider === "local"),
      )
    : [];

  /** The composer's global catalog: every model of every provider, free first,
   *  from the same module AI Settings renders. */
  const modelCatalog = useMemo(
    () => buildModelCatalog({ providers: providerInfos, config: llmConfig, installedLocalModels }),
    [providerInfos, llmConfig, installedLocalModels],
  );
  const smartAuto = Boolean(llmConfig?.smartAuto);
  const activeModelId = llmConfig
    ? `${llmConfig.activeProvider}|${llmConfig.providers[llmConfig.activeProvider]?.model ?? ""}`
    : null;

  const handleModelSelect = async (value: string) => {
    if (!llmConfig) return;
    const sep = value.indexOf("|");
    const pid = value.slice(0, sep) as LlmProviderId;
    const model = value.slice(sep + 1);
    const providerCfg = llmConfig.providers[pid];
    // Local runs without a key are valid; everything else needs one.
    const isConfigurable = Boolean(
      pid === "local" ||
        (providerCfg && providerCfg.enabled && (providerCfg.apiKey?.trim() || (pid === "custom" && providerCfg.baseUrl?.trim()))),
    );
    {
      const id = newId();
      const time = Date.now();
      const text = isConfigurable
        ? `Active model: ${providerDisplayName(pid)} — ${model} ✓`
        : `${providerDisplayName(pid)} selected but not configured — add an API key in ⚙️ AI Settings to use it (the previous model stays active).`;
      const localInstalled = pid === "local" && installedLocalModels.includes(model);
      const lockedHint = isConfigurable
        ? pid === "local"
          ? localInstalled
            ? `\n\n🏠 ${model} runs on your PC — already installed, no download or API key needed.`
            : "\n\n🏠 This model runs on your PC — first use walks a small setup: if no engine is live, open ⚙️ AI Settings and click 🚀 Set up offline AI. It downloads the model once (~4.7 GB after which you're fully offline), starts the engine, and switches me over automatically."
          : ""
        : "";
      setMessages((prev) => [...prev, { id, role: "agent", text: text + lockedHint, time }]);
      void appendChatHistory({ mode: "agent", role: "agent", text: text + lockedHint, id, time }).catch(() => undefined);
    }
    if (!isConfigurable) return; // don't flip activeProvider to a provider we can't answer with
    const next: LlmConfig = {
      ...llmConfig,
      activeProvider: pid,
      // Picking a model pins it: Smart Auto stops planning this turn's route.
      smartAuto: false,
      providers: providerCfg
        ? { ...llmConfig.providers, [pid]: { ...providerCfg, model } }
        : llmConfig.providers,
    };
    setLlmConfig(next);
    if (await saveConfigWithRetry(() => saveLlmConfig(next))) return;
    // The switch works for this session; only the save failed. Say so and keep
    // a Retry on the bubble rather than silently dropping it.
    const id = newId();
    const time = Date.now();
    const text =
      `Active model: ${providerDisplayName(pid)} — ${model}, but it couldn't be saved ` +
      "for next time. It works for this session only — use Retry to store it.";
    setMessages((prev) => [...prev, { id, role: "agent", text, time, modelSaveRetry: true }]);
    void appendChatHistory({ mode: "agent", role: "agent", text, id, time }).catch(() => undefined);
  };

  /** Smart Auto: nothing is pinned — NEXORA Smart Brain plans every route
   *  (capability first, then free/healthy evidence) instead of the composer
   *  holding the active provider in front. */
  const handleSmartAutoSelect = async () => {
    if (!llmConfig || llmConfig.smartAuto) return;
    const next: LlmConfig = { ...llmConfig, smartAuto: true };
    setLlmConfig(next);
    const id = newId();
    const time = Date.now();
    const text =
      "✦ Smart Auto on — NEXORA Smart Brain now chooses the model for every turn: images only go to a model that can read them, free and healthy routes come first, and a model that fails is replaced automatically. Pick a specific model at any time to pin it again.";
    setMessages((prev) => [...prev, { id, role: "agent", text, time }]);
    void appendChatHistory({ mode: "agent", role: "agent", text, id, time }).catch(() => undefined);
    if (!(await saveConfigWithRetry(() => saveLlmConfig(next)))) {
      const warnId = newId();
      const warnTime = Date.now();
      const warning =
        "Smart Auto is on for this session, but it couldn't be saved for next time — it resets on restart.";
      setMessages((prev) => [...prev, { id: warnId, role: "agent", text: warning, time: warnTime }]);
    }
  };

  /** Retry the failed model-switch save from its error bubble. */
  const handleRetryModelSave = async (msgId: string) => {
    if (!llmConfig) return;
    updateMsg(msgId, { text: "Saving the model switch…", modelSaveRetry: false });
    const config = llmConfig;
    if (await saveConfigWithRetry(() => saveLlmConfig(config), 0)) {
      updateMsg(msgId, {
        text: `Model switch saved ✓ — ${providerDisplayName(config.activeProvider)} is stored for next time.`,
      });
      return;
    }
    updateMsg(msgId, {
      text:
        "Still couldn't save the model switch — it works for this session only. " +
        "Check the app's data folder is writable, then retry.",
      modelSaveRetry: true,
    });
  };

  /** Tauri rejections can be raw objects/arrays — render them as readable text. */
  const describeError = (e: unknown): string => {
    if (typeof e === "string" && e.trim()) return e;
    if (e && typeof e === "object") {
      const record = e as Record<string, unknown>;
      for (const key of ["message", "error", "detail"]) {
        const value = record[key];
        if (typeof value === "string" && value.trim()) return value;
      }
      try {
        return JSON.stringify(e);
      } catch {
        return String(e);
      }
    }
    return String(e);
  };

  useEffect(() => {
    if (followLatestRef.current) {
      // Instant on purpose: during agent streaming this effect re-runs per
      // update, and chained smooth animations would jitter. User-initiated
      // scrolls (keys, "Latest message") are the smooth ones.
      scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: "instant" });
    }
    syncScrollThumb();
  }, [messages]);

  // The indicator must track window resizes too, not just scroll/messages.
  useEffect(() => {
    window.addEventListener("resize", syncScrollThumb);
    return () => window.removeEventListener("resize", syncScrollThumb);
  }, []);

  const pushUser = (text: string, files: ChatAttachment[] = []) => {
    const id = newId();
    const time = Date.now();
    const meta = files.map(attachmentMeta);
    setMessages((prev) => [...prev, { id, role: "user", text, time, ...(meta.length ? { attachments: meta } : {}) }]);
    void appendChatHistory({
      mode: "agent",
      role: "user",
      text,
      id,
      time,
      ...(meta.length ? { attachments: meta } : {}),
    }).catch(() => undefined);
  };
  const pushAgent = (text: string, card?: ResultCard): string => {
    const id = newId();
    const time = Date.now();
    setMessages((prev) => [...prev, { id, role: "agent", text, card, time }]);
    void appendChatHistory({ mode: "agent", role: "agent", text, id, card, time }).catch(() => undefined);
    return id;
  };
  const updateMsg = (id: string, patch: Partial<ChatMsg>) => {
    setMessages((prev) => prev.map((msg) => (msg.id === id ? { ...msg, ...patch } : msg)));
    // Persist: absent key = leave stored value; explicit undefined/null card = clear it.
    const cardPatch = "card" in patch ? patch.card ?? null : undefined;
    void updateChatHistory({ mode: "agent", id, text: patch.text, card: cardPatch }).catch(() => undefined);
  };
  const updateCard = (id: string, patch: Partial<ResultCard>) => {
    setMessages((prev) =>
      prev.map((msg) => (msg.id === id && msg.card ? { ...msg, card: { ...msg.card, ...patch } } : msg)),
    );
    const current = messagesRef.current.find((msg) => msg.id === id)?.card;
    if (current) {
      void updateChatHistory({ mode: "agent", id, card: { ...current, ...patch } }).catch(() => undefined);
    }
  };

  const pollJob = async <T,>(
    fetcher: () => Promise<T>,
    statusOf: (r: T) => string,
    timeoutMs: number,
    /** Live per-tick side report (e.g. step percent) while the job runs. */
    onTick?: (r: T) => void | Promise<void>,
  ): Promise<T> => {
    const start = Date.now();
    for (;;) {
      const result = await fetcher();
      if (terminal(statusOf(result))) return result;
      await onTick?.(result);
      if (Date.now() - start > timeoutMs) throw new Error("timeout — job zyada waqt le raha hai");
      await new Promise((resolve) => setTimeout(resolve, 3000));
    }
  };

  const runImage = async (plan: AgentPlan, msgId: string, jobHolder: { jobId?: string }, retryJobId?: string) => {
    const stepId = addWorkStep(msgId, "run", `Generating image (${QUALITY_LABEL[plan.quality]}, ${plan.count} variant)`, "image job — creating");
    updateMsg(msgId, { text: `Generating image (${QUALITY_LABEL[plan.quality]}, ${plan.count} variant)...` });
    // Retry now: an eligible failed job goes through the real backend re-queue
    // (attempt bookkeeping preserved); anything else starts a fresh job.
    const requeued = retryJobId ? await retryJob(retryJobId).catch(() => null) : null;
    // Nothing in the chat picks a provider, so the backend would route a cold
    // local engine straight to cloud.gemini. That is a different machine and a
    // different quota, so ask first and leave the job uncreated when the answer
    // is no. An explicitly picked provider never reaches this path: the Image
    // Generator waits for its own engine instead.
    if (!requeued) {
      const providers = await listImageGenerationProviders().catch(() => []);
      // The backend's cloud fallback is keyed on a configured Gemini key (the
      // same key it mirrors into the image config), so the question uses that
      // rather than the registry's unprobed cloud row.
      const route = cloudSwitchPrompt(providers, {
        keyAvailable: Boolean(llmConfig?.providers?.gemini?.apiKey?.trim()),
      });
      if (route && !window.confirm(route.question)) {
        throw new Error(
          `${route.reason} Nothing was sent to ${route.providerName}; start the local image engine on the Providers page, then run this again.`,
        );
      }
    }
    // No provider id on purpose. The backend owns the routing: the local engine
    // when it is enabled and healthy, cloud.gemini when a key is configured and
    // the local engine cannot run the job. Naming `local.a1111` here (as this
    // used to) made that fallback unreachable — a chat image job failed whenever
    // the local engine was off, even with a working cloud provider configured.
    let created: Awaited<ReturnType<typeof createImageGenerationJob>> | null = null;
    if (!requeued) {
      try {
        created = await createImageGenerationJob({
          request: {
            schemaVersion: 1,
            prompt: composeImagePrompt(plan.subject, plan.quality),
            negativePrompt: plan.negativePrompt ?? "",
            width: 768,
            height: 768,
            seed: null,
            steps: plan.quality === "high" ? 34 : plan.quality === "standard" ? 26 : 18,
            guidance: 7.5,
            outputCount: plan.count,
          },
        });
      } catch (err) {
        // The backend's message says what it tried; the local blockers say why
        // the engine could not take it either, so the answer reads as one
        // decision rather than a bare provider error.
        const local = await listImageGenerationProviders()
          .then(chatImageProvider)
          .catch(() => ({ providerId: null, reason: null }));
        const detail = presentImageGenerationError(err);
        throw new Error(local.reason ? `${local.reason} ${detail}` : detail);
      }
    }
    const jobId = requeued?.jobId ?? created!.job.jobId;
    const jobRow = requeued ?? created!.job;
    jobHolder.jobId = jobId;
    // From the very first read the card mirrors the row: a job that is still
    // waiting in the queue reads "queued — N ahead", never "running".
    updateCard(msgId, {
      jobStatus: jobRow.status,
      jobProgress: jobRow.progress,
      queuePosition: jobRow.queuePosition,
      notBeforeMs: jobRow.notBeforeMs,
      jobErrorCode: jobRow.errorCode,
      jobErrorMessage: jobRow.errorMessage,
    });
    setStepCommand(msgId, stepId, imageJobCommand(jobId, jobRow.progress, jobRow));
    const result = await pollJob(
      () => getImageGenerationResult(jobId),
      (r) => r.status,
      20 * 60 * 1000,
      // Live percent inline on the plan card (same number the Job Monitor
      // shows) — the job's progress column, updated by the image backend.
      async () => {
        // One read of the job row feeds both the step and the card, so the two
        // can never disagree with each other or with the database.
        const job = await getJobDetails(jobId).catch(() => null);
        if (job) {
          setStepCommand(msgId, stepId, imageJobCommand(jobId, job.progress, job), job.progress);
          updateCard(msgId, {
            jobStatus: job.status,
            jobProgress: job.progress,
            queuePosition: job.queuePosition,
            notBeforeMs: job.notBeforeMs,
            jobErrorCode: job.errorCode,
            jobErrorMessage: job.errorMessage,
          });
        }
      },
    ).catch((err) => {
      // Carry the job id so the error bubble can offer Retry now.
      throw Object.assign(err instanceof Error ? err : new Error(String(err)), { jobId });
    });
    if (result.status !== "completed" || !result.assetIds.length) {
      // Surface the job's real backend error (e.g. the provider's rejection
      // reason) — the old generic `image job failed` told users nothing.
      const details = await getJobDetails(jobId).catch(() => null);
      throw Object.assign(new Error(presentImageJobFailure(result.status, details)), { jobId });
    }
    const assetId = result.assetIds[0];
    const previewUrl = await getAssetPreview(assetId).catch(() => undefined);
    completeWorkStep(msgId, stepId, "image ready");
    return { assetId, previewUrl };
  };

  const runModel3d = async (plan: AgentPlan, msgId: string, sourceAssetId: string | null) => {
    const stepId = addWorkStep(msgId, "run", "Running 3D generation", "3D job — creating");
    updateMsg(msgId, {
      text: sourceAssetId
        ? `Concept approved ✓ — now running 3D generation (${QUALITY_LABEL[plan.quality]}). On a 4 GB GPU this can take ~25-40 minutes.`
        : `Running 3D generation (${QUALITY_LABEL[plan.quality]}). On a 4 GB GPU this can take ~25-40 minutes.`,
    });
    const created = await createHunyuanGenerationJob({
      request: {
        schemaVersion: 1,
        mode: sourceAssetId ? "image_to_3d" : "text_to_3d",
        prompt: plan.subject,
        negativePrompt: plan.negativePrompt,
        sourceAssetId,
        profile: HUNYUAN_GENERATION_PROFILE_ID,
        quality: plan.quality,
        seed: null,
        outputFormat: HUNYUAN_OUTPUT_FORMAT,
        generateTexture: true,
      },
      providerId: "local.hunyuan",
    });
    setStepCommand(msgId, stepId, model3dJobCommand(created.job.jobId, null, created.job));
    const result = await pollJob(
      () => getHunyuanGenerationResult(created.job.jobId),
      (r) => r.status,
      110 * 60 * 1000,
      // Live percent inline — same mechanism as video: the job's progress
      // column, refreshed by the Hunyuan backend while the mesh generates.
      async () => {
        const job = await getJobDetails(created.job.jobId).catch(() => null);
        if (job) setStepCommand(msgId, stepId, model3dJobCommand(created.job.jobId, job.progress, job), job.progress);
      },
    );
    if (result.status !== "completed" || !result.assetIds.length) {
      throw new Error(`3D job ${result.status} — see the Jobs page for details`);
    }
    const assetId = result.assetIds[0];
    const { profile } = detectCategory(plan.subject);
    completeWorkStep(msgId, stepId, "3D mesh ready");
    const optId = addWorkStep(msgId, "run", "Blender optimization (clean + PBR + LODs)", "blender optimize — starting");
    updateMsg(msgId, { text: "3D generated ✓ — now running Blender optimization (clean + PBR + LODs)..." });
    const processing = await createModel3dProcessingJob({
      schemaVersion: 1,
      sourceAssetId: assetId,
      profile,
      quality: "master",
    });
    setStepCommand(msgId, optId, blenderJobCommand(processing.job.jobId, null, processing.job));
    const processed = await pollJob(
      () => getModel3dProcessingResult(processing.job.jobId),
      (r) => r.status,
      30 * 60 * 1000,
      // Live percent inline on the plan card (same number the Job Monitor
      // shows) — the job's progress column, updated by the Blender pipeline;
      // before the first job-level update the processing stage's own percent
      // keeps the step honest.
      async (r) => {
        const job = await getJobDetails(processing.job.jobId).catch(() => null);
        const jobProgress = job ? job.progress : 0;
        const progress = jobProgress > 0 ? jobProgress : r.progress > 0 ? r.progress : null;
        setStepCommand(msgId, optId, blenderJobCommand(processing.job.jobId, progress, job ?? processing.job), progress);
      },
    );
    if (processed.status !== "completed") {
      failWorkStep(msgId, optId, processed.status);
      throw new Error(`processing ${processed.status}`);
    }
    completeWorkStep(msgId, optId, "optimized");
    return { assetId: processed.assetIds[0] ?? assetId, processingJobId: processing.job.jobId };
  };

  /** All-rounder code generator: any platform/language (Unity, desktop, web,
   *  mobile) — runs the local tool-using code agent when a project is open
   *  (read → write → syntax-check loop, audited in the project DB), and falls
   *  back to the one-shot generator + review card when no project is open. */
  /**
   * Post-run self-checks: run the project's own Build and Test commands right
   * after a code agent run and report green/red. Runs through the normal
   * command policy — "ask" mode pops the existing approval dialog first.
   * Best-effort: a detection failure or denied command just becomes a ❌.
   */
  const runAutoChecks = async (msgId: string, runId?: string): Promise<AutoCheckResult[]> => {
    let info;
    try {
      info = await detectProjectType();
    } catch {
      return [];
    }
    const checks: AutoCheckResult[] = [];
    // Lint joins build/test so the self-fix loop can repair lint errors too.
    for (const kind of ["build", "test", "lint"]) {
      const action =
        info.actions.find((a) => a.label.toLowerCase() === kind) ??
        info.actions.find((a) => a.label.toLowerCase().includes(kind));
      if (!action) continue;
      const stepId = addWorkStep(msgId, "run", `Auto check: ${action.label}`, "run_command");
      try {
        const result = await runProjectCommand(action.command);
        const { ok, detail } = checkDetail(result);
        checks.push({
          label: action.label,
          ok,
          detail,
          command: action.command,
          failure: ok ? undefined : failureText(result),
        });
        if (ok) completeWorkStep(msgId, stepId, detail);
        else failWorkStep(msgId, stepId, detail);
      } catch (error) {
        const detail = describeError(error);
        checks.push({
          label: action.label,
          ok: false,
          detail,
          command: action.command,
          failure: detail,
        });
        failWorkStep(msgId, stepId, detail);
      }
    }
    // Unity compile: Unity compiles in its own Editor, so no build/test
    // command sees its errors. Read the Unity console (Editor log) instead
    // and hand the current compile errors to the self-fix loop as evidence.
    if (info.kinds.includes("unity")) {
      const stepId = addWorkStep(msgId, "run", "Auto check: Unity compile", "run_command");
      try {
        // A real batchmode compile with the installed Unity Editor when no
        // Editor has the project open; otherwise the Editor's console.
        const report = await verifyUnityCompile();
        if (report.errors.length === 0) {
          checks.push({
            label: "Unity compile",
            ok: true,
            detail: report.detail,
            command: UNITY_CHECK_COMMAND,
          });
          completeWorkStep(msgId, stepId, report.detail);
        } else {
          checks.push({
            label: "Unity compile",
            ok: false,
            detail: report.detail,
            command: UNITY_CHECK_COMMAND,
            failure: report.output,
          });
          failWorkStep(msgId, stepId, report.detail);
        }
      } catch {
        // No Unity toolchain at all — skip the check instead of reporting a
        // false red.
        completeWorkStep(msgId, stepId, "no Unity toolchain found — skipped");
      }
    }
    // Persist the verdicts so the Autopilot self-fix watch can see whether
    // the last code-agent run left red checks (idempotent per run).
    if (runId) {
      recordCodeAgentChecks(
        runId,
        checks.map((check) => ({
          label: check.label,
          command: check.command ?? "",
          ok: check.ok,
          failure: check.failure ?? null,
        })),
      ).catch(() => undefined);
    }
    return checks;
  };

  const runCode = async (plan: AgentPlan, msgId: string, originalPrompt: string) => {
    // Prompt in → auto-coding: the merged Code workspace opens right away so
    // the user sees files, editor and build/run without leaving the dashboard.
    setCodeDockOpen(true);
    // Fast path — the Nexora Code Agent (project open).
    let agentRan = false;
    // Read-only applies to projectless generation too: generation returns a review card,
    // but saving is a separate explicit user action.
    try {
      const probe = await invoke<{ manifest?: { projectId?: string } }>("get_current_project");
      if (probe?.manifest?.projectId) {
        const readId = addWorkStep(msgId, "read", "Code agent: planning", "code_agent_run");
        try {
          const requestId = crypto.randomUUID();
          activeCodeRunRef.current = requestId;
          setActiveCodeRun(requestId);
          const result = await runCodeAgent({
            schemaVersion: 1,
            task: originalPrompt,
            focusFiles: plan.fileName ? [plan.fileName] : [],
            requestId,
            expectedProjectId: currentProject?.manifest.projectId ?? "",
            allowWrites: allowCodeEdits,
          });
          completeWorkStep(msgId, readId, result.status === "succeeded" ? `${result.stepsUsed} steps, ${result.filesWritten.length} file(s)` : result.status);
          for (const step of result.steps) {
            if (step.intent === "finalize") continue;
            const stepIcon = step.intent === "write_files" ? "write" : step.intent === "run_command" ? "run" : "read";
            // A `repair` step gets the friendly intent label + hover text: its
            // summary names the broken reply, which reads like a failed step
            // even though the agent recovered and kept going.
            const row = codeAgentStepRow(step);
            const stepId = addWorkStep(msgId, stepIcon, row.label, undefined, row.title);
            if (step.errorMessage) failWorkStep(msgId, stepId, step.errorMessage);
            else completeWorkStep(msgId, stepId);
          }
          const fileLines = result.filesWritten
            .map((f) => `\`${f.relPath}\` — ${formatBytes(f.bytesWritten)}${f.syntaxChecked ? (f.syntaxCheckPassed ? " ✓" : " ⚠️") : " (unchecked)"}`)
            .join("  \n  ");
          // The agent may have retried itself after unreadable model replies;
          // that failed attempt lives in the run history, so say so here.
          const retryNote = parseRetryNote(result);
          const doneText = `**${result.status === "succeeded" ? "Done" : result.status === "needs_input" ? "Needs input" : result.status === "cancelled" ? "Stopped" : "Run failed"}** ${result.summary}\n\n${fileLines ? `Touched files:\n  ${fileLines}\n\n` : ""}${result.errorMessage ? `⚠️ ${result.errorMessage}` : ""}${retryNote ? `\n\n_${retryNote}_` : ""}`.trim();
          updateMsg(msgId, { text: doneText, card: undefined });
          agentRan = true;
          // Self-checks: the project's own build + test commands run right
          // after a successful run and leave a green/red badge below.
          if (result.status === "succeeded") {
            const checks = await runAutoChecks(msgId, result.runId);
            const badge = checksBadgeLine(checks);
            if (badge) {
              updateMsg(msgId, { text: `${doneText}\n\n${badge}`, card: undefined });
            }
            // Red self-checks open the self-coding maintenance loop: a
            // one-click card that checkpoints with git and has the code agent
            // fix its own failing tests/lint, with one-click rollback after.
            // The loop verifies EVERY check of this run (green + red) after
            // each attempt, so a fix that breaks a green check is caught
            // immediately instead of at the next run.
            const selfFixChecks: SelfFixCheck[] = checks
              .filter((check) => (check.command ?? "") !== "")
              .map((check) => ({
                label: check.label,
                checkCommand: check.command ?? "",
                ok: check.ok,
                failure: check.ok ? undefined : check.failure,
              }));
            const failing = selfFixChecks.filter((check) => !check.ok);
            if (failing.length > 0 && !browserPreview) {
              // Settings → "Auto-fix failing checks": the fix run starts
              // itself. Anything that stops it (option off, read-only edits,
              // the pending query failing) leaves the manual Fix card.
              const autoStarted =
                shouldAutoSelfFix(settings, allowCodeEdits, projectSelfEditAllowed) &&
                (await maybeAutoFix(false));
              if (!autoStarted) {
                const redLabels = failing.map((check) => check.label).join(", ");
                pushAgent(
                  projectSelfEditAllowed
                    ? `🛠 **Self-fix available** — ${redLabels} went red after this run. Take a git checkpoint and let the code agent fix ${failing.length > 1 ? "them" : "it"} automatically; one click rolls everything back.`
                    : `🛠 **Checks went red** — ${redLabels}. This project has self-editing turned off, so the code agent will not touch it (fix by hand, or allow self-editing in Settings). The re-check summary below shows what needs work.`,
                  {
                    kind: "maintenance",
                    status: "error",
                    label: `Self-fix: ${failing.map((check) => check.label).join(", ")}`,
                    error: `${failing.map((check) => check.label).join(", ")} still failing`,
                    selfFix: { checks: selfFixChecks },
                  },
                );
              }
            }
          }
        } catch (err) {
          failWorkStep(msgId, readId, describeError(err));
          updateMsg(msgId, { text: `Code agent failed: ${describeError(err)}. No automatic retry or alternate write path was used.`, card: undefined });
          agentRan = true;
        } finally {
          activeCodeRunRef.current = null;
          setActiveCodeRun(null);
          // The run wrote files — remount the docked workspace so its file
          // tree shows the result immediately.
          setCodeDockKey((key) => key + 1);
        }
      }
    } catch (error) {
      updateMsg(msgId, { text: `Could not verify the open project: ${describeError(error)}. No files were changed.` });
      return;
    }
    if (agentRan) return;

    // Projectless fallback — one-shot generator + review card.
    const readId = addWorkStep(msgId, "read", "Reading workspace files", "project_list_files");
    let files: string[] = [];
    try {
      files = await invoke<string[]>("project_list_files");
    } catch {
      try {
        files = await invoke<string[]>("unity_list_scripts");
      } catch {
        /* no workspace — still generate, save button will guide */
      }
    }
    const targetPath = plan.fileName ?? "";
    let existing = "";
    if (targetPath) {
      existing = await invoke<string>("project_read_file", { relPath: targetPath }).catch(() =>
        invoke<string>("unity_read_script", { relPath: targetPath }).catch(() => ""),
      );
    }

    const lang = detectLanguage(`${originalPrompt} ${plan.subject} ${targetPath}`);
    const useUnityLayout = files.some((f) => f.startsWith("Assets/")) && lang.ext === "cs";
    const history = buildHistory().slice(-8);
    const systemParts = [
      "You are Nexora Studio's all-rounder code generator for ANY platform: Unity/C# games, desktop apps, web apps, mobile apps (Flutter/Dart, Kotlin, Swift), scripts and tools.",
      `Target language/file type: ${lang.label}. Reply with the COMPLETE file content only.`,
      "The very first line must be exactly: // FILE: <relative path or Name.ext> — with the right extension for the language.",
      "No markdown fences, no explanations outside code comments. Code must be complete and runnable on the target platform.",
      existing ? "You are EDITING an existing file — return the full updated file." : "Create a new, self-contained file.",
    ];
    const contextParts = [
      files.length ? `Files in the user's project:\n${files.slice(0, 80).join("\n")}` : "",
      existing ? `Current content of the target file:\n${existing}` : "",
    ].filter(Boolean);

    try {
      const response = await invoke<{ content: string }>("llm_chat_command", {
        messages: [
          { role: "system", content: systemParts.join(" ") },
          ...contextParts.map((content) => ({ role: "system", content })),
          ...history.map((m) => ({ role: m.role, content: m.content })),
          { role: "user", content: originalPrompt },
        ],
        maxTokens: 2400,
        temperature: 0.3,
      });
      let content = response.content.trim();
      let fileName = plan.fileName ?? "";
      const fileMatch = content.match(/^\/\/\s*FILE:\s*(\S+)\s*$/im);
      if (fileMatch) {
        fileName = fileMatch[1];
        content = content.replace(fileMatch[0], "").trim();
      }
      content = content.replace(/^```[a-z]*\s*/i, "").replace(/```\s*$/, "").trim();
      if (!fileName) {
        const words = plan.subject.split(/[^a-zA-Z]+/).filter(Boolean).slice(0, 4)
          .map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join("");
        fileName = `src/${words || "NexoraScript"}.${lang.ext}`;
      }
      if (!/\.[a-z0-9]+$/i.test(fileName)) fileName += `.${lang.ext}`;
      if (!fileName.includes("/") && !fileName.startsWith("Assets/")) {
        fileName = fileName.toLowerCase().endsWith(".cs") && useUnityLayout ? `Assets/Scripts/${fileName}` : `src/${fileName}`;
      }
      if (!content) throw new Error("the model returned an empty file");
      completeWorkStep(msgId, readId, files.length ? `${files.length} files` : "no workspace");
      addWorkStep(msgId, "write", `Generated ${fileName}`, "llm_chat_command — code");
      updateMsg(msgId, {
        text: `${existing ? "Updated" : "Generated"} ${fileName} ✓ — review the code below, then save it into your project.`,
      });
      updateCard(msgId, { kind: "code", status: "ready", label: fileName, fileName, content, busy: false });
    } catch (err) {
      failWorkStep(msgId, readId, describeError(err));
      updateMsg(msgId, {
        text: `Code generation failed: ${describeError(err)}\n${codeFailureHint(describeError(err))}`,
        card: undefined,
      });
    }
  };

  const handleSaveCode = async (msgId: string, card: ResultCard) => {
    if (!card.fileName || !card.content) return;
    const relPath = card.fileName ?? "src/NexoraScript.txt";
    const saveId = addWorkStep(msgId, "write", `Saving ${relPath}`, `project_write_file ${relPath}`);
    updateCard(msgId, { busy: true });
    try {
      await invoke<string>("project_write_file", { relPath, content: card.content });
      completeWorkStep(msgId, saveId, "saved");
      updateCard(msgId, { status: "approved", busy: false });
      updateMsg(msgId, { text: `${card.fileName} saved to your project ✓ (${relPath}).` });
    } catch (err) {
      failWorkStep(msgId, saveId, err instanceof Error ? err.message : String(err));
      updateCard(msgId, { busy: false, error: err instanceof Error ? err.message : String(err) });
    }
  };

  /** Ask the user how an autonomous flow should proceed.
   *
   * Nothing is approved before this answer: the previous code approved the
   * concept and the final mesh itself, which made a pipeline decision
   * indistinguishable from a human one in the audit trail. */
  const presentAutonomyConsent = (
    plan: AgentPlan,
    msgId: string,
    flow: ConsentFlow,
    context: { prompt?: string; highEnd?: boolean } = {},
  ) => {
    const copy = AUTONOMY_CONSENT_COPY[flow];
    updateMsg(msgId, {
      text: copy.text,
      card: {
        kind: "consent",
        status: "ready",
        label: copy.label,
        consent: { flow, plan, ...context },
      },
    });
  };

  /** Apply the user's explicit answer to a consent card.
   *
   * "Review each step" generates the concept and stops at the image review
   * card, so approval stays a genuine next action. "Run autonomously" records
   * one scoped, expiring consent and passes its id to every system approval in
   * the plan; the backend refuses any of them without it. */
  const handleAutonomyChoice = async (
    msgId: string,
    card: ResultCard,
    choice: "autonomous" | "review",
  ) => {
    const request = card.consent;
    if (!request || card.busy) return;
    updateCard(msgId, { busy: true });
    if (choice === "review") {
      try {
        const { assetId, previewUrl } = await runImage(request.plan, msgId, {});
        updateMsg(msgId, {
          text:
            request.flow === "full_game"
              ? "Concept ready ✓ — review it, then approve to continue. (A full game build approves the asset and assembles it into Unity in one run, so it needs the autonomous choice; nothing was approved.)"
              : "Concept ready ✓ — review it, then approve to continue to 3D.",
          card: { kind: "image", status: "ready", label: request.plan.subject, assetId, previewUrl },
        });
      } catch (error) {
        const message = describeError(error);
        updateMsg(msgId, {
          text: `Concept generation failed: ${message}`,
          card: { kind: "consent", status: "error", label: card.label, consent: request, busy: false, error: message },
        });
      }
      return;
    }
    let consentId: string | null = null;
    let completed = false;
    let finalAssetId: string | null = null;
    try {
      const consent = await grantAutonomyConsent(AUTONOMY_SCOPE_ASSET_PIPELINE, msgId);
      consentId = consent.consentId;
      if (request.flow === "asset_pack") {
        finalAssetId = await runAssetPack(request.plan, msgId, consent.consentId);
      } else if (request.flow === "full_pipeline") {
        const pipelinedAssetId = await runFullPipeline(request.plan, msgId, consent.consentId);
        finalAssetId = pipelinedAssetId ?? null;
      } else {
        const deliveredAssetId = await runFullGame(
          request.plan,
          msgId,
          request.prompt ?? "",
          request.highEnd ?? false,
          consent.consentId,
        );
        finalAssetId = deliveredAssetId ?? null;
      }
      completed = true;
    } catch (error) {
      const message = describeError(error);
      updateMsg(msgId, {
        text: `Autonomy stopped: ${message}`,
        card: { kind: "consent", status: "error", label: card.label, consent: request, busy: false, error: message },
      });
    } finally {
      // The grant authorized this plan, not the session: retire it now so a
      // later press cannot silently reuse it. The reason is recorded with the
      // retirement so the approvals it authorized can be explained later
      // ("the run finished" is not "you revoked it"), and retiring it still
      // invalidates them — nothing here makes an approval usable again.
      if (consentId) {
        const reason = completed ? "flow_completed" : "flow_failed";
        await revokeAutonomyConsent(consentId, reason).catch(() => undefined);
      }
      // The card must show what the backend says *now*: the flow just retired the
      // grant and may have recorded a delivery, so a card left stale would claim
      // (or hide) an authorization that no longer exists until the next reload.
      if (finalAssetId) await refreshApprovalState(finalAssetId);
    }
  };

  /** Autonomous multi-step pack: image → 3D → optimized asset.
   *
   * Every approval is a SYSTEM decision inside `consentId`; the backend refuses
   * it when the grant is missing, expired, revoked or from another plan. */
  const runAssetPack = async (plan: AgentPlan, msgId: string, consentId: string) => {
    const stepLog: string[] = [];
    const mark = (n: number, total: number, text: string) => {
      stepLog.push(`✓ Step ${n}/${total}`);
      updateMsg(msgId, { text: `${stepLog.join("  ")}\n${text}` });
    };

    const total = 3;
    updateMsg(msgId, { text: "Step 1/3 — Generating concept image…" });
    const holder: { jobId?: string } = {};
    const { assetId: imageAssetId } = await runImage(plan, msgId, holder);
    await approveImageAssetAutonomously(imageAssetId, holder.jobId ?? null, consentId, msgId);
    mark(1, total, "Step 1/3 ✓ Concept image ready & approved by your autonomy consent.");

    updateMsg(msgId, {
      text: `${stepLog.join("  ")}\nStep 2/3 — 3D generation from the approved concept (${QUALITY_LABEL[plan.quality]}). On a 4 GB GPU this can take ~25-40 minutes…`,
    });
    const { assetId: assetId3d, processingJobId } = await runModel3d(plan, msgId, imageAssetId);
    mark(2, total, "Step 2/3 ✓ 3D clean + PBR painted + LODs ready.");

    updateMsg(msgId, { text: `${stepLog.join("  ")}\nStep 3/3 — Approving the final asset…` });
    await approveModel3dAssetAutonomously(assetId3d, processingJobId, consentId, msgId);
    updateCard(msgId, {
      kind: "model3d",
      status: "approved",
      assetId: assetId3d,
      processingJobId,
      label: plan.subject,
      busy: false,
    });
    mark(3, total, "Step 3/3 ✓ Asset approved & saved to the Assets library.");

    // Bonus step — deploy to Unity when a project is discoverable.
    try {
      const root = await discoverUnityProject();
      if (root) {
        const { unity } = detectCategory(plan.subject);
        const unityDeployment = await deployModel3dToUnity(assetId3d, root, unity);
        updateCard(msgId, {
          status: "deployed",
          unityRoot: root,
          fbxNote: presentUnityFbxTwin(unityDeployment),
        });
        updateMsg(msgId, { text: `${stepLog.join("  ")}\n🏁 Asset pack complete — deployed to Unity!` });
        return assetId3d;
      }
      updateMsg(msgId, {
        text: `${stepLog.join("  ")}\n🏁 Asset pack complete! (Unity project not found — use the 🎮 Send to Unity button on the card when ready.)`,
      });
    } catch {
      updateMsg(msgId, {
        text: `${stepLog.join("  ")}\n🏁 Asset pack complete! (Unity deploy failed — use the 🎮 Send to Unity button on the card to retry.)`,
      });
    }
    return assetId3d;
  };

  /**
   * One prompt → ready-to-play game: hero asset (image → 3D → approved) +
   * complete gameplay code (bootstrap / player / game rules) + assembly into
   * the installed Unity project. The user presses Play and the game runs.
   *
   * Every approval in this chain is a SYSTEM decision inside `consentId` — the
   * grant the user made on the consent card. The backend refuses it when the
   * grant is missing, expired, revoked or from another plan, so this flow can
   * never record a pipeline decision as a human one.
   */
  const runFullGame = async (
    plan: AgentPlan,
    msgId: string,
    originalPrompt: string,
    highEnd: boolean,
    consentId: string,
  ) => {
    const stepLog: string[] = [];
    const mark = (n: number, total: number, text: string) => {
      stepLog.push(`✓ Step ${n}/${total}`);
      updateMsg(msgId, { text: `${stepLog.join("  ")}\n${text}` });
    };
    const total = 5;

    // 1/5 — hero concept image.
    updateMsg(msgId, { text: "Step 1/5 — Generating the hero concept image…" });
    const holder: { jobId?: string } = {};
    const { assetId: imageAssetId } = await runImage(plan, msgId, holder);
    await approveImageAssetAutonomously(imageAssetId, holder.jobId ?? null, consentId, msgId);
    mark(1, total, "Step 1/5 ✓ Hero concept image ready & approved by your autonomy consent.");

    // 2/5 — hero 3D asset.
    updateMsg(msgId, {
      text: `${stepLog.join("  ")}\nStep 2/5 — Building the hero 3D asset (${QUALITY_LABEL[plan.quality]}). On a 4 GB GPU this can take ~25-40 minutes…`,
    });
    const { assetId: assetId3d, processingJobId } = await runModel3d(plan, msgId, imageAssetId);
    await approveModel3dAssetAutonomously(assetId3d, processingJobId, consentId, msgId);
    mark(2, total, "Step 2/5 ✓ Hero 3D asset generated & approved by your autonomy consent.");

    // 3/5 — full game code, generated file by file: one LLM call per file so
    // a big game never truncates mid-file, all driven by one shared design
    // brief so the six systems stay consistent.
    updateMsg(msgId, { text: `${stepLog.join("  ")}\nStep 3/5 — Designing the game, then writing every system file by file…` });
    // Per-file generation progress: one timeline step per game system pass,
    // all queued upfront so the user sees the whole 6-pass pipeline with live
    // status (⏳ waiting → ✍️ writing → ✅ done / ❌ failed).
    const designId = addWorkStep(msgId, "think", "Game design brief", "llm_chat_command — GAME_DESIGN_SYSTEM");
    const passIds = GAME_FILE_SPECS.map((spec, index) =>
      queueWorkStep(msgId, "write", `${index + 1}/${GAME_FILE_SPECS.length} ${gamePassLabel(spec)}`),
    );
    const design = await runGameBuilderCall(GAME_DESIGN_SYSTEM, originalPrompt, 1200).catch(
      () => originalPrompt,
    );
    completeWorkStep(msgId, designId, "shared brief ready");
    const files: GeneratedGameFile[] = [];
    for (const [index, spec] of GAME_FILE_SPECS.entries()) {
      const passId = passIds[index];
      updateMsg(msgId, {
        text: `${stepLog.join("  ")}\nStep 3/5 — Writing ${gamePassLabel(spec)} (${index + 1}/${GAME_FILE_SPECS.length})…`,
      });
      startWorkStep(msgId, passId, `llm_chat_command — pass ${index + 1}/${GAME_FILE_SPECS.length}`);
      let file: GeneratedGameFile | null = null;
      let rejection: string | null = null;
      for (let attempt = 0; attempt < 2 && !file; attempt++) {
        if (attempt > 0) {
          setStepCommand(
            msgId,
            passId,
            `llm_chat_command — pass ${index + 1}/${GAME_FILE_SPECS.length} · retrying (attempt ${attempt + 1}/2${rejection ? ` — ${rejection}` : ""})`,
          );
        }
        const content = await runGameBuilderCall(
          gameFileSystemPrompt(spec, highEnd),
          gameFileUserPrompt(spec, design, originalPrompt, rejection),
          4000,
        ).catch(() => "");
        const parsed = parseSingleGeneratedFile(content, spec.relPath);
        // Runtime-only guard: code touching UnityEditor/editor-only APIs is
        // rejected HERE — before it can ever reach `unity_write_script` — and
        // the retry is told exactly why so the model can rewrite the file.
        const refs = parsed.content ? findEditorApiRefs(parsed.content) : [];
        rejection = refs.length > 0 ? describeEditorApiRefs(refs) : null;
        if (parsed.content && refs.length === 0) file = parsed;
      }
      if (!file) {
        if (rejection) {
          failWorkStep(msgId, passId, `rejected — ${rejection}`);
          throw new Error(`${spec.relPath} was rejected: ${rejection} — try again`);
        }
        failWorkStep(msgId, passId, `the model returned no code for ${spec.relPath}`);
        throw new Error(`the game-code model returned nothing for ${spec.relPath} — try again`);
      }
      files.push(file);
      completeWorkStep(msgId, passId, `${file.content.split("\n").length} lines`);
    }
    mark(3, total, `Step 3/5 ✓ Gameplay code ready (${files.map((f) => `\`${f.fileName.split("/").pop() ?? f.fileName}\``).join(", ")}).`);

    // Post-build report card: which AAA graphics signals the assembled game
    // code actually contains (shadows, fog, particles, materials, …) — shown
    // whether or not a Unity project is open yet.
    const graphicsReport = formatGraphicsReport(
      buildGraphicsReport([
        ...UNITY_GAME_KIT,
        ...(highEnd ? UNITY_URP_UPGRADE_KIT : []),
        ...files,
      ]),
    );

    // Game preview panel: a 2D mockup of the look the code just set up
    // (lighting rig, materials, camera) — posted the moment the game code is
    // complete, so the user sees the scene's look in-app BEFORE opening Unity
    // (whether or not a Unity project is open yet).
    pushAgent(
      "🖼️ **Game preview** — lighting, materials and camera of the game, drawn from the code just generated (a 2D mockup — Unity renders the real thing):",
      {
        kind: "game_preview",
        status: "ready",
        label: "Game look preview — lighting · materials · camera",
        look: buildSceneLook(files, design),
      },
    );

    // 4/5 + 5/5 — assemble into the installed engine.
    const root = await discoverUnityProject();
    if (!root) {
      updateMsg(msgId, {
        text: `${stepLog.join("  ")}\nStep 4/5 — No Unity project found, so the game was not assembled. Create or open a Unity project (Projects → New Unity Project), then ask me again — the hero asset is safe in the Assets library.

${graphicsReport}`,
      });
      updateCard(msgId, { kind: "code", status: "ready", label: files[0].fileName, fileName: files[0].fileName, content: files[0].content, busy: false });
      // The hero asset exists and its grant is about to be retired, so the
      // caller must still refresh its lifecycle: returning nothing here would
      // leave that asset's approval state stale until the next reload. The
      // message above and the control flow stay exactly as they were.
      return assetId3d;
    }
    updateMsg(msgId, { text: `${stepLog.join("  ")}\nStep 4/5 — Installing the NexoraKit graphics kit${highEnd ? " + URP high-end upgrade pass" : ""} + game scripts into the Unity project…` });
    for (const kitFile of UNITY_GAME_KIT) {
      await invoke<string>("unity_write_script", { relPath: kitFile.fileName, content: kitFile.content });
    }
    if (highEnd) {
      for (const upgradeFile of UNITY_URP_UPGRADE_KIT) {
        await invoke<string>("unity_write_script", { relPath: upgradeFile.fileName, content: upgradeFile.content });
      }
    }
    for (const file of files) {
      await invoke<string>("unity_write_script", { relPath: file.fileName, content: file.content });
    }
    // High-end mode: the manifest step adds the URP package so Unity resolves
    // it on the next refresh. An existing URP pin is respected; a failure is
    // reported but never blocks the game itself.
    let urpNote = "";
    if (highEnd) {
      urpNote = await enableUnityUrp()
        .then((report) => `\n✨ ${report.detail}`)
        .catch((error) => `\n⚠ Could not add URP to the project manifest: ${presentCodeWorkspaceError(error)} — the game still runs, without the high-end pass.`);
    }
    mark(4, total, `Step 4/5 ✓ ${UNITY_GAME_KIT.length + (highEnd ? UNITY_URP_UPGRADE_KIT.length : 0)} kit + ${files.length} game scripts installed in \`Assets/Scripts/Nexora/\`.${urpNote}`);

    updateMsg(msgId, { text: `${stepLog.join("  ")}\nStep 5/5 — Deploying the hero 3D asset into the project…` });
    const { unity } = detectCategory(plan.subject);
    const unityDeployment = await deployModel3dToUnity(assetId3d, root, unity);
    updateCard(msgId, {
      kind: "model3d",
      status: "deployed",
      assetId: assetId3d,
      processingJobId,
      label: plan.subject,
      unityRoot: root,
      busy: false,
      fbxNote: presentUnityFbxTwin(unityDeployment),
    });
    mark(5, total, "Step 5/5 ✓ Hero asset deployed.");
    updateMsg(msgId, {
      text: `${stepLog.join("  ")}\n\n🎮 **Your game is ready to play.** Open the Unity project, open ANY scene and press **Play** — the game builds itself at runtime (no scene setup needed).${highEnd ? " ✨ High-end graphics activate on Play — bloom, ACES color grading and Shader Graph materials (let Unity finish importing the URP package first)." : ""}

${graphicsReport}`,
    });
    // One-click launcher: the batchmode compile check runs first (the Editor
    // locks the project once it has it open, so no fresh compile can run
    // after), then Unity opens with the generated game.
    pushAgent(
      "🚀 **Open in Unity** — one click runs a batchmode compile check, then opens the project in the Editor. Open ANY scene there and press **Play**:",
      {
        kind: "unity_launcher",
        status: "ready",
        label: `Open in Unity — ${root}`,
        unityRoot: root,
      },
    );
    return assetId3d;
  };

  /**
   * Midjourney mode flow:
   * 1. Ask the chat model (MJ persona) to distill the user's text into one
   *    polished, MJ-style English prompt (subject + style + camera + light).
   * 2. Show that prompt in the thread so the user sees exactly what will be
   *    generated.
   * 3. Immediately execute it as a real image job using the existing
   *    engine, reusing the Agent-mode image card UI (approve / escalate to 3D).
   */
  const runMidjourney = async (plan: AgentPlan, msgId: string, originalPrompt: string) => {
    // Browser dev preview has no Tauri backend — explain instead of crashing.
    if (!(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) {
      updateMsg(msgId, {
        text:
          "I'm the Midjourney window: your text becomes a polished MJ prompt, then it runs through the image engine as a real job.\n\n**To actually generate, open the desktop app** (this browser preview has no AI backend wired) — or configure a key in ⚙️ AI Settings inside the app.\n\nMeanwhile, here is how I'd phrase your idea as a Midjourney prompt:\n> " +
          (plan.subject || originalPrompt) +
          " --ar 16:9",
        card: undefined,
      });
      return;
    }
    let executedPlan: AgentPlan | null = null;
    try {
      const mjId = addWorkStep(msgId, "think", "Crafting your Midjourney prompt", "llm_chat_command — prompt engineer");
      updateMsg(msgId, { text: "Crafting your Midjourney prompt..." });
      let mjPrompt = "";
      try {
        // Budget raised 160 → 400 (a too-tight budget makes Gemini return
        // ""); invokeChatGuarded retries once at 4× if the reply is still blank.
        const response = await invokeChatGuarded(
          [
            {
              role: "system",
              content:
                "You are a Midjourney prompt engineer. Turn the user's description into ONE polished Midjourney-style English prompt: vivid subject, style, lighting, camera, mood, parameter hints (e.g. --ar 16:9). Reply with ONLY the prompt line, no preamble, no explanation, keep it under 60 words.",
            },
            { role: "user", content: originalPrompt },
          ],
          400,
          0.8,
        );
        mjPrompt = response.content.trim().replace(/^["'`]+|["'`]+$/g, "");
        // Empty-content guard: never render a blank MJ prompt — send an
        // empty reply down the same fallback as a failed call.
        if (!mjPrompt) throw new Error("model returned an empty prompt");
      } catch (err) {
        // No model configured / model failed: fall back to the interpreted
        // subject so the feature still works end-to-end.
        mjPrompt = plan.subject || originalPrompt;
        completeWorkStep(msgId, mjId, "used raw description");
        updateMsg(msgId, {
          text: `Couldn't polish the prompt with the model (${describeError(err)}) — using your description directly.`,
        });
      }

      completeWorkStep(msgId, mjId, "prompt ready");
      updateMsg(msgId, {
        text: `**Midjourney prompt:**\n> ${mjPrompt}\n\nGenerating the image now...`,
      });

      executedPlan = { ...plan, subject: mjPrompt, count: 1 };
      const { assetId, previewUrl } = await runImage(executedPlan, msgId, {});
      updateMsg(msgId, {
        text: `Image ready ✓ from the Midjourney prompt:\n> ${mjPrompt}\n\nApprove it, or turn it into a 3D asset.`,
        card: {
          kind: "image",
          status: "ready",
          label: mjPrompt,
          assetId,
          previewUrl,
          jobId: undefined,
        },
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      failRunningSteps(msgId, message);
      updateMsg(msgId, {
        text: `Midjourney image job failed: ${message}`,
        card: {
          kind: "image",
          status: "error",
          label: executedPlan?.subject || plan.subject || originalPrompt,
          error: message,
          retry: {
            plan: executedPlan ?? { ...plan, subject: plan.subject || originalPrompt, count: 1 },
            jobId: imageJobIdOf(err),
            mode: "midjourney",
          },
        },
      });
    }
  };

  const runPlan = async (
    plan: AgentPlan,
    msgId: string,
    originalPrompt: string,
    small = false,
    files: ChatAttachment[] = [],
  ) => {
    // Chat/smalltalk messages are pure conversation — never attach a work
    // card (its label echoed the user's question under the reply, reading
    // like a duplicated question). Only media/code intents get a card.
    const cardBase: ResultCard = {
      kind: plan.intent === "video" ? "video" : plan.intent === "image" ? "image" : "model3d",
      status: "working",
      label: plan.subject,
    };
    if (plan.intent !== "chat" && !small) updateMsg(msgId, { card: cardBase });

    if (plan.intent === "chat") {
      // Plain chat: no timeline rows — the agent answers like a normal
      // chatbot. Only real work orders (image/3D/video/code) log steps.
      const readId = "";
      const activeLabel = llmConfig ? `${llmConfig.activeProvider} / ${llmConfig.providers[llmConfig.activeProvider]?.model ?? "?"}` : "model";
      const thinkId = "";
      void activeLabel;
      // Deterministic small-talk answers: greetings/simple questions get an
      // instant native reply in the user's own language — no model call, so
      // the language is exactly mirrored (no "I'm good, thank you" in English
      // for a Roman-Urdu greeting).
      if (small) {
        const t = originalPrompt.toLowerCase();
        const roman = /\b(kia|kya|hal|hen|hain|he|ap|aap|kaise|kaisa|kaisay|shukriya|salam|assalam|acha|theek|nahi)\b/i.test(t);
        const isGreeting = /^(hi+|hey+|hello+|yo+|sup|aoa|namaste|salam|assalam|asalam|kia hal|kya hal|kaise ho|kaisa he|kaisay ho)/i.test(t);
        const isHowAreYou = /\b(how are you|kaise ho|kaisa he|kaisay ho|kia hal|kya hal|kaisi halat|hal chal)\b/i.test(t);
        const isThanks = /^(thanks?|thank,?you|shukriya|bye|ok(ay)?|great|nice|cool|awesome)\b/i.test(t);
        let line = roman
          ? isThanks
            ? "Koi baat nahi! 👋"
            : isHowAreYou || isGreeting
              ? "Main bilkul theek hoon, shukriya! 😊 Aap sunain? Kya banaun aaj — image, video, 3D ya code?"
              : "Ji bilkul! Poochhiye, main hoon hi. 😊"
          : isThanks
            ? "Anytime! 👋"
            : isHowAreYou || isGreeting
              ? "I'm doing great, thanks! 😊 What are we building today — image, video, 3D, or code?"
              : "Sure — ask me anything! 😊";
        // Human touch: sending the identical canned line twice in a row reads
        // like a bot. If the last assistant bubble already says this, answer
        // with a short natural variant instead of a copy-paste.
        const lastReply = messagesRef.current
          .slice()
          .reverse()
          .find((m) => m.role === "agent");
        if (lastReply?.text === line) {
          line = roman
            ? "Sab theek! 😊 Ab bataiye — kya banayein?"
            : "All good! 😊 What should we make this time — image, video, 3D, or code?";
        }
        updateMsg(msgId, { text: line, card: undefined });
        return;
      }
      // --- File-aware project context -------------------------------------
      // Pass 0: gather the workspace file listing (all-rounder workspace first,
      // Unity scripts fallback). Pass 1: ask the model which of those files
      // (if any) it needs to answer well. Pass 2: inject the raw content of up
      // to 5 matched files (16 KB each) as an extra system message so answers
      // can quote and explain the user's actual code.
      // Only a question that names code needs the project in front of the
      // model: listing the files and picking from them is a second model call,
      // so a general question is answered sooner without either.
      const wantsProject = mentionsProjectFiles(originalPrompt);
      let projectContext = "";
      let fileListing: string[] = [];
      if (wantsProject) {
        try {
          fileListing = await invoke<string[]>("project_list_files").catch(() =>
            invoke<string[]>("unity_list_scripts").catch(() => []),
          );
          if (fileListing.length) {
            projectContext = `The user's project contains these code files (you may reference them in answers):\n${fileListing.slice(0, 120).join("\n")}`;
          }
        } catch {
          /* no open project — plain chat */
        }
      }

      let fileContentsContext = "";
      /** Files whose contents were actually injected — cited in the answer. */
      const usedFiles: string[] = [];
      if (fileListing.length) {
        try {
          // Budget raised 300 → 600, with one 4× retry from invokeChatGuarded
          // for blank replies; a still-blank reply simply yields zero picks and
          // falls back to the listing-only context below.
          const pickResponse = await invokeChatGuarded(
            [
              {
                role: "system",
                content:
                  "You are deciding which project files are needed to answer the user's question. From the numbered file list, reply with ONLY the file paths you need, one per line, maximum 5, exactly as they appear in the list. If none are needed, reply with exactly: NONE",
              },
              {
                role: "user",
                content: `File list:\n${fileListing.slice(0, 120).map((f, i) => `${i + 1}. ${f}`).join("\n")}\n\nQuestion: ${originalPrompt}`,
              },
            ],
            600,
            0,
          );
          const picked = (pickResponse.content ?? "")
            .split(/\r?\n/)
            .map((line) => line.trim().replace(/^\d+[.)]\s*/, "").replace(/^[\-`*]\s*/, ""))
            .filter((line) => line && !/^NONE$/i.test(line))
            .filter((line) => fileListing.includes(line));
          const uniquePicked = [...new Set(picked)].slice(0, 5);
          if (uniquePicked.length) {
            const chunks: string[] = [];
            for (const rel of uniquePicked) {
              setStepCommand(msgId, readId, `project_read_file ${rel}`);
              const content = await invoke<string>("project_read_file", { relPath: rel }).catch(() =>
                invoke<string>("unity_read_script", { relPath: rel }).catch(() => null),
              );
              if (!content) continue;
              const clipped = content.length > 16_000 ? `${content.slice(0, 16_000)}\n… (truncated at 16 KB)` : content;
              usedFiles.push(rel);
              chunks.push(`--- ${rel} ---\n${clipped}`);
            }
            if (chunks.length) {
              fileContentsContext = `Relevant project files, pulled from the user's workspace to answer accurately:\n\n${chunks.join("\n\n")}`;
            }
          }
        } catch {
          /* file-pick pass failed — fall back to listing-only context */
        }
      }
      // Citations are UI provenance, not conversation — strip them before an
      // assistant message re-enters the model's context window.
      const context = messagesRef.current
        .filter((m) => m.id !== msgId && m.text !== AGENT_WELCOME && !m.card)
        .slice(-24)
        .map((m) => ({ role: (m.role === "user" ? "user" : "assistant") as "user" | "assistant", content: stripFileCitations(m.text) }));
      const hasImages = attachmentImages(files).length > 0;
      try {
        // Streamed: the answer builds up in the bubble instead of appearing
        // after the whole reply is generated.
        const chatMessages: ChatMessage[] = [
          ...(looksLikeRomanUrdu(originalPrompt)
            ? [{ role: "system" as const, content: ROMAN_URDU_INSTRUCTION }]
            : []),
          { role: "system", content: mode === "midjourney" ? MIDJOURNEY_SYSTEM_PROMPT : CHAT_SYSTEM_PROMPT },
          ...(projectContext ? [{ role: "system" as const, content: projectContext }] : []),
          ...(fileContentsContext ? [{ role: "system" as const, content: fileContentsContext }] : []),
          ...context,
          { role: "user" as const, content: originalPrompt },
        ];
        // A conversational turn is a short answer; capping it means the model
        // stops sooner instead of writing a page nobody asked for.
        const response = await invokeChatStream(
          chatMessages,
          plan.source === "heuristic" ? 900 : 2200,
          0.7,
          (text) => updateMsg(msgId, { text }),
          attachmentImages(files),
          (notice) =>
            updateMsg(msgId, {
              text: `⚡ ${notice.reason} — retrying with ${providerDisplayName(notice.to)}…`,
            }),
        );
        const answerText =
          response.isFallback && response.fallbackFrom
            ? `${response.content}\n⚡ ${providerDisplayName(response.provider)} — ${response.model} ne jawab diya (${providerDisplayName(response.fallbackFrom)} se jawab nahi mila).`
            : response.smartAuto
              ? `${response.content}\n✦ Smart Auto — ${providerDisplayName(response.provider)} · ${response.model} answered (NEXORA Smart Brain chose it for this turn).`
              : response.content;
        if (readId) completeWorkStep(msgId, readId, usedFiles.length ? `${usedFiles.length} files` : "general question");
        if (thinkId) completeWorkStep(msgId, thinkId, "answered");
        updateMsg(msgId, {
          text: answerText + formatFileCitations(usedFiles),
          card: undefined,
        });
      } catch (err) {
        const raw = describeError(err);
        if (thinkId) failWorkStep(msgId, thinkId, raw);
        updateMsg(msgId, {
          text: chatFailureText(raw, hasImages),
          card: undefined,
        });
      }
      return;
    }

    try {
      if (plan.intent === "image") {
        const { assetId, previewUrl } = await runImage(plan, msgId, {});
        updateMsg(msgId, {
          text: "Image ready ✓ — approve it, or turn this concept into a 3D asset.",
          card: { ...cardBase, status: "ready", assetId, previewUrl },
        });
        return;
      }

    if (plan.intent === "video") {
      const vidId = addWorkStep(msgId, "run", "Generating video (low-VRAM Wan profile)", "video job — creating");
      updateMsg(msgId, { text: "Generating video (low-VRAM Wan profile)..." });
        const created = await createVideoGenerationJob({
          request: {
            schemaVersion: 1,
            mode: "text_to_video",
            prompt: plan.subject,
            negativePrompt: plan.negativePrompt,
            width: 320,
            height: 192,
            frameCount: 9,
            fps: 8,
            seed: null,
            profile: VIDEO_GENERATION_PROFILE_ID,
            sourceAssetId: null,
          },
          providerId: VIDEO_PROVIDER_ID,
        });
        const videoJobId = created.job.jobId;
        setStepCommand(msgId, vidId, videoJobCommand(videoJobId, null, created.job));
        const result = await pollJob(
          () => getVideoGenerationResult(videoJobId),
          (r) => r.status,
          30 * 60 * 1000,
          // Live percent inline on the plan card (same number the Job Monitor
          // shows) — the job's progress column, updated by the video backend.
          async () => {
            const job = await getJobDetails(videoJobId).catch(() => null);
            if (job) setStepCommand(msgId, vidId, videoJobCommand(videoJobId, job.progress, job), job.progress);
          },
        );
        if (result.status !== "completed" || !result.assetIds.length) {
          throw new Error(`video job ${result.status}`);
        }
        const assetId = result.assetIds[0];
        const previewUrl = await getAssetPreview(assetId).catch(() => undefined);
        completeWorkStep(msgId, vidId, "video ready");
        updateMsg(msgId, {
          text: "Video ready ✓ (saved to the Assets library).",
          card: { ...cardBase, status: "ready", assetId, previewUrl },
        });
        return;
      }

      if (plan.intent === "model3d") {
        const { assetId, processingJobId } = await runModel3d(plan, msgId, null);
        updateMsg(msgId, {
          text: "3D asset clean + painted + LODs ready ✓ — approve it, then send to Unity.",
          card: { ...cardBase, status: "ready", assetId, processingJobId },
        });
        return;
      }

      // full_pipeline: concept image -> 3D -> processing. Approval requires an
      // explicit user decision, so the flow starts from a consent card.
      presentAutonomyConsent(plan, msgId, "full_pipeline");
      return;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      failRunningSteps(msgId, message);
      updateMsg(msgId, {
        text: `Hit a snag: ${message}`,
        card: small
          ? undefined
          : {
              ...cardBase,
              status: "error",
              error: message,
              ...(plan.intent === "image"
                ? { retry: { plan, jobId: imageJobIdOf(err), mode: "agent" as const } }
                : {}),
            },
      });
    }
  };

  /** Recent conversation for LLM context (long-session memory). Skips UI noise:
   *  welcome, plan-progress and step-log messages. */
  const buildHistory = (): { role: "user" | "assistant"; content: string }[] =>
    messagesRef.current
      .filter(
        (m) =>
          !m.card &&
          m.text !== AGENT_WELCOME &&
          !m.text.startsWith("Understanding your request") &&
          !m.text.startsWith("Understood —") &&
          !m.text.startsWith("✓") &&
          !/Step \d\/\d/.test(m.text),
      )
      .slice(-16)
      .map((m) => ({ role: m.role === "user" ? "user" : "assistant", content: m.text }));

  const runAgent = async (prompt: string, files: ChatAttachment[] = []) => {
    // The queue drains itself through this guard: by the time it calls back in,
    // the finished turn has already released `busyRef`.
    if (busyRef.current || !historyReady) return;
    if (browserPreview) {
      setUiError("Browser preview has no desktop backend. Open Nexora desktop to run models, edit files, or generate assets.");
      return;
    }
    setUiError("");
    followLatestRef.current = true;
    setFollowLatest(true);
    setInput("");
    setHistoryPos(null);
    draftRef.current = "";
    setAttachments([]);
    setAttachmentError("");
    busyRef.current = true;
    setBusy(true);
    setBusyStage(CLASSIFY_STAGE);
    pushUser(prompt, files);
    // Attachment text is real context, not decoration: it goes to the planner
    // and every downstream model call. Images travel separately as visual input.
    const attachmentContext = buildAttachmentContext(files);
    const workPrompt = attachmentContext
      ? `${attachmentContext}\n\nUSER REQUEST:\n${prompt}`
      : prompt;
    // Simple smalltalk/salams skip the plan interpreter AND the work timeline
    // — the agent just answers like a chatbot (no To-dos, no step rows).
    const small = isSmallTalk(prompt);
    // A message with no work words cannot be anything but chat, and the planner
    // can cost up to 25 s before the answer starts. Skip it: the fast path is
    // one streamed model call instead of two.
    const quick = !small && !needsPlanning(prompt);
    const skipPlanner = small || quick;
    const planMsgId = pushAgent(skipPlanner ? "" : "Understanding your request...");
    if (!skipPlanner) {
      beginWork(planMsgId);
    }
    const thinkId = skipPlanner ? "" : addWorkStep(planMsgId, "think", CLASSIFY_STAGE, "agent_interpret_prompt");
    liveStepRef.current = skipPlanner ? null : { msgId: planMsgId, stepId: thinkId };
    try {
      // Browser dev preview: no Tauri backend to interpret prompts.
      const isBrowserDev = !(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
      const plan: AgentPlan = skipPlanner
        ? { intent: "chat", summary: "", subject: prompt, negativePrompt: null, quality: "standard", count: 1, steps: [], fileName: null, source: "heuristic" }
        : isBrowserDev
        ? {
            intent: mode === "midjourney" ? "image" : mode === "codex" ? "chat" : "chat",
            summary: "",
            subject: prompt,
            negativePrompt: null,
            quality: "standard",
            count: 1,
            steps: [],
            fileName: null,
            source: "heuristic",
          }
        : await invoke<AgentPlan>("agent_interpret_prompt", { prompt: workPrompt, history: buildHistory() });
      const activePid = llmConfig?.activeProvider as LlmProviderId | undefined;
      // Local provider needs no API key — only "enabled" matters.
      const activeConfigured =
        activePid &&
        llmConfig?.providers?.[activePid]?.enabled &&
        (activePid === "local" || Boolean(llmConfig?.providers?.[activePid]?.apiKey?.trim())
          || (activePid === "custom" && Boolean(llmConfig?.providers?.custom?.baseUrl?.trim())));
      if (!skipPlanner) completeWorkStep(planMsgId, thinkId, INTENT_LABEL[plan.intent]);
      liveStepRef.current = null;
      setBusyStage(plan.intent === "chat" ? "Writing the reply" : INTENT_LABEL[plan.intent] ?? "Working");
      if (!skipPlanner) {
      updateMsg(planMsgId, {
        // Language mirroring: the plan's summary is already written in the
        // user's language (enforced by the backend agent prompt). Lead with
        // it so the "Understood —" line only adds English labels when the
        // user themselves wrote English.
        text: `${plan.summary}\nUnderstood — **${INTENT_LABEL[plan.intent]}** (${QUALITY_LABEL[plan.quality] ?? plan.quality}).${
          plan.source === "heuristic"
            ? activeConfigured
              ? "\n(AI model call failed — using built-in understanding. Free models sometimes return 503 “high demand”; try again in a few seconds.)"
              : "\n(No AI provider configured — using built-in understanding.)"
            : plan.planIsFallback && plan.planProvider
              ? `\n⚡ ${providerDisplayName(plan.planProvider)} — ${plan.planModel ?? "model"} ne jawab diya (active model se jawab nahi mila).`
              : ""
        }`,
      });
      }
      // Code generation works even without an open project (save guides later).
      if (plan.intent === "code") {
        await runCode(plan, planMsgId, workPrompt);
        return;
      }
      // Midjourney mode: single-purpose window — the user's text becomes a
      // Midjourey-style prompt via the chat model, then it is executed as a
      // real image job right away (same flow as Agent-mode image intent).
      if (mode === "midjourney") {
        await runMidjourney(plan, planMsgId, prompt);
        return;
      }
      // Asset work no longer requires an open project — the image/3D/video
      // engines are standalone: generated assets land in the Assets library
      // directly. Unity deployment remains optional (Send to Unity button).
      // Code generation also works projectless (save guides later).
      if (plan.intent === "asset_pack") {
        // Autonomy is a decision, not a default: ask before approving anything.
        presentAutonomyConsent(plan, planMsgId, "asset_pack");
        return;
      }
      if (plan.intent === "full_game") {
        // Same rule as the asset pack: autonomy is a decision, not a default.
        // The build approves its own asset and assembles it into Unity, so the
        // user chooses before anything is approved on their behalf.
        presentAutonomyConsent(plan, planMsgId, "full_game", {
          prompt,
          highEnd: highEndGraphics,
        });
        return;
      }
      await runPlan(plan, planMsgId, workPrompt, small, files);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      failRunningSteps(planMsgId, message);
      if (!skipPlanner) failWorkStep(planMsgId, thinkId, message);
      updateMsg(planMsgId, { text: `Couldn't understand the prompt: ${message}` });
    } finally {
      if (!skipPlanner) finishWork(planMsgId);
      liveStepRef.current = null;
      busyRef.current = false;
      setBusy(false);
      setBusyStage("Thinking");
      // Drain the composer queue here, after the turn released its lock, so a
      // message typed mid-reply is answered without the user sending it again.
      // A stopped turn drains nothing: the user interrupted on purpose.
      if (stoppedRef.current) {
        stoppedRef.current = false;
        applyQueue([]);
        return;
      }
      const { prompt: next, rest } = dequeueChatPrompt(queuedRef.current);
      applyQueue(rest);
      if (next) void runAgent(next);
    }
  };

  /** Terminal-style ArrowUp/ArrowDown recall of sent messages. */
  const stepHistory = (direction: -1 | 1) => {
    const step = composerHistoryStep(sentHistory.length, historyPos, direction);
    if (step.kind === "none") return;
    if (step.kind === "draft") {
      setHistoryPos(null);
      setInput(draftRef.current);
      return;
    }
    if (historyPos === null) draftRef.current = input;
    setHistoryPos(step.index);
    setInput(sentHistory[step.index]);
  };

  /** Stop the reply that is streaming (or about to answer) right now. */
  const handleStop = () => {
    stoppedRef.current = true;
    stopActiveChatStream();
    // A turn that never reached the model (still waiting on a job) also needs
    // its busy state cleared — the backend cancel only covers the stream.
    setBusyStage("Stopped");
  };

  /** Cancel a card's image/video/3D job through the job queue, not the Jobs page. */
  const handleCancelCardJob = async (msgId: string, card: ResultCard) => {
    const jobId = card.processingJobId ?? card.jobId;
    if (!jobId) return;
    try {
      const job = await requestJobCancellation(jobId);
      updateMsg(msgId, {
        card: {
          ...card,
          busy: false,
          jobStatus: job.status,
          status: job.status === "cancelled" ? "error" : card.status,
        },
      });
    } catch (err) {
      setUiError(presentJobServiceError(err));
    }
  };

  const handleSend = async () => {
    const prompt = input.trim() || (attachments.length ? "Analyze the attached files and help me with what they show." : "");
    if (!prompt) return;
    // The composer queue stores text only. Rather than silently dropping the
    // files, hold the send until the current reply finishes and say why.
    if (attachments.length > 0 && busyRef.current) {
      setAttachmentError("Wait for the current reply to finish before sending attachments — they are still attached to this message.");
      return;
    }
    if (busyRef.current) {
      // Not dropped and not blocked: the composer stays usable and this message
      // waits its turn behind the one being answered.
      queuedRef.current = enqueueChatPrompt(queuedRef.current, prompt);
      applyQueue(queuedRef.current);
      setInput("");
      setHistoryPos(null);
      return;
    }
    const sending = attachments;
    setInput("");
    await runAgent(prompt, sending);
  };

  /** Retry now in an image error bubble: re-run the failed job's exact plan. */
  const handleRetryImage = async (msgId: string, card: ResultCard) => {
    const retry = card.retry;
    if (!retry || card.busy) return;
    updateMsg(msgId, {
      text: "Retrying the image job...",
      card: { ...card, status: "working", error: undefined, busy: true, previewUrl: undefined },
    });
    try {
      const holder: { jobId?: string } = {};
      const { assetId, previewUrl } = await runImage(retry.plan, msgId, holder, retry.jobId);
      if (retry.mode === "midjourney") {
        updateMsg(msgId, {
          text: `Image ready ✓ from the Midjourney prompt:\n> ${retry.plan.subject}\n\nApprove it, or turn it into a 3D asset.`,
          card: { kind: "image", status: "ready", label: retry.plan.subject, assetId, previewUrl },
        });
      } else {
        updateMsg(msgId, {
          text: "Image ready ✓ — approve it, or turn this concept into a 3D asset.",
          card: { ...card, status: "ready", assetId, previewUrl, error: undefined, busy: false, retry: undefined },
        });
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      failRunningSteps(msgId, message);
      updateMsg(msgId, {
        text: `Hit a snag: ${message}`,
        card: {
          ...card,
          status: "error",
          error: message,
          busy: false,
          retry: { ...retry, jobId: imageJobIdOf(err) ?? retry.jobId },
        },
      });
    }
  };

  /** Autonomous full pipeline (concept → 3D → optimization) inside a consent. */
  const runFullPipeline = async (plan: AgentPlan, msgId: string, consentId: string) => {
    addWorkStep(msgId, "run", "Full pipeline: concept → 3D → optimize");
    updateMsg(msgId, { text: "Step 1/3 — generating concept image (768×768, high detail)..." });
    const concept = await runImage({ ...plan, count: 1, quality: "high" }, msgId, {});
    updateMsg(msgId, {
      text: "Step 1/3 ✓ concept ready. Approving under your autonomy consent and starting the 3D stage...",
    });
    await approveImageAssetAutonomously(concept.assetId, null, consentId, msgId);
    const { assetId, processingJobId } = await runModel3d(plan, msgId, concept.assetId);
    updateMsg(msgId, {
      text: "Full pipeline complete ✓ — the asset is clean, painted and optimized. Approve it, then load it into Unity.",
      card: {
        kind: "model3d",
        status: "ready",
        label: plan.subject,
        assetId,
        processingJobId,
        previewUrl: concept.previewUrl,
      },
    });
    return assetId;
  };

  const handleApproveImage = async (msgId: string, card: ResultCard) => {
    if (!card.assetId) return;
    updateCard(msgId, { busy: true });
    try {
      await approveImageAsset(card.assetId, card.jobId ?? null);
      updateCard(msgId, { status: "approved", busy: false });
      void refreshApprovalState(card.assetId);
    } catch (err) {
      updateCard(msgId, { busy: false, error: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleEscalateTo3d = async (msgId: string, card: ResultCard) => {
    // `busy` is the card's own guard: the 3D chain runs for minutes (Hunyuan3D
    // + Blender), and a second click would start a duplicate chain on the same
    // source asset.
    if (!card.assetId || card.busy) return;
    updateCard(msgId, { busy: true });
    setBusy(true);
    try {
      await approveImageAsset(card.assetId, card.jobId ?? null);
      const plan: AgentPlan = {
        intent: "model3d",
        summary: "",
        subject: card.label,
        negativePrompt: null,
        quality: "high",
        count: 1,
        steps: [],
        fileName: null,
        source: "heuristic",
      };
      const { assetId, processingJobId } = await runModel3d(plan, msgId, card.assetId);
      updateCard(msgId, { kind: "model3d", status: "ready", assetId, processingJobId, previewUrl: undefined, busy: false });
      updateMsg(msgId, { text: "3D asset created from the concept ✓ — clean + painted + optimized. Approve it, then send to Unity." });
    } catch (err) {
      updateCard(msgId, { busy: false, error: err instanceof Error ? err.message : String(err) });
    } finally {
      setBusy(false);
    }
  };

  const handleApprove3d = async (msgId: string, card: ResultCard) => {
    if (!card.assetId || !card.processingJobId) return;
    updateCard(msgId, { busy: true });
    try {
      await approveModel3dAsset({ assetId: card.assetId, processingJobId: card.processingJobId });
      updateCard(msgId, { status: "approved", busy: false });
      void refreshApprovalState(card.assetId);
    } catch (err) {
      updateCard(msgId, { busy: false, error: err instanceof Error ? err.message : String(err) });
    }
  };

  const handleDeployUnity = async (msgId: string, card: ResultCard) => {
    if (!card.assetId) return;
    updateCard(msgId, { busy: true });
    try {
      const root = await discoverUnityProject();
      if (!root) throw new Error("Unity project not found — set the project path in Settings");
      const { unity } = detectCategory(card.label);
      const unityDeployment = await deployModel3dToUnity(card.assetId, root, unity);
      updateCard(msgId, {
        status: "deployed",
        unityRoot: root,
        busy: false,
        fbxNote: presentUnityFbxTwin(unityDeployment),
      });
      void refreshApprovalState(card.assetId);
    } catch (err) {
      updateCard(msgId, { busy: false, error: err instanceof Error ? err.message : String(err) });
    }
  };

  /** FreeBuff-style work timeline: one row per step, dotted spine on the left. */
  const renderWork = (msg: ChatMsg) => {
    const steps = msg.steps ?? [];
    if (!steps.length) return null;
    const isDone = msg.finishedAt !== undefined;
    const elapsed = msg.startedAt ? (msg.finishedAt ?? Date.now()) - msg.startedAt : 0;
    const isCollapsed = collapsed[msg.id] ?? isDone;
    const doneCount = workDoneCount(steps);
    const overall = overallStepProgress(steps);
    const hasError = steps.some((s) => s.status === "error");
    const overallFill = [
      "studio-work__overall-fill",
      stepBarShimmer(isDone ? "done" : "running", overall) ? "studio-work__step-bar--shimmer" : "",
      hasError ? "studio-work__overall-fill--error" : isDone ? "studio-work__overall-fill--done" : "",
    ]
      .filter(Boolean)
      .join(" ");
    return (
      <div className="studio-work">
        <button
          className="studio-work__header"
          onClick={() => toggleCollapsed(msg.id)}
          title={isCollapsed ? "Show the work log" : "Hide the work log"}
          aria-expanded={!isCollapsed}
        >
          <span className={`studio-work__spinner${isDone ? " studio-work__spinner--done" : ""}`} />
          <span className="studio-work__title">
            {isDone ? `Worked for ${formatDuration(elapsed)}` : "Working…"}
          </span>
          <span className="studio-work__overall" aria-hidden="true">
            <span className={overallFill} style={{ width: `${overall}%` }} />
          </span>
          <span className={`studio-work__chevron${isCollapsed ? " studio-work__chevron--collapsed" : ""}`}>▾</span>
        </button>
        {!isCollapsed && (
          <div className="studio-work__steps">
            {steps.map((step) => (
              <WorkStepRow key={step.id} step={step} />
            ))}
          </div>
        )}
        {steps.length > 1 && (
          <div className="studio-work__todos">
            <span className="studio-work__todos-icon" aria-hidden="true">☑</span>
            To-dos {doneCount}/{steps.length}
          </div>
        )}
      </div>
    );
  };

  /** Post the fix run's verdict back to the Autopilot badge so the chat shows
   *  the green/red chip the moment the automatic fix lands — without waiting
   *  for the next scheduled scan. */
  const selfFixBadgeSuffix = async (): Promise<string> => {
    try {
      const outcome = await selfFixOutcome();
      return `\n\n${autopilotChipLine(outcome)}`;
    } catch {
      return ""; // the badge is cosmetic — never block the fix report
    }
  };

  /** Self-coding maintenance loop: git checkpoint → code agent fix → re-run
   *  every check (green ones too) → repeat until green or the attempt budget
   *  runs out. One call = one automatic pass — the card's `selfFix.pass` says
   *  which (1 = first pass, 2 = the one backoff retry on a later scan). Every
   *  fix starts from a checkpoint, so one click can roll it back. */
  const handleSelfFix = async (msgId: string, card: ResultCard) => {
    const selfFix = card.selfFix;
    if (!selfFix || card.busy) return;
    // Per-project opt-out: this repo never self-edits — no fix run even if a
    // stale card or a pending query asks for one (the backend refuses too).
    if (!projectSelfEditAllowed) return;
    const pass = selfFix.pass ?? 1;
    // The card title names the red checks; every check (green + red) is
    // re-verified after each attempt.
    const labels = selfFix.checks
      .filter((check) => !check.ok)
      .map((check) => check.label)
      .join(", ");
    updateMsg(msgId, {
      text: "🛠 Self-fix: taking a git checkpoint before touching anything...",
      card: { ...card, status: "working", busy: true, error: undefined },
    });
    let checkpoint: MaintenanceCheckpoint;
    try {
      checkpoint = await createMaintenanceCheckpoint(`self-fix — ${labels}`);
    } catch (error) {
      const message = describeError(error);
      updateMsg(msgId, {
        text: `Self-fix stopped: ${message}`,
        card: { ...card, status: "error", busy: false, error: message },
      });
      return;
    }
    const rollback = { sha: checkpoint.sha, label: checkpoint.label };
    const checks: SelfFixCheck[] = selfFix.checks.map((check) => ({ ...check }));
    // Fresh project id — the Autopilot auto-start path runs from a scan
    // closure that may predate a project switch.
    const projectId = await invoke<{ manifest?: { projectId?: string } }>("get_current_project")
      .then((probe) => probe?.manifest?.projectId ?? "")
      .catch(() => currentProject?.manifest.projectId ?? "");
    let fixRunId: string | null = null;
    try {
      for (let attempt = 1; attempt <= SELF_FIX_MAX_ATTEMPTS; attempt++) {
        updateMsg(msgId, {
          text: `🛠 Self-fix${pass >= 2 ? " retry" : ""} attempt ${attempt}/${SELF_FIX_MAX_ATTEMPTS}: the code agent is fixing ${labels} (checkpoint ${checkpoint.sha.slice(0, 8)})...`,
          card: {
            ...card,
            status: "working",
            busy: true,
            error: undefined,
            selfFix: { checks, pass },
            rollback,
          },
        });
        const requestId = crypto.randomUUID();
        activeCodeRunRef.current = requestId;
        setActiveCodeRun(requestId);
        try {
          const result = await runCodeAgent({
            schemaVersion: 1,
            task: selfFixTask(checks, attempt, pass),
            focusFiles: [],
            requestId,
            expectedProjectId: projectId,
            allowWrites: true,
          });
          fixRunId = result.runId;
          if (result.errorMessage) {
            updateMsg(msgId, { text: `🛠 Self-fix: code agent reported ${result.errorMessage}` });
          }
        } finally {
          activeCodeRunRef.current = null;
          setActiveCodeRun(null);
        }
        // Re-run EVERY check from the original run through the normal command
        // policy — green ones too, so a fix that breaks a green check is
        // caught here instead of at the user's next run.
        const round: CheckRecord[] = [];
        for (const check of checks) {
          const stepId = addWorkStep(msgId, "run", `Re-check: ${check.label}`, "run_command");
          try {
            // Unity compile has no shell command — its verdict lives in the
            // Unity console, which refreshes when the user recompiles in the
            // Editor. Re-read it instead of executing anything.
            if (check.checkCommand === UNITY_CHECK_COMMAND) {
              const report = await verifyUnityCompile();
              const ok = report.errors.length === 0;
              let detail = report.detail;
              const staleHint = unityStaleHint(report, check.failure);
              if (!ok && staleHint) {
                detail += staleHint;
              }
              if (ok) {
                completeWorkStep(msgId, stepId, detail);
              } else {
                failWorkStep(msgId, stepId, detail);
              }
              check.ok = ok;
              check.failure = ok ? undefined : report.output;
              round.push({
                label: check.label,
                command: check.checkCommand,
                ok,
                failure: ok ? null : report.output,
              });
              continue;
            }
            const outcome = await runProjectCommand(check.checkCommand);
            const { ok, detail } = checkDetail(outcome);
            if (ok) {
              completeWorkStep(msgId, stepId, detail);
            } else {
              failWorkStep(msgId, stepId, detail);
            }
            check.ok = ok;
            check.failure = ok ? undefined : failureText(outcome);
            round.push({
              label: check.label,
              command: check.checkCommand,
              ok,
              failure: ok ? null : (check.failure ?? null),
            });
          } catch (error) {
            const detail = describeError(error);
            failWorkStep(msgId, stepId, detail);
            check.ok = false;
            check.failure = detail;
            round.push({ label: check.label, command: check.checkCommand, ok: false, failure: detail });
          }
        }
        // Record this round under the fix run so the self-fix watch sees the
        // fix run's own verdict (and never auto-fixes it a second time).
        if (fixRunId) {
          // Await so the Autopilot chip below sees this round's verdict.
          await recordCodeAgentChecks(fixRunId, round).catch(() => undefined);
        }
        // Every check re-ran — anything still red goes to the next attempt,
        // whose prompt gets the fresh verdicts (green ones listed as
        // "must stay green").
        const stillFailing = checks.filter((check) => !check.ok);
        if (stillFailing.length === 0) {
          const badge = await selfFixBadgeSuffix();
          updateMsg(msgId, {
            text: `✅ **Self-fix complete** — ${labels} ${checks.length > 1 ? "are" : "is"} green after ${attempt} attempt${attempt > 1 ? "s" : ""}. A git checkpoint (${checkpoint.sha.slice(0, 8)}) was taken first — roll back any time to undo the fix.${badge}`,
            card: {
              kind: "maintenance",
              status: "ready",
              label: `Self-fix: ${labels}`,
              // The round's re-check verdicts stay on the card — the green/red
              // summary (and the rollback button) is the round's receipt.
              selfFix: { checks, pass },
              rollback,
              busy: false,
            },
          });
          return;
        }
      }
      const badge = await selfFixBadgeSuffix();
      // A failed FIRST pass still has its one backoff retry — it starts on
      // the next Autopilot scan (never inline: that gap is the backoff).
      const verdict =
        pass >= 2
          ? `❌ **Self-fix gave up** after ${SELF_FIX_MAX_ATTEMPTS} attempts — ${labels} still failing. The Fix card below has the latest failure evidence and what to do next (including one-click rollback).${badge}`
          : `⚠️ **Self-fix pass failed** after ${SELF_FIX_MAX_ATTEMPTS} attempts — ${labels} still failing. One backoff retry runs on the next Autopilot scan; roll back to the checkpoint any time to undo this pass.${badge}`;
      updateMsg(msgId, {
        text: verdict,
        card: {
          kind: "maintenance",
          status: "error",
          label: `Self-fix: ${labels}`,
          error: `${checks.filter((check) => !check.ok).map((check) => check.label).join(", ")} still failing`,
          selfFix: {
            checks,
            pass: nextSelfFixPass(pass),
            // The budget is spent exactly when the final automatic pass just
            // failed — that card escalates with evidence + next steps.
            escalated: pass >= SELF_FIX_MAX_AUTO_PASSES,
          },
          rollback,
          busy: false,
        },
      });
    } catch (error) {
      const message = describeError(error);
      updateMsg(msgId, {
        text: `Self-fix stopped: ${message}`,
        card: {
          kind: "maintenance",
          status: "error",
          label: `Self-fix: ${labels}`,
          error: message,
          selfFix: { checks, pass },
          rollback,
          busy: false,
        },
      });
    }
  };

  /** One-click rollback: restore the git checkpoint taken before the self-fix. */
  const handleRollback = async (msgId: string, card: ResultCard) => {
    const rollback = card.rollback;
    if (!rollback || card.busy) return;
    updateMsg(msgId, {
      text: `↩ Rolling back to checkpoint ${rollback.sha.slice(0, 8)}...`,
      card: { ...card, status: "working", busy: true },
    });
    try {
      const result = await rollbackToCheckpoint(rollback.sha);
      updateMsg(msgId, {
        text: `↩ **Rolled back** — the project is back at checkpoint ${result.sha.slice(0, 8)} (${result.label}). The self-fix changes were undone.`,
        card: {
          ...card,
          status: "ready",
          busy: false,
          error: undefined,
          label: `${card.label} — rolled back`,
          rollback: undefined,
        },
      });
    } catch (error) {
      const message = describeError(error);
      updateMsg(msgId, {
        text: `Rollback failed: ${message}`,
        card: { ...card, status: "error", busy: false, error: message },
      });
    }
  };

  /** Autopilot self-fix watch: when the last code-agent run left red
   *  auto-checks, start the maintenance fix run automatically — one pass per
   *  run, plus the one backoff retry a failed pass earns (it starts on a
   *  later scan, never inline). Returns true when a fix run was started (or
   *  already was), so the caller can leave the manual one-click card behind
   *  otherwise. */
  const maybeAutoFix = async (fromScan: boolean): Promise<boolean> => {
    if (browserPreview) return false;
    // The Settings option ("Auto-fix failing checks" — shouldAutoSelfFix) is
    // the only switch: the Autopilot master gate covers the scheduled scans,
    // not this immediate loop. Automatic runs write files — only with edits
    // allowed; the manual card button is the explicit opt-in in read-only.
    if (!shouldAutoSelfFix(settings, allowCodeEditsRef.current, projectSelfEditAllowed)) return false;
    if (fromScan && activeCodeRunRef.current) return false;
    let pending: PendingSelfFix | null = null;
    try {
      pending = await selfFixPending();
    } catch {
      return false;
    }
    if (!pending) return false;
    if (pending.runId === autoSelfFixRunId) return true;
    autoSelfFixRunId = pending.runId;
    const checks: SelfFixCheck[] = pending.checks.map((check) => ({
      label: check.label,
      checkCommand: check.command,
      ok: check.ok,
      failure: check.ok ? undefined : (check.failure ?? undefined),
    }));
    // The card title names the red checks; the fix run re-verifies them all.
    const labels = checks
      .filter((check) => !check.ok)
      .map((check) => check.label)
      .join(", ");
    const card: ResultCard = {
      kind: "maintenance",
      status: "working",
      label: `Self-fix: ${labels}`,
      selfFix: { checks, pass: pending.pass },
    };
    const msgId = pushAgent(
      pending.pass >= 2
        ? `🤖 **Autopilot** — ${labels} still red after the first fix pass. Starting the one backoff retry: git checkpoint first, one-click rollback after.`
        : `🤖 **Autopilot** — ${labels} went red after the last code run. Starting an automatic fix run: git checkpoint first, one-click rollback after.`,
      card,
    );
    await handleSelfFix(msgId, card);
    return true;
  };

  const renderCard = (msg: ChatMsg) => {
    const card = msg.card;
    if (!card) return null;
    const assetGone = cardAssetGone(card, missingAssetIds);
    return (
      <div className="studio-chat-card">
        {card.kind === "image" && card.previewUrl && (
          <img className="studio-chat-card__media" src={card.previewUrl} alt={card.label} />
        )}
        {card.kind === "video" && card.previewUrl && (
          <video className="studio-chat-card__media" src={card.previewUrl} controls muted loop />
        )}
        <div className="studio-chat-card__meta">
          {/* While a job is in flight the badge reports the JOB ROW's state
              (queued with its place in line, or running with its percent) —
              the old perpetual "Working" pill was the card guessing, and it
              could say "running" while the row still said queued. Terminal
              states keep their own badge. */}
          {card.status === "working" && card.jobStatus ? (
            <span className={`studio-chat-card__badge studio-chat-card__badge--${card.jobStatus}`}>
              {cardJobLine({
                status: card.jobStatus,
                progress: card.jobProgress,
                queuePosition: card.queuePosition,
                notBeforeMs: card.notBeforeMs,
                errorCode: card.jobErrorCode,
              })}
            </span>
          ) : (
            card.status !== "working" && (
              <span className={`studio-chat-card__badge studio-chat-card__badge--${card.status}`}>{card.status}</span>
            )
          )}
          <span className="studio-chat-card__label">{card.label}</span>
          {card.assetId && <code>{card.assetId.slice(0, 13)}…</code>}
        </div>
        <JobWaitNote card={card} />
        {card.kind === "game_preview" && card.look && <GamePreviewPanel look={card.look} />}
        {card.kind === "unity_launcher" && <UnityLauncherCard projectRoot={card.unityRoot ?? ""} />}
        {card.kind === "code" && card.content && (
          <pre className="studio-chat-card__code">
            {card.content.length > 4000
              ? `${card.content.slice(0, 4000)}\n… (preview truncated — the full file will be saved)`
              : card.content}
          </pre>
        )}
        {card.error && <div className="studio-chat-card__error">{card.error}</div>}
        {card.selfFix && <RecheckSummaryCard checks={card.selfFix.checks} />}
        {card.selfFix?.escalated && (
          <FixEscalationCard
            checks={card.selfFix.checks}
            rollback={card.rollback}
            canFix={projectSelfEditAllowed}
          />
        )}
        {card.status === "deployed" && card.unityRoot && (
          <div className="studio-chat-card__ok">Unity ✓ {card.unityRoot}</div>
        )}
        {card.status === "deployed" && <FbxTwinNote note={card.fbxNote} />}
        <div className="studio-chat-card__actions">
          {card.kind === "consent" && card.consent && (
            <>
              <button
                className="btn btn--primary"
                disabled={card.busy}
                onClick={() => void handleAutonomyChoice(msg.id, card, "autonomous")}
              >
                ⚡ Run autonomously
              </button>
              <button
                className="btn"
                disabled={card.busy}
                onClick={() => void handleAutonomyChoice(msg.id, card, "review")}
              >
                👁 Review each step
              </button>
            </>
          )}
          {card.kind === "code" && (
            <>
              {card.status !== "approved" && card.status !== "deployed" ? (
                <button className="btn btn--primary" disabled={card.busy} onClick={() => void handleSaveCode(msg.id, card)}>
                  💾 Save to Unity
                </button>
              ) : (
                <div className="studio-chat-card__ok">Saved ✓ Unity will compile automatically</div>
              )}
            </>
          )}
          <AssetCardActions
            card={card}
            assetGone={assetGone}
            lifecycle={card.assetId ? approvalStates[card.assetId] ?? null : null}
            onApprove={() =>
              void (card.kind === "model3d" ? handleApprove3d(msg.id, card) : handleApproveImage(msg.id, card))
            }
            onMake3d={() => void handleEscalateTo3d(msg.id, card)}
            onDeployUnity={() => void handleDeployUnity(msg.id, card)}
          />
          {(card.jobStatus === "queued" || card.jobStatus === "running") &&
            (card.processingJobId || card.jobId) && (
              <button className="btn" disabled={card.busy} onClick={() => void handleCancelCardJob(msg.id, card)}>
                ⏹ Cancel job
              </button>
            )}
          {card.status === "error" && card.retry && (
            <button className="btn btn--primary" disabled={card.busy} onClick={() => void handleRetryImage(msg.id, card)}>
              🔁 Retry now
            </button>
          )}
          {card.kind === "maintenance" &&
            card.selfFix &&
            projectSelfEditAllowed &&
            card.selfFix.checks.some((check) => !check.ok) &&
            (card.status === "ready" || card.status === "error") && (
              <button className="btn btn--primary" disabled={card.busy} onClick={() => void handleSelfFix(msg.id, card)}>
                🛠 Fix with code agent
              </button>
            )}
          {card.rollback && !card.busy && (
            <button className="btn" onClick={() => void handleRollback(msg.id, card)}>
              ↩ Roll back to checkpoint
            </button>
          )}
        </div>
      </div>
    );
  };

  return (
    <div className="studio-chat">
      {/* The command-center cards are the empty state. Once there is a real
          conversation they would take the whole workspace height and squeeze the
          log to its 90px minimum, so the history — not the composer — ended up
          below the fold. Hide them while a conversation exists. */}
      {messages.length <= 1 && <StudioOperationsPanel />}
      {messages.length <= 1 && <SmartBrainImagePanel />}
      {browserPreview && <div className="studio-chat__notice" role="status">Design preview · Desktop tools and saved history are unavailable in this browser.</div>}
      {uiError && <div className="studio-chat__notice studio-chat__notice--error" role="alert">{uiError}</div>}
      <div className="studio-chat__log-wrap">
      <div className="studio-chat__messages" ref={scrollRef} role="log" aria-label="Conversation" aria-live="polite" aria-busy={busy}
        tabIndex={0}
        onKeyDown={(e) => {
          // Clicking the working area focuses this scroller (tabIndex=0);
          // without that the arrow keys land on the page shell and scroll the
          // wrong container. Only scroll keys are claimed here, so typing in
          // a card's text field and browser shortcuts behave normally.
          if (e.ctrlKey || e.metaKey || e.altKey || isTypingTarget(e.target)) return;
          const el = scrollRef.current;
          if (!el) return;
          const nextTop = chatLogScrollTop(e.key, {
            scrollTop: el.scrollTop,
            scrollHeight: el.scrollHeight,
            clientHeight: el.clientHeight,
          });
          if (nextTop === null) return;
          e.preventDefault();
          el.scrollTo({ top: nextTop, behavior: "smooth" });
        }}
        onScroll={() => {
          const el = scrollRef.current;
          if (!el) return;
          const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 100;
          followLatestRef.current = nearBottom;
          setFollowLatest(nearBottom);
          syncScrollThumb();
        }}>
        {messages.map((msg) => (
          <div key={msg.id} className={`studio-chat__row ${msg.role === "user" ? "studio-chat__row--user" : "studio-chat__row--agent"}`}>
            {msg.role === "user"
              ? (
                  <div className="studio-chat__user-wrap">
                    <div className="studio-chat__user-chip">
                      <MarkdownText text={msg.text} />
                    </div>
                    {msg.attachments && msg.attachments.length > 0 && (
                      <div className="studio-chat__user-attachments">
                        {msg.attachments.map((file) => (
                          <span className="studio-chat__user-attachment" key={file.id} title={file.warning ?? file.name}>
                            {file.kind === "image" ? "🖼" : file.kind === "document" ? "📄" : "📎"} {file.name}
                          </span>
                        ))}
                      </div>
                    )}
                    <div className="studio-chat__timestamp">{formatClock(msg.time)}</div>
                  </div>
                )
              : (
                  <div className="studio-chat__assistant-card">
                    {renderWork(msg)}
                    <MarkdownText text={msg.text} />
                    {msg.modelSaveRetry && (
                      <div className="studio-chat-card__actions">
                        <button className="btn btn--primary" onClick={() => void handleRetryModelSave(msg.id)}>
                          🔁 Retry save
                        </button>
                      </div>
                    )}
                    {renderCard(msg)}
                  </div>
                )
            }
          </div>
        ))}
        {messages.length === 1 && messages[0]?.text === AGENT_WELCOME && (
          <div className="studio-chat__chips">
            {(mode === "midjourney"
              ? MIDJOURNEY_EXAMPLE_PROMPTS
              : mode === "codex"
                ? CHAT_EXAMPLE_PROMPTS
                : AGENT_EXAMPLE_PROMPTS
            ).map((example) => (
              <button
                key={example}
                className="studio-chat__chip"
                onClick={() => { setInput(example); inputRef.current?.focus(); }}
              >
                {example}
              </button>
            ))}
          </div>
        )}
        {busy && (
          <div className="studio-chat__row studio-chat__row--agent">
            <div className="studio-chat__assistant-card studio-chat__assistant-card--typing">
              <span className="studio-chat__typing-dots">{busyStageLine(busyStage, busySeconds)}</span>
              {busyStage === CLASSIFY_STAGE && busySeconds < PLAN_ETA_SECONDS && (
                <small className="studio-chat__typing-hint">intent classification · ETA {PLAN_ETA_SECONDS}s</small>
              )}
            </div>
          </div>
        )}
      </div>
        <div className="studio-chat__scroll-track" ref={scrollbarRef} aria-hidden="true">
          <div className="studio-chat__scroll-thumb" />
        </div>
      </div>

      {!followLatest && <button className="studio-chat__jump btn btn--sm" onClick={() => {
        followLatestRef.current = true;
        setFollowLatest(true);
        scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: "smooth" });
      }}>↓ Latest message</button>}
      {codeDockOpen && (
        <section className="studio-chat__code-dock" aria-label="Code workspace">
          <div className="studio-chat__code-dock-head">
            <span>Code workspace — project files, editor, build &amp; run</span>
            <button className="btn btn--sm" onClick={() => setCodeDockOpen(false)}>Hide</button>
          </div>
          <div className="studio-chat__code-dock-body">
            <CodeStudioPage key={codeDockKey} settings={settings} />
          </div>
        </section>
      )}
      <div className="studio-chat__composer">
        <div
          className={`studio-chat__dropzone${dragActive ? " studio-chat__dropzone--active" : ""}`}
          onDragOver={(event) => { event.preventDefault(); setDragActive(true); }}
          onDragLeave={() => setDragActive(false)}
          onDrop={(event) => { event.preventDefault(); setDragActive(false); }}
          aria-hidden={!dragActive}
        >
          {dragActive ? "Drop files to attach them to this message" : ""}
        </div>
        <div className="studio-chat__permissions">
          <label><input type="checkbox" checked={allowCodeEdits} disabled={busy || !currentProject || browserPreview}
            onChange={(event) => setAllowCodeEdits(event.target.checked)} /> Allow agent to edit project files</label>
          <label title="Optional URP upgrade pass for generated games: bloom, color grading and Shader Graph materials"><input type="checkbox" checked={highEndGraphics} disabled={busy || browserPreview}
            onChange={(event) => setHighEndGraphics(event.target.checked)} /> High-end graphics (URP)</label>
          <span>{allowCodeEdits ? "Edits enabled · review saved changes" : "Read-only · no file edits"} · {commandExecutionHint(settings?.commandExecution)}</span>
          <button className="btn btn--sm studio-chat__dock-toggle" aria-pressed={codeDockOpen}
            onClick={() => setCodeDockOpen((open) => !open)}>
            {codeDockOpen ? "Hide code workspace" : "Code workspace"}
          </button>
        </div>
        {queuedPrompts.length > 0 && (
          <div className="studio-chat__queued" role="status" aria-live="polite">
            <span>
              {queuedPrompts.length === 1 ? "1 message queued" : `${queuedPrompts.length} messages queued`} — sent when the current reply finishes
            </span>
            <button className="btn btn--sm" type="button" onClick={() => applyQueue([])}>Clear</button>
          </div>
        )}
        {(attachments.length > 0 || attaching || attachmentError) && (
          <div className="studio-chat__attachments" aria-live="polite">
            {attachments.map((file) => (
              <div className="studio-chat__attachment" key={file.id}>
                {file.dataUrl ? (
                  <img className="studio-chat__attachment-thumb" src={file.dataUrl} alt="" />
                ) : (
                  <span className="studio-chat__attachment-icon" aria-hidden="true">
                    {file.kind === "document" ? "📄" : "📎"}
                  </span>
                )}
                <span className="studio-chat__attachment-copy">
                  <strong title={file.originalName}>{file.originalName}</strong>
                  <small>{formatAttachmentBytes(file.fileSize)} · {file.kind}{file.truncated ? " · truncated" : ""}</small>
                  {file.warning && <em>{file.warning}</em>}
                </span>
                <button
                  type="button"
                  className="studio-chat__attachment-remove"
                  aria-label={`Remove ${file.originalName}`}
                  title={`Remove ${file.originalName}`}
                  onClick={() => void removeAttachment(file.id)}
                >✕</button>
              </div>
            ))}
            {attaching && <span className="studio-chat__attachment-status">Reading files…</span>}
            {attachmentError && (
              <span className="studio-chat__attachment-error" role="alert">{attachmentError}</span>
            )}
          </div>
        )}
        <div className="studio-chat__inputrow">
          <button
            type="button"
            className="studio-chat__attach"
            onClick={() => void handlePickAttachments()}
            disabled={attaching || busy || attachments.length >= MAX_ATTACHMENTS || !historyReady}
            aria-label="Attach files"
            title={`Attach images, PDFs, code or documents (up to ${MAX_ATTACHMENTS})`}
          >
            {attaching ? "…" : "📎"}
          </button>
          <textarea
            className="studio-chat__input"
            // Compact by default so more conversation stays visible.
            ref={inputRef}
            rows={2}
            aria-label="Message Nexora"
            aria-describedby="composer-hint"
            disabled={!historyReady}
            maxLength={32768}
            value={input}
            placeholder="Ask anything or describe what to build — attach references first if you have them. Image, video, 3D, a game, an app or website (APK, web, desktop): one prompt."
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void handleSend();
                return;
              }
              // ArrowUp/ArrowDown recall sent messages (terminal-style), but
              // only from the first/last logical line so multi-line editing
              // keeps normal caret movement.
              const start = e.currentTarget.selectionStart ?? input.length;
              const end = e.currentTarget.selectionEnd ?? start;
              if (e.key === "ArrowUp" && caretOnFirstLine(input, start)) {
                e.preventDefault();
                stepHistory(-1);
              } else if (e.key === "ArrowDown" && historyPos !== null && caretOnLastLine(input, end)) {
                e.preventDefault();
                stepHistory(1);
              }
            }}
          />
          {busy && (
            <button
              className="btn studio-chat__stop"
              onClick={handleStop}
              aria-label="Stop"
              title="Stop this reply — it keeps the text that already arrived"
            >
              ⏹
            </button>
          )}
          <button
            className="btn btn--primary studio-chat__send studio-chat__send--freebuff"
            onClick={() => void handleSend()}
            disabled={!input.trim() && attachments.length === 0}
            aria-label={busy ? "Queue message" : "Send"}
            title={busy ? "Queue this message — it sends when the current reply finishes" : "Send"}
          >
            {busy ? "＋" : "↑"}
          </button>
        </div>
        <div className="studio-chat__composer-footer">
          <span id="composer-hint">Enter to send · Shift+Enter for a new line · 📎 or drop files to attach · AI output needs review</span>
          {activeCodeRun && <button className="btn btn--sm" onClick={() => {
            void cancelCodeAgent(activeCodeRun).catch((error) => setUiError(`Could not stop the run: ${describeError(error)}`));
          }}>■ Stop code agent</button>}
        </div>
        {configuredModels.length > 0 ? (
          <div className="studio-chat__modelbar">
            <span className="studio-chat__modelbar-label">Model:</span>
            <ModelPicker
              catalog={modelCatalog}
              smartAuto={smartAuto}
              activeModelId={activeModelId}
              disabled={busy}
              refreshing={refreshingCatalog}
              onSelectSmartAuto={() => void handleSmartAutoSelect()}
              onSelectModel={(entry) => void handleModelSelect(entry.id)}
              onRefresh={() => void refreshCatalog()}
              onOpenSettings={() => { window.location.hash = "llm-settings"; }}
            />
            <button className="btn btn--sm" onClick={() => { window.location.hash = "llm-settings"; }}>
              ⚙️ AI Settings
            </button>
          </div>
        ) : (
          <div className="studio-chat__modelbar">
            <span className="studio-chat__modelwarn">No model configured —</span>
            <button
              className="btn btn--sm"
              onClick={() => { void openExternalUrl(API_KEY_URLS.gemini).catch(() => { window.location.hash = "llm-settings"; }); }}
            >
              🔑 Get Gemini key
            </button>
            <button
              className="btn btn--sm"
              onClick={() => { void openExternalUrl(API_KEY_URLS.custom).catch(() => { window.location.hash = "llm-settings"; }); }}
            >
              🔑 Nvidia NIM key
            </button>
            <button
              className="btn btn--sm"
              onClick={() => { void openExternalUrl(API_KEY_URLS.local).catch(() => { window.location.hash = "llm-settings"; }); }}
            >
              🏠 Offline AI setup
            </button>
            <button className="btn btn--sm" onClick={() => { window.location.hash = "llm-settings"; }}>
              ⚙️ AI Settings
            </button>
          </div>
        )}
      </div>
      {commandApproval && (
        <div className="command-approval" role="dialog" aria-modal="true" aria-label="Approve command">
          <div className="command-approval__card">
            <h3>Run this command?</h3>
            <p className="command-approval__context">
              The agent wants to run a command in <code>{commandApproval.cwd}</code>:
            </p>
            <pre className="command-approval__command">{commandApproval.command}</pre>
            <p className="command-approval__note">
              Nothing runs without your approval. “Always allow” trusts every future{" "}
              <strong>{commandApproval.trustKey || "command"}</strong> command — you can change or
              clear this later in Settings → Command execution.
            </p>
            <div className="command-approval__actions">
              <button type="button" className="command-approval__deny" onClick={() => respondToCommandApproval("deny")}>
                Deny
              </button>
              <button type="button" className="command-approval__once" onClick={() => respondToCommandApproval("once")}>
                Allow this time
              </button>
              <button type="button" className="command-approval__always" onClick={() => respondToCommandApproval("always")}>
                {alwaysAllowLabel(commandApproval.trustKey)}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
