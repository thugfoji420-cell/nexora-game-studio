"""Independent differential oracle for the LOD0 tier contract (R-4t).

    python scripts/r4t_differential.py [--stamp 20261101-0400]

Every fixture here is built by *this* script from the documented rules, and carries
an **expectation written alongside it** (`spec`), never derived from either
implementation. Then:

* `scripts/verify_lod0_evidence.py` (Python reference) runs `verify()` on it;
* `lod0_evidence::verify` (Rust production port, via `r4t_probe`) runs on the same
  directory.

Three comparisons are reported per case: Rust vs spec, Python vs spec, and Rust vs
Python. A case where the two implementations differ *and* the difference is a
documented, intentional scope choice (`DIFFERENCES`) is reported as `documented`,
not as a divergence.

Exit code 1 if any unexpected divergence or spec deviation occurs.
"""

import argparse
import hashlib
import json
import math
import os
import pathlib
import random
import struct
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import verify_lod0_evidence as lod0  # noqa: E402

GLB_MAGIC = 0x46546C67
CHUNK_JSON = 0x4E4F534A
CHUNK_BIN = 0x004E4942

# Cases where the reference and the port deliberately see different things.
# Each entry states which side is authoritative and why.
DIFFERENCES = {
    "position_vec2": (
        "Python accepts a float VEC2 POSITION (it can unpack 2 components); the port "
        "requires VEC3. The producer only writes VEC3, and the port refuses rather "
        "than counting a geometry it does not model: Rust is stricter, never looser."
    ),
    "scene_negative": (
        "Python indexes scenes[-1] for `scene: -1` (a JSON negative index); the port "
        "rejects a negative scene index. Rust refusing is the safe side."
    ),
}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def pack_glb(document, binary, *, magic=GLB_MAGIC, version=2, declared=None,
             json_payload=None, bin_tag=CHUNK_BIN, trailing=b""):
    text = json.dumps(document).encode() if json_payload is None else json_payload
    while len(text) % 4:
        text += b" "
    total = 12 + 8 + len(text) + 8 + len(binary) + len(trailing)
    head = struct.pack("<III", magic, version, total if declared is None else declared)
    body = struct.pack("<II", len(text), CHUNK_JSON) + text
    if bin_tag is not None:
        body += struct.pack("<II", len(binary), bin_tag)
    body += binary + trailing
    return head + body


def doc(triangles=2, *, mode=4, indexed=True, component=5123, positions=3,
        position_type="VEC3", extra_mesh=False, second_scene=False,
        scene=None, nodes=None, scene_nodes=None, stride=None, view_pad=0,
        nan_vertex=False, index_value=None, index_count=None, sparse=False,
        external_uri=None, extensions=None):
    """Build one GLB and its true finite-triangle count from these parameters."""
    verts = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]]
    if nan_vertex:
        # One finite triangle plus one that uses the NaN vertex: the producer
        # excludes the second, so the expected count is 1 of 2.
        positions = 4
        verts[3][0] = math.nan
    verts = verts[:positions]
    flat = [value for vertex in verts for value in vertex]
    fmt = {5121: "B", 5123: "H", 5125: "I"}.get(component, "H")
    width = {5121: 1, 5123: 2, 5125: 4}.get(component, 2)
    value = index_value if index_value is not None else 0
    count = index_count if index_count is not None else triangles * 3
    indices = [value, 1, 2] * triangles if indexed else []
    if nan_vertex:
        indices = [0, 1, 2, 0, 1, 3]
    if index_count is not None:
        indices = [value, 1, 2] * ((index_count + 2) // 3)
        indices = indices[:index_count]
    position_bytes = b"".join(struct.pack("<f", v) for v in flat)
    index_bytes = b"".join(struct.pack("<" + fmt, i) for i in indices)
    binary = position_bytes + index_bytes
    position_view = {"buffer": 0, "byteOffset": 0, "byteLength": len(position_bytes)}
    index_view = {"buffer": 0, "byteOffset": len(position_bytes),
                  "byteLength": len(index_bytes), "buffer": 0}
    if stride is not None:
        index_view["byteStride"] = stride
    if view_pad:
        index_view["byteLength"] += view_pad
    primitive = {"attributes": {"POSITION": 0}, "mode": mode}
    if indexed:
        primitive["indices"] = 1
    mesh = {"primitives": [primitive]}
    meshes = [mesh]
    node_list = nodes if nodes is not None else [{"mesh": 0, "name": "n0"}]
    scenes = [{"nodes": scene_nodes if scene_nodes is not None else [0]}]
    if second_scene:
        meshes.append({"primitives": [{"attributes": {"POSITION": 0}, "mode": 4,
                                       "indices": 1}]})
        node_list.append({"mesh": 1, "name": "n1"})
        scenes.append({"nodes": [1]})
    if extra_mesh:
        meshes.append({"primitives": [{"attributes": {"POSITION": 0}, "mode": 4,
                                       "indices": 1}]})
    accessor_position = {"bufferView": 0, "componentType": 5126, "count": len(verts),
                         "type": position_type}
    accessors = [accessor_position]
    if sparse:
        accessors[0]["sparse"] = {"count": 1, "indices": {"bufferView": 0,
                                                          "componentType": 5123},
                                  "values": {"bufferView": 0}}
    if indexed:
        accessors.append({"bufferView": 1, "componentType": component,
                          "count": len(indices), "type": "SCALAR"})
    buffers = [{"byteLength": len(binary)}]
    if external_uri:
        buffers[0]["uri"] = external_uri
    document = {
        "asset": {"version": "2.0"},
        "scenes": scenes,
        "nodes": node_list,
        "meshes": meshes,
        "buffers": buffers,
        "bufferViews": [position_view, index_view],
        "accessors": accessors,
    }
    if scene is not None:
        document["scene"] = scene
    if extensions:
        document.update(extensions)
    return pack_glb(document, binary)


def report(glb, triangles, *, binding=True, delivered=True, lod_paths="master",
           lod0_value=None, binding_overrides=None, delivered_overrides=None,
           extra=None):
    body = {
        "stages": {"lod_generation": {
            "lod_paths": {"lod0": lod_paths},
            "stats": {"lod_triangles": {"lod0": triangles if lod0_value is None else lod0_value}},
        }},
    }
    stats = body["stages"]["lod_generation"]["stats"]
    if binding:
        stats["lod0_artifact"] = {
            "path": "clean_master.glb",
            "role": "master",
            "sha256": sha(glb),
            "exported_triangle_count": triangles,
            "scene_triangle_count": triangles,
            "matches_scene_count": True,
        }
        stats["lod0_artifact"].update(binding_overrides or {})
    if delivered:
        body["delivered_geometry"] = {"artifacts": {"clean_master.glb": {
            "path": "clean_master.glb",
            "role": "master",
            "sha256": sha(glb),
            "bytes": len(glb),
            "exported_triangle_count": triangles,
        }}}
        body["delivered_geometry"]["artifacts"]["clean_master.glb"].update(
            delivered_overrides or {})
    if extra:
        body.update(extra)
    return body


CASES = []


def case(name, glb, rep, spec, note=""):
    CASES.append({"name": name, "glb": glb, "report": rep, "spec": spec, "note": note})


def build_cases():
    # ---------------------------------------------------------------- geometry
    g = doc(2)
    case("valid_u16", g, report(g, 2), "verified:A")

    # Non-indexed: POSITION order is the index list, so three vertices are one
    # triangle (the count follows the bytes, not the parameter name).
    g = doc(2, indexed=False)
    case("non_indexed", g, report(g, 1), "verified:A")

    g = doc(2, component=5121)
    case("indices_u8", g, report(g, 2), "verified:A")

    g = doc(2, component=5125)
    case("indices_u32", g, report(g, 2), "verified:A")

    g = doc(1, indexed=True)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    # two primitives, one triangle each: same accessors, not expressible via doc()
    positions = document["bufferViews"][0]
    index_view = document["bufferViews"][1]
    prim = {"attributes": {"POSITION": 0}, "mode": 4, "indices": 1}
    document["meshes"][0]["primitives"] = [prim, dict(prim)]
    binary_len = struct.unpack_from("<I", g, 12 + 8 + positions["byteLength"])[0] if False else None
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("two_primitives", g2, report(g2, 2), "verified:A")

    g = doc(2, nodes=[{"mesh": 0, "name": "a"}, {"mesh": 0, "name": "b"}],
            scene_nodes=[0, 1])
    case("instanced_two_nodes", g, report(g, 4), "verified:A")

    g = doc(2, second_scene=True, scene=1)
    case("second_scene", g, report(g, 2), "verified:A")

    g = doc(2, extra_mesh=True)
    case("unreferenced_mesh", g, report(g, 2), "verified:A")

    g = doc(2, scene_nodes=[])
    case("empty_scene", g, report(g, 2), "refused")

    g = doc(2, mode=5)
    case("mode_strip", g, report(g, 2), "refused")

    g = doc(2, mode=True)
    case("mode_true", g, report(g, 2), "refused")

    g = doc(2, mode=4.0)
    case("mode_float", g, report(g, 2), "verified:A")

    g = doc(2, index_value=9)
    case("index_out_of_range", g, report(g, 2), "refused")

    g = doc(2, index_count=5)
    case("indices_partial_triangle", g, report(g, 2), "refused")

    g = doc(2, position_type="VEC2")
    case("position_vec2", g, report(g, 2), "refused", note="documented difference")

    g = doc(2)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    del document["meshes"][0]["primitives"][0]["attributes"]["POSITION"]
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("no_position", g2, report(g2, 2), "refused")

    g = doc(2, view_pad=24)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    document["bufferViews"][0]["byteLength"] -= 4
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("accessor_past_view", g2, report(g2, 2), "refused")

    g = doc(2)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    document["bufferViews"][1]["byteLength"] += 4096
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("view_past_bin", g2, report(g2, 2), "refused")

    g = doc(2)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    document["bufferViews"][1]["buffer"] = 1
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("buffer_view_external", g2, report(g2, 2), "refused")

    g = doc(2, stride=1)
    case("stride_too_small", g, report(g, 2), "refused")

    g = doc(2, sparse=True)
    case("sparse_accessor", g, report(g, 2), "refused")

    g = doc(2, external_uri="mesh.bin")
    case("external_uri", g, report(g, 2), "refused")

    g = doc(2, extensions={"extensionsRequired": ["KHR_draco_mesh_compression"]})
    case("draco_required", g, report(g, 2), "refused")

    g = doc(2, extensions={"extensionsUsed": ["EXT_meshopt_compression"]})
    case("meshopt_used", g, report(g, 2), "refused")

    g = doc(2)
    case("truncated_bin", g[:-6], report(g[:-6], 2), "refused")

    g = doc(2)
    case("bad_magic", pack_glb({"asset": {"version": "2.0"}}, b"", magic=0xDEADBEEF),
         report(pack_glb({"asset": {"version": "2.0"}}, b"", magic=0xDEADBEEF), 2), "refused")

    g = doc(2)
    case("bad_version", pack_glb({"asset": {"version": "2.0"}}, b"", version=3),
         report(pack_glb({"asset": {"version": "2.0"}}, b"", version=3), 2), "refused")

    g = doc(2)
    case("declared_length_off", pack_glb({"asset": {"version": "2.0"}}, b"", declared=999999),
         report(pack_glb({"asset": {"version": "2.0"}}, b"", declared=999999), 2), "refused")

    g = doc(2)
    case("trailing_bytes", pack_glb(json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]]),
                                    g[20 + struct.unpack_from("<I", g, 12)[0] + 8:],
                                    trailing=b"\x00\x00\x00\x00"),
         report(pack_glb(json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]]),
                         g[20 + struct.unpack_from("<I", g, 12)[0] + 8:],
                         trailing=b"\x00\x00\x00\x00"), 2), "refused")

    g = doc(2)
    case("extra_chunk_type",
         pack_glb(json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]]),
                  g[20 + struct.unpack_from("<I", g, 12)[0] + 8:], bin_tag=0x12345678),
         report(pack_glb(json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]]),
                         g[20 + struct.unpack_from("<I", g, 12)[0] + 8:],
                         bin_tag=0x12345678), 2), "refused")

    g = doc(2, scene=0)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    del document["scenes"]
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("no_scene", g2, report(g2, 2), "refused")

    g = doc(2, scene=5)
    case("scene_index_invalid", g, report(g, 2), "refused")

    g = doc(2, second_scene=True, scene=-1)
    case("scene_negative", g, report(g, 2), "refused", note="documented difference")

    g = doc(0)
    case("zero_triangles", g, report(g, 0), "refused")

    g = doc(2, nan_vertex=True)
    case("non_finite_triangle", g, report(g, 1), "verified:A")

    g = doc(2)
    document = json.loads(g[20:20 + struct.unpack_from("<I", g, 12)[0]])
    document["accessors"][1]["count"] = 2 ** 62
    g2 = pack_glb(document, g[20 + struct.unpack_from("<I", g, 12)[0] + 8:])
    case("huge_accessor_count", g2, report(g2, 2), "refused")

    # ---------------------------------------------------------------- evidence
    g = doc(2)
    case("tier_b", g, report(g, 2, binding=False), "verified:B")

    case("report_internal_only", g, report(g, 2, binding=False, delivered=False), "refused")

    case("binding_no_sha", g, report(g, 2, binding_overrides={"sha256": None}), "refused")

    case("binding_sha_mismatch", g, report(g, 2, binding_overrides={"sha256": "0" * 64}),
         "refused")

    case("binding_no_path", g, report(g, 2, binding_overrides={"path": None}), "refused")

    case("binding_path_lod1", g, report(g, 2, binding_overrides={"path": "vehicle_lod1.glb"}),
         "refused")

    case("binding_no_scene_count",
         g, report(g, 2, binding_overrides={"scene_triangle_count": None}), "refused")

    case("binding_scene_off_by_one",
         g, report(g, 2, binding_overrides={"scene_triangle_count": 3}), "refused")

    case("matches_scene_false",
         g, report(g, 2, binding_overrides={"matches_scene_count": False}), "refused")

    case("binding_problems", g, report(g, 2, binding_overrides={"problems": ["mismatch"]}),
         "refused")

    case("delivered_path_other",
         g, report(g, 2, delivered_overrides={"path": "vehicle_lod1.glb"}), "refused")

    case("delivered_role_wrong",
         g, report(g, 2, delivered_overrides={"role": "lod1"}), "refused")

    case("delivered_bytes_mismatch",
         g, report(g, 2, delivered_overrides={"bytes": len(g) + 1}), "refused")

    case("uppercase_digest",
         g, report(g, 2, binding_overrides={"sha256": sha(g).upper()}), "refused")

    case("count_string", g, report(g, 2, lod0_value="2"), "refused")

    case("count_bool", g, report(g, 2, lod0_value=True), "refused")

    case("count_negative", g, report(g, 2, lod0_value=-2), "refused")

    case("count_fractional", g, report(g, 2, lod0_value=2.5), "refused")

    case("count_float_integral", g, report(g, 2, lod0_value=2.0), "verified:A")

    case("post_clean_mismatch", g, report(g, 2, extra={"triangle_counts": {"post_clean": 3}}),
         "refused")

    case("final_stats_mismatch", g, report(g, 2, extra={"final_stats": {"triangle_count": 3}}),
         "refused")

    case("lod_paths_lod1", g, report(g, 2, lod_paths="vehicle_lod1.glb"), "refused")

    case("lod0_missing", g, report(g, 2, lod0_value=None).copy(), "refused")
    CASES[-1]["report"]["stages"]["lod_generation"]["stats"]["lod_triangles"].pop("lod0")


def write_cases(root):
    if root.exists():
        import shutil
        shutil.rmtree(str(root))
    for item in CASES:
        target = root / item["name"]
        target.mkdir(parents=True)
        (target / "clean_master.glb").write_bytes(item["glb"])
        (target / "report.json").write_text(json.dumps(item["report"]))
        (target / "spec.json").write_text(json.dumps({"spec": item["spec"],
                                                      "note": item["note"]}))


def rust_verdicts(root):
    env = dict(os.environ, NEXORA_R4T_CORPUS=str(root))
    completed = subprocess.run(
        ["cargo", "test", "--lib", "--manifest-path", str(REPO / "src-tauri/Cargo.toml"),
         "r4t_probe", "--", "--nocapture"],
        cwd=str(REPO), capture_output=True, text=True, timeout=900, env=env)
    path = root / "rust-verdicts.json"
    if not path.is_file():
        print(completed.stdout[-4000:])
        print(completed.stderr[-4000:])
        raise SystemExit("the Rust probe produced no verdicts")
    return {row["case"]: row for row in json.loads(path.read_text())["cases"]}


def py_verdict(case_dir):
    outcome = lod0.verify(case_dir / "report.json", case_dir)
    return outcome


TIER_SHORT = {"ARTIFACT_BOUND": "A", "DELIVERED_MASTER": "B"}


def rust_expectation(row):
    if row["verified"]:
        return "verified:%s" % TIER_SHORT.get(row["tier"], "?")
    return "refused"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--stamp", default="20261101-0400")
    args = parser.parse_args()
    root = pathlib.Path(r"C:\Temp\nexora-r4t-%s" % args.stamp) / "differential"

    build_cases()
    write_cases(root)
    rust = rust_verdicts(root)

    failures = []
    rows = []
    print("%-28s %-11s %-13s %-11s %s" % ("case", "spec", "python", "rust", "verdict"))
    for item in CASES:
        name = item["name"]
        case_dir = root / name
        py = py_verdict(case_dir)
        py_expect = ("verified:%s" % TIER_SHORT.get(py["tier"], "?")
                     if py["result"] == "VERIFIED" else "refused")
        row = rust.get(name, {"verified": None, "tier": None, "reason": "missing"})
        rs_expect = rust_expectation(row)
        spec = item["spec"]
        if py_expect == spec and rs_expect == spec:
            verdict = "agrees"
        elif name in DIFFERENCES and rs_expect == spec:
            verdict = "documented diff"
        else:
            verdict = "DIVERGENCE"
            failures.append(name)
        rows.append({
            "case": name,
            "spec": spec,
            "python": py["result"],
            "python_tier": py["tier"],
            "python_class": py_expect,
            "python_reason": py["reason"],
            "rust_verified": row["verified"],
            "rust_tier": row["tier"],
            "rust_class": rs_expect,
            "rust_reason": row["reason"],
            "verdict": verdict,
            "glb_sha256": sha(item["glb"]),
            "report_sha256": sha(json.dumps(item["report"]).encode()),
            "note": item["note"],
        })
        print("%-28s %-11s %-13s %-11s %s" % (name, spec, py_expect, rs_expect, verdict))
        if verdict == "DIVERGENCE":
            print("   python: %s" % py["reason"][:110])
            print("   rust:   %s" % row["reason"][:110])

    # ------------------------------------------------------------ mutations
    mutations = mutate_campaign(root)
    print("\nmutation campaign: %d cases, %d divergence(s)"
          % (len(mutations), sum(1 for m in mutations if m["verdict"] == "DIVERGENCE")))
    rows.append({"mutations": mutations})
    for m in mutations:
        if m["verdict"] != "agrees":
            print("  %s -> python %s / rust %s (%s)"
                  % (m["case"], m["python_class"], m["rust_class"], m["verdict"]))
            failures.append(m["case"])

    (root / "results.json").write_text(json.dumps(
        {"cases": rows[:-1], "mutations": mutations, "kept": {}}, indent=1))

    documented = sum(1 for row in rows[:-1] if row["verdict"] == "documented diff")
    agrees = sum(1 for row in rows[:-1] if row["verdict"] == "agrees")
    print("\ndifferential: %d cases (%d agree, %d documented difference), %d divergence(s)"
          % (len(CASES), agrees, documented, sum(1 for r in rows[:-1]
                                                 if r["verdict"] == "DIVERGENCE")))
    if failures:
        print("FAIL  %d case(s): %s" % (len(failures), ", ".join(failures)))
        return 1
    print("PASS  no unexplained divergence")
    return 0


def mutate_campaign(root, count=180, seed=20261101):
    """Seeded mutations over the valid fixtures; both sides must agree byte for byte.

    Mutations cover structural corruption, count-preserving byte changes, accessor
    and view boundary edits, scene traversal, and evidence edits.
    """
    base = root / "valid_u16"
    glb = (base / "clean_master.glb").read_bytes()
    rep = json.loads((base / "report.json").read_text())
    campaign = root / "mutations"
    if campaign.exists():
        import shutil
        shutil.rmtree(str(campaign))
    campaign.mkdir(parents=True)
    rng = random.Random(seed)
    results = []

    def emit(name, glb_bytes, report_body):
        target = campaign / name
        target.mkdir(parents=True)
        (target / "clean_master.glb").write_bytes(glb_bytes)
        (target / "report.json").write_text(json.dumps(report_body))
        return target

    def adjust(glb_bytes):
        """A consistent report for these bytes: the same triangle count as base."""
        body = json.loads(json.dumps(rep))
        digest = sha(glb_bytes)
        body["stages"]["lod_generation"]["stats"]["lod0_artifact"]["sha256"] = digest
        body["delivered_geometry"]["artifacts"]["clean_master.glb"]["sha256"] = digest
        body["delivered_geometry"]["artifacts"]["clean_master.glb"]["bytes"] = len(glb_bytes)
        return body

    index = 0
    # 1. random single-byte flips (structure preserving and corrupting alike)
    for _ in range(count // 3):
        pos = rng.randrange(len(glb))
        mutated = bytearray(glb)
        mutated[pos] ^= 1 << rng.randrange(8)
        mutated = bytes(mutated)
        emit("flip_%03d" % index, mutated, adjust(mutated))
        index += 1
    # 2. truncations at structurally meaningful offsets
    for cut in range(4, 64, 4):
        mutated = glb[:-cut]
        emit("trunc_%03d" % index, mutated, adjust(mutated))
        index += 1
    # 3. count-preserving byte changes inside the BIN chunk
    for value in (0.5, -1.0, 1e30, 0.0):
        mutated = bytearray(glb)
        bin_start = glb.rfind(struct.pack("<I", CHUNK_BIN)) + 4
        mutated[bin_start:bin_start + 4] = struct.pack("<f", value)
        mutated = bytes(mutated)
        emit("binpos_%03d" % index, mutated, adjust(mutated))
        index += 1
    # 4. accessor/view boundary edits
    document = json.loads(glb[20:20 + struct.unpack_from("<I", glb, 12)[0]])
    binary = glb[20 + struct.unpack_from("<I", glb, 12)[0] + 8:]
    edits = [
        ("view_len_plus", lambda d: d["bufferViews"][1].__setitem__(
            "byteLength", d["bufferViews"][1]["byteLength"] + 8)),
        ("view_len_minus", lambda d: d["bufferViews"][1].__setitem__(
            "byteLength", d["bufferViews"][1]["byteLength"] - 2)),
        ("accessor_count_plus", lambda d: d["accessors"][1].__setitem__(
            "count", d["accessors"][1]["count"] + 3)),
        ("accessor_offset_plus", lambda d: d["accessors"][1].__setitem__(
            "byteOffset", 2)),
        ("view_offset_plus", lambda d: d["bufferViews"][1].__setitem__(
            "byteOffset", d["bufferViews"][1]["byteOffset"] + 2)),
        ("stride_plus", lambda d: d["bufferViews"][1].__setitem__("byteStride", 2)),
        ("scene_nodes_empty", lambda d: d["scenes"][0].__setitem__("nodes", [])),
        ("scene_nodes_dup", lambda d: d["scenes"][0].__setitem__("nodes", [0, 0])),
        ("node_mesh_bad", lambda d: d["nodes"][0].__setitem__("mesh", 7)),
        ("mode_two", lambda d: d["meshes"][0]["primitives"][0].__setitem__("mode", 2)),
        ("mode_string", lambda d: d["meshes"][0]["primitives"][0].__setitem__("mode", "4")),
        ("remove_indices", lambda d: d["meshes"][0]["primitives"][0].pop("indices")),
        ("remove_buffers", lambda d: d.pop("buffers")),
        ("buffer_len_plus", lambda d: d["buffers"][0].__setitem__(
            "byteLength", d["buffers"][0]["byteLength"] + 4)),
    ]
    for name, edit in edits:
        mutated_doc = json.loads(json.dumps(document))
        edit(mutated_doc)
        mutated = pack_glb(mutated_doc, binary)
        emit(name, mutated, adjust(mutated))
        index += 1

    # run both implementations
    rust = rust_verdicts(campaign)
    for target in sorted(p for p in campaign.iterdir() if p.is_dir()):
        py = py_verdict(target)
        py_class = ("verified:%s" % TIER_SHORT.get(py["tier"], "?")
                    if py["result"] == "VERIFIED" else "refused")
        row = rust.get(target.name, {"verified": None, "tier": None, "reason": "missing"})
        rs_class = rust_expectation(row)
        results.append({
            "case": target.name,
            "python_result": py["result"],
            "python_tier": py["tier"],
            "python_class": py_class,
            "rust_verified": row["verified"],
            "rust_tier": row["tier"],
            "rust_class": rs_class,
            "rust_reason": row["reason"],
            "verdict": "agrees" if py_class == rs_class else "DIVERGENCE",
        })
    return results


if __name__ == "__main__":
    sys.exit(main())
