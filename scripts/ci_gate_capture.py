#!/usr/bin/env python3
"""Run one CI gate, tee its output into `ci-logs/`, and keep its exit status.

    python scripts/ci_gate_capture.py --gate "Shared contract parity" -- \
        python scripts/check_parity.py

A gate that fails in Actions prints into the job console, and that console is
the only place its diagnostic lives: the job itself cannot read its own log back.
This wrapper makes the evidence a file, so the failure-report upload can attach
it: the child's output is streamed to the console and written to
`ci-logs/<slug>.log`, and its exit status is recorded in
`ci-logs/gates/<slug>.status` for `scripts/ci_gate_summary.py`.

The exit status is never changed:

* the child's own status is this process's status;
* a child that cannot be started is `127` (the POSIX "command not found"
  convention), with the launch error printed;
* a gate whose evidence cannot be written is `2` even when the child passed,
  because a gate that lost its evidence is not a pass -- the same rule
  `scripts/ci_rust_verify.py` applies to its `--log-file`.

Nothing else is recorded: no environment, no credentials, no runner metadata.
The log holds the gate name, the exact argv, the working directory, the child's
combined output, its exit status and the duration.

Run: python scripts/ci_gate_capture.py --gate NAME [--log PATH] [--status-dir DIR] -- CMD...
"""

from __future__ import annotations

import os
import pathlib
import shutil
import subprocess
import sys
import time

from ci_gate_summary import DEFAULT_LOG_DIR, DEFAULT_STATUS_DIR, slug

HEADER_FIELD = ("gate", "command", "cwd")
EXIT_LAUNCH_FAILED = 127
EXIT_EVIDENCE_MISSING = 2


def split(argv: list[str]) -> tuple[list[str], list[str]]:
    """Split our own options from the child command at the first bare `--`."""
    if "--" not in argv:
        return argv, []
    index = argv.index("--")
    return argv[:index], argv[index + 1:]


def take(options: list[str], flag: str) -> str | None:
    """Read `--flag VALUE` from our options; the last occurrence wins."""
    value = None
    for index, item in enumerate(options):
        if item == flag and index + 1 < len(options):
            value = options[index + 1]
        elif item.startswith(flag + "="):
            value = item.split("=", 1)[1]
    return value


def launch(command: list[str]) -> list[str]:
    """The argv to start: resolve PATH, and wrap a Windows batch shim.

    `subprocess` does not apply PATHEXT, so `npm` on Windows -- which is
    `npm.cmd`, not an executable -- is not found and cannot be started directly;
    and a batch file needs `cmd.exe` even when it is found. Both failures would
    surface as a gate that never ran, which is exactly the silent failure this
    wrapper exists to prevent.
    """
    resolved = command[0]
    if not os.path.dirname(resolved):
        resolved = shutil.which(command[0]) or resolved
    if os.name == "nt" and resolved.lower().endswith((".cmd", ".bat")):
        # The name is handed to cmd unresolved on purpose: cmd applies PATHEXT
        # itself, whereas a resolved path such as
        # `C:\Program Files\nodejs\npm.CMD` has to be quoted, and a quoted first
        # token under `/c` is what cmd strips and then fails to find.
        shell = os.environ.get("COMSPEC", "cmd.exe")
        return [shell, "/d", "/c", subprocess.list2cmdline(command)]
    return [resolved] + command[1:]


def write_status(directory: pathlib.Path, path_slug: str, gate: str, exit_code: int,
                 log: str) -> str | None:
    """Record `gate<TAB>exit<TAB>log`; return an error string when it cannot."""
    try:
        directory.mkdir(parents=True, exist_ok=True)
        target = directory / (path_slug + ".status")
        with open(target, "w", encoding="utf-8", newline="\n") as handle:
            handle.write("%s\t%d\t%s\n" % (gate, exit_code, log))
    except OSError as error:
        return str(error)
    return None


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    options, command = split(argv)
    gate = take(options, "--gate")
    if not gate or not command:
        print("USAGE: python scripts/ci_gate_capture.py --gate NAME [--log PATH] -- CMD...")
        return EXIT_EVIDENCE_MISSING

    path_slug = slug(gate)
    log_arg = take(options, "--log") or "%s/%s.log" % (DEFAULT_LOG_DIR, path_slug)
    status_dir = pathlib.Path(take(options, "--status-dir") or DEFAULT_STATUS_DIR)
    log_path = pathlib.Path(log_arg)
    cwd = pathlib.Path.cwd()

    header = ["gate: %s" % gate, "command: %s" % " ".join(command), "cwd: %s" % cwd]
    started = time.monotonic()
    lines: list[str] = []
    exit_code: int
    note = None

    try:
        process = subprocess.Popen(
            launch(command), stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, encoding="utf-8", errors="replace", bufsize=1,
        )
    except OSError as error:
        exit_code = EXIT_LAUNCH_FAILED
        note = "the gate command could not be started: %s" % error
        lines.append(note)
        print(note)
    else:
        assert process.stdout is not None
        for line in process.stdout:
            line = line.rstrip("\r\n")
            lines.append(line)
            print(line, flush=True)
        process.stdout.close()
        exit_code = process.wait()

    duration_ms = int((time.monotonic() - started) * 1000)
    footer = ["", "exit: %d" % exit_code, "duration_ms: %d" % duration_ms]
    if note:
        footer.append("status: %s" % note)

    try:
        if log_path.parent != pathlib.Path("."):
            log_path.parent.mkdir(parents=True, exist_ok=True)
        with open(log_path, "w", encoding="utf-8", errors="replace", newline="\n") as handle:
            handle.write("\n".join(header + lines + footer) + "\n")
    except OSError as error:
        print("GATE EVIDENCE MISSING: %s could not be written (%s); a gate without "
              "its log is not a pass" % (log_path, error), file=sys.stderr)
        # The status records what this gate's result now is, not what the child
        # happened to return: exiting 2 while recording the child's 0 would make
        # the summary show a failed gate as passed.
        write_status(status_dir, path_slug, gate, EXIT_EVIDENCE_MISSING, log_arg)
        return EXIT_EVIDENCE_MISSING

    problem = write_status(status_dir, path_slug, gate, exit_code, log_arg)
    if problem:
        print("GATE EVIDENCE MISSING: the status file for %r could not be written "
              "(%s); the gate summary cannot attribute this gate" % (gate, problem),
              file=sys.stderr)
        return EXIT_EVIDENCE_MISSING

    print("gate %r exit=%d log=%s" % (gate, exit_code, log_arg))
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
