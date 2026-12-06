import { defineConfig } from "@playwright/test";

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
  // subdirectory; the CI artifact upload still globs `test-results/**`.
  outputDir: "test-results/visual",
  // `*.visual.ts` keeps these out of vitest's `*.test.ts`/`*.spec.ts` globs.
  testMatch: "**/*.visual.ts",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  timeout: 60_000,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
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
