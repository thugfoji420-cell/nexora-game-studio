import { describe, expect, it } from "vitest";
import {
  categoryLabel,
  detailLabel,
  engineLabel,
  eventTone,
  formatDetailValue,
  formatDurationMs,
  ownershipLabel,
  presentTimelineError,
} from "./engineTimeline";

describe("engine timeline presentation", () => {
  it("labels categories, engines and ownership without guessing", () => {
    expect(categoryLabel("recovery")).toBe("Recovery");
    expect(engineLabel("hunyuan3d")).toBe("Hunyuan3D");
    expect(engineLabel("unknown-engine")).toBe("unknown-engine");
    expect(ownershipLabel("nexora")).toBe("Started by Nexora");
    expect(ownershipLabel("external")).toBe("External service");
    expect(ownershipLabel("none")).toBe("Not running");
  });

  it("tones failures, recovery and healthy events differently", () => {
    expect(eventTone("startup_failed")).toBe("bad");
    expect(eventTone("restart_blocked")).toBe("warning");
    expect(eventTone("startup_succeeded")).toBe("good");
    expect(eventTone("state_changed")).toBe("muted");
  });

  it("formats durations and detail values for humans", () => {
    expect(formatDurationMs(420)).toBe("420 ms");
    expect(formatDurationMs(4200)).toBe("4.2 s");
    expect(formatDurationMs(120_000)).toBe("2 min");
    expect(formatDurationMs(undefined)).toBe("—");
    expect(formatDetailValue(true)).toBe("yes");
    expect(formatDetailValue(["a", 2])).toBe("a, 2");
    expect(detailLabel("probeFailureKind")).toBe("Probe failure kind");
    expect(detailLabel("elapsed_ms")).toBe("Elapsed ms");
  });

  it("presents a missing timeline as an explanation, not a stack trace", () => {
    expect(presentTimelineError("disk full")).toBe("disk full");
    expect(presentTimelineError(new Error("locked"))).toBe("locked");
    expect(presentTimelineError(undefined)).toBe(
      "The engine timeline could not be loaded.",
    );
  });
});
