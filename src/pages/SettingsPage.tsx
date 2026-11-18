import { useEffect, useState } from "react";
import type { AppSettings, CommandExecutionMode } from "../types/core";
import { getSkipRuntimeStartup, setSkipRuntimeStartup } from "../services/core";

interface SettingsPageProps {
  settings: AppSettings;
  saving: boolean;
  message: string;
  onChange: (next: AppSettings) => void;
  /** Per-project self-edit opt-out; null = no project open. */
  projectAutoSelfEdit: boolean | null;
  onProjectSelfEditToggle: (enabled: boolean) => Promise<boolean>;
}

export function SettingsPage({ settings, saving, message, onChange, projectAutoSelfEdit, onProjectSelfEditToggle }: SettingsPageProps) {
  const [skipRuntimeStartup, setSkipRuntimeStartupLocal] = useState(false);
  const [saveMessage, setSaveMessage] = useState(message);
  const trustedCommands = settings.commandExecution?.trustedCommands ?? [];

  useEffect(() => {
    getSkipRuntimeStartup().then(setSkipRuntimeStartupLocal).catch(console.error);
  }, []);

  const handleSelfEditToggle = async (enabled: boolean) => {
    setSaveMessage("Saving...");
    const ok = await onProjectSelfEditToggle(enabled);
    setSaveMessage(
      ok
        ? "Saved \u2014 the self-edit preference is stored in this project."
        : "Failed to save the self-edit preference.",
    );
  };

  const handleSkipRuntimeChange = async (enabled: boolean) => {
    setSkipRuntimeStartupLocal(enabled);
    setSaveMessage("Saving...");
    try {
      await setSkipRuntimeStartup(enabled);
      setSaveMessage("Startup preference saved.");
    } catch {
      setSaveMessage("Failed to save startup preference.");
    }
  };

  return (
    <section className="settings-card">
      <div className="setting-row">
        <div><strong>Interface theme</strong><p>Use Nexora dark styling or follow the system preference.</p></div>
        <select value={settings.theme} onChange={(event) => onChange({ ...settings, theme: event.target.value as AppSettings["theme"] })}>
          <option value="dark">Nexora dark</option>
          <option value="system">System</option>
        </select>
      </div>
      <div className="setting-row">
        <div><strong>Compact sidebar</strong><p>Reduce navigation width for smaller workspaces.</p></div>
        <button className={settings.compactSidebar ? "toggle toggle--on" : "toggle"} onClick={() => onChange({ ...settings, compactSidebar: !settings.compactSidebar })} type="button" aria-pressed={settings.compactSidebar}><span /></button>
      </div>
      <div className="setting-row setting-row--locked">
        <div><strong>Telemetry</strong><p>No usage or project data leaves this device.</p></div>
        <span className="locked-value">OFF</span>
      </div>
      <div className="setting-row">
        <div><strong>Skip AI runtime startup on launch</strong><p>When enabled, Nexora will not automatically start Hunyuan3D or Stable Diffusion servers on launch. You can start them manually from the Providers page.</p></div>
        <label className="toggle-label">
          <input
            type="checkbox"
            checked={skipRuntimeStartup}
            onChange={(event) => handleSkipRuntimeChange(event.target.checked)}
          />
          <span className="toggle-slider" />
        </label>
      </div>
      <div className="setting-row">
        <div><strong>Command execution</strong><p>When the agent wants to run a terminal command (build, test, lint), Nexora asks first — Allow this time, Always allow, or Deny — like Codex or Antigravity. “Always allow” trusts commands by program name (for example npm). Commands only run inside the open project.</p></div>
        <select
          value={settings.commandExecution?.mode ?? "ask"}
          onChange={(event) => onChange({
            ...settings,
            commandExecution: {
              mode: event.target.value as CommandExecutionMode,
              trustedCommands,
            },
          })}
        >
          <option value="ask">Ask before every command</option>
          <option value="always">Always allow (no prompt)</option>
          <option value="off">Disabled</option>
        </select>
      </div>
      <div className="setting-row">
        <div><strong>Auto-fix failing checks</strong><p>When a code run leaves Build, Test or Lint red, the self-fix loop starts itself — git checkpoint, fix run, re-checks, one-click rollback — instead of waiting for the Fix button in chat. Turn it off to approve every fix run from the chat card.</p></div>
        <button
          className={settings.autopilot.autoSelfFix ? "toggle toggle--on" : "toggle"}
          onClick={() => onChange({
            ...settings,
            autopilot: { ...settings.autopilot, autoSelfFix: !settings.autopilot.autoSelfFix },
          })}
          type="button"
          aria-pressed={settings.autopilot.autoSelfFix}
        ><span /></button>
      </div>
      <div className="setting-row">
        <div><strong>Allow self-editing in this repo</strong><p>Per-project opt-out, stored in the project itself: turn it off and the code agent will never change files here \u2014 the automatic self-fix loop stays off even when \u201cAuto-fix failing checks\u201d is on, and the Fix card disappears.</p></div>
        {projectAutoSelfEdit === null ? (
          <span style={{ color: "#9ca3af", fontSize: 12.5 }}>open a project to set this</span>
        ) : (
          <button
            className={projectAutoSelfEdit ? "toggle toggle--on" : "toggle"}
            onClick={() => void handleSelfEditToggle(!projectAutoSelfEdit)}
            type="button"
            aria-pressed={projectAutoSelfEdit}
          ><span /></button>
        )}
      </div>
      {trustedCommands.length > 0 && (
        <div className="setting-row">
          <div><strong>Always-allowed commands</strong><p>These program names run without asking. Remove one to make it ask again.</p></div>
          <div className="command-trust-list">
            {trustedCommands.map((key) => (
              <button
                key={key}
                type="button"
                className="command-trust-chip"
                onClick={() => onChange({
                  ...settings,
                  commandExecution: {
                    mode: settings.commandExecution?.mode ?? "ask",
                    trustedCommands: trustedCommands.filter((k) => k !== key),
                  },
                })}
              >
                {key} ✕
              </button>
            ))}
          </div>
        </div>
      )}
      <div className="setting-row">
        <div><strong>Cloud prompt execution</strong><p>Off by default. Local engines (A1111, ComfyUI, Hunyuan3D) stay first and nothing is sent to a cloud provider until you allow it. Automatic routing that enforces this arrives with the next phase; today the switch only records your choice.</p></div>
        <button
          className={settings.cloudExecutionConsent ? "toggle toggle--on" : "toggle"}
          onClick={() => onChange({ ...settings, cloudExecutionConsent: !(settings.cloudExecutionConsent ?? false) })}
          type="button"
          aria-pressed={settings.cloudExecutionConsent ?? false}
        ><span /></button>
      </div>
      <div className="setting-row">
        <div><strong>Capability availability ladder</strong><p>Shows configured → reachable → authenticated → tested for each provider, with the evidence behind the stage. Off by default; the standard provider status is unchanged while it is off.</p></div>
        <button
          className={settings.capabilityStatusV2 ? "toggle toggle--on" : "toggle"}
          onClick={() => onChange({ ...settings, capabilityStatusV2: !(settings.capabilityStatusV2 ?? false) })}
          type="button"
          aria-pressed={settings.capabilityStatusV2 ?? false}
        ><span /></button>
      </div>
      <div className="setting-row">
        <div><strong>Idle engine timeout</strong><p>Minutes an idle engine Nexora started (Automatic1111, Hunyuan3D or ComfyUI) may stay resident before Nexora stops it to free memory. 0 keeps engines running. A service started outside Nexora, and any engine with a job in progress, is never stopped.</p></div>
        <input
          aria-label="Idle engine timeout in minutes"
          type="number"
          min={0}
          max={1440}
          value={settings.engineIdleTimeoutMinutes ?? 30}
          onChange={(event) => {
            const minutes = Number(event.target.value);
            onChange({
              ...settings,
              engineIdleTimeoutMinutes: Number.isFinite(minutes)
                ? Math.min(1440, Math.max(0, Math.round(minutes)))
                : 30,
            });
          }}
        />
      </div>
      <div className="save-state">{saving ? "Saving locally..." : saveMessage}</div>
    </section>
  );
}
