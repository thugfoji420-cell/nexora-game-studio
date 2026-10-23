// Round-5 retry: milestone completion attempt with the switched model
// (nvidia/nemotron-3-ultra-550b-a55b), plus the connection ping targeted at
// the CUSTOM provider card (the earlier locator hit a disabled first card).

import { chromium } from "playwright-core";
import fs from "node:fs";
import path from "node:path";

const OUT_DIR = "test-results/model-switch";
const MODEL = "nvidia/nemotron-3-ultra-550b-a55b";
const PROJECT_ROOT = "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";
const results = [];
const record = (name, ok, detail) => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

const browser = await chromium.connectOverCDP(process.env.CDP_URL || "http://127.0.0.1:9222");
const page = browser.contexts()[0].pages()[0];
page.setDefaultTimeout(30_000);
const shot = (name) => page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) });
const composer = () => page.locator('[aria-label="Message Nexora"]');
const convText = () => page.locator('[role="log"]').first().innerText();
const logIdle = (ms) =>
  page.waitForFunction(() => {
    const l = document.querySelector('[role="log"]');
    return l && l.getAttribute("aria-busy") !== "true";
  }, null, { timeout: ms });

async function sendAndWait(prompt, idleTimeout = 420_000) {
  await page.keyboard.press("Escape").catch(() => {});
  await logIdle(120_000);
  await composer().fill(prompt);
  await page.waitForFunction(() => {
    const b = document.querySelector('[aria-label="Send"]');
    return b && !b.disabled;
  }, null, { timeout: 30_000 });
  const before = await convText();
  await page.locator('[aria-label="Send"]').click();
  await logIdle(idleTimeout).catch(() => {});
  await page.waitForTimeout(1000);
  return (await convText()).slice(before.length);
}

// ---------- ping on the CUSTOM provider card ----------
try {
  await page.evaluate(() => (window.location.hash = "llm-settings"));
  await page.waitForFunction(() => /ACTIVE PROVIDER/i.test(document.body.innerText), null, { timeout: 30_000 });
  await page.waitForTimeout(2500);
  const customCard = page.locator(".llm-provider-card", { has: page.locator("#llm-model-custom") }).first();
  const btn = customCard.locator('button:has-text("Test connection")');
  await btn.waitFor({ state: "visible", timeout: 30_000 });
  await btn.click();
  await page.waitForFunction(() => /(OK —|failed|error|quota)/i.test(document.body.innerText), null, { timeout: 120_000 });
  await page.waitForTimeout(1500);
  const body = await page.locator("body").innerText();
  await shot("r5-05-ping-custom-card");
  const ping = (body.match(/OK —[^\n]*/) || body.match(/(failed|error)[^\n]*/i) || [""])[0];
  record("AI Settings: custom card Test connection answers", /OK —/.test(ping), ping.slice(0, 160));
} catch (err) {
  record("AI Settings: custom card Test connection answers", false, String(err).slice(0, 160));
}

// ---------- milestone retry ----------
try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(1500);
  const added = await sendAndWait("write a PlayerController.cs script that moves the player with WASD in Unity", 420_000);
  await shot("r5-06-code-retry");
  record("Retry: no failure card in the reply", !/(Run failed|Code agent failed)/i.test(added), JSON.stringify(added.slice(0, 220)));
} catch (err) {
  record("Retry: no failure card in the reply", false, String(err).slice(0, 160));
}

// ---------- DB verdict ----------
try {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(PROJECT_ROOT, "nexora.db"), { readOnly: true });
  const run = db
    .prepare("SELECT run_id, status, model, steps_used, files_written, error_message FROM code_agent_runs ORDER BY started_at_ms DESC LIMIT 1")
    .get();
  const steps = db
    .prepare("SELECT step_index, intent, error_message FROM code_agent_steps WHERE run_id=? ORDER BY step_index")
    .all(run.run_id);
  db.close();
  record("Retry: run recorded with the new model", run.model === MODEL, JSON.stringify({ status: run.status, steps: run.steps_used, files: run.files_written }));
  record("Retry: run status is success", run.status === "succeeded" || run.status === "success" || run.status === "completed", `status: ${run.status}, error: ${run.error_message ?? "none"}, steps: ${steps.map((s) => s.intent).join(" -> ")}`);
} catch (err) {
  record("Retry: run recorded with the new model", false, String(err).slice(0, 200));
}

// ---------- file still on disk ----------
try {
  const p = path.join(PROJECT_ROOT, "assets", "Scripts", "PlayerController.cs");
  const content = fs.existsSync(p) ? fs.readFileSync(p, "utf8") : "";
  record("Evidence: PlayerController.cs on disk with WASD code", content.length > 500 && /WASD|Input\.|GetKey/i.test(content), `${content.length} bytes`);
} catch (err) {
  record("Evidence: PlayerController.cs on disk", false, String(err).slice(0, 160));
}

fs.writeFileSync(path.join(OUT_DIR, "results-round5-retry.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== round 5 retry: ${passed}/${results.length} checks passed ===`);
await browser.close();
