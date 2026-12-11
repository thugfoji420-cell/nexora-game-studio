#!/usr/bin/env node
/**
 * The visual diff reporter must write to the repository's `ci-logs/` even when
 * Playwright is started from another directory, and it must write a report that
 * describes the run it actually had.
 *
 * The reporter resolves its paths from the options `playwright.config.ts` passes
 * it. This test loads the real config and the real reporter class from a
 * temporary working directory and checks the paths they produce: the repository
 * copy, never the caller's tree.
 *
 * It then drives the real `onBegin` -> `onTestEnd` -> `onEnd` sequence with a
 * temporary `outputFile` and a stub analyser, in three states:
 *
 *   1. a failed screenshot comparison with analyser output (the normal report);
 *   2. a failed screenshot comparison whose analyser printed nothing and failed
 *      (no analyser data, one failed comparison);
 *   3. a failed run in which no screenshot comparison failed (an explicit
 *      zero-failure result with an empty failure list).
 *
 * Each state must produce a readable report at its own configured path, and the
 * three bodies must say different things: "no analyser data" is not "zero
 * failures". Two mutants back the checks up: one with its `writeFileSync` line
 * removed (proves the writing checks are not vacuous) and one with the current
 * "a passing run writes nothing" guard replaced by the old "no sections, no
 * report" guard (proves cases 2 and 3 are not passing by accident).
 *
 * The stub analyser is test input, not a substitute for the real one; the
 * analyser's own behaviour is covered by its own fixtures.
 *
 * Nothing is written into the repository: the only reports this test can reach
 * are under its temp directory, which it removes in `finally` even on failure.
 *
 * Run: node scripts/test_visual_report_path.mjs
 */
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const CONFIG_URL = pathToFileURL(path.join(ROOT, "playwright.config.ts")).href;
const REPORTER_URL = pathToFileURL(path.join(ROOT, "tests", "visual", "diff-reporter.ts")).href;
const EXPECTED_REPORT = path.resolve(ROOT, "ci-logs", "visual-diff-report.md");
const EXPECTED_ANALYZER = path.resolve(ROOT, "scripts", "visual_diff_report.mjs");

const checks = [];
function check(name, ok, detail = "") {
  checks.push({ name, ok: Boolean(ok), detail });
}

const probe = `
const cfg = (await import(${JSON.stringify(CONFIG_URL)})).default;
const entry = (cfg.reporter || []).find(
  (r) => Array.isArray(r) && String(r[0]).includes("diff-reporter"),
);
if (!entry) throw new Error("the diff reporter is not configured in playwright.config.ts");
const mod = await import(${JSON.stringify(REPORTER_URL)});
if (typeof mod.default !== "function") throw new Error("the reporter has no default class export");
if (typeof mod.resolveReportPaths !== "function") throw new Error("resolveReportPaths is not exported");
const options = entry[1] || {};
// The class is what Playwright instantiates: these two objects are the actual
// regression surface, so the test must build them, not only the helper.
const reporter = new mod.default(options);
const fallbackReporter = new mod.default({});
console.log(JSON.stringify({
  configured: mod.resolveReportPaths(options),
  fallback: mod.resolveReportPaths({}),
  reporter: reporter.paths,
  fallbackReporter: fallbackReporter.paths,
}));
`;

/**
 * Drives the real reporter through the three report states, then repeats them
 * with two mutated copies. The JSON on the last stdout line carries each body
 * (null when no file appeared), so the outer checks can compare.
 */
const writeProbe = `
const { existsSync, readFileSync, writeFileSync } = await import("node:fs");
const path = (await import("node:path")).default;
const { fileURLToPath, pathToFileURL } = await import("node:url");

const base = ${JSON.stringify("__WRITER__")};
const artifacts = path.join(base, "artifacts");
const goodAnalyzer = path.join(base, "stub-analyzer.mjs");
const brokenAnalyzer = path.join(base, "broken-analyzer.mjs");

const read = (file) => (existsSync(file) ? readFileSync(file, "utf8") : null);

const screenshotFailure = {
  status: "failed",
  attachments: [
    { name: "shot-1-expected.png", path: path.join(artifacts, "shot-1-expected.png") },
    { name: "shot-1-actual.png", path: path.join(artifacts, "shot-1-actual.png") },
  ],
};
const nonVisualFailure = { status: "failed", attachments: [] };

const drive = (ReporterClass, { outputFile, analyzer, results, write }) => {
  const reporter = new ReporterClass({ outputFile, analyzer, write });
  reporter.onBegin();
  for (const result of results) {
    reporter.onTestEnd({ title: "dashboard visual stub" }, result);
  }
  reporter.onEnd({ status: "failed" });
  return read(outputFile);
};

const mod = await import(${JSON.stringify(REPORTER_URL)});
const file = (name) => path.join(base, "ci-logs", name);
const cases = {
  normal: {
    file: file("visual-diff-report.md"),
    body: drive(mod.default, { outputFile: file("visual-diff-report.md"), analyzer: goodAnalyzer, results: [screenshotFailure] }),
  },
  noAnalyser: {
    file: file("no-analyser-report.md"),
    body: drive(mod.default, { outputFile: file("no-analyser-report.md"), analyzer: brokenAnalyzer, results: [screenshotFailure] }),
  },
  zero: {
    file: file("zero-failure-report.md"),
    body: drive(mod.default, { outputFile: file("zero-failure-report.md"), analyzer: goodAnalyzer, results: [nonVisualFailure] }),
  },
};

const source = readFileSync(fileURLToPath(${JSON.stringify(REPORTER_URL)}), "utf8");

// Mutant 1: no report write at all (the seam the reporter now writes through).
const noWrite = source
  .split("\\n")
  .filter((line) => !line.includes("this.write(this.paths.report"))
  .join("\\n");
if (noWrite === source) throw new Error("the mutation did not remove the report write");
const noWriteFile = path.join(base, "mutant-no-write.ts");
writeFileSync(noWriteFile, noWrite);
const noWriteMod = await import(pathToFileURL(noWriteFile).href);
const mutantNoWrite = {
  normal: drive(noWriteMod.default, { outputFile: file("mutant-no-write.md"), analyzer: goodAnalyzer, results: [screenshotFailure] }),
};

// Mutant 2: the old "no analyser section means no report" guard, which silently
// dropped exactly the two states this test now covers.
const guard = 'if (result.status === "passed" && this.failures === 0 && this.sections.length === 0) return;';
const oldGuard = source
  .split("\\n")
  .map((line) => (line.includes(guard) ? "    if (!this.sections.length) return;" : line))
  .join("\\n");
if (oldGuard === source) throw new Error("the guard mutation found no line to replace");
const oldGuardFile = path.join(base, "mutant-old-guard.ts");
writeFileSync(oldGuardFile, oldGuard);
const oldGuardMod = await import(pathToFileURL(oldGuardFile).href);
const mutantOldGuard = {
  normal: drive(oldGuardMod.default, { outputFile: file("mutant-guard-normal.md"), analyzer: goodAnalyzer, results: [screenshotFailure] }),
  noAnalyser: drive(oldGuardMod.default, { outputFile: file("mutant-guard-no-analyser.md"), analyzer: brokenAnalyzer, results: [screenshotFailure] }),
  zero: drive(oldGuardMod.default, { outputFile: file("mutant-guard-zero.md"), analyzer: goodAnalyzer, results: [nonVisualFailure] }),
};

console.log(JSON.stringify({ cases, mutantNoWrite, mutantOldGuard }));
`;

/**
 * The failing write, caught, so its error and process signal can be inspected.
 *
 * It runs in its own process because `onEnd` sets `process.exitCode = 1`: in the
 * probe above that would make an otherwise healthy run look failed. The writer
 * throws through the reporter's own seam rather than relying on a read-only
 * directory, which behaves differently on Windows and Linux.
 */
const writeFailureCaughtProbe = `
const { existsSync } = await import("node:fs");
const path = (await import("node:path")).default;
const base = ${JSON.stringify("__WRITER__")};
const mod = await import(${JSON.stringify(REPORTER_URL)});
const outputFile = path.join(base, "ci-logs", "write-failure-report.md");
let result;
try {
  const reporter = new mod.default({
    outputFile,
    analyzer: path.join(base, "stub-analyzer.mjs"),
    write: () => { throw new Error("simulated write failure"); },
  });
  reporter.onBegin();
  reporter.onTestEnd({ title: "dashboard visual stub" }, { status: "failed", attachments: [] });
  reporter.onEnd({ status: "failed" });
  result = { threw: false, message: "", exitCode: process.exitCode ?? 0, wrote: true };
} catch (error) {
  result = {
    threw: true,
    message: String(error && error.message ? error.message : error),
    exitCode: process.exitCode ?? 0,
    wrote: existsSync(outputFile),
  };
}
console.log(JSON.stringify(result));
// The signal is what the assertions read, not what this harness needs to report:
// leaving it set would make the probe exit 1 for a case it handled on purpose.
process.exitCode = 0;
`;

/**
 * The same failing write in a process that does not catch it.
 *
 * `ci_gate_capture.py` reads the gate's exit status, so the reporter's failure has
 * to leave the process non-zero on its own. This probe prints a marker only if
 * `onEnd` returns, which lets the parent prove the run never reached it.
 */
const writeFailureProbe = `
const path = (await import("node:path")).default;
const base = ${JSON.stringify("__WRITER__")};
const mod = await import(${JSON.stringify(REPORTER_URL)});
const reporter = new mod.default({
  outputFile: path.join(base, "ci-logs", "unwritable-report.md"),
  analyzer: path.join(base, "stub-analyzer.mjs"),
  write: () => { throw new Error("simulated write failure"); },
});
reporter.onBegin();
reporter.onTestEnd({ title: "dashboard visual stub" }, { status: "failed", attachments: [] });
reporter.onEnd({ status: "failed" });
console.log("unreachable: onEnd returned after the write failed");
`;

const temporary = mkdtempSync(path.join(os.tmpdir(), "nexora-report-path-"));
const caller = path.join(temporary, "caller");
const writer = path.join(temporary, "writer");
let reportBefore = null;
try {
  // The report is gitignored, so a clean checkout has none. Its absence is the
  // normal state on a runner and on a fresh clone; only its presence carries a
  // size and mtime to compare, and "absent before, absent after" is the check
  // there. Assuming the file exists crashed the first real CI run.
  reportBefore = existsSync(EXPECTED_REPORT) ? statSync(EXPECTED_REPORT) : null;

  mkdirSync(caller, { recursive: true });
  mkdirSync(path.join(writer, "artifacts"), { recursive: true });
  writeFileSync(path.join(writer, "artifacts", "shot-1-expected.png"), "expected", "utf8");
  writeFileSync(path.join(writer, "artifacts", "shot-1-actual.png"), "actual", "utf8");
  // Built line by line so the fixture is plain JavaScript: a stray escape at the
  // end of the file is a syntax error, which would look like "no analyser output".
  writeFileSync(
    path.join(writer, "stub-analyzer.mjs"),
    ['process.stdout.write("## stub diagnostic\\nchanged pixels: 123\\n");', ""].join("\n"),
    "utf8",
  );
  // Exits non-zero with nothing on stdout: the reporter treats this as "no
  // analyser output" and must still write a report for the failed comparison.
  writeFileSync(
    path.join(writer, "broken-analyzer.mjs"),
    ['process.stderr.write("stub analyser is broken\\n");', "process.exit(1);", ""].join("\n"),
    "utf8",
  );

  const run = spawnSync(process.execPath, ["--input-type=module", "-e", probe], {
    cwd: caller,
    encoding: "utf8",
    timeout: 120_000,
  });
  check("loading the config and reporter from another cwd succeeds",
    run.status === 0, `exit=${run.status} ${(run.stderr || "").trim().slice(-600)}`);

  let resolved = null;
  try {
    resolved = JSON.parse((run.stdout || "").trim().split("\n").pop());
  } catch {
    resolved = null;
  }
  check("the reporter resolves its paths", resolved !== null, (run.stdout || "").slice(-600));

  const configured = resolved?.configured ?? {};
  const fallback = resolved?.fallback ?? {};
  const reporter = resolved?.reporter ?? {};
  const fallbackReporter = resolved?.fallbackReporter ?? {};
  check("the configured report path is the repository ci-logs report",
    configured.report === EXPECTED_REPORT, String(configured.report));
  check("the configured analyzer path is the repository analyzer",
    configured.analyzer === EXPECTED_ANALYZER, String(configured.analyzer));
  check("the report path is not redirected into the caller's directory",
    typeof configured.report === "string"
      && path.relative(ROOT, configured.report) === path.join("ci-logs", "visual-diff-report.md"),
    String(configured.report));
  check("the reporter class uses the configured report path",
    reporter.report === EXPECTED_REPORT, String(reporter.report));
  check("the reporter class uses the configured analyzer path",
    reporter.analyzer === EXPECTED_ANALYZER, String(reporter.analyzer));
  check("the reporter class without options falls back beneath the caller",
    typeof fallbackReporter.report === "string"
      && path.relative(caller, fallbackReporter.report) === path.join("ci-logs", "visual-diff-report.md")
      && typeof fallbackReporter.analyzer === "string"
      && path.relative(caller, fallbackReporter.analyzer) === path.join("scripts", "visual_diff_report.mjs"),
    `${fallbackReporter.report} | ${fallbackReporter.analyzer}`);
  check("the cwd fallback would follow the caller (the probe really ran elsewhere)",
    typeof fallback.report === "string" && path.relative(caller, fallback.report).startsWith("ci-logs"),
    String(fallback.report));
  check("the path probe wrote nothing into its working directory",
    readdirSync(caller).length === 0, readdirSync(caller).join(", "));

  // ---- report writing -------------------------------------------------------
  const writeScript = writeProbe.replace("__WRITER__", () => writer.split("\\").join("\\\\"));
  const writing = spawnSync(process.execPath, ["--input-type=module", "-e", writeScript], {
    cwd: caller,
    encoding: "utf8",
    timeout: 120_000,
  });
  check("driving the reporter through all three states succeeds",
    writing.status === 0, `exit=${writing.status} ${(writing.stderr || "").trim().slice(-600)}`);

  let written = null;
  try {
    written = JSON.parse((writing.stdout || "").trim().split("\n").pop());
  } catch {
    written = null;
  }
  check("the writing probe reports all three cases", written !== null, (writing.stdout || "").slice(-600));

  const cases = written?.cases ?? {};
  const normal = cases.normal ?? {};
  const noAnalyser = cases.noAnalyser ?? {};
  const zero = cases.zero ?? {};
  const body = typeof normal.body === "string" ? normal.body : null;
  const noAnalyserBody = typeof noAnalyser.body === "string" ? noAnalyser.body : null;
  const zeroBody = typeof zero.body === "string" ? zero.body : null;

  check("the normal report is written to the configured temporary output file",
    normal.file === path.join(writer, "ci-logs", "visual-diff-report.md") && body !== null,
    `path=${normal.file} body=${body === null ? "missing" : `${body.length} bytes`}`);
  check("the normal report is written beneath the test's temporary directory",
    typeof normal.file === "string" && path.relative(temporary, normal.file).startsWith("..") === false,
    `relative=${path.relative(temporary, normal.file ?? "")}`);
  check("the normal report opens with the diagnostic title",
    typeof body === "string" && body.startsWith("# Visual diff diagnostics\n"), (body ?? "").slice(0, 80));
  check("the normal report records the job result and the failure count",
    typeof body === "string" && body.includes("Job result: failed. 1 screenshot comparison(s) failed."),
    (body ?? "").split("\n")[2] ?? "");
  check("the normal report carries the analyser's diagnostic section",
    typeof body === "string"
      && body.includes("## stub diagnostic")
      && body.includes("changed pixels: 123"),
    (body ?? "").slice(-140));
  check("the normal report ends with a newline",
    typeof body === "string" && body.endsWith("\n"), JSON.stringify((body ?? "").slice(-8)));

  check("a failed comparison with no analyser output still writes a report",
    noAnalyser.file === path.join(writer, "ci-logs", "no-analyser-report.md") && noAnalyserBody !== null,
    `path=${noAnalyser.file} body=${noAnalyserBody === null ? "missing" : `${noAnalyserBody.length} bytes`}`);
  check("the no-analyser report counts the failed comparison and names missing analyser data",
    typeof noAnalyserBody === "string"
      && noAnalyserBody.startsWith("# Visual diff diagnostics\n")
      && noAnalyserBody.includes("Job result: failed. 1 screenshot comparison(s) failed.")
      && noAnalyserBody.includes("## No analyser data"),
    (noAnalyserBody ?? "").slice(0, 200));
  check("the no-analyser report never claims zero failures or invents a diagnostic",
    typeof noAnalyserBody === "string"
      && !noAnalyserBody.includes("0 screenshot comparison(s) failed")
      && !noAnalyserBody.includes("## stub diagnostic")
      && !noAnalyserBody.includes("changed pixels: 123"),
    (noAnalyserBody ?? "").slice(-160));

  check("a failed run with no failed comparison writes a zero-failure report",
    zero.file === path.join(writer, "ci-logs", "zero-failure-report.md") && zeroBody !== null,
    `path=${zero.file} body=${zeroBody === null ? "missing" : `${zeroBody.length} bytes`}`);
  check("the zero-failure report states the result and an empty failure list",
    typeof zeroBody === "string"
      && zeroBody.startsWith("# Visual diff diagnostics\n")
      && zeroBody.includes("Job result: failed. 0 screenshot comparison(s) failed.")
      && zeroBody.includes("## No failed screenshot comparisons")
      && zeroBody.includes("failure list is empty"),
    (zeroBody ?? "").slice(0, 220));
  check("the zero-failure report does not borrow the no-analyser wording",
    typeof zeroBody === "string" && !zeroBody.includes("## No analyser data"),
    (zeroBody ?? "").slice(-160));
  check("every report the reporter wrote ends with a newline",
    [body, noAnalyserBody, zeroBody].every((text) => typeof text === "string" && text.endsWith("\n")),
    JSON.stringify([body, noAnalyserBody, zeroBody].map((text) => (text ?? "").slice(-4))));

  // ---- mutations: each must be detected -------------------------------------
  const mutantNoWrite = written?.mutantNoWrite ?? {};
  check("a reporter that does not write its configured output is detected (mutant wrote nothing)",
    mutantNoWrite.normal === null,
    `mutated=${mutantNoWrite.normal === null ? "missing as expected" : "wrote a file"}`);

  const mutantOldGuard = written?.mutantOldGuard ?? {};
  check("a reporter that skips the no-analyser report is detected (old guard wrote nothing)",
    mutantOldGuard.noAnalyser === null,
    `mutated=${mutantOldGuard.noAnalyser === null ? "missing as expected" : "wrote a file"}`);
  check("a reporter that skips the zero-failure report is detected (old guard wrote nothing)",
    mutantOldGuard.zero === null,
    `mutated=${mutantOldGuard.zero === null ? "missing as expected" : "wrote a file"}`);
  check("the old-guard mutation still writes the normal report (the detection is targeted)",
    typeof mutantOldGuard.normal === "string" && mutantOldGuard.normal.includes("## stub diagnostic"),
    (mutantOldGuard.normal ?? "").slice(0, 80));

  // ---- a failed write must fail the run -------------------------------------
  const caughtScript = writeFailureCaughtProbe.replaceAll("__WRITER__", () => writer.split("\\").join("\\\\"));
  const caught = spawnSync(process.execPath, ["--input-type=module", "-e", caughtScript], {
    cwd: caller,
    encoding: "utf8",
    timeout: 120_000,
  });
  check("the caught write-failure probe completes", caught.status === 0,
    `exit=${caught.status} ${(caught.stderr || "").trim().slice(-300)}`);
  let writeFailure = {};
  try {
    writeFailure = JSON.parse((caught.stdout || "").trim().split("\n").pop());
  } catch {
    writeFailure = {};
  }
  check("a failed write surfaces as an error from onEnd instead of a warning",
    writeFailure.threw === true
      && String(writeFailure.message).includes("could not be written")
      && String(writeFailure.message).includes("simulated write failure"),
    JSON.stringify(writeFailure));
  check("the reporter never claims a report it did not write",
    writeFailure.wrote === false
      && !(caught.stdout || "").includes("visual diff: report written to"),
    `wrote=${writeFailure.wrote} stdout=${(caught.stdout || "").slice(0, 80)}`);
  check("the failed write sets the process signal even if a runner catches the error",
    writeFailure.exitCode === 1, String(writeFailure.exitCode));
  check("the failed write produced no report file",
    !existsSync(path.join(writer, "ci-logs", "write-failure-report.md")), "file appeared");

  const failureScript = writeFailureProbe.replaceAll("__WRITER__", () => writer.split("\\").join("\\\\"));
  const failing = spawnSync(process.execPath, ["--input-type=module", "-e", failureScript], {
    cwd: caller,
    encoding: "utf8",
    timeout: 120_000,
  });
  check("an unwritable report makes the reporter process exit nonzero",
    typeof failing.status === "number" && failing.status !== 0,
    `exit=${failing.status} ${(failing.stderr || "").trim().slice(-300)}`);
  check("the failing process prints the write error on stderr",
    (failing.stderr || "").includes("could not be written")
      && (failing.stderr || "").includes("simulated write failure"),
    (failing.stderr || "").trim().slice(-200));
  check("the failing process never runs past onEnd",
    !(failing.stdout || "").includes("unreachable"),
    (failing.stdout || "").slice(-120));
  check("the failed write leaves no report file behind",
    !existsSync(path.join(writer, "ci-logs", "unwritable-report.md")), "file appeared");

  const reportAfter = existsSync(EXPECTED_REPORT) ? statSync(EXPECTED_REPORT) : null;
  check("the repository visual report was not written or altered",
    reportBefore === null
      ? reportAfter === null
      : reportAfter !== null
        && reportAfter.size === reportBefore.size
        && reportAfter.mtimeMs === reportBefore.mtimeMs,
    reportBefore === null
      ? `absent before, ${reportAfter === null ? "absent" : "created"} after`
      : `before=${reportBefore.size}/${reportBefore.mtimeMs} after=${reportAfter?.size}/${reportAfter?.mtimeMs}`);
  check("no visual report was created in the repository outside ci-logs",
    !readdirSync(ROOT).includes("visual-diff-report.md"), "stray report in the repo root");
} finally {
  rmSync(temporary, { recursive: true, force: true });
}

let failed = 0;
for (const { name, ok, detail } of checks) {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${ok || !detail ? "" : `  [${detail}]`}`);
  if (!ok) failed += 1;
}
console.log(`\nvisual report path: ${checks.length - failed} checks, ${failed} failed`);
process.exitCode = failed ? 1 : 0;
