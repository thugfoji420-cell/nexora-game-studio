#!/usr/bin/env node
/**
 * NEXORA storage hygiene report — READ ONLY.
 *
 * Measures the locations that actually consume disk for this project and says,
 * per location, what it is, whether it can be regenerated, how risky it is to
 * remove and what to do with it. Nothing is deleted, moved or truncated: this
 * file contains no deletion code at all. The phase deliberately ships reporting
 * first so a cleanup can later be a reviewed, explicitly allowlisted action.
 *
 * Protected by construction:
 *   - the app data directory (settings, chat history, databases, logs)
 *   - local AI weights and models
 *   - the installed application
 *   - the main checkout and its uncommitted work
 *   - the stash (inside the main checkout's .git)
 *   - project files and assets (the worktree minus the allowlisted caches)
 *
 * Usage:
 *   node scripts/storage_report.mjs
 *   node scripts/storage_report.mjs --json
 *   node scripts/storage_report.mjs --root <worktree> --main <main checkout>
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

/** The only paths a future cleanup may ever be allowed to target. */
export const CLEANUP_ALLOWLIST = Object.freeze(["src-tauri/target/debug", "dist"]);

const toPosix = (value) => value.replace(/\\/g, "/").replace(/\/+$/, "");

const normalize = (value) => toPosix(path.resolve(value));

const caseFold = (value) => (process.platform === "win32" ? value.toLowerCase() : value);

/** True when `candidate` is `root` or lives inside it. Never follows `..`. */
export function isInside(root, candidate) {
  if (!root || !candidate) return false;
  const resolvedRoot = normalize(root);
  const resolvedCandidate = normalize(candidate);
  const rel = path.posix.relative(caseFold(resolvedRoot), caseFold(resolvedCandidate));
  if (rel === "") return true;
  if (rel === ".." || rel.startsWith("../") || path.posix.isAbsolute(rel)) return false;
  return true;
}

/**
 * Exact allowlist match: the candidate must be one of the allowlisted
 * directories or inside one of them, and inside the worktree root.
 */
export function isAllowlistedForCleanup(candidate, worktreeRoot) {
  if (!candidate || !worktreeRoot) return false;
  const resolved = normalize(candidate);
  if (!isInside(worktreeRoot, resolved)) return false;
  return CLEANUP_ALLOWLIST.some((entry) => {
    const allowed = normalize(path.join(worktreeRoot, entry));
    if (caseFold(resolved) === caseFold(allowed)) return true;
    return isInside(allowed, resolved);
  });
}

/**
 * Every path that must never be removed by this tool. Anything outside the
 * worktree is protected by default; inside it, only the allowlist is unprotected.
 */
export function isProtectedPath(candidate, roots = {}) {
  if (!candidate || !roots.worktreeRoot) return true;
  const resolved = normalize(candidate);
  if (!isInside(roots.worktreeRoot, resolved)) return true;
  return !isAllowlistedForCleanup(resolved, roots.worktreeRoot);
}

/** Recursive size with bounded, explicit error handling. Never follows links. */
export function measurePath(targetPath, fsImpl = fs) {
  try {
    const stat = fsImpl.lstatSync(targetPath);
    if (!stat.isDirectory()) {
      return { bytes: stat.size, files: 1, exists: true, error: null };
    }
    let bytes = 0;
    let files = 0;
    let unreadable = 0;
    const stack = [targetPath];
    while (stack.length > 0) {
      const dir = stack.pop();
      let entries;
      try {
        entries = fsImpl.readdirSync(dir, { withFileTypes: true });
      } catch {
        unreadable += 1;
        continue;
      }
      for (const entry of entries) {
        const full = path.join(dir, entry.name);
        if (entry.isSymbolicLink()) continue;
        if (entry.isDirectory()) {
          stack.push(full);
        } else if (entry.isFile()) {
          try {
            bytes += fsImpl.statSync(full).size;
            files += 1;
          } catch {
            unreadable += 1;
          }
        }
      }
    }
    return {
      bytes,
      files,
      exists: true,
      error: unreadable > 0 ? `${unreadable} entries could not be read` : null,
    };
  } catch (error) {
    if (error && error.code === "ENOENT") {
      return { bytes: 0, files: 0, exists: false, error: null };
    }
    return {
      bytes: 0,
      files: 0,
      exists: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
}

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 0 ? 0 : value >= 100 ? 0 : 1)} ${units[unit]}`;
}

/**
 * The catalog. Leaf build caches are listed separately from `target` totals so
 * a reclaimable figure is never double counted.
 */
export function buildTargets({
  worktreeRoot,
  mainRoot,
  appDataRoot,
  localAppDataRoot,
  tempDir = os.tmpdir(),
} = {}) {
  const targets = [];
  const add = (target) => targets.push(target);

  if (worktreeRoot) {
    add({
      id: "worktree-debug",
      label: "Feature worktree debug build cache",
      path: path.join(worktreeRoot, "src-tauri", "target", "debug"),
      category: "build-cache",
      regeneratable: true,
      risk: "low",
      recommendation: "Regeneratable (cargo debug). Eligible for a future authorized cleanup.",
      countsTowardReclaimable: true,
    });
    add({
      id: "worktree-release",
      label: "Feature worktree release build",
      path: path.join(worktreeRoot, "src-tauri", "target", "release"),
      category: "release-artifact",
      regeneratable: true,
      risk: "medium",
      recommendation: "Keep: rebuilding release costs ~5 minutes and it is the verified binary.",
      countsTowardReclaimable: false,
    });
    add({
      id: "worktree-target-other",
      label: "Feature worktree other build output (includes debug + release)",
      path: path.join(worktreeRoot, "src-tauri", "target"),
      category: "build-cache",
      regeneratable: true,
      risk: "low",
      recommendation: "Reported for context only; overlaps the two entries above.",
      countsTowardReclaimable: false,
      overlaps: true,
    });
    add({
      id: "worktree-installer",
      label: "Installer output",
      path: path.join(worktreeRoot, "src-tauri", "target", "release", "bundle"),
      category: "installer",
      regeneratable: true,
      risk: "medium",
      recommendation: "Keep the installer you distribute; it is the artifact a release needs.",
      countsTowardReclaimable: false,
    });
    add({
      id: "worktree-node-modules",
      label: "Node dependencies",
      path: path.join(worktreeRoot, "node_modules"),
      category: "dependencies",
      regeneratable: true,
      risk: "low",
      recommendation: "Regeneratable with a lockfile-preserving install; not allowlisted for cleanup.",
      countsTowardReclaimable: false,
    });
    add({
      id: "worktree-dist",
      label: "Frontend build output",
      path: path.join(worktreeRoot, "dist"),
      category: "build-cache",
      regeneratable: true,
      risk: "low",
      recommendation: "Regeneratable (vite build). Eligible for a future authorized cleanup.",
      countsTowardReclaimable: true,
    });
  }

  if (mainRoot) {
    add({
      id: "main-target",
      label: "Main checkout build output",
      path: path.join(mainRoot, "src-tauri", "target"),
      category: "build-cache",
      regeneratable: true,
      risk: "high",
      recommendation:
        "Protected: the main checkout has uncommitted user work; do not touch it from a feature worktree.",
      countsTowardReclaimable: false,
    });
  }

  if (appDataRoot) {
    add({
      id: "app-data",
      label: "Application data (settings, databases, chat history)",
      path: appDataRoot,
      category: "user-data",
      regeneratable: false,
      risk: "protected",
      recommendation: "Never delete: settings, chat history, databases and autopilot history live here.",
    });
    add({
      id: "app-data-config",
      label: "Configuration and databases",
      path: path.join(appDataRoot, "config"),
      category: "database",
      regeneratable: false,
      risk: "protected",
      recommendation: "Never delete: settings.json, chat_history.db and engine_timeline.db.",
    });
    add({
      id: "app-data-logs",
      label: "Application and engine logs",
      path: path.join(appDataRoot, "logs"),
      category: "logs",
      regeneratable: true,
      risk: "low",
      recommendation: "Debug value: export or archive before any future cleanup; never silently removed.",
    });
  }

  if (localAppDataRoot) {
    add({
      id: "ai-weights",
      label: "Local AI models and weights",
      path: path.join(localAppDataRoot, "NexoraGameStudio"),
      category: "ai-weights",
      regeneratable: false,
      risk: "protected",
      recommendation: "Never delete: multi-gigabyte model weights that take a long download to restore.",
    });
    add({
      id: "webview-profile",
      label: "WebView2 profile (cookies, cache, local storage)",
      path: path.join(localAppDataRoot, "com.nexora.gamestudio.desktop"),
      category: "webview-profile",
      regeneratable: true,
      risk: "high",
      recommendation: "Protected: holds the app's browser session; only the app may manage it.",
    });
    add({
      id: "installed-app",
      label: "Installed application",
      path: path.join(localAppDataRoot, "Programs", "Nexora Game Studio"),
      category: "installed-app",
      regeneratable: true,
      risk: "protected",
      recommendation: "Never delete from here: this is the installed app. Use the uninstaller if intended.",
    });
  }

  if (tempDir) {
    add({
      id: "temp-verification",
      label: "Verification screenshots and temporary artifacts",
      path: path.join(tempDir, "nexora-phase2a7-verify"),
      category: "temporary",
      regeneratable: true,
      risk: "low",
      recommendation: "Safe to remove manually; outside the repository, so never touched by the tool.",
    });
  }

  return targets;
}

function defaultRoots(options = {}) {
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const worktreeRoot = path.resolve(options.worktreeRoot ?? path.join(scriptDir, ".."));
  const localAppDataRoot = options.localAppDataRoot ?? process.env.LOCALAPPDATA ?? null;
  return {
    worktreeRoot,
    mainRoot: options.mainRoot ?? null,
    appDataRoot: options.appDataRoot ?? (localAppDataRoot ? path.join(localAppDataRoot, "com.nexora.gamestudio") : null),
    localAppDataRoot,
    tempDir: options.tempDir ?? os.tmpdir(),
  };
}

export function collectStorageReport(options = {}, fsImpl = fs) {
  const roots = { ...defaultRoots(options), ...options };
  const targets = buildTargets(roots).map((target) => {
    const measured = measurePath(target.path, fsImpl);
    const protectedPath = isProtectedPath(target.path, roots);
    return {
      ...target,
      ...measured,
      protected: protectedPath,
      cleanupEligible: !protectedPath && isAllowlistedForCleanup(target.path, roots.worktreeRoot),
      risk: protectedPath ? "protected" : target.risk,
    };
  });

  const totalBytes = targets
    .filter((target) => !target.overlaps)
    .reduce((sum, target) => sum + target.bytes, 0);
  const reclaimableBytes = targets
    .filter((target) => target.countsTowardReclaimable && target.cleanupEligible)
    .reduce((sum, target) => sum + target.bytes, 0);

  return {
    generatedAt: new Date().toISOString(),
    deletionPerformed: false,
    mode: "read-only",
    roots,
    targets,
    summary: {
      totalMeasuredBytes: totalBytes,
      reclaimableBytes,
      reclaimable: targets
        .filter((target) => target.countsTowardReclaimable && target.cleanupEligible)
        .map((target) => target.path),
    },
  };
}

/**
 * Describe what an authorized cleanup *would* do. It does not delete anything
 * and returns a plan only; Phase 2A.8 deliberately ships no deletion path.
 */
export function planCleanup(report, worktreeRoot) {
  const candidates = [];
  const blocked = [];
  for (const target of report.targets) {
    if (!target.exists) continue;
    if (isAllowlistedForCleanup(target.path, worktreeRoot) && !isProtectedPath(target.path, { worktreeRoot })) {
      candidates.push({
        path: target.path,
        label: target.label,
        bytes: target.bytes,
        reason: "allowlisted regeneratable build cache",
      });
    } else if (target.regeneratable) {
      blocked.push({
        path: target.path,
        label: target.label,
        reason: target.protected ? "protected path" : "outside the cleanup allowlist",
      });
    }
  }
  return {
    executed: false,
    deletionPerformed: false,
    requiresExplicitOptIn: true,
    candidates,
    blocked,
    note: "Planning only. Phase 2A.8 never deletes; a future cleanup must be an explicit, reviewed command.",
  };
}

function printReport(report, plan) {
  console.log("NEXORA storage report (READ ONLY — nothing was deleted)");
  console.log(`Generated: ${report.generatedAt}`);
  console.log("");
  const rows = report.targets
    .filter((target) => target.exists)
    .sort((a, b) => b.bytes - a.bytes)
    .map((target) => ({
      Location: target.label,
      Size: formatBytes(target.bytes),
      Category: target.category,
      Regeneratable: target.regeneratable ? "yes" : "no",
      Risk: target.risk,
      Path: target.path,
    }));
  if (rows.length === 0) {
    console.log("No measured locations exist on this machine.");
  } else {
    console.table(rows);
  }
  console.log("");
  console.log(`Total measured: ${formatBytes(report.summary.totalMeasuredBytes)}`);
  console.log(`Reclaimable (allowlisted build caches): ${formatBytes(report.summary.reclaimableBytes)}`);
  for (const target of report.targets.filter((entry) => entry.recommendation)) {
    console.log(`- ${target.label}: ${target.recommendation}`);
  }
  console.log("");
  console.log("Cleanup plan (not executed):");
  for (const candidate of plan.candidates) {
    console.log(`  would allow: ${candidate.path} (${formatBytes(candidate.bytes)})`);
  }
  for (const entry of plan.blocked) {
    console.log(`  protected:   ${entry.path} (${entry.reason})`);
  }
  console.log(plan.note);
}

function parseArgs(argv) {
  const options = { json: false };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--json") options.json = true;
    else if (arg === "--root") options.worktreeRoot = argv[++index];
    else if (arg === "--main") options.mainRoot = argv[++index];
    else if (arg === "--app-data") options.appDataRoot = argv[++index];
  }
  return options;
}

function main() {
  const options = parseArgs(process.argv.slice(2));
  const report = collectStorageReport(options);
  const plan = planCleanup(report, report.roots.worktreeRoot);
  if (options.json) {
    console.log(JSON.stringify({ report, plan }, null, 2));
  } else {
    printReport(report, plan);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
