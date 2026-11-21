import { useEffect, useState, useCallback } from "react";
import { SmartRoutingPanel } from "../components/SmartRoutingPanel";
import { listen } from "@tauri-apps/api/event";
import {
  discoveryStateLabel,
  discoveryTone,
  evidenceLabel as modelEvidenceLabel,
  evidenceTone,
  installedLabel,
  loadModelRegistry,
  modelKindLabel,
  presentModelRegistryError,
  providerModelSummary,
  resourceSummary,
  supportedClaims,
} from "../services/modelRegistry";
import type { ModelRegistryView } from "../services/modelRegistry";
import {
  admissionLabel,
  admissionTone,
  blockerText,
  cancelReview,
  commitLine,
  confidenceLabel,
  cpuLine,
  enqueueReview,
  estimateLines,
  evaluateAdmission,
  formatMib,
  formatPercent,
  gpuLine,
  JOB_TASKS,
  loadResourcePressure,
  loadReviewQueue,
  memoryLine,
  presentPressureError,
  pressureLabel,
  pressureTone,
  primaryGpu,
  queueLabel,
  queueTone,
  refreshResourcePressure,
  snapshotAgeLabel,
  taskLabel,
} from "../services/resourcePressure";
import type {
  Admission,
  JobTask,
  QueueEntryView,
  ResourceSnapshot,
} from "../services/resourcePressure";
import { getReaStatus } from "../services/reaIntegration";
import type { ReaStatus } from "../services/reaIntegration";
import {
  eligibilityLabel,
  eligibilityTone,
  evidenceLabel,
  healthLabel,
  loadCapabilityEligibility,
  loadCapabilityRegistry,
  presentCapabilityError,
  registryCapabilities,
  requirementSummary,
  statusLabel,
  statusTone,
  supportedCount,
} from "../services/capabilityRegistry";
import type {
  CapabilityEligibility,
  CapabilityRegistry,
} from "../services/capabilityRegistry";
import {
  formatCapability,
  formatMemory,
  formatUnknownHardwareValue,
  getEngineHealth,
  getHardwareSnapshot,
  getRuntime,
  getA1111Config,
  saveA1111Config,
  getHunyuanConfig,
  saveHunyuanConfig,
  initializeRuntimes,
  listProviders,
  listRuntimes,
  presentHealth,
  availabilityEvidence,
  availabilityLabel,
  refreshHardwareSnapshot,
  refreshProviderHealth,
  startRuntime,
  RuntimeState,
} from "../services/providers";
import type {
  Capability,
  EngineHealthReport,
  EngineHealthSummary,
  EngineLifecycleState,
  EngineStatusView,
  HardwareSnapshot,
  ProviderView,
  RuntimeStatus as RuntimeStatusType,
  A1111Config,
  HunyuanConfig,
} from "../types/core";

const presentError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "The operation could not be completed.";
};

const formatCheckedAt = (value: string): string => {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? "Unknown" : date.toLocaleTimeString();
};

type EngineTone = "good" | "warning" | "bad" | "muted" | "info";

const enginePresentation: Record<
  EngineLifecycleState,
  { label: string; tone: EngineTone }
> = {
  ready: { label: "Ready", tone: "good" },
  busy: { label: "Busy", tone: "good" },
  idle: { label: "Idle — on demand", tone: "muted" },
  starting: { label: "Starting…", tone: "info" },
  degraded: { label: "Degraded", tone: "warning" },
  failed: { label: "Failed", tone: "bad" },
  offline: { label: "Unavailable", tone: "muted" },
};

const toneClass: Record<EngineTone, string> = {
  good: "badge--success",
  warning: "badge--warning",
  bad: "badge--error",
  info: "badge--info",
  muted: "badge--neutral",
};

function engineBadgeClass(state: EngineLifecycleState): string {
  return toneClass[enginePresentation[state].tone];
}

/**
 * Badge text. A task-launched executable is "Available", never an idle
 * resident service, and an engine that is not running does not show a probe
 * failure it is expected to produce.
 */
function engineBadgeLabel(engine: EngineStatusView): string {
  if (engine.onDemandExecutable && engine.state === "idle") return "Available";
  return enginePresentation[engine.state].label;
}

/** Only a real fault gets a red error block; idle is a normal resting state. */
function showsEngineError(engine: EngineStatusView): boolean {
  return (
    Boolean(engine.error) &&
    (engine.state === "failed" ||
      engine.state === "degraded" ||
      engine.state === "offline")
  );
}

/** Card accent: only a genuine failure or degradation is "attention". */
function engineCardClass(state: EngineLifecycleState): string {
  switch (state) {
    case "ready":
    case "busy":
      return "engine-card--ready";
    case "failed":
      return "engine-card--failed";
    case "degraded":
    case "starting":
      return "engine-card--attention";
    default:
      return "engine-card--idle";
  }
}

function engineIcon(runtimeId: string): string {
  switch (runtimeId) {
    case "automatic1111": return "🎨";
    case "hunyuan3d": return "🧊";
    case "comfyui": return "🎞️";
    case "blender": return "🔧";
    default: return "⚙️";
  }
}

function engineRole(runtimeId: string): string {
  switch (runtimeId) {
    case "automatic1111": return "Image Generation";
    case "hunyuan3d": return "3D Generation";
    case "comfyui": return "Video Generation";
    case "blender": return "Mesh Processing";
    default: return "Local Engine";
  }
}

const verdictLabel: Record<EngineHealthSummary["verdict"], string> = {
  healthy: "All engines available",
  starting: "Starting up",
  attention: "Needs attention",
  none: "No engines configured",
};

const verdictTone: Record<EngineHealthSummary["verdict"], EngineTone> = {
  healthy: "good",
  starting: "info",
  attention: "warning",
  none: "muted",
};
export function ProvidersPage() {
  const [hardware, setHardware] = useState<HardwareSnapshot | null>(null);
  const [providers, setProviders] = useState<ProviderView[]>([]);
  const [runtimes, setRuntimes] = useState<RuntimeState[]>([]);
  const [engineReport, setEngineReport] = useState<EngineHealthReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [initializing, setInitializing] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [showDetails, setShowDetails] = useState<string | null>(null);
  const [a1111Config, setA1111Config] = useState<A1111Config | null>(null);
  const [hunyuanConfig, setHunyuanConfig] = useState<HunyuanConfig | null>(null);
  const [savingConfig, setSavingConfig] = useState<string | null>(null);
  const [configMessage, setConfigMessage] = useState("");
  const [rea, setRea] = useState<ReaStatus | null>(null);
  // Phase 2A.9: the backend owns every capability claim and its evidence.
  const [capabilityRegistry, setCapabilityRegistry] = useState<CapabilityRegistry | null>(null);
  const [capabilityError, setCapabilityError] = useState("");
  const [taskCapability, setTaskCapability] = useState<Capability | "">("");
  const [taskEligibility, setTaskEligibility] = useState<CapabilityEligibility[]>([]);
  // Phase 2A.10: the backend owns the model inventory and every claim about it.
  const [modelRegistry, setModelRegistry] = useState<ModelRegistryView | null>(null);
  const [modelRegistryError, setModelRegistryError] = useState("");
  const [scanningModels, setScanningModels] = useState(false);
  // Phase 2A.11: measured pressure + advisory admission (never executes).
  const [resourceSnapshot, setResourceSnapshot] = useState<ResourceSnapshot | null>(null);
  const [pressureError, setPressureError] = useState("");
  const [refreshingPressure, setRefreshingPressure] = useState(false);
  const [reviewTask, setReviewTask] = useState<JobTask>("text_to_image");
  const [reviewProvider, setReviewProvider] = useState("");
  const [admission, setAdmission] = useState<Admission | null>(null);
  const [admissionError, setAdmissionError] = useState("");
  const [checkingAdmission, setCheckingAdmission] = useState(false);
  const [reviewQueue, setReviewQueue] = useState<QueueEntryView[]>([]);

  useEffect(() => {
    // REA is an optional agent tool — a missing CLI is a normal state shown
    // with its install hint, never an error banner.
    let mounted = true;
    getReaStatus()
      .then((status) => {
        if (mounted) setRea(status);
      })
      .catch(() => undefined);
    return () => {
      mounted = false;
    };
  }, []);

  const loadRuntimes = useCallback(async () => {
    try {
      const nextRuntimes = await listRuntimes();
      setRuntimes(nextRuntimes);
    } catch {
      // Ignore errors during auto-refresh
    }
  }, []);

  useEffect(() => {
    let mounted = true;
    Promise.all([
      getHardwareSnapshot(),
      listProviders(),
      listRuntimes(),
      getEngineHealth(),
      getA1111Config(),
      getHunyuanConfig(),
    ])
      .then(([nextHardware, nextProviders, nextRuntimes, nextEngineReport, nextA1111Config, nextHunyuanConfig]) => {
        if (!mounted) return;
        setHardware(nextHardware);
        setProviders(nextProviders);
        setRuntimes(nextRuntimes);
        setEngineReport(nextEngineReport);
        setA1111Config(nextA1111Config);
        setHunyuanConfig(nextHunyuanConfig);
      })
      .catch((nextError: unknown) => {
        if (mounted) setError(presentError(nextError));
      })
      .finally(() => {
        if (mounted) setLoading(false);
      });

    const unlisten = listen<{ runtimeId: string; status: RuntimeStatusType }>(
      "runtime://status-changed",
      ({ payload }) => {
        setRuntimes((prev) =>
          prev.map((rt) =>
            rt.config.runtimeId === payload.runtimeId
              ? { ...rt, status: payload.status }
              : rt
          )
        );
      }
    );

    return () => {
      mounted = false;
      unlisten.then((fn) => fn());
    };
  }, []);

  // A registry failure is a note, never a page error: the provider list is
  // still usable without capability detail.
  const loadCapabilityEvidence = useCallback(async () => {
    try {
      const registry = await loadCapabilityRegistry();
      setCapabilityRegistry(registry);
      setCapabilityError("");
    } catch (nextError) {
      setCapabilityError(presentCapabilityError(nextError));
    }
  }, []);

  useEffect(() => {
    void loadCapabilityEvidence();
  }, [loadCapabilityEvidence]);

  // Pick a sensible task once the registry arrives, without overriding a
  // choice the user already made.
  useEffect(() => {
    if (!capabilityRegistry || taskCapability) return;
    const options = registryCapabilities(capabilityRegistry);
    // Image generation is the most familiar task; otherwise take the first.
    const preferred = options.includes("text_to_image" as Capability)
      ? ("text_to_image" as Capability)
      : options[0];
    if (preferred) setTaskCapability(preferred);
  }, [capabilityRegistry, taskCapability]);

  useEffect(() => {
    if (!taskCapability) return;
    let mounted = true;
    loadCapabilityEligibility(taskCapability)
      .then((rows) => {
        if (mounted) setTaskEligibility(rows);
      })
      .catch((nextError: unknown) => {
        if (mounted) setCapabilityError(presentCapabilityError(nextError));
      });
    return () => {
      mounted = false;
    };
  }, [taskCapability, capabilityRegistry]);

  // One measurement per page visit: no polling loop, and no engine is touched.
  useEffect(() => {
    let mounted = true;
    Promise.all([loadResourcePressure(), loadReviewQueue()])
      .then(([snapshot, queue]) => {
        if (!mounted) return;
        setResourceSnapshot(snapshot);
        setReviewQueue(queue);
      })
      .catch((nextError: unknown) => {
        if (mounted) setPressureError(presentPressureError(nextError));
      });
    return () => {
      mounted = false;
    };
  }, []);

  useEffect(() => {
    if (reviewProvider || providers.length === 0) return;
    const preferred = providers.find(
      (provider) => provider.manifest.providerId === "local.a1111",
    );
    setReviewProvider(
      preferred?.manifest.providerId ?? providers[0].manifest.providerId,
    );
  }, [providers, reviewProvider]);

  const handleRefreshPressure = async () => {
    setRefreshingPressure(true);
    setPressureError("");
    try {
      const snapshot = await refreshResourcePressure();
      setResourceSnapshot(snapshot);
      setReviewQueue(await loadReviewQueue());
    } catch (nextError) {
      setPressureError(presentPressureError(nextError));
    } finally {
      setRefreshingPressure(false);
    }
  };

  const handleCheckAdmission = async () => {
    if (!reviewProvider) return;
    setCheckingAdmission(true);
    setAdmissionError("");
    try {
      setAdmission(await evaluateAdmission(reviewTask, reviewProvider));
    } catch (nextError) {
      setAdmissionError(presentPressureError(nextError));
    } finally {
      setCheckingAdmission(false);
    }
  };

  const handleQueueReview = async () => {
    if (!reviewProvider) return;
    setCheckingAdmission(true);
    setAdmissionError("");
    try {
      await enqueueReview(reviewTask, reviewProvider);
      setReviewQueue(await loadReviewQueue());
    } catch (nextError) {
      setAdmissionError(presentPressureError(nextError));
    } finally {
      setCheckingAdmission(false);
    }
  };

  const handleCancelReview = async (id: string) => {
    try {
      await cancelReview(id);
      setReviewQueue(await loadReviewQueue());
    } catch (nextError) {
      setAdmissionError(presentPressureError(nextError));
    }
  };

  // The first read never scans: it shows cached or configured knowledge at once.
  useEffect(() => {
    let mounted = true;
    loadModelRegistry(false)
      .then((registry) => {
        if (mounted) setModelRegistry(registry);
      })
      .catch((nextError: unknown) => {
        if (mounted) setModelRegistryError(presentModelRegistryError(nextError));
      });
    return () => {
      mounted = false;
    };
  }, []);

  // An explicit scan reads installed engines' own metadata (bounded, read-only,
  // cached); it never starts an engine or loads a model.
  const handleScanModels = async () => {
    setScanningModels(true);
    setModelRegistryError("");
    try {
      setModelRegistry(await loadModelRegistry(true));
    } catch (nextError) {
      setModelRegistryError(presentModelRegistryError(nextError));
    } finally {
      setScanningModels(false);
    }
  };

  const handleRefresh = async () => {
    setRefreshing(true);
    setError("");
    setMessage("");
    try {
      const [nextHardware, nextProviders, nextEngineReport] = await Promise.all([
        refreshHardwareSnapshot(),
        refreshProviderHealth().then(() => listProviders()),
        getEngineHealth(),
      ]);
      setHardware(nextHardware);
      setProviders(nextProviders);
      setEngineReport(nextEngineReport);
      await loadCapabilityEvidence();
      setMessage("Provider status refreshed.");
    } catch (nextError) {
      setError(presentError(nextError));
    } finally {
      setRefreshing(false);
    }
  };

  // An explicit start: for a demand-started engine this is the manual warm-up,
  // and for a refused one it is the retry that re-runs the resource preflight.
  const handleStartEngine = async (runtimeId: string) => {
    setError("");
    try {
      await startRuntime(runtimeId);
      setMessage(`Starting ${runtimeId}…`);
      await loadRuntimes();
      setEngineReport(await getEngineHealth());
    } catch (nextError) {
      setError(presentError(nextError));
    }
  };

  const handleInitialize = async () => {
    setInitializing(true);
    setError("");
    setMessage("");
    try {
      const results = await initializeRuntimes();
      const updatedRuntimes = await Promise.all(
        results.map(async ([runtimeId]) => await getRuntime(runtimeId))
      );
      setRuntimes(updatedRuntimes.filter((r): r is RuntimeState => r !== null));
      setEngineReport(await getEngineHealth());
      // Report what actually happened instead of claiming success for an
      // engine that failed to come up.
      const failed = results
        .filter(([, status]) => status === "failed" || status === "unavailable")
        .map(([runtimeId]) => runtimeId);
      setMessage(
        failed.length === 0
          ? "Runtimes reinitialized."
          : `Reinitialized ${results.length - failed.length} of ${results.length} runtime(s). Not available: ${failed.join(", ")}.`
      );
    } catch (nextError) {
      setError(presentError(nextError));
    } finally {
      setInitializing(false);
    }
  };

  // Canonical engine health comes from the backend: one state per engine plus
  // counts that keep idle engines idle instead of collapsing them into an
  // Offline/Ready binary. Nothing here is hardcoded per provider.
  const summary: EngineHealthSummary = engineReport?.summary ?? {
    ready: 0,
    idle: 0,
    starting: 0,
    busy: 0,
    degraded: 0,
    failed: 0,
    offline: 0,
    total: 0,
    verdict: "none",
  };
  const engines: EngineStatusView[] = engineReport?.engines ?? [];
  const runtimesById = new Map(runtimes.map((runtime) => [runtime.config.runtimeId, runtime]));
  type EngineCountKey = Exclude<keyof EngineHealthSummary, "total" | "verdict">;
  const summaryChips: Array<{ key: EngineCountKey; label: string }> = [
    { key: "ready", label: "Ready" },
    { key: "busy", label: "Busy" },
    { key: "idle", label: "Idle" },
    { key: "starting", label: "Starting" },
    { key: "degraded", label: "Degraded" },
    { key: "failed", label: "Failed" },
    { key: "offline", label: "Unavailable" },
  ];

  const taskOptions = capabilityRegistry ? registryCapabilities(capabilityRegistry) : [];

  if (loading) {
    return (
      <div className="providers-page">
        <div className="loading-placeholder">Loading studio status...</div>
      </div>
    );
  }

  return (
    <section className="providers-page">
      <SmartRoutingPanel />
      {/* Studio Health Overview */}
      <div className="providers-health">
        <div className="providers-health__header">
          <div>
            <div className="panel-label">STUDIO HEALTH</div>
            <h2>Provider Status</h2>
          </div>
          <div className="providers-health__actions">
            <button 
              className="btn btn--secondary" 
              type="button" 
              disabled={refreshing} 
              onClick={() => void handleRefresh()}
            >
              {refreshing ? "Refreshing..." : "Refresh"}
            </button>
            <button 
              className="btn btn--primary" 
              type="button" 
              disabled={initializing} 
              onClick={() => void handleInitialize()}
            >
              {initializing ? "Initializing..." : "Reinitialize All"}
            </button>
          </div>
        </div>

        {error && <div className="error-banner" role="alert">{error}</div>}
        {message && <div className="success-banner" role="status">{message}</div>}

        <div className="providers-health__summary">
          <div className={`health-summary-card health-summary-card--${verdictTone[summary.verdict]}`}>
            <div className="health-summary-card__icon">
              {summary.verdict === "healthy" ? "✓" : summary.verdict === "attention" ? "!" : "○"}
            </div>
            <div className="health-summary-card__info">
              <div className="health-summary-card__label">Overall Status</div>
              <div className="health-summary-card__value">{verdictLabel[summary.verdict]}</div>
            </div>
            <div className="health-summary-card__stats">
              {summaryChips
                .filter((chip) => summary[chip.key] > 0)
                .map((chip) => (
                  <span key={chip.key} className={`health-summary-chip health-summary-chip--${chip.key}`}>
                    {summary[chip.key]} {chip.label}
                  </span>
                ))}
              <span>{summary.total} engine{summary.total === 1 ? "" : "s"}</span>
            </div>
          </div>
        </div>
        <p className="providers-health__note">
          Idle engines are installed and available — a job starts them. Only a failed start or a
          degraded capability is a problem.
        </p>
      </div>

      {/* Local Engines */}
      <div className="providers-section">
        <div className="providers-section__header">
          <div className="panel-label">LOCAL ENGINES</div>
          <h3>AI &amp; 3D Services</h3>
        </div>

        <div className="engine-grid">
          {engines.map((engine) => {
            const runtime = runtimesById.get(engine.runtimeId);
            const showError = showsEngineError(engine);
            return (
              <div
                key={engine.runtimeId}
                className={`engine-card ${engineCardClass(engine.state)}`}
              >
                <div className="engine-card__header">
                  <div className="engine-card__icon">{engineIcon(engine.runtimeId)}</div>
                  <div className="engine-card__info">
                    <h4>{engine.displayName}</h4>
                    <p>{engineRole(engine.runtimeId)}</p>
                  </div>
                  <span className={`badge ${engineBadgeClass(engine.state)}`}>
                    {engineBadgeLabel(engine)}
                  </span>
                </div>
                <div className="engine-card__details">
                  <span>{engine.detail}</span>
                  {engine.processId && <span>PID: {engine.processId}</span>}
                  <span className="engine-card__ownership">
                    {engine.owned
                      ? "Started by Nexora"
                      : engine.onDemandExecutable
                        ? "Launched per task"
                        : engine.external
                          ? "External service"
                          : "Not running"}
                  </span>
                </div>
                {showError && (
                  <div className="engine-card__error">
                    <p>{engine.error}</p>
                    {engine.canStart && (
                      <button
                        className="btn btn--sm btn--secondary"
                        onClick={() => void handleStartEngine(engine.runtimeId)}
                      >
                        Retry start
                      </button>
                    )}
                  </div>
                )}
                {engine.canStart && !showError && (
                  <div className="engine-card__actions">
                    <button
                      className="btn btn--sm btn--secondary"
                      onClick={() => void handleStartEngine(engine.runtimeId)}
                    >
                      Start now
                    </button>
                  </div>
                )}
                <button
                  className="engine-card__details-toggle"
                  onClick={() => setShowDetails(showDetails === engine.runtimeId ? null : engine.runtimeId)}
                >
                  {showDetails === engine.runtimeId ? "Hide Details" : "View Details"}
                </button>
                {showDetails === engine.runtimeId && (
                  <div className="engine-card__expanded">
                    <div className="detail-row">
                      <span>State</span>
                      <span>{enginePresentation[engine.state].label}</span>
                    </div>
                    <div className="detail-row">
                      <span>Why</span>
                      <span>{engine.detail}</span>
                    </div>
                    <div className="detail-row">
                      <span>Ownership</span>
                      <span>
                        {engine.owned
                          ? "Nexora-managed process"
                          : engine.onDemandExecutable
                            ? "Launched per task"
                            : engine.external
                              ? "Started outside Nexora"
                              : "Not running"}
                      </span>
                    </div>
                    <div className="detail-row">
                      <span>Start policy</span>
                      <span>
                        {engine.onDemandExecutable
                          ? "Launched per task"
                          : engine.demandStarted
                            ? "On demand (first job that needs it)"
                            : "Resident service"}
                      </span>
                    </div>
                    {runtime?.config.autoStart !== undefined && (
                      <div className="detail-row">
                        <span>Auto-start</span>
                        <span>{runtime.config.autoStart ? "Yes" : "No"}</span>
                      </div>
                    )}
                    {runtime?.lastHealthCheck && (
                      <div className="detail-row">
                        <span>Last Health Check</span>
                        <span>{formatCheckedAt(runtime.lastHealthCheck)}</span>
                      </div>
                    )}
                    {runtime?.readinessTimeMs && (
                      <div className="detail-row">
                        <span>Readiness Time</span>
                        <span>{(runtime.readinessTimeMs / 1000).toFixed(1)}s</span>
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })}
          {engines.length === 0 && (
            <div className="engine-card engine-card--idle">
              <div className="engine-card__header">
                <div className="engine-card__icon">⚙️</div>
                <div className="engine-card__info">
                  <h4>No engines registered</h4>
                  <p>Nothing was discovered on this machine yet</p>
                </div>
                <span className="badge badge--neutral">NONE</span>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Resource pressure (Phase 2A.11): measured headroom and an advisory
          admission review. Nothing here starts, stops or reserves anything. */}
      <div className="providers-section">
        <div className="providers-section__header model-registry__header">
          <div>
            <div className="panel-label">RESOURCE PRESSURE</div>
            <h3>Measured headroom before anything starts</h3>
          </div>
          <button
            className="btn btn--secondary btn--sm"
            type="button"
            disabled={refreshingPressure}
            onClick={() => void handleRefreshPressure()}
          >
            {refreshingPressure ? "Measuring…" : "Refresh measurement"}
          </button>
        </div>

        {pressureError && <div className="providers-health__note">{pressureError}</div>}

        {!resourceSnapshot ? (
          <div className="capability-registry__empty">Reading resource counters…</div>
        ) : (
          <>
            <p className="model-registry__meta">
              Measured {new Date(resourceSnapshot.capturedAtMs).toLocaleString()}
              {" · "}
              {snapshotAgeLabel(resourceSnapshot)}
              {" · "}
              {confidenceLabel(resourceSnapshot.confidence)}
              {resourceSnapshot.stale && " · this reading is too old to justify admission"}
            </p>
            <div className="pressure-grid">
              <div className="pressure-card">
                <div className="pressure-card__head">
                  <span className="pressure-card__label">Physical RAM</span>
                  <span
                    className={`capability-badge capability-badge--${pressureTone(resourceSnapshot.memory.level)}`}
                  >
                    {pressureLabel(resourceSnapshot.memory.level)}
                  </span>
                </div>
                <div className="pressure-card__value">
                  {formatMib(resourceSnapshot.memory.availableMib)} free
                </div>
                <p className="pressure-card__detail">
                  {memoryLine(resourceSnapshot.memory)}
                  {" · "}
                  {formatPercent(resourceSnapshot.memory.pressurePercent)} used
                </p>
              </div>
              <div className="pressure-card">
                <div className="pressure-card__head">
                  <span className="pressure-card__label">Windows commit</span>
                  <span
                    className={`capability-badge capability-badge--${pressureTone(resourceSnapshot.commit.level)}`}
                  >
                    {pressureLabel(resourceSnapshot.commit.level)}
                  </span>
                </div>
                <div className="pressure-card__value">
                  {formatMib(resourceSnapshot.commit.headroomMib)} headroom
                </div>
                <p className="pressure-card__detail">
                  {commitLine(resourceSnapshot.commit)}
                  {" · "}
                  {formatPercent(resourceSnapshot.commit.pressurePercent)} used
                </p>
              </div>
              <div className="pressure-card">
                <div className="pressure-card__head">
                  <span className="pressure-card__label">
                    {primaryGpu(resourceSnapshot)?.name ?? "Dedicated GPU"}
                  </span>
                  <span
                    className={`capability-badge capability-badge--${pressureTone(primaryGpu(resourceSnapshot)?.level ?? "unknown")}`}
                  >
                    {pressureLabel(primaryGpu(resourceSnapshot)?.level ?? "unknown")}
                  </span>
                </div>
                <div className="pressure-card__value">
                  {formatMib(primaryGpu(resourceSnapshot)?.dedicatedFreeMib ?? null)} free
                </div>
                <p className="pressure-card__detail">
                  {primaryGpu(resourceSnapshot)
                    ? gpuLine(primaryGpu(resourceSnapshot)!)
                    : "No dedicated VRAM reading — shared GPU memory is not VRAM"}
                </p>
              </div>
              <div className="pressure-card">
                <div className="pressure-card__head">
                  <span className="pressure-card__label">CPU</span>
                  <span
                    className={`capability-badge capability-badge--${pressureTone(resourceSnapshot.cpu.level)}`}
                  >
                    {pressureLabel(resourceSnapshot.cpu.level)}
                  </span>
                </div>
                <div className="pressure-card__value">
                  {formatPercent(resourceSnapshot.cpu.utilizationPercent)}
                </div>
                <p className="pressure-card__detail">{cpuLine(resourceSnapshot.cpu)}</p>
              </div>
            </div>

            {resourceSnapshot.engines.length > 0 && (
              <p className="capability-row__meta">
                Engine processes:{" "}
                {resourceSnapshot.engines
                  .map(
                    (engine) =>
                      `${engine.displayName} ${formatMib(engine.workingSetMib)} (${engine.state})`,
                  )
                  .join(" · ")}
              </p>
            )}
            {resourceSnapshot.errors.length > 0 && (
              <p className="capability-row__meta">
                Measurement notes: {resourceSnapshot.errors.join(" · ")}
              </p>
            )}

            <div className="pressure-admission">
              <div className="panel-label">ADMISSION REVIEW</div>
              <p className="capability-row__meta">
                Advisory only. Checking or adding an entry never starts an engine and never
                queues a job for execution; the existing resource preflight remains authoritative.
              </p>
              <div className="pressure-admission__controls">
                <select
                  className="select"
                  aria-label="Task"
                  value={reviewTask}
                  onChange={(event) => setReviewTask(event.target.value as JobTask)}
                >
                  {JOB_TASKS.map((task) => (
                    <option key={task.value} value={task.value}>
                      {task.label}
                    </option>
                  ))}
                </select>
                <select
                  className="select"
                  aria-label="Provider"
                  value={reviewProvider}
                  onChange={(event) => setReviewProvider(event.target.value)}
                >
                  {providers
                    .filter((provider) => provider.manifest.nature !== "mock")
                    .map((provider) => (
                      <option
                        key={provider.manifest.providerId}
                        value={provider.manifest.providerId}
                      >
                        {provider.manifest.displayName}
                      </option>
                    ))}
                </select>
                <button
                  className="btn btn--sm btn--secondary"
                  type="button"
                  disabled={checkingAdmission || !reviewProvider}
                  onClick={() => void handleCheckAdmission()}
                >
                  Check admission
                </button>
                <button
                  className="btn btn--sm"
                  type="button"
                  disabled={checkingAdmission || !reviewProvider}
                  onClick={() => void handleQueueReview()}
                >
                  Add to review list
                </button>
              </div>

              {admissionError && (
                <div className="providers-health__note">{admissionError}</div>
              )}

              {admission && (
                <div className="pressure-result">
                  <div className="capability-row__head">
                    <span className="capability-row__name">
                      {taskLabel(admission.task)} · {admission.providerLabel}
                    </span>
                    <span
                      className={`capability-badge capability-badge--${admissionTone(admission.state)}`}
                    >
                      {admissionLabel(admission.state)}
                    </span>
                  </div>
                  <p className="capability-row__detail">{admission.explanation}</p>
                  <p className="capability-row__meta">
                    {estimateLines(admission.estimate).join(" · ")}
                  </p>
                  {admission.blockers.length > 0 && (
                    <ul className="pressure-result__blockers">
                      {admission.blockers.map((blocker, index) => (
                        <li key={`${blocker.kind}-${index}`}>
                          {blockerText(blocker)}
                          {blocker.requiredMib !== null &&
                            ` (needs ${formatMib(blocker.requiredMib)}, ${formatMib(blocker.availableMib)} available)`}
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              )}

              {reviewQueue.length === 0 ? (
                <p className="capability-row__meta">
                  The review list is empty. It holds suggestions for a human, never running jobs.
                </p>
              ) : (
                <ul className="pressure-queue">
                  {reviewQueue.map((entry) => (
                    <li className="pressure-queue__row" key={entry.id}>
                      <div className="capability-row__head">
                        <span className="capability-row__name">
                          {taskLabel(entry.task)} · {entry.providerLabel}
                        </span>
                        <span
                          className={`capability-badge capability-badge--${queueTone(entry.state)}`}
                        >
                          {queueLabel(entry.state)}
                        </span>
                      </div>
                      <p className="capability-row__meta">
                        {estimateLines(entry.estimate).join(" · ")}
                      </p>
                      {entry.blockers.length > 0 && (
                        <p className="capability-row__meta">
                          {entry.blockers.map(blockerText).join(" · ")}
                        </p>
                      )}
                      {entry.state !== "cancelled" && (
                        <button
                          className="btn btn--sm btn--secondary"
                          type="button"
                          onClick={() => void handleCancelReview(entry.id)}
                        >
                          Remove from review
                        </button>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <p className="providers-health__note">
              Unknown measurements are never treated as free capacity. An advisory “safe” does
              not authorize a start; the existing commit and VRAM gates still decide.
            </p>
          </>
        )}
      </div>

      {/* Capability registry (Phase 2A.9): every claim comes from the backend
          with its evidence, and readiness never implies a capability. */}
      <div className="providers-section">
        <div className="providers-section__header">
          <div className="panel-label">CAPABILITY REGISTRY</div>
          <h3>What each engine can actually do</h3>
        </div>

        {capabilityError && <div className="providers-health__note">{capabilityError}</div>}

        {!capabilityRegistry ? (
          <div className="capability-registry__empty">Reading capability evidence…</div>
        ) : capabilityRegistry.providers.length === 0 ? (
          <div className="capability-registry__empty">No provider has registered a capability yet.</div>
        ) : (
          <>
            <div className="capability-registry">
              {capabilityRegistry.providers.map((provider) => (
                <details className="capability-registry__provider" key={provider.providerId}>
                  <summary>
                    <span className="capability-registry__name">{provider.displayName}</span>
                    <span className="capability-registry__meta">
                      {supportedCount(provider)} supported
                      <span className="capability-registry__sep">·</span>
                      {provider.demandStart ? "starts on demand" : healthLabel(provider.health)}
                    </span>
                  </summary>
                  <ul className="capability-registry__list">
                    {provider.capabilities.map((entry) => {
                      const requirements = requirementSummary(entry);
                      return (
                        <li className="capability-row" key={entry.capability}>
                          <div className="capability-row__head">
                            <span className="capability-row__name">
                              {formatCapability(entry.capability)}
                            </span>
                            <span className={`capability-badge capability-badge--${statusTone(entry.status)}`}>
                              {statusLabel(entry.status)}
                            </span>
                          </div>
                          <p className="capability-row__detail">{entry.detail}</p>
                          {entry.status !== "unsupported" && (
                            <p className="capability-row__meta">
                              Evidence: {evidenceLabel(entry.evidence)}
                              {entry.configurationDependent && " · configuration-dependent"}
                              {requirements.length > 0 && ` · ${requirements.join(" · ")}`}
                            </p>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                </details>
              ))}
            </div>

            <div className="capability-task">
              <label className="panel-label" htmlFor="capability-task-select">
                TASK ELIGIBILITY
              </label>
              <select
                id="capability-task-select"
                className="select"
                value={taskCapability}
                onChange={(event) => setTaskCapability(event.target.value as Capability)}
              >
                {taskOptions.map((option) => (
                  <option key={option} value={option}>
                    {formatCapability(option)}
                  </option>
                ))}
              </select>
              {taskEligibility.length === 0 ? (
                <p className="capability-task__empty">No provider implements this task.</p>
              ) : (
                <ul className="capability-task__list">
                  {taskEligibility.map((row) => (
                    <li className="capability-task__row" key={row.providerId}>
                      <span className="capability-task__provider">{row.displayName}</span>
                      <span className={`capability-badge capability-badge--${eligibilityTone(row.state)}`}>
                        {eligibilityLabel(row.state)}
                      </span>
                      {row.state !== "eligible" && row.blockers.length > 0 && (
                        <span className="capability-task__reason">
                          {row.blockers.map((blocker) => blocker.detail).join(" · ")}
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </>
        )}

        <p className="providers-health__note">
          Support, configuration, evidence and eligibility are separate answers. A provider that is
          ready is not automatically able to do every task.
        </p>
      </div>

      {/* Model registry (Phase 2A.10): the inventory behind the capability
          registry. Existence, installation, configuration, availability and
          task support are separate columns, and resources only appear when a
          provider actually reported them. */}
      <div className="providers-section">
        <div className="providers-section__header model-registry__header">
          <div>
            <div className="panel-label">MODEL REGISTRY</div>
            <h3>Which models exist, and what is known about them</h3>
          </div>
          <button
            className="btn btn--secondary btn--sm"
            type="button"
            disabled={scanningModels}
            onClick={() => void handleScanModels()}
          >
            {scanningModels ? "Scanning…" : "Scan models"}
          </button>
        </div>

        {modelRegistryError && (
          <div className="providers-health__note">{modelRegistryError}</div>
        )}

        {!modelRegistry ? (
          <div className="capability-registry__empty">Reading model inventory…</div>
        ) : modelRegistry.providers.length === 0 ? (
          <div className="capability-registry__empty">
            No model source has been inspected yet. Scan to list models from the installed engines.
          </div>
        ) : (
          <>
            <p className="model-registry__meta">
              Scanned {new Date(modelRegistry.generatedAtMs).toLocaleString()}
              {modelRegistry.fromCache ? " · from cache" : ""}
            </p>
            <div className="capability-registry">
              {modelRegistry.providers.map((provider) => {
                const summary = providerModelSummary(provider);
                return (
                  <details
                    className="capability-registry__provider"
                    key={provider.providerId}
                    open={provider.providerId === "local.a1111"}
                  >
                    <summary>
                      <span className="capability-registry__name">{provider.displayName}</span>
                      <span className="capability-registry__meta">
                        {summary.total} model{summary.total === 1 ? "" : "s"}
                        <span className="capability-registry__sep">·</span>
                        <span
                          className={`capability-badge capability-badge--${discoveryTone(provider.state)}`}
                        >
                          {discoveryStateLabel(provider.state)}
                        </span>
                        <span className="capability-registry__sep">·</span>
                        {provider.platform === "local" ? "local" : "cloud"}
                      </span>
                    </summary>
                    {provider.detail && (
                      <p className="capability-row__meta">{provider.detail}</p>
                    )}
                    {provider.error && (
                      <p className="capability-row__meta">Last error: {provider.error}</p>
                    )}
                    {provider.models.length === 0 ? (
                      <p className="capability-row__meta">
                        This provider has not reported any model yet.
                      </p>
                    ) : (
                      <ul className="capability-registry__list">
                        {provider.models.map((model) => {
                          const claims = supportedClaims(model);
                          return (
                            <li className="capability-row model-row" key={model.id}>
                              <div className="capability-row__head">
                                <span className="capability-row__name">{model.displayName}</span>
                                <span className="model-row__badges">
                                  <span className="model-badge">{modelKindLabel(model.kind)}</span>
                                  <span
                                    className={`model-badge model-badge--${model.installed === false ? "bad" : model.installed === true ? "good" : "muted"}`}
                                  >
                                    {installedLabel(model.installed)}
                                  </span>
                                  {model.configured && (
                                    <span className="model-badge model-badge--muted">configured</span>
                                  )}
                                  {model.available === true && (
                                    <span className="model-badge model-badge--good">available</span>
                                  )}
                                </span>
                              </div>
                              <p className="model-row__id" title={model.id}>
                                {model.id}
                              </p>
                              {claims.length === 0 ? (
                                <p className="capability-row__meta">
                                  No verified task support yet — this model is listed, not certified.
                                </p>
                              ) : (
                                <ul className="model-row__claims">
                                  {claims.map((claim) => (
                                    <li className="model-row__claim" key={claim.capability}>
                                      <span
                                        className={`capability-badge capability-badge--${evidenceTone(claim.evidence)}`}
                                      >
                                        {modelEvidenceLabel(claim.evidence)}
                                      </span>
                                      <span className="model-row__claim-name">
                                        {formatCapability(claim.capability)}
                                      </span>
                                      <span className="model-row__detail">{claim.detail}</span>
                                    </li>
                                  ))}
                                </ul>
                              )}
                              <p className="capability-row__meta">
                                Resources: {resourceSummary(model.resource).join(" · ")}
                              </p>
                              {model.requirements.length > 0 && (
                                <p className="capability-row__meta">
                                  Needs: {model.requirements.join(" · ")}
                                </p>
                              )}
                              <p className="capability-row__meta">
                                Source: {model.discovery.source}
                                {model.discovery.detail ? ` · ${model.discovery.detail}` : ""}
                              </p>
                            </li>
                          );
                        })}
                      </ul>
                    )}
                  </details>
                );
              })}
            </div>
            <p className="providers-health__note">
              A listed model is not an installed one, an installed one is not configured, and a
              configured one is not proven to support a task. Unknown resource figures stay
              unknown; NEXORA does not estimate VRAM from a filename.
            </p>
          </>
        )}
      </div>

      {/* Capability availability ladder (Smart Brain Phase 2, opt-in) */}
      {providers.some((provider) => provider.availability) && (
        <div className="providers-section">
          <div className="providers-section__header">
            <div className="panel-label">CAPABILITY STATUS</div>
            <h3>Configured → Reachable → Authenticated → Tested</h3>
          </div>
          <div className="capabilities-grid">
            {providers
              .filter((provider) => provider.availability)
              .map((provider) => (
                <div
                  key={provider.manifest.providerId}
                  className="capability-chip"
                  title={availabilityEvidence(provider.availability!.stage)}
                >
                  {provider.manifest.displayName}: {availabilityLabel(provider.availability!.stage)}
                </div>
              ))}
          </div>
          <p style={{ color: "#9ca3af", fontSize: 12.5, marginTop: 8 }}>
            Each stage needs its own evidence: an endpoint that answers is not an authenticated
            credential, and an authenticated credential is not a finished task.
          </p>
        </div>
      )}

      {/* Hardware Summary */}
      {hardware && (
        <div className="providers-section">
          <div className="providers-section__header">
            <div className="panel-label">HARDWARE</div>
            <h3>System Resources</h3>
          </div>

          <div className="hardware-summary">
            <div className="hardware-stat">
              <span className="hardware-stat__label">CPU</span>
              <span className="hardware-stat__value">{formatUnknownHardwareValue(hardware.cpuModel)}</span>
              <span className="hardware-stat__detail">{hardware.cpuLogicalCount} cores</span>
            </div>
            <div className="hardware-stat">
              <span className="hardware-stat__label">Memory</span>
              <span className="hardware-stat__value">{formatMemory(hardware.ramTotalMib)}</span>
              <span className="hardware-stat__detail">
                System RAM
                {hardware.probeErrors && hardware.probeErrors.length > 0
                  && (hardware.ramTotalMib === null || formatUnknownHardwareValue(hardware.cpuModel) === "Unknown")
                  ? ` · probe failed: ${hardware.probeErrors[0]}`
                  : ""}
              </span>
            </div>
            {hardware.gpus.map((gpu, index) => (
              <div
                className="hardware-stat"
                key={`${gpu.source}-${gpu.name}-${index}`}
              >
                <span className="hardware-stat__label">GPU</span>
                <span className="hardware-stat__value">{formatUnknownHardwareValue(gpu.name)}</span>
                <span className="hardware-stat__detail">
                  VRAM {formatMemory(gpu.vramTotalMib)}
                  {index > 0 ? " · secondary" : ""}
                </span>
              </div>
            ))}
            {hardware.activeProjectDiskFreeMib !== null && (
              <div className="hardware-stat">
                <span className="hardware-stat__label">Disk</span>
                <span className="hardware-stat__value">{formatMemory(hardware.activeProjectDiskFreeMib)}</span>
                <span className="hardware-stat__detail">Free space</span>
              </div>
            )}
          </div>
        </div>
      )}

      {/* Engine Configuration */}
      <div className="providers-section">
        <div className="providers-section__header">
          <div className="panel-label">ENGINE CONFIGURATION</div>
          <h3>Local Engine Paths &amp; Runtime Settings</h3>
        </div>
        <p className="providers-health__note">
          A configured path takes priority over auto-discovery. Auto-start only lets the watchdog
          bring back an engine Nexora already started — A1111, Hunyuan3D and ComfyUI are on-demand
          engines, so the first job that needs one starts it (after its resource preflight),
          whatever this toggle says.
        </p>

        {a1111Config && (
          <div className="engine-config-panel">
            <div className="engine-config-panel__header">
              <strong>Automatic1111</strong>
              <span className={`badge ${savingConfig === "a1111" ? "badge--info" : "badge--neutral"}`}>
                {savingConfig === "a1111"
                  ? "Saving..."
                  : a1111Config.installPath || a1111Config.launcherPath
                    ? "Configured"
                    : "Not configured"}
              </span>
            </div>
            <div className="engine-config-grid">
              <label>
                Install path
                <input
                  type="text"
                  value={a1111Config.installPath ?? ""}
                  onChange={(e) => setA1111Config({ ...a1111Config, installPath: e.target.value || null })}
                  placeholder="C:\\AI\\stable-diffusion-webui"
                />
              </label>
              <label>
                Launcher
                <input
                  type="text"
                  value={a1111Config.launcherPath ?? ""}
                  onChange={(e) => setA1111Config({ ...a1111Config, launcherPath: e.target.value || null })}
                  placeholder="webui-user.bat"
                />
              </label>
              <label>
                Base URL
                <input
                  type="text"
                  value={a1111Config.baseUrl}
                  onChange={(e) => setA1111Config({ ...a1111Config, baseUrl: e.target.value })}
                />
              </label>
              <label>
                Auto-start
                <button
                  className={a1111Config.autoStart ? "toggle toggle--on" : "toggle"}
                  onClick={() => setA1111Config({ ...a1111Config, autoStart: !a1111Config.autoStart })}
                  type="button"
                  aria-pressed={a1111Config.autoStart}
                ><span /></button>
              </label>
            </div>
            <button
              className="btn btn--primary btn--sm"
              type="button"
              disabled={savingConfig === "a1111"}
              onClick={async () => {
                setSavingConfig("a1111");
                setConfigMessage("");
                try {
                  await saveA1111Config(a1111Config);
                  setConfigMessage("A1111 configuration saved.");
                } catch {
                  setConfigMessage("Failed to save A1111 configuration.");
                } finally {
                  setSavingConfig(null);
                }
              }}
            >
              Save A1111 Config
            </button>
          </div>
        )}

        {hunyuanConfig && (
          <div className="engine-config-panel">
            <div className="engine-config-panel__header">
              <strong>Hunyuan3D</strong>
              <span className={`badge ${savingConfig === "hunyuan" ? "badge--info" : "badge--neutral"}`}>
                {savingConfig === "hunyuan"
                  ? "Saving..."
                  : hunyuanConfig.rootPath || hunyuanConfig.pythonExecutable
                    ? "Configured"
                    : "Not configured"}
              </span>
            </div>
            <div className="engine-config-grid">
              <label>
                Root path
                <input
                  type="text"
                  value={hunyuanConfig.rootPath ?? ""}
                  onChange={(e) => setHunyuanConfig({ ...hunyuanConfig, rootPath: e.target.value || null })}
                  placeholder="C:\\AI\\Hunyuan3D"
                />
              </label>
              <label>
                Python executable
                <input
                  type="text"
                  value={hunyuanConfig.pythonExecutable ?? ""}
                  onChange={(e) => setHunyuanConfig({ ...hunyuanConfig, pythonExecutable: e.target.value || null })}
                  placeholder=".venv\\Scripts\\python.exe"
                />
              </label>
              <label>
                Base URL
                <input
                  type="text"
                  value={hunyuanConfig.baseUrl}
                  onChange={(e) => setHunyuanConfig({ ...hunyuanConfig, baseUrl: e.target.value })}
                />
              </label>
              <label>
                Auto-start
                <button
                  className={hunyuanConfig.autoStart ? "toggle toggle--on" : "toggle"}
                  onClick={() => setHunyuanConfig({ ...hunyuanConfig, autoStart: !hunyuanConfig.autoStart })}
                  type="button"
                  aria-pressed={hunyuanConfig.autoStart}
                ><span /></button>
              </label>
              <label>
                Concurrency
                <input
                  type="number"
                  min="1"
                  max="4"
                  value={hunyuanConfig.concurrency}
                  onChange={(e) => setHunyuanConfig({ ...hunyuanConfig, concurrency: parseInt(e.target.value, 10) || 1 })}
                />
              </label>
              <label>
                Texture generation
                <button
                  className={hunyuanConfig.textureGeneration ? "toggle toggle--on" : "toggle"}
                  onClick={() => setHunyuanConfig({ ...hunyuanConfig, textureGeneration: !hunyuanConfig.textureGeneration })}
                  type="button"
                  aria-pressed={hunyuanConfig.textureGeneration}
                ><span /></button>
              </label>
            </div>
            <button
              className="btn btn--primary btn--sm"
              type="button"
              disabled={savingConfig === "hunyuan"}
              onClick={async () => {
                setSavingConfig("hunyuan");
                setConfigMessage("");
                try {
                  await saveHunyuanConfig(hunyuanConfig);
                  setConfigMessage("Hunyuan3D configuration saved.");
                } catch {
                  setConfigMessage("Failed to save Hunyuan3D configuration.");
                } finally {
                  setSavingConfig(null);
                }
              }}
            >
              Save Hunyuan3D Config
            </button>
          </div>
        )}
        {configMessage && <div className="success-banner" role="status">{configMessage}</div>}
      </div>

      {/* Agent tools — REA (Reverse Engineer Anything, npm `rea-agents`) */}
      <div className="providers-section">
        <div className="providers-section__header">
          <div className="panel-label">AGENT TOOLS</div>
          <h3>REA — Reverse Engineer Anything</h3>
        </div>
        <div className="engine-card">
          <div className="engine-card__header">
            <strong>rea CLI</strong>
            <span className={`badge ${rea?.available ? "badge--info" : "badge--neutral"}`}>
              {rea
                ? rea.available
                  ? `Installed${rea.version ? ` · v${rea.version}` : ""}`
                  : "Not installed"
                : "Checking…"}
            </span>
          </div>
          <p>
            Lets the code agent understand how any app works — JavaScript/Electron, .NET, Android
            APKs, Unity IL2CPP, Godot PCK, websites and native binaries — and rebuild the feature
            in your project. Analysis runs locally and every REA command still asks for your
            approval first.
          </p>
          {!rea?.available && rea?.installHint && (
            <p>
              Install: <code>{rea.installHint}</code>
            </p>
          )}
          <button
            className="btn btn--sm"
            onClick={() => {
              void getReaStatus().then(setRea).catch(() => setRea(null));
            }}
          >
            Refresh status
          </button>
        </div>
      </div>
    </section>
  );
}
