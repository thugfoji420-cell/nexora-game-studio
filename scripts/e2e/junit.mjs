// JUnit XML for the E2E runner, so CI can consume the suite's results.
//
// The runner drives the installed desktop app over playwright-core and carries
// no test framework of its own, so the report CI needs is rendered here rather
// than by pulling in a reporter package. One <testcase> per suite stage:
// passed → bare element, failed → <failure> with the check's detail, not run in
// this environment (no app, or --fast) → <skipped>, which CI renders as a
// yellow skip instead of a green pass.

/** XML-escape a value. Control characters are stripped: a truncated log line
 *  carrying an ANSI escape must never make the whole report unparseable. */
export function escapeXml(value) {
  return String(value ?? "")
    .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F]/g, "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

const seconds = (ms) => (Number.isFinite(ms) && ms > 0 ? ms / 1000 : 0).toFixed(3);

/**
 * Render a JUnit report for one E2E run.
 *
 * @param {{name: string, ok: boolean, detail?: string, skipped?: boolean, durationMs?: number}[]} results
 * @param {{suiteName?: string, startedAtMs?: number}} [options]
 */
export function renderJUnit(results, { suiteName = "nexora e2e", startedAtMs } = {}) {
  const failures = results.filter((result) => !result.ok && !result.skipped).length;
  const skipped = results.filter((result) => result.skipped).length;
  const totalSeconds = seconds(results.reduce((sum, result) => sum + (result.durationMs ?? 0), 0));
  const timestamp = new Date(startedAtMs ?? Date.now()).toISOString();

  const cases = results.map((result) => {
    const name = escapeXml(result.name);
    const className = escapeXml(suiteName);
    const time = seconds(result.durationMs);
    if (result.skipped) {
      return (
        `    <testcase name="${name}" classname="${className}" time="${time}">\n` +
        `      <skipped message="${escapeXml(result.detail || "skipped")}"/>\n` +
        `    </testcase>`
      );
    }
    if (result.ok) {
      return `    <testcase name="${name}" classname="${className}" time="${time}"/>`;
    }
    const detail = escapeXml(result.detail || "check failed");
    return (
      `    <testcase name="${name}" classname="${className}" time="${time}">\n` +
      `      <failure message="${detail}">${detail}</failure>\n` +
      `    </testcase>`
    );
  });

  return (
    `<?xml version="1.0" encoding="UTF-8"?>\n` +
    `<testsuites tests="${results.length}" failures="${failures}" skipped="${skipped}" time="${totalSeconds}">\n` +
    `  <testsuite name="${escapeXml(suiteName)}" tests="${results.length}" failures="${failures}" skipped="${skipped}" time="${totalSeconds}" timestamp="${timestamp}">\n` +
    `${cases.join("\n")}${cases.length ? "\n" : ""}` +
    `  </testsuite>\n` +
    `</testsuites>\n`
  );
}
