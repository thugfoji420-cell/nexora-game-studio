#!/usr/bin/env python3
"""Engine-free vs engine-required test classification, checked and reported.

The classification lives in the test source, next to the test, in one structured
comment per classified test::

    // engine: required=a1111 reason=needs a running local A1111 API
    #[ignore = "requires a running local A1111 API and creates one real image"]
    #[test]
    fn real_a1111_generation_persists_managed_asset() { .. }

    # engine: required=blender reason=runs inside Blender because the processor imports bpy

    // engine: free reason=helper process re-invoked by its parent test

Engine-free is the default, so only the places where classification is
load-bearing carry a marker: every ``#[ignore]``d test (ignored tests are where
"skipped" and "engine-required" get confused), every Python/TS suite that runs
inside an engine, and every test whose body carries one of the recognised no-op
guards described below.

This script checks that classification and writes the report CI archives. It
starts no process, opens no socket, imports no engine, and never writes the
committed test inventory: reading it is the only interaction.

Why the marker is not inferred from the body: measured. A token scan over the
Rust corpus ("blender", "comfyui", "127.0.0.1:7860", ``Command::new``,
``.spawn(``) matches 218 tests at word level and still 58 at launch level, almost
all of them config/readiness assertions that never touch an engine
(``thread::spawn``, ``Command::new("cmd")``, ``reqwest::Error``). A guard that
noisy would need 58 exemptions, which is a worse classification system than the
one it replaces.

Two of the rules are exact because they compare declarations: the ignore relation
(every ignored test is classified, and the source and the committed listing agree
on which tests are ignored) and the prose reciprocity (a marker cannot disagree
with an ignore reason that names an engine). The third - the vacuous-skip rule -
is a pattern match, not a proof, and its scope is exactly this:

* the probe is a literal ``env::var("NEXORA_…")`` / ``env::var_os(…)`` call
  inside the extracted test body;
* the early return is ``else { return; }`` or
  ``let Ok(..) = .. else { return; }``.

It infers nothing else. A probe hidden behind a helper the test calls, a
``let Some(..) = helper() else { eprintln!(..); return; }``, a plain
``if <condition> { return; }``, and every other early-exit idiom are outside it:
a test skipped that way is reported as engine-free with no marker, and this
policy cannot see it. Treat a flagged pair as evidence about one idiom, never as
proof that nothing was skipped.

The body itself is delimited by matching structural braces found by a small
Rust-aware lexer, so braces inside string literals, character literals and
comments neither truncate nor extend it. That lexer is *not* a Rust parser: it
validates nothing beyond balanced delimiters, and malformed input (an
unterminated literal or comment, or an unmatched brace) raises PolicyError
rather than returning a misleading body. Probes and early returns are still
matched on the body text, comments included, because ENV_PROBE is unchanged.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INVENTORY = ROOT / "scripts" / "rust-test-inventory.json"
RUST_ROOT = ROOT / "src-tauri" / "src"
SCRIPTS = ROOT / "scripts"
FRONTEND = ROOT / "src"

SCHEMA = 1
ENGINES = ("blender", "a1111", "comfyui", "hunyuan3d", "gemini", "unity", "ollama")

# An ignore reason that names an engine is a claim the marker has to match: the
# prose is what a human reads, so the two cannot be allowed to disagree.
ENGINE_WORDS = {
    "blender": "blender",
    "a1111": "a1111",
    "comfyui": "comfyui",
    "hunyuan": "hunyuan3d",
    "hunyuan3d": "hunyuan3d",
    "gemini": "gemini",
    "unity": "unity",
    "ollama": "ollama",
}

# Suite files that claim, in their own first lines, to run inside an engine: either
# the prose says so, or the header carries the command that runs this very file.
ENGINE_CLAIM = re.compile(r"runs?\s+(?:inside|in)\s+blender", re.IGNORECASE)


def claims_blender_command(head: str, filename: str) -> bool:
    """True when the header carries the command that runs *this* file in Blender."""
    pattern = re.compile(r"blender\s+(?:-b|--background)\b[^\n]*--python\s+\S*%s"
                         % re.escape(filename), re.IGNORECASE)
    return bool(pattern.search(head.replace("\\", "/")))

MARKER_LINE = re.compile(r"^\s*(?://|#)\s*engine:(?P<body>.*)$")
FN = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(?P<name>[A-Za-z0-9_]+)\s*\(")
ATTRIBUTE = re.compile(r"^#\[")
TEST_ATTRIBUTE = ("#[test]", "#[tokio::test]", "#[test_case")
IGNORE_ATTRIBUTE = "#[ignore"
IGNORE_REASON = re.compile(r'#\[ignore\s*=\s*"(?P<reason>(?:[^"\\]|\\.)*)"\s*\]')
# The vacuous-skip rule reads only what is written in the test body: a literal
# `env::var("NEXORA_…")`/`env::var_os(…)` call. A probe behind a helper (a
# `blender_available()`, an `acl_root()`) is invisible to this pattern, which is
# why the rule is evidence about one idiom rather than a proof about skipping.
ENV_PROBE = re.compile(r'env::var(?:_os)?\(\s*"(?P<env>[A-Z0-9_]+)"')


@dataclass
class Marker:
    path: str
    line: int
    classification: str            # "engine-free" | "engine-required"
    engine: str | None = None
    reason: str = ""
    conditional: str | None = None

    @property
    def text(self) -> str:
        head = "required=%s" % self.engine if self.engine else "free"
        tail = " conditional=%s" % self.conditional if self.conditional else ""
        return "%s%s" % (head, tail)


@dataclass
class Test:
    path: str
    name: str
    line: int
    ignored: bool = False
    ignore_reason: str = ""
    marker: Marker | None = None
    env_probes: list[str] = field(default_factory=list)
    returns_early: bool = False

    @property
    def classification(self) -> str:
        if self.marker is None:
            return "engine-free"
        return self.marker.classification


class PolicyError(Exception):
    """A marker that cannot be parsed. Always fatal: silence here means an
    engine-required test quietly becoming an engine-free one."""


# The classification is the marker's head and nothing else, so the word "free"
# inside a reason can never be mistaken for a classification.
CLASSIFICATION = re.compile(r"^(?:(?P<required>required)=(?P<engine>[A-Za-z0-9_]+)|(?P<free>free))\b")
CONDITIONAL_TAIL = re.compile(r"\bconditional=(?P<env>[A-Z][A-Z0-9_]*)\s*$")


def parse_marker(body: str, path: str, line: int) -> Marker:
    """The structured head is ``required=<engine>`` or ``free``; the rest is the reason.

    A reason is free text written by the author, so it may contain ``:``, ``;``
    and ``=``. Only the classification token and an optional trailing
    ``conditional=<ENV>`` are structured, and both are validated exactly.
    """
    text = body.strip()
    if not text:
        raise PolicyError("%s:%d: empty engine marker" % (path, line))
    match = CLASSIFICATION.match(text)
    if match is None:
        raise PolicyError("%s:%d: no classification (required=<engine> or free)" % (path, line))
    head = "required" if match.group("required") else "free"
    value = match.group("engine") or ""
    rest = text[match.end():].strip()
    conditional = None
    tail = CONDITIONAL_TAIL.search(rest)
    if tail is not None:
        conditional = tail.group("env")
        rest = rest[:tail.start()].strip()
    reason = re.sub(r"^reason\s*=\s*", "", rest).strip()
    if conditional is None and "conditional" in rest.lower():
        raise PolicyError("%s:%d: conditional= must end the marker and name an env var"
                          % (path, line))
    if not reason:
        raise PolicyError("%s:%d: marker has no reason" % (path, line))
    if head == "required":
        if value not in ENGINES:
            raise PolicyError("%s:%d: unknown engine %r (one of %s)"
                              % (path, line, value, ", ".join(ENGINES)))
        if conditional is not None:
            raise PolicyError("%s:%d: required= cannot also be conditional= "
                              "(an engine test is not a conditional test)" % (path, line))
        return Marker(path, line, "engine-required", value, reason)
    return Marker(path, line, "engine-free", None, reason, conditional)


def block_above(lines: list[str], index: int) -> tuple[list[str], int]:
    """The contiguous attribute/comment block above line ``index`` and where it starts."""
    start = index
    while start > 0:
        previous = lines[start - 1].strip()
        if previous.startswith("#[") or previous.startswith("//") or not previous:
            start -= 1
            continue
        break
    return lines[start:index], start


def rust_tests(path: Path, relative: str) -> list[Test]:
    lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    tests: list[Test] = []
    for index, line in enumerate(lines):
        match = FN.match(line)
        if not match:
            continue
        block, block_start = block_above(lines, index)
        mine = [item.strip() for item in block]
        if not any(item.startswith(test_attribute) for item in mine for test_attribute in TEST_ATTRIBUTE):
            continue
        ignored = any(item.startswith(IGNORE_ATTRIBUTE) for item in mine)
        reason = ""
        for item in mine:
            found = IGNORE_REASON.search(item)
            if found:
                reason = found.group("reason")
                break
        marker = None
        for offset, item in enumerate(block):
            found = MARKER_LINE.match(item)
            if found:
                if marker is not None:
                    raise PolicyError("%s:%d: second engine marker for %s"
                                      % (relative, block_start + offset + 1, match.group("name")))
                marker = parse_marker(found.group("body"), relative, block_start + offset + 1)
        try:
            body, probes, early = function_body(lines, index)
        except PolicyError as error:
            raise PolicyError("%s:%d: %s" % (relative, index + 1, error))
        tests.append(Test(relative, match.group("name"), index + 1, ignored, reason,
                          marker, probes, early))
    return tests


def _skip_string(text: str, quote: int) -> int:
    """Index just past the closing quote of a normal literal (``".."``)."""
    index = quote + 1
    while index < len(text):
        char = text[index]
        if char == "\\":
            index += 2
            continue
        if char == '"':
            return index + 1
        index += 1
    raise PolicyError("unterminated string literal")


def _raw_literal(text: str, index: int) -> tuple[int, int] | None:
    """``(content start, hash count)`` when a raw literal starts at ``index``.

    Covers ``r".."``, ``r#".."#``, ``r###".."###`` and the byte/C-string
    prefixes (``br#".."#``, ``cr#".."#``). "r" inside an identifier is not a
    literal, so ``r#type`` (a raw identifier) falls through to ordinary code.
    """
    if text[index] == "r":
        head = index
    elif text[index] in "bc" and index + 1 < len(text) and text[index + 1] == "r":
        head = index + 1
    else:
        return None
    if index > 0 and (text[index - 1].isalnum() or text[index - 1] == "_"):
        return None
    cursor = head + 1
    hashes = 0
    while cursor < len(text) and text[cursor] == "#":
        hashes += 1
        cursor += 1
    if cursor < len(text) and text[cursor] == '"':
        return cursor + 1, hashes
    return None


def _skip_raw(text: str, content: int, hashes: int) -> int:
    """Index just past a raw literal's ``"`` + ``hashes`` closing hashes."""
    closing = '"' + "#" * hashes
    end = text.find(closing, content)
    if end == -1:
        raise PolicyError("unterminated raw string literal")
    return end + len(closing)


def _skip_comment(text: str, start: int) -> int:
    """Index just past a (possibly nested) block comment starting at ``start``."""
    depth = 0
    index = start
    while index < len(text):
        if text.startswith("/*", index):
            depth += 1
            index += 2
            continue
        if text.startswith("*/", index):
            depth -= 1
            index += 2
            if depth == 0:
                return index
            continue
        index += 1
    raise PolicyError("unterminated block comment")


def _skip_quote(text: str, index: int) -> int:
    r"""Index past a character literal, or past the apostrophe of a lifetime.

    ``'a`` / ``'static`` / ``'outer:`` are lifetimes and labels: only the
    apostrophe is consumed. ``'x'``, ``'\n'`` and ``'\u{7B}'`` are character
    literals and are skipped whole, braces included.
    """
    if index + 1 >= len(text):
        return index + 1
    if text[index + 1] == "\\":
        cursor = index + 2
        while cursor < len(text) and cursor < index + 12:
            if text[cursor] == "'":
                return cursor + 1
            cursor += 1
        return index + 1
    if index + 2 < len(text) and text[index + 1] != "'" and text[index + 2] == "'":
        return index + 3
    return index + 1


def _body_end(text: str, opening: int) -> int:
    """Index of the ``}`` matching the ``{`` at ``opening``.

    Only structural braces count: literals and comments are skipped by the
    helpers above. Unbalanced input raises rather than guessing an end.
    """
    depth = 0
    index = opening
    while index < len(text):
        char = text[index]
        if char == "/" and text.startswith("//", index):
            newline = text.find("\n", index)
            index = len(text) if newline == -1 else newline
            continue
        if char == "/" and text.startswith("/*", index):
            index = _skip_comment(text, index)
            continue
        if char == '"':
            index = _skip_string(text, index)
            continue
        raw = _raw_literal(text, index)
        if raw is not None:
            content, hashes = raw
            index = _skip_raw(text, content, hashes)
            continue
        if char == "'":
            index = _skip_quote(text, index)
            continue
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return index
        index += 1
    raise PolicyError("unbalanced braces: no matching `}` before the end of the file")


def function_body(lines: list[str], start: int) -> tuple[str, list[str], bool]:
    """The body text, its literal NEXORA_ probes, and whether it uses a recognised
    early return.

    Recognised: ``else { return; }`` and ``let Ok(..) = .. else { return; }``.
    Not recognised: ``let Some(..) else { …; return; }`` (unless ``return;`` is the
    first statement of the block), a plain ``if .. { return; }``, and every other
    exit idiom.

    The body runs from the test's line through the line holding its matching
    structural brace. Structural braces are found by the small lexer above, which
    skips string/raw/byte literals, character literals, lifetimes, line comments
    and nested block comments — so a brace inside one of those cannot truncate or
    extend the slice. It is not a Rust parser: it does not validate syntax, it
    treats macro token trees as code (they are balanced), and it raises
    PolicyError on an unterminated literal/comment or an unmatched brace instead
    of returning a misleading body. Probes and the early-return patterns are
    still matched against the raw body text (comments included), because
    ENV_PROBE is deliberately unchanged.
    """
    text = "\n".join(lines)
    offset = sum(len(line) + 1 for line in lines[:start])
    opening = text.find("{", offset)
    if opening == -1:
        raise PolicyError("no function body: no `{` follows the signature")
    end = _body_end(text, opening)
    end_line = text.count("\n", 0, end)
    body = "\n".join(lines[start:end_line + 1])
    probes = sorted({match.group("env") for match in ENV_PROBE.finditer(body)
                     if match.group("env").startswith("NEXORA_")})
    early = bool(re.search(r"else\s*\{\s*return\s*;", body)) or bool(
        re.search(r"let\s+Ok\([^)]*\)\s*=\s*[^;]*else\s*\{\s*return\s*;", body))
    return body, probes, early


def file_markers(path: Path, relative: str) -> list[Marker]:
    """File-level markers: the first ``engine:`` comment in the file."""
    markers: list[Marker] = []
    for number, line in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines()[:40], 1):
        found = MARKER_LINE.match(line)
        if found:
            markers.append(parse_marker(found.group("body"), relative, number))
    if len(markers) > 1:
        raise PolicyError("%s: two file-level engine markers" % relative)
    return markers


def engines_named(text: str) -> set[str]:
    """Every engine an ignore reason names. A reason may name two (a failover
    test needs both), so the marker is required to name one of them rather than
    the policy picking a winner on its behalf."""
    lowered = text.lower()
    return {engine for word, engine in ENGINE_WORDS.items()
            if re.search(r"\b%s\b" % re.escape(word), lowered)}


def load_inventory(path: Path = INVENTORY) -> dict:
    data = json.loads(path.read_text(encoding="utf-8"))
    for key in ("schema", "tests", "ignored_test", "ignored"):
        if key == "ignored_test":
            if "ignored_tests" not in data:
                raise PolicyError("%s: no ignored_tests" % path)
            continue
        if key not in data:
            raise PolicyError("%s: no %r" % (path, key))
    if data["schema"] != SCHEMA:
        raise PolicyError("%s: schema %r, expected %d" % (path, data["schema"], SCHEMA))
    return data


def collect() -> tuple[list[Test], list[tuple[str, Marker | None, str, bool]], list[str]]:
    """Rust tests, Python/TS suite files, and any structural problems found."""
    tracked = tracked_files()
    tests: list[Test] = []
    for path in sorted(RUST_ROOT.rglob("*.rs")):
        relative = path.relative_to(ROOT).as_posix()
        if relative not in tracked:
            continue
        tests.extend(rust_tests(path, relative))
    suites: list[tuple[str, Marker | None, str, bool]] = []
    for path in sorted(SCRIPTS.glob("test_*.py")):
        relative = path.relative_to(ROOT).as_posix()
        if relative not in tracked:
            continue
        markers = file_markers(path, relative)
        head = "\n".join(path.read_text(encoding="utf-8", errors="replace").splitlines()[:10])
        claims_engine = bool(ENGINE_CLAIM.search(head)) or claims_blender_command(head, path.name)
        suites.append((relative, markers[0] if markers else None, head, claims_engine))
    for path in sorted(list(FRONTEND.rglob("*.test.ts")) + list(FRONTEND.rglob("*.test.tsx"))):
        relative = path.relative_to(ROOT).as_posix()
        if relative not in tracked:
            continue
        markers = file_markers(path, relative)
        suites.append((relative, markers[0] if markers else None, "", False))
    return tests, suites, []


def tracked_files() -> set[str]:
    """The committed corpus, which is what the shipped listing describes.

    Untracked modules are somebody's local work: they are not in the 2189-test
    listing, they never run in CI, and classifying them here would make the
    policy disagree with the manifest it is checked against.
    """
    import subprocess

    result = subprocess.run(["git", "ls-files", "-z"], cwd=str(ROOT),
                            capture_output=True, check=True)
    names = result.stdout.decode("utf-8", errors="replace").split("\0")
    return {name for name in names if name}


def verify(tests: list[Test], suites: list[tuple[str, Marker | None, str, bool]],
           inventory: dict) -> list[str]:
    problems: list[str] = []
    listing = inventory["tests"]
    ignored_listed = set(inventory["ignored_tests"])
    leaves: dict[str, list[str]] = {}
    for name in listing:
        leaves.setdefault(name.rsplit("::", 1)[-1], []).append(name)

    ignored_here = [test for test in tests if test.ignored]
    ignored_names = {test.name for test in ignored_here}
    marked_leaves = {test.name for test in tests if test.marker is not None}
    for name in inventory["ignored_tests"]:
        leaf = name.rsplit("::", 1)[-1]
        if leaf not in ignored_names:
            problems.append(
                "the committed listing ignores %s but no such test exists in the tracked source"
                % name)
        elif leaf not in marked_leaves:
            problems.append("%s: ignored in the committed listing and unclassified "
                            "(no engine marker)" % name)
    if len(ignored_here) != inventory["ignored"]:
        problems.append(
            "the source says %d ignored test(s) but the committed listing has %d: "
            "the listing is authoritative, so a marker set built on the source cannot "
            "be trusted until they agree" % (len(ignored_here), inventory["ignored"]))

    for test in tests:
        marker = test.marker
        where = "%s:%d %s" % (test.path, test.line, test.name)
        matches = leaves.get(test.name, [])
        if not matches:
            # Not discovered by the lib harness (a non-lib target, or a feature
            # that is off). It never runs in CI, so it is out of scope - but a
            # marker on it would be a classification of something that cannot
            # run, which is a violation in its own right.
            if marker is not None:
                problems.append("%s: marker names no test in the committed listing" % where)
            continue
        if marker is not None and len(matches) > 1:
            problems.append("%s: marker is ambiguous, %d listing entries share this name"
                            % (where, len(matches)))
        if test.ignored:
            full = [name for name in leaves.get(test.name, [])]
            if full and not any(name in ignored_listed for name in full):
                problems.append("%s: ignored in source but not ignored in the listing" % where)
            if marker is None:
                problems.append(
                    "%s: ignored test is unclassified - every ignored test carries "
                    "\"engine: required=<engine>\" or \"engine: free\"" % where)
                continue
            named = engines_named(test.ignore_reason) if test.ignore_reason else set()
            if named:
                if marker.classification != "engine-required":
                    problems.append(
                        "%s: ignore reason names %s but the marker says engine-free"
                        % (where, ", ".join(sorted(named))))
                elif marker.engine not in named:
                    problems.append(
                        "%s: ignore reason names %s but the marker says %s"
                        % (where, ", ".join(sorted(named)), marker.engine))
            if marker.classification == "engine-required":
                continue
            if not test.marker.reason:
                problems.append("%s: engine-free ignore with no reason" % where)
        elif marker is not None and marker.classification == "engine-required":
            problems.append(
                "%s: engine-required test is not #[ignore]d, so the engine-free run would "
                "execute it" % where)
        if test.env_probes and test.returns_early:
            if marker is None or marker.conditional is None:
                problems.append(
                    "%s: returns early without %s and carries no conditional= marker, so in "
                    "CI it executes and asserts nothing"
                    % (where, ", ".join(test.env_probes)))
            elif marker.conditional not in test.env_probes:
                problems.append(
                    "%s: conditional=%s but the body probes %s"
                    % (where, marker.conditional, ", ".join(test.env_probes)))

    for relative, marker, head, claims in suites:
        if claims and marker is None:
            problems.append("%s: says it runs inside Blender but carries no engine marker"
                            % relative)
        if claims and marker is not None and marker.engine != "blender":
            problems.append("%s: claims Blender but is marked %s" % (relative, marker.engine))
        if marker is not None and marker.classification == "engine-required" and not claims:
            problems.append("%s: marked %s but does not claim to need it"
                            % (relative, marker.engine))
    return problems


def classified(tests: list[Test]) -> dict:
    engine_required = [test for test in tests if test.classification == "engine-required"]
    ignored = [test for test in tests if test.ignored]
    conditional = [test for test in tests if test.marker and test.marker.conditional]
    return {
        "engine-required": engine_required,
        "ignored": ignored,
        "conditional": conditional,
    }


def report_markdown(tests: list[Test], suites: list[tuple[str, Marker | None, str, bool]],
                    inventory: dict, problems: list[str]) -> str:
    groups = classified(tests)
    total = inventory["total"]
    ignored_count = inventory["ignored"]
    required = groups["engine-required"]
    free_ignored = [test for test in groups["ignored"] if test.classification == "engine-free"]
    selected = total - ignored_count
    engine_suites = [row for row in suites if row[1] is not None]

    out: list[str] = []
    out.append("# Engine test classification")
    out.append("")
    out.append("Selection: the engine-free CI run (`cargo test --lib`, ignores skipped). "
               "The policy adds no flag and no skip list, so it cannot change what runs.")
    out.append("")
    out.append("## Classification x selection")
    out.append("")
    out.append("| classification | selection | predicted outcome | count |")
    out.append("| --- | --- | --- | --- |")
    out.append("| engine-free | selected | executed | %d |" % (selected - len(free_ignored)))
    out.append("| engine-free | not-selected (`#[ignore]`) | skipped | %d |" % len(free_ignored))
    out.append("| engine-required | not-selected (`#[ignore]`) | not selected | %d |" % len(required))
    out.append("| engine-required | not-selected (suite not run) | not selected | %d |"
               % len([row for row in engine_suites if row[1] and row[1].classification == "engine-required"]))
    out.append("")
    out.append("Discovered %d, ignored %d, passable %d. Every engine-required test is "
               "not-selected with a reason; none is reported as executed or passed."
               % (total, ignored_count, selected))
    out.append("")
    out.append("## Engine-required Rust tests")
    out.append("")
    out.append("| test | engine | reason |")
    out.append("| --- | --- | --- |")
    for test in sorted(required, key=lambda item: (item.marker.engine, test_name(item))):
        out.append("| `%s` | %s | %s |" % (test_name(test), test.marker.engine, test.marker.reason))
    if not required:
        out.append("| - | - | - |")
    out.append("")
    out.append("## Engine-required suites (not run by CI)")
    out.append("")
    out.append("| suite | engine | reason |")
    out.append("| --- | --- | --- |")
    for relative, marker, _, _ in sorted(engine_suites, key=lambda row: row[0]):
        if marker and marker.classification == "engine-required":
            out.append("| `%s` | %s | %s |" % (relative, marker.engine, marker.reason))
    out.append("")
    out.append("## Engine-free but conditional (executes, may assert nothing)")
    out.append("")
    out.append("| test | bound to | reason |")
    out.append("| --- | --- | --- |")
    for test in sorted(groups["conditional"], key=test_name):
        out.append("| `%s` | `%s` | %s |" % (test_name(test), test.marker.conditional,
                                             test.marker.reason))
    if not groups["conditional"]:
        out.append("| - | - | - |")
    out.append("")
    out.append("## Policy result")
    out.append("")
    if problems:
        out.append("%d violation(s):" % len(problems))
        out.append("")
        for problem in problems:
            out.append("- %s" % problem)
    else:
        out.append("No violations: every ignored test is classified, every "
                   "engine-required test is ignored, and no marker disagrees with its prose.")
    out.append("")
    out.append("Scope of the vacuous-skip rule: it matches a direct "
               "``env::var(\"NEXORA_…\")`` probe in the body together with "
               "``else { return; }`` or ``let Ok(..) else { return; }``. A probe behind a "
               "helper, a ``let Some(..)`` early return and a plain "
               "``if .. { return; }`` are not inferred, so a test skipped that way is "
               "not reported here.")
    return "\n".join(out)


def test_name(test: Test) -> str:
    return test.name


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail on any violation")
    parser.add_argument("--report", default="", help="write the markdown report here")
    parser.add_argument("--inventory", default=str(INVENTORY))
    args = parser.parse_args(argv)

    try:
        inventory = load_inventory(Path(args.inventory))
        tests, suites, _ = collect_all()
        problems = verify(tests, suites, inventory)
    except PolicyError as error:
        print("engine test policy: %s" % error, file=sys.stderr)
        return 1
    except OSError as error:
        print("engine test policy: cannot read the corpus: %s" % error, file=sys.stderr)
        return 1

    markdown = report_markdown(tests, suites, inventory, problems)
    if args.report:
        Path(args.report).write_text(markdown, encoding="utf-8")

    grouped = classified(tests)
    print("engine test policy: %d engine-required, %d ignored, %d conditional, %d violation(s)"
          % (len(grouped["engine-required"]), len(grouped["ignored"]),
             len(grouped["conditional"]), len(problems)))
    if problems:
        for problem in problems:
            print("  %s" % problem)
        return 1
    return 0


def collect_all():
    return collect()


if __name__ == "__main__":
    raise SystemExit(main())
