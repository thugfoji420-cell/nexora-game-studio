#!/usr/bin/env python3
"""Evidence-binding regressions - plain Python, no Blender required.

    python scripts/test_evidence_binding.py

Two groups:

1. ``nexora-degeneracy/1.0`` - the delivered-GLB reader is measured against
   synthetic files whose triangle areas are known exactly, on both sides of
   every threshold, including non-finite coordinates, node scale, optional UV
   channels and a reader/export round trip.
2. ``nexora-run-manifest/1.0`` - a valid run must be accepted and every
   adversarial mutation of source, artifacts, report, manifest or publication
   marker must be rejected with the stated reason.
3. The reader's material parity, UV preservation and one-verdict profile rules,
   including legacy evidence that carries none of the new fields.
"""

import json
import math
import os
import pathlib
import struct
import sys
import tempfile

REPO = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "src-tauri" / "blender"))

import nexora_evidence as ev
import nexora_lod_materials as lm  # noqa: E402
import nexora_lod_visual as lv  # noqa: E402

FAILURES = []
CHECKS = [0]
ROWS = []


def check(name, condition, detail=""):
    CHECKS[0] += 1
    if condition:
        ROWS.append(("PASS", name, detail))
    else:
        FAILURES.append((name, detail))
        ROWS.append(("FAIL", name, detail))


# ---------------------------------------------------------------------------
# Synthetic GLB fixture builder
# ---------------------------------------------------------------------------

def _triangle_vertices(area):
    """Right triangle with legs L on x/y, whose area is exactly L*L/2."""
    leg = math.sqrt(2.0 * area)
    return [(0.0, 0.0, 0.0), (leg, 0.0, 0.0), (0.0, leg, 0.0)]


def build_glb(triangles, *, scale=1.0, uv0=True, uv1=False, nan_index=None,
              node_name="Fixture", path=None, indexed=True, mode=4,
              index_pad=0, bad_index=None):
    """Write a minimal single-mesh GLB whose triangles have known areas."""
    positions = []
    uv0_rows = []
    uv1_rows = []
    indices = []
    for tri_index, area in enumerate(triangles):
        verts = _triangle_vertices(area)
        if nan_index == tri_index:
            verts[0] = (float("nan"), 0.0, 0.0)
        for vertex in verts:
            loop_index = len(positions)
            indices.append(loop_index)
            positions.append(vertex)
            uv0_rows.append(((loop_index % 7) * 0.1, (loop_index % 5) * 0.1))
            uv1_rows.append(((loop_index % 3) * 0.2, (loop_index % 4) * 0.2))

    binary = bytearray()
    views = []
    accessors = []

    def add_accessor(rows, type_name, component_type, fmt, components):
        view_index = len(views)
        offset = len(binary)
        for row in rows:
            binary.extend(struct.pack("<" + fmt * components, *row))
        while len(binary) % 4:
            binary.append(0)
        views.append({"buffer": 0, "byteOffset": offset,
                      "byteLength": len(binary) - offset})
        accessors.append({"bufferView": view_index, "componentType": component_type,
                          "count": len(rows), "type": type_name})

    add_accessor(positions, "VEC3", 5126, "f", 3)
    position_accessor = 0
    attributes = {"POSITION": position_accessor}
    if uv0:
        add_accessor(uv0_rows, "VEC2", 5126, "f", 2)
        attributes["TEXCOORD_0"] = len(accessors) - 1
    if uv1:
        add_accessor(uv1_rows, "VEC2", 5126, "f", 2)
        attributes["TEXCOORD_1"] = len(accessors) - 1
    indices = indices + [0] * index_pad
    if bad_index is not None and indices:
        indices[0] = bad_index
    primitive = {"attributes": attributes, "mode": mode}
    if indexed:
        add_accessor([(index,) for index in indices], "SCALAR", 5125, "I", 1)
        primitive["indices"] = len(accessors) - 1

    gltf = {
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"name": node_name, "mesh": 0, "scale": [scale, scale, scale]}],
        "meshes": [{"name": node_name + "Mesh", "primitives": [primitive]}],
        "buffers": [{"byteLength": len(binary)}],
        "bufferViews": views,
        "accessors": accessors,
    }
    json_bytes = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    while len(json_bytes) % 4:
        json_bytes += b" "
    while len(binary) % 4:
        binary.append(0)
    total = 12 + 8 + len(json_bytes) + 8 + len(binary)
    payload = struct.pack("<III", 0x46546C67, 2, total)
    payload += struct.pack("<II", len(json_bytes), 0x4E4F534A) + json_bytes
    payload += struct.pack("<II", len(binary), 0x004E4942) + bytes(binary)
    if path is not None:
        pathlib.Path(path).write_bytes(payload)
    return payload


# ---------------------------------------------------------------------------
# Group 1: degeneracy contract
# ---------------------------------------------------------------------------

def test_glb_triangle_semantics():
    """The reader counts triangles, not polygons, and refuses what it cannot count."""
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)

        indexed = root / "indexed.glb"
        build_glb([1e-4, 2e-4], path=indexed)
        measured = ev.measure_glb_degeneracy(indexed)
        check("indexed GLB: exported triangle count is counted from indices",
              measured["exported_triangle_count"] == 2, measured["exported_triangle_count"])
        check("indexed GLB: triangles and exported count agree",
              measured["triangles"] == measured["exported_triangle_count"], measured["triangles"])
        check("indexed GLB: primitive bookkeeping recorded",
              measured["primitives"] == 1 and measured["indexed_primitives"] == 1, measured)
        check("indexed GLB: UV channels recorded",
              measured["uv_channels"] == ["TEXCOORD_0"], measured["uv_channels"])

        plain = root / "non_indexed.glb"
        build_glb([1e-4], indexed=False, path=plain)
        measured_plain = ev.measure_glb_degeneracy(plain)
        check("non-indexed GLB: three positions are one triangle",
              measured_plain["triangles"] == 1, measured_plain["triangles"])
        check("non-indexed GLB: exported count matches the triangles",
              measured_plain["exported_triangle_count"] == 1,
              measured_plain["exported_triangle_count"])
        check("non-indexed GLB: no index accessor is invented",
              measured_plain["indexed_primitives"] == 0, measured_plain)
        check("non-indexed GLB: indexed primitives counted as zero",
              measured_plain["indexed_primitives"] == 0, measured_plain)

        bad_mode = root / "strip.glb"
        build_glb([1e-4], mode=5, path=bad_mode)
        try:
            ev.measure_glb_degeneracy(bad_mode)
            check("triangle strips are refused", False, "no error raised")
        except ev.GlbError as exc:
            check("triangle strips are refused", "mode" in str(exc), str(exc))

        malformed = root / "malformed.glb"
        build_glb([1e-4], index_pad=1, path=malformed)
        try:
            ev.measure_glb_degeneracy(malformed)
            check("a partial triangle is refused", False, "no error raised")
        except ev.GlbError as exc:
            check("a partial triangle is refused", "whole triangles" in str(exc), str(exc))

        out_of_range = root / "range.glb"
        build_glb([1e-4], bad_index=999, path=out_of_range)
        try:
            ev.measure_glb_degeneracy(out_of_range)
            check("an out-of-range index is refused", False, "no error raised")
        except ev.GlbError as exc:
            check("an out-of-range index is refused", "outside POSITION" in str(exc), str(exc))

        empty = root / "empty.glb"
        build_glb([], path=empty)
        measured_empty = ev.measure_glb_degeneracy(empty)
        check("an empty mesh measures zero triangles, not one",
              measured_empty["triangles"] == 0 and
              measured_empty["exported_triangle_count"] == 0, measured_empty)


def _hex(character="a"):
    return character * 64


def modern_report():
    """A complete, internally consistent modern report: the positive control."""
    digest = _hex("a")
    levels = {}
    for level, ratio, triangles in (("lod1", 0.5, 624824), ("lod2", 0.25, 312222)):
        levels[level] = {
            "faces_removed": 238 if level == "lod1" else 278,
            "faces_remaining": 0,
            "area_removed_fraction": 7.2e-7,
            "non_manifold_edges_before": 9668,
            "non_manifold_edges_after": 9648,
            "artifact": {
                "accepted": True,
                "problems": [],
                "below": {"below_1e-12": 0, "below_1e-9": 0, "below_1e-8": 0,
                          "below_1e-7": 140708},
                "triangles": triangles,
                "non_finite_triangles": 0,
                "ratio_actual": ratio,
                "ratio_requested": ratio,
                "materials": 15,
                "uv_channels": ["TEXCOORD_0", "TEXCOORD_1"],
                "sha256": _hex("b"),
            },
        }
    rows = {}
    for role, name, count in (("master", "clean_master.glb", 1250146),
                              ("lod1", "vehicle_lod1.glb", 624824),
                              ("lod2", "vehicle_lod2.glb", 312222),
                              ("collider", "clean_collider.glb", 102)):
        rows[role] = {"artifact": name, "blender_triangles": count,
                      "exported_triangles": count, "delta": 0, "reconciled": True}
    artifacts = {}
    for name, count in (("clean_master.glb", 1250146), ("vehicle_lod1.glb", 624824),
                        ("vehicle_lod2.glb", 312222), ("clean_collider.glb", 102)):
        artifacts[name] = {"triangles": count, "below": {"below_1e-8": 0},
                           "non_finite_triangles": 0}
    state = {}
    for index, name in enumerate(("clean_master.glb", "vehicle_lod1.glb",
                                  "vehicle_lod2.glb", "clean_collider.glb")):
        state[name] = {"exists": True, "sha256": _hex("c"), "bytes": 1000 + index}
    state["ao.png"] = {"exists": True, "sha256": _hex("d"), "bytes": 666269}
    return {
        "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
        "schema": {"producer_report": "nexora-producer-report/1.2.0"},
        "final_status": "READY_FOR_REVIEW",
        "exit": {"code": 0, "reasons": []},
        "stages": {
            "lightmap_uvs": {"stats": {"packing": {
                "accepted": True, "reasons": [], "island_count": 12151,
                "object_count": 49, "instances": 49, "faces": 1250146,
                "loops": 3750438, "strategy": "global_shelf",
                "objects": [{"object": "Mesh_%02d" % index} for index in range(49)],
                "min_coverage": 0.2919, "min_coverage_required": 0.25,
                "resolution": 1024, "padding_texels": 2.0,
                "min_gap_at_least_texels": 2.0, "overlap_texels": 0,
                "degenerate_islands": 0,
            }}},
            "shipped_lightmap": {"evidence": {
                "measured": True, "accepted": True, "reasons": [],
                "sha256": _hex("e"), "bytes": 57956440,
                "min_gap_at_least_texels": 2.0, "overlap_texels": 0,
                "channel": "UVMap.001",
            }},
            "final_topology": {"packed": {"digest": digest},
                               "at_export": {"digest": digest},
                               "unchanged": True},
            "lod_generation": {"stats": {"lod_cleanup": {
                "accepted": True, "problems": [], "threshold": 1e-8,
                "levels": levels,
            }}},
            "atlas_gate": {"state": {
                "state": "UV1_VERIFIED",
                "topology_digest": digest,
                "checks": {"shipped_atlas_measured": True,
                           "shipped_atlas_accepted": True,
                           "measured_from_the_exported_file": True,
                           "gutter_floor_met": True,
                           "overlap_free": True,
                           "topology_bound": True,
                           "exported_file_unchanged": True},
            }},
            "ao_bake": {"stats": {
                "attempted": True, "baked": True, "saved_sha256": _hex("d"),
                "uv_layer_verified": True, "albedo_unchanged": True,
                "reload_verified": True,
                "ordering": {"baked_after_export": True,
                             "gate_state": "UV1_VERIFIED",
                             "topology_digest": digest},
            }},
            "validate": {"validation": {"master_exists": True}},
        },
        "geometry_accounting": {"reconciled": True, "problems": [], "rows": rows},
        "triangle_counts": {"pre_clean": 1498828, "post_clean": 1250146, "lod0": "master"},
        "delivered_geometry": {"problems": [], "artifacts": artifacts},
        "deliverables": {"required": ["clean_master.glb", "vehicle_lod1.glb",
                                      "vehicle_lod2.glb", "clean_collider.glb"],
                         "ao_required": True, "state": state},
        "degeneracy": {"delivered": {"problems": []}},
    }


def ao_configuration():
    """A complete provenance record, shaped exactly like the producer's."""
    return {
        "schema": "nexora-ao-config/1.0",
        "processor": "nexora-mesh-processor/1.5.0",
        "run_id": "run-1",
        "blender": {"version": "5.2.0 LTS", "build_hash": "fbe6228777e7"},
        "engine": {"bake_type": "AO", "render_engine": "CYCLES", "device": "CPU",
                   "use_denoising": True, "denoiser": "OPENIMAGEDENOISE"},
        "sampling": {"samples": 48, "adaptive_sampling": True,
                     "adaptive_threshold": 0.01, "seed": 0},
        "ao": {"distance": 10.0, "distance_source": "pipeline", "factor": 1.0,
               "margin": 8, "margin_type": "EXTEND", "use_clear": True,
               "pass_filter": ["COLOR"], "world": "Nexora_AO_World"},
        "image": {"name": "Nexora_AO", "width": 1024, "height": 1024,
                  "color_space": "sRGB", "float_buffer": False, "format": "PNG",
                  "depth": "8", "alpha": True},
        "uv": {"channel": "lightmap", "coverage": 0.2919, "verified": True},
        "geometry": {"source": "exported_glb", "master_sha256": _hex("c"),
                     "master_bytes": 1000, "topology_digest": _hex("a"),
                     "objects_included": ["Bishop_B1", "Board"], "objects_included_count": 2,
                     "objects_excluded": [], "hidden_from_render": [],
                     "hidden_from_viewport": [], "coordinate_space": "world",
                     "object_scale_applied": True},
        "ordering": {"baked_after_uv1_gate": True, "gate_state": "UV1_VERIFIED",
                     "gate_policy": "nexora-atlas-gate/1.0",
                     "gate_topology_digest": _hex("a")},
        "execution": {"started_at": "2026-01-01T00:00:00Z",
                      "finished_at": "2026-01-01T00:00:30Z", "seconds": 30.0,
                      "script": "src-tauri/blender/nexora_mesh_processor.py",
                      "used_exported_glb": True},
        "output": {"image_sha256": _hex("d"), "bytes": 666269},
    }


def lod_visual_evidence():
    """A complete visual-gate record, shaped exactly like the module's output."""
    views = list(lv.SCORED_VIEWS) + list(lv.INSPECTION_VIEWS)
    level = {
        "views": {view: {"iou": 0.9999, "ssim": 0.9990, "lost_fraction": 0.00016,
                         "boundary_p95": 0.5, "lost_components": 0, "new_holes": 0,
                         "image": "%s.png" % view} for view in views},
        "aggregate": {"mean_iou": 0.99994, "min_iou": 0.99976, "min_ssim": 0.9992,
                      "max_lost_fraction": 0.00016, "max_boundary_p95": 0.0,
                      "max_lost_components": 0, "max_new_holes": 0,
                      "scored_views": list(lv.SCORED_VIEWS),
                      "inspection_views": list(lv.INSPECTION_VIEWS),
                      "inspection_min_iou": 0.9990},
        "result": "PASS",
    }
    return {
        "schema": lv.EVIDENCE_SCHEMA,
        "rig_version": lv.RIG_VERSION,
        "threshold_profile": lv.THRESHOLD_PROFILE,
        "threshold_basis": lv.THRESHOLD_BASIS,
        "thresholds": dict(lv.THRESHOLDS),
        "render": dict(lv.RENDER_CONFIG, config_digest=lv.render_config_digest(),
                       resolution=512, frame=[[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]]),
        "sources": {"clean_master.glb": {"sha256": _hex("c"), "bytes": 1000},
                    "vehicle_lod1.glb": {"sha256": _hex("c"), "bytes": 1001},
                    "vehicle_lod2.glb": {"sha256": _hex("c"), "bytes": 1002}},
        "levels": {"lod1": level, "lod2": json.loads(json.dumps(level))},
        "diagnostics": {"directory": "C:/Temp/nexora_lod_visual/out",
                        "images": {("lod1_silhouette_%d.png" % index): _hex("a")
                                   for index in range(10)},
                        "inside_published_run": False},
        "published_dir": "C:/Temp/nexora-run/out",
        "result": "PASS",
    }


def test_lod_visual_gate():
    """The visual gate's evidence must be complete, bound and honest."""
    def report():
        return modern_report_v2()

    check("lod visual: the positive control passes",
          ev.report_evidence_problems(report()) == [],
          ev.report_evidence_problems(report()))
    check("lod visual: the record itself validates",
          lv.visual_evidence_problems(lod_visual_evidence(), {}, {}) == [],
          lv.visual_evidence_problems(lod_visual_evidence(), {}, {}))

    def expect(name, mutate, needle, use_report=True):
        value = report() if use_report else lod_visual_evidence()
        if use_report:
            mutate(value["stages"]["lod_visual"]["stats"])
            problems = ev.report_evidence_problems(value)
        else:
            mutate(value)
            problems = lv.visual_evidence_problems(value, {}, {})
        check(name, any(needle in text for text in problems), problems[:3])

    expect("lod visual: a failing gate result is refused",
           lambda visual: visual.__setitem__("result", "FAIL"),
           "the LOD visual gate result is")
    expect("lod visual: a per-camera failure is caught behind a good average",
           lambda visual: visual["levels"]["lod2"]["views"]["left"].__setitem__(
               "iou", 0.9900),
           "camera below the silhouette floor")
    expect("lod visual: a missing camera is refused",
           lambda visual: visual["levels"]["lod1"]["views"].pop("top"),
           "no measurement for the full camera set")
    expect("lod visual: a foreign rig version is refused",
           lambda visual: visual.__setitem__("rig_version", "nexora-lod-visual-rig/9.9"),
           "unsupported LOD visual rig", use_report=False)
    expect("lod visual: a foreign threshold profile is refused",
           lambda visual: visual.__setitem__("threshold_profile", "unknown/1.0"),
           "unsupported LOD visual threshold profile", use_report=False)
    expect("lod visual: a changed render configuration is refused",
           lambda visual: visual["render"].__setitem__("config_digest", _hex("f")),
           "not the one this rig version defines", use_report=False)
    expect("lod visual: a render of another file is refused",
           lambda visual: visual["sources"]["vehicle_lod1.glb"].__setitem__(
               "sha256", _hex("f")),
           "rendered from a different file", use_report=True)
    expect("lod visual: a missing metric is refused",
           lambda visual: visual["levels"]["lod1"]["views"]["front"].pop("iou"),
           "iou is not a number", use_report=False)
    expect("lod visual: a non-finite metric is refused",
           lambda visual: visual["levels"]["lod1"]["views"]["front"].__setitem__(
               "ssim", float("nan")),
           "not finite", use_report=False)
    expect("lod visual: a negative component count is refused",
           lambda visual: visual["levels"]["lod2"]["views"]["rear"].__setitem__(
               "lost_components", -1),
           "not a non-negative count", use_report=False)
    expect("lod visual: a new hole is refused",
           lambda visual: visual["levels"]["lod2"]["views"]["front"].__setitem__(
               "new_holes", 2),
           "opened 2 new hole(s)")
    expect("lod visual: diagnostics inside the published run are refused",
           lambda visual: visual.__setitem__("published_dir",
                                             "C:/Temp/nexora_lod_visual/out"),
           "written inside the published run directory", use_report=False)
    expect("lod visual: missing diagnostic digests are refused",
           lambda visual: visual["diagnostics"].__setitem__("images", {}),
           "records no diagnostic image digests", use_report=False)

    no_visual = modern_report_v2()
    no_visual["stages"].pop("lod_visual")
    check("lod visual: a 1.5 report without the stage is refused",
          any("no LOD visual-gate evidence" in text for text in
              ev.report_evidence_problems(no_visual)),
          ev.report_evidence_problems(no_visual)[:3])
    failed_stage = modern_report_v2()
    failed_stage["stages"]["lod_visual"]["status"] = "failed"
    check("lod visual: a stage that did not complete is refused even with stats",
          any("not completed" in text for text in
              ev.report_evidence_problems(failed_stage)),
          ev.report_evidence_problems(failed_stage)[:3])


def modern_report_v2():
    """The 1.5 contract: the 1.4 evidence plus AO configuration provenance."""
    report = modern_report()
    report["run"] = {"run_id": "run-1"}
    report["pipeline"]["processor"] = "nexora-mesh-processor/1.5.0"
    config = ao_configuration()
    report["stages"]["ao_bake"]["stats"]["configuration"] = config
    report["stages"]["ao_bake"]["stats"]["configuration_digest"] = (
        ev.hashlib.sha256(ev.canonical_json_bytes(config)).hexdigest())
    report["stages"]["lod_visual"] = {"status": "completed",
                                      "stats": lod_visual_evidence()}
    return report


def test_ao_provenance_gate():
    """A 1.5 report must carry a complete, bound AO configuration record."""
    check("ao provenance: the positive control passes",
          ev.report_evidence_problems(modern_report_v2()) == [],
          ev.report_evidence_problems(modern_report_v2()))

    def expect(name, mutate, needle):
        report = modern_report_v2()
        stats = report["stages"]["ao_bake"]["stats"]
        mutate(report, stats)
        problems = ev.report_evidence_problems(report)
        check(name, any(needle in text for text in problems), problems[:3])

    expect("ao provenance: a missing record is refused",
           lambda r, s: s.pop("configuration"),
           "no configuration provenance")
    expect("ao provenance: an unsupported schema is refused",
           lambda r, s: s["configuration"].__setitem__("schema", "nexora-ao-config/9.9"),
           "unsupported AO configuration schema")
    expect("ao provenance: a digest that does not describe the record is refused",
           lambda r, s: s["configuration"]["ao"].__setitem__("margin", 3),
           "digest does not match")
    expect("ao provenance: a record from another run is refused",
           lambda r, s: s["configuration"].__setitem__("run_id", "run-2"),
           "belongs to run")
    expect("ao provenance: a different master digest is refused",
           lambda r, s: s["configuration"]["geometry"].__setitem__(
               "master_sha256", _hex("f")),
           "different clean_master.glb")
    expect("ao provenance: a different master size is refused",
           lambda r, s: s["configuration"]["geometry"].__setitem__("master_bytes", 999),
           "master size")
    expect("ao provenance: a different topology is refused",
           lambda r, s: s["configuration"]["geometry"].__setitem__(
               "topology_digest", _hex("f")),
           "different topology")
    expect("ao provenance: a record with no sample count is refused",
           lambda r, s: s["configuration"]["sampling"].__setitem__("samples", 0),
           "wo.sampling.samples" if False else "samples")
    expect("ao provenance: a record with no AO distance is refused",
           lambda r, s: s["configuration"]["ao"].__setitem__("distance", "UNKNOWN"),
           "ao.distance")
    expect("ao provenance: a record with no margin type is refused",
           lambda r, s: s["configuration"]["ao"].__setitem__("margin_type", ""),
           "margin type")
    expect("ao provenance: a record naming a different image is refused",
           lambda r, s: s["configuration"]["output"].__setitem__(
               "image_sha256", _hex("e")),
           "different image")
    expect("ao provenance: a bake that did not use the exported file is refused",
           lambda r, s: s["configuration"]["geometry"].__setitem__("source", "in_memory"),
           "did not run against the exported file")
    expect("ao provenance: a bake before the UV1 gate is refused",
           lambda r, s: s["configuration"]["ordering"].__setitem__(
               "baked_after_uv1_gate", False),
           "after the UV1 gate")
    expect("ao provenance: a record with no objects is refused",
           lambda r, s: s["configuration"]["geometry"].__setitem__(
               "objects_included", []),
           "names no baked objects")

    v1 = modern_report()
    check("ao provenance: the 1.4 contract does not require the record",
          ev.report_evidence_problems(v1) == [],
          ev.report_evidence_problems(v1))


def test_report_evidence_gate():
    """A modern report must carry complete, typed, consistent evidence."""
    check("evidence gate: the positive control passes",
          ev.report_evidence_problems(modern_report()) == [],
          ev.report_evidence_problems(modern_report()))

    def expect(name, mutate, needle):
        report = modern_report()
        mutate(report)
        problems = ev.report_evidence_problems(report)
        hit = any(needle in text for text in problems)
        check(name, hit, problems[:3])

    expect("evidence gate: unknown processor version is refused",
           lambda r: r["pipeline"].__setitem__("processor", "something-else/9.9.9"),
           "supported processor version")
    expect("evidence gate: an unsupported future series is refused",
           lambda r: r["pipeline"].__setitem__("processor", "nexora-mesh-processor/2.0.0"),
           "unsupported processor evidence series")
    expect("evidence gate: an unknown producer-report schema is refused",  # message names the required schema
           lambda r: r["schema"].__setitem__("producer_report", "nexora-producer-report/9.9.9"),
           "must carry report schema")
    expect("evidence gate: a FAILED status is refused",
           lambda r: r.__setitem__("final_status", "FAILED"),
           "publishable status")
    expect("evidence gate: a nonzero exit code is refused",
           lambda r: r["exit"].__setitem__("code", 1),
           "nonzero exit code")
    expect("evidence gate: exit reasons with success are refused",
           lambda r: r["exit"].__setitem__("reasons", ["triangulation failed"]),
           "exit reasons")
    expect("evidence gate: a missing stage is refused",
           lambda r: r["stages"].pop("ao_bake"),
           "omits required stage evidence")
    expect("evidence gate: packing.accepted must be a real true",
           lambda r: r["stages"]["lightmap_uvs"]["stats"]["packing"].__setitem__(
               "accepted", "true"),
           "packing.accepted")
    expect("evidence gate: a sub-floor packing padding is refused",
           lambda r: r["stages"]["lightmap_uvs"]["stats"]["packing"].__setitem__(
               "padding_texels", 1.0),
           "below the 2.0 floor")
    expect("evidence gate: a sub-floor packing gutter is refused",
           lambda r: r["stages"]["lightmap_uvs"]["stats"]["packing"].__setitem__(
               "min_gap_at_least_texels", 1.5),
           "packing gutter is below")
    expect("evidence gate: a negative count is refused",
           lambda r: r["stages"]["lightmap_uvs"]["stats"]["packing"].__setitem__(
               "faces", -1),
           "negative")
    expect("evidence gate: a boolean posing as a count is refused",
           lambda r: r["stages"]["lightmap_uvs"]["stats"]["packing"].__setitem__(
               "island_count", True),
           "not an integer")
    expect("evidence gate: an unmeasured shipped atlas is refused",
           lambda r: r["stages"]["shipped_lightmap"]["evidence"].__setitem__(
               "measured", False),
           "shipped_lightmap.measured")
    expect("evidence gate: an unbound shipped atlas is refused",
           lambda r: r["stages"]["shipped_lightmap"]["evidence"].__setitem__(
               "sha256", None),
           "not bound to a file digest")
    expect("evidence gate: an overlapping shipped atlas is refused",
           lambda r: r["stages"]["shipped_lightmap"]["evidence"].__setitem__(
               "overlap_texels", 12),
           "overlaps")
    expect("evidence gate: a stale topology is refused",
           lambda r: r["stages"]["final_topology"]["at_export"].__setitem__(
               "digest", _hex("f")),
           "changed after the lightmap atlas was packed")
    expect("evidence gate: a LOD that ships degeneracy is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]
           ["lod2"]["artifact"]["below"].__setitem__("below_1e-8", 278),
           "lod2 ships 278")
    expect("evidence gate: a LOD artifact that is not accepted is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]
           ["lod1"]["artifact"].__setitem__("accepted", "yes"),
           "lod1.artifact.accepted")
    expect("evidence gate: a surviving LOD sliver is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]
           ["lod1"].__setitem__("faces_remaining", 3),
           "still holds")
    expect("evidence gate: an impossible LOD ratio is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]
           ["lod1"]["artifact"].__setitem__("ratio_actual", 0.95),
           "outside the")
    expect("evidence gate: a missing LOD level is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"].pop(
               "lod2"),
           "lod2 carries no repair evidence")
    expect("evidence gate: an unverified AO gate is refused",
           lambda r: r["stages"]["atlas_gate"]["state"].__setitem__(
               "state", "UV1_UNVERIFIED"),
           "AO gate is not verified")
    expect("evidence gate: a failed gate check is refused",
           lambda r: r["stages"]["atlas_gate"]["state"]["checks"].__setitem__(
               "exported_file_unchanged", False),
           "failed checks")
    expect("evidence gate: AO baked before export is refused",
           lambda r: r["stages"]["ao_bake"]["stats"]["ordering"].__setitem__(
               "baked_after_export", False),
           "after export")
    expect("evidence gate: AO bound to another topology is refused",
           lambda r: r["stages"]["ao_bake"]["stats"]["ordering"].__setitem__(
               "topology_digest", _hex("f")),
           "different topology")
    expect("evidence gate: a required AO that was not baked is refused",
           lambda r: r["stages"]["ao_bake"]["stats"].__setitem__("baked", False),
           "requires an AO artifact")
    expect("evidence gate: ao.png that is not the baked file is refused",
           lambda r: r["deliverables"]["state"]["ao.png"].__setitem__(
               "sha256", _hex("e")),
           "not the file the bake wrote")
    expect("evidence gate: an unreconciled triangle count is refused",
           lambda r: r["geometry_accounting"]["rows"]["master"].__setitem__("delta", 5),
           "delta is not zero")
    expect("evidence gate: a missing reconciliation row is refused",
           lambda r: r["geometry_accounting"]["rows"].pop("collider"),
           "omits collider")
    expect("evidence gate: a Blender/GLB count mismatch is refused",
           lambda r: r["geometry_accounting"]["rows"]["lod1"].__setitem__(
               "exported_triangles", 620000),
           "the exported primitives hold")
    expect("evidence gate: delivered degeneracy is refused",
           lambda r: r["delivered_geometry"]["artifacts"]["vehicle_lod1.glb"][
               "below"].__setitem__("below_1e-8", 3),
           "vehicle_lod1.glb ships 3")
    # Non-finite geometry: Rust has always refused a delivered artifact that
    # ships one, while the reconciliation leaves those triangles out of its
    # denominator. The Python gate checked the type but not the value.
    expect("evidence gate: a delivered non-finite triangle is refused",
           lambda r: r["delivered_geometry"]["artifacts"]["clean_master.glb"].__setitem__(
               "non_finite_triangles", 2),
           "ships 2 non-finite")
    expect("evidence gate: a LOD artifact that ships non-finite triangles is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]
           ["lod1"]["artifact"].__setitem__("non_finite_triangles", 1),
           "ships 1 non-finite")
    expect("evidence gate: a delivered count contradicting the reconciliation is refused",
           lambda r: r["delivered_geometry"]["artifacts"]["vehicle_lod2.glb"].__setitem__(
               "triangles", 300000),
           "the reconciliation row 312222")
    expect("evidence gate: a LOD count contradicting the delivered measurement is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]
           ["lod2"]["artifact"].__setitem__("triangles", 1),
           "the delivered measurement counts 312222")
    # The score describes the scene the pipeline measured, so that count is
    # evidence: a report claiming a smaller post-clean scene is describing
    # something that is not the master it ships.
    expect("evidence gate: a post_clean count below the master is refused",
           lambda r: r["triangle_counts"].__setitem__("post_clean", 312222),
           "the validated master")
    expect("evidence gate: a missing post_clean count is refused",
           lambda r: r["triangle_counts"].pop("post_clean"),
           "triangle_counts.post_clean")
    expect("evidence gate: a null post_clean count is refused",
           lambda r: r["triangle_counts"].__setitem__("post_clean", None),
           "triangle_counts.post_clean")
    # Stage 9 review: measurements that a permissive verifier would read as zero
    # must be refused by both languages, not defaulted.
    expect("review: a LOD level without a remaining-face count is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]
                       ["levels"]["lod1"].pop("faces_remaining"),
           "faces_remaining")
    expect("review: a LOD artifact without a sub-threshold count is refused",
           lambda r: r["stages"]["lod_generation"]["stats"]["lod_cleanup"]
                       ["levels"]["lod2"]["artifact"].pop("below"),
           "below_1e-8")
    expect("review: a current series without its schema block is refused",
           lambda r: r.pop("schema"),
           "must carry report schema")
    expect("review: a current series with an empty schema block is refused",
           lambda r: r.__setitem__("schema", {}),
           "must carry report schema")
    expect("review: an older series cannot claim a newer document schema",
           lambda r: (r["pipeline"].__setitem__("processor", "nexora-mesh-processor/1.5.0"),
                      r.__setitem__("schema", {"producer_report":
                                               "nexora-producer-report/1.3.0"})),
           "must carry report schema nexora-producer-report/1.2.0")
    expect("evidence gate: a shrunken required-deliverable set is refused",
           lambda r: r["deliverables"].__setitem__(
               "required", ["clean_master.glb"]),
           "required deliverable set")

    legacy = modern_report()
    legacy["pipeline"]["processor"] = "nexora-mesh-processor/1.3.0"
    check("evidence gate: a legacy bound run is not retroactively failed",
          ev.report_evidence_problems(legacy) == [],
          ev.report_evidence_problems(legacy))

    manifest_rows = [{"path": name, "sha256": _hex("c"),
                      "bytes": 1000 + index}
                     for index, name in enumerate(("clean_master.glb", "vehicle_lod1.glb",
                                                   "vehicle_lod2.glb", "clean_collider.glb"))]
    manifest_rows.append({"path": "ao.png", "sha256": _hex("d"), "bytes": 666269})
    check("evidence gate: report and manifest deliverable rows agree",
          ev._deliverable_binding_problems(modern_report(), manifest_rows) == [],
          ev._deliverable_binding_problems(modern_report(), manifest_rows))
    mismatched = modern_report()
    mismatched["deliverables"]["state"]["clean_master.glb"]["sha256"] = _hex("f")
    check("evidence gate: a report/manifest deliverable digest mismatch is refused",
          any("differs from the manifest" in text for text in
              ev._deliverable_binding_problems(mismatched, manifest_rows)),
          ev._deliverable_binding_problems(mismatched, manifest_rows))
    unregistered = modern_report()
    check("evidence gate: a deliverable the manifest omits is refused",
          any("does not register it" in text for text in
              ev._deliverable_binding_problems(unregistered, [])),
          ev._deliverable_binding_problems(unregistered, []))


def _binding(state, rows):
    """Call the production binding check on a minimal report body."""
    return ev._deliverable_binding_problems({"deliverables": {"state": state}}, rows)


def _file_row(root, name):
    path = pathlib.Path(root) / name
    return {"exists": True, "sha256": ev.file_sha256(path),
            "bytes": path.stat().st_size}


def _rebind(root, report_path, report, manifest):
    """Rewrite this fixture's report and re-bind it in its manifest."""
    payload = ev.canonical_json_bytes(report)
    _write(report_path, payload)
    manifest["report"]["sha256"] = ev.hashlib.sha256(payload).hexdigest()
    manifest["report"]["bytes"] = len(payload)
    rewrite_manifest(root, manifest)
    return payload


def test_deliverable_binding_contract():
    """The report/manifest binding rule, on the production validator.

    The processor records every declared deliverable with an ``exists`` flag,
    while the manifest registers only files that exist. Binding must follow the
    flag without relaxing the digest and size agreement for anything the report
    claims to have written.
    """
    digest = _hex("c")
    master = {"exists": True, "sha256": digest, "bytes": 1000}
    row = {"path": "clean_master.glb", "sha256": digest, "bytes": 1000}
    absent = {"path": "ao.png", "exists": False, "sha256": None, "bytes": 0,
              "mtime": None}

    check("binding: an absent optional deliverable needs no manifest row",
          _binding({"ao.png": absent}, []) == [], _binding({"ao.png": absent}, []))
    check("binding: a present deliverable with a matching row is accepted",
          _binding({"clean_master.glb": master}, [row]) == [],
          _binding({"clean_master.glb": master}, [row]))
    check("binding: a present deliverable the manifest omits is refused",
          any("does not register it" in text
              for text in _binding({"clean_master.glb": master}, [])),
          _binding({"clean_master.glb": master}, []))
    check("binding: a wrong digest is refused",
          any("digest differs" in text for text in
              _binding({"clean_master.glb": master}, [dict(row, sha256=_hex("f"))])),
          _binding({"clean_master.glb": master}, [dict(row, sha256=_hex("f"))]))
    check("binding: a wrong size is refused",
          any("size differs" in text for text in
              _binding({"clean_master.glb": master}, [dict(row, bytes=999)])),
          _binding({"clean_master.glb": master}, [dict(row, bytes=999)]))

    # Ambiguity is never "absent".
    for label, claim in (("missing", {"sha256": digest, "bytes": 1000}),
                         ("null", {"exists": None, "sha256": digest, "bytes": 1000}),
                         ("string", {"exists": "false", "sha256": digest,
                                     "bytes": 1000}),
                         ("integer", {"exists": 0, "sha256": digest, "bytes": 1000})):
        problems = _binding({"clean_master.glb": claim}, [])
        check("binding: an %s exists field is refused, not read as absent" % label,
              any("no boolean 'exists'" in text for text in problems), problems)

    check("binding: a claim of existence without a digest is refused",
          any("without a digest" in text for text in
              _binding({"clean_master.glb": {"exists": True, "bytes": 1000}}, [row])),
          _binding({"clean_master.glb": {"exists": True, "bytes": 1000}}, [row]))
    check("binding: a claim of existence without a size is refused",
          any("without a size" in text for text in
              _binding({"clean_master.glb": {"exists": True, "sha256": digest}}, [row])),
          _binding({"clean_master.glb": {"exists": True, "sha256": digest}}, [row]))
    check("binding: a deliverable row that is not an object is refused",
          any("is not an object" in text
              for text in _binding({"clean_master.glb": "present"}, [])),
          _binding({"clean_master.glb": "present"}, []))

    lod1 = {"exists": True, "sha256": _hex("1"), "bytes": 500}
    lod1_row = {"path": "vehicle_lod1.glb", "sha256": _hex("1"), "bytes": 500}
    mixed = {"clean_master.glb": master, "ao.png": absent, "vehicle_lod1.glb": lod1}
    check("binding: a mixture of present and absent outputs is accepted",
          _binding(mixed, [row, lod1_row]) == [], _binding(mixed, [row, lod1_row]))
    contradiction = _binding({"ao.png": absent},
                             [{"path": "ao.png", "sha256": _hex("e"), "bytes": 10}])
    check("binding: an absent row the manifest registers is refused",
          any("does not exist" in text for text in contradiction), contradiction)
    stray = _binding({"clean_master.glb": master},
                     [row, {"path": "ao.png", "sha256": _hex("e"), "bytes": 10}])
    check("binding: a manifest row with no report row is refused",
          any("no deliverable row" in text for text in stray), stray)

    # The wiring: the production validator must reach the same decision on a real
    # published directory and a real report file.
    scratch, root, report_path, report_bytes, _published = fresh_run("run-binding")
    try:
        manifest = load_manifest(root)
        report = json.loads(report_bytes.decode("utf-8"))
        state = {"ao.png": dict(absent)}
        for name in ("clean_master.glb", "vehicle_lod1.glb", "vehicle_lod2.glb",
                     "clean_collider.glb"):
            state[name] = _file_row(root, name)
        report["deliverables"] = {"state": state}
        (root / "ao.png").unlink()
        manifest["artifacts"] = [artifact for artifact in manifest["artifacts"]
                                 if artifact.get("path") != "ao.png"]
        payload = _rebind(root, report_path, report, manifest)
        problems = ev.validate_manifest(load_manifest(root), root, report_bytes=payload)
        check("binding: a published run without its optional AO map verifies",
              problems == [], problems)
        report["deliverables"]["state"]["ao.png"] = {
            "exists": True, "sha256": _hex("d"), "bytes": 666269}
        payload = _rebind(root, report_path, report, manifest)
        problems = ev.validate_manifest(load_manifest(root), root, report_bytes=payload)
        check("binding: validate_manifest refuses an AO row the manifest omits",
              any("does not register it" in text for text in problems), problems)
    finally:
        scratch.cleanup()


def _packing_report(strategy="global_shelf", instances=49, object_count=49,
                    faces=1250146, loops=None, island_count=12151):
    """A report whose packing block is complete and self-consistent.

    Both producer paths are represented. ``global_shelf`` is what
    ``stage_global_lightmap_uvs`` writes when the scene holds several instances;
    ``per_object`` is what ``stage_lightmap_uvs`` writes for the single object it
    handles. The four numbers below are the delivered 1.4.0 run's own values.
    """
    report = modern_report()
    report["run"] = {"run_id": "run-1"}
    report["stages"]["lightmap_uvs"]["stats"]["packing"].update({
        "strategy": strategy,
        "instances": instances,
        "object_count": object_count,
        "faces": faces,
        "loops": (faces * 3 if loops is None else loops),
        "island_count": island_count,
        "objects": [{"object": "Mesh_%02d" % index} for index in range(instances)],
    })
    return report


def test_packing_evidence():
    """A packing block must state what it packed, and the numbers must add up.

    Stage 6 shipped a producer whose single-object block omitted
    ``object_count``, ``instances``, ``loops`` and ``faces``: a 12-face atlas and
    a 1.25M-face atlas published identical evidence, and the gate could not tell
    them apart. These regressions pin both paths and fail if any of the five
    fields goes missing, turns into the wrong type, or stops agreeing with the
    others.
    """
    COUNT_KEYS = ("object_count", "instances", "loops", "faces", "island_count")

    def found(report):
        return ev.report_evidence_problems(report)

    def expect(name, mutate, needle, base=None):
        report = (base or _packing_report)()
        mutate(report["stages"]["lightmap_uvs"]["stats"]["packing"], report)
        problems = found(report)
        check(name, any(needle in text for text in problems), problems[:4])

    def per_object():
        return _packing_report(strategy="per_object", instances=1, object_count=1,
                               faces=12, island_count=1)

    # --- positive controls -------------------------------------------------
    check("packing: the multi-object control passes", found(_packing_report()) == [],
          found(_packing_report())[:4])
    check("packing: the single-object control passes", found(per_object()) == [],
          found(per_object())[:4])
    check("packing: the single-object control reports exactly one instance",
          per_object()["stages"]["lightmap_uvs"]["stats"]["packing"]["instances"] == 1
          and found(per_object()) == [], found(per_object())[:4])

    # --- the exact Stage 6 defect: the field is simply absent ---------------
    for key in COUNT_KEYS:
        expect("packing: a block without %s is refused (Stage 6 defect)" % key,
               lambda block, report, key=key: block.pop(key),
               "packing.%s" % key, per_object)
        expect("packing: a multi-object block without %s is refused" % key,
               lambda block, report, key=key: block.pop(key), "packing.%s" % key)
    expect("packing: a block without a strategy is refused",
           lambda block, report: block.pop("strategy"), "strategy")
    expect("packing: a block that does not enumerate its objects is refused",
           lambda block, report: block.pop("objects"), "enumerate")
    expect("packing: object rows that are not a list are refused",
           lambda block, report: block.__setitem__("objects", {"object": "Board"}),
           "enumerate")

    # --- null and wrong-typed values, for every count ----------------------
    for key in COUNT_KEYS:
        for bad, needle in ((None, "not an integer"), ("49", "not an integer"),
                            (49.0, "not an integer"), (True, "not an integer"),
                            (-1, "negative")):
            expect("packing: %r as %s is refused" % (bad, key),
                   lambda block, report, key=key, bad=bad: block.__setitem__(key, bad),
                   needle)

    # --- inconsistent and fabricated values --------------------------------
    expect("packing: more packed objects than instances is refused",
           lambda block, report: block.__setitem__("object_count", 50),
           "packed object(s)")
    expect("packing: fewer than three loops per face is refused",
           lambda block, report: block.__setitem__("loops", 3 * block["faces"] - 1),
           "three loops per face")
    expect("packing: object rows that miss an instance are refused",
           lambda block, report: block.__setitem__("objects", block["objects"][:2]),
           "object row(s)")
    expect("packing: an unknown strategy is refused",
           lambda block, report: block.__setitem__("strategy", "shelf_pack"),
           "not one of")
    expect("packing: a null strategy is refused",
           lambda block, report: block.__setitem__("strategy", None), "not one of")
    expect("packing: a fabricated instance count is refused",
           lambda block, report: block.__setitem__("instances", 0),
           "below its minimum")
    expect("packing: a block that keeps accepted while dropping its counts is refused",
           lambda block, report: [block.pop(key) for key in COUNT_KEYS],
           "packing.object_count")

    # --- publication binding ----------------------------------------------
    # `publish_run` validates the manifest, and manifest validation reads the
    # bound report through this same gate, so an incomplete packing block is
    # refused before the commit marker exists.
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)

        def manifest_for(body):
            raw = ev.canonical_json_bytes(body)
            (root / "producer_report.json").write_bytes(raw)
            return {
                "schema": ev.RUN_MANIFEST_SCHEMA,
                "run": {"run_id": "run-1", "final_status": "READY_FOR_REVIEW",
                        "exit_code": 0},
                "report": {"path": "producer_report.json", "run_id": "run-1",
                           "sha256": ev.hashlib.sha256(raw).hexdigest(),
                           "bytes": len(raw),
                           "final_status": "READY_FOR_REVIEW", "exit_code": 0},
                "source": {"sha256": _hex("a"), "bytes": 1024},
                "artifacts": [],
            }

        def packing_problems(body):
            return [text for text in ev.validate_manifest(manifest_for(body), root)
                    if "packing" in text]

        check("packing: publication accepts a complete packing block",
              packing_problems(_packing_report()) == [],
              packing_problems(_packing_report())[:4])
        broken = _packing_report()
        broken["stages"]["lightmap_uvs"]["stats"]["packing"].pop("object_count")
        check("packing: publication refuses a report without object_count",
              any("packing.object_count" in text for text in packing_problems(broken)),
              packing_problems(broken)[:4])
        fabricated = _packing_report()
        fabricated["stages"]["lightmap_uvs"]["stats"]["packing"]["object_count"] = 50
        check("packing: publication refuses fabricated counts",
              any("packed object(s)" in text for text in packing_problems(fabricated)),
              packing_problems(fabricated)[:4])


def contract_report(series="1.6.0", schema=None, contract="current", base=None):
    """A report that satisfies the series it claims.

    Three identifiers, three jobs: `pipeline.processor` names the build,
    `schema.producer_report` names the document, `schema.report_evidence` names
    the requirement set the verifier implements.
    """
    report = base if base is not None else modern_report_v2()
    report["pipeline"]["processor"] = "nexora-mesh-processor/" + series
    report["schema"]["producer_report"] = (
        schema if schema is not None else ev.REPORT_SCHEMA_VERSION)
    if contract == "current":
        contract = ev.CONTRACT_VERSION
    if contract is None:
        report["schema"].pop("report_evidence", None)
    else:
        report["schema"]["report_evidence"] = contract
    return report


def test_contract_versions():
    """Accepted and refused series/schema/contract combinations.

    Stage 7 changed the requirements without moving the identifier that names
    them. These pin the corrected mapping: 2.0 for every series this verifier
    reads, legacy series still valid, a recorded contract must match, and an old
    report relabelled with a new series is refused.
    """
    def found(report):
        return ev.report_evidence_problems(report)

    def expect(name, report, needle):
        problems = found(report)
        check(name, any(needle in text for text in problems), problems[:3])

    check("versions: the contract identifier is 2.0",
          ev.CONTRACT_VERSION == "nexora-report-evidence/2.0", ev.CONTRACT_VERSION)
    check("versions: every readable series maps to that contract",
          set(ev.EVIDENCE_CONTRACT.values()) == {ev.CONTRACT_VERSION},
          ev.EVIDENCE_CONTRACT)

    # Accepted: the historical series, with and without a recorded contract.
    four = _packing_report()
    four["pipeline"]["processor"] = "nexora-mesh-processor/1.4.0"
    four["schema"]["producer_report"] = ev.LEGACY_REPORT_SCHEMA
    check("versions: 1.4 with its historical schema is accepted",
          found(four) == [], found(four)[:3])
    check("versions: 1.5 with its historical schema is accepted",
          found(contract_report("1.5.0", ev.LEGACY_REPORT_SCHEMA)) == [],
          found(contract_report("1.5.0", ev.LEGACY_REPORT_SCHEMA))[:3])
    check("versions: 1.5 that records the 2.0 contract is accepted",
          found(contract_report("1.5.0", ev.LEGACY_REPORT_SCHEMA,
                                ev.CONTRACT_VERSION)) == [],
          found(contract_report("1.5.0", ev.LEGACY_REPORT_SCHEMA,
                                ev.CONTRACT_VERSION))[:3])
    check("versions: 1.6 with the current schema and contract is accepted",
          found(contract_report()) == [], found(contract_report())[:3])

    # Refused: a current series that does not identify its contract.
    expect("versions: 1.6 without a recorded contract is refused",
           contract_report(contract=None), "must record evidence contract")
    expect("versions: 1.6 with the superseded report schema is refused",
           contract_report(schema=ev.LEGACY_REPORT_SCHEMA, contract=ev.CONTRACT_VERSION),
           "must carry report schema")
    expect("versions: 1.6 claiming the old 1.1 contract is refused",
           contract_report(contract="nexora-report-evidence/1.1"),
           "must record evidence contract")
    expect("versions: 1.5 claiming an unimplemented contract is refused",
           contract_report("1.5.0", ev.LEGACY_REPORT_SCHEMA,
                           "nexora-report-evidence/1.1"),
           "does not implement")
    expect("versions: a malformed contract identifier is refused",
           contract_report(contract="2.0"), "must record evidence contract")
    expect("versions: an unknown series is refused",
           contract_report("1.7.0"), "unsupported processor evidence series")

    # The masquerade Stage 7 could not detect: an old report relabelled as the
    # current series. It has no contract identity and the old document schema.
    masquerade = _packing_report()
    masquerade["pipeline"]["processor"] = "nexora-mesh-processor/1.6.0"
    expect("versions: a 1.4 report relabelled 1.6 is refused", masquerade,
           "must carry report schema")
    expect("versions: the relabelled report also cannot name the contract",
           masquerade, "must record evidence contract")

    # Legacy compatibility itself is unchanged.
    legacy = _packing_report()
    legacy["pipeline"]["processor"] = "nexora-mesh-processor/1.3.0"
    check("versions: a pre-contract series is still accepted as legacy",
          found(legacy) == [], found(legacy)[:3])


def test_shared_parity_fixtures():
    """The corpus the Rust verifier reads must get the same verdict here.

    The fixtures live in the repository and are read from the same directory by
    both implementations, so a disagreement is a failing check in whichever
    language is wrong, and neither side can skip the corpus.
    """
    corpus = REPO / "src-tauri" / "tests" / "fixtures" / "evidence-parity"
    files = sorted(corpus.glob("*.json"))
    check("parity: the shared corpus exists in the repository",
          corpus.is_dir() and len(files) >= 36,
          "%s: %d fixture(s)" % (corpus, len(files)))
    for path in files:
        fixture = json.loads(path.read_text(encoding="utf-8"))
        expected = fixture.get("expect") == "accept"
        problems = ev.report_evidence_problems(fixture.get("report"))
        check("parity: python agrees with %s" % path.name,
              (problems == []) == expected,
              "expected %r, got %r" % (fixture.get("expect"), problems[:2]))


def test_deliverable_binding_parity_corpus():
    """The binding corpus is materialised as real run directories here and in
    Rust, and both go through their production verifier.

    A fixture is a complete run: report, manifest, attestation and artifact
    bytes with real digests, so the only thing that differs between cases is the
    evidence under test. Rust runs ``run_manifest_problem`` on the same files;
    this runs ``verify_publication``, which is the publication-side entry point.
    """
    corpus = REPO / "src-tauri" / "tests" / "fixtures" / "deliverable-binding"
    files = sorted(corpus.glob("*.json"))
    required = {
        "absent optional output, no manifest row",
        "present optional output, fully bound",
        "report whose deliverable state block is empty",
        "empty state with no attestation",
        "empty state with an unregistered glb",
        "non-empty state with no attestation",
    }
    names = set()
    check("binding parity: the shared corpus exists in the repository",
          corpus.is_dir() and len(files) >= 31,
          "%s: %d fixture(s)" % (corpus, len(files)))
    for path in files:
        fixture = json.loads(path.read_text(encoding="utf-8"))
        names.add(fixture.get("name"))
        with tempfile.TemporaryDirectory() as scratch:
            root = pathlib.Path(scratch)
            for name, content in fixture["files"].items():
                (root / name).write_bytes(content.encode("utf-8"))
            problems = ev.verify_publication(root)
        expected = fixture.get("expect") == "accept"
        check("binding parity: python agrees with %s" % path.name,
              (problems == []) == expected,
              "expected %r, got %r" % (fixture.get("expect"), problems[:2]))
        needle = fixture.get("problem")
        if needle:
            check("binding parity: python names the rule for %s" % path.name,
                  any(needle in text for text in problems),
                  "%r not in %r" % (needle, problems[:2]))
    check("binding parity: the corpus covers the required cases",
          required <= names, "missing %r" % sorted(required - names))
    check("binding parity: every fixture was checked exactly once",
          len(names) == len(files), "%d fixture(s), %d name(s)" % (len(files), len(names)))


def test_degeneracy():
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)
        # Areas straddling every bucket. 1e-8 exactly is NOT degenerate because
        # the contract's comparison is strict.
        cases = {
            "zero": 0.0,
            "e-13": 1e-13,
            "e-10": 5e-10,
            "e-9": 2e-9,
            "e-8_exact": 1e-8,
            "e-8_below": 9e-9,
            "e-7": 5e-8,
            "healthy": 1e-4,
        }
        path = root / "areas.glb"
        build_glb([cases[key] for key in cases], uv0=True, uv1=True, path=path)
        measured = ev.measure_glb_degeneracy(path)
        check("degeneracy reads every triangle", measured["triangles"] == len(cases),
              "%d of %d" % (measured["triangles"], len(cases)))
        below = measured["below"]
        check("below_1e-12 counts only the zero-area and 1e-13 faces",
              below["below_1e-12"] == 2, str(below))
        check("below_1e-9 is cumulative", below["below_1e-9"] == 3, str(below))
        # 0, 1e-13, 5e-10, 2e-9 and 9e-9 are below 1e-8; the exact-1e-8 and
        # 5e-8 faces are not, which is what the strict "<" buys.
        check("below_1e-8 counts every face strictly below the floor",
              below["below_1e-8"] == 5, str(below))
        check("below_1e-7 counts every sub-1e-7 face", below["below_1e-7"] == 7, str(below))
        detail_areas = [detail["area"] for detail in measured["details"]]
        check("details list sub-threshold faces with their measured area",
              len(detail_areas) == 5 and max(detail_areas) < 1e-8, str(detail_areas))
        check("details carry UV0 and UV1 loops",
              all(detail["uv0"] and detail["uv1"] for detail in measured["details"]))
        check("a healthy triangle is never reported",
              measured["min_area"] is not None and measured["min_area"] == 0.0)

        # Non-finite coordinates are counted, never measured as zero.
        nan_path = root / "nan.glb"
        build_glb([1e-4, 1e-4], nan_index=0, path=nan_path)
        nan_measured = ev.measure_glb_degeneracy(nan_path)
        check("non-finite triangles are counted separately",
              nan_measured["non_finite_triangles"] == 1 and nan_measured["triangles"] == 1,
              str(nan_measured["non_finite_triangles"]))

        # World-space scale changes the measured area quadratically.
        scaled_path = root / "scaled.glb"
        build_glb([1e-10], scale=1000.0, path=scaled_path)
        scaled = ev.measure_glb_degeneracy(scaled_path)
        check("node scale is applied in world space",
              scaled["below"]["below_1e-7"] == 0
              and abs(scaled["min_area"] - 1e-4) <= 1e-4 * 1e-6,
              str(scaled["min_area"]))

        # Round trip: the reader measures the bytes it is given, and the digest
        # in the measurement is the file's digest.
        check("the measurement is bound to the file digest",
              measured["sha256"] == ev.file_sha256(path))

        # Missing required artifact is a problem, not an empty success.
        missing = ev.measure_delivered_degeneracy(root)
        check("missing required GLB artifacts are reported",
              not missing["measured"] and any("missing" in problem
                                              for problem in missing["problems"]),
              str(missing["problems"]))

        # A declared, present artifact set is measured as a whole.
        full = root / "full"
        full.mkdir()
        for name, _role, _required in ev.ARTIFACT_ROLES:
            if name.lower().endswith(".glb"):
                build_glb([1e-4], path=full / name)
        (full / "ao.png").write_bytes(b"not-an-image")
        delivered = ev.measure_delivered_degeneracy(full)
        check("all declared GLB artifacts are measured",
              delivered["measured"] and len(delivered["artifacts"]) == 4,
              str(sorted(delivered["artifacts"])))


# ---------------------------------------------------------------------------
# Group 2: manifest and publication
# ---------------------------------------------------------------------------

def _write(path, payload):
    path.write_bytes(payload if isinstance(payload, bytes) else payload.encode("utf-8"))


def make_published_run(root, run_id="run-1", triangles=1e-4):
    """Create a complete, published run directory and return its pieces."""
    root = pathlib.Path(root)
    for name, _role, _required in ev.ARTIFACT_ROLES:
        if name.lower().endswith(".glb"):
            build_glb([triangles], path=root / name)
        else:
            (root / name).write_bytes(b"ao")
    report_path = root / "producer_report.json"
    report = {
        # A legacy-shaped report: these fixtures exercise manifest binding, not
        # the modern evidence contract, which has its own suite below.
        "pipeline": {"processor": "nexora-mesh-processor/1.3.0"},
        "run": {"run_id": run_id},
        "source": {"sha256": ev.file_sha256(source_path), "bytes": source_path.stat().st_size,
                   "name": source_path.name},
        "final_status": "READY_FOR_REVIEW",
    }
    report_bytes = ev.canonical_json_bytes(report)
    _write(report_path, report_bytes)
    published = ev.publish_run(
        root, report_path, report_bytes, run_id=run_id,
        run={"started_epoch": 0.0, "finished_at": "2026-01-01T00:00:00Z",
             "final_status": "READY_FOR_REVIEW", "exit_code": 0,
             "processor": "test", "profile": "generic", "quality": "mobile_high",
             "started_at": "2026-01-01T00:00:00Z", "seconds": 1.0},
        source={"name": source_path.name, "sha256": ev.file_sha256(source_path),
                "bytes": source_path.stat().st_size, "format": "glb"})
    return root, report_path, report_bytes, published


_SOURCE_DIR = tempfile.TemporaryDirectory()
_SOURCE_KEPT = b'{"fixture":"source"}source-bytes'
source_path = pathlib.Path(_SOURCE_DIR.name) / "source.glb"
source_path.write_bytes(_SOURCE_KEPT)


def fresh_run(run_id="run-1"):
    """A published run in a new temp dir; the caller must keep the dir alive."""
    scratch = tempfile.TemporaryDirectory()
    root, report_path, report_bytes, published = make_published_run(scratch.name, run_id)
    return scratch, root, report_path, report_bytes, published


def load_manifest(root):
    return json.loads((pathlib.Path(root) / ev.MANIFEST_FILENAME).read_text(encoding="utf-8"))


def rewrite_manifest(root, manifest):
    payload = ev.canonical_json_bytes(manifest)
    (pathlib.Path(root) / ev.MANIFEST_FILENAME).write_bytes(payload)
    attestation = json.loads((pathlib.Path(root) / ev.ATTESTATION_FILENAME)
                             .read_text(encoding="utf-8"))
    attestation["manifest"]["sha256"] = ev.hashlib.sha256(payload).hexdigest()
    (pathlib.Path(root) / ev.ATTESTATION_FILENAME).write_bytes(
        ev.canonical_json_bytes(attestation))
    return payload


def expect_rejection(name, problems, needle):
    check(name, any(needle in problem for problem in problems), str(problems[:3]))


def test_manifest():
    scratch, root, report_path, report_bytes, published = fresh_run()
    try:
        check("a clean published run reports success",
              published["published"] and not published["problems"], str(published.get("problems"))[:200])
        check("a clean published run verifies",
              ev.verify_publication(root) == [], str(ev.verify_publication(root)))
        check("the manifest binds the report digest",
              load_manifest(root)["report"]["sha256"] == ev.hashlib.sha256(report_bytes).hexdigest())
        check("the manifest registers every declared artifact",
              len(load_manifest(root)["artifacts"]) == len(ev.ARTIFACT_ROLES))
        check("the source verifies against the bound digest",
              ev.verify_source(root, source_path) == [])

        # 1. source changed after publishing
        mutated = pathlib.Path(_SOURCE_DIR.name).parent / "mutated-source.glb"
        mutated.write_bytes(_SOURCE_KEPT + b"x")
        expect_rejection("a source changed after binding is rejected",
                         ev.verify_source(root, mutated), "source size differs")
        mutated.write_bytes(bytearray(_SOURCE_KEPT)[:-1] + b"y")
        expect_rejection("a same-size source mutation is rejected",
                         ev.verify_source(root, mutated), "source digest differs")

        # 2/3. artifact byte changed / replaced by different bytes of same size
        target = root / "clean_master.glb"
        original = target.read_bytes()
        target.write_bytes(original[:-1] + bytes([original[-1] ^ 0xFF]))
        expect_rejection("an artifact byte change is rejected",
                         ev.verify_publication(root), "digest does not match")
        target.write_bytes(original)
        check("restoring the artifact restores verification", ev.verify_publication(root) == [])

        # 4. stale GLB copied into the run directory
        stale = root / "vehicle_lod1_old.glb"
        stale.write_bytes(original)
        expect_rejection("a stale GLB in the output directory is rejected",
                         ev.verify_publication(root), "unregistered GLB deliverable")
        stale.unlink()

        # 5. required artifact deleted
        (root / "clean_collider.glb").unlink()
        expect_rejection("a deleted required artifact is rejected",
                         ev.verify_publication(root), "is missing")
        build_glb([1e-3], path=root / "clean_collider.glb")
        # the rebuilt file's digest differs from the registry
        expect_rejection("an artifact rebuilt after publication is rejected",
                         ev.verify_publication(root), "digest does not match")

        scratch2, root2, report2, bytes2, published2 = fresh_run("run-2")
        try:
            # 6. unregistered GLB
            build_glb([1e-4], path=root2 / "extra.glb")
            expect_rejection("an unregistered GLB deliverable is rejected",
                             ev.verify_publication(root2), "unregistered GLB deliverable")
            (root2 / "extra.glb").unlink()

            # 7. duplicate artifact entry
            manifest = load_manifest(root2)
            manifest["artifacts"].append(dict(manifest["artifacts"][0]))
            rewrite_manifest(root2, manifest)
            expect_rejection("a duplicated artifact entry is rejected",
                             ev.verify_publication(root2), "registered twice")

            # 8. reused run id
            scratch3, root3, report3, bytes3, _ = fresh_run("run-3")
            try:
                manifest = load_manifest(root3)
                manifest["run"]["run_id"] = "run-previous"
                rewrite_manifest(root3, manifest)
                expect_rejection("a reused run id is rejected",
                                 ev.verify_publication(root3), "run ids differ")

                # 9. report/manifest run id mismatch (report side)
                manifest = load_manifest(root3)
                manifest["run"]["run_id"] = "run-3"
                manifest["report"]["run_id"] = "run-other"
                rewrite_manifest(root3, manifest)
                expect_rejection("a report/manifest run id mismatch is rejected",
                                 ev.verify_publication(root3), "run ids differ")

                # 10. source digest mismatch between report and manifest
                manifest = load_manifest(root3)
                manifest["report"]["run_id"] = "run-3"
                manifest["source"]["sha256"] = "0" * 64
                rewrite_manifest(root3, manifest)
                expect_rejection("a source digest mismatch is rejected",
                                 ev.verify_publication(root3),
                                 "source digest differs from the manifest")

                # 11/12. artifact hash and size metadata
                manifest = load_manifest(root3)
                manifest["source"]["sha256"] = ev.file_sha256(source_path)
                manifest["artifacts"][0]["sha256"] = "f" * 64
                rewrite_manifest(root3, manifest)
                expect_rejection("incorrect artifact hash metadata is rejected",
                                 ev.verify_publication(root3), "digest does not match")

                manifest["artifacts"][0]["sha256"] = ev.file_sha256(root3 / "clean_master.glb")
                manifest["artifacts"][0]["bytes"] = 12345
                rewrite_manifest(root3, manifest)
                expect_rejection("incorrect artifact size metadata is rejected",
                                 ev.verify_publication(root3), "size does not match")

                # 13. path traversal
                manifest["artifacts"][0]["bytes"] = (root3 / "clean_master.glb").stat().st_size
                manifest["artifacts"][0]["path"] = "../clean_master.glb"
                rewrite_manifest(root3, manifest)
                expect_rejection("a path traversal entry is rejected",
                                 ev.verify_publication(root3), "plain relative path")

                # 14. symlink escaping the run directory
                manifest = load_manifest(root3)
                outside = pathlib.Path(_SOURCE_DIR.name) / "outside.glb"
                outside.write_bytes(original)
                link = root3 / "vehicle_lod2.glb"
                link.unlink()
                try:
                    os.symlink(str(outside), str(link))
                except (OSError, NotImplementedError) as exc:
                    check("a symlink escaping the run directory is rejected", True,
                          "skipped: this host cannot create symlinks (%s)" % exc)
                else:
                    expect_rejection("a symlink escaping the run directory is rejected",
                                     ev.verify_publication(root3), "symlink")

                # 15. truncated / corrupt manifest
                (root3 / ev.MANIFEST_FILENAME).write_bytes(b'{"schema": "nexora-run-mani')
                expect_rejection("a truncated manifest is rejected",
                                 ev.verify_publication(root3), "cannot be read")

                # 16. wrong JSON types
                rewrite_manifest(root3, {"schema": ev.RUN_MANIFEST_SCHEMA,
                                         "run": [], "source": [], "report": [],
                                         "artifacts": {}})
                expect_rejection("wrong JSON types are rejected",
                                 ev.verify_publication(root3),
                                 "the manifest registers no artifacts")

                # 17. old schema version
                manifest = load_manifest(root2)
                manifest["schema"] = "nexora-run-manifest/0.9"
                rewrite_manifest(root2, manifest)
                expect_rejection("an old schema version is rejected",
                                 ev.verify_publication(root2), "unsupported manifest schema")

                # 18. interrupted publication: no attestation
                (root3 / ev.ATTESTATION_FILENAME).unlink()
                expect_rejection("an interrupted publication is rejected",
                                 ev.verify_publication(root3), "unpublished")

                # 19. report creation failure
                scratch4, root4, report4, bytes4, published4 = fresh_run("run-4")
                try:
                    report4.unlink()
                    expect_rejection("a missing report is rejected",
                                     ev.verify_publication(root4), "is missing")
                finally:
                    scratch4.cleanup()

                # 20. attestation digest mismatch
                scratch5, root5, report5, bytes5, published5 = fresh_run("run-5")
                try:
                    attestation_path = root5 / ev.ATTESTATION_FILENAME
                    attestation = json.loads(attestation_path.read_text(encoding="utf-8"))
                    attestation["manifest"]["sha256"] = "0" * 64
                    attestation_path.write_bytes(ev.canonical_json_bytes(attestation))
                    expect_rejection("a tampered attestation is rejected",
                                     ev.verify_publication(root5),
                                     "attestation's manifest digest does not match")
                finally:
                    scratch5.cleanup()
            finally:
                scratch3.cleanup()

            # 21. a failed run reusing a published directory
            scratch6, root6, report6, bytes6, published6 = fresh_run("run-6")
            try:
                ev.record_failed_publication(
                    root6, run_id="run-7",
                    run={"started_epoch": 0.0, "finished_at": "2026-01-01T00:00:00Z",
                         "final_status": "FAILED", "exit_code": 1},
                    source={"name": source_path.name,
                            "sha256": ev.file_sha256(source_path),
                            "bytes": source_path.stat().st_size},
                    problems=["the run did not succeed"])
                problems = ev.verify_publication(root6)
                check("a failed run in a reused directory invalidates the old publication",
                      bool(problems) and any("unpublished" in problem for problem in problems),
                      str(problems))
                manifest = json.loads((root6 / ev.MANIFEST_FILENAME)
                                      .read_text(encoding="utf-8"))
                check("the failed run records its own run id and failure state",
                      manifest["run"]["run_id"] == "run-7"
                      and manifest["publication"]["state"] == "failed",
                      str(manifest.get("publication")))
            finally:
                scratch6.cleanup()
        finally:
            scratch2.cleanup()
    finally:
        scratch.cleanup()


def test_publication_contract():
    """Predicates beyond "the digests match": status, roles and ordering.

    Each case mutates exactly one field of an otherwise valid published run, so
    a rejection names the check that caught it.
    """

    def case(run_id, name, needle, mutate):
        scratch, root, report_path, report_bytes, _ = fresh_run(run_id)
        try:
            mutate(root, report_path, report_bytes)
            expect_rejection(name, ev.verify_publication(root), needle)
        finally:
            scratch.cleanup()

    def mutate_manifest(mutate):
        def apply(root, report_path, report_bytes):
            manifest = load_manifest(root)
            mutate(manifest)
            rewrite_manifest(root, manifest)
        return apply

    case("run-8a", "publication: a role borrowed from another artifact is rejected",
         "is registered as role",
         mutate_manifest(lambda m: m["artifacts"][0].__setitem__("role", "lod1")))

    case("run-8b", "publication: a failed status presented as published is rejected",
         "report status",
         mutate_manifest(lambda m: m["report"].__setitem__("final_status", "FAILED")))

    def nonzero_exit(manifest):
        manifest["report"]["exit_code"] = 1
        manifest["run"]["exit_code"] = 1

    case("run-8c", "publication: a published run whose exit code is not 0 is rejected",
         "did not succeed", mutate_manifest(nonzero_exit))

    case("run-8d", "publication: a report size that disagrees with the file is rejected",
         "size does not match",
         mutate_manifest(lambda m: m["report"].__setitem__("bytes",
                                                             m["report"]["bytes"] + 1)))

    def tamper_attestation(key, value):
        def apply(root, report_path, report_bytes):
            path = pathlib.Path(root) / ev.ATTESTATION_FILENAME
            attestation = json.loads(path.read_text(encoding="utf-8"))
            if key == "report":
                attestation["report"]["sha256"] = value
            else:
                attestation[key] = value
            path.write_bytes(ev.canonical_json_bytes(attestation))
        return apply

    case("run-8e", "publication: an attestation naming another report is rejected",
         "report digest differs", tamper_attestation("report", "0" * 64))
    case("run-8f", "publication: a tampered artifact root is rejected",
         "artifact root does not match", tamper_attestation("artifacts_root", "0" * 64))

    # Publication order: the terminal marker may only be written once the
    # evidence it binds is on disk with exactly those bytes.
    def run_publish(report_bytes, report_name="producer_report.json", path_root=None):
        root = pathlib.Path(path_root or tempfile.mkdtemp())
        for name, _role, _required in ev.ARTIFACT_ROLES:
            if name.lower().endswith(".glb"):
                build_glb([1e-4], path=root / name)
            else:
                (root / name).write_bytes(b"ao")
        report_path = root / report_name
        published = ev.publish_run(
            root, report_path, report_bytes, run_id="run-9",
            run={"started_epoch": 0.0, "finished_at": "2026-01-01T00:00:00Z",
                 "final_status": "READY_FOR_REVIEW", "exit_code": 0},
            source={"name": source_path.name,
                    "sha256": ev.file_sha256(source_path),
                    "bytes": source_path.stat().st_size})
        return root, published

    report = {"run": {"run_id": "run-9"}, "final_status": "READY_FOR_REVIEW",
              "source": {"sha256": ev.file_sha256(source_path),
                         "bytes": source_path.stat().st_size}}
    report_bytes = ev.canonical_json_bytes(report)

    root, published = run_publish(report_bytes)
    check("publication: a report missing from disk blocks the commit marker",
          not published["published"]
          and any("does not match the bytes" in problem
                  for problem in published["problems"]), str(published["problems"]))
    check("publication: a blocked publication leaves no attestation",
          not (root / ev.ATTESTATION_FILENAME).exists())

    scratch = tempfile.mkdtemp()
    root, published = run_publish(report_bytes, path_root=scratch)
    (root / "producer_report.json").write_bytes(report_bytes)
    check("publication: a report written after a blocked publication does not "
          "retroactively commit the run",
          not (root / ev.ATTESTATION_FILENAME).exists()
          and ev.verify_publication(root) != [])


# ---------------------------------------------------------------------------
# Group 3: the reader's material parity contract
# ---------------------------------------------------------------------------

def test_material_parity_reader():
    """Material parity, UV preservation and the one material verdict.

    The fixtures take the modern positive control and add the fields a current
    producer records. A report that carries none of them must keep the older
    strict rule, and malformed evidence must be reported, never raised.
    """
    def levels(report):
        return report["stages"]["lod_generation"]["stats"]["lod_cleanup"]["levels"]

    def artifacts(report):
        return [levels(report)[name]["artifact"] for name in ev.LOD_LEVELS]

    def expect(name, mutate, expected):
        report = modern_report()
        mutate(report)
        problems = ev.report_evidence_problems(report)
        check(name, problems == expected, problems)

    def counts(materials, master):
        def apply(report):
            for artifact in artifacts(report):
                artifact["materials"] = materials
                if master is not None:
                    artifact["master_materials"] = master
        return apply

    def channels(lod_channels, master_channels):
        def apply(report):
            for artifact in artifacts(report):
                artifact["uv_channels"] = lod_channels
                if master_channels is not None:
                    artifact["master_uv_channels"] = master_channels
        return apply

    # --- material parity against the master ------------------------------
    expect("material parity: an artifact that carries the master's count passes",
           counts(15, 15), [])
    expect("material parity: fewer materials than the master is reported",
           counts(15, 16),
           ["lod1 carries 15 of the master's 16 material(s)",
            "lod2 carries 15 of the master's 16 material(s)"])
    expect("material parity: more materials than the master is a contradiction",
           counts(17, 15),
           ["lod1 carries 17 material(s), more than the master's 15",
            "lod2 carries 17 material(s), more than the master's 15"])
    expect("material parity: no material against a materialised master is a problem",
           counts(0, 15),
           ["lod1 carries no material although the master carries 15",
            "lod2 carries no material although the master carries 15"])
    expect("material parity: a geometry-only master accepts a material-less LOD",
           counts(0, 0), [])
    expect("material parity: legacy evidence with no materials keeps the strict rule",
           counts(0, None),
           ["lod1 carries no material evidence", "lod2 carries no material evidence"])
    expect("material parity: legacy evidence with materials still passes",
           counts(15, None), [])
    expect("material parity: a master count that is not an integer is reported",
           counts(15, "15"),
           ["lod1.master_materials is not an integer ('15')",
            "lod2.master_materials is not an integer ('15')"])
    expect("material parity: a material count that is not an integer is reported",
           counts("15", 15),
           ["lod1.materials is not an integer ('15')",
            "lod2.materials is not an integer ('15')"])

    # --- UV channel preservation -----------------------------------------
    expect("uv: an artifact that keeps both master channels passes",
           channels(["TEXCOORD_0", "TEXCOORD_1"], ["TEXCOORD_0", "TEXCOORD_1"]), [])
    expect("uv: a dropped master channel is a problem",
           channels(["TEXCOORD_0"], ["TEXCOORD_0", "TEXCOORD_1"]),
           ["lod1 drops the master's UV channel(s) TEXCOORD_1",
            "lod2 drops the master's UV channel(s) TEXCOORD_1"])
    # The contract only forbids dropping a master channel; an extra channel on
    # the derivative is not a contradiction, so this pins that reading.
    expect("uv: an extra channel on the derivative is allowed",
           channels(["TEXCOORD_0", "TEXCOORD_1", "TEXCOORD_2"],
                    ["TEXCOORD_0", "TEXCOORD_1"]), [])
    expect("uv: no channel evidence at all is a problem",
           channels([], ["TEXCOORD_0"]),
           ["lod1 carries no UV channel evidence", "lod2 carries no UV channel evidence"])
    expect("uv: channels that are not a list are a problem",
           channels("TEXCOORD_0", ["TEXCOORD_0"]),
           ["lod1 carries no UV channel evidence", "lod2 carries no UV channel evidence"])

    for label, lod_channels, master_channels, expected in (
        ("a nested master channel is reported, never raised",
         ["TEXCOORD_0", "TEXCOORD_1"], [[1], "TEXCOORD_0", "TEXCOORD_1"],
         ["lod1 records a master UV channel that is not a name",
          "lod2 records a master UV channel that is not a name"]),
        ("a nested artifact channel is reported with the channel it drops",
         [["TEXCOORD_0"], "TEXCOORD_1"], ["TEXCOORD_0", "TEXCOORD_1"],
         ["lod1 records a UV channel that is not a name",
          "lod1 drops the master's UV channel(s) TEXCOORD_0",
          "lod2 records a UV channel that is not a name",
          "lod2 drops the master's UV channel(s) TEXCOORD_0"]),
    ):
        report = modern_report()
        channels(lod_channels, master_channels)(report)
        try:
            problems = ev.report_evidence_problems(report)
        except Exception as exc:  # noqa: BLE001 - the failure is the point
            check("uv: " + label, False, "%s: %s" % (type(exc).__name__, exc))
        else:
            check("uv: " + label, problems == expected, problems)

    # --- the one material verdict ----------------------------------------
    good_levels = {name: {"materials": 15, "parity": True,
                          "uv_channels": ["TEXCOORD_0", "TEXCOORD_1"]}
                   for name in ev.LOD_LEVELS}

    def profile(**overrides):
        value = {"geometry_only": False, "master_materials": 15, "parity": True,
                 "production_ready": True,
                 "readiness_basis": {"geometry_accepted": True, "parity_complete": True},
                 "master_uv_channels": ["TEXCOORD_0", "TEXCOORD_1"],
                 "levels": json.loads(json.dumps(good_levels))}
        value.update(overrides)
        return value

    def with_profile(value, master=15, materials=15, rating="PRODUCTION_READY"):
        def apply(report):
            for artifact in artifacts(report):
                artifact["materials"] = materials
                artifact["master_materials"] = master
                artifact["master_uv_channels"] = ["TEXCOORD_0", "TEXCOORD_1"]
            report["quality_rating"] = rating
            report["material_profile"] = value
        return apply

    expect("profile: a profile that matches the artifacts passes",
           with_profile(profile()), [])

    # The producer's own builder, not a hand-written dict: material_state() is
    # what writes report["material_profile"], so this control fails if the
    # reader and the producer drift apart.
    producer = modern_report()
    master_profile = lm.master_profile(["M%d" % index for index in range(15)],
                                       ["TEXCOORD_0", "TEXCOORD_1"], 2, 0)
    derivatives = {}
    for name in ev.LOD_LEVELS:
        artifact = levels(producer)[name]["artifact"]
        artifact.update({"materials": 15, "master_materials": 15,
                         "master_uv_channels": ["TEXCOORD_0", "TEXCOORD_1"],
                         "material_indices": list(range(15))})
        derivatives[name] = lm.profile_from_measured(artifact)
    producer["quality_rating"] = "PRODUCTION_READY"
    producer["material_profile"] = lm.material_state(
        master_profile, derivatives, "asset", geometry_accepted=True,
        quality_rating="PRODUCTION_READY", blocking_failures=[],
        required_levels=lm.REQUIRED_LOD_LEVELS)
    check("profile: the producer's own material_state profile passes the reader",
          ev.report_evidence_problems(producer) == [],
          ev.report_evidence_problems(producer))
    expect("profile: a geometry-only flag over a materialised master is contradicted",
           with_profile(profile(geometry_only=True, production_ready=False),
                        rating="NEEDS_REVIEW"),
           ["the material profile calls a master with 15 material(s) geometry-only"])
    expect("profile: a geometry-only asset is never rated production-ready",
           with_profile(profile(geometry_only=True, master_materials=0,
                                production_ready=False, levels={
                                    name: {"materials": 0, "parity": True}
                                    for name in ev.LOD_LEVELS}),
                        master=0, materials=0),
           ["a geometry-only asset is reported as 'PRODUCTION_READY'"])
    expect("profile: a material-less master that is not geometry-only is contradicted",
           with_profile(profile(master_materials=0, production_ready=False, levels={
               name: {"materials": 0, "parity": True} for name in ev.LOD_LEVELS}),
                        master=0, materials=0),
           ["the material profile is not geometry-only, yet its master carries "
            "no material"])
    expect("profile: readiness without an accepted geometry verdict is contradicted",
           with_profile(profile(readiness_basis={"geometry_accepted": False,
                                                 "parity_complete": True})),
           ["the material profile calls an asset production-ready without an "
            "accepted geometry verdict"])
    expect("profile: readiness without complete parity in the basis is contradicted",
           with_profile(profile(readiness_basis={"geometry_accepted": True,
                                                 "parity_complete": False})),
           ["the material profile calls an asset production-ready without complete "
            "LOD material parity"])
    # A readiness claim must carry the basis it rests on. An absent basis is not
    # a pass, and neither is one that is not an object at all.
    expect("profile: readiness claimed with no readiness basis is contradicted",
           with_profile(profile(readiness_basis=None)),
           ["the material profile claims production readiness without a "
            "readiness basis"])
    expect("profile: a basis that is not an object is the same contradiction",
           with_profile(profile(readiness_basis="accepted")),
           ["the material profile claims production readiness without a "
            "readiness basis"])
    expect("profile: readiness beside a review rating is contradicted",
           with_profile(profile(), rating="NEEDS_REVIEW"),
           ["the material profile calls an asset production-ready while the quality "
            "rating is 'NEEDS_REVIEW'"])
    expect("profile: a per-level parity failure contradicts the run verdict",
           with_profile(profile(levels={
               "lod1": {"materials": 15, "parity": False},
               "lod2": {"materials": 15, "parity": True}})),
           ["the material profile records a lod1 parity failure "
            "(- a run-level parity of true contradicts it)"])
    expect("profile: a per-level material count that differs from the artifact's",
           with_profile(profile(levels={
               "lod1": {"materials": 3, "parity": True},
               "lod2": {"materials": 15, "parity": True}})),
           ["the material profile records 3 material(s) for lod1, the artifact 15"])
    expect("profile: a profile that omits a required level is contradicted",
           with_profile(profile(levels={
               "lod1": {"materials": 15, "parity": True}})),
           ["the material profile omits lod2"])
    expect("profile: a master count that differs from the artifact's is contradicted",
           with_profile(profile(master_materials=3)),
           ["the material profile records 3 master material(s), "
            "the lod1 artifact 15",
            "the material profile records 3 master material(s), "
            "the lod2 artifact 15"])
    expect("profile: master UV channels that differ from the artifact's are contradicted",
           with_profile(profile(master_uv_channels=["TEXCOORD_0"])),
           ["the material profile records master UV channels ['TEXCOORD_0'], "
            "the lod1 artifact ['TEXCOORD_0', 'TEXCOORD_1']",
            "the material profile records master UV channels ['TEXCOORD_0'], "
            "the lod2 artifact ['TEXCOORD_0', 'TEXCOORD_1']"])
    expect("profile: a profile that does not state geometry-only is reported",
           with_profile(profile(geometry_only=None, production_ready=False)),
           ["the material profile does not say whether the source is geometry-only"])
    expect("profile: a profile that does not claim parity is reported",
           with_profile(profile(parity=False, production_ready=False)),
           ["the material profile does not report LOD material parity"])
    expect("profile: readiness claimed for a geometry-only asset is contradicted",
           with_profile(profile(geometry_only=True, master_materials=0,
                                levels={name: {"materials": 0, "parity": True}
                                        for name in ev.LOD_LEVELS}),
                        master=0, materials=0, rating="NEEDS_REVIEW"),
           ["the material profile calls a geometry-only asset production-ready",
            "the material profile calls an asset production-ready while the quality "
            "rating is 'NEEDS_REVIEW'"])

    # Compatibility: the block is inert for a report that carries no profile,
    # and a profile that is not an object is owned by the readiness audit, not
    # by this reader, so it is ignored here rather than guessed at.
    expect("profile: a report with no profile keeps the older rule",
           counts(15, None), [])
    expect("profile: a profile that is not an object is ignored, not raised",
           with_profile("ready"), [])


def main():
    test_degeneracy()
    test_report_evidence_gate()
    test_deliverable_binding_contract()
    test_packing_evidence()
    test_contract_versions()
    test_shared_parity_fixtures()
    test_deliverable_binding_parity_corpus()
    test_ao_provenance_gate()
    test_lod_visual_gate()
    test_glb_triangle_semantics()
    test_material_parity_reader()
    test_manifest()
    test_publication_contract()
    for status, name, detail in ROWS:
        if status == "FAIL":
            print("FAIL %s :: %s" % (name, detail))
    print("SUMMARY checks=%d failed=%d" % (CHECKS[0], len(FAILURES)))
    return 1 if FAILURES else 0


if __name__ == "__main__":
    raise SystemExit(main())
