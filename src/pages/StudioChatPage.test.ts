import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import {
  StudioChatPage,
  caretOnFirstLine,
  caretOnLastLine,
  CHAT_LOG_LINE_STEP_PX,
  chatLogScrollTop,
  chatScrollThumb,
  composerBoxFor,
  composerHistoryStep,
  busyStageLine,
  cardJobId,
  cardJobLine,
  CLASSIFY_STAGE,
  dequeueChatPrompt,
  enqueueChatPrompt,
  PLAN_ETA_SECONDS,
  COMPOSER_MAX_HEIGHT_PX,
  blenderJobCommand,
  composeImagePrompt,
  stepBarPercent,
  stepBarShimmer,
  FILE_CITATION_MARKER,
  formatFileCitations,
  invokeChatGuarded,
  imageJobCommand,
  isLocalEngineTransportError,
  isTypingTarget,
  needsPlanning,
  mentionsProjectFiles,
  model3dJobCommand,
  parseGeneratedFiles,
  reconcileCardWithJob,
  checksBadgeLine,
  checkDetail,
  codeFailureHint,
  failureText,
  nextSelfFixPass,
  recheckSummary,
  selfFixTask,
  unityStaleHint,
  SELF_FIX_MAX_AUTO_PASSES,
  SELF_FIX_RETRY_TASK_PREFIX,
  shouldAutoSelfFix,
  SELF_FIX_MAX_ATTEMPTS,
  SELF_FIX_TASK_PREFIX,
  fixNextSteps,
  overallStepProgress,
  workDoneCount,
  presentImageJobFailure,
  stripFileCitations,
  videoJobCommand,
} from "./StudioChatPage";
import type { JobInfo } from "../types/core";

describe("fast path (a conversational turn skips the planner call)", () => {
  it("plans only when the message asks for work", () => {
    for (const text of [
      "make a neon sports car concept art only",
      "neon car ki image banao",
      "fix the player controller script",
      "create a 3d asset of a car",
      "video bana do",
    ]) {
      expect(needsPlanning(text), text).toBe(true);
    }
    // A question that merely names a medium is still a question: it can only be
    // chat, so paying a planner call for it just delays the answer.
    for (const text of [
      "kya tum video bana sakte ho?",
      "can you make images?",
      "how do I set up a Unity project for my assets?",
    ]) {
      expect(needsPlanning(text), text).toBe(false);
    }
    // Questions are answered on the first model call; the planner could only say
    // "chat" after spending up to 25 s of it.
    for (const text of [
      "mujhy aap ki help chahiye",
      "tum kaise ho?",
      "what can you do for me",
      "tell me something interesting",
    ]) {
      expect(needsPlanning(text), text).toBe(false);
    }
  });

  it("reads the project only for a code-shaped question", () => {
    expect(mentionsProjectFiles("PlayerController.cs me jump kahan hai?"))
      .toBe(true);
    expect(mentionsProjectFiles("is project me kitne scripts hain")).toBe(true);
    expect(mentionsProjectFiles("ye error kyun aa raha hai, line 42")).toBe(true);
    // No files named, no file call and no picker call.
    expect(mentionsProjectFiles("tum kaise ho?")
    ).toBe(false);
    expect(mentionsProjectFiles("thanks, that helped")).toBe(false);
  });
});

describe("composeImagePrompt (short raw requests need a full-frame tail)", () => {
  it("appends composition and quality tags to short requests", () => {
    expect(composeImagePrompt("an image of soport car", "standard")).toBe(
      "an image of soport car, full view, entire subject in frame, sharp focus, highly detailed",
    );
  });

  it("leaves polished long prompts untouched", () => {
    const polished =
      "A sleek, modern sports car with a neon blue exterior and a dynamic, high-performance design, studio lighting, cinematic reflections, --ar 16:9";
    expect(composeImagePrompt(polished, "high")).toBe(polished);
  });

  it("keeps draft prompts raw and normalizes whitespace", () => {
    expect(composeImagePrompt("  a   speedy car ", "draft")).toBe("a speedy car");
  });
});

const reply = (content: string) => ({
  content,
  model: "gemini-3.8-flash",
  provider: "gemini",
  tokensUsed: 10,
  finishReason: "STOP",
});

describe("codeFailureHint (blame the right stack)", () => {
  const local404 =
    "Local runtime error (404 Not Found): {\"error\":{\"message\":\"model 'qwen2.5-coder:14b' not found\",\"type\":\"not_found_error\"}}";

  it("tells a local user to install the model, naming it — not to retry Gemini", () => {
    const hint = codeFailureHint(local404);
    expect(hint).toContain("ollama pull qwen2.5-coder:14b");
    expect(hint).toContain("local runtime");
    expect(hint).not.toContain("Gemini");
    expect(hint).not.toContain("503");
  });

  it("keeps the cloud hint for quota/503 failures", () => {
    const hint = codeFailureHint("Provider error (503): try again");
    expect(hint).toContain("503");
    expect(hint).toContain("AI Settings");
  });

  it("falls back to the generic hint for anything else", () => {
    const hint = codeFailureHint("the model returned an empty file");
    expect(hint).toContain("AI Settings");
    expect(hint).not.toContain("Gemini");
  });
});

describe("self-coding maintenance loop helpers", () => {
  const base = {
    command: "npm test",
    stdout: "2 tests failed",
    stderr: "",
    truncated: false,
    durationMs: 9000,
    timedOut: false,
    spawnError: null,
    exitCode: 1,
  };

  it("keeps only the tail of a failed command's output as fix evidence", () => {
    expect(failureText(base)).toBe("2 tests failed");
    expect(failureText({ ...base, spawnError: "not found", stdout: "" })).toBe(
      "spawn failed — not found",
    );
    const huge = "x".repeat(9000);
    const text = failureText({ ...base, stdout: huge });
    expect(text.length).toBe(4000);
    expect(text.endsWith("x")).toBe(true);
  });

  it("builds a fix task that names every red check with its evidence", () => {
    const task = selfFixTask(
      [
        { label: "Test", checkCommand: "npm test", ok: false, failure: "1 failing" },
        { label: "Lint", checkCommand: "npm run lint", ok: false },
      ],
      2,
    );
    // Rust's self-fix watch recognizes fix runs by this exact prefix.
    expect(task.startsWith(`${SELF_FIX_TASK_PREFIX} (attempt`)).toBe(true);
    expect(SELF_FIX_TASK_PREFIX).toBe("Maintenance self-fix");
    expect(task).toContain("Maintenance self-fix (attempt 2)");
    expect(task).toContain("### Test (command: npm test)");
    expect(task).toContain("1 failing");
    expect(task).toContain("### Lint (command: npm run lint)");
    expect(task).toContain("no output captured");
    expect(task).toContain("do not delete or weaken tests");
  });

  it("caps the loop at a small attempt budget", () => {
    expect(SELF_FIX_MAX_ATTEMPTS).toBe(2);
  });
});

describe("auto build/test badge in the dashboard chat", () => {
  it("renders one green/red chip per check with a short verdict", () => {
    expect(
      checksBadgeLine([
        { label: "Build", ok: true, detail: "4s" },
        { label: "Test", ok: false, detail: "exit 1 in 9s" },
      ]),
    ).toBe("**Auto checks:** ✅ Build (4s) · ❌ Test (exit 1 in 9s) — needs attention");
    expect(checksBadgeLine([{ label: "Build", ok: true }])).toBe(
      "**Auto checks:** ✅ Build — all green",
    );
    expect(checksBadgeLine([])).toBe("");
  });

  it("classifies command outcomes into the badge detail", () => {
    const base = {
      command: "npm test",
      stdout: "",
      stderr: "",
      truncated: false,
      durationMs: 4200,
    };
    expect(checkDetail({ ...base, exitCode: 0, timedOut: false, spawnError: null })).toEqual({
      ok: true,
      detail: "4s",
    });
    expect(checkDetail({ ...base, exitCode: 1, timedOut: false, spawnError: null })).toEqual({
      ok: false,
      detail: "exit 1 in 4s",
    });
    expect(checkDetail({ ...base, exitCode: null, timedOut: true, spawnError: null })).toEqual({
      ok: false,
      detail: "timed out after 4s",
    });
    expect(checkDetail({ ...base, exitCode: null, timedOut: false, spawnError: "not found" })).toEqual(
      { ok: false, detail: "spawn failed — not found" },
    );
  });
});

describe("presentImageJobFailure (real backend error in the chat bubble)", () => {
  const imageJob = (overrides: Partial<JobInfo> = {}): JobInfo => ({
    jobId: "job-1",
    jobType: "image.generate",
    status: "failed",
    createdAtMs: 1,
    updatedAtMs: 2,
    startedAtMs: 1,
    completedAtMs: 2,
    progress: 100,
    attemptCount: 1,
    maxAttempts: 2,
    errorCode: "IMAGE_REJECTED",
    errorMessage: "Gemini image provider rejected the request (403): Quota exceeded for this key.",
    cancellationRequested: false,
    payloadVersion: 1,
    retryable: true,
    ...overrides,
  });

  it("surfaces the job's real error code and backend message for failed jobs", () => {
    expect(presentImageJobFailure("failed", imageJob())).toBe(
      "IMAGE_REJECTED: Gemini image provider rejected the request (403): Quota exceeded for this key.",
    );
    expect(presentImageJobFailure("failed", imageJob({ errorCode: null }))).toBe(
      "Gemini image provider rejected the request (403): Quota exceeded for this key.",
    );
  });

  it("falls back to a no-details line only when the job carries no error", () => {
    // A job record without details keeps the shared jobs presenter's wording
    // (same string the Jobs page shows); only a missing record uses the
    // chat-specific fallback.
    expect(presentImageJobFailure("failed", imageJob({ errorCode: null, errorMessage: null }))).toBe(
      "Job failed without error details.",
    );
    expect(presentImageJobFailure("failed", null)).toBe("The image job failed without error details.");
  });

  it("describes cancelled and empty-output results distinctly", () => {
    expect(presentImageJobFailure("cancelled", imageJob({ status: "cancelled" }))).toBe(
      "image job cancelled before completion",
    );
    expect(presentImageJobFailure("completed", imageJob({ status: "completed" }))).toBe(
      "image job completed without any output asset",
    );
    expect(presentImageJobFailure("queued", imageJob({ status: "queued" }))).toBe("image job queued");
  });
});

describe("selfFixTask (Unity console evidence)", () => {
  it("feeds Unity console errors to the code agent and marks the check as self-verifying", () => {
    const task = selfFixTask(
      [
        {
          label: "Unity compile",
          checkCommand: "unity://console",
          ok: false,
          failure: "Assets/Scripts/Foo.cs(12,5): error CS1002: ; expected",
        },
      ],
      1,
    );
    expect(task).toContain("### Unity compile (command: unity://console)");
    expect(task).toContain("Assets/Scripts/Foo.cs(12,5): error CS1002: ; expected");
    // The agent must not try to execute the sentinel command itself.
    expect(task).toContain("verified automatically after your run");
  });
});

describe("selfFixTask (green-check regression guard)", () => {
  it("lists green checks as must-stay-green so a fix cannot break them unseen", () => {
    const task = selfFixTask(
      [
        { label: "Build", checkCommand: "npm run build", ok: true },
        { label: "Test", checkCommand: "npm test", ok: false, failure: "1 failing" },
      ],
      1,
    );
    expect(task).toContain("### Must stay green");
    expect(task).toContain("- Build (command: npm run build)");
    expect(task).toContain("WITHOUT breaking the checks listed under");
    // Green checks carry no evidence block.
    expect(task).not.toContain("### Build (command: npm run build)");
  });
});

describe("self-fix retry budget (one backoff retry on the next scan)", () => {
  const red = [{ label: "Test", checkCommand: "npm test", ok: false, failure: "1 failing" }];

  it("marks the retry pass with the prefix the Rust watch looks for", () => {
    // Must equal maintenance::FIX_RETRY_TASK_PREFIX and match before the
    // fix prefix (it also starts with it) — the watch closes the budget on it.
    expect(SELF_FIX_RETRY_TASK_PREFIX).toBe("Maintenance self-fix retry");
    expect(SELF_FIX_RETRY_TASK_PREFIX.startsWith(SELF_FIX_TASK_PREFIX)).toBe(true);

    const first = selfFixTask(red, 1);
    expect(first.startsWith("Maintenance self-fix (attempt 1):")).toBe(true);
    expect(first).toContain("the previous run left failing checks");

    const retry = selfFixTask(red, 1, 2);
    expect(retry.startsWith("Maintenance self-fix retry (attempt 1):")).toBe(true);
    expect(retry).toContain("the previous fix pass left failing checks");
  });

  it("retries exactly once — the follow-up pass is capped at two", () => {
    expect(SELF_FIX_MAX_AUTO_PASSES).toBe(2);
    expect(nextSelfFixPass(1)).toBe(2);
    expect(nextSelfFixPass(2)).toBe(SELF_FIX_MAX_AUTO_PASSES);
    expect(nextSelfFixPass(3)).toBe(SELF_FIX_MAX_AUTO_PASSES);
  });
});

describe("recheckSummary (green/red re-check card after a self-fix round)", () => {
  it("counts green and red checks and words the verdict", () => {
    const allGreen = recheckSummary([
      { label: "Build", checkCommand: "npm run build", ok: true },
      { label: "Test", checkCommand: "npm test", ok: true },
    ]);
    expect(allGreen.allGreen).toBe(true);
    expect(allGreen.green).toBe(2);
    expect(allGreen.red).toBe(0);
    expect(allGreen.verdict).toBe("all green");

    const mixed = recheckSummary([
      { label: "Build", checkCommand: "npm run build", ok: true },
      { label: "Test", checkCommand: "npm test", ok: false, failure: "2 tests failed" },
    ]);
    expect(mixed.allGreen).toBe(false);
    expect(mixed.green).toBe(1);
    expect(mixed.red).toBe(1);
    expect(mixed.verdict).toBe("1 still red");
    expect(mixed.rows).toEqual([
      { label: "Build", ok: true, detail: null },
      { label: "Test", ok: false, detail: "2 tests failed" },
    ]);

    expect(recheckSummary([]).verdict).toBe("no checks recorded");
    expect(recheckSummary([]).allGreen).toBe(false);
  });

  it("clamps red evidence to one line and keeps green rows silent", () => {
    const long = "x".repeat(500);
    const summary = recheckSummary([
      { label: "Lint", checkCommand: "npm run lint", ok: false, failure: long },
    ]);
    expect(summary.rows[0].detail).toHaveLength(161); // 160 chars + ellipsis
    expect(summary.rows[0].detail?.endsWith("\u2026")).toBe(true);

    // A stale failure on a now-green check must not show as evidence.
    const green = recheckSummary([
      { label: "Build", checkCommand: "b", ok: true, failure: "old noise" },
      { label: "Test", checkCommand: "t", ok: false },
    ]);
    expect(green.rows[0].detail).toBeNull();
    expect(green.rows[1].detail).toBeNull(); // red but nothing captured
  });
});

describe("unityStaleHint (verification needs no manual Editor visit)", () => {
  it("only warns when the console never refreshed and the output is unchanged", () => {
    expect(
      unityStaleHint({ source: "console", output: "same", refreshed: false }, "same"),
    ).toContain("has not recompiled");
    // A confirmed refresh (or a real compile) is trusted even when the same
    // errors persist — a real repeat failure, not a stale console.
    expect(
      unityStaleHint({ source: "console", output: "same", refreshed: true }, "same"),
    ).toBeNull();
    expect(
      unityStaleHint({ source: "compile", output: "same", refreshed: true }, "same"),
    ).toBeNull();
    expect(
      unityStaleHint({ source: "console", output: "new", refreshed: false }, "old"),
    ).toBeNull();
    expect(
      unityStaleHint({ source: "console", output: "same", refreshed: false }, undefined),
    ).toBeNull();
  });
});

describe("fixNextSteps (escalation advice when the fix budget runs out)", () => {
  const checks = [
    { label: "Build", checkCommand: "npm run build", ok: true },
    { label: "Test", checkCommand: "npm test", ok: false, failure: "2 tests failed" },
  ];

  it("leads with the one-click rollback when a checkpoint exists", () => {
    const steps = fixNextSteps(checks, { sha: "abcdef1234567890" });
    expect(steps[0]).toContain("Roll back to checkpoint");
    expect(steps[0]).toContain("abcdef12"); // the short sha
    expect(steps.join("\n")).toContain("Fix Test by hand");
  });

  it("drops the rollback step without a checkpoint", () => {
    const steps = fixNextSteps(checks, undefined);
    expect(steps.some((step) => step.includes("Roll back"))).toBe(false);
    expect(steps[0]).toContain("Fix Test by hand");
  });

  it("swaps the code-agent step for a re-check step when the repo is locked", () => {
    const allowed = fixNextSteps(checks, undefined, true);
    expect(allowed.some((step) => step.includes("Fix with code agent"))).toBe(true);
    const locked = fixNextSteps(checks, undefined, false);
    expect(locked.some((step) => step.includes("Fix with code agent"))).toBe(false);
    expect(locked.some((step) => step.includes("allow self-editing in Settings"))).toBe(true);
  });

  it("names the failing checks, falling back gracefully when none are red", () => {
    expect(fixNextSteps([], undefined)[0]).toContain("the failing checks");
  });
});

describe("shouldAutoSelfFix (Settings option)", () => {
  const withAutoFix = (autoSelfFix: boolean, masterEnabled = true) => ({
    autopilot: { enabled: masterEnabled, autoSelfFix },
  });

  it("starts the fix loop automatically when the option is on and edits are allowed", () => {
    expect(shouldAutoSelfFix(withAutoFix(true), true)).toBe(true);
  });

  it("keeps the manual Fix card when the option is off or edits are read-only", () => {
    expect(shouldAutoSelfFix(withAutoFix(false), true)).toBe(false);
    expect(shouldAutoSelfFix(withAutoFix(true), false)).toBe(false);
    expect(shouldAutoSelfFix(null, true)).toBe(false);
    expect(shouldAutoSelfFix(undefined, true)).toBe(false);
  });

  it("does not depend on the Autopilot master switch (that gates scheduled scans)", () => {
    expect(shouldAutoSelfFix(withAutoFix(true, false), true)).toBe(true);
  });

  it("never starts in a project that opted out of self-editing", () => {
    expect(shouldAutoSelfFix(withAutoFix(true), true, false)).toBe(false);
    expect(shouldAutoSelfFix(withAutoFix(true), true, true)).toBe(true);
    // The default keeps old call sites behaving as before.
    expect(shouldAutoSelfFix(withAutoFix(true), true)).toBe(true);
  });
});

describe("invokeChatGuarded (empty-content guard)", () => {
  beforeEach(() => invoke.mockReset());

  it("returns a non-blank reply without retrying and passes the budget through", async () => {
    invoke.mockResolvedValue(reply("neon car --ar 16:9"));
    const messages = [{ role: "user" as const, content: "make a prompt" }];
    const res = await invokeChatGuarded(messages, 400, 0.8);
    expect(res.content).toBe("neon car --ar 16:9");
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("llm_chat_command", {
      messages,
      maxTokens: 400,
      temperature: 0.8,
    });
  });

  it("retries once with a 4x budget when the first reply is empty", async () => {
    invoke
      .mockResolvedValueOnce(reply(""))
      .mockResolvedValueOnce(reply("Assets/Player.cs, Assets/Enemy.cs"));
    const messages = [{ role: "system" as const, content: "pick files" }];
    const res = await invokeChatGuarded(messages, 300, 0);
    expect(res.content).toBe("Assets/Player.cs, Assets/Enemy.cs");
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke.mock.calls[0][1]).toMatchObject({ maxTokens: 300 });
    expect(invoke.mock.calls[1][1]).toMatchObject({ maxTokens: 1200 });
  });

  it("treats whitespace-only content as empty", async () => {
    invoke
      .mockResolvedValueOnce(reply("   \n  "))
      .mockResolvedValueOnce(reply("picked"));
    const res = await invokeChatGuarded([{ role: "user" as const, content: "q" }], 600, 0);
    expect(res.content).toBe("picked");
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke.mock.calls[1][1]).toMatchObject({ maxTokens: 2400 });
  });

  it("still returns a blank reply (never throws) after the retry, so callers can fall back", async () => {
    invoke.mockResolvedValue(reply(""));
    const res = await invokeChatGuarded([{ role: "user" as const, content: "q" }], 400, 0.8);
    expect(res.content).toBe("");
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke.mock.calls[1][1]).toMatchObject({ maxTokens: 1600 });
  });

  it("propagates a backend error instead of retrying", async () => {
    invoke.mockRejectedValueOnce(new Error("503 high demand"));
    await expect(
      invokeChatGuarded([{ role: "user" as const, content: "q" }], 400, 0.8),
    ).rejects.toThrow("503 high demand");
    expect(invoke).toHaveBeenCalledTimes(1);
  });
});

describe("file citations", () => {
  it("returns an empty footer when the answer used no project files", () => {
    expect(formatFileCitations([])).toBe("");
  });

  it("lists cited files as inline-code chips after the answer", () => {
    expect(formatFileCitations(["Assets/Player.cs"])).toBe(
      `\n\n${FILE_CITATION_MARKER} \`Assets/Player.cs\``,
    );
    expect(formatFileCitations(["A.cs", "B.cs"])).toBe(
      `\n\n${FILE_CITATION_MARKER} \`A.cs\`, \`B.cs\``,
    );
  });

  it("dedupes and caps the citation list at 8 files", () => {
    const footer = formatFileCitations(["dup.cs", "dup.cs", ...Array.from({ length: 10 }, (_, i) => `f${i}.cs`)]);
    expect((footer.match(/`/g) ?? [])).toHaveLength(16); // 8 quoted paths
    expect(footer.split("dup.cs").length - 1).toBe(1); // listed once
  });

  it("strips the footer (and anything after it) before context resend", () => {
    const answer = "Use Rigidbody2D." + formatFileCitations(["P.cs"]);
    expect(stripFileCitations(answer)).toBe("Use Rigidbody2D.");
    expect(stripFileCitations("plain answer")).toBe("plain answer");
    expect(stripFileCitations(formatFileCitations(["P.cs"]))).toBe("");
  });
});

describe("composerBoxFor (composer auto-sizes to its content, capped)", () => {
  it("keeps the exact height and hidden overflow while below the cap", () => {
    expect(composerBoxFor(84)).toEqual({ heightPx: 84, overflowY: "hidden" });
  });

  it("clamps at the max height and switches to scrolling beyond it", () => {
    expect(composerBoxFor(420)).toEqual({
      heightPx: COMPOSER_MAX_HEIGHT_PX,
      overflowY: "auto",
    });
  });

  it("does not scroll exactly at the cap and never returns a negative height", () => {
    expect(composerBoxFor(COMPOSER_MAX_HEIGHT_PX)).toEqual({
      heightPx: COMPOSER_MAX_HEIGHT_PX,
      overflowY: "hidden",
    });
    expect(composerBoxFor(-10).heightPx).toBe(0);
  });
});

describe("composerHistoryStep (ArrowUp/ArrowDown recall of sent messages)", () => {
  it("ArrowUp recalls the newest sent message while typing fresh", () => {
    expect(composerHistoryStep(3, null, -1)).toEqual({ kind: "recall", index: 2 });
  });

  it("ArrowUp walks backwards and stops at the oldest entry", () => {
    expect(composerHistoryStep(3, 1, -1)).toEqual({ kind: "recall", index: 0 });
    expect(composerHistoryStep(3, 0, -1)).toEqual({ kind: "none" });
  });

  it("ArrowDown walks forward and restores the draft past the newest entry", () => {
    expect(composerHistoryStep(3, 1, 1)).toEqual({ kind: "recall", index: 2 });
    expect(composerHistoryStep(3, 2, 1)).toEqual({ kind: "draft" });
  });

  it("ArrowDown is inert while not navigating and history-less chats do nothing", () => {
    expect(composerHistoryStep(3, null, 1)).toEqual({ kind: "none" });
    expect(composerHistoryStep(0, null, -1)).toEqual({ kind: "none" });
    expect(composerHistoryStep(0, 2, 1)).toEqual({ kind: "none" });
  });
});

describe("caretOnFirstLine/caretOnLastLine (only edge lines leave the textarea)", () => {
  it("detects the first logical line", () => {
    expect(caretOnFirstLine("ab\ncd", 0)).toBe(true);
    expect(caretOnFirstLine("ab\ncd", 2)).toBe(true);
    expect(caretOnFirstLine("ab\ncd", 3)).toBe(false);
    expect(caretOnFirstLine("", 0)).toBe(true);
  });

  it("detects the last logical line", () => {
    expect(caretOnLastLine("ab\ncd", 4)).toBe(true);
    expect(caretOnLastLine("ab\ncd", 3)).toBe(true);
    expect(caretOnLastLine("ab\ncd", 2)).toBe(false);
    expect(caretOnLastLine("", 0)).toBe(true);
  });
});

describe("parseGeneratedFiles (full-game multi-file code responses)", () => {
  it("splits // FILE: blocks into separate files with fences stripped", () => {
    const files = parseGeneratedFiles(
      "// FILE: Assets/Scripts/Nexora/NexoraGameBootstrap.cs\r\nclass A {}\r\n// FILE: Assets/Scripts/Nexora/NexoraPlayerController.cs\r\n```csharp\r\nclass B {}\r\n```",
    );
    expect(files.map((f) => f.fileName)).toEqual([
      "Assets/Scripts/Nexora/NexoraGameBootstrap.cs",
      "Assets/Scripts/Nexora/NexoraPlayerController.cs",
    ]);
    expect(files[0].content).toBe("class A {}");
    expect(files[1].content).toBe("class B {}");
  });

  it("drops prose before the first marker and empty files", () => {
    const files = parseGeneratedFiles(
      "Here are the files:\r\n// FILE: a.cs\r\nclass A {}\r\n// FILE: empty.cs",
    );
    expect(files).toHaveLength(1);
    expect(files[0].fileName).toBe("a.cs");
  });

  it("returns an empty list when no marker exists", () => {
    expect(parseGeneratedFiles("no files here")).toEqual([]);
  });
});

// ─── Composer layout smoke ─────────────────────────────────────────────────
// The composer contract: the model bar sits BELOW the input row, and the old
// engine buttons (Images / Videos / 3D Generation / 1 Prompt Pipeline) are
// gone. Rendered through React itself via a static server render — no DOM or
// new test dependencies — so the assertions see the real component tree
// rather than a re-typed markup copy. (Effects do not run on a static render,
// so no Tauri calls fire.)

describe("composer layout (model bar below the input row, engine buttons gone)", () => {
  // The component reads `window` during render (Tauri-vs-web detection).
  // A static server render has no DOM, so stub the bare minimum it touches.
  beforeAll(() => {
    vi.stubGlobal("window", {
      location: { hash: "", href: "http://localhost/" },
      localStorage: {
        getItem: () => null,
        setItem: () => {},
        removeItem: () => {},
      },
      addEventListener: () => {},
      removeEventListener: () => {},
    });
  });
  afterAll(() => vi.unstubAllGlobals());

  const renderPage = () => renderToStaticMarkup(createElement(StudioChatPage));

  it("makes the working area focusable so arrow keys scroll it after a click", () => {
    const html = renderPage();
    // Without tabIndex on the log container a click lands on the page shell
    // and the arrow keys scroll the wrong container (the reported bug).
    expect(html).toMatch(/<div class="studio-chat__messages"[^>]*tabindex="0"/);
  });

  it("renders the model bar after the input row", () => {
    const html = renderPage();
    const inputRow = html.indexOf("studio-chat__inputrow");
    const modelbar = html.indexOf("studio-chat__modelbar");
    expect(inputRow, "input row missing from the composer").toBeGreaterThan(-1);
    expect(modelbar, "model bar missing from the composer").toBeGreaterThan(-1);
    expect(modelbar, "model bar must come after the input row").toBeGreaterThan(inputRow);
  });

  it("docks the Code Studio workspace into the dashboard", () => {
    const html = renderPage();
    // Code Studio is merged: the dashboard owns a code-workspace toggle in
    // the permissions row, and the one prompt covers apps/web/APK too.
    expect(html, "code workspace toggle missing from the composer").toContain("Code workspace");
    expect(html, "composer must mention app/website prompts").toMatch(/app or website/);
  });

  it("keeps the removed engine buttons out of the composer", () => {
    const html = renderPage();
    for (const label of ["Images", "Videos", "3D Generation", "1 Prompt Pipeline"]) {
      expect(html, `engine button "${label}" must not render`).not.toMatch(
        new RegExp(`<button[^>]*>\\s*${label}\\s*<`),
      );
    }
    // The pipeline/engine entry points must be gone outright, not merely
    // relabeled onto other elements.
    expect(html).not.toContain("1 Prompt Pipeline");
    expect(html).not.toContain("3D Generation");
  });

  it("offers file attachment without a mode selector", () => {
    const html = renderPage();
    expect(html, "attachment button missing").toContain('aria-label="Attach files"');
    expect(html, "attach hint missing").toMatch(/drop files to attach/);
    expect(html, "composer must not classify the task with mode buttons").not.toMatch(
      /studio-chat__mode-btn/,
    );
  });
});

describe("imageJobCommand / model3dJobCommand / blenderJobCommand (same live-percent mechanism as video)", () => {
  it("reports running before the job publishes progress", () => {
    expect(imageJobCommand("abcd1234efgh5678", null)).toBe("image job abcd1234… — running");
    expect(imageJobCommand("abcd1234efgh5678", 0)).toBe("image job abcd1234… — running");
    expect(model3dJobCommand("abcd1234efgh5678", undefined)).toBe("3D job abcd1234… — running");
    expect(blenderJobCommand("abcd1234efgh5678", null)).toBe("blender job abcd1234… — running");
  });

  it("shows the Job Monitor's percent format while the job runs", () => {
    expect(imageJobCommand("abcd1234efgh5678", 60)).toBe("image job abcd1234… — 60%");
    expect(model3dJobCommand("abcd1234efgh5678", 37.4)).toBe("3D job abcd1234… — 37%");
    expect(blenderJobCommand("abcd1234efgh5678", 42)).toBe("blender job abcd1234… — 42%");
  });

  it("clamps out-of-range progress like the Job Monitor", () => {
    expect(imageJobCommand("abcd1234efgh5678", 150)).toBe("image job abcd1234… — 100%");
    expect(model3dJobCommand("abcd1234efgh5678", Number.NaN)).toBe("3D job abcd1234… — running");
    expect(blenderJobCommand("abcd1234efgh5678", 120)).toBe("blender job abcd1234… — 100%");
    expect(blenderJobCommand("abcd1234efgh5678", Number.NaN)).toBe("blender job abcd1234… — running");
  });

  it("names the provider's reset time when the row is parked", () => {
    // Every step that watches a job takes the row, so a quota-parked job reads
    // "queued — waiting until 14:05" on the plan card instead of "running".
    const reset = new Date(2026, 0, 1, 14, 5).getTime();
    const parked = { status: "queued", queuePosition: 0, notBeforeMs: reset, errorCode: "IMAGE_QUOTA_WAITING" };
    expect(imageJobCommand("abcd1234efgh5678", 0, parked)).toBe(
      "image job abcd1234… — queued — waiting until 14:05 for provider quota",
    );
    expect(model3dJobCommand("abcd1234efgh5678", 0, parked)).toBe(
      "3D job abcd1234… — queued — waiting until 14:05 for provider quota",
    );
    expect(blenderJobCommand("abcd1234efgh5678", 0, parked)).toBe(
      "blender job abcd1234… — queued — waiting until 14:05 for provider quota",
    );
    expect(videoJobCommand("abcd1234efgh5678", 0, parked)).toBe(
      "video job abcd1234… — queued — waiting until 14:05 for provider quota",
    );
  });
});

describe("stepBarPercent (subtle per-step progress bar behind each work step)", () => {
  it("fills done steps completely and tracks the live percent while running", () => {
    expect(stepBarPercent("done", undefined)).toBe(100);
    expect(stepBarPercent("done", 42)).toBe(100);
    expect(stepBarPercent("running", 42)).toBe(42);
    expect(stepBarPercent("running", 37.4)).toBe(37.4);
    expect(stepBarPercent("error", 63)).toBe(63);
  });

  it("shows no fill before the first percent and clamps out-of-range values", () => {
    expect(stepBarPercent("running")).toBe(0);
    expect(stepBarPercent("running", null)).toBe(0);
    expect(stepBarPercent("running", Number.NaN)).toBe(0);
    expect(stepBarPercent("running", -5)).toBe(0);
    expect(stepBarPercent("error", 150)).toBe(100);
    expect(stepBarPercent("error", Number.POSITIVE_INFINITY)).toBe(0);
  });

  it("keeps a queued pass empty — a waiting step has no progress yet", () => {
    expect(stepBarPercent("queued", undefined)).toBe(0);
    expect(stepBarPercent("queued", 50)).toBe(0);
  });
});

describe("stepBarShimmer (animated shimmer while a running step is below 10%)", () => {
  it("shimmers while running below 10% — including before the first percent", () => {
    expect(stepBarShimmer("running", 0)).toBe(true);
    expect(stepBarShimmer("running", 9.9)).toBe(true);
    expect(stepBarShimmer("running")).toBe(true);
    expect(stepBarShimmer("running", null)).toBe(true);
    expect(stepBarShimmer("running", Number.NaN)).toBe(true);
    expect(stepBarShimmer("running", -5)).toBe(true);
  });

  it("stops shimmering at 10% and never shimmers a finished, failed or queued step", () => {
    expect(stepBarShimmer("running", 10)).toBe(false);
    expect(stepBarShimmer("running", 55)).toBe(false);
    expect(stepBarShimmer("done", 5)).toBe(false);
    expect(stepBarShimmer("error", 5)).toBe(false);
    expect(stepBarShimmer("queued", 0)).toBe(false);
    expect(stepBarShimmer("queued")).toBe(false);
  });
});

describe("workDoneCount (the To-dos counter only counts finished work)", () => {
  it("counts done and failed steps but not running or queued ones", () => {
    expect(workDoneCount([])).toBe(0);
    expect(
      workDoneCount([
        { status: "done" },
        { status: "error" },
        { status: "running" },
        { status: "queued" },
        { status: "queued" },
      ]),
    ).toBe(2);
    expect(
      workDoneCount([{ status: "queued" }, { status: "queued" }, { status: "queued" }]),
    ).toBe(0);
    expect(
      workDoneCount([{ status: "done" }, { status: "done" }, { status: "done" }]),
    ).toBe(3);
  });
});

describe("overallStepProgress (one bar in the header across all steps of the plan)", () => {
  it("averages the steps' live percents, counting done steps as 100", () => {
    expect(overallStepProgress([])).toBe(0);
    expect(
      overallStepProgress([
        { status: "done", progress: undefined },
        { status: "running", progress: 50 },
      ]),
    ).toBe(75);
    expect(
      overallStepProgress([
        { status: "done" },
        { status: "done" },
        { status: "done" },
      ]),
    ).toBe(100);
  });

  it("keeps an errored step at the percent it reached and clamps wild input", () => {
    expect(
      overallStepProgress([
        { status: "error", progress: 20 },
        { status: "running", progress: 10 },
      ]),
    ).toBe(15);
    expect(
      overallStepProgress([
        { status: "running", progress: -5 },
        { status: "running", progress: 150 },
        { status: "running", progress: Number.NaN },
      ]),
    ).toBe(100 / 3); // 0 + 100 + 0, averaged
  });
});

describe("videoJobCommand", () => {
  it("reports running before the job publishes progress", () => {
    expect(videoJobCommand("abcd1234efgh5678", null)).toBe("video job abcd1234… — running");
    expect(videoJobCommand("abcd1234efgh5678", undefined)).toBe("video job abcd1234… — running");
    expect(videoJobCommand("abcd1234efgh5678", 0)).toBe("video job abcd1234… — running");
    expect(videoJobCommand("abcd1234efgh5678", Number.NaN)).toBe("video job abcd1234… — running");
  });

  it("shows the Job Monitor's percent format while the job runs", () => {
    expect(videoJobCommand("abcd1234efgh5678", 37.4)).toBe("video job abcd1234… — 37%");
  });

  it("clamps out-of-range progress like the Job Monitor", () => {
    expect(videoJobCommand("abcd1234efgh5678", 150)).toBe("video job abcd1234… — 100%");
  });
});

describe("chat log scroll-position indicator (chatScrollThumb)", () => {
  const metrics = (scrollTop: number, scrollHeight = 2000, clientHeight = 500) => ({
    scrollTop,
    scrollHeight,
    clientHeight,
  });

  it("sizes the thumb to the visible fraction of the log", () => {
    // 500 of 2000 visible → thumb covers 25% of the track.
    expect(chatScrollThumb(metrics(0))).toEqual({ topPct: 0, heightPct: 25 });
  });

  it("places the thumb proportionally to scrollTop across the travel", () => {
    // Halfway through the log (750 of 1500 travel) → top at 37.5%.
    expect(chatScrollThumb(metrics(750))).toEqual({ topPct: 37.5, heightPct: 25 });
    // Fully scrolled → thumb rests at the track bottom (top 75%, height 25%).
    expect(chatScrollThumb(metrics(1500))).toEqual({ topPct: 75, heightPct: 25 });
  });

  it("keeps a full-height thumb when the log fits on one screen", () => {
    expect(chatScrollThumb(metrics(0, 300, 500))).toEqual({ topPct: 0, heightPct: 100 });
    expect(chatScrollThumb(metrics(0, 500, 500))).toEqual({ topPct: 0, heightPct: 100 });
  });

  it("clamps out-of-range scroll frames instead of overflowing the track", () => {
    // Mid-animation or rubber-band frames can exceed the bounds.
    expect(chatScrollThumb(metrics(-40))).toEqual({ topPct: 0, heightPct: 25 });
    expect(chatScrollThumb(metrics(2100))).toEqual({ topPct: 75, heightPct: 25 });
    // Degenerate box (hidden/zero-height log) must not divide by zero.
    expect(chatScrollThumb(metrics(0, 0, 0))).toEqual({ topPct: 0, heightPct: 100 });
  });
});

describe("chat log keyboard scrolling (click the working area, then arrows scroll it)", () => {
  const metrics = (scrollTop: number, scrollHeight = 2000, clientHeight = 500) => ({
    scrollTop,
    scrollHeight,
    clientHeight,
  });

  it("scrolls one line step per arrow key, clamped at both ends", () => {
    expect(chatLogScrollTop("ArrowDown", metrics(0))).toBe(CHAT_LOG_LINE_STEP_PX);
    expect(chatLogScrollTop("ArrowUp", metrics(100))).toBe(100 - CHAT_LOG_LINE_STEP_PX);
    // Never scrolls past the bounds even when the key would overshoot.
    expect(chatLogScrollTop("ArrowUp", metrics(10))).toBe(0);
    expect(chatLogScrollTop("ArrowDown", metrics(1490))).toBe(1500);
  });

  it("pages by 90% of the viewport so one line of context stays visible", () => {
    expect(chatLogScrollTop("PageDown", metrics(0))).toBe(450);
    expect(chatLogScrollTop("PageUp", metrics(1000))).toBe(550);
    expect(chatLogScrollTop("PageUp", metrics(100))).toBe(0);
    expect(chatLogScrollTop("PageDown", metrics(1200))).toBe(1500);
  });

  it("jumps Home/End to the first and latest message", () => {
    expect(chatLogScrollTop("Home", metrics(900))).toBe(0);
    expect(chatLogScrollTop("End", metrics(200))).toBe(1500);
    // Content that fits leaves nothing to scroll — clamp to 0, not negative.
    expect(chatLogScrollTop("End", metrics(0, 300, 500))).toBe(0);
  });

  it("claims only scroll keys — typing, shortcuts and Tab pass through", () => {
    for (const key of ["a", "Enter", "Tab", "Escape", " ", "ArrowLeft", "ArrowRight", "F5"]) {
      expect(chatLogScrollTop(key, metrics(100)), `key ${key} must not be claimed`).toBeNull();
    }
  });

  it("keeps arrow keys for text fields instead of stealing them", () => {
    const fake = (tagName: string, isContentEditable = false) =>
      ({ tagName, isContentEditable }) as unknown as EventTarget;
    expect(isTypingTarget(fake("TEXTAREA"))).toBe(true);
    expect(isTypingTarget(fake("INPUT"))).toBe(true);
    expect(isTypingTarget(fake("SELECT"))).toBe(true);
    expect(isTypingTarget(fake("DIV", true))).toBe(true);
    expect(isTypingTarget(fake("BUTTON"))).toBe(false);
    expect(isTypingTarget(fake("DIV"))).toBe(false);
    expect(isTypingTarget(null)).toBe(false);
  });
});

describe("invokeChatGuarded offline-engine recovery", () => {
  beforeEach(() => {
    invoke.mockClear();
  });

  it("classifies only loopback transport failures as engine deaths", () => {
    expect(isLocalEngineTransportError(new Error("error sending request for url (http://127.0.0.1:8080/v1)"))).toBe(true);
    expect(isLocalEngineTransportError(new Error("Connection refused (localhost:11434)"))).toBe(true);
    expect(isLocalEngineTransportError("connection reset by peer at 127.0.0.1")).toBe(true);
    // Cloud transport errors look similar but must not restart the engine.
    expect(isLocalEngineTransportError(new Error("error sending request for url (https://api.example.com)"))).toBe(false);
    // Loopback but not a transport problem (e.g. a quota message) — no recovery.
    expect(isLocalEngineTransportError(new Error("429 quota exceeded (127.0.0.1)"))).toBe(false);
    expect(isLocalEngineTransportError(undefined)).toBe(false);
    expect(isLocalEngineTransportError(new Error("boom upstream"))).toBe(false);
  });

  it("restarts the local engine once and retries after a transport failure", async () => {
    invoke.mockRejectedValueOnce(new Error("error sending request for url (http://127.0.0.1:8080/v1)"));
    invoke.mockResolvedValueOnce("http://127.0.0.1:8080"); // local_ai_start
    invoke.mockResolvedValueOnce({ content: "recovered", model: "local" });
    const result = await invokeChatGuarded([], 100, 0.5);
    expect(result.content).toBe("recovered");
    expect(invoke.mock.calls.map(([command]) => command)).toEqual([
      "llm_chat_command",
      "local_ai_start",
      "llm_chat_command",
    ]);
  });

  it("does not touch the engine for non-engine failures", async () => {
    invoke.mockRejectedValueOnce(new Error("boom upstream"));
    await expect(invokeChatGuarded([], 100, 0.5)).rejects.toThrow("boom upstream");
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(["llm_chat_command"]);
  });
});

describe("chat composer queue (a second message while a turn runs)", () => {
  it("keeps prompts in order and never drops one", () => {
    let queue: string[] = [];
    queue = enqueueChatPrompt(queue, "first");
    queue = enqueueChatPrompt(queue, "  second  ");
    expect(queue).toEqual(["first", "second"]);
    const first = dequeueChatPrompt(queue);
    expect(first).toEqual({ prompt: "first", rest: ["second"] });
    const last = dequeueChatPrompt(first.rest);
    expect(last).toEqual({ prompt: "second", rest: [] });
    // An empty queue hands back nothing — the turn simply ends.
    expect(dequeueChatPrompt(last.rest)).toEqual({ prompt: null, rest: [] });
  });

  it("ignores blank submissions instead of queueing empty work", () => {
    expect(enqueueChatPrompt(["kept"], "   ")).toEqual(["kept"]);
    expect(enqueueChatPrompt([], "")).toEqual([]);
  });

  it("shows elapsed time and the honest switch-over at the classification budget", () => {
    expect(busyStageLine(CLASSIFY_STAGE, 0)).toBe("Understanding your request…");
    expect(busyStageLine(CLASSIFY_STAGE, 7)).toBe("Understanding your request… 7s");
    expect(busyStageLine(CLASSIFY_STAGE, PLAN_ETA_SECONDS - 1)).not.toContain("switching");
    expect(busyStageLine(CLASSIFY_STAGE, PLAN_ETA_SECONDS)).toContain(
      "switching to built-in understanding",
    );
    // A reply leg is not "slow classification" — it never promises a switch
    // the backend is not going to make.
    expect(busyStageLine("Writing the reply", 40)).toBe("Writing the reply… 40s");
  });
});

describe("cardJobLine (the chat card mirrors the job row)", () => {
  it("never calls a queued job running", () => {
    expect(cardJobLine({ status: "queued", progress: 0, queuePosition: 0 })).toBe(
      "queued — next in line",
    );
    expect(cardJobLine({ status: "queued", progress: 0, queuePosition: 1 })).toBe(
      "queued — 1 job ahead",
    );
    expect(cardJobLine({ status: "queued", progress: 0, queuePosition: 3 })).toBe(
      "queued — 3 jobs ahead",
    );
    // No position reported: still queued, never "running".
    expect(cardJobLine({ status: "queued", progress: 0 })).toBe("queued — next in line");
  });

  it("says when a quota-parked job resumes instead of leaving it unexplained", () => {
    const reset = new Date(2026, 10, 16, 14, 5).getTime();
    expect(
      cardJobLine({ status: "queued", progress: 0, notBeforeMs: reset, errorCode: "IMAGE_QUOTA_WAITING" }),
    ).toBe("queued — waiting until 14:05 for provider quota");
    // A gate from any other wait keeps the honest, generic wording.
    expect(cardJobLine({ status: "queued", notBeforeMs: reset })).toBe("queued — retries at 14:05");
    // Once running, the reset time is spent state and must not appear.
    expect(cardJobLine({ status: "running", progress: 10, notBeforeMs: reset })).toBe("running — 10%");
    const id = "01a1e4d4-0000-7000-8000-000000000000";
    expect(
      imageJobCommand(id, 0, { status: "queued", notBeforeMs: reset, errorCode: "IMAGE_QUOTA_WAITING" }),
    ).toBe("image job 01a1e4d4… — queued — waiting until 14:05 for provider quota");
  });

  it("reports running progress and terminal states from the row", () => {
    expect(cardJobLine({ status: "running", progress: 42 })).toBe("running — 42%");
    expect(cardJobLine({ status: "running", progress: 0 })).toBe("running — starting");
    expect(cardJobLine({ status: "failed" })).toBe("failed");
    expect(cardJobLine({ status: "completed", progress: 100 })).toBe("completed");
  });

  it("puts the queue state into the step command instead of 'running'", () => {
    const id = "01a1e4d4-0000-7000-8000-000000000000";
    expect(imageJobCommand(id, 0, { status: "queued", queuePosition: 3 })).toBe(
      "image job 01a1e4d4… — queued — 3 jobs ahead",
    );
    expect(imageJobCommand(id, 50)).toBe("image job 01a1e4d4… — 50%");
  });
});

describe("restored card reconciliation", () => {
  // The saved card snapshot is the only thing a restart sees, so a queued
  // badge can outlive its job by hours.
  const job = (overrides: Partial<JobInfo> = {}): JobInfo => ({
    jobId: "job-1",
    jobType: "image.generation",
    status: "running",
    createdAtMs: 1,
    updatedAtMs: 1,
    startedAtMs: 1,
    completedAtMs: null,
    progress: 0,
    attemptCount: 1,
    maxAttempts: 5,
    errorCode: null,
    errorMessage: null,
    cancellationRequested: false,
    payloadVersion: 1,
    retryable: false,
    queuePosition: null,
    notBeforeMs: null,
    ...overrides,
  });
  const staleCard = () => ({
    kind: "image" as const,
    status: "working" as const,
    label: "neon car",
    jobId: "job-1",
    jobStatus: "queued",
    queuePosition: 2,
    jobProgress: 0,
  });

  it("mirrors the finished row instead of the stale queue position", () => {
    const card = reconcileCardWithJob(
      staleCard(),
      job({ status: "completed", queuePosition: null, progress: 100 }),
    );
    expect(card.status).toBe("ready");
    expect(card.jobStatus).toBe("completed");
    expect(card.queuePosition).toBeNull();
    expect(card.error).toBeUndefined();
    // The badge follows the row: no queue text can survive a finished job.
    expect(cardJobLine({ status: card.jobStatus!, queuePosition: card.queuePosition })).toBe("completed");
  });

  it("keeps an approval that already happened when the row finished", () => {
    const card = reconcileCardWithJob(
      { ...staleCard(), status: "approved" },
      job({ status: "completed", queuePosition: null }),
    );
    expect(card.status).toBe("approved");
  });

  it("surfaces the row's failure text", () => {
    const card = reconcileCardWithJob(
      staleCard(),
      job({ status: "failed", errorCode: "IMAGE_RETRY_EXHAUSTED", errorMessage: "provider said no" }),
    );
    expect(card.status).toBe("error");
    expect(card.error).toBe("provider said no");
    expect(card.jobErrorCode).toBe("IMAGE_RETRY_EXHAUSTED");
  });

  it("carries the row's stored reason for a job parked behind a quota window", () => {
    const reset = new Date(2026, 10, 16, 14, 30).getTime();
    const card = reconcileCardWithJob(
      staleCard(),
      job({
        status: "queued",
        notBeforeMs: reset,
        errorCode: "IMAGE_QUOTA_WAITING",
        errorMessage: "image provider failover exhausted: cloud.gemini (429 rate limited)",
      }),
    );
    expect(card.status).toBe("working");
    expect(card.notBeforeMs).toBe(reset);
    expect(card.jobErrorMessage).toBe(
      "image provider failover exhausted: cloud.gemini (429 rate limited)",
    );
    // The badge names the window; the note carries the reason.
    expect(cardJobLine({ status: card.jobStatus!, notBeforeMs: card.notBeforeMs, errorCode: card.jobErrorCode })).toBe(
      "queued — waiting until 14:30 for provider quota",
    );
  });

  it("follows the live row while it is still running", () => {
    const card = reconcileCardWithJob(
      staleCard(),
      job({ status: "running", queuePosition: null, progress: 42 }),
    );
    expect(card.status).toBe("working");
    expect(card.jobProgress).toBe(42);
    expect(card.jobStatus).toBe("running");
    expect(cardJobLine({ status: card.jobStatus!, progress: card.jobProgress, queuePosition: card.queuePosition })).toBe("running — 42%");
  });

  it("says the row is gone instead of inventing a queue position", () => {
    const card = reconcileCardWithJob(staleCard(), null);
    expect(card.status).toBe("error");
    expect(card.jobStatus).toBe("unknown");
    expect(card.queuePosition).toBeNull();
    expect(card.notBeforeMs).toBeNull();
    expect(card.jobErrorCode).toBe("JOB_ROW_MISSING");
    expect(card.error).toContain("no longer in the project's job history");
    const badge = cardJobLine({ status: card.jobStatus!, queuePosition: card.queuePosition, notBeforeMs: card.notBeforeMs });
    expect(badge).toBe("unknown");
    expect(badge).not.toContain("jobs ahead");
  });

  it("mirrors the processing job once a 3D card has one", () => {
    expect(cardJobId({ kind: "model3d", status: "working", label: "car", jobId: "gen", processingJobId: "blender" })).toBe("blender");
    expect(cardJobId({ kind: "image", status: "working", label: "car", jobId: "gen" })).toBe("gen");
    expect(cardJobId({ kind: "code", status: "working", label: "code" })).toBeNull();
  });
});

describe("cardJobLine — the claim mark is not a measurement", () => {
  it("shows the stage instead of a frozen 5 %", () => {
    expect(cardJobLine({ status: "running", progress: 5 })).toBe("running — starting");
    expect(cardJobLine({ status: "running", progress: 12 })).toBe("running — 12%");
  });
});
