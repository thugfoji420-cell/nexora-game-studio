import { invoke } from "@tauri-apps/api/core";

// Frontend wrapper for the Rust `resolve_auto_plan` command: what the app
// will use for a task right now — best free online model when connected,
// local setup otherwise.

export type TaskKind = "coding" | "image" | "video" | "model3d";

export interface Choice {
  source: "online" | "local";
  providerId: string;
  model: string;
  label: string;
  reason: string;
}

export interface AutoPlan {
  task: string;
  online: boolean;
  choices: Choice[];
  bestFreeCodingModel: string | null;
}

/** Ordered candidates for one task, best first. */
export const resolveAutoPlan = (task: TaskKind): Promise<AutoPlan> =>
  invoke<AutoPlan>("resolve_auto_plan", { task });
