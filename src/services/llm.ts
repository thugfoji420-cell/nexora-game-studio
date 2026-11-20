import { invoke } from "@tauri-apps/api/core";
import type { LocalAiStatus } from "../types/llm";
import type {
  ChatDecisionTrace,
  LlmConfig,
  LlmProviderInfo,
  ChatMessage,
  ChatResponse,
} from "../types/llm";

/** Get the current LLM configuration */
export const getLlmConfig = (): Promise<LlmConfig> =>
  invoke<LlmConfig>("get_llm_config");

/**
 * How the last chat turns were routed: task, eligible routes with scores, the
 * ones excluded and why, and who answered. Recorded by the backend from the
 * real plan — nothing here is reconstructed by the UI.
 */
export const getChatRoutingTrace = (): Promise<ChatDecisionTrace[]> =>
  invoke<ChatDecisionTrace[]>("get_chat_routing_trace");

/** Where to get an API key per provider (opened in the system browser). */
export const API_KEY_URLS = {
  openai: "https://platform.openai.com/api-keys",
  anthropic: "https://console.anthropic.com/settings/keys",
  gemini: "https://aistudio.google.com/apikey",
  custom: "https://build.nvidia.com",
  local: "https://ollama.com/download",
  openrouter: "https://openrouter.ai/keys",
  groq: "https://console.groq.com/keys",
  cerebras: "https://cloud.cerebras.ai/platform/api-keys",
  mistral: "https://console.mistral.ai/api-keys",
  deepseek: "https://platform.deepseek.com/api_keys",
  xai: "https://console.x.ai",
  together: "https://api.together.ai/settings/api-keys",
  fireworks: "https://fireworks.ai/account/api-keys",
  deepinfra: "https://deepinfra.com/dash/api_keys",
  siliconflow: "https://cloud.siliconflow.cn/account/ak",
  novita: "https://novita.ai/settings/key-management",
  hyperbolic: "https://app.hyperbolic.xyz/settings",
  moonshot: "https://platform.moonshot.ai/console/api-keys",
  zhipu: "https://open.bigmodel.cn/usercenter/apikeys",
  minimax: "https://platform.minimax.io/user-center/basic-information/interface-key",
  qwen: "https://bailian.console.alibabacloud.com/?apiKey=1",
  huggingface: "https://huggingface.co/settings/tokens",
  perplexity: "https://www.perplexity.ai/settings/api",
  sambanova: "https://cloud.sambanova.ai/apis",
} as const;

/** Probe the offline local AI runtime (Ollama / llama-server / LM Studio). */
export const localAiStatus = (baseUrl?: string): Promise<LocalAiStatus> =>
  invoke<LocalAiStatus>("local_ai_status", { baseUrl: baseUrl ?? null });

/** Start the detected local runtime (bundled llama-server sidecar / Ollama).
 *  `model` is the configured model — the one that must actually be installed. */
export const localAiStart = (model?: string): Promise<string> =>
  invoke<string>("local_ai_start", { model: model ?? null });

/** One-click GGUF download (streamed, SHA-256 verified) into app data dir. */
export const localAiDownloadModel = (): Promise<string> =>
  invoke<string>("local_ai_download_model");

/** Guided zero-setup flow: probe → model → engine → ready (emits local-ai-setup).
 *  `model` is the configured model — setup installs that one, not just the default. */
export const localAiSetup = (model?: string): Promise<string> =>
  invoke<string>("local_ai_setup", { model: model ?? null });

/** One 'local-ai-setup' stage event from the guided flow. */
export interface SetupStage {
  stage: "probe" | "model" | "engine" | "ready";
  status: "running" | "done" | "error";
  detail: string;
}

/** Progress payload for the 'llama-model-download' Tauri event. */
export interface ModelDownloadProgress {
  received: number;
  total: number;
  percent: number;
  done: boolean;
  verifying?: boolean;
  /** Ollama pull status text when the update came from the registry pull. */
  status?: string;
}

/** Open an https URL in the system default browser (Rust-side validation applies). */
export const openExternalUrl = (url: string): Promise<void> =>
  invoke<void>("open_external_url", { url });

/** Save LLM configuration */
export const saveLlmConfig = (config: LlmConfig): Promise<LlmConfig> =>
  invoke<LlmConfig>("save_llm_config", { config });

/** Send a chat message to the active LLM provider */
export const llmChat = (
  messages: ChatMessage[],
  maxTokens?: number,
  temperature?: number
): Promise<ChatResponse> =>
  invoke<ChatResponse>("llm_chat_command", {
    messages,
    maxTokens: maxTokens ?? 4096,
    temperature: temperature ?? 0.7,
  });

/** List all available LLM providers. `baseUrl` previews the model list for a
 *  Custom endpoint being edited — its catalog is endpoint-scoped (an
 *  OpenRouter `:free` id is nonsense on NVIDIA NIM), so the dropdown must
 *  follow the Base URL field. Omit it to use the saved endpoint. */
export const listLlmProviders = (baseUrl?: string): Promise<LlmProviderInfo[]> =>
  invoke<LlmProviderInfo[]>("llm_list_providers", { baseUrl: baseUrl ?? null });

/** Test connection to a specific provider. `baseUrl` is the custom endpoint's
 *  Base URL — without it the test would hit the provider default, not the
 *  endpoint the user configured. */
export const testLlmConnection = (
  provider: string,
  apiKey: string,
  model?: string,
  baseUrl?: string
): Promise<ChatResponse> =>
  invoke<ChatResponse>("llm_test_connection", {
    provider,
    apiKey,
    model,
    baseUrl: baseUrl ?? null,
  });

/**
 * Model lists are now driven by the backend (src-tauri/src/llm.rs —
 * `provider_models` / `llm_list_providers`). This export is kept as a
 * fallback for any code that reads it before the backend list is loaded, but
 * the canonical source of truth is the Rust side so new models ship from one
 * place and the app auto-stays in sync.
 */
export const PROVIDER_MODELS: Record<string, string[]> = {
  openai: [],
  anthropic: [],
  gemini: [],
  custom: [],
  local: [],
  groq: [],
  cerebras: [],
  openrouter: [],
  mistral: [],
  deepseek: [],
  xai: [],
  together: [],
  fireworks: [],
  deepinfra: [],
  siliconflow: [],
  novita: [],
  hyperbolic: [],
  moonshot: [],
  zhipu: [],
  minimax: [],
  qwen: [],
  huggingface: [],
  perplexity: [],
  sambanova: [],
};

/** Per-source result of one live catalog refresh (mirrors Rust
 *  `ModelRefreshOutcome`): how many models each source served and added, plus
 *  any source-specific failure. */
export interface ModelRefreshOutcome {
  discovered: Record<string, number>;
  added: Record<string, number>;
  errors: string[];
}

/** What `llm_refresh_model_lists` returns: the fresh slate + what it found. */
export interface LlmModelRefresh {
  providers: LlmProviderInfo[];
  outcome: ModelRefreshOutcome;
}

/** Re-read the model catalogs from every live source (local engine, the
 *  configured Custom endpoint, Gemini) and return the refreshed slate. */
export const refreshLlmModelLists = (): Promise<LlmModelRefresh> =>
  invoke<LlmModelRefresh>("llm_refresh_model_lists");

/** Create a default LLM config */
export function createDefaultLlmConfig(): LlmConfig {
  return {
    activeProvider: "gemini",
    // Auto-switch ON by default: quota hits silently land on the next best
    // free provider instead of failing the chat.
    autoSwitchOnQuotaHit: true,
    // A first install pins Gemini; Smart Auto is an explicit user choice.
    smartAuto: false,
    // Paid models never enter automatic routing until the user approves it.
    paidFallbackApproved: false,
    providers: {
      openai: {
        provider: "openai",
        apiKey: "",
        model: "gpt-5.6-sol",
        enabled: false,
      },
      anthropic: {
        provider: "anthropic",
        apiKey: "",
        model: "claude-opus-5-5",
        enabled: false,
      },
      gemini: {
        provider: "gemini",
        apiKey: "",
        model: "gemini-3.5-flash",
        enabled: false,
      },
      custom: {
        provider: "custom",
        apiKey: "",
        model: "openai/gpt-oss-20b",
        enabled: false,
        baseUrl: "https://integrate.api.nvidia.com/v1",
      },
      // Offline local engine: enabled tracks whether a runtime is set up,
      // but it never needs an API key — that's the point.
      local: {
        provider: "local",
        apiKey: "",
        model: "qwen2.5-coder:7b",
        enabled: false,
        // Bundled llama-server's port (Ollama users override in AI Settings or
        // the backend auto-resolves the live loopback endpoint on chat).
        baseUrl: "http://localhost:8080/v1",
      },
    },
  };
}

/** Ready-to-use presets for OpenAI-compatible custom endpoints. */
export const CUSTOM_PRESETS: { label: string; baseUrl: string; model: string; note: string }[] = [
  { label: "🆓 OpenRouter (free models)", baseUrl: "https://openrouter.ai/api/v1", model: "nvidia/nemotron-3-super-120b-a12b:free", note: "FREE models (:free) — free key from openrouter.ai/keys. Live-verified free list 2026-10-08: Nemotron 3, Gemma 4, Inkling and more." },
  { label: "🆓 Groq (fast free tier)", baseUrl: "https://api.groq.com/openai/v1", model: "openai/gpt-oss-120b", note: "console.groq.com — extremely fast, generous free tier (gpt-oss-120b / llama-3.1-8b-instant)" },
  { label: "Nvidia NIM", baseUrl: "https://integrate.api.nvidia.com/v1", model: "openai/gpt-oss-20b", note: "build.nvidia.com — free API key. gpt-oss-20b verified responsive; some large models queue on the free tier." },
  { label: "Gemini (OpenAI-compatible)", baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai", model: "gemini-3.5-flash", note: "Google AI Studio key se chalta hai, OpenAI format mein" },
  { label: "🆓 LM Studio (local)", baseUrl: "http://localhost:1234/v1", model: "local-model", note: "Local server start karo, model khud load hota hai" },
  { label: "🆓 Ollama (local)", baseUrl: "http://localhost:11434/v1", model: "qwen2.5-coder:7b", note: "ollama serve chalu ho to kaam karta hai, key ki zaroorat nahi" },
  { label: "vLLM / custom server", baseUrl: "http://localhost:8000/v1", model: "my-model", note: "Apna khud ka hosted model" },
  { label: "🆓 llama.cpp (llama-server)", baseUrl: "http://localhost:8080/v1", model: "local-model", note: "llama-server -m <model.gguf> — OpenAI-compatible endpoint, no key" },
  { label: "🆓 LocalAI", baseUrl: "http://localhost:8080/v1", model: "local-model", note: "LocalAI serves an OpenAI-compatible API with no key" },
  { label: "🆓 Jan / Open WebUI", baseUrl: "http://localhost:1337/v1", model: "local-model", note: "Jan's local API server (Open WebUI: use its /api endpoint)" },
  { label: "🆓 KoboldCpp / GPT4All / text-gen-webui", baseUrl: "http://localhost:5001/v1", model: "local-model", note: "Each exposes an OpenAI-compatible server; set the port it prints on start" },
  { label: "LiteLLM gateway", baseUrl: "http://localhost:4000/v1", model: "gpt-4o-mini", note: "Self-hosted LiteLLM proxy — one endpoint for every provider behind it" },
  // Hosted/local routers with a documented OpenAI-compatible API. Their model
  // ids are NOT seeded: nothing is invented here — add the key, then Refresh
  // models and the dropdown fills from the router's own /models list.
  { label: "🆓 OmniRoute (local router)", baseUrl: "http://localhost:20128/v1", model: "", note: "Self-hosted OmniRoute router (omniroute.online). Start it first, then Refresh models to load every model it fronts." },
  { label: "Kilo AI Gateway", baseUrl: "https://ai-gateway.kilo.ai/api/v1", model: "", note: "Kilo's hosted OpenAI-compatible gateway — needs a Kilo account key (kilo.ai/docs/gateway). Model ids come from its /models after the key is saved." },
  { label: "Cline API", baseUrl: "https://api.cline.bot", model: "", note: "Cline's hosted OpenAI-compatible API — needs a Cline API key (docs.cline.bot/api). Model ids come from /models after the key is saved." },
];

/** Get the provider display name */
export function providerDisplayName(id: string): string {
  switch (id) {
    case "openai": return "OpenAI";
    case "anthropic": return "Anthropic (Claude)";
    case "gemini": return "Google Gemini";
    case "custom": return "Custom (OpenAI-compatible)";
    case "local": return "Offline local";
    case "groq": return "Groq";
    case "cerebras": return "Cerebras";
    case "openrouter": return "OpenRouter";
    case "mistral": return "Mistral AI";
    case "deepseek": return "DeepSeek";
    case "xai": return "xAI (Grok)";
    case "together": return "Together AI";
    case "fireworks": return "Fireworks AI";
    case "deepinfra": return "DeepInfra";
    case "siliconflow": return "SiliconFlow";
    case "novita": return "Novita AI";
    case "hyperbolic": return "Hyperbolic";
    case "moonshot": return "Moonshot (Kimi)";
    case "zhipu": return "Zhipu (GLM)";
    case "minimax": return "MiniMax";
    case "qwen": return "Alibaba Qwen (DashScope)";
    case "huggingface": return "Hugging Face";
    case "perplexity": return "Perplexity";
    case "sambanova": return "SambaNova";
    default: return id;
  }
}

/** Get the provider icon/emoji */
export function providerIcon(id: string): string {
  switch (id) {
    case "openai": return "🤖";
    case "anthropic": return "🧠";
    case "gemini": return "✨";
    case "custom": return "🛠️";
    case "local": return "🏠";
    case "groq": return "⚡";
    case "cerebras": return "🧩";
    case "openrouter": return "🔀";
    case "mistral": return "🌬️";
    case "deepseek": return "🐋";
    case "xai": return "✖️";
    case "together": return "🤝";
    case "fireworks": return "🎆";
    case "deepinfra": return "🏗️";
    case "siliconflow": return "🌊";
    case "novita": return "🆕";
    case "hyperbolic": return "📐";
    case "moonshot": return "🌙";
    case "zhipu": return "🀄";
    case "minimax": return "🔺";
    case "qwen": return "🐉";
    case "huggingface": return "🤗";
    case "perplexity": return "🔎";
    case "sambanova": return "🥑";
    default: return "🔮";
  }
}
