#!/usr/bin/env python3
"""Committed inventory of the Rust library tests, and the check that keeps it true.

`--min-passed 2181` proves the suite ran *enough* tests; it cannot prove it ran
*the same* tests. A deleted test leaves the suite above the floor whenever the
remaining count still clears it, and a renamed test silently replaces one identity
with another. This inventory is the second, independent protection: the exact
set of test names the manifest-patched `cargo test --lib` discovers, committed to
the repository, compared on every CI run.

The listing is the harness's own, not a source scan:

    python scripts/fix_test_manifest.py --run -- --lib -- --list
    python scripts/fix_test_manifest.py --run -- --lib -- --list --ignored

The `mt.exe` manifest patch is part of the command because an unpatched Windows
test harness dies with 0xc0000139 before it can list anything. The build
configuration is the one the floor gate uses: `cargo test --lib`, default
features, debug profile, on the provisioned sidecars.

    python scripts/rust_test_inventory.py --check          # compare, never writes
    python scripts/rust_test_inventory.py --generate       # show the drift only
    python scripts/rust_test_inventory.py --generate --write   # accept it, deliberately

`--check` is what CI runs. It exits 1 when a test is missing, unexpected, renamed,
duplicated or newly ignored, when the listing is malformed or truncated, or when
the manifest cannot be read or has a different schema. It never writes the
manifest: accepting a changed inventory is an explicit `--generate --write` in a
reviewed change. `--from-file` / `--ignored-from-file` let the checker work on a
captured listing, which is how the mutation tests drive it without cargo.

A bad command line or an unusable captured listing is reported as a diagnostic
with a non-zero exit, never as a Python traceback: this is a gate, and a gate
that crashes does not say what is wrong.
"""

from __future__ import annotations

import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
SRC_TAURI = ROOT / "src-tauri"
MANIFEST = ROOT / "scripts" / "rust-test-inventory.json"
SCHEMA = 1
TIMEOUT = 1800

ENTRY = re.compile(r"^(?P<name>\S+): (?P<kind>test|bench)$")
SUMMARY = re.compile(r"^(?P<tests>\d+) tests?, (?P<benchmarks>\d+) benchmarks?$")

BASE_COMMAND = [
    "python",
    "scripts/fix_test_manifest.py",
    "--run",
    "--",
    "--lib",
    "--",
    "--list",
]

# What the listing describes. Recorded in the manifest so a different selection,
# feature set or harness is a visible change rather than a silent one.
BUILD = {
    "package": "nexora-game-studio",
    "crate": "nexora_game_studio_lib",
    "target": "lib",
    "selection": "--lib",
    "features": [],
    "profile": "test (debug)",
    "harness": "libtest",
    "platform": "windows-latest",
    "manifest_patch": "mt.exe embeds scripts/test-harness.manifest (scripts/fix_test_manifest.py)",
    "sidecar": "src-tauri/binaries/llama-server-x86_64-pc-windows-msvc.exe, provisioned from the pinned llama.cpp prebuilt",
}


class InvalidListing(Exception):
    """The listing cannot be trusted: malformed, truncated or contradictory."""


class Usage(Exception):
    """The command line cannot be acted on; nothing was read and nothing ran."""


def read_listing_file(path: str, label: str) -> str:
    """Read one captured listing, or fail closed with a diagnostic.

    Every way this can go wrong is a property of the path the user gave, not a
    bug in the checker, so none of it may surface as a traceback: a missing file,
    a directory, a permission problem or a path the OS cannot open at all must all
    say which path was unusable and why, and exit non-zero.
    """
    target = pathlib.Path(path)
    if target.is_dir():
        raise InvalidListing("the %s is a directory, not a file: %s" % (label, path))
    try:
        return target.read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        raise InvalidListing("the %s does not exist: %s" % (label, path))
    except OSError as error:
        raise InvalidListing("the %s could not be read (%s): %s" % (label, error, path))
    except ValueError as error:
        # e.g. an embedded NUL byte: pathlib refuses the path before opening it.
        raise InvalidListing("the %s could not be opened (%s): %r" % (label, error, path))


def parse_listing(text: str, allow_empty: bool = False) -> dict:
    """Entries, total and benchmark count from one harness listing.

    Every rejection here is fail-closed: a listing that does not agree with
    itself must never be compared as if it were complete. `allow_empty` exists
    for the ignored listing, where "0 tests, 0 benchmarks" is a legitimate answer
    when nothing is ignored - unlike the main listing, where it means nothing ran.
    """
    lines = text.splitlines()
    summary_index = None
    summary = None
    for index in range(len(lines) - 1, -1, -1):
        match = SUMMARY.match(lines[index].strip())
        if match:
            summary_index = index
            summary = match
            break
    if summary is None:
        raise InvalidListing(
            "the harness summary line ('N tests, M benchmarks') is missing, so the "
            "listing is incomplete or the harness never ran"
        )

    entries: dict[str, str] = {}
    malformed: list[str] = []
    for line in lines[:summary_index]:
        stripped = line.strip()
        if not stripped:
            continue
        match = ENTRY.match(stripped)
        if match:
            name, kind = match.group("name"), match.group("kind")
            if name in entries:
                raise InvalidListing("duplicate entry in the listing: %s" % name)
            entries[name] = kind
        elif stripped.endswith(": test") or stripped.endswith(": bench"):
            malformed.append(stripped)
    if malformed:
        raise InvalidListing("malformed listing entries: %s" % "; ".join(malformed[:5]))

    declared = int(summary.group("tests"))
    benchmarks = int(summary.group("benchmarks"))
    listed = len(entries)
    if listed != declared:
        raise InvalidListing(
            "the listing declares %d test(s) but lists %d, so it was truncated"
            % (declared, listed)
        )
    if declared == 0 and not allow_empty:
        raise InvalidListing("the listing is empty: a zero-test run is not a pass")
    return {
        "tests": sorted(name for name, kind in entries.items() if kind == "test"),
        "benchmarks": sorted(name for name, kind in entries.items() if kind == "bench"),
        "total": declared,
        "benchmark_total": benchmarks,
    }


def parse_ignored(text: str) -> list[str]:
    """The ignored tests, from `--list --ignored`.

    An empty result is valid here: it means no test is ignored, which is the
    normal case for a suite with nothing `#[ignore]`d.
    """
    return parse_listing(text, allow_empty=True)["tests"]


def run_listing(arguments: list[str]) -> str:
    """Run one harness listing through the manifest wrapper and return its output."""
    command = [sys.executable, str(ROOT / "scripts" / "fix_test_manifest.py"),
               "--run", "--", "--lib", "--"] + arguments
    try:
        result = subprocess.run(command, cwd=SRC_TAURI, capture_output=True, text=True,
                                encoding="utf-8", errors="replace", timeout=TIMEOUT)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise InvalidListing("the listing command could not run (%s)" % error)
    output = result.stdout + result.stderr
    if result.returncode != 0:
        tail = "\n".join(output.strip().splitlines()[-8:])
        raise InvalidListing(
            "the listing command exited %d, so no listing was produced:\n%s"
            % (result.returncode, tail)
        )
    return output


def harvest(options: dict) -> dict:
    """The current inventory, from captured files or from the real harness."""
    if options.get("from_file"):
        parsed = parse_listing(read_listing_file(options["from_file"], "--from-file listing"))
    else:
        parsed = parse_listing(run_listing(["--list"]))
    if options.get("ignored_from_file"):
        ignored = parse_ignored(
            read_listing_file(options["ignored_from_file"], "--ignored-from-file listing"))
    elif options.get("from_file"):
        ignored = []
    else:
        ignored = parse_ignored(run_listing(["--list", "--ignored"]))

    if ignored:
        unknown = sorted(set(ignored) - set(parsed["tests"]))
        if unknown:
            raise InvalidListing(
                "the ignored listing names tests the full listing does not: %s"
                % "; ".join(unknown[:5])
            )
    return {
        "tests": parsed["tests"],
        "ignored": sorted(ignored),
        "benchmarks": parsed["benchmarks"],
        "total": parsed["total"],
        "benchmark_total": parsed["benchmark_total"],
    }


def load_manifest(path: pathlib.Path) -> dict:
    if not path.is_file():
        raise InvalidListing("the committed inventory is missing: %s" % path)
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise InvalidListing("the committed inventory could not be read (%s)" % error)
    if not isinstance(data, dict):
        raise InvalidListing("the committed inventory is not a JSON object")
    if data.get("schema") != SCHEMA:
        raise InvalidListing(
            "inventory schema %r does not match this checker's schema %d; regenerate "
            "it deliberately" % (data.get("schema"), SCHEMA)
        )
    tests = data.get("tests")
    if not isinstance(tests, list) or not all(isinstance(name, str) for name in tests):
        raise InvalidListing("the committed inventory has no readable test list")
    if len(set(tests)) != len(tests):
        raise InvalidListing("the committed inventory lists a test twice")
    if data.get("total") != len(tests):
        raise InvalidListing(
            "the committed inventory says total=%r but lists %d test(s)"
            % (data.get("total"), len(tests))
        )
    benchmarks = data.get("benchmark_tests", [])
    if not isinstance(benchmarks, list) or len(benchmarks) != data.get("benchmarks"):
        raise InvalidListing(
            "the committed inventory's benchmark count does not match its benchmark list"
        )
    ignored = data.get("ignored_tests", [])
    if not isinstance(ignored, list):
        raise InvalidListing("the committed inventory's ignored list is not a list")
    stray = sorted(set(ignored) - set(tests))
    if stray:
        raise InvalidListing(
            "the committed inventory marks tests ignored that it does not list: %s"
            % "; ".join(stray[:5])
        )
    return data


def module_of(name: str) -> str:
    return name.rsplit("::", 1)[0] if "::" in name else ""


def compare(manifest: dict, current: dict) -> list[str]:
    """Every way the current inventory disagrees with the committed one."""
    problems: list[str] = []
    expected = set(manifest["tests"])
    actual = set(current["tests"])
    missing = sorted(expected - actual)
    unexpected = sorted(actual - expected)
    expected_ignored = set(manifest.get("ignored_tests", []))
    actual_ignored = set(current.get("ignored", []))

    if missing:
        problems.append("%d expected test(s) are gone from the listing:" % len(missing))
        problems.extend("  missing: %s" % name for name in missing)
    if unexpected:
        problems.append("%d unexpected test(s) appeared in the listing:" % len(unexpected))
        problems.extend("  unexpected: %s" % name for name in unexpected)

    # A rename shows up as one missing and one unexpected name in the same module,
    # which is worth saying out loud instead of leaving the pair to be spotted.
    for gone in missing:
        for added in unexpected:
            if module_of(gone) and module_of(gone) == module_of(added):
                problems.append("  renamed: %s -> %s" % (gone, added))
                break

    dropped_ignores = sorted(expected_ignored - actual_ignored)
    added_ignores = sorted(actual_ignored - expected_ignored)
    if dropped_ignores:
        problems.append("no longer ignored (a pass is now required): %s"
                        % "; ".join(dropped_ignores))
    if added_ignores:
        problems.append("newly ignored (no longer counted as passing): %s"
                        % "; ".join(added_ignores))

    if manifest.get("benchmarks") != current["benchmark_total"]:
        problems.append("benchmark count changed: %r -> %r"
                        % (manifest.get("benchmarks"), current["benchmark_total"]))
    return problems


def build_manifest(current: dict) -> dict:
    return {
        "schema": SCHEMA,
        "generated_by": "python scripts/rust_test_inventory.py --generate --write",
        "commands": {
            "listing": BASE_COMMAND,
            "ignored": BASE_COMMAND + ["--ignored"],
        },
        "build": BUILD,
        "total": current["total"],
        "benchmarks": current["benchmark_total"],
        "ignored": len(current["ignored"]),
        "ignored_tests": current["ignored"],
        "tests": current["tests"],
        "benchmark_tests": current["benchmarks"],
    }


def render(manifest: dict) -> str:
    """Deterministic JSON: sorted keys, fixed indent, one trailing newline."""
    return json.dumps(manifest, indent=2, sort_keys=True, ensure_ascii=True) + "\n"


def option_value(argv: list[str], index: int, flag: str) -> str:
    """The path that follows a flag, or a usage error naming the flag.

    A trailing flag used to be read as `argv[index + 1]` and raised IndexError,
    which is a traceback where a one-line usage error belongs. A following flag
    (`--from-file --check`) is treated the same way as nothing at all, which is
    what argparse does and what the user meant.
    """
    if index + 1 >= len(argv):
        raise Usage("%s needs a file path" % flag)
    value = argv[index + 1]
    if not value or value.startswith("--"):
        raise Usage("%s needs a file path, not %r" % (flag, value))
    return value


def parse_args(argv: list[str]) -> dict:
    options = {"check": False, "generate": False, "write": False}
    index = 0
    while index < len(argv):
        flag = argv[index]
        if flag == "--check":
            options["check"] = True
        elif flag == "--generate":
            options["generate"] = True
        elif flag == "--write":
            options["write"] = True
        elif flag == "--from-file":
            options["from_file"] = option_value(argv, index, flag)
            index += 1
        elif flag == "--ignored-from-file":
            options["ignored_from_file"] = option_value(argv, index, flag)
            index += 1
        elif flag == "--manifest":
            options["manifest"] = option_value(argv, index, flag)
            index += 1
        index += 1
    return options


USAGE = ("usage: rust_test_inventory.py --check | --generate [--write] "
         "[--from-file PATH] [--ignored-from-file PATH] [--manifest PATH]")


def print_usage(error: str) -> None:
    """Usage errors go to stderr with exit 2: stdout stays the check's verdict."""
    print(USAGE, file=sys.stderr)
    if error:
        print("error: %s" % error, file=sys.stderr)


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    try:
        options = parse_args(argv)
    except Usage as error:
        print_usage(str(error))
        return 2
    if not options["check"] and not options["generate"]:
        print_usage("")
        return 2
    manifest_path = pathlib.Path(options["manifest"]) if options.get("manifest") else MANIFEST

    try:
        current = harvest(options)
    except InvalidListing as error:
        print("FAIL  %s" % error)
        return 1

    if options["check"]:
        try:
            manifest = load_manifest(manifest_path)
        except InvalidListing as error:
            print("FAIL  %s" % error)
            return 1
        problems = compare(manifest, current)
        if problems:
            print("FAIL  the Rust test inventory no longer matches the committed manifest")
            for problem in problems:
                print(problem)
            print(
                "\nThe listing is authoritative: %d test(s), %d ignored. The manifest has "
                "%d. If the change is intended, regenerate it deliberately with "
                "`python scripts/rust_test_inventory.py --generate --write` and review "
                "the diff." % (current["total"], len(current["ignored"]),
                               manifest["total"])
            )
            return 1
        print("rust test inventory: %d test(s) match the committed manifest, %d ignored"
              % (current["total"], len(current["ignored"])))
        return 0

    # --generate: a dry run by default, so regenerating by accident cannot look
    # like verification and cannot rewrite the file.
    rebuilt = render(build_manifest(current))
    existing = manifest_path.read_text(encoding="utf-8") if manifest_path.is_file() else ""
    if rebuilt == existing:
        print("rust test inventory: the committed manifest is already current "
              "(%d test(s))" % current["total"])
        return 0
    problems: list[str] = []
    try:
        problems = compare(load_manifest(manifest_path), current)
    except InvalidListing as error:
        # Generation is also the repair path for an unreadable manifest; say so
        # instead of pretending there is nothing to review.
        problems = ["  the existing manifest could not be used (%s)" % error]
    print("the committed manifest differs from the listing:")
    for problem in problems or ["  (the bytes differ; the manifest needs regenerating)"]:
        print(problem)
    if not options["write"]:
        print("\nNothing was written. Re-run with --write to accept this inventory.")
        return 1
    manifest_path.write_text(rebuilt, encoding="utf-8", newline="\n")
    try:
        shown = manifest_path.relative_to(ROOT)
    except ValueError:
        shown = manifest_path  # a fixture or an explicit --manifest outside the repo
    print("wrote %s: %d test(s), %d ignored"
          % (shown, current["total"], len(current["ignored"])))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
