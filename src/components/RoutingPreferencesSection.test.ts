import { describe, expect, it } from "vitest";

import {
  PREFERENCE_KINDS,
  PREFERENCE_TASKS,
  addPreferenceEntry,
  isExclusionKind,
  preferenceDraftError,
  removePreferenceEntry,
} from "./RoutingPreferencesSection";
import type { RoutingPreferenceEntry } from "../types/routing";

const entry = (
  kind: RoutingPreferenceEntry["kind"],
  target: string,
  task: RoutingPreferenceEntry["task"] = null,
): RoutingPreferenceEntry => ({ kind, target, task });

describe("explicit routing preference editing", () => {
  it("separates soft preferences from hard exclusions", () => {
    expect(isExclusionKind("prefer_provider")).toBe(false);
    expect(isExclusionKind("prefer_model")).toBe(false);
    expect(isExclusionKind("avoid_provider")).toBe(true);
    expect(isExclusionKind("avoid_model")).toBe(true);
    expect(PREFERENCE_KINDS).toHaveLength(4);
  });

  it("only offers tasks the router can actually decide", () => {
    const values = PREFERENCE_TASKS.map((task) => task.value);
    expect(values).toContain("text_to_image");
    expect(values).toContain("text_to_3d");
    expect(values).not.toContain("image_to_image");
  });

  it("rejects an empty identifier", () => {
    expect(preferenceDraftError([], entry("prefer_provider", "   "))).toContain(
      "identifier",
    );
  });

  it("rejects a duplicate in the same scope and allows another scope", () => {
    const saved = [entry("prefer_provider", "cloud.gemini")];
    expect(
      preferenceDraftError(saved, entry("prefer_provider", "  CLOUD.GEMINI ")),
    ).toContain("already configured");
    expect(
      preferenceDraftError(
        saved,
        entry("prefer_provider", "cloud.gemini", "text_to_image"),
      ),
    ).toBeNull();
  });

  it("rejects preferring and excluding the same target in one scope", () => {
    const saved = [entry("prefer_provider", "cloud.gemini")];
    expect(
      preferenceDraftError(saved, entry("avoid_provider", "cloud.gemini")),
    ).toContain("both preferred and excluded");
  });

  it("keeps a provider and a model of the same name apart", () => {
    const saved = [entry("prefer_provider", "sdxl")];
    expect(preferenceDraftError(saved, entry("prefer_model", "sdxl"))).toBeNull();
  });

  it("adds and removes entries without mutating the saved list", () => {
    const saved = [entry("prefer_model", "sdxl")];
    const added = addPreferenceEntry(saved, entry("avoid_model", "flux"));
    expect(saved).toHaveLength(1);
    expect(added).toHaveLength(2);
    expect(removePreferenceEntry(added, 0).map((item) => item.target)).toEqual([
      "flux",
    ]);
    expect(added).toHaveLength(2);
    expect(removePreferenceEntry(added, 9)).toHaveLength(2);
  });
});
