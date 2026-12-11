import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import type { FullResult, Reporter, TestCase, TestResult } from "@playwright/test/reporter";

/**
 * Turns a failed screenshot comparison into a diagnosis.
 *
 * `toHaveScreenshot` fails with a one-line message ("12345 pixels (ratio 0.03)
 * are different"), which says how much changed but not where or by how much
 * against the gate's own budget. Playwright has already written the expected,
 * actual and diff images by the time this runs; each failure is handed to
 * `scripts/visual_diff_report.mjs`, which reports the changed-pixel counts, the
 * percentage, the bounding box of the change and a per-region breakdown.
 *
 * It never changes a test's verdict: the analyser's exit status is ignored, and a
 * diagnostic error is printed rather than thrown, so a visual failure stays the
 * only failure. Writing the report is different: a report this run promised and
 * could not write throws from `onEnd`, after Playwright has already printed the
 * test result, so the run fails because its evidence is missing and not because a
 * comparison changed. The report lands in `ci-logs/`, which the visual job already
 * uploads as `visual-failure-log` on failure, so it travels with the images.
 */

type VisualDiffReporterOptions = {
  /** Absolute report path, supplied by `playwright.config.ts`. */
  outputFile?: string;
  /** Absolute analyser script path, supplied by `playwright.config.ts`. */
  analyzer?: string;
  /**
   * How the report is written. Defaults to `writeFileSync`; the regression test
   * injects a writer that throws so a failed write can be provoked without a
   * permission setup that differs between Windows and Linux.
   */
  write?: (file: string, body: string) => void;
};

/**
 * Resolve the report and analyser paths. Configured absolute paths win, so the
 * output stays in the repository's `ci-logs/` even when Playwright is started
 * from another directory; `process.cwd()` is only a standalone fallback.
 */
export function resolveReportPaths(options: VisualDiffReporterOptions = {}): {
  report: string;
  analyzer: string;
} {
  return {
    report: path.resolve(options.outputFile ?? path.join(process.cwd(), "ci-logs", "visual-diff-report.md")),
    analyzer: path.resolve(options.analyzer ?? path.join(process.cwd(), "scripts", "visual_diff_report.mjs")),
  };
}

// Written where an analyser section would go. A failed comparison that produced no
// analyser output must not read like a report of zero failures: the images exist and
// something went wrong, but this report has no numbers to add.
const NO_ANALYSER_NOTE = [
  "## No analyser data",
  "",
  "At least one screenshot comparison failed, but no analyser output was recorded for",
  "it: the comparison had no image pair, or the analyser printed nothing or failed.",
  "The screenshots and diffs Playwright wrote, and the gate log, are the evidence for",
  "this run. This is not a zero-failure report.",
].join("\n");

// A run that failed for a reason other than a screenshot comparison: the list is empty
// and nothing was analysed, which is a real result and not missing data.
const ZERO_FAILURE_NOTE = [
  "## No failed screenshot comparisons",
  "",
  "No screenshot comparison failed in this run, so the failure list is empty and there",
  "is no analyser data to record. The job did not pass for another reason; the gate log",
  "and the step summary name it.",
].join("\n");

class VisualDiffReporter implements Reporter {
  private sections: string[] = [];
  private failures = 0;
  private readonly paths: { report: string; analyzer: string };
  private readonly write: (file: string, body: string) => void;

  constructor(options: VisualDiffReporterOptions = {}) {
    this.paths = resolveReportPaths(options);
    this.write = options.write ?? ((file, body) => writeFileSync(file, body, "utf8"));
  }

  onBegin(): void {
    this.sections = [];
    this.failures = 0;
  }

  onTestEnd(test: TestCase, result: TestResult): void {
    if (process.env.VISUAL_DIFF_DEBUG) {
      console.log(
        `visual diff debug: "${test.title}" status=${result.status} attachments=`
        + JSON.stringify(result.attachments.map((a) => ({ name: a.name, path: a.path ?? null }))),
      );
    }
    if (result.status !== "failed" && result.status !== "timedOut") return;
    // Playwright names a screenshot assertion's attachments after the snapshot
    // (`dashboard-...-expected.png`, `-actual.png`, `-diff.png`), not bare
    // `expected`/`actual`, so the suffix is what identifies them.
    const find = (kind: "expected" | "actual" | "diff") =>
      result.attachments.find((attachment) => attachment.path && new RegExp(`[-_]${kind}\\.png$`, "i").test(attachment.name))
      ?? result.attachments.find((attachment) => attachment.path && attachment.name === kind);
    const actual = find("actual");
    const expected = find("expected");
    // A failure that is not a screenshot assertion has no image pair: leave it to
    // the test's own output rather than inventing a comparison.
    if (!actual?.path || !expected?.path) return;
    this.failures += 1;
    const directory = path.dirname(actual.path);
    try {
      const output = execFileSync(
        process.execPath,
        [this.paths.analyzer, "--dir", directory, "--name", test.title, "--allowance", "0.02"],
        { encoding: "utf8", timeout: 30_000 },
      );
      const trimmed = output.trim();
      if (trimmed) {
        this.sections.push(trimmed);
        process.stdout.write(`${trimmed}\n`);
      }
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      console.warn(`visual diff: diagnostics failed for "${test.title}": ${reason}`);
    }
  }

  onEnd(result: FullResult): void {
    // A passing run with no failed comparison and no analysis has nothing to say, so
    // it writes nothing rather than leaving a report for the next run or artifact.
    // Every other outcome is worth a file: a normal failure with analyser sections,
    // a failure whose analyser produced nothing, and a failed run with no failed
    // comparison at all each get their own honest text below.
    if (result.status === "passed" && this.failures === 0 && this.sections.length === 0) return;
    const header = [
      "# Visual diff diagnostics",
      "",
      `Job result: ${result.status}. ${this.failures} screenshot comparison(s) failed.`,
      "",
      "The gate's decision is `maxDiffPixelRatio` in `playwright.config.ts`; the numbers",
      "below explain it. `changed pixels` counts pixels above the comparator's per-pixel",
      "threshold, which is the count the ratio is measured against.",
      "",
    ].join("\n");
    const detail = this.sections.length
      ? this.sections.join("\n---\n\n")
      : this.failures > 0
        ? NO_ANALYSER_NOTE
        : ZERO_FAILURE_NOTE;
    try {
      mkdirSync(path.dirname(this.paths.report), { recursive: true });
      this.write(this.paths.report, `${header}\n${detail}\n`);
      console.log(`visual diff: report written to ${this.paths.report}`);
    } catch (error) {
      // A report this run promised and did not write is a failure of the run, not a
      // warning: the diagnosis someone will look for is not there. The original test
      // result is untouched — Playwright already printed it, and this error is added
      // after it — so a red run stays red for its own reason and a green run cannot
      // reach this branch. `process.exitCode` is set before the throw so the signal
      // survives a runner that catches reporter errors, and the throw makes it
      // visible in the runner's own output.
      const reason = error instanceof Error ? error.message : String(error);
      process.exitCode = 1;
      throw new Error(`visual diff: the report could not be written to ${this.paths.report}: ${reason}`);
    }
  }
}

export default VisualDiffReporter;
