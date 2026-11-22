import { invoke } from "@tauri-apps/api/core";
import type {
  CreateMaterialTextureJobInput,
  CreateMaterialTextureJobResult,
  MaterialCapabilityReport,
  MaterialSourceInspection,
  MaterialTextureJobSummary,
  MaterialTextureResult,
} from "../types/materialTexture";

export const inspectMaterialSource = (assetId: string): Promise<MaterialSourceInspection> =>
  invoke<MaterialSourceInspection>("inspect_material_source", { assetId });

export const getMaterialTextureCapabilities = (resolution: number): Promise<MaterialCapabilityReport> =>
  invoke<MaterialCapabilityReport>("material_texture_capabilities", { resolution });

export const createMaterialTextureJob = (
  input: CreateMaterialTextureJobInput,
): Promise<CreateMaterialTextureJobResult> =>
  invoke<CreateMaterialTextureJobResult>("create_material_texture_job", { input });

export const getMaterialTextureResult = (jobId: string): Promise<MaterialTextureResult> =>
  invoke<MaterialTextureResult>("get_material_texture_result", { jobId });

/** Reattach an interrupted job to the Meshy task it already paid for. Reads the
 * task; it never creates a new one. */
export const recoverMaterialTextureJob = (jobId: string): Promise<MaterialTextureResult> =>
  invoke<MaterialTextureResult>("recover_material_texture_job", { jobId });

export const listMaterialTextureJobs = (): Promise<MaterialTextureJobSummary[]> =>
  invoke<MaterialTextureJobSummary[]>("list_material_texture_jobs");

export const approveTexturedAsset = (assetId: string, jobId: string): Promise<void> =>
  invoke("approve_textured_asset", { assetId, jobId });

export const rejectTexturedAsset = (
  assetId: string,
  jobId: string,
  rejectionReason?: string | null,
): Promise<void> =>
  invoke("reject_textured_asset", { assetId, jobId, rejectionReason: rejectionReason ?? null });
