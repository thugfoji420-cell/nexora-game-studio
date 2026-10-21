import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  alwaysAllowLabel,
  commandExecutionHint,
  COMMAND_APPROVAL_EVENT,
  resolveCommandApproval,
  type CommandApprovalRequest,
} from "../services/commandExecution";
import {
  detectProjectType,
  listProjectFiles,
  presentCodeWorkspaceError,
  readProjectFile,
  runProjectCommand,
  writeProjectFile,
  type CommandRunResult,
  type ProjectTypeInfo,
} from "../services/codeWorkspace";
import {
  listMaintenanceCheckpoints,
  rollbackToCheckpoint,
  type MaintenanceCheckpoint,
} from "../services/maintenance";
import type { AppSettings } from "../types/core";

const isNoProjectError = (error: unknown): boolean =>
  presentCodeWorkspaceError(error).toLowerCase().includes("no project");

/** One-line result summary for the output console header. */
export function commandResultLine(result: CommandRunResult): string {
  if (result.spawnError) return `failed to start — ${result.spawnError}`;
  const exit = result.exitCode === null ? "no exit code" : `exit code ${result.exitCode}`;
  return `${exit} · ${(result.durationMs / 1000).toFixed(1)}s${result.timedOut ? " · timed out" : ""}`;
}

/** Confirm text for a Restore click. `maintenance_rollback` hard-resets the
 *  project and removes files added after the checkpoint, so the prompt names
 *  the exact checkpoint and what the reset discards. */
export function checkpointRestorePrompt(checkpoint: MaintenanceCheckpoint): string {
  const label = checkpoint.label ? ` — ${checkpoint.label}` : "";
  return (
    `Restore checkpoint ${checkpoint.sha.slice(0, 8)}${label}? ` +
    "The project is hard-reset to that checkpoint and files added after it are removed — changes made after it (including unsaved edits) are lost."
  );
}

export function CodeStudioPage({ settings }: { settings?: AppSettings | null }) {
  const [files, setFiles] = useState<string[]>([]);
  const [filter, setFilter] = useState("");
  const [typeInfo, setTypeInfo] = useState<ProjectTypeInfo | null>(null);
  const [activeFile, setActiveFile] = useState<string | null>(null);
  const [content, setContent] = useState("");
  const [savedContent, setSavedContent] = useState("");
  const [loading, setLoading] = useState(true);
  const [noProject, setNoProject] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [running, setRunning] = useState(false);
  const [output, setOutput] = useState<CommandRunResult | null>(null);
  const [runError, setRunError] = useState("");
  const [approval, setApproval] = useState<CommandApprovalRequest | null>(null);
  const [customCommand, setCustomCommand] = useState("");
  const [saving, setSaving] = useState(false);
  const runInFlight = useRef(false);
  const [checkpoints, setCheckpoints] = useState<MaintenanceCheckpoint[]>([]);
  const [checkpointsLoading, setCheckpointsLoading] = useState(false);
  const [checkpointsError, setCheckpointsError] = useState("");
  const [restoringSha, setRestoringSha] = useState<string | null>(null);

  const dirty = content !== savedContent;

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const [nextFiles, nextType] = await Promise.all([listProjectFiles(), detectProjectType()]);
      setFiles(nextFiles);
      setTypeInfo(nextType);
      setNoProject(false);
      setError("");
    } catch (err) {
      if (isNoProjectError(err)) {
        setNoProject(true);
        setFiles([]);
        setTypeInfo(null);
        setError("");
      } else {
        setError(presentCodeWorkspaceError(err));
      }
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // Maintenance checkpoints: the self-fix loop records one before every fix
  // run; this panel is the history with one-click restore. Purely
  // informational — a fetch failure never blocks editing.
  const refreshCheckpoints = useCallback(async () => {
    setCheckpointsLoading(true);
    try {
      setCheckpoints(await listMaintenanceCheckpoints());
      setCheckpointsError("");
    } catch (err) {
      setCheckpointsError(presentCodeWorkspaceError(err));
    } finally {
      setCheckpointsLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshCheckpoints();
  }, [refreshCheckpoints]);

  /** Restore a checkpoint: hard-reset (the backend only ever resets to its own
   *  checkpoint commits), then reload the tree and the open file so the panel
   *  shows the restored state immediately. */
  const restoreCheckpoint = async (checkpoint: MaintenanceCheckpoint) => {
    if (restoringSha) return;
    if (!window.confirm(checkpointRestorePrompt(checkpoint))) return;
    setRestoringSha(checkpoint.sha);
    setCheckpointsError("");
    try {
      const result = await rollbackToCheckpoint(checkpoint.sha);
      if (result.restored) setStatus(result.detail);
      else setCheckpointsError(result.detail);
      await refresh();
      if (activeFile) {
        try {
          const text = await readProjectFile(activeFile);
          setContent(text);
          setSavedContent(text);
        } catch {
          // The file did not exist at the checkpoint — close it.
          setActiveFile(null);
          setContent("");
          setSavedContent("");
        }
      }
      await refreshCheckpoints();
    } catch (err) {
      setCheckpointsError(presentCodeWorkspaceError(err));
    } finally {
      setRestoringSha(null);
    }
  };

  // Approval round-trip: the backend emits COMMAND_APPROVAL_EVENT while a run
  // waits for the user; only this page is mounted while Code Studio is active,
  // so this listener owns the prompt. Anything unexpected resolves to Deny on
  // the backend via timeout.
  useEffect(() => {
    const unlistenPromise = listen<CommandApprovalRequest>(COMMAND_APPROVAL_EVENT, (event) => {
      if (runInFlight.current) setApproval(event.payload);
    });
    return () => {
      unlistenPromise.then((unlisten) => unlisten()).catch(() => undefined);
    };
  }, []);

  const decideApproval = (decision: "once" | "always" | "deny") => {
    if (!approval) return;
    void resolveCommandApproval(approval.requestId, decision).catch(() => undefined);
    setApproval(null);
  };

  const openFile = async (relPath: string) => {
    if (relPath === activeFile) return;
    if (dirty && !window.confirm("Discard unsaved changes to the current file?")) return;
    setStatus("");
    try {
      const text = await readProjectFile(relPath);
      setActiveFile(relPath);
      setContent(text);
      setSavedContent(text);
      setError("");
    } catch (err) {
      setError(presentCodeWorkspaceError(err));
    }
  };

  const save = async () => {
    if (!activeFile || !dirty || saving) return;
    setSaving(true);
    setStatus("");
    try {
      await writeProjectFile(activeFile, content);
      setSavedContent(content);
      setStatus(`Saved ${activeFile}`);
    } catch (err) {
      setError(presentCodeWorkspaceError(err));
    } finally {
      setSaving(false);
    }
  };

  // Ctrl+S saves the open file.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
        event.preventDefault();
        void save();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });

  const run = async (command: string) => {
    const trimmed = command.trim();
    if (!trimmed || runInFlight.current) return;
    runInFlight.current = true;
    setRunning(true);
    setOutput(null);
    setRunError("");
    setApproval(null);
    try {
      const result = await runProjectCommand(trimmed);
      setOutput(result);
    } catch (err) {
      setRunError(presentCodeWorkspaceError(err));
    } finally {
      runInFlight.current = false;
      setRunning(false);
      setApproval(null);
    }
  };

  const visibleFiles = useMemo(() => {
    const needle = filter.trim().toLowerCase();
    return needle ? files.filter((f) => f.toLowerCase().includes(needle)) : files;
  }, [files, filter]);

  if (noProject) {
    return (
      <section className="code-studio">
        <div className="health-line">
          <span className="status-dot status-dot--warning" />
          <div>
            <strong>No project open</strong>
            <p>Open a project first — the Code Studio edits and builds whatever project is open.</p>
          </div>
        </div>
      </section>
    );
  }

  return (
    <section className="code-studio">
      <div className="code-studio__toolbar">
        <div className="code-studio__kinds">
          {typeInfo && typeInfo.kinds.length > 0 ? (
            typeInfo.kinds.map((kind) => (
              <span key={kind} className="code-studio__kind">{kind}</span>
            ))
          ) : (
            <span className="code-studio__kind code-studio__kind--muted">no known project type</span>
          )}
          <span className="code-studio__policy">{commandExecutionHint(settings?.commandExecution)}</span>
        </div>
        <div className="code-studio__actions">
          <button type="button" className="btn" onClick={() => void refresh()} disabled={loading}>
            {loading ? "Refreshing…" : "Refresh"}
          </button>
          <button
            type="button"
            className="btn btn--primary"
            onClick={() => void save()}
            disabled={!activeFile || !dirty || saving}
          >
            {saving ? "Saving…" : "Save"}
          </button>
        </div>
      </div>

      {status && <p className="code-studio__status">{status}</p>}
      {error && <p className="code-studio__status code-studio__status--error">{error}</p>}

      <div className="code-studio__main">
        <aside className="code-studio__tree">
          <input
            className="code-studio__filter"
            placeholder="Filter files…"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
            aria-label="Filter files"
          />
          <div className="code-studio__files" role="listbox" aria-label="Project files">
            {visibleFiles.length === 0 ? (
              <p className="muted">{loading ? "Loading…" : "No files match."}</p>
            ) : (
              visibleFiles.map((relPath) => (
                <button
                  key={relPath}
                  type="button"
                  role="option"
                  aria-selected={relPath === activeFile}
                  className={`code-studio__file ${relPath === activeFile ? "code-studio__file--active" : ""}`}
                  onClick={() => void openFile(relPath)}
                  title={relPath}
                >
                  {relPath}
                </button>
              ))
            )}
          </div>
        </aside>

        <div className="code-studio__editor">
          <div className="code-studio__editor-head">
            <code>{activeFile ?? "No file open — pick one from the list"}</code>
            {dirty && <span className="code-studio__dirty">unsaved</span>}
          </div>
          <textarea
            className="code-studio__textarea"
            value={content}
            spellCheck={false}
            disabled={!activeFile}
            onChange={(event) => setContent(event.target.value)}
            aria-label="File contents"
          />
        </div>
      </div>

      <div className="code-studio__build">
        <div className="code-studio__build-actions">
          {(typeInfo?.actions ?? []).map((action) => (
            <button
              key={action.command}
              type="button"
              className="btn btn--sm"
              disabled={running}
              title={action.command}
              onClick={() => void run(action.command)}
            >
              {action.label}
            </button>
          ))}
          <form
            className="code-studio__custom"
            onSubmit={(event) => {
              event.preventDefault();
              void run(customCommand);
            }}
          >
            <input
              className="code-studio__custom-input"
              placeholder="Custom command…"
              value={customCommand}
              onChange={(event) => setCustomCommand(event.target.value)}
              aria-label="Custom command"
            />
            <button type="submit" className="btn btn--sm btn--secondary" disabled={running || !customCommand.trim()}>
              Run
            </button>
          </form>
        </div>

        {typeInfo && typeInfo.notes.length > 0 && (
          <p className="code-studio__notes">{typeInfo.notes.join(" · ")}</p>
        )}

        {approval && (
          <div className="code-studio__approval" role="alertdialog" aria-label="Command approval">
            <strong>Allow this command?</strong>
            <code>{approval.command}</code>
            <div className="code-studio__approval-actions">
              <button type="button" className="btn btn--sm btn--primary" onClick={() => decideApproval("once")}>
                Allow this time
              </button>
              <button type="button" className="btn btn--sm" onClick={() => decideApproval("always")}>
                {alwaysAllowLabel(approval.trustKey)}
              </button>
              <button type="button" className="btn btn--sm btn--danger" onClick={() => decideApproval("deny")}>
                Deny
              </button>
            </div>
          </div>
        )}

        {running && <p className="code-studio__status">Running…</p>}
        {runError && <p className="code-studio__status code-studio__status--error">{runError}</p>}

        {output && (
          <div className="code-studio__output">
            <div className="code-studio__output-head">
              <code>{output.command}</code>
              <span className={`code-studio__exit ${output.exitCode === 0 ? "code-studio__exit--ok" : "code-studio__exit--fail"}`}>
                {commandResultLine(output)}
              </span>
            </div>
            {output.stdout && <pre className="code-studio__stream">{output.stdout}</pre>}
            {output.stderr && <pre className="code-studio__stream code-studio__stream--err">{output.stderr}</pre>}
            {output.truncated && <p className="muted">Output truncated to the capture limit.</p>}
          </div>
        )}
      </div>

      <div className="code-studio__checkpoints">
        <div className="code-studio__checkpoints-head">
          <strong>Maintenance checkpoints</strong>
          <span className="muted">
            taken before every self-fix run — Restore resets the project to that point
          </span>
          <button
            type="button"
            className="btn btn--sm"
            onClick={() => void refreshCheckpoints()}
            disabled={checkpointsLoading}
          >
            {checkpointsLoading ? "Loading…" : "Refresh"}
          </button>
        </div>
        {checkpointsError && (
          <p className="code-studio__status code-studio__status--error">{checkpointsError}</p>
        )}
        {checkpoints.length === 0 ? (
          <p className="muted">
            {checkpointsLoading
              ? "Loading…"
              : "No checkpoints yet — one is taken before every self-fix run."}
          </p>
        ) : (
          <ul className="code-studio__checkpoints-list">
            {checkpoints.map((checkpoint) => (
              <li key={checkpoint.sha} className="code-studio__checkpoint">
                <code className="code-studio__checkpoint-sha" title={checkpoint.sha}>
                  {checkpoint.sha.slice(0, 8)}
                </code>
                <span className="code-studio__checkpoint-label" title={checkpoint.label}>
                  {checkpoint.label}
                </span>
                <span className="muted code-studio__checkpoint-time">
                  {new Date(checkpoint.createdAtMs).toLocaleString()}
                </span>
                <button
                  type="button"
                  className="btn btn--sm btn--danger"
                  disabled={restoringSha !== null}
                  onClick={() => void restoreCheckpoint(checkpoint)}
                >
                  {restoringSha === checkpoint.sha ? "Restoring…" : "Restore"}
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}
