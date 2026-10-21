import { describe, expect, it } from "vitest";

import {
  buildSceneLook,
  formatSceneVector,
  mixHex,
  parseSceneColor,
  parseSceneFloat,
  parseSceneVector3,
  rgbHex,
  sceneLookSummary,
} from "./gamePreview";

describe("color parsing (C# literals to display hex)", () => {
  it("parses float Color() triples, clamping HDR values", () => {
    expect(parseSceneColor("new Color(1f, 0.5f, 0f)")).toBe("#ff8000");
    expect(parseSceneColor("Color(0.12f, 0.9f, 1f)")).toBe("#1fe6ff");
    // HDR emission above 1 clamps to a full channel for display.
    expect(parseSceneColor("new Color(2.5f, 1f, 0.2f)")).toBe("#ffff33");
  });

  it("parses Color32 byte triples and named colors", () => {
    expect(parseSceneColor("new Color32(255, 64, 0, 255)")).toBe("#ff4000");
    expect(parseSceneColor("Color.cyan")).toBe("#00ffff");
    expect(parseSceneColor("Color.white")).toBe("#ffffff");
    expect(parseSceneColor("Color.nonsense")).toBe(null);
  });

  it("reads nothing out of a C# type declaration (kit signatures stay out)", () => {
    expect(parseSceneColor("Color fogColor")).toBe(null);
    expect(parseSceneColor("Color keyColor, Color fillColor")).toBe(null);
    expect(parseSceneFloat("float fogDensity")).toBe(null);
    expect(parseSceneVector3("Vector3 offset")).toBe(null);
  });
});

describe("number and vector parsing", () => {
  it("parses the first number, tolerating f suffixes", () => {
    expect(parseSceneFloat("0.35f")).toBe(0.35);
    expect(parseSceneFloat("12f")).toBe(12);
    expect(parseSceneFloat("no numbers here")).toBe(null);
    expect(parseSceneFloat("")).toBe(null);
  });

  it("parses Vector3 literals and formats them for the diagram label", () => {
    expect(parseSceneVector3("new Vector3(0f, 6f, -10f)")).toEqual([0, 6, -10]);
    expect(parseSceneVector3("Vector3(0.5f, 1.25f, 3f)")).toEqual([0.5, 1.25, 3]);
    expect(formatSceneVector([0, 6, -10])).toBe("0, 6, -10");
    expect(formatSceneVector([0.5, 1.25, 3])).toBe("0.5, 1.25, 3");
  });
});

describe("hex helpers", () => {
  it("converts and blends display colors", () => {
    expect(rgbHex(1, 0, 0)).toBe("#ff0000");
    expect(rgbHex(0, 0, 0)).toBe("#000000");
    expect(mixHex("#000000", "#ffffff", 0.5)).toBe("#808080");
    expect(mixHex("#ff0000", "#0000ff", 0)).toBe("#ff0000");
  });
});

// A trimmed-but-realistic slice of what the builder actually writes.
const GAME_CODE = `
public class NexoraGameBootstrap
{
    static void Build()
    {
        NexoraGraphicsKit.SetQuality(4, 120f);
        NexoraGraphicsKit.SetAtmosphere(new Color(0.05f, 0.08f, 0.15f), 0.012f, new Color(0.2f, 0.25f, 0.35f), new Color(0.1f, 0.2f, 0.4f));
        NexoraGraphicsKit.BuildLightRig(root, new Color(1f, 0.95f, 0.85f), new Color(0.5f, 0.6f, 0.8f), new Color(0.3f, 0.6f, 1f), new Vector3(50f, -30f, 0f));
        NexoraGraphicsKit.AddLight(host, LightType.Point, new Color(1f, 0.4f, 0.2f), 2.5f, new Vector3(4f, 2f, 0f), new Vector3(0f, 0f, 0f), 12f, true);
    }
}
public class NexoraEnvironmentBuilder
{
    static void Build()
    {
        var ground = NexoraGraphicsKit.Create(new Color(0.15f, 0.2f, 0.15f), 0.1f, 0.6f, new Color(0f, 0f, 0f));
        var beacon = NexoraGraphicsKit.Emissive(new Color(0.2f, 1f, 0.9f), 3f);
        var hero = NexoraUrpKit.GraphMaterial("Nexora/Look", new Color(0.8f, 0.2f, 0.2f), 0.7f, 0.9f, new Color(1f, 0.2f, 0.2f));
    }
}
public class NexoraPlayerController
{
    void LateUpdate()
    {
        NexoraCameraKit.Follow(cameraRig, transform, new Vector3(0f, 6f, -10f), 8f);
        NexoraCameraKit.Vignette(cam, 0.35f, Color.black);
        NexoraCameraKit.Shake(cam, 0.2f, 0.15f);
    }
}
`;

describe("buildSceneLook (lighting, materials and camera from generated code)", () => {
  const look = buildSceneLook([{ fileName: "game.cs", content: GAME_CODE }]);

  it("extracts the three-point rig and the extra point light", () => {
    const roles = look.lights.map((light) => light.role);
    expect(roles).toContain("key");
    expect(roles).toContain("fill");
    expect(roles).toContain("rim");
    expect(roles).toContain("point");
    const point = look.lights.find((light) => light.role === "point");
    expect(point?.color).toBe("#ff6633");
    expect(point?.intensity).toBe(2.5);
    const key = look.lights.find((light) => light.role === "key");
    expect(key?.color).toBe("#fff2d9");
  });

  it("extracts material recipes including emission glow", () => {
    expect(look.materials.length).toBeGreaterThanOrEqual(3);
    const ground = look.materials.find((m) => m.color === "#263326");
    expect(ground?.metallic).toBe(0.1);
    expect(ground?.smoothness).toBe(0.6);
    expect(ground?.emission).toBe(null); // black emission is not a glow
    const beacon = look.materials.find((m) => m.color === "#33ffe6");
    expect(beacon?.emission).toBe("#33ffe6");
    expect(beacon?.glow).toBe(3);
  });

  it("extracts the camera follow offset, vignette and shake", () => {
    expect(look.camera.followOffset).toEqual([0, 6, -10]);
    expect(look.camera.damping).toBe(8);
    expect(look.camera.vignette).toBe(0.35);
    expect(look.camera.vignetteTint).toBe("#000000");
    expect(look.camera.shake).toBe(true);
  });

  it("extracts the atmosphere block from SetAtmosphere", () => {
    expect(look.atmosphere.fogColor).toBe("#0d1426");
    expect(look.atmosphere.fogDensity).toBe(0.012);
    expect(look.atmosphere.skyTint).toBe("#1a3366");
    expect(look.atmosphere.ambient).toBe("#334059");
  });

  it("builds a palette from the look when the brief has no hex values", () => {
    expect(look.palette.length).toBeGreaterThan(0);
    expect(look.palette.length).toBeLessThanOrEqual(6);
    expect(look.palette.every((swatch) => /^#[0-9a-f]{6}$/.test(swatch))).toBe(true);
  });

  it("prefers the design brief's hex palette when present", () => {
    const withBrief = buildSceneLook(
      [{ fileName: "game.cs", content: GAME_CODE }],
      "Palette: #FF6B35 deep orange, #1B998B teal, #2E294E midnight.",
    );
    expect(withBrief.palette.slice(0, 3)).toEqual(["#ff6b35", "#1b998b", "#2e294e"]);
  });

  it("follows named locals to their values (generated code names colors first)", () => {
    const named = buildSceneLook([
      {
        fileName: "game.cs",
        content: `
          Color keyLight = new Color(1f, 0.9f, 0.8f);
          Color fillColor = new Color(0.4f, 0.5f, 0.7f);
          Color rimLight = fillColor;
          Vector3 camOffset = new Vector3(0f, 5f, -12f);
          float damp = 6f;
          NexoraGraphicsKit.BuildLightRig(root, keyLight, fillColor, rimLight, new Vector3(50f, -30f, 0f));
          NexoraCameraKit.Follow(rig, target, camOffset, damp);
        `,
      },
    ]);
    expect(named.lights.find((light) => light.role === "key")?.color).toBe("#ffe6cc");
    // Alias chains resolve too (rimLight = fillColor).
    expect(named.lights.find((light) => light.role === "rim")?.color).toBe("#6680b3");
    expect(named.camera.followOffset).toEqual([0, 5, -12]);
    expect(named.camera.damping).toBe(6);
  });

  it("returns an empty look for code with no NexoraKit calls (declarations only)", () => {
    const kitSignature = `
      public static void SetAtmosphere(Color fogColor, float fogDensity, Color ambient, Color skyTint)
      public static void BuildLightRig(GameObject host, Color keyColor, Color fillColor, Color rimColor, Vector3 keyEuler)
      public static void Follow(Transform cameraRig, Transform target, Vector3 offset, float damping)
    `;
    const empty = buildSceneLook([{ fileName: "kit.cs", content: kitSignature }]);
    expect(empty.lights).toEqual([]);
    expect(empty.materials).toEqual([]);
    expect(empty.camera.followOffset).toBe(null);
    expect(empty.atmosphere.fogColor).toBe(null);
  });
});

describe("sceneLookSummary (one-line caption under the mockup)", () => {
  it("describes lighting, fog, materials and camera when they exist", () => {
    const summary = sceneLookSummary(
      buildSceneLook([{ fileName: "game.cs", content: GAME_CODE }]),
    );
    expect(summary).toContain("lighting:");
    expect(summary).toContain("key #fff2d9");
    expect(summary).toContain("fog #0d1426");
    expect(summary).toContain("glowing");
    expect(summary).toContain("follow (0, 6, -10)");
    expect(summary).toContain("vignette 0.35");
    expect(summary).toContain("shake");
  });

  it("says so plainly when the code carries no look signals", () => {
    expect(sceneLookSummary(buildSceneLook([]))).toBe(
      "no look signals found in the generated code yet",
    );
  });
});
