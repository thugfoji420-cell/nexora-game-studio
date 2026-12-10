// Kill-and-resume proof for the 3D generation pipeline.
//
//   1) launch the installed app, open the e2e project, generate a concept image
//      in the chat
//   2) start the 3D chain from that card (Hunyuan submits a server job)
//   3) once the submit has returned and the uid is on disk, kill the app tree —
//      the render continues on the GPU box with no worker watching it
//   4) relaunch the app: startup recovery must requeue the interrupted 3D job,
//      the retry must adopt the surviving server uid instead of starting a
//      second generation, and the run must finish with exactly one asset and
//      exactly one `completed` event.
//
// Run: node scripts/e2e/resume.mjs
import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import {
  OUT_DIR,
  connectPage,
  ensureApp,
  openProject,
  sleepFor,
} from "./lib.mjs";
import { E2EFixtureError, resolveFixtureRoot } from "./fixture.mjs";

// The fixture is named, never guessed: a hard-coded path made a misconfigured
// machine look like a machine with nothing to test.
const PROJECT_ROOT = (() => {
  try {
    return resolveFixtureRoot();
  } catch (error) {
    if (!(error instanceof E2EFixtureError)) throw error;
    console.error(`resume: ${error.message}`);
    process.exit(2);
  }
})();
const JOB_TYPE = "model3d.generate";
const PROMPT =
  process.env.E2E_RESUME_PROMPT ||
  "a weathered stone lantern, rough granite, cracked surface, game-ready prop";
const READY_TIMEOUT_MS = 20 * 60_000;

const results = [];
const record = (name, ok, note) => {
  results.push({ name, ok, note });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${note ? ` — ${note}` : ""}`);
};

async function db() {
  const { DatabaseSync } = await import("node:sqlite");
  return new DatabaseSync(path.join(PROJECT_ROOT, "nexora.db"), { readOnly: false });
}

function jobRow(handle, jobId) {
  return handle
    .prepare("SELECT * FROM jobs WHERE job_id=?1")
    .get(jobId);
}

function latestJob(handle, type, since) {
  return handle
    .prepare(
      "SELECT * FROM jobs WHERE job_type=?1 AND created_at_ms>=?2 ORDER BY created_at_ms DESC LIMIT 1",
    )
    .get(type, since);
}

function pendingUid(jobId) {
  const pointer = path.join(
    PROJECT_ROOT,
    ".nexora",
    "jobs",
    jobId,
    "hunyuan_generation",
    "pending.json",
  );
  try {
    return fs.readFileSync(pointer, "utf8").trim();
  } catch {
    return null;
  }
}

async function waitFor(what, fn, timeoutMs = READY_TIMEOUT_MS, everyMs = 1_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await fn();
    if (value) return value;
    await sleepFor(everyMs);
  }
  throw new Error(`timed out waiting for ${what}`);
}

/**
 * Kill only the instance this script launched.
 *
 * This used to be `taskkill /IM nexora-game-studio.exe /T /F`, which also killed
 * any Nexora window the developer had open — a different process, with a
 * different project, that this proof has no business touching. `app.stop()`
 * targets the child pid recorded when ensureApp launched it.
 */
const killOwnedApp = async (app) => {
  if (!app?.stop) throw new Error("no owned app instance to stop");
  await app.stop();
};

// Handles this run owns, kept outside main() so cleanup runs on every exit path:
// a failed wait, a thrown error, a timeout, or a plain success.
const owns = { app: null, browser: null };

const main = async () => {
  const started = Date.now();
  const previous = await db();
  const before = previous
    .prepare(`SELECT COUNT(*) AS n FROM jobs WHERE job_type='${JOB_TYPE}'`)
    .get().n;
  previous.close();

  let app = (owns.app = await ensureApp());
  let { browser, page } = await connectPage(chromium);
  owns.browser = browser;
  await openProject(page, PROJECT_ROOT);

  // ---- 1) start a real text-to-3D generation from the 3D workspace --------
  await page.evaluate(() => (window.location.hash = "model3d-generator"));
  const prompt = page.locator("#model3d-prompt-input");
  await prompt.waitFor({ timeout: 60_000 });
  await prompt.fill(PROMPT);
  await page.locator('button:has-text("Generate 3D Model")').click();
  record("the 3D workspace started a generation", true);
  const handle = await db();
  const job = await waitFor("the 3D job row", () => latestJob(handle, JOB_TYPE, started), 3 * 60_000);
  const jobId = job.job_id;
  record(`the 3D chain created a ${JOB_TYPE} job`, true, jobId.slice(0, 8));

  const uid = await waitFor("the submitted server uid", () => pendingUid(jobId), 10 * 60_000);
  record("submit returned and persisted its server uid", Boolean(uid), uid);

  // ---- 3) kill the worker while the render is in flight -------------------
  await killOwnedApp(app);
  // Its CDP connection died with it: close the browser object before relaunch.
  await browser.close().catch(() => {});
  owns.app = null;
  owns.browser = null;
  await sleepFor(4_000);
  const killed = jobRow(handle, jobId);
  record(
    "job left running by the killed worker",
    killed.status === "running",
    `${killed.status} · attempt ${killed.attempt_count}`,
  );
  const uidAtKill = pendingUid(jobId);
  record("the surviving server uid is still on disk", uidAtKill === uid, String(uidAtKill));

  // ---- 4) relaunch: recovery must requeue, not restart --------------------
  app = owns.app = await ensureApp();
  ({ browser, page } = await connectPage(chromium));
  owns.browser = browser;
  await openProject(page, PROJECT_ROOT);

  const requeued = await waitFor(
    "the startup recovery event",
    () =>
      handle
        .prepare(
          "SELECT event_type,message FROM job_events WHERE job_id=?1 AND event_type='recovered_requeued' LIMIT 1",
        )
        .get(jobId),
    2 * 60_000,
  );
  record("startup recovery requeued the interrupted job", true, requeued.message);

  const resumedRunning = await waitFor(
    "the retry to claim the job",
    () => {
      const row = jobRow(handle, jobId);
      return row.status === "running" ? row : null;
    },
    5 * 60_000,
  );
  record(
    "the retry resumed the same server job",
    pendingUid(jobId) === uid,
    `attempt ${resumedRunning.attempt_count} · uid ${pendingUid(jobId)}`,
  );

  const done = await waitFor(
    "the resumed generation to finish",
    () => {
      const row = jobRow(handle, jobId);
      return row.status === "completed" || row.status === "failed" ? row : null;
    },
    45 * 60_000,
    2_000,
  );
  record("the resumed generation completed", done.status === "completed", done.error_code || "");

  const assets = handle
    .prepare("SELECT COUNT(*) AS n FROM asset_provenance WHERE generating_job_id=?1")
    .get(jobId).n;
  record("exactly one asset came out of the interrupted run", assets === 1, `${assets} asset(s)`);
  const completions = handle
    .prepare("SELECT COUNT(*) AS n FROM job_events WHERE job_id=?1 AND to_status='completed'")
    .get(jobId).n;
  record("the job was reported completed exactly once", completions === 1, `${completions}`);
  const after = handle
    .prepare(`SELECT COUNT(*) AS n FROM jobs WHERE job_type='${JOB_TYPE}'`)
    .get().n;
  record("no second generation job was created", after - before === 1, `${after - before} job(s)`);
  handle.close();

  fs.mkdirSync(OUT_DIR, { recursive: true });
  const passed = results.filter((r) => r.ok).length;
  fs.writeFileSync(
    path.join(OUT_DIR, "resume.json"),
    JSON.stringify({ results, passed, total: results.length }, null, 2),
  );
  console.log(`\n=== resume: ${passed}/${results.length} checks passed ===`);
  await browser.close().catch(() => {});
  owns.browser = null;
};

// Cleanup belongs here, not at the end of main(): it must run when the proof
// throws as well. Both handles are the run's own — the browser it opened and the
// app it launched — and the app is stopped by pid through app.stop().
const withOwnedCleanup = async () => {
  try {
    await main();
  } finally {
    await owns.browser?.close().catch(() => {});
    if (owns.app) {
      await killOwnedApp(owns.app).catch((error) => {
        // A refused or failed stop must be visible, not fatal: the proof's own
        // result already decided the exit code.
        console.error(`resume: could not stop the owned app: ${error.message}`);
      });
    }
  }
};

withOwnedCleanup()
  .then(() => {
    const passed = results.filter((r) => r.ok).length;
    process.exit(results.length > 0 && passed === results.length ? 0 : 1);
  })
  .catch((error) => {
    console.error(`resume run failed: ${error.message}`);
    process.exit(1);
  });
