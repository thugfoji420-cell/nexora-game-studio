import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { renderToStaticMarkup } from "react-dom/server";
import {
  ProviderPingRow,
  TestAllSummary,
  canPingProvider,
  classifyPing,
  configuredPingTargets,
  customModelListHint,
  describeModelRefresh,
  pingStatusFromError,
  pingStatusFromResponse,
  summarizePings,
} from "./LlmSettingsPage";
import { createDefaultLlmConfig } from "../services/llm";
import type { ChatResponse, LlmConfig } from "../types/llm";

const resp = (overrides: Partial<ChatResponse> = {}): ChatResponse => ({
  content: "Hello from the model",
  model: "gemini-3.8-flash",
  provider: "gemini",
  tokensUsed: 12,
  finishReason: "STOP",
  ...overrides,
});

const config = (mutate: (c: LlmConfig) => void): LlmConfig => {
  const c = createDefaultLlmConfig();
  mutate(c);
  return c;
};

describe("AI Settings test-connection ping", () => {
  it("maps a successful response to an OK status with latency and model", () => {
    const s = pingStatusFromResponse(resp(), 123, "gemini-3.8-flash");
    expect(s.state).toBe("ok");
    expect(s.ok).toBe(true);
    expect(s.ms).toBe(123);
    expect(s.model).toBe("gemini-3.8-flash");
    expect(s.message).toContain("Hello from the model");
  });

  it("treats an empty reply as OK but says so explicitly", () => {
    const s = pingStatusFromResponse(resp({ content: "   " }), 50, "m");
    expect(s.state).toBe("ok");
    expect(s.message).toContain("empty reply");
  });

  it("prefers the backend error field over content", () => {
    const s = pingStatusFromResponse(resp({ error: "401 invalid key" }), 30, "m");
    expect(s.state).toBe("err");
    expect(s.ok).toBe(false);
    expect(s.message).toBe("401 invalid key");
  });

  it("extracts human text from Tauri rejection shapes", () => {
    expect(pingStatusFromError({ message: "invalid variant" }, 10, "m").message).toBe("invalid variant");
    expect(pingStatusFromError("plain failure", 10, "m").message).toBe("plain failure");
    expect(pingStatusFromError(new Error("boom"), 10, "m").message).toBe("boom");
  });

  it("pings configured providers only — key required, or custom endpoint without one", () => {
    const cfg = config((c) => {
      c.providers.gemini!.enabled = true;
      c.providers.gemini!.apiKey = "g-key";
      c.providers.openai!.enabled = true; // enabled but no key -> not pingable
      c.providers.custom!.enabled = true;
      c.providers.custom!.baseUrl = "http://localhost:11434/v1"; // local, no key needed
      c.providers.anthropic!.enabled = false;
      c.providers.anthropic!.apiKey = "sk-nope";
    });
    expect(configuredPingTargets(cfg)).toEqual(["gemini", "custom"]);
    expect(canPingProvider("custom", cfg.providers.custom)).toBe(true);
    expect(canPingProvider("openai", cfg.providers.openai)).toBe(false);
    expect(canPingProvider("gemini", undefined)).toBe(false);
  });

  it("renders the ping row markup for every state", () => {
    const idle = renderToStaticMarkup(<ProviderPingRow ping={undefined} />);
    expect(idle).toContain("llm-ping-row--idle");
    expect(idle).toContain("not tested yet");
    expect(idle).toContain("Test connection:");

    const testing = renderToStaticMarkup(
      <ProviderPingRow ping={{ state: "testing", ok: false, message: "Pinging\u2026", ms: null, model: "m" }} />,
    );
    expect(testing).toContain("llm-ping-row--testing");
    expect(testing).toContain("llm-ping-row__dot--pulse");
    expect(testing).toContain("pinging\u2026");

    const ok = renderToStaticMarkup(
      <ProviderPingRow ping={{ state: "ok", ok: true, message: "replied: hi", ms: 142, model: "gemini-3.8-flash" }} />,
    );
    expect(ok).toContain("llm-ping-row--ok");
    expect(ok).not.toContain("llm-ping-row__dot--pulse");
    expect(ok).toContain("OK \u2014 gemini-3.8-flash \u00b7 142 ms \u00b7 replied: hi");

    const err = renderToStaticMarkup(
      <ProviderPingRow ping={{ state: "err", ok: false, message: "401 invalid key", ms: 88, model: "m" }} />,
    );
    expect(err).toContain("llm-ping-row--err");
    expect(err).toContain("FAIL \u2014 401 invalid key \u00b7 88 ms");
    expect(err).toContain('role="status"');
  });
});

describe("Test-all summary card (valid keys / quota-limited / wrong base URLs)", () => {
  const settled = (
    state: "ok" | "err",
    message: string,
    model = "gemini-3.8-flash",
    ms: number | null = 40,
  ) => ({ state, ok: state === "ok", message, ms, model });

  it("classifies every failure family the friendly errors speak", () => {
    expect(classifyPing(settled("ok", "replied: Connection successful"))).toBe("valid");
    // Quota says "API key accepted" — it must never read as a key problem.
    expect(
      classifyPing(
        settled(
          "err",
          "API key accepted, but the free quota for gemini-3.1-pro is exhausted (429, retry in 13h31m).",
        ),
      ),
    ).toBe("quota");
    expect(classifyPing(settled("err", "rate limited by upstream"))).toBe("quota");
    expect(
      classifyPing(settled("err", "API key rejected (401) \u2014 check the key for Google Gemini.")),
    ).toBe("bad-key");
    expect(
      classifyPing(
        settled(
          "err",
          "endpoint returned 404 \u2014 the Base URL path does not exist. For OpenRouter use https://openrouter.ai/api/v1",
        ),
      ),
    ).toBe("bad-url");
    expect(
      classifyPing(settled("err", "Request failed: Connection refused (os error 122)")),
    ).toBe("bad-url");
    // A slow endpoint is not a wrong URL, and parse noise is just noise.
    expect(classifyPing(settled("err", "Request timed out after 30 seconds"))).toBe("other");
    expect(classifyPing(settled("err", "Failed to parse response: unexpected token"))).toBe(
      "other",
    );
  });

  it("groups settled pings in fixed order, omitting empty categories and in-flight rows", () => {
    const groups = summarizePings({
      gemini: settled("err", "API key accepted, but the free quota for g is exhausted (429)."),
      custom: settled("err", "Request failed: Connection refused (os error 122)"),
      openai: settled("ok", "replied: Connection successful"),
      anthropic: settled("err", "API key rejected (401)"),
      local: {
        state: "testing",
        ok: false,
        message: "Pinging\u2026",
        ms: null,
        model: "qwen2.5-coder:7b",
      },
    });
    expect(groups.map((g) => g.category)).toEqual([
      "valid",
      "quota",
      "bad-url",
      "bad-key",
    ]);
    expect(groups[0].items[0]).toMatchObject({
      pid: "openai",
      label: "OpenAI",
      model: "gemini-3.8-flash",
    });
    expect(groups[1].items[0].pid).toBe("gemini");
    expect(groups[2].items[0].pid).toBe("custom");
    expect(groups[3].items[0].pid).toBe("anthropic");
  });

  it("renders the three requested buckets and hides the card with no results", () => {
    const hidden = renderToStaticMarkup(<TestAllSummary pings={{}} testing={false} />);
    expect(hidden).toBe("");

    const card = renderToStaticMarkup(
      <TestAllSummary
        pings={{
          gemini: settled("err", "API key accepted, but the free quota for g is exhausted (429)."),
          openai: settled("ok", "replied: Connection successful"),
          custom: settled("err", "endpoint returned 404 \u2014 the Base URL path does not exist."),
        }}
        testing={true}
      />,
    );
    expect(card).toContain("Test-all summary");
    expect(card).toContain("results update live");
    expect(card).toContain("Keys valid (1)");
    expect(card).toContain("Quota-limited (key accepted) (1)");
    expect(card).toContain("Wrong base URL / unreachable (1)");
    expect(card).toContain("Google Gemini");
    expect(card).toContain("Custom (OpenAI-compatible)");
    expect(card).toContain("(429");
    expect(card).not.toContain("Key rejected");
  });
});

describe("Refresh models note (AI Settings)", () => {
  it("reports what each source served and what was added", () => {
    const note = describeModelRefresh({
      discovered: { local: 2, custom: 85, gemini: 34 },
      added: { custom: 3 },
      errors: [],
    });
    expect(note).toContain("Added 3 models");
    expect(note).toContain("custom +3");
    expect(note).toContain("custom 85");
    expect(note).toContain("local 2");
  });

  it("singularises a single new model", () => {
    expect(
      describeModelRefresh({ discovered: { custom: 10 }, added: { custom: 1 }, errors: [] }),
    ).toMatch(/^Added 1 model — custom \+1/);
  });

  it("says the catalog is current when nothing is new", () => {
    const note = describeModelRefresh({ discovered: { gemini: 34 }, added: {}, errors: [] });
    expect(note).toContain("catalog up to date");
    expect(note).toContain("gemini 34");
  });

  it("surfaces a failed source instead of pretending it was empty", () => {
    const note = describeModelRefresh({
      discovered: { custom: 85 },
      added: {},
      errors: ["local: engine offline"],
    });
    expect(note).toContain("catalog up to date");
    expect(note).toContain("local: engine offline");
    expect(
      describeModelRefresh({ discovered: {}, added: {}, errors: ["custom: 401 Unauthorized"] }),
    ).toBe("No model source answered — custom: 401 Unauthorized");
  });

  it("never renders a missing payload as a success", () => {
    expect(describeModelRefresh(undefined)).toBe("No model source answered.");
  });
});

describe("Custom endpoint model-list hint (curated-only dropdown)", () => {
  it("explains why a remote endpoint with no API key lists only built-in models", () => {
    const hint = customModelListHint("https://api.groq.com/openai/v1", "");
    expect(hint).toBeTruthy();
    expect(hint).toMatch(/built-in model list/i);
    expect(hint).toMatch(/without an API key/i);
  });

  it("says nothing once a key is configured", () => {
    expect(customModelListHint("https://api.groq.com/openai/v1", " gsk-123 ")).toBeNull();
  });

  it("says nothing for endpoints whose catalog needs no key", () => {
    // Loopback servers (LM Studio, Ollama, vLLM) and OpenRouter's public list.
    expect(customModelListHint("http://localhost:1234/v1", "")).toBeNull();
    expect(customModelListHint("http://127.0.0.1:8000/v1", "")).toBeNull();
    expect(customModelListHint("https://openrouter.ai/api/v1", "")).toBeNull();
  });

  it("treats a blank Base URL as the remote default, which needs a key", () => {
    expect(customModelListHint("", "")).toBeTruthy();
  });

  it("does not claim an unparseable Base URL needs a key", () => {
    expect(customModelListHint("not a url", "")).toBeNull();
  });

  it("does not mistake a remote http host for a loopback server", () => {
    expect(customModelListHint("http://example.com/v1", "")).toBeTruthy();
  });
});
