import { jobWaitLabel, jobWaitReason, type JobWaitState } from "../services/jobs";

/**
 * Why a queued job is not moving, next to its status badge.
 *
 * A job parked behind a provider's quota window is `queued` with `progress = 0`
 * on purpose: the row already carries `not_before_ms` (when it resumes) and the
 * provider's own message. Rendered anywhere a job shows status and percent, so a
 * parked job says when it retries instead of reading as a stalled 0% row.
 *
 * Renders nothing for a job with no gate, so callers can place it beside every
 * tracker without conditionals of their own.
 */
export function JobWait({ job }: { job?: JobWaitState | null }) {
  if (!job || job.status !== "queued") return null;
  const when = jobWaitLabel(job);
  const why = jobWaitReason(job);
  if (!when && !why) return null;
  return (
    <>
      {when && <small className="job-wait">{when}</small>}
      {why && (
        <small className="job-wait-reason" title={why}>
          {why}
        </small>
      )}
    </>
  );
}
