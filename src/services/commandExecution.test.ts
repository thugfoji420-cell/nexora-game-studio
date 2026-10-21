import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { alwaysAllowLabel, commandExecutionHint } from "./commandExecution";

describe("commandExecutionHint", () => {
  it("describes each policy mode for the chat composer", () => {
    expect(commandExecutionHint({ mode: "ask" })).toBe("Commands ask first");
    expect(commandExecutionHint({ mode: "always" })).toBe("Commands run without asking");
    expect(commandExecutionHint({ mode: "off" })).toBe("No command execution");
  });

  it("falls back to ask-first when the settings are missing", () => {
    expect(commandExecutionHint(null)).toBe("Commands ask first");
    expect(commandExecutionHint(undefined)).toBe("Commands ask first");
  });
});

describe("alwaysAllowLabel", () => {
  it("names the program the user is about to trust", () => {
    expect(alwaysAllowLabel("npm")).toBe("Always allow `npm`");
  });

  it("falls back to a generic label without a program name", () => {
    expect(alwaysAllowLabel("  ")).toBe("Always allow this command");
    expect(alwaysAllowLabel("")).toBe("Always allow this command");
  });
});
