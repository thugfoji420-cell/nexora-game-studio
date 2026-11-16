import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { FixEscalationCard, RecheckSummaryCard, WorkStepRow } from "./StudioChatPage";
import type { SelfFixCheck, WorkStep } from "./StudioChatPage";
import { codeAgentStepRow } from "../services/codeAgent";

describe("RecheckSummaryCard (green/red re-check summary in chat)", () => {
  const allGreen: SelfFixCheck[] = [
    { label: "Build", checkCommand: "npm run build", ok: true },
    { label: "Test", checkCommand: "npm test", ok: true },
  ];

  it("renders a finished all-green round green, with one ✅ row per check", () => {
    const html = renderToStaticMarkup(<RecheckSummaryCard checks={allGreen} />);
    expect(html).toContain("studio-chat-card__recheck--green");
    expect(html).toContain("Re-check summary");
    expect(html).toContain("all green");
    expect((html.match(/✅/g) ?? []).length).toBe(2);
    expect(html).not.toContain("❌");
  });

  it("renders a mixed round red, with the failed check's evidence inline", () => {
    const html = renderToStaticMarkup(
      <RecheckSummaryCard
        checks={[
          { label: "Build", checkCommand: "npm run build", ok: true },
          { label: "Lint", checkCommand: "npm run lint", ok: false, failure: "2 warnings" },
        ]}
      />,
    );
    expect(html).toContain("studio-chat-card__recheck--red");
    expect(html).toContain("1 still red");
    expect(html).toContain("❌");
    expect(html).toContain("Lint");
    expect(html).toContain("2 warnings");
  });

  it("says so plainly when a round recorded no checks at all", () => {
    const html = renderToStaticMarkup(<RecheckSummaryCard checks={[]} />);
    expect(html).toContain("no checks recorded");
  });
});

describe("FixEscalationCard (budget ran out: latest evidence + next steps)", () => {
  it("shows the latest failure evidence per red check and the next steps", () => {
    const html = renderToStaticMarkup(
      <FixEscalationCard
        checks={[
          { label: "Build", checkCommand: "npm run build", ok: true },
          {
            label: "Test",
            checkCommand: "npm test",
            ok: false,
            failure: "2 tests failed\nassertion X",
          },
        ]}
        rollback={{ sha: "abcdef1234567890", label: "self-fix \u2014 Test" }}
      />,
    );
    expect(html).toContain("the fix budget ran out");
    expect(html).toContain("Latest failure evidence \u2014 Test (npm test)");
    expect(html).toContain("2 tests failed");
    expect(html).toContain("What to do next");
    expect(html).toContain("abcdef12");
    expect(html).toContain("Fix with code agent");
    // Green checks get no evidence block.
    expect(html).not.toContain("Latest failure evidence \u2014 Build");
  });

  it("keeps the steps honest for a repo that opted out of self-editing", () => {
    const html = renderToStaticMarkup(
      <FixEscalationCard
        checks={[
          { label: "Lint", checkCommand: "npm run lint", ok: false, failure: "2 warnings" },
        ]}
        canFix={false}
      />,
    );
    expect(html).not.toContain("Fix with code agent");
    expect(html).toContain("allow self-editing in Settings");
    expect(html).not.toContain("Roll back"); // no checkpoint passed
  });
});

describe("WorkStepRow (code-agent run history)", () => {
  const stepFor = (
    intent: string,
    summary: string,
    durationMs: number,
    status: WorkStep["status"] = "done",
  ): WorkStep => ({ id: "step-1", icon: "read", ...codeAgentStepRow({ intent, summary, durationMs }), status });

  it("renders a repair step with the friendly label and an explanatory tooltip", () => {
    const html = renderToStaticMarkup(
      <WorkStepRow step={stepFor("repair", "Unparseable model reply — repair retry 1/2", 1450)} />,
    );
    expect(html).toContain("Repairing model output (1450 ms)");
    expect(html).not.toContain("Unparseable model reply — repair retry 1/2 (1450 ms)");
    expect(html).toContain('title="');
    expect(html).toContain("readable tool call");
    expect(html).toContain("re-asked");
  });

  it("leaves a normal step on its audited summary and gives it no tooltip", () => {
    const html = renderToStaticMarkup(
      <WorkStepRow step={stepFor("write_files", "Wrote CarController.cs", 320)} />,
    );
    expect(html).toContain("Wrote CarController.cs (320 ms)");
    expect(html).not.toContain("title=");
  });
});
