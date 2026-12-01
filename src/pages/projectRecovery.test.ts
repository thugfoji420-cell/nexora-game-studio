import { describe, expect, it } from "vitest";
import type { CreateProjectResult, DeliveryRecoverySummary, ProjectInfo, RecentProjectInfo } from "../types/core";
import { openRecoveryNotice, recoveryActionText } from "./projectRecovery";

const project = (name: string): ProjectInfo =>
  ({ root: `C:\\Games\\${name}`, manifest: { name } } as unknown as ProjectInfo);

const result = (
  recovery: DeliveryRecoverySummary | undefined,
  name = "Alpha",
): CreateProjectResult => ({
  project: project(name),
  recent: [] as RecentProjectInfo[],
  deliveryRecovery: recovery,
});

describe("openRecoveryNotice", () => {
  it("says nothing for a clean open", () => {
    expect(openRecoveryNotice(result({ deferred: false, actions: [] }))).toBeNull();
    expect(openRecoveryNotice(result(undefined))).toBeNull();
  });

  it("reports a deferred sweep as deferred, never as a clean success", () => {
    const notice = openRecoveryNotice(result({ deferred: true, actions: [] }));
    expect(notice?.kind).toBe("notice");
    expect(notice?.text).toContain("deferred");
    expect(notice?.text).toContain("nothing was changed");
  });

  it("reports a recovery error as an error, with the reason", () => {
    const notice = openRecoveryNotice(
      result({ deferred: false, actions: [], error: "Access is denied. (os error 5)" }),
    );
    expect(notice?.kind).toBe("error");
    expect(notice?.text).toContain("Access is denied");
  });

  it("surfaces unresolved recovery as work that still needs attention", () => {
    const notice = openRecoveryNotice(
      result({ deferred: false, actions: ["orphaned_backup_kept:0000-1", "quarantined:0000-2"] }),
    );
    expect(notice?.kind).toBe("notice");
    expect(notice?.text).toContain("unresolved work");
    expect(notice?.text).toContain("orphaned backup kept (0000-1)");
    expect(notice?.text).toContain("preserved");
  });

  it("lists ordinary actions without calling them unresolved", () => {
    const notice = openRecoveryNotice(
      result({ deferred: false, actions: ["orphaned_backup_removed:0000-3"] }),
    );
    expect(notice?.kind).toBe("notice");
    expect(notice?.text).not.toContain("unresolved");
    expect(notice?.text).toContain("orphaned backup removed (0000-3)");
  });

  it("clears a previous warning when the next open is clean", () => {
    const unresolved = result({ deferred: false, actions: ["orphaned_backup_kept:0000-5"] });
    expect(openRecoveryNotice(unresolved)).not.toBeNull();
    // The window replaces the notice on every open, so a clean open (or a
    // refusal, which clears before invoking) can never show stale recovery text.
    expect(openRecoveryNotice(result({ deferred: false, actions: [] }))).toBeNull();
  });

  it("is stable for a repeated open with unresolved state", () => {
    const repeated = result({ deferred: false, actions: ["orphaned_backup_kept:0000-4"] });
    expect(openRecoveryNotice(repeated)).toEqual(openRecoveryNotice(repeated));
  });
});

describe("recoveryActionText", () => {
  it("keeps the delivery id", () => {
    expect(recoveryActionText("aborted_after_verification:id-1")).toBe(
      "aborted after verification (id-1)",
    );
    expect(recoveryActionText("quarantined")).toBe("quarantined");
  });
});
