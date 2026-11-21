import { beforeEach, describe, expect, it, vi } from "vitest";
import type { JobInfo } from "../types/core";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  canCancelJob,
  canDeleteJob,
  canRetryJob,
  createDiagnosticJob,
  deleteJob,
  formatJobProgress,
  getJobDetails,
  jobRoutingBadge,
  jobWaitLabel,
  jobWaitReason,
  listJobs,
  presentJobFailure,
  presentJobServiceError,
  renderJobStatus,
  isHunyuanJob,
  requestJobCancellation,
  retryHint,
  retryJob,
  retryLabel,
} from "./jobs";

const job = (overrides: Partial<JobInfo> = {}): JobInfo => ({
  jobId: "job-1",
  jobType: "diagnostic.delay",
  status: "queued",
  createdAtMs: 1,
  updatedAtMs: 1,
  startedAtMs: null,
  completedAtMs: null,
  progress: 0,
  attemptCount: 0,
  maxAttempts: 2,
  errorCode: null,
  errorMessage: null,
  cancellationRequested: false,
  payloadVersion: 1,
  retryable: false,
  ...overrides,
});

describe("job routing evidence badge", () => {
  it("marks a job with a recorded decision, including the selection", () => {
    const badge = jobRoutingBadge({
      routingDecision: {
        state: "recorded",
        decisionId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60",
        selection: "recommended",
      },
    });
    expect(badge.label).toBe("ROUTING RECORDED");
    expect(badge.tone).toBe("recorded");
    expect(badge.title).toContain("RECOMMENDED");
    expect(badge.title).toContain("0192f1c9");
  });

  it("calls a job with no decision history, not a failure", () => {
    const badge = jobRoutingBadge({ routingDecision: { state: "none", decisionId: null, selection: null } });
    expect(badge.label).toBe("NO ROUTING RECORD");
    expect(badge.title).toContain("not a failed recommendation");
  });

  it("never reports an unreadable record as legacy", () => {
    const badge = jobRoutingBadge({ routingDecision: { state: "unknown", decisionId: null, selection: null } });
    expect(badge.label).toBe("ROUTING UNKNOWN");
    expect(badge.tone).toBe("unknown");
    expect(badge.title).toContain("could not be read");
  });

  it("treats an older payload without the field as unknown", () => {
    expect(jobRoutingBadge({}).label).toBe("ROUTING UNKNOWN");
  });
});

describe("jobs service", () => {
  beforeEach(() => invoke.mockReset());

  it("only offers deletion for finished jobs", () => {
    expect(canDeleteJob(job({ status: "completed" }))).toBe(true);
    expect(canDeleteJob(job({ status: "failed" }))).toBe(true);
    expect(canDeleteJob(job({ status: "cancelled" }))).toBe(true);
    expect(canDeleteJob(job({ status: "queued" }))).toBe(false);
    expect(canDeleteJob(job({ status: "running" }))).toBe(false);
  });

  it("uses the exact Tauri command contracts", async () => {
    invoke.mockResolvedValue(undefined);
    const input = { durationMs: 500, failureMode: "retryable" as const, maxAttempts: 3 };

    await createDiagnosticJob(input);
    await listJobs();
    await getJobDetails("job-1");
    await requestJobCancellation("job-1");
    await retryJob("job-1");
    await deleteJob("job-1");

    expect(invoke.mock.calls).toEqual([
      ["create_diagnostic_job", { input }],
      ["list_jobs"],
      ["get_job_details", { jobId: "job-1" }],
      ["request_job_cancellation", { jobId: "job-1" }],
      ["retry_job", { jobId: "job-1" }],
      ["delete_job", { jobId: "job-1" }],
    ]);
  });

  it("renders every job status", () => {
    expect((["queued", "running", "completed", "failed", "cancelled"] as const).map(renderJobStatus)).toEqual([
      "Queued", "Running", "Completed", "Failed", "Cancelled",
    ]);
  });

  it("formats progress as a bounded whole percentage", () => {
    expect(formatJobProgress(-20)).toBe("0%");
    expect(formatJobProgress(49.6)).toBe("50%");
    expect(formatJobProgress(140)).toBe("100%");
    expect(formatJobProgress(Number.NaN)).toBe("0%");
  });

  it("allows cancellation only for active jobs without an existing request", () => {
    expect(canCancelJob(job())).toBe(true);
    expect(canCancelJob(job({ status: "running" }))).toBe(true);
    expect(canCancelJob(job({ cancellationRequested: true }))).toBe(false);
    expect(canCancelJob(job({ status: "completed" }))).toBe(false);
  });

  it("allows retry only for eligible failures below the attempt cap", () => {
    expect(canRetryJob(job({ status: "failed", retryable: true, maxAttempts: 4 }))).toBe(true);
    expect(canRetryJob(job({ status: "failed", retryable: false }))).toBe(false);
    expect(canRetryJob(job({ status: "failed", retryable: true, maxAttempts: 5 }))).toBe(false);
    expect(canRetryJob(job({ status: "running", retryable: true }))).toBe(false);
  });

  it("retries a failed 3D generation as a new job, not a spent re-queue", () => {
    const failed3d = job({
      jobType: "hunyuan.generate",
      status: "failed",
      retryable: true,
      maxAttempts: 1,
      attemptCount: 1,
    });
    // The one-attempt budget is spent, but a 3D retry is a NEW request, so it
    // stays available and says what it will do.
    expect(isHunyuanJob(failed3d)).toBe(true);
    expect(canRetryJob(failed3d)).toBe(true);
    expect(retryLabel(failed3d)).toBe("Retry (new generation)");
    expect(retryHint(failed3d)).toContain("runs the GPU again");
    expect(retryHint(failed3d)).toContain("keeps its spent attempt");

    // An uncertain outcome — still running, cancelled, or not classified as a
    // retryable failure — never offers it.
    expect(canRetryJob({ ...failed3d, status: "running" })).toBe(false);
    expect(canRetryJob({ ...failed3d, cancellationRequested: true })).toBe(false);
    expect(canRetryJob({ ...failed3d, retryable: false })).toBe(false);

    // Other job types keep their bounded in-place requeue.
    const diagnostic = job({ status: "failed", retryable: true, maxAttempts: 4 });
    expect(canRetryJob(diagnostic)).toBe(true);
    expect(retryLabel(diagnostic)).toBe("Retry");
    expect(retryHint(diagnostic)).toBe("Queue this failed job again.");
  });

  it("names the reset time a parked job is waiting for", () => {
    // Built from local wall-clock parts: the label is for a person reading the
    // monitor, so it must not be a UTC instant.
    const reset = new Date(2026, 10, 16, 14, 30).getTime();
    expect(jobWaitLabel({ notBeforeMs: reset, errorCode: "IMAGE_QUOTA_WAITING" })).toBe(
      "waiting until 14:30 for provider quota",
    );
    expect(
      jobWaitLabel({ notBeforeMs: reset, errorCode: "VIDEO_QUOTA_WAITING" }),
    ).toBe("waiting until 14:30 for provider quota");
    expect(jobWaitLabel({ notBeforeMs: reset })).toBe("retries at 14:30");
    // Nothing scheduled: no line at all rather than a bogus time.
    expect(jobWaitLabel({ notBeforeMs: null, errorCode: "IMAGE_QUOTA_WAITING" })).toBeNull();
    expect(jobWaitLabel({})).toBeNull();
  });

  it("explains a parked job with the reason the row stored", () => {
    const reset = new Date(2026, 10, 16, 14, 30).getTime();
    const parked = job({
      status: "queued",
      notBeforeMs: reset,
      errorCode: "IMAGE_QUOTA_WAITING",
      errorMessage: "image provider failover exhausted: cloud.gemini (429 rate limited)",
    });
    expect(jobWaitReason(parked)).toBe(
      "image provider failover exhausted: cloud.gemini (429 rate limited)",
    );
    // Nothing stored, nothing claimed.
    expect(jobWaitReason(job({ status: "queued", notBeforeMs: reset }))).toBeNull();
    expect(jobWaitReason(job({ status: "queued", notBeforeMs: reset, errorMessage: "   " }))).toBeNull();
    // Only a gated row is waiting; a message on a running row is not a wait.
    expect(jobWaitReason(job({ status: "running", errorMessage: "old reason" }))).toBeNull();
    expect(jobWaitReason(job({ status: "queued", errorMessage: "no gate" }))).toBeNull();
  });

  it("presents job failures and service errors without losing useful detail", () => {
    expect(presentJobFailure(job())).toBeNull();
    expect(presentJobFailure(job({ status: "failed", errorCode: "DIAGNOSTIC", errorMessage: "Expected failure" }))).toBe("DIAGNOSTIC: Expected failure");
    expect(presentJobFailure(job({ status: "failed" }))).toBe("Job failed without error details.");
    expect(presentJobServiceError(new Error("offline"))).toBe("offline");
    expect(presentJobServiceError("no project open")).toBe("no project open");
    expect(presentJobServiceError({})).toBe("The job operation could not be completed.");
  });
});
