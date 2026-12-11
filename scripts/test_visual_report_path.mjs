#!/usr/bin/env node
/**
 * The visual diff reporter must write to the repository's `ci-logs/` even when
 * Playwright is started from another directory, and it must write the report it
 * promises.
 *
 * The reporter resolves its paths from the options `playwright.config.ts` passes
 * it. This test loads the real config and the real reporter class from a
 * temporary working directory and checks the paths they produce: the repository
 * copy, never the caller's tree.
 *
 * It also drives the real `onBegin` -> `onTestEnd` -> `onEnd` sequence with a
 * temporary `outputFile` and a stub analyser that prints a fixed diagnostic, so
 * the writing path is exercised without a browser, a screenshot failure or a
 * real image. The stub analyser is test input, not a substitute for the real
 * one; the analyser's own behaviour is covered by its own fixtures. A mutated
 * copy of the reporter with its `writeFileSync` line removed must produce no
 * file, which proves the writing checks are not vacuous.
 *
 * Nothing is written into the repository: the only report this test can reach
 * is under its temp directory, which it removes in `finally` even on failure.
 *
 * Run: node scripts/test_visual_report_path.mjs
 */
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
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
 * Drives the real reporter end to end with a temporary output file, then repeats
 * the same sequence with a mutated copy whose `writeFileSync` line is removed.
 * The JSON on the last stdout line carries both bodies (null when no file
 * appeared), so the outer checks can compare a writing reporter with a
 * non-writing one.
 */
const writeProbe = `
const { existsSync, readFileSync, writeFileSync } = await import("node:fs");
const path = (await import("node:path")).default;
const { fileURLToPath, pathToFileURL } = await import("node:url");

const base = ${JSON.stringify("__WRITER__")};
const artifacts = path.join(base, "artifacts");
const analyzer = path.join(base, "stub-analyzer.mjs");

const drive = (ReporterClass, outputFile) => {
  const reporter = new ReporterClass({ outputFile, analyzer });
  reporter.onBegin();
  reporter.onTestEnd(
    { title: "dashboard visual stub" },
    {
      status: "failed",
      attachments: [
        { name: "shot-1-expected.png", path: path.join(artifacts, "shot-1-expected.png") },
        { name: "shot-1-actual.png", path: path.join(artifacts, "shot-1-actual.png") },
      ],
    },
  );
  reporter.onEnd({ status: "failed" });
  return existsSync(outputFile) ? readFileSync(outputFile, "utf8") : null;
};

const mod = await import(${JSON.stringify(REPORTER_URL)});
const outputFile = path.join(base, "ci-logs", "visual-diff-report.md");
const body = drive(mod.default, outputFile);

const source = readFileSync(fileURLToPath(${JSON.stringify(REPORTER_URL)}), "utf8");
const mutated = source
  .split("\\n")
  .filter((line) => !line.includes("writeFileSync(this.paths.report"))
  .join("\\n");
if (mutated === source) throw new Error("the mutation did not remove the report write");
const mutantFile = path.join(base, "mutant-reporter.ts");
writeFileSync(mutantFile, mutated);
const mutant = await import(pathToFileURL(mutantFile).href);
const mutatedOutput = path.join(base, "ci-logs", "mutated-report.md");
const mutatedBody = drive(mutant.default, mutatedOutput);

console.log(JSON.stringify({ outputFile, body, mutatedOutput, mutatedBody }));
`;

const temporary = mkdtempSync(path.join(os.tmpdir(), "nexora-report-path-"));
const caller = path.join(temporary, "caller");
const writer = path.join(temporary, "writer");
let reportBefore = null;
try {
  reportBefore = statSync(EXPECTED_REPORT);

  mkdirSync(caller, { recursive: true });
  mkdirSync(path.join(writer, "artifacts"), { recursive: true });
  writeFileSync(path.join(writer, "artifacts", "shot-1-expected.png"), "expected", "utf8");
  writeFileSync(path.join(writer, "artifacts", "shot-1-actual.png"), "actual", "utf8");
  writeFileSync(
    path.join(writer, "stub-analyzer.mjs"),
    "process.stdout.write('## stub diagnostic\\nchanged pixels: 123\\n');\n",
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
  check("driving the reporter through onEnd succeeds",
    writing.status === 0, `exit=${writing.status} ${(writing.stderr || "").trim().slice(-600)}`);

  let written = null;
  try {
    written = JSON.parse((writing.stdout || "").trim().split("\n").pop());
  } catch {
    written = null;
  }
  check("the writing probe reports its output path", written !== null, (writing.stdout || "").slice(-600));

  const outputFile = String(written?.outputFile ?? "");
  const body = typeof written?.body === "string" ? written.body : null;
  const expectedOutput = path.join(writer, "ci-logs", "visual-diff-report.md");
  check("the report is written to the configured temporary output file",
    outputFile === expectedOutput && body !== null, `path=${outputFile} body=${body === null ? "missing" : `${body.length} bytes`}`);
  check("the report is written beneath the test's temporary directory",
    path.relative(temporary, outputFile).startsWith("..") === false,
    `relative=${path.relative(temporary, outputFile)}`);
  check("the report opens with the diagnostic title",
    typeof body === "string" && body.startsWith("# Visual diff diagnostics\n"), (body ?? "").slice(0, 80));
  check("the report records the job result and the failure count",
    typeof body === "string" && body.includes("Job result: failed. 1 screenshot comparison(s) failed."),
    (body ?? "").split("\n")[2] ?? "");
  check("the report carries the analyser's diagnostic section",
    typeof body === "string"
      && body.includes("## stub diagnostic")
      && body.includes("changed pixels: 123"),
    (body ?? "").slice(-140));
  check("the report ends with a newline", typeof body === "string" && body.endsWith("\n"),
    JSON.stringify((body ?? "").slice(-8)));

  const mutatedBody = written?.mutatedBody;
  check("a reporter that does not write its configured output is detected (mutant wrote nothing)",
    mutatedBody === null, `mutated=${mutatedBody === null ? "missing as expected" : "wrote a file"}`);

  const reportAfter = statSync(EXPECTED_REPORT);
  check("the repository visual report was not written or altered",
    reportAfter.size === reportBefore.size && reportAfter.mtimeMs === reportBefore.mtimeMs,
    `before=${reportBefore.size}/${reportBefore.mtimeMs} after=${reportAfter.size}/${reportAfter.mtimeMs}`);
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
