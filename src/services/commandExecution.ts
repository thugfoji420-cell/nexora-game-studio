import { invoke } from "@tauri-apps/api/core";
import type { CommandExecutionSettings } from "../types/core";

/** Payload of the `command-approval-requested` Tauri event — the camelCase
 *  mirror of the Rust `command_exec::ApprovalRequest`. */
export interface CommandApprovalRequest {
  requestId: string;
  command: string;
  cwd: string;
  trustKey: string;
}

export type CommandApprovalDecision = "once" | "always" | "deny";

/** Event the Rust agent emits while a `run_command` step waits for approval. */
export const COMMAND_APPROVAL_EVENT = "command-approval-requested";

/** Answer a pending approval. "always" additionally trusts the command's
 *  program name on the Rust side (persisted through the settings store). */
export const resolveCommandApproval = (
  requestId: string,
  decision: CommandApprovalDecision,
): Promise<void> => invoke<void>("command_approval_resolve", { requestId, decision });

/** Chat composer hint for the active command policy (shown next to the
 *  read-only/edit status line above the input box). */
export const commandExecutionHint = (
  settings: Pick<CommandExecutionSettings, "mode"> | null | undefined,
): string => {
  switch (settings?.mode) {
    case "off":
      return "No command execution";
    case "always":
      return "Commands run without asking";
    case "ask":
    default:
      return "Commands ask first";
  }
};

/** Label for the trust-by-program-name action in the approval dialog. */
export const alwaysAllowLabel = (trustKey: string): string =>
  trustKey.trim() ? `Always allow \`${trustKey}\`` : "Always allow this command";
