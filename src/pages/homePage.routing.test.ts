import { describe, expect, it } from "vitest";
import fs from "node:fs";
import path from "node:path";

/**
 * The Dashboard is StudioChatPage ("studio-chat"). HomePage.tsx is not routed:
 * App.tsx has no branch for it and no module imports it, so anything added
 * there is invisible. This guard fails if a future change wires the dead page
 * as if it were the Dashboard, which is how the OPERATIONS panel was first
 * built in the wrong place.
 */
describe("dashboard routing", () => {
  it("keeps the unrouted HomePage out of every import graph", () => {
    const root = path.resolve(process.cwd(), "src");
    const offenders: string[] = [];

    const walk = (dir: string) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        if (entry.name === "node_modules" || entry.name.startsWith(".")) continue;
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) {
          walk(full);
          continue;
        }
        if (!/\.(tsx?|jsx?)$/.test(entry.name)) continue;
        if (entry.name === "HomePage.tsx" || entry.name === "homePage.routing.test.ts") {
          continue;
        }
        const source = fs.readFileSync(full, "utf8");
        if (/from\s+["'][^"']*HomePage["']/.test(source)) offenders.push(full);
      }
    };

    walk(root);
    expect(offenders).toEqual([]);
  });

  it("renders the operations panel from the routed dashboard", () => {
    const source = fs.readFileSync(
      path.resolve(process.cwd(), "src/pages/StudioChatPage.tsx"),
      "utf8",
    );
    expect(source).toMatch(/from\s+["']\.\.\/components\/StudioOperationsPanel["']/);
    expect(source).toContain("<StudioOperationsPanel />");
  });
});
