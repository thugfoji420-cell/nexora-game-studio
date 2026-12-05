"""Regression: the approved re-scorer digest must not depend on line endings.

The original C2 approval pinned `rescore.sha256` to the SHA-256 of the **raw
bytes** of a CRLF working copy. `.gitattributes` pins `* text=auto eol=lf`, so a
clean checkout and CI both receive LF, the freshly-produced receipt raced a
different digest, and the guard failed before it ever ran the differential:

    FAIL  the baseline was approved for a different standalone scorer

This suite rebuilds the *committed* C2 bytes (`git archive 1d8580b`, i.e. what a
checkout gets) and overlays the fixed scripts, so the original failure is
reproduced against the real LF source rather than against this working tree. It
then proves the opposite for both endings, and that the fix did not blunt any
detection the guard already had.

    python scripts/test_scorer_parity_digest_portability.py
"""
import hashlib
import importlib.util
import io
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
BASE_COMMIT = "1d8580b"

FIXED_SCRIPTS = ("scorer_contract_fingerprint.py", "scorer_parity_check.py",
                 "test_scorer_parity_guard.py")
APPROVED_PROCESSOR_SHA = "8105ffe5f1883965384401bfd5e309ad5b48610813af3d9981f96d4e81769a76"
APPROVED_CONTRACT = "88d47e97175998b612412c96c7b79af58ef9580ea7eb97f790c8a6943f0689ca"
CANONICAL_RESCORE_SHA = "a156c0f0d4f5fcc44855bc641d603e7efb663194efe7e8bb3426c044b039e29f"
OLD_RECEIPT = "60c471c03946-88d47e971759.json"

# The exact rejection a scoring-body mutation must provoke, as the guard prints
# it: one headline, then one bullet per drifted component, produced by
# `scorer_contract_fingerprint.compare` as "<name>: scoring body CHANGED (line N)".
DRIFT_HEADLINE = "FAIL  the production scoring contract drifted from the approved baseline"
DRIFT_FINDING = re.compile(
    r"^\s*-\s+calculate_quality_score: scoring body CHANGED \(line \d+\)$")



def is_contract_drift(output):
    """True only for the drift diagnosis this mutation has to produce.

    Both halves are required: the headline *and* the bullet naming the mutated
    component with its exact wording. That keeps everything else out — a generic
    "CHANGED", an unrelated message that merely mentions "contract", the correct
    headline naming a different component, and any other failure mode at all.
    The line number is matched as a pattern rather than a literal so a legitimate
    re-approval that moves the function is not mistaken for a regression.
    """
    return DRIFT_HEADLINE in output and any(
        DRIFT_FINDING.match(line) for line in output.splitlines())


checks = [0]
failures = []


def check(name, ok, detail=""):
    checks[0] += 1
    if ok:
        print("PASS  %s" % name)
    else:
        print("FAIL  %s  [%s]" % (name, detail))
        failures.append(name)


def load_contract():
    spec = importlib.util.spec_from_file_location(
        "portability_contract", HERE / "scorer_contract_fingerprint.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


contract = load_contract()


def as_lf(path):
    return path.read_bytes().replace(b"\r\n", b"\n")


def as_crlf(data):
    return data.replace(b"\n", b"\r\n")


def committed(rel_path):
    """The bytes a clean checkout receives for a path at the C2 commit."""
    return subprocess.run(["git", "-C", str(REPO), "show",
                           "%s:%s" % (BASE_COMMIT, rel_path)],
                          capture_output=True, check=True).stdout


def build_tree(root, line_ending):
    """Repository-shaped tree: committed bytes, fixed scripts, current approval."""
    archive = subprocess.run(["git", "-C", str(REPO), "archive", "--format=tar",
                              BASE_COMMIT], capture_output=True, check=True).stdout
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        tar.extractall(str(root))
    data = {
        "scripts/scorer_contract_fingerprint.py": as_lf(HERE / "scorer_contract_fingerprint.py"),
        "scripts/scorer_parity_check.py": as_lf(HERE / "scorer_parity_check.py"),
        "scripts/test_scorer_parity_guard.py": as_lf(HERE / "test_scorer_parity_guard.py"),
        "scripts/scorer_parity_baseline.json": as_lf(HERE / "scorer_parity_baseline.json"),
        "scripts/scorer_parity_receipts/%s-%s.json" % (CANONICAL_RESCORE_SHA[:12],
                                                       APPROVED_CONTRACT[:12]):
            as_lf(HERE / "scorer_parity_receipts" /
                  ("%s-%s.json" % (CANONICAL_RESCORE_SHA[:12], APPROVED_CONTRACT[:12]))),
    }
    for rel, blob in data.items():
        target = root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(blob)
    if line_ending == "crlf":
        for rel in ("scripts/rescore_nexora_2_1.py",
                    "src-tauri/blender/nexora_mesh_processor.py") + \
                   tuple("scripts/%s" % name for name in FIXED_SCRIPTS):
            target = root / rel
            target.write_bytes(as_crlf(as_lf(target)))
    return root


def run_guard(root):
    completed = subprocess.run(
        [sys.executable, str(root / "scripts" / "test_scorer_parity_guard.py"),
         "--check", "--rescore", str(root / "scripts" / "rescore_nexora_2_1.py")],
        cwd=str(root), capture_output=True, text=True, encoding="utf-8", errors="replace")
    return completed.returncode, completed.stdout + completed.stderr


def main():
    baseline = json.loads((HERE / "scorer_parity_baseline.json").read_text(encoding="utf-8"))
    root = pathlib.Path(tempfile.mkdtemp(prefix="parity-portability-"))
    try:
        # ---- the digest rule itself -------------------------------------
        lf = root / "rescore-lf.py"
        crlf = root / "rescore-crlf.py"
        lf.write_bytes(committed("scripts/rescore_nexora_2_1.py"))
        crlf.write_bytes(as_crlf(lf.read_bytes()))
        digest_lf = contract.source_sha256(lf)
        digest_crlf = contract.source_sha256(crlf)
        print("canonical rescore digest (LF):   %s" % digest_lf)
        print("canonical rescore digest (CRLF): %s" % digest_crlf)
        check("LF and CRLF copies hash identically", digest_lf == digest_crlf,
              "%s != %s" % (digest_lf, digest_crlf))
        check("the canonical digest is the approved one",
              digest_lf == CANONICAL_RESCORE_SHA == (baseline.get("rescore") or {}).get("sha256"),
              digest_lf)
        check("raw bytes really do differ (the normalisation is doing work)",
              hashlib.sha256(lf.read_bytes()).hexdigest()
              != hashlib.sha256(crlf.read_bytes()).hexdigest())

        proc_lf = root / "processor-lf.py"
        proc_crlf = root / "processor-crlf.py"
        proc_lf.write_bytes(committed("src-tauri/blender/nexora_mesh_processor.py"))
        proc_crlf.write_bytes(as_crlf(proc_lf.read_bytes()))
        check("the approved processor digest is unchanged",
              baseline.get("source_sha256_at_approval") == APPROVED_PROCESSOR_SHA,
              baseline.get("source_sha256_at_approval"))
        check("the processor digest is line-ending independent",
              contract.source_sha256(proc_lf) == contract.source_sha256(proc_crlf)
              == APPROVED_PROCESSOR_SHA)
        check("the approved contract digest is unchanged",
              baseline.get("contract_digest") == APPROVED_CONTRACT,
              baseline.get("contract_digest"))

        # ---- control: the unfixed commit, on the bytes a checkout gets ---
        # If this passed, the suite would prove nothing about the defect; it is
        # the exact state the C2 review measured as red.
        control = root / "tree-committed"
        control.mkdir()
        archive = subprocess.run(["git", "-C", str(REPO), "archive", "--format=tar",
                                  BASE_COMMIT], capture_output=True, check=True).stdout
        with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
            tar.extractall(str(control))
        code, output = run_guard(control)
        print("\n--- control: unfixed committed bytes, LF ---\n%s" % output.strip())
        check("control reproduces the original failure on committed LF bytes",
              code == 1, "exit %s" % code)
        check("control fails for the original reason",
              "different standalone scorer" in output, output.strip()[-160:])

        # ---- the fix, in a tree holding the committed LF bytes ----------
        lf_tree = build_tree(root / "tree-lf", "lf")
        code, output = run_guard(lf_tree)
        print("\n--- guard, LF checkout (committed bytes) ---\n%s" % output.strip())
        check("LF checkout passes", code == 0, "exit %s" % code)
        check("LF checkout still covers 108 fixtures and 1778 mutations",
              "108 fixtures, 1778 mutations, 0 failed" in output, output.strip()[-160:])

        crlf_tree = build_tree(root / "tree-crlf", "crlf")
        code, output = run_guard(crlf_tree)
        print("\n--- guard, CRLF checkout ---\n%s" % output.strip())
        check("CRLF checkout passes", code == 0, "exit %s" % code)
        check("CRLF checkout reaches the same totals",
              "108 fixtures, 1778 mutations, 0 failed" in output, output.strip()[-160:])

        # ---- detections the fix must not have blunted -------------------
        tampered = lf_tree / "scripts" / "rescore_nexora_2_1.py"
        original = tampered.read_bytes()
        tampered.write_bytes(original.replace(b"def main(", b"def main_moved(", 1))
        code, output = run_guard(lf_tree)
        check("a changed re-scorer is still rejected", code == 1, "exit %s" % code)
        check("the rejection names the standalone scorer",
              "different standalone scorer" in output, output.strip()[-160:])
        tampered.write_bytes(original)

        mutated = lf_tree / "src-tauri" / "blender" / "nexora_mesh_processor.py"
        source = mutated.read_bytes()
        mutated.write_bytes(source.replace(b"mat_score += 12", b"mat_score += 13", 1))
        code, output = run_guard(lf_tree)
        check("a changed scoring body is still rejected", code == 1, "exit %s" % code)
        check("the rejection is the exact contract-drift diagnosis for that component",
              is_contract_drift(output), output.strip()[-200:])
        mutated.write_bytes(source)

        # The predicate above must not be satisfiable by anything else. These
        # controls are synthetic so they cannot depend on the tree's state.
        check("a generic CHANGED line is not contract drift",
              not is_contract_drift(
                  "FAIL  the baseline could not be read\n  - something CHANGED (line 1)"))
        check("an unrelated message mentioning contract is not contract drift",
              not is_contract_drift(
                  "FAIL  the baseline was approved for a different standalone scorer\n"
                  "  - the parity receipt was produced for a different contract"))
        check("drift in a different component is not this mutation's diagnosis",
              not is_contract_drift(
                  DRIFT_HEADLINE + "\n  - _ao_credit: scoring body CHANGED (line 5134)"))

        # A baseline that records the superseded CRLF receipt must fail: that is
        # exactly the state the fix repairs, so it must never pass silently.
        stale = lf_tree / "scripts" / "stale-baseline.json"
        document = dict(baseline)
        document["parity_receipt"] = OLD_RECEIPT
        stale.write_text(json.dumps(document), encoding="utf-8")
        spec = importlib.util.spec_from_file_location(
            "portability_guard", lf_tree / "scripts" / "test_scorer_parity_guard.py")
        guard = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(guard)
        stale_code = guard.check_parity(
            repo_root=lf_tree,
            rescore_path=str(lf_tree / "scripts" / "rescore_nexora_2_1.py"),
            baseline_path=stale,
            receipts_dir=lf_tree / "scripts" / "scorer_parity_receipts")
        check("a baseline naming the superseded CRLF receipt is refused",
              stale_code == 1, "exit %s" % stale_code)
    finally:
        shutil.rmtree(str(root), ignore_errors=True)

    print("\nparity digest portability: %d checks, %d failed" % (checks[0], len(failures)))
    for failure in failures:
        print("FAILED %s" % failure)
    return 0 if not failures else 1


if __name__ == "__main__":
    raise SystemExit(main())
