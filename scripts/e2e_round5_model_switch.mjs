// Round-5: code-agent model switch re-test.
// 1) AI Settings shows the new model for the active (custom) provider
// 2) "Test connection" on that provider answers OK (real endpoint + key)
// 3) PlayerController.cs milestone end-to-end: project open -> code run
// 4) Evidence on disk (file + content) and in the project DB (code_agent_runs)
//
// Run while the app is launched with
// WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222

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
  await composer().fill(prompt); // text first: Send enables only with input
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

// ---------- 1) AI Settings: model switch visible ----------
try {
  await page.evaluate(() => (window.location.hash = "llm-settings"));
  await page.waitForFunction(() => /ACTIVE PROVIDER/i.test(document.body.innerText), null, { timeout: 30_000 });
  await page.waitForTimeout(2500);
  const body = await page.locator("body").innerText();
  await shot("r5-01-ai-settings-model");
  const active = (body.match(/ACTIVE PROVIDER[\s\S]{0,120}/) || [""])[0].replace(/\s+/g, " ");
  record("AI Settings: ACTIVE PROVIDER block shows the new model", new RegExp(MODEL.replace(/[/\\]/g, "\\/")).test(active), active.slice(0, 140));
  const selectVal = await page.locator("#llm-model-custom").inputValue().catch(() => null);
  record("AI Settings: custom provider model select = " + MODEL, selectVal === MODEL, `select value: ${selectVal}`);
} catch (err) {
  record("AI Settings: model switch visible", false, String(err).slice(0, 160));
}

// ---------- 2) Test connection against the real endpoint ----------
try {
  const btn = page.locator('button:has-text("Test connection")').first();
  await btn.waitFor({ state: "visible", timeout: 30_000 });
  await btn.click();
  await page.waitForFunction(() => /(OK —|failed|error|quota)/i.test(document.body.innerText), null, { timeout: 120_000 });
  await page.waitForTimeout(1500);
  const body = await page.locator("body").innerText();
  await shot("r5-02-test-connection");
  const ping = (body.match(/OK —[^\n]*/) || body.match(/(failed|error)[^\n]*/i) || [""])[0];
  record("AI Settings: Test connection answers OK", /OK —/.test(ping), ping.slice(0, 160));
} catch (err) {
  record("AI Settings: Test connection answers OK", false, String(err).slice(0, 160));
}

// ---------- 3) milestone: project open ----------
try {
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(2000);
  let body = await page.locator("body").innerText();
  if (/No project open/i.test(body)) {
    await page.locator('input[placeholder="Choose an existing Nexora project folder"]').first().fill(PROJECT_ROOT);
    await page.getByRole("button", { name: /open project/i }).first().click();
    await page.waitForFunction(() => !/No project open/i.test(document.body.innerText), null, { timeout: 45_000 }).catch(() => {});
    await page.waitForTimeout(2000);
    body = await page.locator("body").innerText();
  }
  await shot("r5-03-project-open");
  record("Milestone: project open", !/No project open/i.test(body), body.slice(0, 120).replace(/\s+/g, " "));
} catch (err) {
  record("Milestone: project open", false, String(err).slice(0, 160));
}

// ---------- 4) milestone: code agent run ----------
let runText = "";
try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(1500);
  runText = await sendAndWait("write a PlayerController.cs script that moves the player with WASD in Unity", 420_000);
  await shot("r5-04-code-run");
  record("Milestone: code run finished without failure card", !/Code agent failed/i.test(runText), JSON.stringify(runText.slice(0, 200)));
} catch (err) {
  record("Milestone: code run finished without failure card", false, String(err).slice(0, 160));
}

// ---------- 5) evidence: file on disk ----------
const found = [];
const walk = (dir, depth = 0) => {
  if (depth > 6) return;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(p, depth + 1);
    else if (/playercontroller\.cs/i.test(entry.name)) found.push(p);
  }
};
try {
  if (fs.existsSync(PROJECT_ROOT)) walk(PROJECT_ROOT);
  const content = found[0] ? fs.readFileSync(found[0], "utf8") : "";
  record("Evidence: PlayerController.cs exists on disk", found.length > 0, found[0] || "(missing)");
  record("Evidence: file has real WASD code", /WASD|Input\.|GetKey|transform\.(Translate|position)/i.test(content), `${content.length} bytes`);
} catch (err) {
  record("Evidence: PlayerController.cs exists on disk", false, String(err).slice(0, 160));
}

// ---------- 6) evidence: run recorded in the project DB ----------
try {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(PROJECT_ROOT, "nexora.db"), { readOnly: true });
  const runs = db.prepare(
    "SELECT run_id, status, provider_id, model, steps_used, files_written, summary, error_message FROM code_agent_runs ORDER BY started_at_ms DESC LIMIT 3"
  ).all();
  db.close();
  const top = runs[0] ?? {};
  record("Evidence: code_agent_runs has a run with the new model", top.model === MODEL, JSON.stringify(runs.map((r) => ({ status: r.status, model: r.model, steps: r.steps_used, files: r.files_written }))));
  record("Evidence: run status is success", top.status === "succeeded" || top.status === "success" || top.status === "completed", `status: ${top.status}`);
} catch (err) {
  record("Evidence: code_agent_runs rows", false, String(err).slice(0, 200));
}

fs.writeFileSync(path.join(OUT_DIR, "results-round5.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== round 5 (model switch): ${passed}/${results.length} checks passed ===`);
await browser.close();
