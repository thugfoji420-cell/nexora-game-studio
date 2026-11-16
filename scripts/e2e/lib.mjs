// E2E helpers — app lifecycle (CDP attach or launch), stable chat-driving
// primitives, evidence capture, and project-DB reads.
//
// Stability lessons baked in (from rounds 2-5):
//  - send text FIRST, then wait for Send to enable (it stays disabled on an
//    empty composer)
//  - diff the conversation before/after a send instead of matching the whole
//    thread (history is restored on mount)
//  - waitForFunction(fn, arg, options) with the real Playwright signature
//  - wait on conditions (aria-busy, text disappearing) instead of fixed sleeps
//  - target the specific provider card, never .first() of a shared button name

import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

export const CDP_URL = process.env.E2E_CDP_URL || "http://127.0.0.1:9222";
export const OUT_DIR = process.env.E2E_OUT_DIR || "test-results/e2e";

const APP_RELATIVE_EXE = path.join(
  "Programs",
  "Nexora Game Studio",
  "nexora-game-studio.exe"
);

export function appExePath() {
  return (
    process.env.E2E_APP_EXE ||
    path.join(process.env.LOCALAPPDATA || "", APP_RELATIVE_EXE)
  );
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function cdpUp() {
  try {
    const res = await fetch(`${CDP_URL}/json/version`, {
      signal: AbortSignal.timeout(2000),
    });
    return res.ok;
  } catch {
    return false;
  }
}

/**
 * Make sure a debuggable app instance is reachable on CDP_URL.
 * Attaches to a running instance when one exists; otherwise launches the
 * installed exe with the WebView2 debugging flag and polls until ready.
 * Returns { startedByUs, stop() } — stop() kills only what we started.
 */
export async function ensureApp() {
  if (await cdpUp()) {
    return { startedByUs: false, stop: async () => {} };
  }
  const exe = appExePath();
  if (!fs.existsSync(exe)) {
    throw new Error(
      `Nexora app not found at ${exe} — install it or set E2E_APP_EXE`
    );
  }
  const port = new URL(CDP_URL).port || "9222";
  const child = spawn(exe, [], {
    detached: true,
    stdio: "ignore",
    env: {
      ...process.env,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
    },
  });
  child.unref();
  for (let i = 0; i < 45; i += 1) {
    if (await cdpUp()) {
      return {
        startedByUs: true,
        stop: async () => {
          spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"]);
        },
      };
    }
    await sleep(1000);
  }
  throw new Error(`app launched but CDP ${CDP_URL} never came up`);
}

/** Connect over CDP and return the Tauri app page.
 *
 * Only the desktop app's own webview counts. A CDP port that happens to be
 * served by a browser tab (the Vite dev preview someone left open, another
 * Chromium on 9222) must not be mistaken for the app: its assertions would
 * fail for reasons that have nothing to do with this build. Refusing it makes
 * the caller's "no app available" path — a JUnit skip, not a wall of red —
 * the right answer.
 *
 * The app's URL alone cannot tell them apart: a debug build loads the Vite dev
 * server (http://127.0.0.1:1420), exactly like a browser preview. The webview
 * always exposes Tauri's IPC bridge, so that is the definitive test. */
export async function connectPage(chromium) {
  const browser = await chromium.connectOverCDP(CDP_URL);
  const pages = browser.contexts().flatMap((c) => c.pages());
  const isApp = async (page) =>
    /tauri\.localhost/.test(page.url()) ||
    (await page
      .evaluate(() => Boolean(window.__TAURI_INTERNALS__))
      .catch(() => false));
  let page = null;
  for (const candidate of pages) {
    if (await isApp(candidate)) {
      page = candidate;
      break;
    }
  }
  if (!page) {
    await browser.close().catch(() => {});
    throw new Error(
      `CDP at ${CDP_URL} is reachable but no Nexora app webview is attached` +
        (pages.length
          ? ` (found ${pages.map((p) => p.url()).join(", ")} — a browser tab is not the desktop app)`
          : " (no pages)")
    );
  }
  page.setDefaultTimeout(30_000);
  return { browser, page };
}

export const shot = (page, name) =>
  page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) });

export const bodyText = (page) => page.locator("body").innerText();
export const convText = (page) => page.locator('[role="log"]').first().innerText();

/** Wait until the conversation log is not busy (aria-busy is the app's own
 *  streaming indicator — a condition, not a sleep). */
export const logIdle = (page, ms) =>
  page.waitForFunction(
    () => {
      const l = document.querySelector('[role="log"]');
      return l && l.getAttribute("aria-busy") !== "true";
    },
    null,
    { timeout: ms }
  );

/**
 * Wait until the conversation is genuinely settled: no aria-busy flag, none of
 * the UI's in-progress markers ('Working…', 'Thinking…'), and the log text is
 * unchanged across two consecutive reads 2.5s apart. aria-busy alone is not
 * enough — it covers streaming but not the interpretation/thinking phases.
 * Returns true when settled, false on timeout. `sendAndWait` treats that false as
 * a failure: a timeout means the reply is still streaming (or parked on an
 * in-progress marker), not that it is done.
 */
export async function waitForSettle(page, timeoutMs = 300_000) {
  const deadline = Date.now() + timeoutMs;
  let last = await convText(page).catch(() => "");
  while (Date.now() < deadline) {
    await sleep(2500);
    const busy = await page
      .evaluate(() => {
        const l = document.querySelector('[role="log"]');
        const text = l ? l.innerText : "";
        return (
          !l ||
          l.getAttribute("aria-busy") === "true" ||
          /Working…|Thinking…/.test(text)
        );
      })
      .catch(() => true);
    const now = await convText(page).catch(() => last);
    if (!busy && now === last) return true;
    last = now;
  }
  return false;
}

/**
 * Send one prompt and wait for the reply to settle. Returns the text added to
 * the conversation by this send (before/after diff — history on mount is
 * ignored). Retries once when the reply comes back empty (transient LLM hiccup).
 *
 * Throws when the reply never settles within `idleTimeout`: an unsettled log is
 * still streaming, and returning its partial text let a stage pass on the app's
 * own "Working… / Thinking…" placeholder.
 */
export async function sendAndWait(page, prompt, options = {}) {
  const result = await sendAndSettle(page, prompt, options);
  if (!result.settled) throw new Error(unsettledMessage(result));
  return result.text;
}

/**
 * The one sentence a settle failure is reported with, so the strict sender's
 * error, an artifact stage's verdict and a stage's own check cannot word the
 * same outcome three different ways.
 */
export function unsettledMessage({ timeoutMs, tail = "", note = "" }) {
  return (
    `chat did not settle within ${timeoutMs}ms (still streaming)${note}` +
    (tail ? ` — log tail: ${JSON.stringify(tail)}` : "")
  );
}

/**
 * `sendAndWait`'s tolerant twin: a settle timeout is reported, not thrown.
 *
 * Stages whose assertion is a backend artifact (a file on disk, a job row, an
 * asset) must still run their own check when the conversation never goes quiet,
 * otherwise a missing artifact is reported as "chat did not settle" and the
 * stage's real verdict is never reached. The timeout is still a failure — those
 * stages fold it in through {@link artifactStageVerdict}.
 *
 * Returns `{ text, settled, tail, timeoutMs }` — the whole result is what
 * {@link artifactStageVerdict} and {@link unsettledMessage} expect.
 */
export async function sendAndSettle(page, prompt, { idleTimeout = 300_000 } = {}) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const result = await sendOnce(page, prompt, idleTimeout);
    // A still-streaming log is not retried: the reply landed, it just has not
    // finished, and sending again would append a second exchange. An empty
    // settled reply is retried once (transient LLM hiccup).
    if (!result.settled || result.text.trim()) return result;
  }
  return { text: "", settled: true, tail: "", timeoutMs: idleTimeout };
}

/**
 * One send, reported instead of thrown. Shared by the strict and tolerant
 * senders so their phase A/B handling cannot drift apart.
 */
async function sendOnce(page, prompt, idleTimeout) {
  await page.keyboard.press("Escape").catch(() => {});
  // Finish any in-flight work first (best effort — never throws).
  await waitForSettle(page, 300_000);
  // Text first: the Send button enables only with input.
  await page.locator('[aria-label="Message Nexora"]').fill(prompt);
  await page.waitForFunction(
    () => {
      const b = document.querySelector('[aria-label="Send"]');
      return b && !b.disabled;
    },
    null,
    { timeout: 30_000 }
  );
  const before = await convText(page);
  await page.locator('[aria-label="Send"]').click();
  // Phase A: the send must land (the log grows with this exchange).
  await page
    .waitForFunction(
      (prevLen) => {
        const l = document.querySelector('[role="log"]');
        return l && l.innerText.length > prevLen;
      },
      before.length,
      { timeout: 60_000 }
    )
    .catch(() => {});
  // Phase B: wait for the reply to finish (settle heuristic).
  //
  // The boolean matters: discarding it reported a still-streaming reply as a
  // finished one, so a stage could go green while the chat showed
  // "Working… / Thinking…" and the text was still growing.
  const settled = await waitForSettle(page, idleTimeout);
  const after = await convText(page).catch(() => "");
  if (!settled) {
    // Report what the log holds so far: an artifact stage quotes it beside its
    // own verdict, and the strict caller puts it in the thrown error.
    return { text: after.slice(before.length), settled: false, tail: after.slice(-200), timeoutMs: idleTimeout };
  }
  await page.waitForTimeout(1500);
  return { text: (await convText(page)).slice(before.length), settled: true, tail: "", timeoutMs: idleTimeout };
}

/**
 * Verdict for a stage whose assertion is a backend artifact rather than the
 * reply text.
 *
 * The artifact keeps its own verdict and its own wording; an unsettled chat
 * fails the stage on top of that. Composed this way so a genuine artifact
 * failure is never reported as a chat timeout — the timeout only ever adds
 * context to what the artifact check found.
 *
 * `artifact` is `{ ok, detail }`; `settle` is the result of the
 * {@link sendAndSettle} call that produced the artifact.
 */
export function artifactStageVerdict(artifact, settle) {
  if (settle.settled) return artifact;
  // The artifact's detail leads, so a failed artifact check is what a reader
  // sees first; the timeout only ever adds context. A green artifact is called
  // out explicitly, because "stage red, artifact fine" means the chat hung.
  const note = artifact.ok ? " (the artifact itself was green)" : "";
  return { ok: false, detail: `${artifact.detail} · ${unsettledMessage({ ...settle, note })}` };
}

/**
 * Wait on a backend job's OWN progress instead of the chat text or a fixed
 * sleep. Long chains (Hunyuan3D generation, the Blender clean/paint/optimize
 * pass) report progress in the job queue minutes before the UI card settles,
 * so the queue is what a test should read: `read()` returns the current row
 * (`{ progress, stage, status, ... }`) or null while the job does not exist
 * yet, and the wait ends when `isDone(row)` says so or the deadline passes.
 *
 * A null read never ends the wait — a job that has not been created yet is
 * still pending, not done. Every progress or stage change is reported once
 * through `onProgress`, so a 30-minute chain leaves a readable trace in the
 * run log and a stalled job is visible as "no change" rather than a mystery
 * timeout.
 *
 * `now` and `sleep` are injectable so the polling rules are unit-testable
 * without a database or a real clock.
 *
 * Returns { state, samples, progress, stages, timedOut, elapsedMs }:
 * `stages` is every distinct stage seen, in first-seen order.
 */
export async function waitForJobProgress({
  read,
  isDone = (state) => Boolean(state),
  onProgress,
  intervalMs = 15_000,
  deadlineMs = 60 * 60_000,
  now = Date.now,
  sleep = sleepFor,
}) {
  const startedAt = now();
  const stages = [];
  let state = null;
  let samples = 0;
  let progress = null;
  let stage = null;
  for (;;) {
    state = await read();
    if (state) {
      samples += 1;
      const nextProgress = typeof state.progress === "number" ? state.progress : null;
      const nextStage = typeof state.stage === "string" && state.stage ? state.stage : null;
      if (nextStage && !stages.includes(nextStage)) stages.push(nextStage);
      if (nextProgress !== progress || nextStage !== stage) {
        progress = nextProgress;
        stage = nextStage;
        onProgress?.({ state, progress, stage, elapsedMs: now() - startedAt });
      }
      if (isDone(state)) {
        return { state, samples, progress, stages, timedOut: false, elapsedMs: now() - startedAt };
      }
    }
    if (now() - startedAt >= deadlineMs) {
      return { state, samples, progress, stages, timedOut: true, elapsedMs: now() - startedAt };
    }
    await sleep(intervalMs);
  }
}

/**
 * Inspect a binary glTF (GLB): container header, chunk table, and enough of
 * the JSON chunk to prove the file describes real geometry.
 *
 * "The 3D output exists and is bigger than 1 KB" is not a verification: a
 * failed Blender export leaves a header-only stub, a truncated copy keeps a
 * plausible size, and an image copied under a .glb name passes a byte count.
 * Parsing the container answers what the user actually cares about — this is a
 * model Unity can load.
 *
 * Pure (bytes in, facts out) so the accept/reject matrix is unit-testable
 * without a 30-minute Hunyuan3D + Blender chain behind it.
 */
export function glbInspect(bytes) {
  const buf = Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes ?? []);
  const fail = (reason, facts = {}) => ({ ok: false, reason, bytes: buf.length, ...facts });
  if (buf.length < 20) return fail(`only ${buf.length} bytes — too short to be a GLB`);
  const magic = buf.toString("latin1", 0, 4);
  if (magic !== "glTF") return fail(`magic ${JSON.stringify(magic)} — not a binary glTF`);
  const version = buf.readUInt32LE(4);
  if (version !== 2) return fail(`glTF version ${version} — only 2 is loadable`, { version });
  const declared = buf.readUInt32LE(8);
  if (declared !== buf.length) {
    return fail(`header declares ${declared} bytes, the file has ${buf.length}`, { version });
  }

  // Chunks: [length u32][type u32][padded payload]. JSON comes first, the BIN
  // buffer (if any) follows — everything a loader needs is in these two.
  let json = null;
  let binChunks = 0;
  for (let offset = 12; offset + 8 <= buf.length; ) {
    const chunkLength = buf.readUInt32LE(offset);
    const chunkType = buf.readUInt32LE(offset + 4);
    const start = offset + 8;
    if (start + chunkLength > buf.length) {
      return fail(
        `chunk at byte ${offset} claims ${chunkLength} bytes — past the end of the file`,
        { version }
      );
    }
    if (chunkType === 0x4e4f534a && json === null) {
      try {
        json = JSON.parse(buf.toString("utf8", start, start + chunkLength));
      } catch (err) {
        return fail(`JSON chunk does not parse: ${err.message}`, { version });
      }
    } else if (chunkType === 0x004e4942) {
      binChunks += 1;
    }
    offset = start + chunkLength;
  }
  if (!json) return fail("no JSON chunk — nothing describes the scene", { version });

  const meshes = Array.isArray(json.meshes) ? json.meshes : [];
  const primitives = meshes.reduce(
    (n, mesh) => n + (Array.isArray(mesh?.primitives) ? mesh.primitives.length : 0),
    0
  );
  const facts = {
    version,
    generator: json.asset?.generator ?? null,
    meshes: meshes.length,
    primitives,
    nodes: Array.isArray(json.nodes) ? json.nodes.length : 0,
    materials: Array.isArray(json.materials) ? json.materials.length : 0,
    accessors: Array.isArray(json.accessors) ? json.accessors.length : 0,
    binChunks,
  };
  const detail =
    `valid glTF 2.0 · ${facts.meshes} mesh(es)/${facts.primitives} primitive(s) · ` +
    `${facts.nodes} node(s), ${facts.materials} material(s), ${facts.accessors} accessor(s) · ` +
    `${(buf.length / 1024).toFixed(1)} KB`;
  if (primitives === 0) return fail(`valid container but no mesh primitives — nothing to render`, { ...facts, detail });
  if (facts.accessors === 0) return fail(`mesh primitives but no accessors — geometry is not addressable`, { ...facts, detail });
  return { ok: true, reason: null, bytes: buf.length, ...facts, detail };
}

/**
 * The actions a restored card for a DELETED asset must not offer. The stale
 * notice replaces them all; any of these still visible means the card would
 * address an asset id that no longer exists.
 *
 * Pure so the rule is unit-testable without a running app.
 */
export const STALE_FORBIDDEN_ACTION = /Approve|Continue to 3D|Make a 3D asset|Send to Unity/;

export function staleCardVerdict({ staleNotices, buttonTexts }) {
  const forbidden = (buttonTexts ?? []).filter((t) => STALE_FORBIDDEN_ACTION.test(t));
  return {
    ok: staleNotices > 0 && forbidden.length === 0,
    forbidden,
  };
}

/** Open the existing test project; waits on the actual state change. */
export async function openProject(page, projectRoot) {
  await page.evaluate(() => (window.location.hash = "projects"));
  await page.waitForTimeout(1500);
  let body = await bodyText(page);
  if (/No project open/i.test(body)) {
    await page
      .locator('input[placeholder="Choose an existing Nexora project folder"]')
      .first()
      .fill(projectRoot);
    await page.getByRole("button", { name: /open project/i }).first().click();
    await page
      .waitForFunction(
        () => !/No project open/i.test(document.body.innerText),
        null,
        { timeout: 45_000 }
      )
      .catch(() => {});
    await page.waitForTimeout(1500);
    body = await bodyText(page);
  }
  return !/No project open/i.test(body);
}

/**
 * Verdict for the code-agent milestone: the requested code must be on disk AND
 * the newest audit row must be this task's, finished `succeeded`. Both halves
 * matter — a run that wrote the file and then failed is not a pass, and an old
 * successful run must never satisfy the check for a new send.
 *
 * Pure so the pass/fail matrix is unit-testable without an app or a project.
 */
export function codeMilestoneVerdict({
  file,
  content,
  run,
  taskMarker = "playercontroller",
  chatExcerpt = "",
}) {
  const CODE_RE = /WASD|Input\.|GetKey|transform\.(Translate|position)/i;
  const hasFile = Boolean(file);
  const hasCode = hasFile && CODE_RE.test(content ?? "");
  const runIsOurs = Boolean(
    run && String(run.task ?? "").toLowerCase().includes(taskMarker),
  );
  const runSucceeded = runIsOurs && run.status === "succeeded";
  const detail =
    `${file || "(no file)"} · ${(content ?? "").length} bytes · ` +
    `run ${run ? `${run.status}${runIsOurs ? "" : " (newest run is a different task)"}` : "missing"}` +
    (run ? ` via ${run.model} (${run.steps_used} steps, ${run.files_written} file(s))` : "") +
    (run?.error_message ? ` · ${run.error_message}` : "") +
    (hasFile ? "" : chatExcerpt ? ` · ${chatExcerpt}` : "");
  return { ok: hasFile && hasCode && runSucceeded, hasFile, hasCode, runIsOurs, runSucceeded, detail };
}

/** Walk the project tree for PlayerController.cs and return its content. */
export function readPlayerController(projectRoot) {
  const hits = [];
  const walk = (dir, depth = 0) => {
    if (depth > 6) return;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const p = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(p, depth + 1);
      else if (/playercontroller\.cs/i.test(entry.name)) hits.push(p);
    }
  };
  if (fs.existsSync(projectRoot)) walk(projectRoot);
  const file = hits[0] || null;
  return { file, content: file ? fs.readFileSync(file, "utf8") : "" };
}

/** Latest code-agent run recorded in the project DB (audit truth). */
export async function readLatestCodeRun(projectRoot) {
  const { DatabaseSync } = await import("node:sqlite");
  const db = new DatabaseSync(path.join(projectRoot, "nexora.db"), {
    readOnly: true,
  });
  try {
    return db
      .prepare(
        `SELECT run_id, task, status, model, steps_used, files_written, error_message
           FROM code_agent_runs ORDER BY started_at_ms DESC LIMIT 1`
      )
      .get();
  } finally {
    db.close();
  }
}

export const sleepFor = sleep;
