"""Source-region fingerprints for the quality-scoring contract.

Pure standard library, no `bpy`, no import of the processor: this module only
reads text and parses it with `ast`. It is the shared half of the drift guard
(``scripts/test_scorer_parity_guard.py``) and of the parity receipt emitter
(``scripts/scorer_parity_check.py``).

Why not one file hash
---------------------
A single digest over `nexora_mesh_processor.py` fails on every unrelated edit
in a 6,400-line file and says nothing about *what* changed. This module
fingerprints the scoring components individually, from their own tokens, plus
the names each one depends on, so a change names the component it broke.

What counts as a change
-----------------------
* Comments, blank lines and formatting are normalised away: they cannot change
  a score, so they must not trip the guard.
* Neither does *position*: each component's `lineno` is recorded for diagnostic
  output and messages, but it is excluded from the contract digest. Moving a
  scoring component because an unrelated edit above it grew or shrank the file
  is not a change to the scoring contract, and `compare()` already ignored the
  line number for the same reason. Only the semantic fields - the body
  fingerprint, the dependency set and the signature - decide the digest.
* Any other token change inside a component (a number, a comparison, a string,
  a call, an added or removed statement) changes its fingerprint.
* A new dependency, a removed/renamed component, or a changed constant is
  reported separately, because each implies a different kind of contract drift.

The fingerprint is token-based, not bytecode-based, so it is deterministic across
interpreters and machines. It is a *contract* fingerprint, not a proof of
behaviour: parity is proven by the differential harness, and the guard refuses a
changed contract unless a receipt from that harness exists for it.
"""

import ast
import hashlib
import io
import json
import pathlib
import tokenize

PROCESSOR_REL = pathlib.Path("src-tauri") / "blender" / "nexora_mesh_processor.py"
PACKING_REL = pathlib.Path("src-tauri") / "blender" / "nexora_uv_packing.py"

# Components the standalone re-scorer ports. Missing or renamed => drift.
SCORING_FUNCTIONS = (
    "calculate_quality_score",
    # LOD0 identity (R-4l-B): the collision reference, and the tiers that prove it.
    "_resolve_lod0_reference",
    "_verify_artifact_bound",
    "_verify_derivation_record",
    "_delivered_master",
    "_lod0_identity",
    "_is_sha256",
    "_ao_credit",
    "_detail_map_credit",
    "_lightmap_atlas_veto",
    "_ao_pixel_rejection_reasons",
    "_as_int",
    "_as_float",
    "_as_dict",
    "_as_text",
    "_as_sha256",
)

# Constants read while scoring. A changed value is a scoring change.
SCORING_CONSTANTS = (
    "SCORING_POLICY_VERSION",
    "LIGHTMAP_MIN_UV_COVERAGE",
    "LIGHTMAP_MIN_PADDING_TEXELS",
    "LIGHTMAP_MIN_ATLAS_COVERAGE",
    "LOD0_IDENTITY_POLICY",
    "MASTER_ARTIFACT_NAME",
    "_HEX_DIGITS",
)

# Constants that live in another module but decide points.
EXTERNAL_CONSTANTS = (
    ("nexora_uv_packing", "LIGHTMAP_MIN_ATLAS_COVERAGE"),
)

_IGNORED_TOKENS = frozenset({
    tokenize.COMMENT, tokenize.NL, tokenize.NEWLINE, tokenize.INDENT,
    tokenize.DEDENT, tokenize.ENCODING, tokenize.ENDMARKER,
})


def _normalised_tokens(text):
    """Tokens with comments and layout removed, everything else preserved."""
    out = []
    try:
        stream = tokenize.generate_tokens(io.StringIO(text).readline)
        for tok in stream:
            if tok.type in _IGNORED_TOKENS:
                continue
            out.append([tokenize.tok_name.get(tok.type, str(tok.type)), tok.string])
    except (tokenize.TokenError, IndentationError):
        # Unparseable text cannot be proven equal to anything.
        return [["<unparseable>", text]]
    return out


def _digest(payload):
    blob = json.dumps(payload, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(blob.encode("utf-8")).hexdigest()


def _module_names(tree):
    names = set()
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            names.add(node.name)
        elif isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    names.add(target.id)
    return names


def _dependencies(node, module_names):
    """Module-level names a component reads, so a rename shows up on the caller."""
    deps = set()
    local = set()
    for child in ast.walk(node):
        if isinstance(child, ast.Name):
            if isinstance(child.ctx, ast.Store):
                local.add(child.id)
            else:
                deps.add(child.id)
        elif isinstance(child, ast.arg):
            local.add(child.arg)
        elif isinstance(child, ast.FunctionDef):
            local.add(child.name)
        elif isinstance(child, ast.comprehension):
            for sub in ast.walk(child.target):
                if isinstance(sub, ast.Name):
                    local.add(sub.id)
    return sorted((deps - local) & module_names)


def _literal_or_dump(node):
    try:
        return {"literal": ast.literal_eval(node)}
    except (ValueError, SyntaxError):
        return {"expression": ast.dump(node, annotate_fields=False, include_attributes=False)}


def fingerprint_source(text):
    """Fingerprint one processor source text into a comparable mapping."""
    tree = ast.parse(text)
    lines = text.splitlines(True)
    module_names = _module_names(tree)
    functions = {}
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            segment = "".join(lines[node.lineno - 1:node.end_lineno])
            functions[node.name] = {
                "lineno": node.lineno,
                "fingerprint": _digest(_normalised_tokens(segment)),
                "dependencies": _dependencies(node, module_names),
                "arguments": [arg.arg for arg in node.args.args],
            }
    constants = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id in SCORING_CONSTANTS:
                    constants[target.id] = _literal_or_dump(node.value)
    return {"functions": functions, "constants": constants}


def external_constants(repo_root):
    """Values the scorer reads from other modules, resolved by parsing them."""
    out = {}
    for module, name in EXTERNAL_CONSTANTS:
        path = pathlib.Path(repo_root) / PROCESSOR_REL.parent / (module + ".py")
        if not path.is_file():
            out["%s.%s" % (module, name)] = {"error": "module missing"}
            continue
        tree = ast.parse(path.read_text(encoding="utf-8", errors="replace"))
        found = None
        for node in tree.body:
            if isinstance(node, ast.Assign):
                for target in node.targets:
                    if isinstance(target, ast.Name) and target.id == name:
                        found = _literal_or_dump(node.value)
        out["%s.%s" % (module, name)] = found or {"error": "constant missing"}
    return out


# The fields that decide points. `lineno` is deliberately absent: it is kept in
# every record for diagnostics, but a component that only moved is the same
# contract, so it must not move the digest.
SEMANTIC_FIELDS = ("fingerprint", "dependencies", "arguments")


def semantic_view(functions):
    """Each scoring component reduced to the fields that can change a score.

    A missing component stays `None`, so a removed or renamed scoring function
    still changes the digest exactly as it did when the whole record was hashed.
    """
    view = {}
    for name in SCORING_FUNCTIONS:
        body = (functions or {}).get(name)
        if body is None:
            view[name] = None
        else:
            view[name] = {field: body.get(field) for field in SEMANTIC_FIELDS}
    return view


def digest_of(functions, constants, external):
    """The contract digest for a component set, recomputed from the components.

    Never trust a stored digest: an approval record that carries a digest must be
    able to re-derive it from the fingerprints it ships, which is what makes a
    hand-edited baseline detectable.

    The digest covers every scoring body, its dependency set, its signature, the
    scoring constants and the external constants that decide points. Line
    numbers are diagnostic metadata and are excluded (see `semantic_view`).
    """
    return _digest({
        "functions": semantic_view(functions),
        "constants": {name: (constants or {}).get(name) for name in SCORING_CONSTANTS},
        "external": external or {},
    })


def source_sha256(path):
    """Canonical SHA-256 of a source file, independent of checkout line endings.

    The repository stores and checks out LF (`.gitattributes: * text=auto eol=lf`),
    but a working copy may legitimately hold CRLF — a Windows checkout before the
    pin was added, or an editor that rewrote endings. Hashing the raw bytes then
    makes the same commit hash differently on different machines, which pinned an
    approval to whichever worktree produced it.

    Folding CRLF to LF first makes the digest describe the content rather than the
    checkout. This is the same rule `build_contract` already applies to the
    processor by reading it as text, so the whole approval record uses one
    normalisation policy.
    """
    data = pathlib.Path(path).read_bytes()
    return hashlib.sha256(data.replace(b"\r\n", b"\n")).hexdigest()


def build_contract(repo_root):
    """The complete fingerprint set the guard compares."""
    repo_root = pathlib.Path(repo_root)
    path = repo_root / PROCESSOR_REL
    text = path.read_text(encoding="utf-8", errors="replace")
    source = fingerprint_source(text)
    contract_digest = digest_of(source["functions"], source["constants"],
                               external_constants(repo_root))
    return {
        "path": PROCESSOR_REL.as_posix(),
        "file_sha256": hashlib.sha256(text.encode("utf-8", "replace")).hexdigest(),
        "functions": source["functions"],
        "constants": source["constants"],
        "external": external_constants(repo_root),
        "contract_digest": contract_digest,
    }


def compare(baseline, current):
    """Differences between an approved baseline and the current source.

    Returns a list of human-readable findings, each naming the component and the
    kind of drift. Empty means the scoring contract is unchanged.
    """
    findings = []
    base_functions = baseline.get("functions") or {}
    cur_functions = current.get("functions") or {}
    for name in SCORING_FUNCTIONS:
        base = base_functions.get(name)
        cur = cur_functions.get(name)
        if base is None and cur is None:
            findings.append("%s: missing from both baseline and source" % name)
        elif cur is None:
            findings.append("%s: REMOVED or RENAMED (baseline has it, source does not)" % name)
        elif base is None:
            findings.append("%s: NEW scoring component with no parity review" % name)
        elif base.get("fingerprint") != cur.get("fingerprint"):
            findings.append("%s: scoring body CHANGED (line %s)" % (name, cur.get("lineno")))
        elif base.get("dependencies") != cur.get("dependencies"):
            findings.append("%s: dependency set CHANGED (%r -> %r)" % (
                name, base.get("dependencies"), cur.get("dependencies")))
        elif base.get("arguments") != cur.get("arguments"):
            findings.append("%s: signature CHANGED (%r -> %r)" % (
                name, base.get("arguments"), cur.get("arguments")))
    base_const = baseline.get("constants") or {}
    cur_const = current.get("constants") or {}
    for name in SCORING_CONSTANTS:
        if base_const.get(name) != cur_const.get(name):
            findings.append("constant %s CHANGED (%r -> %r)" % (
                name, base_const.get(name), cur_const.get(name)))
    base_ext = baseline.get("external") or {}
    cur_ext = current.get("external") or {}
    for name in sorted(set(base_ext) | set(cur_ext)):
        if base_ext.get(name) != cur_ext.get(name):
            findings.append("external constant %s CHANGED (%r -> %r)" % (
                name, base_ext.get(name), cur_ext.get(name)))
    # A new helper the scorer calls is drift even when the scorer's own tokens
    # are unchanged: the callee now decides points.
    base_covered = set(base_functions)
    cur_body = cur_functions.get("calculate_quality_score") or {}
    for dep in cur_body.get("dependencies") or []:
        if dep in cur_functions and dep not in base_covered:
            findings.append("%s: NEW callee now decides points but is not covered" % dep)
    return findings


def approved_rescore_path(rescore_path, repo_root):
    """The repository-relative, POSIX-style path an approval records.

    An approval is a document about a commit, not about the machine that ran it,
    so `rescore.path_at_approval` must read the same everywhere. `str(path)` on
    Windows yields backslashes, which resolve as a single odd filename on POSIX
    and made the guard's own self-test fail there.

    Raises ValueError when the scorer is outside the repository: an absolute
    machine-specific path is exactly what this representation exists to avoid.
    """
    root = pathlib.Path(repo_root).resolve()
    try:
        relative = pathlib.Path(rescore_path).resolve().relative_to(root)
    except ValueError:
        raise ValueError("%s is not inside %s" % (pathlib.Path(rescore_path), root))
    except OSError as error:
        raise ValueError("cannot resolve %s: %s" % (rescore_path, error))
    return relative.as_posix()


def resolve_approved_rescore(stored_path, repo_root):
    """Canonical absolute path for a stored approval path, or None.

    Both separator styles are accepted, so a baseline written on Windows before
    this became portable still resolves, and so does the portable form on either
    platform. Every failure is fail-closed and returns None: empty values,
    absolute paths, `..` traversal that leaves the repository, symlinks that
    point outside it, missing files, broken links and directories.

    Containment is enforced on the *resolved* path, because that is the only
    form in which `..` segments and symlinks are already collapsed: a candidate
    is accepted only when its canonical location still lies under the canonical
    repository root. Checking `is_file()` on the joined path, as this used to do,
    let `../../outside` resolve to a real file elsewhere on the machine.
    """
    if not stored_path:
        return None
    root = pathlib.Path(repo_root).resolve()
    text = str(stored_path).replace("\\", "/")
    candidate = pathlib.Path(text)
    if candidate.is_absolute():
        return None
    try:
        resolved = (root / candidate).resolve(strict=True)
    except (OSError, RuntimeError):
        return None
    try:
        resolved.relative_to(root)
    except ValueError:
        return None
    return resolved if resolved.is_file() else None


def approved_shape(contract, rescore_sha256, rescore_path, receipt_name, approved_at):
    """The baseline document written by an explicit, reviewable approval.

    `rescore_path` is expected in the portable form `approved_rescore_path`
    produces (repository-relative, forward slashes); the guard resolves it with
    `resolve_approved_rescore`, which also accepts older Windows-style records.
    """
    return {
        "contract": "nexora-score-evidence/2.0",
        "source": contract["path"],
        "source_sha256_at_approval": contract["file_sha256"],
        "contract_digest": digest_of(contract["functions"], contract["constants"],
                                     contract["external"]),
        "functions": {name: contract["functions"].get(name) for name in SCORING_FUNCTIONS},
        "constants": {name: contract["constants"].get(name) for name in SCORING_CONSTANTS},
        "external": contract["external"],
        "rescore": {"sha256": rescore_sha256, "path_at_approval": rescore_path},
        "parity_receipt": receipt_name,
        "approved_at": approved_at,
        "note": ("Update only through `python scripts/test_scorer_parity_guard.py "
                 "--approve --receipt <receipt>` after `scorer_parity_check.py` has "
                 "proven parity against the changed contract. Editing the "
                 "fingerprints by hand is refused by the guard."),
    }
