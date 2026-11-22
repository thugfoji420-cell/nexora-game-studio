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

  it("revokes by id and sends nothing else", async () => {
    invoke.mockResolvedValue(undefined);
    await revokeAutonomyConsent("c-1");
    expect(invoke.mock.calls).toEqual([["revoke_autonomy_consent", { consentId: "c-1" }]]);
  });
});
