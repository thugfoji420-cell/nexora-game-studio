import { useEffect, useState } from "react";

import { loadSettings, saveRoutingPreferences } from "../services/core";
import { listProviders } from "../services/providers";
import {
  ROUTING_TASKS,
  presentRoutingError,
  routingPreferenceEffectLine,
  routingPreferenceKindLabel,
  routingPreferenceScopeLabel,
  routingPreferencesSummaryLine,
} from "../services/routing";
import type {
  RoutingPreferenceEntry,
  RoutingPreferenceKind,
  RoutingTaskCategory,
} from "../types/routing";

/**
 * Phase 2A.22 — explicit routing preferences.
 *
 * Everything here is the user's own statement, saved to the settings file:
 * nothing is inferred, nothing is learned, and nothing changes unless the user
 * presses a button. Soft preferences ("prefer") only break ties between
 * candidates that are already eligible; hard exclusions ("avoid") remove a
 * candidate from ranking and are reported as not usable.
 *
 * The section is intentionally independent of the quality report, so a user
 * with no project open can still configure preferences.
 */

/** Only a task the router actually decides can carry a preference scope. This
 * mirrors `TaskCategory::implemented` on the Rust side (image to image, chat and
 * coding are not routed yet, so the backend rejects those scopes). */
export const PREFERENCE_TASKS = ROUTING_TASKS.filter(
  (task) => task.value !== "image_to_image",
);

export const PREFERENCE_KINDS: RoutingPreferenceKind[] = [
  "prefer_provider",
  "avoid_provider",
  "prefer_model",
  "avoid_model",
];

/** Hard exclusions are the two avoid_* kinds. */
export const isExclusionKind = (kind: RoutingPreferenceKind): boolean =>
  kind.startsWith("avoid");

const isProviderKind = (kind: RoutingPreferenceKind): boolean =>
  kind.endsWith("_provider");

const sameScope = (
  left: RoutingPreferenceEntry,
  right: RoutingPreferenceEntry,
): boolean => (left.task ?? null) === (right.task ?? null);

/**
 * Client-side mirror of the Rust validation so the user sees the problem
 * before a save round-trip. The backend validates again and is authoritative.
 */
export const preferenceDraftError = (
  entries: RoutingPreferenceEntry[],
  draft: RoutingPreferenceEntry,
): string | null => {
  const target = draft.target.trim();
  if (!target) return "Enter a provider or model identifier.";
  for (const entry of entries) {
    const sameTarget =
      entry.target.trim().toLowerCase() === target.toLowerCase() &&
      isProviderKind(entry.kind) === isProviderKind(draft.kind) &&
      sameScope(entry, draft);
    if (!sameTarget) continue;
    if (entry.kind === draft.kind) {
      return `${target} is already configured for that scope.`;
    }
    return `${target} is both preferred and excluded for the same scope; remove one first.`;
  }
  return null;
};

export const addPreferenceEntry = (
  entries: RoutingPreferenceEntry[],
  draft: RoutingPreferenceEntry,
): RoutingPreferenceEntry[] => [...entries, draft];

export const removePreferenceEntry = (
  entries: RoutingPreferenceEntry[],
  index: number,
): RoutingPreferenceEntry[] => entries.filter((_, position) => position !== index);

export function RoutingPreferencesSection() {
  const [entries, setEntries] = useState<RoutingPreferenceEntry[]>([]);
  const [providers, setProviders] = useState<string[]>([]);
  const [kind, setKind] = useState<RoutingPreferenceKind>("prefer_provider");
  const [target, setTarget] = useState("");
  const [task, setTask] = useState<RoutingTaskCategory | "">("");
  const [error, setError] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [status, setStatus] = useState<"loading" | "idle" | "saving" | "saved">(
    "loading",
  );

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const settings = await loadSettings();
        if (cancelled) return;
        setEntries(settings.routingPreferences?.entries ?? []);
        setStatus("idle");
      } catch (reason) {
        if (cancelled) return;
        setLoadError(presentRoutingError(reason));
        setStatus("idle");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void listProviders()
      .then((views) => {
        if (cancelled) return;
        setProviders(views.map((view) => view.manifest.providerId).sort());
      })
      .catch(() => {
        // No provider list is not an error to shout about: the identifier can
        // still be typed, and nothing is invented to fill the suggestions.
        if (!cancelled) setProviders([]);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const persist = async (next: RoutingPreferenceEntry[]) => {
    setStatus("saving");
    setError(null);
    try {
      const stored = await saveRoutingPreferences({ entries: next });
      setEntries(stored.entries);
      setStatus("saved");
    } catch (reason) {
      setError(presentRoutingError(reason));
      setStatus("idle");
    }
  };

  const add = async () => {
    const draft: RoutingPreferenceEntry = {
      kind,
      target: target.trim(),
      task: task === "" ? null : task,
    };
    const problem = preferenceDraftError(entries, draft);
    if (problem) {
      setError(problem);
      return;
    }
    if (
      isExclusionKind(draft.kind) &&
      !window.confirm(
        `Exclude ${draft.target} from ${routingPreferenceScopeLabel(draft.task)}? ` +
          "A candidate that is excluded is never chosen for that scope, even if it is the only one left.",
      )
    ) {
      return;
    }
    await persist(addPreferenceEntry(entries, draft));
    setTarget("");
  };

  const remove = async (index: number) => {
    await persist(removePreferenceEntry(entries, index));
  };

  const reset = async () => {
    if (
      !window.confirm(
        "Remove every routing preference? Routing returns to its default behaviour.",
      )
    ) {
      return;
    }
    await persist([]);
  };

  return (
    <div className="smart-routing__list">
      <div className="panel-label">ROUTING PREFERENCES</div>
      <p className="smart-routing__line">USER CONFIGURED · EXPLICIT ONLY · NEVER LEARNED</p>
      <p className="smart-routing__line">{routingPreferencesSummaryLine({ entries })}</p>
      {loadError && (
        <p className="smart-routing__line smart-routing__line--unknown">
          Your saved preferences could not be loaded: {loadError}
        </p>
      )}
      {entries.length > 0 && (
        <div className="smart-routing__list">
          {entries.map((entry, index) => (
            <div
              className={
                isExclusionKind(entry.kind)
                  ? "smart-routing__candidate smart-routing__candidate--blocked"
                  : "smart-routing__candidate"
              }
              key={`${entry.kind}:${entry.target}:${entry.task ?? "all"}`}
            >
              <strong>{routingPreferenceKindLabel(entry.kind)}</strong>
              <span className="smart-routing__meta">
                {" · "}
                {entry.target} · {routingPreferenceScopeLabel(entry.task)}
              </span>
              <p className="smart-routing__line">
                {routingPreferenceEffectLine(entry.kind)}
              </p>
              <div className="smart-routing__actions">
                <button
                  className="btn btn--secondary"
                  type="button"
                  disabled={status === "saving"}
                  onClick={() => void remove(index)}
                >
                  Remove
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
      <div className="smart-routing__actions">
        <select
          aria-label="Preference type"
          value={kind}
          onChange={(event) =>
            setKind(event.target.value as RoutingPreferenceKind)
          }
        >
          {PREFERENCE_KINDS.map((option) => (
            <option key={option} value={option}>
              {routingPreferenceKindLabel(option)}
            </option>
          ))}
        </select>
        <input
          aria-label="Provider or model identifier"
          list="routing-preference-providers"
          placeholder="provider or model id"
          value={target}
          onChange={(event) => {
            setTarget(event.target.value);
            setError(null);
            setStatus("idle");
          }}
        />
        <datalist id="routing-preference-providers">
          {providers.map((providerId) => (
            <option key={providerId} value={providerId} />
          ))}
        </datalist>
        <select
          aria-label="Task scope"
          value={task}
          onChange={(event) =>
            setTask(event.target.value as RoutingTaskCategory | "")
          }
        >
          <option value="">Every task</option>
          {PREFERENCE_TASKS.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>
        <button
          className="btn btn--primary"
          type="button"
          disabled={status === "saving" || !target.trim()}
          onClick={() => void add()}
        >
          Add preference
        </button>
        <button
          className="btn btn--secondary"
          type="button"
          disabled={status === "saving" || entries.length === 0}
          onClick={() => void reset()}
        >
          Reset all
        </button>
      </div>
      {error && <p className="smart-routing__error">{error}</p>}
      {status === "saving" && <p className="smart-routing__line">Saving…</p>}
      {status === "saved" && (
        <p className="smart-routing__line">Saved to your settings.</p>
      )}
      {entries.length === 0 && (
        <p className="smart-routing__line">{routingPreferenceEffectLine(kind)}</p>
      )}
      {providers.length > 0 && (
        <p className="smart-routing__line smart-routing__line--unknown">
          Known provider ids: {providers.join(" · ")}
        </p>
      )}
      <p className="smart-routing__line smart-routing__line--unknown">
        A preference never adds a candidate: a preferred provider or model still
        has to be enabled, compatible, available and admitted before it can be
        chosen, and an excluded one is never run in its place.
      </p>
    </div>
  );
}
