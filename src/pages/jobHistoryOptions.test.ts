import { describe, expect, it } from "vitest";
import type { MaterialTextureResult } from "../types/materialTexture";
import {
  AMBIGUOUS_SUBMISSION_GUIDANCE,
  DEFAULT_JOB_FILTERS,
  canRecoverMaterialJob,
  jobCategoryOf,
  jobTypeLabel,
  matchesJobFilters,
  materialBillingLabel,
  materialJobState,
  readSelectedJobId,
  recoveryActionLabel,
  stagedFileGroups,
  writeSelectedJobId,
} from "./jobHistoryOptions";

const result = (overrides: Partial<MaterialTextureResult> = {}): MaterialTextureResult => ({
  jobId: "job-1",
  status: "failed",
  processingStage: "provider_generating",
  sourceAssetId: "asset-1",
  textureAssetId: null,
  outputAssetId: null,
  mode: "ai_generate",
  prompt: "weathered oak crate",
  style: "realistic",
  resolution: 1024,
  quality: "standard",
  appliedMaps: [],
  missingMaps: [],
  generatedMaps: [],
  providerId: "cloud.meshy",
  providerModel: "meshy-5",
  providerTaskId: null,
  providerCategory: "paid_cloud",
  providerIsPaid: true,
  recoveryAvailable: false,
  stagedFiles: [],
  providerResolution: 2048,
  deliveredResolution: null,
  consumedCredits: null,
  submissionState: "accepted",
  submissionAtMs: 1,
  remoteState: "IN_PROGRESS",
  cancelState: null,
  recoveryState: null,
  geometryCheck: null,
  uv: null,
  uvMethod: null,
  outputGlbPath: null,
  blenderLogPath: null,
  reportPath: null,
  errorCode: null,
  errorMessage: null,
  createdAtMs: 1,
  completedAtMs: null,
  ...overrides,
});

describe("persistent job history", () => {
  it("classifies persisted job types", () => {
    expect(jobCategoryOf("material.texture")).toBe("material");
    expect(jobCategoryOf("image.generate")).toBe("image");
    expect(jobCategoryOf("video.generate")).toBe("video");
    expect(jobCategoryOf("hunyuan.generate")).toBe("model3d");
    expect(jobCategoryOf("something.new")).toBe("other");
    expect(jobTypeLabel("material.texture")).toBe("Material & texture");
    expect(jobTypeLabel("hunyuan.generate")).toBe("3D generation (Hunyuan3D)");
  });

  it("filters by category, state and query without hiding anything by default", () => {
    const job = { jobId: "3f0d4c1e-aaaa", jobType: "material.texture", status: "failed" };
    expect(matchesJobFilters(job, DEFAULT_JOB_FILTERS)).toBe(true);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, category: "material" })).toBe(true);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, category: "image" })).toBe(false);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, status: "failed" })).toBe(true);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, status: "completed" })).toBe(false);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, query: "3F0D" })).toBe(true);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, query: "texture" })).toBe(true);
    expect(matchesJobFilters(job, { ...DEFAULT_JOB_FILTERS, query: "video" })).toBe(false);
  });

  it("keeps the selected job across navigation and restart", () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    };
    expect(readSelectedJobId(storage)).toBeNull();
    writeSelectedJobId(storage, "job-42");
    expect(readSelectedJobId(storage)).toBe("job-42");
    writeSelectedJobId(storage, null);
    expect(readSelectedJobId(storage)).toBeNull();
    expect(readSelectedJobId(null)).toBeNull();
  });

  it("reports an interrupted paid task as recovery-required", () => {
    const state = materialJobState(
      result({ providerTaskId: "task-9", recoveryAvailable: true }),
    );
    expect(state.label).toBe("Recovery required");
    expect(state.tone).toBe("warn");
    expect(canRecoverMaterialJob(result({ recoveryAvailable: true }))).toBe(true);
    // An asset already exists: nothing to reattach to.
    expect(
      canRecoverMaterialJob(result({ recoveryAvailable: true, outputAssetId: "asset-2" })),
    ).toBe(false);
    // No task id: recovery cannot look anything up.
    expect(canRecoverMaterialJob(result({ recoveryAvailable: false }))).toBe(false);
  });

  it("never lets an unknown submission look recoverable or rejected", () => {
    const state = materialJobState(
      result({ submissionState: "unknown", providerTaskId: null }),
    );
    expect(state.label).toBe("Submission outcome unknown");
    expect(state.tone).toBe("error");
    expect(canRecoverMaterialJob(result({ submissionState: "unknown" }))).toBe(false);
    expect(AMBIGUOUS_SUBMISSION_GUIDANCE).toContain("may still have accepted");
  });

  it("keeps cancellation states honest", () => {
    expect(materialJobState(result({ cancelState: "refused" })).label).toContain("still running");
    expect(materialJobState(result({ cancelState: "confirmed" })).label).toContain("confirmed");
    expect(materialJobState(result({ cancelState: "local_only" })).label).toContain(
      "before submission",
    );
  });

  it("labels a recovered asset as awaiting review, not approved", () => {
    const state = materialJobState(result({ outputAssetId: "asset-3", status: "failed" }));
    expect(state.label).toBe("Output ready for review");
    expect(state.detail).toContain("waiting for approval");
  });

  it("classifies paid and free output from the recorded provider only", () => {
    expect(materialBillingLabel(result())).toBe("Paid cloud · cloud.meshy");
    expect(
      materialBillingLabel(
        result({ providerCategory: "local", providerIsPaid: false, providerId: null }),
      ),
    ).toBe("Free · local Blender material");
    expect(
      materialBillingLabel(
        result({ providerCategory: "unknown", providerIsPaid: false, providerId: null }),
      ),
    ).toBe("Not recorded");
  });

  it("describes the recovery action without implying a new generation", () => {
    expect(recoveryActionLabel(result({ remoteState: "SUCCEEDED" }))).toContain("finished");
    expect(recoveryActionLabel(result({ remoteState: "IN_PROGRESS" }))).toContain("existing");
  });

  it("groups staged provider files by kind", () => {
    expect(stagedFileGroups(["provider_model.glb", "base_color.png", "normal.PNG", "note.txt"])).toEqual({
      model: ["provider_model.glb"],
      maps: ["base_color.png", "normal.PNG"],
      other: ["note.txt"],
    });
  });
});
