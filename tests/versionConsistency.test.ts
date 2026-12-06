import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

// The application/release version is declared in four places that must agree:
// package.json, the root entry of package-lock.json, src-tauri/tauri.conf.json,
// and the frontend badge, which reads package.json instead of carrying its own
// copy. `src-tauri/Cargo.toml` is deliberately NOT checked: that is the Rust
// crate's own semver, which may be versioned independently of the app release.

const root = process.cwd();
const read = (path: string) => readFileSync(resolve(root, path), "utf8");

type PackageJson = { version?: string };
type PackageLock = { version?: string; packages?: Record<string, { version?: string }> };
type TauriConf = { version?: string };

const pkg = JSON.parse(read("package.json")) as PackageJson;
const lock = JSON.parse(read("package-lock.json")) as PackageLock;
const tauri = JSON.parse(read("src-tauri/tauri.conf.json")) as TauriConf;

describe("application version consistency", () => {
  it("declares a version in package.json", () => {
    expect(pkg.version, "package.json has no version").toMatch(/^\d+\.\d+\.\d+/);
  });

  it("keeps package-lock.json's root entry on the package version", () => {
    // lockfileVersion 3 mirrors the root package in two places; both are used by
    // npm/CI tooling, so a mismatch means the lockfile was hand-edited.
    expect(
      lock.version,
      `package.json version ${pkg.version} differs from package-lock.json "version" ${lock.version}; run npm install to refresh the lockfile`,
    ).toBe(pkg.version);
    const rootPackage = lock.packages?.[""]?.version;
    if (rootPackage !== undefined) {
      expect(
        rootPackage,
        `package.json version ${pkg.version} differs from package-lock.json packages[""].version ${rootPackage}`,
      ).toBe(pkg.version);
    }
  });

  it("keeps the Tauri release config on the package version", () => {
    expect(
      tauri.version,
      `package.json version ${pkg.version} differs from src-tauri/tauri.conf.json version ${tauri.version}; the desktop bundle would ship a different version than the UI badge`,
    ).toBe(pkg.version);
  });

  it("derives the UI badge from package.json instead of a literal", () => {
    const app = read("src/App.tsx");
    expect(
      app,
      'src/App.tsx must import { version as APP_VERSION } from "../package.json" so the preview badge cannot drift from the package version',
    ).toMatch(/import\s*\{\s*version\s+as\s+APP_VERSION\s*\}\s*from\s*"\.\.\/package\.json"/);
    expect(
      app,
      "src/App.tsx must set the info version from APP_VERSION",
    ).toMatch(/version:\s*APP_VERSION\b/);
    // A literal here is exactly the drift this guard exists to catch. The check
    // is limited to the `version:` field of the state object, not the file.
    expect(
      app,
      'src/App.tsx assigns a hardcoded semver to version:; it must read APP_VERSION instead',
    ).not.toMatch(/version:\s*"\d+\.\d+\.\d+"/);
  });
});
