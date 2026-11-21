import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getJobDetails, requestJobCancellation } from "../services/jobs";
import { getImageGenerationResult } from "../services/imageGeneration";
import { getVideoGenerationResult } from "../services/videoGeneration";
import { getHunyuanGenerationResult } from "../services/hunyuanGeneration";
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

/**
 * Dashboard entry point for AI work.
 *
 * Plan asks the backend to route the goal; Run starts it through the job engine
 * only when the decision says a real execution path exists. A task the engine
 * cannot run shows the reason instead of a button that pretends to work.
 */
export function SmartTaskCard() {
  const [goal, setGoal] = useState("");
  const [provider, setProvider] = useState("");
  const [decision, setDecision] = useState<RoutingDecision | null>(null);
  const [started, setStarted] = useState<StartedTask | null>(null);
  const [busy, setBusy] = useState<"plan" | "run" | null>(null);
  const [error, setError] = useState("");
  const [runStatus, setRunStatus] = useState<CodingRunStatus | null>(null);
  const [jobInfo, setJobInfo] = useState<JobInfo | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [resultAssetIds, setResultAssetIds] = useState<string[]>([]);

  const plan = useCallback(async () => {
    if (!goal.trim() || busy) return;
    setBusy("plan");
    setError("");
    setStarted(null);
    try {
      const next = await invoke<RoutingDecision>("plan_task", {
        goal: goal.trim(),
        providerId: provider.trim() || null,
        model: null,
      });
      setDecision(next);
    } catch (planError) {
      setDecision(null);
      setError(String(planError));
    } finally {
      setBusy(null);
    }
  }, [goal, provider, busy]);

  const run = useCallback(async () => {
    if (!decision?.executable || busy) return;
    setBusy("run");
    setError("");
    try {
      const task = await invoke<StartedTask>("start_task", {
        goal: decision.goal,
        providerId: decision.providerId,
        model: decision.model,
      });
      setStarted(task);
      setRunStatus(null);
      setJobInfo(null);
      setResultAssetIds([]);
    } catch (runError) {
      setError(String(runError));
    } finally {
      setBusy(null);
    }
  }, [decision, busy]);

  // Poll the persisted run row; stop at a terminal state or unmount. The card
  // shows the agent's own status, never a client-invented progress value.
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

  // Media jobs (image/video/3D) are durable job rows: poll the real row so the
  // card reports queued/running/completed and the job's own error instead of
  // freezing on the status the dispatch returned.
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
  }, [started, jobInfo]);

  // A finished media job keeps its outputs as asset rows. Load the ids the job
  // itself recorded so the card can show the real result and where to take it
  // next, instead of stopping at "completed".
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
        // The Dashboard's 3D path starts the Hunyuan studio engine, so the
        // result is the one that engine records (not the older model3d.generate).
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
        // Image/video/3D runs live in the job queue; cancel them there. The
        // provider's real answer is reported by the polled row.
        await requestJobCancellation(started.jobId);
      }
    } catch (cancelError) {
      setError(String(cancelError));
    } finally {
      setCancelling(false);
    }
  }, [started, cancelling]);

  const mediaTerminal =
    jobInfo?.status === "completed" ||
    jobInfo?.status === "failed" ||
    jobInfo?.status === "cancelled";

  return (
    <details className="home-status-card studio-status-card-3d smart-task-card" open>
      <summary className="home-status-card__header">
        <span className="home-status-card__title">NEW AI TASK</span>
        <span className="status-row__value">{decision ? decision.taskKind : "idle"}</span>
      </summary>
      <div className="home-status-card__body">
        <label className="status-row__label" style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}>
          <span>Goal</span>
          <textarea
            value={goal}
            onChange={(event) => setGoal(event.target.value)}
            rows={2}
            placeholder="Describe what you want, e.g. a concept image of a ruined cathedral"
            style={{ width: "100%" }}
          />
        </label>
        <label className="status-row__label" style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}>
          <span>Provider override (optional)</span>
          <input
            value={provider}
            onChange={(event) => setProvider(event.target.value)}
            placeholder="e.g. local.a1111"
            style={{ width: "100%" }}
          />
        </label>
        <div className="status-row__value" style={{ gap: 6 }}>
          <button
            type="button"
            className="btn btn--secondary"
            disabled={busy !== null || !goal.trim()}
            onClick={() => void plan()}
          >
            {busy === "plan" ? "Planning…" : "Plan"}
          </button>
          <button
            type="button"
            className="btn btn--primary"
            disabled={busy !== null || !decision?.executable}
            onClick={() => void run()}
          >
            {busy === "run" ? "Running…" : "Run"}
          </button>
        </div>

        {decision ? (
          <div className="smart-task-decision">
            <p className="status-row__label">
              <strong>{decision.routingReason}</strong>
            </p>
            {decision.selectionIsAdvisory ? (
              <p className="status-row__label" data-advisory="true">
                Recommended only — the model that runs is whichever route the coding agent uses.
              </p>
            ) : null}
            {decision.executionRoute ? (
              <p className="status-row__label" data-execution-route="true">
                Execution route: {decision.executionRoute}
              </p>
            ) : null}
            {decision.executionPath ? (
              <p className="status-row__label" data-execution-path="true">
                Run uses: {decision.executionPath}
              </p>
            ) : null}
            <small>
              {decision.candidates.length} available candidate(s)
              {decision.overrideApplied ? " · override applied" : ""}
            </small>
            <ul style={{ margin: "6px 0 6px 18px" }}>
              {decision.candidates.map((candidate) => (
                <li key={`${candidate.providerId}:${candidate.model}`}>
                  <code>
                    {candidate.providerId} / {candidate.model}
                  </code>{" "}
                  — {candidate.label}: {candidate.reason}
                </li>
              ))}
            </ul>
            {decision.unsupportedReason ? (
              <p className="status-row__label" data-unsupported="true">
                Cannot run: {decision.unsupportedReason}
              </p>
            ) : null}
            {!decision.executable &&
            decision.executableProvider &&
            decision.executableProvider !== decision.providerId ? (
              <button
                type="button"
                className="btn btn--secondary"
                disabled={busy !== null}
                onClick={() => {
                  setProvider(decision.executableProvider ?? "");
                  setDecision(null);
                  setError("");
                }}
              >
                Use {decision.executableProvider}
              </button>
            ) : null}
          </div>
        ) : null}

        {started ? (
          <div className="status-row__label" data-task-id={started.jobId}>
            <p>
              Started {started.taskKind} run {started.jobId.slice(0, 8)}… (
              {jobInfo?.status ?? started.status})
              {started.providerId ? ` with ${started.providerId} / ${started.model}` : ""}
            </p>
            {jobInfo && !runStatus ? (
              <p data-job-progress={jobInfo.progress}>
                {jobInfo.status}
                {jobInfo.status === "running" ? ` · ${jobInfo.progress}%` : ""}
                {jobInfo.errorCode ? ` · ${jobInfo.errorCode}` : ""}
              </p>
            ) : null}
            {runStatus ? (
              <p data-run-status={runStatus.status}>
                {runStatus.status}
                {runStatus.providerId
                  ? ` with ${runStatus.providerId} / ${runStatus.model}`
                  : ""}
                {runStatus.stepsUsed ? ` · ${runStatus.stepsUsed} step(s)` : ""}
              </p>
            ) : null}
            {(started.taskKind === "coding" ? !runStatus?.terminal : !mediaTerminal) ? (
              <button
                type="button"
                className="btn btn--secondary"
                disabled={cancelling}
                onClick={() => void cancel()}
              >
                {cancelling ? "Cancelling…" : "Cancel run"}
              </button>
            ) : null}
            {(runStatus?.summary || started.summary) ? (
              <p data-summary="true">{runStatus?.summary || started.summary}</p>
            ) : null}
            {runStatus?.errorMessage ? (
              <p data-error="true">{runStatus.errorMessage}</p>
            ) : null}
            {jobInfo?.errorMessage ? (
              <p data-error="true">
                {jobInfo.errorCode ? `${jobInfo.errorCode}: ` : ""}
                {jobInfo.errorMessage}
              </p>
            ) : null}
            {started.filesWritten.length > 0 ? (
              <p data-files-written={started.filesWritten.length}>
                Files written: {started.filesWritten.join(", ")}
              </p>
            ) : null}
            {started.stepsUsed !== null ? <p>{started.stepsUsed} step(s) used.</p> : null}
            {started.errorMessage ? (
              <p data-error="true">{started.errorMessage}</p>
            ) : null}
          </div>
        ) : null}
        {resultAssetIds.length > 0 ? (
          <div className="smart-task-result" data-task-result={resultAssetIds.length}>
            <div className="smart-task-result__grid">
              {resultAssetIds.slice(0, 4).map((assetId) => (
                <div className="smart-task-result__preview" key={assetId}>
                  {started?.taskKind === "video" ? (
                    <AssetVideoPreview key={assetId} assetId={assetId} />
                  ) : started?.taskKind === "model3d" ? (
                    <Model3dViewer key={assetId} assetId={assetId} presetView="perspective" />
                  ) : (
                    <AssetThumbnail
                      assetId={assetId}
                      mediaKind="image"
                      alt="Generated image"
                      glyph="IMG"
                    />
                  )}
                </div>
              ))}
            </div>
            <p className="smart-task-result__note">
              {started?.taskKind === "image"
                ? "Approve this image in Image Approval before it can feed the 3D pipeline."
                : started?.taskKind === "model3d"
                  ? "Send this mesh to 3D Review for Blender cleanup and approval."
                  : "The clip is saved in the Asset Library with this run's details."}
            </p>
            <div className="smart-task-result__actions">
              <button
                type="button"
                className="btn btn--secondary"
                onClick={() => navigateTo(studioRoutes.assets)}
              >
                Open Asset Library
              </button>
              {started?.taskKind === "image" ? (
                <button
                  type="button"
                  className="btn btn--secondary"
                  onClick={() => navigateTo(studioRoutes.imageGeneration)}
                >
                  Open Image Studio
                </button>
              ) : null}
            </div>
          </div>
        ) : null}
        {error ? (
          <p className="status-row__label" data-error="true">
            {error}
          </p>
        ) : null}
        <p className="status-row__label" style={{ opacity: 0.8 }}>
          Routing uses the models this build actually has; a task family with no execution path is
          reported, not simulated.
        </p>
      </div>
    </details>
  );
}
