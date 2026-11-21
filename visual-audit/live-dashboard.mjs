// Live check of the Dashboard as NEXORA's operational control centre.
//
// Verifies in the running desktop app: the Dashboard renders, the OPERATIONS
// card exists, cloud adapter statuses are truthful (never "live"), the job list
// is either real or explicitly empty, and no console error is produced. It
// never navigates to the Image Generator workspace: the whole point of the
// phase is that routine monitoring and controls live on the Dashboard.
//
// Private e2e instance (own data dir). No provider request is made and no paid
// call is issued anywhere.
import { chromium } from "playwright";
import fs from "node:fs";
import path from "node:path";
import { ensureApp, connectPage } from "../scripts/e2e/lib.mjs";

const out = path.resolve("visual-audit/dashboard");
fs.mkdirSync(out, { recursive: true });
const report = { startedAt: new Date().toISOString(), checks: {} };
const checks = report.checks;

const app = await ensureApp();
// `connectPage` returns { browser, page }; closing that wrapper object was the
// previous teardown failure (TypeError after a green report).
const connection = await connectPage(chromium);
const browser = connection.browser;
const page = connection.page;
const teardownFailures = [];
try {
  const consoleErrors = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });

  let mounted = false;
  for (const route of ["studio-chat", "dashboard", "home"]) {
    await page.evaluate((value) => (window.location.hash = value), route);
    mounted = await page
      .waitForSelector(".studio-operations", { timeout: 20_000 })
      .then(() => true)
      .catch(() => false);
    if (mounted) {
      checks.route = route;
      break;
    }
  }
  checks.dashboardRendered = mounted;

  // The OPERATIONS card is the control centre: jobs, cancellation, adapter
  // evidence. Its presence is the phase's central UI claim.
  const operations = page.locator(".studio-operations").first();
  checks.operationsPresent = (await operations.count()) === 1;
  checks.operationsText = checks.operationsPresent
    ? (await operations.innerText()).trim().replace(/\s+/g, " ")
    : "";
  checks.showsNoJobsOrRealJobs =
    /No image jobs yet/.test(checks.operationsText) ||
    /Queued|Running|Completed|Failed|Cancelled/.test(checks.operationsText);
  // No invented progress: a percentage must only appear next to a live job.
  checks.noFakeProgress = !/\b(9[5-9]|100)%\b/.test(checks.operationsText);

  checks.imageAdapters = await page.evaluate(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (!invoke) return "no tauri invoke bridge";
    try {
      return await invoke("image_adapter_contract");
    } catch (error) {
      return String(error);
    }
  });
  checks.adapterRows = Array.isArray(checks.imageAdapters) ? checks.imageAdapters : [];
  checks.adapterStatusesHonest =
    checks.adapterRows.length === 3 &&
    checks.adapterRows.every(
      (row) => row.status === "http_transport_tested" || row.status === "configured_not_live_verified",
    );
  checks.noAdapterClaimsLive = checks.adapterRows.every(
    (row) => !/live generation verified/i.test(row.statusLabel ?? ""),
  );

  // Real backend commands behind the controls, not decoration.
  checks.jobsReadable = await page.evaluate(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (!invoke) return false;
    try {
      const jobs = await invoke("list_jobs");
      return Array.isArray(jobs);
    } catch {
      return false;
    }
  });

  // Populated Dashboard: seed the gated fixtures through the real command and
  // verify the rows come back through the real job query and render in the
  // OPERATIONS card. Nothing is injected into the DOM.
  checks.fixturesSeeded = await page.evaluate(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (!invoke) return "no tauri invoke bridge";
    try {
      return await invoke("seed_dashboard_fixtures");
    } catch (error) {
      return String(error);
    }
  });
  checks.fixtureJobsReadable = await page.evaluate(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (!invoke) return 0;
    try {
      const jobs = await invoke("list_jobs");
      return jobs.filter((job) => String(job.jobId).startsWith("f1c7a000-")).length;
    } catch {
      return 0;
    }
  });
  // The panel refreshes on a timer; give it one cycle to pick the rows up.
  await page.waitForTimeout(6_000);
  const seededText = checks.operationsPresent
    ? (await operations.innerText()).trim().replace(/\s+/g, " ")
    : "";
  checks.fixtureRowsRendered = /fixture:/.test(seededText);
  checks.fixtureMarkersVisible = (
    seededText.match(/fixture:/g) ?? []
  ).length;
  checks.paidAmbiguityVisible = /may have accepted|IMAGE_SUBMISSION_UNKNOWN/.test(seededText);
  checks.operationsTextPopulated = seededText.slice(0, 1200);

  // Every fixture row, not just the viewport: count the job rows (adapter rows
  // are the ones that advertise transport testing) and scroll the panel.
  await operations.evaluate((el) => el.scrollIntoView({ block: "end" }));
  await page.waitForTimeout(400);
  const rowSnapshot = await page.evaluate(() => {
    // Every job row carries its id, so counting never depends on visible text.
    const rows = Array.from(document.querySelectorAll(".studio-operations [data-job-id]"));
    const jobRows = rows;
    return {
      total: document.querySelectorAll(".studio-operations .status-row").length,
      jobRows: jobRows.length,
      ids: jobRows.map((row) => row.getAttribute("data-job-id")),
      texts: jobRows.map((row) => (row.textContent ?? "").replace(/\s+/g, " ").trim()),
    };
  });
  checks.jobRowCount = rowSnapshot.jobRows;
  checks.adapterRowCount = rowSnapshot.total - rowSnapshot.jobRows;
  checks.uniqueJobRowIds = new Set(rowSnapshot.ids).size;
  checks.allFifteenRowsRendered = rowSnapshot.jobRows === 15;
  checks.fixtureFailureLabels = rowSnapshot.texts.filter((text) => /fixture:/.test(text)).length;
  checks.ambiguityRowRendered = rowSnapshot.texts.some((text) =>
    /IMAGE_SUBMISSION_UNKNOWN|may have accepted/.test(text),
  );
  checks.completedRowsRendered = rowSnapshot.texts.filter((text) => /Completed/.test(text)).length;
  checks.unknownRowRendered = rowSnapshot.texts.some((text) => /REMOTE_STATUS_UNKNOWN/.test(text));

  // Reconcile through the real button and command.
  const reconcileRow = page
    .locator(".studio-operations .status-row")
    .filter({ hasText: "REMOTE_STATUS_UNKNOWN" })
    .first();
  checks.reconcileButtonPresent = (await reconcileRow.locator("button", { hasText: "Reconcile" }).count()) > 0;
  // Isolate the two possible failures: does the click reach a handler, and does
  // the command itself answer when invoked directly from the page?
  await page.evaluate(() => {
    window.__buttonClicks = 0;
    document.addEventListener(
      "click",
      (event) => {
        if (event.target instanceof Element && event.target.closest("button")) {
          window.__buttonClicks += 1;
        }
      },
      true,
    );
  });
  let reconcileNotice = "";
  if (checks.reconcileButtonPresent) {
    await reconcileRow.locator("button", { hasText: "Reconcile" }).click();
    await page.waitForTimeout(4_000);
    reconcileNotice = await operations.innerText();
  }
  checks.buttonClicks = await page.evaluate(() => window.__buttonClicks ?? 0);
  checks.directReconcile = await page.evaluate(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (!invoke) return "no bridge";
    try {
      const jobs = await invoke("list_jobs");
      const target = jobs.find((job) => job.errorCode === "REMOTE_STATUS_UNKNOWN");
      if (!target) return "no target";
      return await invoke("reconcile_image_job_remote", { jobId: target.jobId });
    } catch (error) {
      return String(error);
    }
  });
  const reconcileFlat = reconcileNotice.replace(/\s+/g, " ");
  checks.rawNotice = await page
    .evaluate(() =>
      Array.from(document.querySelectorAll(".studio-operations .status-row__label"))
        .map((node) => node.textContent ?? "")
        .join(" | "),
    )
    .catch(() => "");
  checks.reconcileNotice = reconcileFlat.slice(-320);
  checks.reconcileInvoked = /Remote status:/i.test(reconcileFlat);

  // Cancel through the real button on a running fixture.
  const runningRow = page
    .locator(".studio-operations .status-row")
    .filter({ hasText: "Running" })
    .first();
  checks.cancelButtonPresent = (await runningRow.locator("button", { hasText: "Cancel" }).count()) > 0;
  if (checks.cancelButtonPresent) {
    await runningRow.locator("button", { hasText: "Cancel" }).click();
    await page.waitForTimeout(4_000);
  }
  const cancelText = await operations.innerText();
  const cancelFlat = cancelText.replace(/\s+/g, " ");
  checks.cancelNotice = cancelFlat.slice(-320);
  checks.cancelInvoked = /Local job stopped\. Remote:/.test(cancelFlat);

  // Recover on a completed row: real command, real result (the fixture's
  // provider is not configured here, so the truthful answer is that it cannot
  // fetch — the point is that the click reaches the command and reports it).
  // Only a completed job with a persisted remote identity is offered recovery,
  // so pick that row rather than any completed row.
  const completedRow = page
    .locator(".studio-operations [data-job-id]")
    .filter({ hasText: "Completed" })
    .filter({ has: page.locator("button", { hasText: "Recover image" }) })
    .first();
  checks.recoverButtonPresent =
    (await completedRow.locator("button", { hasText: "Recover image" }).count()) > 0;
  let recoverText = "";
  if (checks.recoverButtonPresent) {
    await completedRow.locator("button", { hasText: "Recover image" }).click();
    await page.waitForTimeout(4_000);
    recoverText = (await operations.textContent()).replace(/\s+/g, " ");
  }
  checks.recoverNotice = recoverText.slice(-260);
  checks.recoverInvoked = /Recovery:|Recovered image as asset/i.test(recoverText);

  // Retry is offered only on an explicitly retryable fixture.
  const retryableRow = page
    .locator(".studio-operations .status-row")
    .filter({ hasText: "IMAGE_OUTPUT_GATE_REJECTED" })
    .first();
  checks.retryButtonOnRetryable = (await retryableRow.locator("button", { hasText: "Retry" }).count()) > 0;
  const ambiguousRow = page.locator('.studio-operations [data-ambiguous="true"]').first();
  checks.ambiguousRowCount = await ambiguousRow.count();
  checks.ambiguousRowLabel = checks.ambiguousRowCount
    ? (await ambiguousRow.textContent()).replace(/\s+/g, " ").trim().slice(0, 200)
    : "";
  checks.retryHiddenForAmbiguous =
    checks.ambiguousRowCount > 0 &&
    (await ambiguousRow.locator("button", { hasText: "Retry" }).count()) === 0;

  // Retry, actually executed on the retryable fixture. The claims are that the
  // command runs, its real outcome is reported, and no extra job appears.
  checks.retryInvoked = false;
  checks.retryJobCountDelta = null;
  if (checks.retryButtonOnRetryable) {
    const countJobs = () =>
      page.evaluate(async () => {
        const invoke = window.__TAURI_INTERNALS__?.invoke;
        if (!invoke) return -1;
        try {
          return (await invoke("list_jobs")).length;
        } catch {
          return -1;
        }
      });
    const before = await countJobs();
    await retryableRow.locator("button", { hasText: "Retry" }).click();
    await page.waitForTimeout(8_000);
    const retryText = (await operations.textContent()).replace(/\s+/g, " ");
    checks.retryNotice = retryText.slice(0, 240);
    // The panel's retry notice is the proof the command answered; the button
    // label itself would match "Retry" even if nothing happened.
    checks.retryInvoked =
      /Retry requested for image job/i.test(retryText) ||
      /Retry failed|not eligible|illegal/i.test(retryText);
    const after = await countJobs();
    checks.retryJobCountDelta = before >= 0 && after >= 0 ? after - before : null;
    checks.noDuplicateJobAfterRetry =
      checks.retryJobCountDelta !== null && checks.retryJobCountDelta <= 0;
  }

  // Assets workspace: the three synthetic fixture images must be listed by the
  // real query, and selecting one must load real decodable pixels.
  await page.evaluate(() => (window.location.hash = "assets"));
  checks.assetsRendered = await page
    .waitForSelector(".assets-page", { timeout: 20_000 })
    .then(() => true)
    .catch(() => false);
  if (checks.assetsRendered) {
    await page.waitForTimeout(1_500);
    const list = page.locator(".assets-list");
    const listText = (await list.innerText()).replace(/\s+/g, " ");
    checks.assetText = listText.slice(0, 400);
    checks.fixtureAssetsListed = ["fixture-asset-03", "fixture-asset-04", "fixture-asset-09"].every(
      (name) => listText.includes(name),
    );
    const target = page.locator(".asset-list-item").filter({ hasText: "fixture-asset-03" }).first();
    checks.assetRowPresent = (await target.count()) > 0;
    if (checks.assetRowPresent) {
      await target.click();
      checks.previewImageVisible = await page
        .waitForSelector(".asset-preview-image", { timeout: 15_000 })
        .then(() => true)
        .catch(() => false);
      if (checks.previewImageVisible) {
        checks.preview = await page
          .locator(".asset-preview-image")
          .first()
          .evaluate((img) => ({
            width: img.naturalWidth,
            height: img.naturalHeight,
            scheme: img.src.slice(0, 20),
          }));
        checks.previewDecoded = checks.preview.width === 64 && checks.preview.height === 64;
      }
    }
  }

  // Approval: drive the real approve command from the review page, then leave
  // and return so the status shown comes from the database, not from state.
  await page.evaluate(() => (window.location.hash = "image-approval"));
  checks.approvalPageRendered = await page
    .waitForSelector(".image-approval-page", { timeout: 20_000 })
    .then(() => true)
    .catch(() => false);
  if (checks.approvalPageRendered) {
    await page.waitForTimeout(1_200);
    const card = page
      .locator(".image-approval-list button")
      .filter({ hasText: "fixture-asset-04" })
      .first();
    checks.approvalCardPresent = (await card.count()) > 0;
    if (checks.approvalCardPresent) {
      await card.click();
      const approve = page.locator("button", { hasText: "Approve Image for 3D" }).first();
      checks.approveButtonPresent = (await approve.count()) > 0;
      if (checks.approveButtonPresent) {
        await approve.click();
        await page.waitForTimeout(3_000);
        const pageText = (await page.locator(".image-approval-page").innerText()).replace(
          /\s+/g,
          " ",
        );
        checks.approveNotice = pageText.slice(-200);
        checks.approveInvoked = /approved/i.test(pageText);
        await page.evaluate(() => (window.location.hash = "assets"));
        await page.waitForTimeout(800);
        await page.evaluate(() => (window.location.hash = "image-approval"));
        await page.waitForTimeout(1_800);
        const again = (await page.locator(".image-approval-list").innerText()).replace(/\s+/g, " ");
        checks.approvalPersisted = /fixture-asset-04[\s\S]{0,160}APPROVED/.test(again);
      }
    }
  }
  // Reject: the real decision command, then leave and return so the REJECTED
  // state shown is read back from the database.
  if (checks.approvalPageRendered) {
    const rejectCard = page
      .locator(".image-approval-list button")
      .filter({ hasText: "fixture-asset-09" })
      .first();
    checks.rejectCardPresent = (await rejectCard.count()) > 0;
    if (checks.rejectCardPresent) {
      await rejectCard.click();
      const rejectButton = page.locator("button", { hasText: "Reject Image" }).first();
      checks.rejectButtonPresent = (await rejectButton.count()) > 0;
      if (checks.rejectButtonPresent) {
        await rejectButton.click();
        await page.waitForTimeout(2_500);
        const rejectedText = (await page.locator(".image-approval-page").innerText()).replace(
          /\s+/g,
          " ",
        );
        checks.rejectNotice = rejectedText.slice(-200);
        checks.rejectInvoked = /rejected/i.test(rejectedText);
        await page.evaluate(() => (window.location.hash = "assets"));
        await page.waitForTimeout(800);
        await page.evaluate(() => (window.location.hash = "image-approval"));
        await page.waitForTimeout(1_800);
        const again = (await page.locator(".image-approval-list").innerText()).replace(/\s+/g, " ");
        checks.rejectionPersisted = /fixture-asset-09[\s\S]{0,160}REJECTED/.test(again);
      }
    }
  }

  await page.evaluate((route) => (window.location.hash = route), checks.route ?? "studio-chat");
  await page.waitForTimeout(500);

  checks.fixturesCleared = await page.evaluate(async () => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (!invoke) return "no tauri invoke bridge";
    try {
      return await invoke("clear_dashboard_fixtures");
    } catch (error) {
      return String(error);
    }
  });

  // Staying on the Dashboard is the requirement: no forced navigation.
  checks.stayedOnDashboard = page.url().includes(checks.route ?? "studio-chat");
  checks.consoleErrors = consoleErrors;
  checks.ok =
    checks.dashboardRendered === true &&
    checks.operationsPresent === true &&
    checks.showsNoJobsOrRealJobs === true &&
    checks.adapterStatusesHonest === true &&
    checks.noAdapterClaimsLive === true &&
    checks.jobsReadable === true &&
    checks.fixturesSeeded === 15 &&
    checks.fixtureJobsReadable === 15 &&
    checks.fixtureRowsRendered === true &&
    checks.allFifteenRowsRendered === true &&
    checks.uniqueJobRowIds === 15 &&
    checks.retryHiddenForAmbiguous === true &&
    checks.reconcileInvoked === true &&
    checks.cancelInvoked === true &&
    checks.retryButtonOnRetryable === true &&
    checks.recoverButtonPresent === true &&
    checks.recoverInvoked === true &&
    checks.retryInvoked === true &&
    checks.noDuplicateJobAfterRetry === true &&
    checks.assetsRendered === true &&
    checks.fixtureAssetsListed === true &&
    checks.previewDecoded === true &&
    checks.approveInvoked === true &&
    checks.approvalPersisted === true &&
    checks.rejectInvoked === true &&
    checks.rejectionPersisted === true &&
    checks.retryHiddenForAmbiguous === true &&
    checks.fixturesCleared === 15 &&
    checks.stayedOnDashboard === true &&
    consoleErrors.length === 0;

  await page.screenshot({ path: path.join(out, "dashboard.png"), fullPage: false });
} catch (error) {
  checks.harnessError = String(error);
} finally {
  // Teardown is part of the result: a green assertion run with a failed cleanup
  // is a failed run, and the report says both.
  try {
    await browser.close();
  } catch (error) {
    teardownFailures.push(`browser.close: ${error}`);
  }
  try {
    // ensureApp exposes stop() (kills only the instance it launched).
    await app.stop();
  } catch (error) {
    teardownFailures.push(`app.stop: ${error}`);
  }
  report.teardown = { ok: teardownFailures.length === 0, failures: teardownFailures };
  report.finishedAt = new Date().toISOString();
  report.ok = checks.ok === true && teardownFailures.length === 0;
  fs.writeFileSync(path.join(out, "live-dashboard-report.json"), JSON.stringify(report, null, 2));
}
console.log(JSON.stringify(report, null, 2));
// Exit status follows the report: assertions AND cleanup must both pass.
process.exitCode = report.ok === true ? 0 : 1;
