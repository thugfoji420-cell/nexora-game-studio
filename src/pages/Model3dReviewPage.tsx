import { useEffect, useRef, useState } from "react";
import { formatFileSize, listAssets } from "../services/assets";
import { formatJobProgress, getJobDetails, listJobs, renderJobStatus, requestJobCancellation } from "../services/jobs";
import { JobWait } from "../components/JobWait";
import {
  createModel3dProcessingJob,
  getModel3dProcessingResult,
  approveModel3dAsset,
  rejectModel3dAsset,
  reprocessModel3dAsset,
  formatProcessingReport,
  formatProcessingStatus,
  canApproveAsset,
  canRejectAsset,
  canReprocessAsset,
  isProcessingJobReviewable,
  modelAssetReviewStatus,
  discoverUnityProject,
  detectEngineTargets,
  validateUnityProject,
} from "../services/model3dProcessing";
import {
  DELIVERY_ENGINES,
  deliverAssetToEngine,
  detectEngineProject,
  presentDeliveryStatus,
  presentFbxPublication,
  verifyEngineDelivery,
  type DeliveryEngine,
  type EngineDeliveryResult,
  type EngineProjectEvidence,
} from "../services/engineDelivery";
import { formatCapability, listProviders, presentFit, presentHealth } from "../services/providers";
import { Model3dViewer } from "../components/Model3dViewer";
import { AssetReadinessReport } from "../components/AssetReadinessReport";
import {
  MODEL3D_PROCESSING_PROFILE_ID,
  type AssetInfo,
  type AssetProcessingStatus,
  type EngineTargetInfo,
  type JobInfo,
  type Model3dProcessingProfile,
  type Model3dProcessingQuality,
  type CreateModel3dProcessingJobInput,
  type Model3dProcessingResult,
  type ProcessingReport,
  type ProviderView,
} from "../types/core";

const POLL_INTERVAL_MS = 1000;

/** Remember the last engine and project folder the user chose (paths only). */
const DELIVERY_TARGETS_KEY = "nexora.deliveryTargets";

type SavedDeliveryTargets = {
  engine?: DeliveryEngine;
  paths?: Partial<Record<DeliveryEngine, string>>;
};

const readSavedDeliveryTargets = (): SavedDeliveryTargets => {
  try {
    const raw = localStorage.getItem(DELIVERY_TARGETS_KEY);
    return raw ? (JSON.parse(raw) as SavedDeliveryTargets) : {};
  } catch {
    return {};
  }
};

const rememberDeliveryTarget = (engine: DeliveryEngine, path: string) => {
  const saved = readSavedDeliveryTargets();
  try {
    localStorage.setItem(
      DELIVERY_TARGETS_KEY,
      JSON.stringify({
        engine,
        paths: { ...saved.paths, [engine]: path },
      } satisfies SavedDeliveryTargets),
    );
  } catch {
    // Storage can be unavailable; remembering a path is a convenience only.
  }
};

export function Model3dReviewPage() {
  const [providers, setProviders] = useState<ProviderView[]>([]);
  const [assets, setAssets] = useState<AssetInfo[]>([]);
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  const [jobResult, setJobResult] = useState<Model3dProcessingResult | null>(null);
  const [actionLoading, setActionLoading] = useState<string | null>(null);
  
  // Unity Deployment State
  const [unityProjectRoot, setUnityProjectRoot] = useState<string>("");
  const [unityCategory, setUnityCategory] = useState<string>("Vehicle");
  const [unityValidation, setUnityValidation] = useState<{ isValid: boolean; unityVersion: string | null; errorMessage?: string | null } | null>(null);
  const [deploying, setDeploying] = useState(false);
  const [deploymentResult, setDeploymentResult] = useState<EngineDeliveryResult | null>(null);
  const [deploymentSuccess, setDeploymentSuccess] = useState(false);
  const [deliveryEngine, setDeliveryEngine] = useState<DeliveryEngine>("unity");
  const [engineEvidence, setEngineEvidence] = useState<EngineProjectEvidence | null>(null);
  const [engineDetecting, setEngineDetecting] = useState(false);
  const [engineError, setEngineError] = useState("");
  const [engineDestination, setEngineDestination] = useState("");
  const [replaceExisting, setReplaceExisting] = useState(false);
  const [verifying, setVerifying] = useState(false);
  const [verificationMessage, setVerificationMessage] = useState("");
  const [engineTargets, setEngineTargets] = useState<EngineTargetInfo[]>([]);

  const activeJobIds = useRef<Set<string>>(new Set());

  const loadWorkspaceData = async () => {
    try {
      setError("");
      const [nextProviders, nextAssets, nextJobs, discoveredUnity] = await Promise.all([
        listProviders(),
        listAssets(),
        listJobs(),
        discoverUnityProject().catch(() => null),
      ]);
      setProviders(nextProviders);
      setAssets(nextAssets);
      const processingJobs = nextJobs.filter((item: JobInfo) => item.jobType === "model3d.processing");
      setJobs(processingJobs);

      if (discoveredUnity && !unityProjectRoot) {
        setUnityProjectRoot(discoveredUnity);
        try {
          const val = await validateUnityProject(discoveredUnity);
          setUnityValidation(val);
        } catch {
          // ignore validation fail on discovery
        }
      }
      
      // Auto-select the most recent completed processing job. The per-asset
      // approvalStatus (not job error_code) drives the Approve/Deploy gates.
      const reviewJobs = processingJobs.filter((j: JobInfo) => j.status === "completed");
      if (reviewJobs.length > 0 && !selectedJobId) {
        reviewJobs.sort((a: JobInfo, b: JobInfo) => b.createdAtMs - a.createdAtMs);
        setSelectedJobId(reviewJobs[0].jobId);
      }
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : "Failed to load review data");
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  };

  useEffect(() => {
    let mounted = true;
    Promise.all([
      listProviders(),
      listAssets(),
      listJobs(),
      discoverUnityProject().catch(() => null),
    ])
      .then(async ([nextProviders, nextAssets, nextJobs, discoveredUnity]) => {
        if (!mounted) return;
        setProviders(nextProviders);
        setAssets(nextAssets);
        const processingJobs = nextJobs.filter((item: JobInfo) => item.jobType === "model3d.processing");
        setJobs(processingJobs);

        if (discoveredUnity) {
          setUnityProjectRoot(discoveredUnity);
          try {
            const val = await validateUnityProject(discoveredUnity);
            if (mounted) setUnityValidation(val);
          } catch {
            // ignore
          }
        }
        
        const reviewJobs = processingJobs.filter((j: JobInfo) => j.status === "completed");
        if (reviewJobs.length > 0 && !selectedJobId) {
          reviewJobs.sort((a: JobInfo, b: JobInfo) => b.createdAtMs - a.createdAtMs);
          setSelectedJobId(reviewJobs[0].jobId);
        }
      })
      .catch((nextError: unknown) => { 
        if (mounted) setError(nextError instanceof Error ? nextError.message : "Failed to load review data"); 
      })
      .finally(() => { if (mounted) setLoading(false); });
    return () => { mounted = false; };
  }, []);

  useEffect(() => {
    detectEngineTargets().then(setEngineTargets).catch(() => setEngineTargets([]));
  }, []);

  // Poll for job updates
  useEffect(() => {
    if (jobs.length === 0) return;
    
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const nextJobs = await listJobs();
        const processingJobs = nextJobs.filter((item: JobInfo) => item.jobType === "model3d.processing");
        setJobs(processingJobs);
      } catch {
        // Ignore poll errors
      }
      timer = setTimeout(poll, POLL_INTERVAL_MS);
    };
    timer = setTimeout(poll, POLL_INTERVAL_MS);
    return () => clearTimeout(timer);
  }, [jobs.length]);

  // Load job result when selected job changes
  useEffect(() => {
    if (!selectedJobId) {
      setJobResult(null);
      setDeploymentResult(null);
      setDeploymentSuccess(false);
      return;
    }
    
    let mounted = true;
    getModel3dProcessingResult(selectedJobId)
      .then((result) => {
        if (mounted) {
          setJobResult(result);
          setDeploymentResult(null);
          setDeploymentSuccess(false);
        }
      })
      .catch(() => {
        if (mounted) setJobResult(null);
      });
    return () => { mounted = false; };
  }, [selectedJobId]);

  useEffect(() => {
    const saved = readSavedDeliveryTargets();
    if (saved.engine && DELIVERY_ENGINES.some((option) => option.id === saved.engine)) {
      setDeliveryEngine(saved.engine);
    }
    const savedPath = saved.paths?.[saved.engine ?? "unity"];
    if (savedPath) setUnityProjectRoot(savedPath);
  }, []);

  const handleRefresh = async () => {
    setRefreshing(true);
    await loadWorkspaceData();
  };

  const engineOption =
    DELIVERY_ENGINES.find((option) => option.id === deliveryEngine) ?? DELIVERY_ENGINES[0];

  const handleSelectEngine = (next: DeliveryEngine) => {
    setDeliveryEngine(next);
    setEngineEvidence(null);
    setEngineError("");
    setDeploymentResult(null);
    setDeploymentSuccess(false);
    setVerificationMessage("");
    const saved = readSavedDeliveryTargets();
    const savedPath = saved.paths?.[next];
    if (savedPath) {
      setUnityProjectRoot(savedPath);
      rememberDeliveryTarget(next, savedPath);
    } else {
      rememberDeliveryTarget(next, unityProjectRoot.trim());
    }
  };

  const handleDetectEngine = async () => {
    const path = unityProjectRoot.trim();
    if (!path) {
      setEngineError("Enter the project folder to check.");
      return;
    }
    if (deliveryEngine === "generic") {
      // No engine marker exists for a plain export; the folder itself is the target.
      setEngineEvidence({
        engine: "generic",
        label: "Generic export",
        root: path,
        assetRoot: path,
        evidence: ["No engine validation needed — the approved file is copied into this folder"],
      });
      rememberDeliveryTarget(deliveryEngine, path);
      return;
    }
    setEngineDetecting(true);
    setEngineError("");
    setEngineEvidence(null);
    try {
      const evidence = await detectEngineProject(path);
      setEngineEvidence(evidence);
      if (evidence.engine === deliveryEngine) {
        rememberDeliveryTarget(deliveryEngine, path);
      }
      if (evidence.engine !== deliveryEngine) {
        setEngineError(
          `That folder is a ${evidence.label} project — choose ${evidence.label} to deliver into it.`,
        );
      }
    } catch (detectError) {
      setEngineError(detectError instanceof Error ? detectError.message : String(detectError));
    } finally {
      setEngineDetecting(false);
    }
  };

  const handleDeliverToEngine = async () => {
    const assetId = jobResult?.assetIds[0];
    const approved = Boolean(
      assetId && assets.find((asset) => asset.assetId === assetId)?.approvalStatus === "approved",
    );
    if (!assetId || !approved) {
      setError("Approve the cleaned 3D asset before delivering it to an engine.");
      return;
    }
    if (!unityProjectRoot.trim()) {
      setError("Enter the engine project folder first.");
      return;
    }
    setDeploying(true);
    setError("");
    setDeploymentSuccess(false);
    setVerificationMessage("");
    try {
      const result = await deliverAssetToEngine({
        assetId,
        engine: deliveryEngine,
        projectRoot: unityProjectRoot.trim(),
        destination: engineDestination.trim() || undefined,
        replaceExisting,
        category: deliveryEngine === "unity" ? unityCategory : undefined,
      });
      setDeploymentResult(result);
      setDeploymentSuccess(true);
      rememberDeliveryTarget(deliveryEngine, unityProjectRoot.trim());
    } catch (deliveryError) {
      setEngineError(deliveryError instanceof Error ? deliveryError.message : String(deliveryError));
    } finally {
      setDeploying(false);
    }
  };

  const handleVerifyDelivery = async () => {
    if (!deploymentResult) return;
    setVerifying(true);
    try {
      const verification = await verifyEngineDelivery(deploymentResult.deliveryId);
      setVerificationMessage(
        `${presentDeliveryStatus(verification.status)} — ${verification.message}`,
      );
      const nextAssets = await listAssets();
      setAssets(nextAssets);
    } catch (verifyError) {
      setVerificationMessage(
        verifyError instanceof Error ? verifyError.message : String(verifyError),
      );
    } finally {
      setVerifying(false);
    }
  };

  // A processing job reports the *job* status ("completed"); approving or
  // rejecting is a decision about the cleaned asset, whose own processing status
  // ("ready_for_review") is what these gates describe. Reading the job status hid
  // the Approve/Reject buttons on every finished job.
  const selectedAssetStatus = (): AssetProcessingStatus | null =>
    modelAssetReviewStatus(
      jobResult?.assetIds[0]
        ? assets.find((candidate) => candidate.assetId === jobResult.assetIds[0] && candidate.mediaKind === "model3d")
        : undefined,
    );
  const canApproveSelected = () => {
    const status = selectedAssetStatus();
    return status ? canApproveAsset(status) : false;
  };
  const canRejectSelected = () => {
    const status = selectedAssetStatus();
    return status ? canRejectAsset(status) : false;
  };
  const canReprocessSelected = () => {
    const status = selectedAssetStatus();
    return status ? canReprocessAsset(status) : false;
  };

  const handleApprove = async () => {
    if (!jobResult || !canApproveSelected()) return;
    setActionLoading("approve");
    try {
      await approveModel3dAsset({ assetId: jobResult.assetIds[0], processingJobId: jobResult.jobId });
      const updated = await getModel3dProcessingResult(jobResult.jobId);
      setJobResult(updated);
      const nextAssets = await listAssets();
      setAssets(nextAssets);
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : "Approval failed");
    } finally {
      setActionLoading(null);
    }
  };

  const handleReject = async () => {
    if (!jobResult || !canRejectSelected()) return;
    const reason = prompt("Enter rejection reason (optional):");
    setActionLoading("reject");
    try {
      await rejectModel3dAsset({ 
        assetId: jobResult.assetIds[0], 
        processingJobId: jobResult.jobId,
        rejectionReason: reason?.trim() || undefined 
      });
      const updated = await getModel3dProcessingResult(jobResult.jobId);
      setJobResult(updated);
      const nextAssets = await listAssets();
      setAssets(nextAssets);
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : "Rejection failed");
    } finally {
      setActionLoading(null);
    }
  };

  const handleReprocess = async () => {
    if (!jobResult || !canReprocessSelected()) return;
    setActionLoading("reprocess");
    try {
      const created = await reprocessModel3dAsset({ 
        assetId: jobResult.assetIds[0], 
        processingJobId: jobResult.jobId 
      });
      const nextJobs = await listJobs();
      setJobs(nextJobs.filter((item: JobInfo) => item.jobType === "model3d.processing"));
      setSelectedJobId(created.job.jobId);
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : "Reprocess failed");
    } finally {
      setActionLoading(null);
    }
  };

  if (loading) return <div className="review-panel loading-placeholder">Loading 3D review...</div>;

  const selectedAssetApproved = Boolean(
    jobResult?.assetIds[0] && assets.find((asset) => asset.assetId === jobResult.assetIds[0])?.approvalStatus === "approved",
  );

  return (
    <section className="review-page model3d-review-page">
      <div className="review-header">
        <div>
          <div className="panel-label">3D APPROVAL & ENGINE DEPLOYMENT</div>
          <h2>Approve Cleaned Assets & Deploy</h2>
          <p>Inspect Blender-cleaned assets, approve the final artifact, then send it to an available engine target.</p>
        </div>
        <button className="btn btn--secondary" type="button" disabled={refreshing} onClick={() => void handleRefresh()}>
          {refreshing ? "Refreshing..." : "🔄 Refresh"}
        </button>
      </div>

      {error && <div className="error-banner" role="alert">{error}</div>}

      <div className="review-layout">
        <aside className="review-jobs-panel">
          <div className="review-panel-heading">
            <h3>Processing Jobs ({jobs.length})</h3>
          </div>
          
          {jobs.length === 0 ? (
            <div className="empty-state empty-state--inline">
              <div className="empty-state__glyph">3D</div>
              <p>No model3d.processing jobs found.</p>
              <p className="empty-state__hint">Create a processing job from the 3D Generator or Assets page.</p>
            </div>
          ) : (
            <ul className="review-job-list" role="listbox">
              {jobs.map((job) => {
                const isSelected = selectedJobId === job.jobId;
                const statusBadge = renderJobStatus(job.status);
                const isReviewable = isProcessingJobReviewable(job);
                
                return (
                  <li
                    key={job.jobId}
                    className={`review-job-item ${isSelected ? "review-job-item--selected" : ""} ${isReviewable ? "review-job-item--reviewable" : ""}`}
                    onClick={() => setSelectedJobId(job.jobId)}
                    role="option"
                    aria-selected={isSelected}
                  >
                    <div className="review-job-item__main">
                      <code title={job.jobId}>{job.jobId.slice(0, 12)}...</code>
                      <span className={`status-badge status-badge--job-${job.status}`}>
                        {job.cancellationRequested && job.status === "running" ? "Cancelling" : statusBadge}
                      </span>
                    </div>
                    <div className="review-job-item__meta">
                      <div className="job-progress">
                        <span style={{ width: formatJobProgress(job.progress) }} />
                        <small>{formatJobProgress(job.progress)}</small>
                      </div>
                      <JobWait job={job} />
                      <small>Created {new Date(job.createdAtMs).toLocaleString()}</small>
                      {job.errorCode && (
                        <span className={`review-job-status-code review-job-status-code--${job.errorCode.toLowerCase()}`}>
                          {job.errorCode}
                        </span>
                      )}
                    </div>
                    {isReviewable && <span className="review-indicator" title="Ready for review">★</span>}
                  </li>
                );
              })}
            </ul>
          )}
        </aside>

        <div className="review-detail">
          {selectedJobId && jobResult ? (
            <article className="review-detail-content">
              <header className="review-detail__header">
                <div>
                  <h3>Processing Job Details</h3>
                  <code>{jobResult.jobId}</code>
                </div>
                <div className="review-status-group">
                  <span className={`status-badge status-badge--job-${jobResult.status}`}>
                    {formatProcessingStatus(jobResult.status).label}
                  </span>
                  <span className={`review-stage ${jobResult.processingStage ? "review-stage--complete" : ""}`}>
                    {jobResult.processingStage || "Complete"}
                  </span>
                  {jobResult.pbrStats && ((jobResult.pbrStats.normal_maps_created ?? 0) > 0 || (jobResult.pbrStats.quality_score ?? 0) >= 75) && (
                    <span
                      className="review-stage review-stage--complete"
                      title={`PBR upgrade: ${[
                        jobResult.pbrStats.quality_score != null ? `${jobResult.pbrStats.quality_score}/100 ${jobResult.pbrStats.quality_rating ?? ""}`.trim() : null,
                        jobResult.pbrStats.segmentation_classes?.length ? `materials: ${jobResult.pbrStats.segmentation_classes.join(", ")}` : null,
                        (jobResult.pbrStats.normal_maps_created ?? 0) > 0 ? `${jobResult.pbrStats.normal_maps_created}x normal map` : null,
                        (jobResult.pbrStats.roughness_maps_created ?? 0) > 0 ? `${jobResult.pbrStats.roughness_maps_created}x roughness map` : null,
                        jobResult.pbrStats.ao_baked ? "AO baked" : null,
                        (jobResult.pbrStats.metallic_clamped ?? 0) > 0 ? `${jobResult.pbrStats.metallic_clamped}x metallic clamped to dielectric` : null,
                      ].filter(Boolean).join(", ")}`}
                    >
                      {jobResult.pbrStats.quality_score != null
                        ? `${jobResult.pbrStats.quality_score >= 90 ? "AAA" : "QA"} ${jobResult.pbrStats.quality_score}/100`
                        : "PBR ✓"}
                    </span>
                  )}
                </div>
              </header>

              {jobResult.errorCode && jobResult.errorMessage && (
                <div className="error-banner" role="alert">
                  {jobResult.errorCode}: {jobResult.errorMessage}
                </div>
              )}

              <div className="review-grid">
                <section className="review-panel review-panel--source">
                  <h4>Source Asset</h4>
                  {jobResult.assetIds.length > 0 && (
                    <div className="asset-reference">
                      <strong>Generated Master GLB:</strong>
                      <code>{jobResult.assetIds[0]}</code>
                    </div>
                  )}
                </section>

                <section className="review-panel review-panel--outputs">
                  <h4>Interactive 3D Preview</h4>
                  {jobResult.assetIds.length > 0 && (
                    <div className="model3d-viewer-wrapper">
                      <Model3dViewer
                        assetId={jobResult.assetIds[0]}
                        presetView="perspective"
                      />
                    </div>
                  )}
                  <div className="output-paths">
                    {jobResult.outputMasterPath && (
                      <div className="output-item">
                        <span className="output-label">Master GLB</span>
                        <code className="output-path">{jobResult.outputMasterPath}</code>
                      </div>
                    )}
                    {jobResult.lod0Path && (
                      <div className="output-item">
                        <span className="output-label">LOD0</span>
                        <code className="output-path">{jobResult.lod0Path}</code>
                      </div>
                    )}
                    {jobResult.lod1Path && (
                      <div className="output-item">
                        <span className="output-label">LOD1</span>
                        <code className="output-path">{jobResult.lod1Path}</code>
                      </div>
                    )}
                    {jobResult.lod2Path && (
                      <div className="output-item">
                        <span className="output-label">LOD2</span>
                        <code className="output-path">{jobResult.lod2Path}</code>
                      </div>
                    )}
                    {jobResult.vehicleAnalysisPath && (
                      <div className="output-item">
                        <span className="output-label">Vehicle Analysis</span>
                        <code className="output-path">{jobResult.vehicleAnalysisPath}</code>
                      </div>
                    )}
                  </div>
                </section>

                {/* Engine delivery: approved asset -> detected project */}
                <section className="review-panel review-panel--unity-deploy">
                  <h4>🚀 Deliver to your engine</h4>
                  <p>
                    Available only after final 3D approval. NEXORA checks the project folder before
                    writing anything, never overwrites a different file unless you allow it, and keeps
                    reporting files written as “import pending” until the engine itself confirms the import.
                  </p>
                  {engineTargets.length > 0 && (
                    <div className="engine-grid" aria-label="Engines detected on this machine">
                      {engineTargets.map((target) => (
                        <div
                          className={`engine-card ${target.detected ? "engine-card--ready" : "engine-card--attention"}`}
                          key={target.targetId}
                        >
                          <div className="engine-card__header">
                            <div className="engine-card__icon">{target.targetId === "unity" ? "🎮" : target.targetId === "unreal" ? "🛠️" : target.targetId === "godot" ? "🌱" : "🔧"}</div>
                            <div className="engine-card__info">
                              <h4>{target.displayName}</h4>
                              <p>{target.detected ? (target.projectRoot || target.executablePath || "Installed") : "Not detected"}</p>
                            </div>
                          </div>
                          <div className="engine-card__status">
                            {target.detected ? "Detected on this machine" : "Not installed / not found"}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="engine-grid" aria-label="Delivery targets">
                    {DELIVERY_ENGINES.map((option) => (
                      <button
                        type="button"
                        key={option.id}
                        onClick={() => handleSelectEngine(option.id)}
                        className={`engine-card ${deliveryEngine === option.id ? "engine-card--ready" : "engine-card--attention"}`}
                      >
                        <div className="engine-card__header">
                          <div className="engine-card__icon">{option.icon}</div>
                          <div className="engine-card__info">
                            <h4>{option.label}</h4>
                            <p>{option.hint}</p>
                          </div>
                        </div>
                        <div className="engine-card__status">
                          {deliveryEngine === option.id ? "✓ Selected" : "Select"}
                        </div>
                      </button>
                    ))}
                  </div>

                  <div className="unity-config-form">
                    <label className="form-field-label">{engineOption.label} project folder:</label>
                    <div className="unity-path-input-group">
                      <input
                        type="text"
                        className="studio-input"
                        value={unityProjectRoot}
                        onChange={(e) => {
                          setUnityProjectRoot(e.target.value);
                          setEngineEvidence(null);
                          setEngineError("");
                        }}
                        placeholder={engineOption.placeholder}
                      />
                      <button
                        className="btn btn--secondary btn--sm"
                        type="button"
                        onClick={handleDetectEngine}
                        disabled={engineDetecting}
                      >
                        {engineDetecting ? "Checking..." : "🔍 Detect project"}
                      </button>
                    </div>

                    {engineEvidence && (
                      <div
                        className={`unity-validation-tag ${engineEvidence.engine === deliveryEngine ? "unity-validation--valid" : "unity-validation--invalid"}`}
                      >
                        {engineEvidence.engine === deliveryEngine
                          ? `✅ ${engineEvidence.label} project confirmed`
                          : `⚠️ That folder is a ${engineEvidence.label} project`}
                        <ul className="delivery-evidence">
                          {engineEvidence.evidence.map((line) => (
                            <li key={line}>{line}</li>
                          ))}
                        </ul>
                      </div>
                    )}

                    {unityValidation && deliveryEngine === "unity" && !engineEvidence && (
                      <div
                        className={`unity-validation-tag ${unityValidation.isValid ? "unity-validation--valid" : "unity-validation--invalid"}`}
                      >
                        {unityValidation.isValid
                          ? `✅ Valid Unity project (${unityValidation.unityVersion || "version detected"})`
                          : `⚠️ ${unityValidation.errorMessage || "Missing Assets/ or ProjectSettings/"}`}
                      </div>
                    )}

                    {engineError && (
                      <div className="unity-validation-tag unity-validation--invalid">⚠️ {engineError}</div>
                    )}

                    <label className="form-field-label">Destination folder inside the project (optional):</label>
                    <input
                      type="text"
                      className="studio-input"
                      value={engineDestination}
                      onChange={(e) => setEngineDestination(e.target.value)}
                      placeholder={engineOption.defaultDestination}
                    />

                    {deliveryEngine === "unity" && (
                      <div className="unity-category-picker">
                        <label className="form-field-label">Asset category / Unity subfolder:</label>
                        <select
                          value={unityCategory}
                          onChange={(e) => setUnityCategory(e.target.value)}
                          className="studio-select"
                        >
                          <option value="Vehicle">🚗 Vehicle (Assets/Nexora/Vehicles/)</option>
                          <option value="Character">👤 Character (Assets/Nexora/Characters/)</option>
                          <option value="Environment">🌍 Environment (Assets/Nexora/Environment/)</option>
                          <option value="Prop">📦 Prop (Assets/Nexora/Props/)</option>
                          <option value="Weapon">🔫 Weapon (Assets/Nexora/Weapons/)</option>
                          <option value="Building">🏢 Building (Assets/Nexora/Buildings/)</option>
                          <option value="Vegetation">🌲 Vegetation (Assets/Nexora/Vegetation/)</option>
                          <option value="Furniture">🪑 Furniture (Assets/Nexora/Furniture/)</option>
                          <option value="Equipment">🔧 Equipment (Assets/Nexora/Equipment/)</option>
                          <option value="Material">🎨 Material (Assets/Nexora/Materials/)</option>
                        </select>
                      </div>
                    )}

                    <label className="delivery-replace-toggle">
                      <input
                        type="checkbox"
                        checked={replaceExisting}
                        onChange={(e) => setReplaceExisting(e.target.checked)}
                      />
                      Replace a different existing file (a timestamped .bak is kept)
                    </label>

                    <button
                      className="btn btn--primary btn--large unity-deploy-btn"
                      type="button"
                      disabled={deploying || !selectedAssetApproved || jobResult.assetIds.length === 0}
                      onClick={handleDeliverToEngine}
                    >
                      {deploying ? "📦 Writing into project..." : selectedAssetApproved ? "🚀 Deliver approved asset" : "🔒 Approve asset to deliver"}
                    </button>

                    {deploymentSuccess && deploymentResult && (
                      <div className="deployment-success-card">
                        <div className="deploy-success-badge">
                          {deploymentResult.importConfirmed
                            ? "✅ IMPORT CONFIRMED BY THE ENGINE"
                            : "📦 FILES WRITTEN — IMPORT PENDING"}
                        </div>
                        <dl className="deploy-dl">
                          <div>
                            <dt>Engine:</dt>
                            <dd>{deploymentResult.engineLabel}</dd>
                          </div>
                          <div>
                            <dt>Project:</dt>
                            <dd><code>{deploymentResult.projectRoot}</code></dd>
                          </div>
                          <div>
                            <dt>Asset file:</dt>
                            <dd><code>{deploymentResult.targetPath}</code></dd>
                          </div>
                          <div>
                            <dt>Format:</dt>
                            <dd>
                              {deploymentResult.targetFormat}
                              {deploymentResult.conversion ? ` — ${deploymentResult.conversion}` : ""}
                            </dd>
                          </div>
                          {presentFbxPublication(deploymentResult.fbxPublication) && (
                            <div>
                              <dt>Publication:</dt>
                              <dd
                                style={{
                                  color:
                                    deploymentResult.fbxPublication === "unconfirmed"
                                      ? "#ffcc80"
                                      : undefined,
                                }}
                              >
                                {presentFbxPublication(deploymentResult.fbxPublication)}
                              </dd>
                            </div>
                          )}
                          <div>
                            <dt>Written:</dt>
                            <dd>
                              {deploymentResult.bytesWritten > 0
                                ? formatFileSize(deploymentResult.bytesWritten)
                                : "no new bytes (identical file already present)"}
                            </dd>
                          </div>
                          <div>
                            <dt>Status:</dt>
                            <dd>{presentDeliveryStatus(deploymentResult.status)}</dd>
                          </div>
                          <div>
                            <dt>Result:</dt>
                            <dd>{deploymentResult.message}</dd>
                          </div>
                          {deploymentResult.backupPath && (
                            <div>
                              <dt>Previous file kept:</dt>
                              <dd><code>{deploymentResult.backupPath}</code></dd>
                            </div>
                          )}
                        </dl>
                        <button
                          className="btn btn--secondary btn--sm"
                          type="button"
                          onClick={handleVerifyDelivery}
                          disabled={verifying}
                        >
                          {verifying ? "Checking..." : "🔄 Check import status"}
                        </button>
                        {verificationMessage && (
                          <p className="image-provider-state" role="status">{verificationMessage}</p>
                        )}
                      </div>
                    )}
                  </div>
                </section>

                <section className="review-panel review-panel--reports">
                  <h4>Asset Readiness Report</h4>
                  <AssetReadinessReport 
                    jobResult={jobResult} 
                    onDeploy={handleDeliverToEngine} 
                  />
                  <details className="raw-report-details">
                    <summary>Raw Processing Report (Text)</summary>
                    <pre>{jobResult.postAnalysisReport ? formatProcessingReport(jobResult.postAnalysisReport).join("\n") : "Analysis report available in processing_report.json"}</pre>
                  </details>
                </section>

                <section className="review-panel review-panel--actions">
                  <h4>Review Actions</h4>
                  <div className="review-actions">
                    {canApproveSelected() && (
                      <button
                        className="btn btn--primary btn--large"
                        onClick={handleApprove}
                        disabled={actionLoading === "approve"}
                      >
                        {actionLoading === "approve" ? "Approving..." : "✅ APPROVE ASSET"}
                      </button>
                    )}
                    {canRejectSelected() && (
                      <button
                        className="btn btn--danger btn--large"
                        onClick={handleReject}
                        disabled={actionLoading === "reject"}
                      >
                        {actionLoading === "reject" ? "Rejecting..." : "❌ REJECT"}
                      </button>
                    )}
                    {canReprocessSelected() && (
                      <button
                        className="btn btn--secondary btn--large"
                        onClick={handleReprocess}
                        disabled={actionLoading === "reprocess"}
                      >
                        {actionLoading === "reprocess" ? "Reprocessing..." : "🔄 REPROCESS"}
                      </button>
                    )}
                  </div>
                </section>
              </div>
            </article>
          ) : selectedJobId && !jobResult ? (
            <div className="loading-placeholder">Loading job result...</div>
          ) : (
            <div className="empty-state empty-state--detail">
              <div className="empty-state__glyph">3D</div>
              <h3>Select a processing job</h3>
              <p>Choose a model3d.processing job from the list to review its outputs and take action.</p>
              <p className="empty-state__hint">Completed jobs are ready for review.</p>
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
