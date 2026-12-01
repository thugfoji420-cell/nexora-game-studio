// Close-project fail-closed state.
//
// `close_project` can fail after the backend has already taken the project out
// of its current-project slot: the lock release is refused (Stage 24.8's seam
// proves the path) and the IPC rejects. The window used to keep presenting the
// project as normally open, because App only cleared its state on success — and
// a second click then reached a backend with nothing open, whose `Ok(false)` was
// announced as "Project closed." These helpers keep the two sides consistent
// without weakening the lock contract: the UI mirrors what the backend did,
// records why, and never reports a close that did not happen.

import { presentProjectError } from "../services/core";
import type { ProjectInfo } from "../types/core";

/** A close that failed, kept so the window can explain it and offer recovery. */
export interface CloseFailure {
  root: string;
  name: string;
  message: string;
}

/** Same path comparison the rest of the app uses (case- and separator-insensitive). */
export const normalizeRoot = (root: string): string =>
  root.replace(/[\\/]+/g, "/").replace(/\/+$/, "").toLowerCase();

/** Record what failed, for the project that was being closed. */
export const closeFailureOf = (error: unknown, project: ProjectInfo): CloseFailure => ({
  root: project.root,
  name: project.manifest.name,
  message: presentProjectError(error),
});

/**
 * Mirror the backend's post-close state: this session no longer holds a project.
 *
 * Only the project that was being closed is cleared. A close response that
 * arrives after the user already opened something else must not unhook the new
 * project, so a mismatched root leaves the state alone.
 */
export const mirrorClosedState = <T extends { currentProject: ProjectInfo | null }>(
  state: T | null,
  root: string | null,
): T | null => {
  if (!state || !state.currentProject) return state;
  if (root && state.currentProject.root !== root) return state;
  return { ...state, currentProject: null } as T;
};

/**
 * A project whose close failed must not be re-opened silently by navigating to
 * its engine workspace: its lock is still held, so that reopen could only be
 * refused (and would look like a fresh error). Recovery is explicit instead.
 */
export const blocksAutoOpen = (failure: CloseFailure | null, root: string | null): boolean =>
  Boolean(failure && root && normalizeRoot(failure.root) === normalizeRoot(root));

/**
 * Only a backend `true` is a close. `false` means nothing was open — that is a
 * no-op, never a success, so no "Project closed." may be shown for it.
 */
export const reportsCloseSuccess = (closed: boolean): boolean => closed === true;

/** One sentence for the persistent banner. */
export const closeFailureText = (failure: CloseFailure): string =>
  `${failure.name} could not be closed. ${failure.message}`;
