"""Drift guard: production scoring may not change without a parity review.

The standalone re-scorer (R-4j) reproduces `nexora-score-evidence/2.0` exactly.
That parity silently rots the moment production scoring changes, and a stale
re-scorer is worse than none: it keeps reporting confident numbers for a
contract that no longer exists.

This guard fails when the scoring contract changes without evidence that parity
was re-established. It is deliberately static: it never imports the processor,
never needs `bpy`, and never runs the pipeline.

    python scripts/test_scorer_parity_guard.py --check --rescore <scorer.py>   # CI gate
    python scripts/test_scorer_parity_guard.py            # static-only (advisory)
    python scripts/test_scorer_parity_guard.py --self-test # prove the guard detects drift
    python scripts/test_scorer_parity_guard.py --status    # print what is covered
    python scripts/test_scorer_parity_guard.py --approve --receipt <receipt.json> --rescore <rescore.py>

CI must use `--check`, not the bare command. The bare command is static: it
compares the approved fingerprints with the source and validates the stored
receipt, but it cannot execute anything, so a self-consistent forged baseline
plus a forged receipt describing changed scoring passes it. `--check` re-runs the
differential against the standalone scorer, so the only way to pass is for the
two implementations to actually agree.

Approving a changed contract takes two steps, and neither is a hash edit:

1. `python scripts/scorer_parity_check.py --rescore <rescope.py>` runs the
   differential harness (production scoring vs the standalone scorer) and only
   writes a receipt when every fixture and mutation agrees.
2. `--approve --receipt <that receipt>` records the new fingerprints, but only if
   the receipt's contract digest is the contract *now* in the tree and its
   rescore digest is the rescore *now* on disk.

Known limitation, stated rather than papered over: on the static path the guard
proves that a receipt exists and matches, not that its author really ran the
harness. Pairing a hand-written baseline with a hand-written receipt is a
complete static bypass — it is exactly what R-4l-A demonstrated. `--check`
closes it by executing the differential, which is why CI uses `--check` and this
file says so in three places.
"""

import argparse
import json
import pathlib
import shutil
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import scorer_contract_fingerprint as contract  # noqa: E402

BASELINE = HERE / "scorer_parity_baseline.json"
RECEIPTS = HERE / "scorer_parity_receipts"
MIN_FIXTURES = 12
MIN_MUTATIONS = 200


def _load_baseline(path=BASELINE):
    if not pathlib.Path(path).is_file():
        return None
    try:
        return json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    except ValueError:
        return None


def _receipt_problems(baseline, receipts_dir=RECEIPTS):
    """Why the approval evidence behind this baseline is not acceptable."""
    problems = []
    name = (baseline.get("parity_receipt") or "")
    if not name:
        return ["the baseline records no parity receipt"]
    path = pathlib.Path(receipts_dir) / pathlib.Path(name).name
    if not path.is_file():
        problems.append("the recorded parity receipt %r is missing" % name)
        return problems
    try:
        receipt = json.loads(path.read_text(encoding="utf-8"))
    except ValueError:
        return ["the recorded parity receipt %r is not valid JSON" % name]
    if receipt.get("result") != "exact":
        problems.append("the parity receipt does not record an exact match (%r)"
                        % receipt.get("result"))
    if receipt.get("production_contract_digest") != baseline.get("contract_digest"):
        problems.append("the parity receipt was produced for a different contract "
                        "(%r, baseline %r)" % (receipt.get("production_contract_digest"),
                                              baseline.get("contract_digest")))
    if receipt.get("rescore_sha256") != (baseline.get("rescore") or {}).get("sha256"):
        problems.append("the parity receipt was produced for a different standalone "
                        "scorer (%r, baseline %r)" % (
                            receipt.get("rescore_sha256"),
                            (baseline.get("rescore") or {}).get("sha256")))
    if int(receipt.get("fixtures") or 0) < MIN_FIXTURES:
        problems.append("the parity receipt covers %s fixture(s), fewer than %s"
                        % (receipt.get("fixtures"), MIN_FIXTURES))
    if int(receipt.get("mutations") or 0) < MIN_MUTATIONS:
        problems.append("the parity receipt covers %s mutation(s), fewer than %s"
                        % (receipt.get("mutations"), MIN_MUTATIONS))
    if int(receipt.get("checks_failed") or 0) != 0:
        problems.append("the parity receipt records %s failed check(s)"
                        % receipt.get("checks_failed"))
    return problems


def inspect(repo_root=REPO, baseline_path=BASELINE, receipts_dir=RECEIPTS):
    """Return (ok, findings, baseline) for the current tree."""
    baseline = _load_baseline(baseline_path)
    if baseline is None:
        return False, ["no approved baseline at %s; run --approve with a parity "
                       "receipt to create one" % baseline_path], None
    current = contract.build_contract(repo_root)

    # A baseline whose stored digest does not describe its own components was
    # edited by hand; that is drift in the approval record, not in the source.
    recomputed = contract.approved_shape(
        {"path": baseline.get("source"), "file_sha256": "",
         "contract_digest": "", "functions": baseline.get("functions") or {},
         "constants": baseline.get("constants") or {},
         "external": baseline.get("external") or {}},
        (baseline.get("rescore") or {}).get("sha256"),
        (baseline.get("rescore") or {}).get("path_at_approval"),
        baseline.get("parity_receipt"), baseline.get("approved_at"))
    findings = []
    if recomputed["contract_digest"] != baseline.get("contract_digest"):
        findings.append("the baseline's stored contract digest does not describe its own "
                        "components: the file was edited by hand, not approved")

    findings.extend(contract.compare(baseline, current))
    findings.extend(_receipt_problems(baseline, receipts_dir))
    return not findings, findings, baseline


def check_parity(repo_root=REPO, rescore_path=None, baseline_path=BASELINE,
                 receipts_dir=RECEIPTS):
    """CI gate: the static contract **and** a fresh behavioural differential.

    The static half alone is forgeable: a self-consistent baseline plus a
    hand-written receipt describes whatever contract you like. The behavioural
    half is not: production and the standalone scorer must agree, now, on every
    fixture and mutation. A changed rule that the scorer does not mirror fails
    here even when every stored digest matches.
    """
    ok, findings, baseline = inspect(repo_root, baseline_path, receipts_dir)
    if not ok:
        return _report(findings, baseline)
    if not rescore_path:
        print("FAIL  --check needs --rescore <scorer.py>: a stored baseline cannot "
              "prove parity, so CI must supply the standalone scorer to compare against")
        return 2
    if not pathlib.Path(rescore_path).is_file():
        print("FAIL  standalone scorer not found: %s" % rescore_path)
        return 2
    import scorer_parity_check
    receipt, failures = scorer_parity_check.run(repo_root, str(rescore_path))
    problems = list(failures or [])
    if receipt is None:
        print("FAIL  the differential could not run: %s" % "; ".join(problems))
        return 1
    if receipt.get("result") != "exact" or problems:
        print("FAIL  behavioural parity does NOT hold for this tree: production and the "
              "standalone scorer disagree")
        for problem in problems[:10]:
            print("  - %s" % problem)
        print("""
A stored baseline and a receipt are files, and files can be written by hand. This
check re-ran the differential and it failed, so the approved contract is not the
contract in the tree. Fix the scorer, run
  python scripts/scorer_parity_check.py --rescore <scorer.py> --out <receipt.json>
and then approve that receipt.""")
        return 1
    if receipt.get("production_contract_digest") != baseline.get("contract_digest"):
        print("FAIL  the differential ran against a different contract than the "
              "baseline records (%r vs %r)" % (receipt.get("production_contract_digest"),
                                               baseline.get("contract_digest")))
        return 1
    if receipt.get("rescore_sha256") != (baseline.get("rescore") or {}).get("sha256"):
        print("FAIL  the baseline was approved for a different standalone scorer")
        return 1
    if int(receipt.get("fixtures") or 0) < MIN_FIXTURES:
        print("FAIL  only %s fixtures ran, fewer than the required %s"
              % (receipt.get("fixtures"), MIN_FIXTURES))
        return 1
    if int(receipt.get("mutations") or 0) < MIN_MUTATIONS:
        print("FAIL  only %s mutations ran, fewer than the required %s"
              % (receipt.get("mutations"), MIN_MUTATIONS))
        return 1
    print("PASS  contract unchanged since approval and behavioural parity re-proven: "
          "%s fixtures, %s mutations, 0 failed"
          % (receipt.get("fixtures"), receipt.get("mutations")))
    return 0


def _report(findings, baseline):
    print("scorer contract drift guard")
    print("  baseline contract digest: %s" % (baseline or {}).get("contract_digest"))
    print("  approved rescore sha256:  %s" % ((baseline or {}).get("rescore") or {}).get("sha256"))
    print("  covered components:       %s" % ", ".join(contract.SCORING_FUNCTIONS))
    print("  receipts directory:       %s" % RECEIPTS)
    if not findings:
        print("PASS  production scoring matches the approved contract and the approved "
              "parity receipt")
        return 0
    print("FAIL  the production scoring contract drifted from the approved baseline")
    for finding in findings:
        print("  - %s" % finding)
    print("""
To re-establish parity (this is the only accepted path):
  1. update the standalone scorer so it implements the new contract;
  2. python scripts/scorer_parity_check.py --rescore <scorer.py> --out <receipt.json>
     (writes a receipt only when every fixture and mutation agrees);
  3. python scripts/test_scorer_parity_guard.py --approve --receipt <receipt.json>
     --rescore <scorer.py>
Editing scorer_parity_baseline.json by hand is refused: the guard checks the
stored digest against the components it claims to describe.""")
    return 1


def approve(receipt_path, rescore_path, repo_root=REPO, baseline_path=BASELINE,
            receipts_dir=RECEIPTS):
    """Record a new baseline, but only after re-proving parity right here.

    A receipt on its own is a file anyone can write. Approval therefore re-runs
    the differential harness against the tree as it is *now*: a fabricated
    receipt buys nothing, because the comparison has to actually pass. This is
    the one place the guard executes scoring functions (never the pipeline, never
    Blender); the routine check stays purely static.
    """
    receipt_file = pathlib.Path(receipt_path)
    rescore_file = pathlib.Path(rescore_path)
    if not receipt_file.is_file():
        print("FAIL  receipt not found: %s" % receipt_file)
        return 2
    if not rescore_file.is_file():
        print("FAIL  standalone scorer not found: %s" % rescore_file)
        return 2
    receipt = json.loads(receipt_file.read_text(encoding="utf-8"))
    current = contract.build_contract(repo_root)
    rescore_sha = contract.source_sha256(rescore_file)
    if receipt.get("result") != "exact":
        print("FAIL  the receipt does not record exact parity (%r); refusing to approve"
              % receipt.get("result"))
        return 1
    if receipt.get("production_contract_digest") != current["contract_digest"]:
        print("FAIL  the receipt was produced for a different contract; re-run "
              "scorer_parity_check.py against the current source")
        print("      receipt: %s" % receipt.get("production_contract_digest"))
        print("      current: %s" % current["contract_digest"])
        return 1
    if receipt.get("rescore_sha256") != rescore_sha:
        print("FAIL  the receipt was produced for a different standalone scorer")
        print("      receipt: %s" % receipt.get("rescore_sha256"))
        print("      on disk: %s" % rescore_sha)
        return 1
    import scorer_parity_check
    fresh, failures = scorer_parity_check.run(repo_root, str(rescore_file))
    if fresh is None:
        print("FAIL  parity could not be re-run: %s" % "; ".join(failures))
        return 1
    if fresh.get("result") != "exact" or failures:
        print("FAIL  approval refused: parity does NOT hold for this tree, so no "
              "baseline may record it")
        for failure in failures[:6]:
            print("        %s" % failure)
        print("      a receipt cannot substitute for a passing differential run")
        return 1
    if int(fresh.get("checks_failed") or 0) != 0:
        print("FAIL  approval refused: the fresh differential run recorded failures")
        return 1
    # Parity holds, so the only thing left that can refuse an approval is the
    # path it would record: an approval must describe the repository, not the
    # machine, so a scorer outside the repository cannot be approved.
    try:
        approved_rescore = contract.approved_rescore_path(rescore_file, repo_root)
    except ValueError as error:
        print("FAIL  approval refused: an approval records a repository-relative path, "
              "so the standalone scorer must live inside the repository: %s" % error)
        return 2
    # The receipt file name carries both digests, so an approval for one
    # contract can never overwrite the evidence for another.
    receipts_dir = pathlib.Path(receipts_dir)
    receipts_dir.mkdir(parents=True, exist_ok=True)
    target = receipts_dir / ("%s-%s.json" % (
        receipt.get("rescore_sha256", "")[:12], current["contract_digest"][:12]))
    shutil.copyfile(str(receipt_file), str(target))
    document = contract.approved_shape(current, rescore_sha, approved_rescore,
                                       target.name, time.strftime("%Y-%m-%dT%H:%M:%SZ",
                                                                  time.gmtime()))
    pathlib.Path(baseline_path).write_text(json.dumps(document, indent=2) + "\n",
                                           encoding="utf-8")
    print("APPROVED  baseline written to %s" % baseline_path)
    print("  contract digest: %s" % current["contract_digest"])
    print("  rescore sha256:  %s" % rescore_sha)
    print("  receipt:         %s" % target)
    return 0


# ---------------------------------------------------------------------------
# Self-test: the guard must actually detect the drift it claims to detect, and
# must not fire on edits that cannot change a score.
# ---------------------------------------------------------------------------

MUTATIONS = [
    ("scoring body: material class credit 12 -> 13", True,
     "mat_score += 12  # paint/glass/rubber/chrome all present",
     "mat_score += 13  # paint/glass/rubber/chrome all present"),
    ("coercion: _as_int stops rejecting bool", True,
     "    if isinstance(value, bool) or value is None:\n        return None\n"
     "    if isinstance(value, int):\n        number = value",
     "    if value is None:\n        return None\n    if isinstance(value, int):\n"
     "        number = value"),
    ("helper renamed: _ao_credit -> _ao_credit_v2", True,
     "def _ao_credit(stats):", "def _ao_credit_v2(stats):"),
    ("helper removed", True,
     "def _detail_map_credit(evidence, maximum, derived_credit, kind):",
     "def _detail_map_credit_gone(evidence, maximum, derived_credit, kind):"),
    ("threshold: non-manifold penalty 50 -> 60", True,
     "if non_man > 50:", "if non_man > 60:"),
    ("constant: lightmap floor 0.02 -> 0.01", True,
     "LIGHTMAP_MIN_PADDING_TEXELS = 2.0",
     "LIGHTMAP_MIN_PADDING_TEXELS = 2.0\nLIGHTMAP_MIN_UV_COVERAGE = 0.01"),
    ("comment inside a scoring component", False,
     "    # 6. PBR Material Readiness (30 pts)",
     "    # 6. PBR Material Readiness (30 pts), reformatted comment"),
    ("unrelated function edited", False,
     "def stage_generate_collision(output_dir):",
     "def _an_unrelated_helper_that_scores_nothing():\n    return 1\n\n\n"
     "def stage_generate_collision(output_dir):"),
]


def _mutate(text, old, new):
    if old not in text:
        return None
    return text.replace(old, new, 1)


def self_test():
    failures = []
    checks = [0]

    def check(name, ok, detail=""):
        checks[0] += 1
        print(("PASS  " if ok else "FAIL  ") + name + ("" if ok else "  " + str(detail)))
        if not ok:
            failures.append(name)

    base_text = (REPO / contract.PROCESSOR_REL).read_text(encoding="utf-8", errors="replace")
    baseline = _load_baseline()
    if baseline is None:
        print("FAIL  no baseline to self-test against")
        return 1
    clean = contract.build_contract(REPO)

    root = pathlib.Path(tempfile.mkdtemp(prefix="scorer-guard-selftest-"))
    try:
        # Case 0: the unchanged tree passes.
        ok, findings, _b = inspect(REPO)
        check("unchanged source passes", ok, findings)

        for label, should_detect, old, new in MUTATIONS:
            mutated = _mutate(base_text, old, new)
            if mutated is None:
                check("%s: mutation anchor found" % label, False, repr(old[:40]))
                continue
            tree = root / ("case-%d" % checks[0])
            (tree / contract.PROCESSOR_REL.parent).mkdir(parents=True, exist_ok=True)
            (tree / contract.PROCESSOR_REL).write_text(mutated, encoding="utf-8")
            for rel in (contract.PACKING_REL,):
                shutil.copyfile(str(REPO / rel), str(tree / rel))
            current = contract.build_contract(tree)
            findings = contract.compare(baseline, current)
            digest_moved = current["contract_digest"] != clean["contract_digest"]
            if should_detect:
                check("%s is detected" % label, bool(findings), findings)
                check("%s changes the contract digest" % label, digest_moved,
                      (current["contract_digest"], clean["contract_digest"]))
            else:
                check("%s does NOT trip the guard" % label, not findings, findings)
                check("%s does not change the contract digest" % label, not digest_moved,
                      (current["contract_digest"], clean["contract_digest"]))

        # Position is not contract. An insertion above the scorer moves every
        # component's line number and changes the file digest; the contract
        # digest must not move, and the line numbers must still be recorded for
        # diagnostics.
        moved_text = "# a block that pushes every component down\n\n\n" + base_text
        moved_tree = root / "line-shift"
        (moved_tree / contract.PROCESSOR_REL.parent).mkdir(parents=True, exist_ok=True)
        (moved_tree / contract.PROCESSOR_REL).write_text(moved_text, encoding="utf-8")
        for rel in (contract.PACKING_REL,):
            shutil.copyfile(str(REPO / rel), str(moved_tree / rel))
        moved = contract.build_contract(moved_tree)
        check("line movement changes the file digest",
              moved["file_sha256"] != clean["file_sha256"])
        check("line movement changes the recorded line numbers",
              any((moved["functions"].get(name) or {}).get("lineno")
                  != (clean["functions"].get(name) or {}).get("lineno")
                  for name in contract.SCORING_FUNCTIONS))
        check("line movement does not change the contract digest",
              moved["contract_digest"] == clean["contract_digest"],
              (moved["contract_digest"], clean["contract_digest"]))
        check("line numbers are still recorded for diagnostics",
              all("lineno" in (moved["functions"].get(name) or {})
                  for name in contract.SCORING_FUNCTIONS))

        # A real scoring change must fail the whole guard, not merely produce a
        # message, and it must already be visible in the digest.
        semantic_tree = root / "semantic-change"
        (semantic_tree / contract.PROCESSOR_REL.parent).mkdir(parents=True, exist_ok=True)
        (semantic_tree / contract.PROCESSOR_REL).write_text(
            _mutate(base_text, "if non_man > 50:", "if non_man > 60:"), encoding="utf-8")
        for rel in (contract.PACKING_REL,):
            shutil.copyfile(str(REPO / rel), str(semantic_tree / rel))
        semantic = contract.build_contract(semantic_tree)
        check("a changed scoring rule changes the contract digest",
              semantic["contract_digest"] != clean["contract_digest"])
        ok, findings, _b = inspect(semantic_tree)
        check("a changed scoring rule fails the full guard", not ok, findings)

        # Line numbers in an approval record are metadata: rewriting them alone
        # says nothing about scoring, so it is not "edited by hand". Rewriting a
        # fingerprint is, and must still be refused.
        metadata_only = json.loads(json.dumps(baseline))
        for row in metadata_only.get("functions", {}).values():
            row["lineno"] = 1
        p = root / "metadata-only.json"
        p.write_text(json.dumps(metadata_only), encoding="utf-8")
        ok, findings, _b = inspect(REPO, baseline_path=p)
        check("a baseline whose line numbers merely moved is not hand-edited",
              not any("edited by hand" in f for f in findings), findings)

        forged_fp = json.loads(json.dumps(baseline))
        victim = contract.SCORING_FUNCTIONS[0]
        forged_fp["functions"][victim]["fingerprint"] = "0" * 64
        p = root / "forged-fingerprint.json"
        p.write_text(json.dumps(forged_fp), encoding="utf-8")
        ok, findings, _b = inspect(REPO, baseline_path=p)
        check("a baseline whose fingerprint was edited by hand is refused",
              not ok and any("edited by hand" in f for f in findings), findings)

        # A hash-only baseline update must be refused.
        tampered = dict(baseline)
        tampered["contract_digest"] = "0" * 64
        ok, findings, _b = inspect(REPO, baseline_path=pathlib.Path(tempfile.mkdtemp(
            prefix="guard-baseline-")) / "tampered.json")
        check("missing baseline is refused", not ok, findings)

        tamper_path = root / "tampered-baseline.json"
        tamper_path.write_text(json.dumps(tampered), encoding="utf-8")
        ok, findings, _b = inspect(REPO, baseline_path=tamper_path)
        check("baseline edited by hand is refused", not ok and any(
            "edited by hand" in f for f in findings), findings)

        # A baseline pointing at a missing receipt is refused.
        unreceipted = dict(baseline)
        unreceipted["parity_receipt"] = "does-not-exist.json"
        p = root / "unreceipted.json"
        p.write_text(json.dumps(unreceipted), encoding="utf-8")
        ok, findings, _b = inspect(REPO, baseline_path=p)
        check("baseline without a matching parity receipt is refused",
              not ok and any("receipt" in f for f in findings), findings)

        # Approval refuses a receipt for another contract.
        wrong = root / "wrong-receipt.json"
        wrong.write_text(json.dumps({"result": "exact",
                                     "production_contract_digest": "f" * 64,
                                     "rescore_sha256": (baseline.get("rescore") or {}).get("sha256"),
                                     "fixtures": 99, "mutations": 999,
                                     "checks_failed": 0}), encoding="utf-8")
        rescore = root / "rescore.py"
        rescore.write_text("# placeholder\n", encoding="utf-8")
        code = approve(str(wrong), str(rescore), baseline_path=root / "never.json")
        check("approval refuses a receipt for a different contract", code == 1, code)
        check("refused approval writes no baseline", not (root / "never.json").exists())

        # Approval re-proves parity, so a forged receipt cannot carry a broken tree.
        broken = root / "broken-repo"
        shutil.copytree(str(REPO / contract.PROCESSOR_REL.parent),
                        str(broken / contract.PROCESSOR_REL.parent))
        mutated = _mutate(base_text, "if non_man > 50:", "if non_man > 60:")
        (broken / contract.PROCESSOR_REL).write_text(mutated, encoding="utf-8")
        broken_contract = contract.build_contract(broken)
        stored_rescore_path = (baseline.get("rescore") or {}).get("path_at_approval")
        approved_file = contract.resolve_approved_rescore(stored_rescore_path, REPO)
        check("the approved rescore path in the baseline resolves to a file",
              approved_file is not None, stored_rescore_path)
        rescore_path = str(approved_file) if approved_file else stored_rescore_path
        forged = root / "forged-receipt.json"
        forged.write_text(json.dumps({
            "result": "exact",
            "production_contract_digest": broken_contract["contract_digest"],
            "rescore_sha256": contract.source_sha256(rescore_path),
            "fixtures": 99, "mutations": 999, "checks_failed": 0}), encoding="utf-8")
        code = approve(str(forged), rescore_path, repo_root=broken,
                       baseline_path=root / "never2.json",
                       receipts_dir=root / "receipts")
        check("approval refuses a forged receipt when parity does not hold", code == 1, code)
        check("refused forged approval writes no baseline",
              not (root / "never2.json").exists())

        # The exact R-4l-A bypass: a self-consistent baseline plus a hand-written
        # receipt for the *changed* tree. The static path accepts it (which is why
        # CI may not use the static path); --check must refuse it.
        forged_receipts = root / "forged-receipts"
        forged_receipts.mkdir(exist_ok=True)
        forged_name = "%s-%s.json" % (
            contract.source_sha256(rescore_path)[:12],
            broken_contract["contract_digest"][:12])
        (forged_receipts / forged_name).write_text(json.dumps({
            "result": "exact", "production_contract_digest": broken_contract["contract_digest"],
            "rescore_sha256": contract.source_sha256(rescore_path),
            "fixtures": 999, "mutations": 9999, "checks_failed": 0}), encoding="utf-8")
        forged_baseline = root / "forged-baseline.json"
        forged_baseline.write_text(json.dumps(contract.approved_shape(
            broken_contract, contract.source_sha256(rescore_path),
            rescore_path, forged_name, "2026-11-30T00:00:00Z"), indent=2), encoding="utf-8")

        static_ok, static_findings, _sb = inspect(broken, baseline_path=forged_baseline,
                                                 receipts_dir=forged_receipts)
        check("the static path alone accepts that forgery", static_ok, static_findings)
        code = check_parity(repo_root=broken, rescore_path=rescore_path,
                            baseline_path=forged_baseline, receipts_dir=forged_receipts)
        check("--check refuses the forged baseline when parity does not hold", code == 1, code)

        code = check_parity(rescore_path=None)
        check("--check refuses to run without --rescore", code == 2, code)
        approved_scorer = contract.resolve_approved_rescore(stored_rescore_path, REPO)
        code = check_parity(rescore_path=str(approved_scorer) if approved_scorer else None)
        check("--check passes on the clean tree", code == 0, code)

        # The approval record must carry a path that means the same thing on
        # Windows and POSIX. The cases below pin the stored form and both reading
        # styles by string, so they hold on whichever platform CI happens to run.
        portable_form = contract.approved_rescore_path(
            REPO / "scripts" / "rescore_nexora_2_1.py", REPO)
        check("the approved rescore path is repository-relative and POSIX-style",
              stored_rescore_path == portable_form
              and "\\" not in (stored_rescore_path or "")
              and not pathlib.Path(stored_rescore_path or "").is_absolute(),
              stored_rescore_path)
        check("a POSIX-style approval path resolves",
              contract.resolve_approved_rescore(portable_form, REPO) is not None)
        check("a legacy Windows-style approval path still resolves",
              contract.resolve_approved_rescore(
                  portable_form.replace("/", "\\"), REPO) is not None)
        check("a missing approval path fails closed",
              contract.resolve_approved_rescore("scripts/not_the_scorer.py", REPO) is None)
        check("an absolute approval path is refused",
              contract.resolve_approved_rescore("/usr/local/rescore.py", REPO) is None
              and contract.resolve_approved_rescore("C:\\tmp\\rescore.py", REPO) is None)
        check("--check fails closed on a missing scorer path",
              check_parity(rescore_path="scripts/not_the_scorer.py") == 2)

        # The stored path is provenance, not part of the contract digest: the
        # portable form must satisfy the static check exactly like the record
        # that approved this tree.
        portable_baseline = json.loads(json.dumps(baseline))
        portable_baseline["rescore"]["path_at_approval"] = portable_form
        portable_path = root / "portable-baseline.json"
        portable_path.write_text(json.dumps(portable_baseline), encoding="utf-8")
        ok, findings, _b = inspect(REPO, baseline_path=portable_path)
        check("a baseline recording the POSIX path passes the static check", ok, findings)

        # Containment. The stored value is joined to the repository root, so the
        # reader must prove the *resolved* target is still inside it: `..`
        # segments and symlinks both let an outside file look like a valid
        # scorer when only is_file() is checked.
        resolved_ok = contract.resolve_approved_rescore(portable_form, REPO)
        check("a repository-relative path resolves to a canonical file inside the repository",
              resolved_ok is not None and resolved_ok == resolved_ok.resolve()
              and resolved_ok.relative_to(REPO.resolve()) is not None, resolved_ok)

        contain = root / "containment"
        fake_repo = contain / "repo"
        (fake_repo / "sub").mkdir(parents=True, exist_ok=True)
        (contain / "outside").mkdir(parents=True, exist_ok=True)
        (fake_repo / "sub" / "target.py").write_text("# inside\n", encoding="utf-8")
        (contain / "outside" / "evil.py").write_text("# outside\n", encoding="utf-8")
        check("a traversal path that leaves the repository is refused",
              contract.resolve_approved_rescore("../outside/evil.py", fake_repo) is None)
        check("a real file outside the repository is refused",
              contract.resolve_approved_rescore(
                  "/".join([".."] * 8 + ["Windows", "win.ini"]), REPO) is None)
        check("a directory is not accepted as the scorer",
              contract.resolve_approved_rescore("sub", fake_repo) is None)

        # Windows only creates symlinks with Developer Mode or elevation. When
        # the host refuses, say so out loud instead of failing the whole guard
        # for a privilege the code under test does not need; the `..` traversal
        # case above already exercises the same containment rule.
        symlink_problem = None
        try:
            (fake_repo / "link_in.py").symlink_to(fake_repo / "sub" / "target.py")
            (fake_repo / "link_out.py").symlink_to(contain / "outside" / "evil.py")
            (fake_repo / "link_broken.py").symlink_to(fake_repo / "sub" / "gone.py")
        except OSError as error:
            symlink_problem = error
        if symlink_problem is None:
            inside_link = contract.resolve_approved_rescore("link_in.py", fake_repo)
            check("a symlink to a file inside the repository resolves to its target",
                  inside_link == (fake_repo / "sub" / "target.py").resolve(), inside_link)
            check("a symlink escaping the repository is refused",
                  contract.resolve_approved_rescore("link_out.py", fake_repo) is None)
            check("a broken symlink is refused",
                  contract.resolve_approved_rescore("link_broken.py", fake_repo) is None)
        else:
            print("SKIP  symlink cases: this host cannot create symlinks (%s)" % symlink_problem)

        # A scorer with the approved *name* but different content must be refused
        # by digest, and it must be refused before containment runs, so the exit
        # code stays the receipt-level 1 rather than becoming 2.
        wrong_scorer = root / "renamed"
        wrong_scorer.mkdir(exist_ok=True)
        impostor = wrong_scorer / "rescore_nexora_2_1.py"
        impostor.write_bytes((REPO / "scripts" / "rescore_nexora_2_1.py").read_bytes() + b"\n# drift\n")
        code = approve(str(REPO / "scripts" / "scorer_parity_receipts" /
                           (baseline.get("parity_receipt") or "")),
                       str(impostor), baseline_path=root / "never-impostor.json",
                       receipts_dir=root / "impostor-receipts")
        check("a mismatched scorer digest is refused before containment (exit 1)",
              code == 1, code)

        # The positive path must still work end to end and record the portable
        # form: approval re-runs the differential, so this also proves the
        # containment change did not blunt a valid approval.
        code = approve(str(REPO / "scripts" / "scorer_parity_receipts" /
                           (baseline.get("parity_receipt") or "")),
                       "scripts/rescore_nexora_2_1.py",
                       baseline_path=root / "valid-approval.json",
                       receipts_dir=root / "valid-receipts")
        recorded = {}
        if (root / "valid-approval.json").is_file():
            recorded = json.loads((root / "valid-approval.json").read_text(encoding="utf-8"))
        check("a valid approval still succeeds and records the portable path",
              code == 0
              and (recorded.get("rescore") or {}).get("path_at_approval") == portable_form
              and (recorded.get("rescore") or {}).get("sha256")
              == (baseline.get("rescore") or {}).get("sha256")
              and recorded.get("contract_digest") == baseline.get("contract_digest"),
              code)
    finally:
        shutil.rmtree(str(root), ignore_errors=True)

    print("\ndrift guard self-test: %d checks, %d failed" % (checks[0], len(failures)))
    for failure in failures:
        print("FAILED", failure)
    return 0 if not failures else 1


def show_status():
    baseline = _load_baseline()
    current = contract.build_contract(REPO)
    print("source:      %s" % current["path"])
    print("file sha256: %s" % current["file_sha256"])
    print("contract:    %s" % current["contract_digest"])
    print("baseline:    %s" % ((baseline or {}).get("contract_digest") or "none"))
    for name in contract.SCORING_FUNCTIONS:
        row = current["functions"].get(name) or {}
        print("  %-28s line %-6s %s" % (name, row.get("lineno"), row.get("fingerprint", "")[:16]))
    for name in contract.SCORING_CONSTANTS:
        print("  %-28s %r" % (name, current["constants"].get(name)))
    for name, value in current["external"].items():
        print("  %-28s %r" % (name, value))
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Production scoring contract drift guard.")
    parser.add_argument("--check", action="store_true",
                        help="CI gate: static contract + fresh behavioural parity")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--status", action="store_true")
    parser.add_argument("--approve", action="store_true")
    parser.add_argument("--receipt")
    parser.add_argument("--rescore")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.status:
        return show_status()
    if args.check:
        return check_parity(rescore_path=args.rescore)
    if args.approve:
        if not args.receipt or not args.rescore:
            print("FAIL  --approve needs --receipt and --rescore")
            return 2
        return approve(args.receipt, args.rescore)
    ok, findings, baseline = inspect()
    return _report(findings, baseline)


if __name__ == "__main__":
    raise SystemExit(main())
