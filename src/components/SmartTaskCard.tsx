import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getJobDetails, requestJobCancellation } from "../services/jobs";
import {
  getImageGenerationResult,
  getImageProviderConfig,
  listImageCheckpoints,
} from "../services/imageGeneration";
import type { ImageCheckpointInfo, ImageModelMetadata } from "../types/imageGeneration";
import { getVideoGenerationResult } from "../services/videoGeneration";
import {
  createHunyuanGenerationJob,
  getHunyuanGenerationResult,
} from "../services/hunyuanGeneration";
import { approveImageAsset, rejectImageAsset } from "../services/model3dProcessing";
import { listProviders } from "../services/providers";
import {
  HUNYUAN_GENERATION_PROFILE_ID,
  HUNYUAN_GENERATION_QUALITIES,
  HUNYUAN_OUTPUT_FORMAT,
} from "../types/core";
import { AssetThumbnail } from "./AssetThumbnail";
import { AssetVideoPreview } from "./AssetVideoPreview";
import { Model3dViewer } from "./Model3dViewer";
import { navigateTo, studioRoutes } from "../pages/navigation";
import {
  TASK_STORAGE_KEY,
  overrideRefusal,
  parsePersistedTask,
  pickImageCheckpoint,
  planMatchesGoal,
  type ModelChoice,
  type RoutingDecision,
  type StartedTask,
} from "./dashboardTaskState";
import type { JobInfo } from "../types/core";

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

/** One task family's genuinely available models, straight from the planner. */
interface DiscoveredGroup {
  taskKind: string;
  candidates: ModelChoice[];
}

interface DiscoveredModels {
  online: boolean;
  groups: DiscoveredGroup[];
}

type TaskKind = "image" | "model3d" | "video" | "coding" | "text";

const IMAGE_CHECKPOINT_STORAGE_KEY = "nexora.dashboard.image-checkpoint.v1";
const LOCAL_IMAGE_PROVIDER = "local.a1111";

const TASK_LABELS: Record<TaskKind, string> = {
  image: "Concept image",
  model3d: "3D model",
  video: "Video clip",
  coding: "Code change",
  text: "Answer",
};

const GROUP_LABELS: Record<string, string> = {
  image: "Image creation",
  model3d: "3D models",
  video: "Video",
  coding: "Coding",
};

const EXAMPLE_GOALS = [
  "A realistic medieval wooden treasure chest with iron fittings",
  "A low-poly pine tree for a mobile survival game",
  "An enemy creature concept for a horror game",
  "A futuristic racing car concept, realistic proportions",
];

const readStoredTask = (): string | null => {
  try {
    return localStorage.getItem(TASK_STORAGE_KEY);
  } catch {
    return null;
  }
};

type StepState = "done" | "active" | "waiting" | "next" | "locked" | "failed" | "cancelled";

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
 * progress, no model that the planner did not offer. The plan, the chosen
 * model, the durable run id and the approvals are persisted, so a reload
 * restores the same task instead of re-planning, re-routing or re-running it.
 */
export function SmartTaskCard() {
  // Read once, before the first paint: a restored plan must be on screen from
  // the start, and must never trigger a fresh planning call.
  const [initialTask] = useState(() => parsePersistedTask(readStoredTask()));
  const [goal, setGoal] = useState(initialTask?.goal ?? "");
  const [selected, setSelected] = useState<ModelChoice | null>(initialTask?.selected ?? null);
  const [decision, setDecision] = useState<RoutingDecision | null>(initialTask?.decision ?? null);
  const [started, setStarted] = useState<StartedTask | null>(initialTask?.started ?? null);
  const [busy, setBusy] = useState<"plan" | "run" | "approve" | "reject" | "retry" | null>(null);
  const [error, setError] = useState("");
  const [runStatus, setRunStatus] = useState<CodingRunStatus | null>(null);
  const [jobInfo, setJobInfo] = useState<JobInfo | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [resultAssetIds, setResultAssetIds] = useState<string[]>(initialTask?.resultAssetIds ?? []);
  const [approvedIds, setApprovedIds] = useState<string[]>(initialTask?.approvedIds ?? []);
  const [rejectedIds, setRejectedIds] = useState<string[]>(initialTask?.rejectedIds ?? []);
  const [escalating, setEscalating] = useState(false);
  const [cancelNote, setCancelNote] = useState("");
  const [resultLoaded, setResultLoaded] = useState(false);
  const [resultCount, setResultCount] = useState(0);
  const [resultMeta, setResultMeta] = useState<{
    model: string | null;
    verified: boolean;
    warnings: string[];
  } | null>(null);
  const [providerNames, setProviderNames] = useState<Record<string, string>>({});
  const [catalog, setCatalog] = useState<DiscoveredModels | null>(null);
  const [catalogError, setCatalogError] = useState("");
  const [catalogBusy, setCatalogBusy] = useState(false);
  const [modelsOpen, setModelsOpen] = useState(false);
  const [modelQuery, setModelQuery] = useState("");
  const [imageCheckpoint, setImageCheckpoint] = useState<string>(() => {
    try {
      return localStorage.getItem(IMAGE_CHECKPOINT_STORAGE_KEY) ?? "";
    } catch {
      return "";
    }
  });
  const [checkpoints, setCheckpoints] = useState<ImageCheckpointInfo[]>([]);
  const [checkpointsBusy, setCheckpointsBusy] = useState(false);
  const [checkpointsError, setCheckpointsError] = useState("");
  const catalogRequest = useRef(0);

  const refreshModels = useCallback(async () => {
    const request = ++catalogRequest.current;
    setCatalogBusy(true);
    setCatalogError("");
    try {
      const next = await invoke<DiscoveredModels>("available_models");
      if (catalogRequest.current !== request) return;
      setCatalog({
        online: next.online === true,
        groups: (next.groups ?? []).map((group) => ({
          taskKind: group.taskKind,
          candidates: Array.isArray(group.candidates) ? group.candidates : [],
        })),
      });
    } catch {
      if (catalogRequest.current !== request) return;
      setCatalog(null);
      setCatalogError("Could not read the model list just now.");
    } finally {
      if (catalogRequest.current === request) setCatalogBusy(false);
    }
  }, []);

  useEffect(() => {
    void refreshModels();
  }, [refreshModels]);

  // The checkpoint list is the engine's own installed model list — never a
  // fabricated catalog. Only asked for when the plan actually runs a local
  // image job, so opening the Dashboard does not poke the engine otherwise.
  const localImagePlan =
    decision?.taskKind === "image" && decision.providerId === LOCAL_IMAGE_PROVIDER;
  useEffect(() => {
    if (!localImagePlan) return;
    let cancelled = false;
    setCheckpointsBusy(true);
    setCheckpointsError("");
    Promise.all([getImageProviderConfig(), listImageCheckpoints()])
      .then(([config, available]) => {
        if (cancelled) return;
        setCheckpoints(available);
        const names = available.map((entry) => entry.name);
        setImageCheckpoint((previous) =>
          pickImageCheckpoint(names, config.localCheckpoint, previous),
        );
      })
      .catch(() => {
        if (cancelled) return;
        setCheckpoints([]);
        setCheckpointsError(
          "Could not read the installed checkpoints. Start Automatic1111 and refresh before creating.",
        );
      })
      .finally(() => {
        if (!cancelled) setCheckpointsBusy(false);
      });
    return () => {
      cancelled = true;
    };
  }, [localImagePlan]);

  useEffect(() => {
    try {
      if (imageCheckpoint) {
        localStorage.setItem(IMAGE_CHECKPOINT_STORAGE_KEY, imageCheckpoint);
      } else {
        localStorage.removeItem(IMAGE_CHECKPOINT_STORAGE_KEY);
      }
    } catch {
      // Selection continuity is a convenience; the job still pins what it uses.
    }
  }, [imageCheckpoint]);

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

  // The plan, model choice, durable run and approval state survive reloads and
  // workspace switches. A reload therefore never re-plans or re-runs anything.
  useEffect(() => {
    const next = {
      goal,
      selected,
      decision,
      started,
      resultAssetIds,
      approvedIds,
      rejectedIds,
    };
    try {
      if (goal.trim() || started || decision) {
        localStorage.setItem(TASK_STORAGE_KEY, JSON.stringify(next));
      } else {
        localStorage.removeItem(TASK_STORAGE_KEY);
      }
    } catch {
      // Storage can be unavailable; continuity is a convenience, not state.
    }
  }, [goal, selected, decision, started, resultAssetIds, approvedIds, rejectedIds]);

  const providerName = useCallback(
    (providerId: string | null | undefined) =>
      providerId ? providerNames[providerId] ?? providerId : "Smart Brain",
    [providerNames],
  );

  const plan = useCallback(
    async (choice: ModelChoice | null) => {
      if (!goal.trim() || busy) return;
      setBusy("plan");
      setError("");
      setModelsOpen(false);
      try {
        const next = await invoke<RoutingDecision>("plan_task", {
          goal: goal.trim(),
          providerId: choice?.providerId ?? null,
          model: choice?.model ?? null,
        });
        setDecision(next);
        setSelected(choice);
      } catch (planError) {
        // A failed re-plan keeps the previous plan rather than pretending the
        // task is unplanned; the error explains what happened.
        setError(String(planError));
      } finally {
        setBusy(null);
      }
    },
    [goal, busy],
  );

  const planStale = Boolean(decision) && !planMatchesGoal(decision, goal);
  const refusal = overrideRefusal(decision, selected);

  const run = useCallback(async () => {
    if (busy || !decision || !planMatchesGoal(decision, goal)) return;
    setBusy("run");
    setError("");
    try {
      const task = await invoke<StartedTask>("start_task", {
        goal: decision.goal,
        providerId: decision.providerId,
        model: decision.selectionIsAdvisory ? null : decision.model,
        imageCheckpoint: localImagePlan ? imageCheckpoint || null : null,
      });
      setStarted(task);
      setRunStatus(null);
      setJobInfo(null);
      setResultAssetIds([]);
      setApprovedIds([]);
      setCancelNote("");
      setResultLoaded(false);
      setResultCount(0);
    } catch (runError) {
      setError(String(runError));
    } finally {
      setBusy(null);
    }
  }, [decision, goal, busy, localImagePlan, imageCheckpoint]);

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
        if (!cancelled) setError(`Could not read this coding run's status: ${String(pollError)}`);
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
        if (!cancelled) setError(`Could not read this job's status: ${String(pollError)}`);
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

  // Load the ids the job itself recorded, minus anything the user rejected.
  useEffect(() => {
    if (!started || started.taskKind === "coding") return;
    if (jobInfo?.status !== "completed") return;
    let cancelled = false;
    const loadResult = (): Promise<{
      assetIds: string[];
      warnings?: string[];
      modelMetadata?: ImageModelMetadata | null;
    }> => {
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
        if (cancelled) return;
        const rejected = new Set(rejectedIds);
        setResultAssetIds(result.assetIds.filter((id) => !rejected.has(id)));
        setResultCount(result.assetIds.length);
        // Show the model the provider actually reported, not the plan label.
        const metadata = result.modelMetadata ?? null;
        setResultMeta(
          metadata || (result.warnings?.length ?? 0) > 0
            ? {
                model: metadata?.effectiveModel ?? null,
                verified: metadata?.modelVerified ?? false,
                warnings: result.warnings ?? [],
              }
            : null,
        );
        setResultLoaded(true);
      })
      .catch(() => {
        if (cancelled) return;
        setResultAssetIds([]);
        setResultLoaded(true);
        setError("This run finished, but its result could not be loaded. Open the Asset Library to check it.");
      });
    return () => {
      cancelled = true;
    };
  }, [started, jobInfo?.status, rejectedIds]);

  const cancel = useCallback(async () => {
    if (!started || cancelling) return;
    setCancelling(true);
    setError("");
    setCancelNote("");
    try {
      if (started.taskKind === "coding") {
        await invoke("code_agent_cancel", { requestId: started.jobId });
      } else {
        await requestJobCancellation(started.jobId);
      }
    } catch (cancelError) {
      setError(String(cancelError));
    }
    // A cloud image job also has a paid request running at the provider.
    // Stopping only locally would leave that request (and its cost) alive, so
    // ask the provider to stop it and report what it actually answered.
    if (started.taskKind === "image" && started.providerId === "cloud.gemini") {
      try {
        const report = await invoke<{ state: string; label: string }>(
          "cancel_image_job_remote",
          { jobId: started.jobId },
        );
        setCancelNote(report.label);
      } catch (remoteError) {
        setCancelNote(
          `The local cancel was recorded, but the cloud request could not be stopped: ${String(remoteError)}`,
        );
      }
    }
    setCancelling(false);
  }, [started, cancelling]);

  const approveResult = useCallback(
    async (assetId: string) => {
      if (busy || !started || started.taskKind !== "image") return;
      setBusy("approve");
      setError("");
      try {
        await approveImageAsset(assetId, started.jobId);
        setApprovedIds((current) => (current.includes(assetId) ? current : [...current, assetId]));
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
        setRejectedIds((current) => (current.includes(assetId) ? current : [...current, assetId]));
        setResultAssetIds((current) => current.filter((id) => id !== assetId));
        setApprovedIds((current) => current.filter((id) => id !== assetId));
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
        const prompt =
          (started.goal || goal).slice(0, 2000).trim() ||
          "Game-ready 3D model from the approved concept";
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
        setResultLoaded(false);
        setResultCount(0);
        setCancelNote("");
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
      // Retry the task that actually ran: the plan describes it, and a run
      // started outside a plan (an approved image → 3D handoff) names its own
      // provider. Coding always lets the agent use its configured chain.
      const codingRun = started?.taskKind === "coding";
      const task = await invoke<StartedTask>("start_task", {
        goal: previousGoal.trim(),
        providerId: codingRun
          ? null
          : decision?.providerId ?? started?.providerId ?? selected?.providerId ?? null,
        model: codingRun
          ? null
          : decision?.selectionIsAdvisory
            ? null
            : decision?.model ?? started?.model ?? selected?.model ?? null,
        imageCheckpoint: codingRun ? null : imageCheckpoint || null,
      });
      setStarted(task);
      setRunStatus(null);
      setJobInfo(null);
      setResultAssetIds([]);
      setApprovedIds([]);
      setCancelNote("");
      setResultLoaded(false);
      setResultCount(0);
    } catch (retryError) {
      setError(String(retryError));
    } finally {
      setBusy(null);
    }
  }, [busy, started, decision, goal, selected, imageCheckpoint]);

  const newTask = () => {
    setGoal("");
    setDecision(null);
    setStarted(null);
    setJobInfo(null);
    setRunStatus(null);
    setResultAssetIds([]);
    setApprovedIds([]);
    setRejectedIds([]);
    setError("");
    setCancelNote("");
    setResultLoaded(false);
    setResultCount(0);
    setBusy(null);
    setModelsOpen(false);
    try {
      localStorage.removeItem(TASK_STORAGE_KEY);
    } catch {
      // ignore
    }
  };

  const chooseModel = (choice: ModelChoice | null) => {
    setSelected(choice);
    if (decision) {
      // Re-plan immediately so an unsuitable choice is refused in the open,
      // never silently swapped for another model at execution time.
      void plan(choice);
    } else {
      setModelsOpen(false);
    }
  };

  const taskKind: TaskKind = ((): TaskKind => {
    const kind = started?.taskKind ?? decision?.taskKind ?? "";
    if (kind === "image" || kind === "model3d" || kind === "video" || kind === "coding") {
      return kind;
    }
    return "text";
  })();

  const jobStatus = jobInfo?.status;
  const jobFailed = jobStatus === "failed" || started?.status === "failed";
  const jobCancelled =
    jobStatus === "cancelled" || started?.status === "cancelled" || runStatus?.status === "cancelled";
  const mediaTerminal = jobStatus === "completed" || jobFailed || jobCancelled;
  // A started run blocks Create until it really ends: for coding that means a
  // terminal run status, for media a terminal job row. This is also what keeps
  // a reload from starting a second job while the first one is still alive.
  const running =
    busy === "run" ||
    (started !== null &&
      (started.taskKind === "coding" ? !runStatus?.terminal : !mediaTerminal));
  const approvedCount = resultAssetIds.filter((id) => approvedIds.includes(id)).length;

  const stageState = (completed: boolean): StepState => {
    if (!started) return decision?.executable ? "next" : "locked";
    if (jobFailed) return "failed";
    if (jobCancelled) return "cancelled";
    if (completed) return "done";
    return "active";
  };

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
          state: !started
            ? decision?.executable
              ? "next"
              : "locked"
            : terminal
              ? runStatus?.status === "failed"
                ? "failed"
                : runStatus?.status === "cancelled"
                  ? "cancelled"
                  : "done"
              : "active",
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
          state: stageState(jobStatus === "completed"),
          hint: jobStatus,
        },
        {
          label: "Saved to Asset Library",
          state: jobStatus === "completed" ? "done" : "locked",
        },
      ];
    }

    if (taskKind === "image") {
      const needsApproval = jobStatus === "completed" && approvedCount === 0;
      return [
        understanding,
        {
          label: "Generate concept",
          state: stageState(jobStatus === "completed"),
          hint: jobStatus,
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
          state: stageState(jobStatus === "completed"),
          hint: jobStatus,
        },
        {
          label: "Blender cleanup",
          state: jobStatus === "completed" ? "next" : "locked",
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
    jobStatus,
    jobFailed,
    jobCancelled,
    approvedCount,
  ]);

  const stepMarker = (state: StepState): string =>
    state === "done"
      ? "✓"
      : state === "active"
        ? "●"
        : state === "waiting"
          ? "!"
          : state === "failed"
            ? "✕"
            : state === "cancelled"
              ? "■"
              : state === "next"
                ? "→"
                : "○";

  // The image→3D handoff bypasses the planner, so it needs its own availability
  // gate: without a configured Hunyuan3D this would try to start a
  // GPU-heavy engine the machine does not have. Unknown catalog = let the
  // backend answer honestly rather than blocking a configured setup.
  const threeDAvailable = catalog
    ? (catalog.groups
        .find((group) => group.taskKind === "model3d")
        ?.candidates.some((candidate) => candidate.providerId === "local.hunyuan") ?? false)
    : true;
  // "No output" means the run recorded no result at all — not the user
  // rejecting the only variant they were shown.
  const noOutput =
    jobStatus === "completed" && resultLoaded && resultCount === 0 && resultAssetIds.length === 0;
  const catalogTotal = catalog?.groups.reduce((total, group) => total + group.candidates.length, 0) ?? 0;
  const query = modelQuery.trim().toLowerCase();
  const visibleGroups = (catalog?.groups ?? [])
    .map((group) => ({
      ...group,
      candidates: query
        ? group.candidates.filter((candidate) =>
            `${candidate.label} ${candidate.model} ${candidate.providerId}`
              .toLowerCase()
              .includes(query),
          )
        : group.candidates,
    }))
    .filter((group) => !query || group.candidates.length > 0);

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
              void plan(selected);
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

      <div className="command-center__models">
        <button
          type="button"
          className="command-center__models-toggle"
          aria-expanded={modelsOpen}
          onClick={() => setModelsOpen((open) => !open)}
        >
          <span className="command-center__label">Model</span>
          <strong>
            {selected ? `${selected.label} · ${selected.model}` : "Automatic — Smart Brain chooses"}
          </strong>
          <span className="command-center__hint">
            {catalogBusy
              ? "reading available models…"
              : catalog
                ? `${catalogTotal} available`
                : "unavailable"}
          </span>
          <span aria-hidden="true">{modelsOpen ? "▴" : "▾"}</span>
        </button>

        {modelsOpen && (
          <div className="command-center__models-panel">
            <p className="command-center__hint">
              Automatic lets Smart Brain pick the most suitable available model for each request.
              Picking a model uses the planner's own override — NEXORA will tell you if that model
              cannot do this task instead of choosing another one for you.
            </p>
            <button
              type="button"
              className={`command-center__model-row${selected ? "" : " command-center__model-row--active"}`}
              aria-pressed={!selected}
              onClick={() => chooseModel(null)}
            >
              <span className="command-center__source command-center__source--auto">AUTO</span>
              <strong>Automatic</strong>
              <small>Smart Brain selects per request</small>
            </button>

            {catalogTotal > 8 && (
              <input
                className="command-center__search"
                value={modelQuery}
                onChange={(event) => setModelQuery(event.target.value)}
                placeholder="Search models"
                aria-label="Search available models"
              />
            )}

            {catalogError ? (
              <p className="command-center__error" role="status">{catalogError}</p>
            ) : null}

            {visibleGroups.map((group) => (
              <div className="command-center__model-group" key={group.taskKind}>
                <h4>{GROUP_LABELS[group.taskKind] ?? group.taskKind}</h4>
                {group.candidates.length === 0 ? (
                  <p className="command-center__hint">
                    {query
                      ? "No match in this group."
                      : "No model for this task is available right now. Set one up in Providers."}
                  </p>
                ) : (
                  group.candidates.map((candidate) => {
                    const active =
                      selected?.providerId === candidate.providerId &&
                      selected.model === candidate.model;
                    return (
                      <button
                        type="button"
                        key={`${group.taskKind}:${candidate.providerId}:${candidate.model}`}
                        className={`command-center__model-row${active ? " command-center__model-row--active" : ""}`}
                        aria-pressed={active}
                        title={candidate.reason}
                        onClick={() => chooseModel(candidate)}
                      >
                        <span className={`command-center__source command-center__source--${candidate.source}`}>
                          {candidate.source === "local" ? "LOCAL" : "CLOUD"}
                        </span>
                        <strong>{candidate.label}</strong>
                        <small>{candidate.model}</small>
                      </button>
                    );
                  })
                )}
              </div>
            ))}

            <div className="command-center__models-footer">
              <button
                type="button"
                className="btn btn--sm"
                disabled={catalogBusy}
                onClick={() => void refreshModels()}
              >
                {catalogBusy ? "Refreshing…" : "Refresh"}
              </button>
              <button
                type="button"
                className="btn btn--sm"
                onClick={() => navigateTo(studioRoutes.providers)}
              >
                Open Providers
              </button>
            </div>
          </div>
        )}
      </div>

      {localImagePlan ? (
        <label className="command-center__field command-center__checkpoint">
          <span className="command-center__label">Model / checkpoint</span>
          <select
            value={imageCheckpoint}
            disabled={checkpointsBusy || checkpoints.length === 0}
            onChange={(event) => setImageCheckpoint(event.currentTarget.value)}
            aria-label="Image generation checkpoint"
          >
            {checkpoints.length === 0 ? (
              <option value="">
                {checkpointsBusy ? "Reading installed models…" : "Model not confirmed"}
              </option>
            ) : (
              checkpoints.map((entry) => (
                <option key={entry.name} value={entry.name}>
                  {entry.name}
                  {entry.fewStep ? " · few-step" : entry.sd1Family ? " · SD1.5" : ""}
                </option>
              ))
            )}
          </select>
          <span className="command-center__hint">
            {checkpointsError
              ? checkpointsError
              : checkpointsBusy
                ? "Reading the checkpoint list from Automatic1111…"
                : `${checkpoints.length} installed checkpoint${checkpoints.length === 1 ? "" : "s"} — this exact model is pinned into the job.`}
          </span>
        </label>
      ) : null}

      <div className="command-center__actions">
        <button
          type="button"
          className="btn btn--secondary"
          disabled={busy !== null || !goal.trim()}
          onClick={() => void plan(selected)}
        >
          {busy === "plan" ? "Understanding…" : decision ? "Re-plan" : "Understand request"}
        </button>
        <button
          type="button"
          className="btn btn--primary"
          disabled={
            busy !== null ||
            !decision?.executable ||
            planStale ||
            running ||
            (localImagePlan &&
              (checkpointsBusy || Boolean(checkpointsError) || !imageCheckpoint))
          }
          onClick={() => void run()}
          title={
            planStale
              ? "The goal changed — re-plan before creating"
              : decision && !decision.executable
                ? decision.unsupportedReason ?? "This request cannot be run yet"
                : undefined
          }
        >
          {busy === "run" ? "Starting…" : running ? "Running…" : "Create"}
        </button>
        {(started || decision || goal) && (
          <button type="button" className="btn btn--sm" onClick={newTask} disabled={busy !== null}>
            New task
          </button>
        )}
      </div>

      {planStale ? (
        <p className="command-center__hint" role="status">
          Your request changed. Re-plan so the workflow and model match what you are asking for.
        </p>
      ) : null}

      {decision ? (
        <div className="command-center__plan">
          <p className="command-center__reason">{decision.routingReason}</p>
          <div className="command-center__model">
            <span className="command-center__model-label">Selected:</span>
            <strong>
              {localImagePlan
                ? `${providerName(decision.providerId)} · ${imageCheckpoint || "model not confirmed"}`
                : decision.model
                  ? `${providerName(decision.providerId)} · ${decision.model}`
                  : providerName(decision.providerId)}
            </strong>
            {decision.selectionIsAdvisory && (
              <span className="command-center__hint">
                recommendation — the coding agent picks its own model
              </span>
            )}
          </div>
          {localImagePlan ? (
            <p className="command-center__hint">
              {checkpointsError
                ? "Model availability is unknown — fix the engine before Create."
                : "The checkpoint above is pinned into the job and validated before it is created."}
            </p>
          ) : null}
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
                    onClick={() => chooseModel(candidate)}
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
                  onClick={() => chooseModel(null)}
                >
                  Automatic
                </button>
              )}
            </div>
          )}
          {refusal ? (
            <p className="command-center__blocked" role="status">
              {refusal}{" "}
              <button type="button" className="btn btn--sm" onClick={() => chooseModel(null)}>
                Use Automatic
              </button>
            </p>
          ) : null}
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
          {cancelNote ? (
            <p className="command-center__hint" role="status">{cancelNote}</p>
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
            {noOutput && (
              <p className="command-center__blocked" role="status">
                This run finished, but no output was saved. Retry to run it again, or open the Jobs panel to see the attempt.
              </p>
            )}
            {(jobFailed || jobCancelled || noOutput || (started.taskKind === "coding" && runStatus?.status === "failed")) && (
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
          {resultMeta ? (
            <div className="command-center__result-meta">
              {resultMeta.model ? (
                <span>
                  Model: {resultMeta.model}
                  {resultMeta.verified ? " · verified" : " · not confirmed by the provider"}
                </span>
              ) : null}
              {resultMeta.warnings.map((warning) => (
                <span key={warning}>{warning}</span>
              ))}
            </div>
          ) : null}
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
                          disabled={escalating || !threeDAvailable}
                          title={
                            threeDAvailable
                              ? "Runs a real image-to-3D job from this approved concept"
                              : "Hunyuan3D is not set up on this computer, so the 3D step cannot run yet"
                          }
                          onClick={() => void escalateTo3d(assetId)}
                        >
                          {escalating ? "Starting 3D…" : "Generate 3D"}
                        </button>
                        {!threeDAvailable && (
                          <button
                            type="button"
                            className="btn btn--sm"
                            onClick={() => navigateTo(studioRoutes.model3dStudio)}
                          >
                            Set up 3D
                          </button>
                        )}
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
              <button type="button" className="btn btn--secondary btn--sm" disabled={busy !== null || planStale} onClick={() => void retry()} title={planStale ? "Re-plan first so the new goal is not run with the old plan" : undefined}>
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
