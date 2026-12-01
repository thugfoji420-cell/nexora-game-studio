import type { CreateProjectResult } from "../types/core";

/** What the window must show after an open, if anything.
 *
 *  `deliveryRecovery` is the backend's report of the startup sweep that runs
 *  before the project becomes current. It must never be dropped: a failed or
 *  deferred sweep is not a clean open, and an unresolved backup is something
 *  the operator has to know about. The order below is the order of severity. */
export type OpenRecoveryNotice = {
  kind: "error" | "notice";
  text: string;
};

/** Actions the sweep could not resolve; they stay pending until an operator
 *  or a later sweep acts. They are a notice, not a failure of the open. */
const unresolved = (action: string): boolean =>
  action.startsWith("orphaned_backup_kept") || action.startsWith("needs_attention");

/** `"<action>:<deliveryId>"` → a readable fragment. */
export const recoveryActionText = (action: string): string => {
  const separator = action.indexOf(":");
  const name = (separator === -1 ? action : action.slice(0, separator)).replace(/_/g, " ");
  const id = separator === -1 ? "" : action.slice(separator + 1);
  return id ? `${name} (${id})` : name;
};

export const openRecoveryNotice = (result: CreateProjectResult): OpenRecoveryNotice | null => {
  const recovery = result.deliveryRecovery;
  if (!recovery) return null;
  const name = result.project.manifest.name;

  if (recovery.error) {
    return {
      kind: "error",
      text: `${name} opened, but delivery recovery could not run: ${recovery.error}. Nothing was changed by the sweep; a pending delivery may still need attention.`,
    };
  }
  if (recovery.deferred) {
    return {
      kind: "notice",
      text: `${name} opened. Delivery recovery was deferred because another session is delivering into this project, so nothing was changed.`,
    };
  }
  if (recovery.actions.length === 0) return null;

  const pending = recovery.actions.filter(unresolved);
  if (pending.length > 0) {
    return {
      kind: "notice",
      text: `${name} opened, but delivery recovery left unresolved work: ${pending
        .map(recoveryActionText)
        .join(", ")}. The affected files were preserved.`,
    };
  }
  return {
    kind: "notice",
    text: `${name} opened. Delivery recovery: ${recovery.actions.map(recoveryActionText).join(", ")}.`,
  };
};
