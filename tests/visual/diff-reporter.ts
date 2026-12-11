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
 * It never changes the verdict: the analyser's exit status is ignored, and a
 * diagnostic error is printed rather than thrown, so a visual failure stays the
 * only failure. The report lands in `ci-logs/`, which the visual job already
 * uploads as `visual-failure-log` on failure, so it travels with the images.
 */

type VisualDiffReporterOptions = {
  /** Absolute report path, supplied by `playwright.config.ts`. */
  outputFile?: string;
  /** Absolute analyser script path, supplied by `playwright.config.ts`. */
  analyzer?: string;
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

class VisualDiffReporter implements Reporter {
  private sections: string[] = [];
  private failures = 0;
  private readonly paths: { report: string; analyzer: string };

  constructor(options: VisualDiffReporterOptions = {}) {
    this.paths = resolveReportPaths(options);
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
    if (!this.sections.length) return;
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
    try {
      mkdirSync(path.dirname(this.paths.report), { recursive: true });
      writeFileSync(this.paths.report, `${header}\n${this.sections.join("\n---\n\n")}\n`, "utf8");
      console.log(`visual diff: report written to ${this.paths.report}`);
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      console.warn(`visual diff: the report could not be written (${reason})`);
    }
  }
}

export default VisualDiffReporter;
