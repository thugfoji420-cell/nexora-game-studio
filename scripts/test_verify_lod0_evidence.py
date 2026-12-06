"""Artifact-byte verification of LOD0 evidence (R-4m).

Every fixture here is authored by this file: it builds the GLB bytes, writes the
report and states the expected outcome from the contract, not from the verifier.
The verifier then has to agree.

Three things are proven:

* the triangle count matches the producer's own reader on the preserved masters
  (``nexora_evidence.measure_glb_degeneracy``), so "independent" does not mean
  "different semantics";
* real bytes decide identity — an altered file, a stale digest, a wrong size or
  a substituted artifact fails even when every JSON field is self-consistent;
* unsupported geometry is ``UNVERIFIABLE``, never ``VERIFIED``.

Pure Python, no bpy, no Blender, read-only outside its own temp directory.

    python scripts/test_verify_lod0_evidence.py
"""

import hashlib
import json
import math
import os
import pathlib
import struct
import sys
import tempfile
import types

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import verify_lod0_evidence as verifier  # noqa: E402

CHECKS = [0]
FAILURES = []
SKIPPED = []


def check(name, ok, detail=""):
    CHECKS[0] += 1
    if not ok:
        FAILURES.append(name)
        print("FAIL  " + name + "  " + str(detail))


def skip(name, why):
    SKIPPED.append((name, why))
    print("SKIP  %s (%s)" % (name, why))


# --------------------------------------------------------------------------- glb
def make_glb(triangles, indices=True, mode=4, extra_nodes=0, extensions=None,
             bad_length=False, json_override=None, index_component=5123,
             bad_index=False):
    """A minimal, valid GLB holding `triangles` triangles.

    Positions are three vertices per triangle, so a non-indexed primitve and an
    indexed one describe the same geometry; `extra_nodes` instantiates the same
    mesh twice.
    """
    verts = []
    for tri in range(triangles):
        base = float(tri)
        verts.extend([(0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0 + base * 0.0)])
    position_bytes = b"".join(struct.pack("<fff", *point) for point in verts)
    index_values = ([999] * len(verts) if bad_index else list(range(len(verts)))) if indices else []
    index_fmt, index_size = {5121: ("B", 1), 5123: ("H", 2), 5125: ("I", 4)}[index_component]
    index_bytes = b"".join(struct.pack("<" + index_fmt, value) for value in index_values)

    views = [{"buffer": 0, "byteOffset": 0, "byteLength": len(position_bytes),
              "target": 34962}]
    accessors = [{"bufferView": 0, "componentType": 5126, "count": len(verts),
                  "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]}]
    if indices:
        padded = index_bytes + b"\x00" * ((4 - len(index_bytes) % 4) % 4)
        views.append({"buffer": 0, "byteOffset": len(position_bytes),
                      "byteLength": len(index_bytes), "target": 34963})
        accessors.append({"bufferView": 1, "componentType": index_component,
                          "count": len(index_values), "type": "SCALAR"})
        binary = position_bytes + padded
    else:
        binary = position_bytes

    primitive = {"attributes": {"POSITION": 0}}
    if indices:
        primitive["indices"] = 1
    if mode != 4:
        primitive["mode"] = mode
    if extensions:
        primitive["extensions"] = extensions
    nodes = [{"mesh": 0, "name": "Master"}]
    for extra in range(extra_nodes):
        nodes.append({"mesh": 0, "name": "Copy%d" % extra})
    gltf = {
        "asset": {"version": "2.0", "generator": "r4m-fixture"},
        "scene": 0,
        "scenes": [{"nodes": list(range(len(nodes)))}],
        "nodes": nodes,
        "meshes": [{"name": "Master", "primitives": [primitive]}],
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": len(binary)}],
    }
    if extensions:
        gltf["extensionsRequired"] = list(extensions)
    if json_override:
        json_override(gltf)
    blob = json.dumps(gltf).encode("utf-8")
    blob += b" " * ((4 - len(blob) % 4) % 4)
    binary += b"\x00" * ((4 - len(binary) % 4) % 4)
    body = (struct.pack("<II", len(blob), 0x4E4F534A) + blob
            + struct.pack("<II", len(binary), 0x004E4942) + binary)
    total = 12 + len(body) + (8 if bad_length else 0)
    header = struct.pack("<III", 0x46546C67, 2, total if bad_length else 12 + len(body))
    return header + body


def master_report(digest, triangles, size=None, tier="A", **overrides):
    """A report whose LOD0 evidence points at the artifact we just wrote."""
    report = {"schema": "nexora-producer-report/1.3.0", "stages": {
        "lod_generation": {"status": "completed",
                           "lod_paths": {"lod0": "master", "lod1": "vehicle_lod1.glb",
                                         "lod2": "vehicle_lod2.glb"},
                           "stats": {"lod_triangles": {"lod0": triangles,
                                                       "lod1": max(1, triangles // 2),
                                                       "lod2": max(1, triangles // 4)}}},
        "collision": {"generated": True, "triangles": 12}},
        "triangle_counts": {"post_clean": triangles}}
    stats = report["stages"]["lod_generation"]["stats"]
    if tier == "A":
        stats["lod0_artifact"] = {
            "role": "master", "path": "clean_master.glb",
            "exported_triangle_count": triangles, "scene_triangle_count": triangles,
            "sha256": digest, "matches_scene_count": True}
        report["delivered_geometry"] = {"artifacts": {"clean_master.glb": {
            "path": "clean_master.glb", "role": "master",
            "exported_triangle_count": triangles, "triangles": triangles,
            "sha256": digest, "bytes": size}}}
    elif tier == "B":
        report["delivered_geometry"] = {"artifacts": {"clean_master.glb": {
            "path": "clean_master.glb", "role": "master",
            "exported_triangle_count": triangles, "triangles": triangles,
            "sha256": digest, "bytes": size}}}
    elif tier == "derivation":
        stats["lod_triangles_derivation"] = {"levels": {"lod0": {
            "recorded": triangles, "source_file": "clean_master.glb",
            "declared_path": "master",
            "role_mapping": "'master' -> 'clean_master.glb'",
            "sha256": digest, "bytes": size}}}
    for path, value in overrides.items():
        node = report
        parts = path.split(".")
        for part in parts[:-1]:
            node = node[int(part)] if part.isdigit() else node[part]
        if parts[-1] == "-":
            node.pop(parts[-2], None)
        else:
            node[parts[-1]] = value
    return report


def case(label, expected, glb=None, report_mutator=None, directory_file=None,
         report_text=None, dir_name="case"):
    work = ROOT / dir_name
    work.mkdir(parents=True, exist_ok=True)
    if report_text is not None:
        (work / "processing_report.json").write_text(report_text, encoding="utf-8")
        outcome = verifier.verify(work / "processing_report.json", work)
        check("%s -> %s" % (label, expected), outcome["result"] == expected,
              (outcome["result"], outcome["reason"]))
        return outcome
    blob = glb if glb is not None else make_glb(4)
    artifact = work / "clean_master.glb"
    artifact.write_bytes(blob)
    digest = hashlib.sha256(blob).hexdigest()
    if directory_file:
        directory_file(work)
    report = master_report(digest, 4, size=len(blob))
    if report_mutator:
        report_mutator(report, digest, len(blob))
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("%s -> %s" % (label, expected), outcome["result"] == expected,
          (outcome["result"], outcome["reason"]))
    return outcome


ROOT = pathlib.Path(tempfile.mkdtemp(prefix="r4m-verify-"))

try:
    print("1. Tier A: valid and contradicted")
    outcome = case("tier A valid", verifier.VERIFIED, dir_name="a-valid")
    check("tier A names the tier", outcome["tier"] == "ARTIFACT_BOUND", outcome["tier"])
    check("tier A computes the count", outcome["computed"]["finite_triangles"] == 4,
          outcome["computed"])
    check("tier A hashes the real bytes",
          outcome["artifact"]["sha256"] == hashlib.sha256(
              (ROOT / "a-valid" / "clean_master.glb").read_bytes()).hexdigest())
    check("tier A exit code", verifier.EXIT_CODES[outcome["result"]] == 0)

    case("tier A altered bytes", verifier.CONTRADICTED, glb=make_glb(4),
         report_mutator=lambda r, d, s: r["stages"]["lod_generation"]["stats"][
             "lod0_artifact"].update({"sha256": "0" * 64}), dir_name="a-stale-digest")
    case("tier A wrong size", verifier.CONTRADICTED,
         report_mutator=lambda r, d, s: r["delivered_geometry"]["artifacts"][
             "clean_master.glb"].update({"bytes": s + 7}), dir_name="a-wrong-size")
    case("tier A wrong count", verifier.CONTRADICTED, glb=make_glb(5),
         report_mutator=lambda r, d, s: None, dir_name="a-wrong-count-ok")
    case("tier A incorrect lod0 count", verifier.CONTRADICTED,
         report_mutator=lambda r, d, s: r["stages"]["lod_generation"]["stats"][
             "lod_triangles"].update({"lod0": 9}), dir_name="a-bad-lod0")
    case("tier A inconsistent final_stats", verifier.CONTRADICTED,
         report_mutator=lambda r, d, s: r.update({"final_stats": {"triangle_count": 7}}),
         dir_name="a-final-stats")
    case("tier A inconsistent post_clean", verifier.CONTRADICTED,
         report_mutator=lambda r, d, s: r.update({"triangle_counts": {"post_clean": 3}}),
         dir_name="a-post-clean")
    work = ROOT / "a-binding-no-digest"
    work.mkdir(exist_ok=True)
    blob = make_glb(4)
    (work / "clean_master.glb").write_bytes(blob)
    digest = hashlib.sha256(blob).hexdigest()
    report = master_report(digest, 4, size=len(blob))
    report["stages"]["lod_generation"]["stats"]["lod0_artifact"].pop("sha256")
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("Tier A binding without its own digest -> INVALID",
          outcome["result"] == verifier.INVALID, (outcome["result"], outcome["reason"]))

    work = ROOT / "a-binding-problems"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(blob)
    report = master_report(digest, 4, size=len(blob))
    report["stages"]["lod_generation"]["stats"]["lod0_artifact"]["problems"] = [
        "the LOD0 reference is stale"]
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("Tier A binding that reports its own problem -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    work = ROOT / "a-delivered-other-path"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(blob)
    report = master_report(digest, 4, size=len(blob))
    report["delivered_geometry"]["artifacts"]["clean_master.glb"]["path"] = "vehicle_lod1.glb"
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("delivered master record that names lod1 -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    case("tier A conflicting delivered digest", verifier.CONTRADICTED,
         report_mutator=lambda r, d, s: r["delivered_geometry"]["artifacts"][
             "clean_master.glb"].update({"sha256": "b" * 64}), dir_name="a-two-digests")
    case("tier A binding path is another artifact", verifier.CONTRADICTED,
         report_mutator=lambda r, d, s: r["stages"]["lod_generation"]["stats"][
             "lod0_artifact"].update({"path": "vehicle_lod1.glb"}), dir_name="a-substituted")
    case("tier A path traversal", verifier.INVALID,
         report_mutator=lambda r, d, s: r["stages"]["lod_generation"]["stats"][
             "lod0_artifact"].update({"path": "../clean_master.glb"}), dir_name="a-traversal")
    case("tier A absolute path", verifier.INVALID,
         report_mutator=lambda r, d, s: r["stages"]["lod_generation"]["stats"][
             "lod0_artifact"].update({"path": str(ROOT / "clean_master.glb")}),
         dir_name="a-absolute")

    def delete_artifact(work):
        (work / "clean_master.glb").unlink()

    case("tier A missing artifact", verifier.MISSING, directory_file=delete_artifact,
         dir_name="a-missing")

    print("2. Tier B: delivered master and derivation records")
    work = ROOT / "b-valid"
    work.mkdir(exist_ok=True)
    blob = make_glb(6)
    (work / "clean_master.glb").write_bytes(blob)
    digest = hashlib.sha256(blob).hexdigest()
    report = master_report(digest, 6, size=len(blob), tier="B")
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("tier B valid delivered master -> VERIFIED", outcome["result"] == verifier.VERIFIED,
          (outcome["result"], outcome["reason"]))
    check("tier B reports DELIVERED_MASTER", outcome["tier"] == "DELIVERED_MASTER")

    work = ROOT / "b-derivation"
    work.mkdir(exist_ok=True)
    blob = make_glb(8)
    (work / "clean_master.glb").write_bytes(blob)
    digest = hashlib.sha256(blob).hexdigest()
    report = master_report(digest, 8, size=len(blob), tier="derivation")
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("tier B valid derivation record -> VERIFIED", outcome["result"] == verifier.VERIFIED,
          (outcome["result"], outcome["reason"]))

    work = ROOT / "b-wrong-artifact"
    work.mkdir(exist_ok=True)
    blob = make_glb(8)
    (work / "clean_master.glb").write_bytes(blob)
    digest = hashlib.sha256(blob).hexdigest()
    report = master_report(digest, 8, size=len(blob), tier="derivation")
    report["stages"]["lod_generation"]["stats"]["lod_triangles_derivation"]["levels"][
        "lod0"]["source_file"] = "vehicle_lod1.glb"
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("tier B derivation bound to another file -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    work = ROOT / "b-wrong-count"
    work.mkdir(exist_ok=True)
    blob = make_glb(8)
    (work / "clean_master.glb").write_bytes(blob)
    digest = hashlib.sha256(blob).hexdigest()
    report = master_report(digest, 9, size=len(blob), tier="derivation")
    report["stages"]["lod_generation"]["stats"]["lod_triangles_derivation"]["levels"][
        "lod0"]["recorded"] = 9
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("tier B correct digest, wrong count -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    work = ROOT / "b-malformed"
    work.mkdir(exist_ok=True)
    blob = make_glb(8)
    (work / "clean_master.glb").write_bytes(blob)
    report = master_report("n" * 64, 8, size=len(blob), tier="derivation")
    report["stages"]["lod_generation"]["stats"]["lod_triangles_derivation"]["levels"][
        "lod0"]["sha256"] = "not-a-digest"
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("tier B malformed provenance -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    print("3. Tier C, malformed reports and geometry")
    work = ROOT / "c-report-internal"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(make_glb(4))
    report = master_report("a" * 64, 4, tier="C")
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("report-internal only -> MISSING", outcome["result"] == verifier.MISSING,
          outcome["reason"])

    work = ROOT / "c-not-master"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(make_glb(4))
    digest = hashlib.sha256((work / "clean_master.glb").read_bytes()).hexdigest()
    report = master_report(digest, 4, size=(work / "clean_master.glb").stat().st_size)
    report["stages"]["lod_generation"]["lod_paths"]["lod0"] = "vehicle_lod0.glb"
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("lod0 bound to a non-master artifact -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    case("malformed report JSON", verifier.INVALID, report_text="{not json",
         dir_name="c-bad-json")
    case("malformed GLB header", verifier.INVALID, glb=b"not a glb at all",
         dir_name="c-bad-magic")
    case("truncated GLB", verifier.INVALID, glb=make_glb(4)[:-9], dir_name="c-truncated")
    case("declared length mismatch", verifier.INVALID, glb=make_glb(4, bad_length=True),
         dir_name="c-bad-length")

    def corrupt_json(gltf):
        gltf["accessors"][0]["bufferView"] = 99

    case("invalid accessor", verifier.INVALID, glb=make_glb(4, json_override=corrupt_json),
         dir_name="c-bad-accessor")

    case("index outside POSITION", verifier.INVALID, glb=make_glb(2, bad_index=True),
         dir_name="c-bad-index")
    case("triangle strip mode", verifier.UNVERIFIABLE, glb=make_glb(4, mode=5),
         dir_name="c-strip")
    case("triangle fan mode", verifier.UNVERIFIABLE, glb=make_glb(4, mode=6),
         dir_name="c-fan")
    case("buffer with an external uri", verifier.INVALID, glb=make_glb(4, json_override=
         lambda gltf: gltf["buffers"][0].update({"uri": "external.bin"})),
         dir_name="c-external-buffer")
    case("buffer length inconsistent with the BIN chunk", verifier.INVALID,
         glb=make_glb(4, json_override=lambda gltf: gltf["buffers"][0].update(
             {"byteLength": 8})), dir_name="c-buffer-length")
    case("no declared scene", verifier.INVALID,
         glb=make_glb(4, json_override=lambda gltf: (gltf.pop("scenes"), gltf.pop("scene"))),
         dir_name="c-no-scene")
    case("draco compression", verifier.UNVERIFIABLE,
         glb=make_glb(4, extensions={"KHR_draco_mesh_compression": {"bufferView": 0}}),
         dir_name="c-draco")

    work = ROOT / "c-nonindexed"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(make_glb(5, indices=False))
    digest = hashlib.sha256((work / "clean_master.glb").read_bytes()).hexdigest()
    report = master_report(digest, 5, size=(work / "clean_master.glb").stat().st_size)
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("non-indexed geometry counts -> VERIFIED", outcome["result"] == verifier.VERIFIED,
          (outcome["result"], outcome["reason"]))
    check("non-indexed count is 5", outcome["computed"]["finite_triangles"] == 5,
          outcome["computed"]["finite_triangles"])

    work = ROOT / "c-instanced"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(make_glb(3, extra_nodes=2))
    digest = hashlib.sha256((work / "clean_master.glb").read_bytes()).hexdigest()
    report = master_report(digest, 9, size=(work / "clean_master.glb").stat().st_size)
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("three instances of a 3-triangle mesh -> 9 triangles",
          outcome["computed"]["finite_triangles"] == 9,
          outcome["computed"]["finite_triangles"])
    check("instanced geometry -> VERIFIED", outcome["result"] == verifier.VERIFIED,
          outcome["reason"])

    work = ROOT / "c-zero"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").write_bytes(make_glb(0))
    digest = hashlib.sha256((work / "clean_master.glb").read_bytes()).hexdigest()
    report = master_report(digest, 4, size=(work / "clean_master.glb").stat().st_size)
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("empty geometry vs a claimed count -> CONTRADICTED",
          outcome["result"] == verifier.CONTRADICTED, (outcome["result"], outcome["reason"]))

    print("4. Path security")
    work = ROOT / "d-symlink"
    work.mkdir(exist_ok=True)
    outside = ROOT / "outside.glb"
    outside.write_bytes(make_glb(4))
    digest = hashlib.sha256(outside.read_bytes()).hexdigest()
    report = master_report(digest, 4, size=outside.stat().st_size)
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    try:
        os.symlink(str(outside), str(work / "clean_master.glb"))
        outcome = verifier.verify(work / "processing_report.json", work)
        check("symlink escape -> INVALID", outcome["result"] == verifier.INVALID,
              (outcome["result"], outcome["reason"]))
    except (OSError, NotImplementedError) as exc:
        skip("symlink escape", "cannot create a symlink here: %s" % exc)

    work = ROOT / "d-inner-symlink"
    work.mkdir(exist_ok=True)
    real = work / "real_master.glb"
    real.write_bytes(make_glb(4))
    digest = hashlib.sha256(real.read_bytes()).hexdigest()
    report = master_report(digest, 4, size=real.stat().st_size)
    (work / "processing_report.json").write_text(json.dumps(report), encoding="utf-8")
    try:
        os.symlink(str(real), str(work / "clean_master.glb"))
        outcome = verifier.verify(work / "processing_report.json", work)
        check("symlink inside the directory -> INVALID",
              outcome["result"] == verifier.INVALID, (outcome["result"], outcome["reason"]))
    except (OSError, NotImplementedError) as exc:
        skip("inner symlink", "cannot create a symlink here: %s" % exc)

    work = ROOT / "d-directory"
    work.mkdir(exist_ok=True)
    (work / "clean_master.glb").mkdir()
    (work / "processing_report.json").write_text(json.dumps(master_report("a" * 64, 4)),
                                                 encoding="utf-8")
    outcome = verifier.verify(work / "processing_report.json", work)
    check("artifact is a directory -> INVALID", outcome["result"] == verifier.INVALID,
          (outcome["result"], outcome["reason"]))

    print("5. Semantic parity with the producer's own reader")
    class _Stub(types.ModuleType):
        def __getattr__(self, name):
            if name.startswith("__"):
                raise AttributeError(name)
            stub = type(name, (), {"__init__": lambda self, *a, **k: None})
            setattr(self, name, stub)
            return stub

    sys.modules.setdefault("nexora_lod_visual", _Stub("nexora_lod_visual"))
    sys.modules.setdefault("bpy", _Stub("bpy"))
    sys.path.insert(0, str(REPO / "src-tauri" / "blender"))
    import nexora_evidence  # noqa: E402

    for label, path in (
            ("modern master",
             pathlib.Path(r"C:\Temp\nexora-r4g-2-20261130-172843\evidence\clean_master.glb")),
            ("legacy master",
             REPO / "test-results/e2e/projects/E2E Test Game/.nexora/jobs/"
                    "01a1e573-17aa-7251-b70c-643844aac5f1/model3d_processing/"
                    "clean_master.glb")):
        if not path.is_file():
            skip(label + " parity", "artifact not preserved at %s" % path)
            continue
        produced = nexora_evidence.measure_glb_degeneracy(path)
        mine = verifier.count_triangles(path)
        check("%s: same triangle count as nexora_evidence" % label,
              produced["exported_triangle_count"] == mine["finite_triangles"],
              (produced["exported_triangle_count"], mine["finite_triangles"]))
        check("%s: same digest" % label, produced["sha256"] == (
            hashlib.sha256(path.read_bytes()).hexdigest()), produced["sha256"])
        check("%s: same instance/primitive structure" % label,
              (produced["primitives"], produced["indexed_primitives"]) ==
              (mine["primitives"], mine["indexed_primitives"]),
              (produced["primitives"], mine["indexed_primitives"]))
finally:
    import shutil
    shutil.rmtree(str(ROOT), ignore_errors=True)

# A hostile publication can nest more nodes than Python's recursion limit. The
# walk is iterative, so this must count, not raise RecursionError.
deep = make_glb(1, json_override=lambda gltf: gltf.__setitem__(
    "nodes", [{"children": [index + 1]} for index in range(2499)] + [{"mesh": 0}]))
try:
    counted = verifier.count_triangles_bytes(deep)["finite_triangles"]
    check("deep node chain: counted without RecursionError", counted == 1, counted)
except RecursionError:
    check("deep node chain: counted without RecursionError", False, "RecursionError")

print("\nlod0 artifact verifier: %d checks, %d failed, %d skipped"
      % (CHECKS[0], len(FAILURES), len(SKIPPED)))
for failure in FAILURES:
    print("FAILED", failure)
sys.exit(0 if not FAILURES else 1)
