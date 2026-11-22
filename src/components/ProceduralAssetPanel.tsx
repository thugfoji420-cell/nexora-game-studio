import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  AssetSpec,
  FactoryRoute,
  ProceduralCatalog,
  ProceduralJobDetails,
  ProceduralKind,
} from "../types/creationFactory";
import {
  createProceduralAssetJob,
  getProceduralCatalog,
  getProceduralJobDetails,
  routeCreationRequest,
} from "../services/creationFactory";
import {
  KIND_LABELS,
  MATERIAL_LABELS,
  clampDimension,
  describeJob,
  routeHeadline,
  specFromDraft,
  specSummary,
  validateDraft,
} from "../pages/proceduralFactoryOptions";

/**
 * Free-first creation: a prompt is routed by the backend, and any asset the
 * procedural generators can build is created in Blender with real geometry.
 * Nothing here reports progress it did not receive from the job row.
 */
export function ProceduralAssetPanel() {
  const [catalog, setCatalog] = useState<ProceduralCatalog | null>(null);
  const [catalogError, setCatalogError] = useState("");
  const [prompt, setPrompt] = useState("");
  const [route, setRoute] = useState<FactoryRoute | null>(null);
  const [routing, setRouting] = useState(false);
  const [draft, setDraft] = useState<AssetSpec | null>(null);
  const [error, setError] = useState("");
  const [creating, setCreating] = useState(false);
  const [jobId, setJobId] = useState<string | null>(null);
  const [details, setDetails] = useState<ProceduralJobDetails | null>(null);
  const pollTimer = useRef<number | null>(null);

  useEffect(() => {
    let active = true;
    getProceduralCatalog()
      .then((result) => {
        if (!active) return;
        setCatalog(result);
        const first = result.generators[0];
        if (first) setDraft(first.defaultSpec);
      })
      .catch((err: unknown) => {
        if (active) setCatalogError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      active = false;
    };
  }, []);

  const stopPolling = useCallback(() => {
    if (pollTimer.current !== null) {
      window.clearTimeout(pollTimer.current);
      pollTimer.current = null;
    }
  }, []);

  useEffect(() => stopPolling, [stopPolling]);

  useEffect(() => {
    if (!jobId || !details || details.stage === "completed" || details.stage === "failed") return;
    pollTimer.current = window.setTimeout(() => {
      getProceduralJobDetails(jobId)
        .then((next) => setDetails(next))
        .catch(() => stopPolling());
    }, 1500);
    return () => {
      if (pollTimer.current !== null) window.clearTimeout(pollTimer.current);
    };
  }, [jobId, details, stopPolling]);

  const entries = useMemo(() => catalog?.generators ?? [], [catalog]);
  const validationError = draft ? validateDraft(draft) : "Choose an asset type.";
  const outcome = describeJob(details);
  const running = details?.stage !== "completed" && details?.stage !== "failed" && jobId !== null;

  const update = (patch: Partial<AssetSpec>) => {
    setDraft((current) => (current ? { ...current, ...patch } : current));
  };

  const handleKind = (kind: ProceduralKind) => {
    const entry = entries.find((candidate) => candidate.kind === kind);
    if (!entry) return;
    setDraft((current) =>
      current
        ? { ...entry.defaultSpec, segments: current.segments, damage: current.damage, lowPoly: current.lowPoly, material: current.material }
        : entry.defaultSpec,
    );
  };

  const handleRoute = async () => {
    if (!prompt.trim()) return;
    setRouting(true);
    setError("");
    try {
      const result = await routeCreationRequest(prompt.trim());
      setRoute(result);
      if (result.proceduralKind) handleKind(result.proceduralKind);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRouting(false);
    }
  };

  const handleCreate = async () => {
    if (!draft || validationError) return;
    setCreating(true);
    setError("");
    setDetails(null);
    setJobId(null);
    try {
      const created = await createProceduralAssetJob(specFromDraft(draft));
      setJobId(created.jobId);
      setDetails({
        jobId: created.jobId,
        kind: draft.kind,
        stage: "queued",
        spec: draft,
        assetId: null,
        outputGlbPath: null,
        reportPath: null,
        logPath: null,
        triangles: null,
        vertices: null,
        errorCode: null,
        errorMessage: null,
      });
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setCreating(false);
    }
  };

  return (
    <section className="procedural-factory" aria-labelledby="procedural-factory-title">
      <div className="procedural-factory__head">
        <div>
          <div className="panel-label">FREE · LOCAL · PROCEDURAL</div>
          <h3 id="procedural-factory-title">Blender asset factory</h3>
          <p>
            Real parametric geometry, built on this machine. No model download, no API key and no credits — Blender
            generates the mesh and a procedural material node graph.
          </p>
        </div>
        <span className={`procedural-factory__status ${catalog?.blenderReady ? "is-ready" : "is-blocked"}`}>
          {catalog
            ? catalog.blenderReady
              ? "Blender ready"
              : "Blender unavailable"
            : catalogError
              ? "Catalog unavailable"
              : "Checking Blender…"}
        </span>
      </div>

      {catalog?.blenderReady === false && (
        <p className="procedural-factory__notice">
          {catalog.blenderDetail} — the free procedural generators stay disabled until Blender is reachable.
        </p>
      )}
      {catalogError && <p className="procedural-factory__notice">Could not read the generator catalog: {catalogError}</p>}

      <div className="procedural-factory__route">
        <input
          className="procedural-factory__prompt"
          placeholder="Describe an asset, e.g. weathered barrel for a medieval tavern"
          value={prompt}
          onChange={(event) => setPrompt(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") void handleRoute();
          }}
        />
        <button className="btn btn--secondary btn--sm" type="button" onClick={() => void handleRoute()} disabled={routing || !prompt.trim()}>
          {routing ? "Routing…" : "Route prompt"}
        </button>
      </div>
      {route && (
        <div className="procedural-factory__decision">
          <strong>{routeHeadline(route)}</strong>
          <span>{route.reason}</span>
          {route.paidAlternative && (
            <small>
              {route.paidAlternative.label} could do this, but paid use stays off unless you allow it for a request.
            </small>
          )}
        </div>
      )}

      {draft && (
        <>
          <div className="procedural-factory__grid">
            <label>
              Asset type
              <select value={draft.kind} onChange={(event) => handleKind(event.target.value as ProceduralKind)}>
                {entries.map((entry) => (
                  <option key={entry.kind} value={entry.kind}>
                    {KIND_LABELS[entry.kind] ?? entry.label}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Material
              <select
                value={draft.material}
                onChange={(event) => update({ material: event.target.value as AssetSpec["material"] })}
              >
                {(catalog?.materials ?? []).map((material) => (
                  <option key={material} value={material}>
                    {MATERIAL_LABELS[material] ?? material}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Width (m)
              <input
                type="number"
                min={0.02}
                max={40}
                step={0.05}
                value={draft.width}
                onChange={(event) => update({ width: clampDimension(Number(event.target.value)) })}
              />
            </label>
            <label>
              Height (m)
              <input
                type="number"
                min={0.02}
                max={40}
                step={0.05}
                value={draft.height}
                onChange={(event) => update({ height: clampDimension(Number(event.target.value)) })}
              />
            </label>
            <label>
              Depth (m)
              <input
                type="number"
                min={0.02}
                max={40}
                step={0.05}
                value={draft.depth}
                onChange={(event) => update({ depth: clampDimension(Number(event.target.value)) })}
              />
            </label>
            <label>
              Segments / detail
              <input
                type="number"
                min={1}
                max={48}
                step={1}
                value={draft.segments}
                onChange={(event) => update({ segments: Math.round(Number(event.target.value)) })}
              />
            </label>
            <label>
              Wear
              <input
                type="range"
                min={0}
                max={1}
                step={0.05}
                value={draft.damage}
                onChange={(event) => update({ damage: Number(event.target.value) })}
              />
            </label>
            <label>
              Tint
              <input
                type="color"
                value={draft.materialColor || "#8a5a2b"}
                onChange={(event) => update({ materialColor: event.target.value })}
              />
            </label>
            <label className="procedural-factory__check">
              <input type="checkbox" checked={draft.lowPoly} onChange={(event) => update({ lowPoly: event.target.checked })} />
              Low-poly
            </label>
          </div>

          <p className="procedural-factory__summary">{specSummary(draft)}</p>
          {validationError && <p className="procedural-factory__notice">{validationError}</p>}

          <div className="procedural-factory__actions">
            <button
              className="btn btn--primary btn--sm"
              type="button"
              disabled={creating || running || Boolean(validationError) || catalog?.blenderReady === false}
              onClick={() => void handleCreate()}
            >
              {creating ? "Queueing…" : running ? "Generating…" : "Create with Blender (free)"}
            </button>
            <small>Runs locally. Nothing is uploaded and no paid provider is contacted.</small>
          </div>

          {error && <p className="procedural-factory__notice">{error}</p>}
          {outcome && (
            <div className={`procedural-factory__outcome is-${outcome.state}`}>
              <strong>{outcome.text}</strong>
              {details?.outputGlbPath && (
                <small>
                  Saved {details.outputGlbPath}
                  {details.assetId ? ` · asset ${details.assetId.slice(0, 8)}` : ""}
                </small>
              )}
              {details?.errorCode && <small>{details.errorCode}</small>}
            </div>
          )}
        </>
      )}
    </section>
  );
}

export default ProceduralAssetPanel;
