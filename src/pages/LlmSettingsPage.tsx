import React, { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import { buildModelCatalog, formatPrice, groupCatalogByProvider } from "../services/modelCatalog";
import { getLlmConfig,
  saveLlmConfig,
  testLlmConnection,
  listLlmProviders,
  createDefaultLlmConfig,
  openExternalUrl,
  API_KEY_URLS,
  providerDisplayName,
  providerIcon,
  PROVIDER_MODELS,
  localAiStatus,
  localAiStart,
  localAiSetup,
  localAiDownloadModel,
  refreshLlmModelLists,
} from "../services/llm";

import type { LocalAiStatus } from "../types/llm";
import type { ModelDownloadProgress } from "../services/llm";
import type { ModelRefreshOutcome } from "../services/llm";
import type { SetupStage } from "../services/llm";
import type { ChatResponse, LlmConfig, LlmProviderInfo, LlmProviderConfig, LlmProviderId } from "../types/llm";
import { CUSTOM_PRESETS } from "../services/llm";
import ModelMarketplace from "../components/ModelMarketplace";

/** Human-readable text from a Tauri invoke rejection (object, array, string). */
function extractInvokeErrorMessage(e: unknown): string {
  if (typeof e === "string" && e.trim()) return e;
  if (e && typeof e === "object") {
    const record = e as Record<string, unknown>;
    for (const key of ["message", "error", "detail"]) {
      const value = record[key];
      if (typeof value === "string" && value.trim()) return value;
    }
    try {
      return JSON.stringify(e);
    } catch {
      return String(e);
    }
  }
  return String(e);
}


/** Live per-provider "Test connection" status shown under each provider card. */
export interface PingStatus {
  state: "testing" | "ok" | "err";
  ok: boolean;
  message: string;
  /** Round-trip time of the last completed ping, in milliseconds. */
  ms: number | null;
  /** Model that answered the ping. */
  model: string;
}

/** Map a completed llm_test_connection response to a ping-row status. */
export function pingStatusFromResponse(
  resp: ChatResponse,
  ms: number,
  model: string,
): PingStatus {
  if (resp.error) return { state: "err", ok: false, message: resp.error, ms, model };
  const reply = resp.content.trim();
  return {
    state: "ok",
    ok: true,
    message: reply ? `replied: ${reply.slice(0, 80)}` : "connected (empty reply)",
    ms,
    model,
  };
}

/** Map a rejected test call to a ping-row status (Tauri rejections are objects). */
export function pingStatusFromError(e: unknown, ms: number, model: string): PingStatus {
  return { state: "err", ok: false, message: extractInvokeErrorMessage(e), ms, model };
}

/** A provider can be pinged with an API key, or with a custom endpoint that needs none. */
export function canPingProvider(pid: LlmProviderId, cfg: LlmProviderConfig | undefined): boolean {
  if (!cfg) return false;
  return Boolean(cfg.apiKey?.trim()) || (pid === "custom" && Boolean(cfg.baseUrl?.trim()));
}

/**
 * Does this Custom endpoint list its own models without an API key?
 * Mirrors the backend discovery rule (autopilot.rs): a key is required unless
 * the endpoint is OpenRouter's public catalog or a loopback server.
 * `null` = the Base URL cannot be read, so nothing can be claimed about it.
 */
function customEndpointListsWithoutKey(baseUrl: string): boolean | null {
  let url: URL;
  try {
    url = new URL((baseUrl || "https://integrate.api.nvidia.com/v1").trim());
  } catch {
    return null;
  }
  const host = url.hostname.toLowerCase();
  const loopback =
    url.protocol === "http:" &&
    (host === "127.0.0.1" || host === "localhost" || host === "::1" || host === "[::1]");
  const openrouter = host === "openrouter.ai" || host.endsWith(".openrouter.ai");
  return loopback || openrouter;
}

/**
 * One line describing a manual catalog refresh: what each live source served,
 * what was new, and which source failed. Pure so it can be tested without the
 * desktop backend.
 */
export function describeModelRefresh(outcome: ModelRefreshOutcome | undefined): string {
  const discovered = Object.entries(outcome?.discovered ?? {}).filter(([, n]) => n > 0);
  const added = Object.entries(outcome?.added ?? {}).filter(([, n]) => n > 0);
  const errors = outcome?.errors ?? [];
  const seen = discovered.map(([source, n]) => `${source} ${n}`).join(", ");
  const failure = errors.length ? errors.join("; ") : "";

  if (added.length) {
    const total = added.reduce((sum, [, n]) => sum + n, 0);
    const fresh = added.map(([source, n]) => `${source} +${n}`).join(", ");
    return (
      `Added ${total} model${total === 1 ? "" : "s"} — ${fresh}` +
      (seen ? ` (served: ${seen})` : "") +
      (failure ? `. ${failure}` : "")
    );
  }
  if (!discovered.length) {
    return failure
      ? `No model source answered — ${failure}`
      : "No model source answered.";
  }
  return (
    `No new models — catalog up to date (served: ${seen})` + (failure ? `. ${failure}` : "")
  );
}

/**
 * Why the Custom provider's dropdown shows only built-in models, or null when
 * there is nothing to explain. The live list is discovered from `<baseUrl>/models`,
 * which the backend skips for a remote endpoint with no key — so the curated
 * slate is all the dropdown can offer until one is added.
 */
export function customModelListHint(baseUrl: string, apiKey: string): string | null {
  if ((apiKey ?? "").trim()) return null;
  // Only a known remote endpoint can be blamed on the missing key.
  if (customEndpointListsWithoutKey(baseUrl) !== false) return null;
  return (
    "Only the built-in model list is shown: this endpoint's own models can't be listed " +
    "without an API key. Add one above and save to load every model it serves."
  );
}

/** Provider ids worth pinging for "Test all": enabled AND reachable-looking. */
export function configuredPingTargets(config: LlmConfig): string[] {
  return (Object.entries(config.providers) as [LlmProviderId, LlmProviderConfig][])
    .filter(([pid, cfg]) => Boolean(cfg?.enabled) && canPingProvider(pid, cfg))
    .map(([pid]) => pid);
}

/** Summary buckets for the Test-all card. `quota` still means the KEY is fine —
 *  only the model's free quota ran out. */
export type PingCategory = "valid" | "quota" | "bad-key" | "bad-url" | "other";

/** Fixed section order for the summary card. */
export const PING_CATEGORY_ORDER: PingCategory[] = [
  "valid",
  "quota",
  "bad-url",
  "bad-key",
  "other",
];

export const PING_CATEGORY_META: Record<
  PingCategory,
  { title: string; icon: string; hint: string }
> = {
  valid: {
    title: "Keys valid",
    icon: "✅",
    hint: "key accepted and the endpoint answered",
  },
  quota: {
    title: "Quota-limited (key accepted)",
    icon: "⏳",
    hint: "the key is fine — this model's free quota is spent; the app auto-picks a free-quota model",
  },
  "bad-url": {
    title: "Wrong base URL / unreachable",
    icon: "🔌",
    hint: "the endpoint path or host:port is wrong — check the Base URL (the preset buttons help)",
  },
  "bad-key": {
    title: "Key rejected",
    icon: "🔑",
    hint: "the provider refused the key — re-copy it from the provider's console",
  },
  other: {
    title: "Other issues",
    icon: "⚠️",
    hint: "",
  },
};

/** Classify one settled ping from its message text (the friendly backend
 *  messages are contract-pinned in llm.rs tests). Quota is checked first on
 *  purpose: its text says "API key accepted" and must never read as a key
 *  problem. Timeouts stay in `other` — a slow endpoint is not a wrong URL. */
export function classifyPing(ping: PingStatus): PingCategory {
  if (ping.state === "ok") return "valid";
  const message = ping.message.toLowerCase();
  if (/quota|resource_exhausted|rate limit|rate limited|\(429/.test(message)) {
    return "quota";
  }
  if (
    /api key rejected|check the key|unauthorized|\b401\b|\b403\b|invalid (api )?key|invalid.{0,20}credentials/.test(
      message,
    )
  ) {
    return "bad-key";
  }
  if (
    /base url|endpoint returned 404|endpoint does not exist|connection refused|actively refused|failed to connect|could not connect|dns|no route to host|unreachable|not reachable/.test(
      message,
    )
  ) {
    return "bad-url";
  }
  return "other";
}

export interface SummaryItem {
  pid: LlmProviderId;
  label: string;
  model: string;
  ms: number | null;
  detail: string;
}

export interface SummaryGroup {
  category: PingCategory;
  items: SummaryItem[];
}

/** Group settled pings into the summary card's fixed category order, omitting
 *  empty categories and skipping in-flight pings. */
export function summarizePings(pings: Record<string, PingStatus>): SummaryGroup[] {
  const buckets = new Map<PingCategory, SummaryItem[]>();
  for (const [pid, ping] of Object.entries(pings)) {
    if (!ping || ping.state === "testing") continue;
    const category = classifyPing(ping);
    const items = buckets.get(category) ?? [];
    items.push({
      pid: pid as LlmProviderId,
      label: providerDisplayName(pid),
      model: ping.model,
      ms: ping.ms,
      detail: ping.message.trim(),
    });
    buckets.set(category, items);
  }
  return PING_CATEGORY_ORDER.filter((category) => buckets.has(category)).map(
    (category) => ({ category, items: buckets.get(category)! }),
  );
}

/** Test-all summary card: the whole provider slate at a glance — which keys
 *  are valid, which are quota-limited, and which endpoints have wrong base
 *  URLs (plus key rejections and anything else, never swallowed). */
export function TestAllSummary({
  pings,
  testing,
}: {
  pings: Record<string, PingStatus>;
  testing: boolean;
}) {
  const groups = summarizePings(pings);
  if (groups.length === 0) return null;
  return (
    <div className="llm-test-summary" role="status" aria-live="polite">
      <div className="llm-test-summary__head">
        <span className="llm-test-summary__title">Test-all summary</span>
        {testing && (
          <span className="llm-test-summary__running">
            Testing… results update live
          </span>
        )}
      </div>
      {groups.map(({ category, items }) => {
        const meta = PING_CATEGORY_META[category];
        return (
          <div
            key={category}
            className={`llm-test-summary__group llm-test-summary__group--${category}`}
          >
            <div className="llm-test-summary__group-title">
              {meta.icon} {meta.title} ({items.length})
            </div>
            {meta.hint && <div className="llm-test-summary__hint">{meta.hint}</div>}
            <ul className="llm-test-summary__list">
              {items.map((item) => (
                <li key={item.pid} className="llm-test-summary__item">
                  <span aria-hidden>{providerIcon(item.pid)}</span>
                  <span className="llm-test-summary__name">{item.label}</span>
                  <span className="llm-test-summary__model">{item.model}</span>
                  {item.ms != null && (
                    <span className="llm-test-summary__ms">{item.ms} ms</span>
                  )}
                  <span className="llm-test-summary__detail">{item.detail}</span>
                </li>
              ))}
            </ul>
          </div>
        );
      })}
    </div>
  );
}

/** One provider's live ping row: colored status dot + result text. */
export function ProviderPingRow({ ping }: { ping: PingStatus | undefined }) {
  const state = ping?.state ?? "idle";
  return (
    <div className={`llm-ping-row llm-ping-row--${state}`} role="status" aria-live="polite">
      <span
        className={`llm-ping-row__dot${state === "testing" ? " llm-ping-row__dot--pulse" : ""}`}
        aria-hidden
      />
      <span className="llm-ping-row__label">Test connection:</span>
      <span className="llm-ping-row__text">
        {state === "idle" && "not tested yet — click Test connection to ping this provider"}
        {state === "testing" && "pinging…"}
        {state === "ok" && `OK — ${ping!.model}${ping!.ms != null ? ` · ${ping!.ms} ms` : ""} · ${ping!.message}`}
        {state === "err" && `FAIL — ${ping!.message}${ping!.ms != null ? ` · ${ping!.ms} ms` : ""}`}
      </span>
    </div>
  );
}

export default function LlmSettingsPage() {
  const [config, setConfig] = useState<LlmConfig>(createDefaultLlmConfig());
  const [providers, setProviders] = useState<LlmProviderInfo[]>([]);
  const [saving, setSaving] = useState(false);
  const [saveStatus, setSaveStatus] = useState<{ ok: boolean; message: string } | null>(null);
  const [pings, setPings] = useState<Record<string, PingStatus>>({});
  const [loading, setLoading] = useState(true);
  const [localInfo, setLocalInfo] = useState<LocalAiStatus | null>(null);
  const [localBusy, setLocalBusy] = useState(false);
  const [dlProgress, setDlProgress] = useState<ModelDownloadProgress | null>(null);
  const [dlBusy, setDlBusy] = useState(false);
  const [refreshingModels, setRefreshingModels] = useState(false);
  const [refreshNote, setRefreshNote] = useState<string | null>(null);
  // Bumped after a catalog refresh so the ecosystem panel re-reads the registry
  // (it reads the same on-disk catalog the dropdown just reloaded).
  const [catalogVersion, setCatalogVersion] = useState(0);

  const load = useCallback(async () => {
    if (!(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) {
      setSaveStatus({ ok: false, message: "Browser design preview: provider settings, downloads and engine controls require Nexora desktop." });
      setLoading(false);
      return;
    }
    try {
      const [cfg, provs] = await Promise.all([
        getLlmConfig(),
        listLlmProviders(),
      ]);
      setConfig(cfg);
      setProviders(provs);
    } catch (e) {
      console.error("Failed to load LLM config:", e);
      setConfig(createDefaultLlmConfig());
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  // The Custom provider's model list is endpoint-scoped (an OpenRouter `:free`
  // id is nonsense on NVIDIA NIM), so the Model dropdown must follow the Base
  // URL field as it is edited — previewed live, before the settings are saved.
  const customBaseUrl = config.providers.custom?.baseUrl ?? "";
  useEffect(() => {
    if (loading) return; // initial list comes from load()
    let cancelled = false;
    listLlmProviders(customBaseUrl)
      .then((provs) => {
        if (!cancelled) setProviders(provs);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [customBaseUrl, loading]);

  // Read-write mirror for event callbacks that must persist the latest config
  // without re-binding listeners on every keystroke.
  const configRef = useRef(config);
  useEffect(() => { configRef.current = config; }, [config]);

  // Offline local runtime probe — needs the desktop backend, so swallow it in
  // plain-browser dev.
  const refreshLocal = useCallback(async () => {
    try {
      setLocalInfo(await localAiStatus());
    } catch {
      /* backend unavailable (browser dev) */
    }
  }, []);
  useEffect(() => { void refreshLocal(); }, [refreshLocal]);

  // Live download progress from the Rust side (emitted every ~500ms).
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listen<ModelDownloadProgress>("llama-model-download", (event) => {
      setDlProgress(event.payload);
      if (event.payload.done) {
        setDlProgress(null);
        void refreshLocal();
      }
    }).then((fn) => { unlisten = fn; }).catch(() => undefined);
    return () => { unlisten?.(); };
  }, [refreshLocal]);

  // Guided-setup narration: one 🚀 button walks probe → model → engine → ready.
  const [setupStage, setSetupStage] = useState<SetupStage | null>(null);
  const [setupBusy, setSetupBusy] = useState(false);
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    void listen<SetupStage>("local-ai-setup", (event) => {
      setSetupStage(event.payload);
      if (event.payload.stage === "ready" && event.payload.status === "done") {
        void refreshLocal().then(() => {
          // Engine is live — switch the active provider to local and persist,
          // so the guided flow ends with the offline model already answering.
          void saveLlmConfig({
            ...configRef.current,
            activeProvider: "local",
            providers: {
              ...configRef.current.providers,
              local: {
                provider: "local",
                apiKey: "",
                model: "qwen2.5-coder:7b",
                enabled: true,
                baseUrl: "http://localhost:8080/v1",
              },
            },
          }).then((saved) => setConfig(saved)).catch(() => undefined);
        });
      }
    }).then((fn) => { unlisten = fn; }).catch(() => undefined);
    return () => { unlisten?.(); };
  }, [refreshLocal]);

  /** The model setup must install: the Local provider's configured model
   *  (falls back to the active provider's). Setup used to ignore it and only
   *  install the default — the "setup succeeds but chat 404s" loop. */
  const configuredLocalModel =
    config.providers.local?.model || config.providers[config.activeProvider]?.model;

  const handleGuidedSetup = async () => {
    setSetupBusy(true);
    setSetupStage({ stage: "probe", status: "running", detail: "Starting guided setup…" });
    try {
      await localAiSetup(configuredLocalModel);
      await refreshLocal();
    } catch (e) {
      setSetupStage((prev) => prev && prev.status === "error" ? prev : {
        stage: "ready",
        status: "error",
        detail: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setSetupBusy(false);
    }
  };

  const handleModelDownload = async () => {
    setDlBusy(true);
    try {
      await localAiDownloadModel();
      await refreshLocal();
    } catch (e) {
      setLocalInfo((prev) => prev ? {
        ...prev,
        hint: e instanceof Error ? e.message : String(e),
      } : null);
    } finally {
      setDlBusy(false);
    }
  };

  const handleLocalStart = async () => {
    setLocalBusy(true);
    try {
      await localAiStart(configuredLocalModel);
      await refreshLocal();
    } catch (e) {
      setLocalInfo((prev) => prev ?? {
        reachable: false,
        endpoint: null,
        runtimeFound: "none",
        engineBundled: false,
        modelReady: false,
        modelDownloading: false,
        installedModels: [],
        hint: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setLocalBusy(false);
    }
  };

  const handleProviderChange = (
    providerId: string,
    field: keyof LlmProviderConfig,
    value: string | boolean
  ) => {
    const pid = providerId as LlmProviderId;
    setConfig((prev) => ({
      ...prev,
      providers: {
        ...prev.providers,
        [pid]: {
          ...prev.providers[pid],
          [field]: value,
          // Enable provider automatically when API key is entered
          ...(field === "apiKey" && value
            ? { enabled: true }
            : {}),
        },
      },
    }));
  };

  const handleSetActive = (providerId: string) => {
    const pid = providerId as LlmProviderId;
    // Persist immediately — the guided offline flow sets the provider here and
    // the user should not need a second click on Save for it to stick (and the
    // dashboard chat reads the saved config, not this page's state).
    setConfig((prev) => ({
      ...prev,
      activeProvider: pid,
    }));
    void saveLlmConfig({ ...config, activeProvider: pid })
      .then((saved) => setConfig(saved))
      .catch((e) => console.error("Failed to save active provider:", e));
  };

  const handleSave = async () => {
    setSaving(true);
    setSaveStatus(null);
    try {
      const saved = await saveLlmConfig(config);
      setConfig(saved);
      setSaveStatus({ ok: true, message: "Settings saved ✓ — you can go back to the Dashboard now." });
    } catch (e) {
      console.error("Failed to save LLM config:", e);
      setSaveStatus({
        ok: false,
        message: `Save failed: ${e instanceof Error ? e.message : String(e)}`,
      });
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async (providerId: string) => {
    const pid = providerId as LlmProviderId;
    const prov = config.providers[pid];
    if (!canPingProvider(pid, prov)) return;

    // `canPingProvider` only passes for a configured entry.
    if (!prov) return;

    setPings((prev) => ({
      ...prev,
      [pid]: { state: "testing", ok: false, message: "Pinging…", ms: null, model: prov.model },
    }));
    const startedAt = Date.now();
    try {
      const resp = await testLlmConnection(pid, prov.apiKey, prov.model, prov.baseUrl);
      setPings((prev) => ({
        ...prev,
        [pid]: pingStatusFromResponse(resp, Date.now() - startedAt, prov.model),
      }));
    } catch (e) {
      // Tauri rejects invoke args BEFORE the command runs when a required
      // arg fails validation — the rejection is the raw error object/Array,
      // e.g. "invalid args `provider` for command `llm_test_connection": invalid
      // variant ...". String() on it yields "[object Object]".
      setPings((prev) => ({
        ...prev,
        [pid]: pingStatusFromError(e, Date.now() - startedAt, prov.model),
      }));
    }
  };

  /** Ping every configured provider at once; each card keeps its own row. */
  const pingTargets = configuredPingTargets(config);
  const anyPingTesting = Object.values(pings).some((p) => p.state === "testing");
  const handleTestAll = () => {
    for (const pid of pingTargets) void handleTest(pid);
  };

  /** Re-read every live model source (the saved Custom endpoint, Gemini, the
   *  local engine) and say what each one served — so a curated-only dropdown
   *  can be explained and fixed without saving and reopening the page. */
  const handleRefreshModels = async () => {
    if (refreshingModels) return;
    setRefreshingModels(true);
    setRefreshNote(null);
    try {
      const report = await refreshLlmModelLists();
      setProviders(report.providers);
      setRefreshNote(describeModelRefresh(report.outcome));
      setCatalogVersion((version) => version + 1);
    } catch (e) {
      setRefreshNote(`Could not refresh the model list: ${extractInvokeErrorMessage(e)}`);
    } finally {
      setRefreshingModels(false);
    }
  };

  // The same global catalog the Dashboard composer picker renders — one
  // classification of what is free, one price table, no second list to drift.
  const catalog = useMemo(
    () => buildModelCatalog({ providers, config, installedLocalModels: localInfo?.installedModels ?? [] }),
    [providers, config, localInfo],
  );
  const catalogGroups = useMemo(() => groupCatalogByProvider(catalog), [catalog]);

  if (loading) {
    return (
      <section className="llm-settings-page">
        <div className="loading-placeholder">Loading AI settings…</div>
      </section>
    );
  }

  return (
    <section className="llm-settings-page">
      <header className="llm-settings-header">
        <div className="llm-settings-header__row">
          <h2>AI Settings</h2>
          <button
            type="button"
            className="btn btn--sm btn--secondary"
            onClick={handleTestAll}
            disabled={pingTargets.length === 0 || anyPingTesting}
            title="Ping every configured provider at once"
          >
            {anyPingTesting ? "Pinging…" : `Test all (${pingTargets.length})`}
          </button>
          <button
            type="button"
            className="btn btn--sm btn--secondary"
            onClick={() => void handleRefreshModels()}
            disabled={refreshingModels}
            title="Re-read the saved Custom endpoint, Gemini and the local engine, and list what each served"
          >
            {refreshingModels ? "Refreshing…" : "🔄 Refresh models"}
          </button>
        </div>
        <p>
          Configure AI providers for game development assistance. Add your API
          keys and select the active provider.
        </p>
        {refreshNote && (
          <p className="llm-refresh-note" role="status">
            {refreshNote}
          </p>
        )}
      </header>

      {/* Test-all summary: the whole slate at a glance — valid keys,
          quota-limited keys, wrong base URLs. */}
      <TestAllSummary pings={pings} testing={anyPingTesting} />

      {/* Active Provider Summary */}
      <div className="llm-settings-active">
        <div>
          <div className="llm-settings-active__label">ACTIVE PROVIDER</div>
          <div className="llm-settings-active__value">
            <span aria-hidden>{providerIcon(config.activeProvider)}</span>
            {providerDisplayName(config.activeProvider)}
            <span className="llm-settings-active__model">
              {config.providers[config.activeProvider]?.model || "no model set"}
            </span>
          </div>
        </div>
      </div>

      {/* Global free/paid catalog: every connected provider in one place, the
          same object the Dashboard's composer selector lists. */}
      <div className="llm-catalog" aria-label="Free and paid models across providers">
        <div className="llm-catalog__head">
          <div className="llm-settings-active__label">FREE MODELS — ALL CONNECTED PROVIDERS</div>
          <div className="llm-catalog__sub">
            {catalog.free.length} free · {catalog.paid.length} paid — the exact catalog the Dashboard
            model selector shows
          </div>
        </div>
        <div className="llm-catalog__groups">
          {catalogGroups.length === 0 ? (
            <div className="llm-catalog__empty">No provider models loaded yet — add a key or refresh models.</div>
          ) : (
            catalogGroups.map((group) => (
              <div key={group.providerId} className="llm-catalog__group">
                <div className="llm-catalog__group-name">
                  {group.providerName}
                  <span className="llm-catalog__group-counts">
                    {group.free.length} free · {group.paid.length} paid
                  </span>
                </div>
                {group.free.length === 0 ? (
                  <div className="llm-catalog__empty">no free models</div>
                ) : (
                  <ul className="llm-catalog__list">
                    {group.free.slice(0, 6).map((entry) => (
                      <li key={entry.id}>
                        <span className="llm-catalog__model">{entry.model}</span>
                        <span className={`llm-catalog__tag llm-catalog__tag--${entry.freeKind}`}>
                          {entry.freeKind === "permanent" ? "free · always" : "free tier"}
                        </span>
                      </li>
                    ))}
                    {group.free.length > 6 && (
                      <li className="llm-catalog__more">+{group.free.length - 6} more free models</li>
                    )}
                  </ul>
                )}
                {group.paid.length > 0 && (
                  <div className="llm-catalog__paid">
                    {group.paid.length} paid — cheapest {formatPrice(group.paid[0])}
                  </div>
                )}
              </div>
            ))
          )}
        </div>
      </div>

      {/* Universal AI ecosystem: every model family and platform the registry
          knows, with honest integration/verification classes. Media models are
          cataloged only — they are never presented as routable. */}
      <ModelMarketplace version={catalogVersion} />

      {/* Offline local AI — no key, no internet */}
      <div className="llm-provider-card llm-provider-card--local" style={{ marginBottom: 15 }}>
        <div className="llm-provider-card__head">
          <span className="llm-provider-card__icon" aria-hidden>🏠</span>
          <span className="llm-provider-card__name">Offline local model (self-coding without any API key)</span>
          <span
            className={`llm-provider-card__badge ${localInfo?.reachable ? "llm-provider-card__badge--active" : ""}`}
          >
            {localInfo?.reachable ? "RUNNING" : "OFF"}
          </span>
        </div>
        <div className="llm-provider-card__body">
          <p style={{ margin: "6px 0 10px", fontSize: 14 }}>
            A bundled offline engine (llama.cpp) runs a Qwen2.5-Coder coding model
            entirely on this PC — no API key, no Ollama install, no internet after
            the one-time model download. Falls back to Ollama automatically if found.
          </p>
          {localInfo && (
            <div className="llm-test-result llm-test-result--ok" style={{ marginBottom: 10 }}>
              {localInfo.reachable
                ? `✅ Runtime reachable at ${localInfo.endpoint}${localInfo.installedModels.length ? ` — models: ${localInfo.installedModels.slice(0, 5).join(", ")}${localInfo.installedModels.length > 5 ? "…" : ""}` : ""}`
                : `${localInfo.hint}${localInfo.modelReady ? " · model ready ✅" : ""} · engine ${localInfo.engineBundled ? "bundled ✅" : "system fallback"}`}
            </div>
          )}
          {dlProgress && (
            <div className="llm-test-result" style={{ marginBottom: 10 }} role="progressbar" aria-valuenow={Math.round(dlProgress.percent)} aria-valuemin={0} aria-valuemax={100}>
              {dlProgress.verifying
                ? "Verifying SHA-256 checksum…"
                : `Downloading Qwen2.5-Coder 7B — ${dlProgress.percent.toFixed(1)}% (${(dlProgress.received / 1e9).toFixed(2)} / ${(dlProgress.total / 1e9).toFixed(2)} GB)`}
              {dlProgress.status ? ` — ${dlProgress.status}` : ""}
              <div style={{ height: 6, background: "rgba(255,255,255,0.15)", borderRadius: 4, marginTop: 6 }}>
                <div style={{ height: "100%", width: `${Math.min(100, dlProgress.percent)}%`, background: "#3ddc97", borderRadius: 4, transition: "width 0.3s" }} />
              </div>
            </div>
          )}
          {setupStage && (
            <div
              className={`llm-test-result ${setupStage.status === "error" ? "llm-test-result--err" : "llm-test-result--ok"}`}
              style={{ marginBottom: 10 }}
              role="status"
              aria-live="polite"
            >
              {setupStage.status === "error" ? "❌ " : setupStage.status === "done" ? "✅ " : "⏳ "}
              [{setupStage.stage}] {setupStage.detail}
            </div>
          )}
          <div className="llm-provider-actions" style={{ flexWrap: "wrap", gap: 6 }}>
            {!localInfo?.reachable && (
              <button type="button" className="btn btn--sm" onClick={() => void handleGuidedSetup()} disabled={setupBusy || dlBusy}>
                {setupBusy ? "Setting up offline AI — see progress below…" : "🚀 Set up offline AI (guided, one click)"}
              </button>
            )}
            {!localInfo?.reachable && !localInfo?.modelReady && !dlBusy && !setupBusy && (
              <button type="button" className="btn btn--sm btn--secondary" onClick={() => void handleModelDownload()}>
                ⬇ Download model only (~4.7 GB)
              </button>
            )}
            {dlBusy && <button type="button" className="btn btn--sm" disabled>Downloading… keep this window open</button>}
            {!localInfo?.reachable && localInfo?.modelReady !== false && !setupBusy && (
              <button type="button" className="btn btn--sm btn--secondary" onClick={() => void handleLocalStart()} disabled={localBusy || !!dlProgress}>
                {localBusy ? "Starting offline engine…" : "▶ Start engine only"}
              </button>
            )}
            {localInfo?.reachable && (
              <button type="button" className="btn btn--sm btn--secondary" onClick={() => handleSetActive("local")}>
                Set Active
              </button>
            )}
            <button
              type="button"
              className="btn btn--sm btn--secondary"
              onClick={() => { void openExternalUrl(API_KEY_URLS.local).catch(() => undefined); }}
            >
              📥 Install Ollama instead (optional)
            </button>
          </div>
        </div>
      </div>

      {/* Provider Cards */}
      <div className="llm-provider-grid">
        {providers.map((prov) => {
          const pid = prov.id as LlmProviderId;
          const pcfg = config.providers[pid] || {
            provider: pid,
            apiKey: "",
            model: prov.models[0] || "",
            enabled: false,
          };
          const isActive = config.activeProvider === pid;
          // Backend list is the source of truth; the frontend fallback is empty by
          // design so the app always shows what the Rust side currently ships.
          const models = [...(prov.models.length ? prov.models : PROVIDER_MODELS[prov.id] ?? [])];
          // A saved model from an older config may not be in the current backend
          // list — inject it so the select shows the persisted value correctly.
          if (pcfg.model && !models.includes(pcfg.model)) models.push(pcfg.model);
          const ping = pings[prov.id];
          // Custom only: say why the dropdown is curated instead of live.
          const customHint =
            prov.id === "custom"
              ? customModelListHint(pcfg.baseUrl ?? "", pcfg.apiKey)
              : null;

          return (
            <div
              key={prov.id}
              className={`llm-provider-card ${isActive ? "llm-provider-card--active" : ""}`}
            >
              <div className="llm-provider-card__head">
                <span className="llm-provider-card__icon" aria-hidden>{prov.icon}</span>
                <span className="llm-provider-card__name">{prov.name}</span>
                <span className={`llm-provider-card__badge ${isActive ? "llm-provider-card__badge--active" : ""}`}>
                  {isActive ? "ACTIVE" : pcfg.enabled ? "ENABLED" : "OFF"}
                </span>
              </div>

              <div className="llm-provider-card__body">
                {prov.id === "custom" && (
                  <>
                    <div className="llm-provider-field">
                      <label htmlFor="llm-custom-baseurl">Base URL (OpenAI-compatible)</label>
                      <input
                        id="llm-custom-baseurl"
                        type="text"
                        value={pcfg.baseUrl || ""}
                        onChange={(e) =>
                          handleProviderChange(prov.id, "baseUrl", e.target.value)
                        }
                        placeholder="https://integrate.api.nvidia.com/v1"
                      />
                    </div>
                    <div className="llm-provider-actions" style={{ flexWrap: "wrap", gap: 6 }}>
                      {CUSTOM_PRESETS.map((preset) => (
                        <button
                          key={preset.label}
                          type="button"
                          className="btn btn--sm btn--secondary"
                          title={preset.note}
                          onClick={() => {
                            handleProviderChange(prov.id, "baseUrl", preset.baseUrl);
                            handleProviderChange(prov.id, "model", preset.model);
                          }}
                        >
                          {preset.label}
                        </button>
                      ))}
                    </div>
                  </>
                )}
                <div className="llm-provider-field">
                  <label htmlFor={`llm-key-${prov.id}`}>API Key</label>
                  <input
                    id={`llm-key-${prov.id}`}
                    type="password"
                    value={pcfg.apiKey}
                    onChange={(e) =>
                      handleProviderChange(prov.id, "apiKey", e.target.value)
                    }
                    placeholder={`Enter ${prov.name} API key…`}
                  />
                </div>
                <div className="llm-provider-actions">
                  <button
                    type="button"
                    className="btn btn--sm btn--secondary"
                    onClick={() => handleTest(prov.id)}
                    disabled={!canPingProvider(prov.id, pcfg) || ping?.state === "testing"}
                  >
                    {ping?.state === "testing" ? "Pinging…" : "Test connection"}
                  </button>
                  {!isActive && pcfg.apiKey && (
                    <button
                      type="button"
                      className="btn btn--sm btn--secondary"
                      onClick={() => handleSetActive(prov.id)}
                    >
                      Set Active
                    </button>
                  )}
                </div>
                <ProviderPingRow ping={ping} />
                <div className="llm-provider-field">
                  <label htmlFor={`llm-model-${prov.id}`}>Model</label>
                  <select
                    id={`llm-model-${prov.id}`}
                    value={pcfg.model}
                    onChange={(e) =>
                      handleProviderChange(prov.id, "model", e.target.value)
                    }
                  >
                    {models.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                  {customHint && (
                    <p className="llm-provider-hint" role="note">
                      💡 {customHint}
                    </p>
                  )}
                </div>
              </div>

              <div className="ai-chat__context-note" style={{ marginTop: 10 }}>
                {prov.id === "openai" && "Requires an OpenAI API key. GPT-5.6 Terra recommended (balanced)."}
                {prov.id === "anthropic" && "Requires an Anthropic API key. Claude Opus 5.5 recommended."}
                {prov.id === "gemini" && "Requires a free Google AI API key. Click the button below, create a key, then paste it into the API Key field above and Save."}
                {prov.id === "custom" && "Plug in any OpenAI-compatible endpoint: Nvidia NIM, Gemini OpenAI-mode, LM Studio, Ollama, vLLM or your own server. Click a preset and the Base URL + model are set automatically."}
              </div>

              {/* One key link per provider, straight to that vendor's console —
                  the same small button the original provider cards used. */}
              {API_KEY_URLS[prov.id as keyof typeof API_KEY_URLS] && (
                <div style={{ marginTop: 8, display: "flex", gap: 8, flexWrap: "wrap" }}>
                  <button
                    type="button"
                    className="btn btn--sm"
                    onClick={() => {
                      const url = API_KEY_URLS[prov.id as keyof typeof API_KEY_URLS];
                      if (url) void openExternalUrl(url).catch(() => undefined);
                    }}
                  >
                    {prov.id === "gemini"
                      ? "🔑 Get free Gemini key ↗"
                      : prov.id === "custom"
                        ? "🔑 Get Nvidia NIM key ↗"
                        : prov.id === "local"
                          ? "📥 Install a local runtime ↗"
                          : `🔑 Get ${prov.name} key ↗`}
                  </button>
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* Auto-switch toggle */}
      <div className="llm-settings-active" style={{ marginTop: 15 }}>
        <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
          <input
            id="llm-auto-switch"
            type="checkbox"
            checked={config.autoSwitchOnQuotaHit ?? true}
            onChange={(e) =>
              setConfig((prev) => ({ ...prev, autoSwitchOnQuotaHit: e.target.checked }))
            }
          />
          <label htmlFor="llm-auto-switch" style={{ cursor: "pointer" }}>
            <strong>Auto-switch on quota hit</strong>
            <span className="muted" style={{ display: "block", fontSize: 13 }}>
              When the active model's limit trips (429) or it hangs, automatically retry on
              the next best configured provider — free tiers first. Turn off to always use
              only the active provider.
            </span>
          </label>
        </div>
      </div>

      {/* Paid consent for automatic routing */}
      <div className="llm-settings-active" style={{ marginTop: 15 }}>
        <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
          <input
            id="llm-paid-fallback"
            type="checkbox"
            checked={config.paidFallbackApproved ?? false}
            onChange={(e) =>
              setConfig((prev) => ({ ...prev, paidFallbackApproved: e.target.checked }))
            }
          />
          <label htmlFor="llm-paid-fallback" style={{ cursor: "pointer" }}>
            <strong>Allow paid models in automatic routing</strong>
            <span className="muted" style={{ display: "block", fontSize: 13 }}>
              Off by default: automatic routing only uses free models, and a paid model is
              used only when you pin it yourself in the model selector. Turn this on to let
              Smart Auto fall back to a paid model when no free model can answer — that call
              is billed to your provider account.
            </span>
          </label>
        </div>
      </div>

      {/* Save Button */}
      <div style={{ display: "flex", justifyContent: "flex-end", alignItems: "center", gap: 12, marginTop: 15 }}>
        {saveStatus && (
          <span
            style={{ color: saveStatus.ok ? "#3ddc97" : "#ff6b6b", fontSize: 14 }}
            role="status"
          >
            {saveStatus.message}
          </span>
        )}
        <button
          type="button"
          onClick={handleSave}
          disabled={saving}
          className="btn btn--primary"
        >
          {saving ? "Saving…" : "Save Settings"}
        </button>
      </div>
    </section>
  );
}
