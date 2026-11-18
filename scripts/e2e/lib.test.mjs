// Unit tests for the E2E job-progress wait — the primitive the slow asset-flow
// stage uses instead of fixed sleeps or chat-text timers. The clock and sleep
// are injected so the polling rules are pinned without a database or a real
// 30-minute chain.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  attachDecision,
  buildFreshness,
  newestSourceMs,
  artifactStageVerdict,
  codeMilestoneVerdict,
  glbInspect,
  staleCardVerdict,
  unsettledMessage,
  waitForJobProgress,
  waitForNewReadyCard,
} from "./lib.mjs";

/** A deterministic clock: `sleep(ms)` advances it, nothing else does. */
function fakeClock(start = 1_000) {
  let t = start;
  return {
    now: () => t,
    sleep: async (ms) => {
      t += ms;
    },
    elapsed: () => t - start,
  };
}

describe("codeMilestoneVerdict (file on disk + run status)", () => {
  const file = "C:/game/Assets/PlayerController.cs";
  const content = "void Update() { if (Input.GetKey(KeyCode.W)) transform.Translate(Vector3.forward); }";
  const run = {
    run_id: "run-1",
    task: "write a PlayerController.cs script that moves the player with WASD in Unity",
    status: "succeeded",
    model: "mock-coder",
    steps_used: 4,
    files_written: 1,
    error_message: null,
  };

  it("passes only when the file carries the code AND this task's run succeeded", () => {
    const verdict = codeMilestoneVerdict({ file, content, run });
    expect(verdict.ok).toBe(true);
    expect(verdict).toMatchObject({ hasFile: true, hasCode: true, runIsOurs: true, runSucceeded: true });
    expect(verdict.detail).toContain("run succeeded via mock-coder (4 steps, 1 file(s))");
  });

  it("fails a run that wrote the file and then failed", () => {
    const verdict = codeMilestoneVerdict({
      file,
      content,
      run: { ...run, status: "failed", error_message: "could not parse a tool-call JSON object" },
    });
    expect(verdict.ok).toBe(false);
    expect(verdict.hasCode).toBe(true);
    expect(verdict.runSucceeded).toBe(false);
    expect(verdict.detail).toContain("run failed");
    expect(verdict.detail).toContain("could not parse a tool-call JSON object");
  });

  it("never accepts an older successful run for a new send", () => {
    const verdict = codeMilestoneVerdict({
      file,
      content,
      run: { ...run, task: "repair the lighting in MainScene", status: "succeeded" },
    });
    expect(verdict.ok).toBe(false);
    expect(verdict.runIsOurs).toBe(false);
    expect(verdict.detail).toContain("newest run is a different task");
  });

  it("fails when no run was recorded at all", () => {
    const verdict = codeMilestoneVerdict({ file, content, run: null });
    expect(verdict.ok).toBe(false);
    expect(verdict.detail).toContain("run missing");
  });

  it("fails a file that does not carry the requested code", () => {
    const verdict = codeMilestoneVerdict({ file, content: "public class PlayerController {}", run });
    expect(verdict.ok).toBe(false);
    expect(verdict.hasCode).toBe(false);
  });

  it("quotes the chat when the file never landed", () => {
    const verdict = codeMilestoneVerdict({ file: null, content: "", run, chatExcerpt: '"Run failed"' });
    expect(verdict.ok).toBe(false);
    expect(verdict.detail).toContain("(no file)");
    expect(verdict.detail).toContain('"Run failed"');
  });
});

/** A minimal but well-formed GLB: header + one JSON chunk. */
function buildGlb({
  version = 2,
  json = { asset: { version: "2.0" }, meshes: [{ primitives: [{}] }], accessors: [{}] },
  declaredLength,
} = {}) {
  const text = Buffer.from(typeof json === "string" ? json : JSON.stringify(json), "utf8");
  const padded = Buffer.concat([text, Buffer.alloc((4 - (text.length % 4)) % 4, 0x20)]);
  const total = 12 + 8 + padded.length;
  const header = Buffer.alloc(12);
  header.write("glTF", 0, "latin1");
  header.writeUInt32LE(version, 4);
  header.writeUInt32LE(declaredLength ?? total, 8);
  const chunkHead = Buffer.alloc(8);
  chunkHead.writeUInt32LE(padded.length, 0);
  chunkHead.writeUInt32LE(0x4e4f534a, 4); // "JSON"
  return Buffer.concat([header, chunkHead, padded]);
}

describe("glbInspect (the 3D output is a model, not just bytes)", () => {
  it("accepts a glTF 2.0 file that describes geometry", () => {
    const facts = glbInspect(
      buildGlb({
        json: {
          asset: { version: "2.0", generator: "Nexora Blender pass" },
          meshes: [{ primitives: [{}, {}] }, { primitives: [{}] }],
          nodes: [{}, {}],
          materials: [{}],
          accessors: [{}, {}, {}],
        },
      }),
    );
    expect(facts.ok).toBe(true);
    expect(facts.reason).toBeNull();
    expect(facts).toMatchObject({ version: 2, meshes: 2, primitives: 3, nodes: 2, accessors: 3 });
    expect(facts.detail).toContain("valid glTF 2.0 · 2 mesh(es)/3 primitive(s)");
  });

  it("rejects a file that is only big enough to pass a size check", () => {
    const stub = Buffer.alloc(64 * 1024, 0);
    const facts = glbInspect(stub);
    expect(facts.ok).toBe(false);
    expect(facts.reason).toContain("not a binary glTF");
  });

  it("rejects a non-2 glTF version", () => {
    const facts = glbInspect(buildGlb({ version: 1 }));
    expect(facts.ok).toBe(false);
    expect(facts.reason).toContain("glTF version 1");
  });

  it("rejects a truncated file whose header disagrees with its size", () => {
    const complete = buildGlb();
    const facts = glbInspect(complete.subarray(0, complete.length - 4));
    expect(facts.ok).toBe(false);
    expect(facts.reason).toContain("header declares");
  });

  it("rejects an unparseable JSON chunk", () => {
    const facts = glbInspect(buildGlb({ json: "{ not json at all" }));
    expect(facts.ok).toBe(false);
    expect(facts.reason).toContain("JSON chunk does not parse");
  });

  it("rejects a container with no mesh primitives", () => {
    const facts = glbInspect(buildGlb({ json: { asset: { version: "2.0" }, nodes: [{}] } }));
    expect(facts.ok).toBe(false);
    expect(facts.reason).toContain("no mesh primitives");
  });

  it("rejects geometry that is not addressable through accessors", () => {
    const facts = glbInspect(buildGlb({ json: { asset: { version: "2.0" }, meshes: [{ primitives: [{}] }] } }));
    expect(facts.ok).toBe(false);
    expect(facts.reason).toContain("no accessors");
  });

  it("rejects an empty or tiny buffer", () => {
    expect(glbInspect(Buffer.alloc(0)).reason).toContain("too short");
    expect(glbInspect(Buffer.alloc(12)).reason).toContain("too short");
  });
});

describe("staleCardVerdict (a deleted asset's card drops its actions)", () => {
  it("passes a card that keeps only the stale notice", () => {
    const v = staleCardVerdict({ staleNotices: 1, buttonTexts: [] });
    expect(v.ok).toBe(true);
    expect(v.forbidden).toEqual([]);
  });

  it("fails a card that still offers any asset action", () => {
    for (const text of ["✅ Approve", "🧊 Continue to 3D", "🧊 Make a 3D asset from this", "🎮 Send to Unity"]) {
      const v = staleCardVerdict({ staleNotices: 1, buttonTexts: [text] });
      expect(v.ok).toBe(false);
      expect(v.forbidden).toEqual([text]);
    }
  });

  it("fails a card that dropped its actions but shows no stale notice", () => {
    const v = staleCardVerdict({ staleNotices: 0, buttonTexts: [] });
    expect(v.ok).toBe(false);
  });
});

describe("waitForJobProgress", () => {
  it("stops as soon as the job reports done, without a trailing sleep", async () => {
    const clock = fakeClock();
    const rows = [
      { status: "running", progress: 12 },
      { status: "running", progress: 64 },
      { status: "completed", progress: 100 },
    ];
    let reads = 0;
    const result = await waitForJobProgress({
      read: async () => rows[Math.min(reads++, rows.length - 1)],
      isDone: (job) => job.status === "completed",
      intervalMs: 20_000,
      deadlineMs: 60 * 60_000,
      now: clock.now,
      sleep: clock.sleep,
    });

    expect(result.timedOut).toBe(false);
    expect(result.state).toEqual({ status: "completed", progress: 100 });
    expect(result.samples).toBe(3);
    expect(result.progress).toBe(100);
    expect(result.elapsedMs).toBe(40_000);
    expect(reads).toBe(3);
  });

  it("reports each progress or stage change once and keeps the stages in order", async () => {
    const clock = fakeClock();
    const rows = [
      { stage: "queued", progress: 0 },
      { stage: "queued", progress: 0 },
      { stage: "cleaning", progress: 0 },
      { stage: "cleaning", progress: 40 },
      { stage: "optimizing", progress: 40 },
      { stage: "optimizing", progress: 90 },
    ];
    let reads = 0;
    const seen = [];
    const result = await waitForJobProgress({
      read: async () => rows[Math.min(reads++, rows.length - 1)],
      isDone: (job) => job.progress === 90,
      onProgress: ({ progress, stage }) => seen.push(`${stage}:${progress}`),
      intervalMs: 10_000,
      deadlineMs: 10 * 60_000,
      now: clock.now,
      sleep: clock.sleep,
    });

    expect(result.timedOut).toBe(false);
    // Unchanged rows are silent: two `queued:0` reads report once.
    expect(seen).toEqual([
      "queued:0",
      "cleaning:0",
      "cleaning:40",
      "optimizing:40",
      "optimizing:90",
    ]);
    expect(result.stages).toEqual(["queued", "cleaning", "optimizing"]);
  });

  it("keeps waiting while the job has not appeared and gives up at the deadline", async () => {
    const clock = fakeClock();
    let reads = 0;
    const result = await waitForJobProgress({
      read: async () => {
        reads += 1;
        return null;
      },
      intervalMs: 15_000,
      deadlineMs: 60_000,
      now: clock.now,
      sleep: clock.sleep,
    });

    expect(result.timedOut).toBe(true);
    expect(result.state).toBeNull();
    expect(result.samples).toBe(0);
    expect(reads).toBe(5); // t=0, 15s, 30s, 45s, 60s — the deadline stops it
  });

  it("times out with the percent a stalled job reached", async () => {
    const clock = fakeClock();
    const result = await waitForJobProgress({
      read: async () => ({ status: "running", progress: 37 }),
      isDone: (job) => job.status === "completed",
      intervalMs: 20_000,
      deadlineMs: 60_000,
      now: clock.now,
      sleep: clock.sleep,
    });

    expect(result.timedOut).toBe(true);
    expect(result.progress).toBe(37);
    expect(result.state?.status).toBe("running");
    expect(result.samples).toBe(4);
  });
});

describe("unsettledMessage (one wording for a settle failure)", () => {
  it("names the wait and the log excerpt", () => {
    expect(unsettledMessage({ timeoutMs: 300_000 })).toBe(
      "chat did not settle within 300000ms (still streaming)",
    );
    expect(unsettledMessage({ timeoutMs: 300_000, tail: "Working…" })).toBe(
      `chat did not settle within 300000ms (still streaming) — log tail: ${JSON.stringify("Working…")}`,
    );
  });
});

describe("buildFreshness (a green run must describe this tree)", () => {
  it("refuses a binary older than the newest source", () => {
    const verdict = buildFreshness({
      exeMtime: 1_000,
      newestSource: 91_000,
      exe: "app.exe",
      source: "src-tauri/src/jobs.rs",
    });
    expect(verdict.fresh).toBe(false);
    expect(verdict.reason).toContain("90s");
    expect(verdict.reason).toContain("src-tauri/src/jobs.rs");
    expect(verdict.reason).toContain("E2E_ALLOW_STALE_APP=1");
  });

  it("accepts a binary built after the newest source", () => {
    expect(buildFreshness({ exeMtime: 91_000, newestSource: 90_000 }).fresh).toBe(true);
  });

  it("treats a missing binary as stale, not as fresh", () => {
    expect(buildFreshness({ exeMtime: 0, newestSource: 90_000, exe: "x.exe" }).fresh).toBe(false);
  });

  it("finds the newest file inside the source trees, not just the configs", () => {
    // The recursion used to record nothing (an accumulator passed by value), so
    // a 09:02 binary looked newer than a 10:30 Rust edit and the gate passed a
    // build that could not contain it.
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "e2e-freshness-"));
    const write = (relative, secondsAgo) => {
      const full = path.join(root, relative);
      fs.mkdirSync(path.dirname(full), { recursive: true });
      fs.writeFileSync(full, "// x\n");
      const when = new Date(Date.now() - secondsAgo * 1000);
      fs.utimesSync(full, when, when);
      return full;
    };
    try {
      write("package.json", 900);
      write(path.join("src", "App.tsx"), 600);
      const newest = write(path.join("src-tauri", "src", "jobs.rs"), 60);
      expect(newestSourceMs(root).file).toBe(newest);
      // The gate then refuses a binary older than that file, naming it.
      const verdict = buildFreshness({
        exeMtime: Date.now() - 5 * 60_000,
        newestSource: newestSourceMs(root).mtime,
        exe: "app.exe",
        source: newestSourceMs(root).file,
      });
      expect(verdict.fresh).toBe(false);
      expect(verdict.reason).toContain("jobs.rs");
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("attachDecision (always launch; never join a foreign instance)", () => {
  it("refuses a port another instance already holds", () => {
    expect(attachDecision({ cdpUp: true })).toBe("refuse");
  });

  it("launches its own private instance when the port is free", () => {
    expect(attachDecision({ cdpUp: false })).toBe("launch");
  });
});

describe("waitForNewReadyCard (a green needs a card from THIS send)", () => {
  it("turns true only once the count grows past the history", async () => {
    const clock = fakeClock();
    let cards = 3;
    let reads = 0;
    const appeared = await waitForNewReadyCard(
      async () => {
        reads += 1;
        if (reads === 3) cards += 1;
        return cards;
      },
      3,
      { timeoutMs: 60_000, intervalMs: 5_000, now: clock.now, sleep: clock.sleep },
    );
    expect(appeared).toBe(true);
    expect(reads).toBe(3);
  });

  it("fails when the conversation only holds cards from history", async () => {
    const clock = fakeClock();
    let reads = 0;
    const appeared = await waitForNewReadyCard(
      async () => {
        reads += 1;
        return 3;
      },
      3,
      { timeoutMs: 20_000, intervalMs: 5_000, now: clock.now, sleep: clock.sleep },
    );
    expect(appeared).toBe(false);
    // Polled until the deadline rather than trusting a stale count.
    expect(reads).toBeGreaterThan(1);
    expect(clock.elapsed()).toBeGreaterThanOrEqual(20_000);
  });
});

describe("artifactStageVerdict (artifact verdict survives a settle timeout)", () => {
  it("passes the artifact verdict through untouched when the chat settled", () => {
    const artifact = { ok: true, detail: "asset card with Approve action appeared" };
    expect(artifactStageVerdict(artifact, { settled: true, timeoutMs: 300_000 })).toBe(artifact);
  });

  it("fails on an unsettled chat even when the artifact was green", () => {
    const verdict = artifactStageVerdict(
      { ok: true, detail: "asset card with Approve action appeared" },
      { settled: false, timeoutMs: 420_000, tail: "Working…" },
    );
    expect(verdict.ok).toBe(false);
    expect(verdict.detail).toContain("asset card with Approve action appeared");
    expect(verdict.detail).toContain("did not settle within 420000ms");
    expect(verdict.detail).toContain("the artifact itself was green");
    expect(verdict.detail).toContain(JSON.stringify("Working…"));
  });

  it("keeps a genuine artifact failure as the reported failure, not the timeout", () => {
    const verdict = artifactStageVerdict(
      { ok: false, detail: "no ready-asset card within 5 min" },
      { settled: false, timeoutMs: 300_000 },
    );
    expect(verdict.ok).toBe(false);
    // The artifact's own wording leads; the timeout is context after it, and a
    // failed artifact is never labelled green.
    expect(verdict.detail.startsWith("no ready-asset card within 5 min")).toBe(true);
    expect(verdict.detail).toContain("did not settle within 300000ms");
    expect(verdict.detail).not.toContain("the artifact itself was green");
  });
});
