#!/usr/bin/env python3
"""Inventory of every CI gate the workflows declare, in three kinds.

The workflows are the only place a gate is declared, so they are the only place
this reads. There is no second list of gate names, thresholds or artifacts to
drift out of step with the YAML: the step order, the `ci_gate_capture.py --gate`
invocations, the `--min-passed` floors, the `--log-file` paths and the uploaded
artifact names are all parsed out of `.github/workflows/*.yml`, and the log names
come from the same `slug()` the capture wrapper itself uses.

What counts as a gate here, and what does not:

* `captured-gate` - a step that runs `ci_gate_capture.py --gate NAME`; the
  wrapper writes `ci-logs/<slug>.log` and `ci-logs/gates/<slug>.status`.
* `verifier` - a step that writes its own log via `--log-file` and states its own
  `--min-passed` floor (the Rust suite's three verifiers).
* `shell-gate` - a step that writes the same gate<TAB>exit<TAB>log record itself,
  without the wrapper (the frontend job's install, typecheck and approval-guard
  steps). Its gate name, log and status path are read from the `printf` line that
  writes the record; each path operand is read as one shell word - a matching pair
  of quotes is removed and a trailing `;` is not part of the path - so a quoted
  record reports the path it names. Discovery needs the write, not a mention: a
  step that only reads or prints a status path is not a gate. A step that writes
  such a record without a readable one is a contradiction (`problems()`), never a
  silent omission, and a step writes exactly one record: a second one is a
  contradiction naming both, never a first-match pick.

Everything else is deliberately *not* a gate and is recorded as a step only:
`setup`, `summary`, `upload`, `named-step` (attributable by step id, records
nothing) and `console-step` (neither a record nor an id, so a failure there can
only be read in the job console). Adding a frontend-style gate therefore shows up
in the count, and deleting or renaming one breaks it.

    python scripts/ci_gate_inventory.py --check        # validate, exit 1 on drift
    python scripts/ci_gate_inventory.py --markdown     # readable table
    python scripts/ci_gate_inventory.py > inventory.json

What it records per job, in declaration order:

* `position` - 1-based declaration order inside the job, the order the summary
  lists step outcomes in;
* `kind` - `captured-gate`, `verifier`, `shell-gate`, `summary`, `upload`,
  `named-step` (attributable by step id) or `console-step` (neither, so a failure
  there can only be read in the job console);
* `step_id`, `command`, `log`, `status`, and the thresholds carried by the
  command (`--min-passed`, `--allow-zero`, `--filter`, `--test-target`).

`--check` asserts only things the workflows can contradict on their own: unique
step ids per workflow, every captured gate carrying a derived log and status
path, every status record written by exactly one gate, the delivery block keeping
its sixteen sub-gates in order, the Rust suite declaring a floor, and the visual
gate keeping a threshold. It never restates a
floor as a constant - a threshold here is a report of what the YAML says.
"""

from __future__ import annotations

import json
import re
import sys
import pathlib

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import test_ci_log_archive as archive  # noqa: E402  (the repository's workflow reader)
from ci_gate_summary import DEFAULT_LOG_DIR, slug  # noqa: E402  (the wrapper's own naming)

WORKFLOWS = {
    "ci": ROOT / ".github" / "workflows" / "ci.yml",
    "visual": ROOT / ".github" / "workflows" / "visual.yml",
    "release": ROOT / ".github" / "workflows" / "release.yml",
}

CAPTURE = re.compile(r'ci_gate_capture\.py\s+--gate\s+"([^"]+)"')
LOG_FILE = re.compile(r"--log-file\s+(\S+)")
MIN_PASSED = re.compile(r"--min-passed\s+(\d+)")
TEST_TARGET = re.compile(r"--test-target\s+(\S+)")
FILTER = re.compile(r"--filter\s+(\S+)")
THRESHOLD = re.compile(r"maxDiffPixelRatio:\s*([0-9.]+)")
DELIVERY_SUB_GATES = 16


def command_of(step: dict) -> str:
    return step["run"] or step["fields"].get("run", "")


def status_path(gate: str) -> str:
    return "%s/gates/%s.status" % (DEFAULT_LOG_DIR, slug(gate))


def log_path(gate: str) -> str:
    return "%s/%s.log" % (DEFAULT_LOG_DIR, slug(gate))


# A shell-only gate: the step writes the same gate<TAB>exit<TAB>log record the
# capture wrapper writes, without going through the wrapper. Its three facts are
# declared in the script itself, so they are read from there rather than assumed.
# A path operand as the workflows write it: a closed pair of single or double
# quotes, or one bare word. `>` and `;` end a bare operand, so the redirect and a
# trailing command delimiter are never read as part of the path.
SHELL_PATH = r"(?:\"[^\"]*\"|'[^']*'|[^\s;<>]+)"

SHELL_GATE = re.compile(
    r"printf\s+'%s\\t%s\\t%s\\n'\s+\"(?P<gate>[^\"]+)\"\s+\"\$rc\"\s+"
    r"(?P<log>" + SHELL_PATH + r")\s*>\s*(?P<status>" + SHELL_PATH + r")\s*;?")
# A step is a shell gate when it *writes* one of these records, not when it merely
# names one: a step that reads or prints `ci-logs/gates/*.status` - `cat`, `grep`,
# a comment - is not a gate. The write is a redirect or `tee` whose target is the
# record; if the record is then unreadable it is a contradiction, never an
# omission. Redirects to anything else do not match.
SHELL_WRITE = re.compile(
    r"(?:>>?|\btee\s+(?:-a\s+)?)\s*[\"']?ci-logs/gates/[A-Za-z0-9._-]+\.status")


def shell_path(operand: str) -> str | None:
    """The path an operand names, or None when its quoting is not a closed form.

    Only the ends of the operand are examined, and only when both carry the same
    delimiter: a quote inside the path (`"a'b"`, `'a"b'`) is part of the name, and
    a bare word keeps every character the operand pattern allowed.
    """
    for quote in ('"', "'"):
        if operand.startswith(quote) != operand.endswith(quote):
            return None
        if operand.startswith(quote):
            inner = operand[1:-1]
            return None if quote in inner else inner
    return operand


def shell_gates(run: str) -> list[dict]:
    """Every record a shell-only step writes, in the order it writes them.

    A step is allowed exactly one. Returning all of them keeps a second record
    visible to `problems()`, which refuses the step: picking the first match here
    would lose a gate while the inventory still reported itself consistent.
    """
    return [{"gate": found.group("gate"),
             "log": shell_path(found.group("log")),
             "status": shell_path(found.group("status"))}
            for found in SHELL_GATE.finditer(run)]


def classify(step: dict, run: str) -> str:
    if "ci_gate_summary.py" in run:
        return "summary"
    if step["fields"].get("uses", "").startswith("actions/upload-artifact"):
        return "upload"
    if CAPTURE.search(run):
        return "captured-gate"
    if "ci_rust_verify.py" in run:
        return "verifier"
    # Any step that writes a gate record is a gate, whether or not it carries an
    # id: the record is what the summary reports, so an id-less one would be an
    # unattributable gate rather than a non-gate. Reading one is not writing one.
    if SHELL_WRITE.search(run):
        return "shell-gate"
    if step["fields"].get("id"):
        return "named-step"
    return "console-step" if run.strip() else "setup"


def thresholds_of(text: str) -> dict:
    """The floors and selections carried by one command."""
    thresholds: dict = {}
    floor = MIN_PASSED.search(text)
    if floor:
        thresholds["min_passed"] = int(floor.group(1))
    if "--allow-zero" in text:
        thresholds["allow_zero"] = True
    targets = TEST_TARGET.findall(text)
    if targets:
        thresholds["test_targets"] = targets
    selected = FILTER.search(text)
    if selected:
        thresholds["filter"] = selected.group(1)
    return thresholds


def captured_gates(run: str) -> list[dict]:
    """Every `--gate` in one step, with its own command slice.

    A step can run several gates (the delivery gate runs sixteen). Reading the
    floors from the whole block would attribute the first sub-gate's floor to
    every later one, so each gate is parsed from the text up to the next
    `ci_gate_capture.py` - its own invocation, not its neighbour's.
    """
    matches = list(CAPTURE.finditer(run))
    found: list[dict] = []
    for index, match in enumerate(matches):
        end = matches[index + 1].start() if index + 1 < len(matches) else len(run)
        gate = match.group(1)
        entry = {"gate": gate, "log": log_path(gate), "status": status_path(gate)}
        thresholds = thresholds_of(run[match.start():end])
        if thresholds:
            entry["thresholds"] = thresholds
        found.append(entry)
    return found


def step_entry(step: dict, position: int) -> dict:
    run = command_of(step)
    entry: dict = {
        "position": position,
        "name": step["name"],
        "kind": classify(step, run),
        "step_id": step["fields"].get("id") or None,
        "command": run.strip(),
    }
    gates_here = CAPTURE.findall(run)
    # A step-level threshold is only unambiguous when the step runs one command.
    if len(gates_here) <= 1:
        thresholds = thresholds_of(run)
        if thresholds:
            entry["thresholds"] = thresholds
    log = LOG_FILE.search(run)
    if log:
        entry["log"] = log.group(1)
    if entry["kind"] == "captured-gate":
        entry["gates"] = captured_gates(run)
    elif entry["kind"] == "shell-gate":
        entry["gates"] = shell_gates(run)
    return entry


def parse_workflows(texts: dict[str, str]) -> dict:
    report: dict = {"workflows": {}, "problems": []}
    for name, text in texts.items():
        jobs = archive.parse_jobs(text)
        if not jobs:
            report["problems"].append("%s.yml declares no jobs" % name)
            continue
        parsed: dict = {}
        for job, steps in jobs.items():
            entries = [step_entry(step, position) for position, step in enumerate(steps, start=1)]
            parsed[job] = {
                "order": entries,
                "artifacts": sorted(
                    {step["with"]["name"] for step in steps if step["with"].get("name")}
                ),
            }
        report["workflows"][name] = parsed
    threshold = THRESHOLD.search(texts.get("visual", "") + THRESHOLD_SOURCE)
    if threshold:
        report["visual_threshold"] = float(threshold.group(1))
    return report


# The threshold lives in `playwright.config.ts`, not in a workflow; it is read
# from that file at build time, never restated here.
THRESHOLD_SOURCE = ""


def build(texts: dict[str, str], threshold_text: str = "") -> dict:
    global THRESHOLD_SOURCE
    THRESHOLD_SOURCE = "\n" + threshold_text
    try:
        return parse_workflows(texts)
    finally:
        THRESHOLD_SOURCE = ""


def gates(report: dict) -> list[dict]:
    """Every gate, flattened, in workflow then declaration order."""
    found: list[dict] = []
    for workflow, jobs in report["workflows"].items():
        for job, body in jobs.items():
            for entry in body["order"]:
                if entry["kind"] == "captured-gate":
                    for gate in entry["gates"]:
                        found.append({
                            "workflow": workflow,
                            "job": job,
                            "position": entry["position"],
                            "name": entry["name"],
                            "step_id": entry["step_id"],
                            "kind": "captured-gate",
                            "gate": gate["gate"],
                            "log": gate["log"],
                            "status": gate["status"],
                            "thresholds": gate.get("thresholds", {}),
                        })
                elif entry["kind"] == "verifier":
                    found.append({
                        "workflow": workflow,
                        "job": job,
                        "position": entry["position"],
                        "name": entry["name"],
                        "step_id": entry["step_id"],
                        "kind": "verifier",
                        "gate": entry["name"],
                        "log": entry.get("log", ""),
                        "status": "",
                        "thresholds": entry.get("thresholds", {}),
                    })
                elif entry["kind"] == "shell-gate":
                    for gate in entry.get("gates", []):
                        found.append({
                            "workflow": workflow,
                            "job": job,
                            "position": entry["position"],
                            "name": entry["name"],
                            "step_id": entry["step_id"],
                            "kind": "shell-gate",
                            "gate": gate["gate"],
                            "log": gate["log"],
                            "status": gate["status"],
                            "thresholds": gate.get("thresholds", {}),
                        })
    return found


def repeated_status(report: dict) -> list[str]:
    """Status records written by more than one gate: the summary would confuse them."""
    statuses = [gate["status"] for gate in gates(report) if gate["status"]]
    return sorted({status for status in statuses if statuses.count(status) > 1})


def problems(report: dict) -> list[str]:
    """Contradictions the workflows can settle on their own."""
    issues: list[str] = list(report["problems"])
    for workflow, jobs in report["workflows"].items():
        ids = [entry["step_id"] for body in jobs.values() for entry in body["order"]
               if entry["step_id"]]
        duplicates = sorted({ident for ident in ids if ids.count(ident) > 1})
        if duplicates:
            issues.append("%s.yml reuses step ids: %s" % (workflow, ", ".join(duplicates)))
        for job, body in jobs.items():
            positions = [entry["position"] for entry in body["order"]]
            if positions != list(range(1, len(positions) + 1)):
                issues.append("%s/%s declaration order is not contiguous" % (workflow, job))
            has_summary = any(entry["kind"] == "summary" for entry in body["order"])
            if has_summary and not body["artifacts"]:
                issues.append("%s/%s has a summary but publishes no artifact" % (workflow, job))
            for entry in body["order"]:
                if entry["kind"] == "captured-gate":
                    if not entry.get("gates"):
                        issues.append("%s/%s: a captured gate shares no name" % (workflow, job))
                    for gate in entry.get("gates", []):
                        if not gate["log"] or not gate["status"]:
                            issues.append("%s/%s: %s has no log or status" % (workflow, job, gate["gate"]))
                if entry["kind"] == "shell-gate":
                    # A step that writes a gate record is a gate. One whose record
                    # cannot be read is invisible to the inventory and to the
                    # count, so it is a contradiction, never a silent omission.
                    records = entry.get("gates") or []
                    if not records:
                        issues.append(
                            "%s/%s: %s writes a status record but the inventory cannot read "
                            "its gate name, log or status path" % (workflow, job, entry["name"]))
                    elif len(records) > 1:
                        # One step, one record: the summary attributes a step to one
                        # gate and the archive keys on one log, so a second record
                        # cannot be read back unambiguously. Naming both and refusing
                        # is the only answer that does not lose a gate.
                        issues.append(
                            "%s/%s: %s writes %d gate records, a step may write only one: %s"
                            % (workflow, job, entry["name"], len(records),
                               ", ".join(record["gate"] for record in records)))
                    elif records[0]["log"] is None or records[0]["status"] is None:
                        issues.append(
                            "%s/%s: %s has an unreadable %s operand - a path is a bare "
                            "word or a matching pair of quotes, nothing else"
                            % (workflow, job, records[0]["gate"],
                               "log" if records[0]["log"] is None else "status"))
                    elif not records[0]["log"] or not records[0]["status"]:
                        issues.append("%s/%s: %s has no log or status"
                                      % (workflow, job, records[0]["gate"]))

                if entry["name"] == "Delivery evidence gate":
                    count = len(entry.get("gates", []))
                    if count != DELIVERY_SUB_GATES:
                        issues.append(
                            "%s/%s: the delivery gate runs %d sub-gates, %d expected"
                            % (workflow, job, count, DELIVERY_SUB_GATES)
                        )

    rust = [gate for gate in gates(report) if gate["kind"] == "verifier"]
    if not rust:
        issues.append("no Rust verifier gate was found")
    else:
        # Every verifier states its own floor. A verifier without one is the case
        # this inventory exists to catch: it can pass having run nothing.
        for gate in rust:
            if gate["thresholds"].get("min_passed") is None:
                issues.append("%s declares no --min-passed floor" % gate["name"])
        if not any(gate["workflow"] == "ci" and gate["job"] == "rust-suite" for gate in rust):
            issues.append("the rust-suite job runs no verifier gate")
    if report.get("visual_threshold") is None:
        issues.append("the visual threshold could not be read from playwright.config.ts")
    every_gate = gates(report)
    for status in repeated_status(report):
        owners = [gate["gate"] for gate in every_gate if gate["status"] == status]
        issues.append("more than one gate writes the same status record %s: %s"
                      % (status, ", ".join(owners)))
    return issues


def markdown(report: dict) -> str:
    lines = ["# CI gate inventory", "", "| Workflow | Job | # | Kind | Gate | Step id | Floor | Log |",
             "| --- | --- | --- | --- | --- | --- | --- | --- |"]
    for gate in gates(report):
        floor = gate["thresholds"].get("min_passed")
        lines.append("| %s | %s | %d | %s | %s | %s | %s | `%s` |" % (
            gate["workflow"], gate["job"], gate["position"], gate["kind"], gate["gate"],
            gate["step_id"] or "-", floor if floor is not None else "-", gate["log"]))
    if report.get("visual_threshold") is not None:
        lines += ["", "Visual threshold (maxDiffPixelRatio): %s" % report["visual_threshold"]]
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    texts = {name: path.read_text(encoding="utf-8") for name, path in WORKFLOWS.items()}
    threshold_text = (ROOT / "playwright.config.ts").read_text(encoding="utf-8")
    report = build(texts, threshold_text)
    report["gates"] = gates(report)
    found = problems(report)

    if "--check" in argv:
        for issue in found:
            print("FAIL  %s" % issue)
        if found:
            return 1
        print("ci gate inventory: %d gate(s) across %d job(s), consistent"
              % (len(report["gates"]),
                 sum(len(jobs) for jobs in report["workflows"].values())))
        return 0

    if "--markdown" in argv:
        sys.stdout.write(markdown(report))
        return 0

    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
