// One-shot CDP diagnostic: what is the app doing right now?
import { chromium } from "playwright-core";

const browser = await chromium.connectOverCDP("http://127.0.0.1:9222");
const page = browser.contexts()[0].pages()[0];
const state = await page.evaluate(() => {
  const sendBtn = document.querySelector('[aria-label="Send"]');
  const logs = [...document.querySelectorAll('[role="log"]')].map((l) => ({
    ariaBusy: l.getAttribute("aria-busy"),
    text: (l.innerText || "").slice(-600),
  }));
  const dialogs = [...document.querySelectorAll('[role="dialog"],[role="alertdialog"]')].map((d) =>
    (d.innerText || "").slice(0, 300),
  );
  return {
    sendDisabled: sendBtn ? sendBtn.disabled : null,
    url: location.hash,
    bodyTail: (document.body.innerText || "").slice(-800),
    logs,
    dialogs,
  };
});
console.log(JSON.stringify(state, null, 2));
await page.screenshot({ path: "test-results/fresh-install/diag-now.png" });
await browser.close();
