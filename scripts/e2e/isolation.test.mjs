// Isolation tests for the E2E run context and launcher.
//
// These run without the desktop app: they prove the properties that make two
// concurrent suite invocations safe — distinct ports, distinct run identities,
// distinct evidence directories and WebView2 profiles, ownership-scoped cleanup,
// and the import order that lets lib.mjs see the allocated values.
//
//   node scripts/e2e/isolation.test.mjs

import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  listRunManifests,
  makeRunId,
  ownsDirectory,
  prepareRunDirectories,
  removeOwnRunDirectory,
  reserveRunPort,
  resolveRunPaths,
  writeRunManifest,
} from "./runcontext.mjs";
import { isPortFree, listenerPid, reserveLoopbackPort, withVerifiedPort } from "./ports.mjs";
import { stopOwnedTree } from "./lib.mjs";
import {
  E2EFixtureError,
  PROJECT_MANIFEST,
  isValidFixture,
  resolveFixtureRoot,
} from "./fixture.mjs";

const checks = [];
const record = (name, ok, detail, evidence = null) =>
  checks.push({ name, ok, detail, ...(evidence ? { evidence } : {}) });

const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), "nexora-isolation-"));

// ---------------------------------------------------------------- ports ----
{
  const first = await reserveLoopbackPort();
  const second = await reserveLoopbackPort();
  record(
    "two concurrent reservations get distinct ports",
    first.port !== second.port && first.port > 0 && second.port > 0,
    `${first.port} vs ${second.port}`,
    { ports: [first.port, second.port] },
  );
  await first.release();
  await second.release();
}

// A preoccupied port must never be handed out, and its process must survive.
{
  const occupant = net.createServer();
  await new Promise((resolve) => occupant.listen(0, "127.0.0.1", resolve));
  const occupiedPort = occupant.address().port;
  const handed = [];
  for (let i = 0; i < 12; i += 1) handed.push(await reserveRunPort());
  const stolen = handed.includes(occupiedPort);
  const occupiedNow = (await isPortFree(occupiedPort)) === false;
  const ownerPid = listenerPid(occupiedPort);
  const selfAlive = (() => {
    try {
      process.kill(ownerPid ?? -1, 0);
      return true;
    } catch {
      return false;
    }
  })();
  record(
    "a preoccupied port is never handed out or killed",
    !stolen && occupiedNow && selfAlive && ownerPid === process.pid,
    `occupied ${occupiedPort} kept by pid ${ownerPid}; allocations ${handed.slice(0, 4).join(",")}…`,
    { occupiedPort, handed, ownerPid },
  );
  await new Promise((resolve) => occupant.close(resolve));
}

// ------------------------------------------------------- run identity ----
{
  const a = resolveRunPaths({ runId: makeRunId(), base: path.join(tmpBase, "ids") });
  const b = resolveRunPaths({ runId: makeRunId(), base: path.join(tmpBase, "ids") });
  prepareRunDirectories(a);
  prepareRunDirectories(b);
  record(
    "each run gets a distinct id, evidence dir, WebView2 profile and manifest",
    a.runId !== b.runId &&
      a.outDir !== b.outDir &&
      a.profileDir !== b.profileDir &&
      a.manifestPath !== b.manifestPath &&
      fs.existsSync(path.join(a.profileDir)) &&
      fs.existsSync(path.join(b.profileDir)),
    `${a.runId} vs ${b.runId}`,
    { a, b },
  );

  // Ownership-scoped cleanup: removing A must leave B untouched.
  fs.writeFileSync(path.join(a.outDir, "results.json"), "{}");
  fs.writeFileSync(path.join(b.outDir, "results.json"), "{}");
  const removedA = removeOwnRunDirectory(a.outDir, a.runId);
  const bIntact = fs.existsSync(path.join(b.outDir, "results.json")) && fs.existsSync(path.join(b.profileDir));
  record(
    "cleanup removes only the owning run's directory",
    removedA && !fs.existsSync(a.outDir) && bIntact,
    `removed ${a.runId}; ${b.runId} intact: ${bIntact}`,
    { removedA, bIntact },
  );

  const crossedRemove = removeOwnRunDirectory(b.outDir, a.runId);
  const crossedIntact = fs.existsSync(path.join(b.outDir, "results.json"));
  record(
    "one run cannot delete another run's evidence",
    crossedRemove === false && crossedIntact && !ownsDirectory(b.outDir, a.runId),
    `cross-id cleanup refused; ${b.runId} still present`,
    { crossedRemove, crossedIntact },
  );

  writeRunManifest(b, { startedAt: new Date().toISOString(), exitCode: 0 });
  const listed = listRunManifests(path.join(tmpBase, "ids"));
  record(
    "the run index lists invocations from their manifests",
    listed.some((entry) => entry.runId === b.runId),
    `${listed.length} manifest(s) listed`,
    { listed },
  );
}

// ----------------------------------------------------- import ordering ----
{
  const contextUrl = pathToFileURL(path.resolve("scripts/e2e/runcontext.mjs")).href;
  const libUrl = pathToFileURL(path.resolve("scripts/e2e/lib.mjs")).href;
  const script = `
    // With node -e, argv starts at the first user argument (no script path).
    const [contextUrl, libUrl, base] = process.argv.slice(-3);
    const rc = await import(contextUrl);
    const runId = rc.makeRunId();
    const port = await rc.reserveRunPort();
    const paths = rc.resolveRunPaths({ runId, base });
    rc.prepareRunDirectories(paths);
    process.env.E2E_RUN_ID = runId;
    process.env.E2E_OUT_DIR = paths.outDir;
    process.env.E2E_PROFILE_DIR = paths.profileDir;
    process.env.E2E_CDP_URL = "http://127.0.0.1:" + port;
    const lib = await import(libUrl);
    console.log(JSON.stringify({ runId, port, outDir: lib.OUT_DIR, cdp: lib.CDP_URL, profile: process.env.E2E_PROFILE_DIR }));
  `;
  const run = (args) => spawnSync(process.execPath, ["--input-type=module", "-e", script, ...args], { encoding: "utf8" });
  const first = run([contextUrl, libUrl, path.join(tmpBase, "order")]);
  const second = run([contextUrl, libUrl, path.join(tmpBase, "order")]);
  let a = null;
  let b = null;
  try {
    a = JSON.parse(first.stdout.trim().split("\n").pop());
    b = JSON.parse(second.stdout.trim().split("\n").pop());
  } catch {
    /* handled by the assertion below */
  }
  const parsed = Boolean(a && b);
  record(
    "the launcher allocates before import: lib sees this run's out dir and port",
    parsed && a.cdp === `http://127.0.0.1:${a.port}` && a.outDir.includes(a.runId) && path.isAbsolute(a.outDir),
    parsed ? `run ${a.runId} port ${a.port} -> lib cdp ${a.cdp}` : `child failed: ${first.stderr.slice(0, 200)}`,
    { a, b },
  );
  record(
    "two launcher children resolve to different runs and ports",
    parsed && a.runId !== b.runId && a.port !== b.port && a.outDir !== b.outDir,
    parsed ? `${a.runId}/${a.port} vs ${b.runId}/${b.port}` : "children did not report",
    { a, b },
  );
}

// ------------------------------------------------ failure / partial init ----
{
  const before = await reserveLoopbackPort();
  const candidate = before.port;
  await before.release();
  let threw = null;
  try {
    await withVerifiedPort({
      attempts: 2,
      launch: async () => {
        throw new Error("launch failed");
      },
      verify: async () => true,
    });
  } catch (error) {
    threw = error;
  }
  const stillFree = await isPortFree(candidate);
  record(
    "a failed launch does not leave the candidate port listening",
    Boolean(threw) && stillFree,
    threw ? `launch threw, port ${candidate} free: ${stillFree}` : "launch did not throw",
    { candidate, stillFree },
  );

  // Partial initialisation: a directory created and then abandoned by the same
  // run is removable by that run, and nothing else is affected.
  const half = resolveRunPaths({ runId: makeRunId(), base: path.join(tmpBase, "partial") });
  prepareRunDirectories(half);
  fs.writeFileSync(path.join(half.outDir, "results.json"), JSON.stringify([{ name: "stage", ok: false }]));
  const cleaned = removeOwnRunDirectory(half.outDir, half.runId);
  record(
    "a partially initialised run can be cleaned up by its owner",
    cleaned && !fs.existsSync(half.outDir),
    `run ${half.runId} removed after partial initialisation`,
    { half, cleaned },
  );
}

// --------------------------------------------- app process ownership ----
{
  // A harness may only stop the process it launched. The regression this proves:
  // cleanup used `taskkill /IM nexora-game-studio.exe`, which also killed a
  // developer's own Nexora window. Two throwaway children stand in for the two
  // instances — killing one must leave the other alive.
  const startChild = () =>
    spawn(process.execPath, ["-e", "setTimeout(() => {}, 120000)"], { stdio: "ignore" });
  const alive = (pid) => {
    if (!pid) return false;
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  };
  const waitDead = async (pid, timeoutMs = 10_000) => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (!alive(pid)) return true;
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    return false;
  };

  const owned = startChild();
  const foreign = startChild();
  const bothUp = (await waitDead(owned.pid, 3000)) === false && alive(foreign.pid);
  const attempted = stopOwnedTree(owned.pid);
  const ownedGone = await waitDead(owned.pid);
  const foreignSurvived = alive(foreign.pid);
  record(
    "cleanup stops only the owned child and never a foreign instance",
    bothUp && attempted === true && ownedGone && foreignSurvived,
    `owned pid ${owned.pid} gone: ${ownedGone}; foreign pid ${foreign.pid} alive: ${foreignSurvived}`,
    { owned: owned.pid, foreign: foreign.pid },
  );

  // No pid, a zero pid and a negative pid are not "kill everything": they are
  // no-ops, and an already-exited child can be stopped again without throwing.
  const noops = [stopOwnedTree(null), stopOwnedTree(undefined), stopOwnedTree(0), stopOwnedTree(-1)];
  let reStopThrew = false;
  let reStopResult = null;
  try {
    reStopResult = stopOwnedTree(owned.pid);
  } catch {
    reStopThrew = true;
  }
  record(
    "a missing, zero or already-exited pid is a safe no-op",
    noops.every((value) => value === false) && !reStopThrew && reStopResult === true && alive(foreign.pid),
    `no-ops ${JSON.stringify(noops)}; re-stop of a dead pid returned ${reStopResult} without throwing`,
    { noops, reStopResult },
  );
  // Pid reuse: the number alone is not proof of ownership. A live pid whose
  // command line names a different executable must be refused, and that process
  // must survive the refusal.
  const guarded = startChild();
  await waitDead(guarded.pid, 3000);
  const refused = stopOwnedTree(guarded.pid, path.join(tmpBase, "other-app.exe"));
  const survivedRefusal = alive(guarded.pid);
  const accepted = stopOwnedTree(guarded.pid, process.execPath);
  const diedWhenOwned = await waitDead(guarded.pid);
  record(
    "a recycled pid is refused, and only the launched executable is stopped",
    refused === false && survivedRefusal && accepted === true && diedWhenOwned,
    `refused ${refused}; survived ${survivedRefusal}; launched exe accepted ${accepted}; stopped ${diedWhenOwned}`,
    { guarded: guarded.pid },
  );

  stopOwnedTree(foreign.pid);
  await waitDead(foreign.pid);
}

// -------------------------------------------- termination source contract ----
// Sources of the harness modules, comments stripped: a commented-out `taskkill
// /IM` is documentation, a live one is the regression.
const e2eDir = path.dirname(fileURLToPath(import.meta.url));
const readE2eSource = (name) =>
  fs
    .readFileSync(path.join(e2eDir, name), "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/(^|[^:])\/\/.*$/gm, "$1");

{
  // The image name is not an identity. These two forms end every Nexora process
  // on the machine, including a developer's own window, so neither may come back:
  //   taskkill ... /IM nexora-game-studio.exe ...
  //   Stop-Process -Name nexora-game-studio ...
  // Detection (`Get-Process -Name …` without Stop-Process) is allowed and used by
  // suite.mjs --build, which refuses to install over a running instance.
  const offenses = [];
  for (const file of fs.readdirSync(e2eDir).filter((name) => name.endsWith(".mjs"))) {
    if (file === "isolation.test.mjs") continue;
    const source = readE2eSource(file);
    if (/taskkill\b[\s\S]{0,200}?["'`]\/?IM["'`]/i.test(source)) {
      offenses.push(`${file}: taskkill with an image-wide flag`);
    }
    if (/Stop-Process[\s\S]{0,200}?-Name\s+["'`]?nexora/i.test(source)) {
      offenses.push(`${file}: Stop-Process by image name`);
    }
  }
  record(
    "no harness module terminates by image name",
    offenses.length === 0,
    offenses.length ? offenses.join("; ") : "no /IM and no Stop-Process -Name nexora in scripts/e2e/*.mjs",
    { scanned: fs.readdirSync(e2eDir).filter((name) => name.endsWith(".mjs")).length },
  );

  // The safe form must not be caught by that scan.
  const ownedKill = readE2eSource("lib.mjs");
  record(
    "the owned-process implementation stays pid-scoped",
    /taskkill[\s\S]{0,120}["'`]\/PID["'`]/.test(ownedKill) && /["'`]\/T["'`]/.test(ownedKill),
    "taskkill is called with /PID <pid> /T /F",
    {},
  );
}

// --------------------------------------------------- cleanup contracts ----
{
  const resume = readE2eSource("resume.mjs");
  record(
    "resume.mjs closes its own browser and stops the app it launched",
    !/\bbrowser2\b/.test(resume) &&
      /await browser\.close\(\)/.test(resume) &&
      /killOwnedApp\(owns\.app\)/.test(resume) &&
      /finally\s*\{/.test(resume),
    "no undefined browser handle; browser.close() and killOwnedApp(owns.app) run in a finally",
    {},
  );

  const finish = readE2eSource("resume_finish.mjs");
  record(
    "resume_finish.mjs keeps the app handle and stops it on every path",
    /ownedApp\s*=\s*await ensureApp\(\)/.test(finish) &&
      /ownedApp\.stop\(\)/.test(finish) &&
      /finally\s*\{/.test(finish),
    "ensureApp() result retained; ownedApp.stop() runs in a finally",
    {},
  );

  record(
    "neither entry point falls back to an image-wide kill",
    !/taskkill|Stop-Process/.test(resume) && !/taskkill|Stop-Process/.test(finish),
    "both stop the app only through the handle ensureApp() returned",
    {},
  );
}

// ------------------------------------------------- fixture configuration ----
{
  const empty = path.join(tmpBase, "fixture-empty");
  fs.mkdirSync(empty, { recursive: true });
  const asFile = path.join(tmpBase, "fixture-file.txt");
  fs.writeFileSync(asFile, "not a project");

  const capture = (env) => {
    try {
      return { value: resolveFixtureRoot(env) };
    } catch (error) {
      return { error };
    }
  };
  const unset = capture({});
  const blank = capture({ E2E_PROJECT_ROOT: "   " });
  const absent = capture({ E2E_PROJECT_ROOT: path.join(tmpBase, "does-not-exist") });
  const notDirectory = capture({ E2E_PROJECT_ROOT: asFile });
  const notProject = capture({ E2E_PROJECT_ROOT: empty });
  const allFatal = [unset, blank, absent, notDirectory, notProject];
  record(
    "a missing or unusable fixture is a fatal configuration error, not a skip",
    allFatal.every((entry) => entry.error instanceof E2EFixtureError && !entry.value),
    `unset/blank/missing/file/no-manifest all threw E2EFixtureError`,
    { messages: allFatal.map((entry) => entry.error?.message.split("\n")[0]) },
  );

  fs.writeFileSync(path.join(empty, PROJECT_MANIFEST), "{}\n");
  const valid = capture({ E2E_PROJECT_ROOT: empty });
  record(
    "a real project directory resolves to its absolute path",
    !valid.error && valid.value === path.resolve(empty) && isValidFixture(valid.value),
    `resolved ${valid.value}`,
    { value: valid.value },
  );

  // The suite entry point itself must exit nonzero before launching anything:
  // a configuration error may never come back as "every stage skipped, exit 0".
  const env = { ...process.env };
  delete env.E2E_PROJECT_ROOT;
  const suite = spawnSync(process.execPath, ["scripts/e2e/suite.mjs"], { env, encoding: "utf8", timeout: 60_000 });
  record(
    "the suite exits 2 when E2E_PROJECT_ROOT is unset",
    suite.status === 2 && /E2E_PROJECT_ROOT/.test(`${suite.stdout}${suite.stderr}`),
    `exit ${suite.status}: ${`${suite.stderr}`.trim().split("\n")[0]}`,
    { status: suite.status },
  );
}

fs.rmSync(tmpBase, { recursive: true, force: true });

for (const check of checks) console.log(`${check.ok ? "PASS" : "FAIL"}  ${check.name} — ${check.detail}`);
const failed = checks.filter((check) => !check.ok);
console.log(`\n${checks.length - failed.length}/${checks.length} isolation checks passed`);
process.exit(failed.length ? 1 : 0);
