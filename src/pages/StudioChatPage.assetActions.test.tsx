import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { AssetCardActions, cardAssetGone, restoredCard, uniqueCardAssetIds } from "./StudioChatPage";

const noop = () => undefined;

const renderActions = (
  kind: "image" | "model3d" | "code",
  status: "ready" | "approved" | "error",
  assetGone: boolean,
) =>
  renderToStaticMarkup(
    <AssetCardActions
      card={{ kind, status }}
      assetGone={assetGone}
      onApprove={noop}
      onMake3d={noop}
      onDeployUnity={noop}
    />,
  );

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
