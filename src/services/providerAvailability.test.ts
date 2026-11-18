import { describe, expect, it } from "vitest";
import { availabilityEvidence, availabilityLabel } from "./providers";
import type { AvailabilityStage } from "../types/providers";

const stages: AvailabilityStage[] = ["configured", "reachable", "authenticated", "tested"];

describe("provider availability ladder", () => {
  it("labels every stage", () => {
    expect(stages.map(availabilityLabel)).toEqual([
      "Configured",
      "Reachable",
      "Authenticated",
      "Tested",
    ]);
  });

  it("never claims more than each stage proves", () => {
    expect(availabilityEvidence("configured")).toContain("nothing has been probed");
    expect(availabilityEvidence("reachable")).toContain("unproven");
    expect(availabilityEvidence("authenticated")).toContain("no task has succeeded");
    expect(availabilityEvidence("tested")).toContain("finished successfully");
  });
});
