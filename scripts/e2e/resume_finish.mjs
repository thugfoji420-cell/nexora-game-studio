// Second half of the kill-and-resume proof: relaunch, let startup recovery
// requeue the interrupted 3D job, and verify the retry adopts the surviving
// server uid and finishes with exactly one asset.
//
// Run: node scripts/e2e/resume_finish.mjs
import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import { OUT_DIR, connectPage, ensureApp, openProject, sleepFor } from "./lib.mjs";
import { E2EFixtureError, resolveFixtureRoot } from "./fixture.mjs";

// Same rule as resume.mjs: an explicit, validated fixture or a fatal error.
const PROJECT_ROOT = (() => {
  try {
    return resolveFixtureRoot();
  } catch (error) {
    if (!(error instanceof E2EFixtureError)) throw error;
    console.error(`resume finish: ${error.message}`);
    process.exit(2);
  }
})();
const JOB_ID =
  process.env.E2E_RESUME_JOB || "01a1e8b6-9ac0-7a2e-9d8d-2ef0b6b5bd1a";

const results = [];
const record = (name, ok, note) => {
  results.push({ name, ok, note });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${note ? ` — ${note}` : ""}`);
};

async function jobIdFromDb() {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(PROJECT_ROOT, "nexora.db"), { readOnly: true });
  const row = db
    .prepare(
      "SELECT job_id FROM jobs WHERE job_type='model3d.generate' ORDER BY created_at_ms DESC LIMIT 1",
    )
    .get();
  db.close();
  return process.env.E2E_RESUME_JOB || row.job_id;
}

const pendingUid = (jobId) => {
  try {
    return fs
      .readFileSync(
        path.join(PROJECT_ROOT, ".nexora", "jobs", jobId, "hunyuan_generation", "pending.json"),
        "utf8",
      )
      .trim();
  } catch {
    return null;
  }
};

async function waitFor(what, fn, timeoutMs = 45 * 60_000, everyMs = 2_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await fn();
    if (value) return value;
    await sleepFor(everyMs);
  }
  throw new Error(`timed out waiting for ${what}`);
}

// The handle of the instance this entry point launched, kept outside main() so
// it can be stopped whether the proof passes, fails or throws.
let ownedApp = null;

const main = async () => {
  const jobId = await jobIdFromDb();
  const uidAtKill = pendingUid(jobId);
  record("the killed attempt left its server uid on disk", Boolean(uidAtKill), String(uidAtKill));

  ownedApp = await ensureApp();
  const { browser, page } = await connectPage(chromium);
  await openProject(page, PROJECT_ROOT);

  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(PROJECT_ROOT, "nexora.db"));
  const job = () => db.prepare("SELECT * FROM jobs WHERE job_id=?1").get(jobId);

  const recovered = await waitFor(
    "startup recovery to requeue the job",
    () =>
      db
        .prepare(
          "SELECT message FROM job_events WHERE job_id=?1 AND event_type='recovered_requeued' LIMIT 1",
        )
        .get(jobId) ?? null,
    3 * 60_000,
  );
  record("startup recovery requeued the interrupted job", true, recovered.message);

  const resumed = await waitFor("the retry to claim the job", () => {
    const row = job();
    return row.status === "running" && row.attempt_count > 1 ? row : null;
  });
  record(
    "the retry resumed the same server job",
    pendingUid(jobId) === uidAtKill,
    `attempt ${resumed.attempt_count} · uid ${pendingUid(jobId)}`,
  );

  const done = await waitFor("the resumed generation to finish", () => {
    const row = job();
    return row.status === "completed" || row.status === "failed" ? row : null;
  });
  record("the resumed generation completed", done.status === "completed", done.error_code || "");

  const assets = db
    .prepare("SELECT COUNT(*) AS n FROM asset_provenance WHERE generating_job_id=?1")
    .get(jobId).n;
  record("exactly one asset came out of the interrupted run", assets === 1, `${assets} asset(s)`);
  const completions = db
    .prepare("SELECT COUNT(*) AS n FROM job_events WHERE job_id=?1 AND to_status='completed'")
    .get(jobId).n;
  record("the job was reported completed exactly once", completions === 1, `${completions}`);
  const attempts = job(jobId).attempt_count;
  record("the resume cost one extra attempt, not a new generation", attempts === 2, `attempt ${attempts}`);
  db.close();

  fs.mkdirSync(OUT_DIR, { recursive: true });
  const passed = results.filter((r) => r.ok).length;
  fs.writeFileSync(
    path.join(OUT_DIR, "resume-finish.json"),
    JSON.stringify({ jobId, uidAtKill, results, passed, total: results.length }, null, 2),
  );
  console.log(`\n=== resume finish: ${passed}/${results.length} checks passed ===`);
  await browser.close().catch(() => {});
};

// Stop only the instance this entry point launched, by its retained handle, and
// do it on failure too. A Nexora window the developer opened is a different
// process and is never touched.
const withOwnedCleanup = async () => {
  try {
    await main();
  } finally {
    if (ownedApp) {
      await ownedApp.stop().catch((error) => {
        console.error(`resume finish: could not stop the owned app: ${error.message}`);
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
    console.error(`resume finish failed: ${error.message}`);
    process.exit(1);
  });
