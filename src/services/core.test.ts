import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { archiveProject, closeProject, createProject, deleteProject, diagnoseProjectOpen, getCurrentProject, getRecentProjects, openProject, openRecoveryOptions, presentProjectError, projectDiagnosisSummary } from "./core";
import type { ProjectDiagnosis, ProjectLockDiagnosis } from "../types/core";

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
      ["open_project", { root: "C:\\Games\\Nexora", engineScope: null, recoveries: null, forceUnlockConfirmation: null }],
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
      ["open_project", { root: "C:\\Games\\Nexora", engineScope: "image", recoveries: null, forceUnlockConfirmation: null }],
    ]);
  });

  it("passes user-approved recoveries through to open_project", async () => {
    invoke.mockResolvedValue(undefined);

    await openProject("C:\\Games\\Nexora", undefined, ["restore_manifest", "force_unlock"]);
    await diagnoseProjectOpen("C:\\Games\\Nexora");

    expect(invoke.mock.calls).toEqual([
      ["open_project", { root: "C:\\Games\\Nexora", engineScope: null, recoveries: ["restore_manifest", "force_unlock"], forceUnlockConfirmation: null }],
      ["project_open_diagnose", { root: "C:\\Games\\Nexora" }],
    ]);
  });

  it("sends the violated lock's identity with a takeover", async () => {
    invoke.mockResolvedValue(undefined);

    await openProject("C:\\Games\\Nexora", undefined, ["force_unlock"], "0123456789abcdef0123456789abcdef");

    expect(invoke.mock.calls).toEqual([
      ["open_project", {
        root: "C:\\Games\\Nexora",
        engineScope: null,
        recoveries: ["force_unlock"],
        forceUnlockConfirmation: "0123456789abcdef0123456789abcdef",
      }],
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
    lockState: "free",
    recoverableProjectId: null,
    recoveries: [],
    ...overrides,
  });

  const heldLock = (overrides: Partial<ProjectLockDiagnosis> = {}): ProjectLockDiagnosis => ({
    pid: 4321,
    host: "desktop",
    acquiredAtMs: 1,
    corrupt: false,
    blocking: true,
    state: "live",
    confirmation: "0123456789abcdef0123456789abcdef",
    detail: "owner pid 4321 on desktop",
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
      lock: heldLock(),
      recoveries: ["restore_manifest", "force_unlock"],
    }));

    expect(options.map((option) => option.action)).toEqual(["restore_manifest"]);
    expect(options[0].actions).toEqual(["restore_manifest", "force_unlock"]);
    // The takeover is bound to the lock the diagnosis showed, not to a boolean.
    expect(options[0].confirmation).toBe(heldLock().confirmation);
  });

  it("marks a repair that must take over the lock as dangerous and names the holder", () => {
    const options = openRecoveryOptions(diagnosis({
      manifestOk: false,
      lock: heldLock(),
      recoveries: ["restore_manifest", "force_unlock"],
    }));

    expect(options).toHaveLength(1);
    // The data-preserving repair is still risky here: it displaces a lock.
    expect(options[0].danger).toBe(true);
    expect(options[0].detail).toContain("Rebuilds nexora.project.json");
    expect(options[0].detail).toContain("must be taken over first");
    expect(options[0].detail).toContain("pid 4321");
    expect(options[0].confirmation).toBe(heldLock().confirmation);
  });

  it("offers lock takeover alone only when the files are healthy", () => {
    const options = openRecoveryOptions(diagnosis({
      lock: heldLock(),
      recoveries: ["force_unlock"],
    }));

    expect(options.map((option) => option.action)).toEqual(["force_unlock"]);
    expect(options[0].danger).toBe(true);
    expect(options[0].detail).toContain("4321");
    expect(options[0].confirmation).toBe(heldLock().confirmation);
  });

  it("names an unverifiable or corrupt lock without inventing a pid", () => {
    const corrupt = openRecoveryOptions(diagnosis({
      lock: heldLock({ pid: null, host: null, acquiredAtMs: null, corrupt: true, state: "corrupt" }),
      recoveries: ["force_unlock"],
    }));
    expect(corrupt[0].detail).toContain("could not be verified");
    expect(corrupt[0].detail).toContain("never taken over automatically");
    expect(corrupt[0].confirmation).toBe(heldLock().confirmation);
  });

  it("does not describe a foreign-host lock as a local session", () => {
    const foreign = diagnosis({
      lock: heldLock({ pid: 4294967294, host: "another-workstation", state: "unverifiable" }),
      lockState: "unverifiable",
      recoveries: ["force_unlock"],
    });
    const options = openRecoveryOptions(foreign);
    expect(options[0].detail).toContain("another host");
    expect(options[0].detail).not.toContain("Another Nexora session holds");
    expect(projectDiagnosisSummary(foreign)).toContain("written by another-workstation");
    expect(projectDiagnosisSummary(foreign)).not.toContain("Another Nexora session holds");
  });

  it("does not promise a takeover the backend did not offer", () => {
    // An unreadable lock blocks the open but cannot be displaced, so the
    // diagnosis offers no force_unlock. A repair must not carry one: it would
    // run, then fail closed with a message about a takeover the user never got.
    const options = openRecoveryOptions(diagnosis({
      manifestOk: false,
      lock: heldLock({ state: "unavailable", corrupt: true, confirmation: "" }),
      lockState: "unavailable",
      recoveries: ["restore_manifest"],
    }));

    expect(options.map((option) => option.action)).toEqual(["restore_manifest"]);
    expect(options[0].actions).toEqual(["restore_manifest"]);
    expect(options[0].confirmation).toBeUndefined();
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
      lock: heldLock({ pid: 77 }),
    }))).toBe(
      "The project database (nexora.db) is damaged. Another Nexora session holds this project (pid 77). Close that session (or quit Nexora) before opening it here: a live session releases its lock when it closes, and it cannot be taken over while it is running.",
    );
    expect(projectDiagnosisSummary(diagnosis({}))).toBe("");
  });
});
