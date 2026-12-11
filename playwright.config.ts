import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, type ReporterDescription } from "@playwright/test";

// The config file's own directory is the repository root. Anchoring the
// reporter's output here, instead of in `process.cwd()`, means a run started
// from another directory still writes its diagnosis to `<repo>/ci-logs/` rather
// than into the caller's tree.
const root = path.dirname(fileURLToPath(import.meta.url));

// A failed comparison gets a diagnosis, not just a verdict: the reporter reads the
// expected/actual images Playwright already wrote and records the changed-pixel
// counts, percentage, bounding box and per-region breakdown in
// `ci-logs/visual-diff-report.md`. It runs locally too, so a developer sees the same
// numbers the runner would. It never changes pass or fail.
const reporters: ReporterDescription[] = [
  ["list"],
  ["./tests/visual/diff-reporter.ts", {
    outputFile: path.join(root, "ci-logs", "visual-diff-report.md"),
    analyzer: path.join(root, "scripts", "visual_diff_report.mjs"),
  }],
];
if (process.env.CI) reporters.push(["html", { open: "never" }]);

/**
 * Visual regression check: screenshots the dashboard at a classic laptop
 * viewport and compares it against the committed baseline. The frontend runs
 * in its browser-preview mode (no Tauri backend), which renders the same
 * layout shell deterministically.
 */
export default defineConfig({
  testDir: "tests/visual",
  // Playwright empties `outputDir` before every run. The default (`test-results/`)
  // also holds the tracked evidence screenshots under `test-results/fresh-install/`,
  // so a visual run deleted committed files. Keep generated output in a dedicated
  // subdirectory; the CI artifact upload globs `test-results/visual/**`, so the
  // committed evidence under `test-results/` is never uploaded as run output.
  outputDir: "test-results/visual",
  // `*.visual.ts` keeps these out of vitest's `*.test.ts`/`*.spec.ts` globs.
  testMatch: "**/*.visual.ts",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  timeout: 60_000,
  reporter: reporters,
  expect: {
    toHaveScreenshot: {
      // Font rasterization differs slightly between machines; real layout
      // regressions (sidebar state, header sizes, spacing) blow far past
      // this budget.
      maxDiffPixelRatio: 0.02,
      animations: "disabled",
      caret: "hide",
      scale: "css",
    },
  },
  use: {
    baseURL: "http://127.0.0.1:4317",
    // Classic laptop viewport — the layout this check pins down.
    viewport: { width: 1366, height: 768 },
    deviceScaleFactor: 1,
    colorScheme: "dark",
    reducedMotion: "reduce",
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [{ name: "laptop-1366x768" }],
  webServer: {
    command: "npm run dev -- --port 4317 --strictPort --host 127.0.0.1",
    url: "http://127.0.0.1:4317",
    reuseExistingServer: !process.env.CI,
    timeout: 120_000,
  },
});
