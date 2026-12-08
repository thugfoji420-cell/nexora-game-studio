"""Static checks for the frontend typecheck CI gate and its configuration.

This does not run the TypeScript compiler and does not claim a hosted CI result:
it verifies that the workflow job exists, installs from the committed lockfile
with `npm ci`, runs the declared `typecheck` script, and stays a Node-only job
with no build, deployment, engine or secret usage. It also checks that the
lockfile and tsconfig it depends on are the ones the repository declares.

Run: python scripts/test_ci_typecheck_gate.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHECKS: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    CHECKS.append((name, bool(ok), detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  [{detail}]" if detail and not ok else ""))


def run_block(workflow: str, step_name: str) -> list[str]:
    """The statements of a step's literal `run:` block, located by display name."""
    lines = workflow.splitlines()
    header = "- name: " + step_name
    start = next((i for i, line in enumerate(lines) if line.strip() == header), None)
    if start is None:
        return []
    steps_indent = len(lines[start]) - len(lines[start].lstrip())
    block: list[str] = []
    for index in range(start + 1, len(lines)):
        line = lines[index]
        stripped = line.strip()
        indent = len(line) - len(line.lstrip())
        if stripped and indent <= steps_indent:
            break
        if stripped == "run: |":
            body_indent = indent
            for inner in lines[index + 1:]:
                inner_indent = len(inner) - len(inner.lstrip())
                if inner.strip() and inner_indent <= body_indent:
                    break
                if inner.strip():
                    block.append(inner.strip())
            return block
    return block


def main() -> int:
    workflow = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    match = re.search(
        r"^  frontend-typecheck:\n(.*?)(?=^  \S|\Z)", workflow, re.S | re.M
    )
    block = match.group(1) if match else ""
    check("the frontend-typecheck job exists", match is not None)

    timeout = re.search(r"timeout-minutes:\s*(\d+)", block)
    check(
        "the job has a bounded timeout of 20 minutes or less",
        timeout is not None and int(timeout.group(1)) <= 20,
        timeout.group(1) if timeout else "missing",
    )

    runner = re.search(r"runs-on:\s*(\S+)", block)
    check(
        "the job uses a supported hosted runner",
        runner is not None and runner.group(1) in {"ubuntu-latest", "windows-latest"},
        runner.group(1) if runner else "missing",
    )

    check("the job checks out the repository", "actions/checkout@v4" in block)
    check("the job sets up Node", "actions/setup-node@v4" in block)
    check("the job pins a Node version", "node-version:" in block)
    # Both gates tee their output into ci-logs/ so a failure has a downloadable
    # diagnostic instead of a console line someone has to scroll for. The
    # assertion stays on the exact npm invocation and adds the two conditions
    # that keep the pipeline honest: `set -o pipefail`, and an explicit `rc`
    # hand-off before `exit`. A bare `| tee` reports the tee's status and would
    # turn a failing typecheck green, so its absence is a failure here.
    def captured(step_name: str, script: str, log: str) -> bool:
        body = run_block(block, step_name)
        return (
            "set -o pipefail" in body
            and any(line.startswith(f"{script} 2>&1 | tee {log}") for line in body)
            and 'exit "$rc"' in body
        )

    check(
        "the job installs from the lockfile through the log capture",
        captured("Install dependencies from the lockfile", "npm ci", "ci-logs/npm-ci.log"),
    )
    check(
        "the job runs the declared typecheck script through the log capture",
        captured(
            "TypeScript typecheck (strict tsconfig)",
            "npm run typecheck",
            "ci-logs/typecheck.log",
        ),
    )
    # The approval guard's focused suite is the job's third captured gate. It has
    # to be the reviewed direct runner invocation - never an npm script, which the
    # forbidden-command check below rejects in this job - and it has to carry the
    # same pipefail and `rc` hand-off, or a failing guard test would report green.
    check(
        "the job runs the approval guard suite directly through the log capture",
        captured(
            "Autonomous approval guard (focused suite)",
            "./node_modules/.bin/vitest run src/pages/autonomousApprovalGuard.test.ts --configLoader runner",
            "ci-logs/approval-guard.log",
        ),
    )
    check(
        "the captured frontend gates record their status for the job summary",
        block.count("ci-logs/gates/") >= 2
        and block.count("printf '%s") >= 2
        and block.count('exit "$rc"') >= 2,
    )
    check(
        "the job does not build, deploy, run engines or cargo",
        not re.search(
            r"vite build|npm run build|playwright|tauri|cargo\b|blender|npm run test",
            block,
            re.I,
        ),
    )
    check(
        "the job uses no repository secrets",
        not re.search(r"\$\{\{\s*secrets\.|api[_-]?key", block, re.I),
    )

    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    lock = json.loads((ROOT / "package-lock.json").read_text(encoding="utf-8"))
    check("package-lock.json is lockfileVersion 3", lock.get("lockfileVersion") == 3)
    check(
        "the lockfile describes this package",
        lock.get("name") == package.get("name") and lock.get("version") == package.get("version"),
        f"{lock.get('name')}@{lock.get('version')}",
    )
    resolved = lock.get("packages", {}).get("node_modules/typescript", {}).get("version", "")
    declared = package.get("devDependencies", {}).get("typescript", "")
    check(
        "the resolved TypeScript satisfies the declared range",
        bool(resolved) and bool(declared) and declared.lstrip("^~").split(".")[:2] == resolved.split(".")[:2],
        f"declared={declared} resolved={resolved}",
    )
    check(
        "the typecheck script is exactly the compiler with no emit",
        package.get("scripts", {}).get("typecheck") == "tsc --noEmit",
        package.get("scripts", {}).get("typecheck", ""),
    )

    tsconfig = json.loads((ROOT / "tsconfig.json").read_text(encoding="utf-8"))
    options = tsconfig.get("compilerOptions", {})
    check("tsconfig keeps strict mode on", options.get("strict") is True)
    check("tsconfig emits nothing", options.get("noEmit") is True)
    include = set(tsconfig.get("include", []))
    check(
        "tsconfig typechecks both frontend roots",
        {"src", "server"}.issubset(include),
        str(sorted(include)),
    )

    failed = [name for name, ok, _ in CHECKS if not ok]
    print(f"\nci typecheck gate: {len(CHECKS) - len(failed)} checks, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
