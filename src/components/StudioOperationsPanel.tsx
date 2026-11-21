import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  canCancelJob,
  canRetryJob,
  formatJobProgress,
  listJobs,
  presentJobFailure,
  renderJobStatus,
  requestJobCancellation,
  retryJob,
} from "../services/jobs";
import type { JobInfo } from "../types/core";
import { SmartTaskCard } from "./SmartTaskCard";

/** One implemented cloud image adapter, as reported by the backend contract. */
interface AdapterContract {
  providerId: string;
  displayName: string;
  model: string;
  credentialEnv: string;
  credentialConfigured: boolean;
  status: string;
  statusLabel: string;
  cost: string;
}

/**
 * The Dashboard's operational control centre.
 *
 * Everything here is read from the backend and every control calls a real
 * command: image jobs with their true state, cancellation and (only when the
 * backend says it is safe) retry, plus the implemented cloud adapters and the
 * evidence behind their status. Nothing renders a placeholder result, a
 * fabricated percentage or a "Ready" badge for a provider that has never
 * produced an image.
 */
export function StudioOperationsPanel() {
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [adapters, setAdapters] = useState<AdapterContract[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  /** Job ids the backend says are genuinely recoverable (identity + adapter). */
  const [recoverable, setRecoverable] = useState<string[]>([]);

  const refresh = useCallback(async () => {
    try {
      const next = await listJobs();
      setJobs(next.filter((job) => job.jobType === "image.generate"));
    } catch {
      // A failed read must never blank the panel into invented state.
    }
    try {
      setRecoverable(await invoke<string[]>("recoverable_image_jobs"));
    } catch {
      setRecoverable([]);
    }
    try {
      setAdapters(await invoke<AdapterContract[]>("image_adapter_contract"));
    } catch {
      // Older builds may not expose the contract.
    }
  }, []);

  useEffect(() => {
    // Restart recovery: reattach persisted remote jobs by querying their status
    // (bounded, read-only, never a new generation), then show the result.
    void invoke<number>("recover_remote_jobs")
      .then((count) => {
        if (count > 0) setNotice(`Recovered ${count} remote job(s) by status query.`);
      })
      .catch(() => undefined)
      .finally(() => void refresh());
    const interval = window.setInterval(() => void refresh(), 5000);
    return () => window.clearInterval(interval);
  }, [refresh]);

  const cancel = async (jobId: string) => {
    if (busy) return;
    setBusy(jobId);
    try {
      await requestJobCancellation(jobId);
      // Local stop and remote cancellation are different facts. The backend
      // reports what the provider actually answered, including "unsupported".
      const remote = await invoke<{ state: string; label: string }>(
        "cancel_image_job_remote",
        { jobId },
      );
      setNotice(`Local job stopped. Remote: ${remote.label}`);
    } catch (error) {
      setNotice(String(error));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  // Read-only: asks the provider what happened to the existing remote job. It
  // never submits a generation, so it cannot bill or duplicate a paid image.
  const reconcile = async (jobId: string) => {
    if (busy) return;
    setBusy(jobId);
    try {
      const result = await invoke<{ state: string; label: string }>(
        "reconcile_image_job_remote",
        { jobId },
      );
      setNotice(`Remote status: ${result.label}`);
    } catch (error) {
      setNotice(String(error));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  // Recovery downloads an existing remote result and registers it as a real
  // asset awaiting approval. It never submits a generation.
  const recover = async (jobId: string) => {
    if (busy) return;
    setBusy(jobId);
    try {
      const result = await invoke<{
        state: string;
        label: string;
        assetId?: string | null;
      }>("recover_image_job_remote", { jobId });
      setNotice(
        result.assetId
          ? `Recovered image as asset ${result.assetId}: ${result.label}`
          : `Recovery: ${result.label}`,
      );
    } catch (error) {
      setNotice(String(error));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  const retry = async (jobId: string) => {
    if (busy) return;
    setBusy(jobId);
    try {
      await retryJob(jobId);
      // The backend either restarted the job or refused it; the notice says which
      // actually happened rather than leaving the click without feedback.
      setNotice(`Retry requested for image job ${jobId.slice(0, 8)}…`);
    } catch (error) {
      setNotice(String(error));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  return (
    <>
      <SmartTaskCard />
      <details className="home-status-card studio-status-card-3d studio-operations">
      <summary className="home-status-card__header">
        <span className="home-status-card__title">ACTIVE JOBS &amp; RECOVERY</span>
        <span className="status-row__value">
          <button
            type="button"
            className="btn btn--secondary"
            onClick={(event) => {
              event.preventDefault();
              void refresh();
            }}
          >
            Refresh
          </button>
        </span>
      </summary>
      {/* Every image job is listed, not just the newest four: a finished or
          failed job is exactly what a user comes to the Dashboard to inspect,
          and hiding it made completed output and cancellation evidence
          unreachable. The card scrolls instead. */}
      <div
        className="home-status-card__body"
        style={{ maxHeight: 460, overflowY: "auto" }}
      >
        {jobs.length === 0 ? (
          <p className="status-row__label">
            No image jobs yet. Start one from the prompt box; results appear here without
            leaving the Dashboard.
          </p>
        ) : (
          jobs.map((job) => {
            const ambiguous = job.errorCode === "IMAGE_SUBMISSION_UNKNOWN";
            // An ambiguous paid submission is not an ordinary failure: the
            // provider may have accepted and billed it, so it must be labelled
            // as needing review and must never offer Retry.
            const ambiguityLabel = ambiguous
              ? "Paid submission needs review: the provider may have accepted this job. No retry is offered."
              : null;
            const failure = presentJobFailure(job) ?? job.errorMessage;
            return (
              <div
                className="status-row"
                key={job.jobId}
                data-job-id={job.jobId}
                data-ambiguous={ambiguous ? "true" : undefined}
                style={{ alignItems: "flex-start" }}
              >
                <span
                  className="status-row__label"
                  style={{ flexDirection: "column", alignItems: "flex-start", gap: 4 }}
                >
                  {ambiguityLabel ? (
                    <span className="badge badge--warning">{ambiguityLabel}</span>
                  ) : null}
                  <span>
                    <span className="status-indicator">
                      <span
                        className={`status-indicator__dot ${
                          job.status === "failed"
                            ? "status-indicator--idle"
                            : "status-indicator--ready"
                        }`}
                      />
                      {renderJobStatus(job.status)}
                      {job.status === "running" ? ` · ${formatJobProgress(job.progress)}` : ""}
                    </span>
                  </span>
                  {ambiguous ? (
                    <small style={{ opacity: 0.85 }}>
                      Submission unknown — the paid provider may have billed this request. It was
                      not resubmitted; reconcile it in the provider dashboard before retrying.
                    </small>
                  ) : failure ? (
                    <small style={{ opacity: 0.85 }}>{failure}</small>
                  ) : null}
                </span>
                <span className="status-row__value" style={{ gap: 6 }}>
                  {canCancelJob(job) && (
                    <button
                      type="button"
                      className="btn btn--secondary"
                      disabled={busy === job.jobId}
                      onClick={() => void cancel(job.jobId)}
                    >
                      Cancel
                    </button>
                  )}
                  {job.status === "completed" && recoverable.includes(job.jobId) && (
                    <button
                      type="button"
                      className="btn btn--secondary"
                      title="Download this completed cloud result and register it as an asset"
                      disabled={busy === job.jobId}
                      onClick={() => void recover(job.jobId)}
                    >
                      Recover image
                    </button>
                  )}
                  {(job.status === "running" || job.status === "failed") && (
                    <button
                      type="button"
                      className="btn btn--secondary"
                      title="Query the provider about this job without generating anything"
                      disabled={busy === job.jobId}
                      onClick={() => void reconcile(job.jobId)}
                    >
                      Reconcile
                    </button>
                  )}
                  {canRetryJob(job) && !ambiguous && (
                    <button
                      type="button"
                      className="btn btn--secondary"
                      disabled={busy === job.jobId}
                      onClick={() => void retry(job.jobId)}
                    >
                      Retry
                    </button>
                  )}
                </span>
              </div>
            );
          })
        )}
        {adapters.map((adapter) => (
          <div className="status-row" key={adapter.providerId}>
            <span className="status-row__label" title={adapter.model}>
              {adapter.displayName}
            </span>
            <span className="status-row__value">
              <span
                className={`badge ${adapter.credentialConfigured ? "badge--warning" : "badge--neutral"}`}
                title={`${adapter.model} · ${adapter.credentialEnv}`}
              >
                {adapter.credentialConfigured
                  ? "Configured, not live-verified"
                  : "Transport tested, not live-verified"}
              </span>
            </span>
          </div>
        ))}
        <p className="status-row__label" style={{ opacity: 0.75 }}>
          Paid providers run only with their own credential and cloud consent. Advanced controls
          stay in their workspaces; monitoring and job control live here.
        </p>
        {notice ? <p className="status-row__label">{notice}</p> : null}
      </div>
      </details>
    </>
  );
}
