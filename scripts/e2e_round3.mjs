// Round-3 real feature tests. Fixes round-2's Playwright waitForFunction
// arity bug (fn, arg, options) and verifies artifacts on disk.

import { chromium } from "playwright-core";
import fs from "node:fs";
import path from "node:path";

const OUT_DIR = "test-results/fresh-install";
fs.mkdirSync(OUT_DIR, { recursive: true });
const results = [];
const record = (name, ok, detail) => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

const browser = await chromium.connectOverCDP(process.env.CDP_URL || "http://127.0.0.1:9222");
const page = browser.contexts()[0].pages()[0];
page.setDefaultTimeout(20_000);
const shot = (name) => page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) });

const send = () => page.locator('[aria-label="Send"]');
const composer = () => page.locator('[aria-label="Message Nexora"]');
const convText = () => page.locator('[role="log"]').first().innerText();
const enabled = (ms) =>
  page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && !b.disabled;
  }, null, { timeout: ms });
const disabled = (ms) =>
  page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && b.disabled;
  }, null, { timeout: ms });

async function sendAndWait(prompt, idleTimeout = 180_000) {
  await enabled(120_000);
  const before = await convText();
  await composer().fill(prompt);
  await send().click();
  await disabled(15_000).catch(() => {});
  await enabled(idleTimeout).catch(() => {});
  const after = await convText();
  return after.slice(before.length);
}

// wait for the app to be idle before starting (previous rounds queued work)
await enabled(300_000).catch(() => {});
await page.evaluate(() => (window.location.hash = "studio-chat")).catch(() => {});
await page.waitForTimeout(1000);

// ---------- chat brain ----------
const mediaRe = /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game|Write)/i;

try {
  const added = await sendAndWait("image kaise generate karein?");
  await shot("r3-01-question");
  record("Q: 'image kaise generate karein?' -> chat, no pipeline", !mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Q: 'image kaise generate karein?' -> chat, no pipeline", false, String(err).slice(0, 160));
}

try {
  const added = await sendAndWait("mujhy aap ki help chahiye");
  await shot("r3-02-help-chahiye");
  record("Q: 'mujhy help chahiye' -> conversation", !mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Q: 'mujhy help chahiye' -> conversation", false, String(err).slice(0, 160));
}

try {
  const added = await sendAndWait("kya tum video bana sakte ho?");
  await shot("r3-03-video-question");
  record("Q: 'kya tum video bana sakte ho?' -> chat", !mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Q: 'kya tum video bana sakte ho?' -> chat", false, String(err).slice(0, 160));
}

try {
  const added = await sendAndWait("make a neon sports car concept art only", 150_000);
  await shot("r3-04-work-order");
  record("Work order 'make a neon sports car' -> media pipeline", mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Work order 'make a neon sports car' -> media pipeline", false, String(err).slice(0, 160));
}

// ---------- Providers page (fully loaded) ----------
try {
  await page.evaluate(() => (window.location.hash = "providers"));
  await page.waitForFunction(() => !/Loading studio status/.test(document.body.innerText), null, { timeout: 30_000 });
  await page.waitForTimeout(1500);
  const body = await page.locator("body").innerText();
  await shot("r3-05-providers-loaded");
  record("Providers page: REA badge Installed", /Installed/.test(body), (body.match(/REA[\s\S]{0,120}/) || [""])[0].replace(/\n/g, " ").slice(0, 140));
} catch (err) {
  record("Providers page: REA badge Installed", false, String(err).slice(0, 160));
}

// ---------- project open + code agent ----------
const parent = "C:\\Users\\Mak Tech\\nexora-e2e";
const projectRoot = path.join(parent, "E2E Test Game");
try {
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(1500);
  const body = await page.locator("body").innerText();
  const open = /E2E Test Game/.test(body) && !/No project open/.test(body);
  if (!open) {
    // open the existing project through the Open Project form
    await page.locator('input[placeholder="Choose an existing Nexora project folder"]').first().fill(projectRoot);
    await page.getByRole("button", { name: /open project/i }).first().click();
    await page.waitForTimeout(4000);
  }
  await shot("r3-06-project-open");
  const body2 = await page.locator("body").innerText();
  record("Project open in the app", !/No project open/.test(body2));
  record("Project metadata on disk", fs.existsSync(path.join(projectRoot, "nexora.project.json")) && fs.existsSync(path.join(projectRoot, "nexora.db")));
} catch (err) {
  record("Project open in the app", false, String(err).slice(0, 160));
}

try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(1000);
  const added = await sendAndWait("write a PlayerController.cs script that moves the player with WASD in Unity", 300_000);
  await shot("r3-07-code-agent");
  const found = [];
  const walk = (dir, depth = 0) => {
    if (depth > 5) return;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const p = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(p, depth + 1);
      else if (/playercontroller\.cs/i.test(entry.name)) found.push(p);
    }
  };
  if (fs.existsSync(projectRoot)) walk(projectRoot);
  record("Code agent ran for PlayerController.cs", /Understood|Wrote|code/i.test(added), JSON.stringify(added.slice(0, 180)));
  record("PlayerController.cs written to the project", found.length > 0, found[0] || "no file yet");
} catch (err) {
  record("Code agent ran for PlayerController.cs", false, String(err).slice(0, 160));
}

fs.writeFileSync(path.join(OUT_DIR, "results-round3.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== round 3: ${passed}/${results.length} checks passed ===`);
await browser.close();
