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
// Cycle on purpose: composer.mjs reads OUT_DIR from this module at call time,
// and every send in this module runs the guard before it clicks.
import { guardComposer } from "./composer.mjs";
import { commandLineOf, listenerPid, reserveLoopbackPort } from "./ports.mjs";

// The suite always launches its own instance. The developer's own app commonly
// holds 9222 (it was opened with the debug port for devtools), so each run gets a
// port of its own: scripts/e2e/run.mjs reserves one and exports it as
// E2E_CDP_URL before this module is imported. E2E_CDP_URL still overrides that
// (single-run/legacy use). The binding is `let` so a detected collision can move
// the run to a freshly reserved port instead of failing outright.
export let CDP_URL = process.env.E2E_CDP_URL || "http://127.0.0.1:9344";
/** Point this run at another port (used after a launch-time collision). */
export function setCdpUrl(url) {
  CDP_URL = url;
}
export const OUT_DIR = process.env.E2E_OUT_DIR || "test-results/e2e";
export const RUN_ID = process.env.E2E_RUN_ID || null;

const APP_RELATIVE_EXE = path.join(
  "Programs",
  "Nexora Game Studio",
  "nexora-game-studio.exe"
);

/** The release binary built from THIS tree (what `npm run tauri build` leaves). */
export function workspaceAppExe() {
  return path.resolve("src-tauri", "target", "release", "nexora-game-studio.exe");
}

export function installedAppExe() {
  return path.join(process.env.LOCALAPPDATA || "", APP_RELATIVE_EXE);
}

/**
 * Which binary the suite drives.
 *
 * An explicitly passed path (E2E_APP_EXE / --app) wins, then the release binary
 * in this tree, and only then the installed copy: the installed exe can be weeks
 * old, and a green run against it says nothing about the code under test.
 */
export function appExePath() {
  if (process.env.E2E_APP_EXE) return path.resolve(process.env.E2E_APP_EXE);
  const built = workspaceAppExe();
  if (fs.existsSync(built)) return built;
  return installedAppExe();
}

/** Newest mtime among the tree's sources (Rust, React, configs). */
export function newestSourceMs(root = process.cwd()) {
  const roots = ["src", path.join("src-tauri", "src")];
  const configs = [
    path.join("src-tauri", "Cargo.toml"),
    path.join("src-tauri", "tauri.conf.json"),
    "package.json",
  ];
  let newest = { mtime: 0, file: null };
  // `newest` is updated through this closure, never through a parameter: a
  // `walk(dir, acc)` that reassigns its `acc` argument leaves the caller's
  // object untouched, so the recursion records nothing. That bug made this
  // function report only the config files as "the newest source", and the
  // freshness gate then waved through a binary weeks older than the Rust code
  // it was supposed to be proving.
  const consider = (file) => {
    const mtime = fs.statSync(file).mtimeMs;
    if (mtime > newest.mtime) newest = { mtime, file };
  };
  const walk = (dir) => {
    if (!fs.existsSync(dir)) return;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(full);
      } else if (/\.(rs|ts|tsx|css|json)$/.test(entry.name)) {
        consider(full);
      }
    }
  };
  for (const dir of roots) walk(path.join(root, dir));
  for (const file of configs) {
    const full = path.join(root, file);
    if (fs.existsSync(full)) consider(full);
  }
  return newest;
}

/**
 * Is this binary built from the current tree?
 *
 * The release gate is only meaningful if the exe post-dates the sources it is
 * supposed to prove. Pure (mtimes in, verdict out) so the rule is unit-tested;
 * `ensureApp` uses it to refuse a stale binary instead of going green on it.
 */
export function buildFreshness({ exeMtime, newestSource, exe = "", source = "" }) {
  if (!exeMtime) return { fresh: false, reason: `app not found${exe ? ` at ${exe}` : ""}` };
  if (!newestSource) return { fresh: true, reason: "no sources found to compare" };
  if (exeMtime < newestSource) {
    const behind = Math.round((newestSource - exeMtime) / 1000);
    return {
      fresh: false,
      reason:
        `the app is older than the tree by ${behind}s ` +
        `(newest source: ${source || "unknown"}); rebuild with --build, ` +
        `or set E2E_ALLOW_STALE_APP=1 to run against it anyway`,
    };
  }
  return { fresh: true, reason: "the app post-dates the newest source" };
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
/** Is the DEBUG PORT serving the desktop app itself?
 *
 *  A WebView2 left behind by a previous launch keeps the port and answers
 *  /json/version with about:blank, which made the suite "attach" to nothing and
 *  then quietly skip. The app's release build loads http://tauri.localhost, so
 *  the target list is the honest test. */
async function appTargetUp() {
  try {
    const res = await fetch(`${CDP_URL}/json/list`, {
      signal: AbortSignal.timeout(2000),
    });
    const targets = await res.json();
    return targets.some((target) => /tauri\.localhost/.test(target.url ?? ""));
  } catch {
    return false;
  }
}

/** Close leftover WebView2 processes belonging to the app (matched by their
 *  own user-data directory, so another WebView2 app is never touched). They
 *  survive `taskkill` of the app and hold its debugging port. */
export function clearStaleAppWebview(userDataDir) {
  // Scoped to ONE WebView2 user-data directory: the suite may clear litter from
  // the profile it owns, never the webviews of an app the developer is using.
  if (process.platform !== "win32" || !userDataDir) return;
  const pattern = String(userDataDir).replace(/'/g, "''");
  spawnSync(
    "powershell",
    [
      "-NoProfile",
      "-Command",
      "Get-CimInstance Win32_Process -Filter \"Name='msedgewebview2.exe'\" | " +
        `Where-Object { $_.CommandLine -like '*${pattern}*' } | ` +
        "ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }",
    ],
    { stdio: "ignore" },
  );
}

export class E2EAppRefused extends Error {}

/**
 * Never join a CDP endpoint this run did not open.
 *
 * Attaching to the app the developer already has open drives test prompts into
 * their real conversation and their real project, so a busy port is refused
 * (with the reason spelled out) instead of joined: the suite always launches
 * its own instance, with its own data root and WebView2 profile.
 */
export function attachDecision({ cdpUp: up }) {
  return up ? "refuse" : "launch";
}

/** Config files a private instance may start from.
 *
 * A fresh data root has no providers configured, so the generation stages would
 * fail for lack of configuration instead of for the code under test. These are
 * copied once from the developer's profile into this run's own directory under
 * test-results/ (git-ignored). chat_history.db is deliberately NOT copied: no
 * restored conversation may satisfy an assertion meant for this run.
 */
export const SEEDED_CONFIG_FILES = [
  "llm_config.json",
  "model-catalog.json",
  path.join("config", "image-provider.v1.json"),
  path.join("config", "video-provider.v1.json"),
  path.join("config", "settings.json"),
];

/** Copy missing config files from the developer's profile into `dataDir`.
 *  Returns how many were copied. Never overwrites the run's own state. */
export function seedAppData(dataDir, developerRoot = process.env.LOCALAPPDATA) {
  if (!dataDir || !developerRoot) return 0;
  const source = path.join(developerRoot, "com.nexora.gamestudio");
  let copied = 0;
  for (const relative of SEEDED_CONFIG_FILES) {
    const from = path.join(source, relative);
    const to = path.join(dataDir, relative);
    if (!fs.existsSync(from) || fs.existsSync(to)) continue;
    fs.mkdirSync(path.dirname(to), { recursive: true });
    fs.copyFileSync(from, to);
    copied += 1;
  }
  return copied;
}

/** Bounded count of launch attempts when the reserved port is taken between
 *  reservation and the consumer's bind. The port owner is verified after launch:
 *  the debug socket belongs to a WebView2 child, whose command line names this
 *  run's unique profile directory. */
const APP_PORT_ATTEMPTS = 3;

/** Does the listener on `port` belong to THIS run's WebView2 profile? Answers
 *  true when the owner cannot be queried (recorded, not treated as a collision). */
async function cdpOwnerMatches(port, webview2Dir) {
  const pid = listenerPid(port);
  if (!pid) return true;
  const command = commandLineOf(pid);
  if (!command) return true;
  return command.toLowerCase().includes(path.resolve(webview2Dir).toLowerCase());
}

/**
 * Terminate exactly one process and its own tree.
 *
 * By PID, never by image name: a developer's Nexora window is a different
 * process with a different project open, and `taskkill /IM` cannot tell them
 * apart. A pid that already exited is not an error — the goal state is "gone".
 *
 * With `exePath`, the pid must still run that executable before anything is
 * stopped: Windows reuses pids, and a recycled one belongs to some other
 * process. When ownership cannot be proven, nothing is killed and the refusal is
 * printed.
 *
 * @param {number|string|null|undefined} pid
 * @param {string|null} exePath executable the pid must still be running
 * @returns {boolean} true when the process is gone or a kill was issued, false
 *   when the pid was refused or was never a real pid
 */
export function stopOwnedTree(pid, exePath = null) {
  const numeric = Number(pid);
  if (!Number.isInteger(numeric) || numeric <= 0) return false;
  // Already gone: the goal state is reached, and asking taskkill about a pid that
  // may now belong to another process would be the very risk this guards against.
  if (!pidAlive(numeric)) return true;
  const ownership = ownsPid(numeric, exePath);
  if (!ownership.owned) {
    // Refuse rather than risk a recycled pid. Loud, because a refused stop can
    // leave an instance behind and the next run will not have the port.
    console.log(`e2e: not stopping pid ${numeric}: ${ownership.reason}`);
    return false;
  }
  spawnSync("taskkill", ["/PID", String(numeric), "/T", "/F"], { stdio: "ignore" });
  return true;
}

/** Does a process with this pid still exist? Signal 0 tests without touching it. */
function pidAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    // EPERM means it exists but belongs to someone else: still alive.
    return error?.code === "EPERM";
  }
}

/**
 * Is `pid` still the process this run launched?
 *
 * Windows recycles process ids. A child that exited while the run was busy can
 * have its pid handed to an unrelated process, and `taskkill /PID` would then
 * end that process instead. The launch records the executable path, and the
 * process's own command line is the only trustworthy link back to it.
 *
 * @returns {{owned: boolean, reason: string}}
 */
export function ownsPid(pid, exePath = null) {
  const numeric = Number(pid);
  if (!Number.isInteger(numeric) || numeric <= 0) {
    return { owned: false, reason: "not a real pid" };
  }
  if (!exePath) return { owned: true, reason: "no expected executable given" };
  if (!pidAlive(numeric)) return { owned: false, reason: "the process already exited" };
  const command = commandLineOf(numeric);
  if (command === null) {
    return { owned: false, reason: "its command line could not be read" };
  }
  const expected = path.resolve(String(exePath)).toLowerCase();
  if (!command.toLowerCase().includes(expected)) {
    return { owned: false, reason: "it now runs a different executable" };
  }
  return { owned: true, reason: "its command line names the launched executable" };
}

/** Stop only the child this run spawned, then clear its own webview litter. */
function stopOwnedApp(child, webview2Dir, exePath = null) {
  if (child?.pid) stopOwnedTree(child.pid, exePath);
  if (webview2Dir) clearStaleAppWebview(webview2Dir);
}

/**
 * Make sure a debuggable app instance is reachable on CDP_URL — always one this
 * run started itself, with NEXORA_DATA_DIR and a WebView2 profile of its own, so
 * its conversation, config and project library are not the developer's.
 *
 * A port another instance already holds is refused (see attachDecision) rather
 * than joined: joining would type test prompts into whatever session is open.
 * Returns { startedByUs, profileDir, dataDir, stop() }; stop() kills only what
 * we started.
 */
export async function ensureApp() {
  const exe = appExePath();
  if (!fs.existsSync(exe)) {
    throw new Error(
      `Nexora app not found at ${exe} — build it (--build), install it, or pass --app <path>`
    );
  }
  const exeMtime = fs.statSync(exe).mtimeMs;
  const newest = newestSourceMs();
  const freshness = buildFreshness({
    exeMtime,
    newestSource: newest.mtime,
    exe,
    source: newest.file ?? "",
  });
  console.log(
    `e2e: app ${exe} (built ${new Date(exeMtime).toISOString()}) — ${freshness.reason}`
  );
  if (!freshness.fresh && process.env.E2E_ALLOW_STALE_APP !== "1") {
    throw new E2EAppRefused(
      `refusing to test a stale binary: ${freshness.reason}.\n` +
        "A green run against it would not describe the current tree."
    );
  }
  const profileDir = path.resolve(process.env.E2E_PROFILE_DIR || path.join(OUT_DIR, "profile"));
  // NEXORA_DATA_DIR is the app's own override for config, logs, history and
  // provider config; LOCALAPPDATA cannot do it (dirs reads the Windows known
  // folder from the registry) and overriding it would also break Blender and
  // runtime discovery, which look the app up through LOCALAPPDATA.
  const dataDir = path.join(profileDir, "data");
  const webview2 = path.join(profileDir, "webview2");
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(webview2, { recursive: true });
  // Litter from an earlier run of this suite: its webviews outlive a killed app
  // and hold the debugging port. Only this profile's are cleared.
  clearStaleAppWebview(webview2);
  const seeded = seedAppData(dataDir);
  console.log(`e2e: launching a private instance, profile ${profileDir}`);
  if (seeded) console.log(`e2e: seeded ${seeded} config file(s) from the developer profile`);
  const collisions = [];
  for (let attempt = 1; attempt <= APP_PORT_ATTEMPTS; attempt += 1) {
    const port = new URL(CDP_URL).port || "9344";
    if (attachDecision({ cdpUp: await cdpUp() }) === "refuse") {
      // Deliberately does NOT clear anything: that instance is the developer's,
      // and killing its webview would lose the session this refusal protects.
      throw new E2EAppRefused(
        `CDP at ${CDP_URL} is already held by an instance this run did not start.\n` +
          "The suite never attaches: test prompts would land in that window's real\n" +
          "conversation and project.\n" +
          "Close that instance, or point the suite at a free port with\n" +
          "  E2E_CDP_URL=http://127.0.0.1:<free port>\n" +
          "Nothing was run and nothing on that port was touched."
      );
    }
    const child = spawn(exe, [], {
      detached: true,
      stdio: "ignore",
      env: {
        ...process.env,
        // Private state: no history to match against and no prompts in the
        // developer's thread.
        NEXORA_DATA_DIR: dataDir,
        // Permits the fixture commands; it never seeds by itself. The harness
        // invokes seeding explicitly and clears it before teardown.
        NEXORA_E2E_FIXTURES: "1",
        WEBVIEW2_USER_DATA_FOLDER: webview2,
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
      },
    });
    child.unref();
    console.log(`e2e: app pid ${child.pid} on ${CDP_URL} (attempt ${attempt}/${APP_PORT_ATTEMPTS})`);
    let collided = false;
    // Wait for the app's own page, not just the port: WebView2 opens the debug
    // socket before it navigates, so an early return hands `connectPage` an
    // about:blank target and the whole suite reports itself skipped.
    for (let i = 0; i < 45; i += 1) {
      if (await appTargetUp()) {
        // The listening socket must belong to the instance this run started; a
        // foreign owner means another process won the reservation race.
        if (!(await cdpOwnerMatches(port, webview2))) {
          collisions.push(port);
          stopOwnedApp(child, webview2, exe);
          const replacement = await reserveLoopbackPort();
          const nextPort = replacement.port;
          await replacement.release();
          setCdpUrl(`http://127.0.0.1:${nextPort}`);
          console.log(
            `e2e: port ${port} was taken by a process this run does not own; retrying on ${nextPort}`
          );
          collided = true;
          break;
        }
        return {
          startedByUs: true,
          pid: child.pid,
          profileDir,
          dataDir,
          webview2Dir: webview2,
          exePath: exe,
          exeMtime,
          cdpPort: port,
          collisions,
          stop: async () => stopOwnedApp(child, webview2, exe),
        };
      }
      await sleep(1000);
    }
    if (collided) continue;
    stopOwnedApp(child, webview2, exe);
    throw new Error(
      `app launched but no Nexora page appeared on ${CDP_URL} after 45s` +
        (collisions.length ? ` (ports taken by other processes: ${collisions.join(", ")})` : "")
    );
  }
  throw new E2EAppRefused(
    `could not establish a private CDP port after ${APP_PORT_ATTEMPTS} attempts` +
      (collisions.length ? ` (collided on ${collisions.join(", ")})` : "") +
      ". Nothing of another process was touched; rerun when the machine is idle or set E2E_CDP_URL to a free port."
  );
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
  const isApp = async (page) =>
    /tauri\.localhost/.test(page.url()) ||
    (await page
      .evaluate(() => Boolean(window.__TAURI_INTERNALS__))
      .catch(() => false));
  let page = null;
  let pages = [];
  // The debug socket exists before the webview navigates, so a fresh launch can
  // be seen as about:blank for a moment. Wait for the app's page instead of
  // reporting the run as skipped.
  for (let attempt = 0; attempt < 40 && !page; attempt += 1) {
    pages = browser.contexts().flatMap((c) => c.pages());
    for (const candidate of pages) {
      if (await isApp(candidate)) {
        page = candidate;
        break;
      }
    }
    if (!page) await sleep(500);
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
 * Returns true when settled, false on timeout: a timeout means the reply is
 * still streaming (or parked on an in-progress marker), not that it is done.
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
 * A settle timeout is reported here, not thrown.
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
  const first = await sendOnce(page, prompt, idleTimeout);
  // A still-streaming log is not retried: the reply landed, it just has not
  // finished, and sending again would append a second exchange. An empty
  // settled reply is retried once (transient LLM hiccup).
  if (!first.settled || first.text.trim()) return first;
  return sendOnce(page, prompt, idleTimeout);
}

/** One send, reported instead of thrown. */
async function sendOnce(page, prompt, idleTimeout) {
  await page.keyboard.press("Escape").catch(() => {});
  // Finish any in-flight work first (best effort — never throws).
  await waitForSettle(page, 300_000);
  // Text first: the Send button enables only with input.
  await page.locator('[aria-label="Message Nexora"]').fill(prompt);
  // Every automated send passes the composer guard before the click: it hit-tests
  // the rendered composer and throws (with geometry + screenshot) instead of
  // clicking a control that is disabled, covered or scrolled out of view.
  await guardComposer(page, { label: `send: ${prompt.slice(0, 40)}` });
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
  const { timeoutMs, tail } = settle;
  return { ok: false, detail: `${artifact.detail} · ${unsettledMessage({ timeoutMs, tail, note })}` };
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
/**
 * Wait for a ready-asset card *beyond* the ones already in the conversation.
 *
 * A restored history holds Ready/Approve cards from earlier sessions, so
 * "a ready card exists" is not evidence this prompt produced one. The count is
 * read before the send and re-read here until it grows; a run that adds nothing
 * times out and reports false, which is what the stage must go red on.
 *
 * `now` and `sleep` are injectable so the rule is unit-testable without a page.
 */
export async function waitForNewReadyCard(
  countCards,
  before,
  { timeoutMs = 300_000, intervalMs = 5_000, now = Date.now, sleep = sleepFor } = {},
) {
  const deadline = now() + timeoutMs;
  for (;;) {
    if ((await countCards()) > before) return true;
    if (now() >= deadline) return false;
    await sleep(intervalMs);
  }
}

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

/** Open the requested project; waits on the CURRENT PROJECT panel.
 *
 * "Some project is open" is not the same thing: a fresh data root auto-opens
 * Nexora Scratch at startup, and the old check then returned true with the real
 * fixture never opened — so every DB assertion read a project the app was not
 * writing. The panel's `<code>` IS the open root, so that is what is compared.
 */
export async function openProject(page, projectRoot) {
  // Same root written two ways (drive-relative, backslashes, trailing slash) is
  // still the same project; only the path's identity is compared.
  const normalize = (value) =>
    path
      .resolve(value)
      .replace(/[\\/]+/g, "/")
      .replace(/\/+$/, "")
      .toLowerCase();
  const wanted = normalize(projectRoot);
  // Ask the app for its open project, not the page: opening a project navigates
  // to a workspace, so the Projects panel (and its CURRENT PROJECT <code>) is
  // already unmounted by the time the open finishes.
  const openRoot = () =>
    page
      .evaluate(async () => {
        const invoke = window.__TAURI_INTERNALS__?.invoke;
        if (!invoke) return null;
        try {
          const project = await invoke("get_current_project");
          return project?.root ?? null;
        } catch {
          return null;
        }
      })
      .catch(() => null);
  const isOpen = async () => {
    const root = await openRoot();
    return Boolean(root) && normalize(root) === wanted;
  };
  if (await isOpen()) return true;

  // Engine initialization owns the window until it settles, and every route is
  // blank behind it — including the project form. Its own "Continue to studio"
  // affordance is what a person clicks (engines keep warming in the background).
  const splash = page.getByRole("button", { name: /Continue to studio/i });
  if (await splash.count().catch(() => 0)) {
    await splash.first().click({ timeout: 10_000 }).catch(() => {});
    await page
      .waitForFunction(
        () => !/SYSTEM INITIALIZATION/i.test(document.body.innerText),
        null,
        { timeout: 30_000 },
      )
      .catch(() => {});
  }

  await page.evaluate(() => (window.location.hash = "projects"));
  // The app opens the path through its own process CWD, so it must be absolute.
  // Scoped to the form: the sidebar's "Open Project" nav matches the same name,
  // and clicking that navigates instead of submitting the path.
  const openForm = page
    .locator("form.project-action-card")
    .filter({ has: page.locator('input[placeholder="Choose an existing Nexora project folder"]') })
    .first();
  const field = openForm.locator('input[placeholder="Choose an existing Nexora project folder"]');
  await field.waitFor({ state: "visible", timeout: 30_000 }).catch(() => {});
  if (await field.count()) {
    await field.fill(path.resolve(projectRoot));
    await openForm
      .getByRole("button", { name: /open project/i })
      .click({ timeout: 15_000 })
      .catch(() => {});
  }
  // Opening scans the project's assets, so the wait is on the app's own state,
  // generously bounded, rather than on a fixed delay.
  const deadline = Date.now() + 180_000;
  while (Date.now() < deadline) {
    if (await isOpen()) return true;
    await sleep(500);
  }
  return false;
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
