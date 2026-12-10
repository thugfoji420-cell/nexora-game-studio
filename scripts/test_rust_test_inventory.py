#!/usr/bin/env python3
"""Contract tests for `scripts/rust_test_inventory.py`.

The inventory exists to notice a test that stops existing. These tests drive the
checker with synthetic listings - no cargo, no toolchain, no network - so every
kind of drift has a deterministic fixture: a removed test, an added one, a
rename, several removals, duplicates, a malformed line, an empty run, a truncated
listing, an ignored test, a cfg-compiled-out test, a corrupted manifest and a
schema mismatch.

Two properties are proven rather than asserted in prose:

* deleting one test still fails while the suite is comfortably above the 2181
  passed-test floor, because the inventory and the floor are independent;
* `--check` never writes the manifest, and `--generate` without `--write` refuses
  to accept a changed inventory, so regenerating by accident cannot look like a
  passing check;
* every unusable `--from-file` path - no value, missing, a directory, unreadable,
  or not a path at all - is rejected with a diagnostic and a non-zero exit, and
  never with a Python traceback.

Run: python scripts/test_rust_test_inventory.py
"""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import pathlib
import random
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import rust_test_inventory as inventory  # noqa: E402

CHECKS: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    CHECKS.append((name, bool(ok), detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f"  [{detail}]" if detail and not ok else ""))


def listing(names: list[str], declared: int | None = None, extra: list[str] | None = None) -> str:
    body = "".join(f"{name}: test\n" for name in names)
    if extra:
        body += "".join(f"{line}\n" for line in extra)
    total = len(names) if declared is None else declared
    return f"{body}\n{total} tests, 0 benchmarks\n"


class Fixture:
    """A temp directory holding one listing, one ignored listing and a manifest."""

    def __init__(self, directory: pathlib.Path, names: list[str], ignored: list[str] | None = None):
        directory.mkdir(parents=True, exist_ok=True)
        self.directory = directory
        self.names = names
        self.ignored = ignored or []
        self.listing = directory / "listing.txt"
        self.ignored_listing = directory / "ignored.txt"
        self.manifest = directory / "manifest.json"
        self.write_listing(names)
        self.ignored_listing.write_text(listing(self.ignored), encoding="utf-8")

    def write_listing(self, names: list[str], declared: int | None = None,
                      extra: list[str] | None = None) -> None:
        self.listing.write_text(listing(names, declared, extra), encoding="utf-8")

    def write_manifest(self, names: list[str], ignored: list[str] | None = None,
                       schema: int = inventory.SCHEMA) -> None:
        ignored = self.ignored if ignored is None else ignored
        payload = {
            "schema": schema,
            "generated_by": "fixture",
            "commands": {"listing": inventory.BASE_COMMAND, "ignored": inventory.BASE_COMMAND + ["--ignored"]},
            "build": inventory.BUILD,
            "total": len(names),
            "benchmarks": 0,
            "ignored": len(ignored),
            "ignored_tests": sorted(ignored),
            "tests": sorted(names),
            "benchmark_tests": [],
        }
        self.manifest.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    def _run(self, argv: list[str]) -> int:
        """Run the checker quietly; its output is the product's, not this suite's."""
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            code = inventory.main(argv)
        self.output = buffer.getvalue()
        return code

    def _run_cli(self, argv: list[str]) -> int:
        """Run the checker keeping stdout and stderr apart, tracebacks and all.

        `main` is called in-process on purpose: the point of these cases is what
        the CLI itself prints and returns, so the test must see both streams
        instead of a subprocess's merged output.
        """
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = inventory.main(argv)
        self.output, self.error = out.getvalue(), err.getvalue()
        return code

    def verify(self) -> int:
        return self._run(["--check", "--from-file", str(self.listing),
                          "--ignored-from-file", str(self.ignored_listing),
                          "--manifest", str(self.manifest)])

    def generate(self, write: bool = False) -> int:
        argv = ["--generate", "--from-file", str(self.listing),
                "--ignored-from-file", str(self.ignored_listing),
                "--manifest", str(self.manifest)]
        return self._run(argv + (["--write"] if write else []))

    def digest(self) -> str:
        return hashlib.sha256(self.manifest.read_bytes()).hexdigest()


BASE = ["alpha::tests::one", "alpha::tests::two", "beta::tests::three", "gamma::tests::four"]


def mutation_cases(root: pathlib.Path) -> None:
    # No ignored tests in the shared fixture: every mutation below changes only the
    # test set, so a removal is never masked by an ignored-list disagreement.
    fixture = Fixture(root / "base", BASE)
    fixture.write_manifest(BASE, ignored=[])
    check("the unmodified listing matches its manifest", fixture.verify() == 0,
          "baseline did not match")

    # 1. one expected test removed
    fixture.write_listing(BASE[1:])
    removed = fixture.verify()
    check("one removed test is detected and named",
          removed == 1 and "missing: %s" % BASE[0] in fixture.output,
          f"exit={removed} output={fixture.output[-200:]!r}")

    # 2. one unexpected test added
    fixture.write_listing(BASE + ["delta::tests::five"])
    check("one unexpected test is detected and named",
          fixture.verify() == 1 and "unexpected: delta::tests::five" in fixture.output,
          fixture.output[-200:])

    # 3. renamed
    renamed = ["alpha::tests::one_renamed"] + BASE[1:]
    fixture.write_listing(renamed)
    check("a rename is detected and reported as one",
          fixture.verify() == 1
          and "renamed: alpha::tests::one -> alpha::tests::one_renamed" in fixture.output,
          fixture.output[-300:])

    # 4. multiple removed
    fixture.write_listing(BASE[:1])
    check("several removals are every one reported",
          fixture.verify() == 1
          and all("missing: %s" % name in fixture.output for name in BASE[1:]),
          fixture.output[-300:])

    # 5. duplicates
    fixture.write_listing(["alpha::tests::one", "alpha::tests::one", "beta::tests::three"], declared=3)
    check("a duplicated test name fails closed", fixture.verify() == 1)

    # 6. malformed
    fixture.write_listing(BASE, extra=["not a test path at all: test"])
    check("a malformed entry fails closed", fixture.verify() == 1)

    # 7. empty
    fixture.write_listing([], declared=0)
    check("an empty listing fails closed", fixture.verify() == 1)

    # 8. truncated
    fixture.write_listing(BASE[:2], declared=4)
    check("a truncated listing fails closed", fixture.verify() == 1)

    # 9. ignored test retained and distinguished
    ignored_fixture = Fixture(root / "ignored", BASE, ignored=["gamma::tests::four"])
    ignored_fixture.write_manifest(BASE)
    check("an ignored test stays in the inventory and in the ignored set",
          ignored_fixture.verify() == 0, ignored_fixture.output[-200:])
    ignored_fixture.ignored_listing.write_text(listing([]), encoding="utf-8")
    check("a test that stops being ignored is reported as a change",
          ignored_fixture.verify() == 1
          and "no longer ignored" in ignored_fixture.output,
          ignored_fixture.output[-200:])

    # 10. cfg-compiled-out test: it simply stops appearing, which is a removal
    fixture.write_listing([name for name in BASE if name != "beta::tests::three"])
    check("a test compiled out by cfg is reported as missing", fixture.verify() == 1)

    # 11. stability: order in the listing cannot change the verdict
    shuffled = BASE[:]
    random.Random(7).shuffle(shuffled)
    fixture.write_listing(shuffled)
    check("listing order does not change the verdict", fixture.verify() == 0)
    fixture.write_listing(BASE)
    # Establish a generated baseline first: the hand-written fixture above is not
    # byte-identical to generated output by construction, and comparing the two
    # would test nothing about determinism.
    fixture.generate(write=True)
    first = fixture.digest()
    fixture.generate(write=True)
    check("regeneration is byte-identical for the same inventory",
          fixture.digest() == first, "regeneration changed the manifest")

    # 12. corrupted manifest
    fixture.manifest.write_text("{not json", encoding="utf-8")
    check("a corrupted manifest fails closed", fixture.verify() == 1)

    # 13. schema mismatch
    fixture.write_manifest(BASE, schema=inventory.SCHEMA + 1)
    check("a schema-version mismatch fails closed", fixture.verify() == 1)
    fixture.write_manifest(BASE)

    # 14. accidental regeneration is not verification
    fixture.write_listing(BASE + ["delta::tests::five"])
    before = fixture.digest()
    check("--generate without --write refuses the new inventory", fixture.generate() == 1)
    check("--generate without --write leaves the manifest byte-identical",
          fixture.digest() == before, "the manifest was rewritten")
    check("--check still fails after an unaccepted generation", fixture.verify() == 1)


def independence_cases() -> None:
    committed = inventory.load_manifest(inventory.MANIFEST)

    check("the committed inventory parses and is internally consistent",
          committed["total"] == len(committed["tests"]),
          f"total={committed['total']} listed={len(committed['tests'])}")
    check("the committed inventory is schema 1",
          committed.get("schema") == inventory.SCHEMA, str(committed.get("schema")))
    check("the committed inventory keeps ignored tests in the inventory",
          committed["ignored"] == len(committed["ignored_tests"])
          and set(committed["ignored_tests"]) <= set(committed["tests"]),
          str(committed.get("ignored_tests"))[:200])
    # Scope, stated precisely: this inventory is the `--lib` target, so a test from
    # a lib module appears with its module path. `#[path]`-included code lives in
    # the integration targets instead (`tests/workspace_boundary.rs`), which this
    # manifest deliberately does not cover - that gate is `--min-passed 13`.
    check("the committed inventory covers a lib module's tests",
          any(name.startswith("workspace_files::tests::") for name in committed["tests"]),
          "no workspace_files::tests:: entry")
    check("the committed inventory is the lib target only, not the integration targets",
          all("::" in name for name in committed["tests"]), "unqualified test name")

    passed = committed["total"] - committed["ignored"]
    check("the manifest's passable count still clears the 2181 floor",
          passed >= 2181, f"passable={passed}")

    ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    check("the passed-test floor is still --min-passed 2181",
          "--through-manifest --min-passed 2181" in ci, "floor changed or missing")
    source = (ROOT / "scripts" / "rust_test_inventory.py").read_text(encoding="utf-8")
    # Prose may name the floor; the checker must not accept or derive one. No
    # option, no parse, no default: the floor stays the verifier's business.
    check("the inventory never accepts or derives a passed-test floor",
          "min_passed" not in source and "min-passed\"" not in source
          and "min-passed\'" not in source,
          "the checker handles a passed-test floor")
    check("the inventory checker never writes outside --generate --write",
          'options["write"]' in source and "write_text" in source
          and source.count("write_text") == 1, "unexpected write path")


def deletion_above_floor_case(root: pathlib.Path) -> None:
    """One test deleted, the suite still far above 2181, and the check still fails."""
    committed = inventory.load_manifest(inventory.MANIFEST)
    names = list(committed["tests"])
    victim = next(name for name in names if name not in set(committed["ignored_tests"]))
    remaining = [name for name in names if name != victim]

    fixture = Fixture(root / "above-floor", remaining, ignored=committed["ignored_tests"])
    fixture.write_manifest(names)
    check("the deletion fixture is still above the 2181 floor",
          len(remaining) - len(committed["ignored_tests"]) > 2181,
          f"remaining={len(remaining)}")
    check("deleting a test fails the inventory even though the count is above 2181",
          fixture.verify() == 1 and len(remaining) > 2181,
          f"remaining={len(remaining)}")


def assert_rejected(name: str, code: int, output: str, error: str,
                    expected: str, expected_code: int) -> None:
    """A rejection must name the problem, exit non-zero and never traceback."""
    check(f"{name} exits {expected_code}", code == expected_code,
          f"exit={code} stdout={output[-200:]!r} stderr={error[-200:]!r}")
    check(f"{name} says what is wrong", expected in output or expected in error,
          f"stdout={output[-400:]!r} stderr={error[-400:]!r}")
    combined = output + error
    check(f"{name} emits no traceback",
          "Traceback (most recent call last)" not in combined
          and "most recent call last" not in combined, combined[-400:])


def cli_diagnostic_cases(root: pathlib.Path) -> None:
    """F-2: invalid --from-file usage is a diagnostic, not a crash."""
    fixture = Fixture(root / "cli", BASE)
    fixture.write_manifest(BASE, ignored=[])
    listing_path = str(fixture.listing)
    manifest = str(fixture.manifest)
    baseline = fixture.manifest.read_bytes()

    # 1. the flag with no value used to index past the end of argv (IndexError).
    code = fixture._run_cli(["--check", "--from-file"])
    assert_rejected("--from-file with no value", code, fixture.output, fixture.error,
                    "--from-file", 2)
    check("--from-file with no value prints usage, not a verdict",
          "usage: rust_test_inventory.py" in fixture.error
          and "FAIL" not in fixture.output, fixture.output[-200:])

    # 1b. a following flag is a missing value too, not a path named `--manifest`.
    code = fixture._run_cli(["--check", "--from-file", "--manifest", manifest])
    assert_rejected("--from-file followed by another flag", code, fixture.output,
                    fixture.error, "--from-file", 2)

    # 1c. an empty value would otherwise resolve to the working directory.
    code = fixture._run_cli(["--check", "--from-file", ""])
    assert_rejected("--from-file with an empty value", code, fixture.output,
                    fixture.error, "--from-file", 2)

    # 1d. the other two path flags take the same route.
    code = fixture._run_cli(["--check", "--ignored-from-file"])
    assert_rejected("--ignored-from-file with no value", code, fixture.output,
                    fixture.error, "--ignored-from-file", 2)
    code = fixture._run_cli(["--check", "--manifest"])
    assert_rejected("--manifest with no value", code, fixture.output, fixture.error,
                    "--manifest", 2)

    # 2. a path that does not exist (FileNotFoundError).
    missing = str(fixture.directory / "no-such-listing.txt")
    code = fixture._run_cli(["--check", "--from-file", missing, "--manifest", manifest])
    assert_rejected("a nonexistent --from-file", code, fixture.output, fixture.error,
                    "does not exist", 1)

    # 3. a directory (IsADirectoryError on POSIX, PermissionError on Windows).
    code = fixture._run_cli(["--check", "--from-file", str(fixture.directory),
                             "--manifest", manifest])
    assert_rejected("a directory passed to --from-file", code, fixture.output,
                    fixture.error, "is a directory", 1)

    # 4. a permission problem, injected so the case is deterministic on Windows.
    original_read_text = pathlib.Path.read_text

    def deny(self, *args, **kwargs):
        raise PermissionError(13, "Permission denied", str(self))

    pathlib.Path.read_text = deny
    try:
        code = fixture._run_cli(["--check", "--from-file", listing_path,
                                 "--manifest", manifest])
    finally:
        pathlib.Path.read_text = original_read_text
    assert_rejected("an unreadable --from-file", code, fixture.output, fixture.error,
                    "could not be read", 1)

    # 4b. a path the OS cannot open at all (embedded NUL -> ValueError).
    code = fixture._run_cli(["--check", "--from-file", listing_path + "\x00x",
                             "--manifest", manifest])
    assert_rejected("an unopenable --from-file path", code, fixture.output,
                    fixture.error, "could not be opened", 1)

    # 5. malformed, empty and truncated listings still fail closed through the CLI.
    fixture.write_listing(BASE[:1], declared=4)
    code = fixture._run_cli(["--check", "--from-file", listing_path, "--manifest", manifest])
    assert_rejected("a truncated --from-file listing", code, fixture.output,
                    fixture.error, "truncated", 1)
    fixture.write_listing([], declared=0)
    code = fixture._run_cli(["--check", "--from-file", listing_path, "--manifest", manifest])
    assert_rejected("an empty --from-file listing", code, fixture.output,
                    fixture.error, "empty", 1)
    fixture.write_listing(BASE, extra=["not a test path at all: test"])
    code = fixture._run_cli(["--check", "--from-file", listing_path, "--manifest", manifest])
    assert_rejected("a malformed --from-file listing", code, fixture.output,
                    fixture.error, "malformed", 1)

    # 6. valid input keeps its exact behaviour, stays read-only and is repeatable.
    fixture.write_listing(BASE)
    argv = ["--check", "--from-file", listing_path,
            "--ignored-from-file", str(fixture.ignored_listing), "--manifest", manifest]
    code = fixture._run_cli(argv)
    first_stdout, first_stderr = fixture.output, fixture.error
    check("a valid --from-file listing still passes", code == 0
          and "match the committed manifest" in fixture.output,
          f"exit={code} stdout={fixture.output[-200:]!r}")
    check("a valid --check writes nothing to stderr", fixture.error == "", repr(fixture.error))
    code_again = fixture._run_cli(argv)
    check("the CLI is deterministic across two identical runs",
          code_again == code and fixture.output == first_stdout
          and fixture.error == first_stderr, "output or exit code changed")
    check("no CLI case rewrote the manifest",
          fixture.manifest.read_bytes() == baseline, "the manifest was modified")

    # 7. the exit-code contract itself: 2 for usage, 1 for bad input, 0 for a match.
    codes = {
        "usage": fixture._run_cli(["--check", "--from-file"]),
        "bad input": fixture._run_cli(["--check", "--from-file", missing,
                                       "--manifest", manifest]),
        "match": fixture._run_cli(argv),
    }
    check("exit codes are 2 (usage), 1 (bad input) and 0 (match)",
          codes == {"usage": 2, "bad input": 1, "match": 0}, str(codes))


def main() -> int:
    with tempfile.TemporaryDirectory() as temporary:
        root = pathlib.Path(temporary)
        cli_diagnostic_cases(root)
        mutation_cases(root)
        deletion_above_floor_case(root)
    independence_cases()

    failed = [name for name, ok, _ in CHECKS if not ok]
    print(f"\nrust test inventory: {len(CHECKS) - len(failed)} checks, {len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
