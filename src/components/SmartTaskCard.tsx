import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getJobDetails, requestJobCancellation } from "../services/jobs";
import { getImageGenerationResult } from "../services/imageGeneration";
import { getVideoGenerationResult } from "../services/videoGeneration";
import {
  createHunyuanGenerationJob,
  getHunyuanGenerationResult,
} from "../services/hunyuanGeneration";
import {
  HUNYUAN_GENERATION_PROFILE_ID,
  HUNYUAN_GENERATION_QUALITIES,
  HUNYUAN_OUTPUT_FORMAT,
} from "../types/core";
import { approveImageAsset, rejectImageAsset } from "../services/model3dProcessing";
import { listProviders } from "../services/providers";
import { AssetThumbnail } from "./AssetThumbnail";
import { AssetVideoPreview } from "./AssetVideoPreview";
import { Model3dViewer } from "./Model3dViewer";
import { navigateTo, studioRoutes } from "../pages/navigation";
import type { JobInfo } from "../types/core";

/** The routing decision the backend actually made. Nothing here is inferred. */
interface Candidate {
  source: "online" | "local";
  providerId: string;
  model: string;
  label: string;
  reason: string;
}

interface RoutingDecision {
  goal: string;
  taskKind: string;
  candidates: Candidate[];
  selected: Candidate | null;
  providerId: string | null;
  model: string | null;
  evidence: string[];
  routingReason: string;
  requiresConfirmation: boolean;
  executable: boolean;
  executableProvider: string | null;
  executionPath: string | null;
  selectionIsAdvisory: boolean;
  executionRoute: string | null;
  unsupportedReason: string | null;
  overrideApplied: boolean;
}

interface CodingRunStatus {
  runId: string;
  status: string;
  terminal: boolean;
  providerId: string;
  model: string;
  summary: string;
  errorMessage: string | null;
  stepsUsed: number;
}

interface StartedTask {
  jobId: string;
  status: string;
  taskKind: string;
  providerId: string;
  model: string;
  goal: string;
  summary: string | null;
  filesWritten: string[];
  stepsUsed: number | null;
  errorMessage: string | null;
}

/** What the user asked for, kept only so the card can describe it. */
type TaskKind = "image" | "model3d" | "video" | "coding" | "text";

const TASK_LABELS: Record<TaskKind, string> = {
  image: "Concept image",
  model3d: "3D model",
  video: "Video clip",
  coding: "Code change",
  text: "Answer",
};

const EXAMPLE_GOALS = [
  "A realistic medieval wooden treasure chest with iron fittings",
  "A low-poly pine tree for a mobile survival game",
  "An enemy creature concept for a horror game",
  "A futuristic racing car concept, realistic proportions",
];

const STORAGE_KEY = "nexora.dashboard.task.v1";

type PersistedTask = {
  goal: string;
  providerOverride: string;
  started: StartedTask | null;
  resultAssetIds: string[];
};

const readPersistedTask = (): PersistedTask | null => {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as PersistedTask;
    return typeof parsed?.goal === "string" ? parsed : null;
  } catch {
    return null;
  }
};

type StepState = "done" | "active" | "waiting" | "next" | "locked" | "failed";

interface WorkflowStep {
  label: string;
  state: StepState;
  hint?: string;
}

/**
 * Dashboard command centre.
 *
 * The goal goes to the existing Smart Brain (`plan_task`) for task
 * understanding and routing, then `start_task` runs the real job path. Every
 * stage shown here is derived from the backend's own answer — no invented
 * progress, no model that the planner did not offer.
 */
export function SmartTaskCard() {
  const persisted = useRef<PersistedTask | null>(readPersistedTask());
  const [goal, setGoal] = useState(persisted.current?.goal ?? "");
  const [providerOverride, setProviderOverride] = useState(
    persisted.current?.providerOverride ?? "",
  );
  const [decision, setDecision] = useState<RoutingDecision | null>(null);
  const [started, setStarted] = useState<StartedTask | null>(persisted.current?.started ?? null);
  const [busy, setBusy] = useState<"plan" | "run" | "approve" | "reject" | "retry" | null>(null);
  const [error, setError] = useState("");
  const [runStatus, setRunStatus] = useState<CodingRunStatus | null>(null);
  const [jobInfo, setJobInfo] = useState<JobInfo | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [resultAssetIds, setResultAssetIds] = useState<string[]>(
    persisted.current?.resultAssetIds ?? [],
  );
  const [approvedIds, setApprovedIds] = useState<string[]>([]);
  const [escalating, setEscalating] = useState(false);
  const [providerNames, setProviderNames] = useState<Record<string, string>>({});

  useEffect(() => {
    listProviders()
      .then((providers) =>
        setProviderNames(
          Object.fromEntries(
            providers.map((provider) => [
              provider.manifest.providerId,
              provider.manifest.displayName,
            ]),
          ),
        ),
      )
      .catch(() => setProviderNames({}));
  }, []);

  // Keep the current task across workspace switches and reloads: the job rows
  // are already durable, so the card restores the same run instead of starting
  // a duplicate.
  useEffect(() => {
    const next: PersistedTask = {
      goal,
      providerOverride,
      started,
      resultAssetIds,
    };
    try {
      if (goal.trim() || started) localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
      else localStorage.removeItem(STORAGE_KEY);
    } catch {
      // Storage can be unavailable; continuity is a convenience, not state.
    }
  }, [goal, providerOverride, started, resultAssetIds]);

  const providerName = useCallback(
    (providerId: string | null | undefined) =>
      providerId ? providerNames[providerId] ?? providerId : "Smart Brain",
    [providerNames],
  );

  const plan = useCallback(
    async (override: string | null = providerOverride.trim() || null) => {
      if (!goal.trim() || busy) return;
      setBusy("plan");
      setError("");
      try {
        const next = await invoke<RoutingDecision>("plan_task", {
          goal: goal.trim(),
          providerId: override,
          model: null,
        });
        setDecision(next);
        setProviderOverride(override ?? "");
      } catch (planError) {
        setDecision(null);
        setError(String(planError));
      } finally {
        setBusy(null);
      }
    },
    [goal, providerOverride, busy],
  );

  const run = useCallback(async () => {
    if (busy) return;
    setBusy("run");
    setError("");
    try {
      const task = await invoke<StartedTask>("start_task", {
        goal: (decision?.goal ?? goal).trim(),
        providerId: decision?.providerId ?? (providerOverride.trim() || null),
        model: decision?.model ?? null,
      });
      setStarted(task);
      setRunStatus(null);
      setJobInfo(null);
      setResultAssetIds([]);
      setApprovedIds([]);
    } catch (runError) {
      setError(String(runError));
    } finally {
      setBusy(null);
    }
  }, [decision, goal, providerOverride, busy]);

  // Poll the persisted coding run until it reports a terminal state.
  useEffect(() => {
    if (!started || started.taskKind !== "coding" || runStatus?.terminal) return;
    let cancelled = false;
    const poll = async () => {
      try {
        const next = await invoke<CodingRunStatus>("code_agent_run_status", {
          runId: started.jobId,
        });
        if (!cancelled) setRunStatus(next);
      } catch (pollError) {
        if (!cancelled) setError(String(pollError));
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 2000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [started, runStatus?.terminal]);

  // Media jobs are durable rows: read the real status the backend persisted.
  useEffect(() => {
    if (!started || started.taskKind === "coding") return;
    if (
      jobInfo &&
      (jobInfo.status === "completed" ||
        jobInfo.status === "failed" ||
        jobInfo.status === "cancelled")
    ) {
      return;
    }
    let cancelled = false;
    const poll = async () => {
      try {
        const next = await getJobDetails(started.jobId);
        if (!cancelled) setJobInfo(next);
      } catch (pollError) {
        if (!cancelled) setError(String(pollError));
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 2000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
    // Depend on the status only: depending on the whole row would restart the
    // interval on every read and turn the two-second poll into a busy loop.
  }, [started, jobInfo?.status]);

  // Load the ids the job itself recorded, so the card shows the real output.
  useEffect(() => {
    if (!started || started.taskKind === "coding") return;
    if (jobInfo?.status !== "completed") return;
    let cancelled = false;
    const loadResult = (): Promise<{ assetIds: string[] }> => {
      switch (started.taskKind) {
        case "image":
          return getImageGenerationResult(started.jobId);
        case "video":
          return getVideoGenerationResult(started.jobId);
        default:
          return getHunyuanGenerationResult(started.jobId);
      }
    };
    loadResult()
      .then((result) => {
        if (!cancelled) setResultAssetIds(result.assetIds);
      })
      .catch(() => {
        if (!cancelled) setResultAssetIds([]);
      });
    return () => {
      cancelled = true;
    };
  }, [started, jobInfo?.status]);

  const cancel = useCallback(async () => {
    if (!started || cancelling) return;
    setCancelling(true);
    setError("");
    try {
      if (started.taskKind === "coding") {
        await invoke("code_agent_cancel", { requestId: started.jobId });
      } else {
        await requestJobCancellation(started.jobId);
      }
    } catch (cancelError) {
      setError(String(cancelError));
    } finally {
      setCancelling(false);
    }
  }, [started, cancelling]);

  const approveResult = useCallback(
    async (assetId: string) => {
      if (busy) return;
      setBusy("approve");
      setError("");
      try {
        if (started?.taskKind === "image") {
          await approveImageAsset(assetId, started.jobId);
        } else {
          setError(
            "3D models are approved in 3D Review after the Blender pass; open it from the result below.",
          );
          return;
        }
        setApprovedIds((current) => [...current, assetId]);
      } catch (approveError) {
        setError(String(approveError));
      } finally {
        setBusy(null);
      }
    },
    [started, busy],
  );

  const rejectResult = useCallback(
    async (assetId: string) => {
      if (busy) return;
      setBusy("reject");
      setError("");
      try {
        await rejectImageAsset(assetId, "Rejected from the Dashboard");
        setResultAssetIds((current) => current.filter((id) => id !== assetId));
      } catch (rejectError) {
        setError(String(rejectError));
      } finally {
        setBusy(null);
      }
    },
    [busy],
  );

  /**
   * Approved concept → real image-to-3D job. The approval is written first, so
   * this can never start from an unapproved asset. The draft profile keeps the
   * first pass short; quality can be raised in 3D Studio.
   */
  const escalateTo3d = useCallback(
    async (assetId: string) => {
      if (!started || escalating) return;
      setEscalating(true);
      setError("");
      try {
        await approveImageAsset(assetId, started.jobId);
        setApprovedIds((current) => (current.includes(assetId) ? current : [...current, assetId]));
        const prompt = (started.goal || goal).slice(0, 2000).trim() || "Game-ready 3D model from the approved concept";
        const created = await createHunyuanGenerationJob({
          request: {
            schemaVersion: 1,
            mode: "image_to_3d",
            prompt,
            negativePrompt: null,
            sourceAssetId: assetId,
            profile: HUNYUAN_GENERATION_PROFILE_ID,
            quality: HUNYUAN_GENERATION_QUALITIES[0],
            seed: null,
            outputFormat: HUNYUAN_OUTPUT_FORMAT,
            generateTexture: true,
          },
          providerId: "local.hunyuan",
        });
        setStarted({
          jobId: created.job.jobId,
          status: created.job.status,
          taskKind: "model3d",
          providerId: "local.hunyuan",
          model: "hunyuan3d",
          goal: prompt,
          summary: "Image-to-3D from your approved concept",
          filesWritten: [],
          stepsUsed: null,
          errorMessage: null,
        });
        setJobInfo(created.job);
        setResultAssetIds([]);
        // The image plan no longer describes the running task.
        setDecision(null);
      } catch (escalateError) {
        setError(String(escalateError));
      } finally {
        setEscalating(false);
      }
    },
    [started, escalating, goal],
  );

  const retry = useCallback(async () => {
    if (busy) return;
    setBusy("retry");
    setError("");
    try {
      const previousGoal = started?.goal ?? decision?.goal ?? goal;
      const task = await invoke<StartedTask>("start_task", {
        goal: previousGoal.trim(),
        providerId: decision?.providerId ?? (providerOverride.trim() || null),
        model: decision?.model ?? null,
      });
      setStarted(task);
      setRunStatus(null);
      setJobInfo(null);
      setResultAssetIds([]);
      setApprovedIds([]);
    } catch (retryError) {
      setError(String(retryError));
    } finally {
      setBusy(null);
    }
  }, [busy, started, decision, providerOverride, goal]);

  const newTask = () => {
    setGoal("");
    setDecision(null);
    setStarted(null);
    setJobInfo(null);
    setRunStatus(null);
    setResultAssetIds([]);
    setApprovedIds([]);
    setError("");
    setBusy(null);
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch {
      // ignore
    }
  };

  const taskKind: TaskKind = ((): TaskKind => {
    const kind = started?.taskKind ?? decision?.taskKind ?? "";
    if (kind === "image" || kind === "model3d" || kind === "video" || kind === "coding") {
      return kind;
    }
    return "text";
  })();

  const mediaTerminal =
    jobInfo?.status === "completed" ||
    jobInfo?.status === "failed" ||
    jobInfo?.status === "cancelled";
  const jobFailed = jobInfo?.status === "failed" || started?.status === "failed";
  const running = busy === "run" || (started !== null && !mediaTerminal && started.taskKind !== "coding" && !jobFailed);
  const approvedCount = resultAssetIds.filter((id) => approvedIds.includes(id)).length;

  const steps = useMemo<WorkflowStep[]>(() => {
    if (!goal.trim() && !started && !decision) return [];
    const understanding: WorkflowStep = decision || started
      ? { label: "Understanding", state: "done", hint: TASK_LABELS[taskKind] }
      : { label: "Understanding", state: busy === "plan" ? "active" : "next" };

    if (taskKind === "coding") {
      const terminal = Boolean(runStatus?.terminal);
      return [
        understanding,
        {
          label: "Agent works on the project",
          state: !started ? "next" : terminal ? (runStatus?.status === "failed" ? "failed" : "done") : "active",
          hint: runStatus?.status ?? started?.status,
        },
        {
          label: "Review changed files",
          state: !started ? "locked" : terminal ? "waiting" : "locked",
        },
      ];
    }

    if (taskKind === "video") {
      return [
        understanding,
        {
          label: "Generate clip",
          state: !started ? (decision?.executable ? "next" : "locked") : jobFailed ? "failed" : mediaTerminal ? "done" : "active",
          hint: jobInfo?.status,
        },
        {
          label: "Saved to Asset Library",
          state: jobInfo?.status === "completed" ? "done" : "locked",
        },
      ];
    }

    if (taskKind === "image") {
      const needsApproval = jobInfo?.status === "completed" && approvedCount === 0;
      return [
        understanding,
        {
          label: "Generate concept",
          state: !started ? (decision?.executable ? "next" : "locked") : jobFailed ? "failed" : mediaTerminal ? "done" : "active",
          hint: jobInfo?.status,
        },
        {
          label: "Your approval",
          state: needsApproval ? "waiting" : approvedCount > 0 ? "done" : "locked",
        },
        {
          label: "Use in 3D or the game",
          state: approvedCount > 0 ? "next" : "locked",
        },
      ];
    }

    if (taskKind === "model3d") {
      return [
        understanding,
        {
          label: "Generate 3D model",
          state: !started ? (decision?.executable ? "next" : "locked") : jobFailed ? "failed" : mediaTerminal ? "done" : "active",
          hint: jobInfo?.status,
        },
        {
          label: "Blender cleanup",
          state: jobInfo?.status === "completed" ? "next" : "locked",
          hint: "runs in 3D Review",
        },
        {
          label: "Final approval & engine delivery",
          state: "locked",
          hint: "in 3D Review",
        },
      ];
    }

    return [understanding, { label: "Answer", state: decision ? "done" : "next" }];
  }, [
    goal,
    started,
    decision,
    busy,
    taskKind,
    runStatus?.status,
    runStatus?.terminal,
    jobInfo?.status,
    jobFailed,
    mediaTerminal,
    approvedCount,
  ]);

  const stepMarker = (state: StepState): string =>
    state === "done" ? "✓" : state === "active" ? "●" : state === "waiting" ? "!" : state === "failed" ? "✕" : state === "next" ? "→" : "○";

  return (
    <section className="command-center" data-task-kind={taskKind}>
      <header className="command-center__head">
        <div>
          <span className="panel-label">SMART BRAIN COMMAND CENTER</span>
          <h3>Describe what you want to create</h3>
          <p className="command-center__hint">
            Smart Brain picks the workflow, provider and model. Talk it through in the chat below when you want a conversation instead.
          </p>
        </div>
        <span className="command-center__kind">
          {decision || started ? TASK_LABELS[taskKind] : "waiting for a goal"}
        </span>
      </header>

      <label className="command-center__field">
        <span className="command-center__label">Your request</span>
        <textarea
          value={goal}
          onChange={(event) => setGoal(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
              event.preventDefault();
              void plan();
            }
          }}
          rows={3}
          placeholder="e.g. a weathered medieval treasure chest, a low-poly tree for a mobile game, an enemy creature for a horror game, a realistic racing car concept…"
        />
      </label>
      <div className="command-center__examples">
        {EXAMPLE_GOALS.map((example) => (
          <button
            type="button"
            key={example}
            className="command-center__example"
            onClick={() => setGoal(example)}
          >
            {example}
          </button>
        ))}
      </div>

      <div className="command-center__actions">
        <button
          type="button"
          className="btn btn--secondary"
          disabled={busy !== null || !goal.trim()}
          onClick={() => void plan()}
        >
          {busy === "plan" ? "Understanding…" : "Understand request"}
        </button>
        <button
          type="button"
          className="btn btn--primary"
          disabled={busy !== null || !decision?.executable || running}
          onClick={() => void run()}
          title={decision && !decision.executable ? decision.unsupportedReason ?? "This request cannot be run yet" : undefined}
        >
          {busy === "run" ? "Starting…" : running ? "Running…" : "Create"}
        </button>
        {(started || decision || goal) && (
          <button type="button" className="btn btn--sm" onClick={newTask} disabled={busy !== null}>
            New task
          </button>
        )}
      </div>

      {decision ? (
        <div className="command-center__plan">
          <p className="command-center__reason">{decision.routingReason}</p>
          <div className="command-center__model">
            <span className="command-center__model-label">Selected:</span>
            <strong>
              {decision.model ? `${providerName(decision.providerId)} · ${decision.model}` : providerName(decision.providerId)}
            </strong>
            {decision.selectionIsAdvisory && (
              <span className="command-center__hint">recommendation — the coding agent picks its own model</span>
            )}
          </div>
          {decision.candidates.length > 1 && (
            <div className="command-center__candidates" role="group" aria-label="Available models">
              <span className="command-center__model-label">Available:</span>
              {decision.candidates.map((candidate) => {
                const active =
                  candidate.providerId === decision.providerId && candidate.model === decision.model;
                return (
                  <button
                    type="button"
                    key={`${candidate.providerId}:${candidate.model}`}
                    className={`command-center__candidate${active ? " command-center__candidate--active" : ""}`}
                    title={candidate.reason}
                    disabled={busy !== null}
                    onClick={() => {
                      setDecision(null);
                      setProviderOverride(candidate.providerId);
                      void plan(candidate.providerId);
                    }}
                  >
                    <span className={`command-center__source command-center__source--${candidate.source}`}>
                      {candidate.source === "local" ? "LOCAL" : "CLOUD"}
                    </span>
                    {providerName(candidate.providerId)} · {candidate.model}
                  </button>
                );
              })}
              {decision.overrideApplied && (
                <button
                  type="button"
                  className="command-center__candidate"
                  disabled={busy !== null}
                  onClick={() => {
                    setDecision(null);
                    setProviderOverride("");
                    void plan(null);
                  }}
                >
                  Automatic
                </button>
              )}
            </div>
          )}
          {decision.unsupportedReason && (
            <p className="command-center__blocked">Cannot run: {decision.unsupportedReason}</p>
          )}
          {decision.candidates.some((candidate) => candidate.source === "online") && (
            <p className="command-center__hint">
              Local engines run on this computer; cloud models use your own configured provider account.
            </p>
          )}
          {decision.executionPath && (
            <p className="command-center__hint">Runs: {decision.executionPath}</p>
          )}
        </div>
      ) : null}

      {steps.length > 0 && (
        <ol className="command-center__steps" aria-label="Workflow">
          {steps.map((step) => (
            <li
              key={step.label}
              className={`command-center__step command-center__step--${step.state}`}
              data-step-state={step.state}
            >
              <span className="command-center__step-marker">{stepMarker(step.state)}</span>
              <span className="command-center__step-label">{step.label}</span>
              {step.hint ? <small>{step.hint}</small> : null}
            </li>
          ))}
        </ol>
      )}

      {started ? (
        <div className="command-center__run" data-task-id={started.jobId}>
          <div className="command-center__run-head">
            <strong>{TASK_LABELS[taskKind]} run</strong>
            <span className="command-center__hint">{started.jobId.slice(0, 8)}…</span>
          </div>
          <p className="command-center__hint">
            {jobInfo?.status ?? runStatus?.status ?? started.status}
            {jobInfo?.status === "running" ? ` · ${jobInfo.progress}%` : ""}
            {jobInfo?.errorCode ? ` · ${jobInfo.errorCode}` : ""}
            {runStatus?.stepsUsed ? ` · ${runStatus.stepsUsed} step(s)` : ""}
          </p>
          {jobInfo?.errorMessage ? (
            <p className="command-center__error" data-error="true">
              {jobInfo.errorCode ? `${jobInfo.errorCode}: ` : ""}
              {jobInfo.errorMessage}
            </p>
          ) : null}
          {runStatus?.errorMessage ? (
            <p className="command-center__error" data-error="true">{runStatus.errorMessage}</p>
          ) : null}
          {(runStatus?.summary || started.summary) && (
            <p className="command-center__summary">{runStatus?.summary || started.summary}</p>
          )}
          {started.filesWritten.length > 0 && (
            <p className="command-center__hint">Files written: {started.filesWritten.join(", ")}</p>
          )}
          <div className="command-center__run-actions">
            {(started.taskKind === "coding" ? !runStatus?.terminal : !mediaTerminal) && (
              <button type="button" className="btn btn--secondary btn--sm" disabled={cancelling} onClick={() => void cancel()}>
                {cancelling ? "Cancelling…" : "Cancel"}
              </button>
            )}
            {jobFailed && (
              <button type="button" className="btn btn--primary btn--sm" disabled={busy !== null} onClick={() => void retry()}>
                {busy === "retry" ? "Retrying…" : "Retry"}
              </button>
            )}
            {started.taskKind === "coding" && runStatus?.terminal && (
              <button type="button" className="btn btn--secondary btn--sm" onClick={() => navigateTo(studioRoutes.dashboard)}>
                Review the result above
              </button>
            )}
          </div>
        </div>
      ) : null}

      {resultAssetIds.length > 0 ? (
        <div className="command-center__results" data-task-result={resultAssetIds.length}>
          <div className="command-center__result-grid">
            {resultAssetIds.slice(0, 4).map((assetId) => (
              <div className="command-center__result" key={assetId}>
                {started?.taskKind === "video" ? (
                  <AssetVideoPreview assetId={assetId} />
                ) : started?.taskKind === "model3d" ? (
                  <Model3dViewer assetId={assetId} presetView="perspective" />
                ) : (
                  <AssetThumbnail assetId={assetId} mediaKind="image" alt="Generated image" glyph="IMG" />
                )}
                {started?.taskKind === "image" && (
                  <div className="command-center__result-actions">
                    {approvedIds.includes(assetId) ? (
                      <>
                        <span className="command-center__approved">Approved ✓</span>
                        <button
                          type="button"
                          className="btn btn--secondary btn--sm"
                          disabled={escalating}
                          title="Runs a real image-to-3D job from this approved concept"
                          onClick={() => void escalateTo3d(assetId)}
                        >
                          {escalating ? "Starting 3D…" : "Generate 3D"}
                        </button>
                      </>
                    ) : (
                      <>
                        <button type="button" className="btn btn--primary btn--sm" disabled={busy !== null} onClick={() => void approveResult(assetId)}>
                          {busy === "approve" ? "Approving…" : "Approve"}
                        </button>
                        <button type="button" className="btn btn--secondary btn--sm" disabled={busy !== null} onClick={() => void rejectResult(assetId)}>
                          {busy === "reject" ? "Rejecting…" : "Reject"}
                        </button>
                      </>
                    )}
                  </div>
                )}
              </div>
            ))}
          </div>
          <div className="command-center__next">
            <span className="command-center__hint">
              {started?.taskKind === "image"
                ? "Approved images can feed the 3D pipeline or your game's UI."
                : started?.taskKind === "model3d"
                  ? "Next: Blender cleanup and final approval, then deliver into your engine project."
                  : started?.taskKind === "video"
                    ? "The clip is saved in the Asset Library with this run's details."
                    : "The agent's summary is above; changed files are listed with the run."}
            </span>
            <div className="command-center__run-actions">
              {started?.taskKind === "model3d" && (
                <button type="button" className="btn btn--primary btn--sm" onClick={() => navigateTo(studioRoutes.model3dReview)}>
                  Open 3D Review
                </button>
              )}
              {started?.taskKind === "image" && (
                <button type="button" className="btn btn--primary btn--sm" onClick={() => navigateTo(studioRoutes.imageGeneration)}>
                  Open Image Studio
                </button>
              )}
              <button type="button" className="btn btn--secondary btn--sm" onClick={() => navigateTo(studioRoutes.assets)}>
                Asset Library
              </button>
              <button type="button" className="btn btn--secondary btn--sm" disabled={busy !== null} onClick={() => void retry()}>
                Create another
              </button>
            </div>
          </div>
        </div>
      ) : null}

      {error ? (
        <p className="command-center__error" data-error="true">{error}</p>
      ) : null}
    </section>
  );
}
