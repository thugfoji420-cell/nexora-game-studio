// Repair-lock E2E stages (Stage 24, integrated in Stage 24.1).
//
// These are stages of the existing runner (scripts/e2e/run.mjs), not a separate
// suite: the runner launches the release binary from this tree with a private
// NEXORA_DATA_DIR and WebView2 profile, refuses a stale binary, serialises the
// stages, writes results.json + JUnit, and returns a nonzero exit code on any
// failed mandatory check. This module adds only the repair/open scenarios Stage
// 23 introduced; it drives the real UI (projects form, Open Project modal, repair
// panel) and the real IPC bridge against that same process.
//
//   npm run test:e2e -- --only "repair lock" --require-app
//
// Scenario G (release failure) runs through the real release boundary: the Rust
// release seam (project::arm_release_failure, Stage 24.8) is armed over IPC,
// which requires the same NEXORA_E2E_FIXTURES=1 gate the fixture seeder uses.
// The failure is injected at the truncate statement inside release_claimed —
// after the ownership proof, with the real error propagation, the real
// handle/record restoration and the real "lock still held" state afterwards.
// Nothing else in the app changes when the seam is not armed.
//
// Negative control (proves failures reach the exit code): with
// E2E_REPAIR_LOCK_SELFTEST=fail the first stage reports a forced failure. The
// hook can only turn a pass into a failure, never the other way round, and it
// touches no product code.

import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import os from "node:os";
import { spawn, spawnSync } from "node:child_process";
import { chromium } from "playwright-core";
import { OUT_DIR, appExePath, sleepFor } from "./lib.mjs";
import {
  commandLineOf,
  listenerPid,
  runPortGuaranteeChecks,
  waitForCdpPage,
  withVerifiedPort,
} from "./ports.mjs";

/** Stop only a PID this suite spawned. */
function stopPid(pid) {
  if (!pid) return;
  try {
    spawnSync("powershell", [
      "-NoProfile",
      "-Command",
      `Stop-Process -Id ${pid} -Force -ErrorAction SilentlyContinue`,
    ]);
  } catch {
    /* already gone */
  }
}

const sha256 = (value) => crypto.createHash("sha256").update(value).digest("hex");
const hashFile = (file) => (fs.existsSync(file) ? sha256(fs.readFileSync(file)) : null);
const normalize = (value) =>
  path.resolve(value).replace(/[\\/]+/g, "/").replace(/\/+$/, "").toLowerCase();

const lockPath = (root) => path.join(root, ".nexora.lock");
const manifestPath = (root) => path.join(root, "nexora.project.json");
const recoveryDir = (root) => path.join(root, ".nexora-recovery");

/** Lock evidence with the operator's identity redacted. The lock carries no
 *  token — pid, timestamps and a digest are what identify it. */
function lockEvidence(root) {
  const file = lockPath(root);
  if (!fs.existsSync(file)) return { present: false };
  const raw = fs.readFileSync(file, "utf8");
  if (!raw.trim()) return { present: true, released: true, bytes: 0 };
  try {
    const data = JSON.parse(raw);
    return {
      present: true,
      released: false,
      bytes: raw.length,
      pid: data.pid,
      host: "<os-user>",
      machine: data.machine ? "<machine>" : null,
      acquired_at_ms: data.acquired_at_ms,
      process_created: data.process_created,
      digest: sha256(raw).slice(0, 16),
    };
  } catch {
    return { present: true, released: false, bytes: raw.length, digest: sha256(raw).slice(0, 16), unparsable: true };
  }
}

const recoveryEvidence = (root) => {
  const dir = recoveryDir(root);
  if (!fs.existsSync(dir)) return { dir: false, files: [] };
  return { dir: true, files: fs.readdirSync(dir).sort() };
};

/** The real Tauri command, through the app's own IPC bridge. */
async function ipc(page, command, args) {
  return page
    .evaluate(
      async ([cmd, payload]) => {
        const invoke = window.__TAURI_INTERNALS__?.invoke;
        if (!invoke) return { ok: false, error: "no Tauri IPC bridge on this page" };
        try {
          return { ok: true, result: await invoke(cmd, payload) };
        } catch (error) {
          return { ok: false, error: String(error?.message ?? error) };
        }
      },
      [command, args ?? {}],
    )
    .catch((error) => ({ ok: false, error: String(error?.message ?? error) }));
}

const currentRoot = async (page) => {
  const state = await ipc(page, "get_current_project", {});
  return state.ok ? state.result?.root ?? null : null;
};

const closeProject = async (page) => {
  await ipc(page, "close_project", {});
};

/** Watch the app's own log from this point on (takeover/repair evidence). */
async function logWatch(page) {
  const state = await ipc(page, "get_log_location", {});
  const file = state.ok ? state.result : null;
  const start = file && fs.existsSync(file) ? fs.statSync(file).size : 0;
  return {
    file,
    since: () => (file && fs.existsSync(file) ? fs.readFileSync(file, "utf8").slice(start) : ""),
  };
}

/** Fixture project created by the app itself (real initialize_project), then
 *  closed so the scenario starts from a free lock. */
async function makeProject(page, fixtures, name) {
  // Self-contained: whatever an earlier stage left open is closed first, so
  // each scenario starts from a known state regardless of run order.
  await closeProject(page).catch(() => {});
  await sleepFor(200);
  const root = path.join(fixtures, name);
  fs.rmSync(root, { recursive: true, force: true });
  fs.mkdirSync(root, { recursive: true });
  const created = await ipc(page, "initialize_project", { root, engineScope: null });
  if (!created.ok) throw new Error(`initialize_project failed for ${name}: ${created.error}`);
  await closeProject(page);
  await sleepFor(300);
  return root;
}

/** Give the fixture a real asset row.
 *
 *  The repair recovers the project id from the assets table (that is what keeps
 *  existing assets linked); an empty project records no id there, so a restore
 *  legitimately mints a fresh one. Seeding a row — the same INSERT the Rust test
 *  uses — is what makes "the repair kept the project id" a real assertion.
 *  Write-side fixture setup only; every assertion goes through the app. */
async function seedAssetRow(root) {
  const projectId = JSON.parse(fs.readFileSync(manifestPath(root), "utf8")).projectId;
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(root, "nexora.db"));
  try {
    db.prepare(
      "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,image_width,image_height,image_format,imported_at_ms,status,source_type) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
    ).run(
      `e2e-asset-${Date.now()}`,
      projectId,
      "e2e-shot.png",
      "assets/masters/e2e-shot.png",
      4,
      "abcd",
      64,
      64,
      "PNG",
      2,
      "ready",
      "generated",
    );
  } finally {
    db.close();
  }
  return projectId;
}

/** Proves the app reached the projects page with its open form. */
async function projectsPage(page) {
  const splash = page.getByRole("button", { name: /Continue to studio/i });
  if (await splash.count().catch(() => 0)) {
    await splash.first().click({ timeout: 10_000 }).catch(() => {});
    await page
      .waitForFunction(() => !/SYSTEM INITIALIZATION/i.test(document.body.innerText), null, { timeout: 45_000 })
      .catch(() => {});
  }
  await page.evaluate(() => (window.location.hash = "projects"));
  const field = page
    .locator("form.project-action-card")
    .filter({ has: page.locator('input[placeholder="Choose an existing Nexora project folder"]') })
    .locator('input[placeholder="Choose an existing Nexora project folder"]')
    .first();
  await field.waitFor({ state: "visible", timeout: 45_000 });
}

/** Open a root through the projects form (an ordinary open). */
async function openViaForm(page, root, { expectPanelSeconds = 45 } = {}) {
  await projectsPage(page);
  const form = page
    .locator("form.project-action-card")
    .filter({ has: page.locator('input[placeholder="Choose an existing Nexora project folder"]') })
    .first();
  const field = form.locator('input[placeholder="Choose an existing Nexora project folder"]');
  await field.fill(path.resolve(root));
  await form.getByRole("button", { name: /open project/i }).click({ timeout: 15_000 });

  const deadline = Date.now() + expectPanelSeconds * 1000;
  while (Date.now() < deadline) {
    const current = await currentRoot(page);
    if (current && normalize(current) === normalize(root)) return { status: "opened" };
    if (await page.locator(".project-recovery").count()) return { status: "recovery" };
    const banner = await page.locator(".error-banner").allInnerTexts().catch(() => []);
    if (banner.length) return { status: "error", error: banner.join(" | ") };
    await sleepFor(400);
  }
  return { status: "timeout" };
}

/** A real reload, so React's project state and the picker's recent list come
 *  from the app again instead of from the page's memory. */
async function reloadShell(page) {
  await page.reload();
  await page.waitForFunction(() => Boolean(window.__TAURI_INTERNALS__), null, { timeout: 60_000 });
  const splash = page.getByRole("button", { name: /Continue to studio/i });
  if (await splash.count().catch(() => 0)) {
    await splash.first().click({ timeout: 15_000 }).catch(() => {});
    await page
      .waitForFunction(() => !/SYSTEM INITIALIZATION/i.test(document.body.innerText), null, { timeout: 45_000 })
      .catch(() => {});
  }
}

/** Open a root through the Open Project modal (the ProjectPicker that owns the
 *  repair panel) by picking its recent-list row. The modal is the only UI path
 *  that diagnoses a failed open and offers repairs; the projects-page form
 *  reports the raw error instead. */
async function openViaPicker(page, root) {
  // The header's Open Project action is rendered on the studio chat workspace
  // and only while nothing is open, so both are established deliberately.
  await closeProject(page);
  await sleepFor(300);
  await reloadShell(page);
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page
    .waitForFunction(() => /NEXORA/i.test(document.body.innerText), null, { timeout: 45_000 })
    .catch(() => {});
  const headerOpen = page.getByRole("button", { name: "Open Project", exact: true }).first();
  await headerOpen.waitFor({ state: "visible", timeout: 45_000 });
  await headerOpen.click({ timeout: 15_000 });
  await page.locator(".project-picker").first().waitFor({ state: "visible", timeout: 30_000 });

  const rows = page.locator(".project-picker__item");
  const count = await rows.count();
  let row = null;
  const seen = [];
  for (let i = 0; i < count; i += 1) {
    const code = (await rows.nth(i).locator("code").innerText().catch(() => "")).trim();
    seen.push(code);
    if (code && normalize(code) === normalize(root)) {
      row = rows.nth(i);
      break;
    }
  }
  if (!row) return { status: "not-listed", seen };

  await row.locator("button").first().click({ timeout: 15_000 });
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (await page.locator(".project-recovery").count()) return { status: "recovery" };
    const current = await currentRoot(page);
    if (current && normalize(current) === normalize(root)) return { status: "opened" };
    await sleepFor(400);
  }
  return { status: "timeout" };
}

/** Register a project in the picker's recent list (the open must SUCCEED once,
 *  so it has to be healthy at this point) and leave it closed again. */
async function registerRecent(page, root) {
  const opened = await openViaForm(page, root);
  await closeProject(page);
  await sleepFor(400);
  return opened.status;
}

const panelOption = (page, index = 0) => page.locator(".project-recovery .project-recovery__option").nth(index);

async function readPanel(page) {
  const panel = page.locator(".project-recovery");
  const count = await panel.locator(".project-recovery__option").count();
  const options = [];
  for (let i = 0; i < count; i += 1) {
    const option = panelOption(page, i);
    options.push({
      label: (await option.locator("strong").innerText()).trim(),
      detail: (await option.locator("span").innerText()).trim(),
      danger: (await option.getAttribute("class")).includes("--danger"),
      button: (await option.locator("button").innerText()).trim(),
      confirmationShown: /[0-9a-f]{32}/.test(await option.innerText()),
    });
  }
  return {
    summary: (await panel.locator("p.muted").innerText().catch(() => "")).trim(),
    options,
  };
}

const clickPanelOption = (page, index = 0) =>
  panelOption(page, index).locator("button").click({ timeout: 20_000 });

/** Close the Open Project modal if it is open. Never throws: it runs in a
 *  `finally`, where a failed repair must not leave the panel covering the
 *  projects page for the stages that follow. */
async function closeRepairPanel(page) {
  const cancel = page.locator(".project-recovery").getByRole("button", { name: /^Cancel$/ });
  if (await cancel.count().catch(() => 0)) {
    await cancel.first().click({ timeout: 5_000 }).catch(() => {});
  }
  const overlay = page.locator(".modal-overlay");
  if (await overlay.count().catch(() => 0)) {
    await overlay.first().click({ position: { x: 4, y: 4 }, timeout: 5_000 }).catch(() => {});
  }
  await page.locator(".modal-overlay").waitFor({ state: "detached", timeout: 10_000 }).catch(() => {});
}

const confirmationFrom = (message) => (String(message).match(/\b([0-9a-f]{32})\b/) ?? [])[1] ?? null;

/** A lock that classifies as LIVE for this app: a real running PID, this
 *  operator's user name and this machine's host name. */
function writeLiveForeignLock(root, { acquiredAtMs = Date.now() } = {}) {
  const holder = spawn(process.execPath, ["-e", "setTimeout(() => {}, 900000)"], {
    stdio: "ignore",
    detached: true,
  });
  holder.unref();
  const data = {
    pid: holder.pid,
    acquired_at_ms: acquiredAtMs,
    host: process.env.USERNAME || process.env.USER || "operator",
    machine: os.hostname(),
    process_created: null,
  };
  fs.writeFileSync(lockPath(root), JSON.stringify(data));
  return { data, holderPid: holder.pid };
}

async function waitForOpen(page, root, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const current = await currentRoot(page);
    if (current && normalize(current) === normalize(root)) return true;
    await sleepFor(400);
  }
  return false;
}

const repairLockStages = ({ outDir = OUT_DIR, context = {} } = {}) => {
  const work = path.join(outDir, "repair-lock");
  const fixtures = path.join(work, "fixtures");
  const fixtureSpace = () => {
    fs.mkdirSync(fixtures, { recursive: true });
    return fixtures;
  };

  /** One extra real app instance with its own profile, data root and dynamic
   *  port — used by Scenario G to show the release-failure ledger is per
   *  process (a sibling instance cannot see this run's arming). */
  async function launchInstance(tag) {
    const profile = path.join(work, `${tag}-profile-${process.pid}-${Date.now()}`);
    const dataDir = path.join(profile, "data");
    const webview2Dir = path.join(profile, "webview2");
    fs.mkdirSync(dataDir, { recursive: true });
    fs.mkdirSync(webview2Dir, { recursive: true });
    const exe = appExePath();
    const allocation = await withVerifiedPort({
      attempts: 3,
      launch: async (port) => {
        const child = spawn(exe, [], {
          detached: true,
          stdio: "ignore",
          env: {
            ...process.env,
            NEXORA_DATA_DIR: dataDir,
            NEXORA_E2E_FIXTURES: "1",
            WEBVIEW2_USER_DATA_FOLDER: webview2Dir,
            WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
          },
        });
        child.unref();
        return { child, stop: async () => stopPid(child.pid) };
      },
      verify: async (port) => {
        const seen = await waitForCdpPage(port, {
          ownerCheck: () => {
            const pid = listenerPid(port);
            const command = pid ? commandLineOf(pid) : null;
            return command ? command.toLowerCase().includes(webview2Dir.toLowerCase()) : null;
          },
          timeoutMs: 45_000,
        });
        return seen.up && seen.owner !== "foreign";
      },
    });
    const browser = await chromium.connectOverCDP(`http://127.0.0.1:${allocation.port}`);
    let instancePage = null;
    for (let i = 0; i < 120 && !instancePage; i += 1) {
      for (const browserContext of browser.contexts()) {
        for (const candidate of browserContext.pages()) {
          if (/tauri[.:]\/?\/?localhost|tauri:\/\//.test(candidate.url())) {
            instancePage = candidate;
            break;
          }
        }
        if (instancePage) break;
      }
      if (!instancePage) await sleepFor(500);
    }
    if (instancePage) {
      await instancePage
        .waitForFunction(() => Boolean(window.__TAURI_INTERNALS__), null, { timeout: 60_000 })
        .catch(() => {});
    }
    return {
      page: instancePage,
      port: allocation.port,
      pid: allocation.handle.child.pid,
      stop: async () => {
        await browser.close().catch(() => {});
        await allocation.handle?.stop?.().catch?.(() => {});
        stopPid(allocation.handle.child.pid);
      },
    };
  }

  return [
    {
      name: "repair lock: A ordinary open and release",
      run: async (page) => {
        if (process.env.E2E_REPAIR_LOCK_SELFTEST === "fail") {
          return {
            ok: false,
            detail: "self-test: forced failure (E2E_REPAIR_LOCK_SELFTEST=fail)",
            evidence: { selfTest: true },
          };
        }
        const root = await makeProject(page, fixtureSpace(), "A-Ordinary");
        const manifestBefore = hashFile(manifestPath(root));
        const watch = await logWatch(page);
        const opened = await openViaForm(page, root);
        const lock = lockEvidence(root);
        const current = await currentRoot(page);
        const log = watch.since();
        const openedOk =
          opened.status === "opened" &&
          normalize(current ?? "") === normalize(root) &&
          lock.present &&
          !lock.released &&
          !/project_force_unlock|project_repair_lock/.test(log);
        await closeProject(page);
        await sleepFor(400);
        const released = lockEvidence(root);
        const releaseOk = released.present && released.released === true;
        return {
          ok: openedOk && releaseOk,
          detail: openedOk
            ? `opened through the projects form (lock pid ${lock.pid}); after close_project the lock is a released zero-byte file`
            : `open/release did not behave: ${opened.status} ${opened.error ?? ""} ${JSON.stringify({ lock, released })}`,
          evidence: {
            ui: "projects form → Open project",
            currentRoot: current,
            lockWhileOpen: lock,
            lockAfterClose: released,
            recovery: recoveryEvidence(root),
            manifestBefore,
            manifestAfter: hashFile(manifestPath(root)),
            appLogHasTakeover: /project_force_unlock/.test(log),
            appLogHasRepairGuard: /project_repair_lock/.test(log),
          },
        };
      },
    },
    {
      name: "repair lock: B data-preserving repair without a lock",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "B-RepairNoLock");
        const projectId = await seedAssetRow(root);
        const registered = await registerRecent(page, root);
        fs.writeFileSync(manifestPath(root), "{ this is not a manifest");
        const broken = hashFile(manifestPath(root));
        const watch = await logWatch(page);
        const open = await openViaPicker(page, root);
        const panel = open.status === "recovery" ? await readPanel(page) : null;
        if (panel) {
          await clickPanelOption(page, 0);
          await waitForOpen(page, root);
        }
        let repaired = null;
        try {
          repaired = JSON.parse(fs.readFileSync(manifestPath(root), "utf8"));
        } catch {
          repaired = null;
        }
        const banner = (await page.locator(".error-banner").allInnerTexts().catch(() => [])).join(" | ");
        const log = watch.since();
        const ok =
          open.status === "recovery" &&
          Boolean(panel) &&
          panel.options.length === 1 &&
          panel.options[0].danger === false &&
          !/taken over first/i.test(panel.options[0].detail) &&
          normalize((await currentRoot(page)) ?? "") === normalize(root) &&
          repaired?.projectId === projectId &&
          recoveryEvidence(root).files.length === 0 &&
          !/project_force_unlock/.test(log);
        await closeProject(page);
        await sleepFor(300);
        return {
          ok,
          detail: panel
            ? `panel: "${panel.options[0].label}" danger=${panel.options[0].danger}; kept project id ${String(repaired?.projectId ?? "none").slice(0, 8)}…; no takeover record${banner ? ` · banner: ${banner}` : ""}`
            : `no recovery panel: ${open.status} ${open.error ?? ""}`,
          evidence: {
            ui: "Open Project modal → repair panel → Fix & Open",
            registeredOpen: registered,
            panel,
            brokenManifest: broken,
            manifestAfterRepair: hashFile(manifestPath(root)),
            repairedProjectId: repaired?.projectId ?? null,
            banner,
            recovery: recoveryEvidence(root),
            lock: lockEvidence(root),
            appLogHasTakeover: /project_force_unlock/.test(log),
          },
        };
      },
    },
    {
      name: "repair lock: C repair refused while a live lock is held",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "C-RepairBlocked");
        fs.writeFileSync(manifestPath(root), "{ damaged before the repair");
        const broken = hashFile(manifestPath(root));
        const holder = writeLiveForeignLock(root);
        const lockBefore = lockEvidence(root);
        const diagnosis = await ipc(page, "project_open_diagnose", { root });
        const refused = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest"],
          forceUnlockConfirmation: null,
        });
        const confirmation = confirmationFrom(refused.error);
        const ok =
          !refused.ok &&
          /confirmation|locked|lock/i.test(refused.error ?? "") &&
          hashFile(manifestPath(root)) === broken &&
          lockEvidence(root).digest === lockBefore.digest &&
          recoveryEvidence(root).files.length === 0;
        return {
          ok,
          detail: refused.ok
            ? "the repair was applied although another session held the lock"
            : `refused before any repair; manifest and lock byte-identical. ${String(refused.error).slice(0, 160)}`,
          evidence: {
            ipc: "open_project(recoveries=[restore_manifest], no confirmation)",
            diagnosis: diagnosis.result?.lock ?? null,
            refusal: refused.error,
            confirmationOffered: confirmation,
            manifestBefore: broken,
            manifestAfter: hashFile(manifestPath(root)),
            lockBefore,
            lockAfter: lockEvidence(root),
            recovery: recoveryEvidence(root),
            holderPid: holder.holderPid,
          },
        };
      },
    },
    {
      name: "repair lock: E invalid, stale, cross-project and replayed confirmations",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "E-Blocked");
        fs.writeFileSync(manifestPath(root), "{ damaged before the takeover");
        const broken = hashFile(manifestPath(root));
        const first = writeLiveForeignLock(root);
        const lockBefore = lockEvidence(root);
        const checks = [];
        const check = (name, ok, detail, evidence = {}) => checks.push({ name, ok, detail, evidence });

        const missing = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest"],
          forceUnlockConfirmation: null,
        });
        // A live owner's refusal carries no digest at all: a running session is
        // never displaced, so there is nothing an operator could confirm.
        const firstConfirmation = confirmationFrom(missing.error);
        check(
          "missing confirmation refused, and a live owner offers no digest",
          !missing.ok && firstConfirmation === null && hashFile(manifestPath(root)) === broken,
          String(missing.error).slice(0, 140),
          { confirmationOffered: firstConfirmation },
        );

        const wrong = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: "0".repeat(32),
        });
        check(
          "wrong confirmation refused",
          !wrong.ok && hashFile(manifestPath(root)) === broken && lockEvidence(root).digest === lockBefore.digest,
          String(wrong.error).slice(0, 140),
        );

        // The rule this stage exists to protect: force plus a digest cannot
        // displace an owner that is still running.
        const liveForced = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: "f".repeat(32),
        });
        check(
          "a live lock is refused even with force and a digest",
          !liveForced.ok &&
            /live owner cannot be taken over/i.test(String(liveForced.error)) &&
            hashFile(manifestPath(root)) === broken &&
            lockEvidence(root).digest === lockBefore.digest &&
            recoveryEvidence(root).files.length === 0,
          String(liveForced.error).slice(0, 140),
        );

        // Changed lock: a digest printed for one lock record must not fit a
        // different record of the same project.
        const corruptBytes = "{ not a lock record";
        const rewrittenBytes = "{ not a lock record, rewritten";
        fs.writeFileSync(lockPath(root), corruptBytes);
        const firstCorrupt = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest"],
          forceUnlockConfirmation: null,
        });
        const corruptDigest = confirmationFrom(firstCorrupt.error);
        fs.writeFileSync(lockPath(root), rewrittenBytes);
        const changed = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: corruptDigest,
        });
        check(
          "confirmation printed for a changed lock is refused",
          !changed.ok &&
            corruptDigest !== null &&
            hashFile(manifestPath(root)) === broken &&
            recoveryEvidence(root).files.length === 0,
          String(changed.error).slice(0, 140),
          { printedDigest: corruptDigest },
        );

        // Cross-project: both locks are corrupt, so the only difference between
        // them is the digest. A refusal here is the binding, not the lock state.
        const other = await makeProject(page, fixtureSpace(), "E-OtherProject");
        fs.writeFileSync(manifestPath(other), "{ damaged elsewhere");
        fs.writeFileSync(lockPath(other), "{ not a lock record elsewhere");
        const otherRefusal = await ipc(page, "open_project", {
          root: other,
          engineScope: null,
          recoveries: ["restore_manifest"],
          forceUnlockConfirmation: null,
        });
        const otherConfirmation = confirmationFrom(otherRefusal.error);
        const cross = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: otherConfirmation,
        });
        // The refusal must be the digest mismatch, not a live owner or any other
        // blocking reason: the message names the value this lock expects, that
        // value is not the one sent, and it is this lock's own digest.
        const crossExpected = confirmationFrom(cross.error);
        // The same bytes were refused twice (once for the earlier digest, once
        // for the other project's): both refusals must name this lock's digest,
        // and that value must not be the one that was sent.
        const lockOwnDigest = confirmationFrom(changed.error);
        check(
          "confirmation for another project's lock refused",
          !cross.ok &&
            otherConfirmation !== null &&
            otherConfirmation !== corruptDigest &&
            /was not confirmed for this lock/i.test(String(cross.error)) &&
            !/live owner cannot be taken over/i.test(String(cross.error)) &&
            crossExpected !== null &&
            crossExpected === lockOwnDigest &&
            crossExpected !== otherConfirmation &&
            hashFile(manifestPath(root)) === broken,
          String(cross.error).slice(0, 140),
          {
            otherProjectConfirmation: otherConfirmation,
            expectedForThisLock: crossExpected,
            previousRefusalNamed: lockOwnDigest,
          },
        );

        // The fixture is needed by the replay case below: take it over for real.
        // A live owner is never displaced (checked above), so the takeover is
        // proven on a CORRUPT record, the only state whose confirmation
        // authorises anything.
        const currentRefusal = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest"],
          forceUnlockConfirmation: null,
        });
        const currentConfirmation = confirmationFrom(currentRefusal.error);
        check(
          "a corrupt lock is refused with the digest that authorises a takeover",
          !currentRefusal.ok && currentConfirmation !== null && hashFile(manifestPath(root)) === broken,
          String(currentRefusal.error).slice(0, 140),
          { confirmation: currentConfirmation },
        );
        const takeover = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: currentConfirmation,
        });
        check("valid confirmation accepted", takeover.ok, takeover.ok ? "open succeeded" : String(takeover.error).slice(0, 140));

        // A takeover must record what it displaced, before it moves the lock.
        // The pair is matched by event id, and the digests are compared against
        // the bytes this stage wrote — so the check cannot pass on unrelated
        // files or on a record of some other lock.
        const displacedSha = sha256(rewrittenBytes);
        const recovery = recoveryEvidence(root);
        const readRecord = (name) => {
          try {
            return JSON.parse(fs.readFileSync(path.join(recoveryDir(root), name), "utf8"));
          } catch {
            return null;
          }
        };
        const records = recovery.files.filter((name) => name.endsWith(".json")).map(readRecord).filter(Boolean);
        const intents = records.filter((record) => record.phase === "intent");
        const results = records.filter((record) => record.phase === "result");
        const recordedEvent = results.find((result) =>
          intents.some((intent) => intent.event_id === result.event_id && intent.lock_path === result.lock_path),
        );
        const thisIntent = intents.find((intent) => intent.event_id === recordedEvent?.event_id);
        const backups = fs
          .readdirSync(root)
          .filter((name) => /^nexora\.project\.json\.broken-\d+$/.test(name));
        const displacedManifest =
          backups.length === 1 ? fs.readFileSync(path.join(root, backups[0]), "utf8") : null;
        check(
          "the takeover recorded what it displaced",
          takeover.ok &&
            Boolean(recordedEvent) &&
            Boolean(thisIntent) &&
            recordedEvent.lock_state === "corrupt" &&
            thisIntent.lock_state === "corrupt" &&
            recordedEvent.authorization?.method === "user-approved-force-unlock" &&
            recordedEvent.lock_identity?.sha256 === displacedSha &&
            recordedEvent.lock_identity?.confirmation === currentConfirmation &&
            recordedEvent.result?.displaced_lock_sha256 === displacedSha &&
            recordedEvent.previous_owner?.lock_file_sha256 === displacedSha &&
            String(recordedEvent.target_project_dir).toLowerCase() === root.toLowerCase() &&
            displacedManifest === "{ damaged before the takeover",
          `${recovery.files.length} recovery file(s); event ${recordedEvent?.event_id ?? "none"}; ` +
            `displaced sha ${recordedEvent?.result?.displaced_lock_sha256?.slice(0, 16) ?? "none"}; ` +
            `manifest backup ${backups.join(", ") || "none"}`,
          { records: recovery.files, displacedSha, backups },
        );
        const recoveryAfter = recovery.files.length;
        await closeProject(page);
        await sleepFor(400);

        // Replayed with no lock present: inert, no takeover.
        const watch = await logWatch(page);
        const replayNoLock = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: currentConfirmation,
        });
        const replayTakeovers = watch
          .since()
          .split(/\r?\n/)
          .filter((line) => /project_force_unlock/.test(line)).length;
        check(
          "replayed confirmation with no lock present is inert",
          replayTakeovers === 0 && recoveryEvidence(root).files.length === recoveryAfter,
          `${replayNoLock.ok ? "open succeeded" : "open refused"}; ${replayTakeovers} takeover line(s)`,
        );
        await closeProject(page);
        await sleepFor(400);

        // Replayed against a NEW lock: describes nothing, must be refused.
        const replayLock = writeLiveForeignLock(root, { acquiredAtMs: Date.now() - 1000 });
        const replay = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest", "force_unlock"],
          forceUnlockConfirmation: currentConfirmation,
        });
        check(
          "replayed confirmation against a new lock refused",
          !replay.ok && recoveryEvidence(root).files.length === recoveryAfter,
          String(replay.error).slice(0, 140),
          { holderPid: replayLock.holderPid },
        );

        const failed = checks.filter((entry) => !entry.ok);
        return {
          ok: failed.length === 0,
          detail: `${checks.length - failed.length}/${checks.length} confirmation checks${
            failed.length ? ` · ✗ ${failed.map((entry) => entry.name).join(", ")}` : ""
          }`,
          evidence: { ipc: "open_project through the app's IPC bridge", checks },
        };
      },
    },
    {
      name: "repair lock: D confirmed force-unlock repair and recovery log",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "D-ConfirmedTakeover");
        const projectId = await seedAssetRow(root);
        const registered = await registerRecent(page, root);
        fs.writeFileSync(manifestPath(root), "{ damaged, repair needed");
        const brokenManifest = hashFile(manifestPath(root));
        const holder = writeLiveForeignLock(root);
        const lockBefore = lockEvidence(root);
        const watch = await logWatch(page);
        let livePanel = null;
        let panel = null;
        let corruptDigest = null;
        let liveRefused = false;
        let offered = false;
        let reopened = false;
        let lockAfter = null;
        let recovery = null;
        let repaired = null;
        let takeoverLines = [];
        let eventId = null;
        let recordCorrelated = false;
        let recordedEvent = null;
        let thisIntent = null;
        let displacedSha = null;
        let backups = [];
        let plainReopen = null;
        let plainOk = false;
        let recoveryCount = 0;
        try {
          // 1. A live owner is never displaced. The panel must offer no
          //    takeover, and force plus a digest must be refused with the lock
          //    and the damaged manifest untouched.
          const liveOpen = await openViaPicker(page, root);
          livePanel = liveOpen.status === "recovery" ? await readPanel(page) : null;
          const liveForced = await ipc(page, "open_project", {
            root,
            engineScope: null,
            recoveries: ["restore_manifest", "force_unlock"],
            forceUnlockConfirmation: "f".repeat(32),
          });
          // The app auto-opens its own scratch project on a reload, so the
          // meaningful claim is that THIS project did not open.
          const liveCurrentRoot = await currentRoot(page);
          liveRefused =
            liveOpen.status === "recovery" &&
            Boolean(livePanel) &&
            livePanel.options.length === 1 &&
            livePanel.options[0].danger === false &&
            !/taken over first/i.test(livePanel.options[0].detail) &&
            livePanel.options[0].confirmationShown === false &&
            new RegExp(`pid ${holder.holderPid}\\b`).test(livePanel.summary) &&
            /cannot be taken over while it is running/i.test(livePanel.summary) &&
            !liveForced.ok &&
            /live owner cannot be taken over/i.test(String(liveForced.error)) &&
            hashFile(manifestPath(root)) === brokenManifest &&
            lockEvidence(root).digest === lockBefore.digest &&
            recoveryEvidence(root).files.length === 0 &&
            normalize(liveCurrentRoot ?? "") !== normalize(root);
          // The live panel must not obstruct the corrupt-lock scenario below.
          await closeRepairPanel(page);

          // 2. A corrupt record is the only lock state whose confirmation
          //    authorises a takeover. The digest comes from the app's own
          //    refusal and the panel must carry the same one back.
          const corruptBytes = "{ not a lock record";
          fs.writeFileSync(lockPath(root), corruptBytes);
          displacedSha = sha256(corruptBytes);
          const refused = await ipc(page, "open_project", {
            root,
            engineScope: null,
            recoveries: ["restore_manifest"],
            forceUnlockConfirmation: null,
          });
          corruptDigest = confirmationFrom(refused.error);
          const corruptOpen = await openViaPicker(page, root);
          panel = corruptOpen.status === "recovery" ? await readPanel(page) : null;
          offered =
            !refused.ok &&
            corruptDigest !== null &&
            corruptOpen.status === "recovery" &&
            Boolean(panel) &&
            panel.options.length === 1 &&
            panel.options[0].danger === true &&
            /must be taken over first/i.test(panel.options[0].detail) &&
            /corrupt lock is never taken over automatically/i.test(panel.options[0].detail) &&
            /lock file is unreadable/i.test(panel.summary) &&
            lockEvidence(root).digest === sha256(corruptBytes).slice(0, 16);

          if (offered) {
            await clickPanelOption(page, 0);
            reopened = await waitForOpen(page, root, 90_000);
          }

          const log = watch.since();
          lockAfter = lockEvidence(root);
          recovery = recoveryEvidence(root);
          try {
            repaired = JSON.parse(fs.readFileSync(manifestPath(root), "utf8"));
          } catch {
            repaired = null;
          }
          takeoverLines = log
            .split(/\r?\n/)
            .filter((line) => /project_force_unlock/.test(line))
            .map((line) => line.replace(/"host":"[^"]*"/g, '"host":"<redacted>"'));
          eventId = takeoverLines.length
            ? (takeoverLines[0].match(/event=([0-9a-f]{32})/) ?? [])[1] ?? null
            : null;
          recordCorrelated = Boolean(
            eventId && recovery.files.some((name) => name.includes(eventId)),
          );
          const readRecord = (name) => {
            try {
              return JSON.parse(fs.readFileSync(path.join(recoveryDir(root), name), "utf8"));
            } catch {
              return null;
            }
          };
          const records = recovery.files
            .filter((name) => name.endsWith(".json"))
            .map(readRecord)
            .filter(Boolean);
          const intents = records.filter((record) => record.phase === "intent");
          const results = records.filter((record) => record.phase === "result");
          recordedEvent =
            results.find((result) =>
              intents.some(
                (intent) => intent.event_id === result.event_id && intent.lock_path === result.lock_path,
              ),
            ) ?? null;
          thisIntent = intents.find((intent) => intent.event_id === recordedEvent?.event_id) ?? null;
          backups = fs
            .readdirSync(root)
            .filter((name) => /^nexora\.project\.json\.broken-\d+$/.test(name));
          const displacedManifest =
            backups.length === 1 ? fs.readFileSync(path.join(root, backups[0]), "utf8") : null;

          const tookOver =
            offered &&
            reopened &&
            normalize((await currentRoot(page)) ?? "") === normalize(root) &&
            lockAfter.present &&
            !lockAfter.unparsable &&
            lockAfter.pid !== holder.holderPid &&
            recovery.files.some((name) => name.endsWith(".intent.json")) &&
            recovery.files.some((name) => name.endsWith(".result.json")) &&
            takeoverLines.length === 1 &&
            recordCorrelated &&
            repaired?.projectId === projectId &&
            Boolean(recordedEvent) &&
            Boolean(thisIntent) &&
            recordedEvent.lock_state === "corrupt" &&
            thisIntent.lock_state === "corrupt" &&
            recordedEvent.authorization?.method === "user-approved-force-unlock" &&
            recordedEvent.lock_identity?.sha256 === displacedSha &&
            recordedEvent.lock_identity?.confirmation === corruptDigest &&
            recordedEvent.result?.displaced_lock_sha256 === displacedSha &&
            recordedEvent.previous_owner?.lock_file_sha256 === displacedSha &&
            String(recordedEvent.target_project_dir).toLowerCase() === root.toLowerCase() &&
            displacedManifest === "{ damaged, repair needed";

          await closeProject(page);
          await sleepFor(500);
          recoveryCount = recovery.files.length;
          plainReopen = await openViaForm(page, root);
          plainOk =
            plainReopen.status === "opened" &&
            recoveryEvidence(root).files.length === recoveryCount;
          await closeProject(page);
          await sleepFor(300);

          return {
            ok: liveRefused && tookOver && plainOk,
            detail: `live owner refused (panel: ${livePanel?.options.length ?? 0} option(s), no takeover; force+digest refused); corrupt lock offered the takeover with digest ${corruptDigest?.slice(0, 8) ?? "none"}…, took over (lock pid ${lockBefore.pid} → ${lockAfter?.pid ?? "?"}), wrote intent+result records${recordCorrelated ? " correlated to the record id" : " (record correlation missing)"}, kept project id ${repaired?.projectId ?? "?"}; plain open after: ${plainReopen?.status ?? "not reached"}`,
            evidence: {
              ui: "Open Project modal → live refusal → corrupt lock → dangerous option → Fix & Open, then a plain open",
              registeredOpen: registered,
              livePanel,
              liveRefused,
              liveCurrentRoot,
              corruptDigest,
              panel,
              offered,
              reopened,
              lockBefore,
              lockAfter,
              recovery,
              eventId,
              recordCorrelated,
              appLogTakeoverLines: takeoverLines,
              projectIdKept: repaired?.projectId ?? null,
              displacedSha,
              backups,
              plainReopen: plainReopen?.status ?? null,
            },
          };
        } finally {
          // A failed assertion or a timeout must not leave the repair panel
          // covering the projects page for the stages that follow.
          await closeRepairPanel(page).catch(() => {});
          await closeProject(page).catch(() => {});
          await sleepFor(300);
        }
      },
    },
    {
      name: "repair lock: F second app process cannot open a held project",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "F-Concurrent");
        const manifestBefore = hashFile(manifestPath(root));
        const open = await openViaForm(page, root);
        const lock = lockEvidence(root);
        // Run-unique profile and data root: two runs (even parallel ones) never
        // share a WebView2 identity or a data root.
        const profile = path.join(work, `second-profile-${process.pid}-${Date.now()}`);
        const dataDir = path.join(profile, "data");
        const webview2 = path.join(profile, "webview2");
        fs.mkdirSync(dataDir, { recursive: true });
        fs.mkdirSync(webview2, { recursive: true });

        const exe = appExePath();
        const portAttempts = [];
        let allocation = null;
        let allocationError = null;
        let secondBrowser = null;
        let secondPage = null;
        let secondPid = null;
        let secondPort = null;
        let portOwner = "none";
        let secondPageUrls = [];
        let blocked = { ok: false, error: "second instance never became reachable" };
        let afterRelease = { ok: false, error: "not attempted" };
        /** Read BEFORE the first instance releases: after that the second one
         *  legitimately owns the lock, so a later read would prove nothing. */
        let heldDuringRefusal = false;
        try {
          // Reserve → release → launch → verify, with bounded retries. The
          // released port can still be stolen before WebView2 binds it; that is
          // detected by the profile-ownership check and retried — never resolved
          // by killing whoever took it.
          allocation = await withVerifiedPort({
            attempts: 4,
            onAttempt: (info) => portAttempts.push(info),
            launch: async (port) => {
              const child = spawn(exe, [], {
                detached: true,
                stdio: "ignore",
                env: {
                  ...process.env,
                  NEXORA_DATA_DIR: dataDir,
                  NEXORA_E2E_FIXTURES: "1",
                  WEBVIEW2_USER_DATA_FOLDER: webview2,
                  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
                },
              });
              child.unref();
              return { child, stop: async () => stopPid(child.pid) };
            },
            verify: async (port) => {
              const seen = await waitForCdpPage(port, {
                ownerCheck: () => {
                  const pid = listenerPid(port);
                  if (!pid) return null;
                  const command = commandLineOf(pid);
                  if (!command) return null;
                  // The debug socket belongs to a WebView2 child, whose command
                  // line names this run's unique profile directory.
                  return command.toLowerCase().includes(webview2.toLowerCase());
                },
                timeoutMs: 45_000,
              });
              portOwner = seen.owner;
              return seen.up && seen.owner !== "foreign";
            },
          });
          secondPort = allocation.port;
          secondPid = allocation.handle.child.pid;
          secondBrowser = await chromium.connectOverCDP(`http://127.0.0.1:${secondPort}`);
          // The window can be attached before its main frame has a URL.
          for (let i = 0; i < 120 && !secondPage; i += 1) {
            for (const browserContext of secondBrowser.contexts()) {
              for (const candidate of browserContext.pages()) {
                if (/tauri[.:]\/?\/?localhost|tauri:\/\//.test(candidate.url())) {
                  secondPage = candidate;
                  break;
                }
              }
              if (secondPage) break;
            }
            if (!secondPage) await sleepFor(500);
          }
          if (secondPage) {
            secondPageUrls = secondBrowser
              .contexts()
              .flatMap((browserContext) => browserContext.pages().map((entry) => entry.url()));
          }
        } catch (error) {
          allocationError = String(error?.message ?? error);
        }
        try {
          if (secondPage) {
            await secondPage.waitForFunction(() => Boolean(window.__TAURI_INTERNALS__), null, { timeout: 60_000 });
            blocked = await ipc(secondPage, "open_project", {
              root,
              engineScope: null,
              recoveries: null,
              forceUnlockConfirmation: null,
            });
            // The refused opener must not have touched the holder's lock.
            heldDuringRefusal = !blocked.ok && lockEvidence(root).digest === lock.digest;
            await closeProject(page);
            await sleepFor(600);
            afterRelease = await ipc(secondPage, "open_project", {
              root,
              engineScope: null,
              recoveries: null,
              forceUnlockConfirmation: null,
            });
            await ipc(secondPage, "close_project", {});
          }
        } finally {
          if (secondBrowser) await secondBrowser.close().catch(() => {});
          // Only the instance this stage spawned.
          await allocation?.handle?.stop?.().catch?.(() => {});
          stopPid(secondPid);
          await closeProject(page).catch(() => {});
        }
        let portsReleased = null;
        if (secondPort) {
          const deadline = Date.now() + 10_000;
          while (Date.now() < deadline) {
            if (listenerPid(secondPort) === null) break;
            await sleepFor(300);
          }
          portsReleased = listenerPid(secondPort) === null;
        }

        const ok =
          open.status === "opened" &&
          !allocationError &&
          Boolean(secondPort) &&
          !blocked.ok &&
          heldDuringRefusal &&
          afterRelease.ok &&
          hashFile(manifestPath(root)) === manifestBefore;
        return {
          ok,
          detail: allocationError
            ? `no free debug port for the second instance: ${allocationError}`
            : blocked.ok
              ? "a second real app instance opened a project the first one holds"
              : `second instance on dynamic port ${secondPort} (${allocation?.attempts ?? 0} allocation attempt(s), owner ${portOwner}) refused while the first held pid ${lock.pid}; opened after release: ${afterRelease.ok ? "yes" : `no (${String(afterRelease.error).slice(0, 100)})`}`,
          evidence: {
            ui: "second app process → IPC open_project",
            firstOpened: open.status,
            firstLock: lock,
            secondError: blocked.error,
            lockUntouchedByRefusal: heldDuringRefusal,
            secondOpenedAfterRelease: afterRelease.ok,
            secondProfile: profile,
            dynamicPort: secondPort,
            portAttempts,
            portOwner,
            secondPid,
            portReleasedAfterCleanup: portsReleased,
            secondPageUrls,
          },
        };
      },
    },
    {
      name: "repair lock: F2 port allocation guarantees",
      run: async () => {
        const checks = await runPortGuaranteeChecks();
        const failed = checks.filter((entry) => !entry.ok);
        return {
          ok: failed.length === 0,
          detail: `${checks.length - failed.length}/${checks.length} port guarantees${
            failed.length ? ` · ✗ ${failed.map((entry) => entry.name).join(", ")}` : ""
          }`,
          evidence: { checks },
        };
      },
    },
    {
      name: "repair lock: G release failure",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "G-ReleaseFailure");
        const crossRoot = path.join(fixtureSpace(), "G-CrossProcess");
        const watch = await logWatch(page);
        const opened = await openViaForm(page, root);
        const manifestBefore = hashFile(manifestPath(root));
        const live = lockEvidence(root);

        // Arm the failure at the release boundary. Two: the close's own release
        // and the retry the dropped project state performs, so the claim is left
        // genuinely held instead of being released by the retry.
        const arm = await ipc(page, "e2e_arm_lock_release_failure", { root, count: 2 });
        const armedCross = await ipc(page, "e2e_arm_lock_release_failure", { root: crossRoot, count: 1 });
        const armedBefore = await ipc(page, "e2e_lock_release_failure_status", { root });
        const crossBefore = await ipc(page, "e2e_lock_release_failure_status", { root: crossRoot });
        const neverArmed = await ipc(page, "e2e_lock_release_failure_status", {
          root: path.join(fixtureSpace(), "G-NeverArmed"),
        });

        // Cross-process isolation: a second real app instance has its own
        // ledger (plain process memory), so this run's arming is invisible to it
        // — and its own arming could never reach this one.
        let second = null;
        let secondError = null;
        let secondStatus = null;
        let secondPortReleased = null;
        try {
          second = await launchInstance("g-second");
          if (!second.page) throw new Error("second instance never exposed an app page");
          secondStatus = await ipc(second.page, "e2e_lock_release_failure_status", { root });
        } catch (error) {
          secondError = String(error?.message ?? error);
        } finally {
          if (second) await second.stop();
          if (second?.port) {
            const deadline = Date.now() + 10_000;
            while (Date.now() < deadline && listenerPid(second.port) !== null) await sleepFor(300);
            secondPortReleased = listenerPid(second.port) === null;
          }
        }

        // The release that must fail.
        const closed = await ipc(page, "close_project", {});
        const afterFailure = lockEvidence(root);
        const remaining = await ipc(page, "e2e_lock_release_failure_status", { root });
        const crossRemaining = await ipc(page, "e2e_lock_release_failure_status", { root: crossRoot });
        const currentAfterClose = await currentRoot(page);

        // A later open must not assume the lock is free.
        const reopen = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: null,
          forceUnlockConfirmation: null,
        });
        const diagnosis = await ipc(page, "project_open_diagnose", { root });
        const lockState = diagnosis.ok ? diagnosis.result?.lockState ?? null : null;
        const confirmation = diagnosis.ok ? diagnosis.result?.lock?.confirmation ?? null : null;

        // An unarmed project in the same process still releases normally.
        const otherRoot = await makeProject(page, fixtureSpace(), "G-Unrelated");
        const otherOpen = await openViaForm(page, otherRoot);
        await closeProject(page);
        await sleepFor(800);
        const otherLock = lockEvidence(otherRoot);

        // The lock the injected failure left behind is owned by THIS still-running
        // process. The live-owner rule applies to it exactly as it does to any
        // other live owner: force plus the digest the diagnosis printed is
        // refused, and that confirmation authorizes nothing.
        const liveTakeover = confirmation
          ? await ipc(page, "open_project", {
              root,
              engineScope: null,
              recoveries: ["force_unlock"],
              forceUnlockConfirmation: confirmation,
            })
          : { ok: false, error: "the diagnosis printed no confirmation" };
        const liveTakeoverRefused =
          !liveTakeover.ok &&
          /live owner cannot be taken over/i.test(String(liveTakeover.error ?? ""));
        const lockAfterLiveRefusal = lockEvidence(root);

        // Recovery is a takeover, so it can only be proven on a corrupt record:
        // the one lock state whose confirmation authorises a takeover. The digest
        // comes from the app's own refusal, never from the test.
        const corruptBytes = "{ not a lock record";
        fs.writeFileSync(lockPath(root), corruptBytes);
        const corruptRefusal = await ipc(page, "open_project", {
          root,
          engineScope: null,
          recoveries: ["restore_manifest"],
          forceUnlockConfirmation: null,
        });
        const corruptConfirmation = confirmationFrom(corruptRefusal.error);
        const takeover = corruptConfirmation
          ? await ipc(page, "open_project", {
              root,
              engineScope: null,
              recoveries: ["force_unlock"],
              forceUnlockConfirmation: corruptConfirmation,
            })
          : { ok: false, error: "the corrupt refusal printed no confirmation" };
        // Read the reopened project BEFORE closing it again: after the close the
        // current project is null by contract, so a later poll proves nothing.
        const reopened = takeover.ok && (await waitForOpen(page, root, 30_000));
        const recovery = recoveryEvidence(root);
        const recoveryRecorded =
          recovery.files.some((name) => name.endsWith(".intent.json")) &&
          recovery.files.some((name) => name.endsWith(".result.json"));
        const afterTakeover = lockEvidence(root);
        await closeProject(page);
        await sleepFor(800);
        const finalLock = lockEvidence(root);
        const log = watch.since();

        const failureReported =
          !closed.ok && /could not be released/i.test(String(closed.error ?? ""));
        const claimKept =
          afterFailure.present &&
          afterFailure.released !== true &&
          afterFailure.digest === live.digest &&
          afterFailure.pid === live.pid;
        // No false success: the close itself is rejected (the error text does
        // contain "could not be released", so the check is the verdict, not a
        // word search).
        const noFalseSuccess = closed.ok === false;
        const reopenRefused = !reopen.ok && /lock/i.test(String(reopen.error ?? ""));
        const recovered = reopened;
        const released = finalLock.present && finalLock.released === true;
        const otherReleased = otherLock.present && otherLock.released === true;
        const ok =
          opened.status === "opened" &&
          failureReported &&
          claimKept &&
          noFalseSuccess &&
          armedBefore.ok &&
          armedBefore.result === 2 &&
          remaining.ok &&
          remaining.result === 0 &&
          crossBefore.ok &&
          crossBefore.result === 1 &&
          crossRemaining.result === 1 &&
          neverArmed.ok &&
          neverArmed.result === 0 &&
          secondError === null &&
          secondStatus?.ok === true &&
          secondStatus.result === 0 &&
          secondPortReleased === true &&
          currentAfterClose === null &&
          reopenRefused &&
          lockState === "live" &&
          Boolean(confirmation) &&
          liveTakeoverRefused &&
          corruptConfirmation !== null &&
          corruptConfirmation !== confirmation &&
          recoveryRecorded &&
          recovered &&
          released &&
          otherOpen.status === "opened" &&
          otherReleased &&
          hashFile(manifestPath(root)) === manifestBefore;

        return {
          ok,
          detail: failureReported
            ? `release refused at the Rust boundary ("${String(closed.error).slice(0, 80)}"): the lock kept pid ${afterFailure.pid} with the same digest, a later open was refused (diagnosis: ${lockState}), force plus that digest was refused too, an unarmed project still released, and the identity-bound takeover of the corrupt record recovered it (released: ${released})`
            : `the injected release did not fail as required: ${JSON.stringify(closed)}`,
          evidence: {
            ui: "real IPC close_project → release boundary; second app instance for cross-process scope",
            open: opened.status,
            lockWhileOpen: live,
            arm,
            armedCross,
            armedBefore: armedBefore.result ?? armedBefore.error,
            crossBefore: crossBefore.result ?? crossBefore.error,
            neverArmed: neverArmed.result ?? neverArmed.error,
            closeResult: closed,
            lockAfterFailure: afterFailure,
            armedRemaining: remaining.result ?? remaining.error,
            crossArmedRemaining: crossRemaining.result ?? crossRemaining.error,
            currentAfterClose,
            reopenError: reopen.error ?? null,
            diagnosis: { lockState, confirmation: confirmation ? `${confirmation.slice(0, 8)}…` : null },
            liveTakeover: { ok: liveTakeover.ok, error: liveTakeover.error ?? null },
            liveTakeoverRefused,
            lockAfterLiveRefusal,
            corruptConfirmation,
            corruptLockDigest: sha256(corruptBytes).slice(0, 16),
            recovery,
            recoveryRecorded,
            secondInstance: {
              error: secondError,
              port: second?.port ?? null,
              pid: second?.pid ?? null,
              statusForThisRunsRoot: secondStatus?.result ?? null,
              portReleased: secondPortReleased,
            },
            unrelatedProject: { open: otherOpen.status, lockAfterClose: otherLock },
            takeover: { ok: takeover.ok, error: takeover.error ?? null, reopened: recovered },
            lockAfterTakeover: afterTakeover,
            lockAtEnd: finalLock,
            manifestBefore,
            manifestAfter: hashFile(manifestPath(root)),
            appLog: log.split("\n").filter((line) => /lock|release|recovery/i.test(line)).slice(-6),
          },
        };
      },
    },
    {
      name: "repair lock: H close failure keeps the window coherent",
      run: async (page) => {
        const root = await makeProject(page, fixtureSpace(), "H-CloseUi");
        const opened = await openViaForm(page, root);
        const live = lockEvidence(root);

        // The Close action lives on the Projects page.
        await page.evaluate(() => (window.location.hash = "projects"));
        await page.locator(".project-current").waitFor({ state: "visible", timeout: 45_000 });
        const closeButton = page.getByRole("button", { name: /^Close current$/ });
        await closeButton.waitFor({ state: "visible", timeout: 30_000 });
        const shownName = (await page.locator(".project-current h2").innerText().catch(() => "")).trim();

        const arm = await ipc(page, "e2e_arm_lock_release_failure", { root, count: 2 });
        await closeButton.click({ timeout: 20_000 });

        // The window must announce the failure, persistently, on the page.
        const banner = page.locator(".close-failure[role='alert']");
        const bannerShown = await banner
          .waitFor({ state: "visible", timeout: 30_000 })
          .then(() => true)
          .catch(() => false);
        const bannerText = bannerShown
          ? (await banner.innerText()).replace(/\s+/g, " ").trim()
          : "";
        const successBanners = (
          await page.locator(".success-banner").allInnerTexts().catch(() => [])
        ).join(" | ");
        const currentSection = (
          await page.locator(".project-current").innerText().catch(() => "")
        ).replace(/\s+/g, " ");
        const showsNoProject = /No project open/i.test(currentSection);
        const staleNameGone = shownName ? !currentSection.includes(shownName) : true;
        const closeButtonGone =
          (await page.getByRole("button", { name: /^Close current$/ }).count()) === 0;
        const currentAfter = await currentRoot(page);
        const lockAfter = lockEvidence(root);

        // A repeated close must not become a false success: the backend has
        // nothing open, so it answers `false`, and the UI has no button to
        // produce a "Project closed." message from.
        const repeat = await ipc(page, "close_project", {});
        const bannerStillThere = (await page.locator(".close-failure").count()) === 1;

        // The lock is held by this still-running process, so a takeover is
        // refused even with force and the digest the diagnosis printed.
        const liveDiagnosis = await ipc(page, "project_open_diagnose", { root });
        const liveConfirmation = liveDiagnosis.ok
          ? liveDiagnosis.result?.lock?.confirmation ?? null
          : null;
        const liveTakeover = liveConfirmation
          ? await ipc(page, "open_project", {
              root,
              engineScope: null,
              recoveries: ["force_unlock"],
              forceUnlockConfirmation: liveConfirmation,
            })
          : { ok: false, error: "the diagnosis printed no confirmation" };
        const liveTakeoverRefused =
          !liveTakeover.ok &&
          /live owner cannot be taken over/i.test(String(liveTakeover.error ?? ""));

        // Recovery is a takeover, and a live owner is never displaced (proved
        // above). The panel is therefore proven on a corrupt record — the only
        // state whose confirmation authorises a takeover.
        fs.writeFileSync(lockPath(root), "{ not a lock record");
        const corruptLock = lockEvidence(root);

        // Recovery uses the existing diagnosis panel, reached from the banner.
        const recoverButton = page.getByRole("button", { name: /Recover project/ });
        await recoverButton.click({ timeout: 20_000 });
        const picker = page.locator(".project-picker").first();
        const pickerShown = await picker
          .waitFor({ state: "visible", timeout: 30_000 })
          .then(() => true)
          .catch(() => false);
        const bannerGoneAfterRecover = (await page.locator(".close-failure").count()) === 0;
        let rowFound = false;
        let panelSeen = false;
        if (pickerShown) {
          const rows = page.locator(".project-picker__item");
          const count = await rows.count();
          for (let i = 0; i < count; i += 1) {
            const code = (await rows.nth(i).locator("code").innerText().catch(() => "")).trim();
            if (code && normalize(code) === normalize(root)) {
              rowFound = true;
              await rows.nth(i).locator("button").first().click({ timeout: 20_000 });
              break;
            }
          }
          if (rowFound) {
            panelSeen = await page
              .locator(".project-recovery")
              .first()
              .waitFor({ state: "visible", timeout: 40_000 })
              .then(() => true)
              .catch(() => false);
          }
        }
        let recovered = false;
        if (panelSeen) {
          await clickPanelOption(page, 0);
          recovered = await waitForOpen(page, root, 60_000);
        }
        const recovery = recoveryEvidence(root);
        const recoveryRecorded =
          recovery.files.some((name) => name.endsWith(".intent.json")) &&
          recovery.files.some((name) => name.endsWith(".result.json"));

        // After recovery the normal close works again and reports success once.
        await page.evaluate(() => (window.location.hash = "projects"));
        await page.locator(".project-current").waitFor({ state: "visible", timeout: 45_000 });
        const closeAgain = page.getByRole("button", { name: /^Close current$/ });
        let successAfterRecovery = "";
        if (await closeAgain.count()) {
          await closeAgain.click({ timeout: 20_000 });
          const deadline = Date.now() + 40_000;
          while (Date.now() < deadline) {
            const text = (
              await page.locator(".success-banner").allInnerTexts().catch(() => [])
            ).join(" | ");
            if (/Project closed\./.test(text)) {
              successAfterRecovery = text;
              break;
            }
            await sleepFor(300);
          }
        }
        const finalLock = lockEvidence(root);
        const remaining = await ipc(page, "e2e_lock_release_failure_status", { root });
        // Leave the window where the suite's later stages expect it: this stage
        // ends on the Projects page, and the composer stages drive the chat.
        await page.evaluate(() => (window.location.hash = "studio-chat"));
        await page
          .locator('[role="log"]')
          .waitFor({ state: "visible", timeout: 30_000 })
          .catch(() => {});

        const failureShown =
          bannerShown &&
          /could not be closed/i.test(bannerText) &&
          /could not be released/i.test(bannerText);
        const noFalseSuccess = !/Project closed\./.test(successBanners);
        const notPresentedActive =
          showsNoProject && staleNameGone && currentAfter === null;
        const claimKept =
          lockAfter.present &&
          lockAfter.released !== true &&
          lockAfter.digest === live.digest &&
          lockAfter.pid === live.pid;
        const repeatedSafe = repeat.ok === true && repeat.result === false && bannerStillThere;
        const recoveredAndClosed =
          recovered &&
          /Project closed\./.test(successAfterRecovery) &&
          finalLock.present &&
          finalLock.released === true;
        const ok =
          opened.status === "opened" &&
          arm.ok &&
          arm.result === 2 &&
          failureShown &&
          noFalseSuccess &&
          notPresentedActive &&
          closeButtonGone &&
          claimKept &&
          repeatedSafe &&
          remaining.ok &&
          remaining.result === 0 &&
          pickerShown &&
          bannerGoneAfterRecover &&
          rowFound &&
          panelSeen &&
          liveTakeoverRefused &&
          recoveryRecorded &&
          recoveredAndClosed;

        return {
          ok,
          detail: failureShown
            ? `the window said "${bannerText.slice(0, 90)}…", stayed closed (no project, no Close button), kept the lock byte-identical, treated a repeat close as a no-op, and closed cleanly after the identity-bound takeover`
            : `no close-failure UI state appeared: ${JSON.stringify({ bannerShown, successBanners, currentSection: currentSection.slice(0, 120) })}`,
          evidence: {
            ui: "Projects page → Close current → failure banner → Recover project… → diagnosis panel → takeover → Close current",
            open: opened.status,
            shownProjectName: shownName,
            arm,
            bannerText,
            successBanners,
            currentSection,
            closeButtonGone,
            currentAfter,
            lockWhileOpen: live,
            lockAfterFailure: lockAfter,
            repeatedClose: repeat,
            bannerStillThere,
            pickerShown,
            bannerGoneAfterRecover,
            rowFound,
            panelSeen,
            liveTakeover: { ok: liveTakeover.ok, error: liveTakeover.error ?? null },
            liveTakeoverRefused,
            corruptLock,
            recovery,
            recoveryRecorded,
            recovered,
            successAfterRecovery,
            lockAtEnd: finalLock,
            armedRemaining: remaining.result ?? remaining.error,
          },
        };
      },
    },
    {
      name: "repair lock: Z executable unchanged during the run",
      run: async () => {
        const exe = appExePath();
        const now = { path: exe, sha256: hashFile(exe), size: fs.existsSync(exe) ? fs.statSync(exe).size : null };
        const atLaunch = context.exeAtLaunch ?? null;
        if (!atLaunch) {
          return {
            ok: false,
            skipped: true,
            detail: "NOT EXERCISED: no launch-time snapshot (the runner did not record one for this selection).",
            evidence: { now },
          };
        }
        const ok = atLaunch.sha256 === now.sha256 && atLaunch.size === now.size;
        return {
          ok,
          detail: ok
            ? `the executable is unchanged across the run (${String(now.sha256).slice(0, 16)}…)`
            : "the executable changed while it was being tested",
          evidence: { atLaunch, now },
        };
      },
    },
  ];
};

export { repairLockStages };
