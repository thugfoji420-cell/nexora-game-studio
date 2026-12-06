"""Run a Blender test suite and require a real pass, not just a green line.

Blender returns exit 0 from a background run whose script raised an uncaught
exception, so a caller that trusts only the process status - or only the printed
summary - can report a crashed suite as a pass. This runner therefore requires
both: the Blender process exits 0 **and** the captured output carries exactly
one well-formed success summary. It fails when the summary is missing,
duplicated, contradictory, malformed or reports failures, and it fails on any
nonzero process exit even when a green summary was printed first.

Headless execution is not optional. Every launch carries ``-b
--factory-startup`` and ``--python-exit-code 1``, and ``--blender-arg`` only
*adds* Blender options after that base. A user flag that names one of the
runner's own options (``-b``/``--background``/``--factory-startup``,
``--python``/``-P``/``--python-text``/``--python-expr``/``--python-console``,
``--python-exit-code``, or a bare ``--``) is refused with exit 2 before Blender
is started: replacing them would launch the UI and wait for the timeout, or
silently drop the exit-status contract.

Arguments are matched one element at a time, not as parsed option/value pairs:
``--blender-arg=--some-opt=--python`` keeps ``--python`` as that option's value
and forwards it, while ``--blender-arg=--some-opt --blender-arg=--python``
passes ``--python`` as its own element and is refused.

The exit-status semantics are measured against Blender 5.2
(`logs/01-blender-exit-semantics.txt` in the F2 fix evidence): a clean script
exits 0 with or without the flag, an uncaught exception exits 0 without it and
1 with it, and ``sys.exit(N)`` / ``os._exit(N)`` exit N either way.

    python scripts/run_blender_suite.py scripts/test_multi_object_pipeline.py
    python scripts/run_blender_suite.py --exit-code 0 --output captured.log
    python scripts/run_blender_suite.py scripts/test_uv_packing.py --log run.log
    python scripts/run_blender_suite.py scripts/test_uv_packing.py --blender-arg=--debug-python

Evidence written with ``--log`` always records ``command``, ``cwd``, ``exit``,
``duration_ms`` and ``summary``, then the full captured output. ``exit`` is
numeric only when Blender ran; ``refused``, ``not started`` and ``timeout``
describe runs that produced no status, and a refused argument writes
``command: (not launched)``. ``duration_ms`` is always the measured wall time
from runner start to the point the runner stopped, so on a refusal it times the
validation, not a suite run. On a replay it times reading the captured output,
which happens before that output is evaluated. A replay never launches Blender
and never reuses a previous process duration.

Exit codes: 0 only for a verified pass; 1 for a summary failure or a suite
process that did not exit 0; 2 when the runner could not start, refused an
argument that would override mandatory behaviour, or the requested evidence
could not be written; 3 for a timeout. A timeout, an abnormal process exit, a
refused argument, a missing Blender executable and an unwritable log all fail:
none of them may be reported as PASS.
"""

import argparse
import pathlib
import re
import subprocess
import sys
import time

DEFAULT_BLENDER = r"C:/Program Files/Blender Foundation/Blender 5.2/blender.exe"
HEADLESS_ARGS = ["-b", "--factory-startup"]

#: Blender options the runner owns. A user flag naming one of these would drop
#: mandatory headless execution, replace the enforced exit status or hijack the
#: suite script, so it is refused before Blender is started. Values are the
#: operator-facing reason; the key is the option name up to any ``=``.
MANDATORY_ARGS = {
    "-b": "headless background mode is mandatory for this suite runner",
    "--background": "headless background mode is mandatory for this suite runner",
    "--factory-startup": "deterministic factory startup is mandatory for this runner",
    "-P": "the runner supplies the suite script itself",
    "--python": "the runner supplies the suite script itself",
    "--python-text": "the runner supplies the suite script itself",
    "--python-expr": "the runner supplies the suite script itself",
    "--python-console": "the runner supplies the suite script itself",
    "--python-exit-code": "the runner enforces --python-exit-code 1",
    "--": ("everything after it would become script arguments, including "
           "the runner's own flags"),
}
SUMMARY = re.compile(
    r"^(?P<label>[A-Za-z0-9 _-]+): (?P<checks>\d+) checks, (?P<failed>\d+) failed$",
    re.MULTILINE,
)


def validate_launcher_args(launcher_args):
    """A diagnostic for the first user argument that would override the runner.

    Returns None when every element is a legitimate extra Blender option.

    Matching is per argument element by option name, not per parsed option/value
    pair, and that is deliberately deterministic:

    * ``--some-opt=--python`` keeps ``--python`` attached to ``--some-opt``, so
      it is that option's value and is accepted and forwarded unchanged;
    * ``--some-opt --python`` passes ``--python`` as its own element, so it is
      read as the runner's own option and refused.

    A separate-form value that merely looks like a reserved name is therefore
    refused instead of forwarded; use the ``=`` form when a value really has to
    equal a reserved name. Values are otherwise never inspected, so ordinary
    pairs such as ``--threads 4`` reach Blender untouched.
    """
    for arg in launcher_args or []:
        # Element-level matching: only the piece before '=' is a name, and a
        # value attached with '=' never becomes an element of its own.
        if not isinstance(arg, str):
            # argparse folds `--blender-arg=--` into [[]], and a bare separator
            # is never a Blender option: it would end the runner's own flags.
            return ("--blender-arg cannot pass a bare '--': everything after it "
                    "would become script arguments, including the runner's own "
                    "flags")
        name = arg.split("=", 1)[0]
        reason = MANDATORY_ARGS.get(name)
        if reason is not None:
            return "--blender-arg cannot pass %s: %s" % (name, reason)
    return None


def build_command(blender, suite, launcher_args=None):
    """The exact Blender vector: mandatory headless base first, suite last.

    Blender's path stays one argv element. ``-b --factory-startup`` is always
    the headless base and ``--python-exit-code 1`` is always present before
    ``--python``, so no user flag can remove them; extras given with
    ``--blender-arg`` are appended after the base in their original order and
    keep their own values. A flag the runner owns raises ValueError, so no
    caller can build a command that would launch Blender's UI, drop the
    exit-status contract or hand the suite script to something else.
    """
    extras = list(launcher_args or [])
    problem = validate_launcher_args(extras)
    if problem:
        raise ValueError(problem)
    return ([str(blender)] + HEADLESS_ARGS + extras
            + ["--python-exit-code", "1", "--python", str(suite)])


def run(blender, suite, timeout, launcher_args=None):
    return subprocess.run(
        build_command(blender, suite, launcher_args),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )


def evaluate(exit_code, output, expected_checks=None):
    """(passed, detail) for one captured suite run."""
    text = (output or "").replace("\r\n", "\n")
    if exit_code != 0:
        return False, ("the suite exited %s - a green summary cannot override "
                       "a failed process" % (exit_code,))
    matches = list(SUMMARY.finditer(text))
    if not matches:
        return False, ("the suite exited 0 without a success summary - a crashed "
                       "or truncated run is not a pass")
    if len(matches) > 1:
        # One suite run prints one summary. More than one means a partial run, a
        # retry loop or a stale line in the captured output; a later green line
        # must not overwrite an earlier failure.
        seen = ", ".join(match.group(0) for match in matches[:4])
        return False, "the output carries %d summaries (%s)" % (len(matches), seen)
    summary = matches[0]
    checks = int(summary.group("checks"))
    failed = int(summary.group("failed"))
    if failed:
        return False, "%d of %d checks failed" % (failed, checks)
    if checks <= 0:
        return False, "the suite reported no checks"
    if expected_checks is not None and checks != expected_checks:
        return False, "the suite reported %d checks, expected %d" % (checks, expected_checks)
    return True, "checks=%d failed=0 exit=0" % checks


def write_log(path, command, cwd, exit_code, duration_ms, summary, output):
    """Write the evidence file; return an error string if it cannot be written."""
    if not path:
        return None
    try:
        target = pathlib.Path(path)
        if str(target.parent) not in ("", "."):
            target.parent.mkdir(parents=True, exist_ok=True)
        with open(target, "w", encoding="utf-8", errors="replace") as handle:
            handle.write("command: %s\n" % " ".join(str(part) for part in command))
            handle.write("cwd: %s\n" % cwd)
            handle.write("exit: %s\n" % exit_code)
            handle.write("duration_ms: %s\n" % duration_ms)
            handle.write("summary: %s\n\n" % summary)
            handle.write(output or "")
    except OSError as error:
        return str(error)
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", nargs="?")
    parser.add_argument("--blender", default=DEFAULT_BLENDER)
    parser.add_argument("--blender-arg", action="append", default=None,
                        help="extra Blender flags, appended after the mandatory "
                             "-b --factory-startup; repeatable. Use "
                             "--blender-arg=FLAG for a flag that begins with a "
                             "dash. Flags the runner owns (-b/--background/"
                             "--factory-startup/--python/--python-exit-code/--"
                             ") are refused",
                        metavar="FLAG")
    parser.add_argument("--timeout", type=int, default=2400)
    parser.add_argument("--expect-checks", type=int)
    parser.add_argument("--exit-code", type=int,
                        help="evaluate a captured run instead of starting Blender")
    parser.add_argument("--output", help="captured output for --exit-code")
    parser.add_argument("--log", help="write the command, cwd, exit, duration and "
                                     "full output here (required evidence)")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args(argv)

    command = []
    cwd = str(pathlib.Path.cwd())
    duration_ms = None
    started = time.monotonic()
    if args.suite is None:
        if args.exit_code is None:
            parser.error("give a suite or --exit-code")
        code = args.exit_code
        command = ["(captured run)", "exit", str(code)]
        if args.output:
            try:
                output = pathlib.Path(args.output).read_text(encoding="utf-8",
                                                             errors="replace")
            except OSError as error:
                message = ("the captured output %s is missing or unreadable (%s); "
                           "a run with no evidence is not a pass"
                           % (args.output, error))
                print("RESULT: FAIL (%s)" % message)
                return 2
        else:
            output = ""
        # A replay is still a real operation: measure reading the captured
        # output; evaluating it happens after this point and is not part of the
        # measurement. It never reuses a Blender duration and launches nothing.
        duration_ms = int((time.monotonic() - started) * 1000)
    else:
        problem = validate_launcher_args(args.blender_arg)
        if problem:
            # Fail before spawning anything: a refused argument must not become
            # a UI launch that only the timeout can stop. The duration is the
            # measured time spent reaching the refusal, not a suite runtime.
            duration_ms = int((time.monotonic() - started) * 1000)
            print("RESULT: FAIL (%s)" % problem)
            write_log(args.log, ["(not launched)"], cwd, "refused",
                      duration_ms, problem, "")
            return 2
        command = build_command(args.blender, args.suite, args.blender_arg)
        try:
            proc = run(args.blender, args.suite, args.timeout, args.blender_arg)
        except subprocess.TimeoutExpired as expired:
            output = _decode(expired.stdout) + _decode(expired.stderr)
            duration_ms = int((time.monotonic() - started) * 1000)
            if args.verbose or output:
                print(output[-6000:])
            problem = write_log(args.log, command, cwd, "timeout", duration_ms,
                                "no summary (timed out)", output)
            if problem:
                print("RESULT: FAIL (timed out and the log could not be written: %s)"
                      % problem)
                return 2
            print("RESULT: FAIL (the suite did not finish within %d s)"
                  % args.timeout)
            return 3
        except FileNotFoundError as error:
            duration_ms = int((time.monotonic() - started) * 1000)
            print("RESULT: FAIL (cannot launch %s: %s)" % (args.blender, error))
            write_log(args.log, command, cwd, "not started", duration_ms,
                      "no summary (runner missing)", str(error))
            return 2
        except OSError as error:
            duration_ms = int((time.monotonic() - started) * 1000)
            print("RESULT: FAIL (cannot launch %s: %s)" % (args.blender, error))
            write_log(args.log, command, cwd, "not started", duration_ms,
                      "no summary (runner missing)", str(error))
            return 2
        code = proc.returncode
        output = (proc.stdout or "") + (proc.stderr or "")
        duration_ms = int((time.monotonic() - started) * 1000)

    passed, detail = evaluate(code, output, args.expect_checks)
    if args.verbose or not passed:
        print(output[-6000:])
    else:
        match = list(SUMMARY.finditer((output or "").replace("\r\n", "\n")))
        if match:
            print(match[-1].group(0))
    problem = write_log(args.log, command, cwd, code, duration_ms, detail, output)
    if problem:
        print("RESULT: FAIL (the evidence log %s could not be written: %s)"
              % (args.log, problem))
        return 2
    print("RESULT: %s (%s)" % ("PASS" if passed else "FAIL", detail))
    return 0 if passed else 1


def _decode(value):
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", "replace")
    return value


if __name__ == "__main__":
    sys.exit(main())
