import { invoke } from "@tauri-apps/api/core";

/**
 * Durable engine lifecycle history (SQLite, written by the Rust engine layer).
 *
 * The timeline is the structured counterpart to the JSONL app log: one row per
 * meaningful engine event, sanitized on write, bounded by retention, and
 * filterable by engine and category.
 */
export type EngineEventCategory =
  | "startup"
  | "probe"
  | "lifecycle"
  | "recovery"
  | "idle"
  | "ownership"
  | "configuration";

export type EngineOwnership = "nexora" | "external" | "none";

export interface EngineTimelineEvent {
  id: number;
  timestampMs: number;
  engineId: string;
  /** snake_case kind written by the backend (e.g. `startup_succeeded`). */
  kind: string;
  category: EngineEventCategory;
  /** Component that observed it: runtime | startup | watchdog | autopilot | settings. */
  source: string;
  status: string | null;
  ownership: EngineOwnership;
  summary: string;
  details: Record<string, unknown>;
  /** Identical repeated observations collapsed into this row. */
  occurrences: number;
}

export interface EngineTimelineQuery {
  engineId?: string;
  category?: EngineEventCategory | "all";
  limit?: number;
}

export const ENGINE_TIMELINE_CATEGORIES: {
  id: EngineEventCategory;
  label: string;
}[] = [
  { id: "startup", label: "Startup" },
  { id: "probe", label: "Probes" },
  { id: "lifecycle", label: "State changes" },
  { id: "recovery", label: "Recovery" },
  { id: "ownership", label: "Ownership" },
  { id: "idle", label: "Idle & stop" },
  { id: "configuration", label: "Configuration" },
];

/** Known engines, so the filter is useful before the first event exists. */
export const KNOWN_ENGINES: { id: string; label: string }[] = [
  { id: "automatic1111", label: "Automatic1111" },
  { id: "hunyuan3d", label: "Hunyuan3D" },
  { id: "comfyui", label: "ComfyUI" },
  { id: "blender", label: "Blender" },
  { id: "startup", label: "Startup pass" },
];

export const getEngineTimeline = async (
  query: EngineTimelineQuery = {},
): Promise<EngineTimelineEvent[]> =>
  invoke<EngineTimelineEvent[]>("get_engine_timeline", {
    engineId: query.engineId && query.engineId !== "all" ? query.engineId : null,
    category: query.category && query.category !== "all" ? query.category : null,
    limit: query.limit ?? 200,
  });

export const categoryLabel = (category: EngineEventCategory): string =>
  ENGINE_TIMELINE_CATEGORIES.find((entry) => entry.id === category)?.label ??
  category;

export const engineLabel = (engineId: string): string =>
  KNOWN_ENGINES.find((entry) => entry.id === engineId)?.label ?? engineId;

/** Ownership is stated, never inferred from a status string. */
export const ownershipLabel = (ownership: EngineOwnership): string => {
  switch (ownership) {
    case "nexora":
      return "Started by Nexora";
    case "external":
      return "External service";
    default:
      return "Not running";
  }
};

export type TimelineTone = "good" | "bad" | "warning" | "muted";

/** Visual tone for one event kind: failures are red, recovery is amber. */
export const eventTone = (kind: string): TimelineTone => {
  if (
    kind === "startup_failed" ||
    kind === "shutdown_failed" ||
    kind === "external_disappeared"
  ) {
    return "bad";
  }
  if (
    kind === "restart_scheduled" ||
    kind === "restart_attempted" ||
    kind === "restart_blocked" ||
    kind === "backoff_changed" ||
    kind === "evaluation_deferred" ||
    kind === "startup_budget_expired"
  ) {
    return "warning";
  }
  if (
    kind === "startup_succeeded" ||
    kind === "probe_succeeded" ||
    kind === "engine_ready" ||
    kind === "external_detected"
  ) {
    return "good";
  }
  return "muted";
};

export const formatEventTime = (timestampMs: number): string =>
  new Date(timestampMs).toLocaleString();

export const formatDurationMs = (value: unknown): string => {
  const ms = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(ms) || ms < 0) return "—";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
  return `${Math.round(ms / 60_000)} min`;
};

/** Human label for a details key (`probeFailureKind` → `Probe failure kind`). */
export const detailLabel = (key: string): string => {
  const spaced = key
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/_/g, " ")
    .toLowerCase();
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
};

/** Render one detail value without dumping raw JSON at the user. */
export const formatDetailValue = (value: unknown): string => {
  if (value === null || value === undefined) return "—";
  if (typeof value === "boolean") return value ? "yes" : "no";
  if (typeof value === "number") return Number.isInteger(value) ? String(value) : String(value);
  if (typeof value === "string") return value;
  if (Array.isArray(value)) return value.map(formatDetailValue).join(", ");
  return JSON.stringify(value);
};

export const presentTimelineError = (error: unknown): string => {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "The engine timeline could not be loaded.";
};
