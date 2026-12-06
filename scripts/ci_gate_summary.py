#!/usr/bin/env python3
"""Write a per-gate CI failure summary to the job's step summary and to a file.

    python scripts/ci_gate_summary.py --job "Evidence contract" \
        --artifacts "evidence-contract-failure-logs" \
        --console-gates "Provision llama.cpp sidecar binaries;..."

It answers, in this order: which workflow and job this is, what the job verdict
is, which gate failed and with what exit status, and where the matching log can
be downloaded. Every fact comes from evidence the job already produced:

* `GATE_JOB_STATUS` is `${{ job.status }}` -- the job's own verdict, which is
  `success`, `failure` or `cancelled` and is never inferred from step text;
* `ci-logs/gates/*.status` files are written by `scripts/ci_gate_capture.py`
  (and, for shell-only steps, by the workflow's own two-line block in the same
  `gate<TAB>exit<TAB>log` format), so a failing gate is named from its recorded
  exit status rather than guessed;
* `GATE_STEPS_JSON` is `${{ toJSON(steps) }}`, which carries the outcome of
  every step that has an `id`. A step that was **skipped** is reported as
  skipped, never as a failure, and a step that was **cancelled** is reported as
  cancelled. Steps are listed in the order the context serialises them -- the
  job's own declaration order -- never sorted by id, so a failure appears where
  the workflow puts it;
* `GATE_ARTIFACTS` lists the artifact names this job uploads. They are linked to
  the run's artifacts page, so a developer can download the log the summary
  names.

When the job failed but no recorded gate failed -- a provisioning step, an
action, or a step that reports only to the job console -- the summary says so
plainly and points at the console log instead of inventing a failing step.

This step must never fail the job: it runs under `if: always()`, often in a job
that already failed, and a non-zero exit here would add a second, misleading
failure and could turn a green job red. Every error is caught, reported on
stderr, and still exits 0; a degraded summary says which part is missing.

ASCII only: this runs on Windows runners with a non-UTF-8 console code page.

Run: python scripts/ci_gate_summary.py --job NAME [--artifacts A;B] [--dry-run]
"""

from __future__ import annotations

import json
import os
import pathlib
import re
import sys

DEFAULT_STATUS_DIR = "ci-logs/gates"
DEFAULT_LOG_DIR = "ci-logs"
DEFAULT_OUTPUT = "ci-logs/gate-summary.md"
STEP_NAME = "CI gate summary"
SEPARATOR = "\t"
VERDICTS = {"success": "PASSED", "failure": "FAILED", "cancelled": "CANCELLED"}
SKIPPED = "skipped"


def slug(text: str) -> str:
    """A stable file-name fragment: lowercase, alphanumerics and single dashes."""
    lowered = re.sub(r"[^a-z0-9]+", "-", text.strip().lower())
    return lowered.strip("-") or "gate"


def take(argv: list[str], flag: str) -> str | None:
    value = None
    for index, item in enumerate(argv):
        if item == flag and index + 1 < len(argv):
            value = argv[index + 1]
        elif item.startswith(flag + "="):
            value = item.split("=", 1)[1]
    return value


def listed(value: str | None) -> list[str]:
    """A semicolon-separated option value as a list without empty entries."""
    return [part.strip() for part in (value or "").split(";") if part.strip()]


def read_status(directory: pathlib.Path) -> tuple[list[dict], list[str]]:
    """Every recorded gate, sorted by name, plus the files that could not be read."""
    records: list[dict] = []
    problems: list[str] = []
    if not directory.is_dir():
        return records, problems
    for path in sorted(directory.glob("*.status")):
        try:
            text = path.read_text(encoding="utf-8").splitlines()
        except OSError as error:
            problems.append("%s could not be read (%s)" % (path, error))
            continue
        fields = text[0].split(SEPARATOR) if text else []
        if len(fields) != 3 or not fields[1].strip().lstrip("-").isdigit():
            problems.append("%s is not in the gate<TAB>exit<TAB>log format" % path)
            continue
        records.append({"gate": fields[0].strip(), "exit": int(fields[1]),
                        "log": fields[2].strip()})
    records.sort(key=lambda record: record["gate"].lower())
    return records, problems


def read_steps(raw: str | None) -> tuple[list[dict], str]:
    """Step ids with their outcome, plus a note when the context is unusable."""
    if not raw or not raw.strip():
        return [], ""
    try:
        parsed = json.loads(raw)
    except ValueError as error:
        return [], "the step context could not be parsed (%s)" % error
    if not isinstance(parsed, dict):
        return [], "the step context was not an object"
    steps = []
    # Insertion order, deliberately: `toJSON(steps)` serialises the step context in
    # the job's own declaration order, so a failure is listed where the workflow
    # puts it. Sorting by id here would reorder a job's steps by their names and
    # misreport the order a run actually fails in.
    for identifier, value in parsed.items():
        outcome = value.get("outcome") if isinstance(value, dict) else None
        if isinstance(outcome, str):
            steps.append({"id": identifier, "outcome": outcome})
    return steps, ""


def context(env: dict) -> dict:
    server = env.get("GITHUB_SERVER_URL", "https://github.com").rstrip("/")
    repository = env.get("GITHUB_REPOSITORY", "")
    run_id = env.get("GITHUB_RUN_ID", "")
    url = "%s/%s/actions/runs/%s" % (server, repository, run_id) if run_id and repository else ""
    return {
        "workflow": env.get("GITHUB_WORKFLOW", "unknown workflow"),
        "job": env.get("GITHUB_JOB", "unknown job"),
        "status": (env.get("GATE_JOB_STATUS") or "").strip().lower(),
        "sha": env.get("GITHUB_SHA", ""),
        "event": env.get("GITHUB_EVENT_NAME", ""),
        "ref": env.get("GITHUB_REF_NAME", ""),
        "url": url,
    }


def render(info: dict, label: str, records: list[dict], steps: list[dict],
           artifacts: list[str], console_gates: list[str], problems: list[str]) -> str:
    verdict = VERDICTS.get(info["status"], "UNKNOWN")
    failing = [record for record in records if record["exit"] != 0]
    skipped = [step["id"] for step in steps if step["outcome"] == SKIPPED]
    broken = [step for step in steps
              if step["outcome"] not in ("success", SKIPPED)]

    out: list[str] = []
    out.append("## CI gate summary - %s / %s: %s" % (info["workflow"], label, verdict))
    out.append("")
    out.append("| Field | Value |")
    out.append("| --- | --- |")
    out.append("| Workflow | `%s` |" % info["workflow"])
    out.append("| Job | `%s` (%s) |" % (info["job"], label))
    out.append("| Verdict | **%s** |" % verdict)
    if info["url"]:
        run = "[run %s](%s)" % (env_run_id(info["url"]), info["url"])
        detail = " - ".join(part for part in (
            run, "`%s`" % info["sha"][:7] if info["sha"] else "",
            info["event"], info["ref"]) if part)
        out.append("| Run | %s |" % detail)
    out.append("")

    if verdict == "FAILED":
        out.append("### Failing gates")
        out.append("")
        if failing:
            out.append("| Gate | Exit | Log |")
            out.append("| --- | --- | --- |")
            for record in failing:
                out.append("| %s | %d | `%s` |" % (record["gate"], record["exit"], record["log"]))
        elif broken:
            out.append("No captured gate recorded a non-zero exit status. The "
                       "failing step is one of those listed below by its own step "
                       "outcome.")
        else:
            out.append("No captured gate recorded a non-zero exit status and no "
                       "step reported a non-success outcome, so the failing step "
                       "cannot be named from inside this job. It is one of the "
                       "steps that report only to the job console"
                       + (" (%s)" % ", ".join(console_gates) if console_gates else "")
                       + ". Open the job's console log on the run page for its "
                       "diagnostic; the run link above points to it.")
        out.append("")
    elif verdict == "CANCELLED":
        out.append("This job was cancelled, which is not a pass: work after the "
                   "cancellation did not run. Gates recorded before it are listed "
                   "below, and steps that never started are reported as skipped, "
                   "not as failures.")
        out.append("")
    elif failing:
        # A passing job verdict cannot hide a recorded failure: the two pieces of
        # evidence disagree, and the summary says so instead of claiming every
        # gate passed.
        out.append("The job reported success, but %d recorded gate(s) failed (%s). "
                   "The job verdict and the gate records disagree; the records are "
                   "listed below." % (len(failing),
                                      ", ".join("%s (exit %d)" % (record["gate"], record["exit"])
                                                for record in failing)))
        out.append("")
    else:
        out.append("All %d recorded gate(s) passed." % len(records)
                   if records else "No gate recorded a status.")
        out.append("")

    # The workflow's own step outcomes, one bullet each, in workflow order. This is
    # how a job whose gates write logs but no status records - the Rust suite's
    # three verifiers - names the step that failed without inventing a gate name:
    # the id is stable, declared in the workflow, and appears in the run page.
    if broken:
        out.append("Steps that did not succeed (their own step outcome):")
        out.append("")
        out.extend("- `%s` = %s" % (step["id"], step["outcome"]) for step in broken)
        out.append("")

    if records:
        out.append("### Recorded gates")
        out.append("")
        out.append("| Gate | Result | Log |")
        out.append("| --- | --- | --- |")
        for record in records:
            out.append("| %s | %s | `%s` |" % (
                record["gate"], "failed" if record["exit"] else "passed", record["log"]))
        out.append("")

    if skipped:
        out.append("Skipped (not failures): "
                   + ", ".join("`%s`" % identifier for identifier in skipped) + ".")
        out.append("")

    out.append("### Where the logs are")
    out.append("")
    if artifacts:
        for artifact in artifacts:
            if info["url"]:
                out.append("- `%s` - [download](%s)" % (artifact, info["url"]))
            else:
                out.append("- `%s`" % artifact)
    else:
        out.append("- This job uploads no log artifact; its diagnostics are in the "
                   "job console log.")
    if info["url"]:
        out.append("- Full console log and all artifacts: %s" % info["url"])
    if console_gates:
        out.append("- Steps whose diagnostics are console-only: "
                   + ", ".join(console_gates) + ".")
    if problems:
        out.append("")
        out.append("Degraded summary: " + "; ".join(problems) + ".")
    out.append("")
    return "\n".join(out)


def env_run_id(url: str) -> str:
    return url.rsplit("/", 1)[-1] if url else ""


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    try:
        for stream in (sys.stdout, sys.stderr):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except (AttributeError, ValueError):
                pass

        env = dict(os.environ)
        info = context(env)
        label = take(argv, "--job") or info["job"]
        status_dir = pathlib.Path(take(argv, "--status-dir") or DEFAULT_STATUS_DIR)
        output = pathlib.Path(take(argv, "--output") or DEFAULT_OUTPUT)
        artifacts = listed(take(argv, "--artifacts") or env.get("GATE_ARTIFACTS"))
        console_gates = listed(take(argv, "--console-gates")
                               or env.get("GATE_CONSOLE_GATES"))
        raw_steps = take(argv, "--steps-json") or env.get("GATE_STEPS_JSON")

        records, problems = read_status(status_dir)
        steps, note = read_steps(raw_steps)
        if note:
            problems.append(note)
        if info["status"] not in VERDICTS:
            problems.append("the job verdict was not reported (GATE_JOB_STATUS=%r)"
                            % env.get("GATE_JOB_STATUS"))

        markdown = render(info, label, records, steps, artifacts, console_gates, problems)
        print(markdown)

        try:
            output.parent.mkdir(parents=True, exist_ok=True)
            with open(output, "w", encoding="utf-8", newline="\n") as handle:
                handle.write(markdown)
            print("gate summary written to %s" % output)
        except OSError as error:
            print("the gate summary file could not be written (%s)" % error,
                  file=sys.stderr)

        summary_path = env.get("GITHUB_STEP_SUMMARY")
        if summary_path:
            try:
                with open(summary_path, "a", encoding="utf-8", newline="\n") as handle:
                    handle.write(markdown)
            except OSError as error:
                print("the step summary could not be written (%s)" % error,
                      file=sys.stderr)
        if problems:
            print("the gate summary is degraded: %s" % "; ".join(problems),
                  file=sys.stderr)
        return 0
    except Exception as error:  # noqa: BLE001 - this step must never fail the job
        print("the gate summary could not be produced (%s: %s); the job verdict "
              "above is unaffected" % (type(error).__name__, error), file=sys.stderr)
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
