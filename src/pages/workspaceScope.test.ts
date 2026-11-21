import { describe, expect, it } from "vitest";
import { projectToOpenForWorkspace, scopeForWorkspace } from "./workspaceScope";
import type { EngineProjectScope, ProjectInfo } from "../types/core";

const project = (root: string): ProjectInfo =>
  ({ root, manifest: { projectId: root, engineScope: "image" } }) as unknown as ProjectInfo;

const engineProjects = (
  entries: Partial<Record<EngineProjectScope, ProjectInfo | null>> = {},
): Record<EngineProjectScope, ProjectInfo | null> => ({
  image: null,
  video: null,
  "3d": null,
  studio: null,
  ...entries,
});

describe("scopeForWorkspace", () => {
  it("keeps 3D Review on the project that is already open", () => {
    // Regression: mapping the review stage to "studio" made App's scope sync
    // close a project of another scope, so the review queue was always empty.
    expect(scopeForWorkspace("model3d-review")).toBeNull();
  });

  it("keeps the generator scopes", () => {
    expect(scopeForWorkspace("image-generator")).toBe("image");
    expect(scopeForWorkspace("video-generator")).toBe("video");
    expect(scopeForWorkspace("model3d-generator")).toBe("3d");
    expect(scopeForWorkspace("hunyuan-generator")).toBe("studio");
  });

  it("leaves non-engine workspaces unsynced", () => {
    expect(scopeForWorkspace("projects")).toBeNull();
    expect(scopeForWorkspace("jobs")).toBeNull();
  });
});

describe("projectToOpenForWorkspace", () => {
  const crate = project("C:/evidence/crate");
  const studio = project("C:/evidence/studio");

  it("never replaces the project that is already open", () => {
    // Regression: navigating to Hunyuan Generator used to swap or close the
    // crate project because the studio scope had nothing (or something else) on
    // file, discarding the user's open project.
    expect(projectToOpenForWorkspace("hunyuan-generator", crate, engineProjects({ studio }))).toBeNull();
    expect(projectToOpenForWorkspace("hunyuan-generator", crate, engineProjects())).toBeNull();
    expect(projectToOpenForWorkspace("model3d-review", crate, engineProjects({ studio }))).toBeNull();
  });

  it("fills an empty slot from the workspace's own engine project", () => {
    expect(projectToOpenForWorkspace("hunyuan-generator", null, engineProjects({ studio }))).toBe(studio);
    expect(projectToOpenForWorkspace("image-generator", null, engineProjects({ image: crate }))).toBe(crate);
  });

  it("does nothing when there is nothing to fill it with", () => {
    expect(projectToOpenForWorkspace("hunyuan-generator", null, engineProjects())).toBeNull();
    expect(projectToOpenForWorkspace("projects", null, engineProjects({ studio }))).toBeNull();
    expect(projectToOpenForWorkspace("jobs", crate, engineProjects({ studio }))).toBeNull();
  });
});
