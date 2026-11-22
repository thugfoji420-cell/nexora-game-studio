import type { ExecutionPlan, PlanTask, TaskState } from "../services/orchestrator";

/**
 * The persisted execution plan, as the backend recorded it.
 *
 * Every value shown here is read from `orchestration_plans` / `orchestration_tasks`
 * (through `get_execution_plan` / `sync_execution_plan`). This component never
 * derives progress, invents a job id or upgrades a state: a task that has only
 * been submitted is rendered `queued`, not done.
 */

const STATE_LABEL: Record<TaskState, string> = {
  planned: "Planned",
  queued: "Queued",
  running: "Running",
  waiting_for_provider: "Waiting for provider",
  waiting_for_approval: "Waiting for approval",
  retrying: "Retrying",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
};

const STATE_TONE: Record<TaskState, string> = {
  planned: "muted",
  queued: "info",
  running: "active",
  waiting_for_provider: "waiting",
  waiting_for_approval: "waiting",
  retrying: "waiting",
  completed: "ok",
  failed: "bad",
  cancelled: "muted",
};

function taskLine(task: PlanTask, tasks: PlanTask[]): string {
  if (task.dependsOn.length === 0) return "starts first";
  const names = task.dependsOn
    .map((id) => {
      const dependency = tasks.find((candidate) => candidate.taskId === id);
      return dependency ? `${dependency.agent} (${dependency.capability})` : id;
    })
    .join(", ");
  return `after ${names}`;
}

export function ExecutionPlanGraph({
  plan,
  loading = false,
  error = null,
}: {
  plan: ExecutionPlan | null;
  loading?: boolean;
  error?: string | null;
}) {
  if (loading) {
    return (
      <section className="execution-plan" aria-busy="true">
        <p className="execution-plan__muted">Loading the persisted execution plan…</p>
      </section>
    );
  }
  if (error) {
    return (
      <section className="execution-plan" role="alert">
        <h3>Execution plan unavailable</h3>
        <p className="execution-plan__error">{error}</p>
      </section>
    );
  }
  if (!plan) {
    return (
      <section className="execution-plan">
        <h3>No execution plan yet</h3>
        <p className="execution-plan__muted">
          A plan appears here once the Smart Brain has decomposed a request. Nothing is
          planned until you ask.
        </p>
      </section>
    );
  }

  return (
    <section className="execution-plan" aria-label="Execution plan">
      <header className="execution-plan__header">
        <div>
          <h3>{plan.goal}</h3>
          <p className="execution-plan__muted">
            {plan.taskKind} · {STATE_LABEL[plan.state]} · {plan.tasks.length} task
            {plan.tasks.length === 1 ? "" : "s"}
          </p>
        </div>
        <p className="execution-plan__route">
          {plan.route.providerId ?? "no provider bound"}
          {plan.route.model ? ` / ${plan.route.model}` : ""}
          <span className="execution-plan__muted"> · {plan.route.basis}</span>
        </p>
      </header>

      <p className="execution-plan__reason">{plan.route.reason}</p>

      <ol className="execution-plan__tasks">
        {plan.tasks
          .slice()
          .sort((a, b) => a.position - b.position)
          .map((task) => (
            <li
              key={task.taskId}
              className={`execution-plan__task execution-plan__task--${STATE_TONE[task.state]}`}
              data-task-id={task.taskId}
              data-state={task.state}
            >
              <div className="execution-plan__task-head">
                <span className="execution-plan__agent">{task.agent}</span>
                <span className="execution-plan__capability">{task.capability}</span>
                <span className={`execution-plan__state execution-plan__state--${STATE_TONE[task.state]}`}>
                  {STATE_LABEL[task.state]}
                </span>
              </div>
              <p className="execution-plan__muted">{taskLine(task, plan.tasks)}</p>
              {task.providerId ? (
                <p className="execution-plan__meta">
                  provider {task.providerId}
                  {task.model ? ` / ${task.model}` : ""}
                </p>
              ) : null}
              {task.jobId ? <p className="execution-plan__meta">job {task.jobId}</p> : null}
              {task.attempts > 0 ? (
                <p className="execution-plan__meta">
                  attempt {task.attempts} of {task.maxAttempts}
                </p>
              ) : null}
              {task.errorKind ? (
                <p className="execution-plan__error">
                  {task.errorKind}
                  {task.errorDetail ? `: ${task.errorDetail}` : ""}
                </p>
              ) : null}
              {task.state === "waiting_for_approval" && task.inputRefs.length > 0 ? (
                <p className="execution-plan__meta">waiting on {task.inputRefs.join(", ")}</p>
              ) : null}
              {task.outputRefs.length > 0 ? (
                <p className="execution-plan__meta">output {task.outputRefs.join(", ")}</p>
              ) : null}
            </li>
          ))}
      </ol>
    </section>
  );
}
