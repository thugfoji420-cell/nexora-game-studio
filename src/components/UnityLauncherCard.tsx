import { useState } from "react";
import {
  openUnityProject,
  presentCodeWorkspaceError,
  verifyUnityCompile,
} from "../services/codeWorkspace";
import type { UnityOpenReport, UnityVerifyReport } from "../services/codeWorkspace";

/** Where the one-click flow is right now. */
export type LaunchPhase = "idle" | "checking" | "opening" | "done" | "error";

/** The two backend calls the launcher drives — injectable for tests. */
export interface LaunchDeps {
  verify: () => Promise<UnityVerifyReport>;
  open: () => Promise<UnityOpenReport>;
}

/** What the one-click flow found. */
export interface LaunchOutcome {
  /** The compile verdict (null when the check itself could not run). */
  verdict: UnityVerifyReport | null;
  checkError: string | null;
  opened: UnityOpenReport | null;
}

/**
 * The one-click flow: the batchmode compile check runs FIRST — once the
 * Editor has the project open it locks it, so no fresh compile can run
 * after — then the launch follows. Compile errors never block the launch:
 * the Editor is where the user reads the console and presses Play. Only a
 * failed launch is an error.
 */
export async function runUnityLaunch(
  deps: LaunchDeps,
  onProgress: (phase: LaunchPhase, note: string) => void,
): Promise<LaunchOutcome> {
  onProgress(
    "checking",
    "Running the batchmode compile check first — the Editor locks the project once it opens (first import can take a few minutes)…",
  );
  let verdict: UnityVerifyReport | null = null;
  let checkError: string | null = null;
  try {
    verdict = await deps.verify();
  } catch (error) {
    checkError = presentCodeWorkspaceError(error);
  }
  onProgress("opening", "Opening the project in the Unity Editor…");
  const opened = await deps.open();
  onProgress("done", opened.detail);
  return { verdict, checkError, opened };
}

/** One-line compile verdict for the launcher panel. */
export function formatCompileVerdict(
  verdict: UnityVerifyReport | null,
  checkError: string | null,
): string {
  if (!verdict) return `⚠ compile check unavailable — ${checkError ?? "unknown error"}`;
  return verdict.errors.length === 0 ? `✓ ${verdict.detail}` : `⚠ ${verdict.detail}`;
}

/** One-line launch outcome for the launcher panel — the backend already
 *  words `detail` for the outcome (launched vs focused). */
export function formatLaunchDetail(opened: UnityOpenReport): string {
  return `🎮 ${opened.detail}`;
}

/** The one-click "Open in Unity" launcher card: button + live status. */
export function UnityLauncherCard({ projectRoot }: { projectRoot: string }) {
  const [phase, setPhase] = useState<LaunchPhase>("idle");
  const [note, setNote] = useState("");
  const [outcome, setOutcome] = useState<LaunchOutcome | null>(null);
  const busy = phase === "checking" || phase === "opening";

  const launch = async () => {
    setPhase("checking");
    setOutcome(null);
    try {
      const result = await runUnityLaunch(
        { verify: verifyUnityCompile, open: openUnityProject },
        (nextPhase, nextNote) => {
          setPhase(nextPhase);
          setNote(nextNote);
        },
      );
      setOutcome(result);
    } catch (error) {
      setPhase("error");
      setNote(presentCodeWorkspaceError(error));
    }
  };

  return (
    <div className="unity-launch">
      <div className="unity-launch__root">{projectRoot}</div>
      <div className="studio-chat-card__actions">
        <button className="btn btn--primary" type="button" disabled={busy} onClick={() => void launch()}>
          {phase === "checking"
            ? "🔍 Compile check…"
            : phase === "opening"
              ? "🎮 Opening Unity…"
              : "🚀 Open in Unity"}
        </button>
      </div>
      {busy && <div className="unity-launch__status">{note}</div>}
      {phase === "error" && <div className="studio-chat-card__error">{note}</div>}
      {phase === "done" && outcome && (
        <>
          <div className="unity-launch__status">{formatCompileVerdict(outcome.verdict, outcome.checkError)}</div>
          {outcome.verdict && outcome.verdict.errors.length > 0 && (
            <pre className="unity-launch__log">{outcome.verdict.output}</pre>
          )}
          {outcome.opened && (
            <div className="studio-chat-card__ok">{formatLaunchDetail(outcome.opened)}</div>
          )}
        </>
      )}
    </div>
  );
}
