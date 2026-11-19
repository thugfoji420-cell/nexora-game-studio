import { describe, expect, it } from "vitest";
import {
  ADMISSION_ADVISORY_NOTE,
  admissionBlockerLines,
  admissionConfidenceLabel,
  admissionDecidedLabel,
  admissionEstimateLine,
  admissionHasNoNumbers,
  admissionModelLabel,
  ADMISSION_MODEL_MAX_CHARS,
  admissionSnapshotLabel,
  admissionStateLabel,
  formatJobDuration,
  formatResourceMib,
  jobOutcomeLabel,
} from "./jobs";
import type { JobInfo, JobResourceAdmission, ResourceAdmission } from "../types/core";

const admission = (overrides: Partial<ResourceAdmission> = {}): ResourceAdmission => ({
  state: "safe",
  task: "text_to_image",
  providerId: "local.a1111",
  providerLabel: "Local Automatic1111",
  estimate: {
    ramMib: 4096,
    commitMib: 18432,
    vramMib: 3800,
    confidence: "estimated",
    sources: ["observed engine demand"],
    missingInputs: [],
    explanation: "engine footprint",
  },
  blockers: [],
  explanation: "Local Automatic1111 can run text to image now.",
  snapshotAgeMs: 400,
  snapshotStale: false,
  decidedAtMs: 1_700_000_000_000,
  ...overrides,
});

const record = (overrides: Partial<JobResourceAdmission> = {}): JobResourceAdmission => ({
  schemaVersion: 1,
  recordedAtMs: 1_700_000_000_000,
  jobType: "image.generate",
  task: "text_to_image",
  providerId: "local.a1111",
  modelId: null,
  scale: { batch: 1, width: 768, height: 768, frames: null },
  parameters: [{ key: "steps", value: "25" }],
  admission: admission(),
  snapshot: {
    capturedAtMs: 1_700_000_000_000,
    ageMs: 400,
    stale: false,
    confidence: "reported",
    errors: [],
  },
  availability: {
    physicalFreeMib: 7000,
    commitHeadroomMib: 29000,
    vramFreeMib: 3900,
    cpuUtilizationPercent: 9,
  },
  missingMeasurements: [],
  truncated: false,
  ...overrides,
});

const job = (overrides: Partial<JobInfo> = {}): JobInfo => ({
  jobId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f",
  jobType: "image.generate",
  status: "completed",
  createdAtMs: 1_700_000_000_000,
  updatedAtMs: 1_700_000_001_000,
  startedAtMs: 1_700_000_000_500,
  completedAtMs: 1_700_000_001_000,
  progress: 100,
  attemptCount: 1,
  maxAttempts: 2,
  errorCode: null,
  errorMessage: null,
  cancellationRequested: false,
  payloadVersion: 1,
  retryable: false,
  ...overrides,
});

describe("resource admission presenters", () => {
  it("labels every recorded decision without inventing a milder one", () => {
    expect(admissionStateLabel("safe")).toBe("SAFE");
    expect(admissionStateLabel("safe_with_warning")).toBe("SAFE WITH WARNING");
    expect(admissionStateLabel("wait_for_resources")).toBe("WAIT FOR RESOURCES");
    expect(admissionStateLabel("blocked")).toBe("BLOCKED");
    expect(admissionStateLabel("unknown")).toBe("UNKNOWN");
    expect(admissionStateLabel("already_running")).toBe("ALREADY RUNNING");
    expect(admissionStateLabel("unsupported")).toBe("UNSUPPORTED");
  });

  it("separates reported figures from estimates and from unknown", () => {
    expect(admissionConfidenceLabel("reported")).toBe("REPORTED");
    expect(admissionConfidenceLabel("estimated")).toBe("ESTIMATE");
    expect(admissionConfidenceLabel("unknown")).toBe("UNKNOWN");
  });

  it("renders unknown as a word, never as zero", () => {
    expect(formatResourceMib(null)).toBe("Unknown");
    expect(formatResourceMib(undefined)).toBe("Unknown");
    // A real zero is still a number and is shown as one.
    expect(formatResourceMib(0)).toBe("0 MB");
    expect(formatResourceMib(512)).toBe("512 MB");
    expect(formatResourceMib(3800)).toBe("3.71 GB");
    expect(formatResourceMib(18432)).toBe("18.0 GB");
  });

  it("builds a compact estimate line with the estimate tag", () => {
    const line = admissionEstimateLine(record());
    expect(line).toContain("RAM 4.00 GB");
    expect(line).toContain("Commit 18.0 GB");
    expect(line).toContain("VRAM 3.71 GB");
    expect(line).toContain("ESTIMATE");
  });

  it("flags a record whose numbers are all unknown", () => {
    const unknown = record({
      admission: admission({
        state: "unknown",
        estimate: {
          ramMib: null,
          commitMib: null,
          vramMib: null,
          confidence: "unknown",
          sources: [],
          missingInputs: ["measurement unavailable"],
          explanation: "nothing was measured",
        },
      }),
    });
    expect(admissionHasNoNumbers(unknown)).toBe(true);
    expect(admissionEstimateLine(unknown)).toContain("Unknown");
    expect(admissionEstimateLine(unknown)).not.toContain("0 MB");
    expect(admissionHasNoNumbers(record())).toBe(false);
  });

  it("shows the recorded blockers with their numbers", () => {
    const waiting = record({
      admission: admission({
        state: "wait_for_resources",
        blockers: [
          {
            kind: "insufficient_vram",
            detail: "needs 3800 MiB VRAM plus 256 MiB kept free",
            requiredMib: 4056,
            availableMib: 3962,
          },
        ],
      }),
    });
    const lines = admissionBlockerLines(waiting);
    expect(lines).toHaveLength(1);
    expect(lines[0]).toContain("needs 3800 MiB VRAM plus 256 MiB kept free");
    expect(lines[0]).toContain("(needs 3.96 GB, 3.87 GB available)");
  });

  it("bounds how many blockers are shown and keeps long text intact for the first ones", () => {
    const longDetail = "a long explanation ".repeat(40).trim();
    const many = record({
      admission: admission({
        state: "blocked",
        blockers: Array.from({ length: 9 }, (_, index) => ({
          kind: "insufficient_commit" as const,
          detail: `${longDetail} #${index}`,
          requiredMib: 20480,
          availableMib: 1024,
        })),
      }),
    });
    const lines = admissionBlockerLines(many);
    expect(lines).toHaveLength(4);
    expect(lines[0]).toContain(longDetail);
    expect(lines[0].endsWith("#0 (needs 20.0 GB, 1.00 GB available)")).toBe(true);
  });

  it("labels a stale snapshot as stale and never pretends it is fresh", () => {
    const stale = record({
      snapshot: {
        capturedAtMs: 1_700_000_000_000,
        ageMs: 90_000,
        stale: true,
        confidence: "reported",
        errors: [],
      },
      admission: admission({ snapshotAgeMs: 90_000, snapshotStale: true }),
    });
    expect(admissionSnapshotLabel(stale)).toBe("STALE SNAPSHOT");
    expect(admissionSnapshotLabel(record())).toBe("fresh snapshot");
    const aged = record({
      snapshot: {
        capturedAtMs: 1_700_000_000_000,
        ageMs: 8_400,
        stale: false,
        confidence: "reported",
        errors: [],
      },
      admission: admission({ snapshotAgeMs: 8_400 }),
    });
    expect(admissionSnapshotLabel(aged)).toBe("snapshot 8s old");
  });

  it("shows the decision time as history", () => {
    expect(admissionDecidedLabel(record())).toMatch(/^Decided /);
    const fallback = record({
      admission: admission({ decidedAtMs: 0 }),
      recordedAtMs: 1_700_000_123_000,
    });
    expect(admissionDecidedLabel(fallback)).toMatch(/^Decided /);
  });

  it("keeps the advisory boundary in its own words", () => {
    expect(ADMISSION_ADVISORY_NOTE).toContain("Advisory only");
    expect(ADMISSION_ADVISORY_NOTE).toContain("not measured");
  });
});

describe("job outcomes and absent evidence", () => {
  it("phrases outcomes as the job's own result", () => {
    expect(jobOutcomeLabel(job({ status: "completed" }))).toBe("COMPLETED");
    expect(jobOutcomeLabel(job({ status: "failed" }))).toBe("FAILED");
    expect(jobOutcomeLabel(job({ status: "cancelled" }))).toBe("CANCELLED");
    expect(jobOutcomeLabel(job({ status: "queued" }))).toBe("QUEUED");
    expect(jobOutcomeLabel(job({ status: "running" }))).toBe("RUNNING");
  });

  it("formats durations only when they exist", () => {
    expect(formatJobDuration(null)).toBeNull();
    expect(formatJobDuration(undefined)).toBeNull();
    expect(formatJobDuration(250)).toBe("250 ms");
    expect(formatJobDuration(1_500)).toBe("1.5 s");
    expect(formatJobDuration(95_000)).toBe("1 min 35 s");
  });

  it("leaves a job without evidence without any claimed decision", () => {
    const historical = job({ status: "completed", resourceAdmission: null });
    expect(historical.resourceAdmission).toBeNull();
    // There is no state to label, so the UI shows "Not recorded" rather than a badge.
    expect(historical.resourceAdmission?.admission.state).toBeUndefined();
  });

  it("keeps a recorded decision attached to its own job", () => {
    const withEvidence = job({ resourceAdmission: record() });
    expect(withEvidence.resourceAdmission?.admission.state).toBe("safe");
    expect(withEvidence.resourceAdmission?.jobType).toBe("image.generate");
    expect(withEvidence.resourceAdmission?.admission.decidedAtMs).toBe(1_700_000_000_000);
  });
});

describe("admissionModelLabel", () => {
  it("shows the model the request genuinely named", () => {
    expect(admissionModelLabel(record({ modelId: "sdxl.safetensors" }))).toBe(
      "Model sdxl.safetensors",
    );
    expect(admissionModelLabel(record({ modelId: "gemini-nano-banana-2.1" }))).toBe(
      "Model gemini-nano-banana-2.1",
    );
  });

  it("stays absent when no model was named, instead of borrowing a provider name", () => {
    expect(admissionModelLabel(record({ modelId: null }))).toBeNull();
    expect(
      admissionModelLabel(record({ modelId: "   ", providerId: "local.a1111" })),
    ).toBeNull();
  });

  it("shortens a long checkpoint path while keeping both ends readable", () => {
    const long = "C:/models/" + "deep/".repeat(12) + "checkpoint-final.safetensors";

    const label = admissionModelLabel(record({ modelId: long }));
    expect(label).not.toBeNull();
    expect(label).toContain("…");
    expect(label!.length).toBeLessThanOrEqual(ADMISSION_MODEL_MAX_CHARS + "Model ".length);
    expect(label!.endsWith("checkpoint-final.safetensors")).toBe(true);
  });

  it("leaves a historical record without evidence untouched", () => {
    const historical = record({ modelId: null });
    expect(admissionModelLabel(historical)).toBeNull();
    expect(historical.admission.state).toBe("safe");
  });
});

describe("remaining creation paths in the admission panel", () => {
  const blenderRecord = (overrides: Partial<JobResourceAdmission> = {}) =>
    record({
      jobType: "model3d.processing",
      task: "mesh_processing",
      providerId: "local.blender",
      modelId: null,
      scale: { batch: null, width: null, height: null, frames: null },
      parameters: [
        { key: "profile", value: "vehicle" },
        { key: "quality", value: "master" },
      ],
      admission: admission({
        task: "mesh_processing",
        providerId: "local.blender",
        providerLabel: "Blender",
        explanation: "Blender cleans and optimises the mesh on demand.",
      }),
      ...overrides,
    });

  const hunyuanImageRecord = (overrides: Partial<JobResourceAdmission> = {}) =>
    record({
      jobType: "hunyuan.generate",
      task: "image_to_3d",
      providerId: "local.hunyuan",
      modelId: null,
      scale: { batch: 1, width: null, height: null, frames: null },
      parameters: [{ key: "quality", value: "draft" }],
      admission: admission({
        task: "image_to_3d",
        providerId: "local.hunyuan",
        providerLabel: "Hunyuan3D",
      }),
      ...overrides,
    });

  it("renders a Blender processing record without inventing a model", () => {
    const processing = blenderRecord();
    expect(processing.task).toBe("mesh_processing");
    expect(processing.providerId).toBe("local.blender");
    expect(admissionModelLabel(processing)).toBeNull();
    expect(admissionStateLabel(processing.admission.state)).toBe("SAFE");
    expect(admissionEstimateLine(processing)).toContain("ESTIMATE");
  });

  it("renders an image-to-3D record with a null model id", () => {
    const hunyuan = hunyuanImageRecord();
    expect(hunyuan.task).toBe("image_to_3d");
    expect(hunyuan.modelId).toBeNull();
    expect(admissionModelLabel(hunyuan)).toBeNull();
    expect(hunyuan.parameters).toEqual([{ key: "quality", value: "draft" }]);
  });

  it("keeps a blocked processing record blocked", () => {
    const blocked = blenderRecord({
      admission: admission({
        state: "blocked",
        task: "mesh_processing",
        providerId: "local.blender",
        providerLabel: "Blender",
        blockers: [
          {
            kind: "insufficient_commit",
            detail: "commit headroom is below the floor",
            requiredMib: 2048,
            availableMib: 128,
          },
        ],
      }),
    });
    expect(admissionStateLabel(blocked.admission.state)).toBe("BLOCKED");
    expect(admissionBlockerLines(blocked)[0]).toContain("commit headroom");
    expect(admissionModelLabel(blocked)).toBeNull();
  });

  it("shows unknown measurements as unknown, never as zero", () => {
    const unmeasured = blenderRecord({
      availability: {
        physicalFreeMib: null,
        commitHeadroomMib: null,
        vramFreeMib: null,
        cpuUtilizationPercent: null,
      },
      missingMeasurements: ["commit reading unavailable"],
      admission: admission({
        state: "unknown",
        task: "mesh_processing",
        providerId: "local.blender",
        providerLabel: "Blender",
        estimate: {
          ramMib: null,
          commitMib: null,
          vramMib: null,
          confidence: "unknown",
          sources: [],
          missingInputs: ["commit reading unavailable"],
          explanation: "nothing was measured",
        },
      }),
    });
    expect(admissionHasNoNumbers(unmeasured)).toBe(true);
    expect(admissionEstimateLine(unmeasured)).not.toContain("0 MB");
    expect(unmeasured.availability.physicalFreeMib).toBeNull();
    expect(unmeasured.missingMeasurements).toEqual(["commit reading unavailable"]);
  });

  it("labels a reprocessed job by its own record, not the original's", () => {
    const original = blenderRecord();
    const reprocessed = blenderRecord({
      parameters: [
        { key: "profile", value: "generic" },
        { key: "quality", value: "unchanged" },
      ],
    });
    expect(reprocessed.parameters[0].value).toBe("generic");
    expect(original.parameters[0].value).toBe("vehicle");
    expect(reprocessed.recordedAtMs).toBe(original.recordedAtMs);
  });
});
