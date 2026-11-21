import { describe, expect, it } from "vitest";
import { scopeForWorkspace } from "./workspaceScope";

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
