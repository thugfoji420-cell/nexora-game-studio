// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AssetInfo } from "../types/core";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

// React only treats `act` as a test boundary when the environment says so.
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

import { AssetApprovalLabel, MaterialStudioPage } from "./MaterialStudioPage";

const baseAsset = (over: Partial<AssetInfo>): AssetInfo =>
  ({
    assetId: "asset-1",
    originalFilename: "hero.glb",
    managedMasterPath: "assets/masters/asset-1.glb",
    fileSize: 4096,
    checksum: "abcd",
    imageWidth: null,
    imageHeight: null,
    imageFormat: null,
    hasAlpha: false,
    importedAtMs: 1,
    status: "ready",
    mediaKind: "model3d",
    managedMasterExists: true,
    mediaContainer: null,
    mediaFormat: null,
    mediaWidth: null,
    mediaHeight: null,
    durationMs: null,
    fpsNumerator: null,
    fpsDenominator: null,
    validationLevel: null,
    codec: null,
    modelMetadataSchemaVersion: null,
    ...over,
  }) as AssetInfo;

/** The text a materials card would show for this asset. */
const label = (over: Partial<AssetInfo>, fallback?: string): string =>
  renderToStaticMarkup(<AssetApprovalLabel asset={baseAsset(over)} fallback={fallback} />);

const RAW_TOKENS = [
  "invalid_consent",
  "legacy_requires_reapproval",
  "revoked",
  "expired",
  "pending",
  "approved",
  "rejected",
];

const expectNoRawToken = (text: string) => {
  for (const token of RAW_TOKENS) {
    expect(text).not.toContain(token);
  }
  expect(text).not.toContain("_");
};

describe("MaterialStudio approval labels", () => {
  it("presents a consent that no longer authorizes as not authorized", () => {
    // `invalid_consent` is what an expired or retired consent reads as; the
    // materials card must say what that means, not repeat the token.
    const text = label({ approvalStatus: "invalid_consent" });
    expect(text).toBe("Not authorized");
    expectNoRawToken(text);
  });

  it("shows a live approval as approved and an active grant unchanged", () => {
    const text = label({ approvalStatus: "approved", approvalDecision: "approved" });
    expect(text).toBe("Approved");
    expect(text).not.toBe("Not authorized");
    expectNoRawToken(text);
  });

  it("still reports an approval whose consent expired as not authorized", () => {
    const text = label({
      approvalStatus: "invalid_consent",
      approvalDecision: "approved",
      processingStatus: "approved",
    });
    expect(text).toBe("Not authorized");
    expect(text).not.toBe("Approved");
    expectNoRawToken(text);
  });

  it("presents a revoked approval as not authorized", () => {
    const text = label({ approvalStatus: "revoked" });
    expect(text).toBe("Not authorized");
    expectNoRawToken(text);
  });

  it("presents a legacy row without provenance as not authorized", () => {
    expect(label({ approvalStatus: "legacy_requires_reapproval" })).toBe("Not authorized");
  });

  it("shows a pending decision as awaiting review, not as approved", () => {
    const text = label({ approvalStatus: "pending" });
    expect(text).toBe("Awaiting review");
    expect(text).not.toBe("Approved");
    expectNoRawToken(text);
  });

  it("never shows an unknown lifecycle value, and never implies approval", () => {
    // A newer backend value this build does not know, on an asset whose
    // processing history happens to say approved.
    const text = label({
      approvalStatus: "quarantined" as unknown as AssetInfo["approvalStatus"],
      processingStatus: "approved",
    });
    expect(text).toBe("Approval state unknown");
    expect(text).not.toBe("Approved");
    expect(text).not.toContain("quarantined");
  });

  it("does not crash on a malformed lifecycle value", () => {
    const malformed = ["", " ", "INVALID_CONSENT"] as unknown as AssetInfo["approvalStatus"][];
    for (const approvalStatus of malformed) {
      expect(() => label({ approvalStatus })).not.toThrow();
      const text = label({ approvalStatus });
      expect(text).toBe("Approval state unknown");
      expectNoRawToken(text);
    }
  });

  it("falls back to the caller's text when the asset never reached a gate", () => {
    expect(label({ approvalStatus: null, processingStatus: "raw" }, "unreviewed")).toBe(
      "unreviewed",
    );
    // Without a fallback the card says nothing rather than inventing a state.
    expect(label({ approvalStatus: null, processingStatus: "raw" })).toBe("");
  });

  it("keeps the documented processing-history fallback for assets without a row", () => {
    expect(label({ approvalStatus: undefined, processingStatus: "ready_for_review" })).toBe(
      "Awaiting review",
    );
    expect(label({ approvalStatus: null, processingStatus: "approved" })).toBe("Approved");
    expect(label({ approvalStatus: null, processingStatus: "rejected" })).toBe("Rejected");
  });
});

describe("MaterialStudio page", () => {
  let host: HTMLDivElement | null = null;

  afterEach(() => {
    host?.remove();
    host = null;
    invokeMock.mockReset();
  });

  const mountPage = async (assets: AssetInfo[]) => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === "list_assets") return assets;
      if (command === "list_material_texture_jobs") return [];
      if (command === "material_texture_capabilities") throw new Error("unavailable");
      if (command === "get_rematerialize_job_details") return null;
      return null;
    });
    host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    await act(async () => {
      root.render(<MaterialStudioPage />);
    });
    // The asset list is loaded in an effect; settle its promise.
    for (let i = 0; i < 5; i += 1) {
      await act(async () => {
        await Promise.resolve();
      });
    }
    return { root, text: () => host?.textContent ?? "" };
  };

  it("renders a retired model and image with human labels, never the raw token", async () => {
    const { root, text } = await mountPage([
      baseAsset({ assetId: "model-1", mediaKind: "model3d", approvalStatus: "invalid_consent" }),
      baseAsset({
        assetId: "image-1",
        originalFilename: "bark.png",
        mediaKind: "image",
        approvalStatus: "invalid_consent",
      }),
    ]);

    expect(text()).not.toContain("invalid_consent");
    expect(text()).toContain("Not authorized");
    // Neither card is presented as approved or as expired.
    expect(text()).not.toContain("Approved");
    expect(text()).not.toContain("Expired");

    await act(async () => {
      root.unmount();
    });
  });

  it("keeps the unreviewed fallback for an image with no lifecycle row", async () => {
    const { root, text } = await mountPage([
      baseAsset({
        assetId: "image-2",
        originalFilename: "plain.png",
        mediaKind: "image",
        approvalStatus: null,
        processingStatus: null,
      }),
    ]);

    expect(text()).toContain("unreviewed");
    expect(text()).not.toContain("null");

    await act(async () => {
      root.unmount();
    });
  });
});
