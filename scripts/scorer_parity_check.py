"""Differential parity harness: production scoring vs the standalone re-scorer.

This is the only thing that can produce a receipt the drift guard will accept.
It loads the production scoring functions headless (a stubbed `bpy` so the module
imports; no Blender, no scene, no export, no pipeline), loads the standalone
re-scorer from an explicit path, and compares them on:

* a fully-crediting fixture and a battery of withholds (each category's proof
  fields removed one at a time);
* every scalar leaf of the full fixture replaced with each invalid token;
* randomised multi-field corruptions.

It writes a receipt **only** when every case agrees on the total, the rating,
every category and every reason string. A receipt is not a signature; it is
evidence that the comparison ran on this exact contract and this exact scorer.

    python scripts/scorer_parity_check.py --rescore <path/to/rescore.py> \
        --out scripts/scorer_parity_receipts/<name>.json

A path the harness cannot import -- an unsupported file type, an unreadable
file, malformed source, a module without `score_report`, or a `score_report`
whose signature cannot accept `score_report(report, stats)` -- is refused
with a diagnostic and exit status 2, as is a scorer whose first result does
not carry the dict the differential reads. Exit status 1 means the
differential ran and the two implementations disagree.
"""

import argparse
import copy
import importlib.util
import inspect
import json
import math
import pathlib
import random
import sys
import time
import types

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
BLENDER = REPO / "src-tauri" / "blender"
sys.path.insert(0, str(HERE))

import scorer_contract_fingerprint as contract  # noqa: E402

NAN = float("nan")
INF = float("inf")


class _StubModule(types.ModuleType):
    """Just enough module surface for the processor to import."""

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        stub = type(name, (), {"__init__": lambda self, *a, **k: None})
        setattr(self, name, stub)
        return stub


def load_production(repo_root=REPO):
    blender = pathlib.Path(repo_root) / "src-tauri" / "blender"
    sys.path.insert(0, str(blender))
    for name in ("bpy", "bpy_extras", "bpy_extras.object_utils", "mathutils",
                 "mathutils.bvhtree", "bmesh"):
        sys.modules.setdefault(name, _StubModule(name))
    spec = importlib.util.spec_from_file_location(
        "nmp_parity_check", blender / "nexora_mesh_processor.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ScorerLoadError(Exception):
    """A --rescore path the harness cannot import or execute.

    Raised for a value that is not importable Python source, cannot be read,
    fails while executing, or does not expose `score_report`. Callers turn it
    into a diagnostic: the harness CLI exits 2 (it could not run the scorer)
    instead of letting AttributeError/SyntaxError escape as a traceback.
    """


def load_rescore(path):
    """Import the standalone scorer, or raise ScorerLoadError.

    The check is the loader's own contract, not the file extension: importlib
    must build a spec and a loader, the source must compile and execute, and
    the module must define a `score_report` that accepts the call the
    differential makes, `score_report(report, stats)`. A `.py` name is
    necessary for `spec_from_file_location` but not sufficient -- a
    `.py` file with invalid source, a failing import or no scorer function is
    refused just as clearly as a `.ini` file.
    """
    path = pathlib.Path(path)
    if not path.is_file():
        raise ScorerLoadError("standalone scorer not found: %s" % path)
    spec = importlib.util.spec_from_file_location("rescore_parity_check", str(path))
    if spec is None or spec.loader is None:
        raise ScorerLoadError(
            "%s is not importable Python source: importlib only builds a "
            "loader for a .py file, so the harness cannot execute it" % path)
    module = importlib.util.module_from_spec(spec)
    try:
        spec.loader.exec_module(module)
    except (SystemExit, KeyboardInterrupt):
        raise
    except SyntaxError as error:
        raise ScorerLoadError("%s is not valid Python: %s (line %s)"
                              % (path, error.msg, error.lineno))
    except OSError as error:
        raise ScorerLoadError("cannot read %s: %s" % (path, error))
    except Exception as error:
        raise ScorerLoadError("%s failed while loading: %s: %s"
                              % (path, type(error).__name__, error))
    scorer = getattr(module, "score_report", None)
    if not callable(scorer):
        raise ScorerLoadError(
            "%s does not define a callable score_report(report, stats), so "
            "it cannot be compared with production" % path)
    # The differential always calls score_report(report, stats) with both
    # values positional (see _compare). Binding that call against the real
    # signature refuses an incompatible scorer here, so a TypeError cannot
    # surface later from inside the comparison.
    try:
        signature = inspect.signature(scorer)
    except (TypeError, ValueError) as error:
        raise ScorerLoadError(
            "%s exposes a score_report whose signature cannot be inspected "
            "(%s), so the harness cannot prove it accepts "
            "score_report(report, stats)" % (path, error))
    try:
        signature.bind(None, None)
    except TypeError as error:
        raise ScorerLoadError(
            "%s exposes score_report%s, which cannot accept the harness "
            "call score_report(report, stats): %s"
            % (path, signature, error))
    return module


class ScorerResultError(Exception):
    """A loaded scorer returned a value the differential cannot compare.

    Raised by `validate_scorer_result` when the returned object does not
    carry the mapping the comparison reads, so `run` can refuse the scorer
    through its existing `(None, [reason])` path instead of raising
    KeyError/TypeError from inside `_compare`.
    """


def _non_finite(value):
    return isinstance(value, float) and not math.isfinite(value)


def _require_int(value, field):
    """Return value as an int, or raise ScorerResultError naming the field."""
    if _non_finite(value):
        raise ScorerResultError("%s is not finite: %r" % (field, value))
    if isinstance(value, bool) or not isinstance(value, int):
        raise ScorerResultError("%s must be an int, got %s %r"
                                % (field, type(value).__name__, value))
    return value


def validate_scorer_result(result):
    """Check a score_report return value against the contract `_compare` reads.

    The differential reads `total`, `rating`, `breakdown` and
    `categories[category]["reason"]`, so a result missing any of them -- or
    carrying the wrong type at those positions -- is refused here rather
    than raising mid-comparison. Only the returned object is inspected: no
    scorer call is added, and nothing is executed at load time.
    """
    if not isinstance(result, dict):
        raise ScorerResultError("score_report returned %s, expected a dict"
                                % type(result).__name__)
    missing = [key for key in ("total", "rating", "breakdown", "categories")
               if key not in result]
    if missing:
        raise ScorerResultError("score_report result is missing %s"
                                % ", ".join(repr(key) for key in missing))
    total = _require_int(result["total"], "total")
    if not 0 <= total <= 100:
        raise ScorerResultError("total must be 0..100, got %r" % (total,))
    rating = result["rating"]
    if not isinstance(rating, str) or not rating:
        raise ScorerResultError("rating must be a non-empty string, got %s %r"
                                % (type(rating).__name__, rating))
    breakdown = result["breakdown"]
    categories = result["categories"]
    if not isinstance(breakdown, dict):
        raise ScorerResultError("breakdown must be a dict, got %s"
                                % type(breakdown).__name__)
    if not isinstance(categories, dict):
        raise ScorerResultError("categories must be a dict, got %s"
                                % type(categories).__name__)
    if not categories:
        raise ScorerResultError("categories must name at least one category, "
                                "so nothing can be compared")
    if set(breakdown) != set(categories):
        raise ScorerResultError("breakdown and categories name different "
                                "categories: %r vs %r"
                                % (sorted(breakdown, key=repr),
                                   sorted(categories, key=repr)))
    for name, points in breakdown.items():
        _require_int(points, "breakdown[%r]" % (name,))
    for name, row in categories.items():
        field = "categories[%r]" % (name,)
        if not isinstance(row, dict):
            raise ScorerResultError("%s must be a dict, got %s"
                                    % (field, type(row).__name__))
        for key in ("awarded", "maximum", "reason"):
            if key not in row:
                raise ScorerResultError("%s is missing %r" % (field, key))
        awarded = _require_int(row["awarded"], field + ".awarded")
        maximum = _require_int(row["maximum"], field + ".maximum")
        if maximum < 0:
            raise ScorerResultError("%s.maximum must not be negative, got %r"
                                    % (field, maximum))
        if awarded > maximum:
            raise ScorerResultError("%s.awarded exceeds its maximum: %r > %r"
                                    % (field, awarded, maximum))
        if not isinstance(row["reason"], str):
            raise ScorerResultError("%s.reason must be a string, got %s"
                                    % (field, type(row["reason"]).__name__))
        if "policy" in row and not isinstance(row["policy"], str):
            raise ScorerResultError("%s.policy must be a string, got %s"
                                    % (field, type(row["policy"]).__name__))
        if "status" in row and not isinstance(row["status"], str):
            raise ScorerResultError("%s.status must be a string, got %s"
                                    % (field, type(row["status"]).__name__))
        if "observed" in row and not isinstance(row["observed"], list):
            raise ScorerResultError("%s.observed must be a list, got %s"
                                    % (field, type(row["observed"]).__name__))


def require_scorer_categories(result, required):
    """Refuse a result that omits a category production scores.

    `validate_scorer_result` only proves `breakdown` and `categories` agree
    with each other; a result can be self-consistent and still not cover what
    production reports. `_compare` reads one row per category in production's
    `score_evidence`, so such a result is refused here instead of raising
    KeyError mid-comparison. `required` is production's own category set, never
    a list of names maintained in this file.
    """
    missing = sorted(category for category in required
                     if category not in result["categories"])
    if missing:
        raise ScorerResultError("score_report is missing categories production "
                                "scores: %r" % (missing,))


# ---------------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------------

def valid_ao():
    return {
        "attempted": True, "baked": True, "operator_finished": True,
        "bake_result": ["FINISHED"], "reload_verified": True,
        "artifact_written": True, "albedo_unchanged": True, "saved": "ao.png",
        "saved_sha256": "8fead3d940c4782ff533f04eb6919d38cc2de91f01af74f13e0312afa036da48",
        "target_image": "Nexora_AO", "uv_layer": "lightmap", "uv_layer_verified": True,
        "uv_coverage": 0.42, "packing_accepted": True,
        "pixel_stats": {"width": 1024, "height": 1024, "empty": False, "min": 0.05,
                        "max": 0.99, "mean": 0.82, "std": 0.11, "value_range": 0.94,
                        "non_black_fraction": 0.79, "distinct_luminance": 120},
        "reason": None,
    }


def valid_packing():
    return {"policy": "nexora-uv-atlas/1.0", "resolution": 1024, "padding_texels": 2.0,
            "min_coverage_required": 0.1, "accepted": True, "min_coverage": 0.185554,
            "min_gap_texels": None, "min_gap_at_least_texels": 2.0,
            "overlap_texels": 0, "island_count": 10287}


MASTER_SHA = "a" * 64


def master_artifact(triangles=30000, sha=None, **overrides):
    """The delivered-master measurement the pipeline takes from the shipped bytes."""
    entry = {"path": "clean_master.glb", "role": "master",
             "exported_triangle_count": triangles, "triangles": triangles,
             "sha256": MASTER_SHA if sha is None else sha}
    entry.update(overrides)
    return entry


def lod0_binding(triangles=30000, sha=None, **overrides):
    """Production's LOD0 artifact binding (Tier A evidence)."""
    entry = {"role": "master", "path": "clean_master.glb",
             "policy": "nexora-lod-triangles/1.0", "measured_from": "delivered_glb",
             "exported_triangle_count": triangles, "scene_triangle_count": triangles,
             "sha256": MASTER_SHA if sha is None else sha,
             "matches_scene_count": True}
    entry.update(overrides)
    return entry


def detail_map(provenance="authored", value_range=0.4, distinct=90):
    return {"created": True, "provenance": provenance,
            "pixel_stats": {"empty": False, "width": 1024, "height": 1024,
                            "value_range": value_range, "distinct_luminance": distinct}}


def full_fixture():
    return {"schema": "nexora-producer-report/1.3.0", "stages": {
        "analyze": {"analysis": {"degenerate_faces": 0, "non_manifold_edges": 0}},
        "clean": {"stats": {"degenerate_faces_after": 0}},
        "repair": {"status": "completed", "stats": {
            "non_manifold_after": 0, "object_count": 1,
            "transforms_applied": 1, "normals_recalculated": 1}},
        "shading": {"stats": {"objects": 1, "faces_smoothed": 30000, "hard_edges": 22836}},
        "material_segmentation": {"stats": {
            "attempted": True, "classes": ["paint", "glass", "rubber", "chrome"],
            "face_counts": {"paint": 12000, "glass": 3000, "rubber": 2000, "chrome": 500}}},
        "pbr_materials": {"stats": {
            "materials_processed": 1, "metallic_clamped": 3, "sanity_verified": True,
            "normal_map_evidence": detail_map("authored"),
            "roughness_map_evidence": detail_map("baked", 0.6, 40)}},
        "lightmap_uvs": {"stats": {"uv1_created": 1, "uv1_coverage": 0.185554,
                                   "albedo_uv": "UVMap", "packing": valid_packing()}},
        "ao_bake": {"stats": valid_ao()},
        "lod_generation": {"status": "completed",
                           "lod_paths": {"lod0": "master", "lod1": "vehicle_lod1.glb",
                                         "lod2": "vehicle_lod2.glb"},
                           "stats": {"lod_triangles": {"lod0": 30000, "lod1": 15000,
                                                       "lod2": 7500},
                                     "lod0_artifact": lod0_binding()}},
        "collision": {"generated": True, "triangles": 106, "type": "convex_hull"},
        "category_analysis": {"analysis": {"part_count": 1, "needs_review": False}},
    },
        # R-4l-B: the identity evidence the collision reference is proved against.
        # Without these the report can only reach Tier C, which pays nothing.
        "triangle_counts": {"pre_clean": 30000, "post_clean": 30000,
                            "lod0": "master", "lod1": "vehicle_lod1.glb",
                            "lod2": "vehicle_lod2.glb"},
        "delivered_geometry": {"artifacts": {"clean_master.glb": master_artifact()}},
    }


FINAL_STATS = {"object_count": 1, "vertex_count": 15002, "face_count": 30000,
               "triangle_count": 30000, "material_count": 5}


def fixtures():
    """(label, report, final_stats, expected_total_or_None)."""
    cases = [("full credit", full_fixture(), FINAL_STATS, 100)]
    withhold = [
        ("topology: no analyze/clean/repair", lambda r: [r["stages"].pop(k, None)
                                                         for k in ("analyze", "clean", "repair")]),
        ("normals: repair counts disagree",
         lambda r: r["stages"]["repair"]["stats"].update({"transforms_applied": 0})),
        ("shading: hard edges NaN", lambda r: r["stages"]["shading"]["stats"].update(
            {"hard_edges": NAN})),
        ("LOD: counts not monotonic", lambda r: r["stages"]["lod_generation"]["stats"][
            "lod_triangles"].update({"lod2": 20000})),
        ("LOD: no per-level counts", lambda r: r["stages"]["lod_generation"]["stats"].pop(
            "lod_triangles")),
        ("collision: not generated", lambda r: r["stages"]["collision"].update(
            {"generated": False})),
        ("collision: larger than LOD0", lambda r: r["stages"]["collision"].update(
            {"triangles": 40000})),
        ("materials: no segmentation", lambda r: r["stages"]["material_segmentation"].update(
            {"stats": {"attempted": False, "classes": [], "face_counts": {}}})),
        ("materials: bare normal counter", lambda r: r["stages"]["pbr_materials"].update(
            {"stats": {"normal_maps_created": 1, "sanity_verified": True,
                       "materials_processed": 5}})),
        ("materials: derived maps", lambda r: r["stages"]["pbr_materials"]["stats"].update(
            {"normal_map_evidence": detail_map("derived_from_albedo_luminance"),
             "roughness_map_evidence": detail_map("derived_from_albedo_luminance")})),
        ("lightmap: uv1 coverage 0.01", lambda r: r["stages"]["lightmap_uvs"]["stats"].update(
            {"uv1_coverage": 0.01})),
        ("lightmap: atlas rejected", lambda r: r["stages"]["lightmap_uvs"]["stats"][
            "packing"].update({"accepted": False})),
        ("AO: no digest", lambda r: r["stages"]["ao_bake"]["stats"].pop("saved_sha256")),
        ("AO: blank pixels", lambda r: r["stages"]["ao_bake"]["stats"]["pixel_stats"].update(
            {"mean": 0.0, "value_range": 0.0, "non_black_fraction": 0.0})),
        ("readiness: needs_review true",
         lambda r: r["stages"]["category_analysis"].update(
             {"analysis": {"needs_review": True, "parts": 1}})),
        ("readiness: flag without a count",
         lambda r: r["stages"]["category_analysis"].update(
             {"analysis": {"needs_review": False}})),
        ("readiness: absent", lambda r: r["stages"].pop("category_analysis", None)),
    ]
    for label, mutate in withhold:
        report = full_fixture()
        mutate(report)
        cases.append((label, report, FINAL_STATS, None))
    cases.append(("empty report", {}, {}, 0))
    cases.append(("stages as list", {"stages": []}, {"material_count": 1}, 3))
    cases.extend(boundary_cases())
    cases.extend(identity_cases())
    return cases


def boundary_cases():
    """Cases that sit exactly on a scoring threshold.

    A differential cannot prove parity in a band it never samples: a change from
    `non_man > 50` to `non_man > 60` is invisible to mutations that never produce
    51..60. These cases pin every threshold the contract uses, on both sides.
    """
    cases = []

    def topo(non_manifold, degenerate=0):
        report = full_fixture()
        report["stages"]["analyze"]["analysis"]["non_manifold_edges"] = non_manifold
        report["stages"]["analyze"]["analysis"]["degenerate_faces"] = degenerate
        report["stages"]["clean"]["stats"]["degenerate_faces_after"] = degenerate
        report["stages"]["repair"]["stats"]["non_manifold_after"] = non_manifold
        return report

    for value in (0, 10, 11, 50, 51, 60, 61, -1):
        cases.append(("topology non_manifold=%s" % value, topo(value), FINAL_STATS, None))
        cases.append(("topology non_manifold=%s isolated" % value,
                      {"schema": "x", "stages": {
                          "analyze": {"analysis": {"degenerate_faces": 0,
                                                   "non_manifold_edges": value}},
                          "clean": {"stats": {"degenerate_faces_after": 0}},
                          "repair": {"stats": {"non_manifold_after": value}}}},
                      {}, None))
    for value in (1, 3, 6, 7):
        cases.append(("topology degenerate=%s" % value,
                      {"schema": "x", "stages": {
                          "analyze": {"analysis": {"degenerate_faces": value,
                                                   "non_manifold_edges": 0}},
                          "clean": {"stats": {"degenerate_faces_after": value}},
                          "repair": {"stats": {"non_manifold_after": 0}}}},
                      {}, None))

    # Phase 5: the minimum of 6 is gone, so a mesh that is both degenerate and
    # badly non-manifold keeps losing points instead of stopping at 6. The totals
    # are pinned, not merely compared: parity cannot tell two implementations
    # that share a reintroduced floor from two that agree on the rubric.
    for degenerate, non_manifold, points, expected in (
            (4, 51, 5, 95), (4, 60, 5, 95), (6, 51, 3, 93),
            (6, 60, 3, 93), (7, 61, 3, 93), (1000000, 60, 3, 93)):
        cases.append(("topology degenerate=%s non_manifold=%s"
                      % (degenerate, non_manifold),
                      topo(non_manifold, degenerate), FINAL_STATS, expected,
                      {"topology": points}))

    for value in (0, 10, 11, 50, 51, 1000):
        report = full_fixture()
        report["stages"]["shading"]["stats"]["hard_edges"] = value
        cases.append(("shading hard_edges=%s" % value, report, FINAL_STATS, None))

    for value in (3, 4, 5, 105, 106, 107, 30000):
        report = full_fixture()
        report["stages"]["collision"]["triangles"] = value
        cases.append(("collision triangles=%s" % value, report, FINAL_STATS, None))

    for value in (0.019, 0.0199, 0.02, 0.0201, 1.0, 1.5, -0.1):
        report = full_fixture()
        report["stages"]["lightmap_uvs"]["stats"]["uv1_coverage"] = value
        cases.append(("lightmap coverage=%s" % value, report, FINAL_STATS, None))

    for value in (0.09, 0.0999, 0.10, 0.1001):
        report = full_fixture()
        report["stages"]["lightmap_uvs"]["stats"]["packing"]["min_coverage"] = value
        cases.append(("atlas coverage=%s" % value, report, FINAL_STATS, None))
    for value in (1.9, 2.0, 2.1):
        report = full_fixture()
        report["stages"]["lightmap_uvs"]["stats"]["packing"]["min_gap_texels"] = value
        report["stages"]["lightmap_uvs"]["stats"]["packing"]["min_gap_at_least_texels"] = None
        cases.append(("atlas gutter=%s" % value, report, FINAL_STATS, None))

    for classes in (1, 2, 3, 4):
        report = full_fixture()
        names = ["paint", "glass", "rubber", "chrome"][:classes]
        report["stages"]["material_segmentation"]["stats"]["classes"] = names
        report["stages"]["material_segmentation"]["stats"]["face_counts"] = {
            name: 100 for name in names}
        cases.append(("materials %s class(es)" % classes, report, FINAL_STATS, None))

    for mean, value_range, non_black in ((0.002, 0.4, 0.9), (0.003, 0.4, 0.9),
                                         (0.5, 0.019, 0.9), (0.5, 0.02, 0.9),
                                         (0.995, 0.4, 0.9), (0.994, 0.4, 0.9),
                                         (0.5, 0.4, 0.009), (0.5, 0.4, 0.01)):
        report = full_fixture()
        report["stages"]["ao_bake"]["stats"]["pixel_stats"].update(
            {"mean": mean, "value_range": value_range, "non_black_fraction": non_black})
        report["stages"]["ao_bake"]["stats"]["uv_coverage"] = 0.0
        cases.append(("AO pixels mean=%s range=%s nonblack=%s"
                      % (mean, value_range, non_black), report, FINAL_STATS, None))

    for distinct in (1, 2, 3):
        report = full_fixture()
        report["stages"]["pbr_materials"]["stats"]["normal_map_evidence"]["pixel_stats"][
            "distinct_luminance"] = distinct
        cases.append(("normal distinct=%s" % distinct, report, FINAL_STATS, None))

    return cases


def identity_cases():
    """R-4l-B: one case per LOD0 identity rule, with expected total AND points.

    These carry explicit expectations on purpose. A differential proves two
    implementations agree; it cannot prove the rule they agree on is right. Every
    case here is a rule the collision category must honour, so a shared mistake
    still fails the harness.
    """
    def build(mutate):
        report = full_fixture()
        mutate(report)
        return report

    def stats(report):
        return report["stages"]["lod_generation"]["stats"]

    def master(report):
        return report["delivered_geometry"]["artifacts"]["clean_master.glb"]

    def drop_binding(report):
        stats(report).pop("lod0_artifact", None)

    def drop_all_identity(report):
        drop_binding(report)
        report.pop("delivered_geometry", None)

    def set_lod0_triples(value, lod1, lod2):
        def mutate(report):
            stats(report)["lod_triangles"] = {"lod0": value, "lod1": lod1,
                                              "lod2": lod2}
        return mutate

    def derivation_dialect(report):
        drop_all_identity(report)
        stats(report)["lod_triangles_derivation"] = {
            "policy": "nexora-derivation/lod-triangles/1.0",
            "levels": {"lod0": {"recorded": 30000, "source_file": "clean_master.glb",
                                 "declared_path": "master",
                                 "role_mapping": "'master' -> 'clean_master.glb'",
                                 "sha256": MASTER_SHA}}}

    cases = [
        ("identity tier A: artifact-bound", build(lambda r: None), FINAL_STATS, 100,
         {"collision_mesh": 10}),
        ("identity tier B: delivered master", build(drop_binding), FINAL_STATS, 100,
         {"collision_mesh": 10}),
        ("identity tier B: derivation record dialect", build(derivation_dialect),
         FINAL_STATS, 100, {"collision_mesh": 10}),
        ("identity tier C: report-internal only", build(drop_all_identity), FINAL_STATS,
         95, {"collision_mesh": 0}),
        ("identity: LOD0 missing",
         build(lambda r: stats(r)["lod_triangles"].pop("lod0")), FINAL_STATS, 80,
         {"collision_mesh": 0}),
        ("identity: LOD0 malformed", build(set_lod0_triples("30000", 15000, 7500)),
         FINAL_STATS, 80, {"collision_mesh": 0}),
        ("identity: LOD0 zero", build(set_lod0_triples(0, 15000, 7500)), FINAL_STATS, 80,
         {"collision_mesh": 0}),
        ("identity: forged 1e6 against a 30000 master",
         build(set_lod0_triples(1000000, 500000, 250000)), FINAL_STATS, 80,
         {"collision_mesh": 0}),
        ("identity: stale 49985 against a 30000 master",
         build(set_lod0_triples(49985, 24992, 12496)), FINAL_STATS, 80,
         {"collision_mesh": 0}),
        ("identity: matching counts, different digests",
         build(lambda r: master(r).update({"sha256": "b" * 64})),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: substituted LOD1 as LOD0",
         build(lambda r: (set_lod0_triples(15000, 15000, 7500)(r),
                          stats(r)["lod0_artifact"].update(
                              {"exported_triangle_count": 15000,
                               "scene_triangle_count": 15000}))),
         FINAL_STATS, 80, {"collision_mesh": 0}),
        ("identity: collider count used as LOD0",
         build(set_lod0_triples(106, 15000, 7500)), FINAL_STATS, 80,
         {"collision_mesh": 0}),
        ("identity: artifact reports its own staleness",
         build(lambda r: stats(r)["lod0_artifact"].update(
             {"matches_scene_count": False, "problems": ["the reference is stale"]})),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: artifact count differs from LOD0",
         build(lambda r: stats(r)["lod0_artifact"].update(
             {"exported_triangle_count": 29999})),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: artifact path traversal",
         build(lambda r: stats(r)["lod0_artifact"].update({"path": "../clean_master.glb"})),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: artifact without a digest",
         build(lambda r: stats(r)["lod0_artifact"].update({"sha256": None})),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: conflicting final_stats",
         build(lambda r: None), dict(FINAL_STATS, triangle_count=588), 80,
         {"collision_mesh": 0}),
        ("identity: conflicting triangle_counts",
         build(lambda r: r["triangle_counts"].update({"post_clean": 20000})),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: conflicting delivered_geometry",
         build(lambda r: (drop_binding(r), master(r).update(
             {"exported_triangle_count": 29999, "triangles": 29999}))),
         FINAL_STATS, 95, {"collision_mesh": 0}),
        ("identity: delivered master without a digest",
         build(lambda r: (drop_binding(r), master(r).update({"sha256": None}))),
         FINAL_STATS, 95, {"collision_mesh": 0}),
    ]
    return cases


TOKENS = [None, "0", -1, NAN, INF, [], {}, True, False, 0, 1, 10.5, "false"]


def _leaves(node, path=()):
    if isinstance(node, dict):
        for key in node:
            yield from _leaves(node[key], path + (key,))
    elif isinstance(node, list):
        for index, item in enumerate(node):
            yield from _leaves(item, path + (index,))
    else:
        yield path


def _put(node, path, value):
    for part in path[:-1]:
        node = node[part]
    node[path[-1]] = value


def _score(rescore, report, stats):
    """Call the scorer, refusing a result the differential cannot read."""
    result = rescore.score_report(copy.deepcopy(report), dict(stats))
    validate_scorer_result(result)
    return result


def _compare(prod, rescore, report, stats):
    mine = _score(rescore, report, stats)
    theirs_report = copy.deepcopy(report)
    total, rating, breakdown = prod.calculate_quality_score(theirs_report, dict(stats))
    # Production has now said which categories it scores for this report; the
    # loop below reads one row per category from that set, so an incomplete
    # result is refused here rather than raising KeyError from inside it.
    require_scorer_categories(mine, theirs_report["score_evidence"])
    problems = []
    if mine["total"] != total:
        problems.append("total %s != %s" % (mine["total"], total))
    if mine["rating"] != rating:
        problems.append("rating %r != %r" % (mine["rating"], rating))
    if mine["breakdown"] != breakdown:
        problems.append("breakdown %r != %r" % (mine["breakdown"], breakdown))
    for category, row in theirs_report["score_evidence"].items():
        if mine["categories"][category]["reason"] != row["reason"]:
            problems.append("%s reason differs" % category)
    return problems


def run(repo_root, rescore_path, seed=20261130):
    prod = load_production(repo_root)
    try:
        rescore = load_rescore(rescore_path)
    except ScorerLoadError as error:
        # A bad --rescore path is user input, not an internal fault: report it
        # as a refusal so the CLI prints FAIL and exits 2, and the guard
        # returns 1 (it could not prove parity), instead of dying with an
        # AttributeError or SyntaxError traceback.
        return None, [str(error)]
    if getattr(rescore, "CONTRACT", None) != getattr(prod, "SCORING_POLICY_VERSION", None):
        return None, ["the standalone scorer targets %r, production is %r" % (
            getattr(rescore, "CONTRACT", None),
            getattr(prod, "SCORING_POLICY_VERSION", None))]

    failures = []
    mutations = 0
    cases = fixtures()
    try:
        for case in cases:
            label, report, stats = case[0], case[1], case[2]
            expected = case[3] if len(case) > 3 else None
            expected_breakdown = case[4] if len(case) > 4 else None
            problems = _compare(prod, rescore, report, stats)
            if expected is not None or expected_breakdown is not None:
                mine = _score(rescore, report, stats)
                if expected is not None and mine["total"] != expected:
                    problems.append("fixture %r expected %s, got %s"
                                    % (label, expected, mine["total"]))
                for category, points in (expected_breakdown or {}).items():
                    got = mine["breakdown"].get(category)
                    if got != points:
                        problems.append("fixture %r expected %s=%s, got %r"
                                        % (label, category, points, got))
            if problems:
                failures.append("%s: %s" % (label, "; ".join(problems)))

        template = full_fixture()
        leaves = list(_leaves(template))
        for path in leaves:
            for token in TOKENS:
                report = full_fixture()
                _put(report, path, token)
                mutations += 1
                problems = _compare(prod, rescore, report, FINAL_STATS)
                if problems:
                    failures.append("mutation %s=%r: %s"
                                    % (".".join(str(p) for p in path), token,
                                       "; ".join(problems[:2])))

        rng = random.Random(seed)
        for _ in range(400):
            report = full_fixture()
            for _ in range(rng.randint(1, 3)):
                _put(report, rng.choice(leaves), rng.choice(TOKENS))
            stats = dict(FINAL_STATS)
            stats[rng.choice(list(stats))] = rng.choice([None, 0, 1, 5, -1, "5", 3.0])
            mutations += 1
            problems = _compare(prod, rescore, report, stats)
            if problems:
                failures.append("random mutation: %s" % "; ".join(problems[:2]))
    except ScorerResultError as error:
        # The scorer loaded and its signature fits, but what it returned is
        # not the mapping the differential reads: that is a refusal (it could
        # not run), not a parity divergence and not an internal fault.
        return None, ["%s returned an invalid result: %s" % (rescore_path, error)]

    receipt = {
        "schema": "nexora-scorer-parity-receipt/1.0",
        "result": "exact" if not failures else "diverged",
        "production_contract_digest": contract.build_contract(repo_root)["contract_digest"],
        "production_file_sha256": contract.build_contract(repo_root)["file_sha256"],
        "rescore_sha256": contract.source_sha256(rescore_path),
        "fixtures": len(cases),
        "mutations": mutations,
        "checks_failed": len(failures),
        "failures": failures[:20],
        "recorded_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    return receipt, failures


def main(argv=None):
    parser = argparse.ArgumentParser(description="Differential parity harness.")
    parser.add_argument("--rescore", required=True)
    parser.add_argument("--out")
    parser.add_argument("--repo", default=str(REPO))
    args = parser.parse_args(argv)
    receipt, failures = run(args.repo, args.rescore)
    if receipt is None:
        for failure in failures:
            print("FAIL  %s" % failure)
        return 2
    print("parity: %s fixtures, %s mutations, %s failed"
          % (receipt["fixtures"], receipt["mutations"], receipt["checks_failed"]))
    for failure in failures[:10]:
        print("  FAILED %s" % failure)
    if args.out:
        pathlib.Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        pathlib.Path(args.out).write_text(json.dumps(receipt, indent=2) + "\n",
                                          encoding="utf-8")
        print("receipt: %s" % args.out)
    return 0 if receipt["result"] == "exact" else 1


if __name__ == "__main__":
    raise SystemExit(main())
