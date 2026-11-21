export const workspaceIds = [
  "studio-chat",
  "code-studio",
  "projects",
  "assets",
  "jobs",
  "providers",
  "image-generator",
  "video-generator",
  "model3d-generator",
  "hunyuan-generator",
  "model3d-review",
  "material-studio",
  "llm-settings",
  "settings",
  "diagnostics",
] as const;

export type WorkspaceId = (typeof workspaceIds)[number];

/** Public stage names kept as aliases for deep links while every alias still
 * resolves to exactly one existing workspace implementation. */
export const workspaceAliases: Record<string, WorkspaceId> = {
  "home": "studio-chat",
  "dashboard-image-generator": "image-generator",
  "concept-studio": "image-generator",
  "image-generation": "image-generator",
  "image-approval": "image-generator",
  "video-generation": "video-generator",
  "3d-model-studio": "hunyuan-generator",
  "blender-cleanup": "model3d-review",
  "3d-approval": "model3d-review",
  "engine-deployment": "model3d-review",
  "material-texture": "material-studio",
  "texture-studio": "material-studio",
};

export interface WorkspaceDefinition {
  id: WorkspaceId;
  title: string;
  shortLabel: string;
  icon: string;
  description: string;
  section: "studio" | "create" | "library" | "system";
  visibleInSidebar: boolean;
}

export const workspaces: WorkspaceDefinition[] = [
  { id: "studio-chat", title: "Dashboard", shortLabel: "Dashboard", icon: "sparkles", description: "One prompt for everything: images, videos, 3D assets, and any application — web, Android APK, Flutter, desktop, games — with the Code Studio (files, editor, build & run) docked right inside. Chat in any language; work runs from a single prompt.", section: "studio", visibleInSidebar: true },
  { id: "code-studio", title: "Code Studio", shortLabel: "Code Studio", icon: "code", description: "Merged into the Dashboard — the same file tree, editor and build/run commands dock inside the Dashboard when you prompt for code. Deep links still open it standalone.", section: "studio", visibleInSidebar: false },
  // Kept as a deep link for existing sessions and the review flow. The
  // Dashboard is the primary 3D entry now: prompting for a 3D asset runs the
  // same Hunyuan3D → Blender → review → delivery pipeline there.
  { id: "hunyuan-generator", title: "Universal 3D Studio", shortLabel: "3D Studio", icon: "cube", description: "One-prompt asset production for any genre: concept image, Hunyuan3D generation, Blender cleanup, review, and engine delivery.", section: "create", visibleInSidebar: true },
  { id: "assets", title: "Assets", shortLabel: "Assets", icon: "image", description: "Every generated image, video and 3D master, with its provenance, review state and delivery status.", section: "library", visibleInSidebar: true },
  { id: "providers", title: "Providers", shortLabel: "Providers", icon: "server", description: "Inspect hardware and manage local providers by capability, health, compatibility, and license.", section: "system", visibleInSidebar: true },
  { id: "settings", title: "Settings", shortLabel: "Settings", icon: "settings", description: "Shell preferences stored locally on this Windows account.", section: "system", visibleInSidebar: true },
  { id: "projects", title: "Projects", shortLabel: "Projects", icon: "folder", description: "Create, open, close, and manage recent local Nexora projects.", section: "studio", visibleInSidebar: false },
  { id: "jobs", title: "Processing Jobs", shortLabel: "Jobs", icon: "activity", description: "Monitor durable project jobs and run safe queue diagnostics.", section: "studio", visibleInSidebar: false },
  { id: "image-generator", title: "Image Generation", shortLabel: "Image Gen", icon: "palette", description: "Create, review, and approve 2D images before they can enter the 3D pipeline.", section: "create", visibleInSidebar: true },
  { id: "video-generator", title: "Video Generation", shortLabel: "Video Gen", icon: "film", description: "Prompt-to-video workspace for the local ComfyUI engine: provider state, motion controls, previews and history.", section: "create", visibleInSidebar: true },
  { id: "model3d-generator", title: "3D Generator", shortLabel: "3D Gen", icon: "box", description: "Create managed GLB assets through an explicitly compatible 3D generation provider.", section: "create", visibleInSidebar: false },
  { id: "model3d-review", title: "3D Approval & Deployment", shortLabel: "3D Review", icon: "check-circle", description: "Review Blender-cleaned 3D assets, approve the final artifact, and deploy to a validated target.", section: "create", visibleInSidebar: false },
  { id: "material-studio", title: "Material & Texture", shortLabel: "Materials", icon: "palette", description: "Texture any existing 3D model: UV inspection, texture application in Blender, review, and a separate approved output that never overwrites the source.", section: "create", visibleInSidebar: true },
  { id: "llm-settings", title: "AI Settings", shortLabel: "AI Settings", icon: "settings", description: "The app's own AI brain — connect Gemini, Nvidia NIM, or any OpenAI-compatible endpoint (LM Studio, Ollama, vLLM) with your API key.", section: "system", visibleInSidebar: true },
  { id: "diagnostics", title: "Diagnostics", shortLabel: "Diagnostics", icon: "activity", description: "Surface chat-failure and engine-recovery logs from the local application log and export them in one click.", section: "system", visibleInSidebar: true },
];

export function isWorkspaceId(value: string): value is WorkspaceId {
  return workspaceIds.includes(value as WorkspaceId);
}

export function resolveWorkspaceId(value: string): WorkspaceId | null {
  if (isWorkspaceId(value)) return value;
  return workspaceAliases[value] ?? null;
}

export function getWorkspaceById(id: WorkspaceId): WorkspaceDefinition | undefined {
  return workspaces.find(w => w.id === id);
}
