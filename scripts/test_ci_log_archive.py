"""Contract tests for the CI failure-log archive step.

The step archived in `.github/workflows/ci.yml` used to merge stdout and stderr
with `2>&1`, so the line order depended on which pipe reader won a race and the
same failure could produce different bytes on different runs. The step now
captures the two streams separately and writes them into labelled sections in a
fixed order: stdout, then stderr, then the optional status diagnostics. That is
deterministic presentation, not a reconstruction of the child's write order, and
nothing here claims chronology.

These checks drive the **real step block** extracted from the workflow with
controlled Python fixtures under the same PowerShell wrapper GitHub uses, so a
change to the capture, composition, diagnostics or exit-code handling has to
keep them passing.

The block is located by `id: suite-hardening`, not by its display name: the
failure-log upload conditions on `steps.suite-hardening.outcome`, so an id
rename would silently stop the upload forever while a name-based test stayed
green. The display name and `shell: pwsh` are asserted on the same step, because
they are what makes it this step and what makes it executable. Mutations of any
of them are checked to be rejected below.

The structural checks parse the workflow's own steps instead of matching loose
substrings, so ``if: always()`` on some unrelated step cannot satisfy the Rust
upload check, a duplicated publisher is caught, and the upload's condition and
settings are compared as fields rather than as text. Several of them are also
exercised against mutated copies of the real workflow: a check that cannot fail
is not coverage.

Steps are located by their stable id or display name and ordered by their
position in the job, never by a fixed step number, so inserting a step cannot
shift what a contract means. An identity that is missing or appears more than
once resolves to "not found" instead of being read arbitrarily, and the
contracts that place the Rust gate regression step relative to the failure-log
upload and the delivery gate are mutated to prove they can fail.

Run: python scripts/test_ci_log_archive.py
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
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
STEP_TITLE = "Suite runner hardening contract"
STEP_ID = "suite-hardening"
STEP_SHELL = "pwsh"
PRODUCT_COMMAND = "python scripts/test_suite_runner_hardening.py"
PRODUCT_ARCHIVE = "ci-logs/suite-runner-hardening.log"
FAILURE_ARTIFACT = "suite-runner-hardening-failure-log"
RUST_ARTIFACT = "rust-gate-logs"
UPLOAD_ACTION = "actions/upload-artifact@v4"
FAILURE_CONDITION = "failure() && steps.suite-hardening.outcome == 'failure'"
CLEANUP_LINE = "finally { try { Remove-Item -LiteralPath $errFile -Force -ErrorAction Stop } catch { } }"
ARCHIVE_STEP_NAME = "CI failure-log archive contract"
ARCHIVE_COMMAND = "python scripts/test_ci_log_archive.py"
# The step's stable attribution id: the job summary names a failure of this step
# from `toJSON(steps)`, so the id is part of the step's identity here too.
ARCHIVE_STEP_ID = "ci-archive-contract"
RUST_GATE_STEP_ID = "rust-gate-contract"
RUST_GATE_STEP_NAME = "CI Rust gate contract"
RUST_GATE_COMMAND = "python scripts/test_ci_rust_verify_gate.py"
DELIVERY_STEP_NAME = "Delivery evidence gate"
# The delivery block's final line. It used to be the bare policy-scan command;
# every sub-gate now runs through the capture wrapper so its own exit status and
# log are recorded, so the anchor moved with it. The anchor is only a position
# marker for the mutation fixtures below - the delivery gate's behaviour is
# covered by `scripts/test_ci_delivery_gate.py`.
DELIVERY_LAST_COMMAND = (
    'python scripts/ci_gate_capture.py --gate "delivery policy scan" -- '
    "python scripts/test_delivery_policy_scan.py"
)
UPLOAD_TAIL = "retention-days: 7"
EMPTY_STEP: dict = {"job": "", "name": "", "fields": {}, "duplicates": [], "with": {}, "run": None}

CHECKS: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    CHECKS.append((name, bool(ok), detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  [{detail}]" if detail and not ok else ""))


# --------------------------------------------------------------- workflow ---


def parse_step(job: str, span: list[str]) -> dict:
    """Parse one step's own fields, `with:` map and literal `run:` block."""
    first = next(line for line in span if line.strip())
    dash_indent = len(first) - len(first.lstrip())
    key_indent = dash_indent + 2
    fields: dict[str, str] = {}
    duplicates: list[str] = []
    with_map: dict[str, str] = {}
    run: str | None = None
    in_with = False
    index = 0
    while index < len(span):
        line = span[index]
        index += 1
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip())
        if indent == dash_indent and stripped.startswith("- "):
            stripped = stripped[2:].strip()
            indent = key_indent
        if indent not in (key_indent, key_indent + 2):
            continue  # deeper block content (a literal `with:` value, say)
        key, sep, value = stripped.partition(":")
        if not sep:
            continue
        key, value = key.strip(), value.strip()
        if indent == key_indent + 2:
            if in_with:
                with_map[key] = value
            continue
        in_with = key == "with"
        if key == "run" and value.startswith("|"):
            block: list[str] = []
            while index < len(span):
                nxt = span[index]
                n_indent = len(nxt) - len(nxt.lstrip())
                if nxt.strip() and n_indent <= key_indent:
                    break
                block.append(nxt)
                index += 1
            while block and not block[-1].strip():
                block.pop()
            content = [ln for ln in block if ln.strip()]
            cut = min(len(ln) - len(ln.lstrip()) for ln in content) if content else 0
            run = "\n".join(ln[cut:] if ln.strip() else "" for ln in block)
        elif not in_with:
            if key in fields:
                duplicates.append(key)
            fields[key] = value
    return {
        "job": job,
        "name": fields.get("name", ""),
        "fields": fields,
        "duplicates": duplicates,
        "with": with_map,
        "run": run,
    }


def parse_jobs(workflow: str) -> dict[str, list[dict]]:
    """Parse the workflow's `jobs:` section into steps.

    A deliberately small indentation-driven reader rather than a YAML
    implementation: it understands job keys, step starts, each step's `key:
    value` fields, its `with:` map and a literal `run:` block. Following
    indentation instead of fixed column counts means reformatting does not break
    it, and a step can never be confused with its neighbour.
    """
    lines = workflow.splitlines()
    start = next((i for i, line in enumerate(lines) if line == "jobs:"), None)
    if start is None:
        return {}
    spans: dict[str, list[list[str]]] = {}
    job: str | None = None
    current: list[str] | None = None
    for line in lines[start + 1:]:
        stripped = line.strip()
        indent = len(line) - len(line.lstrip())
        if not stripped or stripped.startswith("#"):
            if current is not None:
                current.append(line)
            continue
        if indent == 0:
            job, current = None, None
            continue
        if indent == 2 and stripped.endswith(":") and not stripped.startswith("-"):
            job = stripped[:-1]
            spans.setdefault(job, [])
            current = None
            continue
        if job is None:
            continue
        if stripped.startswith("- "):
            current = [line]
            spans[job].append(current)
        elif current is not None:
            current.append(line)
    return {job_name: [parse_step(job_name, span) for span in job_spans] for job_name, job_spans in spans.items()}


def suite_step(workflow: str) -> tuple[dict | None, str]:
    """Return the single step carrying the archived id, or an error."""
    steps = [step for group in parse_jobs(workflow).values() for step in group]
    matches = [step for step in steps if step["fields"].get("id") == STEP_ID]
    if not matches:
        return None, f"no step carries id: {STEP_ID}"
    if len(matches) > 1:
        return None, f"{len(matches)} steps carry id: {STEP_ID}"
    if matches[0]["duplicates"]:
        return None, f"the step repeats its own keys: {matches[0]['duplicates']}"
    return matches[0], ""


def only_id(steps: list[dict], step_id: str) -> int:
    """Index of the single step carrying an id, or -1 when missing or ambiguous."""
    hits = [index for index, step in enumerate(steps) if step["fields"].get("id") == step_id]
    return hits[0] if len(hits) == 1 else -1


def only_name(steps: list[dict], name: str) -> int:
    """Index of the single step carrying a display name, or -1 when ambiguous."""
    hits = [index for index, step in enumerate(steps) if step["name"] == name]
    return hits[0] if len(hits) == 1 else -1


def only_artifact(steps: list[dict], artifact: str) -> int:
    """Index of the single step publishing an artifact name, or -1 when ambiguous."""
    hits = [index for index, step in enumerate(steps) if step["with"].get("name") == artifact]
    return hits[0] if len(hits) == 1 else -1


def step_command(step: dict) -> str:
    """A step's whole command, read from a scalar `run:` or a literal block."""
    literal = step.get("run")
    if literal is not None:
        return normalised(literal)
    return normalised(step["fields"].get("run", ""))


def archive_contract(workflow: str) -> dict[str, bool]:
    """Structural contract, evaluated on parsed steps rather than raw text.

    Every step is located by identity (id, display name or published artifact
    name) and placed by its position in the job, so the contracts are "this step
    runs before that one", not "step number five does something".
    """
    jobs = parse_jobs(workflow)
    evidence = jobs.get("evidence-contract", [])
    suite_at = only_id(evidence, STEP_ID)
    contract_at = only_name(evidence, ARCHIVE_STEP_NAME)
    rust_at = only_id(evidence, RUST_GATE_STEP_ID)
    delivery_at = only_name(evidence, DELIVERY_STEP_NAME)
    upload_at = only_artifact(evidence, FAILURE_ARTIFACT)
    upload = evidence[upload_at] if upload_at >= 0 else EMPTY_STEP
    rust = evidence[rust_at] if rust_at >= 0 else EMPTY_STEP
    delivery = evidence[delivery_at] if delivery_at >= 0 else EMPTY_STEP
    publishers = [
        step
        for group in jobs.values()
        for step in group
        if step["with"].get("name") == FAILURE_ARTIFACT
    ]
    rust_uploads = [
        step for step in jobs.get("rust-suite", []) if step["with"].get("name") == RUST_ARTIFACT
    ]
    return {
        "the workflow still declares the three expected jobs": sorted(jobs)
        == ["evidence-contract", "frontend-typecheck", "rust-suite"],
        "the archive contract test runs immediately after the suite step": suite_at >= 0
        and contract_at == suite_at + 1,
        "the archive contract test runs before the failure-log upload": contract_at >= 0
        and upload_at > contract_at,
        "the failure-log upload keeps its exact action, condition and settings": upload[
            "fields"
        ].get("uses")
        == UPLOAD_ACTION
        and upload["fields"].get("if") == FAILURE_CONDITION
        and upload["with"]
        == {
            "name": FAILURE_ARTIFACT,
            "path": PRODUCT_ARCHIVE,
            "if-no-files-found": "warn",
            "retention-days": "7",
        },
        "exactly one step publishes the failure-log artifact": len(publishers) == 1,
        "the Rust gate log upload stays unconditional inside the Rust job": len(rust_uploads) == 1
        and rust_uploads[0]["fields"].get("uses") == UPLOAD_ACTION
        and rust_uploads[0]["fields"].get("if") == "always()",
        "no step is allowed to fail without failing the job": not any(
            "continue-on-error" in step["fields"] for group in jobs.values() for step in group
        )
        and not any(
            line.strip().startswith("continue-on-error:") for line in workflow.splitlines()
        ),
        # `uses:` steps are identified by their action and carry no display name,
        # so only the named steps can be ambiguous.
        "every named evidence-contract step is declared at most once": bool(
            [step for step in evidence if step["name"]]
        )
        and len({step["name"] for step in evidence if step["name"]})
        == len([step for step in evidence if step["name"]]),
        "step ids are unique across the workflow": len(
            [
                step["fields"]["id"]
                for group in jobs.values()
                for step in group
                if step["fields"].get("id")
            ]
        )
        == len(
            {
                step["fields"]["id"]
                for group in jobs.values()
                for step in group
                if step["fields"].get("id")
            }
        ),
        "the Rust gate contract test is its own step": rust_at >= 0
        and rust["name"] == RUST_GATE_STEP_NAME
        and rust_at not in {suite_at, contract_at, upload_at, delivery_at}
        and RUST_GATE_COMMAND not in (delivery["run"] or ""),
        "the Rust gate contract test runs the regression suite as its whole command": rust_at >= 0
        and step_command(rust) == RUST_GATE_COMMAND,
        "the Rust gate contract test runs after the failure-log upload": rust_at >= 0
        and upload_at >= 0
        and rust_at > upload_at,
        "the Rust gate contract test runs before the delivery evidence gate": rust_at >= 0
        and delivery_at >= 0
        and rust_at < delivery_at,
        "both contract tests run before the delivery evidence gate": contract_at >= 0
        and rust_at >= 0
        and delivery_at >= 0
        and contract_at < delivery_at
        and rust_at < delivery_at,
        "the Rust gate contract test cannot be skipped or tolerated": rust_at >= 0
        and not any(key in rust["fields"] for key in ("if", "continue-on-error")),
    }


# ------------------------------------------------------------------ block ---


def statements(block: str) -> list[str]:
    """Executable lines of the block: blank lines and comments removed.

    Structural checks run on this view so a comment that happens to mention
    `Remove-Item` or `exit` cannot satisfy or poison them.
    """
    return [
        line.strip()
        for line in block.splitlines()
        if line.strip() and not line.strip().startswith("#")
    ]


BRACE_ONLY = re.compile(r"\}|\{|else \{|\} else \{")


def brace_only(line: str) -> bool:
    return bool(BRACE_ONLY.fullmatch(line))


def invocation_capture_adjacent(block: str) -> bool:
    """`$code = $LASTEXITCODE` must directly follow the invocation."""
    lines = statements(block)
    invocations = [i for i, line in enumerate(lines) if PRODUCT_COMMAND in line]
    captures = [i for i, line in enumerate(lines) if line == "$code = $LASTEXITCODE"]
    if len(invocations) != 2 or len(captures) != 1:
        return False
    last_invocation, capture = invocations[1], captures[0]
    if capture < last_invocation:
        return False
    return all(brace_only(line) for line in lines[last_invocation + 1:capture])


def single_final_exit(block: str) -> bool:
    """Exactly one exit, as the last executable statement, with `$code`."""
    lines = statements(block)
    exits = [i for i, line in enumerate(lines) if line.startswith("exit")]
    return exits == [len(lines) - 1] and lines[-1] == "exit $code"


def normalised(text: str) -> str:
    """Collapse runs of whitespace, so reformatting is not a behaviour change."""
    return re.sub(r"\s+", " ", text).strip()


def cleanup_guarded(block: str) -> bool:
    """The temp file must be deleted by the `finally` of the read-back attempt.

    Counting `Remove-Item` occurrences anywhere would pass a block that deletes
    the file only in a success path, or not at all on the failure path. This
    requires the three statements that make the deletion unconditional: the
    try that reads stderr, its catch, and a finally that deletes the file behind
    its own try/catch so cleanup cannot throw out of the finally.
    """
    lines = statements(block)
    readbacks = [
        i for i, line in enumerate(lines) if line.startswith("try { $stderr = @(Get-Content")
    ]
    if len(readbacks) != 1:
        return False
    index = readbacks[0]
    if index + 2 >= len(lines):
        return False
    return (
        lines[index + 1].startswith("catch {")
        and normalised(lines[index + 2]) == normalised(CLEANUP_LINE)
        and sum(1 for line in lines if "Remove-Item" in line) == 1
    )


def composition_order(block: str) -> bool:
    """stdout, then stderr, then the optional status section."""
    code = "\n".join(statements(block))
    stdout_at = code.find('"--- stdout')
    stderr_at = code.find('"--- stderr')
    status_at = code.find('"--- status')
    return 0 <= stdout_at < stderr_at < status_at


# -------------------------------------------------------------- execution ---


def build_wrapper(block: str) -> str:
    """Wrap the block the way GitHub's `shell: pwsh` handler does."""
    body = block.replace(PRODUCT_COMMAND, "python $env:FIXTURE_SCRIPT")
    return (
        "$ErrorActionPreference = 'stop'\n"
        + body
        + "\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) { exit $LASTEXITCODE }\n"
    )


def write_fixture(directory: pathlib.Path, name: str, source: str) -> pathlib.Path:
    path = directory / f"{name}.py"
    path.write_text(source, encoding="utf-8", newline="\n")
    return path


def run_case(
    root: pathlib.Path,
    wrapper: pathlib.Path,
    fixture: pathlib.Path,
    *,
    path_prefix: list[pathlib.Path] | None = None,
    extra_env: dict[str, str] | None = None,
    drop_path: bool = False,
    prepare=None,
) -> dict:
    """Run the wrapped step block once in a fresh directory."""
    case = pathlib.Path(tempfile.mkdtemp(dir=root, prefix="case-"))
    if prepare is not None:
        prepare(case)
    pwsh = shutil.which("pwsh")
    env = dict(os.environ, FIXTURE_SCRIPT=str(fixture))
    env["PATHEXT"] = ".COM;.EXE;.BAT;.CMD;.PS1"
    if path_prefix:
        env["PATH"] = ";".join(str(p) for p in path_prefix)
    elif drop_path:
        env["PATH"] = str(case)
    if extra_env:
        env.update(extra_env)
    completed = subprocess.run(
        [pwsh, "-NoProfile", "-File", str(wrapper)],
        cwd=case,
        env=env,
        capture_output=True,
        timeout=120,
    )
    archive = case / PRODUCT_ARCHIVE
    return {
        "exit": completed.returncode,
        "stdout": completed.stdout.decode("utf-8", "replace"),
        "stderr": completed.stderr.decode("utf-8", "replace"),
        "archive": archive.read_bytes() if archive.is_file() else None,
        "dir": case,
    }


def section(archive: bytes | None, label: str) -> list[str] | None:
    """Return the lines after a section header, or None when it is absent."""
    if archive is None:
        return None
    text = archive.decode("utf-8")
    lines = text.split("\r\n")
    header = f"--- {label}"
    try:
        start = next(i for i, line in enumerate(lines) if line.startswith(header))
    except StopIteration:
        return None
    out: list[str] = []
    for line in lines[start + 1:]:
        if line.startswith("--- "):
            break
        out.append(line)
    while out and out[-1] == "":
        out.pop()
    return out


def header_order(archive: bytes | None) -> list[str]:
    """Return the section headers in the order they appear in the archive."""
    if archive is None:
        return []
    return [
        line.split(" (")[0]
        for line in archive.decode("utf-8", "replace").split("\r\n")
        if line.startswith("--- ")
    ]


def header_line(archive: bytes | None, prefix: str) -> str:
    if archive is None:
        return ""
    for line in archive.decode("utf-8").split("\r\n"):
        if line.startswith(prefix):
            return line
    return ""


def main() -> int:
    if shutil.which("pwsh") is None:
        check("PowerShell 7 (pwsh) is available", False, "pwsh not found on PATH")
        return finish()

    workflow = WORKFLOW.read_text(encoding="utf-8")

    # --- step identity, located by id and pinned in both directions ---------
    step, identity_error = suite_step(workflow)
    check("the suite step is located by its id, exactly once", step is not None, identity_error)
    if step is None:
        return finish()
    check("the step carrying that id is the archive contract's step", step["name"] == STEP_TITLE, step["name"])
    check("the archived step keeps the pwsh shell", step["fields"].get("shell") == STEP_SHELL, str(step["fields"].get("shell")))
    check("the archived step lives in the evidence-contract job", step["job"] == "evidence-contract", step["job"])
    block = step["run"] or ""
    check("the suite step's run block is extractable", bool(block), "run block not found")
    if not block:
        return finish()

    identity_mutations = (
        (
            "a renamed step id is rejected",
            f"        id: {STEP_ID}",
            "        id: suite-hardening-renamed",
        ),
        (
            "a step that loses its pwsh shell is rejected",
            f"        id: {STEP_ID}\n        shell: {STEP_SHELL}",
            f"        id: {STEP_ID}",
        ),
        (
            "a step that loses its id is rejected",
            f"        id: {STEP_ID}\n        shell: {STEP_SHELL}",
            f"        shell: {STEP_SHELL}",
        ),
        (
            "a step that repeats its own id key is rejected",
            f"        id: {STEP_ID}",
            f"        id: {STEP_ID}\n        id: {STEP_ID}",
        ),
        (
            "a second step claiming the same id is rejected",
            "      - name: CI failure-log archive contract",
            f"      - name: Decoy step\n        id: {STEP_ID}\n      - name: CI failure-log archive contract",
        ),
    )
    for name, old, new in identity_mutations:
        mutated = workflow.replace(old, new, 1)
        mutated_step, _ = suite_step(mutated)
        check(
            name,
            mutated != workflow
            and (
                mutated_step is None
                or mutated_step["name"] != STEP_TITLE
                or mutated_step["fields"].get("shell") != STEP_SHELL
            ),
            f"mutation applied={mutated != workflow}",
        )

    # --- structural contract over parsed steps, plus its mutations ----------
    structural = archive_contract(workflow)
    for name, ok in structural.items():
        check(name, ok, "structural contract violated")

    upload_broken = workflow.replace(
        f"        if: {FAILURE_CONDITION}", "        if: steps.suite-hardening.outcome == 'failure'", 1
    )
    duplicate_publisher = workflow.replace(
        "      - name: Delivery evidence gate",
        "      - name: Upload suite runner hardening failure log (duplicate)\n"
        f"        if: {FAILURE_CONDITION}\n"
        f"        uses: {UPLOAD_ACTION}\n"
        "        with:\n"
        f"          name: {FAILURE_ARTIFACT}\n"
        f"          path: {PRODUCT_ARCHIVE}\n",
        1,
    )
    rust_made_conditional = workflow.replace(
        f"      - name: Upload Rust gate logs\n        if: always()",
        f"      - name: Upload Rust gate logs\n        if: success()",
        1,
    )
    tolerant_step = workflow.replace(
        f"        id: {STEP_ID}\n        shell: {STEP_SHELL}",
        f"        id: {STEP_ID}\n        shell: {STEP_SHELL}\n        continue-on-error: true",
        1,
    )
    # The Rust gate regression step is placed by identity, so its position,
    # its id, its command and its failure behaviour are mutated independently.
    rust_block = (
        f"      - name: {RUST_GATE_STEP_NAME}\n"
        f"        id: {RUST_GATE_STEP_ID}\n"
        f"        run: {RUST_GATE_COMMAND}\n"
    )
    # The archive step is placed by identity too: it now carries a stable id for
    # failure attribution, so the block has to name that id or a position mutation
    # silently stops applying.
    archive_block = (
        f"      - name: {ARCHIVE_STEP_NAME}\n"
        f"        id: {ARCHIVE_STEP_ID}\n"
        f"        run: {ARCHIVE_COMMAND}\n"
    )
    delivery_tail = f"          {DELIVERY_LAST_COMMAND}\n"
    upload_tail = f"          {UPLOAD_TAIL}\n"

    rust_after_delivery = workflow.replace(rust_block, "", 1)
    rust_after_delivery_applied = rust_after_delivery != workflow and delivery_tail in rust_after_delivery
    rust_after_delivery = rust_after_delivery.replace(
        delivery_tail, delivery_tail + "\n" + rust_block, 1
    )
    rust_without_id = workflow.replace(f"        id: {RUST_GATE_STEP_ID}\n", "", 1)
    rust_duplicate_id = workflow.replace(
        rust_block,
        rust_block
        + f"      - name: Second Rust gate contract\n"
        + f"        id: {RUST_GATE_STEP_ID}\n"
        + f"        run: {RUST_GATE_COMMAND}\n",
        1,
    )
    rust_tolerant = workflow.replace(
        f"        run: {RUST_GATE_COMMAND}\n",
        f"        continue-on-error: true\n        run: {RUST_GATE_COMMAND}\n",
        1,
    )
    rust_without_command = workflow.replace(f"        run: {RUST_GATE_COMMAND}\n", "", 1)
    archive_after_upload = workflow.replace(archive_block, "", 1)
    archive_after_upload_applied = archive_after_upload != workflow and upload_tail in archive_after_upload
    archive_after_upload = archive_after_upload.replace(
        upload_tail, upload_tail + "\n" + archive_block, 1
    )

    structural_mutations = (
        (
            "an upload that drops its failure condition is rejected",
            "the failure-log upload keeps its exact action, condition and settings",
            upload_broken,
            upload_broken != workflow,
        ),
        (
            "a second publisher of the same artifact is rejected",
            "exactly one step publishes the failure-log artifact",
            duplicate_publisher,
            duplicate_publisher != workflow,
        ),
        (
            "a conditional Rust gate upload is rejected",
            "the Rust gate log upload stays unconditional inside the Rust job",
            rust_made_conditional,
            rust_made_conditional != workflow,
        ),
        (
            "a step allowed to fail on its own is rejected",
            "no step is allowed to fail without failing the job",
            tolerant_step,
            tolerant_step != workflow,
        ),
        (
            "a Rust gate contract step moved after the delivery gate is rejected",
            "the Rust gate contract test runs before the delivery evidence gate",
            rust_after_delivery,
            rust_after_delivery_applied and rust_after_delivery != workflow,
        ),
        (
            "a Rust gate contract step without its id is rejected",
            "the Rust gate contract test is its own step",
            rust_without_id,
            rust_without_id != workflow,
        ),
        (
            "a second step claiming the Rust gate contract id is rejected",
            "the Rust gate contract test is its own step",
            rust_duplicate_id,
            rust_duplicate_id != workflow,
        ),
        (
            "a Rust gate contract step allowed to fail on its own is rejected",
            "the Rust gate contract test cannot be skipped or tolerated",
            rust_tolerant,
            rust_tolerant != workflow,
        ),
        (
            "a Rust gate contract step without its python command is rejected",
            "the Rust gate contract test runs the regression suite as its whole command",
            rust_without_command,
            rust_without_command != workflow,
        ),
        (
            "an archive contract step moved after its upload is rejected",
            "the archive contract test runs before the failure-log upload",
            archive_after_upload,
            archive_after_upload_applied and archive_after_upload != workflow,
        ),
    )
    for name, contract_name, mutated, applied in structural_mutations:
        rejected = applied and not archive_contract(mutated)[contract_name]
        check(name, rejected, f"mutation applied={applied} still_passing={not rejected}")

    # --- block structure ----------------------------------------------------
    lines = statements(block)
    invocations = [line for line in lines if PRODUCT_COMMAND in line]
    check(
        "the block invokes the hardening suite only through its stdout capture",
        len(invocations) == 2 and all(line.startswith("$stdout = @(& python") for line in invocations),
        str(invocations[:3]),
    )
    check(
        "the block writes exactly one archive",
        sum(1 for line in lines if "WriteAllLines" in line) == 1,
        f"WriteAllLines: {sum(1 for line in lines if 'WriteAllLines' in line)}",
    )
    check(
        "the block prints the archive with exactly one console loop",
        sum(1 for line in lines if "Write-Host" in line) == 1,
        f"Write-Host: {sum(1 for line in lines if 'Write-Host' in line)}",
    )
    check("the block's exit is a single final `exit $code`", single_final_exit(block))
    check(
        "the exit status is captured as the next statement after the invocation",
        invocation_capture_adjacent(block),
        "capture is not adjacent to the invocation",
    )
    check(
        "the temporary stderr file is deleted once, from a guarded finally",
        cleanup_guarded(block),
        "cleanup is missing, duplicated or outside the guarded finally",
    )
    check(
        "the block reads no global $Error collection",
        not any("$Error[0]" in line or "$Error.Count" in line for line in lines),
        "stale error state is consulted",
    )
    check("the archive composes stdout, then stderr, then the optional status", composition_order(block))
    check(
        "the block can label a merged capture as combined rather than stdout",
        "--- combined stdout+stderr (ordering unavailable)" in block,
        "the combined label is missing from the composition",
    )

    late_capture = block.replace(
        "$code = $LASTEXITCODE", "Write-Host 'noise'\n$code = $LASTEXITCODE", 1
    )
    unguarded_cleanup = block.replace(CLEANUP_LINE, "", 1)
    detached_cleanup = block.replace(
        CLEANUP_LINE, "try { Remove-Item -LiteralPath $errFile -Force -ErrorAction Stop } catch { }", 1
    )
    hardcoded_exit = block.replace("exit $code", "exit 0", 1)
    status_first = block.replace(
        "$archive = @()",
        '$archive = @()\n$archive += "--- status ($($status.Count) lines) ---"',
        1,
    )
    block_mutations = (
        (
            "a capture placed after another statement is rejected",
            late_capture != block and not invocation_capture_adjacent(late_capture),
        ),
        (
            "a hardcoded exit is rejected",
            hardcoded_exit != block and not single_final_exit(hardcoded_exit),
        ),
        (
            "a temp file left behind is rejected",
            unguarded_cleanup != block and not cleanup_guarded(unguarded_cleanup),
        ),
        (
            "a cleanup that is no longer the read-back finally is rejected",
            detached_cleanup != block and not cleanup_guarded(detached_cleanup),
        ),
        (
            "a status section emitted before the streams is rejected",
            status_first != block and not composition_order(status_first),
        ),
    )
    for name, ok in block_mutations:
        check(name, ok, "the mutation was not detected")

    # --- behaviour ----------------------------------------------------------
    root = pathlib.Path(tempfile.mkdtemp(prefix="ci-log-archive-"))
    wrapper = root / "step.ps1"
    wrapper.write_text(build_wrapper(block), encoding="utf-8", newline="\n")

    pass_fixture = write_fixture(root, "pass", "print('suite says pass')\nraise SystemExit(0)\n")
    fail_fixture = write_fixture(
        root,
        "fail",
        "import sys\n"
        "print('tests ran')\n"
        "print('assertion failed', file=sys.stderr)\n"
        "sys.stdout.flush(); sys.stderr.flush()\n"
        "raise SystemExit(9)\n",
    )
    abrupt_fixture = write_fixture(
        root,
        "abrupt",
        "import os, sys\n"
        "sys.stdout.write('partial stdout\\n'); sys.stdout.flush()\n"
        "sys.stderr.write('partial stderr\\n'); sys.stderr.flush()\n"
        "os._exit(7)\n",
    )
    unicode_fixture = write_fixture(
        root,
        "unicode",
        "import sys\n"
        "print('caf\u00e9 \u65e5\u672c\u8a9e')\n"
        "print('err \u20ac\u00f6', file=sys.stderr)\n"
        "sys.stdout.flush(); sys.stderr.flush()\n"
        "raise SystemExit(4)\n",
    )
    stderr_only_fixture = write_fixture(
        root,
        "stderr-only",
        "import sys\nprint('warn only', file=sys.stderr)\nsys.stderr.flush()\nraise SystemExit(0)\n",
    )

    passing = run_case(root, wrapper, pass_fixture)
    check("a passing suite exits 0", passing["exit"] == 0, str(passing["exit"]))
    check(
        "a passing suite archives its stdout in the stdout section",
        section(passing["archive"], "stdout") == ["suite says pass"],
        repr(passing["archive"])[:200],
    )

    failing_runs = [run_case(root, wrapper, fail_fixture) for _ in range(3)]
    check(
        "a failing suite keeps its own exit code",
        all(run["exit"] == 9 for run in failing_runs),
        str([run["exit"] for run in failing_runs]),
    )
    check(
        "repeated runs of the same failure produce byte-identical archives",
        all(run["archive"] for run in failing_runs)
        and len({run["archive"] for run in failing_runs}) == 1,
        "an archive was missing, or the bytes differ between runs",
    )
    archive = failing_runs[0]["archive"]
    check(
        "stdout content appears only in the stdout section",
        section(archive, "stdout") == ["tests ran"]
        and "assertion failed" not in (section(archive, "stdout") or []),
        repr(archive)[:200],
    )
    check(
        "stderr content appears only in the stderr section",
        section(archive, "stderr") == ["assertion failed"]
        and "tests ran" not in (section(archive, "stderr") or []),
        repr(archive)[:200],
    )
    check(
        "section headers carry the correct line counts",
        header_line(archive, "--- stdout") == "--- stdout (1 lines) ---"
        and header_line(archive, "--- stderr") == "--- stderr (1 lines) ---",
        f"{header_line(archive, '--- stdout')} / {header_line(archive, '--- stderr')}",
    )
    headers = [line for line in (archive or b"").decode("utf-8").split("\r\n") if line.startswith("--- ")]
    check(
        "every section header names a stream and a line count, and nothing else",
        headers
        and all(
            re.fullmatch(
                r"--- (status|stdout|stderr|combined stdout\+stderr \(ordering unavailable\))"
                r" \(\d+ lines\) ---",
                header,
            )
            for header in headers
        ),
        str(headers),
    )
    check(
        "the archive writes stdout and then stderr, in that fixed order",
        header_order(archive) == ["--- stdout", "--- stderr"],
        str(header_order(archive)),
    )

    stderr_only = run_case(root, wrapper, stderr_only_fixture)
    check(
        "a run with no stdout still gets a counted, empty stdout section",
        stderr_only["exit"] == 0
        and header_line(stderr_only["archive"], "--- stdout") == "--- stdout (0 lines) ---"
        and section(stderr_only["archive"], "stdout") == []
        and section(stderr_only["archive"], "stderr") == ["warn only"],
        repr(stderr_only["archive"])[:200],
    )

    abrupt = run_case(root, wrapper, abrupt_fixture)
    check("an abrupt child exit keeps its exit code", abrupt["exit"] == 7, str(abrupt["exit"]))
    check(
        "partial output from both streams survives an abrupt exit",
        section(abrupt["archive"], "stdout") == ["partial stdout"]
        and section(abrupt["archive"], "stderr") == ["partial stderr"],
        repr(abrupt["archive"])[:200],
    )

    unicode_case = run_case(root, wrapper, unicode_fixture)
    expected = (
        "--- stdout (1 lines) ---\r\n"
        "caf\u00e9 \u65e5\u672c\u8a9e\r\n"
        "--- stderr (1 lines) ---\r\n"
        "err \u20ac\u00f6\r\n"
    ).encode("utf-8")
    check(
        "the archive is exact UTF-8 without a BOM",
        unicode_case["exit"] == 4
        and unicode_case["archive"] == expected
        and not (unicode_case["archive"] or b"").startswith(b"\xef\xbb\xbf"),
        repr(unicode_case["archive"])[:200],
    )

    # The temp directory is observed directly: the stderr spool file must be
    # gone once the step finishes, not merely mentioned in a Remove-Item line.
    clean_tmp = root / "clean-tmp"
    clean_tmp.mkdir()
    cleaned = run_case(
        root, wrapper, pass_fixture, extra_env={"TMP": str(clean_tmp), "TEMP": str(clean_tmp)}
    )
    check(
        "the temporary stderr file is gone after a successful run",
        cleaned["exit"] == 0
        and cleaned["archive"] is not None
        and sorted(path.name for path in clean_tmp.iterdir()) == [],
        f"leftovers={sorted(path.name for path in clean_tmp.iterdir())}",
    )
    no_cleanup_wrapper = root / "step-no-cleanup.ps1"
    no_cleanup_wrapper.write_text(
        build_wrapper(block).replace(
            "Remove-Item -LiteralPath $errFile -Force -ErrorAction Stop", ""
        ),
        encoding="utf-8",
        newline="\n",
    )
    dirty_tmp = root / "dirty-tmp"
    dirty_tmp.mkdir()
    leaked = run_case(
        root, no_cleanup_wrapper, pass_fixture, extra_env={"TMP": str(dirty_tmp), "TEMP": str(dirty_tmp)}
    )
    check(
        "the cleanup check detects a block that leaves its temp file behind",
        leaked["archive"] is not None and any(dirty_tmp.iterdir()),
        "the leaked temp file was not observed",
    )

    def make_ci_logs_a_file(case: pathlib.Path) -> None:
        (case / "ci-logs").write_text("not a directory\n", encoding="utf-8")

    denied = run_case(root, wrapper, fail_fixture, prepare=make_ci_logs_a_file)
    check(
        "a denied log directory does not stop the suite or change its exit code",
        denied["exit"] == 9
        and denied["archive"] is None
        and "tests ran" in denied["stdout"]
        and "the failure log directory could not be created" in denied["stderr"],
        f"exit={denied['exit']} archive={denied['archive']}",
    )

    def make_log_a_directory(case: pathlib.Path) -> None:
        (case / "ci-logs").mkdir()
        (case / "ci-logs" / "suite-runner-hardening.log").mkdir()

    unwritable = run_case(root, wrapper, fail_fixture, prepare=make_log_a_directory)
    check(
        "a failed archive write keeps the suite exit code and is reported",
        unwritable["exit"] == 9
        and "the failure log could not be written" in unwritable["stderr"],
        f"exit={unwritable['exit']} stderr={unwritable['stderr'][:120]!r}",
    )

    # A regular file in place of the temp directory makes GetTempFileName throw
    # deterministically, without depending on a machine-specific denied path.
    fake_temp = root / "fake-tmp"
    fake_temp.write_text("not a directory\n", encoding="utf-8")
    no_temp = run_case(
        root, wrapper, fail_fixture, extra_env={"TMP": str(fake_temp), "TEMP": str(fake_temp)}
    )
    degraded = (no_temp["archive"] or b"").decode("utf-8", "replace")
    check(
        "an unavailable stderr temp file does not stop the suite",
        no_temp["exit"] == 9 and "tests ran" in no_temp["stdout"],
        f"exit={no_temp['exit']} stdout={no_temp['stdout'][:160]!r}",
    )
    check(
        "the merged fallback is labelled combined, never as stdout alone",
        header_line(no_temp["archive"], "--- combined stdout+stderr")
        == "--- combined stdout+stderr (ordering unavailable) (2 lines) ---"
        and header_line(no_temp["archive"], "--- stderr")
        == "--- stderr (capture unavailable) ---"
        and not any(line.startswith("--- stdout") for line in degraded.split("\r\n")),
        f"headers={header_order(no_temp['archive'])} "
        f"combined={header_line(no_temp['archive'], '--- combined stdout+stderr')!r}",
    )
    merged_lines = section(no_temp["archive"], "combined stdout+stderr")
    check(
        "the merged fallback keeps every line exactly once",
        sorted(merged_lines or []) == ["assertion failed", "tests ran"],
        repr(merged_lines),
    )
    check(
        "the merged fallback keeps its diagnostics and never claims chronology",
        "capture was unavailable" in degraded
        and "order not guaranteed" in degraded
        and "chronological" not in degraded
        and "degraded" in no_temp["stderr"]
        and "capture was unavailable" in no_temp["stderr"],
        repr(no_temp["stderr"])[:200],
    )

    missing = run_case(root, wrapper, pass_fixture, drop_path=True)
    missing_status = section(missing["archive"], "status") or []
    check(
        "a missing interpreter fails closed with its own diagnostic",
        missing["exit"] == 1
        and "no python executable was found on PATH" in "\n".join(missing_status)
        and "FAIL  launch" in "\n".join(missing_status),
        f"exit={missing['exit']} status={missing_status}",
    )
    check(
        "the suite is not invoked when the interpreter is missing",
        section(missing["archive"], "stdout") == [],
        repr(missing["archive"])[:200],
    )
    check(
        "status diagnostics are archived after both stream sections",
        header_order(missing["archive"]) == ["--- stdout", "--- stderr", "--- status"],
        str(header_order(missing["archive"])),
    )

    bin_dir = root / "badbin"
    bin_dir.mkdir(exist_ok=True)
    (bin_dir / "python.exe").write_text("not an executable\n", encoding="utf-8")
    launch = run_case(root, wrapper, pass_fixture, path_prefix=[bin_dir], drop_path=True)
    launch_status = "\n".join(section(launch["archive"], "status") or [])
    check(
        "a genuine launch failure keeps the invocation's own reason",
        launch["exit"] == 1
        and "FAIL  launch: python could not be started" in launch_status
        and len(launch_status.splitlines()) == 2,
        f"exit={launch['exit']} status={launch_status!r}",
    )

    shim_dir = root / "shim"
    shim_dir.mkdir(exist_ok=True)
    (shim_dir / "python.ps1").write_text("Write-Output 'shim'\n", encoding="utf-8")
    null_status = run_case(root, wrapper, pass_fixture, path_prefix=[shim_dir], drop_path=True)
    null_text = "\n".join(section(null_status["archive"], "status") or [])
    check(
        "a null exit status is its own fail-closed diagnostic, not a launch failure",
        null_status["exit"] == 1
        and "FAIL  status: PowerShell recorded no exit status" in null_text
        and "FAIL  launch" not in null_text,
        f"exit={null_status['exit']} status={null_text!r}",
    )

    shutil.rmtree(root, ignore_errors=True)
    return finish()


def finish() -> int:
    failed = [name for name, ok, _ in CHECKS if not ok]
    print("\nci log archive: %d checks, %d failed" % (len(CHECKS), len(failed)))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
