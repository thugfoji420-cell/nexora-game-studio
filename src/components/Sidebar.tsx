import type { WorkspaceId } from "../pages/workspaces";
import { workspaces } from "../pages/workspaces";

interface SidebarProps {
  active: WorkspaceId;
  compact: boolean;
  onNavigate: (workspace: WorkspaceId) => void;
  onToggleCompact: () => void;
}

// Premium SVG Icons
const icons: Record<string, React.ReactNode> = {
  home: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
      <polyline points="9 22 9 12 15 12 15 22" />
    </svg>
  ),
  folder: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
    </svg>
  ),
  image: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <rect x="3" y="3" width="18" height="18" rx="2" ry="2" />
      <circle cx="8.5" cy="8.5" r="1.5" />
      <polyline points="21 15 16 10 5 21" />
    </svg>
  ),
  activity: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
    </svg>
  ),
  server: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <rect x="2" y="2" width="20" height="8" rx="2" ry="2" />
      <rect x="2" y="14" width="20" height="8" rx="2" ry="2" />
      <line x1="6" y1="6" x2="6.01" y2="6" />
      <line x1="6" y1="18" x2="6.01" y2="18" />
    </svg>
  ),
  code: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <polyline points="16 18 22 12 16 6" />
      <polyline points="8 6 2 12 8 18" />
    </svg>
  ),
  sparkles: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 3l1.912 5.813a2 2 0 0 0 1.275 1.275L21 12l-5.813 1.912a2 2 0 0 0-1.275 1.275L12 21l-1.912-5.813a2 2 0 0 0-1.275-1.275L3 12l5.813-1.912a2 2 0 0 0 1.275-1.275L12 3z" />
    </svg>
  ),
  palette: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="13.5" cy="6.5" r=".5" />
      <circle cx="17.5" cy="10.5" r=".5" />
      <circle cx="8.5" cy="7.5" r=".5" />
      <circle cx="6.5" cy="12.5" r=".5" />
      <path d="M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z" />
    </svg>
  ),
  film: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <rect x="2" y="2" width="20" height="20" rx="2.18" ry="2.18" />
      <line x1="7" y1="2" x2="7" y2="22" />
      <line x1="17" y1="2" x2="17" y2="22" />
      <line x1="2" y1="12" x2="22" y2="12" />
      <line x1="2" y1="7" x2="7" y2="7" />
      <line x1="2" y1="17" x2="7" y2="17" />
      <line x1="17" y1="7" x2="22" y2="7" />
      <line x1="17" y1="17" x2="22" y2="17" />
    </svg>
  ),
  box: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16z" />
      <polyline points="3.27 6.96 12 12.01 20.73 6.96" />
      <line x1="12" y1="22.08" x2="12" y2="12" />
    </svg>
  ),
  cube: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16z" />
      <polyline points="3.27 6.96 12 12.01 20.73 6.96" />
      <line x1="12" y1="22.08" x2="12" y2="12" />
    </svg>
  ),
  "check-circle": (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M22 11.08V12a10 10 0 1 1-5.93-9.14" />
      <polyline points="22 4 12 14.01 9 11.01" />
    </svg>
  ),
  settings: (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z" />
    </svg>
  ),
  chevronLeft: (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <polyline points="15 18 9 12 15 6" />
    </svg>
  ),
  chevronRight: (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <polyline points="9 18 15 12 9 6" />
    </svg>
  ),
};

export function Sidebar({ active, compact, onNavigate, onToggleCompact }: SidebarProps) {
  const studioWorkspaces = workspaces.filter(w => w.section === "studio" && w.visibleInSidebar);
  const createWorkspaces = workspaces.filter(w => w.section === "create" && w.visibleInSidebar);
  const libraryWorkspaces = workspaces.filter(w => w.section === "library" && w.visibleInSidebar);
  const systemWorkspaces = workspaces.filter(w => w.section === "system" && w.visibleInSidebar);

  return (
    <aside className={`sidebar ${compact ? "sidebar--collapsed" : ""}`}>
      <div className="sidebar__header">
        <div className="sidebar__brand">
          <div className="sidebar__logo">N</div>
          {!compact && (
            <div className="sidebar__title">
              <strong>NEXORA</strong>
              <span>GAME STUDIO</span>
            </div>
          )}
        </div>
        <button 
          className="sidebar__toggle" 
          onClick={onToggleCompact}
          title={compact ? "Expand sidebar" : "Collapse sidebar"}
          aria-label={compact ? "Expand sidebar" : "Collapse sidebar"}
          aria-expanded={!compact}
        >
          {compact ? icons.chevronRight : icons.chevronLeft}
        </button>
      </div>

      <nav className="sidebar__nav" aria-label="Studio workspaces">
        {!compact && <div className="sidebar__nav-label">Studio</div>}
        {studioWorkspaces.map((workspace) => (
          <button
            key={workspace.id}
            className={`sidebar__nav-item ${active === workspace.id ? "sidebar__nav-item--active" : ""}`}
            onClick={() => onNavigate(workspace.id)}
            title={compact ? workspace.shortLabel : undefined}
            aria-label={workspace.shortLabel}
            aria-current={active === workspace.id ? "page" : undefined}
            type="button"
          >
            <span className="sidebar__nav-icon">
              {icons[workspace.icon] || icons.home}
            </span>
            {!compact && <span className="sidebar__nav-text">{workspace.shortLabel}</span>}
          </button>
        ))}

        {!compact && createWorkspaces.length > 0 && <div className="sidebar__nav-label">Create</div>}
        {createWorkspaces.map((workspace) => (
          <button
            key={workspace.id}
            className={`sidebar__nav-item ${active === workspace.id ? "sidebar__nav-item--active" : ""}`}
            onClick={() => onNavigate(workspace.id)}
            title={compact ? workspace.shortLabel : undefined}
            aria-label={workspace.shortLabel}
            aria-current={active === workspace.id ? "page" : undefined}
            type="button"
          >
            <span className="sidebar__nav-icon">
              {icons[workspace.icon] || icons.sparkles}
            </span>
            {!compact && <span className="sidebar__nav-text">{workspace.shortLabel}</span>}
          </button>
        ))}

        {!compact && libraryWorkspaces.length > 0 && <div className="sidebar__nav-label">Library</div>}
        {libraryWorkspaces.map((workspace) => (
          <button
            key={workspace.id}
            className={`sidebar__nav-item ${active === workspace.id ? "sidebar__nav-item--active" : ""}`}
            onClick={() => onNavigate(workspace.id)}
            title={compact ? workspace.shortLabel : undefined}
            aria-label={workspace.shortLabel}
            aria-current={active === workspace.id ? "page" : undefined}
            type="button"
          >
            <span className="sidebar__nav-icon">
              {icons[workspace.icon] || icons.image}
            </span>
            {!compact && <span className="sidebar__nav-text">{workspace.shortLabel}</span>}
          </button>
        ))}

        {!compact && <div className="sidebar__nav-label">System</div>}
        {systemWorkspaces.map((workspace) => (
          <button
            key={workspace.id}
            className={`sidebar__nav-item ${active === workspace.id ? "sidebar__nav-item--active" : ""}`}
            onClick={() => onNavigate(workspace.id)}
            title={compact ? workspace.shortLabel : undefined}
            aria-label={workspace.shortLabel}
            aria-current={active === workspace.id ? "page" : undefined}
            type="button"
          >
            <span className="sidebar__nav-icon">
              {icons[workspace.icon] || icons.settings}
            </span>
            {!compact && <span className="sidebar__nav-text">{workspace.shortLabel}</span>}
          </button>
        ))}
      </nav>

      <div className="sidebar__footer">
        <div className="sidebar__status">
          <span className="sidebar__status-dot" />
          {!compact && <span>Local-first workspace</span>}
        </div>
      </div>
    </aside>
  );
}
