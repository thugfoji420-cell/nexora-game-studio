import { invoke } from "@tauri-apps/api/core";

/**
 * The universal AI ecosystem, as the Rust registry (`ecosystem.rs`) reports it.
 *
 * Two lists, deliberately separate:
 *  - `platforms` — products/services (chat providers, gateways, coding agents,
 *    local runtimes, media services) with an honest integration class.
 *  - `models` — individual model rows. Only rows with `chatSelectable` can be
 *    routed from the Dashboard composer; media models are cataloged, not wired.
 *
 * Nothing here is invented by the UI: every cost, status and capability comes
 * from the backend registry, which in turn only claims what the source supports.
 */

export type EcosystemCategory =
  | "chat_provider"
  | "gateway"
  | "coding_agent"
  | "local_runtime"
  | "image_generation"
  | "video_generation"
  | "audio_speech"
  | "three_d"
  | "search_research"
  | "document";

export type EcosystemModality =
  | "text"
  | "image"
  | "video"
  | "audio"
  | "three_d"
  | "search"
  | "document"
  | "embedding";

export type CostClass = "free" | "free_tier" | "paid" | "unknown";

/**
 * The one status the UI shows, derived by the backend from the integration
 * class. A documented API is `catalog_only`, never `live_callable` — that
 * distinction is what keeps the "integrated" count honest.
 */
export type Availability =
  | "live_callable"
  | "catalog_only"
  | "platform_only"
  | "needs_setup"
  | "blocked"
  | "unavailable";

export type IntegrationStatus =
  | "fully_integrated"
  | "catalog_integrated"
  | "connection_verified"
  | "live_request_verified"
  | "partially_integrated"
  | "available_for_integration"
  | "ui_cli_platform"
  | "specialized_service"
  | "blocked"
  | "unsupported";

export type VerificationStatus =
  | "live_request_verified"
  | "connection_verified"
  | "official_catalog_verified"
  | "declared_capability"
  | "seeded_unverified"
  | "unavailable"
  | "invalid_model"
  | "auth_required"
  | "cooldown"
  | "blocked"
  | "deprecated";

export interface EcosystemModel {
  id: string;
  name: string;
  providerId: string;
  providerName: string;
  modality: EcosystemModality;
  modalityLabel: string;
  tasks: string[];
  cost: CostClass;
  costLabel: string;
  freeEvidence: string | null;
  priceNote: string | null;
  verification: VerificationStatus;
  verificationLabel: string;
  source: string;
  api: string;
  endpoint: string | null;
  chatSelectable: boolean;
  note: string | null;
}

export interface EcosystemPlatform {
  id: string;
  name: string;
  category: EcosystemCategory;
  categoryLabel: string;
  subcategory: string;
  description: string;
  website: string;
  docsUrl: string | null;
  integration: IntegrationStatus;
  integrationLabel: string;
  availability: Availability;
  availabilityLabel: string;
  apiAvailable: boolean;
  apiProtocol: string | null;
  endpoint: string | null;
  auth: string | null;
  catalogSource: string | null;
  freeTier: boolean;
  cost: CostClass;
  verification: VerificationStatus;
  verificationLabel: string;
  local: boolean;
  chatProviderId: string | null;
  capabilities: string[];
  notes: string | null;
}

export interface EcosystemCounts {
  platforms: number;
  chatProviders: number;
  gateways: number;
  codingAgents: number;
  localRuntimes: number;
  specializedPlatforms: number;
  liveCallablePlatforms: number;
  catalogOnlyPlatforms: number;
  platformOnlyPlatforms: number;
  needsSetupPlatforms: number;
  blockedPlatforms: number;
  unavailablePlatforms: number;
  models: number;
  chatModels: number;
  mediaModels: number;
  freeModels: number;
  paidModels: number;
  freeTierModels: number;
  unknownCostModels: number;
}

export interface EcosystemSnapshot {
  platforms: EcosystemPlatform[];
  models: EcosystemModel[];
  counts: EcosystemCounts;
}

/** Read the whole registry from the desktop backend. */
export const getEcosystem = (): Promise<EcosystemSnapshot> =>
  invoke<EcosystemSnapshot>("ecosystem_registry");

// ---------------------------------------------------------------------------
// Presentation vocabulary
// ---------------------------------------------------------------------------

export const MODALITY_ORDER: EcosystemModality[] = [
  "text",
  "image",
  "video",
  "audio",
  "three_d",
  "search",
  "document",
  "embedding",
];

export const MODALITY_META: Record<EcosystemModality, { label: string; icon: string }> = {
  text: { label: "TEXT, CODING & REASONING", icon: "💬" },
  image: { label: "IMAGE GENERATION", icon: "🖼️" },
  video: { label: "VIDEO GENERATION", icon: "🎬" },
  audio: { label: "AUDIO, SPEECH & MUSIC", icon: "🎙️" },
  three_d: { label: "3D GENERATION", icon: "🧊" },
  search: { label: "SEARCH & RESEARCH", icon: "🔎" },
  document: { label: "DOCUMENT & OCR", icon: "📄" },
  embedding: { label: "EMBEDDING & RERANK", icon: "🧮" },
};

export const CATEGORY_ORDER: EcosystemCategory[] = [
  "chat_provider",
  "gateway",
  "coding_agent",
  "local_runtime",
  "image_generation",
  "video_generation",
  "audio_speech",
  "three_d",
  "search_research",
  "document",
];

export type MarketplaceFilter =
  | "all"
  | "free"
  | "chat"
  | "coding"
  | "reasoning"
  | "vision"
  | "image"
  | "video"
  | "audio"
  | "three_d"
  | "search"
  | "local";

export const MARKETPLACE_FILTERS: { id: MarketplaceFilter; label: string }[] = [
  { id: "all", label: "All" },
  { id: "free", label: "Free" },
  { id: "chat", label: "Chat" },
  { id: "coding", label: "Coding" },
  { id: "reasoning", label: "Reasoning" },
  { id: "vision", label: "Vision" },
  { id: "image", label: "Image" },
  { id: "video", label: "Video" },
  { id: "audio", label: "Audio" },
  { id: "three_d", label: "3D" },
  { id: "search", label: "Search" },
  { id: "local", label: "Local" },
];

/** Modality a filter narrows to, when it is a modality filter. */
const FILTER_MODALITY: Partial<Record<MarketplaceFilter, EcosystemModality>> = {
  image: "image",
  video: "video",
  audio: "audio",
  three_d: "three_d",
  search: "search",
};

const isFree = (model: EcosystemModel): boolean =>
  model.cost === "free" || model.cost === "free_tier";

/** Does one row satisfy the active chip? Filters are additive with the query. */
export function matchesMarketplaceFilter(
  model: EcosystemModel,
  filter: MarketplaceFilter,
): boolean {
  switch (filter) {
    case "all":
      return true;
    case "free":
      return isFree(model);
    case "chat":
      return model.chatSelectable;
    case "coding":
    case "reasoning":
    case "vision":
      return model.tasks.includes(filter);
    case "local":
      // "local" means it runs here: open weights or a loopback runtime.
      return model.tasks.includes("local") || model.api.toLowerCase().includes("local");
    default: {
      const modality = FILTER_MODALITY[filter];
      return modality ? model.modality === modality : true;
    }
  }
}

/** Case-insensitive, all-terms-must-match search across the row. */
export function matchesMarketplaceQuery(model: EcosystemModel, query: string): boolean {
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (terms.length === 0) return true;
  const haystack = [
    model.id,
    model.name,
    model.providerName,
    model.modalityLabel,
    model.tasks.join(" "),
    model.costLabel,
    model.note ?? "",
    model.verificationLabel,
  ]
    .join(" ")
    .toLowerCase();
  return terms.every((term) => haystack.includes(term));
}

export function filterMarketplaceModels(
  models: EcosystemModel[],
  options: { query?: string; filter?: MarketplaceFilter } = {},
): EcosystemModel[] {
  const query = options.query ?? "";
  const filter = options.filter ?? "all";
  return models.filter(
    (model) => matchesMarketplaceFilter(model, filter) && matchesMarketplaceQuery(model, query),
  );
}

export interface MarketplaceGroup {
  modality: EcosystemModality;
  label: string;
  icon: string;
  models: EcosystemModel[];
}

/**
 * Group filtered rows by modality, in the same fixed order the registry uses.
 * Empty modalities are omitted so a search never leaves blank headings while
 * the order of the remaining ones stays stable.
 */
export function groupMarketplaceModels(models: EcosystemModel[]): MarketplaceGroup[] {
  return MODALITY_ORDER.map((modality) => ({
    modality,
    label: MODALITY_META[modality].label,
    icon: MODALITY_META[modality].icon,
    models: models.filter((model) => model.modality === modality),
  })).filter((group) => group.models.length > 0);
}

/** One honest sentence above the list: what is shown, and how it splits. */
export function marketplaceHeadline(
  models: EcosystemModel[],
  counts: EcosystemCounts | null,
): string {
  const free = models.filter(isFree).length;
  const paid = models.filter((model) => model.cost === "paid").length;
  const unknown = models.filter((model) => model.cost === "unknown").length;
  const routable = models.filter((model) => model.chatSelectable).length;
  const parts = [
    `${models.length} models`,
    `${free} free`,
    `${paid} paid`,
    unknown > 0 ? `${unknown} price unknown` : null,
    `${routable} routable from the composer`,
  ].filter(Boolean);
  const platformNote = counts
    ? ` · ${counts.platforms} platforms (${counts.liveCallablePlatforms} live-callable, ${counts.catalogOnlyPlatforms} catalog-only)`
    : "";
  return `${parts.join(" · ")}${platformNote}`;
}

export function filterPlatforms(
  platforms: EcosystemPlatform[],
  options: { query?: string; category?: EcosystemCategory | null } = {},
): EcosystemPlatform[] {
  const terms = (options.query ?? "").trim().toLowerCase().split(/\s+/).filter(Boolean);
  const category = options.category ?? null;
  return platforms.filter((platform) => {
    if (category && platform.category !== category) return false;
    if (terms.length === 0) return true;
    const haystack = [
      platform.id,
      platform.name,
      platform.categoryLabel,
      platform.subcategory,
      platform.description,
      platform.capabilities.join(" "),
      platform.integrationLabel,
      platform.apiProtocol ?? "",
      platform.notes ?? "",
    ]
      .join(" ")
      .toLowerCase();
    return terms.every((term) => haystack.includes(term));
  });
}

export interface PlatformGroup {
  category: EcosystemCategory;
  label: string;
  platforms: EcosystemPlatform[];
}

export function groupPlatforms(platforms: EcosystemPlatform[]): PlatformGroup[] {
  return CATEGORY_ORDER.map((category) => ({
    category,
    label: platforms.find((platform) => platform.category === category)?.categoryLabel ?? category,
    platforms: platforms.filter((platform) => platform.category === category),
  })).filter((group) => group.platforms.length > 0);
}

/** Badge tone for the derived availability: only `live` can execute today. */
export function availabilityTone(availability: Availability): "live" | "ready" | "app" | "blocked" {
  switch (availability) {
    case "live_callable":
      return "live";
    case "catalog_only":
    case "needs_setup":
      return "ready";
    case "platform_only":
      return "app";
    default:
      return "blocked";
  }
}

/** "119 platforms · 24 chat · 40 media" style summary for the page header. */
export function ecosystemTotalsLine(counts: EcosystemCounts): string {
  return [
    `${counts.platforms} platforms`,
    `${counts.chatProviders} chat providers`,
    `${counts.gateways} gateways`,
    `${counts.codingAgents} coding agents`,
    `${counts.localRuntimes} local runtimes`,
    `${counts.specializedPlatforms} media & search services`,
    `${counts.liveCallablePlatforms} live-callable`,
    `${counts.catalogOnlyPlatforms} catalog-only`,
    `${counts.chatModels} chat models`,
    `${counts.mediaModels} image/video/audio/3D/search models`,
  ].join(" · ");
}
