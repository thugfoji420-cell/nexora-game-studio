import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import {
  authorizeValidationBypass,
  getExecutionPlan,
  listExecutionPlans,
  orchestrateGoal,
} from "./orchestrator";

describe("orchestration bindings", () => {
  beforeEach(() => invoke.mockReset());

  it("plans through the canonical command without sending a provider of its own", async () => {
    invoke.mockResolvedValue({ planId: "plan-1" });
    await orchestrateGoal("generate an image of a crate");
    expect(invoke.mock.calls).toEqual([
      ["orchestrate_goal", { goal: "generate an image of a crate", policy: null }],
    ]);
  });

  it("reads the persisted plan instead of rebuilding it in the UI", async () => {
    invoke.mockResolvedValue({ planId: "plan-1", tasks: [] });
    await getExecutionPlan("plan-1");
    expect(invoke.mock.calls).toEqual([["get_execution_plan", { planId: "plan-1" }]]);
  });

  it("lists plans newest first with no implicit limit", async () => {
    invoke.mockResolvedValue([]);
    await listExecutionPlans();
    expect(invoke.mock.calls).toEqual([["list_execution_plans", { limit: null }]]);
  });

  it("surfaces a denied bypass verbatim so the UI cannot pretend it was allowed", async () => {
    const denied = {
      decision: "Denied" as const,
      code: "mandatory_check_cannot_be_bypassed",
      detail: "approval_checkpoint protects a user decision",
    };
    invoke.mockResolvedValue(denied);
    const decision = await authorizeValidationBypass(
      "approval_checkpoint",
      "convenience",
      "local-user",
    );
    expect(decision).toEqual(denied);
    expect(invoke.mock.calls).toEqual([
      [
        "authorize_validation_bypass",
        { rule: "approval_checkpoint", reason: "convenience", actor: "local-user" },
      ],
    ]);
  });
});
