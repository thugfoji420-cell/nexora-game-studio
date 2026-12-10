import { useCallback, useEffect, useMemo, useState } from "react";
import { Model3dViewer } from "../components/Model3dViewer";
import { RematerializePanel } from "../components/RematerializePanel";
import { listAssets } from "../services/assets";
import { describeAssetReview } from "../services/assetReview";
import {
  approveTexturedAsset,
  createMaterialTextureJob,
  getMaterialTextureCapabilities,
  getMaterialTextureResult,
  inspectMaterialSource,
  listMaterialTextureJobs,
  recoverMaterialTextureJob,
  rejectTexturedAsset,
} from "../services/materialTexture";
import type { AssetInfo } from "../types/core";
import type {
  MaterialCapabilityReport,
  MaterialMapType,
  MaterialQuality,
  MaterialSourceInspection,
  MaterialStyle,
  MaterialTextureJobSummary,
  MaterialTextureResult,
} from "../types/materialTexture";
import {
  MATERIAL_MODES,
  MATERIAL_QUALITIES,
  MATERIAL_STYLES,
  describeMaterialStage,
  generateReadiness,
  isTerminalJobStatus,
  materialMapOptions,
  resolutionNote,
  type MaterialMode,
} from "./materialStudioOptions";

const formatBytes = (bytes: number): string =>
  bytes > 1024 * 1024 ? `${(bytes / (1024 * 1024)).toFixed(2)} MB` : `${Math.round(bytes / 1024)} KB`;

/**
 * The approval state a materials card may show.
 *
 * `invalid_consent` and `legacy_requires_reapproval` are machine tokens, not
 * English: the card shows what the state means, and the caller's fallback when
 * nothing is known — never the backend's raw value.
 */
export function AssetApprovalLabel({
  asset,
  fallback = "",
}: {
  asset: AssetInfo;
  fallback?: string;
}) {
  return <>{describeAssetReview(asset).label || fallback}</>;
}

export function MaterialStudioPage() {
  const [assets, setAssets] = useState<AssetInfo[]>([]);
  const [sourceId, setSourceId] = useState<string | null>(null);
  const [textureId, setTextureId] = useState<string | null>(null);
  const [mode, setMode] = useState<MaterialMode>("texture_apply");
  const [inspection, setInspection] = useState<MaterialSourceInspection | null>(null);
  const [capabilities, setCapabilities] = useState<MaterialCapabilityReport | null>(null);
  const [prompt, setPrompt] = useState("");
  const [style, setStyle] = useState<MaterialStyle>("realistic");
  const [quality, setQuality] = useState<MaterialQuality>("standard");
  const [resolution, setResolution] = useState(1024);
  const [maps, setMaps] = useState<MaterialMapType[]>(["base_color"]);
  const [jobId, setJobId] = useState<string | null>(null);
  const [result, setResult] = useState<MaterialTextureResult | null>(null);
  const [history, setHistory] = useState<MaterialTextureJobSummary[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [comparison, setComparison] = useState<"result" | "source">("result");
  // A paid generation is never started by a single click in AI mode.
  const [confirmNewPaidTask, setConfirmNewPaidTask] = useState(false);

  const models = useMemo(() => assets.filter(asset => asset.mediaKind === "model3d" && asset.managedMasterExists), [assets]);
  const images = useMemo(() => assets.filter(asset => asset.mediaKind === "image" && asset.managedMasterExists), [assets]);

  const refreshAssets = useCallback(async () => {
    try {
      const [nextAssets, nextHistory] = await Promise.all([listAssets(), listMaterialTextureJobs()]);
      setAssets(nextAssets);
      setHistory(nextHistory);
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    }
  }, []);

  useEffect(() => { void refreshAssets(); }, [refreshAssets]);

  useEffect(() => {
    getMaterialTextureCapabilities(resolution)
      .then(setCapabilities)
      .catch(() => setCapabilities(null));
  }, [resolution]);

  useEffect(() => {
    if (!sourceId) { setInspection(null); return; }
    let active = true;
    inspectMaterialSource(sourceId)
      .then(next => { if (active) setInspection(next); })
      .catch(caught => { if (active) setError(caught instanceof Error ? caught.message : String(caught)); });
    return () => { active = false; };
  }, [sourceId]);

  useEffect(() => {
    if (!jobId) return;
    let active = true;
    const poll = async () => {
      try {
        const next = await getMaterialTextureResult(jobId);
        if (!active) return;
        setResult(next);
        if (isTerminalJobStatus(next.status)) {
          setBusy(false);
          // A finished job should show the textured result, not the source the
          // user was looking at while configuring it.
          if (next.status === "completed" && next.outputAssetId) setComparison("result");
          void listMaterialTextureJobs().then(setHistory).catch(() => undefined);
          void listAssets().then(setAssets).catch(() => undefined);
          if (next.status === "failed") setError(next.errorMessage || "The material job failed.");
          return;
        }
      } catch (caught) {
        if (active) setError(caught instanceof Error ? caught.message : String(caught));
      }
      if (active) window.setTimeout(poll, 1200);
    };
    void poll();
    return () => { active = false; };
  }, [jobId]);

  const provider = capabilities?.textureProvider ?? null;
  // Only the UV-aware texture provider can paint an existing mesh. An image
  // model selected for a flat texture image is never offered as AI texturing.
  const aiAvailable = Boolean(
    capabilities &&
      capabilities.decision.selectedProviderId &&
      capabilities.decision.selectedProviderId === provider?.providerId,
  );
  const mapOptions = useMemo(
    () =>
      materialMapOptions({
        mode,
        aiAvailable,
        aiMaps: capabilities?.aiMaps ?? [],
      }),
    [mode, aiAvailable, capabilities?.aiMaps],
  );

  // Switching modes can retire a map (AO/height are not provider output), so the
  // selection is narrowed to what the current mode can actually produce.
  useEffect(() => {
    setMaps(current => {
      const allowed = mapOptions.filter(option => option.available).map(option => option.id);
      const kept = current.filter(id => allowed.includes(id));
      return kept.length > 0 ? kept : (["base_color"] as MaterialMapType[]);
    });
  }, [mapOptions]);

  const readiness = generateReadiness({
    mode,
    sourceAssetId: sourceId,
    textureAssetId: textureId,
    prompt,
    uv: inspection?.uv ?? null,
    providerAvailable: aiAvailable,
    providerConfigured: provider?.credentialConfigured ?? false,
    providerId: provider?.providerId ?? null,
    credentialEnv: provider?.credentialEnv ?? null,
  });

  const startJob = async () => {
    if (!sourceId || readiness.blocked) return;
    setConfirmNewPaidTask(false);
    setBusy(true);
    setError(null);
    setNotice(null);
    setResult(null);
    try {
      const created = await createMaterialTextureJob({
        request: {
          schemaVersion: 1,
          sourceAssetId: sourceId,
          textureAssetId: mode === "texture_apply" ? textureId : null,
          prompt,
          style,
          resolution,
          quality,
          maps,
        },
      });
      setJobId(created.job.jobId);
      setNotice(`Queued material job ${created.job.jobId.slice(0, 8)}…`);
    } catch (caught) {
      setBusy(false);
      setError(caught instanceof Error ? caught.message : String(caught));
    }
  };

  // Reattach to the Meshy task this job already created. Free: it reads the
  // task instead of submitting another one.
  const recoverJob = async () => {
    if (!result) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await recoverMaterialTextureJob(result.jobId);
      setResult(next);
      if (next.recoveryState === "recovered") {
        setComparison("result");
        setNotice("Recovered the existing Meshy task. No new task was created and no credits were spent.");
        void listAssets().then(setAssets).catch(() => undefined);
        void listMaterialTextureJobs().then(setHistory).catch(() => undefined);
      } else if (next.recoveryState === "remote_running") {
        setNotice("Meshy is still generating this task. Nothing was resubmitted; recover again once it finishes.");
      } else if (next.errorMessage) {
        setError(next.errorMessage);
      }
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    } finally {
      setBusy(false);
    }
  };

  const review = async (decision: "approve" | "reject") => {
    if (!result?.outputAssetId) return;
    setBusy(true);
    setError(null);
    try {
      if (decision === "approve") {
        await approveTexturedAsset(result.outputAssetId, result.jobId);
        setNotice("Textured asset approved. The source model and its approval state are unchanged.");
      } else {
        await rejectTexturedAsset(result.outputAssetId, result.jobId, "Rejected from the material workspace");
        setNotice("Textured output rejected. The source model is untouched.");
      }
      const refreshed = await getMaterialTextureResult(result.jobId);
      setResult(refreshed);
      setAssets(await listAssets());
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    } finally {
      setBusy(false);
    }
  };

  const textureAsset = images.find(asset => asset.assetId === textureId) ?? null;
  const previewAssetId = comparison === "result" ? result?.outputAssetId ?? null : sourceId;

  return (
    <div className="material-studio">
      <header className="material-studio__intro">
        <div>
          <div className="panel-label">MATERIAL &amp; TEXTURE</div>
          <h2>Texture any model without touching the original</h2>
          <p>
            Pick a 3D asset and a texture image. NEXORA inspects the mesh&apos;s UV layout, applies the
            texture as a glTF PBR material in Blender, and registers the result as a new reviewable asset.
            The source model keeps its file, geometry, approvals and LODs.
          </p>
        </div>
        <button className="btn btn--ghost btn--sm" type="button" onClick={() => void refreshAssets()}>
          Refresh library
        </button>
      </header>

      {/* Free procedural re-materialization of an existing model */}
      <RematerializePanel />

      {error && <div className="error-banner" role="alert">{error}</div>}
      {notice && <div className="status-banner" role="status">{notice}</div>}

      <div className="material-studio__grid">
        <section className="studio-panel studio-form-panel">
          <div className="studio-panel-header">
            <div>
              <div className="panel-label">STEP 1 · SOURCE</div>
              <h3>Select a 3D asset</h3>
            </div>
          </div>
          {models.length === 0 ? (
            <div className="empty-state empty-state--inline">
              <p>No 3D assets with a managed file in this project yet.</p>
            </div>
          ) : (
            <ul className="material-studio__list" role="listbox" aria-label="3D assets">
              {models.map(asset => (
                <li key={asset.assetId}>
                  <button
                    type="button"
                    className={`material-studio__option ${sourceId === asset.assetId ? "material-studio__option--active" : ""}`}
                    aria-pressed={sourceId === asset.assetId}
                    onClick={() => { setSourceId(asset.assetId); setComparison("source"); }}
                  >
                    <strong>{asset.originalFilename}</strong>
                    <code>{asset.assetId}</code>
                    <span>
                      {formatBytes(asset.fileSize)} · {asset.processingStatus || "no processing state"}
                      {asset.approvalStatus ? <> · <AssetApprovalLabel asset={asset} /></> : null}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}

          {inspection && (
            <div className="material-studio__inspection">
              <h4>UV &amp; material inspection</h4>
              <dl>
                <div><dt>Meshes</dt><dd>{inspection.uv.meshCount}</dd></div>
                <div><dt>Primitives</dt><dd>{inspection.uv.primitiveCount}</dd></div>
                <div><dt>With UVs</dt><dd>{inspection.uv.primitivesWithUv}</dd></div>
                <div><dt>Missing UVs</dt><dd>{inspection.uv.primitivesWithoutUv}</dd></div>
                <div><dt>Existing materials</dt><dd>{inspection.uv.existingMaterials}</dd></div>
                <div><dt>Existing textures</dt><dd>{inspection.uv.existingTextures}</dd></div>
              </dl>
              <p className="material-studio__honest">
                {inspection.uv.hasUsableUvs
                  ? "Authored UVs are usable — the pass keeps them exactly as they are."
                  : "This mesh has no usable UV set; Blender will unwrap it with Smart UV Project and the method is recorded on the job."}
                {!inspection.uv.uvOverlapChecked && " UV overlap is not evaluated."}
              </p>
              {inspection.uv.notes.map(note => (
                <p key={note} className="material-studio__note">{note}</p>
              ))}
            </div>
          )}

          <div className="studio-panel-header" style={{ marginTop: 18 }}>
            <div>
              <div className="panel-label">STEP 2 · TEXTURE</div>
              <h3>{mode === "texture_apply" ? "Choose a texture image" : "AI texture generation"}</h3>
            </div>
          </div>
          <div className="material-studio__toggle" role="group" aria-label="Texture source">
            {MATERIAL_MODES.map(option => (
              <button
                key={option.id}
                type="button"
                title={option.hint}
                className={`btn btn--ghost btn--sm ${mode === option.id ? "btn--active" : ""}`}
                aria-pressed={mode === option.id}
                onClick={() => setMode(option.id)}
              >
                {option.label}
              </button>
            ))}
          </div>
          {mode === "ai_generate" ? (
            <div className="material-studio__capabilities">
              {provider ? (
                <>
                  <h4>{provider.displayName} · AI texture provider</h4>
                  <p>
                    <span
                      className={`status-badge status-badge--${provider.credentialConfigured ? "good" : "muted"}`}
                    >
                      {provider.credentialConfigured ? "Credential configured" : "Requires configuration"}
                    </span>{" "}
                    {provider.statusLabel}
                  </p>
                  <dl>
                    <div><dt>Model</dt><dd>{provider.model}</dd></div>
                    <div><dt>Credential</dt><dd><code>{provider.credentialEnv}</code></dd></div>
                    <div><dt>Provider texture</dt><dd>{provider.taskTextureResolution}px</dd></div>
                    <div><dt>Maps</dt><dd>{provider.supportedMaps.join(", ")}</dd></div>
                    <div><dt>Not produced</dt><dd>{provider.unsupportedMaps.join(", ")}</dd></div>
                    <div><dt>Cost</dt><dd>{provider.creditsPerRetexture} credits per retexture</dd></div>
                  </dl>
                  <p className="material-studio__honest">{provider.note}</p>
                  {!provider.credentialConfigured && (
                    <p className="material-studio__note">
                      Set <code>{provider.credentialEnv}</code> to a Meshy API key and reopen this workspace. The
                      key is read from the environment when a job runs and is never written into the project,
                      a job payload or a log.
                    </p>
                  )}
                  <p className="material-studio__note">
                    The provider runs on Meshy&apos;s servers, so AI texturing starts no local GPU work.
                  </p>
                </>
              ) : (
                <p className="material-studio__honest">
                  Provider status is unavailable until the capability report loads.
                </p>
              )}
            </div>
          ) : images.length === 0 ? (
            <div className="empty-state empty-state--inline">
              <p>No image assets yet. Generate one in Image Generation, approve it if required, then come back.</p>
              <button className="btn btn--secondary btn--sm" type="button" onClick={() => { window.location.hash = "image-generator"; }}>
                Open Image Generation
              </button>
            </div>
          ) : (
            <ul className="material-studio__list" role="listbox" aria-label="Texture images">
              {images.map(asset => (
                <li key={asset.assetId}>
                  <button
                    type="button"
                    className={`material-studio__option ${textureId === asset.assetId ? "material-studio__option--active" : ""}`}
                    aria-pressed={textureId === asset.assetId}
                    onClick={() => setTextureId(asset.assetId)}
                  >
                    <strong>{asset.originalFilename}</strong>
                    <code>{asset.assetId}</code>
                    <span>
                      {formatBytes(asset.fileSize)} · <AssetApprovalLabel asset={asset} fallback="unreviewed" />
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}

          {capabilities && (
            <div className="material-studio__capabilities">
              <h4>Smart Brain texture providers</h4>
              <ul>
                {capabilities.options.map(option => (
                  <li key={option.capability}>
                    <span className={`status-badge status-badge--${option.available ? "good" : "muted"}`}>
                      {option.available ? "Available" : "Missing"}
                    </span>
                    <strong>{option.capability}</strong>
                    <small>{option.uvAware ? "UV-aware texture model" : "image model (not UV-aware)"}</small>
                    <span>{option.providerId || option.note}</span>
                  </li>
                ))}
              </ul>
              <p className="material-studio__honest">
                {capabilities.decision.blockedReason
                  ? `Prompt-to-texture is unavailable: ${capabilities.decision.blockedReason}`
                  : `Smart Brain selected ${capabilities.decision.selectedProviderId} (${capabilities.decision.selectedKind}).`}
              </p>
              <p className="material-studio__honest">{capabilities.meshFfiNote}</p>
            </div>
          )}
        </section>

        <section className="studio-panel studio-form-panel">
          <div className="studio-panel-header">
            <div>
              <div className="panel-label">STEP 3 · CONFIGURE</div>
              <h3>Material direction</h3>
            </div>
          </div>

          <label>
            Material prompt
            <textarea
              rows={3}
              value={prompt}
              placeholder="Weathered oak wood, dark brown, realistic grain, subtle scratches."
              onChange={event => setPrompt(event.target.value)}
            />
          </label>

          <label>
            Style
            <select value={style} onChange={event => setStyle(event.target.value as MaterialStyle)}>
              {MATERIAL_STYLES.map(option => (
                <option key={option.id} value={option.id}>{option.label} — {option.hint}</option>
              ))}
            </select>
          </label>

          <div className="material-studio__row">
            <label>
              Resolution
              <select value={resolution} onChange={event => setResolution(Number(event.target.value))}>
                {(capabilities?.supportedResolutions ?? [512, 1024, 2048]).map(value => (
                  <option key={value} value={value}>{value}px</option>
                ))}
              </select>
            </label>
            <label>
              Quality
              <select value={quality} onChange={event => setQuality(event.target.value as MaterialQuality)}>
                {MATERIAL_QUALITIES.map(option => (
                  <option key={option.id} value={option.id}>{option.label}</option>
                ))}
              </select>
            </label>
          </div>

          <fieldset className="material-studio__maps">
            <legend>Map types</legend>
            {mapOptions.map(map => (
              <label key={map.id} className={`material-studio__map ${map.available ? "" : "material-studio__map--off"}`}>
                <input
                  type="checkbox"
                  disabled={!map.available}
                  checked={maps.includes(map.id)}
                  onChange={event => {
                    if (!map.available) return;
                    setMaps(current => event.target.checked
                      ? [...current, map.id]
                      : current.filter(entry => entry !== map.id));
                  }}
                />
                <span>{map.label}</span>
                <small>{map.note}</small>
              </label>
            ))}
          </fieldset>

          {resolutionNote({
            mode,
            resolution,
            providerResolution: provider?.taskTextureResolution ?? null,
          }) && (
            <p className="material-studio__honest">
              {resolutionNote({
                mode,
                resolution,
                providerResolution: provider?.taskTextureResolution ?? null,
              })}
            </p>
          )}

          <button
            className="btn btn--primary"
            type="button"
            disabled={busy || readiness.blocked}
            onClick={() => void startJob()}
          >
            {busy
              ? "Working…"
              : mode === "ai_generate"
                ? "Generate AI texture"
                : "Apply material"}
          </button>
          {readiness.reason && <p className="material-studio__honest">{readiness.reason}</p>}

          {result && (
            <div className="material-studio__job">
              <h4>STEP 4 · JOB</h4>
              <p><strong>{result.status}</strong> — {describeMaterialStage(result.processingStage)}</p>
              <code>{result.jobId}</code>
              {result.errorCode && (
                <div className="error-banner" role="alert">{result.errorCode}: {result.errorMessage}</div>
              )}
              <p className="material-studio__honest">
                UV method: {result.uvMethod || "pending"} · maps applied: {result.appliedMaps.join(", ") || "none"}
              </p>
              {result.providerId && (
                <p className="material-studio__honest">
                  Provider {result.providerId} · model {result.providerModel ?? "unknown"}
                  {result.providerTaskId ? ` · task ${result.providerTaskId}` : ""}
                  {result.consumedCredits !== null ? ` · ${result.consumedCredits} credits` : ""}
                </p>
              )}
              {result.providerResolution && result.deliveredResolution && (
                <p className="material-studio__honest">
                  Provider texture {result.providerResolution}px · delivered {result.deliveredResolution}px
                  {result.providerResolution !== result.deliveredResolution ? " (resampled)" : ""}
                </p>
              )}
              {result.generatedMaps.length > 0 && (
                <p className="material-studio__honest">
                  Generated by the provider: {result.generatedMaps.join(", ")}
                </p>
              )}
              {result.geometryCheck && (
                <p className="material-studio__honest">
                  Geometry {result.geometryCheck.sourceTriangles === result.geometryCheck.outputTriangles ? "preserved" : "changed"}:{" "}
                  {result.geometryCheck.detail}. {result.geometryCheck.sourceVertices}→{result.geometryCheck.outputVertices} vertices,{" "}
                  {result.geometryCheck.sourceTriangles}→{result.geometryCheck.outputTriangles} triangles
                  {result.geometryCheck.positionsCompared ? " (vertex positions compared)" : " (positions not comparable)"}.
                </p>
              )}
              {result.missingMaps.length > 0 && (
                <p className="material-studio__honest">
                  Not generated: {result.missingMaps.join(", ")} — these maps were not fabricated.
                </p>
              )}
              {(result.submissionState || result.remoteState || result.cancelState) && (
                <p className="material-studio__honest">
                  Paid task: submission {result.submissionState ?? "not attempted"}
                  {result.remoteState ? ` · remote ${result.remoteState}` : ""}
                  {result.cancelState ? ` · cancellation ${result.cancelState}` : ""}
                </p>
              )}
              {result.submissionState === "unknown" && (
                <p className="material-studio__honest">
                  Meshy may have received this request even though no task id came back. NEXORA will not send
                  it again: check the Meshy retexture tasks, then generate a new one only if none exists.
                </p>
              )}
              {result.cancelState === "refused" && (
                <p className="material-studio__honest">
                  The local job stopped, but Meshy was already generating and did not cancel: that task may
                  still finish.
                </p>
              )}
              {result.providerTaskId && !result.outputAssetId && (
                <div className="material-studio__actions">
                  <button className="btn btn--secondary" type="button" disabled={busy} onClick={() => void recoverJob()}>
                    Recover existing Meshy task
                  </button>
                </div>
              )}
              {result.providerTaskId && !result.outputAssetId && (
                <p className="material-studio__honest">
                  Recovery re-reads task {result.providerTaskId}; it does not create a new task or spend credits.
                </p>
              )}
            </div>
          )}
        </section>
      </div>

      {result?.outputAssetId && (
        <section className="studio-panel material-studio__preview">
          <div className="studio-panel-header">
            <div>
              <div className="panel-label">STEPS 5–7 · PREVIEW, REVIEW, SAVE</div>
              <h3>Textured output</h3>
            </div>
            <div className="material-studio__toggle">
              <button
                className={`btn btn--ghost btn--sm ${comparison === "source" ? "btn--active" : ""}`}
                type="button"
                onClick={() => setComparison("source")}
              >
                Source model
              </button>
              <button
                className={`btn btn--ghost btn--sm ${comparison === "result" ? "btn--active" : ""}`}
                type="button"
                onClick={() => setComparison("result")}
              >
                Textured result
              </button>
            </div>
          </div>
          <div className="material-studio__viewer">
            {previewAssetId ? (
              <Model3dViewer assetId={previewAssetId} />
            ) : (
              <p className="material-studio__honest">Select a model to preview.</p>
            )}
          </div>
          <div className="material-studio__review">
            <div>
              <p><strong>Saved as a new asset</strong> <code>{result.outputAssetId}</code></p>
              <p className="material-studio__honest">
                Source <code>{result.sourceAssetId}</code> keeps its file, geometry and approvals.
                Texture <code>{textureAsset?.assetId ?? result.textureAssetId}</code> · style {result.style} ·
                {" "}{result.resolution}px · {result.quality}
              </p>
              {result.outputGlbPath && <p className="material-studio__path">{result.outputGlbPath}</p>}
            </div>
            <div className="material-studio__actions">
              <button className="btn btn--primary" type="button" disabled={busy} onClick={() => void review("approve")}>
                Approve texture
              </button>
              <button className="btn btn--secondary" type="button" disabled={busy} onClick={() => void review("reject")}>
                Reject
              </button>
              {result.mode === "ai_generate" ? (
                confirmNewPaidTask ? (
                  <>
                    <button
                      className="btn btn--secondary"
                      type="button"
                      disabled={busy}
                      onClick={() => void startJob()}
                    >
                      Yes, create a new paid Meshy task
                    </button>
                    <button
                      className="btn btn--ghost"
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirmNewPaidTask(false)}
                    >
                      Keep this result
                    </button>
                    <p className="material-studio__honest">
                      This submits a new Meshy retexture that spends credits. The task above is not reused;
                      use recovery to re-read it instead.
                    </p>
                  </>
                ) : (
                  <button
                    className="btn btn--ghost"
                    type="button"
                    disabled={busy}
                    onClick={() => setConfirmNewPaidTask(true)}
                  >
                    Generate a new paid texture
                  </button>
                )
              ) : (
                <button className="btn btn--ghost" type="button" disabled={busy} onClick={() => void startJob()}>
                  Regenerate with these settings
                </button>
              )}
            </div>
          </div>
        </section>
      )}

      {history.length > 0 && (
        <section className="studio-panel material-studio__history">
          <div className="studio-panel-header">
            <div>
              <div className="panel-label">HISTORY</div>
              <h3>Material jobs ({history.length})</h3>
            </div>
          </div>
          <ul>
            {history.map(job => (
              <li key={job.jobId}>
                <button
                  type="button"
                  className={`material-studio__option ${result?.jobId === job.jobId ? "material-studio__option--active" : ""}`}
                  onClick={() => { setJobId(job.jobId); setBusy(!isTerminalJobStatus(job.status)); }}
                >
                  <strong>{job.status}</strong>
                  <code>{job.jobId.slice(0, 12)}…</code>
                  <span>{job.style} · {job.resolution}px · {new Date(job.createdAtMs).toLocaleString()}</span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
