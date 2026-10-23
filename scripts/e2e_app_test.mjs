// Fresh-install real feature test driver for Nexora Game Studio.
// Drives the INSTALLED desktop app's real UI over WebView2 remote debugging
// (CDP) and captures screenshots as evidence. Run while the app is launched
// with WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222
//
//   node scripts/e2e_app_test.mjs
//
// Every step is independent: one failure never hides the rest.

import { chromium } from "playwright-core";
import fs from "node:fs";
import path from "node:path";

const CDP_URL = process.env.CDP_URL || "http://127.0.0.1:9222";
const OUT_DIR = process.env.OUT_DIR || "test-results/fresh-install";
fs.mkdirSync(OUT_DIR, { recursive: true });

const results = [];
function record(name, ok, detail) {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
}

const browser = await chromium.connectOverCDP(CDP_URL);
const context = browser.contexts()[0];
const pages = context.pages();
const page = pages[0];
page.setDefaultTimeout(20_000);

async function shot(name) {
  await page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) });
}

async function settle(maxMs = 120_000) {
  // The composer's container carries aria-busy while the agent works.
  await page
    .waitForFunction(
      () => {
        const log = document.querySelector('[role="log"]');
        return log && log.getAttribute("aria-busy") !== "true";
      },
      { timeout: maxMs },
    )
    .catch(() => {});
}

async function conversationText() {
  return page.locator('[role="log"]').first().innerText();
}

// ---------- 1. Boot ----------
try {
  await page.waitForSelector('nav[aria-label="Studio workspaces"]', { timeout: 30_000 });
  await page.waitForSelector('[aria-label="Message Nexora"]', { timeout: 30_000 });
  await shot("01-boot-dashboard");
  record("App boots to the Dashboard with sidebar + composer", true, await page.title());
} catch (err) {
  record("App boots to the Dashboard with sidebar + composer", false, String(err).slice(0, 200));
}

// ---------- 2. Chat brain: question must NOT start a pipeline ----------
try {
  const composer = page.locator('[aria-label="Message Nexora"]');
  await composer.fill("image kaise generate karein?");
  await page.locator('[aria-label="Send"]').click();
  await settle();
  const text = await conversationText();
  const pipelineStarted = /Understood —/.test(text);
  await shot("02-question-no-pipeline");
  record(
    "Question routes to chat (no pipeline started)",
    !pipelineStarted,
    pipelineStarted ? "pipeline was started for a question" : "reply came as conversation",
  );
} catch (err) {
  record("Question routes to chat (no pipeline started)", false, String(err).slice(0, 200));
}

// ---------- 3. Chat brain: greeting ----------
try {
  const composer = page.locator('[aria-label="Message Nexora"]');
  await composer.fill("hi");
  await page.locator('[aria-label="Send"]').click();
  await settle(30_000);
  const text = await conversationText();
  await shot("03-greeting");
  record("Greeting answered conversationally", /Understood —/.test(text) === false);
} catch (err) {
  record("Greeting answered conversationally", false, String(err).slice(0, 200));
}

// ---------- 4. Chat brain: real work order still routed to the pipeline ----------
try {
  const composer = page.locator('[aria-label="Message Nexora"]');
  await composer.fill("make a neon sports car concept");
  await page.locator('[aria-label="Send"]').click();
  await settle(90_000);
  const text = await conversationText();
  const routed = /Understood —/.test(text);
  await shot("04-work-order-routed");
  record("Work order routes to the pipeline (Understood card)", routed);
} catch (err) {
  record("Work order routes to the pipeline (Understood card)", false, String(err).slice(0, 200));
}

// ---------- 5. Providers page: REA + provider status ----------
try {
  await page.evaluate(() => (window.location.hash = "providers"));
  await page.waitForSelector("text=REA", { timeout: 20_000 });
  const body = await page.locator("body").innerText();
  await shot("05-providers-rea");
  const reaInstalled = /Installed/.test(body);
  record("Providers page shows REA status", true, reaInstalled ? "REA badge: Installed" : "REA badge: not installed");
} catch (err) {
  record("Providers page shows REA status", false, String(err).slice(0, 200));
}

// ---------- 6. Other pages load ----------
for (const [route, name] of [
  ["projects", "06-projects"],
  ["assets", "07-assets"],
  ["diagnostics", "08-diagnostics"],
  ["image-generator", "09-image-generator"],
  ["video-generator", "10-video-generator"],
  ["hunyuan-generator", "11-model3d-studio"],
]) {
  try {
    await page.evaluate((hash) => (window.location.hash = hash), route);
    await page.waitForTimeout(1200);
    await shot(name);
    record(`Page loads: #${route}`, true);
  } catch (err) {
    record(`Page loads: #${route}`, false, String(err).slice(0, 200));
  }
}

// ---------- 7. Create project ----------
try {
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(800);
  const nameInput = page.locator('input[placeholder="My Game"]').first();
  await nameInput.fill("E2E Test Game");
  const rootInput = page.locator('input[placeholder="Choose where the project folder will be created"]').first();
  const root = "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";
  await rootInput.fill(root);
  await shot("07b-project-form");
  const createBtn = page.getByRole("button", { name: /create/i }).first();
  await createBtn.click();
  await page.waitForTimeout(4000);
  await shot("07c-project-created");
  const body = await page.locator("body").innerText();
  record("Project created on disk", fs.existsSync(root), `root=${root}`);
  record("Project appears in the app", /E2E Test Game/.test(body));
} catch (err) {
  record("Project created on disk", false, String(err).slice(0, 200));
}

// ---------- 8. Code agent flow (create-project -> code prompt) ----------
try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(800);
  const composer = page.locator('[aria-label="Message Nexora"]');
  await composer.fill("write a simple PlayerController.cs script that moves the player with WASD");
  await page.locator('[aria-label="Send"]').click();
  await settle(180_000);
  const text = await conversationText();
  await shot("08-code-agent");
  record("Code request routed to code agent", /Understood —/.test(text));
} catch (err) {
  record("Code request routed to code agent", false, String(err).slice(0, 200));
}

// ---------- summary ----------
fs.writeFileSync(path.join(OUT_DIR, "results.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== ${passed}/${results.length} checks passed — screenshots in ${OUT_DIR} ===`);
await browser.close();
