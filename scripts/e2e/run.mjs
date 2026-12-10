#!/usr/bin/env node
// E2E launcher.
//
// Each invocation gets its own identity, evidence directory, WebView2 profile and
// CDP port — allocated HERE, before lib.mjs (and therefore the suite) is
// imported, because lib reads those values from the environment at import time.
// Allocating a port after importing lib would be too late: CDP_URL would already
// hold the default.
//
//   npm run test:e2e            full suite
//   npm run test:e2e -- --fast  skip the slow generation stages
//   npm run test:e2e:locks      repair-lock stages only
//   npm run test:e2e:composer   composer stages only
//
// Isolation layout (never shared, never wiped by another run):
//   test-results/e2e-runs/<runId>/          evidence root
//   test-results/e2e-runs/runs/<runId>.json manifest (the run index)
//
// Env: E2E_OUT_BASE (parent of the run directories), E2E_CDP_URL (skip
// allocation and use this endpoint), E2E_PROFILE_DIR / E2E_RUN_ID (override),
// plus everything suite.mjs documents.

import fs from "node:fs";
import path from "node:path";
import {
  makeRunId,
  prepareRunDirectories,
  reserveRunPort,
  resolveRunPaths,
  writeRunManifest,
} from "./runcontext.mjs";

const args = process.argv.slice(2);
const runId = process.env.E2E_RUN_ID || makeRunId();
const base = process.env.E2E_OUT_BASE || path.join("test-results", "e2e-runs");
const paths = resolveRunPaths({
  runId,
  base,
  // E2E_OUT_DIR names the *parent* for run directories (legacy name, new meaning):
  // a fixed path shared by two runs is exactly what this stage removes.
  outDir: process.env.E2E_OUT_DIR ? path.join(process.env.E2E_OUT_DIR, runId) : null,
  profileDir: process.env.E2E_PROFILE_DIR || null,
});

const startedAt = new Date().toISOString();
let cdpUrl = process.env.E2E_CDP_URL || null;
if (!cdpUrl) {
  try {
    cdpUrl = `http://127.0.0.1:${await reserveRunPort()}`;
  } catch (error) {
    console.error(`e2e: could not reserve a CDP port: ${error?.message ?? error}`);
    console.error("e2e: nothing was launched and no port was touched. Rerun, or set E2E_CDP_URL.");
    process.exit(2);
  }
}

prepareRunDirectories(paths);
process.env.E2E_RUN_ID = runId;
process.env.E2E_OUT_DIR = paths.outDir;
process.env.E2E_PROFILE_DIR = paths.profileDir;
process.env.E2E_CDP_URL = cdpUrl;

const manifest = (extra = {}) => ({
  startedAt,
  pid: process.pid,
  cdpUrl,
  profileDir: paths.profileDir,
  argv: args,
  appExe: process.env.E2E_APP_EXE || null,
  ...extra,
});
writeRunManifest(paths, manifest());

console.log(`e2e: run     ${runId}`);
console.log(`e2e: evidence ${paths.outDir}`);
console.log(`e2e: cdp      ${cdpUrl}`);

// `process.exit()` inside the suite still reaches this handler, so the manifest
// records the real exit code and a summary even for the early-exit paths.
process.on("exit", (code) => {
  try {
    let summary = null;
    const resultsPath = path.join(paths.outDir, "results.json");
    if (fs.existsSync(resultsPath)) {
      const raw = JSON.parse(fs.readFileSync(resultsPath, "utf8"));
      const stages = Array.isArray(raw) ? raw : raw.checks || [];
      summary = {
        stages: stages.length,
        passed: stages.filter((stage) => stage.ok && !stage.skipped).length,
        failed: stages.filter((stage) => !stage.ok && !stage.skipped).length,
        skipped: stages.filter((stage) => stage.skipped).length,
      };
    }
    writeRunManifest(paths, manifest({ finishedAt: new Date().toISOString(), exitCode: code, results: summary }));
  } catch {
    /* the run's own files are what matter; a manifest write must not mask a code */
  }
});

await import("./suite.mjs");
