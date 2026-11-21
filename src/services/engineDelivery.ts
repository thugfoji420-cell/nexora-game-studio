import { invoke } from "@tauri-apps/api/core";

/**
 * Real engine delivery: every call here maps to a filesystem operation in the
 * backend. Nothing is simulated — a "delivered" state only appears after the
 * engine itself leaves import evidence in the project.
 */
export type DeliveryEngine = "unity" | "unreal" | "godot" | "blender" | "generic";

export interface EngineProjectEvidence {
  engine: DeliveryEngine;
  label: string;
  root: string;
  assetRoot: string;
  /** The markers that proved this folder is that engine's project. */
  evidence: string[];
}

export interface EngineDeliveryResult {
  deliveryId: string;
  engine: DeliveryEngine;
  engineLabel: string;
  projectRoot: string;
  destinationFolder: string;
  targetPath: string;
  targetFormat: string;
  conversion: string | null;
  status: string;
  message: string;
  bytesWritten: number;
  replacedExisting: boolean;
  backupPath: string | null;
  importConfirmed: boolean;
}

export interface EngineDeliveryVerification {
  deliveryId: string;
  engine: string;
  status: string;
  importConfirmed: boolean;
  targetPath: string | null;
  message: string;
}

export interface EngineDeliveryOption {
  id: DeliveryEngine;
  label: string;
  icon: string;
  hint: string;
  placeholder: string;
  defaultDestination: string;
}

export const DELIVERY_ENGINES: EngineDeliveryOption[] = [
  {
    id: "unity",
    label: "Unity",
    icon: "🎮",
    hint: "GLB + .meta + prefab, FBX twin when Blender is available",
    placeholder: "Folder containing Assets/ and ProjectSettings/",
    defaultDestination: "Assets/Nexora/<category>",
  },
  {
    id: "unreal",
    label: "Unreal Engine",
    icon: "🛠️",
    hint: "FBX into Content/ (Unreal has no native glTF import)",
    placeholder: "Folder containing your .uproject",
    defaultDestination: "Content/Nexora/Props",
  },
  {
    id: "godot",
    label: "Godot",
    icon: "🌱",
    hint: "GLB into the project, imported natively on scan",
    placeholder: "Folder containing project.godot",
    defaultDestination: "assets/nexora",
  },
  {
    id: "blender",
    label: "Blender",
    icon: "🧊",
    hint: "GLB beside your .blend project for Blender's importer",
    placeholder: "Folder containing a .blend file",
    defaultDestination: "nexora_assets",
  },
  {
    id: "generic",
    label: "Generic export",
    icon: "📁",
    hint: "Plain GLB copy into any folder you choose",
    placeholder: "Any destination folder",
    defaultDestination: "(folder root)",
  },
];

export const deliveryEngineLabel = (engine: DeliveryEngine): string =>
  DELIVERY_ENGINES.find((option) => option.id === engine)?.label ?? engine;

/** Validate a folder as an engine project and return the detection evidence. */
export const detectEngineProject = (path: string): Promise<EngineProjectEvidence> =>
  invoke<EngineProjectEvidence>("detect_engine_project", { path });

/** Copy the approved master into the detected project. Requires final approval. */
export const deliverAssetToEngine = (input: {
  assetId: string;
  engine: DeliveryEngine;
  projectRoot: string;
  destination?: string;
  replaceExisting?: boolean;
  category?: string;
}): Promise<EngineDeliveryResult> =>
  invoke<EngineDeliveryResult>("deliver_asset_to_engine", { input });

/** Re-check a delivery for engine-side import evidence. */
export const verifyEngineDelivery = (deliveryId: string): Promise<EngineDeliveryVerification> =>
  invoke<EngineDeliveryVerification>("verify_engine_delivery", { deliveryId });

/** Honest status wording: files written is never the same as imported. */
export function presentDeliveryStatus(status: string): string {
  switch (status) {
    case "delivered":
      return "Imported (engine confirmed)";
    case "ready_for_import":
      return "Files written — import pending";
    case "needs_review":
      return "Needs review";
    case "failed":
      return "Failed";
    case "preparing":
      return "Preparing";
    case "importing":
      return "Importing";
    default:
      return status;
  }
}
