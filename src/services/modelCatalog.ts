import { providerDisplayName, providerIcon } from "./llm";
import type { LlmConfig, LlmProviderInfo } from "../types/llm";

/**
 * The one global chat-model catalog behind both the Dashboard composer picker
 * and the AI Settings provider workspace.
 *
 * Everything here comes from the backend's live provider slate
 * (`llm_list_providers` → curated list + discovered models + per-model
 * metadata). There is no separate hardcoded list for the composer, and no
 * classification the backend did not supply: `freeTierAvailable` and
 * `costPer1mTokens` are the evidence, and an endpoint whose terms are unknown is
 * never called free.
 *
 * Free means one of:
 *  - `permanent` — no meter at all: the model runs on this PC (offline engine or
 *    a loopback OpenAI-compatible server), or the provider publishes the id as a
 *    permanently free variant (`:free`).
 *  - `free-tier` — documented free-tier API access with a rate/quota limit
 *    (Google AI Studio, NVIDIA build.nvidia.com, Groq).
 * Trial credits, expiring promos and plain paid models are `paid`, always.
 */

export type ModelTier = "free" | "paid";
export type FreeKind = "permanent" | "free-tier";
export type ModelAvailability = "ready" | "needs-key" | "disabled" | "not-installed";

export interface CatalogEntry {
  /** `<providerId>|<model>` — exactly the value the composer selects. */
  id: string;
  providerId: string;
  /** Brand the endpoint belongs to, e.g. "NVIDIA NIM", "Google Gemini". */
  providerName: string;
  /** Provider as the rest of the app names it ("Custom (OpenAI-compatible)"). */
  providerLabel: string;
  providerIcon: string;
  model: string;
  tier: ModelTier;
  freeKind: FreeKind | null;
  /** Why this entry is free — shown to the user, never invented. */
  freeEvidence: string | null;
  pricingUsdPer1M: number | null;
  capabilityTier: number;
  speedClass: number;
  availability: ModelAvailability;
  statusNote: string | null;
}

export interface ModelCatalog {
  entries: CatalogEntry[];
  free: CatalogEntry[];
  paid: CatalogEntry[];
}

interface EndpointBrand {
  pattern: RegExp;
  name: string;
  /** Documented free-tier API access (rate-limited, no card required). */
  freeTier: boolean;
  evidence: string | null;
}

const ENDPOINT_BRANDS: EndpointBrand[] = [
  {
    pattern: /integrate\.api\.nvidia\.com|build\.nvidia\.com/i,
    name: "NVIDIA NIM",
    freeTier: true,
    evidence: "free API key from build.nvidia.com (rate-limited free tier)",
  },
  {
    pattern: /generativelanguage\.googleapis\.com|aistudio\.google\.com/i,
    name: "Google Gemini",
    freeTier: true,
    evidence: "Google AI Studio free tier (rate-limited; no card required)",
  },
  {
    pattern: /api\.groq\.com/i,
    name: "Groq",
    freeTier: true,
    evidence: "Groq free tier (rate-limited)",
  },
  {
    pattern: /openrouter\.ai/i,
    name: "OpenRouter",
    freeTier: false,
    evidence: null,
  },
  {
    pattern: /api\.openai\.com/i,
    name: "OpenAI",
    freeTier: false,
    evidence: null,
  },
  {
    pattern: /api\.anthropic\.com/i,
    name: "Anthropic",
    freeTier: false,
    evidence: null,
  },
  {
    pattern: /api\.mistral\.ai/i,
    name: "Mistral",
    freeTier: false,
    evidence: null,
  },
  {
    pattern: /api\.together\.xyz/i,
    name: "Together AI",
    freeTier: true,
    evidence: "Together publishes free models alongside its paid ones",
  },
  {
    pattern: /api\.cerebras\.ai/i,
    name: "Cerebras",
    freeTier: true,
    evidence: "Cerebras free tier (rate-limited, no card required)",
  },
  {
    pattern: /api\.sambanova\.ai/i,
    name: "SambaNova",
    freeTier: true,
    evidence: "SambaNova free tier (rate-limited, no card required)",
  },
  {
    pattern: /api\.siliconflow\.cn/i,
    name: "SiliconFlow",
    freeTier: true,
    evidence: "SiliconFlow lists free models alongside its paid ones",
  },
  {
    pattern: /open\.bigmodel\.cn/i,
    name: "Zhipu (GLM)",
    freeTier: true,
    evidence: "Zhipu's flash model is free to call",
  },
  {
    pattern: /api\.mistral\.ai/i,
    name: "Mistral AI",
    freeTier: true,
    evidence: "Mistral's free experiment tier (rate-limited)",
  },
];

const LOOPBACK =
  /^https?:\/\/(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\]|host\.docker\.internal)(:|\/|$)/i;

export const isLoopbackBaseUrl = (url: string | null | undefined): boolean =>
  typeof url === "string" && LOOPBACK.test(url.trim());

/** Host of an endpoint, for a truthful "unknown endpoint" provider label. */
export const endpointHost = (url: string | null | undefined): string | null => {
  if (!url) return null;
  const match = /^https?:\/\/([^/:]+)/i.exec(url.trim());
  return match ? match[1].toLowerCase() : null;
};

export const brandForEndpoint = (url: string | null | undefined): EndpointBrand | null => {
  if (!url) return null;
  return ENDPOINT_BRANDS.find((brand) => brand.pattern.test(url)) ?? null;
};

/** The provider label shown on every row: brand when we know it, host when we don't. */
export function providerBrandLabel(info: LlmProviderInfo, config: LlmConfig | null): string {
  const label = providerDisplayName(info.id);
  if (info.id === "local") return "Offline local";
  if (info.id === "custom") {
    const base = config?.providers?.custom?.baseUrl ?? info.apiBaseUrl ?? null;
    const brand = brandForEndpoint(base);
    if (brand) return brand.name;
    const host = endpointHost(base);
    return host ? `Custom (${host})` : label;
  }
  return label;
}

const metadataFor = (info: LlmProviderInfo, model: string) =>
  (info.modelMetadata ?? []).find((entry) => entry.name === model) ?? null;

/**
 * Free/paid decision for one model, with the evidence that justifies it.
 * `null` free kind = paid (or unknown terms, which is treated as paid).
 */
export function classifyModel(
  info: LlmProviderInfo,
  model: string,
  config: LlmConfig | null,
): { tier: ModelTier; freeKind: FreeKind | null; freeEvidence: string | null; pricingUsdPer1M: number | null } {
  const metadata = metadataFor(info, model);
  const pricing = metadata?.costPer1mTokens ?? null;

  // 1. Nothing leaves the machine: the offline engine and loopback servers.
  if (info.id === "local") {
    return {
      tier: "free",
      freeKind: "permanent",
      freeEvidence: "runs on this PC — no API key, no per-token cost",
      pricingUsdPer1M: null,
    };
  }
  if (info.id === "custom") {
    const base = config?.providers?.custom?.baseUrl ?? info.apiBaseUrl ?? null;
    if (isLoopbackBaseUrl(base)) {
      return {
        tier: "free",
        freeKind: "permanent",
        freeEvidence: `served by your own endpoint (${endpointHost(base) ?? "loopback"}) — no per-token cost`,
        pricingUsdPer1M: null,
      };
    }
  }

  // 2. Permanently free variant ids (`:free` on OpenRouter and friends).
  if (/:free$/i.test(model)) {
    return {
      tier: "free",
      freeKind: "permanent",
      freeEvidence: "provider publishes this id as a permanently free variant",
      pricingUsdPer1M: null,
    };
  }

  // 3. Documented free-tier endpoints. The backend's per-model flag is the
  //    evidence; the brand tells us the free tier is real and documented.
  const brand =
    info.id === "custom"
      ? brandForEndpoint(config?.providers?.custom?.baseUrl ?? info.apiBaseUrl ?? null)
      : ENDPOINT_BRANDS.find((entry) => entry.name === providerBrandLabel(info, config)) ?? null;
  const backendSaysFree = metadata?.freeTierAvailable === true;
  if (backendSaysFree && (info.id !== "custom" || brand?.freeTier)) {
    return {
      tier: "free",
      freeKind: "free-tier",
      freeEvidence: brand?.evidence ?? "provider documents free-tier access (rate-limited)",
      pricingUsdPer1M: null,
    };
  }

  // 4. Everything else is paid. An unknown price stays unknown — it is never
  //    rendered as "$0".
  return {
    tier: "paid",
    freeKind: null,
    freeEvidence: null,
    pricingUsdPer1M: pricing && pricing > 0 ? pricing : null,
  };
}

const AVAILABILITY_ORDER: Record<ModelAvailability, number> = {
  ready: 0,
  "not-installed": 1,
  "needs-key": 2,
  disabled: 3,
};

function availabilityFor(
  info: LlmProviderInfo,
  model: string,
  config: LlmConfig | null,
  installedLocalModels: string[],
): { availability: ModelAvailability; statusNote: string | null } {
  if (!config) return { availability: "disabled", statusNote: "AI settings not loaded yet" };
  const entry = config.providers?.[info.id as keyof LlmConfig["providers"]];
  if (info.id === "local") {
    if (!entry?.enabled) {
      return { availability: "disabled", statusNote: "offline engine not set up — AI Settings → 🚀 Set up offline AI" };
    }
    if (
      installedLocalModels.length > 0 &&
      !installedLocalModels.includes(model) &&
      !model.startsWith("nexora-")
    ) {
      return { availability: "not-installed", statusNote: "not downloaded on this PC yet" };
    }
    return { availability: "ready", statusNote: null };
  }
  const hasKey = Boolean(entry?.apiKey && entry.apiKey.trim());
  const hasBase = Boolean(entry?.baseUrl && entry.baseUrl.trim());
  if (!entry?.enabled || (!hasKey && !(info.id === "custom" && hasBase))) {
    return {
      availability: hasKey || hasBase ? "disabled" : "needs-key",
      statusNote: hasKey || hasBase ? "provider disabled in AI Settings" : "add this provider's API key in AI Settings",
    };
  }
  return { availability: "ready", statusNote: null };
}

/**
 * Build the global catalog: every model of every provider, free first, each
 * entry carrying the label, price and availability the UI prints.
 */
export function buildModelCatalog(input: {
  providers: LlmProviderInfo[];
  config: LlmConfig | null;
  installedLocalModels?: string[];
}): ModelCatalog {
  const installed = input.installedLocalModels ?? [];
  const entries: CatalogEntry[] = [];
  const seen = new Set<string>();

  for (const info of input.providers) {
    const providerName = providerBrandLabel(info, input.config);
    const providerLabel = providerDisplayName(info.id);
    // Local: the models this PC actually has lead, curated defaults follow.
    const models = [...info.models];
    if (info.id === "local") {
      for (const model of installed) if (!models.includes(model)) models.unshift(model);
    }
    for (const model of models) {
      const id = `${info.id}|${model}`;
      if (seen.has(id)) continue;
      seen.add(id);
      const classification = classifyModel(info, model, input.config);
      const { availability, statusNote } = availabilityFor(info, model, input.config, installed);
      const metadata = metadataFor(info, model);
      entries.push({
        id,
        providerId: info.id,
        providerName,
        providerLabel,
        providerIcon: providerIcon(info.id),
        model,
        tier: classification.tier,
        freeKind: classification.freeKind,
        freeEvidence: classification.freeEvidence,
        pricingUsdPer1M: classification.pricingUsdPer1M,
        capabilityTier: metadata?.capabilityTier ?? 0,
        speedClass: metadata?.speedClass ?? 0,
        availability,
        statusNote,
      });
    }
  }

  const free = entries
    .filter((entry) => entry.tier === "free")
    .sort(
      (a, b) =>
        AVAILABILITY_ORDER[a.availability] - AVAILABILITY_ORDER[b.availability] ||
        b.capabilityTier - a.capabilityTier ||
        a.providerName.localeCompare(b.providerName) ||
        a.model.localeCompare(b.model),
    );
  const paid = entries
    .filter((entry) => entry.tier === "paid")
    .sort(
      (a, b) =>
        AVAILABILITY_ORDER[a.availability] - AVAILABILITY_ORDER[b.availability] ||
        (a.pricingUsdPer1M ?? Number.POSITIVE_INFINITY) -
          (b.pricingUsdPer1M ?? Number.POSITIVE_INFINITY) ||
        b.capabilityTier - a.capabilityTier ||
        a.providerName.localeCompare(b.providerName) ||
        a.model.localeCompare(b.model),
    );

  return { entries: [...free, ...paid], free, paid };
}

export interface CatalogFilter {
  query?: string;
  tier?: "all" | ModelTier;
  providerId?: string | null;
}

/**
 * Search across every provider. Filtering never merges the two tiers: the
 * result keeps `free` and `paid` apart so the UI can keep free models first.
 */
export function filterCatalog(catalog: ModelCatalog, filter: CatalogFilter): ModelCatalog {
  const query = (filter.query ?? "").trim().toLowerCase();
  const tier = filter.tier ?? "all";
  const providerId = filter.providerId ?? null;
  const matches = (entry: CatalogEntry): boolean => {
    if (providerId && entry.providerId !== providerId) return false;
    if (tier !== "all" && entry.tier !== tier) return false;
    if (!query) return true;
    const haystack = [
      entry.model,
      entry.providerName,
      entry.providerLabel,
      entry.freeKind === "permanent" ? "free permanent" : entry.freeKind === "free-tier" ? "free tier" : "paid",
      entry.statusNote ?? "",
    ]
      .join(" ")
      .toLowerCase();
    return query.split(/\s+/).every((term) => haystack.includes(term));
  };
  const free = catalog.free.filter(matches);
  const paid = catalog.paid.filter(matches);
  return { entries: [...free, ...paid], free, paid };
}

export interface PickerSection {
  kind: "free" | "paid";
  title: string;
  /** Entries actually rendered (capped) — large catalogs stay cheap. */
  entries: CatalogEntry[];
  /** How many matched before the cap. */
  total: number;
  /** Matched but not rendered yet ("show more"). */
  hidden: number;
}

/**
 * The composer popup's fixed order: Smart Auto, then FREE MODELS, then PAID
 * MODELS. Search/filters shrink the entries but never reorder the sections or
 * move a paid model above a free one; a "Free" filter hides Smart Auto only
 * when the user asked for paid models specifically.
 */
export function buildPickerSections(
  catalog: ModelCatalog,
  filter: CatalogFilter,
  limit: number,
): { auto: boolean; sections: PickerSection[]; free: PickerSection; paid: PickerSection } {
  const filtered = filterCatalog(catalog, filter);
  const cap = Math.max(1, limit);
  const free: PickerSection = {
    kind: "free",
    title: "FREE MODELS",
    entries: filtered.free.slice(0, cap),
    total: filtered.free.length,
    hidden: Math.max(0, filtered.free.length - cap),
  };
  const paid: PickerSection = {
    kind: "paid",
    title: "PAID MODELS",
    entries: filtered.paid.slice(0, cap),
    total: filtered.paid.length,
    hidden: Math.max(0, filtered.paid.length - cap),
  };
  return {
    auto: (filter.tier ?? "all") !== "paid",
    sections: [free, paid],
    free,
    paid,
  };
}

/** Provider summary used by the AI Settings panel: same data, grouped. */
export interface CatalogProviderGroup {
  providerId: string;
  providerName: string;
  free: CatalogEntry[];
  paid: CatalogEntry[];
}

export function groupCatalogByProvider(catalog: ModelCatalog): CatalogProviderGroup[] {
  const groups = new Map<string, CatalogProviderGroup>();
  const touch = (entry: CatalogEntry): CatalogProviderGroup => {
    const existing = groups.get(entry.providerId);
    if (existing) return existing;
    const group: CatalogProviderGroup = {
      providerId: entry.providerId,
      providerName: entry.providerName,
      free: [],
      paid: [],
    };
    groups.set(entry.providerId, group);
    return group;
  };
  for (const entry of catalog.free) touch(entry).free.push(entry);
  for (const entry of catalog.paid) touch(entry).paid.push(entry);
  return [...groups.values()].sort((a, b) => b.free.length - a.free.length || a.providerName.localeCompare(b.providerName));
}

/** "$12 / 1M out" — or an honest "price not published". */
export function formatPrice(entry: CatalogEntry): string {
  if (entry.tier === "free") return "free";
  if (entry.pricingUsdPer1M === null) return "price not published";
  const value = entry.pricingUsdPer1M;
  return `$${value < 1 ? value.toFixed(2) : value.toFixed(value % 1 === 0 ? 0 : 1)} / 1M out`;
}

/** The composer's one-line description of the current selection. */
export function describeSelection(
  catalog: ModelCatalog,
  activeModelId: string | null,
  smartAuto: boolean,
): { label: string; tier: "auto" | ModelTier | "unknown"; entry: CatalogEntry | null } {
  if (smartAuto) return { label: "Smart Auto", tier: "auto", entry: null };
  const entry = activeModelId ? catalog.entries.find((item) => item.id === activeModelId) ?? null : null;
  if (!entry) {
    // A saved model the live catalog no longer lists: keep the selection
    // intact and say so instead of guessing that it is free or paid.
    const fallback = activeModelId ? activeModelId.split("|")[1] || activeModelId : "no model set";
    return { label: fallback, tier: "unknown", entry: null };
  }
  return { label: `${entry.providerName} · ${entry.model}`, tier: entry.tier, entry };
}
