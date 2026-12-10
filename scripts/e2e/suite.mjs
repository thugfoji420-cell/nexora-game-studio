// Repeatable E2E suite for the installed Nexora app (round-4 flow).
//
//   npm run test:e2e            full suite (real image, code and 3D-chain runs)
//   npm run test:e2e -- --fast  skip the slow generation stages (image work
//                               order, code milestone, asset flow)
//   npm run test:e2e -- --keep-app   leave an app we launched running at the end
//   npm run test:e2e -- --only "never writes"   run one stage by name substring
//   npm run test:e2e -- --junit out.xml   write the JUnit report there
//   npm run test:e2e -- --require-app     fail (not skip) when no app is reachable
//   npm run test:e2e -- --build           rebuild + reinstall the app first, so
//                                         the stages run against THIS checkout
//                                         instead of whatever is installed
//
// Env: E2E_APP_EXE (or --app <path>), E2E_CDP_URL, E2E_PROJECT_ROOT, E2E_OUT_DIR,
// E2E_RUN_ID (all four are set by ./run.mjs for this invocation),
//      E2E_JUNIT_PATH, E2E_ALLOW_STALE_APP, E2E_PROFILE_DIR.
// The suite drives src-tauri/target/release/nexora-game-studio.exe when it exists
// and refuses a binary older than the newest source unless E2E_ALLOW_STALE_APP=1.
//
// Every run writes a JUnit report (default <OUT_DIR>/junit.xml) so `npm run ci`
// and CI can consume the outcome. A host with no Nexora app to attach to or
// launch — a plain Linux CI runner — reports every stage as <skipped> and exits
// 0, which is the honest result: nothing was verified, nothing failed.
//
// The suite ALWAYS launches its own instance: NEXORA_DATA_DIR and a WebView2
// profile under this run's output dir, a private copy of the fixture project, and
// the CDP port ./run.mjs reserved before this module was imported (the
// developer's own app usually holds 9222). A port another instance already holds
// is refused with an explanation, never attached to — attaching is what used to
// drive test prompts into the developer's live session. The port is verified to
// belong to the WebView2 profile this run created, and a collision is retried on
// a freshly reserved port (bounded) without touching the other process.
//
// Two invocations may therefore run at the same time: nothing here reads or
// writes another run's directory, profile, fixtures or port.
// Assertions are outcome-based (text the UI must reach, files on disk, rows in
// the project DB) — never fixed sleeps.

import { spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import {
  CDP_URL,
  appExePath,
  OUT_DIR,
  artifactStageVerdict,
  bodyText,
  codeMilestoneVerdict,
  connectPage,
  ensureApp,
  E2EAppRefused,
  glbInspect,
  logIdle,
  staleCardVerdict,
  openProject,
  readLatestCodeRun,
  readPlayerController,
  sendAndSettle,
  shot,
  sleepFor,
  unsettledMessage,
  waitForNewReadyCard,
  waitForJobProgress,
} from "./lib.mjs";
import { renderJUnit } from "./junit.mjs";
import { repairLockStages } from "./repair_lock.mjs";
import { composerStages } from "./composer_stages.mjs";
import { E2EFixtureError, resolveFixtureRoot } from "./fixture.mjs";

// Resolved from E2E_PROJECT_ROOT below, before anything is launched. Never a
// guess: a hard-coded developer path made a misconfigured machine report every
// stage as skipped and exit 0, which reads exactly like a healthy run.
let PROJECT_ROOT = null;

const args = process.argv.slice(2);
const appFlag = (() => {
  const index = args.indexOf("--app");
  if (index < 0) return null;
  const value = args[index + 1];
  if (!value || value.startsWith("--")) {
    console.error("--app needs a path to a Nexora executable");
    process.exit(2);
  }
  return value;
})();
if (appFlag) process.env.E2E_APP_EXE = appFlag;
const FAST = args.includes("--fast");
const KEEP_APP = args.includes("--keep-app");
const ONLY = args.includes("--only") ? args[args.indexOf("--only") + 1] : null;
const REQUIRE_APP = args.includes("--require-app");
const BUILD = args.includes("--build");
const JUNIT_PATH =
  (args.includes("--junit") ? args[args.indexOf("--junit") + 1] : null) ||
  process.env.E2E_JUNIT_PATH ||
  path.join(OUT_DIR, "junit.xml");

if (args.includes("--help")) {
  console.log(
    "Usage: node scripts/e2e/run.mjs [--fast] [--keep-app] [--only <name>] [--junit <path>] [--require-app]\n" +
      "  --fast         skip slow stages (image work order, code milestone, asset flow)\n" +
      "  --keep-app     do not close the app when the suite launched it\n" +
      "  --only         run only stages whose name contains <name>\n" +
      "  --junit        JUnit XML destination (default <E2E_OUT_DIR>/junit.xml)\n" +
      "  --require-app  exit 1 instead of skipping when no app is available\n"
  );
  process.exit(0);
}

// Fail before the app is launched, before any stage can report a skip, and with
// a code that cannot be mistaken for "nothing to verify": exit 2 is a
// configuration error, exit 1 is a failed check, exit 0 means stages really ran.
try {
  PROJECT_ROOT = resolveFixtureRoot();
} catch (error) {
  if (!(error instanceof E2EFixtureError)) throw error;
  console.error(`e2e: ${error.message}`);
  process.exit(2);
}

/** Rebuild and reinstall the desktop app so the stages drive this checkout.
 *
 *  Without this the suite attaches to whatever install is on the machine, which
 *  is how a session's fixes went unverified while the October build answered
 *  every assertion. Windows only: the installer is the app's own NSIS/MSI
 *  bundle. Returns the installed exe's timestamp so the run can prove the
 *  binary it drove is newer than the build it asked for.
 *
 *  A running instance is refused, not killed: it holds the files the installer
 *  replaces, but it may be the developer's own window with their own project
 *  open, and this harness never terminates a process it did not launch. Close it
 *  and rerun.
 */
function runningAppPids() {
  const out = spawnSync(
    "powershell",
    [
      "-NoProfile",
      "-Command",
      "Get-Process -Name nexora-game-studio -ErrorAction SilentlyContinue | ForEach-Object { $_.Id }",
    ],
    { encoding: "utf8" },
  );
  if (out.status !== 0) return [];
  return String(out.stdout || "")
    .split(/\s+/)
    .map((value) => Number(value))
    .filter((value) => Number.isInteger(value) && value > 0);
}

function buildAndInstall() {
  if (process.platform !== "win32") {
    return { ok: false, detail: "build+install is Windows-only" };
  }
  const startedAt = Date.now();
  const running = runningAppPids();
  if (running.length) {
    return {
      ok: false,
      detail:
        `a Nexora instance is already running (pid ${running.join(", ")}). ` +
        "This harness never terminates an instance it did not launch — close it and rerun --build.",
    };
  }

  console.log("build: npm run tauri build (this takes several minutes)");
  const built = spawnSync("npm", ["run", "tauri", "build"], {
    cwd: process.cwd(),
    stdio: "inherit",
    shell: true,
  });
  if (built.status !== 0) {
    return { ok: false, detail: `tauri build failed (exit ${built.status})` };
  }

  const bundleDir = path.join("src-tauri", "target", "release", "bundle");
  const newestIn = (dir, suffix) => {
    const full = path.join(bundleDir, dir);
    if (!fs.existsSync(full)) return null;
    return (
      fs
        .readdirSync(full)
        .filter((name) => name.endsWith(suffix))
        .map((name) => {
          const file = path.join(full, name);
          return { file, mtime: fs.statSync(file).mtimeMs };
        })
        .sort((a, b) => b.mtime - a.mtime)[0] ?? null
    );
  };
  const installer = newestIn("nsis", "-setup.exe") ?? newestIn("msi", ".msi");
  if (!installer) {
    return { ok: false, detail: "no NSIS or MSI installer was produced" };
  }

  console.log(`build: installing ${installer.file}`);
  const installed = installer.file.endsWith(".msi")
    ? spawnSync("msiexec", ["/i", path.resolve(installer.file), "/qn"], { stdio: "inherit" })
    : spawnSync(installer.file, ["/S"], { stdio: "inherit" });
  if (installed.status !== 0) {
    return { ok: false, detail: `installer failed (exit ${installed.status})` };
  }

  const exe = appExePath();
  if (!fs.existsSync(exe)) {
    return { ok: false, detail: `installed app not found at ${exe}` };
  }
  const exeMtime = fs.statSync(exe).mtimeMs;
  if (exeMtime < startedAt - 120_000) {
    // A minute of slack covers clock/rounding; an October binary is hours old.
    return {
      ok: false,
      detail: `installed exe is older than this build (${new Date(exeMtime).toISOString()})`,
    };
  }
  return { ok: true, detail: `rebuilt and installed ${path.basename(exe)} (${new Date(exeMtime).toISOString()})` };
}

/** The app's saved LLM config — the file a startup save would rewrite.
 *
 * Read from the private instance's data root (NEXORA_DATA_DIR): that is the file
 * THIS run's app loads and would write, while the developer's profile holds
 * their own config and stays out of the assertion.
 */
function llmConfigPath(dataDir) {
  if (!dataDir) return null;
  const file = path.join(dataDir, "llm_config.json");
  return fs.existsSync(file) ? file : null;
}

/** Size + mtime: enough to see a write even when the content is identical. */
function configSnapshot(file) {
  const stat = fs.statSync(file);
  return { size: stat.size, mtimeMs: stat.mtimeMs };
}

// Evidence lives in this run's own directory (allocated by ./run.mjs before this
// module was imported), so there is nothing to wipe: another invocation's files
// are a sibling directory this run never touches. Refuse only if the directory
// demonstrably belongs to a different run.
const ownershipFile = path.join(OUT_DIR, ".run-id");
if (fs.existsSync(ownershipFile)) {
  const owner = fs.readFileSync(ownershipFile, "utf8").trim();
  if (owner && owner !== (process.env.E2E_RUN_ID || owner)) {
    console.error(`refusing to write into ${OUT_DIR}: it belongs to run ${owner}`);
    process.exit(2);
  }
}
fs.mkdirSync(OUT_DIR, { recursive: true });
const startedAtMs = Date.now();
const results = [];
/** Run-scoped values the stages share (the image snapshot taken at launch). */
const e2eContext = { exeAtLaunch: null };
/** Record one stage outcome. `durationMs` and `skipped` feed the JUnit report
 *  (skipped stages must not read as passes there). */
const record = (name, ok, detail = "", { durationMs = 0, skipped = false, evidence = null } = {}) => {
  results.push({ name, ok, detail, durationMs, skipped, ...(evidence ? { evidence } : {}) });
  const verdict = skipped ? "SKIP" : ok ? "PASS" : "FAIL";
  console.log(`${verdict}  ${name}${detail ? ` — ${detail}` : ""}`);
};

/** Write the JUnit report wherever CI asked for it, creating the folder. */
function writeJUnit() {
  try {
    fs.mkdirSync(path.dirname(JUNIT_PATH), { recursive: true });
    fs.writeFileSync(JUNIT_PATH, renderJUnit(results, { startedAtMs }));
    console.log(`JUnit: ${JUNIT_PATH}`);
  } catch (err) {
    // A report the pipeline cannot read is worth a loud line, never a crash
    // that hides the suite's own verdict.
    console.error(`could not write JUnit report to ${JUNIT_PATH}: ${err}`);
  }
}

/** The fixture project's database — the asset flow's source of truth
 *  (approvals, provenance, and the two job queues it waits on). */
let PROJECT_DB = path.join(PROJECT_ROOT, "nexora.db");

/** Read rows from the fixture project's DB (read-only, one connection per
 *  poll — the app owns the write side). */
async function projectDb(query, params = []) {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(PROJECT_DB, { readOnly: true });
  try {
    return db.prepare(query).all(...params);
  } finally {
    db.close();
  }
}

/** Deadline for the Hunyuan3D generation leg — the app itself allows 110 min,
 *  and a 4 GB GPU needs 25-40 of them. */
const GENERATION_DEADLINE_MS = 120 * 60_000;
/** Deadline for the Blender clean/paint/optimize pass after generation. */
const PROCESSING_DEADLINE_MS = 90 * 60_000;

// The router's work-order acknowledgement — chat answers must NOT trigger it.
const pipelineAckRe =
  /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game|Write)/i;

/** The concept prompt both stages send, so the two paths cannot drift apart. */
const CONCEPT_PROMPT = "make a neon sports car concept art only";

/** Concept cards whose asset still exists: Make-3D only renders for those. */
const readyConceptCards = (page) =>
  page
    .locator(".studio-chat-card")
    .filter({ has: page.locator('button:has-text("Make a 3D asset from this")') });

/**
 * Send the concept prompt and wait for its image job — the queue, not the reply
 * text. `onSettle` hands the send result to the caller before the job wait, so
 * a settle timeout is recorded instead of aborting the stage.
 */
async function generateConceptImage(page, onSettle) {
  const since = Date.now();
  const chat = await sendAndSettle(page, CONCEPT_PROMPT, { idleTimeout: 300_000 });
  onSettle?.(chat);
  const job = await waitForJobProgress({
    read: () =>
      projectDb(
        `SELECT job_id, status, progress FROM jobs
          WHERE job_type LIKE 'image.generate%' AND created_at_ms >= ?
          ORDER BY created_at_ms DESC LIMIT 1`,
        [since],
      ).then((rows) => rows[0] ?? null),
    isDone: (row) => ["completed", "failed", "cancelled"].includes(row.status),
    onProgress: ({ progress }) => console.log(`  image.generate … ${progress ?? 0}%`),
    intervalMs: 5_000,
    deadlineMs: 10 * 60_000,
  });
  if (job.timedOut || job.state?.status !== "completed") {
    return {
      ok: false,
      detail: `no concept image was generated (${job.state?.status ?? "no job"}${job.timedOut ? `, timed out at ${job.progress ?? 0}%` : ""})`,
    };
  }
  return { ok: true };
}

/**
 * The first rendered ready card whose 13-character id resolves to an asset.
 * Resolving first is what makes the card addressable after the approval drops
 * its Make-3D action; a card whose asset was deleted is skipped.
 */
async function resolveReadyCard(page) {
  const cards = readyConceptCards(page);
  await cards.first().waitFor({ state: "visible", timeout: 60_000 }).catch(() => {});
  for (let i = 0, count = await cards.count(); i < count; i += 1) {
    const card = cards.nth(i);
    const id = (await card.locator("code").first().innerText()).replace(/[…\.]/g, "").trim();
    const [row] = await projectDb("SELECT asset_id FROM assets WHERE asset_id LIKE ?", [`${id}%`]);
    if (row) {
      return {
        card: page.locator(".studio-chat-card").filter({ hasText: id }).first(),
        assetId: row.asset_id,
      };
    }
  }
  return null;
}

/** Approve the concept and wait for the row: the row is the proof, not the badge. */
async function approveConcept(page, card, assetId) {
  await card.locator('button:has-text("✅ Approve")').first().click({ timeout: 60_000 });
  const approval = await waitForJobProgress({
    read: () =>
      projectDb("SELECT status FROM asset_approvals WHERE asset_id = ?", [assetId]).then(
        (rows) => rows[0] ?? null,
      ),
    isDone: (row) => row.status === "approved",
    intervalMs: 1_000,
    deadlineMs: 45_000,
  });
  return !approval.timedOut;
}

/** Asset ids whose cards the restored chat actually renders.
 *
 *  Read from the DOM, after waiting for the cards to mount: a card is the only
 *  thing a stage can click, so the visible ids are the ones the DB gets asked
 *  about — not the other way round.
 */
async function visibleCardAssetIds(page, timeoutMs = 60_000) {
  await page
    .waitForFunction(() => document.querySelectorAll(".studio-chat-card").length > 0, null, {
      timeout: timeoutMs,
    })
    .catch(() => {});
  return page.evaluate(() =>
    Array.from(document.querySelectorAll(".studio-chat-card code"))
      .map((el) => (el.textContent ?? "").replace(/…$/, "").trim())
      .filter(Boolean),
  );
}

/**
 * The asset behind a chat card the restored history actually shows — the asset
 * the stale-card stage deletes.
 *
 * The lookup is CARD-FIRST for a reason the previous DB-first order could not
 * survive: the chat history lives in the run's private data root and starts
 * empty, while the project DB carries the fixture's older approved rows, whose
 * cards were never rendered here. And the single card a run creates re-binds to
 * the 3D asset when "Continue to 3D" completes (`kind: "model3d"`), so the
 * concept image's id leaves the DOM as well. Asking the DB "which approved
 * images are there?" and hoping one is on screen always fell through to a new
 * generation — which needs provider quota the run may not have. Asking the DOM
 * "which cards are here?" and resolving those ids always finds the card that
 * exists. An approved image card is still preferred when there is a choice.
 *
 * `--only "stale card"` on a chat with no cards at all still generates one, so
 * the stage stays self-contained.
 */
async function approvedImageCardForDeletion(page, onSettle) {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  const shown = await visibleCardAssetIds(page);
  const candidates = [];
  for (const id of shown) {
    const [row] = await projectDb(
      `SELECT a.asset_id, a.media_kind,
              EXISTS(SELECT 1 FROM asset_approvals ap
                      WHERE ap.asset_id = a.asset_id AND ap.status = 'approved') AS approved,
              EXISTS(SELECT 1 FROM unity_deliveries u WHERE u.asset_id = a.asset_id) AS delivered
         FROM assets a
        WHERE a.asset_id LIKE ?`,
      [`${id}%`],
    );
    if (row && !row.delivered) candidates.push(row);
  }
  const existing =
    candidates.find((row) => row.approved && row.media_kind === "image") ??
    candidates.find((row) => row.approved) ??
    candidates[0];
  if (existing) return { ok: true, assetId: existing.asset_id };

  const generated = await generateConceptImage(page, onSettle);
  if (!generated.ok) return generated;
  const resolved = await resolveReadyCard(page);
  if (!resolved) return { ok: false, detail: "the stage's own concept image has no ready card" };
  if (!(await approveConcept(page, resolved.card, resolved.assetId))) {
    return {
      ok: false,
      detail: `approving the stage's own concept ${resolved.assetId.slice(0, 13)}… never persisted`,
    };
  }
  return { ok: true, assetId: resolved.assetId };
}

const stages = [
  {
    name: "boot: dashboard renders",
    run: async (page) => {
      // Structural, not cosmetic: the sidebar can be collapsed ("N" + brand
      // only, no GAME STUDIO subtitle), so the shell is proven by the workspace
      // nav and the composer every later stage drives.
      await page.waitForSelector('nav[aria-label="Studio workspaces"]', { timeout: 30_000 });
      // The app restores whatever workspace was open last, and a previous run
      // can leave it on Providers or Projects — routes without a composer.
      // Boot is "the studio shell came up", so open the chat route instead of
      // timing out on the last route someone left behind.
      if (!(await page.locator('[aria-label="Message Nexora"]').count())) {
        await page.evaluate(() => (window.location.hash = "studio-chat"));
      }
      await page.waitForSelector('[aria-label="Message Nexora"]', { timeout: 30_000 });
      await page.waitForFunction(() => /NEXORA/i.test(document.body.innerText), null, {
        timeout: 30_000,
      });
      return { ok: true, detail: await page.url() };
    },
  },

  // ---- startup: mounting the chat must not write the LLM config -----------
  // Regression guard: the chat used to re-apply a remembered per-mode model on
  // mount and save it back, which silently reverted a provider/model the user
  // had saved in AI Settings. Only an explicit user save may write this file.
  {
    name: "startup: mounting the chat never writes llm_config.json",
    run: async (page) => {
      const file = llmConfigPath(app?.dataDir);
      if (!file) {
        return { ok: true, detail: "skipped: no llm_config.json in the private data root" };
      }
      const mountFinished = () =>
        page.waitForFunction(
          () => {
            // The model picker is a custom button (ModelPicker), not a native
            // <select>; match the label itself so either control satisfies this.
            const picker = document.querySelector('[aria-label="Active AI model"]');
            const composer = document.querySelector('[aria-label="Message Nexora"]');
            return Boolean(picker && composer);
          },
          null,
          { timeout: 45_000 }
        );
      const before = configSnapshot(file);
      const unchanged = (snap) => snap.mtimeMs === before.mtimeMs && snap.size === before.size;

      // A fresh mount of the chat route.
      await page.evaluate(() => (window.location.hash = "projects"));
      await sleepFor(1200);
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await mountFinished();
      await sleepFor(1000);
      const afterMount = configSnapshot(file);

      // The real startup path: reload restores history, config and providers.
      await page.reload();
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await mountFinished();
      await sleepFor(1500);
      const afterReload = configSnapshot(file);

      return {
        ok: unchanged(afterMount) && unchanged(afterReload),
        detail:
          unchanged(afterReload) && unchanged(afterMount)
            ? `${before.size} bytes untouched across mount + reload`
            : `config rewritten — ${JSON.stringify({ before, afterMount, afterReload })}`,
      };
    },
  },

  // ---- chat brain: questions answer conversationally, no pipeline ----------
  ...[
    ["chat: 'image kaise generate karein?'", "image kaise generate karein?"],
    ["chat: 'mujhy aap ki help chahiye'", "mujhy aap ki help chahiye"],
    ["chat: 'kya tum video bana sakte ho?'", "kya tum video bana sakte ho?"],
  ].map(([name, prompt]) => ({
    name,
    run: async (page) => {
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await page.waitForTimeout(800);
      const sent = await sendAndSettle(page, prompt);
      if (!sent.settled) throw new Error(unsettledMessage(sent));
      const added = sent.text;
      const ok = added.trim().length > 0 && !pipelineAckRe.test(added);
      return { ok, detail: JSON.stringify(added.trim().slice(0, 160)) };
    },
  })),

  // ---- work order: real image pipeline artifact ---------------------------
  {
    name: "work order: image pipeline produces a ready asset card",
    slow: true,
    run: async (page) => {
      // The reply text is not this stage's assertion, so a settle timeout must
      // not abort before the card is looked for — it fails the stage, but the
      // artifact keeps its own verdict (see artifactStageVerdict).
      //
      // Scoped to THIS prompt, the way sendAndSettle diffs the log: a restored
      // history already holds Ready/Approve cards, so scanning the whole log
      // reported green seconds after the send without this run producing one.
      const readyCards = page
        .locator(".studio-chat-card")
        .filter({ hasText: /Ready ·|Approve/ });
      const cardsBefore = await readyCards.count();
      // One deadline for the whole pipeline, and the chat's settle window covers
      // it: a cold local engine has to be started and warmed before the first
      // frame is rendered, so the 5-minute window expired while the card was
      // already on screen and the stage reported a hung chat instead of a
      // finished image. Both waits move together so they cannot disagree.
      const pipelineMs = 12 * 60_000;
      const chat = await sendAndSettle(page, "make a neon sports car concept art only", {
        idleTimeout: pipelineMs,
      });
      // Outcome-based: a finished-asset card beyond the ones already on screen.
      // Counting (rather than waiting for `> 0`) is what scopes the assertion to
      // the exchange just sent: history alone leaves the count unchanged.
      const appeared = await waitForNewReadyCard(() => readyCards.count(), cardsBefore, {
        timeoutMs: pipelineMs,
      });
      const cardsAfter = await readyCards.count();
      return artifactStageVerdict(
        {
          ok: appeared,
          detail: appeared
            ? `a new ready-asset card appeared for this prompt (${cardsBefore} → ${cardsAfter})`
            : `no NEW ready-asset card within ${Math.round(pipelineMs / 60_000)} min (still ${cardsBefore} from history)`,
        },
        chat,
      );
    },
  },

  // ---- providers page fully loaded ---------------------------------------
  {
    name: "providers: page loads and REA badge shows Installed",
    run: async (page) => {
      await page.evaluate(() => (window.location.hash = "providers"));
      // The assertion IS the wait: the REA row appears only once the page has
      // finished loading (the old timing bug: asserting mid-mount, while
      // 'Loading studio status...' or the previous page was still showing).
      const ready = await page
        .waitForFunction(
          () => /\bREA\b[\s\S]{0,160}Installed/.test(document.body.innerText),
          null,
          { timeout: 45_000 }
        )
        .then(() => true)
        .catch(() => false);
      const body = await bodyText(page);
      return {
        ok: ready,
        detail: (body.match(/\bREA\b[\s\S]{0,120}/) || ["not found"])[0].replace(/\s+/g, " ").slice(0, 140),
      };
    },
  },

  // ---- milestone: project open then code file on disk --------------------
  {
    name: "milestone: project opens",
    run: async (page) => ({
      ok: await openProject(page, PROJECT_ROOT),
      detail: PROJECT_ROOT,
    }),
  },
  {
    name: "milestone: code agent produces PlayerController.cs",
    slow: true,
    run: async (page) => {
      // Clean room: remove the fixture so the run must actually WRITE the
      // file — otherwise a leftover from a previous run would pass silently.
      const pre = readPlayerController(PROJECT_ROOT);
      if (pre.file) fs.unlinkSync(pre.file);
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await page.waitForTimeout(1000);
      const chat = await sendAndSettle(
        page,
        "write a PlayerController.cs script that moves the player with WASD in Unity",
        { idleTimeout: 420_000 },
      );
      // Outcome-based wait on BOTH truths: the file on disk and this task's
      // run status. The file can land before the run finalizes, and a run that
      // writes then fails is not a pass — so wait for the verdict to go green
      // instead of asserting mid-run.
      let file = null;
      let content = "";
      let run = null;
      let verdict = null;
      const deadline = Date.now() + 300_000;
      while (Date.now() < deadline) {
        ({ file, content } = readPlayerController(PROJECT_ROOT));
        run = await readLatestCodeRun(PROJECT_ROOT).catch(() => null);
        verdict = codeMilestoneVerdict({ file, content, run });
        if (verdict.ok) break;
        await sleepFor(5000);
      }
      verdict ??= codeMilestoneVerdict({ file, content, run });
      return artifactStageVerdict(
        {
          ok: verdict.ok,
          detail: verdict.detail + (file ? "" : ` · ${JSON.stringify(chat.text.slice(0, 120))}`),
        },
        chat,
      );
    },
  },

  // ---- asset flow: approve the image, then make a 3D asset ----------------
  // The user's path end to end: approve a generated concept, continue it into a
  // 3D asset, and verify the 3D output itself (a loadable glTF with geometry,
  // provenance, the processed master, the card and its approval) — not just a
  // card that says it worked.
  //
  // Slow by nature: Hunyuan3D takes 25-40 minutes on a 4 GB GPU and the Blender
  // clean/paint/optimize pass adds minutes more, so nothing here waits on the
  // conversation text or a fixed sleep. Both legs are followed through the job
  // queue (jobs.progress, model3d_processing_jobs.processing_stage): a stalled
  // job reads as a timeout with the percent it reached, and a running one
  // leaves its progress in the log. Assertions are database truth — approval
  // rows, provenance, files on disk — not the card's appearance.
  {
    name: "asset flow: approve the image → make a 3D asset (3D output verified)",
    slow: true,
    run: async (page) => {
      const checks = [];
      const check = (name, ok, detail = "") => {
        checks.push({ name, ok, detail });
        return ok;
      };
      const verdict = (extra = []) => {
        const failed = checks.filter((c) => !c.ok);
        return {
          ok: failed.length === 0,
          detail: [
            `${checks.length - failed.length}/${checks.length} checks`,
            ...extra,
            ...(failed.length
              ? failed.map((c) => `✗ ${c.name}${c.detail ? `: ${c.detail}` : ""}`)
              : ["all green"]),
          ].join(" · "),
        };
      };

      // The assertions read the fixture project's DB, so it must be the open
      // project (the milestone stage opens it — `--only` skips that stage).
      if (!(await openProject(page, PROJECT_ROOT))) {
        return { ok: false, detail: `fixture project ${PROJECT_ROOT} is not open` };
      }
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await logIdle(page, 60_000).catch(() => {});

      // A ready concept card (Make-3D renders only while its asset exists).
      // When this history has none, make one through the queue; a settle
      // timeout is then its own check rather than an abort, so the artifact
      // checks below still run and report what the backend did.
      let resolved = await resolveReadyCard(page);
      if (!resolved) {
        const generated = await generateConceptImage(page, (chat) =>
          check("concept prompt settled", chat.settled, chat.settled ? "" : unsettledMessage(chat)),
        );
        if (!generated.ok) return generated;
        resolved = await resolveReadyCard(page);
      }
      if (!resolved) {
        return { ok: false, detail: `no ready concept card points at an asset in ${PROJECT_DB}` };
      }
      // Anchor every later step to this card: approving it removes the Make-3D
      // action, and a locator filtered on the action would drift to the NEXT
      // ready card.
      const { card: concept, assetId: imageId } = resolved;

      // 1) Approve the concept — the row is the proof, not the badge.
      check("image approval persisted", await approveConcept(page, concept, imageId), "no approval row within 45s");

      // 2) Make the 3D asset. Approving an image turns "Make a 3D asset from
      //    this" into "Continue to 3D", so accept either caption: this stage is
      //    about the chain, not the wording of the button that starts it.
      const startedAtMs = Date.now();
      // The approved card must keep exactly one 3D action (Continue to 3D) and
      // no Approve left to click — proven on the rendered card, not assumed.
      const continueButton = concept.locator('button:has-text("Continue to 3D")');
      const continueReady = await continueButton
        .waitFor({ state: "visible", timeout: 60_000 })
        .then(() => true)
        .catch(() => false);
      check("approved card offers Continue to 3D", continueReady);
      const approveLeft = await concept.locator('button:has-text("✅ Approve")').count();
      check("approved card has no Approve button left", approveLeft === 0, `${approveLeft} Approve button(s)`);
      const make3dButton = continueReady
        ? continueButton.first()
        : concept.locator('button:has-text("Make a 3D asset from this")').first();
      const make3dReady = continueReady || (await make3dButton.count()) > 0;
      if (!make3dReady) return verdict(["chain not started"]);
      const make3dLabel = (await make3dButton.innerText().catch(() => ""))
        .replace(/[^\x20-\x7e]/g, "")
        .trim();
      await make3dButton.click();

      // 3) Generation, waited on through the job queue.
      const generation = await waitForJobProgress({
        read: () =>
          projectDb(
            `SELECT job_id, status, progress, error_code FROM jobs
              WHERE job_type LIKE 'hunyuan%' AND created_at_ms >= ?
              ORDER BY created_at_ms DESC LIMIT 1`,
            [startedAtMs - 5_000],
          ).then((rows) => rows[0] ?? null),
        isDone: (job) => ["completed", "failed", "cancelled"].includes(job.status),
        onProgress: ({ progress }) => console.log(`  hunyuan.generate … ${progress ?? 0}%`),
        intervalMs: 20_000,
        deadlineMs: GENERATION_DEADLINE_MS,
      });
      check(
        "Hunyuan3D generation completed",
        !generation.timedOut && generation.state?.status === "completed",
        generation.timedOut
          ? `timed out after ${Math.round(generation.elapsedMs / 60_000)} min at ${generation.progress ?? 0}%`
          : `status ${generation.state?.status ?? "no job"}${generation.state?.error_code ? ` (${generation.state.error_code})` : ""}`,
      );

      // 4) Provenance: the 3D asset is the child of the concept it came from.
      const [child] = await projectDb(
        `SELECT asset_id FROM asset_provenance
          WHERE parent_asset_id = ? AND generated_at_ms >= ?
          ORDER BY generated_at_ms DESC LIMIT 1`,
        [imageId, startedAtMs - 5_000],
      );
      check("provenance links the new 3D asset to the concept", Boolean(child), child?.asset_id ?? "no child asset row");

      // 4b) One generation, one asset row: the adopt-instead-of-mint rule.
      //
      // A retry — or a stale worker that keeps running after autopilot requeued
      // its job — must ADOPT the committed master instead of minting a second
      // asset for the same job. The unit tests pin that race inside the commit;
      // this proves the same rule end to end, on the job this run actually ran,
      // by reading what the project DB recorded for it.
      if (generation.state?.job_id) {
        const [minted] = await projectDb(
          `SELECT COUNT(DISTINCT p.asset_id) AS assets, COUNT(*) AS provenance_rows
             FROM asset_provenance p
             JOIN assets a ON a.asset_id = p.asset_id
            WHERE p.generating_job_id = ?`,
          [generation.state.job_id],
        );
        check(
          "one generation minted exactly one asset row",
          minted?.assets === 1 && minted?.provenance_rows === 1,
          `job ${generation.state.job_id.slice(0, 13)}… → ${minted?.assets ?? 0} asset row(s), ${minted?.provenance_rows ?? 0} provenance row(s)`,
        );
      }

      // 5) The Blender pass, also waited on through the job queue. Linkage is
      //    subtle: the processing job's source_asset_id is the generated 3D
      //    child, never the source image.
      const processing = child
        ? await waitForJobProgress({
            read: () =>
              projectDb(
                `SELECT job_id, processing_stage AS stage, progress, error_code, error_message,
                        completed_at_ms, output_master_path, lod0_path, lod1_path, lod2_path
                   FROM model3d_processing_jobs
                  WHERE source_asset_id = ?
                  ORDER BY created_at_ms DESC LIMIT 1`,
                [child.asset_id],
              ).then((rows) => rows[0] ?? null),
            isDone: (job) => Boolean(job.error_code) || Boolean(job.completed_at_ms && job.output_master_path),
            onProgress: ({ progress, stage }) =>
              console.log(`  model3d.processing … ${stage ?? "queued"} ${progress ?? 0}%`),
            intervalMs: 20_000,
            deadlineMs: PROCESSING_DEADLINE_MS,
          })
        : null;
      check(
        "Blender clean/paint/optimize chain completed",
        Boolean(
          processing &&
            !processing.timedOut &&
            !processing.state?.error_code &&
            processing.state?.output_master_path,
        ),
        processing?.timedOut
          ? `timed out at stage ${processing.stages.at(-1) ?? "?"}`
          : (processing?.state?.error_code ??
              processing?.state?.error_message ??
              processing?.state?.stage ??
              "no processing job"),
      );

      // 6) The 3D output itself, not just its rows. A byte count cannot tell a
      //    finished export from a header-only stub or a truncated copy, so the
      //    container is parsed: GLB magic, glTF 2.0, and real mesh geometry.
      const masterPath = processing?.state?.output_master_path;
      const masterBytes = masterPath && fs.existsSync(masterPath) ? fs.readFileSync(masterPath) : null;
      const master = masterBytes ? glbInspect(masterBytes) : null;
      check(
        "processed 3D output is a loadable glTF 2.0 model with geometry",
        Boolean(master?.ok),
        master
          ? `${path.basename(masterPath)} · ${master.ok ? master.detail : master.reason}`
          : masterPath
            ? `${path.basename(masterPath)} is missing from disk`
            : "no output_master_path on the processing job",
      );
      if (child) {
        const [asset] = await projectDb(
          "SELECT media_kind, managed_master_path, file_size FROM assets WHERE asset_id = ?",
          [child.asset_id],
        );
        const managed = asset?.managed_master_path;
        const managedBytes = managed && fs.existsSync(managed) ? fs.readFileSync(managed) : null;
        const managedGlb = managedBytes ? glbInspect(managedBytes) : null;
        check(
          "generated 3D master is a loadable model recorded as a model3d asset",
          asset?.media_kind === "model3d" && Boolean(managedGlb?.ok) && asset.file_size > 0,
          managedGlb
            ? `${path.basename(managed)} · ${managedGlb.ok ? managedGlb.detail : managedGlb.reason} · assets.file_size ${asset?.file_size}`
            : `${managed ? path.basename(managed) : "no managed_master_path"} · missing on disk`,
        );
      }

      // 6b) Every derivative the pass reports must be real: a LOD row pointing
      //     at a file nobody wrote is the quiet way a broken optimize step
      //     ships.
      const lodPaths = [
        ["LOD0", processing?.state?.lod0_path],
        ["LOD1", processing?.state?.lod1_path],
        ["LOD2", processing?.state?.lod2_path],
      ].filter(([, p]) => Boolean(p));
      check(
        "every reported LOD exists on disk",
        lodPaths.every(([, p]) => fs.existsSync(p)),
        lodPaths.length
          ? lodPaths.map(([name, p]) => `${name} ${fs.existsSync(p) ? "✓" : "✗"}`).join(" · ")
          : "no LOD paths recorded (this profile does not emit them)",
      );

      // 7) The card follows the chain: it re-binds to the FINAL processed asset
      //    and reports the finished model.
      //
      //    The wait follows backend truth, not a stopwatch: the processing job's
      //    own row and the asset row it generated decide whether a card is owed,
      //    and then the card is waited for by identity. A slow but healthy chain
      //    therefore still gets its card, while an incomplete one is reported as
      //    the backend failure it is instead of "no card". The previous 2-minute
      //    poll also could not pass at all here: "Continue to 3D" leaves the app
      //    on the generator route, where no `.studio-chat-card` exists, and it
      //    identified the card by "imported recently" rather than by the asset
      //    the processing job actually produced.
      const chainComplete = Boolean(
        child &&
          processing &&
          !processing.timedOut &&
          !processing.state?.error_code &&
          processing.state?.output_master_path,
      );
      // Provenance names the asset a job generated, so the processed master's id
      // comes from the database — never from a card that merely looks new.
      const [processed] = processing?.state?.job_id
        ? await projectDb(
            "SELECT asset_id FROM asset_provenance WHERE generating_job_id = ? ORDER BY asset_id LIMIT 1",
            [processing.state.job_id],
          )
        : [];
      const processedAssetId = processed?.asset_id ?? null;
      let card3d = null;
      if (chainComplete && processedAssetId) {
        // The chain finished, so the chat has to be mounted again before its
        // cards can exist at all.
        await page.evaluate(() => (window.location.hash = "studio-chat"));
        const cardForProcessed = page
          .locator(".studio-chat-card")
          .filter({ hasText: processedAssetId.slice(0, 13) })
          .first();
        // A state wait: the card renders as soon as the restored history is
        // mounted. The timeout is only a safety valve for a wedged app, not the
        // window in which a healthy chain has to finish.
        const rendered = await cardForProcessed
          .waitFor({ state: "visible", timeout: 300_000 })
          .then(() => true)
          .catch(() => false);
        if (rendered) card3d = cardForProcessed;
      }
      check(
        "chat card reports the created 3D asset",
        Boolean(card3d),
        card3d
          ? `${processedAssetId.slice(0, 13)}… (processing job ${processing.state.job_id.slice(0, 8)}…)`
          : chainComplete
            ? processedAssetId
              ? `no card for processed asset ${processedAssetId.slice(0, 13)}… after the chain completed`
              : `the processing job recorded no asset row (job ${processing.state?.job_id ?? "?"})`
            : `the chain did not complete (${processing?.state?.error_code ?? processing?.state?.stage ?? generation.state?.status ?? "no processing job"})`,
      );

      // 8) Approve the 3D asset on that card.
      const approve3d = card3d ? card3d.locator('button:has-text("✅ Approve")') : null;
      const hasApprove3d = approve3d ? (await approve3d.count()) > 0 : false;
      if (hasApprove3d) await approve3d.first().click();
      const approval3d = hasApprove3d
        ? await waitForJobProgress({
            read: () =>
              projectDb("SELECT status FROM asset_approvals WHERE asset_id = ?", [processedAssetId]).then(
                (rows) => rows[0] ?? null,
              ),
            isDone: (row) => row.status === "approved",
            intervalMs: 1_000,
            deadlineMs: 45_000,
          })
        : null;
      check(
        "3D approval persisted",
        Boolean(approval3d && !approval3d.timedOut),
        hasApprove3d
          ? (approval3d?.state?.status ?? "no approval row within 45s")
          : "the 3D card offered no Approve button",
      );

      return verdict([
        `hunyuan ${generation.state?.status ?? "?"} at ${generation.progress ?? 0}% in ${Math.round(generation.elapsedMs / 60_000)} min / ${generation.samples} polls`,
        `stages ${processing?.stages.join("→") || "none"}`,
        `started with ${JSON.stringify(make3dLabel || "no action")}`,
        `concept ${imageId.slice(0, 13)}…`,
      ]);
    },
  },

  // ---- stale card: a deleted asset's chat card drops its actions ----------
  // Chat history keeps its cards after the asset behind one is deleted from
  // the Assets page. The restore path must notice and stop offering Approve /
  // Continue to 3D / Send to Unity on that dead id — proven here by deleting a
  // real approved asset through the app and reopening the conversation.
  {
    name: "stale card: deleting an approved asset drops the card's actions",
    slow: true,
    run: async (page) => {
      if (!(await openProject(page, PROJECT_ROOT))) {
        return { ok: false, detail: `fixture project ${PROJECT_ROOT} is not open` };
      }
      // Self-contained: the target is created and approved here through the
      // job queue when the project has none, so this stage no longer depends on
      // the asset-flow stage having left an approved image behind — which is
      // why `--only "stale card"` failed before touching the UI on a project
      // whose assets are all model3d.
      //
      // Same treatment as the other artifact stages: the send is tolerant, and
      // a settle timeout becomes its own failing check instead of an abort
      // that hides what the DB and the card actually say.
      const checks = [];
      const check = (name, ok, detail = "") => checks.push({ name, ok, detail });
      const candidate = await approvedImageCardForDeletion(page, (chat) =>
        check("concept prompt settled", chat.settled, chat.settled ? "" : unsettledMessage(chat)),
      );
      if (!candidate.ok) return { ok: false, detail: candidate.detail };
      const assetId = candidate.assetId;
      const shortId = assetId.slice(0, 13);

      // 1) The card exists in chat before the delete, so the later assertion
      //    is about a real card.
      const cardBefore = page
        .locator(".studio-chat-card")
        .filter({ hasText: shortId })
        .first();
      const hadCard = await cardBefore.waitFor({ state: "visible", timeout: 30_000 }).then(() => true).catch(() => false);
      if (!hadCard) {
        return { ok: false, detail: `no chat card for approved asset ${shortId}… in the restored history` };
      }

      // 2) Delete the asset through the Assets page (the real UI path).
      //    The delete asks for confirmation; WebView2 does not surface that
      //    confirm as a Playwright dialog, so the handler is belt-and-braces
      //    (it is accepted if it does fire) and never the condition for success.
      await page.evaluate(() => (window.location.hash = "assets"));
      // Deleting asks `window.confirm`, which WebView2 does not surface to CDP as
      // a dialog, so accept it in-page — otherwise the click returns false and
      // the stage measures the dialog instead of the delete.
      await page.evaluate(() => {
        window.confirm = () => true;
      });
      // The list labels rows by filename, and generated files share them
      // ("processed-model.glb" x5 in a fixture copy), so the row must be chosen
      // by IDENTITY: click a row, read the Asset ID its detail pane shows, and
      // only delete when that id is this asset.
      const [named] = await projectDb("SELECT original_filename FROM assets WHERE asset_id = ?", [assetId]);
      const label = named?.original_filename ?? shortId;
      const rows = page.locator(".asset-list-item").filter({ hasText: label });
      // Wait for the library to render this row before counting (the page loads
      // its list asynchronously after the route change).
      await rows.first().waitFor({ state: "visible", timeout: 30_000 }).catch(() => {});
      const rowCount = await rows.count();
      let selected = false;
      for (let i = 0; i < rowCount && !selected; i += 1) {
        await rows.nth(i).click({ timeout: 15_000 }).catch(() => {});
        const shownId = await page
          .locator(".asset-detail .metadata-value--mono")
          .first()
          .innerText({ timeout: 10_000 })
          .catch(() => "");
        selected = shownId.trim() === assetId;
      }
      if (!selected) {
        return { ok: false, detail: `asset ${shortId}… is not listed on the Assets page` };
      }
      await page.locator(".asset-detail__delete").first().click({ timeout: 15_000 });
      // waitForJobProgress only checks isDone for a present row, so a deleted
      // row (null) would never finish it. Poll for the row's absence directly.
      const deadline = Date.now() + 30_000;
      let rowRemains = true;
      while (rowRemains && Date.now() < deadline) {
        const rows = await projectDb("SELECT asset_id FROM assets WHERE asset_id = ?", [assetId]);
        rowRemains = rows.length > 0;
        if (rowRemains) await sleepFor(1_000);
      }
      if (rowRemains) {
        const banner = await page.locator(".error-banner").allInnerTexts().catch(() => []);
        const deleteBtn = await page.locator(".asset-detail__delete").count();
        return {
          ok: false,
          detail: `asset ${shortId}… still exists after delete (delete button: ${deleteBtn}, app error: ${banner.join(" | ") || "none"})`,
        };
      }

      // 3) Reopen the conversation so the card is restored from history
      //    against the now-missing asset.
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await page.reload();
      await page.evaluate(() => (window.location.hash = "studio-chat"));

      // 4) The restored card must keep only the stale notice: no Approve,
      //    no Continue to 3D / Make a 3D asset, no Send to Unity.
      const card = page
        .locator(".studio-chat-card")
        .filter({ hasText: shortId })
        .first();
      // Wait on the card's own resolved state instead of a delay: either the
      // stale notice is on it, or a forbidden action survived (the failure this
      // stage exists for). Both mean the restore has decided; a timeout means
      // neither ever rendered, and the verdict below reports exactly that.
      const resolved = await page
        .waitForFunction(
          (id) => {
            const element = Array.from(document.querySelectorAll(".studio-chat-card")).find(
              (candidate) => (candidate.textContent ?? "").includes(id),
            );
            if (!element) return false;
            if (element.querySelector(".studio-chat-card__stale")) return true;
            return Array.from(element.querySelectorAll("button")).some((button) =>
              /Approve|Continue to 3D|Make a 3D asset|Send to Unity/.test(button.innerText),
            );
          },
          shortId,
          { timeout: 30_000 },
        )
        .then(() => true)
        .catch(() => false);
      const stillThere = (await card.count()) > 0;
      if (!stillThere) {
        return { ok: false, detail: `card for deleted asset ${shortId}… was dropped instead of kept with a notice` };
      }
      const verdictStale = staleCardVerdict({
        staleNotices: await card.locator(".studio-chat-card__stale").count(),
        buttonTexts: await card.locator("button").allInnerTexts(),
      });
      // The card/DB verdict leads; any failed check (a settle timeout) is
      // appended beside it, so the stage reports both instead of only one.
      const failed = checks.filter((entry) => !entry.ok);
      return {
        ok: verdictStale.ok && failed.length === 0,
        detail: [
          verdictStale.ok
            ? `${shortId}… deleted; restored card shows the stale notice with no actions`
            : `stale notice missing or forbidden actions ${JSON.stringify(verdictStale.forbidden)}` +
              (resolved ? "" : " (the restored card never reached a decision in 30s)"),
          ...failed.map((entry) => `✗ ${entry.name}${entry.detail ? `: ${entry.detail}` : ""}`),
        ].join(" · "),
      };
    },
  },
  // Stage 24 repair-lock scenarios, on the same app instance and the same
  // results/JUnit output as every other stage. `--only "repair lock"` runs just
  // these; G stays NOT EXERCISED there rather than being simulated.
  ...repairLockStages({ outDir: OUT_DIR, context: e2eContext }),

  // Composer layout + pre-send guard. Last on purpose: the long-conversation
  // stage replaces the saved chat history through the app's own IPC and clears
  // it again, so earlier stages see the history they expect.
  ...composerStages(),
];

// No app, no suite: a headless CI runner has no Nexora desktop install and no
// WebView2, so attaching/launching fails before any stage can run. That is a
// skip, not a failure — every stage is reported as skipped (never as a pass)
// and the run exits 0 so `npm run ci` is usable off the desktop.
let app = null;
/** The fixture is copied for runs that own the app.
 *
 *  The conversation, chat history and job rows all live in the project DB, so a
 *  shared fixture restores the previous run's thread — "a new card from this
 *  prompt" could then be satisfied by an old one, and the run would keep editing
 *  the fixture other runs read. The copy is per run and thrown away with it.
 */
function privateProject(source) {
  // Absolute on purpose: the app opens the path through its own process CWD,
  // so a relative path would resolve somewhere else entirely.
  if (process.env.E2E_PRIVATE_PROJECT === "0") return path.resolve(source);
  const target = path.resolve(OUT_DIR, "projects", path.basename(source));
  fs.rmSync(target, { recursive: true, force: true });
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.cpSync(source, target, { recursive: true });
  console.log(`e2e: private project ${target}`);
  return target;
}

let browser = null;
let page = null;
let appError = "";
if (BUILD) {
  const build = buildAndInstall();
  if (!build.ok) {
    // The stages would otherwise quietly drive the old binary, which is the
    // failure this flag exists to prevent.
    appError = `--build failed: ${build.detail}`;
  } else {
    console.log(`build: ${build.detail}`);
  }
}
try {
  if (appError) throw new Error(appError);
  app = await ensureApp();
  // The instance is always run-owned now, so the fixture is always a run-owned
  // copy: the shared one restores the previous run's thread and cards.
  PROJECT_ROOT = privateProject(PROJECT_ROOT);
  PROJECT_DB = path.join(PROJECT_ROOT, "nexora.db");
  ({ browser, page } = await connectPage(chromium));
  // Launch-time image snapshot: the repair-lock stages compare against it, so a
  // binary swapped mid-run cannot be reported as the one that was verified.
  const launchedExe = appExePath();
  e2eContext.exeAtLaunch = {
    path: launchedExe,
    sha256: crypto.createHash("sha256").update(fs.readFileSync(launchedExe)).digest("hex"),
    size: fs.statSync(launchedExe).size,
    mtimeMs: fs.statSync(launchedExe).mtimeMs,
  };
} catch (err) {
  if (err instanceof E2EAppRefused) {
    console.error(`
=== e2e: REFUSED — nothing was run ===
${err.message}
`);
    process.exit(2);
  }
  appError = String(err?.message ?? err).slice(0, 300);
}

if (!page) {
  // Do not leave a private instance running when nothing could be verified.
  await app?.stop?.();
  const reason = `no Nexora app available (${appError || "unknown reason"})`;
  for (const stage of stages) {
    if (ONLY && !stage.name.includes(ONLY)) continue;
    record(stage.name, false, reason, { skipped: true });
  }
  fs.writeFileSync(path.join(OUT_DIR, "results.json"), JSON.stringify(results, null, 2));
  console.log(`\n=== e2e: SKIPPED — ${reason} — nothing was verified ===`);
  if (REQUIRE_APP) console.error("(--require-app was passed, so this counts as a failure)");
  writeJUnit();
  process.exit(REQUIRE_APP ? 1 : 0);
}

try {
  for (const stage of stages) {
    if (ONLY && !stage.name.includes(ONLY)) {
      continue;
    }
    if (FAST && stage.slow) {
      record(stage.name, false, "skipped (--fast)", { skipped: true });
      continue;
    }
    const stageStarted = Date.now();
    try {
      const { ok, detail, skipped = false, evidence = null } = await stage.run(page);
      record(stage.name, ok, detail, { durationMs: Date.now() - stageStarted, skipped, evidence });
      await shot(page, `e2e-${String(results.length).padStart(2, "0")}`);
    } catch (err) {
      record(stage.name, false, String(err).slice(0, 200), {
        durationMs: Date.now() - stageStarted,
      });
      await shot(page, `e2e-${String(results.length).padStart(2, "0")}-error`).catch(() => {});
    }
  }
} finally {
  await browser.close().catch(() => {});
  if (app?.startedByUs && !KEEP_APP) await app.stop();
}

fs.writeFileSync(path.join(OUT_DIR, "results.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok && !r.skipped).length;
const skipped = results.filter((r) => r.skipped).length;
const failed = results.length - passed - skipped;
console.log(
  `\n=== e2e: ${passed}/${results.length} checks passed` +
    `${failed ? ` — ${failed} FAILED` : ""}${skipped ? ` — ${skipped} skipped` : ""} ===`
);
writeJUnit();
process.exit(failed ? 1 : 0);
