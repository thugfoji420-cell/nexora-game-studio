import { describe, expect, it } from "vitest";

import {
  describeEditorApiRefs,
  findEditorApiRefs,
  GAME_DESIGN_SYSTEM,
  GAME_FILE_SPECS,
  gameFileSystemPrompt,
  gameFileUserPrompt,
  gamePassLabel,
  HIGH_END_GRAPHICS_RULE,
  parseSingleGeneratedFile,
  stripCommentsAndStrings,
  UNITY_GAME_KIT,
  UNITY_URP_UPGRADE_KIT,
} from "./unityGameBuilder";

describe("GAME_FILE_SPECS (multi-pass AAA game contract)", () => {
  it("generates six complete systems, each in its own pass", () => {
    expect(GAME_FILE_SPECS).toHaveLength(6);
    for (const spec of GAME_FILE_SPECS) {
      expect(spec.relPath.startsWith("Assets/Scripts/Nexora/")).toBe(true);
      expect(spec.relPath.endsWith(".cs")).toBe(true);
      expect(spec.role.length).toBeGreaterThan(20);
      expect(spec.mustDo.length).toBeGreaterThanOrEqual(3);
    }
    const names = GAME_FILE_SPECS.map((spec) => spec.relPath);
    expect(new Set(names).size).toBe(names.length);
    expect(names).toContain("Assets/Scripts/Nexora/NexoraGameBootstrap.cs");
    expect(names).toContain("Assets/Scripts/Nexora/NexoraPlayerController.cs");
    expect(names).toContain("Assets/Scripts/Nexora/NexoraGameManager.cs");
  });

  it("pins the single-file reply contract and the AAA graphics bar", () => {
    const spec = GAME_FILE_SPECS[0];
    const system = gameFileSystemPrompt(spec);
    expect(system).toContain(`// FILE: ${spec.relPath}`);
    expect(system).toContain("EXACTLY ONE FILE");
    expect(system).toContain("Unity 2021+ LTS");
    expect(system).toContain("NexoraGraphicsKit");
    expect(system).toContain("NexoraVfxKit");
    expect(system).toContain("NexoraCameraKit");
    expect(system).toContain("no scene-object references");
    expect(system).toContain("must compile as-is");
  });

  it("names every pass for the per-file progress UI", () => {
    // The Studio chat timeline shows all 6 passes upfront, labeled by file.
    expect(GAME_FILE_SPECS.map(gamePassLabel)).toEqual([
      "NexoraGameBootstrap.cs",
      "NexoraEnvironmentBuilder.cs",
      "NexoraPlayerController.cs",
      "NexoraGameplayDirector.cs",
      "NexoraUiDirector.cs",
      "NexoraGameManager.cs",
    ]);
  });

  it("drives every file from the shared design brief", () => {
    const spec = GAME_FILE_SPECS[1];
    const user = gameFileUserPrompt(spec, "BRIEF: neon racer", "make a neon racing game");
    expect(user).toContain("BRIEF: neon racer");
    expect(user).toContain("make a neon racing game");
    expect(user).toContain(`Write ONLY ${spec.relPath} now.`);
    expect(GAME_DESIGN_SYSTEM).toContain("GAME DESIGN BRIEF");
    expect(GAME_DESIGN_SYSTEM).toContain("250 words");
  });

  it("feeds the rejection back so the retry can fix exactly that", () => {
    const spec = GAME_FILE_SPECS[1];
    const retry = gameFileUserPrompt(
      spec,
      "BRIEF",
      "prompt",
      "editor-only API references (UnityEditor) — generated game code must be runtime-only",
    );
    expect(retry).toContain("was rejected");
    expect(retry).toContain("editor-only API references (UnityEditor)");
    expect(retry).toContain("runtime-only");
    expect(retry).toContain(`Write ONLY ${spec.relPath} now.`);
  });
});

describe("stripCommentsAndStrings", () => {
  it("blanks comments and literals but keeps code, length and line structure", () => {
    const code = 'a(); // UnityEditor\nb("AssetDatabase"); /* EditorPrefs */\nc();';
    const stripped = stripCommentsAndStrings(code);
    expect(stripped).not.toContain("UnityEditor");
    expect(stripped).not.toContain("AssetDatabase");
    expect(stripped).not.toContain("EditorPrefs");
    expect(stripped.length).toBe(code.length);
    expect(stripped.split("\n").length).toBe(3);
    expect(stripped).toContain("a();");
    expect(stripped).toContain("b(");
    expect(stripped).toContain("c();");
  });

  it("handles escaped quotes and verbatim strings", () => {
    expect(stripCommentsAndStrings('s = "a \\\" UnityEditor";')).not.toContain("UnityEditor");
    expect(stripCommentsAndStrings('p = @"C:\\UnityEditor\\x"; t();')).toContain("t();");
  });
});

describe("findEditorApiRefs — runtime-only guard before the project write", () => {
  it("rejects UnityEditor references in every form", () => {
    for (const code of [
      "using UnityEditor;",
      "using UnityEditor.SceneManagement;",
      "void M() { UnityEditor.EditorUtility.SetDirty(this); }",
      "using static UnityEditor.PlayerSettings;",
      "using UEditor = UnityEditor;",
    ]) {
      expect(findEditorApiRefs(code).map((r) => r.api)).toContain("UnityEditor");
    }
  });

  it("rejects editor-only APIs and editor tooling shapes", () => {
    const apis = findEditorApiRefs(`
      AssetDatabase.Refresh();
      EditorApplication.isPlaying = false;
      [MenuItem("Tools/Gen")]
      static void Gen() {}
      [CustomEditor(typeof(Thing))]
      class Inspector : Editor {}
    `).map((r) => r.api);
    for (const api of [
      "AssetDatabase",
      "EditorApplication",
      "MenuItem",
      "CustomEditor",
      "Editor base class",
    ]) {
      expect(apis).toContain(api);
    }
  });

  it("rejects editor-conditional code too — the generated game is runtime-only", () => {
    const apis = findEditorApiRefs('#if UNITY_EDITOR\nDebug.Log("x");\n#endif').map((r) => r.api);
    expect(apis).toContain("UNITY_EDITOR");
  });

  it("ignores mentions inside comments and string literals", () => {
    expect(
      findEditorApiRefs(
        '// UnityEditor is banned\n/* AssetDatabase too */\nDebug.Log("EditorApplication");',
      ),
    ).toEqual([]);
  });

  it("never false-positives on the runtime APIs the game code actually uses", () => {
    expect(
      findEditorApiRefs(`
        [RuntimeInitializeOnLoadMethod(RuntimeInitializeLoadType.AfterSceneLoad)]
        static void Boot() { var rig = new GameObject("LightRig"); }
      `),
    ).toEqual([]);
  });

  it("keeps the bundled kits clean — the guard never trips on kit writes", () => {
    for (const file of [...UNITY_GAME_KIT, ...UNITY_URP_UPGRADE_KIT]) {
      expect(findEditorApiRefs(file.content), file.fileName).toEqual([]);
    }
  });

  it("describes the rejection with the offending APIs and evidence", () => {
    const refs = findEditorApiRefs("using UnityEditor;\nAssetDatabase.Refresh();");
    expect(refs.length).toBeGreaterThanOrEqual(2);
    for (const ref of refs) expect(ref.evidence.length).toBeGreaterThan(0);
    const description = describeEditorApiRefs(refs);
    expect(description).toContain("UnityEditor");
    expect(description).toContain("AssetDatabase");
    expect(description).toContain("runtime-only");
  });
});

describe("parseSingleGeneratedFile (one pass, one file)", () => {
  it("honors the // FILE: marker and strips stray fences", () => {
    const parsed = parseSingleGeneratedFile(
      "```csharp\n// FILE: Assets/Scripts/Nexora/NexoraUiDirector.cs\nclass Ui {}\n```",
      "Assets/Scripts/Nexora/NexoraUiDirector.cs",
    );
    expect(parsed.fileName).toBe("Assets/Scripts/Nexora/NexoraUiDirector.cs");
    expect(parsed.content).toBe("class Ui {}");
  });

  it("falls back to the expected path when the marker is missing", () => {
    const parsed = parseSingleGeneratedFile("class Bootstrap {}", "Assets/Scripts/Nexora/NexoraGameBootstrap.cs");
    expect(parsed.fileName).toBe("Assets/Scripts/Nexora/NexoraGameBootstrap.cs");
    expect(parsed.content).toBe("class Bootstrap {}");
  });

  it("reports empty content when the model returned nothing usable", () => {
    expect(parseSingleGeneratedFile("```", "x.cs").content).toBe("");
    expect(parseSingleGeneratedFile("", "x.cs").content).toBe("");
  });
});

describe("UNITY_GAME_KIT (bundled full-graphics floor)", () => {
  it("ships the three kit systems with balanced C# and the kit namespace", () => {
    expect(UNITY_GAME_KIT.map((file) => file.fileName)).toEqual([
      "Assets/Scripts/NexoraKit/NexoraGraphicsKit.cs",
      "Assets/Scripts/NexoraKit/NexoraVfxKit.cs",
      "Assets/Scripts/NexoraKit/NexoraCameraKit.cs",
    ]);
    for (const file of UNITY_GAME_KIT) {
      expect(file.content).toContain("using UnityEngine;");
      expect(file.content).toContain("namespace NexoraKit");
      expect(file.content).not.toContain("TODO");
      // Balanced braces — cheap syntax sanity without a C# compiler here.
      const opens = (file.content.match(/\{/g) ?? []).length;
      const closes = (file.content.match(/\}/g) ?? []).length;
      expect(opens).toBe(closes);
    }
  });

  it("exposes exactly the API the generated game code is told to call", () => {
    const kit = UNITY_GAME_KIT.map((file) => file.content).join("\n");
    for (const api of [
      "public static Material Create(",
      "public static Material Emissive(",
      "public static void SetAtmosphere(",
      "public static void SetQuality(",
      "public static Light AddLight(GameObject host,",
      "public static void BuildLightRig(",
      "public static ParticleSystem Burst(",
      "public static ParticleSystem AmbientDust(",
      "public static ParticleSystem GroundFog(",
      "public static TrailRenderer SpeedTrail(",
      "public static void Follow(",
      "public static void Shake(",
      "public static void Vignette(",
    ]) {
      expect(kit).toContain(api);
    }
  });

  it("picks the URP shader whenever a render pipeline is active (no magenta under URP)", () => {
    // The base kit's FindShader must prefer "Universal Render Pipeline/Lit"
    // under URP — the built-in Standard shader renders magenta there.
    const graphics = UNITY_GAME_KIT.find((file) => file.fileName.endsWith("NexoraGraphicsKit.cs"));
    expect(graphics).toBeDefined();
    expect(graphics!.content).toContain("GraphicsSettings.currentRenderPipeline");
  });
});

describe("UNITY_URP_UPGRADE_KIT (optional high-end graphics mode)", () => {
  it("ships one self-contained pass file with balanced C#", () => {
    expect(UNITY_URP_UPGRADE_KIT.map((file) => file.fileName)).toEqual([
      "Assets/Scripts/NexoraKit/NexoraUrpKit.cs",
    ]);
    for (const file of UNITY_URP_UPGRADE_KIT) {
      expect(file.content).toContain("using UnityEngine;");
      expect(file.content).toContain("namespace NexoraKit");
      expect(file.content).not.toContain("TODO");
      const opens = (file.content.match(/\{/g) ?? []).length;
      const closes = (file.content.match(/\}/g) ?? []).length;
      expect(opens).toBe(closes);
    }
  });

  it("resolves every URP type by name so it compiles on the built-in pipeline too", () => {
    const urp = UNITY_URP_UPGRADE_KIT[0].content;
    // No static URP references — the pass must compile even before the URP
    // package resolves, then light up once it does.
    expect(urp).not.toContain("using UnityEngine.Rendering.Universal");
    for (const typeName of [
      "UnityEngine.Rendering.Universal.UniversalRenderPipelineAsset, Unity.RenderPipelines.Universal.Runtime",
      "UnityEngine.Rendering.Universal.UniversalRendererData, Unity.RenderPipelines.Universal.Runtime",
      "UnityEngine.Rendering.Volume, Unity.RenderPipelines.Core.Runtime",
      "UnityEngine.Rendering.VolumeProfile, Unity.RenderPipelines.Core.Runtime",
      "UnityEngine.Rendering.Universal.Bloom, Unity.RenderPipelines.Universal.Runtime",
      "UnityEngine.Rendering.Universal.ColorAdjustments, Unity.RenderPipelines.Universal.Runtime",
      "UnityEngine.Rendering.Universal.Tonemapping, Unity.RenderPipelines.Universal.Runtime",
    ]) {
      expect(urp).toContain(typeName);
    }
  });

  it("installs the post-processing the mode promises: bloom + color grading + ACES", () => {
    const urp = UNITY_URP_UPGRADE_KIT[0].content;
    // Bloom.
    expect(urp).toContain('SetParameter(bloom, "threshold", 0.9f)');
    expect(urp).toContain('SetParameter(bloom, "intensity", 1.2f)');
    // Color Adjustments (color grading).
    expect(urp).toContain('SetParameter(grading, "postExposure"');
    expect(urp).toContain('SetParameter(grading, "contrast"');
    expect(urp).toContain('SetParameter(grading, "saturation"');
    expect(urp).toContain('SetParameter(grading, "colorFilter"');
    // Tonemapping + a global volume hosting the stack.
    expect(urp).toContain('SetParameter(tonemapping, "mode", "ACES")');
    expect(urp).toContain('SetMember(volume, "isGlobal", true)');
  });

  it("prefers Shader Graph materials and keeps the PBR fallback", () => {
    const urp = UNITY_URP_UPGRADE_KIT[0].content;
    expect(urp).toContain("public static Material GraphMaterial(");
    expect(urp).toContain('Shader.Find("Shader Graphs/" + graphName)');
    expect(urp).toContain("NexoraGraphicsKit.Create(color, metallic, smoothness, emission)");
  });

  it("exposes the API and self-activates on Play (file presence is the opt-in)", () => {
    const urp = UNITY_URP_UPGRADE_KIT[0].content;
    expect(urp).toContain("public static bool IsUrpActive(");
    expect(urp).toContain("public static bool EnableHighEnd(");
    expect(urp).toContain("[RuntimeInitializeOnLoadMethod");
    expect(urp).toContain("NexoraUrpDriver");
    // The pipeline switch happens at runtime — URP package present is enough.
    expect(urp).toContain("QualitySettings.renderPipeline = asset");
  });
});

describe("gameFileSystemPrompt high-end contract", () => {
  it("steers hero surfaces to Shader Graph materials only in high-end mode", () => {
    const spec = GAME_FILE_SPECS[1];
    const highEnd = gameFileSystemPrompt(spec, true);
    expect(highEnd).toContain(HIGH_END_GRAPHICS_RULE);
    expect(highEnd).toContain("NexoraUrpKit.GraphMaterial");
    expect(highEnd).toContain("Shader Graph");
    // The default contract stays exactly as pinned — no URP talk.
    const standard = gameFileSystemPrompt(spec);
    expect(standard).not.toContain("NexoraUrpKit");
    expect(standard).not.toContain(HIGH_END_GRAPHICS_RULE);
  });
});
