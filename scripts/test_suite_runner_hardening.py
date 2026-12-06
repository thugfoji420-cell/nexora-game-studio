"""Adversarial tests for the suite runners: a false green is a failure too.

Every case here is a controlled subprocess fixture (a real Python file executed by
the real runner), not a mock of the process API:

* `scripts/run_blender_suite.py` is driven with a fake Blender whose stdout and
  exit status are chosen per case (pass, failed, green summary with a failing
  exit, crash, zero checks, missing/truncated/malformed/duplicate/contradictory
  summaries, timeout, missing executable, missing or unwritable evidence log).
  The process exit is enforced too: the fake Blender applies Blender 5.2's
  measured `--python-exit-code` rules to real child processes, so a green
  summary followed by `sys.exit(7)`, an uncaught exception, a failed assertion
  or an abrupt `os._exit(91)` all fail. The mandatory headless arguments are
  guarded as well: a `--blender-arg` naming `-b`, `--background`,
  `--factory-startup`, `--python`, `--python-exit-code` or `--` is refused with
  exit 2 before the Blender shim is ever started.
* `scripts/ci_rust_verify.py` is driven with a fake cargo printing libtest
  summaries, covering the same failure modes plus threshold and zero-test rules.

The tests check both the returned exit code and the printed verdict, because the
contract is "the process status and the summary must agree". They need no Rust,
no Blender and no network.

Run: python scripts/test_suite_runner_hardening.py
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import pathlib
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[1]
CHECKS: list[tuple[str, bool, str]] = []

# Approved historical baseline: the verified suite size when the check-count
# floor was introduced. MIN_CHECKS may rise above this value but never fall
# below it. A coordinated edit lowering BOTH constants cannot be detected from
# within this file, so updating the baseline is a governance rule, not a
# mechanical one: raising it needs deliberate review with evidence (the new
# reported check count), lowering it must not happen casually and needs explicit
# review, and any change to either constant has to be visible in the code diff
# and in the implementation report that justifies it.
BASELINE_MIN_CHECKS = 238

# Configured floor for this run. `finish` fails when fewer checks execute than
# this, and also when this value itself drops below BASELINE_MIN_CHECKS.
# Adding checks does not fail on its own (the executed count only grows);
# removing checks fails once the count falls below the floor. When the suite
# grows, raise this constant and record the new count in the same reviewed
# change; never lower it, and never lower the baseline, to make a reduced
# suite pass.
MIN_CHECKS = 249


def check(name: str, ok: bool, detail="") -> None:
    CHECKS.append((name, bool(ok), str(detail)))
    print(("PASS  " if ok else "FAIL  ") + name + (
        "" if ok else "  [%s]" % str(detail)[:300]))


def load(name: str, path: pathlib.Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FAKE_BLENDER = r'''"""A minimal Blender 5.2 stand-in for the suite runner.

Without ``NEXORA_FAKE_MODE`` the given ``--python`` script is run through a
real child process and Blender 5.2's measured exit-status rules are applied
(``logs/01-blender-exit-semantics.txt`` in the F2 fix evidence): a clean script
exits 0, ``sys.exit(N)`` and ``os._exit(N)`` exit N, and an uncaught exception
exits the ``--python-exit-code`` value (0 when the flag is absent). With
``NEXORA_FAKE_MODE`` the mode's canned output and exit code are used, for the
cases that exercise summary parsing rather than process status.
"""
import os
import pathlib
import subprocess
import sys
import tempfile
import time

marker = os.environ.get("NEXORA_BLENDER_STARTED")
if marker:
    with open(marker, "a", encoding="utf-8") as handle:
        handle.write("started\n")

WRAPPER = """import runpy
import sys
import traceback

status = sys.argv[2]
try:
    runpy.run_path(sys.argv[1], run_name="__main__")
except SystemExit as exit_error:
    code = 0 if exit_error.code is None else exit_error.code
    open(status, "w", encoding="utf-8").write("exit %d" % code)
    sys.exit(code)
except BaseException:
    traceback.print_exc()
    open(status, "w", encoding="utf-8").write("exception")
    sys.exit(1)
else:
    open(status, "w", encoding="utf-8").write("clean")
"""


def parse(argv):
    exit_code = 0
    script = None
    index = 0
    while index < len(argv):
        if argv[index] == "--python-exit-code" and index + 1 < len(argv):
            exit_code = int(argv[index + 1])
            index += 2
        elif argv[index] == "--python" and index + 1 < len(argv):
            script = argv[index + 1]
            index += 2
        else:
            index += 1
    return exit_code, script


def run_script(exit_code, script):
    with tempfile.TemporaryDirectory(prefix="fake-blender-") as workdir:
        wrapper = os.path.join(workdir, "wrapper.py")
        status = os.path.join(workdir, "status.txt")
        with open(wrapper, "w", encoding="utf-8") as stream:
            stream.write(WRAPPER)
        environment = dict(os.environ)
        environment.pop("NEXORA_FAKE_MODE", None)
        proc = subprocess.run([sys.executable, wrapper, script, status],
                              capture_output=True, text=True,
                              encoding="utf-8", errors="replace",
                              env=environment)
        sys.stdout.write(proc.stdout)
        sys.stderr.write(proc.stderr)
        sys.stdout.flush()
        try:
            kind = pathlib.Path(status).read_text(encoding="utf-8").strip()
        except OSError:
            kind = ""
    if kind.startswith("exit "):
        return int(kind.split(" ")[1])
    if kind == "exception":
        return exit_code
    if not kind:
        # The script killed its own process (os._exit), so real Blender dies
        # with the same status and no status file is written.
        return proc.returncode
    return 0


mode = os.environ.get("NEXORA_FAKE_MODE", "")
if not mode:
    exit_code, script = parse(sys.argv[1:])
    if script is None:
        print("fake Blender: no --python script", file=sys.stderr)
        sys.exit(2)
    sys.exit(run_script(exit_code, script))
if mode == "sleep":
    # Short: the shim adds a process layer, so a killed timeout would otherwise
    # leave a sleeping child behind for as long as this value.
    time.sleep(4)
if mode == "pass":
    print("fixture suite: 3 checks, 0 failed")
elif mode == "failed":
    print("fixture suite: 3 checks, 2 failed")
elif mode == "failed_summary_exit_zero":
    print("fixture suite: 3 checks, 2 failed")
elif mode == "green_summary_nonzero":
    print("fixture suite: 3 checks, 0 failed")
    sys.exit(7)
elif mode == "crash":
    print("Traceback (most recent call last):")
    print("RuntimeError: the fixture crashed")
    sys.exit(1)
elif mode == "abrupt":
    print("fixture suite: 3 checks, 0 failed")
    sys.stdout.flush()
    os._exit(91)
elif mode == "no_summary":
    print("fixture suite: started, no summary printed")
elif mode == "zero":
    print("fixture suite: 0 checks, 0 failed")
elif mode == "two":
    print("fixture suite: 3 checks, 0 failed")
    print("fixture suite: 3 checks, 0 failed")
elif mode == "contradictory":
    print("fixture suite: 3 checks, 2 failed")
    print("fixture suite: 3 checks, 0 failed")
elif mode == "truncated":
    print("fixture suite: 3 checks, 0 fai")
elif mode == "malformed":
    print("fixture suite: three checks, 0 failed")
sys.exit(1 if mode == "failed" else 0)
'''

FAKE_CARGO = r'''import os
import sys
import time

mode = os.environ.get("NEXORA_CARGO_MODE", "pass")


def summary(passed, failed, status="ok", ignored=0, filtered=0):
    print("test result: %s. %d passed; %d failed; %d ignored; %d measured; "
          "%d filtered out" % (status, passed, failed, ignored, 0, filtered))


if mode == "sleep":
    time.sleep(30)
if mode == "pass":
    summary(25, 0)
elif mode == "below_floor":
    summary(2, 0)
elif mode == "zero":
    summary(0, 0)
elif mode == "failed":
    print("test gate_case ... FAILED")
    summary(24, 1, "FAILED")
    sys.exit(101)
elif mode == "green_summary_nonzero":
    summary(25, 0)
    sys.exit(101)
elif mode == "crash":
    print("thread 'main' panicked at src/lib.rs:1:1")
    sys.exit(101)
elif mode == "abrupt":
    summary(25, 0)
    sys.stdout.flush()
    os._exit(91)
elif mode == "no_summary":
    print("running 0 tests")
elif mode == "truncated":
    print("test result: ok. 25 passed; 0 failed")
elif mode == "malformed":
    print("test result: fine. 25 passed; 0 failed; 0 ignored; 0 measured; "
          "0 filtered out")
elif mode == "two":
    summary(20, 0)
    summary(20, 0)
elif mode == "contradictory":
    summary(20, 0)
    summary(4, 1, "FAILED")
sys.exit(101 if mode == "failed" else 0)
'''


def main() -> int:
    runner = load("run_blender_suite", ROOT / "scripts" / "run_blender_suite.py")
    rust = load("ci_rust_verify", ROOT / "scripts" / "ci_rust_verify.py")
    root = pathlib.Path(tempfile.mkdtemp(prefix="nexora-runner-hardening-"))
    fake_blender = root / "fake_blender.py"
    fake_blender.write_text(FAKE_BLENDER, encoding="utf-8")
    fake_cargo = root / "fake_cargo.py"
    fake_cargo.write_text(FAKE_CARGO, encoding="utf-8")
    suite = root / "suite.py"
    suite.write_text("# fixture suite path\n", encoding="utf-8")

    # The runner always passes its mandatory headless flags, so --blender has to
    # be a real executable: a script path would receive `-b --factory-startup`
    # as Python options. The shim forwards every argv element to the fixture
    # model, which parses them the way Blender does.
    if os.name == "nt":
        blender_shim = root / "fake-blender.cmd"
        blender_shim.write_text(
            '@echo off\r\n"%s" "%s" %%*\r\n' % (sys.executable, fake_blender),
            encoding="utf-8")
    else:
        blender_shim = root / "fake-blender.sh"
        blender_shim.write_text(
            '#!/bin/sh\nexec "%s" "%s" "$@"\n' % (sys.executable, fake_blender),
            encoding="utf-8")
        blender_shim.chmod(0o755)
    started_marker = root / "blender-started.txt"
    os.environ["NEXORA_BLENDER_STARTED"] = str(started_marker)

    def blender(mode, *extra):
        os.environ["NEXORA_FAKE_MODE"] = mode
        buffer = io.StringIO()
        started = time.monotonic()
        with contextlib.redirect_stdout(buffer):
            code = runner.main(["--blender", str(blender_shim),
                                str(suite)] + list(extra))
        return code, buffer.getvalue(), time.monotonic() - started

    def blender_script(path, *extra):
        # Script mode: no NEXORA_FAKE_MODE, so the fake Blender really runs the
        # suite through a child process and applies the measured exit rules.
        os.environ.pop("NEXORA_FAKE_MODE", None)
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            code = runner.main(["--blender", str(blender_shim),
                                str(path)] + list(extra))
        return code, buffer.getvalue()

    def log_header(path):
        """The key/value header lines of an evidence file (before the blank line)."""
        header = {}
        for line in path.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                break
            key, _, value = line.partition(": ")
            header[key] = value
        return header

    def log_body(path):
        """The body after the header separator; None when the format is broken.

        A missing separator must never read as an empty body: that is exactly the
        shape a truncated or malformed evidence file has, and an empty-body
        assertion must not be satisfied by it.
        """
        text = path.read_text(encoding="utf-8")
        head, separator, body = text.partition("\n\n")
        if not separator or not head.strip():
            return None
        return body

    def log_parts(path, required=("command", "cwd", "exit", "duration_ms",
                                 "summary")):
        """(header, body); body is None when a required field or the separator is missing."""
        header = log_header(path)
        missing = [name for name in required if name not in header]
        body = log_body(path)
        if missing or body is None:
            return header, None
        return header, body

    # ---- run_blender_suite: summary integrity (evaluate, no process) --------
    cases = (
        ("0", "fixture suite: 3 checks, 0 failed", True),
        ("1", "fixture suite: 3 checks, 2 failed", False),
        ("0", "fixture suite: 3 checks, 2 failed", False),
        ("0", "fixture suite: 0 checks, 0 failed", False),
        ("0", "no summary at all", False),
        ("1", "fixture suite: 3 checks, 0 failed", False),
        ("0", "fixture suite: 3 checks, 0 failed\nfixture suite: 3 checks, 0 failed", False),
        ("0", "fixture suite: 3 checks, 2 failed\nfixture suite: 3 checks, 0 failed", False),
        ("0", "fixture suite: 3 checks, 0 fai", False),
        ("0", "fixture suite: three checks, 0 failed", False),
    )
    for index, (code, output, expected) in enumerate(cases, 1):
        passed, detail = runner.evaluate(int(code), output)
        check("blender summary case %d: exit %s, %r -> %s"
              % (index, code, output.replace("\n", " | ")[:60],
                 "pass" if expected else "fail"),
              passed is expected, detail)

    passed, detail = runner.evaluate(0, "fixture suite: 3 checks, 0 failed",
                                     expected_checks=3)
    check("blender summary: the expected check count matches", passed, detail)
    passed, detail = runner.evaluate(0, "fixture suite: 3 checks, 0 failed",
                                     expected_checks=4)
    check("blender summary: a different check count fails", not passed, detail)

    # ---- run_blender_suite: process integrity (real subprocess) -------------
    code, output, _ = blender("pass")
    check("blender process: a real pass exits 0", code == 0, code)
    check("blender process: the pass verdict is printed",
          "RESULT: PASS" in output, output[-200:])

    code, output, _ = blender("failed")
    check("blender process: failed checks exit 1", code == 1, code)
    check("blender process: failed checks print FAIL",
          "RESULT: FAIL" in output, output[-200:])
    check("blender process: the nonzero exit is the reason",
          "exited 1" in output, output[-200:])

    code, output, _ = blender("failed_summary_exit_zero")
    check("blender process: a failure summary with exit 0 still fails", code == 1, code)

    code, output, _ = blender("green_summary_nonzero")
    check("blender process: a green summary with exit 7 fails", code == 1, code)
    check("blender process: the exit status is named",
          "exited 7" in output, output[-200:])

    code, output, _ = blender("crash")
    check("blender process: a crash with no summary fails", code == 1, code)

    code, output, _ = blender("abrupt")
    check("blender process: an abrupt termination fails even after a green line",
          code == 1, code)
    check("blender process: the abnormal exit is named", "exited 91" in output,
          output[-200:])

    code, output, _ = blender("no_summary")
    check("blender process: a trivially empty run fails", code == 1, code)

    code, output, _ = blender("zero")
    check("blender process: zero checks fail", code == 1, code)

    code, output, _ = blender("two")
    check("blender process: two summaries fail closed", code == 1, code)
    check("blender process: duplicate summaries are reported",
          "2 summaries" in output, output[-200:])

    code, output, _ = blender("contradictory")
    check("blender process: contradictory summaries fail closed", code == 1, code)

    code, output, _ = blender("truncated")
    check("blender process: a truncated summary fails", code == 1, code)

    code, output, _ = blender("malformed")
    check("blender process: a malformed summary fails", code == 1, code)

    started = time.monotonic()
    timeout_log = root / "timeout.log"
    code, output, elapsed = blender("sleep", "--timeout", "1",
                                    "--log", str(timeout_log))
    check("blender process: a timeout exits 3", code == 3, code)
    check("blender process: the timeout is bounded",
          elapsed < 20 and time.monotonic() - started < 25, elapsed)
    check("blender process: the timeout is reported",
          "did not finish" in output, output[-200:])
    timeout_header = log_header(timeout_log) if timeout_log.is_file() else {}
    check("blender evidence: a timeout records exit: timeout",
          timeout_header.get("exit") == "timeout", timeout_header)
    check("blender evidence: a timeout records a numeric duration",
          (timeout_header.get("duration_ms") or "").isdigit(), timeout_header)

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = runner.main(["--blender", str(root / "no-such-blender.exe"),
                            str(suite)])
    check("blender process: a missing executable exits 2", code == 2, code)
    check("blender process: a missing executable never says PASS",
          "RESULT: PASS" not in buffer.getvalue(), buffer.getvalue()[-200:])

    log = root / "run.log"
    code, output, _ = blender("pass", "--log", str(log))
    check("blender evidence: a pass writes the log", code == 0 and log.is_file(),
          (code, log.exists()))
    if log.is_file():
        pass_header, pass_body = log_parts(log)
        expected_command = " ".join([str(blender_shim), "-b", "--factory-startup",
                                     "--python-exit-code", "1", "--python",
                                     str(suite)])
        check("blender evidence: the header and separator are well formed",
              pass_body is not None, pass_header)
        check("blender evidence: the command is the full mandatory vector",
              pass_header.get("command") == expected_command, pass_header)
        check("blender evidence: the cwd is the run directory",
              pass_header.get("cwd") == os.getcwd(), pass_header)
        check("blender evidence: the exit status is the pass status",
              pass_header.get("exit") == "0", pass_header)
        check("blender evidence: the duration is an integer",
              (pass_header.get("duration_ms") or "").isdigit(), pass_header)
        check("blender evidence: the summary reports the check counts",
              pass_header.get("summary") == "checks=3 failed=0 exit=0",
              pass_header)
        check("blender evidence: the body is the suite output",
              (pass_body or "").strip() == "fixture suite: 3 checks, 0 failed",
              pass_body)

        # Forged evidence, split into structural rejection (A) and a valid
        # structure with content that fails the pass requirements (B), so the
        # pass assertions cannot be satisfied by formatting alone.
        expected_body = "fixture suite: 3 checks, 0 failed"
        convincing_header = (
            "command: %s\ncwd: %s\nexit: 0\nduration_ms: 0\n"
            "summary: checks=3 failed=0 exit=0"
            % (expected_command, os.getcwd()))

        def forged(name, text):
            path = root / ("forged-%s.log" % name)
            path.write_text(text, encoding="utf-8")
            return log_parts(path)

        # (A) structurally invalid evidence is rejected even with pass values.
        forged_header, forged_body = forged(
            "no-separator", convincing_header + "\n" + expected_body + "\n")
        check("blender evidence: a forged header without a separator is rejected",
              forged_body is None, (forged_header, forged_body))
        check("blender evidence: a forged pass log cannot become a valid pass record",
              not (forged_body is not None and forged_header.get("exit") == "0"
                   and (forged_body or "").strip() == expected_body),
              (forged_header, forged_body))
        empty_header, empty_header_body = forged(
            "empty-header", "\n\n" + expected_body + "\n")
        check("blender evidence: a forged empty header is rejected",
              empty_header_body is None, (empty_header, empty_header_body))
        incomplete, incomplete_body = forged(
            "missing-field",
            convincing_header.replace("duration_ms: 0\n", "")
            + "\n\n" + expected_body + "\n")
        check("blender evidence: a forged header missing a field is rejected",
              incomplete_body is None, (incomplete, incomplete_body))

        # (B) a valid structure with wrong or missing content still fails.
        wrong_header, wrong_body = forged(
            "wrong-body", convincing_header + "\n\nnot the suite output\n")
        check("blender evidence: a well-formed header with the wrong body fails",
              wrong_header.get("exit") == "0" and wrong_body is not None
              and (wrong_body or "").strip() != expected_body,
              (wrong_header, wrong_body))
        empty_body_header, empty_body_text = forged(
            "no-body", convincing_header + "\n\n")
        check("blender evidence: a well-formed header with an empty body fails",
              empty_body_header.get("exit") == "0"
              and empty_body_text is not None
              and (empty_body_text or "").strip() != expected_body,
              (empty_body_header, empty_body_text))

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = runner.main(["--blender", str(blender_shim), str(suite),
                            "--log", str(root)])
    check("blender evidence: an unwritable log fails the run", code == 2, code)
    check("blender evidence: the failure is explicit",
          "could not be written" in buffer.getvalue(), buffer.getvalue()[-200:])

    missing_log = root / "missing-blender.log"
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        missing_code = runner.main(["--blender", str(root / "nope.exe"),
                                    str(suite), "--log", str(missing_log)])
    missing_header = log_header(missing_log) if missing_log.is_file() else {}
    check("blender evidence: a missing executable exits 2", missing_code == 2,
          missing_code)
    check("blender evidence: a missing executable records exit: not started",
          missing_header.get("exit") == "not started", missing_header)
    check("blender evidence: a missing executable records a numeric duration",
          (missing_header.get("duration_ms") or "").isdigit(), missing_header)
    check("blender evidence: a missing executable records the attempted command",
          "nope.exe" in missing_header.get("command", ""), missing_header)

    captured = root / "captured_truncated.log"
    captured.write_text("fixture suite: 3 checks, 0 fai", encoding="utf-8")
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = runner.main(["--exit-code", "0", "--output", str(captured)])
    check("blender evidence: a truncated captured log fails", code == 1, code)

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = runner.main(["--exit-code", "0", "--output", str(root / "gone.log")])
    check("blender evidence: missing captured output exits 2", code == 2, code)

    # ---- run_blender_suite: replay evidence --------------------------------
    # A replay evaluates a recorded run: it must record a measured integer
    # duration and the captured status, and it must not launch Blender (the
    # executable below does not exist, so any launch would exit 2).
    replay_captured = root / "replay-captured.log"
    replay_captured.write_text("fixture suite: 3 checks, 0 failed\n",
                               encoding="utf-8")
    replay_log = root / "replay-pass.log"
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        replay_code = runner.main(["--blender", str(root / "no-such-blender.exe"),
                                   "--exit-code", "0",
                                   "--output", str(replay_captured),
                                   "--log", str(replay_log)])
    replay_header, replay_body = log_parts(replay_log)
    check("replay evidence: a passing captured run exits 0", replay_code == 0,
          (replay_code, buffer.getvalue()[-200:]))
    check("replay evidence: the command names the captured run",
          replay_header.get("command") == "(captured run) exit 0", replay_header)
    check("replay evidence: the exit is the captured status, not a new process",
          replay_header.get("exit") == "0", replay_header)
    check("replay evidence: the duration is an integer",
          (replay_header.get("duration_ms") or "").isdigit(), replay_header)
    check("replay evidence: the captured output is retained",
          "fixture suite: 3 checks, 0 failed" in (replay_body or ""),
          replay_body)

    replay_fail_log = root / "replay-fail.log"
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        replay_fail_code = runner.main(["--exit-code", "7",
                                        "--output", str(replay_captured),
                                        "--log", str(replay_fail_log)])
    fail_header, fail_body = log_parts(replay_fail_log)
    check("replay evidence: a captured nonzero exit fails the run",
          replay_fail_code == 1, replay_fail_code)
    check("replay evidence: the recorded exit is the captured 7",
          fail_header.get("exit") == "7", fail_header)
    check("replay evidence: a nonzero replay still records an integer duration",
          (fail_header.get("duration_ms") or "").isdigit(), fail_header)
    check("replay evidence: a nonzero replay keeps its captured body",
          "fixture suite: 3 checks, 0 failed" in (fail_body or ""), fail_body)

    # ---- evidence parser: malformed files must not look like empty bodies ---
    malformed_evidence = root / "malformed-evidence.log"
    malformed_evidence.write_text(
        "command: (not launched)\ncwd: somewhere\nexit: refused\n"
        "duration_ms: 0\nsummary: separator missing below\n"
        "unexpected output without a separator\n", encoding="utf-8")
    check("evidence parser: a missing header/body separator is rejected",
          log_body(malformed_evidence) is None, log_body(malformed_evidence))
    check("evidence parser: malformed evidence is not an empty body",
          log_body(malformed_evidence) != "", log_body(malformed_evidence))
    check("evidence parser: log_parts rejects the malformed file",
          log_parts(malformed_evidence)[1] is None,
          log_parts(malformed_evidence)[0])

    truncated_evidence = root / "truncated-evidence.log"
    truncated_evidence.write_text(
        "command: (not launched)\nexit: refused\n\nbody\n", encoding="utf-8")
    check("evidence parser: a missing required header field is rejected",
          log_parts(truncated_evidence)[1] is None,
          log_parts(truncated_evidence)[0])

    empty_header_evidence = root / "empty-header-evidence.log"
    empty_header_evidence.write_text("\n\nfixture suite: 3 checks, 0 failed\n",
                                     encoding="utf-8")
    check("evidence parser: an empty header before the separator is rejected",
          log_parts(empty_header_evidence)[1] is None,
          log_parts(empty_header_evidence)[0])
    check("evidence parser: empty-header evidence is not a valid empty body",
          log_body(empty_header_evidence) is None,
          log_body(empty_header_evidence))

    check("evidence parser: a complete header still yields its body",
          log_parts(replay_log)[1] == replay_body and replay_body is not None,
          replay_body)

    # ---- run_blender_suite: the process exit must be zero (finding F2) ------
    # Measured on the installed Blender 5.2 (`logs/01-blender-exit-semantics.txt`
    # in the F2 fix evidence): a clean script exits 0 with and without
    # --python-exit-code; an uncaught exception exits 0 without it and 1 with
    # it; sys.exit(N) and os._exit(N) exit N either way. Before the fix the
    # exception case printed RESULT: PASS and exited 0 through the real runner.
    base = ["-b", "--factory-startup"]
    vector = runner.build_command("blender.exe", "suite.py")
    check("blender command: the mandatory headless base comes first",
          vector == ["blender.exe"] + base
          + ["--python-exit-code", "1", "--python", "suite.py"], vector)
    check("blender command: every mandatory flag appears exactly once",
          vector.count("-b") == 1 and vector.count("--factory-startup") == 1
          and vector.count("--python-exit-code") == 1
          and vector.count("--python") == 1, vector)
    vector = runner.build_command("blender.exe", "suite.py",
                                  ["--debug-python", "--threads", "4"])
    check("blender command: legitimate extras follow the headless base",
          vector == ["blender.exe"] + base
          + ["--debug-python", "--threads", "4",
             "--python-exit-code", "1", "--python", "suite.py"], vector)

    reserved = (
        (["-b"], "headless background mode"),
        (["--background"], "headless background mode"),
        (["--background=1"], "headless background mode"),
        (["--factory-startup"], "factory startup"),
        (["--python", "other.py"], "supplies the suite script"),
        (["-P", "other.py"], "supplies the suite script"),
        (["--python-expr", "print(1)"], "supplies the suite script"),
        (["--python-exit-code", "0"], "enforces --python-exit-code 1"),
        (["--python-exit-code=0"], "enforces --python-exit-code 1"),
        (["--"], "script arguments"),
    )
    for args, expected in reserved:
        problem = runner.validate_launcher_args(args)
        check("validate: %r is refused" % (args,),
              problem is not None and expected in problem, problem)
        try:
            runner.build_command("blender.exe", "suite.py", list(args))
            raised = None
        except ValueError as error:
            raised = str(error)
        check("blender command: %r cannot be built" % (args,),
              raised is not None, raised)
    check("validate: legitimate extras are accepted",
          runner.validate_launcher_args(["--debug-python", "--threads", "4"])
          is None)

    # Reserved-looking values: matching is per argv element, so the separate
    # form is refused as an option while the equals form stays attached to its
    # own option and is forwarded unchanged.
    check("value matching: '--some-opt --python' is refused (separate form)",
          runner.validate_launcher_args(["--some-opt", "--python"])
          is not None)
    check("value matching: '--some-opt=--python' is accepted (equals form)",
          runner.validate_launcher_args(["--some-opt=--python"]) is None)
    vector = runner.build_command("blender.exe", "suite.py",
                                  ["--some-opt=--python"])
    check("value matching: the equals-form value stays attached in the vector",
          "--some-opt=--python" in vector, vector)
    for value in ("--python", "-b", "--background", "--factory-startup",
                  "--python-exit-code=0", "--"):
        check("value matching: separate-form value %s is refused" % value,
              runner.validate_launcher_args(["--some-opt", value])
              is not None, value)
        check("value matching: equals-form value %s is attached" % value,
              runner.validate_launcher_args(["--some-opt=" + value])
              is None, value)
    vector = runner.build_command("blender.exe", "suite.py",
                                  ["--threads", "4", "--some-opt=--python"])
    check("value matching: ordinary pairs and attached values coexist",
          vector == ["blender.exe", "-b", "--factory-startup",
                     "--threads", "4", "--some-opt=--python",
                     "--python-exit-code", "1", "--python", "suite.py"],
          vector)

    process_suites = {
        "f2_clean": 'print("fixture suite: 3 checks, 0 failed")\n',
        "f2_exit_after_summary":
            'import sys\n'
            'print("fixture suite: 3 checks, 0 failed")\n'
            'sys.stdout.flush()\n'
            'sys.exit(7)\n',
        "f2_exception_after_summary":
            'import sys\n'
            'print("fixture suite: 3 checks, 0 failed")\n'
            'sys.stdout.flush()\n'
            'raise RuntimeError("raised after the summary")\n',
        "f2_assertion_after_summary":
            'import sys\n'
            'print("fixture suite: 3 checks, 0 failed")\n'
            'sys.stdout.flush()\n'
            'assert False, "assertion after the summary"\n',
        "f2_abrupt_after_summary":
            'import os\n'
            'import sys\n'
            'print("fixture suite: 3 checks, 0 failed")\n'
            'sys.stdout.flush()\n'
            'os._exit(91)\n',
    }
    process_paths = {}
    for name, source in process_suites.items():
        path = root / (name + ".py")
        path.write_text(source, encoding="utf-8")
        process_paths[name] = path

    # The fake Blender's own model is checked against the measured Blender
    # 5.2 behaviour, so the runner cases below rest on a faithful contract.
    def raw_blender(*argv):
        environment = {key: value for key, value in os.environ.items()
                       if key != "NEXORA_FAKE_MODE"}
        return subprocess.run([sys.executable, str(fake_blender)] + list(argv),
                              capture_output=True, text=True, encoding="utf-8",
                              errors="replace", env=environment)

    raised = raw_blender("--python",
                         str(process_paths["f2_exception_after_summary"]))
    check("blender emulation: without the flag an exception exits 0 "
          "(measured on Blender 5.2)",
          raised.returncode == 0 and "Traceback" in raised.stderr,
          (raised.returncode, raised.stderr[-200:]))
    flagged = raw_blender("--python-exit-code", "1", "--python",
                          str(process_paths["f2_exception_after_summary"]))
    check("blender emulation: with the flag the same exception exits 1",
          flagged.returncode == 1, flagged.returncode)

    code, output = blender_script(process_paths["f2_clean"])
    check("blender process: a clean suite still passes", code == 0, code)
    check("blender process: the clean pass verdict is printed",
          "RESULT: PASS" in output, output[-200:])

    code, output = blender_script(process_paths["f2_exit_after_summary"])
    check("blender process: a green summary then sys.exit(7) fails",
          code == 1, code)
    check("blender process: the exit after the summary is named",
          "exited 7" in output, output[-300:])
    check("blender process: sys.exit(7) after a green summary is never PASS",
          "RESULT: PASS" not in output, output[-300:])

    code, output = blender_script(process_paths["f2_exception_after_summary"])
    check("blender process: a green summary then an uncaught exception fails",
          code == 1, code)
    check("blender process: the exception's nonzero exit is named",
          "exited 1" in output, output[-300:])
    check("blender process: an exception after a green summary is never PASS",
          "RESULT: PASS" not in output, output[-300:])

    code, output = blender_script(process_paths["f2_assertion_after_summary"])
    check("blender process: a green summary then a failed assertion fails",
          code == 1, code)
    check("blender process: a failed assertion after a green summary is never PASS",
          "RESULT: PASS" not in output, output[-300:])

    code, output = blender_script(process_paths["f2_abrupt_after_summary"])
    check("blender process: a green summary then an abrupt exit fails",
          code == 1, code)
    check("blender process: the abrupt status is named", "exited 91" in output,
          output[-300:])

    f2_log = root / "f2-exception.log"
    code, output = blender_script(process_paths["f2_exception_after_summary"],
                                  "--log", str(f2_log))
    check("blender evidence: the failed run still writes its log",
          code == 1 and f2_log.is_file(), (code, f2_log.exists()))
    if f2_log.is_file():
        f2_text = f2_log.read_text(encoding="utf-8")
        check("blender evidence: the failed run keeps the raw green summary",
              "fixture suite: 3 checks, 0 failed" in f2_text, f2_text[-300:])
        check("blender evidence: the failed run keeps the traceback",
              "raised after the summary" in f2_text, f2_text[-300:])
        check("blender evidence: the failed run records exit: 1",
              "exit: 1" in f2_text, f2_text[:200])
        check("blender evidence: the failed run records its cwd",
              ("cwd: " + os.getcwd()) in f2_text, f2_text[:200])

    # ---- run_blender_suite: mandatory headless arguments (argument guard) ---
    # --blender-arg only *adds* options now. Replacing -b used to put Blender in
    # UI mode, where a clean suite hung until --timeout; every refusal below has
    # to happen before the shim is started.
    def refusal(*extra):
        if started_marker.is_file():
            started_marker.unlink()
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            refused_code = runner.main(["--blender", str(blender_shim),
                                        str(suite)] + list(extra))
        return refused_code, buffer.getvalue()

    # A value that starts with a dash has to use the --blender-arg=FLAG form;
    # the separate form would make argparse read it as its own option.
    refusals = (
        ("removing -b", ["--blender-arg=-b"]),
        ("removing --background", ["--blender-arg=--background"]),
        ("a partial list that used to launch the UI (--python-exit-code=0 only)",
         ["--blender-arg=--python-exit-code=0"]),
        ("overriding --python-exit-code with the separate form",
         ["--blender-arg=--python-exit-code", "--blender-arg=0"]),
        ("repeating --factory-startup", ["--blender-arg=--factory-startup"]),
        ("hijacking --python", ["--blender-arg=--python",
                                 "--blender-arg=other.py"]),
        ("a bare separator", ["--blender-arg=--"]),
    )
    for label, extra in refusals:
        refused_code, text = refusal(*extra)
        check("argument guard: %s exits 2" % label, refused_code == 2,
              refused_code)
        check("argument guard: %s names the reason" % label,
              "--blender-arg cannot pass" in text, text[-300:])
        check("argument guard: %s never starts Blender" % label,
              not started_marker.is_file(), text[-300:])
        check("argument guard: %s is never a PASS" % label,
              "RESULT: PASS" not in text, text[-300:])

    refusal_log = root / "refusal.log"
    refused_code, text = refusal("--blender-arg=--python-exit-code=0",
                                 "--log", str(refusal_log))
    check("argument guard: a refusal with --log still exits 2",
          refused_code == 2, refused_code)
    refusal_header, refusal_body = (log_parts(refusal_log)
                                    if refusal_log.is_file() else ({}, None))
    check("refusal evidence: the header and separator are well formed",
          refusal_body is not None, refusal_header)
    check("refusal evidence: the command says nothing was launched",
          refusal_header.get("command") == "(not launched)", refusal_header)
    check("refusal evidence: the status is a refusal, not a process exit",
          refusal_header.get("exit") == "refused", refusal_header)
    check("refusal evidence: the duration is numeric (time to refusal)",
          (refusal_header.get("duration_ms") or "").isdigit(), refusal_header)
    check("refusal evidence: the diagnostic is retained",
          "--blender-arg cannot pass --python-exit-code"
          in refusal_header.get("summary", ""), refusal_header)
    check("refusal evidence: the cwd is recorded",
          refusal_header.get("cwd") == os.getcwd(), refusal_header)
    check("refusal evidence: no captured output is claimed",
          refusal_body == "",
          refusal_log.read_text(encoding="utf-8")[-120:]
          if refusal_log.is_file() else "missing")

    if started_marker.is_file():
        started_marker.unlink()
    code, output = blender_script(process_paths["f2_clean"],
                                  "--blender-arg=--debug-python",
                                  "--blender-arg=--threads", "--blender-arg=4")
    check("argument guard: a valid custom invocation still passes", code == 0,
          (code, output[-300:]))
    check("argument guard: the valid custom invocation ran Blender",
          started_marker.is_file(), output[-300:])
    check("argument guard: the valid custom invocation says PASS",
          "RESULT: PASS" in output, output[-300:])

    # The same element-level contract end to end: a reserved-looking value in
    # separate form is refused before launch, in equals form it is forwarded.
    refused_code, text = refusal("--blender-arg=--some-opt",
                                 "--blender-arg=--python")
    check("value matching: a separate-form reserved-looking value exits 2",
          refused_code == 2, refused_code)
    check("value matching: the refusal names --python",
          "cannot pass --python" in text, text[-300:])
    check("value matching: the refused value never starts Blender",
          not started_marker.is_file(), text[-300:])

    if started_marker.is_file():
        started_marker.unlink()
    code, output = blender_script(process_paths["f2_clean"],
                                  "--blender-arg=--some-opt=--python")
    check("value matching: an equals-form reserved-looking value still passes",
          code == 0, (code, output[-300:]))
    check("value matching: the equals-form run started Blender",
          started_marker.is_file(), output[-300:])

    # ---- ci_rust_verify: real subprocess, libtest summaries -----------------
    def gate(mode, *extra):
        os.environ["NEXORA_CARGO_MODE"] = mode
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            code = rust.main(["--cargo", sys.executable,
                              "--cargo-arg", str(fake_cargo),
                              "--min-passed", "5"] + list(extra))
        return code, buffer.getvalue()

    code, output = gate("pass")
    check("rust gate: a real pass exits 0", code == 0, (code, output[-200:]))

    code, output = gate("failed")
    check("rust gate: a failing test gates 1", code == 1, code)
    check("rust gate: failing names are printed", "gate_case" in output, output[-200:])

    code, output = gate("green_summary_nonzero")
    check("rust gate: a green summary with exit 101 fails", code == 1, code)

    code, output = gate("crash")
    check("rust gate: a panic with no summary fails", code == 1, code)

    code, output = gate("abrupt")
    check("rust gate: an abrupt termination fails even with a green summary",
          code == 1, code)

    code, output = gate("no_summary")
    check("rust gate: a missing summary fails", code == 1, code)

    code, output = gate("truncated")
    check("rust gate: a truncated summary fails", code == 1, code)

    code, output = gate("malformed")
    check("rust gate: a malformed summary fails", code == 1, code)

    code, output = gate("zero")
    check("rust gate: zero tests fail the floor", code == 1, code)

    code, output = gate("zero", "--min-passed", "0", "--allow-zero")
    check("rust gate: --allow-zero is the explicit zero-test exception", code == 0, code)

    buffer = io.StringIO()
    try:
        with contextlib.redirect_stdout(buffer):
            rust.main(["--cargo", sys.executable, "--cargo-arg", str(fake_cargo),
                       "--min-passed", "0"])
        refused = None
    except SystemExit as exit_error:
        refused = exit_error.code
    check("rust gate: --min-passed 0 without --allow-zero is refused", refused == 2, refused)

    code, output = gate("below_floor")
    check("rust gate: a below-floor run fails", code == 1, code)

    code, output = gate("two", "--min-passed", "30")
    check("rust gate: multiple summaries are summed", code == 0, (code, output[-200:]))

    code, output = gate("contradictory", "--min-passed", "30")
    check("rust gate: contradictory summaries fail closed", code == 1, code)

    started = time.monotonic()
    code, output = gate("sleep", "--timeout", "1")
    check("rust gate: a timeout exits 3", code == 3, code)
    check("rust gate: the timeout is bounded", time.monotonic() - started < 25)

    # The timeout path fails closed as 2 when the run's evidence cannot be
    # written: `--log-file` names an existing directory, so `write_log` fails
    # deterministically (no permission semantics are involved) and that failure
    # outranks the timeout's own status 3.
    code, output = gate("sleep", "--timeout", "1", "--log-file", str(root))
    check("rust gate: a timeout whose log cannot be written exits 2", code == 2, code)
    check("rust gate: the timed-out run is still the reported cause",
          "did not finish within 1 s" in output and "could not run" not in output
          and "not on PATH" not in output, output[-200:])

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = rust.main(["--cargo", str(root / "no-such-cargo.exe")])
    check("rust gate: a missing cargo exits 2", code == 2, code)
    check("rust gate: a missing cargo never says OK",
          "RUST GATE OK" not in buffer.getvalue(), buffer.getvalue()[-200:])

    rust_log = root / "rust.log"
    code, output = gate("pass", "--log-file", str(rust_log))
    check("rust evidence: a pass writes the log", code == 0 and rust_log.is_file(),
          (code, rust_log.exists()))
    if rust_log.is_file():
        text = rust_log.read_text(encoding="utf-8")
        check("rust evidence: the log carries the command", "command: " in text, text[:80])
        check("rust evidence: the log carries the cwd", "cwd: " in text)
        check("rust evidence: the log carries the exit", "exit: 0" in text)
        check("rust evidence: the log carries the duration", "duration_ms: " in text)
        check("rust evidence: the log carries summary lines", "summary: test result" in text)

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        code = rust.main(["--cargo", sys.executable, "--cargo-arg", str(fake_cargo),
                          "--min-passed", "5", "--log-file", str(root)])
    check("rust evidence: an unwritable log fails the gate", code == 2, code)

    # ---- fix_test_manifest: a failed mt run or an empty --run is a failure ---
    manifest_runner = load("fix_test_manifest", ROOT / "scripts" / "fix_test_manifest.py")
    if os.name == "nt":
        fake_mt = root / "fake_mt.cmd"
        fake_mt.write_text("@echo off\r\necho mt failed >&2\r\nexit /b 3\r\n",
                           encoding="utf-8")
    else:
        fake_mt = root / "fake_mt.sh"
        fake_mt.write_text("#!/bin/sh\necho mt failed >&2\nexit 3\n", encoding="utf-8")
        fake_mt.chmod(0o755)
    exe = root / "fake-harness.exe"
    exe.write_bytes(b"not a real exe")
    ok, message = manifest_runner.embed_manifest(fake_mt, exe)
    check("manifest: a nonzero mt exit is a failure", ok is False, (ok, message))
    check("manifest: the mt diagnostic is preserved", "mt failed" in message, message)
    check("manifest: a failed mt run is never reported as embedded",
          "embedded" not in message, message)

    saved_mt, saved_compile = manifest_runner.find_mt_exe, manifest_runner.compile_test_targets
    manifest_runner.find_mt_exe = lambda: fake_mt
    manifest_runner.compile_test_targets = lambda extra, harness, timeout=1800: []
    buffer = io.StringIO()
    try:
        with contextlib.redirect_stdout(buffer):
            empty_run = manifest_runner.main(["prog", "--run", "--", "--lib"])
    finally:
        manifest_runner.find_mt_exe, manifest_runner.compile_test_targets = saved_mt, saved_compile
    check("manifest: --run with no harness fails instead of passing",
          empty_run == 1, empty_run)
    check("manifest: the empty run is explained",
          "nothing to run" in buffer.getvalue(), buffer.getvalue()[-200:])

    # ---- fix_test_manifest: separator handling (review finding F1) ----------
    split_cases = (
        ("no separator: every argument is a cargo argument",
         ["prog", "--lib"], False, ["--lib"], []),
        ("no separator with --run: the flag is still the wrapper's",
         ["prog", "--run", "--lib"], True, ["--lib"], []),
        ("one separator: only Cargo arguments follow it",
         ["prog", "--run", "--", "--lib"], True, ["--lib"], []),
        ("the CI wrapper shape keeps its target selection as Cargo arguments",
         ["prog", "--run", "--", "--test", "respan_export",
          "--test", "workspace_boundary"],
         True, ["--test", "respan_export", "--test", "workspace_boundary"], []),
        ("a second separator starts the harness arguments",
         ["prog", "--run", "--", "--lib", "--", "--nocapture"],
         True, ["--lib"], ["--nocapture"]),
        ("empty sections: a lone separator",
         ["prog", "--"], False, [], []),
        ("empty sections: --run then a separator",
         ["prog", "--run", "--"], True, [], []),
        ("empty sections: two adjacent separators",
         ["prog", "--", "--"], False, [], []),
        ("documented form: Cargo args, then the harness section",
         ["prog", "--", "--test", "code_agent", "--", "--run", "whatever"],
         False, ["--test", "code_agent"], ["--run", "whatever"]),
        ("documented form with the wrapper flag before the separator",
         ["prog", "--run", "--", "--test", "code_agent", "--", "--run", "whatever"],
         True, ["--test", "code_agent"], ["--run", "whatever"]),
        ("multiple separators: the third and later ones stay in the harness",
         ["prog", "--lib", "--", "--nocapture", "--", "--exact", "--", "x"],
         False, ["--lib", "--nocapture"], ["--exact", "--", "x"]),
        ("values beginning with -- keep their order",
         ["prog", "--", "--exact", "--ignored", "--test-threads", "1", "--skip", "a"],
         False, ["--exact", "--ignored", "--test-threads", "1", "--skip", "a"], []),
    )
    for name, argv, expect_run, expect_extra, expect_harness in split_cases:
        split = manifest_runner.split_args(list(argv))
        check("manifest split: " + name,
              split == (expect_run, expect_extra, expect_harness), split)

    for extra, harness in (
        (["--lib"], []),
        (["--test", "code_agent"], ["--nocapture"]),
        ([], ["--run", "whatever"]),
    ):
        compile_cmd = manifest_runner.cargo_compile_command(extra, harness)
        run_cmd = manifest_runner.cargo_run_command(extra, harness)
        check("manifest command: exact compile vector extra=%r harness=%r"
              % (extra, harness),
              compile_cmd == (["cargo", "test", "--no-run",
                               "--message-format=json"] + extra + ["--"] + harness),
              compile_cmd)
        check("manifest command: exact run vector extra=%r harness=%r"
              % (extra, harness),
              run_cmd == ["cargo", "test"] + extra + ["--"] + harness,
              run_cmd)

    # A recorded child process proves the final vector reaches `cargo test`
    # exactly: `cargo.exe` is a copy of this interpreter running a `test`
    # script that logs sys.argv[1:]. No Rust and no real harness is involved.
    recorder = root / "manifest-recorder"
    recorder.mkdir()
    (recorder / "cargo.exe").write_bytes(pathlib.Path(sys.executable).read_bytes())
    (recorder / "test").write_text(
        "import os, sys\n"
        "open(os.environ['NEXORA_ARGV_LOG'], 'a', encoding='utf-8').write("
        "repr(sys.argv[1:]) + '\\n')\n",
        encoding="utf-8")
    fake_mt_ok = root / "fake_mt_ok.cmd"
    fake_mt_ok.write_text("@echo off\r\nexit /b 0\r\n", encoding="utf-8")
    argv_log = root / "recorded-argv.txt"
    saved_path = os.environ.get("PATH", "")
    saved_src = manifest_runner.SRC_TAURI
    saved_find, saved_compile_ = (manifest_runner.find_mt_exe,
                                  manifest_runner.compile_test_targets)
    manifest_runner.SRC_TAURI = recorder
    manifest_runner.find_mt_exe = lambda: fake_mt_ok
    manifest_runner.compile_test_targets = (
        lambda extra, harness, timeout=1800: [exe])
    os.environ["PATH"] = str(recorder) + os.pathsep + saved_path
    os.environ["NEXORA_ARGV_LOG"] = str(argv_log)
    buffer = io.StringIO()
    try:
        with contextlib.redirect_stdout(buffer):
            recorded_code = manifest_runner.main(
                ["prog", "--run", "--", "--lib", "--", "--nocapture"])
    finally:
        manifest_runner.SRC_TAURI = saved_src
        manifest_runner.find_mt_exe = saved_find
        manifest_runner.compile_test_targets = saved_compile_
        os.environ["PATH"] = saved_path
        os.environ.pop("NEXORA_ARGV_LOG", None)
    recorded = (argv_log.read_text(encoding="utf-8").splitlines()
                if argv_log.is_file() else [])
    # sys.argv[0] of the recorder is the `test` script, so this is every
    # argument `cargo test` received after the subcommand: `--lib` (Cargo), then
    # `--`, then the harness flag - exactly the wrapper's own vector.
    expected_argv = repr(["--lib", "--", "--nocapture"])
    check("manifest command: the child process receives the exact vector",
          recorded == [expected_argv], recorded)
    check("manifest command: the recorded run exits 0", recorded_code == 0,
          (recorded_code, buffer.getvalue()[-200:]))

    # ---- check-count floor ---------------------------------------------------
    # The floor is part of the contract: a run that executes fewer checks than
    # MIN_CHECKS fails even when every executed check passes. `finish` counts
    # only registered checks, so a skipped or unregistered case cannot inflate it.
    passing = [("sample %d" % index, True, "") for index in range(MIN_CHECKS)]
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        empty_code = finish([])
    check("check-count floor: an empty run fails", empty_code == 1, empty_code)
    check("check-count floor: the violation names the executed count",
          "check-count floor: 0 checks executed, minimum is %d" % MIN_CHECKS
          in buffer.getvalue(), buffer.getvalue()[-200:])
    check("check-count floor: with no checks, nothing is counted as executed",
          "0 checks, 0 failed" in buffer.getvalue(), buffer.getvalue()[-200:])

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        short_code = finish(passing[:-1])
    check("check-count floor: one check short fails despite zero failures",
          short_code == 1, short_code)
    check("check-count floor: the short run reports its real count",
          "%d checks, 0 failed" % (MIN_CHECKS - 1) in buffer.getvalue(),
          buffer.getvalue()[-200:])

    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        full_code = finish(passing)
    check("check-count floor: a full-sized passing run succeeds", full_code == 0,
          (full_code, buffer.getvalue()[-200:]))

    failing = list(passing)
    failing[0] = ("sample failure", False, "boom")
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        failing_code = finish(failing)
    check("check-count floor: a full-sized run with one failure still fails",
          failing_code == 1 and "1 failed" in buffer.getvalue(),
          (failing_code, buffer.getvalue()[-200:]))

    check("check-count floor: the minimum is a positive verified count",
          isinstance(MIN_CHECKS, int) and MIN_CHECKS > 0, MIN_CHECKS)
    rejected = subprocess.run(
        [sys.executable, str(pathlib.Path(__file__).resolve()),
         "--min-checks", "0"], capture_output=True, text=True,
        encoding="utf-8", errors="replace")
    check("check-count floor: no argument can lower the minimum",
          rejected.returncode == 2
          and "minimum %d" % MIN_CHECKS in (rejected.stdout or ""),
          (rejected.returncode, (rejected.stdout or "")[-200:]))

    # The historical baseline: lowering the configured floor must fail even when
    # the run itself is complete, so a smaller suite plus a smaller minimum
    # cannot look green. The guard is exercised, not just compared.
    check("check-count floor: the approved baseline is the reviewed 238",
          BASELINE_MIN_CHECKS == 238, BASELINE_MIN_CHECKS)
    check("check-count floor: the configured minimum is not below the baseline",
          MIN_CHECKS >= BASELINE_MIN_CHECKS, (MIN_CHECKS, BASELINE_MIN_CHECKS))
    saved_minimum = MIN_CHECKS
    try:
        globals()["MIN_CHECKS"] = BASELINE_MIN_CHECKS - 1
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            lowered_code = finish(passing)
    finally:
        globals()["MIN_CHECKS"] = saved_minimum
    check("check-count floor: a minimum below the baseline fails a full run",
          lowered_code == 1
          and "below the approved baseline %d" % BASELINE_MIN_CHECKS
          in buffer.getvalue(),
          (lowered_code, buffer.getvalue()[-200:]))
    check("check-count floor: the baseline guard leaves the minimum restored",
          MIN_CHECKS == saved_minimum, MIN_CHECKS)

    # Both floor conditions are independent: each violated condition gets its own
    # line, and a run can violate one, the other, or both.
    def floor_run(checks, minimum=None):
        """finish() with an optional temporary MIN_CHECKS; returns (code, text)."""
        saved = MIN_CHECKS
        if minimum is not None:
            globals()["MIN_CHECKS"] = minimum
        buffer = io.StringIO()
        try:
            with contextlib.redirect_stdout(buffer):
                code = finish(checks)
        finally:
            globals()["MIN_CHECKS"] = saved
        return code, buffer.getvalue()

    def floor_lines(text):
        return [line for line in text.splitlines()
                if line.startswith("FAIL  check-count floor:")]

    code, text = floor_run(passing[:-1])
    lines = floor_lines(text)
    check("check-count floor: a count-only violation prints one line",
          code == 1 and len(lines) == 1
          and "%d checks executed, minimum is %d" % (MIN_CHECKS - 1, MIN_CHECKS)
          in lines[0], (code, lines))

    code, text = floor_run(passing, minimum=BASELINE_MIN_CHECKS - 1)
    lines = floor_lines(text)
    check("check-count floor: a baseline-only violation prints one line",
          code == 1 and len(lines) == 1
          and "below the approved baseline %d" % BASELINE_MIN_CHECKS in lines[0],
          (code, lines))

    code, text = floor_run(passing[:10], minimum=BASELINE_MIN_CHECKS - 1)
    lines = floor_lines(text)
    check("check-count floor: both violations print the baseline line, then "
          "the count line",
          code == 1 and len(lines) == 2
          and "below the approved baseline" in lines[0]
          and "10 checks executed, minimum is" in lines[1],
          (code, lines))
    check("check-count floor: the summary stays truthful when both are violated",
          "10 checks, 0 failed" in text, text[-160:])

    code, text = floor_run(passing)
    check("check-count floor: a clean run prints no violation line",
          code == 0 and not floor_lines(text), (code, floor_lines(text)))

    return finish(CHECKS)


def floor_violations(executed):
    """Every floor problem for this run, in the documented reporting order.

    Two conditions are evaluated independently on every call, either or both
    can hold, and each gets its own message, so neither ever suppresses the
    other. The list — and therefore the printed lines — always uses this
    deterministic order:

      1. historical baseline:   MIN_CHECKS < BASELINE_MIN_CHECKS
         -> "configured minimum %d is below the approved baseline %d"
      2. execution-count floor: executed checks < MIN_CHECKS
         -> "%d checks executed, minimum is %d"

    The baseline problem is reported first because it is a configuration and
    governance fault — the floor itself was lowered below the approved historical
    size — whereas the count shortfall is a property of the current run. Seeing
    the configuration fault first prevents a reader from treating a short run as
    the sole cause. Neither can be overridden by an argument, an environment
    variable or a keyword.
    """
    problems = []
    if MIN_CHECKS < BASELINE_MIN_CHECKS:
        problems.append("configured minimum %d is below the approved baseline %d"
                        % (MIN_CHECKS, BASELINE_MIN_CHECKS))
    if executed < MIN_CHECKS:
        problems.append("%d checks executed, minimum is %d"
                        % (executed, MIN_CHECKS))
    return problems


def finish(checks):
    """Print the summary and return the exit code.

    The floor is not a parameter: no argument or environment variable can lower
    it, so a reduced run cannot be talked into passing.
    """
    executed = len(checks)
    failed = [name for name, ok, _ in checks if not ok]
    print("\nsuite runner hardening: %d checks, %d failed" % (executed, len(failed)))
    problems = floor_violations(executed)
    for problem in problems:
        print("FAIL  check-count floor: %s" % problem)
    return 1 if failed or problems else 0


if __name__ == "__main__":
    if len(sys.argv) > 1:
        print("this suite takes no arguments; the check-count floor "
              "(minimum %d) is built in" % MIN_CHECKS)
        sys.exit(2)
    sys.exit(main())
