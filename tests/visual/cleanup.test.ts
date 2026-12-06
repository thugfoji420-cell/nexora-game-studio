import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, relative, resolve, sep } from "node:path";
import { describe, expect, it } from "vitest";
import playwrightConfig from "../../playwright.config";

// Playwright empties its `outputDir` before every run. `test-results/` is
// git-ignored but 29 tracked evidence screenshots live in
// `test-results/fresh-install/`, so the default output directory deleted
// committed files on every `npm run test:visual`. This test pins the isolation
// that prevents it: generated output goes to its own subdirectory, and clearing
// that subdirectory leaves the tracked fixtures byte-identical.

const repoRoot = process.cwd();
const fixtures = "test-results/fresh-install";

function filesUnder(directory: string): string[] {
  if (!existsSync(directory)) return [];
  return readdirSync(directory).flatMap((entry) => {
    const path = join(directory, entry);
    return statSync(path).isDirectory() ? filesUnder(path) : [path];
  });
}

function hashesUnder(directory: string): Record<string, string> {
  return Object.fromEntries(
    filesUnder(directory).map((path) => [
      relative(repoRoot, path).split(sep).join("/"),
      createHash("sha256").update(readFileSync(path)).digest("hex"),
    ]),
  );
}

describe("visual-run output cleanup", () => {
  it("keeps generated output out of the tracked fixture directory", () => {
    const outputDir = String(playwrightConfig.outputDir ?? "");
    const normalized = outputDir.split(sep).join("/").replace(/\/+$/, "");
    expect(normalized, "playwright outputDir").toBe("test-results/visual");

    const outputPath = resolve(repoRoot, normalized);
    const fixturesPath = resolve(repoRoot, fixtures);
    expect(outputPath === fixturesPath, "outputDir must not be the fixture directory").toBe(false);
    expect(fixturesPath.startsWith(outputPath + sep), "outputDir must not contain the fixtures").toBe(false);
    expect(outputPath.startsWith(resolve(repoRoot, "test-results") + sep), "outputDir stays under test-results").toBe(true);
  });

  it("survives the cleanup Playwright performs before a run", () => {
    const outputPath = resolve(repoRoot, String(playwrightConfig.outputDir));
    const fixturesPath = resolve(repoRoot, fixtures);
    // Guard before deleting anything: the check above already fails for a bad
    // configuration, but never remove a directory that contains the fixtures.
    expect(fixturesPath.startsWith(outputPath + sep)).toBe(false);

    const before = hashesUnder(fixturesPath);
    expect(Object.keys(before).length, `tracked fixtures present under ${fixtures}`).toBeGreaterThan(0);

    // Reproduce the cleanup: the output directory is removed wholesale.
    mkdirSync(outputPath, { recursive: true });
    writeFileSync(join(outputPath, "sentinel.txt"), "generated artifact");
    rmSync(outputPath, { recursive: true, force: true });

    expect(existsSync(join(outputPath, "sentinel.txt")), "the generated artifact is gone").toBe(false);
    expect(hashesUnder(fixturesPath), "tracked fixtures are byte-identical").toEqual(before);
  });
});
