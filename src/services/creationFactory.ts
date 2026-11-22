import { invoke } from "@tauri-apps/api/core";
import type {
  AssetSpec,
  CreatedProceduralJob,
  FactoryPolicy,
  FactoryRoute,
  ProceduralCatalog,
  ProceduralJobDetails,
} from "../types/creationFactory";

export const getProceduralCatalog = (): Promise<ProceduralCatalog> =>
  invoke<ProceduralCatalog>("procedural_asset_catalog");

export const createProceduralAssetJob = (spec: AssetSpec): Promise<CreatedProceduralJob> =>
  invoke<CreatedProceduralJob>("create_procedural_asset_job", { spec });

export const getProceduralJobDetails = (jobId: string): Promise<ProceduralJobDetails | null> =>
  invoke<ProceduralJobDetails | null>("get_procedural_job_details", { jobId });

export const routeCreationRequest = (
  prompt: string,
  policy?: FactoryPolicy,
): Promise<FactoryRoute> =>
  invoke<FactoryRoute>("route_creation_request", { prompt, policy: policy ?? null });
