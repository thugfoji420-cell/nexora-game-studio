#!/usr/bin/env python3
"""Contract tests for `scripts/ci_gate_inventory.py`.

The inventory is the repository's answer to "what gates exist, in what order,
with which floors, logs and artifacts". It is only worth having if it is derived
from the workflows rather than restated, so these tests pin the derivation: the
gate names and their declaration order, each floor to the command that carries
it, the log each gate writes, the artifact each job publishes, and the fact that
a workflow can no longer contradict itself without the check failing.

Mutations are applied to copies of the real workflow text and fed back through
the same functions, so a check that silently stopped detecting drift fails here.

Run: python scripts/test_ci_gate_inventory.py
"""

from __future__ import annotations

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import ci_gate_inventory as inventory  # noqa: E402

CHECKS: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    CHECKS.append((name, bool(ok), detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  [{detail}]" if detail and not ok else ""))


TEXTS = {name: path.read_text(encoding="utf-8") for name, path in inventory.WORKFLOWS.items()}
THRESHOLD_SOURCE = (ROOT / "playwright.config.ts").read_text(encoding="utf-8")

# The delivery gate's sixteen sub-gates, in the order the block runs them, with
# each one's own floor. This is the list the inventory must reproduce from the
# workflow - not a list the workflow is generated from.
DELIVERY = [
    ("publication_gate", 13),
    ("r4q_adversarial", 9),
    ("r4r_escape_tests", 13),
    ("r4r_signature_tests", 11),
    ("lod0_evidence", 15),
    ("r4s_tier_tests", 7),
    ("r4t_delivery_tests", 5),
    ("r4u_publication_tests", 14),
    ("r4v_journal_tests", 15),
    ("r4w_fault_tests", 16),
    ("r4x_retention_tests", 10),
    ("r4y_acl_tests", 6),
    ("r4z_marker_tests", 6),
    ("r4aa_orphan_tests", 9),
    ("r4ab_gap_tests", 5),
    ("delivery policy scan", None),
]

# The evidence-contract gates that are not delivery sub-gates, in declaration order.
CONTRACT_GATES = [
    ("Scoring contract drift guard", None),
    ("Scoring guard self-test", None),
    ("Scoring rescore-result refusal suite", None),
    ("Scoring digest portability", None),
    ("Every Rust target compiles", None),
    ("Shared contract parity", None),
    ("LOD0 artifact verifier fixtures", None),
    ("Rust contract verifier suite", 60),
    ("CI typecheck gate contract", None),
    ("CI gate inventory contract", None),
    ("Engine test classification policy", None),
    ("Engine test policy contract", None),
    ("Delivery evidence gate contract", None),
]

# The frontend job's shell-only gates, in order. Each writes the gate record
# itself, so the inventory has to read the name, log and status out of the step's
# own `printf` - they are not derived from a capture-wrapper slug.
SHELL_GATES = [
    ("install", "Install dependencies from the lockfile",
     "ci-logs/npm-ci.log", "ci-logs/gates/npm-ci.status"),
    ("typecheck", "TypeScript typecheck (strict tsconfig)",
     "ci-logs/typecheck.log", "ci-logs/gates/typecheck.status"),
    ("approval-guard", "Autonomous approval guard",
     "ci-logs/approval-guard.log", "ci-logs/gates/approval-guard.status"),
]

# The Rust suite's composition gate: `--min-passed` proves the suite ran enough
# tests, this step proves it ran the same ones (`scripts/rust_test_inventory.py
# --check`). Its identity is the workflow's own - step id, the gate name the
# capture wrapper derives the log and status from, and that command - so another
# gate cannot stand in for it while the total stays at 39.
RUST_INVENTORY_GATE = (
    "rust-test-inventory", "Rust test inventory matches the committed manifest",
    "ci-logs/rust-test-inventory-matches-the-committed-manifest.log",
    "ci-logs/gates/rust-test-inventory-matches-the-committed-manifest.status")

# The two contract suites that guard the policy and the manifest checker. Each is
# a gate in its own right - it runs a script, writes a status record and fails the
# job - so each is pinned by step id, gate name, evidence and the script it runs,
# not by the total. A suite that stops being wired must not be able to hide behind
# another captured gate.
SUITE_GATES = [
    ("engine-policy-contract", "Engine test policy contract",
     "ci-logs/engine-test-policy-contract.log",
     "ci-logs/gates/engine-test-policy-contract.status",
     "scripts/test_engine_test_policy.py"),
    ("rust-test-inventory-contract-suite", "Rust test inventory contract suite",
     "ci-logs/rust-test-inventory-contract-suite.log",
     "ci-logs/gates/rust-test-inventory-contract-suite.status",
     "scripts/test_rust_test_inventory.py"),
]


def build(texts: dict[str, str] | None = None, threshold: str = THRESHOLD_SOURCE) -> dict:
    report = inventory.build(texts or TEXTS, threshold)
    report["gates"] = inventory.gates(report)
    return report


def main() -> int:
    report = build()
    gates = report["gates"]

    check("all three workflows parse into their five jobs",
          sorted((workflow, job) for workflow, jobs in report["workflows"].items() for job in jobs)
          == [("ci", "evidence-contract"), ("ci", "frontend-typecheck"), ("ci", "rust-suite"),
              ("release", "windows-installer"), ("visual", "dashboard-screenshot")],
          str(sorted(report["workflows"])))
    check("jobs keep their declaration order", list(report["workflows"]) == ["ci", "visual", "release"],
          str(list(report["workflows"])))
    # 13 evidence-contract gates + 16 delivery sub-gates + 2 Rust captured gates
    # (inventory, its contract suite) + 3 Rust verifiers + 3 frontend shell gates
    # + 1 visual + 3 release = 41.
    check("the inventory finds 41 gates", len(gates) == 41, str(len(gates)))

    evidence = [gate for gate in gates if gate["workflow"] == "ci" and gate["job"] == "evidence-contract"]
    contract = [gate for gate in evidence if gate["gate"] not in {name for name, _ in DELIVERY}]
    check("the evidence-contract gates are listed in declaration order",
          [(gate["gate"], gate["thresholds"].get("min_passed")) for gate in contract] == CONTRACT_GATES,
          str([(gate["gate"], gate["thresholds"].get("min_passed")) for gate in contract]))

    delivery = [gate for gate in gates if gate["step_id"] == "delivery-gate"]
    check("the delivery step reports its sixteen sub-gates in order",
          len(delivery) == 16, str(len(delivery)))
    check("each delivery sub-gate carries its own floor, not the first one's",
          [(gate["gate"], gate["thresholds"].get("min_passed")) for gate in delivery] == DELIVERY,
          str([(gate["gate"], gate["thresholds"].get("min_passed")) for gate in delivery]))
    check("every delivery sub-gate keeps its recorded exit status path",
          all(gate["status"] == "ci-logs/gates/%s.status" % inventory.slug(gate["gate"])
              for gate in delivery),
          str([(gate["gate"], gate["status"]) for gate in delivery][:3]))

    rust = [gate for gate in gates if gate["kind"] == "verifier"]
    check("the three Rust verifiers are inventoried with their own floors and logs",
          [(gate["step_id"], gate["thresholds"].get("min_passed"), gate["log"]) for gate in rust] == [
              ("rust-lib-suite", 2181, "ci-logs/lib-suite.log"),
              ("rust-doc-tests", 0, "ci-logs/doc-tests.log"),
              ("rust-integration-tests", 13, "ci-logs/integration.log"),
          ],
          str([(gate["step_id"], gate["thresholds"].get("min_passed"), gate["log"]) for gate in rust]))
    check("--allow-zero is recorded against the documentation verifier only",
          [gate["step_id"] for gate in rust if gate["thresholds"].get("allow_zero")] == ["rust-doc-tests"],
          str([gate["step_id"] for gate in rust if gate["thresholds"].get("allow_zero")]))
    check("the integration verifier keeps both test targets",
          rust[2]["thresholds"].get("test_targets") == ["respan_export", "workspace_boundary"],
          str(rust[2]["thresholds"]))

    visual = [gate for gate in gates if gate["workflow"] == "visual"]
    check("the visual gate is inventoried with its log",
          len(visual) == 1 and visual[0]["step_id"] == "visual-check"
          and visual[0]["log"] == "ci-logs/visual-regression-check-dashboard-1366x768.log",
          str([(gate["step_id"], gate["log"]) for gate in visual]))
    check("the visual threshold is read from playwright.config.ts, not restated",
          report.get("visual_threshold") == 0.02, str(report.get("visual_threshold")))

    release = [gate for gate in gates if gate["workflow"] == "release"]
    check("the release gates are inventoried in order",
          [gate["gate"] for gate in release] == ["Secret scan", "Frontend tests", "Build installer"],
          str([gate["gate"] for gate in release]))

    rust_inventory = [gate for gate in gates if gate["workflow"] == "ci"
                      and gate["job"] == "rust-suite"
                      and gate["step_id"] == RUST_INVENTORY_GATE[0]]
    rust_inventory_steps = [entry for entry in report["workflows"]["ci"]["rust-suite"]["order"]
                            if entry["step_id"] == RUST_INVENTORY_GATE[0]]
    check("the Rust test inventory gate is pinned by id, name, evidence and command",
          [(gate["kind"], gate["gate"], gate["log"], gate["status"]) for gate in rust_inventory]
          == [("captured-gate",) + RUST_INVENTORY_GATE[1:]]
          and len(rust_inventory_steps) == 1
          and "scripts/rust_test_inventory.py --check" in rust_inventory_steps[0]["command"],
          str(([(gate["kind"], gate["gate"], gate["log"], gate["status"]) for gate in rust_inventory],
               [entry["command"] for entry in rust_inventory_steps])))

    all_steps = [entry for jobs in report["workflows"].values()
                 for body in jobs.values() for entry in body["order"]]
    suite_facts = []
    for step_id, gate_name, log, status, script in SUITE_GATES:
        found = [gate for gate in gates if gate["step_id"] == step_id]
        steps_here = [entry for entry in all_steps if entry["step_id"] == step_id]
        suite_facts.append((
            step_id,
            [(gate["kind"], gate["gate"], gate["log"], gate["status"]) for gate in found],
            len(steps_here),
            bool(steps_here) and script in steps_here[0]["command"]))
    check("both contract suites are captured gates with their own script and evidence",
          suite_facts == [(step_id, [("captured-gate", gate_name, log, status)], 1, True)
                          for step_id, gate_name, log, status, _ in SUITE_GATES],
          str(suite_facts))

    shell = [gate for gate in gates if gate["kind"] == "shell-gate"]
    check("the frontend's three shell gates are inventoried from their own records",
          [(gate["step_id"], gate["gate"], gate["log"], gate["status"]) for gate in shell] == SHELL_GATES,
          str([(gate["step_id"], gate["gate"], gate["log"], gate["status"]) for gate in shell]))
    check("the autonomous approval guard is a gate in its own right",
          any(gate["workflow"] == "ci" and gate["job"] == "frontend-typecheck"
              and gate["step_id"] == "approval-guard"
              and gate["log"] == "ci-logs/approval-guard.log"
              and gate["status"] == "ci-logs/gates/approval-guard.status"
              for gate in gates),
          str([(gate["step_id"], gate["status"]) for gate in gates if gate["job"] == "frontend-typecheck"]))

    check("every gate names a log", all(gate["log"] for gate in gates),
          str([gate["gate"] for gate in gates if not gate["log"]]))
    check("every gate that records an exit status names its record",
          all(gate["status"] for gate in gates if gate["kind"] in ("captured-gate", "shell-gate")),
          str([gate["gate"] for gate in gates
               if gate["kind"] in ("captured-gate", "shell-gate") and not gate["status"]]))

    artifacts = {(workflow, job): body["artifacts"]
                 for workflow, jobs in report["workflows"].items()
                 for job, body in jobs.items()}
    check("each job's artifacts are inventoried",
          artifacts[("ci", "rust-suite")] == ["rust-gate-logs"]
          and artifacts[("visual", "dashboard-screenshot")] == ["dashboard-screenshots", "visual-failure-log"]
          and artifacts[("ci", "evidence-contract")] == [
              "evidence-contract-failure-logs", "suite-runner-hardening-failure-log"],
          str(artifacts))

    entries = [entry for jobs in report["workflows"].values()
               for body in jobs.values() for entry in body["order"]]
    console = [entry["name"] for entry in entries if entry["kind"] == "console-step"]
    check("a step that can only speak in the console is recorded as such",
          console == ["Record the Blender suites as a local requirement",
                     "Visual report path contract"], str(console))
    check("the inventory reports no contradiction in the real workflows",
          inventory.problems(report) == [], str(inventory.problems(report)))

    # --- mutations: each must be detected --------------------------------
    dropped = TEXTS["ci"].replace(
        '          python scripts/ci_gate_capture.py --gate "r4ab_gap_tests" -- python scripts/ci_rust_verify.py --filter r4ab_gap_tests --min-passed 5\n',
        "", 1)
    dropped_report = build({**TEXTS, "ci": dropped})
    check("a delivery sub-gate that disappears is detected",
          dropped != TEXTS["ci"]
          and any("runs 15 sub-gates" in issue for issue in inventory.problems(dropped_report)),
          str(inventory.problems(dropped_report)[:2]))

    duplicated = TEXTS["ci"].replace("        id: rust-doc-tests\n", "        id: rust-lib-suite\n", 1)
    duplicated_report = build({**TEXTS, "ci": duplicated})
    check("a duplicated step id is detected",
          duplicated != TEXTS["ci"]
          and any("reuses step ids: rust-lib-suite" in issue for issue in inventory.problems(duplicated_report)),
          str(inventory.problems(duplicated_report)[:2]))

    unfloored = TEXTS["ci"].replace("--through-manifest --min-passed 2181", "--through-manifest", 1)
    unfloored_report = build({**TEXTS, "ci": unfloored})
    check("a Rust verifier that loses its floor is detected",
          unfloored != TEXTS["ci"]
          and any("declares no --min-passed floor" in issue for issue in inventory.problems(unfloored_report)),
          str(inventory.problems(unfloored_report)[:2]))

    thresholdless = build(threshold="")
    check("a missing visual threshold is detected",
          any("visual threshold" in issue for issue in inventory.problems(thresholdless)),
          str(inventory.problems(thresholdless)[:2]))

    # Swapping another captured gate in for the inventory step keeps the total at
    # 39, so the identity check above - not the count - is what catches it.
    source = TEXTS["ci"]
    start = source.index("      - name: Rust test inventory matches the committed manifest")
    end = source.index("\n      - name:", start + len("      - name: Rust test inventory matches the committed manifest"))
    substitute = (
        "      - name: Substitute rust gate\n"
        "        id: rust-inventory-substitute\n"
        "        run: python scripts/ci_gate_capture.py --gate \"Substitute rust gate\" "
        "-- python scripts/test_ci_typecheck_gate.py\n")
    swapped = build({**TEXTS, "ci": source[:start] + substitute + source[end + 1:]})
    swapped_gates = inventory.gates(swapped)
    swapped_rust = [gate for gate in swapped_gates
                    if gate["job"] == "rust-suite" and gate["kind"] == "captured-gate"]
    check("a substitute gate cannot stand in for the Rust inventory gate at the same total",
          len(swapped_gates) == 41
          and not [gate for gate in swapped_gates if gate["step_id"] == RUST_INVENTORY_GATE[0]]
          and [gate["step_id"] for gate in swapped_rust].count("rust-inventory-substitute") == 1,
          str((len(swapped_gates),
               [(gate["step_id"], gate["gate"]) for gate in swapped_rust])))

    # A removed contract suite must not be maskable by adding another gate: the
    # swap keeps the total at 41 and only the identity check above notices.
    quote = chr(34)
    for step_id, gate_name, log, status, script in SUITE_GATES:
        source = TEXTS["ci"]
        head = "      - name: " + gate_name
        start = source.index(head)
        end = source.index("\n      - name:", start + len(head))
        substitute = (
            "      - name: Substitute " + step_id + "\n"
            "        id: substitute-" + step_id + "\n"
            "        run: python scripts/ci_gate_capture.py --gate " + quote
            + "Substitute " + step_id + quote
            + " -- python scripts/test_ci_typecheck_gate.py\n")
        swapped_suite = build({**TEXTS, "ci": source[:start] + substitute + source[end + 1:]})
        suite_swapped = inventory.gates(swapped_suite)
        check("a substitute gate cannot stand in for the " + gate_name,
              len(suite_swapped) == 41
              and not [gate for gate in suite_swapped if gate["step_id"] == step_id]
              and any(gate["step_id"] == "substitute-" + step_id for gate in suite_swapped),
              str((len(suite_swapped),
                   [gate["step_id"] for gate in suite_swapped
                    if gate["step_id"] == "substitute-" + step_id])))

    # Removing the guard step has to change the inventory: the count drops, the
    # shell-gate list loses its entry, and the literal above no longer matches.
    source = TEXTS["ci"]
    start = source.index("      - name: Autonomous approval guard")
    end = source.index("\n      - name:", start + len("      - name: Autonomous approval guard"))
    without_guard = source[:start] + source[end + 1:]
    stripped = build({**TEXTS, "ci": without_guard})
    stripped_gates = inventory.gates(stripped)
    check("deleting the approval-guard step is detected",
          without_guard != source
          and len(stripped_gates) == 40
          and not any(gate["step_id"] == "approval-guard" for gate in stripped_gates)
          and [gate["step_id"] for gate in stripped_gates if gate["kind"] == "shell-gate"]
          == ["install", "typecheck"],
          str((len(stripped_gates),
               [gate["step_id"] for gate in stripped_gates if gate["kind"] == "shell-gate"])))

    # One step, two records: both must be seen, and the step must be refused rather
    # than reduced to whichever record the parser matched first.
    double_recorded = TEXTS["ci"].replace(
        "      - name: Autonomous approval guard",
        "      - name: Double-recorded gate\n"
        "        id: double-recorded\n"
        "        run: |\n"
        "          printf '%s\\t%s\\t%s\\n' \"First record\" \"$rc\" ci-logs/first.log > ci-logs/gates/first.status\n"
        "          printf '%s\\t%s\\t%s\\n' \"Second record\" \"$rc\" ci-logs/second.log > ci-logs/gates/second.status\n"
        "      - name: Autonomous approval guard", 1)
    double_report = build({**TEXTS, "ci": double_recorded})
    double_gates = [gate for gate in inventory.gates(double_report)
                    if gate["step_id"] == "double-recorded"]
    double_issues = inventory.problems(double_report)
    check("a step that writes two gate records is refused, with both records named",
          double_recorded != TEXTS["ci"]
          and [gate["gate"] for gate in double_gates] == ["First record", "Second record"]
          and any("frontend-typecheck" in issue and "Double-recorded gate" in issue
                  and "writes 2 gate records" in issue
                  and "First record" in issue and "Second record" in issue
                  for issue in double_issues),
          str(([gate["gate"] for gate in double_gates], double_issues[:2])))

    # One step, one record, but written with shell quoting: the path is what the
    # quotes name, not the quotes themselves, and a trailing `;` is a delimiter.
    def record_line(gate: str, log: str, status: str) -> str:
        return ("printf '%s\\t%s\\t%s\\n' \"" + gate + "\" \"$rc\" "
                + log + " > " + status)

    path_cases = [
        ("unquoted", "ci-logs/plain.log", "ci-logs/gates/plain.status",
         "ci-logs/plain.log", "ci-logs/gates/plain.status"),
        ("double-quoted", '"ci-logs/dq.log"', '"ci-logs/gates/dq.status"',
         "ci-logs/dq.log", "ci-logs/gates/dq.status"),
        ("single-quoted", "'ci-logs/sq.log'", "'ci-logs/gates/sq.status'",
         "ci-logs/sq.log", "ci-logs/gates/sq.status"),
        ("quoted with spaces", '"ci-logs/my log.log"', '"ci-logs/gates/my gate.status"',
         "ci-logs/my log.log", "ci-logs/gates/my gate.status"),
        ("trailing semicolon", "ci-logs/semi.log", "ci-logs/gates/semi.status;",
         "ci-logs/semi.log", "ci-logs/gates/semi.status"),
    ]
    wrong_paths = []
    for label, log_operand, status_operand, want_log, want_status in path_cases:
        got = [(record["log"], record["status"])
               for record in inventory.shell_gates(
                   record_line("Gate " + label, log_operand, status_operand))]
        if got != [(want_log, want_status)]:
            wrong_paths.append("%s -> %s" % (label, got))
    check("a record's path operands are read as paths, not as shell syntax",
          bool(path_cases) and not wrong_paths, "; ".join(wrong_paths))

    quoted_step = (
        "      - name: Quoted gate\n"
        "        id: quoted-gate\n"
        "        run: |\n"
        "          " + record_line("Quoted gate", '"ci-logs/quoted gate.log"',
                                       '"ci-logs/gates/quoted.status"') + "\n")
    quoted = build({**TEXTS, "ci": TEXTS["ci"].replace(
        "      - name: Autonomous approval guard",
        quoted_step + "      - name: Autonomous approval guard", 1)})
    quoted_gates = [gate for gate in inventory.gates(quoted) if gate["step_id"] == "quoted-gate"]
    check("a quoted shell gate is inventoried with the path it names and no contradiction",
          [(gate["gate"], gate["log"], gate["status"]) for gate in quoted_gates]
          == [("Quoted gate", "ci-logs/quoted gate.log", "ci-logs/gates/quoted.status")]
          and inventory.problems(quoted) == [],
          str(([(gate["gate"], gate["log"], gate["status"]) for gate in quoted_gates],
               inventory.problems(quoted)[:2])))

    unclosed_step = (
        "      - name: Unclosed quote gate\n"
        "        id: unclosed-quote\n"
        "        run: |\n"
        "          " + record_line("Unclosed quote", "ci-logs/unclosed.log",
                                       '"ci-logs/gates/unclosed.status') + "\n")
    unclosed = build({**TEXTS, "ci": TEXTS["ci"].replace(
        "      - name: Autonomous approval guard",
        unclosed_step + "      - name: Autonomous approval guard", 1)})
    unclosed_gates = [gate for gate in inventory.gates(unclosed)
                      if gate["step_id"] == "unclosed-quote"]
    unclosed_issues = inventory.problems(unclosed)
    check("an unclosed quoted path is refused, naming the step and the operand",
          bool(unclosed_gates) and unclosed_gates[0]["status"] is None
          and any("frontend-typecheck" in issue and "Unclosed quote" in issue
                  and "unreadable status operand" in issue for issue in unclosed_issues),
          str(([(gate["gate"], gate["status"]) for gate in unclosed_gates],
               unclosed_issues[:2])))

    # A read-only reference to a status record is not a gate: discovery needs the
    # write, so `cat`/`grep` and a comment must not manufacture one.
    reader_step = (
        "      - name: Read status only\n"
        "        id: read-status\n"
        "        run: |\n"
        "          cat ci-logs/gates/approval-guard.status\n")
    reader = build({**TEXTS, "ci": TEXTS["ci"].replace(
        "      - name: Autonomous approval guard",
        reader_step + "      - name: Autonomous approval guard", 1)})
    reader_entry = [entry for entry in reader["workflows"]["ci"]["frontend-typecheck"]["order"]
                    if entry["step_id"] == "read-status"]
    check("a step that only reads a status record is not a gate",
          bool(reader_entry) and reader_entry[0]["kind"] == "named-step"
          and not [gate for gate in inventory.gates(reader) if gate["step_id"] == "read-status"]
          and inventory.problems(reader) == [],
          str(([entry["kind"] for entry in reader_entry], inventory.problems(reader)[:2])))

    # --- repeated_status(): one record, one writer -------------------------
    def gate_step(step_id: str, gate: str, log: str, status: str) -> str:
        return ("      - name: " + gate + "\n"
                "        id: " + step_id + "\n"
                "        run: |\n"
                "          " + record_line(gate, log, status) + "\n")

    def with_steps(steps: str) -> dict:
        return build({**TEXTS, "ci": TEXTS["ci"].replace(
            "      - name: Autonomous approval guard",
            steps + "      - name: Autonomous approval guard", 1)})

    shared = with_steps(
        gate_step("first-owner", "First owner", "ci-logs/first.log", "ci-logs/gates/shared.status")
        + gate_step("second-owner", "Second owner", "ci-logs/second.log",
                    "ci-logs/gates/shared.status"))
    shared_issues = inventory.problems(shared)
    check("two gates writing one status record are refused, with both gates named",
          [gate["gate"] for gate in inventory.gates(shared)
           if gate["status"] == "ci-logs/gates/shared.status"] == ["First owner", "Second owner"]
          and any("same status record" in issue and "ci-logs/gates/shared.status" in issue
                  and "First owner" in issue and "Second owner" in issue
                  for issue in shared_issues),
          str(shared_issues[:2]))

    distinct = with_steps(
        gate_step("alpha-owner", "Alpha owner", "ci-logs/alpha.log", "ci-logs/gates/alpha.status")
        + gate_step("beta-owner", "Beta owner", "ci-logs/beta.log", "ci-logs/gates/beta.status"))
    check("distinct status records stay valid",
          [gate["gate"] for gate in inventory.gates(distinct)
           if gate["step_id"] in ("alpha-owner", "beta-owner")] == ["Alpha owner", "Beta owner"]
          and not any("same status record" in issue for issue in inventory.problems(distinct)),
          str(inventory.problems(distinct)[:2]))

    twice = with_steps(
        "      - name: Twice recorded\n"
        "        id: twice-recorded\n"
        "        run: |\n"
        "          " + record_line("Twice A", "ci-logs/a.log", "ci-logs/gates/twice.status") + "\n"
        "          " + record_line("Twice B", "ci-logs/b.log", "ci-logs/gates/twice.status") + "\n")
    twice_issues = inventory.problems(twice)
    check("two records in one step are refused for both the count and the shared record",
          any("writes 2 gate records" in issue and "Twice A" in issue and "Twice B" in issue
              for issue in twice_issues)
          and any("same status record ci-logs/gates/twice.status" in issue
                  and "Twice A" in issue and "Twice B" in issue for issue in twice_issues),
          str(twice_issues[:3]))

    # An unreadable record must not quietly become an invisible gate.
    unreadable = TEXTS["ci"].replace(
        "printf '%s\\t%s\\t%s\\n' \"Autonomous approval guard\"",
        "printf '%s %s %s\\n' \"Autonomous approval guard\"", 1)
    unreadable_report = build({**TEXTS, "ci": unreadable})
    check("an unreadable approval-guard record is a contradiction, not an omission",
          unreadable != TEXTS["ci"]
          and not any(gate["step_id"] == "approval-guard"
                      for gate in inventory.gates(unreadable_report))
          and any("cannot read" in issue and "Autonomous approval guard" in issue
                  for issue in inventory.problems(unreadable_report)),
          str(inventory.problems(unreadable_report)[:2]))

    failed = [name for name, ok, _ in CHECKS if not ok]
    print(f"\nci gate inventory: {len(CHECKS) - len(failed)} checks, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
