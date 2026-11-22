import { useCallback, useEffect, useState } from "react";
import { ExecutionPlanGraph } from "./ExecutionPlanGraph";
import {
  getExecutionPlan,
  listExecutionPlans,
  syncExecutionPlan,
  type ExecutionPlan,
} from "../services/orchestrator";

/**
 * The Dashboard's view of the newest persisted plan.
 *
 * It reads the same tables the backend advances. Refresh is observation only:
 * `sync_execution_plan` copies job state onto tasks and never submits work, so
 * pressing it repeatedly cannot create a second job.
 */
export function ExecutionPlanPanel() {
  const [plan, setPlan] = useState<ExecutionPlan | null>(null);
  const [loading, setLoading] = useState(true);
  const [syncing, setSyncing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (synchronize: boolean) => {
    try {
      const summaries = await listExecutionPlans(10);
      const latest = summaries[0];
      if (!latest) {
        setPlan(null);
        setError(null);
        return;
      }
      const next = synchronize
        ? await syncExecutionPlan(latest.planId)
        : await getExecutionPlan(latest.planId);
      setPlan(next);
      setError(null);
    } catch (nextError) {
      setError(
        nextError instanceof Error ? nextError.message : String(nextError),
      );
    }
  }, []);

  useEffect(() => {
    let alive = true;
    void (async () => {
      await load(false);
      if (alive) setLoading(false);
    })();
    return () => {
      alive = false;
    };
  }, [load]);

  const refresh = async () => {
    setSyncing(true);
    await load(true);
    setSyncing(false);
  };

  return (
    <section className="jobs-panel execution-plan-panel">
      <div className="jobs-toolbar">
        <div>
          <div className="panel-label">EXECUTION PLAN</div>
          <p className="jobs-hint">
            The persisted plan the Smart Brain is executing, with real job state.
          </p>
        </div>
        <button
          className="btn btn--ghost btn--sm"
          type="button"
          onClick={() => void refresh()}
          disabled={syncing || loading}
        >
          {syncing ? "Synchronizing…" : "Synchronize"}
        </button>
      </div>
      <ExecutionPlanGraph plan={plan} loading={loading} error={error} />
    </section>
  );
}
