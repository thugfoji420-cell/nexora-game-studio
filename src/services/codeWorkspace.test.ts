import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  detectProjectType,
  listProjectFiles,
  openUnityProject,
  presentCodeWorkspaceError,
  readProjectFile,
  readUnityConsoleErrors,
  runProjectCommand,
  UNITY_CHECK_COMMAND,
  verifyUnityCompile,
  writeProjectFile,
} from "./codeWorkspace";

describe("code workspace service", () => {
  beforeEach(() => invoke.mockReset());

  it("uses the exact code workspace command contracts", async () => {
    invoke.mockResolvedValue([]);

    await detectProjectType();
    await listProjectFiles();
    await readProjectFile("src/main.rs");
    await writeProjectFile("src/main.rs", "fn main() {}");
    await runProjectCommand("gradlew.bat assembleDebug");
    await readUnityConsoleErrors();
    await verifyUnityCompile();
    await openUnityProject();

    expect(invoke.mock.calls).toEqual([
      ["project_detect_type"],
      ["project_list_files"],
      ["project_read_file", { relPath: "src/main.rs" }],
      ["project_write_file", { relPath: "src/main.rs", content: "fn main() {}" }],
      ["run_project_command", { command: "gradlew.bat assembleDebug" }],
      ["unity_console_errors"],
      ["unity_verify"],
      ["unity_open_project"],
    ]);
  });

  it("keeps the Unity compile check's sentinel command stable", () => {
    // The self-fix loop recognizes Unity console checks by this exact value.
    expect(UNITY_CHECK_COMMAND).toBe("unity://console");
  });

  it("passes the detected actions and command results through untouched", async () => {
    const type = {
      kinds: ["android"],
      actions: [{ label: "Build debug APK", command: "gradlew.bat assembleDebug" }],
      notes: ["Debug APK output: app/build/outputs/apk/debug/"],
    };
    invoke.mockResolvedValueOnce(type);
    await expect(detectProjectType()).resolves.toEqual(type);

    const outcome = {
      command: "gradlew.bat assembleDebug",
      exitCode: 0,
      stdout: "BUILD SUCCESSFUL",
      stderr: "",
      timedOut: false,
      truncated: false,
      spawnError: null,
      durationMs: 4200,
    };
    invoke.mockResolvedValueOnce(outcome);
    await expect(runProjectCommand("gradlew.bat assembleDebug")).resolves.toEqual(outcome);
  });

  it("normalizes string and Error feedback", () => {
    expect(presentCodeWorkspaceError("no project open")).toBe("no project open");
    expect(presentCodeWorkspaceError(new Error("file too large"))).toBe("file too large");
    expect(presentCodeWorkspaceError({ reason: "unknown" })).toBe(
      "The code workspace operation could not be completed.",
    );
  });
});
