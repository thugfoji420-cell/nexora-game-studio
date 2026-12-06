#!/usr/bin/env python3
"""Run the Rust test suite as a CI gate that cannot be satisfied by skipping it.

    python scripts/ci_rust_verify.py            # the whole library suite
    python scripts/ci_rust_verify.py --filter blender_adapter --min-passed 60
    python scripts/ci_rust_verify.py --through-manifest --min-passed 2181
    python scripts/ci_rust_verify.py --through-manifest \
        --test-target respan_export --test-target workspace_boundary --min-passed 13

Exit status is 0 only when cargo ran, at least `--min-passed` tests passed, and
nothing failed. A missing toolchain, a compile error, a truncated run and a
skipped corpus all produce a non-zero exit with the reason printed, because the
failure modes this guards against are exactly the silent ones:

* `cargo` not installed  -> clear error, exit 2 (never "pass");
* build failure          -> exit 1, not cargo's own exit code; the diagnostic
                            quotes cargo's code (see the exit contract below);
* filtered-out run       -> the `filtered out` count is printed, and `--min-passed`
                            makes an accidentally empty selection fail;
* zero tests matched     -> exit 1 ("0 passed") unless `--allow-zero` documents a
                            narrowly defined exception (the crate has no doc tests);
* any failing test       -> exit 1 with the failing test names and the count;
* non-zero exit with no failing test in the summary -> exit 1, reported as a
                            build or infrastructure failure carrying cargo's own
                            exit code, never as "0 test(s) failed";
* timeout                -> exit 3 with the partial output preserved;
* runner missing         -> exit 2 (never "pass");
* requested log unwritable -> exit 2: a gate without its evidence is not a pass.

The exit status is the verifier's own contract, separate from Cargo's: `0` the
gate passed. `1` the gate failed: failing tests; a failing, non-ok or absent
summary; an empty run or one below `--min-passed`; or a non-zero Cargo exit
whose summary reports no failing test, which is a build or infrastructure
failure and still a gate failure. `2` a prerequisite, usage or launch failure:
no `cargo` on PATH, an invalid argument combination, the harness wrapper
missing, the command unable to start, or an evidence log that could not be
written. `3` the run did not finish (timeout), reported as `2` instead when
that run's log could not be written. Cargo's numeric exit code is diagnostic
evidence only - quoted in the message ("cargo exit N") and recorded in the log
- and is never propagated as the verifier's status: a Cargo exit of 101 or 7
still exits 1.

`--through-manifest` runs the selection through `scripts/fix_test_manifest.py`,
the documented Windows harness-manifest wrapper (README.md:99, docs/application-audit.md:98):
test-harness exes are linked without the app manifest, so the loader resolves
`comctl32` v5 and kills them with STATUS_ENTRYPOINT_NOT_FOUND (0xc0000139)
before `main`. The wrapper embeds `scripts/test-harness.manifest` with `mt.exe`
first. This option never falls back to bare `cargo test`: a missing wrapper is
exit 2, and a wrapper that patches nothing and runs nothing still fails the gate
because no libtest summary is produced.

`--test-target NAME` (repeatable) selects integration targets instead of `--lib`,
so the same summary contract covers them. `--log-file PATH` writes the exact
command, the cwd, the exit status and the full output, for CI artifacts.
"""

import argparse
import pathlib
import re
import shutil
import subprocess
import sys
import time

RESULT = re.compile(
    r"^test result: (?P<status>\w+)\. (?P<passed>\d+) passed; (?P<failed>\d+) failed; "
    r"(?P<ignored>\d+) ignored; (?P<measured>\d+) measured; (?P<filtered>\d+) filtered out",
    re.MULTILINE,
)

ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC_TAURI = ROOT / "src-tauri"
MANIFEST_WRAPPER = ROOT / "scripts" / "fix_test_manifest.py"


def selection(args):
    """The cargo test selection: integration targets when named, else `--lib`."""
    if args.test_target:
        chosen = []
        for name in args.test_target:
            chosen.extend(["--test", name])
    else:
        chosen = ["--lib"]
    if args.filter:
        chosen.append(args.filter)
    return chosen


def build_command(args, cargo):
    """Return (command, cwd, error). `error` is a hard failure, never a fallback."""
    if args.doc:
        if args.test_target or args.filter:
            return None, None, (
                "RUST GATE FAILED: --doc does not take --filter or --test-target; "
                "its selection is the crate's doc tests"
            )
        if args.through_manifest:
            return None, None, (
                "RUST GATE FAILED: --doc spawns no cargo test harness, so "
                "--through-manifest does not apply"
            )
        return list(cargo) + ["test", "--doc"], str(SRC_TAURI), None
    chosen = selection(args)
    if args.through_manifest:
        if not MANIFEST_WRAPPER.is_file():
            return None, None, (
                "RUST GATE FAILED: %s is missing, so the Windows harness manifest "
                "cannot be embedded; refusing to fall back to bare `cargo test`"
                % MANIFEST_WRAPPER
            )
        command = [sys.executable, str(MANIFEST_WRAPPER), "--run", "--"] + chosen
        return command, str(ROOT), None
    return list(cargo) + ["test"] + chosen, str(SRC_TAURI), None


def decode(value):
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", "replace")
    return value


def write_log(path, command, cwd, returncode, text, duration_ms=None,
              summary=""):
    """Write the evidence file; return an error string if it cannot be written.

    A gate that was asked for a log but cannot write it has lost its evidence, so
    the caller fails that gate instead of reporting a pass.
    """
    if not path:
        return None
    try:
        parent = pathlib.Path(path).parent
        if str(parent) not in ("", "."):
            parent.mkdir(parents=True, exist_ok=True)
        with open(path, "w", encoding="utf-8", errors="replace") as handle:
            handle.write("command: %s\n" % command)
            handle.write("cwd: %s\n" % cwd)
            handle.write("exit: %s\n" % returncode)
            if duration_ms is not None:
                handle.write("duration_ms: %s\n" % duration_ms)
            if summary:
                handle.write("summary: %s\n" % summary)
            handle.write("\n")
            handle.write(text)
    except OSError as error:
        return str(error)
    return None


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--filter", default=None,
                        help="cargo test name filter (default: the whole selection)")
    parser.add_argument("--min-passed", type=int, default=1900,
                        help="how many tests must have passed for this gate to count; "
                             "0 needs --allow-zero and is the documented exception for "
                             "a crate with no doc tests")
    parser.add_argument("--allow-zero", action="store_true",
                        help="explicitly accept a zero-test run (only for --doc on a "
                             "crate with no doc tests); without it 0 fails")
    parser.add_argument("--doc", action="store_true",
                        help="run `cargo test --doc` instead of a lib/target selection")
    parser.add_argument("--cargo", default=None,
                        help="cargo executable (default: cargo on PATH); a missing "
                             "cargo never falls back")
    parser.add_argument("--cargo-arg", action="append", default=None,
                        help="argument inserted before `test` (repeatable; for a "
                             "wrapper or an alternate cargo driver)")
    parser.add_argument("--timeout", type=int, default=3600,
                        help="seconds before the gate fails as timed out")
    parser.add_argument("--through-manifest", action="store_true",
                        help="run through scripts/fix_test_manifest.py (Windows harness "
                             "manifest); never falls back to bare `cargo test`")
    parser.add_argument("--test-target", action="append", default=None,
                        metavar="NAME",
                        help="run these integration targets instead of --lib "
                             "(repeatable)")
    parser.add_argument("--log-file", default=None,
                        help="write the command, exit status and full output here")
    args = parser.parse_args(argv)
    if args.min_passed < 0:
        parser.error("--min-passed cannot be negative")
    if args.min_passed == 0 and not args.allow_zero:
        parser.error("--min-passed 0 requires --allow-zero: a zero-test run is not a pass")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")

    raw = args.cargo or shutil.which("cargo")
    if not raw:
        print("RUST GATE FAILED: cargo is not on PATH, so no Rust test ran")
        return 2
    cargo = [raw] + list(args.cargo_arg or [])

    command, cwd, error = build_command(args, cargo)
    if error:
        print(error)
        write_log(args.log_file, "(not run)", "-", 2, error)
        return 2

    print("rust gate: %s (cwd=%s)" % (" ".join(str(part) for part in command), cwd))
    started = time.monotonic()
    try:
        completed = subprocess.run(command, cwd=cwd, capture_output=True, text=True,
                                   encoding="utf-8", errors="replace",
                                   timeout=args.timeout)
    except subprocess.TimeoutExpired as expired:
        duration_ms = int((time.monotonic() - started) * 1000)
        text = decode(expired.stdout) + decode(expired.stderr)
        problem = write_log(args.log_file, " ".join(str(part) for part in command),
                            cwd, "timeout", text, duration_ms,
                            "no summary (timed out)")
        print("RUST GATE FAILED: the suite did not finish within %d s" % args.timeout)
        if text.strip():
            print("\n".join(text.strip().splitlines()[-25:]))
        return 2 if problem else 3
    except OSError as exc:
        print("RUST GATE FAILED: could not run %s (%s)"
              % (command[0], exc))
        write_log(args.log_file, " ".join(str(part) for part in command), cwd,
                  "not started", str(exc), None, "no summary (runner missing)")
        return 2
    duration_ms = int((time.monotonic() - started) * 1000)
    text = (completed.stdout or "") + (completed.stderr or "")
    matches = list(RESULT.finditer(text))
    tail = text.strip().splitlines()[-25:]
    evidence = ("; ".join(m.group(0) for m in matches[:4])
                if matches else "no summary")
    problem = write_log(args.log_file, " ".join(str(part) for part in command), cwd,
                        completed.returncode, text, duration_ms, evidence)
    if problem:
        print("RUST GATE FAILED: the evidence log %s could not be written (%s)"
              % (args.log_file, problem))
        return 2
    if not matches:
        print("RUST GATE FAILED: the gate command failed (cargo exit %d) and produced "
              "no test summary, so no pass or test result can be read from it"
              % completed.returncode)
        print("\n".join(tail))
        return 1

    passed = sum(int(m.group("passed")) for m in matches)
    failed = sum(int(m.group("failed")) for m in matches)
    ignored = sum(int(m.group("ignored")) for m in matches)
    filtered = sum(int(m.group("filtered")) for m in matches)
    print("rust gate: passed=%d failed=%d ignored=%d filtered_out=%d exit=%d "
          "summaries=%d" % (passed, failed, ignored, filtered,
                            completed.returncode, len(matches)))

    # Three distinct failure kinds, reported as three distinct diagnoses. The exit
    # status and the parsed summary are independent evidence: a non-zero exit with
    # a clean summary is a build or infrastructure failure and must not be reported
    # as "0 test(s) failed", and a clean exit cannot hide a failing test that the
    # summary reports. Every branch still returns non-zero.
    failing_summaries = [m for m in matches if m.group("status") != "ok"]
    failing_names = [line for line in text.splitlines()
                     if line.startswith("test ") and line.rstrip().endswith("FAILED")]

    if failed:
        print("RUST GATE FAILED: %d test(s) failed (cargo exit %d)"
              % (failed, completed.returncode))
        for name in failing_names[:20]:
            print("  " + name)
        print("\n".join(tail))
        return 1
    if failing_summaries:
        print("RUST GATE FAILED: %d summary/summaries reported a non-ok result (%s) "
              "although no test was counted as failed (cargo exit %d)"
              % (len(failing_summaries),
                 ", ".join(sorted({m.group("status") for m in failing_summaries})),
                 completed.returncode))
        for name in failing_names[:20]:
            print("  " + name)
        print("\n".join(tail))
        return 1
    if completed.returncode != 0:
        print("RUST GATE FAILED: the gate command failed (cargo exit %d)" % completed.returncode)
        print("  the parsed summary reports no failing test, so this is a build or "
              "infrastructure failure rather than a test failure")
        print("\n".join(tail))
        return 1

    if passed == 0 and not args.allow_zero:
        print("RUST GATE FAILED: 0 tests executed (an empty run is not a pass)")
        return 1
    if passed < args.min_passed:
        print("RUST GATE FAILED: only %d test(s) passed, below the %d floor "
              "(a filtered or truncated run is not a pass)"
              % (passed, args.min_passed))
        return 1
    if passed == 0:
        print("rust gate: explicit zero-test exception accepted (--allow-zero)")
    print("RUST GATE OK: %d tests passed, 0 failed" % passed)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
