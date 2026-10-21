import { invoke } from "@tauri-apps/api/core";

// Frontend wrapper for the Rust `maintenance_*` commands: git checkpoints for
// the self-coding maintenance loop and the one-click rollback. The backend
// only ever resets to commits it created (the `nexora-maintenance:` marker),
// so the rollback button cannot target arbitrary history.

/** A git checkpoint commit taken before a self-fix attempt. */
export interface MaintenanceCheckpoint {
  sha: string;
  parentSha: string | null;
  label: string;
  createdAtMs: number;
  root: string;
}

/** Result of a one-click rollback to a checkpoint. */
export interface MaintenanceRollback {
  sha: string;
  label: string;
  restored: boolean;
  detail: string;
}

/** Record the open project's current state as a checkpoint commit. */
export const createMaintenanceCheckpoint = (label: string): Promise<MaintenanceCheckpoint> =>
  invoke<MaintenanceCheckpoint>("maintenance_checkpoint", { label });

/** Recent checkpoints of the open project, newest first. */
export const listMaintenanceCheckpoints = (limit = 20): Promise<MaintenanceCheckpoint[]> =>
  invoke<MaintenanceCheckpoint[]>("maintenance_list_checkpoints", { limit });

/** One-click rollback: hard-reset the project to a previous checkpoint. */
export const rollbackToCheckpoint = (sha: string): Promise<MaintenanceRollback> =>
  invoke<MaintenanceRollback>("maintenance_rollback", { sha });

/** One post-run auto-check result (Build / Test / Lint …) of a code-agent run. */
export interface CheckRecord {
  label: string;
  command: string;
  ok: boolean;
  failure?: string | null;
}

/** The fix run the Autopilot self-fix watch wants started right now. Carries
 *  every check of the last run (green + red) — the loop re-runs all of them
 *  after each attempt, so a fix that breaks a green check is caught. */
export interface PendingSelfFix {
  runId: string;
  checks: CheckRecord[];
  /** Which automatic pass to run: 1 = first, 2 = the single backoff retry
   *  (Rust `maintenance::PendingSelfFix.pass`). */
  pass: number;
}

/** Record one run's post-run auto-checks (the Autopilot self-fix watch data). */
export const recordCodeAgentChecks = (runId: string, checks: CheckRecord[]): Promise<void> =>
  invoke<void>("record_code_agent_checks", { runId, checks });

/** The last code run's red auto-checks, or null when nothing needs fixing. */
export const selfFixPending = (): Promise<PendingSelfFix | null> =>
  invoke<PendingSelfFix | null>("self_fix_pending");
