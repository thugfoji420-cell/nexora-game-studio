import type {
  AssetSpec,
  FactoryRoute,
  MaterialPresetName,
  ProceduralJobDetails,
  ProceduralKind,
} from "../types/creationFactory";

export const MIN_DIMENSION_M = 0.02;
export const MAX_DIMENSION_M = 40;
export const MIN_SEGMENTS = 1;
export const MAX_SEGMENTS = 48;

export const KIND_LABELS: Record<ProceduralKind, string> = {
  crate: "Wooden crate",
  barrel: "Barrel",
  container: "Container",
  table: "Table",
  chair: "Chair",
  shelf: "Shelf",
  wall: "Wall segment",
  door: "Door",
  window: "Window",
  stairs: "Stairs",
  platform: "Platform",
  pipe: "Pipe",
  fence: "Fence",
  road_segment: "Road segment",
  rock: "Rock",
  tree: "Tree",
  bush: "Bush",
};

export const MATERIAL_LABELS: Record<MaterialPresetName, string> = {
  wood: "Wood",
  weathered_wood: "Weathered wood",
  stone: "Stone",
  brick: "Brick",
  concrete: "Concrete",
  metal: "Metal",
  rusted_metal: "Rusted metal",
  plastic: "Plastic",
  fabric: "Fabric",
  dirt: "Dirt",
  sand: "Sand",
  snow: "Snow",
  painted: "Painted",
};

/** A draft spec with every field the UI edits, ready to become an AssetSpec. */
export function specFromDraft(draft: AssetSpec): AssetSpec {
  return {
    ...draft,
    schemaVersion: 1,
    materialColor: draft.materialColor.trim(),
  };
}

/** The first reason the draft cannot be submitted, or null when it can. */
export function validateDraft(draft: AssetSpec): string | null {
  for (const [label, value] of [
    ["Width", draft.width],
    ["Height", draft.height],
    ["Depth", draft.depth],
  ] as const) {
    if (!Number.isFinite(value) || value < MIN_DIMENSION_M || value > MAX_DIMENSION_M) {
      return `${label} must be between ${MIN_DIMENSION_M} m and ${MAX_DIMENSION_M} m.`;
    }
  }
  if (!Number.isInteger(draft.segments) || draft.segments < MIN_SEGMENTS || draft.segments > MAX_SEGMENTS) {
    return `Segments must be a whole number between ${MIN_SEGMENTS} and ${MAX_SEGMENTS}.`;
  }
  if (!Number.isFinite(draft.damage) || draft.damage < 0 || draft.damage > 1) {
    return "Wear must be between 0 and 1.";
  }
  if (draft.materialColor.trim()) {
    if (!/^#[0-9a-fA-F]{6}$/.test(draft.materialColor.trim())) {
      return "Colour must be a #RRGGBB hex value, or empty to use the recipe's colour.";
    }
  }
  return null;
}

/** One line the user can check before generating: real numbers from the form. */
export function specSummary(draft: AssetSpec): string {
  const size = `${draft.width.toFixed(2)} × ${draft.depth.toFixed(2)} × ${draft.height.toFixed(2)} m`;
  const material = MATERIAL_LABELS[draft.material] ?? draft.material;
  const detail = draft.lowPoly ? "low-poly" : "detailed";
  return `${KIND_LABELS[draft.kind] ?? draft.kind} · ${size} · ${material} · ${detail} · ${draft.segments} segments · ${Math.round(
    draft.damage * 100,
  )}% wear`;
}

/** Honest stage text for a real procedural job row. */
export function stageLabel(stage: string): string {
  switch (stage) {
    case "queued":
      return "Queued for Blender";
    case "generating_geometry":
      return "Blender is building the mesh";
    case "validating_output":
      return "Validating the exported model";
    case "completed":
      return "Model created";
    case "failed":
      return "Blender pass failed";
    default:
      return stage;
  }
}

export type JobOutcome =
  | { state: "running"; text: string }
  | { state: "completed"; text: string }
  | { state: "failed"; text: string };

/** What to show for a job row: never a completion claim without real stats. */
export function describeJob(details: ProceduralJobDetails | null): JobOutcome | null {
  if (!details) return null;
  if (details.stage === "failed") {
    return {
      state: "failed",
      text: details.errorMessage ?? "The Blender pass failed.",
    };
  }
  if (details.stage === "completed") {
    if (!details.outputGlbPath || !details.triangles) {
      return { state: "failed", text: "The job reported success without a usable model." };
    }
    return {
      state: "completed",
      text: `${details.triangles.toLocaleString()} triangles · ${(details.vertices ?? 0).toLocaleString()} vertices`,
    };
  }
  return { state: "running", text: stageLabel(details.stage) };
}

/** A short, truthful headline for a routing decision. */
export function routeHeadline(route: FactoryRoute): string {
  if (route.selected) {
    return `NEXORA would use ${route.selected.label}.`;
  }
  return "No method on this machine can run this request yet.";
}

/** Whether the route needs the user to act before anything can run. */
export function routeNeedsSetup(route: FactoryRoute): boolean {
  return route.selected === null;
}

/** The free generator a prompt maps to, when the router found one. */
export function suggestedKind(route: FactoryRoute): ProceduralKind | null {
  return route.proceduralKind;
}

/** Dimension default for a kind, clamped into the accepted range. */
export function clampDimension(value: number): number {
  if (!Number.isFinite(value)) return MIN_DIMENSION_M;
  return Math.min(MAX_DIMENSION_M, Math.max(MIN_DIMENSION_M, value));
}
