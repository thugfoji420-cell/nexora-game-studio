import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { CloseFailureBanner } from "../components/CloseFailureBanner";
import {
  blocksAutoOpen,
  closeFailureOf,
  closeFailureText,
  mirrorClosedState,
  normalizeRoot,
  reportsCloseSuccess,
} from "./projectClose";
import type { ProjectInfo } from "../types/core";

const project = (root: string, name: string): ProjectInfo => ({
  root,
  databasePath: `${root}\\nexora.db`,
  isOpen: true,
  manifest: {
    schemaVersion: 1,
    projectId: `p-${name}`,
    name,
    formatVersion: "1",
    createdAtMs: 1,
    engineScope: "3d",
    autoSelfEdit: true,
  },
});

describe("closeFailureOf", () => {
  it("keeps the failing project's identity and the backend reason", () => {
    const failure = closeFailureOf(
      new Error("lock error: the project lock could not be released: injected"),
      project("C:\\Games\\A", "Alpha"),
    );
    expect(failure).toEqual({
      root: "C:\\Games\\A",
      name: "Alpha",
      message: "lock error: the project lock could not be released: injected",
    });
    expect(closeFailureText(failure)).toContain("Alpha could not be closed.");
    expect(closeFailureText(failure)).toContain("could not be released");
  });

  it("never turns a non-Error rejection into a blank message", () => {
    expect(closeFailureOf("plain string refusal", project("C:\\B", "Beta")).message).toBe(
      "plain string refusal",
    );
    expect(closeFailureOf({ odd: true }, project("C:\\B", "Beta")).message).toBe(
      "Project operation failed.",
    );
  });
});

describe("mirrorClosedState", () => {
  const state = (root: string | null) => ({
    currentProject: root ? project(root, "Current") : null,
    engineProjects: { "3d": root ? project(root, "Current") : null },
    logLocation: "log.jsonl",
  });

  it("clears the project the backend closed", () => {
    const next = mirrorClosedState(state("C:\\Games\\A"), "C:\\Games\\A");
    expect(next?.currentProject).toBeNull();
    // Everything unrelated survives: the failure must not wipe app state.
    expect(next?.logLocation).toBe("log.jsonl");
  });

  it("leaves a newer project alone when a stale close response arrives", () => {
    const next = mirrorClosedState(state("C:\\Games\\B"), "C:\\Games\\A");
    expect(next?.currentProject?.root).toBe("C:\\Games\\B");
  });

  it("is a no-op when nothing is open", () => {
    const current = state(null);
    expect(mirrorClosedState(current, "C:\\Games\\A")).toBe(current);
    expect(mirrorClosedState(null, "C:\\Games\\A")).toBeNull();
  });
});

describe("blocksAutoOpen", () => {
  const failure = { root: "C:\\Games\\A", name: "Alpha", message: "refused" };

  it("blocks the failed project (any separator or case spelling)", () => {
    expect(blocksAutoOpen(failure, "C:\\Games\\A")).toBe(true);
    expect(blocksAutoOpen(failure, "c:/games/a/")).toBe(true);
    expect(normalizeRoot("C:\\Games\\A\\")).toBe(normalizeRoot("c:/games/a"));
  });

  it("does not block a different project or the absence of a failure", () => {
    expect(blocksAutoOpen(failure, "C:\\Games\\B")).toBe(false);
    expect(blocksAutoOpen(null, "C:\\Games\\A")).toBe(false);
    expect(blocksAutoOpen(failure, null)).toBe(false);
  });
});

describe("reportsCloseSuccess", () => {
  it("only a backend true is a close", () => {
    expect(reportsCloseSuccess(true)).toBe(true);
    expect(reportsCloseSuccess(false)).toBe(false);
  });
});

describe("CloseFailureBanner", () => {
  const html = renderToStaticMarkup(
    CloseFailureBanner({
      failure: { root: "C:\\Games\\A", name: "Alpha", message: "lock error: could not be released" },
      onRecover: () => undefined,
      onDismiss: () => undefined,
    }) as never,
  );

  it("announces a failure, not a success", () => {
    expect(html).toContain('role="alert"');
    expect(html).toContain("Alpha could not be closed.");
    expect(html).toContain("could not be released");
    expect(html).not.toContain("Project closed.");
    expect(html).not.toContain("opened.");
  });

  it("states the lock is still held and offers explicit recovery", () => {
    expect(html).toContain("lock is still held");
    expect(html).toContain("Recover project");
    expect(html).toContain("Dismiss");
  });
});
