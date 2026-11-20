import { describe, expect, it } from "vitest";
import {
  availabilityTone,
  ecosystemTotalsLine,
  filterMarketplaceModels,
  filterPlatforms,
  groupMarketplaceModels,
  groupPlatforms,
  marketplaceHeadline,
  matchesMarketplaceFilter,
  MODALITY_ORDER,
  type EcosystemCounts,
  type EcosystemModel,
  type EcosystemPlatform,
} from "./ecosystem";

const model = (over: Partial<EcosystemModel>): EcosystemModel => ({
  id: "m",
  name: "m",
  providerId: "p",
  providerName: "Provider",
  modality: "text",
  modalityLabel: "Text",
  tasks: ["chat"],
  cost: "paid",
  costLabel: "paid",
  freeEvidence: null,
  priceNote: null,
  verification: "declared_capability",
  verificationLabel: "documented capability",
  source: "official docs (seeded)",
  api: "OpenAI-compatible chat",
  endpoint: null,
  chatSelectable: true,
  note: null,
  ...over,
});

const MODELS: EcosystemModel[] = [
  model({ id: "gpt-6", name: "gpt-6", providerId: "openai", providerName: "OpenAI" }),
  model({
    id: "qwen2.5-coder:7b",
    name: "qwen2.5-coder:7b",
    providerId: "local",
    providerName: "Offline local model",
    tasks: ["chat", "coding", "local"],
    cost: "free",
    costLabel: "free",
  }),
  model({
    id: "flux-schnell",
    name: "FLUX.1 [schnell]",
    providerId: "black-forest-labs",
    providerName: "Black Forest Labs (FLUX)",
    modality: "image",
    modalityLabel: "Image",
    tasks: ["text-to-image", "open-weights"],
    cost: "free",
    costLabel: "free",
    chatSelectable: false,
  }),
  model({
    id: "runway-gen4",
    name: "Runway Gen-4 Turbo",
    providerId: "runway",
    providerName: "Runway",
    modality: "video",
    modalityLabel: "Video",
    tasks: ["text-to-video"],
    chatSelectable: false,
  }),
  model({
    id: "sonar-pro",
    name: "Perplexity Sonar Pro",
    providerId: "perplexity",
    providerName: "Perplexity",
    modality: "search",
    modalityLabel: "Search",
    tasks: ["web-search", "research"],
    cost: "unknown",
    costLabel: "price unknown",
    chatSelectable: false,
  }),
];

describe("marketplace filters", () => {
  it("keeps both free classes and drops paid rows for the Free chip", () => {
    const free = filterMarketplaceModels(MODELS, { filter: "free" });
    expect(free.map((m) => m.id)).toEqual([
      "qwen2.5-coder:7b",
      "flux-schnell",
    ]);
  });

  it("filters by task, modality and locality without crossing conversations", () => {
    expect(filterMarketplaceModels(MODELS, { filter: "coding" })).toHaveLength(1);
    expect(filterMarketplaceModels(MODELS, { filter: "image" })[0].id).toBe("flux-schnell");
    expect(filterMarketplaceModels(MODELS, { filter: "video" })[0].id).toBe("runway-gen4");
    expect(filterMarketplaceModels(MODELS, { filter: "local" })[0].id).toBe("qwen2.5-coder:7b");
    // "chat" means routable from the composer — a media row must never match.
    expect(
      filterMarketplaceModels(MODELS, { filter: "chat" }).every((m) => m.chatSelectable),
    ).toBe(true);
  });

  it("requires every query term to match somewhere in the row", () => {
    expect(filterMarketplaceModels(MODELS, { query: "flux" })).toHaveLength(1);
    expect(filterMarketplaceModels(MODELS, { query: "flux openai" })).toHaveLength(0);
    expect(filterMarketplaceModels(MODELS, { query: "  " })).toHaveLength(MODELS.length);
    expect(matchesMarketplaceFilter(MODELS[4], "all")).toBe(true);
  });
});

describe("marketplace grouping and headline", () => {
  it("keeps the registry's modality order and omits empty groups", () => {
    const groups = groupMarketplaceModels([...MODELS].reverse());
    expect(groups.map((g) => g.modality)).toEqual(["text", "image", "video", "search"]);
    // Order inside a group is the input order, not re-sorted.
    expect(groups[0].models).toHaveLength(2);
    expect(groupMarketplaceModels([])).toEqual([]);
    expect(MODALITY_ORDER[0]).toBe("text");
  });

  it("counts free, paid, unknown and routable honestly", () => {
    const counts = {
      platforms: 119,
      liveCallablePlatforms: 30,
      catalogOnlyPlatforms: 44,
    } as EcosystemCounts;
    const line = marketplaceHeadline(MODELS, counts);
    expect(line).toContain("5 models");
    expect(line).toContain("2 free");
    expect(line).toContain("2 paid");
    expect(line).toContain("1 price unknown");
    expect(line).toContain("2 routable from the composer");
    expect(line).toContain("119 platforms (30 live-callable, 44 catalog-only)");
  });
});

const platform = (over: Partial<EcosystemPlatform>): EcosystemPlatform => ({
  id: "x",
  name: "X",
  category: "chat_provider",
  categoryLabel: "Model provider",
  subcategory: "hosted gateway",
  description: "",
  website: "https://example.com",
  docsUrl: null,
  integration: "fully_integrated",
  integrationLabel: "Integrated",
  availability: "live_callable",
  availabilityLabel: "Live callable",
  apiAvailable: true,
  apiProtocol: "OpenAI-compatible",
  endpoint: null,
  auth: null,
  catalogSource: null,
  freeTier: false,
  cost: "paid",
  verification: "declared_capability",
  verificationLabel: "documented capability",
  local: false,
  chatProviderId: null,
  capabilities: [],
  notes: null,
  ...over,
});

describe("platform registry views", () => {
  const platforms = [
    platform({ id: "openrouter", name: "OpenRouter", category: "chat_provider" }),
    platform({
      id: "kilo",
      name: "Kilo Code",
      category: "coding_agent",
      categoryLabel: "Coding agent",
      integration: "ui_cli_platform",
      integrationLabel: "App / CLI (not an API)",
      availability: "platform_only",
      availabilityLabel: "App / CLI only",
      apiAvailable: false,
    }),
    platform({
      id: "runway",
      name: "Runway",
      category: "video_generation",
      categoryLabel: "Video generation",
      integration: "specialized_service",
      integrationLabel: "Specialized media API",
      availability: "catalog_only",
      availabilityLabel: "Catalog only",
    }),
  ];

  it("searches across name, capabilities and integration label", () => {
    expect(filterPlatforms(platforms, { query: "kilo" }).map((p) => p.id)).toEqual(["kilo"]);
    expect(filterPlatforms(platforms, { query: "specialized" }).map((p) => p.id)).toEqual([
      "runway",
    ]);
    expect(filterPlatforms(platforms, { query: "" })).toHaveLength(3);
  });

  it("filters by category and groups in a fixed order", () => {
    expect(filterPlatforms(platforms, { category: "coding_agent" })).toHaveLength(1);
    const groups = groupPlatforms(platforms);
    expect(groups.map((g) => g.category)).toEqual([
      "chat_provider",
      "coding_agent",
      "video_generation",
    ]);
    expect(groups[1].label).toBe("Coding agent");
  });

  it("only a live-callable platform is toned live", () => {
    expect(availabilityTone("live_callable")).toBe("live");
    // A documented API with no adapter is not live — it is catalog-only.
    expect(availabilityTone("catalog_only")).toBe("ready");
    expect(availabilityTone("needs_setup")).toBe("ready");
    expect(availabilityTone("platform_only")).toBe("app");
    expect(availabilityTone("unavailable")).toBe("blocked");
    expect(availabilityTone("blocked")).toBe("blocked");
  });

  it("summarizes the ecosystem totals", () => {
    const line = ecosystemTotalsLine({
      platforms: 119,
      chatProviders: 24,
      gateways: 12,
      codingAgents: 20,
      localRuntimes: 12,
      specializedPlatforms: 51,
      liveCallablePlatforms: 30,
      catalogOnlyPlatforms: 44,
      platformOnlyPlatforms: 20,
      needsSetupPlatforms: 20,
      blockedPlatforms: 4,
      unavailablePlatforms: 1,
      models: 300,
      chatModels: 200,
      mediaModels: 100,
      freeModels: 20,
      paidModels: 70,
      freeTierModels: 10,
      unknownCostModels: 0,
    });
    expect(line).toContain("119 platforms");
    expect(line).toContain("24 chat providers");
    expect(line).toContain("20 coding agents");
    expect(line).toContain("30 live-callable");
    expect(line).toContain("44 catalog-only");
  });
});
