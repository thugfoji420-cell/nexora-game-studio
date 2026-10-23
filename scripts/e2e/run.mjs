// Repeatable E2E suite for the installed Nexora app (round-4 flow).
//
//   npm run test:e2e            full suite (includes real image + code runs)
//   npm run test:e2e -- --fast  skip the slow generation stages
//   npm run test:e2e -- --keep-app   leave an app we launched running at the end
//
// Env: E2E_APP_EXE, E2E_CDP_URL, E2E_PROJECT_ROOT, E2E_OUT_DIR.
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
  bodyText,
  connectPage,
  ensureApp,
  logIdle,
  openProject,
  readLatestCodeRun,
  readPlayerController,
  sendAndWait,
  shot,
  sleepFor,
} from "./lib.mjs";

const PROJECT_ROOT =
  process.env.E2E_PROJECT_ROOT ||
  "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";

const args = process.argv.slice(2);
const FAST = args.includes("--fast");
const KEEP_APP = args.includes("--keep-app");

if (args.includes("--help")) {
  console.log(
    "Usage: node scripts/e2e/run.mjs [--fast] [--keep-app]\n" +
      "  --fast      skip slow stages (image work order, code milestone)\n" +
      "  --keep-app  do not close the app when the suite launched it\n"
  );
  process.exit(0);
}

fs.rmSync(OUT_DIR, { recursive: true, force: true });
fs.mkdirSync(OUT_DIR, { recursive: true });
const results = [];
const record = (name, ok, detail = "") => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

// The router's work-order acknowledgement — chat answers must NOT trigger it.
const pipelineAckRe =
  /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game|Write)/i;

const stages = [
  {
    name: "boot: dashboard renders",
    run: async (page) => {
      await page.waitForFunction(
        () => /NEXORA\s+GAME STUDIO/i.test(document.body.innerText),
        null,
        { timeout: 30_000 }
      );
      return { ok: true, detail: await page.url() };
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
      await sendAndWait(page, "make a neon sports car concept art only", {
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
      return {
        ok: ready,
        detail: ready ? "asset card with Approve action appeared" : "no ready-asset card within 5 min",
      };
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
      const added = await sendAndWait(
        page,
        "write a PlayerController.cs script that moves the player with WASD in Unity",
        { idleTimeout: 420_000 }
      );
      // Outcome-based wait: poll the disk until the file lands (the agent may
      // still be finishing its run after the conversation settles).
      let file = null;
      let content = "";
      const deadline = Date.now() + 300_000;
      while (Date.now() < deadline) {
        ({ file, content } = readPlayerController(PROJECT_ROOT));
        if (file && /WASD|Input\.|GetKey|transform\.(Translate|position)/i.test(content)) break;
        await sleepFor(5000);
      }
      const run = await readLatestCodeRun(PROJECT_ROOT).catch(() => null);
      const hasCode = /WASD|Input\.|GetKey|transform\.(Translate|position)/i.test(content);
      return {
        ok: Boolean(file) && hasCode,
        detail:
          `${file || "(no file)"} · ${content.length} bytes` +
          (run ? ` · run ${run.status} via ${run.model} (${run.steps_used} steps)` : "") +
          (file ? "" : ` · ${JSON.stringify(added.slice(0, 120))}`),
      };
    },
  },
];

const app = await ensureApp();
const { browser, page } = await connectPage(chromium);
try {
  for (const stage of stages) {
    if (FAST && stage.slow) {
      console.log(`SKIP  ${stage.name} (--fast)`);
      continue;
    }
    try {
      const { ok, detail } = await stage.run(page);
      record(stage.name, ok, detail);
      await shot(page, `e2e-${String(results.length).padStart(2, "0")}`);
    } catch (err) {
      record(stage.name, false, String(err).slice(0, 200));
      await shot(page, `e2e-${String(results.length).padStart(2, "0")}-error`).catch(() => {});
    }
  }
} finally {
  await browser.close().catch(() => {});
  if (app.startedByUs && !KEEP_APP) await app.stop();
}

fs.writeFileSync(path.join(OUT_DIR, "results.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
const failed = results.length - passed;
console.log(`\n=== e2e: ${passed}/${results.length} checks passed${failed ? ` — ${failed} FAILED` : ""} ===`);
process.exit(failed ? 1 : 0);
