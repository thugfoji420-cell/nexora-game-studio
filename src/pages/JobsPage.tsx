import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { getBlenderVideoDetails, type BlenderVideoDetails } from "../services/blenderVideo";
import {
  ADMISSION_ADVISORY_NOTE,
  admissionBlockerLines,
  admissionDecidedLabel,
  admissionEstimateLine,
  admissionHasNoNumbers,
  admissionModelLabel,
  admissionSnapshotLabel,
  admissionStateLabel,
  canCancelJob,
  canDeleteJob,
  canRetryJob,
  createDiagnosticJob,
  deleteJob,
  formatJobProgress,
  getJobDetails,
  jobOutcomeLabel,
  jobRoutingBadge,
  jobWaitLabel,
  jobWaitReason,
  listJobs,
  presentJobFailure,
  presentJobServiceError,
  renderJobStatus,
  requestJobCancellation,
  retryHint,
  retryJob,
  retryLabel,
} from "../services/jobs";
import { ExecutionPlanPanel } from "../components/ExecutionPlanPanel";
import {
  getMaterialTextureResult,
  listMaterialTextureJobs,
  recoverMaterialTextureJob,
} from "../services/materialTexture";
import type { DiagnosticFailureMode, JobDetails, JobInfo } from "../types/core";
import type { MaterialTextureJobSummary, MaterialTextureResult } from "../types/materialTexture";
import {
  AMBIGUOUS_SUBMISSION_GUIDANCE,
  DEFAULT_JOB_FILTERS,
  JOB_CATEGORY_OPTIONS,
  JOB_STATUS_OPTIONS,
  RECOVERY_EXPLANATION,
  canRecoverMaterialJob,
  formatJobTimestamp,
  jobCategoryOf,
  jobTypeLabel,
  matchesJobFilters,
  materialBillingLabel,
  materialJobState,
  readSelectedJobId,
  recoveryActionLabel,
  stagedFileGroups,
  writeSelectedJobId,
  type JobFilterState,
  type JobStatusFilter,
  type JobCategory,
} from "./jobHistoryOptions";

const POLL_INTERVAL_MS = 1000;
const DETAIL_POLL_INTERVAL_MS = 2000;

const isNoProjectError = (error: unknown): boolean =>
  presentJobServiceError(error).toLowerCase().includes("no project open");

const browserStorage = (): Storage | null => {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
};

function DetailRow({ label, value }: { label: string; value: React.ReactNode }) {
  if (value === null || value === undefined || value === "") return null;
  return (
    <div className="jobs-detail__row">
      <span>{label}</span>
      <div>{value}</div>
    </div>
  );
}

const materialSummaryFor = (
  summaries: MaterialTextureJobSummary[],
  jobId: string | null,
): MaterialTextureJobSummary | null =>
  jobId ? summaries.find((summary) => summary.jobId === jobId) ?? null : null;

export function JobsPage() {
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [materialJobs, setMaterialJobs] = useState<MaterialTextureJobSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [noProject, setNoProject] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [durationMs, setDurationMs] = useState(1000);
  const [failureMode, setFailureMode] = useState<DiagnosticFailureMode>("none");
  const [maxAttempts, setMaxAttempts] = useState(1);
  const [creating, setCreating] = useState(false);
  const [pendingJobId, setPendingJobId] = useState<string | null>(null);
  const [filters, setFilters] = useState<JobFilterState>(DEFAULT_JOB_FILTERS);

  // The open job lives in persistent storage, so navigating away or restarting
  // NEXORA returns to the same job instead of an empty selection.
  const [selectedJobId, setSelectedJobId] = useState<string | null>(() =>
    readSelectedJobId(browserStorage()),
  );
  const [details, setDetails] = useState<JobDetails | null>(null);
  const [material, setMaterial] = useState<MaterialTextureResult | null>(null);
  const [video, setVideo] = useState<BlenderVideoDetails | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState("");
  const [recovering, setRecovering] = useState(false);
  const requestVersion = useRef(0);

  const loadDetail = useCallback(async (jobId: string) => {
    setDetailLoading(true);
    setDetailError("");
    try {
      const next = await getJobDetails(jobId);
      setDetails(next);
      if (next.jobType === "material.texture") {
        // Material jobs carry the paid-task lifecycle; it is read from the same
        // persisted row the recovery command uses.
        setMaterial(await getMaterialTextureResult(jobId));
      } else {
        setMaterial(null);
      }
      // Video jobs keep their own render statistics row. Read it from the same
      // persisted record the render writes, never from UI state.
      setVideo(next.jobType === "blender.video" ? await getBlenderVideoDetails(jobId) : null);
    } catch (caught) {
      setDetailError(presentJobServiceError(caught));
      setDetails(null);
      setMaterial(null);
      setVideo(null);
    } finally {
      setDetailLoading(false);
    }
  }, []);

  const refreshJobs = useCallback(async () => {
    const [nextJobs, nextMaterial] = await Promise.all([
      listJobs(),
      listMaterialTextureJobs().catch(() => [] as MaterialTextureJobSummary[]),
    ]);
    setJobs(nextJobs);
    setMaterialJobs(nextMaterial);
  }, []);

  useEffect(() => {
    let mounted = true;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const poll = async () => {
      const version = ++requestVersion.current;
      let keepPolling = true;
      try {
        const [nextJobs, nextMaterial] = await Promise.all([
          listJobs(),
          listMaterialTextureJobs().catch(() => [] as MaterialTextureJobSummary[]),
        ]);
        if (mounted && version === requestVersion.current) {
          setJobs(nextJobs);
          setMaterialJobs(nextMaterial);
          setNoProject(false);
          setError("");
        }
      } catch (nextError) {
        if (mounted && version === requestVersion.current) {
          if (isNoProjectError(nextError)) {
            keepPolling = false;
            setNoProject(true);
            setJobs([]);
            setMaterialJobs([]);
            setError("");
          } else {
            setError(presentJobServiceError(nextError));
          }
        }
      } finally {
        if (mounted) setLoading(false);
        if (mounted && keepPolling) timer = setTimeout(poll, POLL_INTERVAL_MS);
      }
    };

    void poll();
    return () => {
      mounted = false;
      ++requestVersion.current;
      if (timer) clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    if (!selectedJobId) {
      setDetails(null);
      setMaterial(null);
      setDetailError("");
      return;
    }
    void loadDetail(selectedJobId);
  }, [selectedJobId, loadDetail]);

  const selectedJob = useMemo(
    () => jobs.find((job) => job.jobId === selectedJobId) ?? null,
    [jobs, selectedJobId],
  );

  // A job that is still moving is worth watching; a terminal job only changes
  // when the user acts, so it is not polled.
  const selectedStatus = selectedJob?.status ?? null;
  useEffect(() => {
    if (!selectedJobId) return undefined;
    if (selectedStatus !== "running" && selectedStatus !== "queued") return undefined;
    const timer = setInterval(() => void loadDetail(selectedJobId), DETAIL_POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [selectedJobId, selectedStatus, loadDetail]);

  const selectJob = (jobId: string) => {
    setSelectedJobId(jobId);
    setNotice("");
    setDetailError("");
    writeSelectedJobId(browserStorage(), jobId);
  };

  const closeDetail = () => {
    setSelectedJobId(null);
    setDetails(null);
    setMaterial(null);
    setDetailError("");
    setNotice("");
    writeSelectedJobId(browserStorage(), null);
  };

  const handleRecover = async () => {
    if (!material || !selectedJobId) return;
    setRecovering(true);
    setError("");
    setNotice("");
    setDetailError("");
    try {
      const next = await recoverMaterialTextureJob(material.jobId);
      setMaterial(next);
      if (next.recoveryState === "recovered") {
        setNotice(
          "Recovered the existing Meshy task. No new task was submitted and no credits were spent. The textured asset is waiting for review.",
        );
      } else if (next.recoveryState === "remote_running") {
        setNotice(
          "Meshy is still generating this task. Nothing was resubmitted; recover it again once Meshy finishes.",
        );
      } else if (next.recoveryState === "submission_unknown") {
        setDetailError(next.errorMessage ?? AMBIGUOUS_SUBMISSION_GUIDANCE);
      } else if (next.errorMessage) {
        setDetailError(next.errorMessage);
      }
      await refreshJobs();
      setDetails(await getJobDetails(selectedJobId));
    } catch (caught) {
      setDetailError(presentJobServiceError(caught));
    } finally {
      setRecovering(false);
    }
  };

  const replaceJob = (updated: JobInfo) => {
    setJobs((current) => {
      const exists = current.some(({ jobId }) => jobId === updated.jobId);
      return exists ? current.map((item) => item.jobId === updated.jobId ? updated : item) : [updated, ...current];
    });
  };

  const handleCreate = async (event: React.FormEvent) => {
    event.preventDefault();
    ++requestVersion.current;
    setCreating(true);
    setError("");
    try {
      replaceJob(await createDiagnosticJob({ durationMs, failureMode, maxAttempts }));
    } catch (nextError) {
      setError(presentJobServiceError(nextError));
    } finally {
      setCreating(false);
    }
  };

  const handleDelete = async (job: JobInfo) => {
    const confirmed = window.confirm(
      `Delete job ${job.jobId.slice(0, 8)} and its logs? This cannot be undone.`
    );
    if (!confirmed) return;
    ++requestVersion.current;
    setPendingJobId(job.jobId);
    setError("");
    try {
      await deleteJob(job.jobId);
      setJobs((current) => current.filter((item) => item.jobId !== job.jobId));
      if (selectedJobId === job.jobId) closeDetail();
    } catch (nextError) {
      setError(presentJobServiceError(nextError));
    } finally {
      setPendingJobId(null);
    }
  };

  const handleAction = async (job: JobInfo, action: "cancel" | "retry") => {
    ++requestVersion.current;
    setPendingJobId(job.jobId);
    setError("");
    try {
      replaceJob(action === "cancel" ? await requestJobCancellation(job.jobId) : await retryJob(job.jobId));
      if (selectedJobId === job.jobId) await loadDetail(job.jobId);
    } catch (nextError) {
      setError(presentJobServiceError(nextError));
    } finally {
      setPendingJobId(null);
    }
  };

  const visibleJobs = useMemo(
    () => jobs.filter((job) => matchesJobFilters(job, filters)),
    [jobs, filters],
  );

  const recoveryCount = useMemo(
    () => materialJobs.filter((summary) => summary.recoveryAvailable).length,
    [materialJobs],
  );

  const filtersEngaged =
    filters.category !== DEFAULT_JOB_FILTERS.category ||
    filters.status !== DEFAULT_JOB_FILTERS.status ||
    filters.query.trim() !== "";

  if (noProject) {
    return (
      <section className="jobs-page">
        <div className="empty-state">
          <div className="empty-state__glyph">JOB</div>
          <h2>No Project Open</h2>
          <p>Create or open a Nexora project to monitor durable processing jobs.</p>
        </div>
      </section>
    );
  }

  const materialState = material ? materialJobState(material) : null;
  const staged = material ? stagedFileGroups(material.stagedFiles) : null;

  return (
    <section className="jobs-page">
      <ExecutionPlanPanel />
      <div className="jobs-toolbar">
        <div>
          <div className="panel-label">PERSISTENT JOB HISTORY</div>
          <h2>Job Monitor</h2>
          <p>
            Every job is stored in this project, so history and interrupted work survive a restart.
            Open a job to inspect it or to recover an existing paid texture task.
          </p>
        </div>
        <form className="diagnostic-job-form" onSubmit={handleCreate}>
          <label>Duration (ms)<input type="number" min="10" max="60000" value={durationMs} onChange={(event) => setDurationMs(event.currentTarget.valueAsNumber)} required /></label>
          <label>Outcome<select value={failureMode} onChange={(event) => setFailureMode(event.currentTarget.value as DiagnosticFailureMode)}><option value="none">Success</option><option value="retryable">Retryable failure</option><option value="permanent">Permanent failure</option></select></label>
          <label>Max attempts<input type="number" min="1" max="5" value={maxAttempts} onChange={(event) => setMaxAttempts(event.currentTarget.valueAsNumber)} required /></label>
          <button className="btn btn--primary" type="submit" disabled={creating}>{creating ? "Starting..." : "Run diagnostic"}</button>
        </form>
      </div>

      {error && <div className="error-banner" role="alert">{error}</div>}
      {notice && <div className="jobs-notice" role="status">{notice}</div>}

      <div className="jobs-filters">
        <label>
          Task
          <select
            value={filters.category}
            onChange={(event) => {
              // Read the value now: the updater runs during render, after React
              // has already cleared `currentTarget`.
              const category = event.currentTarget.value as JobCategory;
              setFilters((current) => ({ ...current, category }));
            }}
          >
            {JOB_CATEGORY_OPTIONS.map((option) => (
              <option key={option.id} value={option.id}>{option.label}</option>
            ))}
          </select>
        </label>
        <label>
          State
          <select
            value={filters.status}
            onChange={(event) => {
              const status = event.currentTarget.value as JobStatusFilter;
              setFilters((current) => ({ ...current, status }));
            }}
          >
            {JOB_STATUS_OPTIONS.map((option) => (
              <option key={option.id} value={option.id}>{option.label}</option>
            ))}
          </select>
        </label>
        <label className="jobs-filters__search">
          Search
          <input
            type="search"
            placeholder="Job id or type"
            value={filters.query}
            onChange={(event) => {
              const query = event.currentTarget.value;
              setFilters((current) => ({ ...current, query }));
            }}
          />
        </label>
        <div className="jobs-filters__summary">
          <span>{visibleJobs.length} of {jobs.length} jobs</span>
          {recoveryCount > 0 && (
            <span className="job-recovery">{recoveryCount} awaiting recovery</span>
          )}
          {filtersEngaged && (
            <button className="btn btn--ghost btn--sm" type="button" onClick={() => setFilters(DEFAULT_JOB_FILTERS)}>
              Clear filters
            </button>
          )}
        </div>
      </div>

      <div className="jobs-panel">
        {loading ? (
          <div className="loading-placeholder">Loading jobs...</div>
        ) : jobs.length === 0 ? (
          <div className="empty-state empty-state--inline"><div className="empty-state__glyph">JOB</div><p>No jobs have been created for this project.</p></div>
        ) : visibleJobs.length === 0 ? (
          <div className="empty-state empty-state--inline"><div className="empty-state__glyph">JOB</div><p>No stored job matches these filters.</p></div>
        ) : (
          <div className="jobs-table-wrap">
            <table className="jobs-table">
              <thead><tr><th>Job</th><th>Status</th><th>Progress</th><th>Attempts</th><th>Resources</th><th>Timeline</th><th aria-label="Actions" /></tr></thead>
              <tbody>
                {visibleJobs.map((job) => {
                  const failure = presentJobFailure(job);
                  // A parked job is queued on purpose: without its reset time a
                  // row that is waiting out a provider window is
                  // indistinguishable from one that is wedged.
                  const wait = job.status === "queued" ? jobWaitLabel(job) : null;
                  // Routing evidence is shown next to the job, not only in the
                  // Smart Routing panel: "none" is legacy history and "unknown"
                  // is a failed lookup, so they never share a badge.
                  const routing = jobRoutingBadge(job);
                  // The clock alone says nothing about why nothing is happening;
                  // the row stores the provider's own words for the wait.
                  const waitReason = jobWaitReason(job);
                  const pending = pendingJobId === job.jobId;
                  const summary = materialSummaryFor(materialJobs, job.jobId);
                  const selected = selectedJobId === job.jobId;
                  return (
                    <tr key={job.jobId} className={selected ? "jobs-row jobs-row--selected" : "jobs-row"}>
                      <td><strong>{jobTypeLabel(job.jobType)}</strong> <code title={job.jobId}>{job.jobId}</code>{failure && <span className="job-failure">{failure}</span>}{waitReason && <span className="job-wait-reason" title={waitReason}>{waitReason}</span>}<span className={`job-routing job-routing--${routing.tone}`} title={routing.title}>{routing.label}</span>{summary?.recoveryAvailable && (<span className="job-recovery" title="This job owns a Meshy task that has not produced an asset yet. Open the job to recover it.">recovery available</span>)}</td>
                      <td><span className={`status-badge status-badge--job-${job.status}`}>{job.cancellationRequested && job.status === "running" ? "Cancelling" : renderJobStatus(job.status)}</span>{wait && <span className="job-wait">{wait}</span>}</td>
                      <td><div className="job-progress"><span style={{ width: formatJobProgress(job.progress) }} /><small>{formatJobProgress(job.progress)}</small></div></td>
                      <td>{job.attemptCount} / {job.maxAttempts}</td>
                      <td className="job-resource-cell">
                        {job.resourceAdmission ? (
                          <details className="job-admission">
                            <summary>
                              <span className={`admission-badge admission-badge--${job.resourceAdmission.admission.state}`}>
                                {admissionStateLabel(job.resourceAdmission.admission.state)}
                              </span>
                              <small className={admissionHasNoNumbers(job.resourceAdmission) ? "job-admission__numbers job-admission__numbers--unknown" : "job-admission__numbers"}>
                                {admissionEstimateLine(job.resourceAdmission)}
                              </small>
                            </summary>
                            <div className="job-admission__body">
                              <p>{job.resourceAdmission.admission.explanation}</p>
                              {admissionBlockerLines(job.resourceAdmission).length > 0 && (
                                <ul>
                                  {admissionBlockerLines(job.resourceAdmission).map((line) => (
                                    <li key={line}>{line}</li>
                                  ))}
                                </ul>
                              )}
                              <p className="job-admission__meta">
                                {job.resourceAdmission.admission.providerLabel}
                                {admissionModelLabel(job.resourceAdmission) && (
                                  <span title={job.resourceAdmission.modelId ?? undefined}>
                                    {" · "}{admissionModelLabel(job.resourceAdmission)}
                                  </span>
                                )}
                                {" · "}{admissionSnapshotLabel(job.resourceAdmission)}
                                {" · "}{admissionDecidedLabel(job.resourceAdmission)}
                              </p>
                              {job.resourceAdmission.missingMeasurements.length > 0 && (
                                <p className="job-admission__meta">
                                  Unmeasured: {job.resourceAdmission.missingMeasurements.join(" · ")}
                                </p>
                              )}
                              <p className="job-admission__outcome">Job outcome: {jobOutcomeLabel(job)}</p>
                              <p className="job-admission__note">{ADMISSION_ADVISORY_NOTE}</p>
                            </div>
                          </details>
                        ) : (
                          <span className="job-admission__none" title="This job has no recorded resource decision. It was created before admission evidence existed, so nothing is claimed about it.">
                            Not recorded
                          </span>
                        )}
                      </td>
                      <td className="job-timestamps"><span>Created {formatJobTimestamp(job.createdAtMs)}</span><span>Updated {formatJobTimestamp(job.updatedAtMs)}</span></td>
                      <td className="job-actions"><button className="btn btn--secondary" type="button" onClick={() => selectJob(job.jobId)} aria-pressed={selected}>{selected ? "Opened" : "Open"}</button>{canCancelJob(job) && <button className="btn btn--secondary" type="button" disabled={pending} onClick={() => void handleAction(job, "cancel")}>Cancel</button>}{canRetryJob(job) && <button className="btn btn--secondary" type="button" disabled={pending} title={retryHint(job)} onClick={() => void handleAction(job, "retry")}>{retryLabel(job)}</button>}{canDeleteJob(job) && <button className="btn btn--secondary" type="button" disabled={pending} onClick={() => void handleDelete(job)}>Delete</button>}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {selectedJobId && (
        <section className="jobs-detail studio-panel" aria-live="polite">
          <div className="studio-panel-header">
            <div>
              <div className="panel-label">OPEN JOB · STORED IN THIS PROJECT</div>
              <h3>{details ? jobTypeLabel(details.jobType) : "Job"}</h3>
              <code>{selectedJobId}</code>
            </div>
            <div className="jobs-detail__actions">
              <button className="btn btn--secondary" type="button" disabled={detailLoading} onClick={() => void loadDetail(selectedJobId)}>
                {detailLoading ? "Refreshing…" : "Refresh"}
              </button>
              <button className="btn btn--ghost" type="button" onClick={closeDetail}>Close</button>
            </div>
          </div>

          {detailError && <div className="error-banner" role="alert">{detailError}</div>}

          {!details && detailLoading && <p className="jobs-detail__muted">Reading the stored job…</p>}
          {!details && !detailLoading && !detailError && (
            <p className="jobs-detail__muted">This job is not in the open project.</p>
          )}

          {details && (
            <div className="jobs-detail__body">
              <div className="jobs-detail__grid">
                <DetailRow label="Status" value={<span className={`status-badge status-badge--job-${details.status}`}>{renderJobStatus(details.status)}</span>} />
                <DetailRow label="Task" value={jobTypeLabel(details.jobType)} />
                <DetailRow label="Created" value={formatJobTimestamp(details.createdAtMs)} />
                <DetailRow label="Updated" value={formatJobTimestamp(details.updatedAtMs)} />
                <DetailRow label="Attempts" value={`${details.attemptCount} / ${details.maxAttempts}`} />
                <DetailRow label="Progress" value={formatJobProgress(details.progress)} />
                <DetailRow label="Error code" value={details.errorCode} />
                <DetailRow label="Error" value={details.errorMessage} />
              </div>

              {material && materialState && (
                <div className="jobs-detail__material">
                  <h4>Material &amp; texture job</h4>
                  <div className={`jobs-detail__state jobs-detail__state--${materialState.tone}`}>
                    <strong>{materialState.label}</strong>
                    <p>{materialState.detail}</p>
                  </div>

                  <div className="jobs-detail__grid">
                    <DetailRow label="Prompt" value={material.prompt ? <em>{material.prompt}</em> : "No prompt recorded"} />
                    <DetailRow label="Source model" value={<code>{material.sourceAssetId}</code>} />
                    <DetailRow label="Mode" value={material.mode === "ai_generate" ? "AI texture generation" : "Texture image applied locally"} />
                    <DetailRow label="Provider" value={material.providerId ? `${material.providerId}${material.providerModel ? ` · ${material.providerModel}` : ""}` : "No provider recorded"} />
                    <DetailRow label="Billing" value={materialBillingLabel(material)} />
                    <DetailRow label="Provider task" value={material.providerTaskId ? <code>{material.providerTaskId}</code> : "No task id recorded"} />
                    <DetailRow label="Submission" value={material.submissionState ?? "Not attempted"} />
                    <DetailRow label="Remote state" value={material.remoteState} />
                    <DetailRow label="Cancellation" value={material.cancelState} />
                    <DetailRow label="Recovery" value={material.recoveryState} />
                    <DetailRow label="Credits" value={material.consumedCredits === null ? "Not reported by the provider" : `${material.consumedCredits} credits`} />
                    <DetailRow label="Processing stage" value={material.processingStage} />
                    <DetailRow label="Output asset" value={material.outputAssetId ? <code>{material.outputAssetId}</code> : "None yet"} />
                    <DetailRow label="Output file" value={material.outputGlbPath ? <code>{material.outputGlbPath}</code> : null} />
                    <DetailRow label="Blender log" value={material.blenderLogPath ? <code>{material.blenderLogPath}</code> : null} />
                    <DetailRow label="Report" value={material.reportPath ? <code>{material.reportPath}</code> : null} />
                    <DetailRow label="Generated maps" value={material.generatedMaps.length > 0 ? material.generatedMaps.join(", ") : "None recorded"} />
                    {staged && (
                      <DetailRow
                        label="Staged provider files"
                        value={
                          material.stagedFiles.length === 0
                            ? "None on disk"
                            : [staged.model.length > 0 ? `model: ${staged.model.join(", ")}` : null, staged.maps.length > 0 ? `maps: ${staged.maps.join(", ")}` : null, staged.other.length > 0 ? `other: ${staged.other.join(", ")}` : null]
                                .filter(Boolean)
                                .join(" · ")
                        }
                      />
                    )}
                  </div>

                  {material.submissionState === "unknown" && (
                    <div className="jobs-detail__warning" role="alert">
                      <strong>Submission outcome unknown</strong>
                      <p>{AMBIGUOUS_SUBMISSION_GUIDANCE}</p>
                    </div>
                  )}
                  {material.cancelState === "refused" && (
                    <div className="jobs-detail__warning" role="alert">
                      <strong>Meshy is still generating this task</strong>
                      <p>The local job stopped, but Meshy refused the cancellation because generation had started. It may still finish and bill.</p>
                    </div>
                  )}

                  {canRecoverMaterialJob(material) ? (
                    <div className="jobs-detail__recovery">
                      <button className="btn btn--primary" type="button" disabled={recovering} onClick={() => void handleRecover()}>
                        {recovering ? "Recovering…" : recoveryActionLabel(material)}
                      </button>
                      <p>{RECOVERY_EXPLANATION}</p>
                    </div>
                  ) : material.providerTaskId ? (
                    <p className="jobs-detail__muted">
                      {material.outputAssetId
                        ? "This job already produced an asset, so there is nothing to recover. Approve or reject it in Material & Texture."
                        : "Recovery is not offered for this job in its current state."}
                    </p>
                  ) : null}
                </div>
              )}

              {video && (
                <div className="jobs-detail__material">
                  <h4>Blender video</h4>
                  <div className="jobs-detail__grid">
                    <DetailRow label="Source asset" value={<code>{video.sourceAssetId}</code>} />
                    <DetailRow label="Animation" value={video.mode} />
                    <DetailRow label="Quality preset" value={video.preset} />
                    <DetailRow
                      label="Resolution"
                      value={video.width && video.height ? `${video.width} × ${video.height}` : "Not rendered yet"}
                    />
                    <DetailRow label="Frame rate" value={video.fps ? `${video.fps} fps` : null} />
                    <DetailRow label="Frames" value={video.frames ? String(video.frames) : null} />
                    <DetailRow
                      label="Duration"
                      value={video.durationMs ? `${(video.durationMs / 1000).toFixed(1)} s` : null}
                    />
                    <DetailRow label="Stage" value={video.stage} />
                    <DetailRow label="Output file" value={video.outputPath ? <code>{video.outputPath}</code> : null} />
                    <DetailRow
                      label="File size"
                      value={video.bytes ? `${(video.bytes / 1024).toFixed(1)} KB` : null}
                    />
                    <DetailRow label="Report" value={video.reportPath ? <code>{video.reportPath}</code> : null} />
                    <DetailRow label="Render log" value={video.logPath ? <code>{video.logPath}</code> : null} />
                    {video.errorCode && (
                      <DetailRow label="Error" value={`${video.errorCode}: ${video.errorMessage ?? ""}`} />
                    )}
                  </div>
                  {video.stage === "completed" && video.outputPath && (
                    <video
                      className="jobs-detail__video"
                      controls
                      src={convertFileSrc(video.outputPath)}
                      aria-label="Rendered video"
                    />
                  )}
                </div>
              )}

              {details.events.length > 0 && (
                <div className="jobs-detail__events">
                  <h4>Timeline</h4>
                  <ul>
                    {details.events.slice(-12).map((event) => (
                      <li key={event.eventId}>
                        <span>{formatJobTimestamp(event.createdAtMs)}</span>
                        <strong>{event.eventType}</strong>
                        {event.fromStatus && event.toStatus && <em>{event.fromStatus} → {event.toStatus}</em>}
                        {event.message && <p>{event.message}</p>}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          )}
        </section>
      )}
    </section>
  );
}
