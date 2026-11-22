import { describe, expect, it } from "vitest";
import { canSubmitSmartBrainImage, smartBrainStageLabel, stageForJobStatus } from "./smartBrainImageState";

describe("stageForJobStatus", () => {
  it("keeps a queued job queued instead of implying a finished image", () => {
    expect(stageForJobStatus("queued")).toBe("queued");
    expect(smartBrainStageLabel("queued")).toBe("Queued");
  });

  it("maps real terminal statuses honestly", () => {
    expect(stageForJobStatus("running")).toBe("running");
    expect(stageForJobStatus("completed")).toBe("completed");
    expect(stageForJobStatus("failed")).toBe("failed");
    expect(stageForJobStatus("cancelled")).toBe("failed");
  });

  it("never reports an unknown or missing status as completed", () => {
    expect(stageForJobStatus(null)).toBe("running");
    expect(stageForJobStatus("weird")).toBe("running");
  });
});

describe("canSubmitSmartBrainImage", () => {
  it("blocks empty prompts", () => {
    expect(canSubmitSmartBrainImage("   ", false, "idle")).toBe(false);
  });

  it("blocks duplicate submissions while a job is in flight", () => {
    expect(canSubmitSmartBrainImage("a harbour", true, "idle")).toBe(false);
    expect(canSubmitSmartBrainImage("a harbour", false, "queued")).toBe(false);
    expect(canSubmitSmartBrainImage("a harbour", false, "running")).toBe(false);
  });

  it("allows a new request once the previous one finished", () => {
    expect(canSubmitSmartBrainImage("a harbour", false, "completed")).toBe(true);
    expect(canSubmitSmartBrainImage("a harbour", false, "failed")).toBe(true);
  });
});
