// The one place an E2E fixture project path is decided.
//
// Every entry point (suite.mjs, resume.mjs, resume_finish.mjs) used to fall back
// to a hard-coded `C:\Users\<developer>\…` path. On any other machine that path
// does not exist, the copy failed, and the failure was reported as "skipped —
// nothing was verified" with exit 0: a green run that verified nothing.
//
// A fixture is therefore never guessed and never invented. The operator names it
// with E2E_PROJECT_ROOT, and a missing or unusable fixture is a configuration
// error that stops the run with exit 2 before the app is launched and before any
// stage can report a skip.

import fs from "node:fs";
import path from "node:path";

/** A fixture configuration error — always fatal, never a skipped stage. */
export class E2EFixtureError extends Error {
  constructor(message) {
    super(message);
    this.name = "E2EFixtureError";
  }
}

/** The manifest the app writes into a project root. Its presence is what makes a
 *  directory "a Nexora project" rather than an arbitrary folder. */
export const PROJECT_MANIFEST = "nexora.project.json";

/**
 * Resolve the fixture project from the environment.
 *
 * Throws `E2EFixtureError` when E2E_PROJECT_ROOT is unset, blank, missing, not a
 * directory, or not a Nexora project. Callers print the message and exit 2.
 */
export function resolveFixtureRoot(env = process.env) {
  const raw = env.E2E_PROJECT_ROOT;
  if (typeof raw !== "string" || raw.trim() === "") {
    throw new E2EFixtureError(
      "E2E_PROJECT_ROOT is not set.\n" +
        "The suite never invents a fixture project: point it at a real one, for example\n" +
        "  E2E_PROJECT_ROOT=\"C:\\path\\to\\your project\" npm run test:e2e -- --fast",
    );
  }
  const root = path.resolve(raw.trim());
  let stat = null;
  try {
    stat = fs.statSync(root);
  } catch {
    throw new E2EFixtureError(`E2E_PROJECT_ROOT does not exist: ${root}`);
  }
  if (!stat.isDirectory()) {
    throw new E2EFixtureError(`E2E_PROJECT_ROOT is not a directory: ${root}`);
  }
  const manifest = path.join(root, PROJECT_MANIFEST);
  if (!fs.existsSync(manifest)) {
    throw new E2EFixtureError(
      `E2E_PROJECT_ROOT is not a Nexora project: ${manifest} is missing.\n` +
        "Create the project in the app first, or point E2E_PROJECT_ROOT at an existing one.",
    );
  }
  return root;
}

/** True when the path is a usable fixture; used by the tests and by callers that
 *  want to validate without throwing. */
export function isValidFixture(root) {
  try {
    const stat = fs.statSync(root);
    return stat.isDirectory() && fs.existsSync(path.join(root, PROJECT_MANIFEST));
  } catch {
    return false;
  }
}
