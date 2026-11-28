import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Guard for the approval-provenance defect found by the Master Vision audit.
 *
 * The Dashboard's autonomous chains must never approve anything through the
 * *user* commands: `approve_image_asset` / `approve_model3d_asset` are recorded
 * as `ApprovalRequest::User`, so a pipeline that calls them writes a human
 * decision it never received. Only a genuine click handler may call them.
 *
 * This is a static guard on purpose. The behaviour it protects is a property of
 * the call graph (which function calls which command), and the runtime proof
 * that a system approval needs a live consent lives in the Rust tests; the
 * remaining risk was precisely "a new chain forgot", which a source-level guard
 * catches on every run.
 */

const source = readFileSync(fileURLToPath(new URL("./StudioChatPage.tsx", import.meta.url)), "utf8");

/** The body of `const name = async (...) => { ... }`, brace-matched. */
function bodyOf(name: string): string {
  const start = source.indexOf(`const ${name} = async (`);
  expect(start, `${name} must exist`).toBeGreaterThan(-1);
  const open = source.indexOf("{", source.indexOf("=>", start));
  let depth = 0;
  for (let index = open; index < source.length; index += 1) {
    const char = source[index];
    if (char === "{") depth += 1;
    else if (char === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(open, index + 1);
    }
  }
  throw new Error(`unterminated body for ${name}`);
}

/**
 * Each autonomous chain and which approvals it makes. `runFullPipeline` approves
 * only the concept: the final 3D asset stays a user decision, which is why it
 * must NOT appear there.
 */
const AUTONOMOUS_CHAINS = [
  { name: "runAssetPack", model3d: true },
  { name: "runFullPipeline", model3d: false },
  { name: "runFullGame", model3d: true },
];

describe("autonomous approval guard", () => {
  for (const { name, model3d } of AUTONOMOUS_CHAINS) {
    it(`${name} approves only inside a recorded autonomy consent`, () => {
      const body = bodyOf(name);
      // The concept is always approved as a system decision naming the consent.
      expect(body).toContain("approveImageAssetAutonomously");
      expect(body).toMatch(/consentId/);
      if (model3d) expect(body).toContain("approveModel3dAssetAutonomously");
      else expect(body).not.toContain("approveModel3dAssetAutonomously");
      // And never through the human path.
      expect(body).not.toMatch(/approveImageAsset\(/);
      expect(body).not.toMatch(/approveModel3dAsset\(/);
    });
  }

  it("the full_game intent asks before running, like every other autonomous flow", () => {
    const dispatch = bodyOf("runAgent");
    const fullGame = dispatch.indexOf('plan.intent === "full_game"');
    expect(fullGame).toBeGreaterThan(-1);
    const after = dispatch.slice(fullGame, fullGame + 600);
    expect(after).toContain('presentAutonomyConsent(plan, planMsgId, "full_game"');
    expect(after).not.toContain("runFullGame(plan, planMsgId, prompt, highEndGraphics)");
  });

  it("runFullGame cannot be invoked without a consent id", () => {
    // Exactly one invocation exists, and it passes the granted consent plus the
    // prompt and graphics choice carried on the consent card.
    const calls = [...source.matchAll(/await runFullGame\([\s\S]{0,240}?\);/g)];
    expect(calls.length).toBe(1);
    const text = calls[0][0];
    expect(text).toContain("consent.consentId");
    expect(text).toContain("request.prompt");
    expect(text).toContain("request.highEnd");
  });

  it("the user commands are reachable only from click handlers", () => {
    // Every remaining plain call must sit in a handler whose name says it is a
    // user decision; none may be reachable from the autonomous chains above.
    const plain = [...source.matchAll(/^\s+await (approveImageAsset|approveModel3dAsset)\(/gm)];
    const handlers = ["handleApproveImage", "handleEscalateTo3d", "handleApprove3d"];
    const bodies = handlers.map(bodyOf);
    for (const match of plain) {
      const before = source.slice(0, match.index);
      const handlerStart = Math.max(
        ...handlers.map((name) => before.lastIndexOf(`const ${name} = async (`)),
      );
      expect(handlerStart, "a user approval call must belong to a click handler").toBeGreaterThan(-1);
      const handler = handlers.find(
        (name) => before.lastIndexOf(`const ${name} = async (`) === handlerStart,
      )!;
      expect(bodies[handlers.indexOf(handler)]).toContain(match[1]);
    }
  });
});
