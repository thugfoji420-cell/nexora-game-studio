import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { archiveProject, closeProject, createProject, deleteProject, diagnoseProjectOpen, getCurrentProject, getRecentProjects, openProject, openRecoveryOptions, presentProjectError, projectDiagnosisSummary } from "./core";
import type { ProjectDiagnosis } from "../types/core";

describe("project core service", () => {
  beforeEach(() => invoke.mockReset());

  it("uses the exact project command contracts", async () => {
    invoke.mockResolvedValue(undefined);

    await createProject("C:\\Games\\Nexora", "Nexora");
    await openProject("C:\\Games\\Nexora");
    await closeProject();
    await getCurrentProject();
    await getRecentProjects();
    await archiveProject("C:\\Games\\Nexora");
    await deleteProject("C:\\Games\\Nexora");

    expect(invoke.mock.calls).toEqual([
      ["create_project", { root: "C:\\Games\\Nexora", name: "Nexora", engineScope: null }],
      ["open_project", { root: "C:\\Games\\Nexora", engineScope: null, recoveries: null }],
      ["close_project"],
      ["get_current_project"],
      ["get_recent_projects"],
      ["archive_project", { root: "C:\\Games\\Nexora" }],
      ["delete_project", { root: "C:\\Games\\Nexora" }],
    ]);
  });

  it("forwards the engine scope when one is provided", async () => {
    invoke.mockResolvedValue(undefined);

    await createProject("C:\\Games\\Nexora", "Nexora", "3d");
    await openProject("C:\\Games\\Nexora", "image");

    expect(invoke.mock.calls).toEqual([
      ["create_project", { root: "C:\\Games\\Nexora", name: "Nexora", engineScope: "3d" }],
      ["open_project", { root: "C:\\Games\\Nexora", engineScope: "image", recoveries: null }],
    ]);
  });

  it("passes user-approved recoveries through to open_project", async () => {
    invoke.mockResolvedValue(undefined);

    await openProject("C:\\Games\\Nexora", undefined, ["restore_manifest", "force_unlock"]);
    await diagnoseProjectOpen("C:\\Games\\Nexora");

    expect(invoke.mock.calls).toEqual([
      ["open_project", { root: "C:\\Games\\Nexora", engineScope: null, recoveries: ["restore_manifest", "force_unlock"] }],
      ["project_open_diagnose", { root: "C:\\Games\\Nexora" }],
    ]);
  });

  it("preserves rooted recent project records", async () => {
    const recent = [{ root: "C:\\Games\\Nexora", manifest: { schemaVersion: 1, projectId: "p1", name: "Nexora", createdAtMs: 1, formatVersion: "1" } }];
    invoke.mockResolvedValue(recent);
    await expect(getRecentProjects()).resolves.toEqual(recent);
  });

  it("normalizes string and Error feedback", () => {
    expect(presentProjectError("not a project root")).toBe("not a project root");
    expect(presentProjectError(new Error("project is already open"))).toBe("project is already open");
    expect(presentProjectError({ reason: "unknown" })).toBe("Project operation failed.");
  });
});

describe("project-open recovery options (pure)", () => {
  const diagnosis = (overrides: Partial<ProjectDiagnosis>): ProjectDiagnosis => ({
    root: "C:\\Games\\Nexora",
    rootExists: true,
    manifestPresent: true,
    manifestOk: true,
    databasePresent: true,
    databaseOk: true,
    lock: null,
    recoverableProjectId: null,
    recoveries: [],
    ...overrides,
  });

  it("offers a manifest restore that keeps the project id — assets stay linked", () => {
    const options = openRecoveryOptions(diagnosis({
      manifestOk: false,
      recoverableProjectId: "proj-123",
      recoveries: ["restore_manifest"],
    }));

    expect(options.map((option) => option.action)).toEqual(["restore_manifest"]);
    expect(options[0].danger).toBe(false);
    expect(options[0].detail).toContain("proj-123");
    expect(options[0].actions).toEqual(["restore_manifest"]);
  });

  it("offers a fresh database as the destructive option, last", () => {
    const options = openRecoveryOptions(diagnosis({
      manifestOk: false,
      databasePresent: true,
      databaseOk: false,
      recoveries: ["restore_manifest", "reset_database"],
    }));

    // Data-preserving repair first; the dangerous one is marked as such.
    expect(options.map((option) => option.action)).toEqual(["restore_manifest", "reset_database"]);
    expect(options[1].danger).toBe(true);
    expect(options[1].detail).toContain("archived aside");
  });

  it("folds a blocking lock into every repair instead of a separate button", () => {
    const options = openRecoveryOptions(diagnosis({
      manifestOk: false,
      lock: { pid: 4321, host: "desktop", acquiredAtMs: 1, corrupt: false, blocking: true },
      recoveries: ["restore_manifest", "force_unlock"],
    }));

    expect(options.map((option) => option.action)).toEqual(["restore_manifest"]);
    expect(options[0].actions).toEqual(["restore_manifest", "force_unlock"]);
  });

  it("offers lock takeover alone only when the files are healthy", () => {
    const options = openRecoveryOptions(diagnosis({
      lock: { pid: 4321, host: "desktop", acquiredAtMs: 1, corrupt: false, blocking: true },
      recoveries: ["force_unlock"],
    }));

    expect(options.map((option) => option.action)).toEqual(["force_unlock"]);
    expect(options[0].danger).toBe(true);
    expect(options[0].detail).toContain("4321");
  });

  it("never offers recovery for a healthy project or a plain folder", () => {
    expect(openRecoveryOptions(diagnosis({}))).toEqual([]);
    expect(openRecoveryOptions(diagnosis({
      rootExists: true,
      manifestPresent: false,
      databasePresent: false,
      manifestOk: false,
      databaseOk: false,
      recoveries: [],
    }))).toEqual([]);
  });

  it("summarizes what is actually broken", () => {
    expect(projectDiagnosisSummary(diagnosis({ manifestPresent: false, manifestOk: false }))).toBe(
      "The project file (nexora.project.json) is missing.",
    );
    expect(projectDiagnosisSummary(diagnosis({
      databaseOk: false,
      lock: { pid: 77, host: "desktop", acquiredAtMs: 1, corrupt: false, blocking: true },
    }))).toBe(
      "The project database (nexora.db) is damaged. Another Nexora session holds this project (pid 77).",
    );
    expect(projectDiagnosisSummary(diagnosis({}))).toBe("");
  });
});
