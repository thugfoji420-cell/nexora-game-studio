import { useEffect, useState, useCallback, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import { getOrchestratorStatus, OrchestratorStatus, ProviderState } from "../services/providers";
import { getSkipRuntimeStartup } from "../services/core";
import {
  computeStartupProgress,
  isNewerStatus,
  startupBudgetText,
  startupStateLabel,
  startupStatusText,
} from "../services/startupLifecycle";

interface InitLogEntry {
  timestamp: string;
  level: string;
  message: string;
  providerId?: string;
}

interface StartupScreenProps {
  onComplete: () => void;
  onContinueToStudio: () => void;
}

function getStateClass(state: ProviderState): string {
  switch (state) {
    case "ready": return "badge--success";
    case "starting":
    case "initializing":
    case "health_checking": return "badge--info";
    case "failed": return "badge--error";
    case "degraded": return "badge--warning";
    default: return "badge--neutral";
  }
}

function providerRowClass(state: ProviderState): string {
  if (state === "ready") return "startup-provider--ready";
  // IDLE is a normal resting state for a demand-started engine: it is not
  // "active" (nothing is happening) and not a failure.
  if (state === "starting" || state === "initializing" || state === "health_checking") {
    return "startup-provider--active";
  }
  if (state === "idle" || state === "stopped") return "startup-provider--idle";
  return "";
}

function providerStatusText(
  state: ProviderState,
  error: string | null,
  background = false,
): string {
  if (background) return "Still checking in the background…";
  switch (state) {
    case "ready": return "Operational";
    case "starting": return "Starting service...";
    case "initializing": return "Initializing...";
    case "health_checking": return "Checking health...";
    case "queued": return "Waiting in queue";
    case "idle": return "Idle — starts on demand";
    case "stopped": return "Stopped — starts on demand";
    case "failed": return error || "Failed to start";
    default: return startupStateLabel(state);
  }
}

function getProviderIcon(providerId: string): string {
  switch (providerId) {
    case "automatic1111": return "A";
    case "hunyuan3d": return "3D";
    case "blender": return "B";
    case "comfyui": return "C";
    default: return "N";
  }
}

function formatTime(timestamp: string): string {
  const date = new Date(timestamp);
  return date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

function formatElapsed(ms: number): string {
  const totalSeconds = Math.floor(ms / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes.toString().padStart(2, "0")}:${seconds.toString().padStart(2, "0")}`;
}

const hasTauri = () =>
  Boolean((window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);

export function StartupScreen({ onComplete, onContinueToStudio }: StartupScreenProps) {
  const [orchestratorStatus, setOrchestratorStatus] = useState<OrchestratorStatus | null>(null);
  const [initLog, setInitLog] = useState<InitLogEntry[]>([]);
  const [showLog, setShowLog] = useState(false);
  const [showSuccess, setShowSuccess] = useState(false);
  const [now, setNow] = useState(Date.now());
  const [initializationStartTime, setInitializationStartTime] = useState<number | null>(null);
  const [activeProviderStartTime, setActiveProviderStartTime] = useState<number | null>(null);
  // Completion is scheduled exactly once per mount, however many duplicate
  // events or polls arrive (StrictMode runs the effect twice).
  const completionScheduledRef = useRef(false);
  const successTimeoutRef = useRef<number | null>(null);
  const lastSequenceRef = useRef<number | null>(null);
  const lastSeenCurrentProvider = useRef<string | null>(null);
  const initializationStartedRef = useRef(false);

  const finishStartup = useCallback(() => {
    if (completionScheduledRef.current) return;
    completionScheduledRef.current = true;
    setShowSuccess(true);
    if (successTimeoutRef.current) window.clearTimeout(successTimeoutRef.current);
    successTimeoutRef.current = window.setTimeout(() => {
      onComplete();
    }, 900);
  }, [onComplete]);

  /**
   * Accept one status snapshot.
   *
   * Application startup completion is decided by the startup policy, never by
   * "is every engine READY": demand-started engines are legitimately IDLE, and
   * waiting for them is what stalled this screen at 75%.
   */
  const applyStatus = useCallback(
    (next: OrchestratorStatus) => {
      if (!next) return;
      if (
        lastSequenceRef.current !== null &&
        typeof next.sequence === "number" &&
        next.sequence < lastSequenceRef.current
      ) {
        // A late snapshot from a concurrent emit task: dropping it keeps the
        // screen monotonic.
        return;
      }
      if (typeof next.sequence === "number") {
        lastSequenceRef.current = next.sequence;
      }
      setOrchestratorStatus((previous) => (isNewerStatus(previous, next) ? next : previous));
      if (computeStartupProgress(next).complete) {
        finishStartup();
      }
    },
    [finishStartup],
  );

  const refreshStatus = useCallback(async () => {
    if (!hasTauri()) {
      finishStartup();
      return;
    }
    try {
      const status = await getOrchestratorStatus();
      applyStatus(status);
    } catch (e) {
      console.error("Failed to get orchestrator status:", e);
    }
  }, [applyStatus, finishStartup]);

  useEffect(() => {
    let mounted = true;
    if (!hasTauri()) {
      // Browser dev preview (no Tauri backend): there is nothing to initialize.
      finishStartup();
      return () => {
        mounted = false;
      };
    }

    const init = async () => {
      try {
        let shouldSkip = false;
        try {
          shouldSkip = await getSkipRuntimeStartup();
        } catch {
          shouldSkip = false;
        }
        if (shouldSkip && mounted) {
          onComplete();
          return;
        }
        await refreshStatus();
      } catch {
        // A failed probe is retried by the poll below; the screen stays honest.
      }
    };

    void init();

    const unlistenLog = listen<InitLogEntry>(
      "orchestrator://log",
      ({ payload }) => {
        if (mounted) {
          setInitLog(prev => [...prev, payload].slice(-100));
        }
      }
    ).catch(() => null);

    const unlistenProgress = listen<OrchestratorStatus>(
      "orchestrator://progress",
      ({ payload }) => {
        if (mounted) applyStatus(payload);
      }
    ).catch(() => null);

    // Poll status periodically (also covers a missed event).
    const interval = setInterval(() => {
      if (mounted) void refreshStatus();
    }, 1000);

    // Update clock for elapsed time display
    const tickInterval = setInterval(() => {
      if (mounted) setNow(Date.now());
    }, 1000);

    return () => {
      mounted = false;
      void unlistenLog.then(fn => fn?.());
      void unlistenProgress.then(fn => fn?.());
      clearInterval(interval);
      clearInterval(tickInterval);
      if (successTimeoutRef.current) {
        window.clearTimeout(successTimeoutRef.current);
        successTimeoutRef.current = null;
      }
    };
  }, [applyStatus, finishStartup, onComplete, refreshStatus]);

  const providers = orchestratorStatus?.providers ?? [];
  const progress = computeStartupProgress(orchestratorStatus);
  const currentProvider = orchestratorStatus?.currentProvider;

  // Track initialization start time and active provider start time using refs (no re-render)
  if (!initializationStartedRef.current && providers.length > 0) {
    initializationStartedRef.current = true;
    setInitializationStartTime(Date.now());
  }

  if (
    providers.length > 0 &&
    currentProvider &&
    lastSeenCurrentProvider.current !== currentProvider
  ) {
    lastSeenCurrentProvider.current = currentProvider;
    setActiveProviderStartTime(Date.now());
  }

  // Find the current provider info
  const currentProviderInfo = currentProvider
    ? providers.find(p => p.providerId === currentProvider)
    : null;

  // Compute elapsed time
  const totalElapsedMs = initializationStartTime ? now - initializationStartTime : 0;
  const activeElapsedMs = activeProviderStartTime ? now - activeProviderStartTime : totalElapsedMs;

  if (showSuccess) {
    return (
      <div className="startup-screen startup-screen--success-active">
        <div className="startup-screen__bg" />
        <div className="startup-screen__perspective" aria-hidden="true">
          <div className="startup-screen__grid" />
          <div className="startup-screen__ambient">
            <span className="ambient-orb ambient-orb--a" />
            <span className="ambient-orb ambient-orb--b" />
            <span className="ambient-orb ambient-orb--c" />
          </div>
        </div>
        <div className="startup-screen__content">
          <div className="startup-screen__success">
            <div className="startup-screen__success-icon" aria-hidden="true">
              <span className="success-check">✓</span>
            </div>
            <h2>NEXORA</h2>
            <h3>STUDIO READY</h3>
            <p>Your creative environment is ready.</p>
            {startupBudgetText(progress) && (
              <p className="startup-screen__budget">{startupBudgetText(progress)}</p>
            )}
            {progress.backgroundProviders.length > 0 && (
              <p className="startup-screen__note" role="status">
                {progress.backgroundProviders.length} engine
                {progress.backgroundProviders.length === 1 ? " is" : "s are"} still checking in
                the background — you can start working now.
              </p>
            )}
            {progress.failedCount > 0 && (
              <p className="startup-screen__warning" role="status">
                {progress.failedCount} engine{progress.failedCount === 1 ? "" : "s"} need
                {progress.failedCount === 1 ? "s" : ""} attention — open the studio to see what
                failed and retry it.
              </p>
            )}
            <button
              type="button"
              className="btn btn--primary btn--lg startup-screen__enter"
              onClick={onComplete}
            >
              Enter Studio
            </button>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="startup-screen">
      <div className="startup-screen__bg" />
      <div className="startup-screen__perspective" aria-hidden="true">
        <div className="startup-screen__grid" />
        <div className="startup-screen__ambient">
          <span className="ambient-orb ambient-orb--a" />
          <span className="ambient-orb ambient-orb--b" />
          <span className="ambient-orb ambient-orb--c" />
        </div>
      </div>
      <div className="startup-screen__content">
        <div className="startup-screen__hero" aria-hidden="true">
          <div className="startup-screen__core">
            <span className="core-ring core-ring--1" />
            <span className="core-ring core-ring--2" />
            <span className="core-ring core-ring--3" />
            <span className="core-particle core-particle--1" />
            <span className="core-particle core-particle--2" />
            <span className="core-particle core-particle--3" />
            <span className="core-particle core-particle--4" />
            <span className="core-sweep" />
          </div>
          <div className="startup-screen__logo">N</div>
        </div>
        
        <div className="startup-screen__brand">
          <h1>NEXORA</h1>
          <p>GAMING / CREATIVE STUDIO</p>
        </div>

        <div className="startup-screen__status">
          <div className="startup-screen__status-title">SYSTEM INITIALIZATION</div>
          
          <div className="startup-screen__providers">
            {providers.length > 0 ? (
              providers.map((provider) => (
                <div 
                  key={provider.providerId}
                  className={`startup-provider ${providerRowClass(provider.state)}`}
                >
                  <div className="startup-provider__icon">
                    {getProviderIcon(provider.providerId)}
                  </div>
                  <div className="startup-provider__info">
                    <div className="startup-provider__name">{provider.displayName}</div>
                    <div className="startup-provider__status">
                      {providerStatusText(provider.state, provider.error, provider.background)}
                      {provider.elapsedMs > 0 && (
                        <span className="startup-provider__elapsed">
                          {" · "}{formatElapsed(provider.elapsedMs)}
                        </span>
                      )}
                    </div>
                  </div>
                  {provider.background && (
                    <span className="startup-provider__background">BACKGROUND</span>
                  )}
                  <span className={`badge ${getStateClass(provider.state)}`}>
                    {startupStateLabel(provider.state)}
                  </span>
                </div>
              ))
            ) : (
              <div className="startup-provider startup-provider--pending">
                <div className="startup-provider__icon">N</div>
                <div className="startup-provider__info">
                  <div className="startup-provider__name">Provider queue</div>
                  <div className="startup-provider__status">Waiting for orchestrator status...</div>
                </div>
                <span className="badge badge--neutral">QUEUED</span>
              </div>
            )}
          </div>
        </div>

        <div className="startup-screen__progress">
          <div className="startup-screen__progress-bar">
            <div 
              className="startup-screen__progress-fill" 
              style={{ width: `${progress.percent}%` }}
            />
          </div>
          <div className="startup-screen__progress-text">
            <span className="startup-screen__progress-percent">
              {progress.percent}%
            </span>
            <span className="startup-screen__progress-divider">·</span>
            <span>{startupStatusText(progress)}</span>
            {totalElapsedMs > 0 && (
              <>
                <span className="startup-screen__progress-divider">·</span>
                <span className="startup-screen__progress-time">
                  {formatElapsed(totalElapsedMs)} elapsed
                </span>
              </>
            )}
            {currentProviderInfo && (
              <>
                <span className="startup-screen__progress-divider">·</span>
                <span className="startup-screen__progress-status">
                  {startupStateLabel(currentProviderInfo.state)}
                </span>
              </>
            )}
          </div>
          {startupBudgetText(progress) && (
            <div className="startup-screen__budget">{startupBudgetText(progress)}</div>
          )}
        </div>

        {currentProviderInfo && (
          <div className="startup-screen__current" aria-live="polite">
            <div className="startup-screen__current-label">CURRENT ENGINE</div>
            <div className="startup-screen__current-name">
              {currentProviderInfo.displayName}
            </div>
            <div className="startup-screen__current-detail">
              {currentProviderInfo.state === "starting" && "Launching service..."}
              {currentProviderInfo.state === "initializing" && "Initializing creative engine..."}
              {currentProviderInfo.state === "health_checking" && "Checking service health..."}
              {currentProviderInfo.state === "queued" && "Waiting in queue..."}
              {currentProviderInfo.state === "ready" && "Ready"}
              {currentProviderInfo.state === "failed" && (currentProviderInfo.error || "Failed to start")}
              {activeElapsedMs > 0 && (
                <span className="startup-screen__current-elapsed">
                  {" · "}{formatElapsed(activeElapsedMs)} elapsed
                </span>
              )}
            </div>
          </div>
        )}

        {!currentProviderInfo && providers.length > 0 && (
          <div className="startup-screen__message">
            {progress.failedCount > 0
              ? "Some engines need attention — open the studio to see what happened."
              : "Preparing your creative workspace..."}
          </div>
        )}

        {/* Escape hatch only while something is genuinely still initializing;
            normal startup never requires it. */}
        {!progress.complete && (
          <button className="btn btn--ghost" type="button" onClick={onContinueToStudio}>
            Continue to studio · engines can finish in the background
          </button>
        )}
        <button 
          className="startup-screen__log-toggle"
          onClick={() => setShowLog(!showLog)}
        >
          <span className="startup-screen__log-toggle-icon">{showLog ? "−" : "+"}</span>
          <span>{showLog ? "Hide" : "View"} Initialization Log ({initLog.length} entries)</span>
        </button>

        {showLog && (
          <div className="startup-screen__log">
            {initLog.length > 0 ? (
              initLog.map((entry, index) => (
                <div key={index} className={`startup-log-entry startup-log-entry--${entry.level}`}>
                  <span className="startup-log-entry__time">{formatTime(entry.timestamp)}</span>
                  <span className="startup-log-entry__message">{entry.message}</span>
                </div>
              ))
            ) : (
              <div className="startup-log-entry">
                <span className="startup-log-entry__time">--:--:--</span>
                <span className="startup-log-entry__message">Waiting for initialization events...</span>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
