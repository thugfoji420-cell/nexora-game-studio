#!/usr/bin/env python3
"""Focused regression tests for the Rust gate's failure diagnostics and for the
hardening step's path base.

Two findings are guarded here.

1. The Rust gate used to report a non-zero cargo exit as
   `RUST GATE FAILED: 0 test(s) failed` whenever the parsed summary happened to
   contain no failing test. That merges a build/infrastructure failure with a
   test failure and tells the reader something false. The gate must now keep the
   three cases apart:

   * failing tests reported by a valid summary -> the test count, with cargo's
     exit code;
   * a non-zero exit with no failing test in the summary -> "the gate command
     failed (cargo exit N)", described as a build/infrastructure failure;
   * cargo missing or the command unable to start -> its own launch diagnostic.

   Every branch still exits non-zero; nothing here can turn a failed command into
   a pass.

2. The hardening step mixed two path bases: `New-Item`/`Test-Path` resolve
   relative paths against PowerShell's `$PWD` while `[System.IO.*]` calls resolve
   them against `[Environment]::CurrentDirectory`, which PowerShell does not keep
   in sync. The step now derives one base from `(Get-Location).ProviderPath` and
   passes absolute paths to the .NET calls, so the archive lands where the
   upload step's workspace-relative `path:` looks for it.

The gate cases drive `scripts/ci_rust_verify.py` itself (a fake cargo supplies
the exit status and the summary text); the path cases drive the real
`Suite runner hardening contract` block extracted from `.github/workflows/ci.yml`,
with the product command token as the only substitution. No production logic is
copied into this file.

    python scripts/test_ci_rust_verify_gate.py
"""

from __future__ import annotations

import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
GATE = ROOT / "scripts" / "ci_rust_verify.py"
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"

STEP_ID = "suite-hardening"
PRODUCT_COMMAND = "python scripts/test_suite_runner_hardening.py"
UPLOAD_PATH = "ci-logs/suite-runner-hardening.log"
INTEGRATION_FLOOR = "--min-passed 13"

CHECKS: list[tuple[str, bool, str]] = []


class GateError(RuntimeError):
    pass


def check(name: str, ok: bool, detail: str = "") -> bool:
    CHECKS.append((name, bool(ok), detail))
    return bool(ok)


def tail(text: str, lines: int = 3) -> str:
    return " / ".join(text.strip().splitlines()[-lines:])


FAKE_CARGO = '''\
import os, sys

passed = int(os.environ.get("GATE_PASSED", "5"))
failed = int(os.environ.get("GATE_FAILED", "0"))
exit_code = int(os.environ.get("GATE_EXIT", "0"))
mode = os.environ.get("GATE_MODE", "summary")

sys.stdout.write("   Compiling nexora-game-studio\\n")
if mode == "nosummary":
    sys.stdout.write("error[E0425]: cannot find value `nope` in this scope\\n")
    sys.exit(exit_code)
if mode == "nonok":
    sys.stdout.write("running 5 tests\\n")
    sys.stdout.write("test result: FAILED. 5 passed; 0 failed; 1 ignored; 0 measured; "
                     "0 filtered out; finished in 0.02s\\n")
    sys.exit(exit_code)
for index in range(failed):
    sys.stdout.write("test case_%d ... FAILED\\n" % index)
sys.stdout.write("test result: %s. %d passed; %d failed; 1 ignored; 0 measured; "
                 "0 filtered out; finished in 0.02s\\n"
                 % ("ok" if failed == 0 else "FAILED", passed, failed))
sys.exit(exit_code)
'''


def run_gate(script: pathlib.Path, args: list[str], env_extra: dict[str, str] | None = None,
             fake: pathlib.Path | None = None) -> tuple[int, str]:
    """Run the real gate. `fake` becomes the cargo the gate drives."""
    command = [sys.executable, str(script)]
    if fake is not None:
        command += ["--cargo", sys.executable, "--cargo-arg", str(fake)]
    command += args
    env = dict(os.environ)
    env.update(env_extra or {})
    completed = subprocess.run(command, cwd=ROOT, capture_output=True, text=True,
                               encoding="utf-8", errors="replace", env=env)
    return completed.returncode, (completed.stdout or "") + (completed.stderr or "")


def run_case(fake: pathlib.Path, args: list[str], **case: str) -> tuple[int, str]:
    return run_gate(GATE, args, env_extra={key.upper(): str(value) for key, value in case.items()},
                    fake=fake)


# --------------------------------------------------------------------------- #
# workflow block extraction (the production step, not a copy of it)
# --------------------------------------------------------------------------- #

def step_run(workflow: str, step_id: str) -> str:
    lines = workflow.splitlines()
    target = None
    for index, line in enumerate(lines):
        if line.strip() == "id: " + step_id:
            target = index
            break
    if target is None:
        raise GateError("no step carries `id: %s`" % step_id)
    field_indent = len(lines[target]) - len(lines[target].lstrip())

    start = None
    for index in range(target, -1, -1):
        stripped = lines[index].lstrip()
        indent = len(lines[index]) - len(stripped)
        if stripped.startswith("- ") and indent < field_indent:
            start = index
            break
    if start is None:
        raise GateError("no step opening line above `id: %s`" % step_id)

    step_indent = len(lines[start]) - len(lines[start].lstrip())
    end = len(lines)
    for index in range(start + 1, len(lines)):
        stripped = lines[index].lstrip()
        if not stripped:
            continue
        if len(lines[index]) - len(stripped) <= step_indent and stripped.startswith("- "):
            end = index
            break

    for index in range(start, end):
        if lines[index].strip() != "run: |":
            continue
        run_indent = len(lines[index]) - len(lines[index].lstrip())
        body: list[str] = []
        for line in lines[index + 1:end]:
            if line.strip() and len(line) - len(line.lstrip()) <= run_indent:
                break
            body.append(line)
        while body and not body[-1].strip():
            body.pop()
        widths = [len(line) - len(line.lstrip()) for line in body if line.strip()]
        if not widths:
            raise GateError("step `%s` has an empty run block" % step_id)
        cut = min(widths)
        return "\n".join(line[cut:] if line.strip() else "" for line in body) + "\n"
    raise GateError("step `%s` has no `run: |` block" % step_id)


def statements(block: str) -> list[str]:
    """Executable lines: comments and blank lines removed."""
    return [line for line in block.splitlines()
            if line.strip() and not line.lstrip().startswith("#")]


def absolute_path_contract(block: str) -> tuple[bool, str]:
    """Every .NET path call must receive a variable derived from one base."""
    lines = statements(block)
    bases = [line for line in lines if line.strip().startswith("$logDir = ")]
    logs = [line for line in lines if re.match(r"\s*\$log = ", line)]
    creates = [line for line in lines if "CreateDirectory(" in line]
    writes = [line for line in lines if "WriteAllLines(" in line]
    problems = []
    if len(bases) != 1 or "ProviderPath" not in bases[0]:
        problems.append("logDir base: %r" % (bases,))
    if len(logs) != 1 or "$logDir" not in logs[0]:
        problems.append("log path: %r" % (logs,))
    if len(creates) != 1 or "CreateDirectory($logDir)" not in creates[0]:
        problems.append("create: %r" % (creates,))
    if len(writes) != 1 or "WriteAllLines($log," not in writes[0]:
        problems.append("write: %r" % (writes,))
    for line in creates + writes:
        if re.search(r"""CreateDirectory\(\s*['"]|WriteAllLines\(\s*['"]""", line):
            problems.append("relative literal reaches a .NET call: %s" % line.strip())
    return (not problems, "; ".join(problems) or "one explicit base")


def run_block(block: str, cwd: pathlib.Path, prelude: str = "",
              extra_env: dict[str, str] | None = None) -> tuple[int, str, str, pathlib.Path | None]:
    fixture = cwd / "fixture.py"
    fixture.write_text("print('suite ok')\n", encoding="utf-8")
    body = block.replace(PRODUCT_COMMAND, 'python "%s"' % fixture.as_posix())
    if body == block:
        raise GateError("the product command token was not found in the block")
    script = cwd / "step.ps1"
    script.write_text(prelude + body, encoding="utf-8")
    env = dict(os.environ)
    env.pop("GITHUB_WORKSPACE", None)
    env.update(extra_env or {})
    completed = subprocess.run(["pwsh", "-NoProfile", "-File", str(script)], cwd=str(cwd),
                               capture_output=True, text=True, encoding="utf-8",
                               errors="replace", env=env)
    log = cwd / "ci-logs" / "suite-runner-hardening.log"
    return completed.returncode, completed.stdout, completed.stderr, (log if log.is_file() else None)


# --------------------------------------------------------------------------- #
# checks
# --------------------------------------------------------------------------- #

def gate_checks(root: pathlib.Path, fake: pathlib.Path) -> None:
    exit_code, output = run_case(fake, ["--min-passed", "5"],
                                 gate_exit="7", gate_passed="5", gate_failed="0")
    check(
        "a non-zero cargo exit with a clean summary reports the command failure",
        exit_code == 1 and "the gate command failed (cargo exit 7)" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )
    check(
        "a non-zero cargo exit with a clean summary is not reported as a test failure",
        "0 test(s) failed" not in output and "infrastructure failure" in output,
        tail(output),
    )

    exit_code, output = run_case(fake, ["--min-passed", "5"],
                                 gate_exit="42", gate_passed="5", gate_failed="0")
    check(
        "the exact cargo exit code is carried into the diagnosis",
        exit_code == 1 and "cargo exit 42" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_case(fake, ["--min-passed", "5"],
                                 gate_exit="101", gate_passed="4", gate_failed="1")
    check(
        "a valid summary with failing tests reports the test count",
        exit_code == 1 and "1 test(s) failed (cargo exit 101)" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )
    check(
        "a real test failure is not described as an infrastructure failure",
        "infrastructure failure" not in output and "case_0" in output,
        tail(output),
    )

    exit_code, output = run_case(fake, ["--min-passed", "5"],
                                 gate_exit="0", gate_passed="5", gate_failed="0",
                                 gate_mode="nonok")
    check(
        "a non-ok summary with no counted failure is refused, without a false count",
        exit_code == 1 and "reported a non-ok result (FAILED)" in output
        and "0 test(s) failed" not in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_case(fake, ["--min-passed", "6"],
                                 gate_exit="0", gate_passed="5", gate_failed="0")
    check(
        "a clean run below the floor still fails the gate",
        exit_code == 1 and "below the 6 floor" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_case(fake, ["--min-passed", "13"],
                                 gate_exit="0", gate_passed="13", gate_failed="0")
    check(
        "a clean run at the floor passes at exit 0",
        exit_code == 0 and "RUST GATE OK: 13 tests passed" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_case(fake, ["--min-passed", "5"],
                                 gate_exit="101", gate_mode="nosummary")
    check(
        "a failed command with no summary reports the exit code, not a test count",
        exit_code == 1 and "no test summary" in output and "cargo exit 101" in output
        and "0 test(s) failed" not in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_gate(GATE, ["--min-passed", "5"], env_extra={"PATH": ""}, fake=None)
    check(
        "a missing cargo is its own diagnosis and never a pass",
        exit_code == 2 and "cargo is not on PATH" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    missing = root / "no-such-cargo-here"
    exit_code, output = run_gate(GATE, ["--cargo", str(missing), "--min-passed", "5"])
    check(
        "a command that cannot start is its own diagnosis and never a pass",
        exit_code == 2 and "could not run" in output and "test(s) failed" not in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_case(fake, ["--min-passed", "5"],
                                 gate_exit="0", gate_passed="0", gate_failed="0")
    check(
        "zero executed tests are refused without --allow-zero",
        exit_code == 1 and "0 tests executed" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )

    exit_code, output = run_case(fake, ["--doc", "--min-passed", "0", "--allow-zero"],
                                 gate_exit="0", gate_passed="0", gate_failed="0")
    check(
        "the documented zero-doc-test exception still passes",
        exit_code == 0 and "explicit zero-test exception accepted" in output,
        "exit=%s %s" % (exit_code, tail(output)),
    )


def mutation_copy(root: pathlib.Path, name: str, source: str) -> pathlib.Path:
    """A standalone copy of the gate with `src-tauri` beside it.

    The gate resolves its own root from `__file__` and runs cargo with
    `cwd=<root>/src-tauri`, so a copy without that sibling would fail as a launch
    error rather than exercising the branch under test.
    """
    home = root / name
    (home / "scripts").mkdir(parents=True, exist_ok=True)
    (home / "src-tauri").mkdir(exist_ok=True)
    target = home / "scripts" / "ci_rust_verify.py"
    target.write_text(source, encoding="utf-8")
    return target


def mutation_checks(root: pathlib.Path, fake: pathlib.Path, source: str) -> None:
    """Prove the checks above reject the previous behaviour."""
    misleading = 'print("RUST GATE FAILED: the gate command failed (cargo exit %d)" % completed.returncode)'
    restored = 'print("RUST GATE FAILED: %d test(s) failed" % failed)'
    mutated = source.replace(misleading, restored, 1)
    applied = mutated != source
    target = mutation_copy(root, "mutated_message", mutated)
    exit_code, output = run_gate(target, ["--min-passed", "5"], fake=fake,
                                 env_extra={"GATE_EXIT": "7", "GATE_PASSED": "5",
                                            "GATE_FAILED": "0"})
    check(
        "the message check rejects the old count-only wording",
        applied and exit_code == 1 and "0 test(s) failed" in output,
        "applied=%s exit=%s %s" % (applied, exit_code, tail(output)),
    )

    disabled = source.replace("    if completed.returncode != 0:\n", "    if False:\n", 1)
    applied = disabled != source
    target = mutation_copy(root, "mutated_exit", disabled)
    exit_code, output = run_gate(target, ["--min-passed", "5"], fake=fake,
                                 env_extra={"GATE_EXIT": "7", "GATE_PASSED": "5",
                                            "GATE_FAILED": "0"})
    check(
        "the exit check rejects a gate that lets a failed command pass",
        applied and exit_code == 0,
        "applied=%s exit=%s %s" % (applied, exit_code, tail(output)),
    )


def path_checks(root: pathlib.Path, block: str, workflow: str) -> None:
    ok, detail = absolute_path_contract(block)
    check("the step derives one explicit path base from its working directory", ok, detail)

    upload = re.findall(r"path:\s*(\S*ci-logs\S*)", workflow)
    lines = statements(block)
    log_dir = [line for line in lines if line.strip().startswith("$logDir = ")]
    log_line = [line for line in lines if re.match(r"\s*\$log = ", line)]
    names = (log_dir[0].strip().rsplit("'", 2)[1], log_line[0].strip().rsplit("'", 2)[1])
    check(
        "the archive path still matches the upload step's workspace-relative path",
        UPLOAD_PATH in upload and "%s/%s" % names == UPLOAD_PATH,
        "upload=%r names=%r" % (upload, names),
    )

    spaced = root / "work dir with spaces"
    spaced.mkdir(parents=True)
    exit_code, stdout, stderr, log = run_block(block, spaced)
    check(
        "the archive is written under the step's own directory, which may contain spaces",
        exit_code == 0 and log is not None and "suite ok" in log.read_text(encoding="utf-8"),
        "exit=%s log=%r stderr=%r" % (exit_code, log, stderr[:120]),
    )
    check(
        "the archive lands at the absolute path the upload step names, spaces intact",
        log is not None and log.as_posix() == (spaced / UPLOAD_PATH).as_posix()
        and " " in log.as_posix(),
        str(log),
    )

    # The failure this fix removes: [Environment]::CurrentDirectory disagreeing
    # with $PWD. The block must follow $PWD.
    desynced = root / "desync dir"
    desynced.mkdir(parents=True)
    another = root / "process cwd elsewhere"
    another.mkdir(parents=True)
    exit_code, stdout, stderr, log = run_block(
        block, desynced,
        prelude="[Environment]::CurrentDirectory = '%s'\n" % another.as_posix().replace("'", "''"),
    )
    check(
        "the archive follows the step's directory, not [Environment]::CurrentDirectory",
        exit_code == 0 and log is not None and not (another / "ci-logs").exists(),
        "exit=%s log=%r stray=%s" % (exit_code, log, (another / "ci-logs").exists()),
    )

    relative = (block
                .replace("[System.IO.Directory]::CreateDirectory($logDir)",
                         "[System.IO.Directory]::CreateDirectory('ci-logs')")
                .replace("[System.IO.File]::WriteAllLines($log,",
                         "[System.IO.File]::WriteAllLines('ci-logs/suite-runner-hardening.log',"))
    check("the path mutation applies to the real block", relative != block,
          "the mutation target was not found")
    ok, detail = absolute_path_contract(relative)
    check("the structural path check rejects the old relative form", not ok, detail)

    mutated_dir = root / "mutated dir"
    mutated_dir.mkdir(parents=True)
    stray = root / "mutated elsewhere"
    stray.mkdir(parents=True)
    exit_code, stdout, stderr, log = run_block(
        relative, mutated_dir,
        prelude="[Environment]::CurrentDirectory = '%s'\n" % stray.as_posix().replace("'", "''"),
    )
    check(
        "the behavioural path check rejects the old relative form",
        exit_code == 0 and log is None and (stray / "ci-logs").exists(),
        "exit=%s log=%r stray=%s" % (exit_code, log, (stray / "ci-logs").exists()),
    )

    check(
        "the integration floor is still 13",
        INTEGRATION_FLOOR in workflow,
        "found: %r" % re.findall(r"--min-passed \d+", workflow),
    )
    integration = workflow.split("name: Rust integration tests (manifest-patched)", 1)
    note = integration[0].splitlines()[-10:] if len(integration) == 2 else []
    check(
        "the zero-margin nature of the floor is documented beside it",
        any("zero margin" in line for line in note)
        and any(INTEGRATION_FLOOR in line for line in note + integration[1].splitlines()[:3]),
        "no zero-margin note above the integration step",
    )


def main() -> int:
    if not shutil.which("pwsh"):
        print("FAIL  pwsh is not on PATH, so the workflow block cannot be executed")
        return 1
    if not GATE.is_file():
        print("FAIL  %s is missing" % GATE)
        return 1

    workflow = WORKFLOW.read_text(encoding="utf-8")
    source = GATE.read_text(encoding="utf-8")
    root = pathlib.Path(tempfile.mkdtemp(prefix="ci-rust-gate-"))
    try:
        fake = root / "fake_cargo.py"
        fake.write_text(FAKE_CARGO, encoding="utf-8")
        gate_checks(root, fake)
        mutation_checks(root, fake, source)
        path_checks(root, step_run(workflow, STEP_ID), workflow)
    except GateError as error:
        print("FAIL  %s" % error)
        return 1
    finally:
        shutil.rmtree(root, ignore_errors=True)

    failed = [name for name, ok, _ in CHECKS if not ok]
    for name, ok, detail in CHECKS:
        print("%s  %s%s" % ("PASS" if ok else "FAIL", name,
                           "" if ok or not detail else "\n      " + detail))
    print("\nci gate diagnostics: %d checks, %d failed" % (len(CHECKS), len(failed)))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
