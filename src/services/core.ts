import { invoke } from "@tauri-apps/api/core";
import type { RoutingPreferences } from "../types/routing";
import type { AppInfo, AppSettings, CreateProjectResult, EngineProjectScope, ProjectDiagnosis, ProjectInfo, ProjectLockDiagnosis, ProjectRecoveryAction, ProjectRecoveryOption, RecentProjectInfo } from "../types/core";

export const getAppInfo = () => invoke<AppInfo>("get_app_info");

export const loadSettings = () => invoke<AppSettings>("load_settings");

export const saveSettings = (settings: AppSettings) =>
  invoke<AppSettings>("save_settings", { settings });

/** Phase 2A.22 — persist the user's explicit routing preferences. */
export const saveRoutingPreferences = (preferences: RoutingPreferences) =>
  invoke<RoutingPreferences>("save_routing_preferences", { preferences });

export const getLogLocation = () => invoke<string>("get_log_location");

export const createProject = (root: string, name: string, scope?: EngineProjectScope) =>
  invoke<CreateProjectResult>("create_project", { root, name, engineScope: scope ?? null });

export const openProject = (
  root: string,
  scope?: EngineProjectScope,
  recoveries?: ProjectRecoveryAction[],
  forceUnlockConfirmation?: string,
) =>
  invoke<CreateProjectResult>("open_project", {
    root,
    engineScope: scope ?? null,
    recoveries: recoveries ?? null,
    forceUnlockConfirmation: forceUnlockConfirmation ?? null,
  });

/** Read-only: why can't this root be opened, and which repairs would fix it? */
export const diagnoseProjectOpen = (root: string) =>
  invoke<ProjectDiagnosis>("project_open_diagnose", { root });

export const closeProject = () =>
  invoke<boolean>("close_project");

export const getCurrentProject = () =>
  invoke<ProjectInfo | null>("get_current_project");

/** Per-project self-edit opt-out: false = this repo never self-edits (no
 *  automatic self-fix loop, no Fix card). Persisted in the project manifest
 *  so the choice follows the repo across restarts. */
export const setProjectAutoSelfEdit = (enabled: boolean) =>
  invoke<boolean>("set_project_auto_self_edit", { enabled });

export const getRecentProjects = () =>
  invoke<RecentProjectInfo[]>("get_recent_projects");

export const archiveProject = (root: string) =>
  invoke<boolean>("archive_project", { root });

export const deleteProject = (root: string) =>
  invoke<boolean>("delete_project", { root });

/** Pure: what the operator must know about the lock the diagnosis reported.
 *  The backend classifies the lock; the UI must not collapse "another machine"
 *  into "a session on this machine". */
const lockTakeoverRisk = (lock: ProjectLockDiagnosis): string => {
  if (lock.state === "unverifiable") {
    const host = lock.host ?? "another host";
    return `The lock was written by ${host} pid ${lock.pid ?? "unknown"} on another host, so this session cannot prove its owner has exited. Only continue if you know that session ended — displacing a live session can corrupt the project.`;
  }
  if (lock.state === "corrupt") {
    return "The lock content could not be verified, and a corrupt lock is never taken over automatically. Only continue if you know no other session is using this project — displacing a live session can corrupt the project.";
  }
  const where = lock.host ? ` on ${lock.host}` : "";
  return `The lock is held by pid ${lock.pid ?? "unknown"}${where}. Only continue if that session is gone — taking over a live session can corrupt the project.`;
};

/** Pure: one line naming who holds the project, in the backend's terms. */
const lockSummary = (lock: ProjectLockDiagnosis): string => {
  if (lock.state === "unverifiable") {
    return `This project's lock was written by ${lock.host ?? "another machine"} (pid ${lock.pid ?? "unknown"}) and cannot be verified on this machine.`;
  }
  if (lock.state === "corrupt") {
    return "This project's lock file is unreadable, so its holder cannot be verified.";
  }
  return `Another Nexora session holds this project (pid ${lock.pid ?? "unknown"}). Close that session (or quit Nexora) before opening it here: a live session releases its lock when it closes, and it cannot be taken over while it is running.`;
};

/**
 * Pure: one user-facing repair choice per primary problem, in the safest
 * order. A blocked lock is folded into every repair (the open needs it), and
 * gets its own "take over" option only when nothing else is broken.
 */
export const openRecoveryOptions = (diagnosis: ProjectDiagnosis): ProjectRecoveryOption[] => {
  const lockBlocks = diagnosis.lock?.blocking === true;
  // A takeover may travel with a repair only when the backend actually offers
  // one. An unreadable (`unavailable`) lock blocks the open but cannot be
  // displaced; a repair that carried force_unlock would run and then fail
  // closed with a message about a takeover the user never got.
  const takeoverOffered = diagnosis.recoveries.includes("force_unlock");
  const withUnlock = (actions: ProjectRecoveryAction[]): ProjectRecoveryAction[] =>
    takeoverOffered && lockBlocks && !actions.includes("force_unlock") ? [...actions, "force_unlock"] : actions;

  const options: ProjectRecoveryOption[] = [];
  if (diagnosis.recoveries.includes("restore_manifest")) {
    options.push({
      action: "restore_manifest",
      actions: withUnlock(["restore_manifest"]),
      label: "Restore project file",
      detail: diagnosis.recoverableProjectId
        ? `Rebuilds nexora.project.json from the database — project id ${diagnosis.recoverableProjectId} is kept, so existing assets stay linked.`
        : "Rebuilds nexora.project.json from the database so existing assets stay linked.",
      danger: false,
    });
  }
  if (diagnosis.recoveries.includes("reset_database")) {
    options.push({
      action: "reset_database",
      actions: withUnlock(["reset_database"]),
      label: "Start a fresh database",
      detail: "The old database is archived aside (never deleted) and an empty one takes its place. Assets recorded in the old database will not appear.",
      danger: true,
    });
  }
  const fileRepair = diagnosis.recoveries.includes("restore_manifest") || diagnosis.recoveries.includes("reset_database");
  if (diagnosis.recoveries.includes("force_unlock") && !fileRepair) {
    options.push({
      action: "force_unlock",
      actions: ["force_unlock"],
      label: "Take over the lock and open",
      detail: diagnosis.lock
        ? lockTakeoverRisk(diagnosis.lock)
        : "The lock holder could not be verified. Taking over a live session can corrupt the project.",
      danger: true,
    });
  }
  // A takeover is authorized for the lock the diagnosis showed, and nothing
  // else: the identity travels with the option the user picked.
  return options.map((option) => {
    const lock = diagnosis.lock;
    if (!lock || !option.actions.includes("force_unlock")) return option;
    // A repair that carries a takeover does two destructive things at once:
    // it displaces the lock before it touches the files. Say so in the option
    // and mark it dangerous — a "safe" looking manifest restore that silently
    // takes over a live session is the one repair nobody expects to be risky.
    const bundled = option.action !== "force_unlock";
    return {
      ...option,
      confirmation: lock.confirmation,
      danger: option.danger || bundled,
      detail: bundled
        ? `${option.detail} The project lock must be taken over first: ${lockTakeoverRisk(lock)}`
        : option.detail,
    };
  });
};

/** Pure: short human summary of what is actually wrong with the project. */
export const projectDiagnosisSummary = (diagnosis: ProjectDiagnosis): string => {
  const problems: string[] = [];
  if (!diagnosis.manifestPresent) problems.push("The project file (nexora.project.json) is missing.");
  else if (!diagnosis.manifestOk) problems.push("The project file (nexora.project.json) is damaged.");
  if (!diagnosis.databasePresent) problems.push("The project database (nexora.db) is missing.");
  else if (!diagnosis.databaseOk) problems.push("The project database (nexora.db) is damaged.");
  if (diagnosis.lock?.blocking) problems.push(lockSummary(diagnosis.lock));
  return problems.join(" ");
};

export const presentProjectError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "Project operation failed.";
};

export const getSkipRuntimeStartup = () =>
  invoke<boolean>("get_skip_runtime_startup");

export const setSkipRuntimeStartup = (enabled: boolean) =>
  invoke<boolean>("set_skip_runtime_startup", { enabled });
