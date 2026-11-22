export type ProceduralKind =
  | "crate"
  | "barrel"
  | "container"
  | "table"
  | "chair"
  | "shelf"
  | "wall"
  | "door"
  | "window"
  | "stairs"
  | "platform"
  | "pipe"
  | "fence"
  | "road_segment"
  | "rock"
  | "tree"
  | "bush";

export type MaterialPresetName =
  | "wood"
  | "weathered_wood"
  | "stone"
  | "brick"
  | "concrete"
  | "metal"
  | "rusted_metal"
  | "plastic"
  | "fabric"
  | "dirt"
  | "sand"
  | "snow"
  | "painted";

export interface AssetSpec {
  schemaVersion: 1;
  kind: ProceduralKind;
  width: number;
  height: number;
  depth: number;
  segments: number;
  damage: number;
  variation: number;
  lowPoly: boolean;
  material: MaterialPresetName;
  materialColor: string;
}

export interface CatalogEntry {
  kind: ProceduralKind;
  label: string;
  defaultSpec: AssetSpec;
  estimatedTriangles: number;
}

export interface ProceduralCatalog {
  blenderReady: boolean;
  blenderDetail: string;
  generators: CatalogEntry[];
  materials: MaterialPresetName[];
  maxDimensionMeters: number;
  maxSegments: number;
}

export type MethodKind = "local_ai" | "free_cloud" | "paid_cloud" | "procedural" | "engine_native";

export type MethodState =
  | "ready"
  | "requires_configuration"
  | "requires_model_download"
  | "requires_paid_authorization"
  | "resource_blocked"
  | "unavailable";

export interface FactoryMethod {
  id: string;
  label: string;
  kind: MethodKind;
  capabilities: string[];
  state: MethodState;
  detail: string;
  paid: boolean;
  requiresModel: string | null;
}

export interface FactoryRoute {
  intent: {
    prompt: string;
    category: string;
    style: string;
    lowPoly: boolean;
  };
  capability: string | null;
  selected: FactoryMethod | null;
  alternatives: FactoryMethod[];
  paidAlternative: FactoryMethod | null;
  proceduralKind: ProceduralKind | null;
  reason: string;
}

export interface FactoryPolicy {
  freeFirst: boolean;
  preferLocal: boolean;
  allowCloud: boolean;
  allowPaid: boolean;
}

export interface ProceduralJobDetails {
  jobId: string;
  kind: string;
  stage: string;
  spec: AssetSpec | null;
  assetId: string | null;
  outputGlbPath: string | null;
  reportPath: string | null;
  logPath: string | null;
  triangles: number | null;
  vertices: number | null;
  errorCode: string | null;
  errorMessage: string | null;
}

export interface CreatedProceduralJob {
  jobId: string;
  jobType: string;
  status: string;
}
