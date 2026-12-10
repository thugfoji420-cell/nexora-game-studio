// Guard contract tests.
//
// Each case renders an isolated page (a private document via setContent — it
// never touches the product's stylesheet, and no production CSS was changed to
// make a negative case pass) and asserts what `guardComposer` must decide. The
// fixture records clicks, so a guard that fails and still clicks is caught.
//
// Runs two ways:
//   * as an E2E stage ("composer guard: helper contract") via runGuardContract()
//   * standalone: node scripts/e2e/composer_guard.test.mjs [--headed]

import { chromium } from "playwright";
import { pathToFileURL } from "node:url";
import { guardComposer, ComposerBlocked } from "./composer.mjs";

const base = `<!doctype html><html><head><meta charset="utf-8"><style>
  body { margin: 0; font: 14px system-ui; }
  .studio-chat__composer { position: fixed; left: 0; right: 0; bottom: 0; height: 120px; background: #111; }
  .studio-chat__inputrow { display: flex; gap: 8px; padding: 12px; }
  textarea { flex: 1; height: 60px; }
  .studio-chat__send { width: 44px; height: 44px; }
</style></head><body>
<div class="studio-chat__composer"><div class="studio-chat__inputrow">
  <textarea aria-label="Message Nexora">hello</textarea>
  <button class="btn studio-chat__send" aria-label="Send">up</button>
</div></div>
<script>window.__clicks = 0; document.querySelector(".studio-chat__send").addEventListener("click", () => { window.__clicks += 1; });</script>
</body></html>`;

const pages = {
  healthy: base,
  disabled: base.replace('<button class="btn studio-chat__send"', '<button disabled class="btn studio-chat__send"'),
  covered: base.replace(
    "</body>",
    '<div id="overlay" style="position:fixed;inset:0;background:rgba(255,0,0,0.2);z-index:99"></div></body>',
  ),
  overlayNoPointer: base.replace(
    "</body>",
    '<div style="position:fixed;inset:0;background:rgba(255,0,0,0.2);pointer-events:none;z-index:99"></div></body>',
  ),
  outsideComposer: base
    .replace('<button class="btn studio-chat__send" aria-label="Send">up</button>', "")
    .replace(
      "</div></div>\n<script>",
      '</div></div><button class="btn studio-chat__send" aria-label="Send">outside</button>\n<script>',
    ),
  missingInput: base.replace('<textarea aria-label="Message Nexora">hello</textarea>', ""),
  disabledInput: base.replace('<textarea aria-label="Message Nexora">hello</textarea>', '<textarea aria-label="Message Nexora" disabled>hello</textarea>'),
  missingContainer: base.replace('class="studio-chat__composer"', 'class="not-the-composer"'),
  offscreen: base.replace(
    '<div class="studio-chat__composer">',
    '<div style="height:3000px"></div><div class="studio-chat__composer" style="position:static">',
  ),
};

async function runCase(page, name, html, expectation) {
  await page.setContent(html, { waitUntil: "load" });
  const before = await page.evaluate(() => window.__clicks ?? 0);
  let diagnostics = null;
  let thrown = null;
  try {
    diagnostics = await guardComposer(page, { label: name, readyTimeoutMs: 800 });
  } catch (error) {
    thrown = error;
    diagnostics = error?.diagnostics ?? null;
  }
  const clicked = (await page.evaluate(() => window.__clicks ?? 0)) > before;
  const failures = diagnostics?.failures ?? [];
  const codes = failures.map((failure) => failure.code);
  const ok = expectation.ok
    ? thrown === null && clicked === false
    : thrown instanceof ComposerBlocked &&
      expectation.codes.every((code) => codes.includes(code)) &&
      clicked === false;
  return {
    name,
    ok,
    detail: ok
      ? `${expectation.ok ? "accepted as clickable" : `refused with ${codes.join("/")}`} · no click sent`
      : `unexpected: thrown=${thrown ? "yes" : "no"} codes=${codes.join("/") || "none"} clicked=${clicked}`,
    evidence: {
      expectation,
      codes,
      failures,
      clicked,
      geometry: diagnostics?.geometry ?? null,
      screenshot: diagnostics?.screenshot ?? null,
    },
  };
}

/** Full contract, usable as an E2E stage. */
export async function runGuardContract({ headed = false } = {}) {
  const browser = await chromium.launch({ headless: !headed });
  const page = await browser.newPage({ viewport: { width: 900, height: 600 } });
  const checks = [];
  try {
    checks.push(await runCase(page, "healthy composer accepts", pages.healthy, { ok: true }));
    checks.push(await runCase(page, "disabled Send is refused", pages.disabled, { ok: false, codes: ["D"] }));
    checks.push(await runCase(page, "covered Send is refused", pages.covered, { ok: false, codes: ["F", "I"] }));
    checks.push(
      await runCase(page, "pointer-events:none overlay is not an obstruction", pages.overlayNoPointer, { ok: true }),
    );
    checks.push(await runCase(page, "Send outside the composer is refused", pages.outsideComposer, { ok: false, codes: ["H"] }));
    checks.push(await runCase(page, "missing input is refused", pages.missingInput, { ok: false, codes: ["A"] }));
    checks.push(await runCase(page, "disabled input is refused", pages.disabledInput, { ok: false, codes: ["B"] }));
    checks.push(
      await runCase(page, "missing composer container is refused", pages.missingContainer, { ok: false, codes: ["H"] }),
    );
    checks.push(await runCase(page, "Send scrolled out of view is refused", pages.offscreen, { ok: false, codes: ["F"] }));
  } finally {
    await browser.close().catch(() => {});
  }
  return checks;
}

const invokedDirectly = process.argv[1] ? pathToFileURL(process.argv[1]).href === import.meta.url : false;
if (invokedDirectly) {
  const checks = await runGuardContract({ headed: process.argv.includes("--headed") });
  for (const check of checks) console.log(`${check.ok ? "PASS" : "FAIL"}  ${check.name} — ${check.detail}`);
  const failed = checks.filter((check) => !check.ok);
  console.log(`\n${checks.length - failed.length}/${checks.length} guard contract checks passed`);
  process.exit(failed.length ? 1 : 0);
}
