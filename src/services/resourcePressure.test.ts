import { describe, expect, it } from "vitest";

import {
  admissionLabel,
  admissionTone,
  commitLine,
  confidenceLabel,
  cpuLine,
  estimateLines,
  formatMib,
  formatPercent,
  gpuLine,
  memoryLine,
  presentPressureError,
  pressureLabel,
  pressureTone,
  primaryGpu,
  queueLabel,
  queueTone,
  snapshotAgeLabel,
  taskLabel,
  type AdmissionState,
  type GpuPressure,
  type ResourceSnapshot,
} from "./resourcePressure";

const gpu = (overrides: Partial<GpuPressure> = {}): GpuPressure => ({
  name: "NVIDIA GeForce RTX 3050",
  vendor: "nvidia",
  dedicatedTotalMib: 4_096,
  dedicatedUsedMib: 1_024,
  dedicatedFreeMib: 3_072,
  sharedTotalMib: null,
  sharedUsedMib: null,
  utilizationPercent: null,
  level: "normal",
  source: "nvidia_smi",
  confidence: "reported",
  error: null,
  ...overrides,
});

const snapshot = (overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot => ({
  schemaVersion: 1,
  capturedAtMs: 1_800_000_000_000,
  ageMs: 3_000,
  stale: false,
  memory: {
    totalMib: 16_000,
    availableMib: 6_000,
    usedMib: 10_000,
    pressurePercent: 62,
    level: "normal",
    source: "global_memory_status",
    confidence: "reported",
    error: null,
  },
  commit: {
    usedMib: 22_000,
    limitMib: 41_000,
    headroomMib: 19_000,
    pressurePercent: 53,
    level: "normal",
    source: "global_memory_status",
    confidence: "reported",
    error: null,
  },
  gpus: [gpu()],
  cpu: {
    model: "Intel Core i7-11800H",
    logicalCount: 16,
    utilizationPercent: null,
    level: "unknown",
    source: "none",
    confidence: "unknown",
  },
  engines: [],
  busyEngines: [],
  activeJobs: 0,
  heavyWorkActive: false,
  confidence: "reported",
  errors: [],
  ...overrides,
});

describe("resource pressure presentation", () => {
  it("labels pressure levels and never paints unknown green", () => {
    expect(pressureLabel("normal")).toBe("Normal");
    expect(pressureLabel("critical")).toBe("Critical");
    expect(pressureLabel("unknown")).toBe("Unknown");
    expect(pressureTone("normal")).toBe("good");
    expect(pressureTone("moderate")).toBe("warning");
    expect(pressureTone("critical")).toBe("bad");
    expect(pressureTone("unknown")).toBe("muted");
  });

  it("labels advisory admissions and queue states separately", () => {
    const states: AdmissionState[] = [
      "safe",
      "safe_with_warning",
      "wait_for_resources",
      "blocked",
      "unknown",
      "already_running",
      "unsupported",
    ];
    expect(states.map(admissionLabel)).toEqual([
      "Safe to admit",
      "Safe with warning",
      "Wait for resources",
      "Blocked",
      "Unknown",
      "Already running",
      "Not implemented",
    ]);
    expect(admissionTone("unknown")).toBe("muted");
    expect(admissionTone("wait_for_resources")).toBe("bad");
    expect(queueLabel("ready_for_review")).toBe("Ready for review");
    expect(queueTone("waiting_for_resources")).toBe("warning");
    expect(queueTone("cancelled")).toBe("muted");
  });

  it("formats measurements with units and says Unknown when absent", () => {
    expect(formatMib(4_096)).toBe("4 GB");
    expect(formatMib(1_536)).toBe("1.5 GB");
    expect(formatMib(512)).toBe("512 MB");
    expect(formatMib(null)).toBe("Unknown");
    expect(formatPercent(53)).toBe("53%");
    expect(formatPercent(null)).toBe("Unknown");
    expect(memoryLine(snapshot().memory)).toBe(
      "9.77 GB used of 15.63 GB · 5.86 GB free",
    );
    expect(commitLine(snapshot().commit)).toContain("headroom");
    expect(gpuLine(gpu())).toContain("4 GB");
    expect(cpuLine(snapshot().cpu)).toBe("Utilization not measured yet");
  });

  it("keeps shared memory and missing VRAM distinct from dedicated memory", () => {
    const integrated = gpu({
      name: "Intel UHD",
      dedicatedTotalMib: null,
      dedicatedUsedMib: null,
      dedicatedFreeMib: null,
      sharedTotalMib: 8_000,
      sharedUsedMib: 1_000,
      source: "windows_cim",
      confidence: "estimated",
    });
    const value = snapshot({ gpus: [integrated] });
    expect(primaryGpu(value)).toBeNull();
    expect(gpuLine(integrated)).toBe("Dedicated VRAM not reported");
    const mixed = snapshot({ gpus: [integrated, gpu()] });
    expect(primaryGpu(mixed)?.name).toBe("NVIDIA GeForce RTX 3050");
  });

  it("labels estimate confidence and reports unknown values as Unknown", () => {
    expect(confidenceLabel("reported")).toBe("measured/reported");
    expect(confidenceLabel("estimated")).toBe("estimated");
    expect(confidenceLabel("unknown")).toBe("unknown");
    const lines = estimateLines({
      ramMib: null,
      commitMib: null,
      vramMib: null,
      confidence: "unknown",
      sources: [],
      missingInputs: ["engine footprint"],
      explanation: "No footprint is known.",
    });
    expect(lines).toEqual([
      "RAM Unknown",
      "Commit Unknown",
      "VRAM Unknown",
      "Confidence unknown",
    ]);
  });

  it("describes snapshot freshness without claiming a live reading", () => {
    expect(snapshotAgeLabel(snapshot({ ageMs: 400 }))).toBe("just now");
    expect(snapshotAgeLabel(snapshot({ ageMs: 4_000 }))).toBe("4 s ago");
    expect(snapshotAgeLabel(snapshot({ ageMs: 20_000, stale: true }))).toBe(
      "20 s old — stale",
    );
  });

  it("maps task labels and turns a failed load into a sentence", () => {
    expect(taskLabel("text_to_3d")).toBe("Text to 3D");
    expect(taskLabel("prompt_generation")).toBe("Prompt generation");
    expect(presentPressureError("timed out")).toBe("timed out");
    expect(presentPressureError(undefined)).toBe(
      "Resource information could not be loaded.",
    );
  });
});
