import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listAssets } from "../services/assets";
import { MATERIAL_LABELS } from "../pages/proceduralFactoryOptions";

type Preset = keyof typeof MATERIAL_LABELS;

interface MaterialSettings {
  preset: Preset;
  baseColor: string;
  roughness: number | null;
  metallic: number | null;
  noiseScale: number | null;
  bumpStrength: number | null;
  wear: number;
  variation: number;
}

interface RematerializeSpec {
  schemaVersion: 1;
  sourceAssetId: string;
  material: MaterialSettings;
}

interface GeometryStats {
  meshes: number;
  vertices: number;
  triangles: number;
  dimensions: { width: number; height: number; depth: number };
}

interface RematerializeDetails {
  jobId: string;
  sourceAssetId: string;
  preset: string;
  stage: string;
  material: MaterialSettings | null;
  assetId: string | null;
  outputGlbPath: string | null;
  geometryBefore: GeometryStats | null;
  geometryAfter: GeometryStats | null;
  errorCode: string | null;
  errorMessage: string | null;
}

type Asset = Awaited<ReturnType<typeof listAssets>>[number];

const PRESETS: Preset[] = [
  "wood",
  "weathered_wood",
  "stone",
  "brick",
  "concrete",
  "metal",
  "rusted_metal",
  "plastic",
  "fabric",
  "dirt",
  "sand",
  "snow",
  "painted",
];

const stageText: Record<string, string> = {
  queued: "Queued for Blender",
  applying_material: "Blender is applying the material",
  validating_output: "Checking that the geometry did not move",
  completed: "New materialized asset ready",
  failed: "Material pass failed",
};

/**
 * Applies a free procedural recipe to an existing model.
 *
 * The source asset is only read; the pass writes a new asset and the backend
 * refuses to register it if any mesh statistic changed. The panel shows the
 * before/after geometry it actually received.
 */
export function RematerializePanel() {
  const [assets, setAssets] = useState<Asset[]>([]);
  const [assetError, setAssetError] = useState("");
  const [sourceAssetId, setSourceAssetId] = useState("");
  const [material, setMaterial] = useState<MaterialSettings>({
    preset: "wood",
    baseColor: "",
    roughness: null,
    metallic: null,
    noiseScale: null,
    bumpStrength: null,
    wear: 0,
    variation: 0,
  });
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState("");
  const [jobId, setJobId] = useState<string | null>(null);
  const [details, setDetails] = useState<RematerializeDetails | null>(null);
  const timer = useRef<number | null>(null);

  const loadAssets = useCallback(async () => {
    try {
      const all = await listAssets();
      const models = all.filter((asset) => asset.mediaKind === "model3d");
      setAssets(models);
      setSourceAssetId((current) => current || models[0]?.assetId || "");
      setAssetError("");
    } catch (err: unknown) {
      setAssetError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void loadAssets();
  }, [loadAssets]);

  useEffect(() => {
    if (!jobId || !details || details.stage === "completed" || details.stage === "failed") return;
    timer.current = window.setTimeout(() => {
      invoke<RematerializeDetails | null>("get_rematerialize_job_details", { jobId })
        .then((next) => setDetails(next))
        .catch(() => {
          if (timer.current !== null) window.clearTimeout(timer.current);
        });
    }, 1500);
    return () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    };
  }, [jobId, details]);

  const running = jobId !== null && details?.stage !== "completed" && details?.stage !== "failed";
  const selected = assets.find((asset) => asset.assetId === sourceAssetId);
  const sourceLabel = selected?.originalFilename ?? "Choose a model";

  const apply = async () => {
    if (!sourceAssetId || running) return;
    setCreating(true);
    setError("");
    setDetails(null);
    setJobId(null);
    const spec: RematerializeSpec = {
      schemaVersion: 1,
      sourceAssetId,
      material: { ...material, baseColor: material.baseColor.trim() },
    };
    try {
      const job = await invoke<{ jobId: string }>("create_rematerialize_job", { spec });
      setJobId(job.jobId);
      setDetails({
        jobId: job.jobId,
        sourceAssetId,
        preset: material.preset,
        stage: "queued",
        material,
        assetId: null,
        outputGlbPath: null,
        geometryBefore: null,
        geometryAfter: null,
        errorCode: null,
        errorMessage: null,
      });
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setCreating(false);
    }
  };

  const patch = (values: Partial<MaterialSettings>) => setMaterial((current) => ({ ...current, ...values }));
  const numberOrNull = (value: string) => (value.trim() === "" ? null : Number(value));

  return (
    <section className="rematerialize" aria-labelledby="rematerialize-title">
      <div className="rematerialize__head">
        <div>
          <div className="panel-label">FREE · PROCEDURAL MATERIALS</div>
          <h3 id="rematerialize-title">Re-materialize an existing model</h3>
          <p>
            Pick a model, choose a recipe and Blender writes a new asset with a procedural material. The
            original file is never modified, and the pass is refused if any vertex, triangle or dimension
            changes.
          </p>
        </div>
      </div>

      {assetError && <p className="rematerialize__notice">Could not read the asset library: {assetError}</p>}

      <div className="rematerialize__grid">
        <label>
          Source model
          <select value={sourceAssetId} onChange={(event) => setSourceAssetId(event.target.value)} disabled={running}>
            {assets.length === 0 && <option value="">No 3D assets in this project</option>}
            {assets.map((asset) => (
              <option key={asset.assetId} value={asset.assetId}>
                {asset.originalFilename} · {asset.status}
              </option>
            ))}
          </select>
        </label>
        <label>
          Recipe
          <select value={material.preset} onChange={(event) => patch({ preset: event.target.value as Preset })} disabled={running}>
            {PRESETS.map((preset) => (
              <option key={preset} value={preset}>
                {MATERIAL_LABELS[preset]}
              </option>
            ))}
          </select>
        </label>
        <label>
          Base colour
          <span className="rematerialize__colour">
            <input type="color" value={material.baseColor || "#8a5a2b"} onChange={(event) => patch({ baseColor: event.target.value })} />
            <button type="button" className="btn btn--ghost btn--sm" onClick={() => patch({ baseColor: "" })} disabled={!material.baseColor}>
              Recipe default
            </button>
          </span>
        </label>
        <label>
          Roughness override
          <input
            type="number"
            min={0}
            max={1}
            step={0.05}
            placeholder="recipe"
            value={material.roughness ?? ""}
            onChange={(event) => patch({ roughness: numberOrNull(event.target.value) })}
          />
        </label>
        <label>
          Metallic override
          <input
            type="number"
            min={0}
            max={1}
            step={0.05}
            placeholder="recipe"
            value={material.metallic ?? ""}
            onChange={(event) => patch({ metallic: numberOrNull(event.target.value) })}
          />
        </label>
        <label>
          Noise scale
          <input
            type="number"
            min={0.1}
            max={200}
            step={0.5}
            placeholder="recipe"
            value={material.noiseScale ?? ""}
            onChange={(event) => patch({ noiseScale: numberOrNull(event.target.value) })}
          />
        </label>
        <label>
          Bump strength
          <input
            type="number"
            min={0}
            max={1}
            step={0.05}
            placeholder="recipe"
            value={material.bumpStrength ?? ""}
            onChange={(event) => patch({ bumpStrength: numberOrNull(event.target.value) })}
          />
        </label>
        <label>
          Wear {Math.round(material.wear * 100)}%
          <input type="range" min={0} max={1} step={0.05} value={material.wear} onChange={(event) => patch({ wear: Number(event.target.value) })} />
        </label>
        <label>
          Variation
          <input type="number" min={0} max={99} step={1} value={material.variation} onChange={(event) => patch({ variation: Math.max(0, Math.round(Number(event.target.value))) })} />
        </label>
      </div>

      <p className="rematerialize__summary">
        {sourceLabel} · {MATERIAL_LABELS[material.preset]}
        {material.baseColor ? ` · ${material.baseColor}` : " · recipe colour"}
      </p>

      <div className="rematerialize__actions">
        <button
          className="btn btn--primary btn--sm"
          type="button"
          onClick={() => void apply()}
          disabled={creating || running || !sourceAssetId}
        >
          {creating ? "Queueing…" : running ? "Applying…" : "Apply material to a copy"}
        </button>
        <small>Runs locally in Blender. No provider, key or credits are used.</small>
      </div>

      {error && <p className="rematerialize__notice">{error}</p>}
      {details && (
        <div className={`rematerialize__outcome is-${details.stage}`}>
          <strong>{stageText[details.stage] ?? details.stage}</strong>
          {details.geometryBefore && details.geometryAfter && (
            <small>
              Geometry {details.geometryAfter.meshes} mesh · {details.geometryAfter.vertices} vertices ·{" "}
              {details.geometryAfter.triangles} triangles · {(details.geometryAfter.dimensions.width).toFixed(2)} ×{" "}
              {(details.geometryAfter.dimensions.height).toFixed(2)} × {(details.geometryAfter.dimensions.depth).toFixed(2)} m
              {" "}(source {details.geometryBefore.vertices} vertices, {details.geometryBefore.triangles} triangles)
            </small>
          )}
          {details.outputGlbPath && <small>Saved {details.outputGlbPath}</small>}
          {details.errorCode && <small>{details.errorCode}: {details.errorMessage}</small>}
        </div>
      )}
    </section>
  );
}

export default RematerializePanel;
