import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";

import {
  CLEANUP_ALLOWLIST,
  buildTargets,
  collectStorageReport,
  formatBytes,
  isAllowlistedForCleanup,
  isInside,
  isProtectedPath,
  measurePath,
  planCleanup,
} from "./storage_report.mjs";

const tmp = () => fs.mkdtempSync(path.join(os.tmpdir(), "nexora-storage-test-"));
const worktree = path.join(os.tmpdir(), "nexora-wt");
const mainCheckout = path.join(os.tmpdir(), "nexora-main");
const localAppData = path.join(os.tmpdir(), "nexora-lad");

describe("storage report path safety", () => {
  it("recognizes containment without being fooled by traversal or prefixes", () => {
    expect(isInside(worktree, path.join(worktree, "src-tauri", "target"))).toBe(true);
    expect(isInside(worktree, path.join(worktree, "..", "elsewhere"))).toBe(false);
    expect(isInside(worktree, "C:\\Windows\\System32")).toBe(false);
    // A sibling whose name starts with the root name is not inside it.
    expect(isInside(worktree, `${worktree}-evil\\x`)).toBe(false);
  });

  it("allows cleanup only for the exact allowlisted cache directories", () => {
    const debug = path.join(worktree, "src-tauri", "target", "debug");
    expect(isAllowlistedForCleanup(debug, worktree)).toBe(true);
    expect(isAllowlistedForCleanup(path.join(debug, "deps"), worktree)).toBe(true);
    expect(isAllowlistedForCleanup(path.join(worktree, "dist"), worktree)).toBe(true);
    // Never release builds, dependencies, project files or traversal.
    expect(isAllowlistedForCleanup(path.join(worktree, "src-tauri", "target", "release"), worktree)).toBe(false);
    expect(isAllowlistedForCleanup(path.join(worktree, "node_modules"), worktree)).toBe(false);
    expect(isAllowlistedForCleanup(path.join(worktree, "src"), worktree)).toBe(false);
    expect(isAllowlistedForCleanup(path.join(worktree, "src-tauri", "target", "debug", "..", "..", ".."), worktree)).toBe(false);
    expect(isAllowlistedForCleanup("C:\\Windows", worktree)).toBe(false);
    expect(isAllowlistedForCleanup(path.join(worktree, "dist-evil"), worktree)).toBe(false);
    expect(CLEANUP_ALLOWLIST).toHaveLength(2);
  });

  it("protects app data, AI weights, the installed app and the main checkout", () => {
    const roots = {
      worktreeRoot: worktree,
      mainRoot: mainCheckout,
      appDataRoot: path.join(localAppData, "com.nexora.gamestudio"),
      localAppDataRoot: localAppData,
    };
    for (const candidate of [
      path.join(localAppData, "com.nexora.gamestudio", "chat_history.db"),
      path.join(localAppData, "NexoraGameStudio", "models"),
      path.join(localAppData, "Programs", "Nexora Game Studio", "nexora-game-studio.exe"),
      path.join(mainCheckout, "src-tauri", "target"),
      path.join(worktree, "src"),
      path.join(worktree, "src-tauri", "target", "release"),
      path.join(worktree, "..", "other-worktree"),
    ]) {
      expect(isProtectedPath(candidate, roots), candidate).toBe(true);
    }
    expect(isProtectedPath(path.join(worktree, "src-tauri", "target", "debug"), roots)).toBe(false);
    expect(isProtectedPath(path.join(worktree, "dist"), roots)).toBe(false);
  });

  it("a missing root protects everything instead of allowing everything", () => {
    expect(isProtectedPath(path.join(worktree, "src-tauri", "target", "debug"), {})).toBe(true);
  });
});

describe("storage measurement", () => {
  it("sums nested files and reports a missing path without failing", () => {
    const root = tmp();
    fs.mkdirSync(path.join(root, "a", "b"), { recursive: true });
    fs.writeFileSync(path.join(root, "a", "one.txt"), "12345");
    fs.writeFileSync(path.join(root, "a", "b", "two.txt"), "123");
    const measured = measurePath(root);
    expect(measured.exists).toBe(true);
    expect(measured.bytes).toBe(8);
    expect(measured.files).toBe(2);

    const missing = measurePath(path.join(root, "nope"));
    expect(missing).toEqual({ bytes: 0, files: 0, exists: false, error: null });
  });

  it("reports a permission error rather than throwing", () => {
    const failing = {
      lstatSync: () => {
        throw Object.assign(new Error("denied"), { code: "EACCES" });
      },
    };
    const measured = measurePath(worktree, failing);
    expect(measured.exists).toBe(false);
    expect(measured.error).toContain("denied");
  });

  it("formats sizes for humans", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(2048)).toBe("2.0 KB");
    expect(formatBytes(9_900_000_000)).toBe("9.2 GB");
  });
});

describe("storage report content", () => {
  it("covers the required locations and marks protected ones", () => {
    const report = collectStorageReport({
      worktreeRoot: worktree,
      mainRoot: mainCheckout,
      appDataRoot: path.join(localAppData, "com.nexora.gamestudio"),
      localAppDataRoot: localAppData,
      tempDir: os.tmpdir(),
    });
    const ids = report.targets.map((target) => target.id);
    for (const id of [
      "worktree-debug",
      "worktree-release",
      "worktree-target-other",
      "worktree-node-modules",
      "worktree-dist",
      "worktree-installer",
      "main-target",
      "app-data",
      "app-data-config",
      "app-data-logs",
      "ai-weights",
      "webview-profile",
      "installed-app",
      "temp-verification",
    ]) {
      expect(ids, id).toContain(id);
    }
    const byId = Object.fromEntries(report.targets.map((target) => [target.id, target]));
    expect(byId["worktree-debug"].cleanupEligible).toBe(true);
    expect(byId["worktree-debug"].regeneratable).toBe(true);
    expect(byId["worktree-release"].cleanupEligible).toBe(false);
    expect(byId["ai-weights"].risk).toBe("protected");
    expect(byId["app-data"].risk).toBe("protected");
    expect(byId["main-target"].risk).toBe("protected");
    expect(report.mode).toBe("read-only");
    expect(report.deletionPerformed).toBe(false);
  });

  it("marks the debug cache as reclaimable and release as not", () => {
    const report = collectStorageReport({
      worktreeRoot: worktree,
      localAppDataRoot: localAppData,
      tempDir: os.tmpdir(),
    });
    const debug = report.targets.find((target) => target.id === "worktree-debug");
    const release = report.targets.find((target) => target.id === "worktree-release");
    expect(debug.countsTowardReclaimable).toBe(true);
    expect(release.countsTowardReclaimable).toBe(false);
  });

  it("the cleanup plan never includes a protected path and never executes", () => {
    const root = tmp();
    fs.mkdirSync(path.join(root, "src-tauri", "target", "debug"), { recursive: true });
    fs.writeFileSync(path.join(root, "src-tauri", "target", "debug", "big.bin"), "x".repeat(64));
    fs.mkdirSync(path.join(root, "src-tauri", "target", "release"), { recursive: true });
    fs.writeFileSync(path.join(root, "src-tauri", "target", "release", "app.exe"), "y".repeat(64));

    const report = collectStorageReport({
      worktreeRoot: root,
      localAppDataRoot: localAppData,
      tempDir: os.tmpdir(),
    });
    const plan = planCleanup(report, root);

    expect(plan.executed).toBe(false);
    expect(plan.deletionPerformed).toBe(false);
    expect(plan.requiresExplicitOptIn).toBe(true);
    const candidatePaths = plan.candidates.map((candidate) => candidate.path);
    expect(candidatePaths.some((candidate) => candidate.endsWith(path.join("target", "debug")))).toBe(true);
    expect(candidatePaths.some((candidate) => candidate.includes("release"))).toBe(false);
    expect(plan.blocked.some((entry) => entry.reason === "protected path")).toBe(true);

    // The files are still there: the plan is a description, not an action.
    expect(fs.existsSync(path.join(root, "src-tauri", "target", "debug", "big.bin"))).toBe(true);
    expect(fs.existsSync(path.join(root, "src-tauri", "target", "release", "app.exe"))).toBe(true);
  });

  it("builds a catalog without touching the filesystem", () => {
    const targets = buildTargets({ worktreeRoot: worktree, localAppDataRoot: localAppData });
    expect(targets.length).toBeGreaterThan(5);
    for (const target of targets) {
      expect(path.isAbsolute(target.path)).toBe(true);
      expect(target.category).toBeTruthy();
      expect(target.recommendation).toBeTruthy();
      expect(target.risk).toBeTruthy();
    }
  });
});
