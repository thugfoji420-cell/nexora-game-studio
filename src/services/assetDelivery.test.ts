import { describe, expect, it } from "vitest";
import {
  deliveryBadgeClass,
  describeDeliveryDestination,
  presentDeliveryStatus,
  summarizeLatestDelivery,
} from "./assetDelivery";

describe("presentDeliveryStatus", () => {
  it("never calls an export a deployment", () => {
    expect(presentDeliveryStatus("ready_for_import")).toMatchObject({
      label: "Exported",
      tone: "warning",
    });
    expect(presentDeliveryStatus("delivered").label).toBe("Deployed");
    expect(presentDeliveryStatus("delivered").tone).toBe("good");
  });

  it("reports a failed delivery as a failure with its own reason", () => {
    expect(presentDeliveryStatus("failed")).toMatchObject({ label: "Failed", tone: "bad" });
  });

  it("keeps an unknown state readable instead of guessing", () => {
    const presentation = presentDeliveryStatus("quantum_upload");
    expect(presentation.label).toBe("quantum upload");
    expect(presentation.tone).toBe("neutral");
  });
});

describe("describeDeliveryDestination", () => {
  it("names the engine and the folder inside its project", () => {
    expect(
      describeDeliveryDestination({
        target: "Unity",
        projectRoot: "D:/Games/MyGame",
        destinationFolder: "Assets/Generated",
      }),
    ).toBe("Unity: D:/Games/MyGame/Assets/Generated");
  });

  it("does not invent a folder when none was recorded", () => {
    expect(
      describeDeliveryDestination({
        target: "Unity",
        projectRoot: "D:/Games/MyGame/",
        destinationFolder: "",
      }),
    ).toBe("Unity: D:/Games/MyGame");
  });
});

describe("summarizeLatestDelivery", () => {
  it("is null until a delivery exists", () => {
    expect(summarizeLatestDelivery({ unityDeliveryStatus: null, unityProjectRoot: null })).toBeNull();
  });

  it("uses the same honest wording as the history list", () => {
    expect(
      summarizeLatestDelivery({
        unityDeliveryStatus: "ready_for_import",
        unityProjectRoot: "D:/Games/MyGame",
      }),
    ).toBe("Exported · D:/Games/MyGame");
  });
});

describe("deliveryBadgeClass", () => {
  it("maps every tone to an existing badge modifier", () => {
    expect(deliveryBadgeClass("good")).toBe("ready");
    expect(deliveryBadgeClass("bad")).toBe("failed");
    expect(deliveryBadgeClass("warning")).toBe("warning");
    expect(deliveryBadgeClass("neutral")).toBe("pending");
  });
});
