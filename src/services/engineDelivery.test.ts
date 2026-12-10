import { describe, expect, it } from "vitest";
import { presentFbxPublication, presentUnityFbxTwin } from "./engineDelivery";

describe("presentFbxPublication", () => {
  it("says nothing when there is no shared-contract publication information", () => {
    expect(presentFbxPublication(undefined)).toBeNull();
    expect(presentFbxPublication(null)).toBeNull();
  });

  it("names a finalised record distinctly, not as a generic success", () => {
    const note = presentFbxPublication("finalised");
    expect(note).not.toBeNull();
    expect(note).toMatch(/finalised/i);
    expect(note).not.toMatch(/not finalised/i);
  });

  it("reports a published-but-unfinalised twin as published, never as a failure", () => {
    const note = presentFbxPublication("unconfirmed");
    expect(note).not.toBeNull();
    expect(note).toMatch(/published and verified/i);
    expect(note).toMatch(/journal was not finalised/i);
    expect(note).toMatch(/will not be rolled back/i);
    expect(note).not.toMatch(/failed/i);
  });

  it("keeps absence, finalised and unconfirmed three separate states", () => {
    const states = new Set([
      presentFbxPublication(undefined),
      presentFbxPublication("finalised"),
      presentFbxPublication("unconfirmed"),
    ]);
    expect(states.size).toBe(3);
  });

  it("takes the record, not the message, as its input", () => {
    // A message that mentions the journal cannot change what the card says: the
    // helper has no message parameter at all.
    expect(presentFbxPublication(undefined)).toBeNull();
    expect(presentFbxPublication.length).toBe(1);
  });
});

describe("presentUnityFbxTwin", () => {
  it("says nothing when the deployment carried no contract information", () => {
    expect(presentUnityFbxTwin(null)).toBeNull();
    expect(presentUnityFbxTwin(undefined)).toBeNull();
    expect(presentUnityFbxTwin({})).toBeNull();
    expect(presentUnityFbxTwin({ fbxPublication: null, fbxNotPublished: null })).toBeNull();
  });

  it("reports a finalised twin as an ordinary success", () => {
    const note = presentUnityFbxTwin({ fbxPublication: "finalised" });
    expect(note).toMatchObject({ state: "finalised", tone: "good" });
    expect(note?.detail).toMatch(/journal.*finalised/i);
    expect(note?.title).not.toMatch(/not finalised|not published/i);
  });

  it("reports an unconfirmed publication as published, never as a refusal", () => {
    const note = presentUnityFbxTwin({ fbxPublication: "unconfirmed" });
    expect(note).toMatchObject({ state: "unconfirmed", tone: "warning" });
    expect(note?.title).toMatch(/not finalised/i);
    expect(note?.title).not.toMatch(/not published/i);
    expect(note?.detail).toMatch(/kept and will not be rolled back/i);
  });

  it("reports a refused twin as a warning inside a successful deployment", () => {
    const note = presentUnityFbxTwin({ fbxNotPublished: "converter_failed" });
    expect(note).toMatchObject({ state: "refused", tone: "warning" });
    expect(note?.detail).toContain("converter_failed");
    expect(note?.detail).toMatch(/not a deployment failure/i);
    expect(note?.detail).toMatch(/GLB.*retained/i);
    expect(note?.title).not.toMatch(/journal/i);
  });

  it("keeps the four states distinct", () => {
    const states = [
      presentUnityFbxTwin({}),
      presentUnityFbxTwin({ fbxPublication: "finalised" }),
      presentUnityFbxTwin({ fbxPublication: "unconfirmed" }),
      presentUnityFbxTwin({ fbxNotPublished: "converter_failed" }),
    ];
    expect(new Set(states.map((state) => state?.state ?? "none")).size).toBe(4);
  });

  it("never presents legacy or absent as finalised", () => {
    expect(presentUnityFbxTwin({})?.state).not.toBe("finalised");
    expect(presentUnityFbxTwin({ fbxNotPublished: null })?.state).not.toBe("finalised");
  });

  it("prefers the refusal when a payload carries both", () => {
    expect(
      presentUnityFbxTwin({ fbxPublication: "finalised", fbxNotPublished: "outside_root" })
        ?.state,
    ).toBe("refused");
  });
});
