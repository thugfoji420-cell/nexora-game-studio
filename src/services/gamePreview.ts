// Game look preview: pull the lighting, materials and camera the generated
// Unity code actually sets up (NexoraKit call sites) so the Studio chat can
// draw a 2D mockup of the scene BEFORE the user opens Unity. Pure string
// analysis like the graphics report — no engine, no renderer, no network.

/** One light source the game code places. */
export interface SceneLight {
  /** key/fill/rim from `BuildLightRig`, otherwise the LightType lowercased. */
  role: "key" | "fill" | "rim" | "point" | "spot" | "directional" | "area" | "other";
  /** #rrggbb display color (HDR values clamp to full channel). */
  color: string;
  intensity: number | null;
}

/** One material recipe the game code builds. */
export interface SceneMaterial {
  color: string;
  metallic: number | null;
  smoothness: number | null;
  /** Emission color when the material glows (null = not emissive). */
  emission: string | null;
  /** Emission intensity (`Emissive(color, intensity)`), null when unknown. */
  glow: number | null;
}

/** The camera setup the game code applies to the main camera. */
export interface SceneCamera {
  /** Follow offset, e.g. [0, 6, -10] — null when the code keeps it dynamic. */
  followOffset: [number, number, number] | null;
  damping: number | null;
  /** Vignette strength 0-1+ (null = none set). */
  vignette: number | null;
  vignetteTint: string | null;
  /** True when the code drives camera shake on impacts/landings. */
  shake: boolean;
}

/** Fog / ambient / sky colors from `SetAtmosphere`. */
export interface SceneAtmosphere {
  fogColor: string | null;
  fogDensity: number | null;
  ambient: string | null;
  skyTint: string | null;
}

/** Everything the 2D mockup needs to draw the game's look. */
export interface SceneLook {
  lights: SceneLight[];
  materials: SceneMaterial[];
  camera: SceneCamera;
  atmosphere: SceneAtmosphere;
  /** HDR palette swatches (brief hex values, else the colors found in code). */
  palette: string[];
}

/** One source file scanned for look signals. */
export interface SceneLookSource {
  fileName: string;
  content: string;
}

const NAMED_COLORS: Record<string, string> = {
  white: "#ffffff",
  black: "#000000",
  red: "#ff0000",
  green: "#00ff00",
  blue: "#0000ff",
  yellow: "#ffff00",
  cyan: "#00ffff",
  magenta: "#ff00ff",
  gray: "#808080",
  grey: "#808080",
  clear: "#000000",
};

/** Clamp one 0-1 (or HDR) channel to a #rrggbb byte. */
function channelHex(value: number): string {
  const clamped = Math.max(0, Math.min(255, Math.round(value * 255)));
  return clamped.toString(16).padStart(2, "0");
}

/** Float triple → display hex. HDR values above 1 clamp to full channel. */
export function rgbHex(r: number, g: number, b: number): string {
  return `#${channelHex(r)}${channelHex(g)}${channelHex(b)}`;
}

/** Blend two #rrggbb colors (t=0 → a, t=1 → b). */
export function mixHex(a: string, b: string, t: number): string {
  const parse = (hex: string): [number, number, number] => {
    const clean = hex.replace("#", "");
    return [
      Number.parseInt(clean.slice(0, 2), 16) / 255,
      Number.parseInt(clean.slice(2, 4), 16) / 255,
      Number.parseInt(clean.slice(4, 6), 16) / 255,
    ];
  };
  const [ar, ag, ab] = parse(a);
  const [br, bg, bb] = parse(b);
  const mix = (x: number, y: number) => x + (y - x) * Math.max(0, Math.min(1, t));
  return rgbHex(mix(ar, br), mix(ag, bg), mix(ab, bb));
}

/**
 * Parse a C# color expression: `new Color(0.1f, 0.5f, 1f)`, `Color(1f, 0f,
 * 0f)`, `new Color32(255, 64, 0, 255)` or `Color.cyan`. Type declarations
 * like `Color fogColor` parse to null — that's what keeps kit signatures
 * from polluting the look.
 */
export function parseSceneColor(arg: string): string | null {
  const rgb32 = /\bColor32\s*\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/.exec(arg);
  if (rgb32) {
    return rgbHex(
      Number.parseInt(rgb32[1], 10) / 255,
      Number.parseInt(rgb32[2], 10) / 255,
      Number.parseInt(rgb32[3], 10) / 255,
    );
  }
  const rgb = /\bColor\s*\(\s*(-?[\d.]+(?:e[+-]?\d+)?)f?\s*,\s*(-?[\d.]+(?:e[+-]?\d+)?)f?\s*,\s*(-?[\d.]+(?:e[+-]?\d+)?)f?\s*,?/i.exec(
    arg,
  );
  if (rgb) return rgbHex(Number.parseFloat(rgb[1]), Number.parseFloat(rgb[2]), Number.parseFloat(rgb[3]));
  const named = /\bColor\s*\.\s*([A-Za-z]+)/.exec(arg);
  if (named) return NAMED_COLORS[named[1].toLowerCase()] ?? null;
  return null;
}

/** Parse the first number in an expression (`0.35f` → 0.35); null when none. */
export function parseSceneFloat(arg: string): number | null {
  const match = /-?\d+(?:\.\d+)?(?:e[+-]?\d+)?f?/i.exec(arg);
  if (!match) return null;
  const value = Number.parseFloat(match[0].replace(/f$/i, ""));
  return Number.isFinite(value) ? value : null;
}

/** Parse `new Vector3(0f, 6f, -10f)`; null when the expression isn't one. */
export function parseSceneVector3(arg: string): [number, number, number] | null {
  const match = /\bVector3\s*\(\s*(-?[\d.]+(?:e[+-]?\d+)?)f?\s*,\s*(-?[\d.]+(?:e[+-]?\d+)?)f?\s*,\s*(-?[\d.]+(?:e[+-]?\d+)?)f?\s*,?/i.exec(
    arg,
  );
  if (!match) return null;
  return [
    Number.parseFloat(match[1]),
    Number.parseFloat(match[2]),
    Number.parseFloat(match[3]),
  ];
}

/** Format an offset for the diagram label: [0, 6, -10] → "0, 6, -10". */
export function formatSceneVector(v: [number, number, number]): string {
  return v.map((n) => String(Math.round(n * 100) / 100)).join(", ");
}

/**
 * Local assignments (`Color key = new Color(...);`, `Vector3 offset = ...`,
 * `var fog = ...`, `float damping = 8f;`) keyed by variable name. Generated
 * code loves naming its look values first and passing the names on — without
 * this map the call-site args would parse to nothing.
 */
export function codeVariables(text: string): Map<string, string> {
  const vars = new Map<string, string>();
  for (const match of text.matchAll(/\b(?:Color|Vector3|float|var)\s+(\w+)\s*=\s*([^;=]+);/g)) {
    vars.set(match[1], match[2].trim());
  }
  return vars;
}

/** Resolve a bare identifier through the variable map (alias chains too). */
function resolveArg(arg: string, vars: Map<string, string>): string {
  let value = arg.trim();
  for (let depth = 0; depth < 4; depth += 1) {
    if (!/^[A-Za-z_]\w*$/.test(value)) return value;
    const next = vars.get(value);
    if (!next) return value;
    value = next;
  }
  return value;
}

/** Every call-site's raw argument blob for `Name(...)` in the text. */
function callArgBlobs(text: string, name: string): string[] {
  const pattern = new RegExp(`\\b${name}\\s*\\(((?:[^()]|\\([^()]*\\))*)\\)`, "g");
  const blobs: string[] = [];
  for (const match of text.matchAll(pattern)) blobs.push(match[1]);
  return blobs;
}

/** Split an argument blob on top-level commas (nested `new Color(a, b, c)` stays whole). */
function splitTopLevelArgs(blob: string): string[] {
  const args: string[] = [];
  let depth = 0;
  let current = "";
  for (const ch of blob) {
    if (ch === "(") depth += 1;
    else if (ch === ")") depth -= 1;
    if (ch === "," && depth === 0) {
      args.push(current.trim());
      current = "";
    } else {
      current += ch;
    }
  }
  if (current.trim()) args.push(current.trim());
  return args;
}

/** LightType.Point → "point"; unknown names fall back to "other". */
function lightRoleOf(typeArg: string): SceneLight["role"] {
  const match = /\bLightType\s*\.\s*(\w+)/.exec(typeArg);
  const name = (match?.[1] ?? "").toLowerCase();
  return name === "spot" || name === "point" || name === "directional" || name === "area"
    ? name
    : "other";
}

const MAX_LIGHTS = 8;
const MAX_MATERIALS = 8;

/**
 * Scan the generated game code and extract the look it sets up. Call sites
 * only count when their arguments parse to real values — C# method
 * declarations (`SetAtmosphere(Color fogColor, ...)`) parse to nothing and
 * are ignored, so the NexoraKit sources never pollute the result.
 */
export function buildSceneLook(files: SceneLookSource[], design = ""): SceneLook {
  const text = files.map((file) => file.content).join("\n");
  const vars = codeVariables(text);
  const at = (arg: string | undefined): string => resolveArg(arg ?? "", vars);
  const colorOf = (arg: string | undefined): string | null => parseSceneColor(at(arg));
  const floatOf = (arg: string | undefined): number | null => parseSceneFloat(at(arg));
  const vec3Of = (arg: string | undefined): [number, number, number] | null =>
    parseSceneVector3(at(arg));

  const lights: SceneLight[] = [];
  const materials: SceneMaterial[] = [];
  const camera: SceneCamera = {
    followOffset: null,
    damping: null,
    vignette: null,
    vignetteTint: null,
    shake: false,
  };
  const atmosphere: SceneAtmosphere = {
    fogColor: null,
    fogDensity: null,
    ambient: null,
    skyTint: null,
  };

  // Three-point rig: BuildLightRig(host, keyColor, fillColor, rimColor, keyEuler).
  for (const blob of callArgBlobs(text, "BuildLightRig")) {
    const args = splitTopLevelArgs(blob);
    const rig: Array<SceneLight["role"]> = ["key", "fill", "rim"];
    const colors = rig.map((_, index) => colorOf(args[index + 1]));
    if (!colors.some(Boolean)) continue;
    colors.forEach((color, index) => {
      if (color) lights.push({ role: rig[index], color, intensity: null });
    });
    break; // one rig per game — first parsed call site wins
  }

  // Extra lights: AddLight(host, LightType.X, color, intensity, ...).
  for (const blob of callArgBlobs(text, "AddLight")) {
    const args = splitTopLevelArgs(blob);
    const color = colorOf(args[2]);
    if (!color) continue;
    lights.push({
      role: lightRoleOf(args[1] ?? ""),
      color,
      intensity: floatOf(args[3]),
    });
    if (lights.length >= MAX_LIGHTS) break;
  }

  // Materials: Create(color, metallic, smoothness, emission) and
  // Emissive(color, intensity) and GraphMaterial(name, color, ...).
  const seenMaterials = new Set<string>();
  const pushMaterial = (material: SceneMaterial) => {
    const key = `${material.color}|${material.emission ?? ""}`;
    if (seenMaterials.has(key) || materials.length >= MAX_MATERIALS) return;
    seenMaterials.add(key);
    materials.push(material);
  };
  for (const blob of callArgBlobs(text, "Create")) {
    const args = splitTopLevelArgs(blob);
    const color = colorOf(args[0]);
    if (!color) continue;
    const emission = colorOf(args[3]);
    pushMaterial({
      color,
      metallic: floatOf(args[1]),
      smoothness: floatOf(args[2]),
      emission: emission && emission !== "#000000" ? emission : null,
      glow: null,
    });
  }
  for (const blob of callArgBlobs(text, "Emissive")) {
    const args = splitTopLevelArgs(blob);
    const color = colorOf(args[0]);
    if (!color) continue;
    pushMaterial({ color, metallic: null, smoothness: null, emission: color, glow: floatOf(args[1]) });
  }
  for (const blob of callArgBlobs(text, "GraphMaterial")) {
    const args = splitTopLevelArgs(blob);
    const color = colorOf(args[1]);
    if (!color) continue;
    const emission = colorOf(args[4]);
    pushMaterial({
      color,
      metallic: floatOf(args[2]),
      smoothness: floatOf(args[3]),
      emission: emission && emission !== "#000000" ? emission : null,
      glow: null,
    });
  }

  // Camera: Follow(rig, target, offset, damping), Vignette(cam, strength, tint),
  // Shake(cam, amplitude, duration).
  for (const blob of callArgBlobs(text, "Follow")) {
    const args = splitTopLevelArgs(blob);
    const offset = vec3Of(args[2]);
    const damping = floatOf(args[3]);
    if (!offset && damping === null) continue;
    if (offset && camera.followOffset === null) camera.followOffset = offset;
    if (damping !== null && camera.damping === null) camera.damping = damping;
  }
  for (const blob of callArgBlobs(text, "Vignette")) {
    const args = splitTopLevelArgs(blob);
    const strength = floatOf(args[1]);
    const tint = colorOf(args[2]);
    if (strength === null && !tint) continue;
    if (strength !== null && camera.vignette === null) camera.vignette = strength;
    if (tint && camera.vignetteTint === null) camera.vignetteTint = tint;
    break;
  }
  camera.shake = callArgBlobs(text, "Shake").some(
    (blob) => parseSceneFloat(resolveArg(splitTopLevelArgs(blob)[1] ?? "", vars)) !== null,
  );

  // Atmosphere: SetAtmosphere(fogColor, fogDensity, ambient, skyTint).
  for (const blob of callArgBlobs(text, "SetAtmosphere")) {
    const args = splitTopLevelArgs(blob);
    const fogColor = colorOf(args[0]);
    const fogDensity = floatOf(args[1]);
    const ambient = colorOf(args[2]);
    const skyTint = colorOf(args[3]);
    if (!fogColor && fogDensity === null && !ambient && !skyTint) continue;
    atmosphere.fogColor = fogColor;
    atmosphere.fogDensity = fogDensity;
    atmosphere.ambient = ambient;
    atmosphere.skyTint = skyTint;
    break;
  }

  // Palette: the design brief's hex values first, then every color literal in
  // the code (including ones only reached through variables).
  const palette: string[] = [];
  const addSwatch = (color: string | null) => {
    if (!color || palette.length >= 6 || palette.includes(color)) return;
    palette.push(color);
  };
  for (const match of design.matchAll(/#([0-9a-fA-F]{6})\b/g)) addSwatch(`#${match[1].toLowerCase()}`);
  for (const match of text.matchAll(/(?:new\s+)?Color32?\s*\([^)]*\)|Color\s*\.\s*\w+/g)) {
    addSwatch(parseSceneColor(match[0]));
    if (palette.length >= 6) break;
  }
  for (const light of lights) addSwatch(light.color);
  for (const material of materials) addSwatch(material.color);
  addSwatch(atmosphere.skyTint);
  addSwatch(atmosphere.fogColor);

  return { lights, materials, camera, atmosphere, palette };
}

/** One-line caption for the mockup (aria-label + chat context). */
export function sceneLookSummary(look: SceneLook): string {
  const bits: string[] = [];
  const rig = look.lights.slice(0, 3).map((light) => `${light.role} ${light.color}`);
  if (rig.length) bits.push(`lighting: ${rig.join(" · ")}`);
  if (look.atmosphere.fogColor || look.atmosphere.fogDensity !== null) {
    const density =
      look.atmosphere.fogDensity !== null ? ` @ ${Math.round(look.atmosphere.fogDensity * 1000) / 1000}` : "";
    bits.push(`fog ${look.atmosphere.fogColor ?? "—"}${density}`);
  }
  if (look.materials.length) {
    const glowing = look.materials.filter((material) => material.emission).length;
    bits.push(`${look.materials.length} material${look.materials.length === 1 ? "" : "s"}${glowing ? ` (${glowing} glowing)` : ""}`);
  }
  const cameraBits: string[] = [];
  if (look.camera.followOffset) cameraBits.push(`follow (${formatSceneVector(look.camera.followOffset)})`);
  if (look.camera.vignette !== null) cameraBits.push(`vignette ${look.camera.vignette}`);
  if (look.camera.shake) cameraBits.push("shake");
  if (cameraBits.length) bits.push(`camera: ${cameraBits.join(", ")}`);
  return bits.length ? bits.join(" — ") : "no look signals found in the generated code yet";
}
