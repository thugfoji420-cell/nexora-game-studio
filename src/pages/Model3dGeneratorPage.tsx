import { useEffect, useRef, useState } from "react";
import { formatFileSize, listAssets } from "../services/assets";
import { formatModel3dAssetFormat } from "../services/assetModel3d";
import { formatJobProgress, getJobDetails, listJobs, renderJobStatus, requestJobCancellation } from "../services/jobs";
import { JobWait } from "../components/JobWait";
import {
  completedModel3dAssetIds,
  createModel3dGenerationJob,
  getModel3dGenerationResult,
  isEligibleModel3dProvider,
  model3dCapabilityForMode,
  presentModel3dGenerationError,
  recoverLatestModel3dGenerationJob,
  shouldPollModel3dGenerationJob,
  validateModel3dGenerationRequest,
} from "../services/model3dGeneration";
import { formatCapability, listProviders, presentFit, presentHealth } from "../services/providers";
import {
  MODEL3D_GENERATION_PROFILE_ID,
  MODEL3D_OUTPUT_FORMAT,
  MODEL3D_GENERATION_QUALITIES,
  MODEL3D_DEFAULT_QUALITY,
  type AssetInfo,
  type JobInfo,
  type Model3dGenerationMode,
  type Model3dGenerationRequest,
  type ProviderView,
  type EngineProjectScope,
  type ProjectInfo,
} from "../types/core";
import { ProjectManagementBar } from "../components/ProjectManagementBar";

const POLL_INTERVAL_MS = 1000;

const initialRequest: Model3dGenerationRequest = {
  schemaVersion: 1,
  mode: "text_to_3d",
  prompt: "",
  negativePrompt: null,
  sourceAssetId: null,
  profile: MODEL3D_GENERATION_PROFILE_ID,
  quality: MODEL3D_DEFAULT_QUALITY,
  seed: null,
  outputFormat: MODEL3D_OUTPUT_FORMAT,
};

export function Model3dGeneratorPage({
  currentProject,
  onOpenProjectModal,
}: {
  currentProject?: ProjectInfo | null;
  onOpenProjectModal?: (mode: "create" | "open", scope?: EngineProjectScope) => void;
} = {}) {
  const [request, setRequest] = useState(initialRequest);
  const [randomSeed, setRandomSeed] = useState(true);
  const [providers, setProviders] = useState<ProviderView[]>([]);
  const [assets, setAssets] = useState<AssetInfo[]>([]);
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [job, setJob] = useState<JobInfo | null>(null);
  const [resultAssetIds, setResultAssetIds] = useState<string[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [validationErrors, setValidationErrors] = useState<string[]>([]);
  const [error, setError] = useState("");
  const activeJobId = useRef<string | null>(null);

  const loadWorkspaceData = async () => {
    const safeAssets = await listAssets().catch(() => [] as AssetInfo[]);
    const safeJobs = await listJobs().catch(() => [] as JobInfo[]);
    const [nextProviders, nextAssets, nextJobs] = await Promise.all([
      listProviders(),
      Promise.resolve(safeAssets),
      Promise.resolve(safeJobs),
    ]);
    setProviders(nextProviders);
    setAssets(nextAssets);
    setJobs(nextJobs.filter((item) => item.jobType === "model3d.generate"));
    const recovered = recoverLatestModel3dGenerationJob(nextJobs);
    activeJobId.current = recovered?.jobId ?? null;
    setJob(recovered);
  };

  useEffect(() => {
    let mounted = true;
    const selectedImageAssetId = sessionStorage.getItem("nexora_selected_image_asset_id");
    if (selectedImageAssetId) {
      sessionStorage.removeItem("nexora_selected_image_asset_id");
      setRequest((current) => ({ ...current, mode: "image_to_3d", sourceAssetId: selectedImageAssetId }));
    }
    Promise.all([
      listProviders(),
      listAssets().catch(() => [] as AssetInfo[]),
      listJobs().catch(() => [] as JobInfo[]),
    ])
      .then(([nextProviders, nextAssets, nextJobs]) => {
        if (!mounted) return;
        setProviders(nextProviders);
        setAssets(nextAssets);
        setJobs(nextJobs.filter((item) => item.jobType === "model3d.generate"));
        const recovered = recoverLatestModel3dGenerationJob(nextJobs);
        activeJobId.current = recovered?.jobId ?? null;
        setJob(recovered);
      })
      .catch((nextError: unknown) => { if (mounted) setError(presentModel3dGenerationError(nextError)); })
      .finally(() => { if (mounted) setLoading(false); });
    return () => { mounted = false; activeJobId.current = null; };
  }, []);

  useEffect(() => {
    if (!shouldPollModel3dGenerationJob(job)) return;
    const jobId = job!.jobId;
    let active = true;
    let inFlight = false;
    const poll = async () => {
      if (inFlight) return;
      inFlight = true;
      try {
        const nextJob = await getJobDetails(jobId);
        if (!active || activeJobId.current !== jobId) return;
        setJob(nextJob);
        setJobs((current) => current.map((item) => item.jobId === jobId ? nextJob : item));
      } catch (nextError) {
        if (active) setError(presentModel3dGenerationError(nextError));
      } finally {
        inFlight = false;
      }
    };
    const timer = window.setInterval(() => void poll(), POLL_INTERVAL_MS);
    void poll();
    return () => { active = false; window.clearInterval(timer); };
  }, [job?.jobId, job?.status]);

  useEffect(() => {
    if (job?.status !== "completed") return;
    const jobId = job.jobId;
    let active = true;
    getModel3dGenerationResult(jobId)
      .then(async (result) => {
        const assetIds = completedModel3dAssetIds(result);
        const nextAssets = await listAssets().catch(() => [] as AssetInfo[]);
        if (!active || activeJobId.current !== jobId) return;
        setResultAssetIds(assetIds);
        if (nextAssets.length > 0) setAssets(nextAssets);
      })
      .catch((nextError: unknown) => { if (active) setError(presentModel3dGenerationError(nextError)); });
    return () => { active = false; };
  }, [job?.jobId, job?.status]);

  const capability = model3dCapabilityForMode(request.mode);
  const modeProviders = providers.filter(({ manifest }) => manifest.capabilities.includes(capability));
  const eligibleProviders = modeProviders.filter((provider) => isEligibleModel3dProvider(provider, request.mode));
  const selectedProvider = eligibleProviders[0];
  const sourceImages = assets.filter((asset) => asset.mediaKind === "image" && asset.status === "ready" && (asset.sourceType !== "generated" || asset.approvalStatus === "approved"));
  const modelAssets = assets.filter((asset) => asset.mediaKind === "model3d");
  const submittedRequest: Model3dGenerationRequest = {
    ...request,
    negativePrompt: request.negativePrompt?.trim() || null,
    sourceAssetId: request.mode === "image_to_3d" ? request.sourceAssetId : null,
    seed: randomSeed ? null : request.seed,
  };
  const currentValidationErrors = validateModel3dGenerationRequest(submittedRequest);
  const active = shouldPollModel3dGenerationJob(job);

  const handleRefresh = async () => {
    setRefreshing(true);
    setError("");
    try { await loadWorkspaceData(); } catch (nextError) { setError(presentModel3dGenerationError(nextError)); } finally { setRefreshing(false); }
  };

  const handleGenerate = async (event: React.FormEvent) => {
    event.preventDefault();
    setValidationErrors(currentValidationErrors);
    if (currentValidationErrors.length || !selectedProvider) return;
    setGenerating(true);
    setError("");
    setResultAssetIds([]);
    try {
      const created = await createModel3dGenerationJob({ request: submittedRequest, providerId: selectedProvider.manifest.providerId });
      activeJobId.current = created.job.jobId;
      setJob(created.job);
      setJobs((current) => [created.job, ...current.filter((item) => item.jobId !== created.job.jobId)]);
    } catch (nextError) {
      setError(presentModel3dGenerationError(nextError));
    } finally {
      setGenerating(false);
    }
  };

  const handleCancel = async () => {
    if (!job || !active || job.cancellationRequested) return;
    setCancelling(true);
    setError("");
    try {
      const nextJob = await requestJobCancellation(job.jobId);
      setJob(nextJob);
      setJobs((current) => current.map((item) => item.jobId === nextJob.jobId ? nextJob : item));
    } catch (nextError) {
      setError(presentModel3dGenerationError(nextError));
    } finally {
      setCancelling(false);
    }
  };

  if (loading) return <div className="image-generator-panel loading-placeholder">Loading 3D generator...</div>;

  return (
    <section className="image-generator-page model3d-generator-page">
      <div className="image-generator-intro">
        <div>
          <div className="panel-label">MANAGED 3D GENERATION</div>
          <h2>Structural 3D Engine (Standalone)</h2>
          <p>Direct Hunyuan3D mesh generation with full prompt controls and real-time GPU synthesis.</p>
        </div>
        <button className="btn btn--secondary" type="button" disabled={refreshing} onClick={() => void handleRefresh()}>
          {refreshing ? "Refreshing..." : "Refresh"}
        </button>
      </div>

      <ProjectManagementBar currentProject={currentProject} scope="3d" onOpenProjectModal={onOpenProjectModal} />

      {error && <div className="error-banner" role="alert">{error}</div>}
      {validationErrors.length > 0 && <ul className="provider-warnings" role="alert">{validationErrors.map((item) => <li key={item}>{item}</li>)}</ul>}

      <section className="image-config-panel model3d-provider-panel">
        <div className="image-panel-heading"><div><div className="panel-label">PROVIDER</div><h3>{formatCapability(capability)}</h3></div><span className={`status-badge status-badge--provider-${selectedProvider ? "good" : "muted"}`}>{selectedProvider ? "Ready" : "Unavailable"}</span></div>
        {modeProviders.length === 0 && <div className="image-provider-state image-provider-state--warning">No 3D generation provider is configured.</div>}
        {modeProviders.length > 0 && !selectedProvider && <div className="image-provider-state image-provider-state--warning">Matching 3D providers are configured, but none is an enabled, healthy, compatible production provider.</div>}
        {modeProviders.length > 0 && <div className="model3d-provider-list">{modeProviders.map((provider) => { const health = presentHealth(provider.health.state); const fit = presentFit(provider.fit.status); return <article key={provider.manifest.providerId}><div><strong>{provider.manifest.displayName}</strong><code>{provider.manifest.providerId}</code></div><span className={`status-badge status-badge--provider-${health.tone}`}>{health.label}</span><span className={`status-badge status-badge--provider-${fit.tone}`}>{fit.label}</span><span>{provider.manifest.enabled ? "Enabled" : "Disabled"}</span></article>; })}</div>}
      </section>

      <div className="image-generator-layout">
        <form className="image-generation-form image-generator-panel" onSubmit={handleGenerate}>
          <div className="image-panel-heading">
            <div>
              <div className="panel-label">GENERATION REQUEST</div>
              <h3>Compose 3D Model</h3>
            </div>
            <div className="prompt-actions-top">
              <button
                className="btn btn--secondary btn--sm"
                type="button"
                onClick={() => {
                  const presets = [
                    "Sci-fi supply container with PBR metallic surface, glowing neon cyan status strip, watertight manifold mesh, game asset",
                    "Ornate mythical battle hammer resting on stone pedestal, glowing runes, photorealistic textures, clean topology",
                    "Cybernetic combat drone with dual thrusters and optical sensor array, high-detail game prop",
                    "Stylized low-poly fantasy treasure chest with brass bands, vibrant colors, game ready asset",
                    "Futuristic energy shield generator with rotating core rings and heavy reinforced base",
                  ];
                  const random = presets[Math.floor(Math.random() * presets.length)];
                  setRequest((prev) => ({ ...prev, prompt: random }));
                }}
              >
                🎲 Random Preset
              </button>
              {request.prompt && (
                <button
                  className="btn btn--ghost btn--sm"
                  type="button"
                  onClick={() => setRequest((prev) => ({ ...prev, prompt: "" }))}
                >
                  ✕ Clear
                </button>
              )}
            </div>
          </div>

          <label>Mode<select value={request.mode} onChange={(event) => setRequest({ ...request, mode: event.currentTarget.value as Model3dGenerationMode, sourceAssetId: null })}><option value="text_to_3d">Text to 3D</option><option value="image_to_3d">Image to 3D</option></select></label>

          <div className="prompt-input-wrapper">
            <div className="prompt-input-header">
              <label htmlFor="model3d-prompt-input" className="form-field-label">3D Model Description & Structure</label>
              <span className={`char-counter ${request.prompt.length > 1800 ? "char-counter--warning" : ""}`}>
                {request.prompt.length} / 2000
              </span>
            </div>
            <textarea
              id="model3d-prompt-input"
              rows={4}
              maxLength={2000}
              value={request.prompt}
              onChange={(event) => setRequest({ ...request, prompt: event.currentTarget.value })}
              placeholder="Describe the 3D structure, materials, and form in detail..."
              required
              className="prompt-textarea"
            />
            {/* Quick 3D Style Chips */}
            <div className="prompt-chips-container">
              <span className="chips-label">3D Styles:</span>
              <div className="prompt-chips-scroll">
                {[
                  "Unreal Engine 5 PBR",
                  "Cyberpunk neon",
                  "Hard-surface mech",
                  "Dark fantasy weapon",
                  "Watertight low-poly",
                  "Game-ready prop",
                  "Clean quad topology",
                ].map((chip) => (
                  <button
                    key={chip}
                    type="button"
                    className="prompt-chip"
                    onClick={() => {
                      const current = request.prompt.trim();
                      if (!current) {
                        setRequest({ ...request, prompt: chip });
                      } else if (!current.toLowerCase().includes(chip.toLowerCase())) {
                        setRequest({ ...request, prompt: `${current}, ${chip}` });
                      }
                    }}
                  >
                    + {chip}
                  </button>
                ))}
              </div>
            </div>
          </div>

          <div className="prompt-input-wrapper" style={{ marginTop: 14 }}>
            <div className="prompt-input-header">
              <label htmlFor="model3d-negative-input" className="form-field-label">Exclusions (Optional)</label>
              <span className="char-counter">
                {(request.negativePrompt ?? "").length} / 2000
              </span>
            </div>
            <textarea
              id="model3d-negative-input"
              rows={2}
              maxLength={2000}
              value={request.negativePrompt ?? ""}
              onChange={(event) => setRequest({ ...request, negativePrompt: event.currentTarget.value || null })}
              placeholder="Optional exclusions (e.g. 'messy mesh, non-manifold, holes in mesh')"
              className="prompt-textarea prompt-textarea--negative"
            />
            {/* Negative Quick Chips */}
            <div className="prompt-chips-container">
              <span className="chips-label">Avoid:</span>
              <div className="prompt-chips-scroll">
                {["messy mesh", "non-manifold", "distorted geometry", "holes in mesh", "deformed"].map((chip) => (
                  <button
                    key={chip}
                    type="button"
                    className="prompt-chip prompt-chip--negative"
                    onClick={() => {
                      const current = (request.negativePrompt ?? "").trim();
                      if (!current) {
                        setRequest({ ...request, negativePrompt: chip });
                      } else if (!current.toLowerCase().includes(chip.toLowerCase())) {
                        setRequest({ ...request, negativePrompt: `${current}, ${chip}` });
                      }
                    }}
                  >
                    ✕ {chip}
                  </button>
                ))}
              </div>
            </div>
          </div>

          {request.mode === "image_to_3d" && <label style={{ marginTop: 14 }}>Managed source image<select value={request.sourceAssetId ?? ""} onChange={(event) => setRequest({ ...request, sourceAssetId: event.currentTarget.value || null })} required><option value="">Select a READY image</option>{sourceImages.map((asset) => <option value={asset.assetId} key={asset.assetId}>{asset.originalFilename} [{asset.assetId.slice(0, 8)}]</option>)}</select></label>}
          <div className="image-form-grid" style={{ marginTop: 14 }}>
            <label>Profile<input value={request.profile} readOnly /></label>
            <label>Quality<select value={request.quality} onChange={(event) => setRequest({ ...request, quality: event.currentTarget.value as Model3dGenerationRequest["quality"] })}>
              {MODEL3D_GENERATION_QUALITIES.map((quality) => <option key={quality} value={quality}>{quality === "high" ? "AAA (high)" : quality === "standard" ? "Standard" : "Draft (fast)"}</option>)}
            </select></label>
            <label>Output<input value={request.outputFormat.toUpperCase()} readOnly /></label>
            <label>Seed<input type="number" min="0" step="1" disabled={randomSeed} value={request.seed ?? 0} onChange={(event) => setRequest({ ...request, seed: event.currentTarget.valueAsNumber })} /></label>
          </div>
          <label className="image-checkbox"><input type="checkbox" checked={randomSeed} onChange={(event) => { setRandomSeed(event.currentTarget.checked); if (event.currentTarget.checked) setRequest({ ...request, seed: null }); }} /> Use random seed</label>
          <button className="btn btn--primary image-generate-button" type="submit" disabled={!selectedProvider || currentValidationErrors.length > 0 || generating || active}>{generating ? "Starting..." : "🧊 Generate 3D Model"}</button>
        </form>

        <section className="image-generator-panel image-output-panel">
          <div className="image-panel-heading"><div><div className="panel-label">PROJECT RECORDS</div><h3>3D jobs and assets</h3></div><div className="model3d-output-links"><button className="btn btn--secondary" type="button" onClick={() => { window.location.hash = "jobs"; }}>Jobs</button><button className="btn btn--secondary" type="button" onClick={() => { window.location.hash = "assets"; }}>Assets</button></div></div>
          {job && <div className="image-job-status"><div><span className={`status-badge status-badge--job-${job.status}`}>{job.cancellationRequested && active ? "Cancelling" : renderJobStatus(job.status)}</span><code>{job.jobId}</code></div><div className="job-progress"><span style={{ width: formatJobProgress(job.progress) }} /><small>{formatJobProgress(job.progress)}</small></div>{active && !job.cancellationRequested && <button className="btn btn--secondary" type="button" disabled={cancelling} onClick={() => void handleCancel()}>{cancelling ? "Cancelling..." : "Cancel"}</button>}<JobWait job={job} /></div>}
          {job?.status === "failed" && <div className="error-banner" role="alert">{job.errorCode && `${job.errorCode}: `}{job.errorMessage || "3D generation failed."}</div>}
          <div className="model3d-records">
            <div><h4>Model assets ({modelAssets.length})</h4>{modelAssets.length ? modelAssets.map((asset) => <article className={resultAssetIds.includes(asset.assetId) ? "model3d-record model3d-record--result" : "model3d-record"} key={asset.assetId}><span>MODEL 3D</span><div><strong>{asset.originalFilename}</strong><small>{formatModel3dAssetFormat(asset)} / {formatFileSize(asset.fileSize)} / {asset.status.toUpperCase()}</small></div><button className="btn btn--secondary" type="button" onClick={() => { window.location.hash = "assets"; }}>View</button></article>) : <p>No managed 3D assets are present in this project.</p>}</div>
            <div><h4>Generation jobs ({jobs.length})</h4>{jobs.length ? jobs.map((item) => <article className="model3d-job-record" key={item.jobId}><code>{item.jobId}</code><span className={`status-badge status-badge--job-${item.status}`}>{renderJobStatus(item.status)}</span></article>) : <p>No model3d.generate jobs are present in this project.</p>}</div>
          </div>
        </section>
      </div>
    </section>
  );
}
