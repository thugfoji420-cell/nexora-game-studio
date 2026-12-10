import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { deflateSync } from "node:zlib";
import { describe, expect, test } from "vitest";
import { comparePngs, decodePng } from "./visual_diff_report.mjs";

const ANALYZER = fileURLToPath(new URL("./visual_diff_report.mjs", import.meta.url));
const SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

const CRC_TABLE = Array.from({ length: 256 }, (_, index) => {
  let value = index;
  for (let bit = 0; bit < 8; bit += 1) {
    value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
  }
  return value >>> 0;
});

function crc32(buffer) {
  let crc = 0xffffffff;
  for (const byte of buffer) crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  const name = Buffer.from(type, "ascii");
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([name, data])));
  return Buffer.concat([length, name, data, crc]);
}

function paeth(left, up, upLeft) {
  const estimate = left + up - upLeft;
  const toLeft = Math.abs(estimate - left);
  const toUp = Math.abs(estimate - up);
  const toUpLeft = Math.abs(estimate - upLeft);
  if (toLeft <= toUp && toLeft <= toUpLeft) return left;
  return toUp <= toUpLeft ? up : upLeft;
}

/** Encode RGBA pixels as an 8-bit PNG, applying `filter` to every scanline. */
function encodePng(width, height, pixels, filter = 0) {
  const stride = width * 4;
  const raw = Buffer.alloc((stride + 1) * height);
  const previous = Buffer.alloc(stride);
  for (let y = 0; y < height; y += 1) {
    const line = pixels.subarray(y * stride, (y + 1) * stride);
    const start = y * (stride + 1);
    raw[start] = filter;
    for (let index = 0; index < stride; index += 1) {
      const left = index >= 4 ? line[index - 4] : 0;
      const up = previous[index];
      const upLeft = index >= 4 ? previous[index - 4] : 0;
      let predictor = 0;
      if (filter === 1) predictor = left;
      else if (filter === 2) predictor = up;
      else if (filter === 3) predictor = (left + up) >> 1;
      else if (filter === 4) predictor = paeth(left, up, upLeft);
      raw[start + 1 + index] = (line[index] - predictor) & 0xff;
    }
    line.copy(previous);
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8; // bit depth
  header[9] = 6; // RGBA
  return Buffer.concat([
    SIGNATURE,
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(raw)),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

function solid(width, height, [r, g, b, a]) {
  const pixels = Buffer.alloc(width * height * 4);
  for (let index = 0; index < pixels.length; index += 4) {
    pixels[index] = r;
    pixels[index + 1] = g;
    pixels[index + 2] = b;
    pixels[index + 3] = a;
  }
  return pixels;
}

function paint(pixels, width, x, y, [r, g, b, a]) {
  const index = (y * width + x) * 4;
  pixels[index] = r;
  pixels[index + 1] = g;
  pixels[index + 2] = b;
  pixels[index + 3] = a;
}

const WHITE = [255, 255, 255, 255];
const RED = [255, 0, 0, 255];

describe("visual diff analyser", () => {
  test("identical images report no change and no bounding box", () => {
    const base = solid(8, 8, WHITE);
    const result = comparePngs(
      { width: 8, height: 8, data: base },
      { width: 8, height: 8, data: Buffer.from(base) },
    );
    expect(result.sizeMismatch).toBe(false);
    expect(result.changedPixels).toBe(0);
    expect(result.ratio).toBe(0);
    expect(result.boundingBox).toBeNull();
    expect(result.totalPixels).toBe(64);
  });

  test("a changed block reports its count, ratio, bounding box and region", () => {
    const expected = solid(8, 8, WHITE);
    const actual = solid(8, 8, WHITE);
    // Rows 2-3 and columns 2-3 sit inside one 2x2 cell of the 4x4 grid, so the
    // region breakdown must attribute all four pixels to that single cell.
    for (let y = 2; y < 4; y += 1) for (let x = 2; x < 4; x += 1) paint(actual, 8, x, y, RED);

    const result = comparePngs(
      { width: 8, height: 8, data: expected },
      { width: 8, height: 8, data: actual },
    );

    expect(result.changedPixels).toBe(4);
    expect(result.ratio).toBeCloseTo(4 / 64, 10);
    expect(result.exactChangedPixels).toBe(4);
    expect(result.boundingBox).toEqual({ x: 2, y: 2, width: 2, height: 2 });
    const counted = result.regions.flat().reduce((sum, region) => sum + region.changedPixels, 0);
    expect(counted).toBe(4);
    expect(result.regions[1][1].changedPixels).toBe(4);
    expect(result.regions[1][1]).toMatchObject({ x: 2, y: 2, width: 2, height: 2 });
  });

  test("a difference below the per-pixel threshold is counted separately, not as a regression", () => {
    const result = comparePngs(
      { width: 8, height: 8, data: solid(8, 8, WHITE) },
      { width: 8, height: 8, data: solid(8, 8, [254, 254, 254, 255]) },
    );
    expect(result.changedPixels).toBe(0);
    expect(result.exactChangedPixels).toBe(64);
    expect(result.boundingBox).toBeNull();
  });

  test("different image sizes are reported as incomparable, not as a delta", () => {
    const result = comparePngs(
      { width: 8, height: 8, data: solid(8, 8, WHITE) },
      { width: 4, height: 4, data: solid(4, 4, WHITE) },
    );
    expect(result.sizeMismatch).toBe(true);
    expect(result.expected).toEqual({ width: 8, height: 8 });
    expect(result.actual).toEqual({ width: 4, height: 4 });
  });

  test("PNG scanline filters are undone exactly", () => {
    const pixels = solid(6, 5, WHITE);
    for (let y = 0; y < 5; y += 1) paint(pixels, 6, y, y, [10 * y, 40, 200, 255]);
    for (const filter of [0, 1, 2, 3, 4]) {
      const decoded = decodePng(encodePng(6, 5, pixels, filter));
      expect(decoded.width).toBe(6);
      expect(decoded.height).toBe(5);
      expect(decoded.data.equals(pixels)).toBe(true);
    }
  });

  test("the CLI writes the report and still exits 0", () => {
    const directory = mkdtempSync(path.join(tmpdir(), "visual-diff-"));
    const expected = solid(8, 8, WHITE);
    const actual = solid(8, 8, WHITE);
    paint(actual, 8, 5, 6, RED);
    writeFileSync(path.join(directory, "expected.png"), encodePng(8, 8, expected));
    writeFileSync(path.join(directory, "actual.png"), encodePng(8, 8, actual));
    const out = path.join(directory, "report.md");

    const stdout = execFileSync(
      process.execPath,
      [ANALYZER, "--dir", directory, "--name", "fixture", "--allowance", "0.02", "--out", out],
      { encoding: "utf8" },
    );

    expect(stdout).toContain("Changed pixels");
    expect(stdout).toContain("x=5 y=6 w=1 h=1");
    const markdown = readFileSync(out, "utf8");
    expect(markdown).toContain("## Visual diff - fixture");
    expect(markdown).toContain("Changed pixels by region");
    expect(markdown).toContain("expected.png");
    expect(markdown).toContain("Allowed by maxDiffPixelRatio 0.02");
  });

  test("a missing image pair is reported and never fails the step", () => {
    const directory = mkdtempSync(path.join(tmpdir(), "visual-diff-empty-"));
    const result = execFileSync(
      process.execPath,
      [ANALYZER, "--dir", directory, "--name", "empty"],
      { encoding: "utf8" },
    );
    expect(result).toContain("no expected/actual PNG pair");
  });
});
