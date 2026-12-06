import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
// The browser preview (and the visual-regression run) has no Tauri backend to
// report the app version, so the fallback reads the one true source instead of
// a copy that drifts on every release.
import { version as APP_VERSION } from "../package.json";
import { invoke } from "@tauri-apps/api/core";
import { open as openDirectoryDialog } from "@tauri-apps/plugin-dialog";
import { Sidebar } from "./components/Sidebar";
import { StartupScreen } from "./components/StartupScreen";
import { CodeStudioPage } from "./pages/CodeStudioPage";
import { DiagnosticsPage } from "./pages/DiagnosticsPage";
import { PlaceholderPage } from "./pages/PlaceholderPage";
import { SettingsPage } from "./pages/SettingsPage";
const AssetsPage = lazy(() => import("./pages/AssetsPage").then(m => ({ default: m.AssetsPage })));
import { ImageApprovalPage } from "./pages/ImageApprovalPage";
import { JobsPage } from "./pages/JobsPage";
import { ProvidersPage } from "./pages/ProvidersPage";
import { StudioChatPage } from "./pages/StudioChatPage";
const ImageGeneratorPage = lazy(() => import("./pages/ImageGeneratorPage").then(m => ({ default: m.ImageGeneratorPage })));
const VideoGeneratorPage = lazy(() => import("./pages/VideoGeneratorPage").then(m => ({ default: m.VideoGeneratorPage })));
const Model3dGeneratorPage = lazy(() => import("./pages/Model3dGeneratorPage").then(m => ({ default: m.Model3dGeneratorPage })));
const Model3dReviewPage = lazy(() => import("./pages/Model3dReviewPage").then(m => ({ default: m.Model3dReviewPage })));
const HunyuanGeneratorPage = lazy(() => import("./pages/HunyuanGeneratorPage").then(m => ({ default: m.HunyuanGeneratorPage })));
const MaterialStudioPage = lazy(() => import("./pages/MaterialStudioPage").then(m => ({ default: m.MaterialStudioPage })));
import LlmSettingsPage from "./pages/LlmSettingsPage";
import { ProjectsPage } from "./pages/ProjectsPage";
import { CloseFailureBanner } from "./components/CloseFailureBanner";
import { blocksAutoOpen, closeFailureOf, mirrorClosedState, type CloseFailure } from "./pages/projectClose";
import { openRecoveryNotice, type OpenRecoveryNotice } from "./pages/projectRecovery";
import { resolveWorkspaceId, workspaces, type WorkspaceId } from "./pages/workspaces";
import { projectToOpenForWorkspace, scopeForWorkspace } from "./pages/workspaceScope";
import { archiveProject, closeProject, createProject, deleteProject, diagnoseProjectOpen, getAppInfo, getCurrentProject, getLogLocation, getRecentProjects, loadSettings, openProject, openRecoveryOptions, projectDiagnosisSummary, saveSettings, setProjectAutoSelfEdit } from "./services/core";
import { defaultAutopilotSettings } from "./services/autopilot";
import type { AppInfo, AppSettings, EngineProjectScope, ProjectDiagnosis, ProjectInfo, ProjectRecoveryAction, ProjectRecoveryOption, RecentProjectInfo } from "./types/core";

interface InitialState {
  info: AppInfo;
  settings: AppSettings;
  logLocation: string;
  currentProject: ProjectInfo | null;
  recentProjects: RecentProjectInfo[];
  engineProjects: EngineProjects;
}

type EngineProjects = Record<EngineProjectScope, ProjectInfo | null>;

function emptyEngineProjects(): EngineProjects {
  return { image: null, video: null, "3d": null, studio: null };
}

function workspaceForScope(scope: EngineProjectScope): WorkspaceId {
  if (scope === "image") return "image-generator";
  if (scope === "video") return "video-generator";
  if (scope === "studio") return "hunyuan-generator";
  return "model3d-generator";
}

function buildEngineProjects(recentProjects: RecentProjectInfo[], currentProject: ProjectInfo | null): EngineProjects {
  const result = emptyEngineProjects();
  for (const recent of recentProjects) {
    const scope = recent.manifest.engineScope;
    if (scope && !result[scope]) result[scope] = { root: recent.root, manifest: recent.manifest, databasePath: "", isOpen: false };
  }
  const currentScope = currentProject?.manifest.engineScope;
  if (currentScope) result[currentScope] = currentProject;
  return result;
}
function workspaceFromHash(): WorkspaceId {
  const value = window.location.hash.slice(1);
  return resolveWorkspaceId(value) ?? "studio-chat";
}

function createDefaultInitialState(): InitialState {
  return {
    info: {
      name: "Nexora Game Studio",
      version: APP_VERSION,
      foundationStatus: "Operational",
      localFirst: true,
      telemetryEnabled: false,
    },
    settings: {
      schemaVersion: 1,
      theme: "dark",
      compactSidebar: false,
      telemetryEnabled: false,
      a1111: { installPath: null, launcherPath: null, baseUrl: "http://127.0.0.1:7860", autoStart: true, startupArgs: ["--api", "--medvram", "--nowebui"], workingDirectory: null },
      hunyuan: { rootPath: null, pythonExecutable: null, serverEntrypoint: null, baseUrl: "http://127.0.0.1:8081", autoStart: true, concurrency: 1, textureGeneration: false },
      blender: { executablePath: null, version: null, validatedAtMs: null },
      unityTargets: {},
      activeUnityTarget: null,
      skipRuntimeStartupOnLaunch: false,
      commandExecution: { mode: "ask", trustedCommands: [] },
      autopilot: defaultAutopilotSettings(),
    },
    logLocation: "",
    currentProject: null,
    recentProjects: [],
    engineProjects: emptyEngineProjects(),
  };
}

// Set once the user explicitly picks a sidebar state (chevron toggle or the
// Settings page toggle). Until then the first-run width heuristic may decide.
const SIDEBAR_PREF_KEY = "nexora.sidebarPrefChosen";

export function App() {
  const [active, setActive] = useState<WorkspaceId>(workspaceFromHash);
  // The raw route, kept so a sub-route that resolves to the same workspace
  // still re-renders. #image-approval resolves to "image-generator", so a
  // hash-only change re-set `active` to an identical value and React bailed
  // out — leaving "Back to Image Generation" a no-op.
  const [hashRoute, setHashRoute] = useState(() => window.location.hash.slice(1));
  // Keep visited workspaces mounted while switching routes. This gives each
  // studio an independent session without turning the Dashboard into a
  // parent/container for another studio.
  const [initial, setInitial] = useState<InitialState | null>(null);
  /** Set only when `close_project` failed: the window then says so, on every
   *  workspace, instead of presenting the project as normally open. */
  const [closeFailure, setCloseFailure] = useState<CloseFailure | null>(null);
  /** What the startup delivery sweep reported on the last open. Kept until
   *  dismissed or replaced: a deferred, failed or unresolved recovery must not
   *  look like a clean open. */
  const [openRecovery, setOpenRecovery] = useState<OpenRecoveryNotice | null>(null);
  /** Guards against a delayed close response acting on a newer project. */
  const closeAttempt = useRef(0);

  /** Per-project self-edit opt-out (Settings): persists in the project
   *  manifest and refreshes the in-memory project so the chat's self-fix
   *  gates follow immediately. */
  const handleProjectSelfEditToggle = async (enabled: boolean): Promise<boolean> => {
    try {
      await setProjectAutoSelfEdit(enabled);
      setInitial((state) => {
        if (!state) return state;
        const currentProject = state.currentProject
          ? {
              ...state.currentProject,
              manifest: { ...state.currentProject.manifest, autoSelfEdit: enabled },
            }
          : state.currentProject;
        return {
          ...state,
          currentProject,
          engineProjects: buildEngineProjects(state.recentProjects, currentProject),
        };
      });
      return true;
    } catch (error) {
      console.error("Failed to save self-edit preference:", error);
      return false;
    }
  };
  const [fatalError, setFatalError] = useState("");
  const [saving, setSaving] = useState(false);
  const [saveMessage, setSaveMessage] = useState("Preferences are stored locally.");
  const [showStartupScreen, setShowStartupScreen] = useState(true);
  const [startupComplete, setStartupComplete] = useState(false);
  const [sidebarCompact, setSidebarCompact] = useState(false);
  /** Whether the Dashboard's top-bar "Clear history" action can run now
   *  (reported by StudioChatPage — it owns the chat state). */
  const [canClearHistory, setCanClearHistory] = useState(false);
  const [showProjectModal, setShowProjectModal] = useState<"create" | "open" | null>(null);
  const [projectModalScope, setProjectModalScope] = useState<EngineProjectScope | null>(null);
  // Workspace to return to after a project is created/opened from the modal.
  // Without this, every create/open lands on the scope's default workspace
  // (always 3D Studio for 3D), ignoring where the user initiated the action.
  const [projectModalReturnWorkspace, setProjectModalReturnWorkspace] = useState<WorkspaceId | null>(null);
  // True only while a workspace fills an empty project slot from its own engine
  // project; no navigation path closes or replaces an open project.
  const [pendingWorkspaceProject, setPendingWorkspaceProject] = useState(false);

  useEffect(() => {
    let mounted = true;
    const startup = async () => {
      try {
        const [info, settings, logLocation, currentProject, recentProjects] = await Promise.all([
          getAppInfo().catch(() => createDefaultInitialState().info),
          loadSettings().catch(() => createDefaultInitialState().settings),
          getLogLocation().catch(() => createDefaultInitialState().logLocation),
          getCurrentProject().catch(() => createDefaultInitialState().currentProject),
          getRecentProjects().catch(() => createDefaultInitialState().recentProjects),
        ]);
        if (mounted) {
          setInitial({ info, settings, logLocation, currentProject, recentProjects, engineProjects: buildEngineProjects(recentProjects, currentProject) });
          // First run on a small laptop (no explicit choice yet): start
          // collapsed so the chat gets the full width. Once the user toggles
          // the sidebar, the saved choice always wins.
          const sidebarChosen = window.localStorage.getItem(SIDEBAR_PREF_KEY) === "1";
          setSidebarCompact(
            settings.compactSidebar || (!sidebarChosen && window.innerWidth < 1500),
          );
        }
      } catch {
        if (mounted) setInitial(createDefaultInitialState());
      }
    };
    startup();
    return () => { mounted = false; };
  }, []);

  useEffect(() => {
    const handleHashChange = () => {
      setHashRoute(window.location.hash.slice(1));
      setActive(workspaceFromHash());
    };
    window.addEventListener("hashchange", handleHashChange);
    return () => window.removeEventListener("hashchange", handleHashChange);
  }, []);

  // Navigation only fills a gap: a workspace whose engine has a project on file
  // may open it when nothing is open, and otherwise the open project is left
  // exactly as it is — never closed, replaced, or re-scoped to render a page.
  useEffect(() => {
    if (!initial) return;
    const target = projectToOpenForWorkspace(active, initial.currentProject, initial.engineProjects);
    if (!target) return;
    // A project whose close failed still holds its lock: navigating to its
    // engine workspace must not silently re-open it (it would be refused) — the
    // user recovers it explicitly from the close-failure banner.
    if (blocksAutoOpen(closeFailure, target.root)) return;

    let cancelled = false;
    setPendingWorkspaceProject(true);
    // The previous project's recovery report does not describe this attempt.
    setOpenRecovery(null);
    openProject(target.root)
      .then((result) => {
        if (cancelled) return;
        // The auto-open is still an open: its sweep result must be surfaced, or
        // a deferred/failed/unresolved recovery would look like a clean start.
        setOpenRecovery(openRecoveryNotice(result));
        setInitial((state) => state ? {
          ...state,
          currentProject: result.project,
          recentProjects: result.recent,
          engineProjects: { ...state.engineProjects, [result.project.manifest.engineScope ?? "studio"]: result.project },
        } : state);
      })
      .catch(() => {
        // Nothing was mutated; the workspace renders its own empty state.
      })
      .finally(() => {
        if (!cancelled) setPendingWorkspaceProject(false);
      });
    return () => { cancelled = true; };
  }, [active, initial, closeFailure]);

  const navigate = (workspace: WorkspaceId) => {
    window.location.hash = workspace;
    setHashRoute(workspace);
    setActive(workspace);
  };
  const updateSettings = async (settings: AppSettings) => {
    if (!initial) return;
    if (settings.compactSidebar !== initial.settings.compactSidebar) {
      // The sidebar choice is now explicit and must win over the first-run
      // width heuristic above. Best-effort: if storage is unavailable the
      // heuristic may re-apply on the next start.
      try {
        window.localStorage.setItem(SIDEBAR_PREF_KEY, "1");
      } catch {
        // localStorage unavailable in this webview session.
      }
    }
    setInitial({ ...initial, settings });
    setSidebarCompact(settings.compactSidebar);
    setSaving(true);
    setSaveMessage("");
    try {
      const persisted = await saveSettings(settings);
      setInitial((current) => current ? { ...current, settings: persisted } : current);
      setSaveMessage("Saved locally.");
    } catch {
      setSaveMessage("Could not save settings. See the application log.");
    } finally {
      setSaving(false);
    }
  };

  // Chevron toggle persists through updateSettings so it can never disagree
  // with the Settings page toggle, and the choice survives restarts.
  const toggleSidebar = useCallback(() => {
    if (initial) {
      void updateSettings({ ...initial.settings, compactSidebar: !sidebarCompact });
    } else {
      setSidebarCompact(prev => !prev);
    }
  }, [initial, sidebarCompact]);

  // VS Code-style quick toggle so chat can claim the full width on small
  // laptops without reaching for the chevron.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        (event.ctrlKey || event.metaKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key.toLowerCase() === "b"
      ) {
        event.preventDefault();
        toggleSidebar();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [toggleSidebar]);

  const openProjectModal = (mode: "create" | "open", scope?: EngineProjectScope, returnWorkspace?: WorkspaceId) => {
    // Prefer the explicitly requested return workspace; otherwise fall back to
    // the workspace that is currently active (the one opening the modal).
    // This ensures creating/opening a project returns HERE instead of always
    // jumping to the scope's default workspace (e.g. 3D Studio).
    setProjectModalScope(scope ?? null);
    setProjectModalReturnWorkspace(returnWorkspace ?? active);
    setShowProjectModal(mode);
  };

  const updateProjectState = (result: { project: ProjectInfo; recent: RecentProjectInfo[] }) => {
    const scope = result.project.manifest.engineScope;
    setInitial((current) => current ? {
      ...current,
      currentProject: result.project,
      recentProjects: result.recent,
      engineProjects: scope ? { ...current.engineProjects, [scope]: result.project } : current.engineProjects,
    } : current);
  };

  const handleCreateProject = async (root: string, name: string, scope?: EngineProjectScope) => {
    const result = await createProject(root, name, scope);
    setOpenRecovery(null);
    updateProjectState(result);
    setShowProjectModal(null);
    // Return to the workspace that opened the modal if it is an engine
    // workspace (e.g. 3D Engine). Otherwise fall back to the project scope's
    // default workspace. This keeps 3D Studio independent — opening a project
    // from a neutral page (Projects/home) routes to 3D Engine, never 3D Studio.
    const projectScope = result.project.manifest.engineScope;
    const returnWs = projectModalReturnWorkspace;
    const returnTo = returnWs && scopeForWorkspace(returnWs) ? returnWs : (projectScope ? workspaceForScope(projectScope) : "studio-chat");
    navigate(returnTo);
    setProjectModalReturnWorkspace(null);
  };

  const handleOpenProject = async (
    root: string,
    scope?: EngineProjectScope,
    recoveries?: ProjectRecoveryAction[],
    forceUnlockConfirmation?: string,
  ) => {
    // A new attempt replaces the last report: a refusal must not keep showing
    // the previous project's recovery state.
    setOpenRecovery(null);
    const result = await openProject(root, scope, recoveries, forceUnlockConfirmation);
    setOpenRecovery(openRecoveryNotice(result));
    updateProjectState(result);
    setShowProjectModal(null);
    const projectScope = result.project.manifest.engineScope;
    const returnWs = projectModalReturnWorkspace;
    const returnTo = returnWs && scopeForWorkspace(returnWs) ? returnWs : (projectScope ? workspaceForScope(projectScope) : "studio-chat");
    navigate(returnTo);
    setProjectModalReturnWorkspace(null);
  };

  /** Close the open project, fail-closed.
   *
   *  The backend takes the project out of its slot before it releases the lock,
   *  so a refused release leaves the backend with nothing open and the lock file
   *  still held. The window mirrors exactly that: the project stops being
   *  presented as active, nothing is forced or retried on the user's behalf, and
   *  the reason is kept in a persistent banner with an explicit recovery path.
   *  Returns true only when the backend really closed something — `Ok(false)`
   *  (nothing was open) is a no-op, never a success message. */
  const handleCloseProject = async (): Promise<boolean> => {
    const project = initial?.currentProject ?? null;
    const attempt = ++closeAttempt.current;
    try {
      const closed = await closeProject();
      if (attempt !== closeAttempt.current) return false;
      if (!closed) return false;
      setCloseFailure(null);
      setInitial((current) => mirrorClosedState(current, project?.root ?? null));
      return true;
    } catch (error) {
      if (attempt !== closeAttempt.current) return false;
      // The backend has already dropped the project; mirror it so no stale
      // project action can run against a project whose close failed.
      setInitial((current) => mirrorClosedState(current, project?.root ?? null));
      if (project) setCloseFailure(closeFailureOf(error, project));
      return false;
    }
  };

  const handleDeleteProject = async (root: string) => {
    await deleteProject(root);
    setInitial((current) => {
      if (!current) return current;
      const next = { ...current.engineProjects };
      for (const scope of ["image", "video", "3d", "studio"] as EngineProjectScope[]) {
        if (next[scope]?.root === root) next[scope] = null;
      }
      // If the deleted project was the current one, the backend has already
      // retired it, so clear current_project state to match.
      const nextCurrent = current.currentProject?.root === root ? null : current.currentProject;
      return {
        ...current,
        currentProject: nextCurrent,
        recentProjects: current.recentProjects.filter((project) => project.root !== root),
        engineProjects: next,
      };
    });
  };
  /** Remove a project from the Nexora list only — folder & files stay on
   *  disk. Use for projects already deleted in Explorer, or just to tidy the
   *  Open Project window. */
  const handleRemoveProject = async (root: string) => {
    await archiveProject(root);
    setInitial((current) => {
      if (!current) return current;
      const next = { ...current.engineProjects };
      for (const scope of ["image", "video", "3d", "studio"] as EngineProjectScope[]) {
        if (next[scope]?.root === root) next[scope] = null;
      }
      return {
        ...current,
        recentProjects: current.recentProjects.filter((project) => project.root !== root),
        engineProjects: next,
      };
    });
  };

  const handleStartupComplete = useCallback(() => {
    setStartupComplete(true);
    setShowStartupScreen(false);
  }, []);

  const handleContinueToStudio = useCallback(() => {
    setShowStartupScreen(false);
  }, []);

  if (fatalError) {
    return (
      <div className="startup-screen">
        <div className="startup-screen__content">
          <div className="startup-screen__logo" style={{ background: 'rgba(232, 112, 112, 0.2)', color: 'var(--nx-error)' }}>!</div>
          <div className="startup-screen__brand">
            <h1>Initialization Failed</h1>
            <p>{fatalError}</p>
          </div>
        </div>
      </div>
    );
  }

  if (showStartupScreen) {
    return (
      <StartupScreen
        onComplete={handleStartupComplete}
        onContinueToStudio={handleContinueToStudio}
      />
    );
  }

  if (!initial) {
    return (
      <div className="startup-screen">
        <div className="startup-screen__content">
          <div className="startup-screen__logo">N</div>
          <div className="startup-screen__brand">
            <h1>NEXORA</h1>
            <p>Loading studio...</p>
          </div>
          <div className="progress" style={{ width: '200px' }}>
            <div className="progress__bar" style={{ width: '60%' }} />
          </div>
        </div>
      </div>
    );
  }

  const renderWorkspace = (workspaceId: WorkspaceId) => {
    // Every workspace renders the project that is actually open. Nothing here
    // consults the scope map to pick a different one.
    const engineProject = initial.currentProject;
    const definition = workspaces.find(({ id }) => id === workspaceId) ?? workspaces[0];
    // Keying engine pages by project identity forces a fresh mount whenever the
    // open project changes, so each project loads its own data and transient
    // pipeline state resets (no leakage between projects of the same engine).
    const projectKey = engineProject?.manifest.projectId ?? "no-project";
    if (pendingWorkspaceProject) {
      return (
        <div className="loading-placeholder" role="status">
          <div className="loading-spinner" />
          <p style={{ marginTop: 12 }}>Opening project…</p>
        </div>
      );
    }
    // The 2D approval gate is its own screen. It used to be chosen inside
    // ImageGeneratorPage from the hash, which made its own "Back" action a
    // no-op because App never re-rendered.
    if (workspaceId === "image-generator" && hashRoute === "image-approval") return <ImageApprovalPage />;
    if (workspaceId === "studio-chat") return <StudioChatPage key={projectKey} currentProject={engineProject} onOpenProjectModal={openProjectModal} settings={initial.settings} onClearAvailabilityChange={setCanClearHistory} />;
    if (workspaceId === "projects") return <ProjectsPage currentProject={initial.currentProject} recentProjects={initial.recentProjects} onCreate={handleCreateProject} onOpen={handleOpenProject} onClose={handleCloseProject} onDelete={handleDeleteProject} onRemove={handleRemoveProject} />;
    if (workspaceId === "settings") return <SettingsPage settings={initial.settings} saving={saving} message={saveMessage} onChange={updateSettings} projectAutoSelfEdit={initial.currentProject ? initial.currentProject.manifest.autoSelfEdit !== false : null} onProjectSelfEditToggle={handleProjectSelfEditToggle} />;
    if (workspaceId === "diagnostics") return <DiagnosticsPage logLocation={initial.logLocation} settings={initial.settings} onSettingsChange={updateSettings} />;
    if (workspaceId === "code-studio") return <CodeStudioPage settings={initial.settings} />;
    if (workspaceId === "assets") return <AssetsPage />;
    if (workspaceId === "jobs") return <JobsPage />;
    if (workspaceId === "providers") return <ProvidersPage />;
    if (workspaceId === "image-generator") return <ImageGeneratorPage key={projectKey} currentProject={engineProject} onOpenProjectModal={openProjectModal} />;
    if (workspaceId === "video-generator") return <VideoGeneratorPage key={projectKey} currentProject={engineProject} onOpenProjectModal={openProjectModal} />;
    if (workspaceId === "model3d-generator") return <Model3dGeneratorPage key={projectKey} currentProject={engineProject} onOpenProjectModal={openProjectModal} />;
    if (workspaceId === "model3d-review") return <Model3dReviewPage key={projectKey} />;
    if (workspaceId === "hunyuan-generator") return <HunyuanGeneratorPage key={projectKey} currentProject={engineProject} onOpenProjectModal={openProjectModal} />;
    if (workspaceId === "material-studio") return <MaterialStudioPage key={projectKey} />;
    if (workspaceId === "llm-settings") return <LlmSettingsPage />;
  };

  const workspace = workspaces.find(({ id }) => id === active) ?? workspaces[0];

  return (
    <div className={`app ${sidebarCompact ? "app--sidebar-collapsed" : ""}`}>
      <Sidebar 
        active={active} 
        compact={sidebarCompact} 
        onNavigate={navigate}
        onToggleCompact={toggleSidebar}
      />
      <a className="skip-link" href="#workspace-content">Skip to workspace</a>
      <main className="workspace" id="workspace-content" tabIndex={-1}>
        <header className="workspace__header">
          <div className="workspace__header-left">
            <div className="workspace__breadcrumb">
              <span className="workspace__breadcrumb-label">NEXORA</span>
              <span className="workspace__breadcrumb-sep">/</span>
              <span className="workspace__breadcrumb-title">
                {active === "studio-chat" ? "What shall we build?" : workspace.title}
              </span>
            </div>
          </div>
          <div className="workspace__actions">
            {active === "studio-chat" && (
              <>
                <button
                  className="btn btn--ghost btn--sm"
                  type="button"
                  title="Clear saved history"
                  aria-label="Clear saved history"
                  disabled={!canClearHistory}
                  onClick={() => window.dispatchEvent(new CustomEvent("nexora::clear-chat-history"))}
                >
                  Clear history
                </button>
                {!initial.currentProject && (
                  <button className="btn btn--primary btn--sm" type="button" onClick={() => openProjectModal("open")}>
                    Open Project
                  </button>
                )}
              </>
            )}
            <button className="btn btn--ghost btn--sm" type="button" onClick={() => navigate("projects")}>Projects</button>
            <button className="btn btn--ghost btn--sm" type="button" onClick={() => navigate("jobs")}>Jobs</button>
            {active !== "studio-chat" && (
              <button className="btn btn--ghost btn--sm" type="button" onClick={() => navigate("studio-chat")}>
                ← Back
              </button>
            )}
            <span className="badge badge--success" data-testid="app-version">
              <span className="status-indicator__dot" style={{ width: 6, height: 6 }} />
              v{initial.info.version}
            </span>
          </div>
        </header>
        {openRecovery && (
          <div
            className={openRecovery.kind === "error" ? "error-banner" : "notice-banner"}
            role={openRecovery.kind === "error" ? "alert" : "status"}
          >
            <span>{openRecovery.text}</span>
            <button className="btn btn--ghost btn--sm" type="button" onClick={() => setOpenRecovery(null)}>
              Dismiss
            </button>
          </div>
        )}
        {closeFailure && (
          <CloseFailureBanner
            failure={closeFailure}
            onRecover={() => {
              setCloseFailure(null);
              openProjectModal("open");
            }}
            onDismiss={() => setCloseFailure(null)}
          />
        )}
        <div className="workspace__body">
          <div className="workspace-view">
            <Suspense fallback={<div className="loading-placeholder" role="status">Opening workspace…</div>}>
              {renderWorkspace(active)}
            </Suspense>
          </div>
        </div>      </main>

      {showProjectModal === "create" && (
        <div className="modal-overlay" onClick={() => setShowProjectModal(null)}>
          <div className="modal" onClick={(e) => e.stopPropagation()}>
            <div className="modal__header">
              <h2 className="modal__title">{projectModalScope ? `Create ${projectModalScope === "3d" ? "3D" : projectModalScope === "image" ? "Image" : "Video"} Project` : "Create New Project"}</h2>
              <button className="modal__close" onClick={() => setShowProjectModal(null)} type="button">✕</button>
            </div>
            <div className="modal__body">
              <ProjectForm onSubmit={(root, name) => handleCreateProject(root, name, projectModalScope ?? undefined)} submitLabel="OK" onOpenExisting={() => setShowProjectModal("open")} />
            </div>
          </div>
        </div>
      )}
      {showProjectModal === "open" && (
        <div className="modal-overlay" onClick={() => setShowProjectModal(null)}>
          <div className="modal" onClick={(e) => e.stopPropagation()}>
            <div className="modal__header">
              <h2 className="modal__title">{projectModalScope ? `Open ${projectModalScope === "3d" ? "3D" : projectModalScope === "image" ? "Image" : "Video"} Project` : "Open Project"}</h2>
              <button className="modal__close" onClick={() => setShowProjectModal(null)} type="button">✕</button>
            </div>
            <div className="modal__body">
              <ProjectPicker
                recentProjects={initial.recentProjects}
                scope={projectModalScope ?? undefined}
                currentProject={initial.currentProject}
                onOpen={(root, recoveries, confirmation) => handleOpenProject(root, projectModalScope ?? undefined, recoveries, confirmation)}
                onDelete={handleDeleteProject}
                onRemove={handleRemoveProject}
                onClose={() => setShowProjectModal(null)}
              />
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function ProjectForm({ onSubmit, submitLabel, onOpenExisting }: { onSubmit: (root: string, name: string) => Promise<void>; submitLabel: string; onOpenExisting?: () => void }) {
  const [root, setRoot] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await onSubmit(root, name);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Operation failed");
    } finally {
      setBusy(false);
    }
  };

  const handleBrowse = async () => {
    setError("");
    try {
      const selected = await openDirectoryDialog({
        directory: true,
        multiple: false,
        title: "Select the parent folder where this project will be created",
      });
      if (typeof selected === "string") {
        setRoot(selected);
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message && message !== "[object Object]" ? `Folder picker: ${message}` : "Could not open the folder picker");
    }
  };

  return (
    <form onSubmit={handleSubmit}>
      {error && <div className="error-banner" role="alert">{error}</div>}
      <label>
        Project name
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="My Game" required />
      </label>
      <label>
        Parent folder
        <div className="project-folder-field">
          <input value={root} onChange={(e) => setRoot(e.target.value)} placeholder="Choose where the project folder will be created" required />
          <button className="btn btn--secondary" type="button" onClick={() => void handleBrowse()} disabled={busy}>
            Browse...
          </button>
        </div>
        <small className="muted">Nexora creates the project in a new subfolder: Parent folder \ Project name.</small>
      </label>
      <button className="btn btn--primary btn--create" type="submit" disabled={busy || !root.trim() || !name.trim()}>
        {busy ? "Creating..." : submitLabel}
      </button>
      {onOpenExisting && (
        <button className="btn btn--ghost" type="button" onClick={onOpenExisting} disabled={busy}>
          Open Existing Project Instead
        </button>
      )}
    </form>
  );
}

function ProjectPicker({
  recentProjects,
  scope,
  currentProject,
  onOpen,
  onDelete,
  onRemove,
  onClose,
}: {
  recentProjects: RecentProjectInfo[];
  scope?: EngineProjectScope;
  currentProject: ProjectInfo | null;
  onOpen: (
    root: string,
    recoveries?: ProjectRecoveryAction[],
    /** Identity of the lock the user chose to take over. */
    forceUnlockConfirmation?: string,
  ) => Promise<void>;
  onDelete: (root: string) => Promise<void>;
  /** List-only remove: keeps the folder on disk. */
  onRemove: (root: string) => Promise<void>;
  onClose: () => void;
}) {
  const [busyRoot, setBusyRoot] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [initCandidate, setInitCandidate] = useState<string | null>(null);
  // Open failed in a repairable way: diagnosis + the user-facing restore
  // options for this root (stale/locked lock, missing or damaged files).
  const [recovery, setRecovery] = useState<{ root: string; diagnosis: ProjectDiagnosis } | null>(null);
  // Pending removal dialog: which project, and which confirm text is filled.
  const [removeTarget, setRemoveTarget] = useState<RecentProjectInfo | null>(null);
  const [removeConfirmText, setRemoveConfirmText] = useState("");
  const [removeMode, setRemoveMode] = useState<"list" | "permanent">("list");
  // Generic (engine-scope-less) projects — e.g. any pre-existing code project
  // initialized in-place — are usable from every engine list.
  const scopedProjects = scope
    ? recentProjects.filter((project) => !project.manifest.engineScope || project.manifest.engineScope === scope)
    : recentProjects;

  /** Initialize any folder in place, then open it — zero extra clicks. */
  const initializeAndOpen = async (root: string) => {
    await invoke<ProjectInfo>("initialize_project", { root, engineScope: scope ?? null });
    await onOpen(root);
    setInitCandidate(null);
  };

  const openRoot = async (
    root: string,
    recoveries?: ProjectRecoveryAction[],
    forceUnlockConfirmation?: string,
  ) => {
    setBusyRoot(root);
    setError("");
    setInitCandidate(null);
    if (!recoveries) setRecovery(null);
    try {
      await onOpen(root, recoveries, forceUnlockConfirmation);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      const presentable = message && message !== "[object Object]" ? message : "Could not open this project";
      // Ask the backend what exactly is broken before offering any repair:
      // missing/damaged project files and held locks each get their own
      // user-approved restore option instead of a silent re-init.
      let diagnosis: ProjectDiagnosis | null = null;
      try {
        diagnosis = await diagnoseProjectOpen(root);
      } catch {
        diagnosis = null;
      }
      const options = diagnosis ? openRecoveryOptions(diagnosis) : [];
      if (diagnosis && options.length > 0) {
        setRecovery({ root, diagnosis });
        setError("");
      } else if (diagnosis && !diagnosis.manifestPresent && !diagnosis.databasePresent) {
        // Plain folder, not a broken project — auto-initialize in one click.
        try {
          await initializeAndOpen(root);
        } catch (initErr) {
          const initMessage = initErr instanceof Error ? initErr.message : String(initErr);
          setInitCandidate(root);
          setError(
            initMessage && initMessage !== "[object Object]"
              ? `Could not initialize this folder: ${initMessage}`
              : "Could not initialize this folder — try the button below.",
          );
        }
      } else {
        setError(`Project could not be opened: ${presentable}`);
      }
    } finally {
      setBusyRoot(null);
    }
  };

  /** Apply the user-picked restore, then reopen in one confirmation. Clear
   *  the panel first so a failed repair re-diagnoses from a clean slate. */
  const applyRecovery = async (option: ProjectRecoveryOption) => {
    if (!recovery) return;
    const root = recovery.root;
    setRecovery(null);
    await openRoot(root, option.actions, option.confirmation);
  };

  const initializeHere = async (root: string) => {
    setBusyRoot(root);
    setError("");
    try {
      await initializeAndOpen(root);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message && message !== "[object Object]" ? `Could not initialize: ${message}` : "Could not initialize this folder");
    } finally {
      setBusyRoot(null);
    }
  };

  const browseForProject = async () => {
    setError("");
    try {
      const selected = await openDirectoryDialog({
        directory: true,
        multiple: false,
        title: "Select any project folder (existing code projects work too)",
      });
      if (typeof selected === "string") await openRoot(selected);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message && message !== "[object Object]" ? `Folder picker: ${message}` : "Could not open the folder picker");
    }
  };

  /** Ask what "Remove" should mean before touching anything. */
  const askRemove = (root: string) => {
    const project = scopedProjects.find((item) => item.root === root);
    if (!project) return;
    setRemoveMode("list");
    setRemoveConfirmText("");
    setRemoveTarget(project);
  };

  /** Remove from the Nexora list only — the folder and all files stay on disk. */
  const removeListOnly = async (root: string) => {
    setBusyRoot(root);
    setError("");
    setRemoveTarget(null);
    try {
      await onRemove(root);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message && message !== "[object Object]" ? `Could not remove from the list: ${message}` : "Could not remove this project from the list");
    } finally {
      setBusyRoot(null);
    }
  };

  /** PROTECTIVE: delete_every_file passes the typed command; anything else aborts. */
  const removePermanently = async (root: string, confirmText: string) => {
    if (confirmText !== "delete_every_file") return;
    setBusyRoot(root);
    setError("");
    setRemoveTarget(null);
    try {
      await onDelete(root);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message && message !== "[object Object]" ? `Could not delete: ${message}` : "Could not delete this project");
    } finally {
      setBusyRoot(null);
    }
  };

  return (
    <div className="project-picker">
      {error && <div className="error-banner" role="alert">{error}</div>}
      {recovery && (
        <div className="project-recovery" role="alertdialog" aria-label="Project repair options">
          <div className="panel-label">PROJECT NEEDS REPAIR</div>
          <p className="muted">{projectDiagnosisSummary(recovery.diagnosis) || "This project cannot be opened as-is."}</p>
          <code className="project-recovery__root">{recovery.root}</code>
          <div className="project-recovery__options">
            {openRecoveryOptions(recovery.diagnosis).map((option) => (
              <div key={option.action} className={option.danger ? "project-recovery__option project-recovery__option--danger" : "project-recovery__option"}>
                <div>
                  <strong>{option.label}</strong>
                  <span>{option.detail}</span>
                </div>
                <button
                  className={option.danger ? "btn btn--danger btn--sm" : "btn btn--primary btn--sm"}
                  type="button"
                  disabled={busyRoot !== null}
                  onClick={() => void applyRecovery(option)}
                >
                  {busyRoot === recovery.root ? "Repairing..." : "Fix & Open"}
                </button>
              </div>
            ))}
          </div>
          <button className="btn btn--ghost btn--sm" type="button" disabled={busyRoot !== null} onClick={() => setRecovery(null)}>
            Cancel
          </button>
        </div>
      )}
      {initCandidate && (
        <div className="project-picker__init" style={{ display: "flex", gap: 10, alignItems: "center", marginBottom: 10 }}>
          <code style={{ flex: 1, fontSize: 12 }}>{initCandidate}</code>
          <button
            className="btn btn--primary btn--sm"
            type="button"
            disabled={busyRoot !== null}
            onClick={() => void initializeHere(initCandidate)}
          >
            {busyRoot === initCandidate ? "Initializing..." : "⚡ Initialize project here"}
          </button>
        </div>
    )}
      <div className="project-picker__intro">
        <div className="panel-label">YOUR PROJECTS</div>
        <p className="muted">Open any project — a Nexora project, or ANY existing code project (web, mobile, desktop). Non-Nexora folders get initialized in one click, then the agent can modify them.</p>
      </div>
      {scopedProjects.length === 0 ? (
        <div className="project-picker__empty">
          <strong>No saved projects yet</strong>
          <span>Select any folder below — an existing code project or a fresh folder — and start working on it.</span>
        </div>
      ) : (
        <div className="recent-project-list project-picker__list">
          {scopedProjects.map((recent) => {
            const isCurrent = currentProject?.root === recent.root;
            return (
              <article key={recent.root} className={isCurrent ? "project-picker__item project-picker__item--active" : "project-picker__item"}>
                <div>
                  <strong>{recent.manifest.name}</strong>
                  <code>{recent.root}</code>
                  <span>{isCurrent ? "Currently open" : "Nexora project"}</span>
                </div>
                <div className="project-picker__item-actions">
                  <button className="btn btn--primary btn--sm" type="button" disabled={isCurrent || busyRoot !== null} onClick={() => void openRoot(recent.root)}>
                    {busyRoot === recent.root ? "Working..." : isCurrent ? "Open" : "Open Project"}
                  </button>
                  <button className="btn btn--ghost btn--sm" type="button" disabled={busyRoot !== null} onClick={() => askRemove(recent.root)}>
                    Remove
                  </button>
                </div>
              </article>
            );
          })}
        </div>
      )}
      <div className="project-picker__footer">
        <button className="btn btn--primary" type="button" disabled={busyRoot !== null} onClick={() => void browseForProject()}>
          Select Existing Project Folder...
        </button>
        <button className="btn btn--ghost" type="button" onClick={onClose}>Cancel</button>
      </div>
      {removeTarget && (
        <div className="modal-overlay" style={{ zIndex: 1100 }} onClick={() => setRemoveTarget(null)}>
          <div className="modal" style={{ maxWidth: 460 }} onClick={(e) => e.stopPropagation()}>
            <div className="modal__header">
              <h2 className="modal__title">Remove &quot;{removeTarget.manifest.name}&quot;?</h2>
              <button className="modal__close" onClick={() => setRemoveTarget(null)} type="button">✕</button>
            </div>
            <div className="modal__body">
              {removeMode === "list" ? (
                <>
                  <p>Is project ko Nexora ki list se hata dein, ya iske saare files PC se permanently delete kar dein?</p>
                  <p className="muted" style={{ marginTop: 6 }}>Remove from list: folder <code>{removeTarget.root}</code> disk par mehfooz rahega — baad mein dobara Open kar sakte hain.</p>
                  <div style={{ display: "flex", gap: 10, marginTop: 14, flexWrap: "wrap" }}>
                    <button className="btn btn--primary" type="button" disabled={busyRoot !== null} onClick={() => void removeListOnly(removeTarget.root)}>
                      Remove from Nexora only
                    </button>
                    <button className="btn btn--danger" type="button" disabled={busyRoot !== null} onClick={() => setRemoveMode("permanent")}>
                      Delete permanently
                    </button>
                    <button className="btn btn--ghost" type="button" onClick={() => setRemoveTarget(null)}>Cancel</button>
                  </div>
                </>
              ) : (
                <>
                  <p><strong>{removeTarget.manifest.name}</strong> ka poora folder disk se delete ho jayega:</p>
                  <code style={{ display: "block", margin: "8px 0", fontSize: 12 }}>{removeTarget.root}</code>
                  <p className="muted">Ye action undo nahi ho sakta. Confirm karne ke liye neeche <code>delete_every_file</code> type karein.</p>
                  <input
                    value={removeConfirmText}
                    onChange={(e) => setRemoveConfirmText(e.target.value)}
                    placeholder="delete_every_file"
                    style={{ width: "100%", marginTop: 8 }}
                  />
                  <div style={{ display: "flex", gap: 10, marginTop: 14, flexWrap: "wrap" }}>
                    <button
                      className="btn btn--danger"
                      type="button"
                      disabled={busyRoot !== null || removeConfirmText !== "delete_every_file"}
                      onClick={() => void removePermanently(removeTarget.root, removeConfirmText)}
                    >
                      {busyRoot === removeTarget.root ? "Deleting..." : "Yes, delete every file"}
                    </button>
                    <button className="btn btn--ghost" type="button" onClick={() => setRemoveTarget(null)}>Cancel</button>
                  </div>
                </>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
