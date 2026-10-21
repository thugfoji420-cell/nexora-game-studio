import { describe, expect, it } from "vitest";

import { checkpointRestorePrompt, commandResultLine } from "./CodeStudioPage";
import type { CommandRunResult } from "../services/codeWorkspace";

const result = (overrides: Partial<CommandRunResult>): CommandRunResult => ({
  command: "npm run build",
  exitCode: 0,
  stdout: "",
  stderr: "",
  timedOut: false,
  truncated: false,
  spawnError: null,
  durationMs: 4200,
  ...overrides,
});

describe("commandResultLine (Code Studio output console)", () => {
  it("summarizes exit code and duration", () => {
    expect(commandResultLine(result({}))).toBe("exit code 0 · 4.2s");
    expect(commandResultLine(result({ exitCode: 2, durationMs: 1500 }))).toBe("exit code 2 · 1.5s");
    expect(commandResultLine(result({ exitCode: null }))).toBe("no exit code · 4.2s");
  });

  it("surfaces timeouts and spawn errors instead of an exit code", () => {
    expect(commandResultLine(result({ timedOut: true }))).toBe("exit code 0 · 4.2s · timed out");
    expect(commandResultLine(result({ spawnError: "not found" }))).toBe(
      "failed to start — not found",
    );
  });
});

describe("checkpointRestorePrompt (Code Studio checkpoint history)", () => {
  const checkpoint = {
    sha: "abc1234def5678900000000000000000000000000",
    parentSha: "1111111111111111111111111111111111111111",
    label: "self-fix — Test",
    createdAtMs: 1760000000000,
    root: "C:\\projects\\demo",
  };

  it("names the exact checkpoint (short sha + label)", () => {
    const prompt = checkpointRestorePrompt(checkpoint);
    // Exactly 8 sha chars before the label — names the precise commit.
    expect(prompt.startsWith("Restore checkpoint abc1234d — self-fix — Test?")).toBe(true);
    expect(prompt).toContain("self-fix — Test");
  });

  it("warns that the reset is destructive", () => {
    const prompt = checkpointRestorePrompt(checkpoint).toLowerCase();
    expect(prompt).toContain("hard-reset");
    expect(prompt).toContain("lost");
  });

  it("still reads well for an unlabeled checkpoint", () => {
    expect(checkpointRestorePrompt({ ...checkpoint, label: "" }).startsWith(
      "Restore checkpoint abc1234d?",
    )).toBe(true);
  });
});
