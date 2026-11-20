import { describe, expect, it } from "vitest";

import {
  buildModelCatalog,
  buildPickerSections,
  describeSelection,
  filterCatalog,
  formatPrice,
  groupCatalogByProvider,
  isLoopbackBaseUrl,
  providerBrandLabel,
  type CatalogEntry,
} from "./modelCatalog";
import type { LlmConfig, LlmProviderId, LlmProviderInfo } from "../types/llm";

const provider = (
  id: LlmProviderId,
  models: string[],
  metadata: { name: string; cost?: number | null; free?: boolean; tier?: number }[] = [],
  apiBaseUrl = "",
): LlmProviderInfo => ({
  id,
  name: id,
  defaultModel: models[0] ?? "",
  apiBaseUrl,
  models,
  icon: "x",
  modelMetadata: models.map((name) => {
    const meta = metadata.find((entry) => entry.name === name);
    return {
      name,
      costPer1mTokens: meta?.cost ?? null,
      speedClass: 2,
      capabilityTier: meta?.tier ?? 7,
      freeTierAvailable: meta?.free ?? false,
    };
  }),
});

const configWith = (active: LlmProviderId, baseUrls: Partial<Record<LlmProviderId, string>> = {}): LlmConfig =>
  ({
    activeProvider: active,
    smartAuto: false,
    autoSwitchOnQuotaHit: true,
    providers: {
      openai: { provider: "openai", apiKey: "", model: "gpt-6-astra", enabled: false },
      anthropic: { provider: "anthropic", apiKey: "", model: "claude-opus-5-5", enabled: false },
      gemini: { provider: "gemini", apiKey: "", model: "gemini-3.5-flash", enabled: true },
      custom: {
        provider: "custom",
        apiKey: "nim-key",
        model: "nvidia/nemotron-3-ultra-550b-a55b",
        enabled: true,
        baseUrl: baseUrls.custom ?? "https://integrate.api.nvidia.com/v1",
      },
      local: { provider: "local", apiKey: "", model: "qwen2.5-coder:7b", enabled: true, baseUrl: "http://localhost:8080/v1" },
    },
  }) as LlmConfig;

const find = (entries: CatalogEntry[], model: string) => entries.find((entry) => entry.model === model);

describe("global model catalog", () => {
  it("labels NVIDIA NIM models as free-tier and names the provider", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider(
          "custom",
          ["nvidia/nemotron-3-ultra-550b-a55b"],
          [{ name: "nvidia/nemotron-3-ultra-550b-a55b", free: true }],
          "https://integrate.api.nvidia.com/v1",
        ),
      ],
      config: configWith("custom"),
    });
    const entry = catalog.free[0];
    expect(entry.providerName).toBe("NVIDIA NIM");
    expect(entry.tier).toBe("free");
    expect(entry.freeKind).toBe("free-tier");
  });

  it("keeps Google Gemini in the free tier and OpenAI in paid with its price", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("gemini", ["gemini-3.5-flash"], [{ name: "gemini-3.5-flash", free: true, tier: 8 }]),
        provider("openai", ["gpt-6-astra"], [{ name: "gpt-6-astra", cost: 60, free: false, tier: 10 }]),
      ],
      config: configWith("gemini"),
    });
    const gemini = find(catalog.free, "gemini-3.5-flash");
    expect(gemini?.providerName).toBe("Google Gemini");
    expect(gemini?.freeKind).toBe("free-tier");

    const openai = find(catalog.paid, "gpt-6-astra");
    expect(openai?.providerName).toBe("OpenAI");
    expect(openai?.pricingUsdPer1M).toBe(60);
    expect(formatPrice(openai as CatalogEntry)).toBe("$60 / 1M out");
  });

  it("never classifies a paid OpenRouter model as free even when the provider metadata is optimistic", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider(
          "custom",
          ["nvidia/nemotron-3-super-120b-a12b:free", "anthropic/claude-opus-5-5"],
          [
            { name: "nvidia/nemotron-3-super-120b-a12b:free", free: true },
            // The Custom provider marks everything free-tier in the backend table;
            // an OpenRouter paid id must still land in PAID MODELS.
            { name: "anthropic/claude-opus-5-5", free: true, cost: 25 },
          ],
          "https://openrouter.ai/api/v1",
        ),
      ],
      config: configWith("custom", { custom: "https://openrouter.ai/api/v1" }),
    });
    const free = find(catalog.free, "nvidia/nemotron-3-super-120b-a12b:free");
    expect(free?.freeKind).toBe("permanent");
    expect(find(catalog.free, "anthropic/claude-opus-5-5")).toBeUndefined();
    const paid = find(catalog.paid, "anthropic/claude-opus-5-5");
    expect(paid?.providerName).toBe("OpenRouter");
    expect(paid?.pricingUsdPer1M).toBe(25);
  });

  it("treats an unknown endpoint's models as paid with an honest price", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("custom", ["mystery-large"], [{ name: "mystery-large", free: true, cost: null }], "https://api.mystery.ai/v1"),
      ],
      config: configWith("custom", { custom: "https://api.mystery.ai/v1" }),
    });
    expect(catalog.free).toHaveLength(0);
    const paid = catalog.paid[0];
    expect(paid.providerName).toBe("Custom (api.mystery.ai)");
    expect(paid.pricingUsdPer1M).toBeNull();
    expect(formatPrice(paid)).toBe("price not published");
  });

  it("marks offline models permanent free and flags the ones this PC does not have", () => {
    const catalog = buildModelCatalog({
      providers: [provider("local", ["qwen2.5-coder:7b", "phi3.5:3.8b"])],
      config: configWith("local"),
      installedLocalModels: ["qwen2.5-coder:7b"],
    });
    expect(find(catalog.free, "qwen2.5-coder:7b")?.freeKind).toBe("permanent");
    expect(find(catalog.free, "qwen2.5-coder:7b")?.availability).toBe("ready");
    expect(find(catalog.free, "phi3.5:3.8b")?.availability).toBe("not-installed");
    // Ready models sort ahead of ones that still need a download.
    expect(catalog.free[0].model).toBe("qwen2.5-coder:7b");
  });

  it("treats a loopback OpenAI-compatible endpoint as permanently free", () => {
    expect(isLoopbackBaseUrl("http://127.0.0.1:1234/v1")).toBe(true);
    expect(isLoopbackBaseUrl("https://integrate.api.nvidia.com/v1")).toBe(false);
    const catalog = buildModelCatalog({
      providers: [provider("custom", ["llama-local"], [{ name: "llama-local", free: true }], "http://localhost:1234/v1")],
      config: configWith("custom", { custom: "http://localhost:1234/v1" }),
    });
    expect(catalog.free[0].freeKind).toBe("permanent");
    expect(catalog.paid).toHaveLength(0);
  });

  it("puts every free model ahead of every paid one and dedupes repeated ids", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("gemini", ["gemini-3.5-flash", "gemini-3.5-flash"], [{ name: "gemini-3.5-flash", free: true }]),
        provider("openai", ["gpt-5.4"], [{ name: "gpt-5.4", cost: 2.5 }]),
      ],
      config: configWith("gemini"),
    });
    expect(catalog.free).toHaveLength(1);
    expect(catalog.entries.map((entry) => entry.tier)).toEqual(["free", "paid"]);
  });

  it("searches every provider and keeps the free/paid split intact", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("gemini", ["gemini-3.5-flash", "gemini-3.1-pro-preview"], [
          { name: "gemini-3.5-flash", free: true },
          { name: "gemini-3.1-pro-preview", free: true },
        ]),
        provider("openai", ["gpt-5-mini"], [{ name: "gpt-5-mini", cost: 0.4 }]),
        provider("custom", ["deepseek-ai/deepseek-v3.2"], [{ name: "deepseek-ai/deepseek-v3.2", free: true }], "https://integrate.api.nvidia.com/v1"),
      ],
      config: configWith("gemini"),
    });
    const gemini = filterCatalog(catalog, { query: "gemini" });
    expect(gemini.paid).toHaveLength(0);
    expect(gemini.free.map((entry) => entry.model).sort()).toEqual(["gemini-3.1-pro-preview", "gemini-3.5-flash"]);

    const providerOnly = filterCatalog(catalog, { providerId: "custom" });
    expect(providerOnly.free.map((entry) => entry.providerName)).toEqual(["NVIDIA NIM"]);

    const paidOnly = filterCatalog(catalog, { tier: "paid" });
    expect(paidOnly.free).toHaveLength(0);
    expect(paidOnly.paid.map((entry) => entry.model)).toEqual(["gpt-5-mini"]);

    const noMatch = filterCatalog(catalog, { query: "claude" });
    expect(noMatch.entries).toHaveLength(0);
  });

  it("describes the composer selection and its tier", () => {
    const catalog = buildModelCatalog({
      providers: [provider("gemini", ["gemini-3.5-flash"], [{ name: "gemini-3.5-flash", free: true }])],
      config: configWith("gemini"),
    });
    expect(describeSelection(catalog, "gemini|gemini-3.5-flash", false)).toMatchObject({
      label: "Google Gemini · gemini-3.5-flash",
      tier: "free",
    });
    expect(describeSelection(catalog, "gemini|gemini-3.5-flash", true)).toMatchObject({
      label: "Smart Auto",
      tier: "auto",
    });
    // A saved model the live catalog dropped is reported as unknown, not
    // silently re-labelled free or paid.
    expect(describeSelection(catalog, "gemini|gemini-retired-model", false)).toMatchObject({
      label: "gemini-retired-model",
      tier: "unknown",
    });
  });

  it("orders the popup Smart Auto, then FREE MODELS, then PAID MODELS", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("openai", ["gpt-6-astra"], [{ name: "gpt-6-astra", cost: 60 }]),
        provider("gemini", ["gemini-3.5-flash"], [{ name: "gemini-3.5-flash", free: true }]),
        provider("custom", ["deepseek-ai/deepseek-v3.2"], [{ name: "deepseek-ai/deepseek-v3.2", free: true }], "https://integrate.api.nvidia.com/v1"),
      ],
      config: configWith("gemini"),
    });
    const order = buildPickerSections(catalog, {}, 40);
    expect(order.auto).toBe(true);
    expect(order.sections.map((section) => section.kind)).toEqual(["free", "paid"]);
    expect(order.free.total).toBe(2);
    expect(order.free.entries.map((entry) => entry.providerName).sort()).toEqual([
      "Google Gemini",
      "NVIDIA NIM",
    ]);
    expect(order.paid.total).toBe(1);

    // A paid-only filter still hides Smart Auto, but the sections keep order.
    const paidOnly = buildPickerSections(catalog, { tier: "paid" }, 40);
    expect(paidOnly.auto).toBe(false);
    expect(paidOnly.free.total).toBe(0);
    expect(paidOnly.paid.total).toBe(1);
  });

  it("caps the rendered rows of a large catalog and reports what is hidden", () => {
    const models = Array.from({ length: 250 }, (_, index) => `gemini-model-${index}`);
    const catalog = buildModelCatalog({
      providers: [provider("gemini", models, models.map((name) => ({ name, free: true })))],
      config: configWith("gemini"),
    });
    const view = buildPickerSections(catalog, {}, 40);
    expect(view.free.entries).toHaveLength(40);
    expect(view.free.total).toBe(250);
    expect(view.free.hidden).toBe(210);
    // Searching narrows the match set, not the section order.
    const searched = buildPickerSections(catalog, { query: "model-1" }, 40);
    expect(searched.free.total).toBe(111);
  });

  it("groups the same catalog by provider for AI Settings", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("gemini", ["gemini-3.5-flash"], [{ name: "gemini-3.5-flash", free: true }]),
        provider("openai", ["gpt-5.4"], [{ name: "gpt-5.4", cost: 2.5 }]),
      ],
      config: configWith("gemini"),
    });
    const groups = groupCatalogByProvider(catalog);
    expect(groups.map((group) => group.providerName)).toEqual(["Google Gemini", "OpenAI"]);
    expect(groups[0].free).toHaveLength(1);
    expect(groups[1].paid).toHaveLength(1);
  });

  it("falls back to the provider's own name when the endpoint is unknown", () => {
    expect(
      providerBrandLabel(provider("anthropic", ["claude-opus-5-5"]), configWith("anthropic")),
    ).toBe("Anthropic (Claude)");
  });
});

describe("expanded provider ecosystem", () => {
  const gatewayConfig = (enabled: LlmProviderId[], keys: Partial<Record<LlmProviderId, string>> = {}) =>
    ({
      activeProvider: "groq",
      smartAuto: true,
      autoSwitchOnQuotaHit: true,
      paidFallbackApproved: false,
      providers: Object.fromEntries(
        enabled.map((id) => [
          id,
          {
            provider: id,
            apiKey: keys[id] ?? "key",
            model: "seed",
            enabled: true,
          },
        ]),
      ),
    }) as LlmConfig;

  it("keeps a free gateway model in FREE MODELS and a paid one in PAID MODELS", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("groq", ["openai/gpt-oss-120b"], [{ name: "openai/gpt-oss-120b", free: true }]),
        provider("deepseek", ["deepseek-chat"], [{ name: "deepseek-chat", cost: 0.28 }]),
      ],
      config: gatewayConfig(["groq", "deepseek"]),
    });
    expect(catalog.free.map((entry) => entry.model)).toEqual(["openai/gpt-oss-120b"]);
    expect(catalog.paid.map((entry) => entry.model)).toEqual(["deepseek-chat"]);
    // Free section stays first in the combined order the composer renders.
    expect(catalog.entries[0].tier).toBe("free");
    expect(find(catalog.free, "openai/gpt-oss-120b")?.providerName).toBe("Groq");
  });

  it("treats a paid gateway model as paid even when its key is present", () => {
    const catalog = buildModelCatalog({
      providers: [provider("xai", ["grok-4"], [{ name: "grok-4", cost: 15 }])],
      config: gatewayConfig(["xai"]),
    });
    expect(catalog.free).toHaveLength(0);
    expect(catalog.paid).toHaveLength(1);
    expect(catalog.paid[0].availability).toBe("ready");
  });

  it("marks an unkeyed gateway as needs-key, never ready", () => {
    const catalog = buildModelCatalog({
      providers: [provider("moonshot", ["kimi-k2-0905-preview"], [{ name: "kimi-k2-0905-preview" }])],
      config: {
        activeProvider: "gemini",
        providers: {
          moonshot: { provider: "moonshot", apiKey: "", model: "kimi-k2-0905-preview", enabled: false },
        },
      } as LlmConfig,
    });
    expect(catalog.paid[0].availability).toBe("needs-key");
  });

  it("still renders Smart Auto, FREE MODELS, PAID MODELS in that order", () => {
    const catalog = buildModelCatalog({
      providers: [
        provider("groq", ["openai/gpt-oss-120b"], [{ name: "openai/gpt-oss-120b", free: true }]),
        provider("deepseek", ["deepseek-chat"], [{ name: "deepseek-chat", cost: 0.28 }]),
      ],
      config: gatewayConfig(["groq", "deepseek"]),
    });
    const sections = buildPickerSections(catalog, { query: "" }, 50);
    expect(sections.auto).toBe(true);
    expect(sections.sections.map((section) => section.kind)).toEqual(["free", "paid"]);
    expect(sections.free.entries[0].providerName).toBe("Groq");
    expect(sections.paid.entries[0].providerId).toBe("deepseek");
  });
});
