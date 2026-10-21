import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { buildSceneLook } from "../services/gamePreview";
import {
  cameraLabel,
  GamePreviewPanel,
  resolveScenePalette,
} from "./GamePreviewPanel";

const GAME_CODE = `
NexoraGraphicsKit.SetAtmosphere(new Color(0.05f, 0.08f, 0.15f), 0.02f, new Color(0.2f, 0.25f, 0.35f), new Color(0.1f, 0.2f, 0.4f));
NexoraGraphicsKit.BuildLightRig(root, new Color(1f, 0.95f, 0.85f), new Color(0.5f, 0.6f, 0.8f), new Color(0.3f, 0.6f, 1f), new Vector3(50f, -30f, 0f));
NexoraGraphicsKit.Emissive(new Color(0.2f, 1f, 0.9f), 3f);
NexoraCameraKit.Follow(cameraRig, transform, new Vector3(0f, 6f, -10f), 8f);
NexoraCameraKit.Vignette(cam, 0.35f, Color.black);
NexoraCameraKit.Shake(cam, 0.2f, 0.15f);
`;

describe("resolveScenePalette (mockup colors from the extracted look)", () => {
  it("uses the scene's own sky, fog and hero colors", () => {
    const colors = resolveScenePalette(buildSceneLook([{ fileName: "game.cs", content: GAME_CODE }]));
    expect(colors.sky).toBe("#1a3366");
    expect(colors.fog).toBe("#0d1426");
    expect(colors.hero).toBe("#33ffe6"); // first material (the emissive beacon)
    expect(colors.fogOpacity).toBeGreaterThan(0.12); // density 0.02 lifts the band
    expect(colors.vignetteOpacity).toBeCloseTo(0.35 * 0.8);
  });

  it("falls back to a neutral night scene when nothing was found", () => {
    const colors = resolveScenePalette(buildSceneLook([]));
    expect(colors.sky).toBeTruthy();
    expect(colors.fog).toBeTruthy();
    expect(colors.ground).toBeTruthy();
    expect(colors.hero).toBeTruthy();
    expect(colors.vignetteOpacity).toBe(0);
    expect(colors.fogOpacity).toBe(0.12);
  });
});

describe("cameraLabel (what the code set up, in one line)", () => {
  it("lists follow offset, damping and shake when present", () => {
    const label = cameraLabel(buildSceneLook([{ fileName: "game.cs", content: GAME_CODE }]));
    expect(label).toContain("follow (0, 6, -10)");
    expect(label).toContain("damping 8");
    expect(label).toContain("shake on hit");
  });

  it("admits when the camera code says nothing", () => {
    expect(cameraLabel(buildSceneLook([]))).toBe("default follow");
  });
});

describe("GamePreviewPanel (the 2D look mockup in chat)", () => {
  const look = buildSceneLook([{ fileName: "game.cs", content: GAME_CODE }]);
  const html = renderToStaticMarkup(<GamePreviewPanel look={look} />);

  it("draws the scene bands in the extracted colors", () => {
    expect(html).toContain("game-preview__svg");
    expect(html).toContain("#1a3366"); // sky gradient top
    expect(html).toContain("#0d1426"); // fog band + gradient bottom
  });

  it("labels the light rig with roles and hex colors", () => {
    expect(html).toContain("key #fff2d9");
    expect(html).toContain("fill #8099cc");
    expect(html).toContain("rim #4d99ff");
  });

  it("draws the camera with its follow setup and the vignette overlay", () => {
    expect(html).toContain("camera · follow (0, 6, -10)");
    expect(html).toContain("game-preview__vignette");
  });

  it("draws the material swatches and the summary caption", () => {
    expect(html).toContain("materials");
    expect(html).toContain("game-preview__caption");
    expect(html).toContain("glowing");
    expect(html).toContain("game-preview__swatch"); // palette chips below the diagram
  });

  it("still renders a readable diagram when the code carries no look signals", () => {
    const empty = renderToStaticMarkup(<GamePreviewPanel look={buildSceneLook([])} />);
    expect(empty).toContain("game-preview__svg");
    expect(empty).toContain("default follow");
    expect(empty).toContain("no look signals found in the generated code yet");
    expect(empty).not.toContain("game-preview__vignette");
  });
});
