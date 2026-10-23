// Round-4: fixed idle handling (type first, then Send enables), real artifact
// checks on disk, and the full milestone flow (open project -> code -> inspect).

import { chromium } from "playwright-core";
import fs from "node:fs";
import path from "node:path";

const OUT_DIR = "test-results/fresh-install";
const results = [];
const record = (name, ok, detail) => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

const browser = await chromium.connectOverCDP("http://127.0.0.1:9222");
const page = browser.contexts()[0].pages()[0];
page.setDefaultTimeout(20_000);
const shot = (name) => page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) });
const composer = () => page.locator('[aria-label="Message Nexora"]');
const convText = () => page.locator('[role="log"]').first().innerText();
const logIdle = (ms) =>
  page.waitForFunction(() => {
    const l = document.querySelector('[role="log"]');
    return l && l.getAttribute("aria-busy") !== "true";
  }, null, { timeout: ms });

async function sendAndWait(prompt, idleTimeout = 240_000) {
  await page.keyboard.press("Escape").catch(() => {});
  await logIdle(120_000);
  await composer().fill(prompt); // text first: Send enables only with input
  await page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && !b.disabled;
  }, null, { timeout: 30_000 });
  const before = await convText();
  await page.locator('[aria-label="Send"]').click();
  await logIdle(idleTimeout).catch(() => {});
  await page.waitForTimeout(500);
  return (await convText()).slice(before.length);
}

const mediaRe = /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game|Write)/i;

// ---------- chat brain (the fix under test) ----------
try {
  const added = await sendAndWait("image kaise generate karein?");
  await shot("r4-01-question");
  record("Q: 'image kaise generate karein?' -> chat, no pipeline", !mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Q: 'image kaise generate karein?' -> chat, no pipeline", false, String(err).slice(0, 160));
}

try {
  const added = await sendAndWait("mujhy aap ki help chahiye");
  await shot("r4-02-help-chahiye");
  record("Q: 'mujhy help chahiye' -> conversation", !mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Q: 'mujhy help chahiye' -> conversation", false, String(err).slice(0, 160));
}

try {
  const added = await sendAndWait("kya tum video bana sakte ho?");
  await shot("r4-03-video-question");
  record("Q: 'kya tum video bana sakte ho?' -> chat", !mediaRe.test(added), JSON.stringify(added.slice(0, 180)));
} catch (err) {
  record("Q: 'kya tum video bana sakte ho?' -> chat", false, String(err).slice(0, 160));
}

try {
  const added = await sendAndWait("make a neon sports car concept art only", 300_000);
  await shot("r4-04-work-order");
  record("Work order -> media pipeline (real image job)", mediaRe.test(added), JSON.stringify(added.slice(0, 220)));
} catch (err) {
  record("Work order -> media pipeline (real image job)", false, String(err).slice(0, 160));
}

// ---------- providers (fully loaded) ----------
try {
  await page.evaluate(() => (window.location.hash = "providers"));
  await page.waitForFunction(() => !/Loading studio status/.test(document.body.innerText), null, { timeout: 30_000 });
  await page.waitForTimeout(2000);
  const body = await page.locator("body").innerText();
  await shot("r4-05-providers-loaded");
  const rea = (body.match(/REA[\s\S]{0,160}/) || [""])[0].replace(/\s+/g, " ");
  record("Providers: REA badge Installed", /REA[\s\S]{0,160}Installed/.test(body), rea.slice(0, 150));
} catch (err) {
  record("Providers: REA badge Installed", false, String(err).slice(0, 160));
}

// ---------- milestone: open project -> code -> inspect file ----------
const projectRoot = "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";
try {
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(1500);
  let body = await page.locator("body").innerText();
  if (/No project open/.test(body)) {
    await page.locator('input[placeholder="Choose an existing Nexora project folder"]').first().fill(projectRoot);
    await page.getByRole("button", { name: /open project/i }).first().click();
    await page.waitForTimeout(5000);
    body = await page.locator("body").innerText();
  }
  await shot("r4-06-project-open");
  record("Milestone: project open", !/No project open/.test(body));
} catch (err) {
  record("Milestone: project open", false, String(err).slice(0, 160));
}

try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(1000);
  const added = await sendAndWait("write a PlayerController.cs script that moves the player with WASD in Unity", 300_000);
  await shot("r4-07-code-run");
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
  const content = found[0] ? fs.readFileSync(found[0], "utf8") : "";
  record("Milestone: code agent wrote PlayerController.cs", found.length > 0, found[0] || JSON.stringify(added.slice(0, 180)));
  record("Milestone: file has real WASD code", /WASD|Input\.|GetKey|transform\.(Translate|position)/i.test(content), `${content.length} bytes`);
} catch (err) {
  record("Milestone: code agent wrote PlayerController.cs", false, String(err).slice(0, 160));
}

fs.writeFileSync(path.join(OUT_DIR, "results-round4.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== round 4: ${passed}/${results.length} checks passed ===`);
await browser.close();
