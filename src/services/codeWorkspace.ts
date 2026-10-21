import { invoke } from "@tauri-apps/api/core";

/** One suggested build/test command for the detected project type. */
export interface ProjectAction {
  label: string;
  command: string;
}

/** What kind of project is open and what can be built/tested from it. */
export interface ProjectTypeInfo {
  kinds: string[];
  actions: ProjectAction[];
  notes: string[];
}

/** Captured result of one approved command run. */
export interface CommandRunResult {
  command: string;
  exitCode: number | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
  truncated: boolean;
  spawnError: string | null;
  durationMs: number;
}

/** Detect the open project's type (web, android, flutter, rust, …) and the
 *  build/test commands that fit it. */
export const detectProjectType = (): Promise<ProjectTypeInfo> =>
  invoke<ProjectTypeInfo>("project_detect_type");

/** List the editable code files of the open project (same safety boundary the
 *  agent's file access uses). */
export const listProjectFiles = (): Promise<string[]> =>
  invoke<string[]>("project_list_files");

export const readProjectFile = (relPath: string): Promise<string> =>
  invoke<string>("project_read_file", { relPath });

export const writeProjectFile = (relPath: string, content: string): Promise<string> =>
  invoke<string>("project_write_file", { relPath, content });

/** Run one command in the project through the settings policy and the
 *  approval flow — the backend waits for `resolveCommandApproval` when the
 *  policy is "ask". */
export const runProjectCommand = (command: string): Promise<CommandRunResult> =>
  invoke<CommandRunResult>("run_project_command", { command });

/** Sentinel "command" of the Unity compile check. Unity compiles in its own
 *  Editor, so this check's verdict comes from the Unity console (Editor log),
 *  not from a shell command — the self-fix loop re-reads the console instead
 *  of executing it. */
export const UNITY_CHECK_COMMAND = "unity://console";

/** One compile error currently in the Unity console. */
export interface UnityCompileError {
  message: string;
  file: string | null;
  line: number | null;
}

/** The Unity console's verdict for the open Unity project. */
export interface UnityConsoleReport {
  logPath: string;
  /** Unity has this project open (Temp/UnityLockfile) — the console is live. */
  editorRunning: boolean;
  errors: UnityCompileError[];
  /** Bounded error text — the evidence the self-fix loop feeds the code agent. */
  output: string;
}

/** Current compile errors in the Unity console (Editor log): what a Unity
 *  recompile would show right now. */
export const readUnityConsoleErrors = (): Promise<UnityConsoleReport> =>
  invoke<UnityConsoleReport>("unity_console_errors");

/** What the Unity verification found — a fresh batchmode compile or the
 *  running Editor's console. */
export interface UnityVerifyReport {
  /** "compile" (fresh, trustworthy) or "console" (stale until the Editor
   *  recompiles). */
  source: string;
  logPath: string;
  editorPath: string;
  editorVersion: string;
  editorRunning: boolean;
  errors: UnityCompileError[];
  /** Bounded error text — the evidence the self-fix loop feeds the code agent. */
  output: string;
  /** One-line human verdict (which editor, how long). */
  detail: string;
  /** True when the verdict reflects a real compile or a confirmed Editor
   *  refresh after the automatic compile trigger. False = the console may be
   *  stale (the UI says so instead of blaming the fix). */
  refreshed: boolean;
  durationMs: number;
}

/** Verify the Unity project's compile state: a real batchmode compile with
 *  the installed Unity Editor (Unity Hub installs are discovered on disk)
 *  when no Editor has the project open, otherwise the running Editor's
 *  console (Editor log). */
export const verifyUnityCompile = (): Promise<UnityVerifyReport> =>
  invoke<UnityVerifyReport>("unity_verify");

/** What the URP upgrade step did to the Unity project manifest. */
export interface UnityUrpUpgradeReport {
  manifestPath: string;
  /** The URP version in the manifest after the step (added or already pinned). */
  packageVersion: string;
  /** True when the manifest actually changed (an existing pin is left alone). */
  changed: boolean;
  /** One-line human verdict for the step log. */
  detail: string;
}

/** Optional high-end graphics mode's manifest step: add the Universal Render
 *  Pipeline package to the discovered Unity project (idempotent — an existing
 *  URP dependency is left exactly as the user pinned it). */
export const enableUnityUrp = (): Promise<UnityUrpUpgradeReport> =>
  invoke<UnityUrpUpgradeReport>("unity_enable_urp");

/** What the one-click Open in Unity launcher did. */
export interface UnityOpenReport {
  /** "launched" (a fresh Editor was started on the project) or "focused"
   *  (an Editor already had the project open — its window was brought
   *  forward instead of starting a second instance on a locked project). */
  outcome: string;
  projectRoot: string;
  /** Editor executable that was started (empty when "focused"). */
  editorPath: string;
  editorVersion: string;
  /** One-line human verdict for the UI. */
  detail: string;
}

/** One-click launcher: open the generated Unity project in the Unity Editor
 *  (Unity Hub installs are discovered on disk; the project's exact version
 *  wins). An already-open Editor is focused instead of duplicated. Run
 *  `verifyUnityCompile` FIRST for a fresh batchmode verdict — the Editor
 *  locks the project once it has it open. */
export const openUnityProject = (): Promise<UnityOpenReport> =>
  invoke<UnityOpenReport>("unity_open_project");

export const presentCodeWorkspaceError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "The code workspace operation could not be completed.";
};
