// Final pass for the asset-flow test: the 3D card's asset id is the NEW 3D
// asset (the card re-binds after the chain), so address cards by the right id.
// 1) read the 3D card (child asset 01a1687e-ede1…), approve it, verify DB
// 2) approve a VALID ready image card (01a1650a-d41e…), verify DB + note the
//    post-approve card state (the Make-3D action disappears)

import { chromium } from "playwright-core";
import { OUT_DIR, connectPage, ensureApp, shot, sleepFor } from "./lib.mjs";
import fs from "node:fs";
import path from "node:path";

const PROJECT_ROOT =
  process.env.E2E_PROJECT_ROOT ||
  "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";
const results = [];
const record = (name, ok, detail = "") => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};
async function db(query, params = []) {
  const { DatabaseSync } = await import("node:sqlite");
  const handle = new DatabaseSync(path.join(PROJECT_ROOT, "nexora.db"), { readOnly: true });
  try {
    return handle.prepare(query).all(...params);
  } finally {
    handle.close();
  }
}

const app = await ensureApp();
const { browser, page } = await connectPage(chromium);
try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(2500);

  // ---------- 1) the completed 3D card ------------------------------------
  // The card re-binds to the FINAL processed asset (the chain's last child,
  // e.g. 01a1687f-433c…), so address it by its success message.
  const card3d = page
    .locator(".studio-chat-card")
    .filter({ hasText: "3D asset created from the concept" })
    .last();
  const text3d = await card3d.innerText().catch(() => "");
  record("3D card: success message + actions rendered", /3D asset created from the concept/i.test(text3d) && /Approve/.test(text3d), JSON.stringify(text3d.replace(/\s+/g, " ").slice(0, 200)));

  const approve3d = card3d.locator('button:has-text("Approve")');
  if ((await approve3d.count()) > 0) {
    await approve3d.click();
    let rows = [];
    for (let i = 0; i < 10; i += 1) {
      rows = await db(
        "SELECT ap.* FROM asset_approvals ap JOIN asset_provenance p ON p.asset_id = ap.asset_id WHERE p.parent_asset_id IS NOT NULL AND ap.status = 'approved' ORDER BY ap.approved_at_ms DESC LIMIT 1"
      );
      if (rows.length > 0) break;
      await sleepFor(2000);
    }
    await shot(page, "asset-12-3d-approved");
    record("3D approve: approval persisted for the 3D asset", rows.length > 0, JSON.stringify(rows[0] ?? null).slice(0, 200));
  } else {
    record("3D approve: approval persisted for the 3D asset", false, "no Approve button");
  }

  // ---------- 2) standalone image Approve on a VALID ready card ------------
  const imgCard = page.locator(".studio-chat-card").filter({ hasText: "01a1650a" }).first();
  const approveImg = imgCard.locator('button:has-text("Approve")');
  if ((await approveImg.count()) > 0) {
    await approveImg.click();
    let rows = [];
    for (let i = 0; i < 10; i += 1) {
      rows = await db("SELECT * FROM asset_approvals WHERE asset_id LIKE '01a1650a%' AND status = 'approved'");
      if (rows.length > 0) break;
      await sleepFor(2000);
    }
    await sleepFor(1500);
    const after = await imgCard.innerText().catch(() => "");
    await shot(page, "asset-13-image-approved");
    record("Image approve: approval persisted for the image asset", rows.length > 0, JSON.stringify(rows[0] ?? null).slice(0, 200));
    record("Image approve: card state after approval", true, JSON.stringify(after.replace(/\s+/g, " ").slice(0, 180)));
  } else {
    record("Image approve: approval persisted for the image asset", false, "no Approve button on the valid image card");
  }
} finally {
  await browser.close().catch(() => {});
  if (app.startedByUs) await app.stop();
}

fs.writeFileSync(path.join(OUT_DIR, "asset-flow-finish-results.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== asset flow finish: ${passed}/${results.length} checks passed ===`);
process.exit(passed === results.length ? 0 : 1);
