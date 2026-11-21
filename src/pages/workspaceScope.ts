import type { EngineProjectScope, ProjectInfo } from "../types/core";
import type { WorkspaceId } from "./workspaces";

/**
 * Which engine project scope a workspace keeps open.
 *
 * `null` means "leave whatever project is open alone". 3D Review is the one
 * stage that reviews the assets of the *currently open* project (its queue is
 * the project's `model3d.processing` jobs), so it must not force a scope sync:
 * doing that for a project of another scope closed it and the review list could
 * only ever be empty.
 */
export function scopeForWorkspace(workspace: WorkspaceId): EngineProjectScope | null {
  if (workspace === "image-generator") return "image";
  if (workspace === "video-generator") return "video";
  // 3D Engine owns the "3d" project scope. 3D Studio uses its own "studio"
  // scope so the two never share projects.
  if (workspace === "model3d-generator") return "3d";
  if (workspace === "hunyuan-generator") return "studio";
  if (workspace === "model3d-review") return null;
  return null;
}

/**
 * The project a workspace may open on arrival, or `null` to leave the active
 * project exactly as it is.
 *
 * Navigation never closes or replaces an open project. The scope map used to
 * close whatever was open whenever the workspace's engine had no project on
 * file, and the next command then silently opened the scratch project — a
 * project the user had opened was discarded just by changing screens. With a
 * project already open the answer is always "leave it alone"; with none open a
 * workspace may still pick up the project recorded for its engine.
 */
export function projectToOpenForWorkspace(
  workspace: WorkspaceId,
  currentProject: ProjectInfo | null,
  engineProjects: Record<EngineProjectScope, ProjectInfo | null>,
): ProjectInfo | null {
  if (currentProject) return null;
  const scope = scopeForWorkspace(workspace);
  if (!scope) return null;
  return engineProjects[scope] ?? null;
}
