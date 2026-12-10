import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { describeApprovalLifecycle, type AssetApprovalState } from "./orchestrator";

const WHEN_MS = Date.UTC(2026, 10, 28, 12, 0, 0);

const state = (overrides: Partial<AssetApprovalState> = {}): AssetApprovalState => ({
  assetId: "asset-1",
  stage: "model3d_final",
  state: "approved",
  reason: "",
  consentState: "active",
  consentExpiresAtMs: null,
  consentRetiredAtMs: null,
  consentRetiredReason: null,
  nextAction: "none",
  delivery: null,
  ...overrides,
});

const delivery = {
  status: "delivered",
  revision: 2,
  createdAtMs: WHEN_MS - 1000,
  completedAtMs: WHEN_MS,
  unityProjectRoot: "C:/Unity",
  destinationFolder: "Assets/Props",
  importedAssetPath: "Assets/Props/hero.glb",
};

describe("describeApprovalLifecycle (one truthful account of an asset)", () => {
  it("says a live approval is current and still shows the delivery that happened", () => {
    const described = describeApprovalLifecycle(state({ delivery }));
    expect(described.tone).toBe("ok");
    expect(described.headline).toBe("Authorized");
    expect(described.text).toContain("This approval is current.");
    expect(described.text).toContain("imported into Unity");
    expect(described.text).toContain("2026-11-28 12:00 UTC");
    expect(described.text).toContain("revision 2");
  });

  it("names an expired consent as expired, not as a revocation and not as a failed asset", () => {
    const described = describeApprovalLifecycle(
      state({
        state: "invalid_consent",
        consentState: "expired",
        consentExpiresAtMs: WHEN_MS,
        nextAction: "approve_again",
        reason: "the autonomy consent that authorized this approval expired on 2026-11-28 12:00 UTC",
        delivery,
      }),
    );
    expect(described.tone).toBe("warning");
    expect(described.headline).toContain("expired");
    expect(described.headline).not.toContain("revoked");
    expect(described.text).toContain("expired");
    // The delivery is history and stays visible; the asset is not reported gone.
    expect(described.text).toContain("imported into Unity");
    expect(described.text).not.toContain("deleted");
  });

  it("says a finished run retired the grant, instead of calling it a revocation", () => {
    const described = describeApprovalLifecycle(
      state({
        state: "invalid_consent",
        consentState: "revoked",
        consentRetiredReason: "flow_completed",
        consentRetiredAtMs: WHEN_MS,
        reason: "the autonomy consent that authorized this approval was retired when the autonomous run finished",
      }),
    );
    expect(described.tone).toBe("warning");
    expect(described.headline).toContain("retired when the autonomous run finished");
    expect(described.headline).not.toContain("was revoked");
  });

  it("still names a real revocation as one", () => {
    const described = describeApprovalLifecycle(
      state({
        state: "invalid_consent",
        consentState: "revoked",
        consentRetiredReason: "user_revoked",
        consentRetiredAtMs: WHEN_MS,
      }),
    );
    expect(described.headline).toContain("was revoked");
  });

  it("treats a system approval whose grant is missing as unauthorized", () => {
    const described = describeApprovalLifecycle(
      state({ state: "invalid_consent", consentState: "missing", nextAction: "approve_again" }),
    );
    expect(described.tone).toBe("warning");
    expect(described.headline).toContain("is missing");
  });

  it("never implies a delivery happened when none was recorded", () => {
    const described = describeApprovalLifecycle(state({ state: "pending", reason: "this asset has no approval decision yet" }));
    expect(described.text).toContain("No engine delivery has been recorded");
  });

  it("calls a legacy approval unauthorized rather than approved", () => {
    const described = describeApprovalLifecycle(
      state({ state: "legacy_requires_reapproval", consentState: "not_applicable", nextAction: "approve_again" }),
    );
    expect(described.headline).toContain("Not currently authorized");
    expect(described.headline).not.toBe("Authorized");
  });
});

// AR-02: a malformed expiry must never reach `new Date(...).toISOString()`.
// The SQL layer no longer exposes one, but an old database, a stale view or a
// forged IPC payload can still deliver any shape, so the shared helper itself
// has to be defensive.
describe("describeApprovalLifecycle (malformed timestamps never become dates)", () => {
  const malformed: [string, unknown][] = [
    ["null", null],
    ["undefined", undefined],
    ["NaN", Number.NaN],
    ["Infinity", Number.POSITIVE_INFINITY],
    ["-Infinity", Number.NEGATIVE_INFINITY],
    ["the review's 1e18", 1e18],
    ["Number.MAX_SAFE_INTEGER", Number.MAX_SAFE_INTEGER],
    ["the maximum i64", 9223372036854775807],
    ["a negative value", -1],
    ["a numeric string", "1e18"],
    ["a non-numeric string", "not-a-date"],
    ["an object payload", { ms: 1 }],
    ["an array payload", [1]],
  ];

  for (const [label, value] of malformed) {
    it(`reports an expired consent without a date for ${label}`, () => {
      const described = describeApprovalLifecycle(
        state({
          state: "invalid_consent",
          consentState: "expired",
          consentExpiresAtMs: value as unknown as number,
          reason: "the autonomy consent that authorized this approval expired",
          nextAction: "approve_again",
        }),
      );
      expect(described.tone).toBe("warning");
      expect(described.headline).toContain("expired");
      // No date was invented from a value that is not a timestamp.
      expect(described.headline).not.toMatch(/\d{4}-\d{2}-\d{2}/);
      expect(described.text).not.toMatch(/\d{4}-\d{2}-\d{2}/);
    });
  }

  it("does not throw when a delivery timestamp is malformed", () => {
    const described = describeApprovalLifecycle(
      state({
        state: "invalid_consent",
        consentState: "expired",
        consentExpiresAtMs: 1e18,
        reason: "the autonomy consent that authorized this approval expired",
        delivery: { ...delivery, completedAtMs: 1e18, createdAtMs: Number.NaN },
      }),
    );
    expect(described.text).toContain("imported into Unity");
    expect(described.text).toContain("an unrecorded time");
    expect(described.text).not.toMatch(/\d{4}-\d{2}-\d{2}/);
  });

  it("still shows the recorded delivery when only the completion time is missing", () => {
    const described = describeApprovalLifecycle(
      state({ delivery: { ...delivery, completedAtMs: null } }),
    );
    expect(described.text).toContain("on 2026-11-28 11:59 UTC");
  });

  it("keeps printing legitimate expiries, including the supported upper boundary", () => {
    const atUpper = describeApprovalLifecycle(
      state({ state: "invalid_consent", consentState: "expired", consentExpiresAtMs: 253402300799999 }),
    );
    expect(atUpper.headline).toContain("on 9999-12-31 23:59 UTC");

    const thirtyMinutes = WHEN_MS + 30 * 60 * 1000;
    const atHalfHour = describeApprovalLifecycle(
      state({ state: "invalid_consent", consentState: "expired", consentExpiresAtMs: thirtyMinutes }),
    );
    expect(atHalfHour.headline).toContain("on 2026-11-28 12:30 UTC");
  });
});
