import { invoke } from "@tauri-apps/api/core";

/** The persisted render statistics of one Blender video job. */
export interface BlenderVideoDetails {
  jobId: string;
  sourceAssetId: string;
  mode: string;
  preset: string;
  stage: string;
  outputPath: string | null;
  reportPath: string | null;
  logPath: string | null;
  frames: number | null;
  fps: number | null;
  width: number | null;
  height: number | null;
  bytes: number | null;
  durationMs: number | null;
  errorCode: string | null;
  errorMessage: string | null;
}

export const getBlenderVideoDetails = (jobId: string): Promise<BlenderVideoDetails | null> =>
  invoke<BlenderVideoDetails | null>("get_blender_video_details", { jobId });
