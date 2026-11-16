import { describe, expect, it } from "vitest";
import { escapeXml, renderJUnit } from "./junit.mjs";

const parse = (xml) => {
  // Cheap structural checks without an XML dependency: the runner is
  // dependency-free, and the shapes CI cares about are flat.
  expect(xml.startsWith('<?xml version="1.0" encoding="UTF-8"?>')).toBe(true);
  const suite = xml.match(/<testsuite ([^>]*)>/);
  const attrs = Object.fromEntries(
    [...(suite?.[1] ?? "").matchAll(/(\w+)="([^"]*)"/g)].map(([, key, value]) => [key, value]),
  );
  return attrs;
};

describe("renderJUnit", () => {
  it("counts passes, failures and skips in the suite summary", () => {
    const xml = renderJUnit(
      [
        { name: "boot: dashboard renders", ok: true, durationMs: 1200 },
        { name: "providers: REA badge", ok: false, detail: "not found", durationMs: 500 },
        { name: "milestone: code agent", ok: false, detail: "skipped (--fast)", skipped: true },
      ],
      { startedAtMs: Date.parse("2026-10-23T12:00:00Z") },
    );

    const attrs = parse(xml);
    expect(attrs.tests).toBe("3");
    expect(attrs.failures).toBe("1");
    expect(attrs.skipped).toBe("1");
    expect(attrs.time).toBe("1.700");
    expect(attrs.timestamp).toBe("2026-10-23T12:00:00.000Z");
    expect(attrs.name).toBe("nexora e2e");
  });

  it("renders each verdict as its own element, never as a silent pass", () => {
    const xml = renderJUnit([
      { name: "passes", ok: true },
      { name: "fails", ok: false, detail: "no asset card within 5 min" },
      { name: "skips", ok: false, skipped: true, detail: "no Nexora app available (CDP refused)" },
    ]);

    // A pass carries no child element at all.
    expect(xml).toContain('<testcase name="passes" classname="nexora e2e" time="0.000"/>');
    // A failure quotes the stage detail CI should show.
    expect(xml).toContain("<failure message=\"no asset card within 5 min\">");
    // A skip is a <skipped>, so CI cannot read it as a green run.
    expect(xml).toContain('<skipped message="no Nexora app available (CDP refused)"/>');
    expect(xml.match(/<skipped/g)).toHaveLength(1);
    expect(xml.match(/<failure/g)).toHaveLength(1);
  });

  it("escapes XML-special characters so the report always parses", () => {
    const xml = renderJUnit([
      {
        name: 'chat: "image kaise generate karein?" <a&b>',
        ok: false,
        detail: `detail with <tag>, & ampersand, 'quotes' and "double"`,
      },
    ]);
    expect(xml).toContain("&quot;image kaise generate karein?&quot; &lt;a&amp;b&gt;");
    expect(xml).toContain("&lt;tag&gt;");
    expect(xml).toContain("&amp; ampersand");
    expect(xml).toContain("&apos;quotes&apos;");
    // No raw specials survive outside of the markup itself.
    expect(xml).not.toContain("<a&b>");
  });

  it("drops control characters (ANSI colour, truncated output) instead of breaking", () => {
    const xml = renderJUnit([
      { name: "fails", ok: false, detail: "\u001b[31mred\u001b[0m and \u0000nul and \u0007bell" },
    ]);
    expect(xml).toContain("red");
    expect(xml).toContain("nul");
    expect(xml).not.toMatch(/[\u0000-\u0008\u000B\u000C\u000E-\u001F]/);
    // The escape sequence's own "[" remains as inert text.
    expect(xml).toContain("[31m");
  });

  it("keeps a clean report for an empty result set", () => {
    const xml = renderJUnit([], { suiteName: "nexora e2e" });
    expect(parse(xml).tests).toBe("0");
    expect(xml).toContain("</testsuite>");
    expect(xml).not.toContain("<testcase");
  });
});

describe("escapeXml", () => {
  it("escapes the five XML entities and tolerates nullish input", () => {
    expect(escapeXml(`<&>"'`)).toBe("&lt;&amp;&gt;&quot;&apos;");
    expect(escapeXml(undefined)).toBe("");
    expect(escapeXml(null)).toBe("");
  });
});
