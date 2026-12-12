"""Packaged Blender resources: every local import must be in the manifest.

The packaged processor executes in the Blender subprocess from
``<exe dir>/blender/`` and puts only that directory on ``sys.path``
(``nexora_mesh_processor.py:41``). This check itself needs no engine: it reads
the import graph with ``ast`` and starts nothing, so it is engine-free by
default and carries no ``engine:`` marker. A local helper that
is imported but not listed in ``src-tauri/tauri.conf.json`` therefore raises
``ModuleNotFoundError`` in the packaged app and only there. The CI sidecar check
skips ``blender/*.py`` keys on purpose (it validates binary provenance), so this
file is the explicit Blender-resource manifest check.

The required set is derived from the code that actually runs, not from a second
hand-written list of filenames:

* every ``nexora_*.py`` script the Rust source names as a path (the delivery,
  video, creation and adapter modules launch those directly), and
* every local module the processor imports, plus the child script the processor
  launches as a separate Blender process and that child script's own imports.

A name that is referenced but has no file in the tree is reported as a missing
source, which is how a launcher that points at a script nobody committed is
caught. No ``bpy`` is needed: the import graph is read with ``ast``, and the
installed layout is simulated by copying exactly the packaged files into a
temporary ``blender/`` directory and importing the ``bpy``-free modules there.
"""
import ast
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC_TAURI = ROOT / "src-tauri"
RUST_SRC = SRC_TAURI / "src"
BLENDER = SRC_TAURI / "blender"
MANIFEST = SRC_TAURI / "tauri.conf.json"

# A Blender script name as the Rust source writes it: a path segment or a bare
# file name, always `nexora_<name>.py`.
RUST_SCRIPT = re.compile(r"nexora_[a-z0-9_]+\.py")
# A local module name, as an import statement spells it.
MODULE_NAME = re.compile(r"nexora_[a-z0-9_]+")

CHECKS = [0]
FAILURES = []


def check(name, condition, detail=""):
    CHECKS[0] += 1
    if condition:
        print("PASS  %s%s" % (name, (" — %s" % detail) if detail else ""))
    else:
        FAILURES.append((name, detail))
        print("FAIL  %s — %s" % (name, detail))


def load_resources():
    config = json.loads(MANIFEST.read_text(encoding="utf-8"))
    return dict(config["bundle"]["resources"])


def blender_manifest(resources):
    return {source: dest for source, dest in resources.items()
            if source.startswith("blender/")}


def local_module_names():
    return {path.stem for path in BLENDER.glob("*.py")}


def imports_of(path, local):
    """Local module names this file imports (absolute imports only).

    A `nexora_*` name is reported even when no file matches it. Filtering by the
    on-disk module list would hide exactly the defect this check exists for: an
    import of a helper that nobody committed, which fails with
    `ModuleNotFoundError` only inside the packaged app. The name is checked for
    existence in `absent_from_tree` instead of being dropped here. Prose is not
    an import: only `import` statements are read, never string literals.
    """
    tree = ast.parse(path.read_text(encoding="utf-8"))
    found = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.split(".")[0]
                if root in local or MODULE_NAME.fullmatch(root):
                    found.add(root)
        elif isinstance(node, ast.ImportFrom):
            if node.level == 0 and node.module:
                root = node.module.split(".")[0]
                if root in local or MODULE_NAME.fullmatch(root):
                    found.add(root)
    return found


def import_closure(entry, local, _seen=None):
    seen = set() if _seen is None else _seen
    if entry in seen:
        return seen
    seen.add(entry)
    path = BLENDER / (entry + ".py")
    if not path.is_file():
        return seen
    for name in imports_of(path, local):
        import_closure(name, local, seen)
    return seen


def rust_script_names():
    """The Blender scripts the Rust app launches by name."""
    named = set()
    for path in sorted(RUST_SRC.rglob("*.rs")):
        for match in RUST_SCRIPT.finditer(path.read_text(encoding="utf-8", errors="replace")):
            named.add(match.group(0)[:-len(".py")])
    return named


def spawn_scripts(local):
    """Local scripts the processor launches as a child process."""
    tree = ast.parse((BLENDER / "nexora_mesh_processor.py").read_text(encoding="utf-8"))
    found = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            # A script name is the whole value (a bare file name or a relative
            # path), never a sentence that happens to mention a script: prose in
            # a docstring must not invent a dependency.
            if node.value.endswith(".py"):
                stem = Path(node.value).stem
                if RUST_SCRIPT.fullmatch(stem + ".py"):
                    found.add(stem)
    return found


def required_modules(local):
    """Every module the packaged Blender directory must contain, and why."""
    entries = rust_script_names()
    children = spawn_scripts(local)
    required = set()
    for entry in sorted(entries | children | {"nexora_mesh_processor"}):
        import_closure(entry, local, required)
    return required, entries, children


def missing_from(manifest, required):
    return sorted(name for name in required
                  if "blender/%s.py" % name not in manifest)


def absent_from_tree(named):
    return sorted(name for name in named if not (BLENDER / (name + ".py")).is_file())


def bpy_free(module):
    text = (BLENDER / (module + ".py")).read_text(encoding="utf-8")
    tree = ast.parse(text)
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            if any(alias.name in ("bpy", "bmesh", "mathutils") for alias in node.names):
                return False
        elif isinstance(node, ast.ImportFrom):
            if node.level == 0 and node.module in ("bpy", "bmesh", "mathutils"):
                return False
    return True


def main():
    resources = load_resources()
    manifest = blender_manifest(resources)
    local = local_module_names()
    required, entries, children = required_modules(local)

    # --- 1. the manifest itself ------------------------------------------
    check("manifest: the processor is bundled",
          manifest.get("blender/nexora_mesh_processor.py") == "blender/nexora_mesh_processor.py")
    wrong_dest = {source: dest for source, dest in manifest.items()
                  if dest != "blender/" + Path(source).name}
    check("manifest: every Blender resource keeps its sibling layout",
          not wrong_dest, wrong_dest)
    absent_source = sorted(source for source in manifest
                           if not (SRC_TAURI / source).is_file())
    check("manifest: every listed source file exists",
          not absent_source, absent_source)

    # --- 2. the required set, derived from the running code ---------------
    check("runtime: the Rust app names Blender scripts that exist in the tree",
          len(entries) >= 5 and not absent_from_tree(entries),
          sorted(absent_from_tree(entries)))
    check("runtime: the processor launches a child script that exists",
          bool(children) and not absent_from_tree(children),
          sorted(absent_from_tree(children)))
    check("runtime: every referenced module has a file in the tree",
          not absent_from_tree(required), sorted(absent_from_tree(required)))
    check("layout: every Blender script the Rust app launches is packaged",
          not missing_from(manifest, entries), missing_from(manifest, entries))
    check("layout: the processor's child script is packaged",
          not missing_from(manifest, children), missing_from(manifest, children))
    check("layout: every required module is packaged",
          not missing_from(manifest, required), missing_from(manifest, required))
    check("layout: the child script's own imports are packaged",
          all(not missing_from(manifest, import_closure(name, local))
              for name in sorted(children)),
          {name: missing_from(manifest, import_closure(name, local))
           for name in sorted(children)})

    # --- 3. the check detects a removed, unlisted or absent resource -----
    victim = sorted(required - {"nexora_mesh_processor"})[0]
    without_victim = {source: dest for source, dest in manifest.items()
                      if source != "blender/%s.py" % victim}
    check("negative: removing a required module is reported as missing",
          victim in missing_from(without_victim, required), victim)
    if len(entries) > 1:
        other = sorted(entries - {victim})[0]
        without_other = {source: dest for source, dest in manifest.items()
                         if source != "blender/%s.py" % other}
        check("negative: removing a launched script is reported too",
              other in missing_from(without_other, required), other)
    extra = required | {"nexora_new_helper"}
    check("negative: a new unlisted helper is reported",
          "nexora_new_helper" in missing_from(manifest, extra),
          missing_from(manifest, extra))
    check("negative: a referenced script with no file is reported as absent",
          absent_from_tree({"nexora_mesh_processor", "nexora_not_committed"})
          == ["nexora_not_committed"],
          sorted(absent_from_tree({"nexora_mesh_processor", "nexora_not_committed"})))

    # The discovery itself, on a source file rather than on the helpers: an
    # import of a module with no file must be seen (so it can be reported), and
    # a mention in prose must not be mistaken for one.
    probes = Path(tempfile.mkdtemp(prefix="nexora-probe-"))
    try:
        missing = probes / "imports_missing.py"
        missing.write_text("import nexora_helper_that_is_not_committed\n", encoding="utf-8")
        check("discovery: an import of a module with no file is still found",
              imports_of(missing, local) == {"nexora_helper_that_is_not_committed"},
              sorted(imports_of(missing, local)))
        prose = probes / "mentions_in_prose.py"
        prose.write_text('"""See nexora_quality_evaluator.py for details."""\n'
                         "import nexora_uv_packing\n", encoding="utf-8")
        check("discovery: a script named in prose is not a dependency",
              imports_of(prose, local) == {"nexora_uv_packing"},
              sorted(imports_of(prose, local)))
    finally:
        shutil.rmtree(probes, ignore_errors=True)

    # --- 4. the installed layout, simulated ------------------------------
    installed = Path(tempfile.mkdtemp(prefix="nexora-install-")) / "blender"
    try:
        installed.mkdir(parents=True)
        for source in manifest:
            shutil.copy2(SRC_TAURI / source, installed / Path(source).name)
        check("installed: the processor and every packaged module landed together",
              (installed / "nexora_mesh_processor.py").is_file()
              and all((installed / Path(source).name).is_file() for source in manifest),
              sorted(path.name for path in installed.iterdir()))
        importable = sorted(name for name in required
                            if "blender/%s.py" % name in manifest and bpy_free(name))
        check("installed: some bpy-free modules can be imported",
              len(importable) >= 2, importable)
        program = ("import sys; sys.path.insert(0, %r); %s"
                   % (str(installed), "; ".join("import %s" % name for name in importable)))
        result = subprocess.run([sys.executable, "-c", program],
                                capture_output=True, text=True)
        check("installed: the packaged modules import together from the sibling layout",
              result.returncode == 0,
              (result.stderr or "").strip().splitlines()[-1:] or result.returncode)
        for name in importable:
            single = subprocess.run(
                [sys.executable, "-c",
                 "import sys; sys.path.insert(0, %r); import %s" % (str(installed), name)],
                capture_output=True, text=True)
            check("installed: %s imports in the packaged layout" % name,
                  single.returncode == 0,
                  (single.stderr or "").strip().splitlines()[-1:] or single.returncode)
    finally:
        shutil.rmtree(installed.parent, ignore_errors=True)

    print()
    print("Blender resource layout: %d checks, %d failed" % (CHECKS[0], len(FAILURES)))
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
