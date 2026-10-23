// Round-2 real feature tests: marker-based conversation diffs (chat history
// is persisted, so absolute text matches were wrong), Send-button idle waits,
// correct project-form usage (PARENT folder + name), and in-app REA probe.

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

async function sendAndWait(prompt, idleTimeout = 180_000) {
  await send().waitFor({ state: "visible" });
  await page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && !b.disabled;
  }, { timeout: 60_000 });
  const before = await convText();
  await composer().fill(prompt);
  await send().click();
  // busy starts (button disables), then work finishes (button re-enables)
  await page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && b.disabled;
  }, { timeout: 15_000 }).catch(() => {});
  await page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && !b.disabled;
  }, { timeout: idleTimeout }).catch(() => {});
  const after = await convText();
  return after.slice(before.length); // only what this prompt produced
}

// ---------- 1. Question must route to chat ----------
try {
  const added = await sendAndWait("image kaise generate karein?");
  await shot("r2-01-question");
  const routedToChat = /Understood — \*\*(Chat|Conversation)/i.test(added) || !/Understood —/.test(added);
  const mediaIntent = /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game|Code)/i.test(added);
  record("Q: 'image kaise generate karein?' routes to chat", routedToChat && !mediaIntent, JSON.stringify(added.slice(0, 160)));
} catch (err) {
  record("Q: 'image kaise generate karein?' routes to chat", false, String(err).slice(0, 160));
}

// ---------- 2. Roman-Urdu conversational want ----------
try {
  const added = await sendAndWait("mujhy aap ki help chahiye");
  await shot("r2-02-help-chahiye");
  const mediaIntent = /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game)/i.test(added);
  record("Q: 'mujhy help chahiye' stays conversation", !mediaIntent, JSON.stringify(added.slice(0, 160)));
} catch (err) {
  record("Q: 'mujhy help chahiye' stays conversation", false, String(err).slice(0, 160));
}

// ---------- 3. Greeting ----------
try {
  const added = await sendAndWait("hi", 60_000);
  await shot("r2-03-greeting");
  record("Greeting answered conversationally", added.trim().length > 0 && !/Understood —/.test(added), JSON.stringify(added.slice(0, 120)));
} catch (err) {
  record("Greeting answered conversationally", false, String(err).slice(0, 160));
}

// ---------- 4. Real work order routes to the pipeline ----------
try {
  const added = await sendAndWait("make a neon sports car concept art only", 120_000);
  await shot("r2-04-work-order");
  const routed = /Understood — \*\*(Image|Video|3D|Full pipeline|Asset pack|Full game)/i.test(added);
  record("Work order routes to a media pipeline", routed, JSON.stringify(added.slice(0, 160)));
} catch (err) {
  record("Work order routes to a media pipeline", false, String(err).slice(0, 160));
}

// ---------- 5. In-app REA status probe ----------
try {
  const status = await page.evaluate(() =>
    window.__TAURI_INTERNALS__.invoke("get_rea_status"),
  );
  await page.evaluate(() => (window.location.hash = "providers"));
  await page.waitForTimeout(1500);
  await shot("r2-05-providers-rea");
  record("In-app get_rea_status probe", true, JSON.stringify(status));
} catch (err) {
  record("In-app get_rea_status probe", false, String(err).slice(0, 200));
}

// ---------- 6. Project create (correct form: parent + name) ----------
const parent = "C:\\Users\\Mak Tech\\nexora-e2e";
const projectRoot = path.join(parent, "E2E Test Game");
try {
  fs.mkdirSync(parent, { recursive: true });
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(1000);
  await page.locator('input[placeholder="My Game"]').first().fill("E2E Test Game");
  await page.locator('input[placeholder="Choose where the project folder will be created"]').first().fill(parent);
  await shot("r2-06-project-form");
  await page.getByRole("button", { name: /create/i }).first().click();
  await page.waitForTimeout(5000);
  await shot("r2-07-project-created");
  const exists = fs.existsSync(projectRoot);
  const hasDb = fs.existsSync(path.join(projectRoot, ".nexora"));
  record("Project created at parent\\name", exists, `root=${projectRoot}`);
  record("Project has .nexora metadata", hasDb);
} catch (err) {
  record("Project created at parent\\name", false, String(err).slice(0, 160));
}

// ---------- 7. Code agent flow: code prompt -> file on disk ----------
try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(1000);
  const added = await sendAndWait("write a PlayerController.cs script that moves the player with WASD in Unity", 240_000);
  await shot("r2-08-code-agent");
  const routed = /Understood — \*\*/i.test(added);
  // real artifact check: did a PlayerController.cs land in the project?
  const found = [];
  const walk = (dir, depth = 0) => {
    if (depth > 4) return;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const p = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(p, depth + 1);
      else if (/playercontroller\.cs/i.test(entry.name)) found.push(p);
    }
  };
  if (fs.existsSync(projectRoot)) walk(projectRoot);
  record("Code request routed to code agent", routed, JSON.stringify(added.slice(0, 140)));
  record("PlayerController.cs written to the project", found.length > 0, found[0] || "no file found");
} catch (err) {
  record("Code request routed to code agent", false, String(err).slice(0, 160));
}

fs.writeFileSync(path.join(OUT_DIR, "results-round2.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== round 2: ${passed}/${results.length} checks passed ===`);
await browser.close();
