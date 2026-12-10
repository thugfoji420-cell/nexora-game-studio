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

/**
 * How the FBX twin's publication journal ended, when the shared converter
 * contract published it. The backend omits the field entirely when no contract
 * publication took place, so absent/null is a third, distinct state.
 */
export type FbxPublicationRecord = "finalised" | "unconfirmed";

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
  /** The twin's publication record; absent when there is no information. */
  fbxPublication?: FbxPublicationRecord | null;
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

/**
 * What a delivery card says about the FBX twin's publication journal.
 *
 * The authoritative input is the record itself, never the prose in `message`: an
 * unconfirmed record is a *published* twin whose journal was not finalised, which
 * is neither a failed delivery nor an ordinary fully-finalised success.
 */
export function presentFbxPublication(
  record: FbxPublicationRecord | null | undefined,
): string | null {
  switch (record) {
    case "unconfirmed":
      return "FBX twin: published and verified, but the publication journal was not finalised. The file is kept and will not be rolled back.";
    case "finalised":
      return "FBX twin: publication journal finalised.";
    default:
      return null;
  }
}

/** The structured FBX-twin fields a Unity deployment result can carry. */
export interface FbxTwinFields {
  fbxPublication?: FbxPublicationRecord | null;
  fbxNotPublished?: string | null;
}

export type UnityFbxTwinState = "finalised" | "unconfirmed" | "refused";

export interface UnityFbxTwinPresentation {
  state: UnityFbxTwinState;
  tone: "good" | "warning";
  title: string;
  detail: string;
}

/**
 * The Unity deployment card's FBX twin line.
 *
 * Derived only from the structured fields — never from `message` — so a refused
 * twin, an unconfirmed publication journal and an ordinary finalised one cannot be
 * confused. `null` means the deployment carried no contract publication information
 * (no twin step, or the legacy derivation), and then nothing is claimed.
 */
export function presentUnityFbxTwin(
  deployment: FbxTwinFields | null | undefined,
): UnityFbxTwinPresentation | null {
  if (!deployment) return null;
  const refusal = deployment.fbxNotPublished?.trim();
  if (refusal) {
    return {
      state: "refused",
      tone: "warning",
      title: "FBX twin not published",
      detail: `The shared converter refused the FBX twin (${refusal}). This is not a deployment failure: the GLB, its .meta and the prefab were written and retained.`,
    };
  }
  if (deployment.fbxPublication === "unconfirmed") {
    return {
      state: "unconfirmed",
      tone: "warning",
      title: "FBX twin published — journal not finalised",
      detail:
        "The twin is published and verified, but its publication journal was not finalised. The file is kept and will not be rolled back; the GLB and Unity outputs are unaffected.",
    };
  }
  if (deployment.fbxPublication === "finalised") {
    return {
      state: "finalised",
      tone: "good",
      title: "FBX twin published",
      detail: "The twin's publication journal was finalised.",
    };
  }
  return null;
}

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
