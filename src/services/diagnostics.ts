import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";

/** A surfaced troubleshooting event from the app's JSONL log. */
export interface DiagnosticsEntry {
  timestampMs: number;
  level: string;
  event: string;
  message: string;
}

/** Log families the Diagnostics page surfaces. */
export type DiagnosticsFilter = "all" | "llm_chat_failed" | "engine_recovery" | "autopilot";

export const getDiagnosticsLog = (filter: DiagnosticsFilter = "all"): Promise<DiagnosticsEntry[]> =>
  invoke<DiagnosticsEntry[]>("get_diagnostics_log", { filter });

const exportStamp = (): string => {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`;
};

/** One-click export: pick a destination, write the filtered bundle there.
 *  Returns the written path, or null when the user cancels the dialog. */
export const exportDiagnosticsLog = async (
  filter: DiagnosticsFilter = "all",
): Promise<string | null> => {
  const destination = await save({
    title: "Export diagnostics",
    defaultPath: `nexora-diagnostics-${exportStamp()}.json`,
    filters: [{ name: "Diagnostics bundle", extensions: ["json"] }],
  });
  if (!destination) return null;
  return invoke<string>("export_diagnostics_log", { filter, destination });
};

export const presentDiagnosticsError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "The diagnostics operation could not be completed.";
};
