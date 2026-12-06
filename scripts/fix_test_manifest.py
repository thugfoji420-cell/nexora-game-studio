"""Embed the SxS manifest into every cargo **test harness** exe and
(optionally) run the tests.

Why: tauri_build embeds the app manifest only into the application binaries
(`cargo:rustc-link-arg-bins`). Unit-test and integration-test harness
executables are linked without any manifest, so the Windows loader resolves
comctl32 as the System32 v5 copy, which lacks `TaskDialogIndirect`
(imported statically by tao). The process is killed by the loader with
STATUS_ENTRYPOINT_NOT_FOUND (0xc0000139) before main runs. Embedding a
manifest that activates Common-Controls v6 fixes the launch.

Mechanism: `mt.exe` (Windows SDK Manifest Tool) injects
`scripts/test-harness.manifest` as resource `#1` of each test harness exe.
Targets are discovered from `cargo test --no-run --message-format=json`
("executable" of every message whose target kind is "test"), so the script
never has to guess file names.

Disk-space preflight: before compiling, the script refuses to start when the
build drive is too full for a test build (override the floor with
NEXORA_TEST_MIN_FREE_MB=<MB>), and a compile that dies of disk exhaustion is
reported as disk exhaustion instead of a wall of rustc errors.

Argument separation uses cargo's two-separator shape:

    wrapper flags | `--` | Cargo arguments | optional `--` | harness arguments

The first `--` ends the wrapper's own flags (so `--run` before it is the
wrapper's flag). The optional second `--` ends the Cargo arguments, and
everything after it reaches the test harness unchanged and in its original
order; further `--` tokens stay in the harness section. A later `--run` is
therefore a harness argument and is never consumed (repeating the wrapper flag
before the first separator is the same as passing it once). With no separator
the arguments are Cargo arguments, and a separator with nothing after it leaves
the harness empty - the pre-existing behaviour.

Usage:
    python scripts/fix_test_manifest.py                # compile + embed only
    python scripts/fix_test_manifest.py --run -- --lib # compile + embed + run
                                                       #   `cargo test --lib`
    python scripts/fix_test_manifest.py -- --test code_agent -- --run whatever
        # Cargo args `--test code_agent`; the harness receives `--run whatever`
"""
from __future__ import annotations

import glob
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SRC_TAURI = REPO / "src-tauri"
MANIFEST = REPO / "scripts" / "test-harness.manifest"

# ---- disk-space preflight ----------------------------------------------------------
# A from-scratch debug build of this workspace leaves an ~11 GB target tree and
# even an incremental rebuild writes hundreds of MB. When the drive fills up
# mid-compile, cargo/rustc fail with errors that read like code problems
# ("failed to write ... No space left on device"), so check free space before
# starting and say what is actually wrong. NEXORA_TEST_MIN_FREE_MB=<MB>
# overrides the floor; the warning appears below twice the floor.
MIN_FREE_MB = 2048

# Output signatures of disk exhaustion across rustc/cargo/link.exe on
# Windows (os error 112 / 0x80070070 / 0x80070027) and Unix (os error 28).
DISK_FULL_SIGNATURES = (
    "no space left on device",
    "not enough space on the disk",
    "os error 28",
    "os error 112",
    "0x80070070",
    "0x80070027",
)


def build_dir() -> Path:
    """Directory cargo writes build artifacts to (honors CARGO_TARGET_DIR)."""
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        p = Path(env)
        return p if p.is_absolute() else SRC_TAURI / p
    return SRC_TAURI / "target"


def disk_free_bytes(path: Path) -> int:
    probe = path
    while not probe.exists():
        probe = probe.parent
    return shutil.disk_usage(probe).free


def looks_like_disk_full(output: str) -> bool:
    lowered = output.lower()
    return any(sig in lowered for sig in DISK_FULL_SIGNATURES)


def preflight_disk_space() -> None:
    """Refuse to start when the build drive is too full for a test build."""
    raw = os.environ.get("NEXORA_TEST_MIN_FREE_MB")
    if raw:
        try:
            min_mb = int(raw)
        except ValueError:
            sys.exit(
                f"NEXORA_TEST_MIN_FREE_MB must be an integer number of MB, got {raw!r}"
            )
    else:
        min_mb = MIN_FREE_MB
    target = build_dir()
    free_mb = disk_free_bytes(target) // (1024 * 1024)
    drive = target.drive or target.anchor
    if free_mb < min_mb:
        sys.exit(
            f"disk-space preflight: refusing to build - only {free_mb / 1024:.1f} GB "
            f"free on {drive}, below the {min_mb / 1024:.1f} GB floor.\n"
            f"A test build writes several GB into {target}; if the drive fills "
            f"mid-compile the failure looks like rustc errors (\"No space left on "
            f"device\") instead of a full disk.\n"
            f"Free up disk space and re-run, or set NEXORA_TEST_MIN_FREE_MB=<MB> "
            f"to lower the floor."
        )
    if free_mb < min_mb * 2:
        print(
            f"disk-space warning: only {free_mb / 1024:.1f} GB free on {drive} "
            f"({target}); a from-scratch build can need ~11 GB. If the compile "
            f"dies with \"No space left on device\", free the drive first."
        )


def find_mt_exe() -> Path:
    kits = Path(r"C:\Program Files (x86)\Windows Kits\10\bin")
    candidates = sorted(glob.glob(str(kits / "*" / "x64" / "mt.exe")), reverse=True)
    if not candidates:
        sys.exit("mt.exe not found under Windows Kits — install Windows SDK.")
    return Path(candidates[0])


def split_args(argv: list[str]) -> tuple[bool, list[str], list[str]]:
    """(run, cargo_args, harness_args) for this script's own argv.

    wrapper flags | `--` | Cargo arguments | optional `--` | harness arguments

    The first `--` ends the wrapper's own flags, the second ends the Cargo
    arguments. Only those two boundaries exist, so any further `--` is kept in
    `harness_args` in order and no argument is discarded or reinterpreted.
    `--run` is the wrapper flag and is stripped only from the wrapper section; a
    `--run` after the second separator is a harness argument.
    """
    args = argv[1:]
    if "--" in args:
        cut = args.index("--")
        wrapper, rest = args[:cut], args[cut + 1:]
    else:
        wrapper, rest = args, []
    if "--" in rest:
        cut = rest.index("--")
        cargo_args, harness_args = rest[:cut], rest[cut + 1:]
    else:
        cargo_args, harness_args = rest, []
    run = "--run" in wrapper
    return run, [a for a in wrapper if a != "--run"] + cargo_args, harness_args


def cargo_compile_command(extra_args: list[str],
                          harness_args: list[str]) -> list[str]:
    """The `cargo test --no-run` vector: Cargo args, `--`, harness args."""
    return (["cargo", "test", "--no-run", "--message-format=json"]
            + extra_args + ["--"] + harness_args)


def cargo_run_command(extra_args: list[str],
                      harness_args: list[str]) -> list[str]:
    """The `cargo test` vector: Cargo args, `--`, harness args."""
    return ["cargo", "test"] + extra_args + ["--"] + harness_args


def compile_test_targets(extra_args: list[str], harness_args: list[str],
                         timeout: int = 1800) -> list[Path]:
    """Run `cargo test --no-run --message-format=json` and return every
    executable path belonging to a test target (unit + integration).

    When everything is already built (fresh), cargo emits no
    compiler-artifact messages, so we fall back to locating the harness exes
    on disk from `cargo metadata` target names."""
    cmd = cargo_compile_command(extra_args, harness_args)
    try:
        proc = subprocess.run(cmd, cwd=SRC_TAURI, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", timeout=timeout)
    except subprocess.TimeoutExpired:
        sys.exit(f"cargo compile did not finish within {timeout} s; refusing to "
                 f"continue with an unpatched or partial test build")
    except OSError as exc:
        sys.exit(f"could not run cargo to compile the test targets: {exc}")
    if proc.returncode != 0:
        sys.stdout.write("\n".join(proc.stdout.splitlines()[-40:]) + "\n")
        sys.stderr.write(proc.stderr)
        if looks_like_disk_full(proc.stdout + proc.stderr):
            free_mb = disk_free_bytes(build_dir()) // (1024 * 1024)
            sys.stderr.write(
                f"\ndisk-space: this compile failed because the drive filled up - "
                f"only {free_mb / 1024:.1f} GB free now. The errors above are the "
                f"disk running out mid-build, not a code problem. Free disk space "
                f"and re-run.\n"
            )
        sys.exit(f"cargo compile failed with exit {proc.returncode}")
    executables: list[Path] = []
    for line in proc.stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact":
            continue
        target = msg.get("target", {})
        profile = msg.get("profile", {})
        kinds = target.get("kind", [])
        # The lib unittests harness has kind ["staticlib","cdylib","rlib"]
        # (never literally "lib") with profile.test=true — substring-match
        # like discover_from_metadata does, or a mixed fresh/rebuilt build
        # skips patching it and the loader dies with 0xc0000139.
        is_test = "test" in kinds or (
            any("lib" in k for k in kinds) and profile.get("test", False)
        )
        if not is_test:
            continue
        exe = msg.get("executable")
        if exe:
            executables.append(Path(exe))
    if executables:
        return executables
    print("  (fresh build — no artifact messages; discovering exes from cargo metadata)")
    return discover_from_metadata(extra_args)


def discover_from_metadata(extra_args: list[str]) -> list[Path]:
    """Locate test-harness exes under target/debug|release/deps for our
    package: unit-test harness = `<lib_crate_name>-<hash>.exe`, integration
    tests = `<target_name>-<hash>.exe`. Extra args like --lib scope patterns
    so we never touch unrelated build artifacts."""
    try:
        meta = subprocess.run(
            ["cargo", "metadata", "--format-version", "1"],
            cwd=SRC_TAURI, capture_output=True, text=True, encoding="utf-8",
            errors="replace", check=True, timeout=300,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        sys.exit(f"cargo metadata could not locate the test targets: {exc}")
    data = json.loads(meta.stdout)
    ours = [p for p in data.get("packages", []) if p["name"] == "nexora-game-studio"]
    patterns: list[str] = []
    for pkg in ours:
        for target in pkg.get("targets", []):
            kinds = target.get("kind", [])
            name = target.get("name", "")
            # "lib" here is substring-level: the lib target's kinds are
            # ["staticlib", "cdylib", "rlib"], none of which equals "lib".
            if any("lib" in k for k in kinds):
                patterns.append("nexora_game_studio_lib-*.exe")
            if "test" in kinds and extra_args != ["--lib"]:
                patterns.append(f"{name}-*.exe")
    depts = SRC_TAURI / "target" / "debug" / "deps"
    found: list[Path] = []
    for pattern in patterns:
        found.extend(sorted(depts.glob(pattern)))
    return [p for p in found if p.is_file()]


def embed_manifest(mt: Path, exe: Path) -> tuple[bool, str]:
    """(ok, message); a failed mt run means the harness is still unpatched."""
    try:
        result = subprocess.run(
            [str(mt), "-nologo", "-manifest", str(MANIFEST),
             f"-outputresource:{exe};1"],
            capture_output=True, text=True,
            timeout=120,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return False, str(exc)
    text = (result.stdout + result.stderr).strip()
    if result.returncode != 0:
        return False, text or "mt.exe exited %d without a diagnostic" % result.returncode
    return True, text


def main(argv: list[str]) -> int:
    preflight_disk_space()
    # wrapper flags | `--` | Cargo args | optional `--` | harness args; see
    # split_args().
    run, extra, harness_args = split_args(argv)
    mt = find_mt_exe()
    print(f"mt.exe: {mt}")

    print("compiling test targets (cargo test --no-run) ...")
    exes = compile_test_targets(extra, harness_args)
    if not exes:
        if run:
            # --run promises tests. With no harness to patch, cargo would either
            # run an unpatched exe (0xc0000139) or nothing at all; both are
            # failures, not a silent success.
            print("no test-harness executables found, so --run has nothing to run "
                  "- refusing to report a pass")
            return 1
        print("no test-harness executables found — nothing to patch.")
        return 0

    patched = 0
    failures: list[str] = []
    for exe in exes:
        ok, msg = embed_manifest(mt, exe)
        if not ok:
            failures.append(f"{exe.name}: {msg}")
            print(f"  {exe.name}: mt FAILED: {msg}")
            continue
        status = "embedded" if not msg else f"mt said: {msg}"
        print(f"  {exe.name}: {status}")
        patched += 1
    print(f"patched {patched} test-harness exe(s).")
    if failures:
        print("manifest embedding failed for:")
        for failure in failures:
            print("  " + failure)
        return 1

    if run:
        print("running tests: cargo test", " ".join(extra + harness_args) or "(default all)")
        cmd = cargo_run_command(extra, harness_args)
        try:
            return subprocess.run(cmd, cwd=SRC_TAURI, timeout=3600).returncode
        except subprocess.TimeoutExpired:
            print("cargo test did not finish within 3600 s")
            return 3
        except OSError as exc:
            print(f"could not run cargo test: {exc}")
            return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
