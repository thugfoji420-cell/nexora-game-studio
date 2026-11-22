import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { ExecutionPlanGraph } from "./ExecutionPlanGraph";
import type { ExecutionPlan, PlanTask } from "../services/orchestrator";

function task(overrides: Partial<PlanTask> = {}): PlanTask {
  return {
    taskId: "plan-1:0",
    planId: "plan-1",
    position: 0,
    agent: "image",
    capability: "image",
    dependsOn: [],
    providerId: "local.a1111",
    model: null,
    state: "queued",
    attempts: 0,
    maxAttempts: 2,
    inputRefs: [],
    outputRefs: [],
    jobId: "job-1",
    jobType: "image.generate",
    errorKind: null,
    errorDetail: null,
    startedAtMs: null,
    finishedAtMs: null,
    ...overrides,
  };
}

function plan(tasks: PlanTask[]): ExecutionPlan {
  return {
    planId: "plan-1",
    projectId: "project-1",
    goal: "create a 3d model from this concept image",
    taskKind: "model3d",
    state: "queued",
    route: {
      capability: "model3d",
      providerId: "local.a1111",
      model: null,
      basis: "factory_method",
      reason: "Automatic1111 image generator: local AI",
      alternatives: [],
      decisionAuthority: "orchestrator",
      readiness: null,
    },
    tasks,
    createdAtMs: 1,
    updatedAtMs: 2,
  };
}

describe("ExecutionPlanGraph", () => {
  it("shows the real persisted task states and never upgrades a queued task", () => {
    const markup = renderToStaticMarkup(
      <ExecutionPlanGraph plan={plan([task()])} />,
    );
    expect(markup).toContain("create a 3d model from this concept image");
    expect(markup).toContain("Queued");
    expect(markup).toContain("job-1");
    expect(markup).toContain("local.a1111");
    expect(markup).not.toContain("Completed");
    expect(markup).not.toContain("100%");
  });

  it("renders dependencies from the persisted graph, not from order", () => {
    const second = task({
      taskId: "plan-1:1",
      position: 1,
      agent: "model3d",
      capability: "model3d",
      dependsOn: ["plan-1:0"],
      state: "planned",
      jobId: null,
    });
    const markup = renderToStaticMarkup(<ExecutionPlanGraph plan={plan([task(), second])} />);
    expect(markup).toContain("after image (image)");
    expect(markup).toContain("Planned");
  });

  it("surfaces a waiting-for-approval gate and its reason", () => {
    const gate = task({
      agent: "quality",
      capability: "quality",
      state: "waiting_for_approval",
      inputRefs: ["approval:model3d_final"],
      jobId: null,
      providerId: null,
    });
    const markup = renderToStaticMarkup(<ExecutionPlanGraph plan={plan([gate])} />);
    expect(markup).toContain("Waiting for approval");
    expect(markup).toContain("approval:model3d_final");
  });

  it("shows a classified failure verbatim", () => {
    const failed = task({
      state: "failed",
      errorKind: "provider_unavailable",
      errorDetail: "Automatic1111 is not listening",
    });
    const markup = renderToStaticMarkup(<ExecutionPlanGraph plan={plan([failed])} />);
    expect(markup).toContain("provider_unavailable");
    expect(markup).toContain("Automatic1111 is not listening");
  });

  it("has truthful loading, empty and error states", () => {
    expect(renderToStaticMarkup(<ExecutionPlanGraph plan={null} loading />)).toContain(
      "Loading the persisted execution plan",
    );
    expect(renderToStaticMarkup(<ExecutionPlanGraph plan={null} />)).toContain(
      "No execution plan yet",
    );
    expect(
      renderToStaticMarkup(
        <ExecutionPlanGraph plan={null} error="execution plan read failed" />,
      ),
    ).toContain("execution plan read failed");
  });

  it("renders a large plan without dropping tasks", () => {
    const tasks = Array.from({ length: 40 }, (_, index) =>
      task({
        taskId: `plan-1:${index}`,
        position: index,
        dependsOn: index === 0 ? [] : [`plan-1:${index - 1}`],
      }),
    );
    const markup = renderToStaticMarkup(<ExecutionPlanGraph plan={plan(tasks)} />);
    expect(markup.match(/data-task-id=/g)?.length).toBe(40);
  });
});
