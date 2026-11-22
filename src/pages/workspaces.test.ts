import { describe, expect, it } from "vitest";
import { isWorkspaceId, workspaces } from "./workspaces";
import type { WorkspaceId } from "./workspaces";

describe("workspace navigation", () => {
  it("provides one unique destination for every workspace in stable order", () => {
    const ids = workspaces.map(({ id }) => id);
    expect(new Set(ids).size).toBe(15);
    expect(ids).toEqual(["studio-chat", "code-studio", "hunyuan-generator", "assets", "providers", "settings", "projects", "jobs", "image-generator", "video-generator", "model3d-generator", "model3d-review", "material-studio", "llm-settings", "diagnostics"]);
  });

  it("exposes only the user-facing workspaces in the sidebar", () => {
    // Code Studio is no longer a sidebar destination — it is merged into
    // the Dashboard as a docked code workspace.
    // The generation studios are user-facing: hiding them left Image Gen, Video
    // Gen and the 3D Studio reachable only by typing a hash URL.
    const visible = workspaces.filter((w) => w.visibleInSidebar);
    expect(visible.map(({ id }) => id)).toEqual([
      "studio-chat",
      "hunyuan-generator",
      "assets",
      "providers",
      "settings",
      "image-generator",
      "video-generator",
      "material-studio",
      "llm-settings",
      "diagnostics",
    ]);
  });

  it("keeps developer and deep-link-only workspaces out of the sidebar", () => {
    // Code Studio docks in the Dashboard; the generic 3D generator and the
    // approval stage are reached from the studios, never by browsing.
    const hidden = workspaces.filter((w) => !w.visibleInSidebar);
    expect(hidden.map(({ id }) => id)).toEqual(["code-studio", "projects", "jobs", "model3d-generator", "model3d-review"]);
  });

  it("registers Code Studio as merged into the Dashboard", () => {
    // The merge contract: Code Studio keeps its identity and deep links but
    // docks inside the Dashboard instead of living in the sidebar.
    expect(workspaces.find(({ id }) => id === "code-studio")).toMatchObject({
      title: "Code Studio",
      shortLabel: "Code Studio",
      icon: "code",
      section: "studio",
      visibleInSidebar: false,
    });
    expect(workspaces.find(({ id }) => id === "code-studio")?.description).toContain(
      "Merged into the Dashboard",
    );
    // Its app-building coverage (APK/web/desktop) now sits on the Dashboard.
    expect(workspaces.find(({ id }) => id === "studio-chat")?.description).toContain(
      "Android APK",
    );
  });

  it("registers Diagnostics as a user-facing sidebar destination", () => {
    expect(workspaces.find(({ id }) => id === "diagnostics")).toMatchObject({
      title: "Diagnostics",
      shortLabel: "Diagnostics",
      icon: "activity",
      section: "system",
      visibleInSidebar: true,
    });
    expect(workspaces.find(({ id }) => id === "diagnostics")?.description).toContain(
      "engine-recovery",
    );
  });

  it("registers the AI settings workspace (own-AI brain, no external gateway)", () => {
    const removed = ["ai-chat", "ai-design"] as const;
    for (const id of removed) {
      expect(workspaces.some((w) => w.id === (id as unknown as WorkspaceId))).toBe(false);
    }
    expect(workspaces.find(({ id }) => id === "llm-settings")).toMatchObject({ title: "AI Settings", shortLabel: "AI Settings", icon: "settings", section: "system" });
  });

  it("registers the Dashboard (AI Studio agent) workspace as the first sidebar destination", () => {
    const studioChat = workspaces.find(({ id }) => id === "studio-chat");
    expect(studioChat).toMatchObject({ title: "Dashboard", section: "studio", visibleInSidebar: true });
    expect(workspaces[0].id).toBe("studio-chat");
    // The old home route must resolve to the Dashboard now.
    expect(isWorkspaceId("home")).toBe(false);
  });

  it("assigns workspaces to the correct sidebar sections", () => {
    expect(workspaces.find(({ id }) => id === "projects")?.section).toBe("studio");
    expect(workspaces.find(({ id }) => id === "hunyuan-generator")?.section).toBe("create");
    expect(workspaces.find(({ id }) => id === "assets")?.section).toBe("library");
    expect(workspaces.find(({ id }) => id === "providers")?.section).toBe("system");
    expect(workspaces.find(({ id }) => id === "settings")?.section).toBe("system");
  });

  it("rejects unknown hash destinations", () => {
    expect(isWorkspaceId("projects")).toBe(true);
    expect(isWorkspaceId("assets")).toBe(true);
    expect(isWorkspaceId("image-generator")).toBe(true);
    expect(isWorkspaceId("video-generator")).toBe(true);
    expect(isWorkspaceId("model3d-generator")).toBe(true);
    expect(isWorkspaceId("model-3d-generator")).toBe(false);
  });

  it("registers the Phase 8 3D generator labels", () => {
    expect(workspaces.find(({ id }) => id === "model3d-generator")).toMatchObject({ title: "3D Generator", shortLabel: "3D Gen", icon: "box" });
  });

  it("registers the implemented Projects workspace", () => {
    expect(workspaces.find(({ id }) => id === "projects")).toMatchObject({ title: "Projects", icon: "folder" });
    expect(workspaces.find(({ id }) => id === "projects")?.description).toContain("Create, open, close");
  });

  it("describes the video workspace in user terms, not profile jargon", () => {
    const description = workspaces.find(({ id }) => id === "video-generator")?.description ?? "";
    expect(description).toContain("Prompt-to-video");
    expect(description).toContain("ComfyUI");
    expect(description).not.toContain("stock ComfyUI Wan 2.1 T2V 1.3B low-VRAM");
  });

  it("gives the 3D Studio a real sidebar entry", () => {
    expect(workspaces.find(({ id }) => id === "hunyuan-generator")).toMatchObject({
      title: "Universal 3D Studio",
      shortLabel: "3D Studio",
      icon: "cube",
      visibleInSidebar: true,
    });
  });
});
