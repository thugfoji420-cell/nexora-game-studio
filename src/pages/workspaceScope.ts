import type { EngineProjectScope } from "../types/core";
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
