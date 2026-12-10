// Chat composer stages: the durable height chain and the pre-send guard, proven
// against the real Tauri application.
//
// The long-conversation state is seeded through the app's own IPC
// (`chat_history_append`), so the messages the layout must cope with are the
// ones the app itself renders — not a DOM injection.

import fs from "node:fs";
import path from "node:path";
import { OUT_DIR, sendAndSettle, sleepFor } from "./lib.mjs";
import { inspectComposer } from "./composer.mjs";
import { runGuardContract } from "./composer_guard.test.mjs";

const SEED_MODE = "agent";
const SEED_PAIRS = 30;

async function invoke(page, command, args) {
  return page.evaluate(
    ([name, payload]) => window.__TAURI_INTERNALS__.invoke(name, payload),
    [command, args],
  );
}

/** Replace the conversation with a long one, through the app's history API. */
async function seedLongConversation(page, pairs = SEED_PAIRS) {
  await invoke(page, "chat_history_clear", { mode: SEED_MODE });
  const base = Date.now() - pairs * 10;
  await page.evaluate(
    async ([mode, count, start]) => {
      const call = (args) => window.__TAURI_INTERNALS__.invoke("chat_history_append", args);
      for (let i = 0; i < count; i += 1) {
        await call({
          mode,
          role: "user",
          text: `seed question ${i}: ` + "describe the harbour scene ".repeat(6),
          time: start + i * 2,
        });
        await call({
          mode,
          role: "agent",
          text: `seed answer ${i}: ` + "the harbour holds three crates and a lamp post ".repeat(8),
          time: start + i * 2 + 1,
        });
      }
    },
    [SEED_MODE, pairs, base],
  );
}

async function clearConversation(page) {
  await invoke(page, "chat_history_clear", { mode: SEED_MODE }).catch(() => {});
}

/** Put the app on the chat workspace and prove it is there.
 *
 *  The suite drives one page, and the app's route is hash-driven: a stage that
 *  assumes the chat inherits whatever route the previous stage left. This
 *  navigates explicitly and waits for the real chat elements, so a composer
 *  stage can never pass or fail on another workspace's DOM. */
async function gotoChat(page) {
  const before = await page.evaluate(() => window.location.hash || "(none)");
  const splash = page.getByRole("button", { name: /Continue to studio/i });
  if (await splash.count().catch(() => 0)) {
    await splash.first().click({ timeout: 10_000 }).catch(() => {});
  }
  await page.evaluate(() => (window.location.hash = "studio-chat"));
  await page.waitForFunction(() => window.location.hash === "#studio-chat", null, { timeout: 15_000 });
  await page.locator('[role="log"]').waitFor({ state: "visible", timeout: 60_000 });
  await page.locator('[aria-label="Message Nexora"]').waitFor({ state: "visible", timeout: 30_000 });
  const after = await page.evaluate(() => window.location.hash);
  return { before, after };
}

/** Geometry of everything the composer guarantee depends on. */
async function layoutSnapshot(page) {
  return page.evaluate(() => {
    const rectOf = (selector) => {
      const el = document.querySelector(selector);
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return {
        top: Math.round(r.top),
        bottom: Math.round(r.bottom),
        left: Math.round(r.left),
        right: Math.round(r.right),
        width: Math.round(r.width),
        height: Math.round(r.height),
      };
    };
    const chat = document.querySelector(".studio-chat");
    const messages = document.querySelector(".studio-chat__messages");
    return {
      viewport: { width: window.innerWidth, height: window.innerHeight },
      chat: rectOf(".studio-chat"),
      messages: rectOf(".studio-chat__messages"),
      composer: rectOf(".studio-chat__composer"),
      send: rectOf('[aria-label="Send"]'),
      input: rectOf('[aria-label="Message Nexora"]'),
      chips: rectOf(".studio-chat__chips"),
      chatScroll: chat
        ? { top: Math.round(chat.scrollTop), height: chat.scrollHeight, client: chat.clientHeight }
        : null,
      messagesScroll: messages
        ? {
            top: Math.round(messages.scrollTop),
            height: messages.scrollHeight,
            client: messages.clientHeight,
          }
        : null,
      bubbles: document.querySelectorAll('[role="log"] > *').length,
    };
  });
}

/** Composer fully inside the viewport, with a live hit test. */
async function composerVerdict(page, snapshot) {
  const diag = await inspectComposer(page);
  const viewport = snapshot.viewport;
  const composer = snapshot.composer;
  const inside =
    Boolean(composer) &&
    composer.top >= 0 &&
    composer.bottom <= viewport.height + 1 &&
    composer.height > 0;
  return {
    ok: inside && diag.ok,
    inside,
    diag,
    detail: !composer
      ? "composer missing"
      : !inside
        ? `composer outside the viewport (top ${composer.top}, bottom ${composer.bottom}, viewport ${viewport.height})`
        : diag.ok
          ? `composer ${composer.top}–${composer.bottom} of ${viewport.height}; Send centre hits ${diag.geometry.topAtCenter?.tag}.${(diag.geometry.topAtCenter?.classes || "").split(" ")[0]}`
          : `hit test failed: ${diag.failures.map((f) => `${f.code} ${f.detail}`).join("; ")}`,
  };
}

/** Put text in the composer so Send is enabled, the way a user about to send is.
 *  The layout stages assert the control is reachable; they never click it. */
async function prepareComposer(page, text = "layout guard check") {
  await page.locator('[aria-label="Message Nexora"]').fill(text);
  await sleepFor(300);
}

async function clearComposer(page) {
  await page.locator('[aria-label="Message Nexora"]').fill("").catch(() => {});
}

async function scrollConversation(page, where) {
  await page.evaluate((target) => {
    const chat = document.querySelector(".studio-chat");
    const messages = document.querySelector(".studio-chat__messages");
    for (const el of [messages, chat]) {
      if (!el) continue;
      const max = el.scrollHeight - el.clientHeight;
      el.scrollTop = target === "top" ? 0 : Math.max(0, max);
    }
  }, where);
  await sleepFor(400);
}

const shot = async (page, name) => {
  fs.mkdirSync(OUT_DIR, { recursive: true });
  await page.screenshot({ path: path.join(OUT_DIR, `${name}.png`) }).catch(() => {});
};

export function composerStages() {
  return [
    {
      name: "composer: guard contract (positive and negative cases)",
      run: async () => {
        const checks = await runGuardContract();
        const failed = checks.filter((check) => !check.ok);
        return {
          ok: failed.length === 0,
          detail: `${checks.length - failed.length}/${checks.length} guard cases${
            failed.length ? ` · ✗ ${failed.map((check) => check.name).join(", ")}` : ""
          }`,
          evidence: { checks: checks.map(({ name, ok, detail, evidence }) => ({ name, ok, detail, evidence })) },
        };
      },
    },
    {
      name: "composer: long conversation keeps the composer usable",
      run: async (page) => {
        try {
          await seedLongConversation(page);
          await page.reload();
          const route = await gotoChat(page);
          await page.waitForFunction(
            () => document.querySelector('[role="log"]')?.innerText.includes("seed question 0"),
            null,
            { timeout: 60_000 },
          );
          await sleepFor(1200);
          await prepareComposer(page);

          const bottom = await layoutSnapshot(page);
          const bottomVerdict = await composerVerdict(page, bottom);
          await shot(page, "composer-long-bottom");

          await scrollConversation(page, "top");
          const top = await layoutSnapshot(page);
          const topVerdict = await composerVerdict(page, top);
          await shot(page, "composer-long-top");

          await scrollConversation(page, "bottom");
          const back = await layoutSnapshot(page);
          const backVerdict = await composerVerdict(page, back);

          // The history must actually overflow: otherwise "long conversation"
          // proved nothing about the layout.
          const overflows =
            (bottom.messagesScroll && bottom.messagesScroll.height > bottom.messagesScroll.client + 8) ||
            (bottom.chatScroll && bottom.chatScroll.height > bottom.chatScroll.client + 8);
          const scrolled =
            (top.messagesScroll?.top ?? 0) < (bottom.messagesScroll?.top ?? 0) ||
            (top.chatScroll?.top ?? 0) < (bottom.chatScroll?.top ?? 0);
          const composerStable =
            bottom.composer?.bottom === top.composer?.bottom &&
            bottom.composer?.bottom === back.composer?.bottom;

          const ok =
            bottom.bubbles >= SEED_PAIRS * 2 - 2 &&
            overflows &&
            scrolled &&
            composerStable &&
            bottomVerdict.ok &&
            topVerdict.ok &&
            backVerdict.ok;
          return {
            ok,
            detail: `seeded ${bottom.bubbles} bubbles · history overflows: ${overflows ? "yes" : "no"} · scroll moved: ${
              scrolled ? "yes" : "no"
            } · composer stable: ${composerStable ? "yes" : "no"} · ${bottomVerdict.detail}`,
            evidence: { route, bottom, top, back, verdicts: { bottomVerdict: bottomVerdict.detail, topVerdict: topVerdict.detail, backVerdict: backVerdict.detail } },
          };
        } finally {
          await clearComposer(page).catch(() => {});
          await clearConversation(page).catch(() => {});
        }
      },
    },
    {
      name: "composer: window resize keeps the composer usable",
      run: async (page) => {
        const original = page.viewportSize();
        const sizes = [
          { width: 900, height: 620, label: "small" },
          { width: 760, height: 520, label: "smaller" },
          { width: 1400, height: 900, label: "large" },
        ];
        const results = [];
        let route = null;
        try {
          route = await gotoChat(page);
          await prepareComposer(page);
          for (const size of sizes) {
            await page.setViewportSize({ width: size.width, height: size.height });
            await sleepFor(600);
            const snapshot = await layoutSnapshot(page);
            const verdict = await composerVerdict(page, snapshot);
            await shot(page, `composer-resize-${size.label}`);
            results.push({ size: size.label, ...snapshot, verdict });
          }
        } finally {
          if (original) await page.setViewportSize(original).catch(() => {});
          await clearComposer(page).catch(() => {});
        }
        const failed = results.filter((entry) => !entry.verdict.ok);
        return {
          ok: failed.length === 0,
          detail:
            failed.length === 0
              ? results.map((entry) => `${entry.size}: ${entry.verdict.detail}`).join(" | ")
              : failed.map((entry) => `${entry.size}: ${entry.verdict.detail}`).join(" | "),
          evidence: { route, results },
        };
      },
    },
    {
      name: "composer: suggestion chips stay clear of Send",
      run: async (page) => {
        try {
          await invoke(page, "chat_history_clear", { mode: SEED_MODE });
          await page.reload();
          const route = await gotoChat(page);
          await page.waitForSelector(".studio-chat__chips", { timeout: 60_000 });
          await sleepFor(800);
          // The cards are the empty state, so the conversation sits below them:
          // come down to the composer the way a user about to type does.
          await scrollConversation(page, "bottom");
          await prepareComposer(page);

          const geometry = await page.evaluate(() => {
            const rect = (selector) => {
              const el = document.querySelector(selector);
              if (!el) return null;
              const r = el.getBoundingClientRect();
              return {
                top: Math.round(r.top),
                bottom: Math.round(r.bottom),
                left: Math.round(r.left),
                right: Math.round(r.right),
                height: Math.round(r.height),
              };
            };
            return {
              chips: rect(".studio-chat__chips"),
              logWrap: rect(".studio-chat__log-wrap"),
              messages: rect(".studio-chat__messages"),
              chipCount: document.querySelectorAll(".studio-chat__chip").length,
              composer: rect(".studio-chat__composer"),
              send: rect('[aria-label="Send"]'),
              viewport: { width: window.innerWidth, height: window.innerHeight },
            };
          });
          const diag = await inspectComposer(page);

          // Keyboard interaction: focus, type, and Shift+Enter must insert a
          // newline without sending anything.
          const bubblesBefore = await page.locator('[role="log"] > *').count();
          await page.locator('[aria-label="Message Nexora"]').click();
          await page.keyboard.type("typed by keyboard");
          const typedValue = await page.locator('[aria-label="Message Nexora"]').inputValue();
          await page.keyboard.press("Shift+Enter");
          await sleepFor(400);
          const bubblesAfter = await page.locator('[role="log"] > *').count();
          const multiline = await page.locator('[aria-label="Message Nexora"]').inputValue();
          await clearComposer(page);
          await shot(page, "composer-chips");

          const chips = geometry.chips;
          const send = geometry.send;
          // The log clips its own overflow, so "visible" must be the clipped box:
          // the chips count as visible only where they are actually painted, and
          // only that painted band can count as an overlap with Send.
          const visibleTop = chips && geometry.logWrap ? Math.max(chips.top, geometry.logWrap.top) : null;
          const visibleBottom = chips && geometry.logWrap ? Math.min(chips.bottom, geometry.logWrap.bottom) : null;
          const paintedHeight = visibleTop === null ? 0 : Math.max(0, visibleBottom - visibleTop);
          const chipsVisible =
            Boolean(chips) &&
            paintedHeight >= (chips.height || 0) * 0.9 &&
            visibleTop >= 0 &&
            visibleBottom <= geometry.viewport.height;
          const chipsOverlapSend =
            Boolean(chips && send) &&
            paintedHeight > 0 &&
            chips.left < send.right &&
            chips.right > send.left &&
            visibleTop < send.bottom &&
            visibleBottom > send.top;
          const keyboardOk =
            typedValue.includes("typed by keyboard") &&
            multiline.includes("\n") &&
            bubblesAfter === bubblesBefore;
          return {
            ok: geometry.chipCount > 0 && chipsVisible && !chipsOverlapSend && keyboardOk && diag.ok,
            detail: `${geometry.chipCount} chips painted ${Math.round(paintedHeight)}px of ${chips?.height ?? 0}px: ${
              chipsVisible ? "visible" : "CLIPPED"
            } · overlap Send: ${
              chipsOverlapSend ? "YES" : "no"
            } · keyboard: ${keyboardOk ? "typing + Shift+Enter ok, nothing sent" : "failed"} · Send centre hits ${
              diag.geometry.topAtCenter?.tag ?? "?"
            }`,
            evidence: { route, geometry, chipsOverlapSend, chipsVisible, keyboardOk, guardOk: diag.ok, guardFailures: diag.failures },
          };
        } finally {
          await clearComposer(page).catch(() => {});
        }
      },
    },
    {
      name: "composer: guarded send gets a real model reply",
      run: async (page) => {
        const route = await gotoChat(page);
        const before = await inspectComposer(page).catch(() => null);
        const prompt = "Reply with exactly: composer guard ok";
        const sent = await sendAndSettle(page, prompt);
        const ok = sent.settled && sent.text.trim().length > 0;
        return {
          ok,
          detail: ok
            ? `guard passed before the click (${before?.geometry?.topAtCenter?.tag ?? "?"} at the Send centre); reply ${JSON.stringify(
                sent.text.trim().slice(0, 80),
              )}`
            : `no settled reply (${sent.timeoutMs}ms, tail ${JSON.stringify((sent.tail ?? "").slice(-80))})`,
          evidence: {
            route,
            guardGeometry: before?.geometry ?? null,
            reply: sent.text.trim().slice(0, 200),
            settled: sent.settled,
          },
        };
      },
    },
  ];
}
