#!/usr/bin/env python3
"""Contract tests for the CI gate failure summary and its log capture.

Two things are checked, and neither is checked against a copy of the code:

1. The two helpers are driven as real subprocesses with controlled fixtures.
   `scripts/ci_gate_capture.py` must tee a gate's output into its log, record
   `gate<TAB>exit<TAB>log` for the summary, keep the gate's own exit status
   (never turn a failure into a pass, and never turn a pass into one), and never
   write environment values -- a runner's environment holds tokens -- into a
   published artifact. `scripts/ci_gate_summary.py` must name the workflow, the
   job, the failing gate and its exit status, link the job's artifacts, call a
   skipped step skipped, admit when it cannot name the failing step, and always
   exit 0: it runs under `if: always()` in jobs that may already have failed, so
   a reporting error must never add a second failure or redden a green job.
2. The three workflows are parsed with the same reader `scripts/test_ci_log_archive.py`
   uses and checked structurally: every job has exactly one summary step that
   runs on `always()`, every job that can lose a log publishes one whose name
   the summary links, the summary runs before that upload, no step may swallow a
   failure with `continue-on-error`, and every gate command in `ci.yml` either
   goes through the capture wrapper or is on the documented console-only list.
   That last check is what stops a new gate from silently shipping without a log.

Run: python scripts/test_ci_gate_summary.py
"""

from __future__ import annotations

import json
import os
import pathlib
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
SUMMARY = SCRIPTS / "ci_gate_summary.py"
CAPTURE = SCRIPTS / "ci_gate_capture.py"
WORKFLOWS = {
    "ci": ROOT / ".github" / "workflows" / "ci.yml",
    "visual": ROOT / ".github" / "workflows" / "visual.yml",
    "release": ROOT / ".github" / "workflows" / "release.yml",
}
SUMMARY_STEP = "CI gate summary"
SEPARATOR = "\t"

# Steps whose exact command line is pinned by another gate in this repository, so
# they cannot carry the capture wrapper. Their diagnostics stay in the job
# console, and the summary says so instead of guessing which one failed.
CONSOLE_ONLY = {
    "Provision llama.cpp sidecar binaries",
    "Assert sidecar layout matches tauri.conf.json",
    "Suite runner hardening contract",
    "CI failure-log archive contract",
    "CI Rust gate contract",
}

# The artifact each job publishes its failure evidence through. Spelled out here
# so a renamed or dropped artifact fails this contract instead of drifting.
EXPECTED_FAILURE_ARTIFACT = {
    ("ci", "evidence-contract"): "evidence-contract-failure-logs",
    ("ci", "frontend-typecheck"): "frontend-typecheck-failure-log",
    ("ci", "rust-suite"): "rust-gate-logs",
    ("visual", "dashboard-screenshot"): "visual-failure-log",
    ("release", "windows-installer"): "release-failure-log",
}

# `rust-gate-logs` predates this work and keeps the repository default; every
# artifact added here follows the existing 7-day policy for failure logs.
EXPECTED_RETENTION = {key: "7" for key in EXPECTED_FAILURE_ARTIFACT}
EXPECTED_RETENTION[("ci", "rust-suite")] = None

sys.path.insert(0, str(SCRIPTS))
import test_ci_log_archive as archive  # noqa: E402  (the repository's workflow reader)

CHECKS: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    CHECKS.append((name, bool(ok), detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  [{detail}]" if detail and not ok else ""))


def run(argv: list[str], cwd: pathlib.Path, env_extra: dict | None = None) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env.pop("GITLEAKS_SECRET", None)
    env.update({"PYTHONIOENCODING": "utf-8"})
    env.update(env_extra or {})
    return subprocess.run(argv, cwd=str(cwd), capture_output=True, text=True,
                          encoding="utf-8", errors="replace", env=env)


# ------------------------------------------------------------------ capture ---


def capture_cases(root: pathlib.Path) -> None:
    log = root / "logs" / "fixture-gate.log"
    status = root / "gates"
    secret = "sk-live-do-not-publish-9f2"

    passed = run([sys.executable, str(CAPTURE), "--gate", "Fixture gate",
                  "--log", str(log), "--status-dir", str(status),
                  "--", sys.executable, "-c", "print('alpha line')"], root,
                 {"GATE_TEST_SECRET": secret})
    text = log.read_text(encoding="utf-8") if log.is_file() else ""
    check("a passing gate keeps exit status 0",
          passed.returncode == 0, f"exit={passed.returncode} {passed.stderr[:200]}")
    check("the capture writes the gate, command, cwd and output",
          all(piece in text for piece in ("gate: Fixture gate", "command: ", "cwd: ", "alpha line")),
          text[:300])
    check("the capture records the exit status in the log",
          "exit: 0" in text, text[-200:])
    check("the captured output still reaches the console",
          "alpha line" in passed.stdout, passed.stdout[:200])
    status_file = status / "fixture-gate.status"
    fields = status_file.read_text(encoding="utf-8").strip().split(SEPARATOR) \
        if status_file.is_file() else []
    check("the capture records gate<TAB>exit<TAB>log for the summary",
          len(fields) == 3 and fields[0] == "Fixture gate" and fields[1] == "0"
          and fields[2] == str(log), str(fields))
    check("the capture never writes environment values into the artifact",
          secret not in text and "GATE_TEST_SECRET" not in text, "secret leaked")

    one = run([sys.executable, str(CAPTURE), "--gate", "Exit one gate",
               "--log", str(root / "logs" / "one.log"), "--status-dir", str(status),
               "--", sys.executable, "-c", "raise SystemExit(1)"], root)
    check("a gate exiting 1 keeps exit status 1 and records 1",
          one.returncode == 1
          and (status / "exit-one-gate.status").read_text(encoding="utf-8").split(SEPARATOR)[1] == "1",
          f"exit={one.returncode}")

    spaced_root = root / "dir with spaces"
    spaced_log = spaced_root / "a log" / "spaced gate.log"
    spaced = run([sys.executable, str(CAPTURE), "--gate", "Spaced gate",
                  "--log", str(spaced_log), "--status-dir", str(spaced_root / "status dir"),
                  "--", sys.executable, "-c", "print('spaced ok')"], root)
    check("a log path and a status directory containing spaces both work",
          spaced.returncode == 0 and spaced_log.is_file()
          and (spaced_root / "status dir" / "spaced-gate.status").is_file(),
          f"exit={spaced.returncode}")

    failing = run([sys.executable, str(CAPTURE), "--gate", "Failing gate",
                   "--log", str(root / "logs" / "failing.log"),
                   "--status-dir", str(status),
                   "--", sys.executable, "-c", "print('boom'); raise SystemExit(7)"], root)
    failed_text = (root / "logs" / "failing.log").read_text(encoding="utf-8")
    check("a failing gate keeps its own non-zero exit status",
          failing.returncode == 7, f"exit={failing.returncode}")
    check("the failing gate's output and status are preserved",
          "boom" in failed_text and "exit: 7" in failed_text, failed_text[:200])
    failing_status = (status / "failing-gate.status").read_text(encoding="utf-8")
    check("the failing gate's status file records the non-zero exit",
          failing_status.strip().split(SEPARATOR)[1] == "7", failing_status)

    launch = run([sys.executable, str(CAPTURE), "--gate", "Launch gate",
                  "--log", str(root / "logs" / "launch.log"),
                  "--status-dir", str(status), "--", "definitely-not-a-binary-xyz"], root)
    check("a gate that cannot start fails instead of passing",
          launch.returncode == 127, f"exit={launch.returncode}")
    check("the launch failure is reported in the log and the console",
          "could not be started" in (root / "logs" / "launch.log").read_text(encoding="utf-8")
          and "could not be started" in launch.stdout, launch.stdout[:200])

    blocked = root / "blocked.log"
    blocked.mkdir()
    missing = run([sys.executable, str(CAPTURE), "--gate", "Evidence gate",
                   "--log", str(blocked), "--status-dir", str(status),
                   "--", sys.executable, "-c", "print('fine')"], root)
    check("a gate whose log cannot be written fails even when the command passed",
          missing.returncode == 2, f"exit={missing.returncode}")
    evidence_status = (status / "evidence-gate.status").read_text(encoding="utf-8")
    check("that gate records the failure, not the child's passing status",
          evidence_status.split(SEPARATOR)[1] == "2", evidence_status)

    usage = run([sys.executable, str(CAPTURE), "--gate", "No command"], root)
    check("a capture invocation without a command is refused",
          usage.returncode == 2 and "USAGE" in usage.stdout, usage.stdout[:200])

    # On Windows the npm gates are `npm.cmd`, which neither PATH resolution nor
    # CreateProcess can start directly; without the batch-shim handling those
    # gates would report 127 and never run. The case is Windows-only because the
    # shim itself is: it is not asserted as a pass anywhere else.
    if os.name == "nt":
        shim = root / "shim-gate.cmd"
        shim.write_text("@echo off\r\necho hello-from-cmd\r\nexit /b 3\r\n", encoding="ascii")
        shim_log = root / "logs" / "shim.log"
        shimmed = run([sys.executable, str(CAPTURE), "--gate", "Shim gate",
                       "--log", str(shim_log), "--status-dir", str(status),
                       "--", str(shim)], root)
        shim_text = shim_log.read_text(encoding="utf-8") if shim_log.is_file() else ""
        check("a Windows batch gate is started through cmd.exe with its exit status intact",
              shimmed.returncode == 3 and "hello-from-cmd" in shim_text,
              f"exit={shimmed.returncode} log={shim_text[:200]!r}")
        npm_shim = run([sys.executable, str(CAPTURE), "--gate", "npm probe",
                        "--log", str(root / "logs" / "npm.log"),
                        "--status-dir", str(status), "--", "npm", "--version"], root)
        npm_text = (root / "logs" / "npm.log").read_text(encoding="utf-8")
        check("a PATH-resolved .cmd tool (npm) runs instead of failing to launch",
              npm_shim.returncode == 0 and "gate 'npm probe' exit=0" in npm_shim.stdout
              and npm_text.count("\n") > 3, f"exit={npm_shim.returncode} {npm_text[:200]!r}")


# ------------------------------------------------------------------ summary ---


def summary_env(root: pathlib.Path, *, job_status: str, steps: dict | None,
                summary_file: bool = True) -> dict:
    env = {
        "GITHUB_WORKFLOW": "Rust and evidence contract",
        "GITHUB_JOB": "evidence-contract",
        "GITHUB_RUN_ID": "47622050309",
        "GITHUB_SHA": "b213a99deadbeefcafe",
        "GITHUB_SERVER_URL": "https://github.com",
        "GITHUB_REPOSITORY": "thugfoji420-cell/nexora-game-studio",
        "GITHUB_REF_NAME": "main",
        "GITHUB_EVENT_NAME": "push",
        "GATE_JOB_STATUS": job_status,
        "GATE_ARTIFACTS": "evidence-contract-failure-logs",
        "GATE_CONSOLE_GATES": "Delivery evidence gate",
        "GATE_STEPS_JSON": json.dumps(steps or {}),
    }
    if summary_file:
        env["GITHUB_STEP_SUMMARY"] = str(root / "step-summary.md")
    return env


def write_statuses(root: pathlib.Path, records: dict[str, int]) -> None:
    directory = root / "ci-logs" / "gates"
    directory.mkdir(parents=True, exist_ok=True)
    for name, code in records.items():
        slug = name.lower().replace(" ", "-")
        (directory / f"{slug}.status").write_text(
            f"{name}{SEPARATOR}{code}{SEPARATOR}ci-logs/{slug}.log\n", encoding="utf-8")


def summary_cases(base: pathlib.Path) -> None:
    seen: list[tuple[int, str]] = []

    def render(name: str, records: dict[str, int], *, job_status: str,
               steps: dict | None = None, summary_file: bool = True,
               extra: list[str] | None = None) -> tuple[subprocess.CompletedProcess, str, pathlib.Path]:
        root = base / name
        root.mkdir(parents=True, exist_ok=True)
        write_statuses(root, records)
        result = run([sys.executable, str(SUMMARY), "--job", "Evidence contract",
                      "--output", str(root / "report.md")] + (extra or []),
                     root, summary_env(root, job_status=job_status, steps=steps,
                                       summary_file=summary_file))
        report = root / "report.md"
        body = report.read_text(encoding="utf-8") if report.is_file() else ""
        if summary_file:
            step = root / "step-summary.md"
            if step.is_file():
                body += step.read_text(encoding="utf-8")
        seen.append((result.returncode, body))
        return result, body, root

    result, body, root = render(
        "failure", {"Scoring contract drift guard": 0, "Shared contract parity": 1},
        job_status="failure",
        steps={"install": {"outcome": "success"}, "typecheck": {"outcome": "failure"},
               "rust-gate-contract": {"outcome": "skipped"}})
    check("a failed job is summarised as FAILED", result.returncode == 0 and "FAILED" in body,
          f"exit={result.returncode} {result.stderr[:200]}")
    check("the summary names the workflow and the job",
          "Rust and evidence contract" in body and "evidence-contract" in body, body[:300])
    check("the summary names the failing gate with its exit status",
          "Shared contract parity" in body and "| 1 |" in body, body[:400])
    check("the summary does not name a passing gate as failing",
          "| Scoring contract drift guard | passed |" in body, body[:400])
    check("the summary links the job's log artifact",
          "evidence-contract-failure-logs" in body and "47622050309" in body, body[:400])
    check("the summary reports a failing step id as well as the gate",
          "`typecheck` = failure" in body, body[:600])
    check("a skipped step is reported as skipped, never as a failure",
          "`rust-gate-contract`" in body and "Skipped (not failures)" in body, body[:600])
    check("the summary is written to the step summary file as well as the output",
          (root / "step-summary.md").is_file(), str(root))

    result, body, _ = render("success", {"Scoring contract drift guard": 0},
                             job_status="success")
    check("a passing job is summarised as PASSED without a failure section",
          result.returncode == 0 and "PASSED" in body and "### Failing gates" not in body,
          body[:400])

    result, body, _ = render("cancelled", {"Scoring contract drift guard": 0},
                             job_status="cancelled",
                             steps={"install": {"outcome": "success"},
                                    "typecheck": {"outcome": "cancelled"}})
    check("a cancelled job is reported as cancelled and not as a pass",
          result.returncode == 0 and "CANCELLED" in body and "not a pass" in body,
          body[:400])
    check("a cancelled step is reported as cancelled, not as failed",
          "`typecheck` = cancelled" in body and "### Failing gates" not in body, body[:500])

    result, body, _ = render("unattributed", {"Scoring contract drift guard": 0},
                             job_status="failure")
    check("a failure no gate recorded is admitted instead of attributed",
          result.returncode == 0
          and "cannot be named from inside this job" in body
          and "Delivery evidence gate" in body, body[:500])
    check("the unattributed case still points at the console log",
          "Full console log and all artifacts" in body, body[:500])

    result, body, _ = render("malformed", {"Scoring contract drift guard": 1},
                             job_status="failure", steps=None,
                             extra=["--steps-json", "{not json"])
    check("an unreadable step context degrades the summary without failing the job",
          result.returncode == 0 and "Degraded summary" in body, body[:400])

    result, body, _ = render("no-summary-file", {"Scoring contract drift guard": 1},
                             job_status="failure", summary_file=False)
    check("a missing step summary path still writes the report file and exits 0",
          result.returncode == 0 and "FAILED" in body, f"exit={result.returncode}")

    result, body, _ = render("bad-status", {}, job_status="", steps={})
    check("an unset job status degrades instead of inventing a verdict",
          result.returncode == 0 and "UNKNOWN" in body, body[:300])

    result, body, _ = render("mixed", {"Alpha gate": 0, "Beta gate": 1, "Gamma gate": 0},
                             job_status="failure",
                             steps={"a": {"outcome": "success"},
                                    "b": {"outcome": "failure"},
                                    "c": {"outcome": "skipped"},
                                    "d": {"outcome": "cancelled"}})
    check("mixed outcomes put exactly the failing gate in the failing table",
          "| Beta gate | 1 |" in body and "| Alpha gate | 1 |" not in body
          and "| Gamma gate | 1 |" not in body, body[:600])
    check("a skipped step stays out of the failure report while a cancelled one is shown",
          "Skipped (not failures): `c`" in body and "`d` = cancelled" in body
          and "`c` =" not in body.split("Skipped (not failures)")[0], body[:800])

    # Contradiction: the job says it passed, a gate record says it did not. The
    # summary must report the disagreement rather than claim every gate passed.
    duplicate_dir = base / "contradiction" / "ci-logs" / "gates"
    duplicate_dir.mkdir(parents=True, exist_ok=True)
    (duplicate_dir / "dup-second.status").write_text(
        f"Dup gate{SEPARATOR}5{SEPARATOR}ci-logs/dup-second.log\n", encoding="utf-8")
    result, body, _ = render("contradiction", {"Dup gate": 0}, job_status="success")
    check("a recorded failure under a passing job verdict is reported, not hidden",
          result.returncode == 0 and "reported success, but" in body
          and "Dup gate (exit 5)" in body, body[:600])
    check("a contradiction never claims that every gate passed",
          "recorded gate(s) passed" not in body, body[:600])

    # Malformed, empty, partial and non-numeric records must degrade, not crash
    # and not be counted as gate results.
    broken_root = base / "broken-records"
    broken_dir = broken_root / "ci-logs" / "gates"
    broken_dir.mkdir(parents=True, exist_ok=True)
    (broken_dir / "two-fields.status").write_text("Only gate\t1\n", encoding="utf-8")
    (broken_dir / "empty.status").write_text("", encoding="utf-8")
    (broken_dir / "nonnumeric.status").write_text(
        f"Odd gate{SEPARATOR}not-a-code{SEPARATOR}ci-logs/x.log\n", encoding="utf-8")
    (broken_dir / "good.status").write_text(
        f"Good gate{SEPARATOR}0{SEPARATOR}ci-logs/good.log\n", encoding="utf-8")
    broken = run([sys.executable, str(SUMMARY), "--job", "Evidence contract",
                  "--output", str(broken_root / "report.md")], broken_root,
                 summary_env(broken_root, job_status="failure", steps={}))
    broken_body = (broken_root / "report.md").read_text(encoding="utf-8")
    seen.append((broken.returncode, broken_body))
    check("malformed status records degrade the summary instead of failing it",
          broken.returncode == 0 and "Degraded summary" in broken_body,
          f"exit={broken.returncode}")
    check("a malformed record is never reported as a gate result",
          "Only gate" not in broken_body and "Odd gate" not in broken_body, broken_body[:600])
    check("the readable record beside them is still reported",
          "| Good gate | passed |" in broken_body, broken_body[:600])

    missing_dir = base / "no-records"
    missing_dir.mkdir(parents=True, exist_ok=True)
    absent = run([sys.executable, str(SUMMARY), "--job", "Evidence contract",
                  "--output", str(missing_dir / "report.md")], missing_dir,
                 summary_env(missing_dir, job_status="success", steps={}))
    absent_body = (missing_dir / "report.md").read_text(encoding="utf-8")
    seen.append((absent.returncode, absent_body))
    check("a job with no gate records says so instead of claiming passes",
          absent.returncode == 0 and "No gate recorded a status." in absent_body,
          absent_body[:400])

    blocked = base / "summary-unwritable"
    (blocked / "step-summary.md").mkdir(parents=True, exist_ok=True)
    blocked_result = run([sys.executable, str(SUMMARY), "--job", "Evidence contract",
                          "--output", str(blocked / "report.md")], blocked,
                         summary_env(blocked, job_status="failure", steps={}))
    seen.append((blocked_result.returncode,
                 (blocked / "report.md").read_text(encoding="utf-8")
                 if (blocked / "report.md").is_file() else ""))
    check("an unwritable step summary still writes the report and exits 0",
          blocked_result.returncode == 0 and (blocked / "report.md").is_file()
          and "step summary could not be written" in blocked_result.stderr,
          f"exit={blocked_result.returncode} {blocked_result.stderr[:200]}")

    check("every summary is ASCII, so a Windows console code page cannot break it",
          all(all(ord(char) < 128 for char in body) for _, body in seen), "non-ascii")

    # The summary must never carry a non-zero status, even when its inputs are
    # nonsense: it runs under always() and would otherwise add a failure.
    check("the summary exits 0 in every case above, including the degraded ones",
          all(code == 0 for code, _ in seen), str([code for code, _ in seen]))


# ----------------------------------------------------------------- workflow ---


def job_text(name: str) -> str:
    return WORKFLOWS[name].read_text(encoding="utf-8")


def step_span(text: str, step_name: str) -> str:
    """One step's own lines: a key asserted here cannot be satisfied elsewhere."""
    lines = text.splitlines()
    header = "- name: " + step_name
    start = next((index for index, line in enumerate(lines) if line.strip() == header), None)
    if start is None:
        return ""
    indent = len(lines[start]) - len(lines[start].lstrip())
    for index in range(start + 1, len(lines)):
        stripped = lines[index].strip()
        if stripped and (len(lines[index]) - len(lines[index].lstrip())) <= indent:
            return "\n".join(lines[start:index])
    return "\n".join(lines[start:])


def workflow_cases() -> None:
    parsed = {name: archive.parse_jobs(path.read_text(encoding="utf-8"))
              for name, path in WORKFLOWS.items()}
    ci_text = WORKFLOWS["ci"].read_text(encoding="utf-8")

    check("ci.yml still declares exactly its three gates",
          sorted(parsed["ci"]) == ["evidence-contract", "frontend-typecheck", "rust-suite"],
          str(sorted(parsed["ci"])))

    for name, jobs in parsed.items():
        for job, steps in jobs.items():
            summaries = [step for step in steps if step["name"] == SUMMARY_STEP]
            uploads = [step for step in steps if step["with"].get("name")]
            check(f"{name}/{job}: exactly one gate summary step",
                  len(summaries) == 1, f"{len(summaries)} found")
            summary = summaries[0] if summaries else archive.EMPTY_STEP
            check(f"{name}/{job}: the summary runs even after a failure or cancellation",
                  summary["fields"].get("if") == "always()",
                  summary["fields"].get("if", "missing"))
            check(f"{name}/{job}: the summary step cannot fail the job itself",
                  "continue-on-error" not in summary["fields"]
                  and "ci_gate_summary.py" in (summary["run"] or summary["fields"].get("run", "")),
                  summary["fields"].get("run", ""))
            # The env has to be on the summary step itself, not merely somewhere
            # in the file: another step carrying these keys would tell the summary
            # nothing.
            span = step_span(job_text(name), SUMMARY_STEP)
            check(f"{name}/{job}: the summary step itself receives the verdict and step outcomes",
                  "GATE_JOB_STATUS: ${{ job.status }}" in span
                  and "GATE_STEPS_JSON: ${{ toJSON(steps) }}" in span, span[:300])
            expected = EXPECTED_FAILURE_ARTIFACT[(name, job)]
            published = [step for step in steps if step["with"].get("name") == expected]
            check(f"{name}/{job}: exactly one step publishes `{expected}`",
                  len(published) == 1, f"{len(published)} found")
            if published and summaries:
                upload = published[0]
                retention = EXPECTED_RETENTION[(name, job)]
                check(f"{name}/{job}: the failure log keeps its retention policy",
                      upload["with"].get("retention-days") == retention, str(upload["with"]))
                check(f"{name}/{job}: the failure log is published when the job fails",
                      upload["fields"].get("if") in ("failure()", "always()"),
                      upload["fields"].get("if", "missing"))
                check(f"{name}/{job}: the summary is written before the failure log upload",
                      steps.index(summary) < steps.index(upload), "upload precedes summary")

    # Every gate command in the evidence job either captures its log or is on the
    # documented console-only list: a new gate cannot ship without evidence.
    evidence = parsed["ci"]["evidence-contract"]

    def command(step: dict) -> str:
        """A step's command, from a literal block or from a scalar `run:`."""
        return step["run"] or step["fields"].get("run", "")

    unwrapped = []
    for step in evidence:
        run = command(step)
        if "scripts/" not in run or "ci_gate_summary.py" in run:
            continue
        if "ci_gate_capture.py" in run or step["name"] in CONSOLE_ONLY:
            continue
        unwrapped.append(step["name"])
    check("every evidence-contract gate either captures a log or is documented as console-only",
          not unwrapped, str(unwrapped))
    check("the captured evidence-contract gates cover the scoring, parity and compile gates",
          sum(1 for step in evidence if "ci_gate_capture.py" in command(step)) >= 9,
          str(sum(1 for step in evidence if "ci_gate_capture.py" in command(step))))

    # Frontend: the shell-only capture has to keep the exit status.
    frontend = parsed["ci"]["frontend-typecheck"]
    frontend_run = "\n".join(step["run"] or "" for step in frontend)
    check("the frontend gates tee their output and keep the pipeline's exit status",
          frontend_run.count("set -o pipefail") == 2
          and "tee ci-logs/typecheck.log || rc=$?" in frontend_run
          and frontend_run.count('exit "$rc"') == 2, frontend_run[:300])

    # Rust suite: each verifier already writes its own log, and the unconditional
    # upload carries them all.
    rust = parsed["ci"]["rust-suite"]
    verifiers = [step for step in rust if "ci_rust_verify.py" in command(step)]
    check("every rust-suite verifier writes its own log",
          bool(verifiers) and all("--log-file ci-logs/" in command(step) for step in verifiers),
          str([step["name"] for step in verifiers]))
    rust_uploads = [step for step in rust if step["with"].get("name") == "rust-gate-logs"]
    check("the rust-suite log upload stays unconditional",
          len(rust_uploads) == 1 and rust_uploads[0]["fields"].get("if") == "always()",
          str(len(rust_uploads)))

    for name, path in WORKFLOWS.items():
        text = path.read_text(encoding="utf-8")
        check(f"{name}: no step may swallow a failure",
              "continue-on-error" not in text, "continue-on-error present")

    # The artifacts that existed before this change keep their exact settings: a
    # new artifact must not have quietly rewritten what a passing run publishes.
    screenshots = parsed["visual"]["dashboard-screenshot"]
    shot = [step for step in screenshots if step["with"].get("name") == "dashboard-screenshots"]
    check("the screenshot artifact keeps its paths and an unconditional upload",
          len(shot) == 1 and shot[0]["fields"].get("if") == "always()"
          and shot[0]["with"].get("if-no-files-found") == "ignore"
          and "retention-days" not in shot[0]["with"], str(shot[0]["with"]) if shot else "missing")
    rust_logs = [step for step in parsed["ci"]["rust-suite"]
                 if step["with"].get("name") == "rust-gate-logs"]
    check("the rust log artifact keeps its unconditional, unretened upload",
          len(rust_logs) == 1 and rust_logs[0]["fields"].get("if") == "always()"
          and "retention-days" not in rust_logs[0]["with"], str(rust_logs[0]["with"]) if rust_logs else "missing")
    installer = [step for step in parsed["release"]["windows-installer"]
                 if step["with"].get("name", "").startswith("nexora-windows-installer-")]
    check("the installer artifact still fails when it is missing",
          len(installer) == 1 and installer[0]["with"].get("if-no-files-found") == "error",
          str(installer[0]["with"]) if installer else "missing")

    # The gates themselves are untouched: same floors, same thresholds, same mask.
    check("the Rust suite floor is still 2181",
          "--through-manifest --min-passed 2181" in ci_text,
          str([line for line in ci_text.splitlines() if "--min-passed" in line][:3]))
    doc_steps = [step for step in parsed["ci"]["rust-suite"]
                 if "--allow-zero" in command(step)]
    check("--allow-zero stays confined to the documented doc-test exception",
          len(doc_steps) == 1 and "--doc" in command(doc_steps[0]),
          str([step["name"] for step in doc_steps]))
    playwright = (ROOT / "playwright.config.ts").read_text(encoding="utf-8")
    visual = (ROOT / "tests" / "visual" / "dashboard.visual.ts").read_text(encoding="utf-8")
    check("the visual threshold is still 0.02",
          "maxDiffPixelRatio: 0.02" in playwright, "threshold changed")
    check("the visual badge mask is still in place",
          'mask: [page.getByTestId("app-version")]' in visual, "mask changed")
    check("the visual test still asserts the badge semantically",
          "toBeVisible()" in visual and "toHaveText(`v${APP_VERSION}`)" in visual, "")


def main() -> int:
    with tempfile.TemporaryDirectory() as temporary:
        base = pathlib.Path(temporary)
        capture_cases(base)
        summary_cases(base)
    workflow_cases()
    failed = [name for name, ok, _ in CHECKS if not ok]
    print(f"\nci gate summary: {len(CHECKS) - len(failed)} checks, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
