"""Packaged Blender resources: every local import must be in the manifest.

The processor runs inside Blender from ``<exe dir>/blender/`` and puts only that
directory on ``sys.path`` (``nexora_mesh_processor.py:41``). A local helper that
is imported but not listed in ``src-tauri/tauri.conf.json`` therefore raises
``ModuleNotFoundError`` in the packaged app and only there. The CI sidecar check
skips ``blender/*.py`` keys on purpose (it validates binary provenance), so this
file is the explicit Blender-resource manifest check.

No ``bpy`` is needed: the import graph is read with ``ast``, and the installed
layout is simulated by copying exactly the packaged files into a temporary
``blender/`` directory and importing the ``bpy``-free modules there.
"""
import ast
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC_TAURI = ROOT / "src-tauri"
BLENDER = SRC_TAURI / "blender"
MANIFEST = SRC_TAURI / "tauri.conf.json"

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
    """Local module names this file imports (absolute imports only)."""
    tree = ast.parse(path.read_text(encoding="utf-8"))
    found = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.split(".")[0]
                if root in local:
                    found.add(root)
        elif isinstance(node, ast.ImportFrom):
            if node.level == 0 and node.module:
                root = node.module.split(".")[0]
                if root in local:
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


def spawn_scripts(local):
    """Local scripts the processor launches as a child process."""
    tree = ast.parse((BLENDER / "nexora_mesh_processor.py").read_text(encoding="utf-8"))
    found = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            if node.value.endswith(".py") and Path(node.value).stem in local:
                found.add(Path(node.value).stem)
    return found


def required_modules():
    local = local_module_names()
    required = import_closure("nexora_mesh_processor", local)
    required |= spawn_scripts(local)
    return required, local


def missing_from(manifest, required):
    return sorted(name for name in required
                  if "blender/%s.py" % name not in manifest)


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
    required, local = required_modules()

    # --- 1. the manifest itself ------------------------------------------
    check("manifest: the readiness module is bundled",
          "blender/nexora_readiness.py" in manifest, sorted(manifest))
    check("manifest: readiness installs next to the processor",
          manifest.get("blender/nexora_readiness.py") == "blender/nexora_readiness.py",
          manifest.get("blender/nexora_readiness.py"))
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

    # --- 2. the import closure -------------------------------------------
    check("layout: the processor's local imports are all packaged",
          not missing_from(manifest, required), missing_from(manifest, required))
    check("layout: readiness is in the processor's import closure",
          "nexora_readiness" in required, sorted(required))
    check("layout: the spawned AO child script is packaged",
          "nexora_ao_bake" in required and "blender/nexora_ao_bake.py" in manifest,
          sorted(required))
    check("layout: the readiness module's own imports are packaged",
          not missing_from(manifest, import_closure("nexora_readiness", local)),
          sorted(import_closure("nexora_readiness", local)))

    # --- 3. the check detects a removed resource -------------------------
    without_readiness = {source: dest for source, dest in manifest.items()
                         if source != "blender/nexora_readiness.py"}
    check("negative: removing readiness is reported as missing",
          missing_from(without_readiness, required) == ["nexora_readiness"],
          missing_from(without_readiness, required))
    without_packing = {source: dest for source, dest in manifest.items()
                       if source != "blender/nexora_uv_packing.py"}
    check("negative: removing another helper is reported too",
          "nexora_uv_packing" in missing_from(without_packing, required),
          missing_from(without_packing, required))
    extra = set(import_closure("nexora_mesh_processor", local)) | {"nexora_new_helper"}
    check("negative: a new unlisted helper is reported",
          "nexora_new_helper" in missing_from(manifest, extra),
          missing_from(manifest, extra))

    # --- 4. the installed layout, simulated ------------------------------
    installed = Path(tempfile.mkdtemp(prefix="nexora-install-")) / "blender"
    try:
        installed.mkdir(parents=True)
        for source in manifest:
            shutil.copy2(SRC_TAURI / source, installed / Path(source).name)
        check("installed: every packaged file landed next to the processor",
              (installed / "nexora_mesh_processor.py").is_file()
              and (installed / "nexora_readiness.py").is_file(),
              sorted(path.name for path in installed.iterdir()))
        importable = sorted(name for name in local
                            if "blender/%s.py" % name in manifest and bpy_free(name))
        check("installed: some bpy-free modules can be imported",
              "nexora_readiness" in importable, importable)
        program = ("import sys; sys.path.insert(0, %r); import nexora_readiness; "
                   "import nexora_lod_materials; "
                   "assert nexora_readiness.production_rating(90) == 'AAA_GAME_READY'; "
                   "assert nexora_lod_materials.REQUIRED_LOD_LEVELS == ('lod1', 'lod2')"
                   % str(installed))
        result = subprocess.run([sys.executable, "-c", program],
                                capture_output=True, text=True)
        check("installed: the processor's sibling import resolves",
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
