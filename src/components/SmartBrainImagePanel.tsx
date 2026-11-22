import { useEffect, useRef, useState } from "react";
import { getAssetPreview } from "../services/assets";
import { getImageGenerationResult } from "../services/imageGeneration";
import { getJobDetails } from "../services/jobs";
import { approveImageAsset } from "../services/model3dProcessing";
import { createImageFromSmartBrain } from "../services/smartBrainImage";
import type { ImageGenerationRequest, ImageGenerationResult } from "../types/imageGeneration";
import {
  canSubmitSmartBrainImage,
  smartBrainStageLabel,
  stageForJobStatus,
  type SmartBrainImageStage,
} from "./smartBrainImageState";

/** A request that matches the Image Generator's own defaults: one 512px
 *  concept-art frame on the local engine, with no hidden settings. */
const buildRequest = (prompt: string): ImageGenerationRequest => ({
  schemaVersion: 1,
  prompt,
  negativePrompt: null,
  width: 512,
  height: 512,
  seed: null,
  steps: 24,
  guidance: 7,
  outputCount: 1,
  intent: "conceptArt",
});

interface Preview {
  assetId: string;
  source: string;
}

export function SmartBrainImagePanel() {
  const [prompt, setPrompt] = useState("");
  const [stage, setStage] = useState<SmartBrainImageStage>("idle");
  const [jobId, setJobId] = useState<string | null>(null);
  const [methodId, setMethodId] = useState("");
  const [reason, setReason] = useState("");
  const [error, setError] = useState("");
  const [result, setResult] = useState<ImageGenerationResult | null>(null);
  const [previews, setPreviews] = useState<Preview[]>([]);
  const [approving, setApproving] = useState<string | null>(null);
  const [approved, setApproved] = useState<string[]>([]);
  const [notice, setNotice] = useState("");
  const version = useRef(0);

  // Only a real job status may advance the panel; a queued job stays queued and
  // the generated image is read from the job's result row, never assumed.
  useEffect(() => {
    if (!jobId || (stage !== "queued" && stage !== "running")) return;
    let active = true;
    const timer = window.setTimeout(() => {
      void (async () => {
        try {
          const details = await getJobDetails(jobId);
          if (!active) return;
          const next = stageForJobStatus(details.status);
          setStage(next);
          if (next === "completed") {
            const finished = await getImageGenerationResult(jobId);
            if (!active) return;
            setResult(finished);
            const sources = await Promise.all(
              finished.assetIds.map(async (assetId) => ({ assetId, source: await getAssetPreview(assetId) })),
            );
            if (!active) return;
            setPreviews(sources);
            if (sources.length === 0) setError("The job finished but no image asset was registered.");
          }
          if (next === "failed") setError("The image job failed. Open Job History for the provider's error.");
        } catch (caught: unknown) {
          if (active) {
            setStage("failed");
            setError(`Could not read the image job: ${caught instanceof Error ? caught.message : String(caught)}`);
          }
        }
      })();
    }, 2000);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [jobId, stage]);

  const submit = async () => {
    if (!canSubmitSmartBrainImage(prompt, stage === "submitting", stage)) return;
    const mine = ++version.current;
    setStage("submitting");
    setError("");
    setNotice("");
    setResult(null);
    setPreviews([]);
    setApproved([]);
    setMethodId("");
    setReason("");
    setJobId(null);
    try {
      const created = await createImageFromSmartBrain<ImageGenerationRequest, { jobId: string; status: string }>({
        prompt: prompt.trim(),
        request: buildRequest(prompt.trim()),
      });
      if (mine !== version.current) return;
      setMethodId(created.methodId);
      setReason(created.reason);
      setJobId(created.job.jobId);
      setStage(stageForJobStatus(created.job.status));
    } catch (caught: unknown) {
      if (mine !== version.current) return;
      setStage("failed");
      setError(caught instanceof Error ? caught.message : String(caught));
    }
  };

  const approve = async (assetId: string) => {
    setApproving(assetId);
    setError("");
    try {
      await approveImageAsset(assetId, jobId);
      setApproved((current) => (current.includes(assetId) ? current : [...current, assetId]));
      setNotice("Image approved. It is now eligible for the existing 3D handoff.");
    } catch (caught: unknown) {
      setError(`Approval failed: ${caught instanceof Error ? caught.message : String(caught)}`);
    } finally {
      setApproving(null);
    }
  };

  const busy = stage === "submitting" || stage === "queued" || stage === "running";

  return (
    <section className="smart-brain studio-panel" aria-label="Smart Brain image generation">
      <header className="smart-brain__head">
        <div>
          <h3>Smart Brain · image</h3>
          <p>Describe a concept. NEXORA routes it to a real image engine, then asks you to approve the result.</p>
        </div>
        <span className={`smart-brain__status ${stage === "completed" ? "is-ready" : stage === "failed" ? "is-blocked" : ""}`}>
          {smartBrainStageLabel(stage)}
        </span>
      </header>

      <label className="smart-brain__field">
        <span>Image prompt</span>
        <textarea
          value={prompt}
          rows={3}
          placeholder="A weathered harbour at dusk, cargo crates stacked on the dock"
          onChange={(event) => setPrompt(event.target.value)}
          disabled={busy}
        />
      </label>

      <div className="smart-brain__actions">
        <button
          className="btn btn--primary"
          type="button"
          onClick={() => void submit()}
          disabled={!canSubmitSmartBrainImage(prompt, stage === "submitting", stage)}
        >
          {busy ? smartBrainStageLabel(stage) : "Generate image"}
        </button>
        {jobId && <code className="smart-brain__job">{jobId}</code>}
      </div>

      {methodId && (
        <p className="smart-brain__reason">
          <strong>{methodId}</strong> — {reason}
        </p>
      )}
      {error && <div className="error-banner" role="alert">{error}</div>}
      {notice && <p className="smart-brain__notice">{notice}</p>}

      {result && result.warnings?.length ? (
        <ul className="smart-brain__warnings">
          {result.warnings.map((warning) => (
            <li key={warning}>{warning}</li>
          ))}
        </ul>
      ) : null}

      {previews.length > 0 && (
        <div className="smart-brain__previews">
          {previews.map((preview) => (
            <figure key={preview.assetId} className="smart-brain__preview">
              <img src={preview.source} alt="Generated concept" />
              <figcaption>
                <code>{preview.assetId}</code>
                {approved.includes(preview.assetId) ? (
                  <span className="smart-brain__approved">Approved</span>
                ) : (
                  <button
                    className="btn btn--secondary btn--sm"
                    type="button"
                    disabled={approving === preview.assetId}
                    onClick={() => void approve(preview.assetId)}
                  >
                    {approving === preview.assetId ? "Approving…" : "Approve for 3D"}
                  </button>
                )}
              </figcaption>
            </figure>
          ))}
        </div>
      )}
    </section>
  );
}
