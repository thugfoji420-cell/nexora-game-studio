import { useCallback, useEffect, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listAssets } from "../services/assets";

type Mode = "turntable" | "orbit" | "dolly" | "flythrough" | "static";
type Preset = "preview" | "standard" | "high";

interface VideoOptions {
  blenderReady: boolean;
  blenderDetail: string;
  encoderReady: boolean;
  encoderPath: string | null;
  scriptReady: boolean;
  modes: { id: Mode; label: string }[];
  presets: [Preset, string][];
  maxDurationMs: number;
  maxFrames: number;
}

interface VideoDetails {
  jobId: string;
  sourceAssetId: string;
  mode: string;
  preset: string;
  stage: string;
  outputPath: string | null;
  frames: number | null;
  fps: number | null;
  width: number | null;
  height: number | null;
  bytes: number | null;
  durationMs: number | null;
  errorCode: string | null;
  errorMessage: string | null;
}

type Asset = Awaited<ReturnType<typeof listAssets>>[number];

const STAGE_TEXT: Record<string, string> = {
  queued: "Queued for the Blender worker",
  rendering: "Rendering frames",
  validating_output: "Validating the encoded video",
  completed: "Video ready",
  failed: "Render failed",
};

/**
 * Blender video studio. Every control maps to a real backend limit: the presets
 * are the render settings the Rust side uses, and the frame estimate is the
 * count the job will actually render. Progress is the stage the job reported.
 */
export function BlenderVideoPanel() {
  const [options, setOptions] = useState<VideoOptions | null>(null);
  // Readiness is "unknown" until the backend answers; the chip must not claim
  // Ready before that, and the check must not run twice on a re-mount.
  const [loading, setLoading] = useState(true);
  const checkedOnce = useRef(false);
  const [assets, setAssets] = useState<Asset[]>([]);
  const [sourceAssetId, setSourceAssetId] = useState("");
  const [mode, setMode] = useState<Mode>("turntable");
  const [preset, setPreset] = useState<Preset>("preview");
  const [durationMs, setDurationMs] = useState(4000);
  const [fps, setFps] = useState(12);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [creating, setCreating] = useState(false);
  const [jobId, setJobId] = useState<string | null>(null);
  const [details, setDetails] = useState<VideoDetails | null>(null);
  const timer = useRef<number | null>(null);

  useEffect(() => {
    if (checkedOnce.current) return;
    checkedOnce.current = true;
    let active = true;
    Promise.all([invoke<VideoOptions>("blender_video_options"), listAssets()])
      .then(([config, all]) => {
        if (!active) return;
        setOptions(config);
        const models = all.filter((asset) => asset.mediaKind === "model3d");
        setAssets(models);
        setSourceAssetId(models[0]?.assetId ?? "");
      })
      .catch((err: unknown) => {
        if (active) setError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    if (!jobId) return;
    if (details && (details.stage === "completed" || details.stage === "failed")) return;
    timer.current = window.setTimeout(() => {
      invoke<VideoDetails | null>("get_blender_video_details", { jobId })
        .then((next) => setDetails(next))
        .catch(() => {
          if (timer.current !== null) window.clearTimeout(timer.current);
        });
    }, 1500);
    return () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    };
  }, [jobId, details]);

  const maxDuration = options?.maxDurationMs ?? 20000;
  const maxFrames = options?.maxFrames ?? 300;
  const frameCount = Math.max(0, Math.round((durationMs / 1000) * fps));
  const running = jobId !== null && details?.stage !== "completed" && details?.stage !== "failed";
  const ready = Boolean(options?.blenderReady && options?.encoderReady && options?.scriptReady && assets.length > 0);
  const blockedReason = !options
    ? "Reading the render capabilities…"
    : !options.blenderReady
      ? options.blenderDetail
      : !options.scriptReady
        ? "The bundled video script was not found beside the application."
        : !options.encoderReady
          ? "ffmpeg is required to encode the rendered frames and was not found on PATH."
          : assets.length === 0
            ? "This project has no 3D model to animate yet."
            : "";

  const submit = useCallback(async () => {
    if (!ready || frameCount > maxFrames) return;
    setCreating(true);
    setError("");
    setNotice("");
    setJobId(null);
    setDetails(null);
    try {
      const job = await invoke<{ jobId: string }>("create_video_render_job", {
        spec: {
          schemaVersion: 1,
          sourceAssetId,
          mode,
          preset,
          durationMs: Math.round(durationMs),
          fps: Math.round(fps),
        },
      });
      setJobId(job.jobId);
      setDetails({
        jobId: job.jobId,
        sourceAssetId,
        mode,
        preset,
        stage: "queued",
        outputPath: null,
        frames: null,
        fps: null,
        width: null,
        height: null,
        bytes: null,
        durationMs: null,
        errorCode: null,
        errorMessage: null,
      });
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setCreating(false);
    }
  }, [ready, frameCount, maxFrames, sourceAssetId, mode, preset, durationMs, fps]);

  const [opening, setOpening] = useState(false);

  // Reveals the finished file through the app's own shell plugin; the backend
  // refuses anything outside the open project.
  const openOutput = async (path: string) => {
    setOpening(true);
    setError("");
    setNotice("");
    try {
      await invoke("reveal_output_file", { path });
    } catch (err: unknown) {
      setError(`Could not open the output: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setOpening(false);
    }
  };

  return (
    <section className="blender-video" aria-labelledby="blender-video-title">
      <div className="blender-video__head">
        <div>
          <div className="panel-label">FREE · LOCAL · BLENDER</div>
          <h3 id="blender-video-title">Blender video studio</h3>
          <p>
            Animates an existing model with real camera or pivot keyframes, renders the frames in Blender and encodes
            a playable MP4. No video model, no download and no paid provider.
          </p>
        </div>
        <span className={`blender-video__status ${loading ? "" : ready ? "is-ready" : "is-blocked"}`}>
          {loading ? "Checking…" : ready ? "Ready" : "Blocked"}
        </span>
      </div>

      {blockedReason && ready === false && <p className="blender-video__notice">{blockedReason}</p>}

      <div className="blender-video__grid">
        <label>
          Source model
          <select value={sourceAssetId} onChange={(event) => setSourceAssetId(event.target.value)} disabled={running}>
            {assets.length === 0 && <option value="">No 3D assets</option>}
            {assets.map((asset) => (
              <option key={asset.assetId} value={asset.assetId}>
                {asset.originalFilename} · {asset.status}
              </option>
            ))}
          </select>
        </label>
        <label>
          Animation
          <select value={mode} onChange={(event) => setMode(event.target.value as Mode)} disabled={running}>
            {(options?.modes ?? []).map((entry) => (
              <option key={entry.id} value={entry.id}>
                {entry.label}
              </option>
            ))}
          </select>
        </label>
        <label>
          Quality
          <select value={preset} onChange={(event) => setPreset(event.target.value as Preset)} disabled={running}>
            {(options?.presets ?? []).map(([id, label]) => (
              <option key={id} value={id}>
                {label}
              </option>
            ))}
          </select>
        </label>
        <label>
          Duration {(durationMs / 1000).toFixed(1)} s
          <input
            type="range"
            min={500}
            max={maxDuration}
            step={500}
            value={durationMs}
            onChange={(event) => setDurationMs(Number(event.target.value))}
            disabled={running}
          />
        </label>
        <label>
          FPS
          <input
            type="number"
            min={6}
            max={30}
            step={1}
            value={fps}
            onChange={(event) => setFps(Math.min(30, Math.max(6, Math.round(Number(event.target.value)))))}
            disabled={running}
          />
        </label>
      </div>

      <p className="blender-video__summary">
        {frameCount} frames · {preset === "preview" ? "320×180" : preset === "standard" ? "640×360" : "1280×720"} ·{" "}
        {Math.round(durationMs)} ms · {Math.round(fps)} fps
        {frameCount > maxFrames ? ` — above the ${maxFrames}-frame safety cap` : ""}
      </p>

      <div className="blender-video__actions">
        <button
          className="btn btn--primary btn--sm"
          type="button"
          onClick={() => void submit()}
          disabled={creating || running || !ready || frameCount > maxFrames || frameCount < 2}
        >
          {creating ? "Queueing…" : running ? "Rendering…" : "Render video"}
        </button>
        <small>Runs on the existing single Blender worker. Nothing is uploaded.</small>
      </div>

      {error && <p className="blender-video__notice">{error}</p>}
      {details && (
        <div className={`blender-video__outcome is-${details.stage}`}>
          <strong>{STAGE_TEXT[details.stage] ?? details.stage}</strong>
          {details.stage === "completed" && details.outputPath && (
            <>
              <video className="blender-video__player" controls src={convertFileSrc(details.outputPath)} />
              <small>
                {details.width}×{details.height} · {details.fps} fps · {details.frames} frames ·{" "}
                {details.bytes ? `${(details.bytes / 1024).toFixed(1)} KB` : ""}
              </small>
              <small>{details.outputPath}</small>
              <button
                className="btn btn--ghost btn--sm"
                type="button"
                onClick={() => void openOutput(details.outputPath!)}
                disabled={opening}
              >
                {opening ? "Opening…" : "Show output file"}
              </button>
            </>
          )}
          {details.stage === "failed" && <small>{details.errorCode}: {details.errorMessage}</small>}
        </div>
      )}
      {notice && <p className="blender-video__notice">{notice}</p>}
    </section>
  );
}

export default BlenderVideoPanel;
