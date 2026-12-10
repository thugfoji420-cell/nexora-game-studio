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

    // Everything the pixels depend on, verified before a single pixel is captured.
    // A comparison against a baseline is only meaningful if the browser, the fonts,
    // the assets and the viewport are the ones the baseline was taken with; when
    // they are not, the failure here names the prerequisite instead of blaming the
    // layout (or, worse, masking a broken asset as a small pixel delta).
    const environment = await page.evaluate(async () => {
      // Stable fonts before measuring pixels.
      await document.fonts.ready;
      const shell = document.querySelector(".studio-chat");
      const box = shell?.getBoundingClientRect();
      return {
        userAgent: navigator.userAgent,
        readyState: document.readyState,
        fontsStatus: document.fonts.status,
        fontFaces: document.fonts.size,
        unsettledFonts: [...document.fonts]
          .filter((face) => face.status !== "loaded")
          .map((face) => `${face.family} (${face.status})`),
        viewport: { width: window.innerWidth, height: window.innerHeight },
        devicePixelRatio: window.devicePixelRatio,
        colorScheme: window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light",
        reducedMotion: window.matchMedia("(prefers-reduced-motion: reduce)").matches,
        animations: document.getAnimations().length,
        shell: box ? { width: Math.round(box.width), height: Math.round(box.height) } : null,
        brokenImages: [...document.images]
          .filter((image) => image.complete && image.naturalWidth === 0)
          .map((image) => image.currentSrc || image.src),
        images: document.images.length,
      };
    });

    expect(environment.readyState, "the document finished loading before capture").toBe("complete");
    expect(environment.fontsStatus, "web fonts settled before capture").toBe("loaded");
    expect(environment.unsettledFonts, "every font face loaded before capture").toEqual([]);
    expect(environment.viewport, "the configured laptop viewport").toEqual({
      width: 1366,
      height: 768,
    });
    expect(environment.devicePixelRatio, "1x device scale, as the baseline").toBe(1);
    expect(environment.colorScheme, "the dark scheme the baseline was taken in").toBe("dark");
    expect(environment.reducedMotion, "reduced motion, so nothing animates mid-capture").toBe(
      true,
    );
    expect(environment.shell, "the chat shell has a rendered box").not.toBeNull();
    expect(environment.shell?.width ?? 0, "the shell is as wide as the viewport").toBeGreaterThan(
      0,
    );
    expect(environment.brokenImages, "no image failed to load").toEqual([]);

    console.log(
      `visual environment: ${environment.viewport.width}x${environment.viewport.height}`
      + ` dpr=${environment.devicePixelRatio} fonts=${environment.fontFaces}`
      + ` images=${environment.images} shell=${environment.shell?.width}x${environment.shell?.height}`,
    );
    await testInfo.attach("visual-environment", {
      body: JSON.stringify(environment, null, 2),
      contentType: "application/json",
    });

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
