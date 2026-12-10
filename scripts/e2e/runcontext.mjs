// Per-invocation run context: identity, paths, port reservation and ownership.
//
// This module deliberately imports nothing from lib.mjs. The launcher allocates a
// context with it BEFORE lib.mjs (and therefore the suite) is imported, so every
// value lib reads from the environment is already the run's own.
//
// Isolation model:
//   test-results/e2e-runs/<runId>/            <- evidence root (never shared)
//     profile/data, profile/webview2          <- private app state + WebView2
//     projects/                               <- private fixture copies
//     repair-lock/, composer screenshots      <- stage evidence
//     results.json, junit.xml, run.json       <- machine-readable output
//   test-results/e2e-runs/runs/<runId>.json   <- one manifest file per run
//
// Nothing under another run id is ever listed, written or removed.

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { reserveLoopbackPort } from "./ports.mjs";

export const RUNS_BASE = process.env.E2E_OUT_BASE || path.join("test-results", "e2e-runs");
export const MANIFEST_DIRNAME = "runs";

/** Unique, sortable, collision-resistant run id. */
export function makeRunId(now = Date.now(), pid = process.pid, random = crypto.randomBytes(3).toString("hex")) {
  const stamp = new Date(now).toISOString().replace(/[-:.TZ]/g, "").slice(0, 15);
  return `${stamp}-${pid}-${random}`;
}

/** Paths for one run. Absolute, so two runs never resolve to the same place. */
export function resolveRunPaths({ runId, base = RUNS_BASE, outDir = null, profileDir = null } = {}) {
  if (!runId) throw new Error("resolveRunPaths needs a runId");
  const root = path.resolve(outDir || path.join(base, runId));
  return {
    runId,
    outDir: root,
    profileDir: path.resolve(profileDir || path.join(root, "profile")),
    manifestPath: path.join(path.resolve(base), MANIFEST_DIRNAME, `${runId}.json`),
  };
}

/**
 * A directory belongs to a run when its name is the run id, or it carries a
 * matching ownership marker (created by the first run that used a custom path).
 */
export function ownsDirectory(dir, runId) {
  if (!dir || !runId) return false;
  if (path.basename(path.resolve(dir)) === runId) return true;
  const marker = path.join(dir, ".run-id");
  try {
    return fs.readFileSync(marker, "utf8").trim() === runId;
  } catch {
    return false;
  }
}

/** Create the run's directories and stamp ownership. */
export function prepareRunDirectories({ outDir, profileDir, runId }) {
  fs.mkdirSync(outDir, { recursive: true });
  fs.mkdirSync(path.join(outDir, "projects"), { recursive: true });
  fs.mkdirSync(profileDir, { recursive: true });
  fs.writeFileSync(path.join(outDir, ".run-id"), `${runId}\n`);
}

/** Write the per-run manifest (single writer: only this run writes its file). */
export function writeRunManifest(paths, data) {
  fs.mkdirSync(path.dirname(paths.manifestPath), { recursive: true });
  fs.writeFileSync(
    paths.manifestPath,
    `${JSON.stringify({ runId: paths.runId, outDir: paths.outDir, ...data }, null, 2)}\n`,
  );
}

/** Every manifest on disk, newest first — the top-level index of invocations. */
export function listRunManifests(base = RUNS_BASE) {
  const dir = path.join(path.resolve(base), MANIFEST_DIRNAME);
  let names = [];
  try {
    names = fs.readdirSync(dir).filter((name) => name.endsWith(".json"));
  } catch {
    return [];
  }
  return names
    .map((name) => {
      try {
        return JSON.parse(fs.readFileSync(path.join(dir, name), "utf8"));
      } catch {
        return null;
      }
    })
    .filter(Boolean)
    .sort((a, b) => String(b.startedAt || "").localeCompare(String(a.startedAt || "")));
}

/**
 * Remove a run directory — but only one this run id owns. Returns whether
 * anything was removed; never touches a path that belongs to another run.
 */
export function removeOwnRunDirectory(outDir, runId) {
  const resolved = path.resolve(outDir);
  if (!ownsDirectory(resolved, runId)) return false;
  // Guard against a caller passing the shared base or a parent of it.
  if (resolved === path.parse(resolved).root) return false;
  fs.rmSync(resolved, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  return true;
}

/** Reserve a loopback port and hand it over: reserve → release → launch. */
export async function reserveRunPort() {
  const reservation = await reserveLoopbackPort();
  const { port } = reservation;
  await reservation.release();
  return port;
}
