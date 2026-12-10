import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import {
  AUTONOMY_SCOPE_ASSET_PIPELINE,
  approveImageAssetAutonomously,
  approveModel3dAssetAutonomously,
  grantAutonomyConsent,
  revokeAutonomyConsent,
} from "./approval";
import { approveImageAsset, approveModel3dAsset } from "./model3dProcessing";

describe("autonomy consent bindings", () => {
  beforeEach(() => invoke.mockReset());

  it("records a grant for the asset pipeline plan the user chose", async () => {
    invoke.mockResolvedValue({ consentId: "c-1", scope: "asset_pipeline" });
    await grantAutonomyConsent(AUTONOMY_SCOPE_ASSET_PIPELINE, "msg-7");
    expect(invoke.mock.calls).toEqual([
      ["grant_autonomy_consent", { scope: "asset_pipeline", planRef: "msg-7" }],
    ]);
  });

  it("never sends an implicit consent for a plan-less grant", async () => {
    invoke.mockResolvedValue({});
    await grantAutonomyConsent(AUTONOMY_SCOPE_ASSET_PIPELINE);
    expect(invoke.mock.calls).toEqual([
      ["grant_autonomy_consent", { scope: "asset_pipeline", planRef: null }],
    ]);
  });

  it("passes the consent id to a system image approval so the row is attributable", async () => {
    invoke.mockResolvedValue(undefined);
    await approveImageAssetAutonomously("asset-1", "job-1", "c-1", "msg-7");
    expect(invoke.mock.calls).toEqual([
      [
        "approve_image_asset_autonomous",
        { assetId: "asset-1", generationJobId: "job-1", consentId: "c-1", planRef: "msg-7" },
      ],
    ]);
  });

  it("passes the consent id to a system 3D approval", async () => {
    invoke.mockResolvedValue(undefined);
    await approveModel3dAssetAutonomously("asset-2", "proc-1", "c-1", "msg-7");
    expect(invoke.mock.calls).toEqual([
      [
        "approve_model3d_asset_autonomous",
        {
          assetId: "asset-2",
          processingJobId: "proc-1",
          consentId: "c-1",
          planRef: "msg-7",
        },
      ],
    ]);
  });

  it("revokes by id, and says why without asking the backend to trust it", async () => {
    invoke.mockResolvedValue(undefined);
    await revokeAutonomyConsent("c-1");
    // Default retirement is the user's own: no flow claims credit for it.
    expect(invoke.mock.calls).toEqual([
      ["revoke_autonomy_consent", { consentId: "c-1", reason: "user_revoked" }],
    ]);

    invoke.mockClear();
    await revokeAutonomyConsent("c-2", "flow_completed");
    // The reason is metadata for the audit trail: the payload carries the id
    // and the reason, never an actor, a role or a validity claim.
    expect(invoke.mock.calls).toEqual([
      ["revoke_autonomy_consent", { consentId: "c-2", reason: "flow_completed" }],
    ]);
  });

  it("never lets the webview choose an actor or a decision source", async () => {
    // Provenance is decided by the backend from which command was called. No
    // payload may carry an origin, actor, role or consent for a USER approval —
    // otherwise a caller could forge the human label.
    invoke.mockResolvedValue(undefined);
    await approveImageAsset("asset-1", "job-1");
    await approveModel3dAsset({ assetId: "asset-2", processingJobId: "proc-1" });
    const forbidden = ["actor", "actorType", "actorId", "role", "origin", "consentId", "decisionSource", "approvedBy"];
    for (const [, payload] of invoke.mock.calls as [string, Record<string, unknown>][]) {
      for (const key of forbidden) {
        expect(Object.keys(payload)).not.toContain(key);
      }
    }
    expect(invoke.mock.calls.map(([command]) => command)).toEqual([
      "approve_image_asset",
      "approve_model3d_asset",
    ]);
  });
});
