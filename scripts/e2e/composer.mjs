// Composer interaction guard.
//
// Every automated chat send goes through `guardComposer` before the click. It
// inspects the RENDERED UI (geometry + hit testing), never React state and never
// a test-only flag, and it never clicks: if the Send control is not genuinely
// clickable the stage fails with geometry and a screenshot instead of a click
// that silently lands nowhere.
//
// Checks (the letters match the stage brief):
//   A  composer input exists
//   B  composer input is visible and enabled
//   C  Send button exists
//   D  Send button is visible and enabled
//   E  Send button has a non-zero visible bounding rectangle
//   F  the centre of Send is not covered by another element
//   G  elementFromPoint at that centre resolves to Send or a descendant
//   H  Send is inside the expected composer container
//   I  no unexpected overlay intercepts the centre (the hit-test stack)

import fs from "node:fs";
import path from "node:path";
import { OUT_DIR } from "./lib.mjs";

export const INPUT_SELECTOR = '[aria-label="Message Nexora"]';
export const SEND_SELECTOR = '[aria-label="Send"]';
export const COMPOSER_SELECTOR = ".studio-chat__composer";

/**
 * Failures that can be a legitimate transition (the page is still mounting, the
 * button enables a beat after the text lands). Anything else — covered, outside
 * the composer, zero-size — is an obstruction and is reported immediately.
 */
const TRANSIENT = new Set(["A", "B", "C", "D", "E"]);

export class ComposerBlocked extends Error {
  constructor(diagnostics) {
    super(
      `composer not ready: ${diagnostics.failures
        .map((failure) => `${failure.code} ${failure.detail}`)
        .join("; ")}`,
    );
    this.name = "ComposerBlocked";
    this.diagnostics = diagnostics;
  }
}

/** Geometry + hit test of the composer, as a plain object (no throwing). */
export async function inspectComposer(page) {
  return page.evaluate(
    ({ inputSel, sendSel, containerSel }) => {
      const failures = [];
      const fail = (code, detail) => failures.push({ code, detail });

      const describe = (el) => {
        if (!el) return null;
        const style = getComputedStyle(el);
        const rect = el.getBoundingClientRect();
        return {
          tag: el.tagName,
          classes: String(el.className || "").slice(0, 120),
          id: el.id || null,
          rect: {
            x: Math.round(rect.x),
            y: Math.round(rect.y),
            width: Math.round(rect.width),
            height: Math.round(rect.height),
          },
          display: style.display,
          visibility: style.visibility,
          opacity: style.opacity,
          pointerEvents: style.pointerEvents,
          position: style.position,
          zIndex: style.zIndex,
        };
      };
      const visible = (el) => {
        if (!el) return false;
        const rect = el.getBoundingClientRect();
        const style = getComputedStyle(el);
        return (
          rect.width > 0 &&
          rect.height > 0 &&
          style.display !== "none" &&
          style.visibility !== "hidden" &&
          Number(style.opacity || "1") > 0
        );
      };

      const input = document.querySelector(inputSel);
      const send = document.querySelector(sendSel);
      const container = document.querySelector(containerSel);

      if (!input) fail("A", "composer input is missing");
      else {
        if (!visible(input)) fail("B", "composer input is not visible");
        if (input.disabled || input.getAttribute("aria-disabled") === "true") {
          fail("B", "composer input is disabled");
        }
      }

      if (!send) fail("C", "Send button is missing");
      let center = null;
      let topAtCenter = null;
      let stackAtCenter = [];
      if (send) {
        const rect = send.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) fail("E", "Send button has a zero-size rectangle");
        if (!visible(send)) fail("D", "Send button is not visible");
        if (send.disabled || send.getAttribute("aria-disabled") === "true") {
          fail("D", "Send button is disabled");
        }
        center = { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 };
        const insideViewport =
          center.x >= 0 &&
          center.y >= 0 &&
          center.x <= window.innerWidth &&
          center.y <= window.innerHeight;
        // A button scrolled out of the scrollport is not clickable even when its
        // own rectangle is non-zero.
        const hitTop = document.elementFromPoint(center.x, center.y);
        topAtCenter = describe(hitTop);
        stackAtCenter = document
          .elementsFromPoint(center.x, center.y)
          .slice(0, 6)
          .map((el) => describe(el));
        if (!insideViewport) {
          fail("F", `Send centre (${Math.round(center.x)},${Math.round(center.y)}) is outside the viewport`);
        } else if (!hitTop) {
          fail("F", "elementFromPoint returned nothing at the Send centre");
        } else if (hitTop !== send && !send.contains(hitTop)) {
          fail("F", `Send centre is covered by ${hitTop.tagName}.${String(hitTop.className || "").split(" ")[0] || "(no class)"}`);
        }
        if (!container) fail("H", "composer container is missing");
        else if (!container.contains(send)) fail("H", "Send button is outside the composer container");
        // I: anything above Send in the stack that is not Send, its descendant or
        // an ancestor inside the composer means an overlay sits on top.
        const firstSendIndex = stackAtCenter.findIndex(
          (entry) => entry && entry.tag === "BUTTON" && (entry.classes || "").includes("studio-chat__send"),
        );
        if (firstSendIndex > 0) {
          fail(
            "I",
            `overlay above Send: ${stackAtCenter
              .slice(0, firstSendIndex)
              .map((entry) => `${entry.tag}.${String(entry.classes || "").split(" ")[0]}`)
              .join(" > ")}`,
          );
        }
      }

      return {
        ok: failures.length === 0,
        failures,
        geometry: {
          input: describe(input),
          send: describe(send),
          container: describe(container),
          center,
          topAtCenter,
          stackAtCenter,
          viewport: { width: window.innerWidth, height: window.innerHeight },
          scroll: {
            chat: document.querySelector(".studio-chat")?.scrollTop ?? null,
            chatScrollHeight: document.querySelector(".studio-chat")?.scrollHeight ?? null,
            messages: document.querySelector(".studio-chat__messages")?.scrollTop ?? null,
            messagesScrollHeight: document.querySelector(".studio-chat__messages")?.scrollHeight ?? null,
            messagesClientHeight: document.querySelector(".studio-chat__messages")?.clientHeight ?? null,
          },
        },
      };
    },
    { inputSel: INPUT_SELECTOR, sendSel: SEND_SELECTOR, containerSel: COMPOSER_SELECTOR },
  );
}

/**
 * Assert the composer is genuinely clickable, then return the diagnostics.
 *
 * `readyTimeoutMs` is a bounded, documented readiness wait: it only covers
 * transient states (mounting / the button enabling right after the text lands)
 * and the COMPLETE guard is re-run after every wait. An obstruction (F/G/H/I) is
 * never waited out.
 */
export async function guardComposer(page, { label = "composer", readyTimeoutMs = 15_000 } = {}) {
  const deadline = Date.now() + readyTimeoutMs;
  let last = await inspectComposer(page);
  while (!last.ok && Date.now() < deadline && last.failures.every((failure) => TRANSIENT.has(failure.code))) {
    await page.waitForTimeout(200);
    last = await inspectComposer(page);
  }
  if (last.ok) return last;

  let screenshot = null;
  try {
    fs.mkdirSync(OUT_DIR, { recursive: true });
    screenshot = path.join(OUT_DIR, `composer-blocked-${Date.now()}.png`);
    await page.screenshot({ path: screenshot });
  } catch {
    screenshot = null;
  }
  const diagnostics = { label, ...last, screenshot };
  throw new ComposerBlocked(diagnostics);
}
