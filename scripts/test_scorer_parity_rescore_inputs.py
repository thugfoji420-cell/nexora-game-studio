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
* a valid scorer still loads, and parity refusal (exit 1) is untouched.

    python scripts/test_scorer_parity_rescore_inputs.py
"""
import hashlib
import importlib.util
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
        uninspectable = root / "uninspectable.py"
        uninspectable.write_text("score_report = print\n", encoding="utf-8")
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

        module = harness.load_rescore(valid)
        contract = getattr(module, "CONTRACT", None)
        check("a valid scorer still loads and exposes score_report",
              callable(getattr(module, "score_report", None))
              and contract == "nexora-score-evidence/2.1", contract)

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
