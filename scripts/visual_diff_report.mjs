#!/usr/bin/env node
/**
 * Visual diff diagnostics: where a screenshot comparison changed, not just that
 * it did.
 *
 * `expect(page).toHaveScreenshot()` already writes `<name>-expected.png`,
 * `<name>-actual.png` and `<name>-diff.png` next to a failed test. This reads the
 * expected and actual images directly and reports the numbers a reviewer needs:
 * changed pixel count, changed percentage, the bounding box of the change, a
 * per-region breakdown, and the paths of all three images. The gate's own verdict
 * is untouched - the threshold lives in `playwright.config.ts` and
 * `maxDiffPixelRatio` still decides pass or fail; this only explains a failure.
 *
 * Two counts are reported, and they mean different things:
 *
 * * `changedPixels` - pixels whose colour distance exceeds the comparator's
 *   budget (`threshold`, the same per-pixel threshold `toHaveScreenshot` uses).
 *   This is the number the ratio is measured against.
 * * `exactChangedPixels` - pixels where any channel differs at all, including
 *   differences too small to count as a visual regression.
 *
 * No dependencies: PNG decoding uses only `node:zlib`. Supported input is 8-bit,
 * non-interlaced PNG with colour types 0, 2, 4 or 6, which is what Chromium and
 * Playwright emit. Anything else is reported as unsupported rather than guessed
 * at.
 *
 * Usage:
 *   node scripts/visual_diff_report.mjs --dir <test-output-dir> [--name LABEL]
 *   node scripts/visual_diff_report.mjs --expected a.png --actual b.png [--diff d.png]
 *
 * Always exits 0: a diagnostic that failed a job would turn one visual failure
 * into two, and would fail on a passing run where there is nothing to compare.
 */

import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { inflateSync } from "node:zlib";

const SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
export const DEFAULT_THRESHOLD = 0.2;
const MAX_DELTA = 35215;
const GRID_ROWS = 4;
const GRID_COLS = 4;

function paeth(left, up, upLeft) {
  const estimate = left + up - upLeft;
  const toLeft = Math.abs(estimate - left);
  const toUp = Math.abs(estimate - up);
  const toUpLeft = Math.abs(estimate - upLeft);
  if (toLeft <= toUp && toLeft <= toUpLeft) return left;
  return toUp <= toUpLeft ? up : upLeft;
}

function unfilter(line, previous, filter, channels) {
  const length = line.length;
  switch (filter) {
    case 0:
      return;
    case 1:
      for (let index = channels; index < length; index += 1) {
        line[index] = (line[index] + line[index - channels]) & 0xff;
      }
      return;
    case 2:
      for (let index = 0; index < length; index += 1) {
        line[index] = (line[index] + previous[index]) & 0xff;
      }
      return;
    case 3:
      for (let index = 0; index < length; index += 1) {
        const left = index >= channels ? line[index - channels] : 0;
        line[index] = (line[index] + ((left + previous[index]) >> 1)) & 0xff;
      }
      return;
    case 4:
      for (let index = 0; index < length; index += 1) {
        const left = index >= channels ? line[index - channels] : 0;
        const upLeft = index >= channels ? previous[index - channels] : 0;
        line[index] = (line[index] + paeth(left, previous[index], upLeft)) & 0xff;
      }
      return;
    default:
      throw new Error(`unsupported PNG scanline filter ${filter}`);
  }
}

/** Decode an 8-bit non-interlaced PNG into RGBA pixels. */
export function decodePng(buffer) {
  if (buffer.length < 8 || !buffer.subarray(0, 8).equals(SIGNATURE)) {
    throw new Error("not a PNG (bad signature)");
  }
  let offset = 8;
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  let interlace = 0;
  const data = [];
  while (offset + 8 <= buffer.length) {
    const length = buffer.readUInt32BE(offset);
    const type = buffer.toString("ascii", offset + 4, offset + 8);
    const chunk = buffer.subarray(offset + 8, offset + 8 + length);
    offset += 12 + length;
    if (type === "IHDR") {
      width = chunk.readUInt32BE(0);
      height = chunk.readUInt32BE(4);
      bitDepth = chunk[8];
      colorType = chunk[9];
      interlace = chunk[12];
    } else if (type === "IDAT") {
      data.push(chunk);
    } else if (type === "IEND") {
      break;
    }
  }
  if (!width || !height) throw new Error("PNG has no readable header");
  if (bitDepth !== 8) throw new Error(`unsupported PNG bit depth ${bitDepth}`);
  if (interlace !== 0) throw new Error("interlaced PNGs are not supported");
  const channels = { 0: 1, 2: 3, 4: 2, 6: 4 }[colorType];
  if (!channels) throw new Error(`unsupported PNG colour type ${colorType}`);

  const raw = inflateSync(Buffer.concat(data));
  const stride = width * channels;
  const pixels = Buffer.alloc(width * height * 4);
  let previous = Buffer.alloc(stride);
  let position = 0;
  for (let y = 0; y < height; y += 1) {
    const filter = raw[position];
    position += 1;
    const line = Buffer.from(raw.subarray(position, position + stride));
    position += stride;
    unfilter(line, previous, filter, channels);
    for (let x = 0; x < width; x += 1) {
      const source = x * channels;
      const target = (y * width + x) * 4;
      if (channels === 1) {
        pixels[target] = line[source];
        pixels[target + 1] = line[source];
        pixels[target + 2] = line[source];
        pixels[target + 3] = 255;
      } else if (channels === 2) {
        pixels[target] = line[source];
        pixels[target + 1] = line[source];
        pixels[target + 2] = line[source];
        pixels[target + 3] = line[source + 1];
      } else if (channels === 3) {
        pixels[target] = line[source];
        pixels[target + 1] = line[source + 1];
        pixels[target + 2] = line[source + 2];
        pixels[target + 3] = 255;
      } else {
        pixels[target] = line[source];
        pixels[target + 1] = line[source + 1];
        pixels[target + 2] = line[source + 2];
        pixels[target + 3] = line[source + 3];
      }
    }
    previous = line;
  }
  return { width, height, data: pixels };
}

/** Colour distance in YIQ, with each pixel composited over white first. */
function colorDelta(left, right, index) {
  const r1 = left[index];
  const g1 = left[index + 1];
  const b1 = left[index + 2];
  const a1 = left[index + 3];
  const r2 = right[index];
  const g2 = right[index + 1];
  const b2 = right[index + 2];
  const a2 = right[index + 3];
  if (r1 === r2 && g1 === g2 && b1 === b2 && a1 === a2) return 0;

  const alpha1 = a1 / 255;
  const alpha2 = a2 / 255;
  const r1b = 255 + (r1 - 255) * alpha1;
  const g1b = 255 + (g1 - 255) * alpha1;
  const b1b = 255 + (b1 - 255) * alpha1;
  const r2b = 255 + (r2 - 255) * alpha2;
  const g2b = 255 + (g2 - 255) * alpha2;
  const b2b = 255 + (b2 - 255) * alpha2;
  if (r1b === r2b && g1b === g2b && b1b === b2b) return 0;

  const y = 0.29889531 * (r1b - r2b) + 0.58662247 * (g1b - g2b) + 0.11448223 * (b1b - b2b);
  const i = 0.59597799 * (r1b - r2b) - 0.2741761 * (g1b - g2b) - 0.32180189 * (b1b - b2b);
  const q = 0.21147017 * (r1b - r2b) - 0.52261711 * (g1b - g2b) + 0.31114694 * (b1b - b2b);
  return 0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q;
}

/**
 * Compare two decoded images.
 *
 * `threshold` is the same per-pixel budget `toHaveScreenshot` uses (Playwright's
 * default is 0.2); the changed set is the pixels above it, so `ratio` is the
 * number `maxDiffPixelRatio` is compared against.
 */
export function comparePngs(expected, actual, options = {}) {
  const threshold = options.threshold ?? DEFAULT_THRESHOLD;
  const budget = MAX_DELTA * threshold * threshold;
  if (expected.width !== actual.width || expected.height !== actual.height) {
    return {
      sizeMismatch: true,
      expected: { width: expected.width, height: expected.height },
      actual: { width: actual.width, height: actual.height },
    };
  }
  const { width, height } = expected;
  const total = width * height;
  const counts = Array.from({ length: GRID_ROWS }, () => new Array(GRID_COLS).fill(0));
  let changed = 0;
  let exact = 0;
  let minX = width;
  let minY = height;
  let maxX = -1;
  let maxY = -1;

  for (let y = 0; y < height; y += 1) {
    const row = Math.min(GRID_ROWS - 1, Math.floor((y * GRID_ROWS) / height));
    for (let x = 0; x < width; x += 1) {
      const index = (y * width + x) * 4;
      if (
        expected.data[index] !== actual.data[index]
        || expected.data[index + 1] !== actual.data[index + 1]
        || expected.data[index + 2] !== actual.data[index + 2]
        || expected.data[index + 3] !== actual.data[index + 3]
      ) {
        exact += 1;
      }
      if (colorDelta(expected.data, actual.data, index) > budget) {
        changed += 1;
        const column = Math.min(GRID_COLS - 1, Math.floor((x * GRID_COLS) / width));
        counts[row][column] += 1;
        if (x < minX) minX = x;
        if (y < minY) minY = y;
        if (x > maxX) maxX = x;
        if (y > maxY) maxY = y;
      }
    }
  }

  const rowHeight = Math.ceil(height / GRID_ROWS);
  const columnWidth = Math.ceil(width / GRID_COLS);
  return {
    sizeMismatch: false,
    width,
    height,
    totalPixels: total,
    threshold,
    changedPixels: changed,
    ratio: total ? changed / total : 0,
    exactChangedPixels: exact,
    exactRatio: total ? exact / total : 0,
    boundingBox: changed
      ? { x: minX, y: minY, width: maxX - minX + 1, height: maxY - minY + 1 }
      : null,
    regions: counts.map((row, rowIndex) =>
      row.map((count, columnIndex) => ({
        row: rowIndex,
        column: columnIndex,
        x: columnIndex * columnWidth,
        y: rowIndex * rowHeight,
        width: columnWidth,
        height: rowHeight,
        changedPixels: count,
        ratio: count / (rowHeight * columnWidth),
      })),
    ),
  };
}

function percent(value) {
  return `${(value * 100).toFixed(3)}%`;
}

function pixels(value) {
  return value.toLocaleString("en-US");
}

/** The markdown section for one comparison. */
export function formatReport(label, result, paths = {}, allowance = null) {
  const lines = [`## Visual diff - ${label}`, ""];
  if (result.sizeMismatch) {
    lines.push(
      "The images are different sizes, so no pixel comparison is possible:",
      "",
      `* expected: ${result.expected.width}x${result.expected.height}`,
      `* actual: ${result.actual.width}x${result.actual.height}`,
      "",
    );
    return `${lines.join("\n")}\n`;
  }
  lines.push(
    "| Metric | Value |",
    "| --- | --- |",
    `| Image size | ${result.width}x${result.height} (${pixels(result.totalPixels)} px) |`,
    `| Changed pixels | ${pixels(result.changedPixels)} (${percent(result.ratio)}) |`,
    `| Changed pixels, any channel differs | ${pixels(result.exactChangedPixels)} (${percent(result.exactRatio)}) |`,
    `| Per-pixel threshold | ${result.threshold} |`,
  );
  if (allowance !== null) {
    const budget = Math.floor(allowance * result.totalPixels);
    lines.push(
      `| Allowed by maxDiffPixelRatio ${allowance} | ${pixels(budget)} px (${percent(allowance)}) |`,
      `| Budget used | ${budget ? percent(result.changedPixels / budget) : "n/a"} |`,
    );
  }
  if (result.boundingBox) {
    const box = result.boundingBox;
    lines.push(`| Bounding box | x=${box.x} y=${box.y} w=${box.width} h=${box.height} |`);
  } else {
    lines.push("| Bounding box | none - no pixel changed |");
  }

  lines.push("", "### Changed pixels by region (4x4, top-left origin)", "");
  lines.push("| Row | Columns (changed px, share of region) |", "| --- | --- |");
  for (const row of result.regions) {
    const cells = row.map(
      (region) => `${region.changedPixels} px (${percent(region.ratio)})`,
    );
    lines.push(`| ${row[0].row + 1} (y=${row[0].y}) | ${cells.join(" \\| ")} |`);
  }

  const attribute = (name, value) => {
    const entry = paths[name];
    const relative = entry && typeof entry === "object" ? entry.relative : entry;
    const absolute = entry && typeof entry === "object" ? entry.absolute : entry;
    if (!relative) return null;
    return `| ${name}.png | \`${relative}\`${absolute && absolute !== relative ? ` (\`${absolute}\`)` : ""} |`;
  };
  const images = [attribute("expected", "expected"), attribute("actual", "actual"), attribute("diff", "diff")];
  const present = images.filter(Boolean);
  if (present.length) {
    lines.push("", "### Images", "", "| Image | Path |", "| --- | --- |", ...present);
  }
  return `${lines.join("\n")}\n`;
}

function walk(directory, found = []) {
  for (const entry of readdirSync(directory)) {
    const full = path.join(directory, entry);
    const stat = statSync(full);
    if (stat.isDirectory()) walk(full, found);
    else if (entry.toLowerCase().endsWith(".png")) found.push(full);
  }
  return found;
}

function relativeToCwd(file) {
  const relative = path.relative(process.cwd(), file);
  return relative && !relative.startsWith("..") ? relative : file;
}

function imagesFor(dir, explicit) {
  if (explicit.expected && explicit.actual) {
    return { expected: explicit.expected, actual: explicit.actual, diff: explicit.diff };
  }
  if (!dir || !existsSync(dir)) return null;
  const files = walk(dir);
  const pick = (suffix) => files.find((file) => path.basename(file).toLowerCase() === `${suffix}.png`)
    || files.find((file) => path.basename(file).toLowerCase().endsWith(`-${suffix}.png`));
  const expected = pick("expected");
  const actual = pick("actual");
  if (!expected || !actual) return null;
  return { expected, actual, diff: pick("diff") };
}

function parseArgs(argv) {
  const options = { threshold: DEFAULT_THRESHOLD, allowance: null };
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    const value = argv[index + 1];
    if (flag === "--dir") options.dir = value;
    else if (flag === "--name") options.name = value;
    else if (flag === "--expected") options.expected = value;
    else if (flag === "--actual") options.actual = value;
    else if (flag === "--diff") options.diff = value;
    else if (flag === "--threshold") options.threshold = Number(value);
    else if (flag === "--allowance") options.allowance = Number(value);
    else if (flag === "--out") options.out = value;
    else if (flag === "--json") options.json = true;
    else if (flag === "--label") options.name = value;
    else if (!flag.startsWith("--")) continue;
    if (flag !== "--json" && value !== undefined) index += 1;
  }
  return options;
}

/** Analyse one pair; returns null with a message when nothing can be compared. */
export function analyzePair(options) {
  const images = imagesFor(options.dir, options);
  if (!images) {
    return { skipped: "no expected/actual PNG pair was found to compare" };
  }
  let expected;
  let actual;
  try {
    expected = decodePng(readFileSync(images.expected));
    actual = decodePng(readFileSync(images.actual));
  } catch (error) {
    return { skipped: `the images could not be decoded (${error.message})` };
  }
  const result = comparePngs(expected, actual, { threshold: options.threshold });
  const paths = {};
  for (const [name, file] of Object.entries(images)) {
    if (file) paths[name] = { relative: relativeToCwd(file), absolute: path.resolve(file) };
  }
  return { result, paths, name: options.name || path.basename(path.dirname(images.actual)) };
}

export function main(argv = process.argv.slice(2)) {
  try {
    const options = parseArgs(argv);
    const analysis = analyzePair(options);
    if (analysis.skipped) {
      console.log(`visual diff: ${analysis.skipped}`);
      return 0;
    }
    const markdown = formatReport(analysis.name, analysis.result, analysis.paths, options.allowance);
    if (options.json) {
      console.log(JSON.stringify({ name: analysis.name, paths: analysis.paths, result: analysis.result }, null, 2));
    } else {
      console.log(markdown);
    }
    if (options.out) {
      mkdirSync(path.dirname(path.resolve(options.out)), { recursive: true });
      writeFileSync(options.out, `${markdown}\n`, "utf8");
    }
    if (!analysis.result.sizeMismatch) {
      const box = analysis.result.boundingBox;
      console.log(
        `visual diff: ${pixels(analysis.result.changedPixels)} changed px `
        + `(${percent(analysis.result.ratio)}) in ${analysis.result.width}x${analysis.result.height}`
        + (box ? `, bbox ${box.width}x${box.height} at ${box.x},${box.y}` : ", identical images"),
      );
    }
    return 0;
  } catch (error) {
    // A diagnostic must never fail the job that already failed.
    console.log(`visual diff: diagnostics unavailable (${error.message})`);
    return 0;
  }
}

if (import.meta.url === `file://${process.argv[1]?.replace(/\\/g, "/")}` || process.argv[1]?.endsWith("visual_diff_report.mjs")) {
  process.exitCode = main();
}
