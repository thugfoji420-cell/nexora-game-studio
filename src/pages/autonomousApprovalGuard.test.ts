import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { APPROVAL_SURFACES, analyseApprovalGuard, describeUse } from "../testing/approvalGuardAnalysis";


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

/* ------------------------------------------------------------------------- *
 * Structural assertions — the analysis itself lives in
 * `src/testing/approvalGuardAnalysis.ts`; this file only states the rules:
 *
 *   1. a plain approval helper may only be *used* from a function the UI
 *      reaches through an interaction prop (`onClick`, `onApprove`, …), or
 *      inline inside one;
 *   2. no function reachable from an autonomous root may call, or pass as a
 *      value, a plain approval helper (catches the "move it into a helper the
 *      chain calls" and `list.map(approveImageAsset)` bypasses);
 *   3. every consent-scoped approval must pass an identifier that names a
 *      consent — a string literal does not count;
 *   4. no file outside the covered list may reference a plain approval helper;
 *   5. every guarded file must parse cleanly, so parser recovery can never
 *      silently remove a node from the call graph.
 * ------------------------------------------------------------------------- */

const report = analyseApprovalGuard();

/**
 * The surface contract this guard promises to cover, written out here rather than
 * read back from the analysis module. `APPROVAL_SURFACES` is what the engine
 * iterates; this list is the independent expectation, so the engine cannot
 * validate itself by agreeing with itself. Together with the per-surface counts
 * below it fails when a surface is dropped, renamed, added on one side only, or
 * silently stops being analysed.
 */
const EXPECTED_SURFACES = [
  "pages/StudioChatPage.tsx",
  "components/SmartBrainImagePanel.tsx",
  "components/SmartTaskCard.tsx",
  "pages/HunyuanGeneratorPage.tsx",
  "pages/ImageApprovalPage.tsx",
  "pages/ImageGeneratorPage.tsx",
  "pages/Model3dReviewPage.tsx",
  "pages/MaterialStudioPage.tsx",
];

/** Plain approval uses per surface, counted by hand from source. */
const EXPECTED_PLAIN_USES: Record<string, number> = {
  "pages/StudioChatPage.tsx": 3,
  "components/SmartBrainImagePanel.tsx": 1,
  "components/SmartTaskCard.tsx": 2,
  "pages/HunyuanGeneratorPage.tsx": 3,
  "pages/ImageApprovalPage.tsx": 1,
  "pages/ImageGeneratorPage.tsx": 1,
  "pages/Model3dReviewPage.tsx": 1,
  "pages/MaterialStudioPage.tsx": 1,
};

describe("autonomous approval guard — every approval surface", () => {
  it("derives each approval command's contract from the service modules", () => {
    // If a helper is renamed, or a command gains/loses a consent twin, this fails
    // loudly instead of quietly matching nothing.
    const contracts = [...report.contracts]
      .filter((contract) => contract.command.startsWith("approve_"))
      .map((contract) => `${contract.command} -> ${contract.helper}`)
      .sort();
    expect(contracts).toEqual([
      "approve_image_asset -> approveImageAsset",
      "approve_image_asset_autonomous -> approveImageAssetAutonomously",
      "approve_model3d_asset -> approveModel3dAsset",
      "approve_model3d_asset_autonomous -> approveModel3dAssetAutonomously",
      "approve_textured_asset -> approveTexturedAsset",
    ]);
    // The textured gate has no autonomous twin: it is decided on the material
    // job alone, so an autonomous path may never reach it at all.
    expect(report.helperByName.has("approveTexturedAsset")).toBe(true);
    expect([...report.consentScoped].sort()).toEqual([
      "approveImageAssetAutonomously",
      "approveModel3dAssetAutonomously",
    ]);
    expect([...report.plainApprovals].sort()).toEqual([
      "approveImageAsset",
      "approveModel3dAsset",
      "approveTexturedAsset",
    ]);
    // A name collision would make the lookup ambiguous.
    expect(new Set(report.contracts.map((contract) => contract.helper)).size).toBe(report.contracts.length);
  });

  it("parses every guarded file without parser recovery", () => {
    const problems = [...report.surfaces.flatMap((surface) => surface.recovery), ...report.outsideRecovery];
    expect(problems).toEqual([]);
    // Two independent comparisons: the engine's list against the contract, and
    // the surfaces it actually analysed against the contract. A surface that is
    // dropped, renamed or added on either side fails here; comparing against the
    // engine's own constant would have passed in all four cases.
    expect([...APPROVAL_SURFACES]).toEqual(EXPECTED_SURFACES);
    expect(report.surfaces.map((surface) => surface.file)).toEqual(EXPECTED_SURFACES);
    // The sweep is only meaningful if it enumerated the tree. Without these, an
    // empty or truncated file list would leave both recovery collections empty
    // above — and the outside-surface rule below — passing over nothing.
    expect(report.sweptFiles.length).toBeGreaterThan(0);
    expect(report.sweptFiles).toContain("testing/approvalGuardAnalysis.ts");
    expect(report.sweptFiles).toEqual(expect.arrayContaining(EXPECTED_SURFACES));
  });

  it("analyses every surface and still sees its known call sites", () => {
    const counts = Object.fromEntries(report.surfaces.map((surface) => [surface.file, surface.plainUses.length]));
    expect(counts).toEqual(EXPECTED_PLAIN_USES);
  });

  it("no plain approval use sits outside a user-interaction handler", () => {
    const offenders = report.plainUses
      .filter((use) => !use.inInteraction && (use.scope === null || !report.userReachable.has(use.scope)))
      .map((use) => describeUse(use));
    expect(offenders).toEqual([]);
  });

  it("no autonomous path can reach a plain approval use", () => {
    // Downward closure from every autonomous root: if a chain can call a
    // function, that function may not approve (or hand a helper) through the
    // user path.
    const offenders = report.plainUses
      .filter((use) => use.scope !== null && report.autonomousReachable.has(use.scope))
      .map((use) => `${describeUse(use)} reachable from an autonomous root`);
    expect(offenders).toEqual([]);
  });

  it("every consent-scoped approval passes a consent-bearing identifier", () => {
    const offenders = report.surfaces.flatMap((surface) =>
      surface.consentUses
        .filter((use) => !use.namesConsent)
        .map((use) => `${surface.file}:${use.line} ${use.helper} (${use.via}) does not name a consent value`),
    );
    expect(offenders).toEqual([]);
  });

  it("derives autonomous roots from consent evidence, not from function names", () => {
    // Every chain carries a grant into its body and/or makes a consent-scoped
    // approval; that is its reason to be a root.
    for (const { name } of AUTONOMOUS_CHAINS) {
      const key = `pages/StudioChatPage.tsx#${name}`;
      expect(report.seeds).toContain(key);
      expect([...(report.rootEvidence.get(key) ?? [])].join(" ")).toMatch(/consent/);
    }
    // A function that is not named `run*` is still a root because it opens and
    // retires grants: `handleAutonomyChoice` is the autonomy dispatch itself.
    const choice = "pages/StudioChatPage.tsx#handleAutonomyChoice";
    expect(report.seeds).toContain(choice);
    expect([...(report.rootEvidence.get(choice) ?? [])].join(" ")).toMatch(/consent lifecycle/);
    // The plan dispatcher is a root because it calls the consent presenter —
    // evidence, not its name.
    const dispatcher = "pages/StudioChatPage.tsx#runAgent";
    expect(report.seeds).toContain(dispatcher);
    expect([...(report.rootEvidence.get(dispatcher) ?? [])].join(" ")).toMatch(/consent dispatch/);
    // No seed exists without recorded provenance.
    for (const key of report.seeds) {
      expect(report.rootEvidence.get(key)?.size ?? 0, `${key} must have a reason`).toBeGreaterThan(0);
    }

    // The consent-parameter evidence also covers an object literal's function
    // value — `{ run: (consentId) => … }` — which declares no binding of its own.
    // The fixture is analysed by the same engine with this surface's text supplied,
    // so the shape is exercised end to end without adding fake approval code to the
    // app. An identifier key, a string key with a `function` value, and an alias of
    // the helper are all supported; a property or method with no grant is not.
    const fixtureFile = "pages/ImageGeneratorPage.tsx";
    const fixture = analyseApprovalGuard({
      [fixtureFile]: [
        'import { approveImageAssetAutonomously } from "../services/approval";',
        'import { approveImageAsset } from "../services/model3dProcessing";',
        "",
        "const approve = approveImageAssetAutonomously;",
        "",
        'function approveNow() { return approveImageAsset("image-5"); }',
        "",
        "export const tasks = {",
        '  run: (consentId: string) => { approveNow(); return approveImageAssetAutonomously("image-1", consentId); },',
        '  "retire": function (consentId: string) { return approveImageAssetAutonomously("image-2", consentId); },',
        '  guarded: (consentId: string) => approve("image-3", consentId),',
        '  preview: (imageId: string) => approveImageAssetAutonomously("image-4", imageId),',
        '  "save": function () { return approveImageAsset("image-6"); },',
        "  cleanup() { return 1; },",
        "};",
      ].join("\n"),
    });
    const fixtureEvidence = (name: string) => [
      ...(fixture.rootEvidence.get(`${fixtureFile}#${name}`) ?? []),
    ];
    expect(fixture.seeds).toContain(`${fixtureFile}#run`);
    expect(fixtureEvidence("run")).toContain("consent parameter");
    expect(fixture.seeds).toContain(`${fixtureFile}#retire`);
    expect(fixture.seeds).toContain(`${fixtureFile}#guarded`);
    // The approvals inside those properties belong to them, so rule 2's closure
    // covers them: this fails if the property is named as a root but not scoped.
    const fixtureSurface = fixture.surfaces.find((surface) => surface.file === fixtureFile);
    expect(fixtureSurface, "the fixture surface is analysed").toBeDefined();
    const scoped = new Map(
      (fixtureSurface?.consentUses ?? [])
        .filter((use) => use.scope !== null)
        .map((use) => [use.scope as string, use]),
    );
    expect(scoped.get(`${fixtureFile}#run`)?.namesConsent).toBe(true);
    expect(scoped.get(`${fixtureFile}#retire`)?.namesConsent).toBe(true);
    // The alias call is still resolved to the helper, from inside a property arrow.
    expect(scoped.get(`${fixtureFile}#guarded`)?.via).toBe("alias approve");
    expect(scoped.get(`${fixtureFile}#guarded`)?.namesConsent).toBe(true);
    // A property arrow is scoped whether or not it carries a grant — only the
    // grant makes it autonomous, which is why `preview` is not a seed.
    expect(scoped.get(`${fixtureFile}#preview`)?.namesConsent).toBe(false);
    // Reachability is checked through a real call edge, not by looking a seed up in
    // its own closure: `approveNow` holds a plain approval and is called only from
    // `run`, so this fails if the consent evidence, the property's caller edge or
    // the scope ownership is lost.
    const reachedPlain = fixture.plainUses
      .filter(
        (use) => use.file === fixtureFile && use.scope !== null && fixture.autonomousReachable.has(use.scope),
      )
      .map((use) => use.scope);
    expect(reachedPlain).toEqual([`${fixtureFile}#approveNow`]);
    // A string-keyed function with no consent keeps the scope that really contains
    // it: the plain approval in `save` stays at module scope instead of being
    // re-owned by `#save`, and `save` is not a root. Ownership is asserted by scope
    // identity and helper, never by the order lines happen to appear in, so a
    // harmless reordering of the fixture cannot change the result.
    const plainOwners = new Set(
      fixture.plainUses.filter((use) => use.file === fixtureFile).map((use) => use.scope ?? "<module>"),
    );
    expect(plainOwners).toEqual(new Set(["<module>", `${fixtureFile}#approveNow`]));
    expect(
      fixture.plainUses
        .filter((use) => use.file === fixtureFile && use.scope === `${fixtureFile}#approveNow`)
        .map((use) => use.helper),
    ).toEqual(["approveImageAsset"]);
    expect(fixture.rootEvidence.has(`${fixtureFile}#save`)).toBe(false);
    // Negative controls. A property arrow that approves without naming a consent is
    // autonomous for the other reason — it makes a consent-scoped approval — and
    // never because of its parameters; a method that approves nothing is not a root
    // merely because it sits in an object literal.
    expect(fixtureEvidence("preview")).toContain("consent-scoped approval");
    expect(fixtureEvidence("preview")).not.toContain("consent parameter");
    expect(fixture.seeds).not.toContain(`${fixtureFile}#cleanup`);
    expect(fixture.rootEvidence.has(`${fixtureFile}#cleanup`)).toBe(false);
  });

  it("no file outside the covered surfaces references a plain approval helper", () => {
    // A new approval surface must be traced and added to APPROVAL_SURFACES.
    expect(report.outsideReferences).toEqual([]);
  });

  it("rejects a fixture source key that names no approval surface", () => {
    // A typo in a fixture key must fail loudly instead of quietly analysing the
    // real file and passing against production code.
    expect(() => analyseApprovalGuard({ "pages/NoSuchSurface.tsx": "" })).toThrow(
      /unknown: pages\/NoSuchSurface\.tsx/,
    );
  });

  it("rejects a fixture source value that is not usable source text", () => {
    // An override has to be real source text: a blank body would analyse an empty
    // surface silently, and a non-string cannot be parsed. Both name the key.
    const blank = { "pages/ImageGeneratorPage.tsx": "  \n" };
    expect(() => analyseApprovalGuard(blank)).toThrow(/invalid: pages\/ImageGeneratorPage\.tsx/);
    const notText = { "pages/ImageGeneratorPage.tsx": 42 as unknown as string };
    expect(() => analyseApprovalGuard(notText)).toThrow(/invalid: pages\/ImageGeneratorPage\.tsx/);
  });
});
