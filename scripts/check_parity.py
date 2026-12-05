#!/usr/bin/env python3
"""Run the shared evidence-parity corpus through both verifiers.

    python scripts/check_parity.py

The corpus (`src-tauri/tests/fixtures/evidence-parity`) is read by
`nexora_evidence.report_evidence_problems` (Python) and by
`blender_adapter::report_evidence_problem` (Rust). Both must agree with every
fixture's `expect` value; a disagreement in either direction fails this command.

This is the standard parity command, and CI runs exactly it. The checks fail
loudly when the corpus is missing or short, so a skipped corpus can never look
green:

* a missing directory is an error, not "nothing to check";
* fewer fixtures than the floor is an error;
* a nonzero exit from either language fails the command.
"""

import json
import pathlib
import re
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parent.parent
CORPUS = REPO / "src-tauri" / "tests" / "fixtures" / "evidence-parity"
FIXTURE_FLOOR = 36
SUMMARY = re.compile(r"^SUMMARY checks=(?P<checks>\d+) failed=(?P<failed>\d+)$",
                     re.MULTILINE)


def evaluate_python(exit_code, output):
    """(ok, detail): the Python verifier must report a real, non-empty summary."""
    if exit_code != 0:
        return False, "the Python verifier exited %d" % exit_code
    matches = list(SUMMARY.finditer((output or "").replace("\r\n", "\n")))
    if len(matches) != 1:
        return False, ("the Python verifier printed %d summaries; exactly one real "
                       "summary is required" % len(matches))
    checks = int(matches[0].group("checks"))
    failed = int(matches[0].group("failed"))
    if failed:
        return False, "%d Python check(s) failed" % failed
    if checks <= 0:
        return False, "the Python verifier executed no checks"
    return True, "checks=%d failed=0" % checks


def main():
    fixtures = sorted(CORPUS.glob("*.json")) if CORPUS.is_dir() else []
    print("parity corpus: %d fixture(s) in %s" % (len(fixtures), CORPUS))
    if not CORPUS.is_dir():
        print("FAIL the shared corpus is missing from the repository")
        return 1
    if len(fixtures) < FIXTURE_FLOOR:
        print("FAIL the corpus holds %d fixture(s), below the %d floor"
              % (len(fixtures), FIXTURE_FLOOR))
        return 1
    accepting = 0
    for path in fixtures:
        try:
            fixture = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            print("FAIL %s could not be read as JSON (%s)" % (path.name, error))
            return 1
        if fixture.get("expect") == "accept":
            accepting += 1
        elif fixture.get("expect") != "reject":
            print("FAIL %s has no accept/reject expectation" % path.name)
            return 1
    print("parity corpus: %d accept, %d reject" % (accepting, len(fixtures) - accepting))

    print("\n=== Python verifier over the shared corpus ===")
    python_run = subprocess.run([sys.executable, "scripts/test_evidence_binding.py"],
                                cwd=str(REPO), capture_output=True, text=True,
                                encoding="utf-8", errors="replace")
    python_output = (python_run.stdout or "") + (python_run.stderr or "")
    print(python_output)
    print("python exit: %d" % python_run.returncode)
    python_ok, python_detail = evaluate_python(python_run.returncode, python_output)

    # The Rust half runs through the hardened gate: a cargo run whose filter
    # matches nothing exits 0 with "0 passed", which is not agreement.
    print("\n=== Rust verifier over the shared corpus ===")
    rust_run = subprocess.run(
        [sys.executable, "scripts/ci_rust_verify.py",
         "--filter", "evidence_parity_fixtures_agree", "--min-passed", "1"],
        cwd=str(REPO))
    print("rust exit: %d" % rust_run.returncode)
    rust_ok = rust_run.returncode == 0

    if not python_ok or not rust_ok:
        print("\nPARITY FAILED (python=%s, rust=%s)"
              % (python_detail, "gate failed" if not rust_ok else "ok"))
        return 1
    print("\nPARITY OK (%d fixtures, both verifiers agree; python %s)"
          % (len(fixtures), python_detail))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
