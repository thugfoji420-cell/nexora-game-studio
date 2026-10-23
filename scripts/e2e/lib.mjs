// E2E helpers — app lifecycle (CDP attach or launch), stable chat-driving
// primitives, evidence capture, and project-DB reads.
//
// Stability lessons baked in (from rounds 2-5):
//  - send text FIRST, then wait for Send to enable (it stays disabled on an
//    empty composer)
//  - diff the conversation before/after a send instead of matching the whole
//    thread (history is restored on mount)
//  - waitForFunction(fn, arg, options) with the real Playwright signature
//  - wait on conditions (aria-busy, text disappearing) instead of fixed sleeps
//  - target the specific provider card, never .first() of a shared button name

import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

export const CDP_URL = process.env.E2E_CDP_URL || "http://127.0.0.1:9222";
export const OUT_DIR = process.env.E2E_OUT_DIR || "test-results/e2e";

const APP_RELATIVE_EXE = path.join(
  "Programs",
  "Nexora Game Studio",
  "nexora-game-studio.exe"
);

export function appExePath() {
  return (
    process.env.E2E_APP_EXE ||
    path.join(process.env.LOCALAPPDATA || "", APP_RELATIVE_EXE)
  );
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function cdpUp() {
  try {
    const res = await fetch(`${CDP_URL}/json/version`, {
      signal: AbortSignal.timeout(2000),
    });
    return res.ok;
  } catch {
    return false;
  }
}

/**
 * Make sure a debuggable app instance is reachable on CDP_URL.
 * Attaches to a running instance when one exists; otherwise launches the
 * installed exe with the WebView2 debugging flag and polls until ready.
 * Returns { startedByUs, stop() } — stop() kills only what we started.
 */
export async function ensureApp() {
  if (await cdpUp()) {
    return { startedByUs: false, stop: async () => {} };
  }
  const exe = appExePath();
  if (!fs.existsSync(exe)) {
    throw new Error(
      `Nexora app not found at ${exe} — install it or set E2E_APP_EXE`
    );
  }
  const port = new URL(CDP_URL).port || "9222";
  const child = spawn(exe, [], {
    detached: true,
    stdio: "ignore",
    env: {
      ...process.env,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
    },
  });
  child.unref();
  for (let i = 0; i < 45; i += 1) {
    if (await cdpUp()) {
      return {
        startedByUs: true,
        stop: async () => {
          spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"]);
        },
      };
    }
    await sleep(1000);
  }
  throw new Error(`app launched but CDP ${CDP_URL} never came up`);
}

/** Connect over CDP and return the Tauri app page. */
export async function connectPage(chromium) {
  const browser = await chromium.connectOverCDP(CDP_URL);
  const pages = browser.contexts().flatMap((c) => c.pages());
  const page =
    pages.find((p) => /tauri\.localhost/.test(p.url())) || pages[0];
  if (!page) throw new Error("no page found over CDP");
  page.setDefaultTimeout(30_000);
  return { browser, page };
}

export const shot = (page, name) =>
  page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) });

export const bodyText = (page) => page.locator("body").innerText();
export const convText = (page) => page.locator('[role="log"]').first().innerText();

/** Wait until the conversation log is not busy (aria-busy is the app's own
 *  streaming indicator — a condition, not a sleep). */
export const logIdle = (page, ms) =>
  page.waitForFunction(
    () => {
      const l = document.querySelector('[role="log"]');
      return l && l.getAttribute("aria-busy") !== "true";
    },
    null,
    { timeout: ms }
  );

/**
 * Wait until the conversation is genuinely settled: no aria-busy flag, none of
 * the UI's in-progress markers ('Working…', 'Thinking…'), and the log text is
 * unchanged across two consecutive reads 2.5s apart. aria-busy alone is not
 * enough — it covers streaming but not the interpretation/thinking phases.
 * Returns true when settled, false on timeout (callers fall back gracefully).
 */
export async function waitForSettle(page, timeoutMs = 300_000) {
  const deadline = Date.now() + timeoutMs;
  let last = await convText(page).catch(() => "");
  while (Date.now() < deadline) {
    await sleep(2500);
    const busy = await page
      .evaluate(() => {
        const l = document.querySelector('[role="log"]');
        const text = l ? l.innerText : "";
        return (
          !l ||
          l.getAttribute("aria-busy") === "true" ||
          /Working…|Thinking…/.test(text)
        );
      })
      .catch(() => true);
    const now = await convText(page).catch(() => last);
    if (!busy && now === last) return true;
    last = now;
  }
  return false;
}

/**
 * Send one prompt and wait for the reply to settle. Returns the text added to
 * the conversation by this send (before/after diff — history on mount is
 * ignored). Retries once when the reply comes back empty (transient LLM hiccup).
 */
export async function sendAndWait(page, prompt, { idleTimeout = 300_000 } = {}) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    await page.keyboard.press("Escape").catch(() => {});
    // Finish any in-flight work first (best effort — never throws).
    await waitForSettle(page, 300_000);
    // Text first: the Send button enables only with input.
    await page.locator('[aria-label="Message Nexora"]').fill(prompt);
    await page.waitForFunction(
      () => {
        const b = document.querySelector('[aria-label="Send"]');
        return b && !b.disabled;
      },
      null,
      { timeout: 30_000 }
    );
    const before = await convText(page);
    await page.locator('[aria-label="Send"]').click();
    // Phase A: the send must land (the log grows with this exchange).
    await page
      .waitForFunction(
        (prevLen) => {
          const l = document.querySelector('[role="log"]');
          return l && l.innerText.length > prevLen;
        },
        before.length,
        { timeout: 60_000 }
      )
      .catch(() => {});
    // Phase B: wait for the reply to finish (settle heuristic).
    await waitForSettle(page, idleTimeout);
    await page.waitForTimeout(1500);
    const added = (await convText(page)).slice(before.length);
    if (added.trim().length > 0) return added;
  }
  return "";
}

/** Open the existing test project; waits on the actual state change. */
export async function openProject(page, projectRoot) {
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(1500);
  let body = await bodyText(page);
  if (/No project open/i.test(body)) {
    await page
      .locator('input[placeholder="Choose an existing Nexora project folder"]')
      .first()
      .fill(projectRoot);
    await page.getByRole("button", { name: /open project/i }).first().click();
    await page
      .waitForFunction(
        () => !/No project open/i.test(document.body.innerText),
        null,
        { timeout: 45_000 }
      )
      .catch(() => {});
    await page.waitForTimeout(1500);
    body = await bodyText(page);
  }
  return !/No project open/i.test(body);
}

/** Walk the project tree for PlayerController.cs and return its content. */
export function readPlayerController(projectRoot) {
  const hits = [];
  const walk = (dir, depth = 0) => {
    if (depth > 6) return;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const p = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(p, depth + 1);
      else if (/playercontroller\.cs/i.test(entry.name)) hits.push(p);
    }
  };
  if (fs.existsSync(projectRoot)) walk(projectRoot);
  const file = hits[0] || null;
  return { file, content: file ? fs.readFileSync(file, "utf8") : "" };
}

/** Latest code-agent run recorded in the project DB (audit truth). */
export async function readLatestCodeRun(projectRoot) {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(projectRoot, "nexora.db"), {
    readOnly: true,
  });
  try {
    return db
      .prepare(
        `SELECT run_id, status, model, steps_used, files_written, error_message
           FROM code_agent_runs ORDER BY started_at_ms DESC LIMIT 1`
      )
      .get();
  } finally {
    db.close();
  }
}

export const sleepFor = sleep;
