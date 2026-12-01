"""Tier corpus for the delivery boundary (R-4s).

    python scripts/r4s_tier_corpus.py

Builds disposable cases under `C:\\Temp\\nexora-r4s-<stamp>\\corpus` from one real
Tier A publication, records the Python verifier's verdict for each, runs the
Rust delivery probe, and compares.

The rule being tested is the contract, not a coincidence:

    the Rust delivery gate accepts a directory  <=>  the Python verifier reports
    VERIFIED **and** tier ARTIFACT_BOUND

Every other combination is a defect in one direction or the other: Rust
accepting a Tier B or refused publication would ship geometry nobody verified;
Rust refusing a verified Tier A publication would break delivery.
"""

import json
import os
import pathlib
import shutil
import struct
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import verify_lod0_evidence as lod0  # noqa: E402
import verify_publication as gate  # noqa: E402

PUBLICATION = pathlib.Path(r"C:\Temp\nexora-r4n-20261130-2130\work\out")
STAMP = os.environ.get("R4S_STAMP", "20261101-0300")
ROOT = pathlib.Path(r"C:\Temp\nexora-r4s-%s" % STAMP) / "corpus"
MASTER = "clean_master.glb"


# --------------------------------------------------------------------------- glb
def build_glb(triangles=2, *, external_uri=False, compressed=False, mode=4, truncate=0):
    """A minimal GLB whose triangle count is known by construction."""
    positions = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
    indices = []
    for _ in range(triangles):
        indices.extend([0, 1, 2])
    bin_bytes = b"".join(struct.pack("<f", value) for value in positions)
    position_bytes = len(bin_bytes)
    bin_bytes += b"".join(struct.pack("<H", index) for index in indices)
    while len(bin_bytes) % 4:
        bin_bytes += b"\x00"
    buffer = {"byteLength": len(bin_bytes)}
    if external_uri:
        buffer["uri"] = "external.bin"
    document = {
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "node0"}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": mode}]}],
        "buffers": [buffer],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": position_bytes},
            {"buffer": 0, "byteOffset": position_bytes, "byteLength": len(indices) * 2},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": len(indices), "type": "SCALAR"},
        ],
    }
    if compressed:
        document["extensionsRequired"] = ["KHR_draco_mesh_compression"]
    text = json.dumps(document).encode()
    while len(text) % 4:
        text += b" "
    total = 12 + 8 + len(text) + 8 + len(bin_bytes)
    glb = struct.pack("<III", 0x46546C67, 2, total)
    glb += struct.pack("<II", len(text), 0x4E4F534A) + text
    glb += struct.pack("<II", len(bin_bytes), 0x004E4942) + bin_bytes
    if truncate:
        glb = glb[:-truncate]
    return glb


# ------------------------------------------------------------------- mutations
def sha(data):
    import hashlib
    return hashlib.sha256(data).hexdigest()


def edit_report(root, edit):
    path = root / "processing_report.json"
    report = json.loads(path.read_text())
    edit(report)
    path.write_text(json.dumps(report))


def edit_manifest(root, edit):
    path = root / "run_manifest.json"
    manifest = json.loads(path.read_text())
    edit(manifest)
    path.write_text(json.dumps(manifest))
    reseal(root)


def reseal(root):
    manifest_bytes = (root / "run_manifest.json").read_bytes()
    path = root / "run_attestation.json"
    attestation = json.loads(path.read_text())
    attestation["manifest"]["sha256"] = sha(manifest_bytes)
    path.write_text(json.dumps(attestation))


def replace_master(root, data, *, restate=True):
    """Write new master bytes and (optionally) restate identity in the evidence."""
    (root / MASTER).write_bytes(data)
    if not restate:
        return
    digest = sha(data)

    def report_edit(report):
        binding = report["stages"]["lod_generation"]["stats"].get("lod0_artifact")
        if isinstance(binding, dict):
            binding["sha256"] = digest
        delivered = report.get("delivered_geometry", {}).get("artifacts", {}).get(MASTER)
        if isinstance(delivered, dict):
            delivered["sha256"] = digest
            delivered["bytes"] = len(data)

    edit_report(root, report_edit)

    def manifest_edit(manifest):
        for row in manifest["artifacts"]:
            if row.get("role") == "master":
                row["sha256"] = digest
                row["bytes"] = len(data)

    edit_manifest(root, manifest_edit)


def set_triangles(root, value):
    def edit(report):
        lod = report["stages"]["lod_generation"]
        lod["stats"]["lod_triangles"]["lod0"] = value
        binding = lod["stats"].get("lod0_artifact")
        if isinstance(binding, dict) and isinstance(value, int) and not isinstance(value, bool):
            binding["exported_triangle_count"] = value
            binding["scene_triangle_count"] = value
        delivered = report.get("delivered_geometry", {}).get("artifacts", {}).get(MASTER)
        if isinstance(delivered, dict) and isinstance(value, int) and not isinstance(value, bool):
            delivered["exported_triangle_count"] = value

    edit_report(root, edit)


def drop_binding(root):
    def edit(report):
        report["stages"]["lod_generation"]["stats"].pop("lod0_artifact", None)

    edit_report(root, edit)


def drop_delivered(root):
    def edit(report):
        report.pop("delivered_geometry", None)

    edit_report(root, edit)


CASES = {}


def case(fn):
    CASES[fn.__name__.replace("_case", "")] = fn
    return fn


@case
def baseline_case(root):
    pass


@case
def tier_b_case(root):
    drop_binding(root)


@case
def report_internal_only_case(root):
    drop_binding(root)
    drop_delivered(root)


@case
def missing_digest_case(root):
    def edit(report):
        report["stages"]["lod_generation"]["stats"]["lod0_artifact"].pop("sha256", None)
        report["delivered_geometry"]["artifacts"][MASTER].pop("sha256", None)

    edit_report(root, edit)


@case
def byte_count_mismatch_case(root):
    edit_report(root, lambda r: r["delivered_geometry"]["artifacts"][MASTER].update(
        {"bytes": r["delivered_geometry"]["artifacts"][MASTER]["bytes"] + 1}))


@case
def digest_mismatch_case(root):
    edit_report(root, lambda r: r["stages"]["lod_generation"]["stats"]["lod0_artifact"].update(
        {"sha256": "0" * 64}))


@case
def triangle_mismatch_case(root):
    set_triangles(root, 589)


@case
def triangle_null_case(root):
    set_triangles(root, None)


@case
def triangle_negative_case(root):
    set_triangles(root, -588)


@case
def triangle_fraction_case(root):
    set_triangles(root, 588.5)


@case
def triangle_bool_case(root):
    set_triangles(root, True)


@case
def triangle_string_case(root):
    set_triangles(root, "588")


@case
def binding_other_artifact_case(root):
    edit_report(root, lambda r: r["stages"]["lod_generation"]["stats"]["lod0_artifact"].update(
        {"path": "vehicle_lod1.glb"}))


@case
def no_scene_match_case(root):
    edit_report(root, lambda r: r["stages"]["lod_generation"]["stats"]["lod0_artifact"].update(
        {"matches_scene_count": False}))


@case
def stale_master_case(root):
    replace_master(root, build_glb(3), restate=False)


@case
def malformed_glb_case(root):
    replace_master(root, build_glb(2, truncate=8))


@case
def external_buffer_case(root):
    replace_master(root, build_glb(2, external_uri=True))


@case
def compressed_extension_case(root):
    replace_master(root, build_glb(2, compressed=True))


@case
def strips_mode_case(root):
    replace_master(root, build_glb(2, mode=5))


@case
def hardlink_duplicate_case(root):
    lod1 = root / "vehicle_lod1.glb"
    lod1.unlink()
    os.link(str(root / MASTER), str(lod1))
    digest = sha((root / MASTER).read_bytes())

    def edit(manifest):
        for row in manifest["artifacts"]:
            if row.get("role") == "lod1":
                row["sha256"] = digest
                row["bytes"] = (root / MASTER).stat().st_size

    edit_manifest(root, edit)


@case
def traversal_name_case(root):
    edit_manifest(root, lambda m: m["artifacts"][0].update({"path": "../clean_master.glb"}))


@case
def missing_manifest_case(root):
    (root / "run_manifest.json").unlink()


@case
def symlinked_root_case(root):
    target = root.parent / (root.name + "__real")
    root.rename(target)
    try:
        os.symlink(str(target), str(root), target_is_directory=True)
    except OSError as exc:
        # Without symlink privileges the case cannot be built; record it as such
        # instead of quietly testing nothing.
        root.mkdir()
        (root / "UNBUILT").write_text("symlinks unavailable: %s" % exc)


@case
def unregistered_glb_case(root):
    (root / "sneaky.glb").write_bytes(build_glb(1))


def build():
    if ROOT.exists():
        shutil.rmtree(str(ROOT))
    ROOT.mkdir(parents=True)
    for name, mutate in CASES.items():
        target = ROOT / name
        shutil.copytree(str(PUBLICATION), str(target))
        mutate(target)
    return sorted(CASES)


def python_verdict(case):
    """Two Python checks, because the delivery contract needs both.

    `verify_lod0_evidence` answers "did the geometry and tier verify?";
    `verify_publication.build_payload` answers "may this directory be attested as
    a publication at all?" (manifest required, allow-list, identity, ...). The
    Rust delivery gate enforces both, so its expectation is the conjunction.
    """
    if (case / "UNBUILT").exists():
        return {"result": "UNBUILT", "tier": None, "publication": False}
    report = case / "processing_report.json"
    if not report.is_file():
        return {"result": "MISSING", "tier": None, "publication": False}
    outcome = lod0.verify(report, case)
    payload, refusal = gate.build_payload(report, case, attested_at="2026-11-30T00:00:00Z")
    return {"result": outcome["result"], "tier": outcome["tier"],
            "reason": outcome["reason"],
            "publication": payload is not None,
            "publication_reason": "" if refusal is None else "%s: %s" % refusal}


def rust_verdicts():
    env = dict(os.environ, NEXORA_R4S_CORPUS=str(ROOT))
    completed = subprocess.run(
        ["cargo", "test", "--lib", "--manifest-path", str(REPO / "src-tauri/Cargo.toml"),
         "r4s_tier_probe", "--", "--nocapture"],
        cwd=str(REPO), capture_output=True, text=True, timeout=900, env=env)
    path = ROOT / "rust-verdicts.json"
    if not path.is_file():
        print(completed.stdout[-3000:])
        print(completed.stderr[-3000:])
        raise SystemExit("the Rust probe produced no verdicts")
    return {row["case"]: row for row in json.loads(path.read_text())["cases"]}


def main():
    if not (PUBLICATION / "processing_report.json").is_file():
        print("SKIP  tier corpus: no real publication at %s" % PUBLICATION)
        return 0
    names = build()
    python = {name: python_verdict(ROOT / name) for name in names}
    rust = rust_verdicts()

    failures = []
    rows = []
    print("%-28s %-10s %-16s %-8s %s" % ("case", "python", "python tier", "rust", "verdict"))
    for name in names:
        py = python[name]
        rs = rust.get(name, {"rust_accepted": None, "rust_reason": "missing"})
        expected = (py["result"] == "VERIFIED" and py["tier"] == "ARTIFACT_BOUND"
                    and py["publication"])
        actual = bool(rs["rust_accepted"])
        if py["result"] == "UNBUILT":
            verdict = "not executed"
        elif expected == actual:
            verdict = "agrees"
        else:
            verdict = "DIVERGENCE"
            failures.append(name)
        rows.append({"case": name, "python": py, "expected_rust_accepted": expected,
                     "rust_accepted": actual, "rust_reason": rs["rust_reason"],
                     "agrees": verdict == "agrees"})
        print("%-28s %-10s %-16s %-8s %s" % (
            name, py["result"], str(py["tier"]), "accept" if actual else "refuse", verdict))
        if verdict == "DIVERGENCE":
            print("    rust:    %s" % rs["rust_reason"][:110])
            print("    python:  %s" % py.get("publication_reason", "")[:110])

    (ROOT / "results.json").write_text(json.dumps(rows, indent=1))
    executed = sum(1 for row in rows if row["python"]["result"] != "UNBUILT")
    if failures:
        print("\nFAIL  %d divergence(s) of %d executed cases: %s"
              % (len(failures), executed, ", ".join(failures)))
        return 1
    print("\ntier corpus: %d cases, %d executed, 0 divergences" % (len(rows), executed))
    return 0


if __name__ == "__main__":
    sys.exit(main())
