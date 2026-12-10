import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { AssetCardActions, cardAssetGone, restoredCard, uniqueCardAssetIds } from "./StudioChatPage";
import type { AssetApprovalState } from "../services/orchestrator";

const noop = () => undefined;

const renderActions = (
  kind: "image" | "model3d" | "code",
  status: "ready" | "approved" | "deployed" | "error",
  assetGone: boolean,
  lifecycle?: AssetApprovalState | null,
) =>
  renderToStaticMarkup(
    <AssetCardActions
      card={{ kind, status }}
      assetGone={assetGone}
      lifecycle={lifecycle}
      onApprove={noop}
      onMake3d={noop}
      onDeployUnity={noop}
    />,
  );

const lifecycle = (overrides: Partial<AssetApprovalState> = {}): AssetApprovalState => ({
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

const delivered = {
  status: "delivered",
  revision: 1,
  createdAtMs: 1_000,
  completedAtMs: 2_000,
  unityProjectRoot: "C:/Unity",
  destinationFolder: "Assets/Props",
  importedAssetPath: "Assets/Props/hero.glb",
};

describe("cardAssetGone (restored card -> asset still in the project?)", () => {
  it("flags a card whose asset id is reported missing", () => {
    expect(cardAssetGone({ assetId: "01a16862-aaaa" }, ["01a16862-aaaa"])).toBe(true);
  });

  it("leaves a card alone when its asset still exists", () => {
    expect(cardAssetGone({ assetId: "01a16862-aaaa" }, ["01a1687e-gone"])).toBe(false);
    expect(cardAssetGone({ assetId: "01a16862-aaaa" }, [])).toBe(false);
  });

  it("ignores cards without an asset id (code, maintenance, plain replies)", () => {
    expect(cardAssetGone({}, ["anything"])).toBe(false);
    expect(cardAssetGone({ assetId: undefined }, ["anything"])).toBe(false);
  });
});

describe("restoredCard (a card coming back from saved history)", () => {
  it("clears the busy flag an interrupted click left behind", () => {
    expect(restoredCard({ kind: "image", status: "approved", label: "car", busy: true })).toEqual({
      kind: "image",
      status: "approved",
      label: "car",
      busy: false,
    });
  });

  it("has nothing to restore for a missing or malformed card", () => {
    expect(restoredCard(null)).toBeUndefined();
    expect(restoredCard(undefined)).toBeUndefined();
    expect(restoredCard("garbage")).toBeUndefined();
  });
});

describe("uniqueCardAssetIds (what the history restore asks about)", () => {
  it("collects each restored card's asset id once", () => {
    expect(
      uniqueCardAssetIds([
        { card: { kind: "image", assetId: "a" } },
        { card: { kind: "model3d", assetId: "b" } },
        { card: { kind: "model3d", assetId: "a" } },
      ]),
    ).toEqual(["a", "b"]);
  });

  it("skips messages without a card and cards without an asset", () => {
    expect(
      uniqueCardAssetIds([
        {},
        { card: undefined },
        { card: null },
        { card: { kind: "code", fileName: "Car.cs" } },
        { card: { kind: "image", assetId: "" } },
        { card: { kind: "image", assetId: "kept" } },
      ]),
    ).toEqual(["kept"]);
  });

  it("asks about nothing when the thread is only text", () => {
    expect(uniqueCardAssetIds([{ card: undefined }, { card: undefined }])).toEqual([]);
  });
});

describe("AssetCardActions (ready card actions in chat)", () => {
  it("offers Approve and Make 3D on a live ready image", () => {
    const html = renderActions("image", "ready", false);
    expect(html).toContain("✅ Approve");
    expect(html).toContain("🧊 Make a 3D asset from this");
    expect(html).not.toContain("studio-chat-card__stale");
  });

  it("keeps an approved image going: Continue to 3D, with no Approve left to click", () => {
    const html = renderActions("image", "approved", false);
    expect(html).toContain("🧊 Continue to 3D");
    expect(html).not.toContain("✅ Approve");
    expect(html).not.toContain("Make a 3D asset from this");
    expect(html).not.toContain("studio-chat-card__stale");
  });

  it("offers nothing more on an approved image whose asset was deleted", () => {
    const html = renderActions("image", "approved", true);
    expect(html).not.toContain("Continue to 3D");
    expect(html).toContain("studio-chat-card__stale");
  });

  it("offers Send to Unity (and no Approve) on an already-approved 3D asset", () => {
    const html = renderActions("model3d", "approved", false);
    expect(html).toContain("🎮 Send to Unity");
    expect(html).not.toContain("✅ Approve");
  });

  it("drops every action from a ready image whose asset was deleted", () => {
    const html = renderActions("image", "ready", true);
    expect(html).not.toContain("Approve");
    expect(html).not.toContain("Make a 3D asset from this");
    expect(html).toContain("studio-chat-card__stale");
    expect(html).toContain("no longer in the project");
  });

  it("drops Send to Unity from a 3D card whose asset was deleted", () => {
    const html = renderActions("model3d", "ready", true);
    expect(html).not.toContain("Send to Unity");
    expect(html).not.toContain("Approve");
    expect(html).toContain("studio-chat-card__stale");
  });

  it("leaves non-asset cards to their own actions", () => {
    const html = renderActions("code", "ready", true);
    expect(html).toBe("");
  });
});

describe("AssetCardActions (what the backend says about the asset, not just what the card remembers)", () => {
  it("keeps Send to Unity while the backend still authorizes the approval", () => {
    const html = renderActions("model3d", "approved", false, lifecycle({ delivery: delivered }));
    expect(html).toContain("🎮 Send to Unity");
    expect(html).toContain("Authorized");
    expect(html).toContain("imported into Unity");
  });

  it("drops Send to Unity and explains an expired consent, while keeping the past delivery visible", () => {
    const html = renderActions(
      "model3d",
      "approved",
      false,
      lifecycle({
        state: "invalid_consent",
        consentState: "expired",
        consentExpiresAtMs: 1_500,
        nextAction: "approve_again",
        reason: "the autonomy consent that authorized this approval expired on 1970-01-01 00:00 UTC",
        delivery: delivered,
      }),
    );
    expect(html).not.toContain("Send to Unity");
    expect(html).toContain("Not currently authorized");
    expect(html).toContain("expired");
    // Historical delivery is a fact, not a status the retirement overwrites.
    expect(html).toContain("imported into Unity");
    expect(html).toContain("studio-chat-card__stale");
  });

  it("says a finished run retired the grant rather than calling it a revocation", () => {
    const html = renderActions(
      "model3d",
      "deployed",
      false,
      lifecycle({
        state: "invalid_consent",
        consentState: "revoked",
        consentRetiredReason: "flow_completed",
        consentRetiredAtMs: 2_000,
        reason: "the autonomy consent that authorized this approval was retired when the autonomous run finished",
        delivery: delivered,
      }),
    );
    expect(html).toContain("retired when the autonomous run finished");
    expect(html).not.toContain("was revoked");
    expect(html).not.toContain("Send to Unity");
  });

  it("still offers re-approval on a ready card whose authorization is gone", () => {
    const html = renderActions(
      "model3d",
      "ready",
      false,
      lifecycle({ state: "invalid_consent", consentState: "missing", nextAction: "approve_again" }),
    );
    expect(html).toContain("✅ Approve");
    expect(html).not.toContain("Send to Unity");
  });

  it("behaves exactly as before until the backend answers", () => {
    const html = renderActions("model3d", "approved", false, null);
    expect(html).toContain("🎮 Send to Unity");
    expect(html).not.toContain("Not currently authorized");
  });

  it("does not offer a re-deploy from an already-deployed card until the backend confirms it", () => {
    expect(renderActions("model3d", "deployed", false, null)).toBe("");
    const confirmed = renderActions("model3d", "deployed", false, lifecycle({ delivery: delivered }));
    expect(confirmed).toContain("🎮 Send to Unity");
    expect(confirmed).toContain("Authorized");
  });
});

describe("AssetCardActions (remediation: next_action and image authorization)", () => {
  it("offers the re-approval the backend says it would accept on an approved 3D card", () => {
    const html = renderActions(
      "model3d",
      "approved",
      false,
      lifecycle({ state: "invalid_consent", nextAction: "approve_again", consentState: "expired" }),
    );
    // `nextAction: approve_again` is now actionable instead of a dead sentence.
    expect(html).toContain("✅ Approve again");
    expect(html).not.toContain("Send to Unity");
  });

  it("does not offer a second approval while the current one still authorizes", () => {
    const html = renderActions("model3d", "approved", false, lifecycle({ nextAction: "none" }));
    expect(html).not.toContain("Approve again");
    expect(html).toContain("🎮 Send to Unity");
  });

  it("hides Continue to 3D when the image authorization is gone", () => {
    const html = renderActions(
      "image",
      "approved",
      false,
      lifecycle({
        stage: "image_handoff",
        state: "invalid_consent",
        consentState: "revoked",
        nextAction: "approve_again",
        reason: "the autonomy consent that authorized this approval was revoked",
      }),
    );
    expect(html).not.toContain("Continue to 3D");
    expect(html).toContain("Not currently authorized");
    // The human can still re-approve, so the card is never a dead end.
    expect(html).toContain("✅ Approve again");
  });

  it("keeps Continue to 3D while the image approval is authorized", () => {
    const html = renderActions("image", "approved", false, lifecycle({ stage: "image_handoff" }));
    expect(html).toContain("🧊 Continue to 3D");
    expect(html).not.toContain("Not currently authorized");
  });
});
