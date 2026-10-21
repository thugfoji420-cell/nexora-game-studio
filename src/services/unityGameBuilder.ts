import { invoke } from "@tauri-apps/api/core";

// Multi-pass Unity game builder: one LLM call per file so a full-graphics
// game never truncates mid-file. One shared design brief keeps the files
// consistent, and the bundled NexoraKit raises the graphics floor — the
// generated gameplay code calls the kit instead of reinventing materials,
// lighting and VFX in every run.

/** One game file the builder generates in its own LLM call. */
export interface GameFileSpec {
  /** Written into the Unity project at this exact path. */
  relPath: string;
  /** The single responsibility of this file. */
  role: string;
  /** Hard requirements the generated code must meet. */
  mustDo: string[];
}

/** A file ready to write into the Unity project. */
export interface GeneratedGameFile {
  fileName: string;
  content: string;
}

/** The six game systems, each generated completely in its own LLM call. */
export const GAME_FILE_SPECS: GameFileSpec[] = [
  {
    relPath: "Assets/Scripts/Nexora/NexoraGameBootstrap.cs",
    role:
      "static [RuntimeInitializeOnLoadMethod(AfterSceneLoad)] bootstrap that assembles the whole playable scene at runtime when the user presses Play in ANY scene (zero manual scene setup)",
    mustDo: [
      "build ground, atmosphere and the full light rig through NexoraGraphicsKit (SetQuality, SetAtmosphere, BuildLightRig)",
      "spawn the environment, player, gameplay director, UI and game manager and wire their references directly in code",
      "call NexoraCameraKit.Vignette on the main camera and set the camera clear flags to match the skybox",
    ],
  },
  {
    relPath: "Assets/Scripts/Nexora/NexoraEnvironmentBuilder.cs",
    role: "the world: terrain/ground, themed props, obstacles and cover, background dressing",
    mustDo: [
      "build every visual with NexoraGraphicsKit.Create / Emissive materials using the brief's HDR palette",
      "layer the level: ground plane, mid-height props/cover, distant silhouette dressing",
      "place with purpose (lanes, arenas, sightlines) — no floating random clutter",
    ],
  },
  {
    relPath: "Assets/Scripts/Nexora/NexoraPlayerController.cs",
    role: "the player movement/interaction MonoBehaviour with game feel (the right input scheme for the genre)",
    mustDo: [
      "acceleration, grounding and responsive turning (WASD + mouse or the genre's scheme)",
      "camera follow via NexoraCameraKit.Follow and NexoraCameraKit.Shake on impacts/landings",
      "impact VFX via NexoraVfxKit.Burst and speed feedback via NexoraVfxKit.SpeedTrail where the genre fits",
    ],
  },
  {
    relPath: "Assets/Scripts/Nexora/NexoraGameplayDirector.cs",
    role: "the genre systems: enemies/obstacles/pickups/objectives, spawns and the difficulty ramp",
    mustDo: [
      "spawn and recycle waves with a smooth difficulty curve driven by time or score",
      "every hit, pickup and goal fires a themed NexoraVfxKit effect",
      "keep all logic self-contained and runtime-only (no scene-object references)",
    ],
  },
  {
    relPath: "Assets/Scripts/Nexora/NexoraUiDirector.cs",
    role: "the HUD and menus via OnGUI only (title, pause, score/health, win and lose screens)",
    mustDo: [
      "style to the brief's palette: bold type scale, translucent panels, clear hierarchy",
      "pure OnGUI — no scene wiring, no Canvas assets",
      "show score, health/objective progress and a restart action",
    ],
  },
  {
    relPath: "Assets/Scripts/Nexora/NexoraGameManager.cs",
    role: "the game rules and state machine: score, objectives, win/lose, restart and pacing",
    mustDo: [
      "win/lose detection plus a clean restart (runtime reset, not a fragile scene reload chain)",
      "pacing hooks the gameplay director reads (difficulty, spawn pressure)",
      "compile-safe without any audio or asset files",
    ],
  },
];

/** System prompt for the one small design call that drives every file. */
export const GAME_DESIGN_SYSTEM =
  "You are Nexora Studio's Unity game architect. Turn the user's request into a tight GAME DESIGN BRIEF in plain text (NO code): core loop and controls, win/lose rules, environment theme, HDR color palette (hex values), lighting mood, signature VFX moments, and the difficulty ramp. Maximum 250 words. This brief drives 6 C# files, so every decision must be concrete.";

/** Timeline label for one game-system pass in the per-file progress UI
 *  (just the file name — the step rows stay short). */
export function gamePassLabel(spec: GameFileSpec): string {
  return spec.relPath.split("/").pop() ?? spec.relPath;
}

/** One LLM call: system + user, returns the reply text. */
export function runGameBuilderCall(
  system: string,
  user: string,
  maxTokens: number,
): Promise<string> {
  return invoke<{ content: string }>("llm_chat_command", {
    messages: [
      { role: "system", content: system },
      { role: "user", content: user },
    ],
    maxTokens,
    temperature: 0.4,
  }).then((response) => response.content);
}

/** Extra contract paragraph when the optional high-end graphics mode is on. */
export const HIGH_END_GRAPHICS_RULE =
  'High-end URP mode is ON (the NexoraKit URP upgrade pass is installed): build hero and impact surfaces with NexoraUrpKit.GraphMaterial("Nexora/<Look>", ...) so imported Shader Graph shaders win automatically, and lean on the active bloom + ACES color grading — push HDR emissives and real lights instead of hand-rolled glow overlays or vignettes.';

/** System prompt for exactly one game file — the multi-pass contract. With
 *  `highEnd` the file may also lean on the URP upgrade pass
 *  (NexoraUrpKit.GraphMaterial + the installed post-processing). */
export function gameFileSystemPrompt(spec: GameFileSpec, highEnd = false): string {
  return [
    "You are Nexora Studio's Unity game architect writing EXACTLY ONE FILE of a complete, ready-to-play, full-graphics Unity game.",
    `Reply with exactly one file: the first line is '// FILE: ${spec.relPath}' and everything after it is the full C# code. NO markdown fences, NO prose.`,
    `File: ${spec.relPath}`,
    `Responsibility: ${spec.role}`,
    `Must do:\n${spec.mustDo.map((item) => `- ${item}`).join("\n")}`,
    "Rules: Unity 2021+ LTS built-in render pipeline with Shader.Find fallbacks, every class self-contained, no scene-object references (create everything at runtime), runtime-only — never reference UnityEditor or any editor-only API (AssetDatabase, EditorApplication, EditorUtility, MenuItem, …), not even behind #if UNITY_EDITOR, no TODOs, no external packages or assets. AAA graphics bar: layered materials with HDR color, a real light rig with shadows, fog + skybox atmosphere, particle flourishes — always through the NexoraKit helpers (already installed in Assets/Scripts/NexoraKit/): NexoraGraphicsKit (Create, Emissive, SetAtmosphere, SetQuality, AddLight, BuildLightRig), NexoraVfxKit (Burst, AmbientDust, GroundFog, SpeedTrail), NexoraCameraKit (Follow, Shake, Vignette).",
    highEnd ? HIGH_END_GRAPHICS_RULE : "",
    "Write the COMPLETE file — it must compile as-is.",
  ].filter(Boolean).join("\n\n");
}

/** User message for one file pass: the shared brief + the original request. */
export function gameFileUserPrompt(
  spec: GameFileSpec,
  design: string,
  originalPrompt: string,
  /** Why the previous attempt was rejected — fed back so the model can fix it. */
  rejection: string | null = null,
): string {
  return [
    `Shared design brief:\n${design}`,
    `Original request: ${originalPrompt}`,
    rejection
      ? `Your previous attempt was rejected: ${rejection}\nRewrite it as runtime-only Unity code — zero UnityEditor or editor-only API references.`
      : "",
    `Write ONLY ${spec.relPath} now.`,
  ].filter(Boolean).join("\n\n");
}

/** Parse one generated file: honors the '// FILE:' marker, strips stray
 *  markdown fences, and falls back to the expected path when the marker is
 *  missing. Empty content means the model returned nothing usable. */
export function parseSingleGeneratedFile(
  content: string,
  fallbackPath: string,
): GeneratedGameFile {
  const normalized = content.replace(/\r\n/g, "\n").trim();
  const withoutFences = normalized
    .replace(/^```[a-z]*\s*/i, "")
    .replace(/```\s*$/, "")
    .trim();
  const marker = withoutFences.match(/^\/\/\s*FILE:\s*(\S+)\s*$/im);
  const fileName = marker ? marker[1] : fallbackPath;
  const body = (marker ? withoutFences.replace(marker[0], "") : withoutFences).trim();
  return { fileName, content: body };
}

/** One editor-only API reference found in generated game code. */
export interface EditorApiRef {
  /** The offending token (e.g. "UnityEditor", "AssetDatabase", "[MenuItem"). */
  api: string;
  /** Short evidence excerpt of the offending source line. */
  evidence: string;
}

/** Evidence excerpts stay short enough for one work-step line. */
const MAX_REF_EVIDENCE_CHARS = 48;

function refEvidence(line: string): string {
  const flat = line.trim();
  return flat.length > MAX_REF_EVIDENCE_CHARS
    ? `${flat.slice(0, MAX_REF_EVIDENCE_CHARS - 1)}…`
    : flat;
}

/**
 * Blank every comment and string/char literal to spaces (line structure and
 * length kept) so API scanning sees only real code — a comment that merely
 * mentions UnityEditor must never reject an otherwise clean file.
 */
export function stripCommentsAndStrings(code: string): string {
  const out = code.split("");
  const blank = (index: number) => {
    if (out[index] !== "\n") out[index] = " ";
  };
  let i = 0;
  while (i < code.length) {
    const ch = code[i];
    const next = code[i + 1];
    if (ch === "/" && next === "/") {
      while (i < code.length && code[i] !== "\n") { blank(i); i += 1; }
      continue;
    }
    if (ch === "/" && next === "*") {
      blank(i); blank(i + 1); i += 2;
      while (i < code.length && !(code[i] === "*" && code[i + 1] === "/")) { blank(i); i += 1; }
      if (i < code.length) { blank(i); blank(i + 1); i += 2; }
      continue;
    }
    if (ch === "@" && next === '"') {
      // Verbatim string: backslashes are literal, "" is an escaped quote.
      blank(i); blank(i + 1); i += 2;
      while (i < code.length) {
        if (code[i] === '"' && code[i + 1] === '"') { blank(i); blank(i + 1); i += 2; continue; }
        if (code[i] === '"') { blank(i); i += 1; break; }
        blank(i); i += 1;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      const quote = ch;
      blank(i); i += 1;
      while (i < code.length && code[i] !== quote) {
        if (code[i] === "\\" && i + 1 < code.length) { blank(i); blank(i + 1); i += 2; continue; }
        blank(i); i += 1;
      }
      if (i < code.length) { blank(i); i += 1; }
      continue;
    }
    i += 1;
  }
  return out.join("");
}

/**
 * Editor-only API shapes rejected in generated game code. Word boundaries
 * keep runtime APIs safe (`RuntimeInitializeOnLoadMethod` never matches
 * `InitializeOnLoad`), and names a game could legitimately use as its own
 * identifiers (PlayerSettings, Selection, Undo, Handles) are only caught
 * through `UnityEditor` namespace usage — no false rejects on real games.
 */
const EDITOR_API_RULES: Array<{ api: string; pattern: RegExp }> = [
  { api: "UnityEditor", pattern: /\bUnityEditor/ },
  { api: "UNITY_EDITOR", pattern: /\bUNITY_EDITOR/ },
  { api: "AssetDatabase", pattern: /\bAssetDatabase\b/ },
  { api: "EditorApplication", pattern: /\bEditorApplication\b/ },
  { api: "EditorUtility", pattern: /\bEditorUtility\b/ },
  { api: "EditorGUILayout", pattern: /\bEditorGUILayout\b/ },
  { api: "EditorGUIUtility", pattern: /\bEditorGUIUtility\b/ },
  { api: "EditorGUI", pattern: /\bEditorGUI\b/ },
  { api: "EditorPrefs", pattern: /\bEditorPrefs\b/ },
  { api: "EditorWindow", pattern: /\bEditorWindow\b/ },
  { api: "EditorSceneManager", pattern: /\bEditorSceneManager\b/ },
  { api: "EditorBuildSettings", pattern: /\bEditorBuildSettings\b/ },
  { api: "EditorStyles", pattern: /\bEditorStyles\b/ },
  { api: "SerializedObject", pattern: /\bSerializedObject\b/ },
  { api: "SerializedProperty", pattern: /\bSerializedProperty\b/ },
  { api: "PropertyDrawer", pattern: /\bPropertyDrawer\b/ },
  { api: "PrefabUtility", pattern: /\bPrefabUtility\b/ },
  { api: "AssetPostprocessor", pattern: /\bAssetPostprocessor\b/ },
  { api: "ScriptableWizard", pattern: /\bScriptableWizard\b/ },
  { api: "AssemblyReloadEvents", pattern: /\bAssemblyReloadEvents\b/ },
  { api: "DidReloadScripts", pattern: /\bDidReloadScripts\b/ },
  { api: "InitializeOnLoad", pattern: /\bInitializeOnLoad/ },
  { api: "MenuItem", pattern: /\[\s*MenuItem\b/ },
  { api: "CustomEditor", pattern: /\[\s*CustomEditor\b/ },
  { api: "Editor base class", pattern: /:\s*Editor\b/ },
];

/**
 * The runtime-only guard: find every UnityEditor / editor-only API reference
 * in generated game code. Comments and string literals are ignored, so a
 * prose mention never rejects a clean file — but every real reference is a
 * violation: the generated game is runtime-only by contract, even behind
 * `#if UNITY_EDITOR`, because it must compile and run in player builds.
 */
export function findEditorApiRefs(code: string): EditorApiRef[] {
  const scanned = stripCommentsAndStrings(code);
  const lines = code.split("\n");
  const refs: EditorApiRef[] = [];
  for (const rule of EDITOR_API_RULES) {
    const match = rule.pattern.exec(scanned);
    if (!match) continue;
    const lineIndex = scanned.slice(0, match.index).split("\n").length - 1;
    refs.push({ api: rule.api, evidence: refEvidence(lines[lineIndex] ?? match[0]) });
  }
  return refs;
}

/** One-line rejection reason for the work-step log and the model retry. */
export function describeEditorApiRefs(refs: EditorApiRef[]): string {
  const apis = refs.map((ref) => ref.api).join(", ");
  return `editor-only API references (${apis}) — generated game code must be runtime-only`;
}

// ---------------------------------------------------------------------------
// NexoraKit — the bundled full-graphics floor (pure C#, Unity 2021+, works on
// the built-in pipeline and degrades gracefully under URP). The generated
// game code calls these helpers instead of reinventing graphics every run.
// ---------------------------------------------------------------------------

const NEXORA_GRAPHICS_KIT = `using UnityEngine;
using UnityEngine.Rendering;

namespace NexoraKit
{
    /// AAA graphics floor: material factory, atmosphere and a full light rig,
    /// all built in code. Unity 2021+ (built-in render pipeline; Shader.Find
    /// fallbacks keep it alive under URP).
    public static class NexoraGraphicsKit
    {
        private static Shader FindShader(string first, string second)
        {
            // URP renders the built-in Standard shader magenta — when a
            // Scriptable Render Pipeline is active the URP shader wins.
            var urpActive = GraphicsSettings.currentRenderPipeline != null;
            var shader = Shader.Find(urpActive ? second : first);
            if (shader == null) shader = Shader.Find(urpActive ? first : second);
            if (shader == null) shader = Shader.Find("Diffuse");
            if (shader == null) shader = Shader.Find("Unlit/Color");
            return shader;
        }

        private static void SetColor(Material material, string property, Color value)
        {
            if (material.HasProperty(property)) material.SetColor(property, value);
        }

        private static void SetFloat(Material material, string property, float value)
        {
            if (material.HasProperty(property)) material.SetFloat(property, value);
        }

        /// Layered PBR-ish material: HDR color, metallic/smoothness, optional emission.
        public static Material Create(Color color, float metallic, float smoothness, Color emission)
        {
            var material = new Material(FindShader("Standard", "Universal Render Pipeline/Lit"));
            SetColor(material, "_Color", color);
            SetColor(material, "_BaseColor", color);
            SetFloat(material, "_Metallic", metallic);
            SetFloat(material, "_Glossiness", smoothness);
            SetFloat(material, "_Smoothness", smoothness);
            if (emission.maxColorComponent > 0f)
            {
                SetColor(material, "_EmissionColor", emission);
                material.EnableKeyword("_EMISSION");
            }
            return material;
        }

        /// Glow material for accents, projectiles and hot spots.
        public static Material Emissive(Color color, float intensity)
        {
            return Create(color, 0f, 0.85f, color * intensity);
        }

        /// Fog + procedural skybox + flat ambient — instant atmosphere.
        public static void SetAtmosphere(Color fogColor, float fogDensity, Color ambient, Color skyTint)
        {
            RenderSettings.fog = true;
            RenderSettings.fogMode = FogMode.ExponentialSquared;
            RenderSettings.fogColor = fogColor;
            RenderSettings.fogDensity = fogDensity;
            RenderSettings.ambientMode = UnityEngine.Rendering.AmbientMode.Flat;
            RenderSettings.ambientLight = ambient;
            var sky = Shader.Find("Skybox/Procedural");
            if (sky != null)
            {
                var skyMaterial = new Material(sky);
                SetColor(skyMaterial, "_SkyTint", skyTint);
                SetFloat(skyMaterial, "_Exposure", 1.15f);
                RenderSettings.skybox = skyMaterial;
            }
        }

        /// Render quality for a AAA look on any GPU.
        public static void SetQuality(int antiAliasing, float shadowDistance)
        {
            QualitySettings.antiAliasing = antiAliasing;
            QualitySettings.shadowDistance = shadowDistance;
            QualitySettings.shadows = ShadowQuality.All;
            QualitySettings.shadowResolution = ShadowResolution.High;
            QualitySettings.anisotropicFiltering = AnisotropicFiltering.ForceEnable;
        }

        /// One shadow-casting (or accent) light, parented to the given host.
        public static Light AddLight(GameObject host, LightType type, Color color, float intensity, Vector3 position, Vector3 euler, float range, bool shadows)
        {
            var lightObject = new GameObject("NexoraKit Light");
            lightObject.transform.SetParent(host.transform, false);
            lightObject.transform.position = position;
            lightObject.transform.rotation = Quaternion.Euler(euler);
            var light = lightObject.AddComponent<Light>();
            light.type = type;
            light.color = color;
            light.intensity = intensity;
            light.range = range;
            light.shadows = shadows ? LightShadows.Soft : LightShadows.None;
            return light;
        }

        /// Warm key + cool fill + colored rim — a real three-point rig.
        public static void BuildLightRig(GameObject host, Color keyColor, Color fillColor, Color rimColor, Vector3 keyEuler)
        {
            AddLight(host, LightType.Directional, keyColor, 1.15f, host.transform.position, keyEuler, 100f, true);
            AddLight(host, LightType.Point, fillColor, 0.8f, host.transform.position + new Vector3(0f, 7f, -12f), Vector3.zero, 30f, false);
            AddLight(host, LightType.Point, rimColor, 1.0f, host.transform.position + new Vector3(0f, 5f, 14f), Vector3.zero, 26f, false);
        }
    }
}
`;

const NEXORA_VFX_KIT = `using UnityEngine;

namespace NexoraKit
{
    /// Reusable VFX built from ParticleSystems and TrailRenderers in code:
    /// bursts, ambient dust, ground fog and speed trails.
    public static class NexoraVfxKit
    {
        private static ParticleSystem MakeSystem(string name, Vector3 position, Color color, float glow)
        {
            var host = new GameObject(name);
            host.transform.position = position;
            var system = host.AddComponent<ParticleSystem>();
            var renderer = host.GetComponent<ParticleSystemRenderer>();
            renderer.material = NexoraGraphicsKit.Emissive(color, glow);
            var main = system.main;
            main.playOnAwake = true;
            main.startColor = color;
            return system;
        }

        /// One-shot impact/explosion burst at a world position.
        public static ParticleSystem Burst(Vector3 position, Color color, int count, float size, float life)
        {
            var system = MakeSystem("NexoraKit Burst", position, color, 2.2f);
            var main = system.main;
            main.loop = false;
            main.startSize = size;
            main.startSpeed = 6f;
            main.startLifetime = life;
            main.gravityModifier = 1.2f;
            main.maxParticles = count * 2;
            var emission = system.emission;
            emission.rateOverTime = 0f;
            emission.SetBursts(new[] { new ParticleSystem.Burst(0f, (short)count) });
            var shape = system.shape;
            shape.shapeType = ParticleSystemShapeType.Sphere;
            system.Play();
            Object.Destroy(system.gameObject, life + 1.5f);
            return system;
        }

        /// Slow floating dust — instant depth in any scene.
        public static ParticleSystem AmbientDust(Vector3 center, float radius, Color color)
        {
            var system = MakeSystem("NexoraKit Dust", center, color, 1.4f);
            var main = system.main;
            main.loop = true;
            main.startColor = new Color(color.r, color.g, color.b, 0.22f);
            main.startSize = 0.06f;
            main.startSpeed = 0.15f;
            main.startLifetime = 6f;
            main.maxParticles = 320;
            var emission = system.emission;
            emission.rateOverTime = 40f;
            var shape = system.shape;
            shape.shapeType = ParticleSystemShapeType.Sphere;
            shape.radius = radius;
            system.Play();
            return system;
        }

        /// Wide, slow mist hugging the ground plane.
        public static ParticleSystem GroundFog(Vector3 center, float radius, Color color)
        {
            var system = MakeSystem("NexoraKit GroundFog", center, color, 1f);
            var main = system.main;
            main.loop = true;
            main.startColor = new Color(color.r, color.g, color.b, 0.12f);
            main.startSize = 3.2f;
            main.startSpeed = 0.25f;
            main.startLifetime = 9f;
            main.maxParticles = 120;
            var emission = system.emission;
            emission.rateOverTime = 12f;
            var shape = system.shape;
            shape.shapeType = ParticleSystemShapeType.Sphere;
            shape.radius = radius;
            system.Play();
            return system;
        }

        /// Glowing speed trail behind a moving target.
        public static TrailRenderer SpeedTrail(Transform target, Color color, float time, float width)
        {
            var trail = target.gameObject.AddComponent<TrailRenderer>();
            trail.time = time;
            trail.startWidth = width;
            trail.endWidth = 0f;
            trail.minVertexDistance = 0.05f;
            trail.material = NexoraGraphicsKit.Emissive(color, 1.8f);
            return trail;
        }
    }
}
`;

const NEXORA_CAMERA_KIT = `using UnityEngine;

namespace NexoraKit
{
    /// Camera feel: smooth follow, screen shake and a procedural vignette
    /// overlay (no shader needed — works on every render pipeline).
    public static class NexoraCameraKit
    {
        /// Smooth-damp follow with a fixed world offset.
        public static void Follow(Transform cameraRig, Transform target, Vector3 offset, float damping)
        {
            var follow = cameraRig.GetComponent<NexoraCameraFollow>();
            if (follow == null) follow = cameraRig.gameObject.AddComponent<NexoraCameraFollow>();
            follow.target = target;
            follow.offset = offset;
            follow.damping = damping;
        }

        /// Punchy positional shake for impacts and explosions.
        public static void Shake(Camera camera, float amplitude, float duration)
        {
            var shake = camera.GetComponent<NexoraCameraShake>();
            if (shake == null) shake = camera.gameObject.AddComponent<NexoraCameraShake>();
            shake.Play(amplitude, duration);
        }

        /// Cinematic vignette overlay drawn on top of the frame.
        public static void Vignette(Camera camera, float strength, Color tint)
        {
            var vignette = camera.GetComponent<NexoraVignette>();
            if (vignette == null) vignette = camera.gameObject.AddComponent<NexoraVignette>();
            vignette.strength = strength;
            vignette.tint = tint;
        }
    }

    /// Smooth-damp camera follow (added on demand by NexoraCameraKit.Follow).
    public sealed class NexoraCameraFollow : MonoBehaviour
    {
        public Transform target;
        public Vector3 offset;
        public float damping = 6f;

        private void LateUpdate()
        {
            if (target == null) return;
            var desired = target.position + offset;
            var blend = 1f - Mathf.Exp(-damping * Time.deltaTime);
            transform.position = Vector3.Lerp(transform.position, desired, blend);
        }
    }

    /// Decaying positional shake (added on demand by NexoraCameraKit.Shake).
    public sealed class NexoraCameraShake : MonoBehaviour
    {
        private float amplitude;
        private float remaining;
        private float duration = 1f;
        private Vector3 basePosition;

        public void Play(float shakeAmplitude, float shakeDuration)
        {
            amplitude = shakeAmplitude;
            duration = Mathf.Max(0.01f, shakeDuration);
            remaining = duration;
            basePosition = transform.localPosition;
        }

        private void LateUpdate()
        {
            if (remaining <= 0f) return;
            remaining -= Time.deltaTime;
            var falloff = Mathf.Clamp01(remaining / duration);
            transform.localPosition = basePosition + Random.insideUnitSphere * (amplitude * falloff);
            if (remaining <= 0f) transform.localPosition = basePosition;
        }
    }

    /// Procedural vignette (added on demand by NexoraCameraKit.Vignette):
    /// a radial alpha texture drawn over the frame via OnGUI.
    public sealed class NexoraVignette : MonoBehaviour
    {
        public float strength = 0.35f;
        public Color tint = Color.black;

        private Texture2D gradient;

        private void OnGUI()
        {
            if (gradient == null) Build();
            GUI.color = new Color(tint.r, tint.g, tint.b, Mathf.Clamp01(strength));
            GUI.DrawTexture(new Rect(0f, 0f, Screen.width, Screen.height), gradient, ScaleMode.StretchToFill, true);
            GUI.color = Color.white;
        }

        private void Build()
        {
            const int size = 128;
            gradient = new Texture2D(size, size, TextureFormat.RGBA32, false);
            for (var y = 0; y < size; y++)
            {
                for (var x = 0; x < size; x++)
                {
                    var dx = (x + 0.5f) / size * 2f - 1f;
                    var dy = (y + 0.5f) / size * 2f - 1f;
                    var distance = Mathf.Clamp01(new Vector2(dx, dy).magnitude);
                    var alpha = Mathf.SmoothStep(0f, 1f, distance);
                    gradient.SetPixel(x, y, new Color(1f, 1f, 1f, alpha));
                }
            }
            gradient.Apply();
        }

        private void OnDestroy()
        {
            if (gradient != null) Destroy(gradient);
        }
    }
}
`;

// ---------------------------------------------------------------------------
// The optional high-end graphics mode: the URP upgrade pass. Installed on
// top of NexoraKit when the mode is on — switches the project to URP at
// runtime, installs bloom + color grading + ACES tonemapping, and prefers
// Shader Graph materials. Every URP type is resolved by name (reflection),
// so the pass compiles on the built-in pipeline too and simply waits for the
// URP package to resolve before lighting up.
// ---------------------------------------------------------------------------

const NEXORA_URP_KIT = `using UnityEngine;
using UnityEngine.Rendering;

namespace NexoraKit
{
    /// Optional high-end graphics mode — the URP upgrade pass. Installed only
    /// when high-end mode is on. On Play it upgrades the project to URP at
    /// runtime (pipeline asset + quality floor), installs post-processing
    /// (Bloom + Color Adjustments color grading + ACES tonemapping) and makes
    /// Shader Graph materials win when the project ships them. Every URP
    /// type is resolved by assembly-qualified name, so this file compiles on
    /// the built-in pipeline too.
    public static class NexoraUrpKit
    {
        private const string UrpAssetType = "UnityEngine.Rendering.Universal.UniversalRenderPipelineAsset, Unity.RenderPipelines.Universal.Runtime";
        private const string UrpRendererType = "UnityEngine.Rendering.Universal.UniversalRendererData, Unity.RenderPipelines.Universal.Runtime";
        private const string VolumeType = "UnityEngine.Rendering.Volume, Unity.RenderPipelines.Core.Runtime";
        private const string ProfileType = "UnityEngine.Rendering.VolumeProfile, Unity.RenderPipelines.Core.Runtime";
        private const string BloomType = "UnityEngine.Rendering.Universal.Bloom, Unity.RenderPipelines.Universal.Runtime";
        private const string ColorAdjustmentsType = "UnityEngine.Rendering.Universal.ColorAdjustments, Unity.RenderPipelines.Universal.Runtime";
        private const string TonemappingType = "UnityEngine.Rendering.Universal.Tonemapping, Unity.RenderPipelines.Universal.Runtime";

        private const System.Reflection.BindingFlags Flags = System.Reflection.BindingFlags.Public
            | System.Reflection.BindingFlags.NonPublic
            | System.Reflection.BindingFlags.Instance
            | System.Reflection.BindingFlags.Static;

        private static bool postFxInstalled;

        private static System.Type FindType(string assemblyQualifiedName)
        {
            var type = System.Type.GetType(assemblyQualifiedName);
            if (type != null) return type;
            var fullName = assemblyQualifiedName.Split(',')[0].Trim();
            foreach (var assembly in System.AppDomain.CurrentDomain.GetAssemblies())
            {
                type = assembly.GetType(fullName);
                if (type != null) return type;
            }
            return null;
        }

        /// True when a Scriptable Render Pipeline (URP) drives the cameras.
        public static bool IsUrpActive()
        {
            return GraphicsSettings.currentRenderPipeline != null;
        }

        /// Activate the high-end look: switch to URP, raise the quality floor
        /// and install bloom + color grading. Safe to call repeatedly — true
        /// once URP is live (post-processing rides along).
        public static bool EnableHighEnd()
        {
            try
            {
                if (!IsUrpActive() && !SwitchToUrp()) return false;
                QualitySettings.antiAliasing = 4;
                QualitySettings.shadows = ShadowQuality.All;
                QualitySettings.shadowResolution = ShadowResolution.VeryHigh;
                if (!postFxInstalled) postFxInstalled = InstallPostProcessing();
                return true;
            }
            catch (System.Exception error)
            {
                Debug.LogWarning("[NexoraKit] high-end upgrade failed: " + error.Message);
                return false;
            }
        }

        /// Shader Graph materials first: a graph named \`graphName\` under
        /// "Shader Graphs/" wins when the project ships one; the layered PBR
        /// fallback keeps every surface lit until then.
        public static Material GraphMaterial(string graphName, Color color, float metallic, float smoothness, Color emission)
        {
            var graph = Shader.Find("Shader Graphs/" + graphName);
            if (graph == null) return NexoraGraphicsKit.Create(color, metallic, smoothness, emission);
            var material = new Material(graph);
            if (material.HasProperty("_BaseColor")) material.SetColor("_BaseColor", color);
            if (material.HasProperty("_Color")) material.SetColor("_Color", color);
            if (material.HasProperty("_Metallic")) material.SetFloat("_Metallic", metallic);
            if (material.HasProperty("_Smoothness")) material.SetFloat("_Smoothness", smoothness);
            if (material.HasProperty("_Glossiness")) material.SetFloat("_Glossiness", smoothness);
            if (emission.maxColorComponent > 0f && material.HasProperty("_EmissionColor"))
            {
                material.SetColor("_EmissionColor", emission);
                material.EnableKeyword("_EMISSION");
            }
            return material;
        }

        /// Create the URP pipeline asset and hand the render pipeline over.
        private static bool SwitchToUrp()
        {
            var assetType = FindType(UrpAssetType);
            if (assetType == null) return false; // URP package still resolving
            var asset = CreatePipelineAsset(assetType);
            if (asset == null) return false;
            QualitySettings.renderPipeline = asset;
            SetStatic(typeof(GraphicsSettings), "defaultRenderPipeline", asset);
            SetStatic(typeof(GraphicsSettings), "renderPipelineAsset", asset);
            return true;
        }

        private static RenderPipelineAsset CreatePipelineAsset(System.Type assetType)
        {
            var rendererType = FindType(UrpRendererType);
            object renderer = rendererType == null ? null : ScriptableObject.CreateInstance(rendererType);
            if (renderer != null)
            {
                // UniversalRenderPipelineAsset.Create(rendererData) is internal — call it by name.
                var create = assetType.GetMethod("Create", Flags, null, new[] { rendererType }, null);
                if (create != null && create.Invoke(null, new[] { renderer }) is RenderPipelineAsset made) return made;
            }
            if (!(ScriptableObject.CreateInstance(assetType) is RenderPipelineAsset asset)) return null;
            if (renderer != null)
            {
                // Wire the renderer in by field when the factory is unavailable.
                var listField = assetType.GetField("m_RendererDataList", Flags);
                if (listField != null)
                {
                    var list = System.Array.CreateInstance(rendererType, 1);
                    list.SetValue(renderer, 0);
                    listField.SetValue(asset, list);
                }
                SetMember(asset, "m_DefaultRendererIndex", 0);
            }
            return asset;
        }

        /// Global Volume: Bloom + Color Adjustments (color grading) + ACES
        /// tonemapping — the cinematic finish the high-end mode is for.
        private static bool InstallPostProcessing()
        {
            var volumeType = FindType(VolumeType);
            var profileType = FindType(ProfileType);
            if (volumeType == null || profileType == null) return false;
            var profile = ScriptableObject.CreateInstance(profileType);
            var bloom = AddOverride(profile, BloomType);
            SetParameter(bloom, "threshold", 0.9f);
            SetParameter(bloom, "intensity", 1.2f);
            SetParameter(bloom, "scatter", 0.65f);
            var grading = AddOverride(profile, ColorAdjustmentsType);
            SetParameter(grading, "postExposure", 0.15f);
            SetParameter(grading, "contrast", 12f);
            SetParameter(grading, "saturation", 12f);
            SetParameter(grading, "colorFilter", new Color(1f, 0.97f, 0.92f));
            var tonemapping = AddOverride(profile, TonemappingType);
            SetParameter(tonemapping, "mode", "ACES");
            var host = new GameObject("NexoraKit High-End Volume");
            Object.DontDestroyOnLoad(host);
            var volume = host.AddComponent(volumeType);
            SetMember(volume, "isGlobal", true);
            SetMember(volume, "sharedProfile", profile);
            return true;
        }

        private static object AddOverride(object profile, string componentTypeName)
        {
            if (profile == null) return null;
            var componentType = FindType(componentTypeName);
            if (componentType == null) return null;
            var add = profile.GetType().GetMethod("Add", new[] { typeof(System.Type), typeof(bool) });
            return add == null ? null : add.Invoke(profile, new object[] { componentType, true });
        }

        private static void SetParameter(object component, string field, object value)
        {
            if (component == null) return;
            var info = component.GetType().GetField(field, Flags);
            var parameter = info == null ? null : info.GetValue(component);
            if (parameter == null) return;
            var parameterType = parameter.GetType();
            var state = parameterType.GetProperty("overrideState");
            if (state != null) state.SetValue(parameter, true);
            var valueProperty = parameterType.GetProperty("value");
            if (valueProperty == null) return;
            object converted;
            if (valueProperty.PropertyType.IsInstanceOfType(value)) converted = value;
            else if (valueProperty.PropertyType.IsEnum && value is string name) converted = System.Enum.Parse(valueProperty.PropertyType, name);
            else converted = System.Convert.ChangeType(value, valueProperty.PropertyType);
            valueProperty.SetValue(parameter, converted);
        }

        private static void SetMember(object target, string member, object value)
        {
            var type = target.GetType();
            var field = type.GetField(member, Flags);
            if (field != null) { field.SetValue(target, value); return; }
            var property = type.GetProperty(member, Flags);
            if (property != null && property.CanWrite) property.SetValue(target, value);
        }

        private static void SetStatic(System.Type type, string property, object value)
        {
            var info = type.GetProperty(property, Flags);
            if (info != null && info.CanWrite) info.SetValue(null, value);
        }
    }

    /// Applies the high-end look automatically — the upgrade pass is opt-in by
    /// file presence: this file is installed only in high-end mode.
    internal static class NexoraUrpAuto
    {
        [RuntimeInitializeOnLoadMethod(RuntimeInitializeLoadType.AfterSceneLoad)]
        private static void Apply()
        {
            var host = new GameObject("NexoraKit High-End Mode");
            Object.DontDestroyOnLoad(host);
            host.AddComponent<NexoraUrpDriver>();
        }
    }

    /// Retries the upgrade until the URP package resolves — Unity may still be
    /// importing it on the first Play after the manifest step.
    internal sealed class NexoraUrpDriver : MonoBehaviour
    {
        private int attempts;

        private void Update()
        {
            if (NexoraUrpKit.EnableHighEnd())
            {
                Destroy(gameObject);
                return;
            }
            if (++attempts >= 120)
            {
                Debug.LogWarning("[NexoraKit] high-end mode: URP did not activate (is the package still resolving?) — the game keeps the built-in look until it does.");
                Destroy(gameObject);
            }
        }
    }
}
`;

/** The bundled NexoraKit: installed into every generated game before the
 *  game's own scripts, so the AAA graphics floor is guaranteed. */
export const UNITY_GAME_KIT: GeneratedGameFile[] = [
  {
    fileName: "Assets/Scripts/NexoraKit/NexoraGraphicsKit.cs",
    content: NEXORA_GRAPHICS_KIT,
  },
  {
    fileName: "Assets/Scripts/NexoraKit/NexoraVfxKit.cs",
    content: NEXORA_VFX_KIT,
  },
  {
    fileName: "Assets/Scripts/NexoraKit/NexoraCameraKit.cs",
    content: NEXORA_CAMERA_KIT,
  },
];

/** The optional high-end graphics pass, installed on top of NexoraKit when
 *  the mode is on. Presence is the opt-in — the auto-driver inside activates
 *  URP + post-processing on Play. */
export const UNITY_URP_UPGRADE_KIT: GeneratedGameFile[] = [
  {
    fileName: "Assets/Scripts/NexoraKit/NexoraUrpKit.cs",
    content: NEXORA_URP_KIT,
  },
];
