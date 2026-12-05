"""Regression: an invalid --rescore input must be refused, not crash.

`load_rescore` used to hand whatever path it was given straight to
`importlib.util.module_from_spec`. A non-Python file produces no spec
(`spec_from_file_location(...) is None`), so the harness died with

    AttributeError: 'NoneType' object has no attribute 'loader'

and malformed source escaped as a raw `SyntaxError` traceback. Both are
ordinary user input, so both are now refused:

* `load_rescore` raises `ScorerLoadError` with a diagnostic, after checking the
  loader's own contract (spec + loader, compiles and executes, defines a
  `score_report` that can accept the differential's call) rather than trusting
  the file extension;
* `run` turns that into a `(None, [reason])` refusal, so the harness CLI prints
  `FAIL` and exits 2, the guard's `--check` reports "could not run" and exits 1,
  and `--approve` refuses without writing a baseline;
* a valid scorer still loads, and parity refusal (exit 1) is untouched;
* a scorer that loads but returns something the differential cannot read
  (empty dict, missing keys, wrong types, non-finite numbers, malformed
  categories) is refused the same way instead of raising KeyError earlier.

    python scripts/test_scorer_parity_rescore_inputs.py
"""
# `copy` below is a local path to a byte-identical .txt copy of the approved
# scorer, so the module is imported under another name.
import copy as copy_module
import hashlib
import importlib.util
import inspect
import pathlib
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
RECEIPT = HERE / "scorer_parity_receipts" / "a156c0f0d4f5-88d47e971759.json"
BASELINE = HERE / "scorer_parity_baseline.json"

checks = [0]
failures = []


def check(name, ok, detail=""):
    checks[0] += 1
    if ok:
        print("PASS  %s" % name)
    else:
        print("FAIL  %s  [%s]" % (name, detail))
        failures.append(name)


def load_harness():
    spec = importlib.util.spec_from_file_location("inputs_harness",
                                                  HERE / "scorer_parity_check.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


harness = load_harness()


def cli(script, *args):
    completed = subprocess.run(
        [sys.executable, str(HERE / script)] + [str(arg) for arg in args],
        cwd=str(REPO), capture_output=True, text=True, encoding="utf-8",
        errors="replace")
    return completed.returncode, completed.stdout, completed.stderr


def refusal(path, needle):
    """(whether the loader refused with the expected reason, the message)."""
    try:
        harness.load_rescore(path)
    except harness.ScorerLoadError as error:
        message = str(error)
        return needle.lower() in message.lower(), message
    except BaseException as error:  # a different exception type is the defect
        return False, "%s escaped: %s" % (type(error).__name__, error)
    return False, "loaded without an error"


def digest(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def main():
    root = pathlib.Path(tempfile.mkdtemp(prefix="rescore-inputs-"))
    baseline_before = digest(BASELINE)
    receipt_before = digest(RECEIPT)
    try:
        ini = root / "probe.ini"
        ini.write_text("[section]\nkey = value\n", encoding="utf-8")
        missing = root / "missing.py"
        malformed = root / "malformed.py"
        malformed.write_text("this is not python at all\n", encoding="utf-8")
        no_scorer = root / "no_scorer.py"
        no_scorer.write_text("VALUE = 1\n", encoding="utf-8")
        boom = root / "boom.py"
        boom.write_text("raise RuntimeError('boom at import')\n", encoding="utf-8")
        one_arg = root / "one_arg.py"
        one_arg.write_text("def score_report(report):\n    return {}\n",
                           encoding="utf-8")
        keyword_only = root / "keyword_only.py"
        keyword_only.write_text(
            "def score_report(report, *, stats):\n    return {}\n",
            encoding="utf-8")
        two_positional = root / "two_positional.py"
        two_positional.write_text(
            "def score_report(report, stats):\n    return {}\n",
            encoding="utf-8")
        varargs = root / "varargs.py"
        varargs.write_text(
            "def score_report(*args, **kwargs):\n    return {}\n",
            encoding="utf-8")
        # Each of these loads cleanly but returns a value the differential
        # cannot read; the contract line gets it past run()'s target check.
        contract = 'CONTRACT = "nexora-score-evidence/2.1"\n'
        bad_results = {
            "empty": "return {}\n",
            "missing_total": (
                'return {"rating": "AAA_GAME_READY", "breakdown": {},\n'
                '            "categories": {}}\n'),
            "non_dict": "return []\n",
            "wrong_total": (
                'return {"total": "100", "rating": "AAA_GAME_READY",\n'
                '            "breakdown": {}, "categories": {}}\n'),
            "bool_total": (
                'return {"total": True, "rating": "AAA_GAME_READY",\n'
                '            "breakdown": {}, "categories": {}}\n'),
            "non_finite": (
                'return {"total": float("inf"), "rating": "AAA_GAME_READY",\n'
                '            "breakdown": {}, "categories": {}}\n'),
            "bad_nested": (
                'return {"total": 100, "rating": "AAA_GAME_READY",\n'
                '            "breakdown": {"topology": 15},\n'
                '            "categories": {"topology": "nope"}}\n'),
            # Keys of mixed, mutually unorderable types: the mismatch
            # diagnostic must not sort them directly.
            "mixed_keys": (
                'return {"total": 100, "rating": "AAA_GAME_READY",\n'
                '            "breakdown": {1: 0, "topology": 15},\n'
                '            "categories": {"topology": {"awarded": 15,\n'
                '                                        "maximum": 15,\n'
                '                                        "reason": "ok"}}}\n'),
            # Self-consistent, but only one of the categories production
            # scores: the differential cannot read it, and used to raise
            # KeyError for the first absent category instead of refusing.
            "missing_category": (
                'return {"total": 100, "rating": "AAA_GAME_READY",\n'
                '            "breakdown": {"topology": 15},\n'
                '            "categories": {"topology": {"awarded": 15,\n'
                '                                        "maximum": 15,\n'
                '                                        "reason": "ok"}}}\n'),
        }
        bad_paths = {}
        for name, body in bad_results.items():
            path = root / ("result_" + name + ".py")
            path.write_text(contract + "def score_report(report, stats):\n    " + body,
                            encoding="utf-8")
            bad_paths[name] = path
        # A callable whose signature deliberately cannot be read. `print` used
        # to stand in here, but builtins gained text signatures in Python 3.12:
        # the loader then accepted it and this check failed on the runner while
        # still passing on Python 3.10. A `__signature__` property that raises
        # ValueError is rejected the same way by every supported interpreter,
        # because it does not depend on a builtin's inspectability. The fixture
        # is callable and its `__call__` accepts score_report(report, stats), so
        # failing to read the signature is the only reason to refuse it.
        uninspectable = root / "uninspectable.py"
        uninspectable.write_text(
            "class _Uninspectable:\n"
            "\n"
            "    @property\n"
            "    def __signature__(self):\n"
            "        raise ValueError('signature is deliberately unavailable')\n"
            "\n"
            "    def __call__(self, report, stats):\n"
            "        return {}\n"
            "\n"
            "\n"
            "score_report = _Uninspectable()\n",
            encoding="utf-8")
        # A .txt holding a byte-identical copy of the approved scorer: the digest
        # matches, so any refusal below is the loader's and not the digest's.
        copy = root / "rescore_copy.txt"
        copy.write_bytes((HERE / "rescore_nexora_2_1.py").read_bytes())
        valid = HERE / "rescore_nexora_2_1.py"

        ok, detail = refusal(ini, "importable Python source")
        check("a non-.py file is refused by the loader contract", ok, detail)
        ok, detail = refusal(missing, "not found")
        check("a missing scorer is refused by the loader", ok, detail)
        ok, detail = refusal(malformed, "not valid Python")
        check("malformed source is refused as invalid Python", ok, detail)
        ok, detail = refusal(no_scorer, "score_report")
        check("a module without score_report is refused", ok, detail)
        ok, detail = refusal(boom, "RuntimeError")
        check("a module that fails at import is refused with its error", ok, detail)
        ok, detail = refusal(one_arg, "cannot accept")
        check("a one-argument score_report is refused at load time", ok, detail)
        ok, detail = refusal(keyword_only, "cannot accept")
        check("a keyword-only score_report is refused at load time", ok, detail)
        # Prove the fixture is the condition under test on this interpreter: it
        # must be callable, and reading its signature must raise ValueError. A
        # fixture that quietly became inspectable again would otherwise turn the
        # refusal check below into a version-specific failure, or make it pass
        # for a reason other than the one it claims.
        fixture_spec = importlib.util.spec_from_file_location(
            "uninspectable_fixture", uninspectable)
        fixture_module = importlib.util.module_from_spec(fixture_spec)
        fixture_spec.loader.exec_module(fixture_module)
        fixture = fixture_module.score_report
        try:
            inspect.signature(fixture)
        except ValueError:
            fixture_error = "ValueError"
        except BaseException as error:  # any other type is the defect
            fixture_error = type(error).__name__
        else:
            fixture_error = ""
        check("the uninspectable fixture is callable and unreadable by inspect",
              callable(fixture) and fixture_error == "ValueError",
              "callable=%s, inspect raised %s"
              % (callable(fixture), fixture_error or "nothing"))
        ok, detail = refusal(uninspectable, "cannot be inspected")
        check("an uninspectable score_report fails closed at load time", ok, detail)
        loaded = {}
        for label, path in (("two positionals", two_positional),
                            ("*args", varargs)):
            try:
                harness.load_rescore(path)
                loaded[label] = True
            except BaseException as error:
                loaded[label] = "%s: %s" % (type(error).__name__, error)
        check("a two-positional score_report is accepted",
              loaded["two positionals"] is True, loaded["two positionals"])
        check("a *args score_report is accepted", loaded["*args"] is True,
              loaded["*args"])

        def result_refusal(path, needle):
            """Load a fixture, call it once, and validate what it returned."""
            loaded_module = harness.load_rescore(path)
            try:
                payload = loaded_module.score_report({}, {})
            except BaseException as error:
                return False, "the fixture call raised %s" % type(error).__name__
            try:
                harness.validate_scorer_result(payload)
            except harness.ScorerResultError as error:
                return needle.lower() in str(error).lower(), str(error)
            except BaseException as error:
                return False, "%s escaped validation" % type(error).__name__
            return False, "the result was accepted"

        for name, needle in (("empty", "missing"),
                             ("missing_total", "missing"),
                             ("wrong_total", "must be an int"),
                             ("bool_total", "must be an int"),
                             ("non_finite", "not finite"),
                             ("bad_nested", "must be a dict"),
                             ("mixed_keys", "different categories")):
            ok, detail = result_refusal(bad_paths[name], needle)
            check("a scorer returning %s is refused by result validation"
                  % name.replace("_", " "), ok, detail)
        ok, detail = result_refusal(bad_paths["non_dict"], "expected a dict")
        check("a non-dict scorer result is refused", ok, detail)

        # The category-mismatch diagnostic is the one place the harness sorts
        # keys a scorer supplied, so its exact text is pinned here: the whole
        # message, including the order, not just a substring. Wording is part
        # of what `run` reports, and key order must be the sorted one rather
        # than dict insertion order.
        def mismatch_diagnostic(breakdown, categories):
            """(the exact refusal message, or why no refusal was produced)."""
            result = {"total": 100, "rating": "AAA_GAME_READY",
                      "breakdown": breakdown, "categories": categories}
            try:
                harness.validate_scorer_result(result)
            except harness.ScorerResultError as error:
                return str(error), ""
            except BaseException as error:
                return None, "%s escaped validation" % type(error).__name__
            return None, "the result was accepted"

        row = {"awarded": 15, "maximum": 15, "reason": "ok"}
        message, why = mismatch_diagnostic({"z": 0, "a": 0, "m": 0},
                                           {"a": row})
        check("a string-key mismatch keeps its exact sorted diagnostic",
              message == ("breakdown and categories name different "
                          "categories: ['a', 'm', 'z'] vs ['a']"),
              message or why)
        message, why = mismatch_diagnostic({1: 0, "topology": 15},
                                           {"topology": row})
        check("the mixed-key diagnostic keeps its exact repr ordering",
              message == ("breakdown and categories name different "
                          "categories: ['topology', 1] vs ['topology']"),
              message or why)

        # A result can agree with itself and still not cover what production
        # scores, which used to raise KeyError from inside _compare. The
        # required category set is taken from production here exactly as the
        # harness takes it (report["score_evidence"]), so this suite invents
        # no category names of its own.
        prod = harness.load_production(REPO)
        case = harness.fixtures()[0]
        scored = copy_module.deepcopy(case[1])
        prod.calculate_quality_score(scored, dict(case[2]))
        required = sorted(scored["score_evidence"])

        receipt, reasons = harness.run(str(REPO),
                                       str(bad_paths["missing_category"]))
        expected_missing = [name for name in required if name != "topology"]
        check("a self-consistent result missing required categories is refused",
              receipt is None and len(reasons) == 1
              and reasons[0].endswith("is missing categories production scores: "
                                      "%r" % (expected_missing,)),
              "%r %r" % (receipt, reasons))

        complete = harness.load_rescore(REPO / "scripts" / "rescore_nexora_2_1.py")
        problems = harness._compare(prod, complete, case[1], case[2])
        check("a result naming every required category passes completeness",
              problems == [], problems)

        receipts_before = sorted(p.name for p in RECEIPT.parent.iterdir())
        refused_out = root / "refused-receipt.json"
        code, out, err = cli("scorer_parity_check.py", "--rescore",
                             bad_paths["missing_category"],
                             "--out", refused_out)
        check("the harness CLI refuses missing categories with exit 2",
              code == 2 and "missing categories production scores" in out
              and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-200:], err[-200:]))
        check("the refused missing-category run wrote no receipt or output",
              not refused_out.exists()
              and sorted(p.name for p in RECEIPT.parent.iterdir()) == receipts_before,
              "output exists: %s" % refused_out.exists())
        code, out, err = cli("test_scorer_parity_guard.py", "--check",
                             "--rescore", bad_paths["missing_category"])
        check("the guard refuses missing categories with exit 1",
              code == 1 and "missing categories production scores" in out
              and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-200:], err[-200:]))
        check("missing-category refusals left baseline and receipt unchanged",
              digest(BASELINE) == baseline_before
              and digest(RECEIPT) == receipt_before)

        # A superset result names every category production scores, plus one.
        # Completeness is about coverage only, so it must tolerate the extra
        # key -- and the ordinary breakdown comparison must then report it,
        # otherwise an unknown category would be silently accepted.
        theirs = copy_module.deepcopy(case[1])
        total0, rating0, breakdown0 = prod.calculate_quality_score(
            theirs, dict(case[2]))
        superset = {"total": total0, "rating": rating0,
                    "breakdown": dict(breakdown0),
                    "categories": copy_module.deepcopy(theirs["score_evidence"])}
        superset["breakdown"]["bonus"] = 0
        superset["categories"]["bonus"] = {"awarded": 0, "maximum": 0,
                                            "reason": "bonus"}
        try:
            harness.require_scorer_categories(superset, theirs["score_evidence"])
            tolerated, why = True, ""
        except BaseException as error:
            tolerated, why = False, "%s: %s" % (type(error).__name__, error)
        check("a result naming every required category plus an extra is tolerated",
              tolerated, why)

        class _Constant:
            def score_report(self, report, stats):
                return copy_module.deepcopy(superset)

        superset_problems = harness._compare(prod, _Constant(), case[1], case[2])
        check("the extra category is reported as a parity divergence",
              bool(superset_problems)
              and any("breakdown" in problem for problem in superset_problems)
              and not any("missing categories" in problem
                          for problem in superset_problems),
              superset_problems)
        superset_path = root / "result_superset.py"
        superset_path.write_text(
            contract + ("def score_report(report, stats):\n    return %r\n"
                        % (superset,)),
            encoding="utf-8")
        code, out, err = cli("scorer_parity_check.py", "--rescore", superset_path)
        check("a superset result is a parity divergence, not a refusal",
              code == 1 and "parity:" in out and "invalid result" not in out
              and "Traceback" not in err,
              "exit %s stdout %r" % (code, out[-160:]))

        # A result can be incomplete *and* disagree with production. The
        # completeness refusal comes first, deterministically, and it is a
        # refusal (exit 2), not a divergence report.
        precedent = root / "result_incomplete_and_diverged.py"
        precedent.write_text(
            contract +
            'def score_report(report, stats):\n'
            '    return {"total": 1, "rating": "AAA_GAME_READY",\n'
            '            "breakdown": {"topology": 0},\n'
            '            "categories": {"topology": {"awarded": 0,\n'
            '                                        "maximum": 15,\n'
            '                                        "reason": "ok"}}}\n',
            encoding="utf-8")
        precedent_receipt, precedent_reasons = harness.run(str(REPO), str(precedent))
        check("an incomplete result is refused before its parity divergences",
              precedent_receipt is None and len(precedent_reasons) == 1
              and "missing categories production scores" in precedent_reasons[0]
              and "!=" not in precedent_reasons[0],
              "%r %r" % (precedent_receipt, precedent_reasons))
        code, out, err = cli("scorer_parity_check.py", "--rescore", precedent)
        check("the incomplete-and-diverged refusal exits 2 without traceback",
              code == 2 and "missing categories production scores" in out
              and "Traceback" not in err,
              "exit %s stdout %r" % (code, out[-200:]))

        # The production scorer legitimately awards category_readiness -5, so
        # no lower bound may exist on awarded; only awarded > maximum is wrong.
        penalty = {"total": 95, "rating": "AAA_GAME_READY",
                   "breakdown": {"category_readiness": -5},
                   "categories": {"category_readiness": {"awarded": -5,
                                                         "maximum": 5,
                                                         "reason": "penalty"}}}
        try:
            harness.validate_scorer_result(penalty)
            harness.require_scorer_categories(penalty, ["category_readiness"])
            penalty_ok, penalty_why = True, ""
        except BaseException as error:
            penalty_ok, penalty_why = False, "%s: %s" % (type(error).__name__, error)
        check("a category_readiness award of -5 is accepted, not clamped",
              penalty_ok, penalty_why)

        # The first valid result says nothing about later ones: a scorer that
        # starts returning junk mid-run must be refused on that call, through
        # the same validation and refusal path, with no partial receipt.
        late = root / "result_late_invalid.py"
        late.write_text(
            contract +
            "import importlib.util\n"
            "_spec = importlib.util.spec_from_file_location(\n"
            "    '_late_inner', %r)\n"
            "_inner = importlib.util.module_from_spec(_spec)\n"
            "_spec.loader.exec_module(_inner)\n"
            "_calls = [0]\n"
            "\n"
            "def score_report(report, stats):\n"
            "    _calls[0] += 1\n"
            "    if _calls[0] > 2:\n"
            "        return {}\n"
            "    return _inner.score_report(report, stats)\n"
            % (str(REPO / "scripts" / "rescore_nexora_2_1.py"),),
            encoding="utf-8")
        late_receipt, late_reasons = harness.run(str(REPO), str(late))
        check("a result that turns invalid on a later call is still refused",
              late_receipt is None and len(late_reasons) == 1
              and "invalid result" in late_reasons[0],
              "%r %r" % (late_receipt, late_reasons))
        late_out = root / "late-receipt.json"
        late_receipts = sorted(p.name for p in RECEIPT.parent.iterdir())
        code, out, err = cli("scorer_parity_check.py", "--rescore", late,
                             "--out", late_out)
        check("the late-invalid refusal exits 2 and writes no output or receipt",
              code == 2 and "invalid result" in out and "Traceback" not in err
              and not late_out.exists()
              and sorted(p.name for p in RECEIPT.parent.iterdir()) == late_receipts,
              "exit %s output %s stdout %r" % (code, late_out.exists(), out[-200:]))

        module = harness.load_rescore(valid)
        contract = getattr(module, "CONTRACT", None)
        check("a valid scorer still loads and exposes score_report",
              callable(getattr(module, "score_report", None))
              and contract == "nexora-score-evidence/2.1", contract)
        case = harness.fixtures()[0]
        try:
            harness.validate_scorer_result(
                module.score_report(case[1], case[2]))
            real_ok, real_detail = True, ""
        except BaseException as error:
            real_ok, real_detail = False, "%s: %s" % (type(error).__name__, error)
        check("real production scorer output passes result validation",
              real_ok, real_detail)

        code, out, err = cli("scorer_parity_check.py", "--rescore", ini)
        check("the harness CLI refuses a non-.py scorer with exit 2",
              code == 2 and "FAIL" in out and "Traceback" not in err,
              "exit %s stderr %r" % (code, err[-160:]))
        code, out, err = cli("scorer_parity_check.py", "--rescore", missing)
        check("the harness CLI refuses a missing scorer with exit 2",
              code == 2 and "not found" in out and "Traceback" not in err,
              "exit %s" % code)
        code, out, err = cli("scorer_parity_check.py", "--rescore", malformed)
        check("the harness CLI refuses malformed source without a traceback",
              code == 2 and "not valid Python" in out and "Traceback" not in err,
              "exit %s stderr %r" % (code, err[-160:]))

        code, out, err = cli("scorer_parity_check.py", "--rescore", one_arg)
        check("the harness CLI refuses an incompatible score_report with exit 2",
              code == 2 and "cannot accept" in out and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-160:], err[-160:]))
        code, out, err = cli("test_scorer_parity_guard.py", "--check", "--rescore", one_arg)
        check("the guard refuses an incompatible score_report with exit 1",
              code == 1 and "cannot accept" in out and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-160:], err[-160:]))
        code, out, err = cli("test_scorer_parity_guard.py", "--approve",
                            "--receipt", RECEIPT, "--rescore", one_arg)
        # Approval compares the receipt's scorer digest before it runs the
        # differential, so a stray fixture stops there (exit 1, no traceback)
        # and the loader is never reached. Nothing is written either way.
        check("approval refuses an incompatible scorer with exit 1 and no write",
              code == 1 and "Traceback" not in err
              and "different standalone scorer" in out
              and digest(BASELINE) == baseline_before
              and digest(RECEIPT) == receipt_before,
              "exit %s stdout %r" % (code, out[-160:]))
        check("incompatible refusals left baseline and receipt unchanged",
              digest(BASELINE) == baseline_before and digest(RECEIPT) == receipt_before)
        check("invalid-result refusals left baseline and receipt unchanged",
              digest(BASELINE) == baseline_before and digest(RECEIPT) == receipt_before)
        code, out, err = cli("scorer_parity_check.py", "--rescore", bad_paths["empty"])
        check("the harness CLI refuses an empty scorer result with exit 2",
              code == 2 and "invalid result" in out and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-160:], err[-160:]))
        code, out, err = cli("scorer_parity_check.py", "--rescore", bad_paths["bad_nested"])
        check("the harness CLI refuses malformed categories with exit 2",
              code == 2 and "invalid result" in out and "Traceback" not in err,
              "exit %s stdout %r" % (code, out[-160:]))
        code, out, err = cli("scorer_parity_check.py", "--rescore",
                             bad_paths["mixed_keys"])
        check("the harness CLI refuses mixed-type category keys with exit 2",
              code == 2 and "different categories" in out
              and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-160:], err[-160:]))
        code, out, err = cli("test_scorer_parity_guard.py", "--check",
                             "--rescore", bad_paths["mixed_keys"])
        check("the guard refuses mixed-type category keys with exit 1",
              code == 1 and "different categories" in out
              and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-160:], err[-160:]))
        code, out, err = cli("test_scorer_parity_guard.py", "--check",
                             "--rescore", bad_paths["empty"])
        check("the guard refuses an invalid scorer result with exit 1",
              code == 1 and "invalid result" in out and "Traceback" not in err,
              "exit %s stdout %r stderr %r" % (code, out[-160:], err[-160:]))
        code, out, err = cli("test_scorer_parity_guard.py", "--check", "--rescore", copy)
        check("the guard refuses an unloadable scorer with exit 1 and no traceback",
              code == 1 and "Traceback" not in err and "could not run" in out,
              "exit %s stderr %r" % (code, err[-160:]))
        code, out, err = cli("test_scorer_parity_guard.py", "--check")
        check("the guard still exits 2 without --rescore", code == 2,
              "exit %s" % code)
        code, out, err = cli("test_scorer_parity_guard.py", "--check", "--rescore", missing)
        check("the guard still exits 2 for a missing scorer", code == 2,
              "exit %s" % code)

        code, out, err = cli("test_scorer_parity_guard.py", "--approve",
                            "--receipt", RECEIPT, "--rescore", copy)
        check("approval refuses an unloadable scorer with exit 1 and no traceback",
              code == 1 and "Traceback" not in err and "could not be re-run" in out,
              "exit %s stderr %r" % (code, err[-160:]))
        check("the refused approval wrote no baseline",
              digest(BASELINE) == baseline_before)
    finally:
        shutil.rmtree(str(root), ignore_errors=True)

    print("\nrescore input hardening: %d checks, %d failed"
          % (checks[0], len(failures)))
    for failure in failures:
        print("FAILED %s" % failure)
    return 0 if not failures else 1


if __name__ == "__main__":
    raise SystemExit(main())
