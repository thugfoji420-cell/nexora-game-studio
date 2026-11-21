import { describe, expect, it } from "vitest";
import {
  overrideRefusal,
  parsePersistedTask,
  pickImageCheckpoint,
  planMatchesGoal,
  type ModelChoice,
  type RoutingDecision,
} from "./dashboardTaskState";

const choice: ModelChoice = {
  source: "local",
  providerId: "local.a1111",
  model: "stable-diffusion",
  label: "Local Automatic1111 / ComfyUI",
  reason: "local engine",
};

const decision: RoutingDecision = {
  goal: "A weathered medieval treasure chest",
  taskKind: "image",
  candidates: [choice],
  selected: choice,
  providerId: "local.a1111",
  model: "stable-diffusion",
  evidence: ["local image engine enabled"],
  routingReason: "local image engine enabled",
  requiresConfirmation: false,
  executable: true,
  executableProvider: "local.a1111",
  executionPath: "image job — local generation engine",
  selectionIsAdvisory: false,
  executionRoute: null,
  unsupportedReason: null,
  overrideApplied: false,
};

const record = {
  goal: "A weathered medieval treasure chest",
  selected: choice,
  decision,
  started: {
    jobId: "job-1",
    status: "completed",
    taskKind: "image",
    providerId: "local.a1111",
    model: "stable-diffusion",
    goal: "A weathered medieval treasure chest",
    summary: null,
    filesWritten: [],
    stepsUsed: null,
    errorMessage: null,
  },
  resultAssetIds: ["asset-1", "asset-2"],
  approvedIds: ["asset-1"],
  rejectedIds: ["asset-2"],
};

describe("parsePersistedTask", () => {
  it("restores the plan, model choice, run and approvals", () => {
    const restored = parsePersistedTask(JSON.stringify(record));
    expect(restored).not.toBeNull();
    expect(restored?.decision?.goal).toBe(decision.goal);
    expect(restored?.decision?.executable).toBe(true);
    expect(restored?.selected).toEqual(choice);
    expect(restored?.started?.jobId).toBe("job-1");
    expect(restored?.approvedIds).toEqual(["asset-1"]);
    expect(restored?.rejectedIds).toEqual(["asset-2"]);
  });

  it("keeps a started task even when the stored plan is malformed", () => {
    const restored = parsePersistedTask(
      JSON.stringify({ ...record, decision: { goal: 42 } }),
    );
    expect(restored?.decision).toBeNull();
    expect(restored?.started?.jobId).toBe("job-1");
  });

  it("restores a pre-plan record without inventing one", () => {
    const restored: ReturnType<typeof parsePersistedTask> = parsePersistedTask(
      JSON.stringify({
        goal: "old goal",
        providerOverride: "",
        started: null,
        resultAssetIds: ["asset-9"],
      }),
    );
    expect(restored?.goal).toBe("old goal");
    expect(restored?.decision).toBeNull();
    expect(restored?.resultAssetIds).toEqual(["asset-9"]);
  });

  it("refuses records without a goal and unreadable JSON", () => {
    expect(parsePersistedTask(null)).toBeNull();
    expect(parsePersistedTask("not json")).toBeNull();
    expect(parsePersistedTask(JSON.stringify({ started: record.started }))).toBeNull();
  });
});

describe("planMatchesGoal", () => {
  it("only matches the goal the plan was made for", () => {
    expect(planMatchesGoal(decision, decision.goal)).toBe(true);
    expect(planMatchesGoal(decision, `  ${decision.goal} `)).toBe(true);
    expect(planMatchesGoal(decision, "A different goal")).toBe(false);
    expect(planMatchesGoal(null, decision.goal)).toBe(false);
  });
});

describe("overrideRefusal", () => {
  it("explains a refused override instead of substituting a model", () => {
    const refused = { ...decision, overrideApplied: false, executable: false };
    expect(overrideRefusal(refused, choice)).toContain("not available");
  });

  it("says nothing when the override was applied or nothing was chosen", () => {
    expect(overrideRefusal({ ...decision, overrideApplied: true }, choice)).toBeNull();
    expect(overrideRefusal(decision, null)).toBeNull();
    expect(overrideRefusal(null, choice)).toBeNull();
  });
});

describe("pickImageCheckpoint", () => {
  const available = [
    "v1-5-pruned-emaonly.safetensors",
    "Juggernaut-XI-byRunDiffusion-Lightning.safetensors",
  ];

  it("keeps a still-installed previous selection", () => {
    expect(pickImageCheckpoint(available, null, "Juggernaut-XI-byRunDiffusion-Lightning")).toBe(
      "Juggernaut-XI-byRunDiffusion-Lightning",
    );
  });

  it("falls back to the configured default when the previous one is gone", () => {
    expect(pickImageCheckpoint(available, "v1-5-pruned-emaonly.safetensors", "removed-model")).toBe(
      "v1-5-pruned-emaonly.safetensors",
    );
  });

  it("matches titles with hash suffixes and extensions", () => {
    expect(
      pickImageCheckpoint(available, "v1-5-pruned-emaonly.safetensors [6ce0161689]", null),
    ).toBe("v1-5-pruned-emaonly.safetensors");
  });

  it("never invents a model when the engine lists none", () => {
    expect(pickImageCheckpoint([], "v1-5-pruned-emaonly.safetensors", null)).toBe("");
  });
});
