// Repeatable E2E suite for the installed Nexora app (round-4 flow).
//
//   npm run test:e2e            full suite (real image, code and 3D-chain runs)
//   npm run test:e2e -- --fast  skip the slow generation stages (image work
//                               order, code milestone, asset flow)
//   npm run test:e2e -- --keep-app   leave an app we launched running at the end
//   npm run test:e2e -- --only "never writes"   run one stage by name substring
//   npm run test:e2e -- --junit out.xml   write the JUnit report there
//   npm run test:e2e -- --require-app     fail (not skip) when no app is reachable
//
// Env: E2E_APP_EXE, E2E_CDP_URL, E2E_PROJECT_ROOT, E2E_OUT_DIR, E2E_JUNIT_PATH.
//
// Every run writes a JUnit report (default <OUT_DIR>/junit.xml) so `npm run ci`
// and CI can consume the outcome. A host with no Nexora app to attach to or
// launch — a plain Linux CI runner — reports every stage as <skipped> and exits
// 0, which is the honest result: nothing was verified, nothing failed.
//
// The suite attaches to a running app over CDP when one is up, otherwise it
// launches the installed exe itself. Assertions are outcome-based (text the
// UI must reach, files on disk, rows in the project DB) — never fixed sleeps.

import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import {
  CDP_URL,
  OUT_DIR,
  artifactStageVerdict,
  bodyText,
  codeMilestoneVerdict,
  connectPage,
  ensureApp,
  glbInspect,
  logIdle,
  staleCardVerdict,
  openProject,
  readLatestCodeRun,
  readPlayerController,
  sendAndSettle,
  sendAndWait,
  shot,
  sleepFor,
  unsettledMessage,
  waitForJobProgress,
} from "./lib.mjs";
import { renderJUnit } from "./junit.mjs";

const PROJECT_ROOT =
  process.env.E2E_PROJECT_ROOT ||
  "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";

const args = process.argv.slice(2);
const FAST = args.includes("--fast");
const KEEP_APP = args.includes("--keep-app");
const ONLY = args.includes("--only") ? args[args.indexOf("--only") + 1] : null;
const REQUIRE_APP = args.includes("--require-app");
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

/** The app's saved LLM config — the file a startup save would rewrite. */
function llmConfigPath() {
  const base = process.env.LOCALAPPDATA;
  if (!base) return null;
  const file = path.join(base, "com.nexora.gamestudio", "llm_config.json");
  return fs.existsSync(file) ? file : null;
}

/** Size + mtime: enough to see a write even when the content is identical. */
function configSnapshot(file) {
  const stat = fs.statSync(file);
  return { size: stat.size, mtimeMs: stat.mtimeMs };
}

fs.rmSync(OUT_DIR, { recursive: true, force: true });
fs.mkdirSync(OUT_DIR, { recursive: true });
const startedAtMs = Date.now();
const results = [];
/** Record one stage outcome. `durationMs` and `skipped` feed the JUnit report
 *  (skipped stages must not read as passes there). */
const record = (name, ok, detail = "", { durationMs = 0, skipped = false } = {}) => {
  results.push({ name, ok, detail, durationMs, skipped });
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
const PROJECT_DB = path.join(PROJECT_ROOT, "nexora.db");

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

/**
 * An approved, un-delivered IMAGE asset whose chat card the restored history
 * actually shows.
 *
 * The stale-card stage needs one to delete, and it must not borrow whatever the
 * asset-flow stage happens to leave behind: `--only "stale card"` runs against a
 * project whose image assets may all be gone (the fixture ships model3d assets
 * only), and the candidate query alone then returns nothing before any UI step.
 * When no candidate exists this creates and approves a concept itself, waiting
 * on the job queue rather than on the reply text.
 */
async function approvedImageCardForDeletion(page) {
  const shownApproved = async () => {
    await page.evaluate(() => (window.location.hash = "studio-chat"));
    await logIdle(page, 60_000).catch(() => {});
    await sleepFor(2000);
    // Cards render the asset id's first 13 characters, so read those from the
    // DOM and match them to the approved assets.
    const shownPrefixes = await page.locator(".studio-chat-card code").allInnerTexts();
    const shown = new Set(shownPrefixes.map((text) => text.replace(/…$/, "")));
    const approved = await projectDb(
      "SELECT a.asset_id FROM assets a JOIN asset_approvals ap ON ap.asset_id = a.asset_id " +
        "WHERE ap.status = 'approved' AND a.media_kind = 'image' " +
        "AND NOT EXISTS (SELECT 1 FROM unity_deliveries u WHERE u.asset_id = a.asset_id) " +
        "ORDER BY ap.approved_at_ms DESC",
    );
    const target = approved.find((row) => shown.has(row.asset_id.slice(0, 13)));
    return target ? { ok: true, target } : { ok: false, shownPrefixes };
  };

  const existing = await shownApproved();
  if (existing.ok) return existing;

  // Nothing to delete yet: make a concept the way the chat does.
  const since = Date.now();
  await sendAndWait(page, "make a neon sports car concept art only", { idleTimeout: 300_000 });
  const imageJob = await waitForJobProgress({
    read: () =>
      projectDb(
        `SELECT job_id, status, progress FROM jobs
          WHERE job_type LIKE 'image.generate%' AND created_at_ms >= ?
          ORDER BY created_at_ms DESC LIMIT 1`,
        [since],
      ).then((rows) => rows[0] ?? null),
    isDone: (job) => ["completed", "failed", "cancelled"].includes(job.status),
    onProgress: ({ progress }) => console.log(`  image.generate … ${progress ?? 0}%`),
    intervalMs: 5_000,
    deadlineMs: 10 * 60_000,
  });
  if (imageJob.timedOut || imageJob.state?.status !== "completed") {
    return {
      ok: false,
      detail: `could not create the stage's own concept image (${imageJob.state?.status ?? "no job"}${imageJob.timedOut ? `, timed out at ${imageJob.progress ?? 0}%` : ""})`,
    };
  }

  // Resolve the card's truncated id to the full asset id, then approve it —
  // approving removes the Make-3D action, so the id is resolved first.
  const readyCards = page
    .locator(".studio-chat-card")
    .filter({ has: page.locator('button:has-text("Make a 3D asset from this")') });
  await readyCards.first().waitFor({ state: "visible", timeout: 60_000 }).catch(() => {});
  const cardCount = await readyCards.count();
  let assetId = null;
  let card = null;
  for (let i = 0; i < cardCount && !assetId; i += 1) {
    const id = (await readyCards.nth(i).locator("code").first().innerText())
      .replace(/[…\.]/g, "")
      .trim();
    const [row] = await projectDb("SELECT asset_id FROM assets WHERE asset_id LIKE ?", [`${id}%`]);
    if (row) {
      assetId = row.asset_id;
      card = page.locator(".studio-chat-card").filter({ hasText: id }).first();
    }
  }
  if (!assetId) {
    return {
      ok: false,
      detail: `the stage's own concept image has no ready card (${cardCount} ready card(s))`,
    };
  }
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
  if (approval.timedOut) {
    return {
      ok: false,
      detail: `approving the stage's own concept ${assetId.slice(0, 13)}… never persisted`,
    };
  }

  const approved = await shownApproved();
  if (approved.ok) return approved;
  // Approved in the database, but the card is not in this DOM pass: hand the id
  // back and let the stage's own card wait report the honest failure.
  return { ok: true, target: { asset_id: assetId } };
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
      const file = llmConfigPath();
      if (!file) return { ok: true, detail: "skipped: no llm_config.json on this host" };
      const mountFinished = () =>
        page.waitForFunction(
          () => {
            const select = document.querySelector('select[aria-label="Active AI model"]');
            const composer = document.querySelector('[aria-label="Message Nexora"]');
            return Boolean(select && composer);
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
      const added = await sendAndWait(page, prompt);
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
      const chat = await sendAndSettle(page, "make a neon sports car concept art only", {
        idleTimeout: 300_000,
      });
      // Outcome-based: the pipeline's finished-asset card, not the ack text.
      const ready = await page
        .waitForFunction(
          () => /(Ready ·|Approve)/.test(document.querySelector('[role="log"]').innerText),
          null,
          { timeout: 300_000 }
        )
        .then(() => true)
        .catch(() => false);
      return artifactStageVerdict(
        {
          ok: ready,
          detail: ready ? "asset card with Approve action appeared" : "no ready-asset card within 5 min",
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

      // A ready concept card. The Make-3D action only renders while its asset
      // still exists, so cards for deleted assets are skipped by construction.
      const readyCards = page
        .locator(".studio-chat-card")
        .filter({ has: page.locator('button:has-text("Make a 3D asset from this")') });
      if ((await readyCards.count()) === 0) {
        // No ready concept in this history — make one, waiting on the image
        // job rather than on the chat text.
        const since = Date.now();
        // A settle timeout is its own check here rather than an abort, so the
        // job/asset checks below still run and report what the backend did.
        const chat = await sendAndSettle(page, "make a neon sports car concept art only", {
          idleTimeout: 300_000,
        });
        check("concept prompt settled", chat.settled, chat.settled ? "" : unsettledMessage(chat));
        const imageJob = await waitForJobProgress({
          read: () =>
            projectDb(
              `SELECT job_id, status, progress FROM jobs
                WHERE job_type LIKE 'image.generate%' AND created_at_ms >= ?
                ORDER BY created_at_ms DESC LIMIT 1`,
              [since],
            ).then((rows) => rows[0] ?? null),
          isDone: (job) => ["completed", "failed", "cancelled"].includes(job.status),
          onProgress: ({ progress }) => console.log(`  image.generate … ${progress ?? 0}%`),
          intervalMs: 5_000,
          deadlineMs: 10 * 60_000,
        });
        if (imageJob.timedOut || imageJob.state?.status !== "completed") {
          return {
            ok: false,
            detail: `no concept image was generated (${imageJob.state?.status ?? "no job"}${imageJob.timedOut ? `, timed out at ${imageJob.progress ?? 0}%` : ""})`,
          };
        }
        await readyCards.first().waitFor({ state: "visible", timeout: 60_000 }).catch(() => {});
      }

      // Cards show a truncated id, so resolve the full one against `assets`
      // (and skip a card whose asset was deleted — its actions are hidden, but
      // a project opened after mount can still show one). Anchor every later
      // step to that id: approving the concept removes the Make-3D action, and
      // a locator filtered on the action would drift to the NEXT ready card.
      let concept = null;
      let imageId = null;
      const cardCount = await readyCards.count();
      for (let i = 0; i < cardCount && !concept; i += 1) {
        const id = (await readyCards.nth(i).locator("code").first().innerText())
          .replace(/[…\.]/g, "")
          .trim();
        const [row] = await projectDb("SELECT asset_id FROM assets WHERE asset_id LIKE ?", [`${id}%`]);
        if (row) {
          imageId = row.asset_id;
          concept = page.locator(".studio-chat-card").filter({ hasText: id }).first();
        }
      }
      if (!concept) {
        return { ok: false, detail: `none of the ${cardCount} ready concept card(s) point at an asset in ${PROJECT_DB}` };
      }

      // 1) Approve the concept — the row is the proof, not the badge.
      await concept.locator('button:has-text("✅ Approve")').first().click({ timeout: 60_000 });
      const approval = await waitForJobProgress({
        read: () => projectDb("SELECT status FROM asset_approvals WHERE asset_id = ?", [imageId]).then((rows) => rows[0] ?? null),
        isDone: (row) => row.status === "approved",
        intervalMs: 1_000,
        deadlineMs: 45_000,
      });
      check("image approval persisted", !approval.timedOut, approval.state?.status ?? "no approval row within 45s");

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

      // 5) The Blender pass, also waited on through the job queue. Linkage is
      //    subtle: the processing job's source_asset_id is the generated 3D
      //    child, never the source image.
      const processing = child
        ? await waitForJobProgress({
            read: () =>
              projectDb(
                `SELECT processing_stage AS stage, progress, error_code, error_message,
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

      // 7) The card follows the chain: it re-binds to the final processed asset
      //    and reports the finished model. The success text alone is not proof
      //    — an older run leaves the same text in this history — so the card's
      //    asset id must be one this run created.
      const successCards = page
        .locator(".studio-chat-card")
        .filter({ hasText: "3D asset created from the concept" });
      let card3d = null;
      let card3dAssetId = null;
      const cardDeadline = Date.now() + 120_000;
      while (!card3d && Date.now() < cardDeadline) {
        const count = await successCards.count();
        for (let i = count - 1; i >= 0 && !card3d; i -= 1) {
          const card = successCards.nth(i);
          const id = (await card.locator("code").first().innerText().catch(() => ""))
            .replace(/[…\.]/g, "")
            .trim();
          if (!id) continue;
          const [row] = await projectDb(
            "SELECT asset_id, imported_at_ms FROM assets WHERE asset_id LIKE ?",
            [`${id}%`],
          );
          if (row && row.imported_at_ms >= startedAtMs - 5_000) {
            card3d = card;
            card3dAssetId = row.asset_id;
          }
        }
        if (!card3d) await sleepFor(5_000);
      }
      check("chat card reports the created 3D asset", Boolean(card3d), card3dAssetId ?? "no success card for an asset this run created");

      // 8) Approve the 3D asset on that card.
      const approve3d = card3d ? card3d.locator('button:has-text("✅ Approve")') : null;
      const hasApprove3d = approve3d ? (await approve3d.count()) > 0 : false;
      if (hasApprove3d) await approve3d.first().click();
      const approval3d = hasApprove3d
        ? await waitForJobProgress({
            read: () =>
              projectDb("SELECT status FROM asset_approvals WHERE asset_id = ?", [card3dAssetId]).then(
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
      const candidate = await approvedImageCardForDeletion(page);
      if (!candidate.ok) {
        return {
          ok: false,
          detail:
            candidate.detail ??
            `no approved image asset has a restored chat card (cards shown: ${candidate.shownPrefixes?.length ?? 0})`,
        };
      }
      const target = candidate.target;
      const shortId = target.asset_id.slice(0, 13);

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
      await page
        .locator(".asset-list-item")
        .first()
        .waitFor({ state: "visible", timeout: 30_000 })
        .catch(() => {});
      await page.waitForTimeout(1500);
      let dialogSeen = null;
      page.once("dialog", (dialog) => {
        dialogSeen = dialog.message();
        void dialog.accept();
      });
      // The list selects an asset by its filename; the detail pane owns the
      // single Delete button for the SELECTED asset — so wait for the selection
      // to render (its heading is this asset's filename) before clicking. A
      // click that lands while the list is still re-rendering clears the
      // selection again, and the Delete button then belongs to nothing.
      const [named] = await projectDb("SELECT original_filename FROM assets WHERE asset_id = ?", [target.asset_id]);
      const label = named?.original_filename ?? shortId;
      const rowFound = await page
        .locator(".asset-list-item")
        .filter({ hasText: label })
        .first()
        .click({ timeout: 30_000 })
        .then(() => true)
        .catch(() => false);
      if (!rowFound) {
        return { ok: false, detail: `asset ${shortId}… is not listed on the Assets page` };
      }
      const detailReady = await page
        .locator(".asset-detail h3")
        .filter({ hasText: label })
        .first()
        .waitFor({ state: "visible", timeout: 30_000 })
        .then(() => true)
        .catch(() => false);
      if (!detailReady) {
        return {
          ok: false,
          detail: `selecting ${shortId}… never opened its detail pane on the Assets page`,
        };
      }
      await page.locator(".asset-detail__delete").first().click({ timeout: 15_000 });
      // waitForJobProgress only checks isDone for a present row, so a deleted
      // row (null) would never finish it. Poll for the row's absence directly.
      const deadline = Date.now() + 30_000;
      let rowRemains = true;
      while (rowRemains && Date.now() < deadline) {
        const rows = await projectDb("SELECT asset_id FROM assets WHERE asset_id = ?", [target.asset_id]);
        rowRemains = rows.length > 0;
        if (rowRemains) await sleepFor(1_000);
      }
      if (rowRemains) {
        const banner = await page.locator(".error-banner").allInnerTexts().catch(() => []);
        const deleteBtn = await page.locator(".asset-detail__delete").count();
        return {
          ok: false,
          detail: `asset ${shortId}… still exists after delete (dialog: ${dialogSeen ?? "none"}, delete button: ${deleteBtn}, app error: ${banner.join(" | ") || "none"})`,
        };
      }

      // 3) Reopen the conversation so the card is restored from history
      //    against the now-missing asset.
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await page.reload();
      await page.evaluate(() => (window.location.hash = "studio-chat"));
      await logIdle(page, 60_000).catch(() => {});
      await sleepFor(2000);

      // 4) The restored card must keep only the stale notice: no Approve,
      //    no Continue to 3D / Make a 3D asset, no Send to Unity.
      const card = page
        .locator(".studio-chat-card")
        .filter({ hasText: shortId })
        .first();
      const stillThere = (await card.count()) > 0;
      if (!stillThere) {
        return { ok: false, detail: `card for deleted asset ${shortId}… was dropped instead of kept with a notice` };
      }
      const verdictStale = staleCardVerdict({
        staleNotices: await card.locator(".studio-chat-card__stale").count(),
        buttonTexts: await card.locator("button").allInnerTexts(),
      });
      return {
        ok: verdictStale.ok,
        detail: verdictStale.ok
          ? `${shortId}… deleted; restored card shows the stale notice with no actions`
          : `stale notice missing or forbidden actions ${JSON.stringify(verdictStale.forbidden)}`,
      };
    },
  },
];

// No app, no suite: a headless CI runner has no Nexora desktop install and no
// WebView2, so attaching/launching fails before any stage can run. That is a
// skip, not a failure — every stage is reported as skipped (never as a pass)
// and the run exits 0 so `npm run ci` is usable off the desktop.
let app = null;
let browser = null;
let page = null;
let appError = "";
try {
  app = await ensureApp();
  ({ browser, page } = await connectPage(chromium));
} catch (err) {
  appError = String(err?.message ?? err).slice(0, 300);
}

if (!page) {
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
      const { ok, detail } = await stage.run(page);
      record(stage.name, ok, detail, { durationMs: Date.now() - stageStarted });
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
