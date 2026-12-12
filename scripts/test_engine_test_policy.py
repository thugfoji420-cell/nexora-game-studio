#!/usr/bin/env python3
"""Contract and mutation tests for the engine test classification policy.

Every case is built from a synthetic corpus with the real checker functions, so
the tests pin the policy's decisions rather than a file's current contents. The
last group runs the checker over the real tree: a policy that only works on
fixtures proves nothing about the repository it guards.
"""

from __future__ import annotations

import ast
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))

import engine_test_policy as policy  # noqa: E402

FAILED = 0
CHECKS = 0


def check(name: str, ok: bool, detail: str = "") -> None:
    global FAILED, CHECKS
    CHECKS += 1
    if ok:
        print("PASS  %s" % name)
        return
    FAILED += 1
    print("FAIL  %s  [%s]" % (name, detail))


def inventory(names: list[str], ignored: list[str] | None = None) -> dict:
    ignored = ignored or []
    return {"schema": 1, "tests": list(names), "ignored_tests": list(ignored),
            "ignored": len(ignored), "total": len(names), "benchmarks": 0,
            "benchmark_tests": []}


def marker(text: str):
    return policy.parse_marker(text, "fixture.rs", 1)


def test(name: str, ignored: bool = False, reason: str = "", marker_text: str | None = None,
         probes: list[str] | None = None, early: bool = False) -> policy.Test:
    return policy.Test("fixture.rs", name, 1, ignored, reason,
                       marker(marker_text) if marker_text else None,
                       probes or [], early)


def problems(tests, suites, inv) -> list[str]:
    return policy.verify(tests, suites, inv)


def errors(text: str) -> str:
    try:
        marker(text)
    except policy.PolicyError as error:
        return str(error)
    return ""


def suite(relative: str, marker_text: str | None, claims: bool):
    return (relative, marker(marker_text) if marker_text else None, "", claims)


# --- marker grammar ---------------------------------------------------------

one = marker("required=a1111 reason=needs a local A1111 API")
check("a required marker carries its engine and reason",
      (one.classification, one.engine, one.reason) == ("engine-required", "a1111", "needs a local A1111 API"),
      repr(one))

free = marker("free reason=child re-entry point")
check("a free marker is engine-free with no engine", (free.classification, free.engine) == ("engine-free", None))

conditional = marker("free reason=replays a captured corpus conditional=NEXORA_R4R_CORPUS")
check("a conditional marker binds an env var", conditional.conditional == "NEXORA_R4R_CORPUS")

check("no classification is malformed", "no classification" in errors("reason=nothing said"), errors("reason=nothing said"))
check("an unknown engine is malformed", "unknown engine" in errors("required=mayacad reason=x"), errors("required=mayacad reason=x"))
check("an empty reason is malformed", "no reason" in errors("required=a1111"), errors("required=a1111"))
check("required plus conditional is contradictory",
      "cannot also be conditional" in errors("required=a1111 reason=x conditional=NEXORA_A"),
      errors("required=a1111 reason=x conditional=NEXORA_A"))
check("a conditional that is not the tail is malformed",
      "must end the marker" in errors("free reason=x conditional=NEXORA_A extra"),
      errors("free reason=x conditional=NEXORA_A extra"))
check("a reason containing 'free' is not a second classification",
      marker("free reason=this stays free of engines").classification == "engine-free")

# --- classification rules ---------------------------------------------------

BASE = ["alpha::tests::one", "alpha::tests::two", "beta::tests::helper"]
CLEAN = inventory(BASE, ["beta::tests::helper"])
clean_tests = [
    test("one", marker_text="free reason=plain unit test"),
    test("two"),
    test("helper", ignored=True, reason="child re-entry point",
         marker_text="free reason=child re-entry point"),
]
check("a classified corpus reports nothing",
      problems(clean_tests, [], CLEAN) == [], str(problems(clean_tests, [], CLEAN)))

unclassified = problems([test("helper", ignored=True, reason="child re-entry point")], [], CLEAN)
check("an ignored test without a marker fails closed",
      any("ignored test is unclassified" in item for item in unclassified), str(unclassified))

mismatch = problems([test("helper", ignored=True, reason="needs a running Blender install",
                          marker_text="free reason=asserts on fixtures")], [], CLEAN)
check("an ignore reason naming an engine contradicts engine-free classification",
      any("names blender but the marker says engine-free" in item for item in mismatch), str(mismatch))

mismatch = problems([test("helper", ignored=True, reason="needs a running Blender install",
                          marker_text="required=a1111 reason=wrong engine")], [], CLEAN)
check("a marker naming an engine the reason does not name fails",
      any("marker says a1111" in item for item in mismatch), str(mismatch))

failover = problems([test("helper", ignored=True,
                          reason="burns real Gemini quota and generates one real A1111 image",
                          marker_text="required=gemini reason=burns real Gemini quota")], [], CLEAN)
check("a two-engine reason accepts either named engine", failover == [], str(failover))

running = problems([test("two", marker_text="required=comfyui reason=needs ComfyUI")], [], CLEAN)
check("an engine-required test that is not ignored fails",
      any("not #[ignore]d" in item for item in running), str(running))

orphan = problems([test("three", marker_text="required=a1111 reason=x")], [], CLEAN)
check("a marker naming no listed test fails", any("names no test" in item for item in orphan), str(orphan))

ambiguous = problems([test("one", marker_text="required=a1111 reason=x")], [],
                     inventory(BASE + ["gamma::tests::one"], ["beta::tests::helper"]))
check("a marker matching two listing entries is refused",
      any("ambiguous" in item for item in ambiguous), str(ambiguous))

vacuous = problems([test("two", probes=["NEXORA_RUN_DIR"], early=True)], [], CLEAN)
check("a test that no-ops without an evidence dir must declare it",
      any("asserts nothing" in item for item in vacuous), str(vacuous))

declared = problems([test("one", marker_text="free reason=plain unit test"),
                     test("two", probes=["NEXORA_RUN_DIR"], early=True,
                          marker_text="free reason=verifies a captured run conditional=NEXORA_RUN_DIR"),
                     test("helper", ignored=True, reason="child re-entry point",
                          marker_text="free reason=child re-entry point")], [], CLEAN)
check("a declared conditional test is accepted", declared == [], str(declared))

wrong_env = problems([test("two", probes=["NEXORA_RUN_DIR"], early=True,
                           marker_text="free reason=verifies a captured run conditional=NEXORA_OTHER")],
                     [], CLEAN)
check("a conditional bound to the wrong env var fails",
      any("conditional=NEXORA_OTHER" in item for item in wrong_env), str(wrong_env))

# --- the vacuous-skip boundary (documented, not claimed) --------------------
# The rule sees one idiom: a literal NEXORA_ probe in the body plus `else {
# return; }` or `let Ok(..) else { return; }`. These checks pin the boundary so a
# future edit cannot quietly turn the documentation back into a claim of
# exhaustive skip detection.

boundary = [
    "fn two() {",
    "    let Some(root) = acl_root() else {",
    '        eprintln!("ACL TEST NOT RUN: no disposable root");',
    "        return;",
    "    };",
    "}",
]
_, boundary_probes, boundary_early = policy.function_body(boundary, 0)
check("a helper-mediated let-Some skip is outside the rule",
      boundary_probes == [] and boundary_early is False,
      "probes=%s early=%s" % (boundary_probes, boundary_early))
check("a helper-mediated skip passes the policy unflagged, by documented limitation",
      problems([test("two", probes=boundary_probes, early=boundary_early)], [],
               inventory(["alpha::tests::two"], [])) == [],
      str(problems([test("two", probes=boundary_probes, early=boundary_early)], [],
                   inventory(["alpha::tests::two"], []))))

if_guard = ["fn two() {", "    if symlink_creation_is_denied() {", "        return;", "    }", "}"]
_, if_probes, if_early = policy.function_body(if_guard, 0)
check("a plain if-return guard is outside the rule",
      if_probes == [] and if_early is False, "probes=%s early=%s" % (if_probes, if_early))

ok_else = [
    "fn two() {",
    '    let Ok(dir) = std::env::var("NEXORA_RUN_DIR") else {',
    "        return;",
    "    };",
    "}",
]
_, ok_probes, ok_early = policy.function_body(ok_else, 0)
check("the recognised let-Ok probe guard is still detected",
      ok_probes == ["NEXORA_RUN_DIR"] and ok_early is True,
      "probes=%s early=%s" % (ok_probes, ok_early))
check("the recognised form without a marker is still a violation",
      any("asserts nothing" in item
          for item in problems([test("two", probes=ok_probes, early=ok_early)], [], CLEAN)),
      str(problems([test("two", probes=ok_probes, early=ok_early)], [], CLEAN)))

# --- the Rust lexical scanner behind function_body -------------------------
# extraction, not detection: braces in literals and comments must not move the
# end of a function, and malformed input must fail closed.

false_negative = [
    "fn a_probe_guard() {",
    '    let note = "a } brace inside a string";',
    '    let Ok(dir) = std::env::var("NEXORA_RUN_DIR") else {',
    "        return;",
    "    };",
    "}",
]
neg_body, neg_probes, neg_early = policy.function_body(false_negative, 0)
check("a `}` inside a string cannot truncate the body before a real probe",
      neg_probes == ["NEXORA_RUN_DIR"] and neg_early is True,
      "probes=%s early=%s lines=%d" % (neg_probes, neg_early, len(neg_body.splitlines())))
check("the string case keeps the whole body, closing brace included",
      len(neg_body.splitlines()) == 6 and neg_body.splitlines()[-1] == "}", neg_body)

false_positive = [
    "fn plain() {",
    '    let note = "a { brace inside a string";',
    "}",
    "fn next_test() {",
    '    let Ok(dir) = std::env::var("NEXORA_OTHER") else {',
    "        return;",
    "    };",
    "}",
]
pos_body, pos_probes, pos_early = policy.function_body(false_positive, 0)
check("a `{` inside a string cannot extend the body into the next function",
      pos_probes == [] and pos_early is False and len(pos_body.splitlines()) == 3
      and "next_test" not in pos_body,
      "probes=%s early=%s\n%s" % (pos_probes, pos_early, pos_body))
check("a probe in the next function is not attributed to this one",
      problems([test("plain", probes=pos_probes, early=pos_early)], [],
               inventory(["alpha::tests::plain"], [])) == [],
      str(problems([test("plain", probes=pos_probes, early=pos_early)], [],
                   inventory(["alpha::tests::plain"], []))))
_, next_probes, next_early = policy.function_body(false_positive, 3)
check("the next function's own guard is still found in its own slice",
      next_probes == ["NEXORA_OTHER"] and next_early is True,
      "probes=%s early=%s" % (next_probes, next_early))

comments = [
    "fn annotated() {",
    "    // a } in a line comment must not close the function",
    "    /* a { nested /* } */ { comment */",
    "    let note = 1;",
    "}",
]
comment_body, comment_probes, comment_early = policy.function_body(comments, 0)
check("braces in line and nested block comments do not move the end",
      len(comment_body.splitlines()) == 5 and comment_probes == [] and comment_early is False,
      comment_body)

fake_code = [
    "fn documented() {",
    '    // env::var("NEXORA_FAKE") else { return; }',
    "}",
    "fn after() { }",
]
fake_body, fake_probes, fake_early = policy.function_body(fake_code, 0)
check("fake Rust code in a comment cannot extend the extracted body",
      len(fake_body.splitlines()) == 3 and "fn after" not in fake_body, fake_body)
check("probes are still matched on raw body text, comments included (ENV_PROBE unchanged)",
      fake_probes == ["NEXORA_FAKE"] and fake_early is True,
      "probes=%s early=%s" % (fake_probes, fake_early))

literals = r'''fn literals() {
    let escaped = "a quote \" then a brace }";
    let raw_one = r"a } brace";
    let raw_two = r#"a } "quoted" { brace"#;
    let raw_three = r###"a } "{ nested "###;
    let bytes = b"} {";
    let raw_bytes = br#"}{"#;
    let braces = ('{', '}');
}'''.splitlines()
literal_body, literal_probes, literal_early = policy.function_body(literals, 0)
check("strings, raw strings, byte strings and char literals cannot move the end",
      len(literal_body.splitlines()) == 9 and literal_probes == [] and literal_early is False,
      literal_body)

lifetimes = r'''fn borrowed<'a>(value: &'a str) -> &'static str {
    let open: char = '{';
    let close = '}';
    'outer: loop {
        if open == '{' && close == '}' {
            break 'outer;
        }
    }
    value
}'''.splitlines()
lifetime_body, lifetime_probes, lifetime_early = policy.function_body(lifetimes, 0)
check("lifetimes and labels are not read as character literals",
      len(lifetime_body.splitlines()) == 10 and lifetime_probes == [] and lifetime_early is False,
      lifetime_body)

nested = r'''fn nested_structure() {
    let outer = |value: u8| {
        if value > 1 {
            match value {
                0 => { }
                _ => { }
            }
        }
        value
    };
    outer(1);
}'''.splitlines()
nested_body, _, _ = policy.function_body(nested, 0)
check("closures and nested control-flow braces still count as structure",
      len(nested_body.splitlines()) == 12 and nested_body.splitlines()[-2] == "    outer(1);",
      nested_body)

malformed = [
    ("an unterminated string", ["fn broken() {", '    let text = "no end;', "}"], "unterminated"),
    ("an unterminated raw string", ["fn broken() {", '    let raw = r#"no end;', "}"], "unterminated"),
    ("an unterminated block comment", ["fn broken() {", "    /* no end {", "}"], "unterminated"),
    ("unbalanced braces", ["fn broken() {", "    let value = 1;"], "unbalanced"),
    ("no body at all", ["fn broken();"], "no function body"),
]
for label, broken, expected in malformed:
    try:
        policy.function_body(broken, 0)
        outcome = "returned a body"
    except policy.PolicyError as error:
        outcome = str(error)
    check("%s fails closed instead of returning a body" % label,
          expected in outcome, outcome)

count_mismatch = problems(clean_tests, [], inventory(BASE, []))
check("source and listing must agree on how many tests are ignored",
      any("the source says" in item for item in count_mismatch), str(count_mismatch))

ghost = problems(clean_tests, [],
                 inventory(BASE + ["gamma::tests::gone"],
                           ["beta::tests::helper", "gamma::tests::gone"]))
check("a listing that ignores a test absent from source fails",
      any("no such test exists" in item for item in ghost), str(ghost))

unmarked_listed = problems([test("helper", ignored=True, reason="child re-entry point"),
                            test("one"), test("two")], [],
                           inventory(BASE, ["beta::tests::helper", "alpha::tests::two"]))
check("a listing-ignored test with no marker fails",
      any("unclassified" in item for item in unmarked_listed), str(unmarked_listed))

# --- suites -----------------------------------------------------------------

unmarked_suite = problems([], [suite("scripts/test_ao.py", None, True)], inventory([], []))
check("a suite that says it runs in Blender must be marked",
      any("carries no engine marker" in item for item in unmarked_suite), str(unmarked_suite))

wrong_suite = problems([], [suite("scripts/test_ao.py", "required=a1111 reason=x", True)], inventory([], []))
check("a Blender suite marked as another engine fails",
      any("claims Blender but is marked a1111" in item for item in wrong_suite), str(wrong_suite))

overclaim = problems([], [suite("scripts/test_ci.py", "required=blender reason=x", False)], inventory([], []))
check("a suite marked engine-required without claiming it fails",
      any("does not claim to need it" in item for item in overclaim), str(overclaim))

# --- report -----------------------------------------------------------------

report_inv = inventory(BASE, ["beta::tests::helper"])
report_tests = [
    test("one"),
    test("two"),
    test("helper", ignored=True, reason="child re-entry point",
         marker_text="free reason=child re-entry point"),
]
first = policy.report_markdown(report_tests, [], report_inv, [])
second = policy.report_markdown(report_tests, [], report_inv, [])
check("the report is deterministic", first == second, "two renders differ")
check("engine-required tests are reported as not selected",
      "engine-required | not-selected" in first
      and "engine-required | selected" not in first, first)
check("the report states the passable arithmetic",
      "Discovered 3, ignored 1, passable 2" in first, first)
check("the report states the vacuous-skip scope instead of claiming exhaustiveness",
      "Scope of the vacuous-skip rule" in first and "not inferred" in first, first)

engine_report = policy.report_markdown(
    [test("one", ignored=True, reason="needs a running local A1111 API",
          marker_text="required=a1111 reason=needs a running local A1111 API"),
     test("two")],
    [], inventory(["alpha::tests::one", "alpha::tests::two"], ["alpha::tests::one"]), [])
check("an engine-required test is never reported as executed",
      "| engine-required | not-selected (`#[ignore]`) | not selected | 1 |" in engine_report
      and "engine-required | selected" not in engine_report, engine_report)

# --- the real repository ----------------------------------------------------

source = (ROOT / "scripts" / "engine_test_policy.py").read_text(encoding="utf-8")
tree = ast.parse(source)
writes = [node for node in ast.walk(tree)
          if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
          and node.func.attr in ("write_text", "write_bytes")]
check("the policy has exactly one write path", len(writes) == 1,
      "%d write calls" % len(writes))
check("the only write path is the report CI asked for",
      "Path(args.report).write_text" in source, "the report path is not the sole write")
check("the policy reads the committed inventory instead of re-deriving the list",
      "rust-test-inventory.json" in source and "def load_inventory" in source
      and source.count("write_text") == 1, "the inventory is not read")
check("the policy imports no engine launcher or network client",
      not re.search(r"^\s*(import|from)\s+(socket|http|requests|urllib|shutil)", source, re.M)
      and "Popen" not in source and "os.system" not in source, "")

real = policy.load_inventory()
real_tests, real_suites, _ = policy.collect_all()
real_problems = policy.verify(real_tests, real_suites, real)
check("the committed corpus satisfies the policy", real_problems == [], str(real_problems[:3]))
# The pins that used to stand here (2189 tests, 7 ignored, 2182 passable) were the
# numbers of one regeneration, so every deliberate inventory update failed this
# contract instead of the thing it exists to protect. The invariants are the
# arithmetic of the file and the suite's floor, not a frozen count.
check("the inventory arithmetic is honest",
      real["total"] == len(real["tests"])
      and real["ignored"] == len(real["ignored_tests"])
      and real["total"] - real["ignored"] >= 2181,
      "%d-%d" % (real["total"], real["ignored"]))
required = [item for item in real_tests if item.classification == "engine-required"]
check("every engine-required test is one of the committed ignores",
      {item.name for item in required} <= {name.rsplit("::", 1)[-1] for name in real["ignored_tests"]},
      str(sorted(item.name for item in required)))
check("the real corpus classifies every ignored test the listing carries",
      len([item for item in real_tests if item.ignored and item.marker is not None])
      == len(real["ignored_tests"]),
      str(len([item for item in real_tests if item.ignored])))
engines = {item.marker.engine for item in required}
check("the engines seen are the engines the policy declares",
      bool(engines) and engines <= set(policy.ENGINES),
      str(sorted(engines)))

workflow = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
step = re.search(r"- name: Engine test classification policy\n(?:.*\n)*?        run: (?P<run>[^\n]+)",
                 workflow)
check("CI runs the policy as its own captured gate", step is not None,
      "no engine policy step in ci.yml")
if step is not None:
    command = step.group("run")
    check("the policy gate cannot launch an engine",
          "engine_test_policy.py --check" in command
          and not re.search(r"\b(cargo|blender|comfy|a1111|hunyuan|ollama|curl)\b", command),
          command)
    check("the policy gate writes its report for the log archive",
          "--report ci-logs/engine-policy.md" in command, command)

print("\rengine test policy contract: %d checks, %d failed" % (CHECKS, FAILED))
raise SystemExit(1 if FAILED else 0)
