import { describe, expect, it } from "vitest";

import {
  buildGraphicsReport,
  formatGraphicsReport,
  GRAPHICS_CATEGORIES,
  graphicsGrade,
  graphicsScoreBar,
} from "./graphicsReport";
import { UNITY_GAME_KIT, UNITY_URP_UPGRADE_KIT } from "./unityGameBuilder";
import { parseMarkdown } from "./markdown";

const scan = (content: string) => [{ fileName: "Assets/Scripts/Nexora/Game.cs", content }];

describe("buildGraphicsReport (AAA signal detection + scoring)", () => {
  it("scores bare code as a D — nothing AAA detected", () => {
    const card = buildGraphicsReport(scan("class Empty {}"));
    expect(card.score).toBe(0);
    expect(card.grade).toBe("D");
    expect(card.detected).toBe(0);
    expect(card.total).toBeGreaterThan(0);
    for (const category of card.categories) {
      expect(category.score).toBe(0);
      for (const check of category.checks) {
        expect(check.detected).toBe(false);
        expect(check.evidence).toBeNull();
      }
    }
  });

  it("detects the headline systems — shadows, fog, particles and materials", () => {
    const card = buildGraphicsReport(
      scan(
        [
          "class Game {",
          "  void Build() {",
          "    var light = new Light(); light.shadows = LightShadows.Soft; shadowDistance = 90;",
          "    RenderSettings.fog = true;",
          "    gameObject.AddComponent<ParticleSystem>();",
          "    var m = NexoraGraphicsKit.Create(Color.red, 0.2f, 0.8f, Color.black);",
          "  }",
          "}",
        ].join("\n"),
      ),
    );
    const byId = (id: string) => card.categories.find((category) => category.id === id)!;
    const labels = (id: string) =>
      byId(id).checks.filter((check) => check.detected).map((check) => check.label);

    expect(labels("shadows")).toEqual(["soft shadows", "tunable shadow distance"]);
    expect(labels("vfx")).toContain("particle systems");
    expect(labels("materials")).toContain("layered PBR materials");
    expect(labels("atmosphere")).toContain("exponential fog");
    // Evidence names the exact signal that was found.
    const fog = byId("atmosphere").checks.find((check) => check.label === "exponential fog")!;
    expect(fog.evidence).toBe("RenderSettings.fog");
  });

  it("weights the AAA bar to 100 and clamps the score", () => {
    expect(GRAPHICS_CATEGORIES.reduce((sum, category) => sum + category.weight, 0)).toBe(100);
    const card = buildGraphicsReport([]);
    expect(card.score).toBe(0);
    expect(card.total).toBe(GRAPHICS_CATEGORIES.reduce((sum, c) => sum + c.checks.length, 0));
  });

  it("grades the real build tiers: base kit A, high-end pass S", () => {
    const standard = buildGraphicsReport(UNITY_GAME_KIT);
    expect(standard.score).toBe(87);
    expect(standard.grade).toBe("A");
    expect(standard.detected).toBe(20);
    expect(standard.total).toBe(25);
    // What the base kit deliberately lacks — the high-end mode's sales pitch.
    const missing = standard.categories.flatMap((category) => category.checks).filter((c) => !c.detected).map((c) => c.label);
    expect(missing).toContain("Shader Graph materials");
    expect(missing).toContain("bloom");
    expect(missing).toContain("ACES tonemapping");

    const highEnd = buildGraphicsReport([...UNITY_GAME_KIT, ...UNITY_URP_UPGRADE_KIT]);
    expect(highEnd.score).toBe(100);
    expect(highEnd.grade).toBe("S");
    expect(highEnd.detected).toBe(25);
  });
});

describe("graphicsGrade (score → grade boundaries)", () => {
  it("maps the exact thresholds", () => {
    expect(graphicsGrade(100)).toBe("S");
    expect(graphicsGrade(90)).toBe("S");
    expect(graphicsGrade(89)).toBe("A");
    expect(graphicsGrade(78)).toBe("A");
    expect(graphicsGrade(77)).toBe("B");
    expect(graphicsGrade(62)).toBe("B");
    expect(graphicsGrade(61)).toBe("C");
    expect(graphicsGrade(45)).toBe("C");
    expect(graphicsGrade(44)).toBe("D");
    expect(graphicsGrade(0)).toBe("D");
  });
});

describe("graphicsScoreBar + formatGraphicsReport (the report card)", () => {
  it("renders a ten-cell bar that tracks the score", () => {
    expect(graphicsScoreBar(0)).toBe("░░░░░░░░░░");
    expect(graphicsScoreBar(100)).toBe("██████████");
    expect(graphicsScoreBar(75)).toBe("████████░░");
    expect(graphicsScoreBar(30)).toBe("███░░░░░░░");
  });

  it("formats the card with the score, grade, verdict and per-category marks", () => {
    const card = buildGraphicsReport(UNITY_GAME_KIT);
    const markdown = formatGraphicsReport(card);
    expect(markdown).toContain("### 🎮 Graphics quality report card");
    expect(markdown).toContain("**AAA score 87/100 — A**");
    expect(markdown).toContain("20/25 signals detected");
    expect(markdown).toContain("Strong AAA look — most of the graphics stack is in play.");
    // Every category row: label, bar, score and its ✓/✗ signal list.
    for (const category of card.categories) {
      expect(markdown).toContain(`**${category.label}**`);
    }
    expect(markdown).toContain("✓ layered PBR materials");
    expect(markdown).toContain("✗ Shader Graph materials");
    expect(markdown).toContain("░");
  });

  it("keeps the card inside the chat renderer's markdown subset (no tables)", () => {
    const markdown = formatGraphicsReport(buildGraphicsReport(UNITY_GAME_KIT));
    expect(markdown).not.toContain("|");
    expect(markdown.split("\n").some((line) => line.startsWith("- **"))).toBe(true);
  });

  it("parses through the chat's markdown renderer into a heading + category bullets", () => {
    const blocks = parseMarkdown(formatGraphicsReport(buildGraphicsReport(UNITY_GAME_KIT)));
    const lines = blocks.flatMap((block) => (block.type === "text" ? block.lines : []));
    expect(lines[0]).toMatchObject({ type: "heading", level: 3 });
    expect(lines.filter((line) => line.type === "bullet")).toHaveLength(GRAPHICS_CATEGORIES.length);
  });
});
