import { invoke } from "@tauri-apps/api/core";

/**
 * REA ("Reverse Engineer Anything", npm `rea-agents`) integration status —
 * whether the local `rea` CLI is installed and how to install it. The code
 * agent drives REA through the approval-gated run_command step.
 */
export interface ReaStatus {
  available: boolean;
  version: string | null;
  nodeAvailable: boolean;
  npmAvailable: boolean;
  installHint: string;
}

export const getReaStatus = () => invoke<ReaStatus>("get_rea_status");
