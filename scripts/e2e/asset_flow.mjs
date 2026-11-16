// Full asset-flow test against the live app:
//   1) approve a generated image (standalone ✅ Approve on one ready card)
//   2) 🧊 Make a 3D asset from another ready image card (auto-approves, then
//      runs the Hunyuan3D + processing chain inline)
//   3) verify the 3D output (UI card, project DB provenance/processing rows,
//      managed .glb on disk) and approve the 3D asset
//
// Run with the app reachable on CDP (scripts/e2e/lib.mjs attaches or launches).

import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import {
  CDP_URL,
  OUT_DIR,
  connectPage,
  ensureApp,
  shot,
  sleepFor,
} from "./lib.mjs";

const PROJECT_ROOT =
  process.env.E2E_PROJECT_ROOT ||
  "C:\\Users\\Mak Tech\\nexora-e2e\\E2E Test Game";
const DB_PATH = path.join(PROJECT_ROOT, "nexora.db");

fs.mkdirSync(OUT_DIR, { recursive: true });
const results = [];
const record = (name, ok, detail = "") => {
  results.push({ name, ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? ` — ${detail}` : ""}`);
};

async function db(query, params = []) {
  const { DatabaseSync } = await import("node:sqlite");
  const handle = new DatabaseSync(DB_PATH, { readOnly: true });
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
  await shot(page, "asset-00-dashboard");

  // ---------- locate ready image cards ------------------------------------
  const cards = page.locator(".studio-chat-card").filter({
    has: page.locator('button:has-text("Make a 3D asset from this")'),
  });
  const cardCount = await cards.count();
  if (cardCount < 2) {
    record("locate two ready image cards", false, `found ${cardCount} — need one for Approve and one for Make-3D`);
    throw new Error("not enough ready image cards in the conversation");
  }
  // DOM order = conversation order: first card -> standalone Approve test,
  // last card -> the Make-3D chain (its own asset id proves provenance).
  const approveCard = cards.first();
  const make3dCard = cards.last();
  // Cards show a truncated id (13 chars + …) — resolve the full ids via the
  // project DB so every query below works with real keys.
  const assetIdOf = async (card) => {
    const shown = await card.locator("code").first().innerText();
    const prefix = shown.replace(/[…\.]/g, "").trim();
    const rows = await db("SELECT asset_id FROM assets WHERE asset_id LIKE ?", [`${prefix}%`]);
    return rows[0]?.asset_id ?? prefix;
  };
  const approveAsset = await assetIdOf(approveCard);
  const make3dAsset = await assetIdOf(make3dCard);
  record("locate two ready image cards", true, `approve=${approveAsset} make3d=${make3dAsset}`);

  // ---------- 1) standalone image approval --------------------------------
  try {
    await approveCard.locator('button:has-text("Approve")').click();
    // UI signal: the ready-state buttons leave the card — Approve goes and
    // "Make a 3D asset from this" returns as "Continue to 3D" on the approved
    // card, so the old label alone is the reliable post-approve marker.
    await page
      .waitForFunction(
        (id) => {
          const codes = [...document.querySelectorAll(".studio-chat-card code")];
          const card = codes.find((c) => c.innerText.startsWith(id.slice(0, 13)))?.closest(".studio-chat-card");
          return card && !/Make a 3D asset/.test(card.innerText);
        },
        approveAsset.slice(0, 13),
        { timeout: 60_000 }
      )
      .catch(() => {});
    await shot(page, "asset-01-approved");
    // Approval must be persisted server-side, not just in the UI.
    let persisted = false;
    let rows = [];
    for (let i = 0; i < 10 && !persisted; i += 1) {
      rows = await db("SELECT * FROM asset_approvals WHERE asset_id = ? AND status = 'approved'", [approveAsset]);
      persisted = rows.length > 0;
      if (!persisted) await sleepFor(2000);
    }
    record("Approve: image approval persisted in DB", persisted, `asset ${approveAsset} · ${JSON.stringify(rows[0] ?? null)}`);
  } catch (err) {
    record("Approve: image approval persisted in DB", false, String(err).slice(0, 180));
  }

  // ---------- 2) Make a 3D asset from the image ---------------------------
  try {
    await make3dCard.locator('button:has-text("Make a 3D asset from this")').click();
    const done = await page
      .waitForFunction(
        (id) => {
          const codes = [...document.querySelectorAll(".studio-chat-card code")];
          const card = codes.find((c) => c.innerText.startsWith(id.slice(0, 13)))?.closest(".studio-chat-card");
          return card
            ? /3D asset created from the concept|error|failed/i.test(card.innerText)
            : true;
        },
        make3dAsset.slice(0, 13),
        { timeout: 1_500_000 }
      )
      .then(() => true)
      .catch(() => false);
    await shot(page, "asset-02-make3d");
    const cardText = await page
      .locator(".studio-chat-card")
      .filter({ hasText: make3dAsset.slice(0, 13) })
      .first()
      .innerText()
      .catch(() => "");
    const ok = done && /3D asset created from the concept/i.test(cardText);
    record("Make 3D: chain completes with the success card", ok, JSON.stringify(cardText.replace(/\s+/g, " ").slice(0, 220)));
  } catch (err) {
    record("Make 3D: chain completes with the success card", false, String(err).slice(0, 180));
  }

  // ---------- 3) verify the 3D output ------------------------------------
  try {
    const jobs = await db(
      "SELECT * FROM model3d_processing_jobs WHERE source_asset_id = ? ORDER BY created_at_ms DESC",
      [make3dAsset]
    );
    const job = jobs[0] ?? null;
    record(
      "3D output: processing job recorded (clean/paint/optimize)",
      Boolean(job),
      job ? JSON.stringify({ stage: job.processing_stage, quality: job.quality, out: job.output_master_path, err: job.error_code }).slice(0, 220) : "no processing job for the source image"
    );
    if (job?.output_master_path) {
      const outSize = fs.existsSync(job.output_master_path) ? fs.statSync(job.output_master_path).size : 0;
      record("3D output: processed model file exists on disk", outSize > 1000, `${job.output_master_path} · ${outSize} bytes`);
    }
    const prov = await db(
      `SELECT p.asset_id, p.parent_asset_id, p.source_type, p.provider_id, p.model_identifier,
              a.media_kind, a.original_filename, a.managed_master_path, a.processing_status
         FROM asset_provenance p JOIN assets a ON a.asset_id = p.asset_id
        WHERE p.parent_asset_id = ?`,
      [make3dAsset]
    );
    const asset = prov[0] ?? null;
    record(
      "3D output: provenance links the new 3D asset to the source image",
      Boolean(asset),
      asset ? JSON.stringify({ asset: asset.asset_id, kind: asset.media_kind, provider: asset.provider_id, model: asset.model_identifier, file: asset.original_filename }) : "no child asset row"
    );
    if (asset) {
      const onDisk = asset.managed_master_path && fs.existsSync(asset.managed_master_path);
      const size = onDisk ? fs.statSync(asset.managed_master_path).size : 0;
      record("3D output: generated master file exists on disk", Boolean(onDisk) && size > 1000, `${asset.managed_master_path} · ${size} bytes`);
    }
  } catch (err) {
    record("3D output: DB verification", false, String(err).slice(0, 180));
  }

  // ---------- 4) approve the 3D asset ------------------------------------
  try {
    const make3dCardNow = page
      .locator(".studio-chat-card")
      .filter({ hasText: make3dAsset.slice(0, 13) })
      .first();
    const approve3d = make3dCardNow.locator('button:has-text("Approve")');
    if ((await approve3d.count()) > 0) {
      await approve3d.click();
      let persisted = false;
      let rows = [];
      for (let i = 0; i < 10 && !persisted; i += 1) {
        rows = await db(
          "SELECT ap.* FROM asset_approvals ap JOIN asset_provenance p ON p.asset_id = ap.asset_id WHERE p.parent_asset_id = ? AND ap.status = 'approved'",
          [make3dAsset]
        );
        persisted = rows.length > 0;
        if (!persisted) await sleepFor(2000);
      }
      await shot(page, "asset-03-3d-approved");
      record("3D approve: approval persisted for the new 3D asset", persisted, JSON.stringify(rows[0] ?? null).slice(0, 200));
    } else {
      record("3D approve: approval persisted for the new 3D asset", false, "no Approve button on the 3D card");
    }
  } catch (err) {
    record("3D approve: card shows the approved 3D actions", false, String(err).slice(0, 180));
  }
} finally {
  await browser.close().catch(() => {});
  if (app.startedByUs) await app.stop();
}

fs.writeFileSync(path.join(OUT_DIR, "asset-flow-results.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== asset flow: ${passed}/${results.length} checks passed ===`);
process.exit(passed === results.length ? 0 : 1);
