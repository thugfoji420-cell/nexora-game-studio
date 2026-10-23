// Completes the asset-flow test around a RUNNING Make-a-3D chain:
// polls the job queue (stable progress %, not UI text), waits for the
// Hunyuan3D generation + Blender processing to finish, then verifies the
// output (UI card, provenance, files) and approves the 3D asset.
// Also audits the ready image cards for stale (deleted-asset) fixtures.

import fs from "node:fs";
import path from "node:path";
import { chromium } from "playwright-core";
import {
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
const SOURCE_ASSET = "01a16862-3e14-7f21-bdf6-ec1fc7ba9054";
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

// ---------- 1) wait for the Hunyuan3D generation job ------------------------
const t0 = Date.now();
let generated = false;
while (Date.now() - t0 < 50 * 60_000) {
  const [job] = await db(
    "SELECT status, progress, error_code, started_at_ms, completed_at_ms FROM jobs WHERE job_type LIKE 'hunyuan%' ORDER BY created_at_ms DESC LIMIT 1"
  );
  if (!job) {
    console.log("waiting for a hunyuan job to appear…");
  } else if (job.status === "completed") {
    record("3D generation: hunyuan.generate job completed", true, `progress ${job.progress} · ${Math.round((job.completed_at_ms - job.started_at_ms) / 1000)}s`);
    generated = true;
    break;
  } else if (job.status === "failed" || job.error_code) {
    record("3D generation: hunyuan.generate job completed", false, `status ${job.status} · error ${job.error_code}`);
    break;
  } else {
    console.log(`hunyuan.generate … ${job.progress}%`);
  }
  await sleepFor(30_000);
}
if (!generated) record("3D generation: hunyuan.generate job completed", false, "timed out after 50 min");

// ---------- 2) wait for the Blender processing chain -----------------------
// Linkage: the chain creates a generated 3D asset (child of the image) and
// the processing job's source_asset_id is that generated asset, not the image.
let processed = false;
let childAssetId = null;
while (generated && Date.now() - t0 < 75 * 60_000) {
  const [child] = await db(
    "SELECT asset_id FROM asset_provenance WHERE parent_asset_id = ? ORDER BY generated_at_ms DESC LIMIT 1",
    [SOURCE_ASSET]
  );
  childAssetId = child?.asset_id ?? null;
  const jobs = await db(
    "SELECT * FROM model3d_processing_jobs WHERE source_asset_id = ? ORDER BY created_at_ms DESC",
    [childAssetId ?? SOURCE_ASSET]
  );
  const job = jobs[0];
  if (!job) {
    console.log("waiting for the processing job to appear…");
  } else if (job.error_code) {
    record("3D processing: clean/paint/optimize chain completed", false, `error ${job.error_code}: ${job.error_message ?? ""}`);
    processed = true;
    break;
  } else if (job.completed_at_ms && job.output_master_path) {
    record("3D processing: clean/paint/optimize chain completed", true, `stage ${job.processing_stage} · out ${job.output_master_path}`);
    processed = true;
    break;
  } else {
    console.log(`processing … stage ${job.processing_stage} progress ${job.progress}`);
  }
  await sleepFor(30_000);
}
if (generated && !processed) record("3D processing: clean/paint/optimize chain completed", false, "timed out after 75 min total");

// ---------- 3) UI card + disk + DB verification ----------------------------
const app = await ensureApp();
const { browser, page } = await connectPage(chromium);
try {
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForTimeout(2500);
  await shot(page, "asset-10-after-chain");

  const card = page.locator(".studio-chat-card").filter({ hasText: SOURCE_ASSET.slice(0, 13) }).first();
  const cardText = await card.innerText().catch(() => "");
  record("3D output: chat card reports the created 3D asset", /3D asset created from the concept/i.test(cardText), JSON.stringify(cardText.replace(/\s+/g, " ").slice(0, 220)));

  const prov = await db(
    `SELECT p.asset_id, p.source_type, p.provider_id, p.model_identifier,
            a.media_kind, a.original_filename, a.managed_master_path
       FROM asset_provenance p JOIN assets a ON a.asset_id = p.asset_id
      WHERE p.parent_asset_id = ?`,
    [SOURCE_ASSET]
  );
  const asset = prov[0] ?? null;
  record("3D output: provenance links the child 3D asset to the source image", Boolean(asset), asset ? JSON.stringify(asset).slice(0, 240) : "no child asset row");

  const jobRows = await db("SELECT * FROM model3d_processing_jobs WHERE source_asset_id = ? ORDER BY created_at_ms DESC", [childAssetId ?? SOURCE_ASSET]);
  const pjob = jobRows[0] ?? null;
  if (pjob?.output_master_path) {
    const size = fs.existsSync(pjob.output_master_path) ? fs.statSync(pjob.output_master_path).size : 0;
    record("3D output: processed model file on disk", size > 1000, `${pjob.output_master_path} · ${size} bytes`);
  }
  if (asset?.managed_master_path) {
    const size = fs.existsSync(asset.managed_master_path) ? fs.statSync(asset.managed_master_path).size : 0;
    record("3D output: generated master file on disk", size > 1000, `${asset.managed_master_path} · ${size} bytes`);
  }

  // ---------- 4) approve the 3D asset --------------------------------------
  const approve3d = card.locator('button:has-text("Approve")');
  if ((await approve3d.count()) > 0) {
    await approve3d.click();
    let rows = [];
    for (let i = 0; i < 10; i += 1) {
      rows = await db(
        "SELECT ap.* FROM asset_approvals ap JOIN asset_provenance p ON p.asset_id = ap.asset_id WHERE p.parent_asset_id = ? AND ap.status = 'approved'",
        [SOURCE_ASSET]
      );
      if (rows.length > 0) break;
      await sleepFor(2000);
    }
    await shot(page, "asset-11-3d-approved");
    record("3D approve: approval persisted for the new 3D asset", rows.length > 0, JSON.stringify(rows[0] ?? null).slice(0, 200));
  } else {
    record("3D approve: approval persisted for the new 3D asset", false, "no Approve button on the 3D card");
  }

  // ---------- 5) audit ready image cards (stale fixtures) ------------------
  const cards = page.locator(".studio-chat-card").filter({ has: page.locator('button:has-text("Make a 3D asset from this")') });
  const n = await cards.count();
  const stale = [];
  const valid = [];
  for (let i = 0; i < n; i += 1) {
    const shown = (await cards.nth(i).locator("code").first().innerText()).replace(/[…\.]/g, "").trim();
    const rows = await db("SELECT asset_id FROM assets WHERE asset_id LIKE ?", [`${shown}%`]);
    (rows.length ? valid : stale).push(shown);
  }
  record("ready image cards point at existing assets", stale.length === 0, `valid: ${valid.join(", ") || "none"} · stale: ${stale.join(", ") || "none"}`);
} finally {
  await browser.close().catch(() => {});
  if (app.startedByUs) await app.stop();
}

fs.writeFileSync(path.join(OUT_DIR, "asset-flow-verify-results.json"), JSON.stringify(results, null, 2));
const passed = results.filter((r) => r.ok).length;
console.log(`\n=== asset flow verify: ${passed}/${results.length} checks passed ===`);
process.exit(passed === results.length ? 0 : 1);
