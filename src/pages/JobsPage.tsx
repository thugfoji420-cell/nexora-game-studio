import { useEffect, useRef, useState } from "react";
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
import type { DiagnosticFailureMode, JobInfo } from "../types/core";

const POLL_INTERVAL_MS = 1000;

const formatTimestamp = (timestamp: number | null): string =>
  timestamp === null ? "Not yet" : new Date(timestamp).toLocaleString();

const isNoProjectError = (error: unknown): boolean =>
  presentJobServiceError(error).toLowerCase().includes("no project open");

export function JobsPage() {
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [noProject, setNoProject] = useState(false);
  const [error, setError] = useState("");
  const [durationMs, setDurationMs] = useState(1000);
  const [failureMode, setFailureMode] = useState<DiagnosticFailureMode>("none");
  const [maxAttempts, setMaxAttempts] = useState(1);
  const [creating, setCreating] = useState(false);
  const [pendingJobId, setPendingJobId] = useState<string | null>(null);
  const requestVersion = useRef(0);

  useEffect(() => {
    let mounted = true;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const poll = async () => {
      const version = ++requestVersion.current;
      let keepPolling = true;
      try {
        const nextJobs = await listJobs();
        if (mounted && version === requestVersion.current) {
          setJobs(nextJobs);
          setNoProject(false);
          setError("");
        }
      } catch (nextError) {
        if (mounted && version === requestVersion.current) {
          if (isNoProjectError(nextError)) {
            keepPolling = false;
            setNoProject(true);
            setJobs([]);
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
    } catch (nextError) {
      setError(presentJobServiceError(nextError));
    } finally {
      setPendingJobId(null);
    }
  };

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

  return (
    <section className="jobs-page">
      <div className="jobs-toolbar">
        <div>
          <div className="panel-label">SAFE DIAGNOSTIC CONTROLS</div>
          <h2>Job Monitor</h2>
          <p>Run bounded delay jobs to verify queue, retry, failure, and cancellation behavior.</p>
        </div>
        <form className="diagnostic-job-form" onSubmit={handleCreate}>
          <label>Duration (ms)<input type="number" min="10" max="60000" value={durationMs} onChange={(event) => setDurationMs(event.currentTarget.valueAsNumber)} required /></label>
          <label>Outcome<select value={failureMode} onChange={(event) => setFailureMode(event.currentTarget.value as DiagnosticFailureMode)}><option value="none">Success</option><option value="retryable">Retryable failure</option><option value="permanent">Permanent failure</option></select></label>
          <label>Max attempts<input type="number" min="1" max="5" value={maxAttempts} onChange={(event) => setMaxAttempts(event.currentTarget.valueAsNumber)} required /></label>
          <button className="btn btn--primary" type="submit" disabled={creating}>{creating ? "Starting..." : "Run diagnostic"}</button>
        </form>
      </div>

      {error && <div className="error-banner" role="alert">{error}</div>}

      <div className="jobs-panel">
        {loading ? (
          <div className="loading-placeholder">Loading jobs...</div>
        ) : jobs.length === 0 ? (
          <div className="empty-state empty-state--inline"><div className="empty-state__glyph">JOB</div><p>No jobs have been created for this project.</p></div>
        ) : (
          <div className="jobs-table-wrap">
            <table className="jobs-table">
              <thead><tr><th>Job</th><th>Status</th><th>Progress</th><th>Attempts</th><th>Resources</th><th>Timeline</th><th aria-label="Actions" /></tr></thead>
              <tbody>
                {jobs.map((job) => {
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
                  return (
                    <tr key={job.jobId}>
                      <td><strong>{job.jobType === "model3d.generate" ? "3D Generation" : job.jobType === "hunyuan.generate" ? "3D Generation (Hunyuan3D)" : job.jobType}</strong> <code title={job.jobId}>{job.jobId}</code>{failure && <span className="job-failure">{failure}</span>}{waitReason && <span className="job-wait-reason" title={waitReason}>{waitReason}</span>}<span className={`job-routing job-routing--${routing.tone}`} title={routing.title}>{routing.label}</span></td>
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
                      <td className="job-timestamps"><span>Created {formatTimestamp(job.createdAtMs)}</span><span>Updated {formatTimestamp(job.updatedAtMs)}</span></td>
                      <td className="job-actions">{canCancelJob(job) && <button className="btn btn--secondary" type="button" disabled={pending} onClick={() => void handleAction(job, "cancel")}>Cancel</button>}{canRetryJob(job) && <button className="btn btn--secondary" type="button" disabled={pending} title={retryHint(job)} onClick={() => void handleAction(job, "retry")}>{retryLabel(job)}</button>}{canDeleteJob(job) && <button className="btn btn--secondary" type="button" disabled={pending} onClick={() => void handleDelete(job)}>Delete</button>}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </section>
  );
}
