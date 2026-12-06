#!/usr/bin/env python3
"""Contract tests for the Delivery evidence gate's 16 sub-gates.

The gate used to be sixteen bare `python ...` lines in one `run: |` block. The
hosted pwsh wrapper decides the step's status from the last native command it
ran, and `$ErrorActionPreference` does not act on native exit codes, so a failing
sub-gate in the middle of that block was invisible as soon as a later one
passed: fifteen checks could fail green.

The block now runs every sub-gate through `scripts/ci_gate_capture.py` and reads
`$LASTEXITCODE` on the next statement. These checks drive **the real block from
`.github/workflows/ci.yml`** -- not a copy of its logic -- under pwsh with a
simulated sub-gate runner, because the failure being fixed only reproduces when
an early sub-gate fails and a later one succeeds:

* all sixteen pass -> the step passes;
* the first / a middle / several / the last sub-gate fails -> the step fails,
  the failing names are reported in order, and the first failure is preserved;
* a sub-gate that cannot launch, and one whose log cannot be written, also fail
  the step;
* in every failing case all sixteen are still attempted, so one failure cannot
  hide the other fifteen.

The structural checks pin the things a simulation cannot: the exact 16 gate
names in order, the filter and `--min-passed` floor each one keeps, the capture
wrapper around each, the exit-status read immediately after each invocation, and
the single aggregation that maps "any failure" to a non-zero step.

Run: python scripts/test_ci_delivery_gate.py
"""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
CAPTURE = ROOT / "scripts" / "ci_gate_capture.py"
STEP_NAME = "Delivery evidence gate"

# The gate's contract, written down here on purpose: dropping, renaming or
# reordering a sub-gate has to fail this test, not slip past it.
EXPECTED = [
    ("publication_gate", "13"),
    ("r4q_adversarial", "9"),
    ("r4r_escape_tests", "13"),
    ("r4r_signature_tests", "11"),
    ("lod0_evidence", "15"),
    ("r4s_tier_tests", "7"),
    ("r4t_delivery_tests", "5"),
    ("r4u_publication_tests", "14"),
    ("r4v_journal_tests", "15"),
    ("r4w_fault_tests", "16"),
    ("r4x_retention_tests", "10"),
    ("r4y_acl_tests", "6"),
    ("r4z_marker_tests", "6"),
    ("r4aa_orphan_tests", "9"),
    ("r4ab_gap_tests", "5"),
]
POLICY_SCAN = "delivery policy scan"

sys.path.insert(0, str(ROOT / "scripts"))
import test_ci_log_archive as archive  # noqa: E402  (the repository's workflow reader)

CHECKS: list[tuple[str, bool, str]] = []

FIXTURE = '''\
import json, os, pathlib, sys
exits = json.loads(os.environ.get("DELIVERY_FAKE_EXITS", "{}"))
name = "delivery policy scan" if "policy-scan" in sys.argv else ""
if not name:
    for index, argument in enumerate(sys.argv):
        if argument == "--filter" and index + 1 < len(sys.argv):
            name = sys.argv[index + 1]
with open("ran.log", "a", encoding="utf-8") as handle:
    handle.write(name + "|" + " ".join(sys.argv[1:]) + "\\n")
print("simulated sub-gate %s" % name)
raise SystemExit(int(exits.get(name, 0)))
'''


def check(name: str, ok: bool, detail: str = "") -> None:
    CHECKS.append((name, bool(ok), detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  [{detail}]" if detail and not ok else ""))


def delivery_block() -> str:
    """The step's literal `run:` block, read from the workflow itself."""
    jobs = archive.parse_jobs(WORKFLOW.read_text(encoding="utf-8"))
    matches = [step for step in jobs.get("evidence-contract", []) if step["name"] == STEP_NAME]
    if len(matches) != 1 or not matches[0]["run"]:
        return ""
    return matches[0]["run"]


def statements(block: str) -> list[str]:
    return [line.strip() for line in block.splitlines()
            if line.strip() and not line.strip().startswith("#")]


def simulated(block: str, fixture: pathlib.Path, interpreter: str,
              inner: str = "python") -> str:
    """The real block with the sub-gate runner replaced by the fixture.

    The capture wrapper stays real: the orchestration under test is the block's,
    and the exit status the block reads is the wrapper's, which is the gate's.
    """
    out = []
    for line in block.splitlines():
        stripped = line.strip()
        if stripped.startswith("python "):
            # A quoted path is a string literal to PowerShell; the call operator
            # is what turns it back into an invocation whose status lands in
            # $LASTEXITCODE.
            line = line.replace("python ", f'& "{interpreter}" ', 1)
        line = line.replace("scripts/ci_gate_capture.py", f'"{CAPTURE}"')
        line = line.replace("scripts/ci_rust_verify.py", f'"{fixture}"')
        line = line.replace("scripts/test_delivery_policy_scan.py", f'"{fixture}" policy-scan')
        # Only the sub-gate's own executable: the outer invocation is already an
        # absolute interpreter by now. A name that does not exist is a real
        # launch failure, unlike a bad script file, which python starts and then
        # rejects with its own exit status.
        line = line.replace(" -- python ", f" -- {inner} ", 1)
        out.append(line)
    return "\n".join(out) + "\n"


def run_block(root: pathlib.Path, block: str, exits: dict[str, int],
              fixture: pathlib.Path, inner: str = "python") -> subprocess.CompletedProcess:
    root.mkdir(parents=True, exist_ok=True)
    script = root / "delivery.ps1"
    script.write_text(simulated(block, fixture, sys.executable, inner),
                      encoding="utf-8", newline="\n")
    env = dict(os.environ)
    env["DELIVERY_FAKE_EXITS"] = json.dumps(exits)
    env["PYTHONIOENCODING"] = "utf-8"
    return subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-File", str(script)],
                          cwd=str(root), capture_output=True, text=True,
                          encoding="utf-8", errors="replace", env=env)


def ran(root: pathlib.Path) -> list[str]:
    log = root / "ran.log"
    if not log.is_file():
        return []
    return [line.split("|", 1)[0] for line in log.read_text(encoding="utf-8").splitlines()]


def statuses(root: pathlib.Path) -> dict[str, int]:
    found: dict[str, int] = {}
    directory = root / "ci-logs" / "gates"
    if not directory.is_dir():
        return found
    for path in sorted(directory.glob("*.status")):
        fields = path.read_text(encoding="utf-8").strip().split("\t")
        if len(fields) == 3:
            found[fields[0]] = int(fields[1])
    return found


def structural(block: str) -> None:
    lines = statements(block)
    named = [line.split('--gate "', 1)[1].split('"', 1)[0]
             for line in lines if "ci_gate_capture.py --gate" in line]
    check("the block declares exactly the 16 sub-gates, in their original order",
          named == [name for name, _ in EXPECTED] + [POLICY_SCAN], str(named))

    commands = [line for line in lines if "ci_gate_capture.py --gate" in line]
    check("every sub-gate keeps its filter and passed-test floor",
          all(f'--filter {name} --min-passed {floor}' in block for name, floor in EXPECTED)
          and all(f'--gate "{name}"' in block for name, _ in EXPECTED),
          str([line for line in commands if "--filter" not in line]))
    check("every sub-gate runs through the capture wrapper",
          all(line.count("-- python ") == 1 for line in commands) and len(commands) == 16,
          str([line for line in commands if "-- python " not in line]))
    check("the policy scan is the sixteenth sub-gate and runs last",
          commands[-1].endswith("-- python scripts/test_delivery_policy_scan.py")
          and f'--gate "{POLICY_SCAN}"' in commands[-1], commands[-1] if commands else "")

    adjacency = []
    for index, line in enumerate(lines):
        if "ci_gate_capture.py --gate" not in line:
            continue
        following = lines[index + 1:index + 3]
        adjacency.append(bool(following)
                         and following[0].startswith("$code = $LASTEXITCODE")
                         and "$ran += 1" in following[0]
                         and len(following) > 1
                         and following[1].startswith("if ($code -ne 0)"))
    check("each sub-gate's exit status is read on the very next statement",
          len(adjacency) == 16 and all(adjacency), f"{sum(adjacency)}/16 adjacent")

    adders = [line for line in lines if "$failed.Add(" in line]
    check("every sub-gate records its own failure entry, in order",
          len(adders) == 16 and all("$failed.Add(" in line for line in adders),
          str(len(adders)))
    check("the failure list preserves order and the first entry",
          "New-Object System.Collections.Generic.List[string]" in block
          and "$failed[0]" in block, "list type or first-failure reference missing")
    check("every failure is reported, not only the first",
          "foreach ($entry in $failed)" in block and "$failed.Count" in block, "")
    check("the step exits non-zero when any sub-gate failed",
          "if ($failed.Count -gt 0)" in block
          and block.count("exit 1") == 1 and block.count("exit 0") == 1,
          f"exit1={block.count('exit 1')} exit0={block.count('exit 0')}")
    check("the pass exit cannot be reached before the aggregation",
          block.index("exit 0") > block.index("if ($failed.Count -gt 0)"), "exit 0 precedes aggregation")
    check("no sub-gate is skipped or short-circuited on an earlier failure",
          "exit 1" not in block.split("if ($failed.Count -gt 0)")[0]
          and "break" not in block and "continue" not in block, "early exit present")
    check("the block does not rely on $ErrorActionPreference for exit codes",
          "$ErrorActionPreference = 'Continue'" in block
          and "$LASTEXITCODE" in block, "missing explicit exit-code contract")


def behavioural(block: str, base: pathlib.Path) -> None:
    fixture = base / "fixture_runner.py"
    fixture.write_text(FIXTURE, encoding="utf-8", newline="\n")
    names = [name for name, _ in EXPECTED] + [POLICY_SCAN]

    def case(label: str, exits: dict[str, int], *, inner: str = "python",
             prepare=None) -> tuple[subprocess.CompletedProcess, list[str], dict[str, int], pathlib.Path]:
        root = base / label
        root.mkdir(parents=True, exist_ok=True)
        if prepare:
            prepare(root)
        result = run_block(root, block, exits, fixture, inner)
        return result, ran(root), statuses(root), root

    result, order, codes, root = case("all-pass", {})
    check("all sixteen passing leaves the step green",
          result.returncode == 0, f"exit={result.returncode} {result.stdout[-300:]}")
    check("all sixteen passing runs every sub-gate exactly once, in order",
          order == names, str(order))
    check("all sixteen record a zero status",
          len(codes) == 16 and all(code == 0 for code in codes.values()), str(codes))
    check("the passing step says how many sub-gates passed",
          "DELIVERY EVIDENCE OK: all 16 sub-gate(s) passed" in result.stdout, result.stdout[-200:])

    # The regression itself: the first sub-gate fails and the last one passes.
    result, order, codes, _ = case("first-fails", {"publication_gate": 1})
    check("an early sub-gate failure fails the step even though the last passed",
          result.returncode == 1 and codes.get(POLICY_SCAN) == 0,
          f"exit={result.returncode} last={codes.get(POLICY_SCAN)}")
    check("the first failure is named as the first failure",
          "first failure: publication_gate (exit 1)" in result.stdout, result.stdout[-300:])
    check("only the failing sub-gate's record is non-zero",
          [name for name, code in codes.items() if code] == ["publication_gate"], str(codes))
    check("a failing sub-gate does not stop the other fifteen",
          order == names, str(len(order)))

    result, order, codes, _ = case("middle-fails", {"r4u_publication_tests": 1})
    check("a middle sub-gate failure fails the step",
          result.returncode == 1, f"exit={result.returncode}")
    check("the middle failure is attributed to that sub-gate only",
          [name for name, code in codes.items() if code] == ["r4u_publication_tests"]
          and order == names, str(codes))

    result, order, codes, _ = case(
        "multiple-fail", {"r4s_tier_tests": 1, "r4w_fault_tests": 7, POLICY_SCAN: 1})
    check("several failures fail the step once, with the first preserved",
          result.returncode == 1 and "first failure: r4s_tier_tests (exit 1)" in result.stdout,
          result.stdout[-400:])
    check("every failure is reported exactly once",
          sorted(name for name, code in codes.items() if code)
          == sorted(["r4s_tier_tests", "r4w_fault_tests", POLICY_SCAN]), str(codes))
    # Declaration order, read from what the step printed: status files are found
    # in file-name order and cannot express it.
    reported = [line.split("FAILED ", 1)[1].split(" (", 1)[0]
                for line in result.stdout.splitlines() if line.strip().startswith("FAILED ")]
    check("the failures are reported in the order the sub-gates declare them",
          reported == ["r4s_tier_tests", "r4w_fault_tests", POLICY_SCAN], str(reported))
    check("the reported failure count matches the failing sub-gates",
          "3 of 16 sub-gate(s) failed" in result.stdout, result.stdout[-300:])
    check("a later pass does not overwrite an earlier failure",
          codes.get("r4ab_gap_tests") == 0 and result.returncode == 1, str(codes))

    result, _, codes, _ = case("last-fails", {POLICY_SCAN: 1})
    check("a final sub-gate failure fails the step",
          result.returncode == 1
          and [name for name, code in codes.items() if code] == [POLICY_SCAN], str(codes))

    result, _, codes, _ = case("cannot-launch", {}, inner="definitely-not-a-binary-xyz")
    check("a sub-gate that cannot launch fails the step",
          result.returncode == 1, f"exit={result.returncode}")
    check("a launch failure is recorded as 127 for that sub-gate, not as a result",
          len(codes) == 16 and all(code == 127 for code in codes.values()), str(codes))
    check("a launch failure still attempts all sixteen sub-gates",
          len(codes) == 16 and "16 of 16 sub-gate(s) failed" in result.stdout,
          result.stdout[-300:])

    def block_one_log(directory: pathlib.Path) -> None:
        target = directory / "ci-logs" / "publication-gate.log"
        target.mkdir(parents=True, exist_ok=True)

    result, order, codes, _ = case("log-unwritable", {}, prepare=block_one_log)
    check("a sub-gate whose log cannot be written fails the step",
          result.returncode == 1
          and [code for name, code in codes.items() if code] == [2]
          and codes.get("publication_gate") == 2, str(codes))
    check("an unwritable log does not stop the remaining sub-gates",
          order == names, str(len(order)))


def main() -> int:
    if not shutil.which("pwsh"):
        print("FAIL  pwsh is not on PATH, so the delivery block cannot be executed")
        return 1
    block = delivery_block()
    if not block:
        print("FAIL  the Delivery evidence gate step or its run block was not found")
        return 1
    structural(block)
    with tempfile.TemporaryDirectory() as temporary:
        behavioural(block, pathlib.Path(temporary))
    failed = [name for name, ok, _ in CHECKS if not ok]
    print(f"\ndelivery evidence gate: {len(CHECKS) - len(failed)} checks, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
