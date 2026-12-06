import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";

// Same source the app reads, without a JSON import: Playwright's ESM loader
// requires an import attribute for package.json.
const APP_VERSION = (
  JSON.parse(readFileSync(new URL("../../package.json", import.meta.url), "utf8")) as { version: string }
).version;

/**
 * Visual regression: the dashboard at a classic laptop viewport (1366x768).
 * The app runs in browser-preview mode here (no Tauri backend), so the shell —
 * sidebar, slim header, chat stream, composer — renders deterministically.
 */
test.describe("dashboard at laptop viewport (1366x768)", () => {
  test("matches the committed screenshot baseline", async ({ page }, testInfo) => {
    await page.goto("/");

    // The startup splash waits for an explicit "Enter Studio" click.
    await page.getByRole("button", { name: "Enter Studio" }).click({ timeout: 20_000 });

    // The dashboard chat shell.
    await expect(page.locator(".studio-chat")).toBeVisible({ timeout: 30_000 });
    await expect(page.getByText("Design preview")).toBeVisible();

    // Layout invariants — asserted explicitly so a failure names the cause
    // instead of only showing a pixel diff.
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - window.innerWidth,
    );
    expect(overflow, "no horizontal overflow at laptop width").toBeLessThanOrEqual(0);

    // Below 1500px the sidebar starts collapsed so the chat gets the width.
    await expect(page.locator(".app--sidebar-collapsed")).toHaveCount(1);

    // The badge stays visible in the app and must track package.json; only its
    // pixels are masked below, so a legitimate version bump keeps the gate green
    // while a wrong or hidden badge still fails here.
    await expect(page.getByTestId("app-version")).toBeVisible();
    await expect(page.getByTestId("app-version")).toHaveText(`v${APP_VERSION}`);

    // Stable fonts before measuring pixels.
    await page.evaluate(() => document.fonts.ready);

    // Keep an eyeball-able copy as a CI artifact even when the check passes.
    await testInfo.attach("dashboard-laptop-1366x768", {
      body: await page.screenshot({ animations: "disabled" }),
      contentType: "image/png",
    });

    // Only the version badge is masked: its text changes with every release, so
    // it is compared semantically above and excluded from the pixel comparison.
    await expect(page).toHaveScreenshot("dashboard-laptop-1366x768.png", {
      mask: [page.getByTestId("app-version")],
    });
  });
});
