import { useId } from "react";
import type { SceneLook } from "../services/gamePreview";
import { formatSceneVector, mixHex, sceneLookSummary } from "../services/gamePreview";

// Game Preview panel: a 2D mockup diagram of the generated game's look —
// lighting rig, materials and camera read straight out of the generated C# —
// so the user sees what the scene will look like BEFORE opening Unity.

/** Resolved display colors + opacities for the mockup (pure, testable). */
export interface ScenePalette {
  sky: string;
  fog: string;
  ground: string;
  hero: string;
  fogOpacity: number;
  vignetteOpacity: number;
}

const DEFAULT_SKY = "#1b2a45";
const DEFAULT_FOG = "#2c3f61";
const DEFAULT_GROUND = "#141c2b";
const DEFAULT_HERO = "#8fa3bf";

/** Turn the extracted look into concrete mockup colors. Missing signals fall
 *  back to a neutral night scene instead of leaving holes in the diagram. */
export function resolveScenePalette(look: SceneLook): ScenePalette {
  const { atmosphere, camera, materials } = look;
  const fog = atmosphere.fogColor ?? DEFAULT_FOG;
  const sky = atmosphere.skyTint ?? mixHex(fog, DEFAULT_SKY, 0.4);
  const ground = mixHex(atmosphere.ambient ?? fog, "#05070c", 0.5);
  const hero = materials[0]?.color ?? DEFAULT_HERO;
  const fogOpacity = Math.min(0.6, Math.max(0.12, (atmosphere.fogDensity ?? 0) * 20 + 0.12));
  const vignetteOpacity = Math.min(0.8, Math.max(0, camera.vignette ?? 0) * 0.8);
  return { sky, fog, ground, hero, fogOpacity, vignetteOpacity };
}

/** Where each rig role is drawn in the diagram. */
const LIGHT_SLOTS: Record<string, { x: number; y: number; r: number }> = {
  key: { x: 140, y: 92, r: 44 },
  fill: { x: 508, y: 132, r: 34 },
  rim: { x: 330, y: 66, r: 28 },
};

/** The camera caption under the glyph: what the code actually set up. */
export function cameraLabel(look: SceneLook): string {
  const bits: string[] = [];
  if (look.camera.followOffset) bits.push(`follow (${formatSceneVector(look.camera.followOffset)})`);
  if (look.camera.damping !== null) bits.push(`damping ${look.camera.damping}`);
  if (look.camera.shake) bits.push("shake on hit");
  return bits.length ? bits.join(" · ") : "default follow";
}

/** The 2D look mockup: sky + fog, light rig, hero, materials, camera, vignette. */
export function GamePreviewPanel({ look }: { look: SceneLook }) {
  const uid = useId().replace(/[^a-zA-Z0-9]/g, "");
  const colors = resolveScenePalette(look);
  const summary = sceneLookSummary(look);
  const heroGlow = look.materials.find((material) => material.emission);
  const vignetteTint = look.camera.vignetteTint ?? "#000000";

  return (
    <div className="game-preview">
      <div className="game-preview__head">
        <span className="game-preview__title">🖼️ Game preview</span>
        <span className="game-preview__hint">2D look mockup — see it before opening Unity</span>
      </div>
      <svg
        className="game-preview__svg"
        viewBox="0 0 640 360"
        role="img"
        aria-label={`Game look mockup: ${summary}`}
      >
        <defs>
          <linearGradient id={`${uid}-sky`} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor={colors.sky} />
            <stop offset="100%" stopColor={colors.fog} />
          </linearGradient>
          <radialGradient id={`${uid}-vignette`} cx="50%" cy="50%" r="72%">
            <stop offset="55%" stopColor={vignetteTint} stopOpacity="0" />
            <stop offset="100%" stopColor={vignetteTint} stopOpacity={String(colors.vignetteOpacity)} />
          </radialGradient>
        </defs>

        {/* Sky, fog band and ground */}
        <rect x="0" y="0" width="640" height="228" fill={`url(#${uid}-sky)`} />
        <rect x="0" y="186" width="640" height="42" fill={colors.fog} opacity={String(colors.fogOpacity)} />
        <rect x="0" y="228" width="640" height="132" fill={colors.ground} />
        <line x1="0" y1="228" x2="640" y2="228" stroke={colors.fog} strokeOpacity="0.5" />

        {/* Light rig: glow halo, core, role + hex label */}
        {look.lights.map((light, index) => {
          const slot = LIGHT_SLOTS[light.role] ?? { x: 96 + (index % 4) * 152, y: 168, r: 18 };
          return (
            <g key={`${light.role}-${index}`}>
              <circle cx={slot.x} cy={slot.y} r={slot.r} fill={light.color} opacity="0.16" />
              <circle cx={slot.x} cy={slot.y} r={Math.round(slot.r * 0.42)} fill={light.color} opacity="0.55" />
              <circle cx={slot.x} cy={slot.y} r={Math.max(4, Math.round(slot.r * 0.16))} fill={light.color} />
              <text x={slot.x} y={slot.y + slot.r + 16} textAnchor="middle" className="game-preview__label">
                {light.role} {light.color}
              </text>
            </g>
          );
        })}

        {/* Hero silhouette (first material color, emission ring when it glows) */}
        <rect x="302" y="196" width="36" height="76" rx="16" fill={colors.hero} opacity="0.92" />
        <circle cx="320" cy="184" r="14" fill={colors.hero} opacity="0.92" />
        {heroGlow?.emission && (
          <rect
            x="302"
            y="196"
            width="36"
            height="76"
            rx="16"
            fill="none"
            stroke={heroGlow.emission}
            strokeWidth="3"
            opacity="0.85"
          />
        )}

        {/* Camera glyph + dashed frustum toward the hero */}
        <rect x="44" y="286" width="52" height="30" rx="6" fill="#0b1220" stroke="#7ee2a0" strokeWidth="2" />
        <polygon points="96,292 116,282 116,318 96,308" fill="#0b1220" stroke="#7ee2a0" strokeWidth="2" />
        <path
          d="M116 286 L302 226 M116 314 L302 258"
          stroke="#7ee2a0"
          strokeWidth="1.5"
          strokeDasharray="5 5"
          opacity="0.5"
        />
        <text x="44" y="348" className="game-preview__label">
          camera · {cameraLabel(look)}
        </text>

        {/* Material swatch strip */}
        {look.materials.length > 0 && (
          <g>
            <text x="372" y="330" textAnchor="end" className="game-preview__label">
              materials
            </text>
            {look.materials.slice(0, 6).map((material, index) => (
              <g key={`${material.color}-${index}`}>
                <rect
                  x={384 + index * 38}
                  y={316}
                  width={30}
                  height={16}
                  rx={4}
                  fill={material.color}
                  stroke={material.emission ?? "rgba(255,255,255,0.25)"}
                  strokeWidth={material.emission ? 2 : 1}
                />
                {material.emission && (
                  <circle cx={399 + index * 38} cy={324} r={3} fill={material.emission} opacity="0.9" />
                )}
              </g>
            ))}
          </g>
        )}

        {/* Vignette overlay from the camera setup */}
        {look.camera.vignette !== null && (
          <rect className="game-preview__vignette" x="0" y="0" width="640" height="360" fill={`url(#${uid}-vignette)`} />
        )}
      </svg>
      <div className="game-preview__caption">{summary}</div>
      {look.palette.length > 0 && (
        <div className="game-preview__swatches">
          {look.palette.map((swatch) => (
            <span key={swatch} className="game-preview__swatch">
              <span className="game-preview__swatch-dot" style={{ background: swatch }} />
              {swatch}
            </span>
          ))}
        </div>
      )}
    </div>
  );
}
