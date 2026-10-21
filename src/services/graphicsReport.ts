// Post-build graphics quality report card: scans the assembled game code for
// AAA graphics signals (materials, lighting, shadows, fog, particles, camera,
// post-processing) and turns what it finds into a score + grade the user can
// read at a glance. Pure string analysis — no Unity needed — so it runs the
// moment the builder finishes writing files.

/** One AAA signal the detector looks for. */
export interface GraphicsCheck {
  /** What the detector looks for (display label). */
  label: string;
  /** The signal was found in the assembled code. */
  detected: boolean;
  /** Bounded first matching snippet — the evidence line (null when missed). */
  evidence: string | null;
}

/** One report-card row: a family of related graphics signals. */
export interface GraphicsCategory {
  id: string;
  label: string;
  /** Share of the AAA score this category owns (all weights sum to 100). */
  weight: number;
  checks: GraphicsCheck[];
  /** 0-100 — the share of this category's checks that fired. */
  score: number;
}

/** The whole report card. */
export interface GraphicsReportCard {
  categories: GraphicsCategory[];
  /** Signals detected / signals total across every category. */
  detected: number;
  total: number;
  /** AAA score 0-100 — the weighted average of the category scores. */
  score: number;
  /** Letter grade for the score (S/A/B/C/D). */
  grade: string;
  /** One-line verdict for the chat. */
  verdict: string;
}

/** One source file scanned (name kept for future per-file evidence). */
export interface GraphicsScanSource {
  fileName: string;
  content: string;
}

interface CheckSpec {
  label: string;
  pattern: RegExp;
}

interface CategorySpec {
  id: string;
  label: string;
  weight: number;
  checks: CheckSpec[];
}

/** The AAA bar the report card scores against. Weights sum to 100. */
export const GRAPHICS_CATEGORIES: CategorySpec[] = [
  {
    id: "materials",
    label: "Materials",
    weight: 20,
    checks: [
      { label: "layered PBR materials", pattern: /NexoraGraphicsKit\.Create\(|new Material\(/ },
      { label: "HDR emission accents", pattern: /Emissive\(|_EmissionColor/ },
      { label: "metallic + smoothness tuning", pattern: /_(Metallic|Smoothness|Glossiness)/ },
      { label: "Shader Graph materials", pattern: /Shader Graphs\/|GraphMaterial\(/ },
    ],
  },
  {
    id: "lighting",
    label: "Lighting",
    weight: 18,
    checks: [
      { label: "three-point light rig", pattern: /BuildLightRig\(/ },
      { label: "real scene lights", pattern: /AddLight\(|LightType\./ },
      { label: "colored key/fill/rim", pattern: /light\.color|keyColor|fillColor|rimColor/ },
    ],
  },
  {
    id: "shadows",
    label: "Shadows",
    weight: 14,
    checks: [
      { label: "soft shadows", pattern: /LightShadows\.Soft/ },
      { label: "tunable shadow distance", pattern: /shadowDistance/ },
      { label: "shadow-casting control", pattern: /LightShadows\.(None|Hard)/ },
    ],
  },
  {
    id: "atmosphere",
    label: "Fog & atmosphere",
    weight: 16,
    checks: [
      { label: "exponential fog", pattern: /RenderSettings\.fog|FogMode\./ },
      { label: "procedural skybox", pattern: /Skybox\/Procedural|RenderSettings\.skybox/ },
      { label: "ambient shaping", pattern: /ambientMode|ambientLight/ },
      { label: "ground mist", pattern: /GroundFog\(/ },
    ],
  },
  {
    id: "vfx",
    label: "Particles & VFX",
    weight: 14,
    checks: [
      { label: "particle systems", pattern: /ParticleSystem/ },
      { label: "impact bursts", pattern: /Burst\(/ },
      { label: "ambient particles", pattern: /AmbientDust\(/ },
      { label: "speed trails", pattern: /TrailRenderer|SpeedTrail\(/ },
    ],
  },
  {
    id: "camera",
    label: "Camera",
    weight: 10,
    checks: [
      { label: "smooth follow", pattern: /Follow\(/ },
      { label: "impact shake", pattern: /Shake\(/ },
      { label: "vignette", pattern: /Vignette\(/ },
    ],
  },
  {
    id: "postfx",
    label: "Post-processing",
    weight: 8,
    checks: [
      { label: "bloom", pattern: /SetParameter\(bloom|BloomType/ },
      { label: "color grading", pattern: /ColorAdjustments|SetParameter\(grading/ },
      { label: "ACES tonemapping", pattern: /ACES|TonemappingType/ },
      { label: "URP high-end pipeline", pattern: /EnableHighEnd\(|QualitySettings\.renderPipeline/ },
    ],
  },
];

/** Evidence snippets stay short enough for one report line. */
const MAX_EVIDENCE_CHARS = 48;

function evidenceOf(match: string): string {
  const flat = match.replace(/\s+/g, " ").trim();
  return flat.length > MAX_EVIDENCE_CHARS
    ? `${flat.slice(0, MAX_EVIDENCE_CHARS - 1)}…`
    : flat;
}

/** Letter grade for a 0-100 AAA score. */
export function graphicsGrade(score: number): string {
  if (score >= 90) return "S";
  if (score >= 78) return "A";
  if (score >= 62) return "B";
  if (score >= 45) return "C";
  return "D";
}

/** One-line verdict for a grade. */
export function graphicsVerdict(score: number): string {
  switch (graphicsGrade(score)) {
    case "S":
      return "AAA showcase tier — the full graphics stack is in play.";
    case "A":
      return "Strong AAA look — most of the graphics stack is in play.";
    case "B":
      return "Solid cinematic baseline — a few AAA systems are missing.";
    case "C":
      return "Playable but plain — the graphics bar needs another pass.";
    default:
      return "Minimal graphics — barely beyond a grey-box prototype.";
  }
}

/** Scan the assembled game code and score it against the AAA bar. */
export function buildGraphicsReport(files: GraphicsScanSource[]): GraphicsReportCard {
  const text = files.map((file) => file.content).join("\n");
  const categories: GraphicsCategory[] = GRAPHICS_CATEGORIES.map((spec) => {
    const checks: GraphicsCheck[] = spec.checks.map((check) => {
      const match = check.pattern.exec(text);
      return {
        label: check.label,
        detected: Boolean(match),
        evidence: match ? evidenceOf(match[0]) : null,
      };
    });
    const fired = checks.filter((check) => check.detected).length;
    return {
      id: spec.id,
      label: spec.label,
      weight: spec.weight,
      checks,
      score: Math.round((100 * fired) / Math.max(1, checks.length)),
    };
  });
  const totalWeight = categories.reduce((sum, category) => sum + category.weight, 0);
  const score = Math.min(
    100,
    Math.max(
      0,
      Math.round(
        categories.reduce((sum, category) => sum + category.score * category.weight, 0) /
          Math.max(1, totalWeight),
      ),
    ),
  );
  const detected = categories.reduce(
    (sum, category) => sum + category.checks.filter((check) => check.detected).length,
    0,
  );
  const total = categories.reduce((sum, category) => sum + category.checks.length, 0);
  return {
    categories,
    detected,
    total,
    score,
    grade: graphicsGrade(score),
    verdict: graphicsVerdict(score),
  };
}

/** Ten-cell bar for one category line. */
export function graphicsScoreBar(score: number): string {
  const filled = Math.round(Math.min(100, Math.max(0, score)) / 10);
  return "█".repeat(filled) + "░".repeat(10 - filled);
}

/** Render the report card as the chat's markdown (headings, lists, bold and
 *  inline code only — the renderer has no tables). */
export function formatGraphicsReport(card: GraphicsReportCard): string {
  const lines = [
    "### 🎮 Graphics quality report card",
    "",
    `**AAA score ${card.score}/100 — ${card.grade}** · ${card.detected}/${card.total} signals detected`,
    "",
    card.verdict,
    "",
    ...card.categories.map((category) => {
      const marks = category.checks
        .map((check) => `${check.detected ? "✓" : "✗"} ${check.label}`)
        .join(" · ");
      return `- **${category.label}** \`${graphicsScoreBar(category.score)}\` ${category.score} — ${marks}`;
    }),
    "",
    "*Scanned across the assembled game code: materials, lighting, shadows, fog, particles, camera and post-processing.*",
  ];
  return lines.join("\n");
}
