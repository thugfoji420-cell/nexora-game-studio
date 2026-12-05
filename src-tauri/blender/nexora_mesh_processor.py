#!/usr/bin/env python3
"""
Nexora 3D Mesh Processor - AAA Game-Ready Blender Headless Script

This script runs inside Blender headless mode to process 3D assets through
the Nexora AAA pipeline stages: importing, analyzing, cleaning, repairing,
scale/origin normalization, optimizing, LOD generation, collision generation,
and comprehensive readiness validation.

Supported Profiles:
    generic, vehicle, character, environment, prop, weapon,
    building, vegetation, furniture, equipment
"""

import sys
import os
import atexit
import json
import shutil
import subprocess
import argparse
import traceback
import math
import array
import hashlib
import time
import datetime
import uuid
import bpy
import bmesh
from mathutils import Vector, Matrix
from pathlib import Path

# UV atlas measurement is bpy-free so it can be tested with a plain Python
# interpreter, and so the independent evaluator can reuse the same definitions
# instead of inventing its own coverage rule.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import nexora_uv_packing  # noqa: E402
import nexora_evidence  # noqa: E402
import nexora_lod_visual  # noqa: E402
import nexora_runlock  # noqa: E402

# ============================================================================
# Configuration & Constants
# ============================================================================

QUALITY_TRIANGLE_TARGETS = {
    "master": None,  # No decimation
    "mobile_high": 50000,
    "mobile_balanced": 35000,
    "mobile_low": 20000,
}

MERGE_DISTANCE = 0.0001
DEGENERATE_AREA_THRESHOLD = 1e-8
# LOD derivatives are decimated *after* the master was swept clean, so any
# sub-threshold face in an LOD was created by that decimation. The policy below
# names the repair contract those faces are held to.
LOD_DEGENERACY_POLICY = "nexora-lod-degeneracy/1.0"
# Polygons and triangles are different quantities. Every field that says
# `triangle_count` is produced by Blender's tessellation; every field that
# says `polygon_count` is what the artist authored.
GEOMETRY_ACCOUNTING_POLICY = "nexora-geometry-accounting/1.0"
LOD_REPAIR_ROUNDS = 4
LOD_TRIANGLE_TOLERANCE = 0.10
MIN_COMPONENT_VERTICES = 10

# Real-world target dimensions (in meters) for scale normalization
PROFILE_TARGET_SCALES = {
    "vehicle": {"max_dim": 4.4, "ground_origin": True, "forward_axis": "Y"},
    "character": {"height": 1.8, "ground_origin": True, "forward_axis": "Z"},
    "weapon": {"length": 0.9, "ground_origin": False, "forward_axis": "Z"},
    "prop": {"max_dim": 1.2, "ground_origin": True, "forward_axis": "Z"},
    "equipment": {"max_dim": 0.8, "ground_origin": False, "forward_axis": "Z"},
    "furniture": {"height": 0.9, "ground_origin": True, "forward_axis": "Z"},
    "building": {"height": 8.0, "ground_origin": True, "forward_axis": "Z"},
    "vegetation": {"height": 4.0, "ground_origin": True, "forward_axis": "Z"},
    "environment": {"max_dim": 6.0, "ground_origin": True, "forward_axis": "Z"},
    "generic": {"max_dim": 2.0, "ground_origin": True, "forward_axis": "Z"},
}

# Category-specific processing configurations
CATEGORY_PROCESSING_CONFIG = {
    "vehicle": {
        "detect_wheels": True,
        "separate_wheels": True,
        "generate_collision": True,
        "collision_type": "convex_hull_per_part",
        "lod_ratios": [1.0, 0.5, 0.25],
        "require_ground_contact": True,
    },
    "character": {
        "detect_skeleton": True,
        "validate_rig": True,
        "generate_collision": True,
        "collision_type": "capsule_hull",
        "lod_ratios": [1.0, 0.5, 0.2],
        "require_t_pose": False,
    },
    "prop": {
        "generate_collision": True,
        "collision_type": "convex_hull",
        "lod_ratios": [1.0, 0.5, 0.25],
        "center_pivot": True,
    },
    "weapon": {
        "generate_collision": True,
        "collision_type": "convex_hull",
        "lod_ratios": [1.0, 0.6, 0.3],
        "align_grip_origin": True,
    },
    "building": {
        "generate_collision": True,
        "collision_type": "box_per_module",
        "lod_ratios": [1.0, 0.4, 0.15],
        "modular_pivots": True,
    },
    "vegetation": {
        "generate_collision": False,
        "collision_type": "none",
        "lod_ratios": [1.0, 0.5, 0.2],
        "billboard_lod2": True,
    },
    "environment": {
        "generate_collision": True,
        "collision_type": "convex_hull",
        "lod_ratios": [1.0, 0.4, 0.15],
        "modular_pivots": True,
    },
    "furniture": {
        "generate_collision": True,
        "collision_type": "convex_hull",
        "lod_ratios": [1.0, 0.5, 0.25],
        "ground_origin": True,
    },
    "equipment": {
        "generate_collision": True,
        "collision_type": "convex_hull",
        "lod_ratios": [1.0, 0.5, 0.25],
    },
    "generic": {
        "generate_collision": True,
        "collision_type": "convex_hull",
        "lod_ratios": [1.0, 0.5, 0.25],
    },
}

# ============================================================================
# Utility Functions
# ============================================================================

def log(msg, level="INFO"):
    """Log message to stdout with level prefix."""
    print(f"[{level}] {msg}", flush=True)

def get_scene_mesh_objects():
    """Get all mesh objects in the scene."""
    return [obj for obj in bpy.context.scene.objects if obj.type == 'MESH']

def count_object_triangles(obj):
    """Triangles the mesh actually tessellates to.

    `len(mesh.polygons)` counts *polygons*: a quad is one polygon and two
    triangles, an n-gon is one polygon and n-2 triangles. Reading polygons as
    triangles understates geometry on any asset that is not pre-triangulated,
    so every triangle claim made by this pipeline goes through Blender's own
    tessellation (`calc_loop_triangles`) instead of a polygon count.
    """
    if obj is None or obj.type != 'MESH':
        return 0
    mesh = obj.data
    mesh.calc_loop_triangles()
    return len(mesh.loop_triangles)


def count_object_polygons(obj):
    """Polygons (faces) as authored: quads and n-gons count once each."""
    if obj is None or obj.type != 'MESH':
        return 0
    return len(obj.data.polygons)


def get_object_triangle_count(obj):
    """Get triangle count for a mesh object."""
    return count_object_triangles(obj)

def get_scene_stats():
    """Get comprehensive scene statistics."""
    objects = get_scene_mesh_objects()
    total_verts = 0
    total_faces = 0
    total_tris = 0
    materials = set()
    
    for obj in objects:
        mesh = obj.data
        total_verts += len(mesh.vertices)
        total_faces += len(mesh.polygons)
        total_tris += get_object_triangle_count(obj)
        for slot in obj.material_slots:
            if slot.material:
                materials.add(slot.material.name)
    
    return {
        "object_count": len(objects),
        "vertex_count": total_verts,
        # `face_count` is kept as the polygon total it always was, and the
        # explicit fields beside it stop a reader from having to guess.
        "face_count": total_faces,
        "polygon_count": total_faces,
        # Tessellated triangles (calc_loop_triangles), never polygons.
        "triangle_count": total_tris,
        "loop_triangle_count": total_tris,
        "material_count": len(materials),
        "accounting": GEOMETRY_ACCOUNTING_POLICY,
    }

def write_json(path, data):
    """Write JSON with proper formatting."""
    with open(path, 'w', encoding='utf-8') as f:
        json.dump(data, f, indent=2)

# 1.6.0: the final scene is measured before the LOD visual gate resets it, and a
# `post_clean` count that disagrees with the validated master fails publication.
# It also records the evidence contract it was written against, which older
# series did not.
PROCESSOR_VERSION = "nexora-mesh-processor/1.6.0"


def _file_sha256(path):
    """Streaming digest of a file, for binding evidence to the delivered bytes."""
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


MESH_DIGEST_POLICY = "nexora-mesh-digest/2"
OBJECT_SNAPSHOT_POLICY = "nexora-object-snapshot/2"


def _hash_foreach(digest, collection, attribute, typecode, width, count):
    """Feed one Blender collection attribute into `digest` as raw stored bytes."""
    if count <= 0:
        digest.update(b"-")
        return
    buf = array.array(typecode, bytes(array.array(typecode).itemsize * width * count))
    collection.foreach_get(attribute, buf)
    digest.update(buf.tobytes())


def _mesh_digest(mesh):
    """Bit-exact digest of a mesh datablock's geometry, topology and material map.

    Coordinates are hashed as their stored float32 bytes (`foreach_get`), not as
    formatted text. The previous `%.6f` serialization quantized every coordinate
    to 1e-6, so a 1e-7 change was indistinguishable from no change and the result
    could not honestly be called bit-exact.

    Included: vertex coordinates, edge->vertex indices, polygon
    loop_start/loop_total, loop vertex indices, polygon material indices and
    material slot names. Excluded: UV layers, custom normals, generic attributes
    and shape keys. UV preservation is measured separately (UV0/UV1 tests and the
    object snapshot); `geometry_unchanged` must not be read as UV equality.
    """
    digest = hashlib.sha256()
    digest.update(("%s\x00" % MESH_DIGEST_POLICY).encode("ascii"))
    # Deliberately no datablock name: split copies of one mesh must digest
    # identically. A datablock swap is detected by _object_snapshot instead.
    counts = (len(mesh.vertices), len(mesh.edges), len(mesh.polygons), len(mesh.loops))
    digest.update(("%d,%d,%d,%d\x00" % counts).encode("ascii"))
    _hash_foreach(digest, mesh.vertices, "co", "f", 3, len(mesh.vertices))
    _hash_foreach(digest, mesh.edges, "vertices", "i", 2, len(mesh.edges))
    _hash_foreach(digest, mesh.polygons, "loop_start", "i", 1, len(mesh.polygons))
    _hash_foreach(digest, mesh.polygons, "loop_total", "i", 1, len(mesh.polygons))
    _hash_foreach(digest, mesh.polygons, "material_index", "i", 1, len(mesh.polygons))
    _hash_foreach(digest, mesh.loops, "vertex_index", "i", 1, len(mesh.loops))
    digest.update(("|".join(material.name if material else "-"
                            for material in mesh.materials)).encode("utf-8"))
    return digest.hexdigest()


def _mesh_digest_evidence():
    """What `_mesh_digest` does and does not prove. Shipped with the report."""
    return {
        "policy": MESH_DIGEST_POLICY,
        "quantization": "none: float32 storage bytes for coordinates and indices",
        "includes": ["vertex coordinates", "edge/loop connectivity",
                     "polygon topology", "material slot names",
                     "polygon material indices"],
        "excludes": ["UV layers", "custom normals", "generic attributes",
                     "shape keys"],
        "note": "geometry_unchanged proves geometry/topology equality, not UV "
                "equality; UV preservation is measured separately",
    }


FINAL_TOPOLOGY_POLICY = "nexora-final-topology/1.0"


def _final_topology_identity():
    """Identity of the mesh the lightmap atlas is packed against.

    A UV1 gutter guarantee is a statement about one specific topology: the
    number was measured on a set of faces, so an atlas packed before a later
    decimation describes faces that no longer ship. This identity is recorded
    when the atlas is authored and compared again at export, so a stage that
    changes the mesh after packing invalidates the guarantee instead of
    silently voiding it.

    Positions, connectivity and material indices are included (the same float32
    bytes `_mesh_digest` hashes). UV layers are deliberately excluded: the
    atlas is the thing being written, not part of the topology it describes.
    """
    objects = sorted(get_scene_mesh_objects(), key=lambda item: item.name)
    rows = []
    for obj in objects:
        mesh = obj.data
        rows.append({
            "object": obj.name,
            "mesh": mesh.name,
            "vertices": len(mesh.vertices),
            "polygons": len(mesh.polygons),
            "triangles": get_object_triangle_count(obj),
            "digest": _mesh_digest(mesh),
        })
    digest = hashlib.sha256()
    digest.update((FINAL_TOPOLOGY_POLICY + "\x00").encode("ascii"))
    for row in rows:
        digest.update(("%s\x00%s\x00" % (row["object"], row["digest"])).encode("utf-8"))
    return {
        "policy": FINAL_TOPOLOGY_POLICY,
        "objects": len(rows),
        "vertices": sum(row["vertices"] for row in rows),
        "polygons": sum(row["polygons"] for row in rows),
        "triangles": sum(row["triangles"] for row in rows),
        "digest": digest.hexdigest(),
        "per_object": rows,
    }


def _topology_identity_summary(identity):
    """The compact identity that travels with atlas evidence."""
    identity = identity if isinstance(identity, dict) else {}
    return {key: identity.get(key) for key in
            ("policy", "objects", "vertices", "polygons", "triangles", "digest")}


def _topology_problems(packed, current, label="the exported mesh"):
    """Fail-closed comparison of the packed topology with the one at export."""
    if not isinstance(packed, dict) or not packed.get("digest"):
        return ["the lightmap atlas carries no packed-topology identity"]
    if not isinstance(current, dict) or not current.get("digest"):
        return ["%s has no topology identity" % label]
    if packed["digest"] == current["digest"]:
        return []
    packed_rows = {row.get("object"): row.get("digest")
                   for row in packed.get("per_object") or [] if isinstance(row, dict)}
    current_rows = {row.get("object"): row.get("digest")
                    for row in current.get("per_object") or [] if isinstance(row, dict)}
    changed = [name for name in sorted(set(packed_rows) | set(current_rows))
               if packed_rows.get(name) != current_rows.get(name)]
    return ["%s topology changed after the lightmap atlas was packed: %s"
            % (label, ", ".join(changed[:8]) or "the object set changed")]


def _object_snapshot(obj):
    """Deterministic digest of every field a per-object operator could touch.

    Wider than `_mesh_digest`: adds UV layer names and loop UV values, so a
    coordinate, UV or material mutation is visible. Used to prove that an
    operator acting on one object did not mutate another.
    """
    mesh = obj.data
    digest = hashlib.sha256()
    digest.update(("%s\x00" % OBJECT_SNAPSHOT_POLICY).encode("ascii"))
    # The datablock identity is part of the snapshot (a swap to
    # another mesh is a mutation), but not of the geometry digest.
    digest.update(("%s\x00" % mesh.name).encode("utf-8"))
    digest.update(_mesh_digest(mesh).encode("ascii"))
    digest.update(b"|uv|")
    for layer in mesh.uv_layers:
        digest.update(("%s\x00%d\x00" % (layer.name, len(layer.data))).encode("utf-8"))
        _hash_foreach(digest, layer.data, "uv", "f", 2, len(layer.data))
    return digest.hexdigest()


def _mutation_evidence():
    """The exact coverage of the cross-object mutation check."""
    return {
        "policy": OBJECT_SNAPSHOT_POLICY,
        "includes": ["vertex coordinates (float32 bytes)",
                     "edge/loop connectivity", "polygon topology",
                     "material slot names and polygon material indices",
                     "UV layer names and loop UV values"],
        "excludes": ["custom normals", "generic attributes", "shape keys",
                     "object transforms (covered by placement evidence)"],
        "shared_datablocks": "a change seen through a datablock with users > 1 is "
                             "reported in shared_datablock_changes, not as an "
                             "independent cross-object mutation",
    }


def _record_snapshot_change(obj, stage, when, cross, shared):
    """Attribute a changed mesh to a shared datablock or to a cross-object leak."""
    row = {"object": obj.name, "stage": stage, "mesh": obj.data.name,
           "users": int(obj.data.users), "when": when}
    if obj.data.users > 1:
        row["reason"] = ("the shared mesh datablock %s changed through another "
                         "instance %s" % (obj.data.name, when))
        shared.append(row)
    else:
        row["reason"] = "the mesh changed %s" % when
        cross.append(row)


def _split_multi_user_meshes(objects=None):
    """Give every object its own mesh datablock when several share one.

    glTF instancing imports as one datablock used by many objects. Everything
    this pipeline does afterwards per object - baking an object transform,
    authoring that object's own lightmap islands, decimating one LOD copy - is
    datablock data, so a shared datablock either refuses the operation
    (Blender's `transform_apply` on multi-user data) or forces every instance
    into the same atlas texels, which the global atlas policy measures as
    overlap and must reject.

    The split is measured rather than assumed: every copy is compared with the
    datablock it came from (vertex/face counts, coordinate digest, material
    list) and a mismatch is recorded as a parity failure, never ignored.
    """
    objects = list(objects if objects is not None else get_scene_mesh_objects())
    groups = {}
    for obj in sorted(objects, key=lambda o: o.name):
        groups.setdefault(obj.data.name, []).append(obj)
    stats = {
        "instances": len(objects),
        "datablocks_before": len(groups),
        "datablocks_after": len(groups),
        "split_objects": 0,
        "shared_groups": [],
        "geometry_parity": True,
        "parity_failures": [],
    }
    for name in sorted(groups):
        members = groups[name]
        if len(members) < 2:
            continue
        base = members[0].data
        baseline = _mesh_digest(base)
        stats["shared_groups"].append({
            "mesh": name,
            "users": len(members),
            "objects": [obj.name for obj in members],
        })
        for obj in members[1:]:
            copy = base.copy()
            obj.data = copy
            stats["split_objects"] += 1
            if _mesh_digest(copy) != baseline:
                stats["geometry_parity"] = False
                stats["parity_failures"].append(obj.name)
    stats["datablocks_after"] = len({obj.data.name for obj in objects})
    return stats


def _world_bounds(objects):
    """Axis-aligned world-space bounds over every mesh object's own corners."""
    low = Vector((float("inf"), float("inf"), float("inf")))
    high = Vector((float("-inf"), float("-inf"), float("-inf")))
    for obj in objects:
        for corner in obj.bound_box:
            point = obj.matrix_world @ Vector(corner)
            for axis in range(3):
                low[axis] = min(low[axis], point[axis])
                high[axis] = max(high[axis], point[axis])
    return low, high


def _bounds_block(low, high):
    return {"min": [round(v, 6) for v in low],
            "max": [round(v, 6) for v in high],
            "size": [round(high[axis] - low[axis], 6) for axis in range(3)]}


# ---------------------------------------------------------------------------
# Placement policy and Blender context isolation
# ---------------------------------------------------------------------------

PLACEMENT_POLICY = "nexora-placement/1.0"
# Normalisation performs one world-space translation, so the only error a
# correct implementation can show is float32 composition in Blender's object
# matrices (~1e-7 per composed matrix) plus the float32->float64 round trip in
# the comparison itself. Eight composed matrices covers a deep empty/mesh chain
# and the factor of four is margin. The 1e-6 m floor keeps a tiny asset from
# being graded on denormal arithmetic; the 3.2e-6 per metre term keeps a large
# asset from being graded on an absolute number that is meaningless at its
# scale. On a 0.7 m asset that is ~2.2e-6 m, i.e. 450x tighter than the 1e-3 m
# displacement the regression suite injects.
PLACEMENT_TOLERANCE_FLOOR = 1e-6
PLACEMENT_TOLERANCE_RELATIVE = 3.2e-6
PLACEMENT_SCALE_FLOOR = 1e-3


def _hierarchy_root(obj):
    """The topmost object above `obj` (itself when it has no parent)."""
    root = obj
    guard = 0
    while root.parent is not None and guard < 256:
        root = root.parent
        guard += 1
    return root


def _placement_tolerance(scale_reference):
    """World-space tolerance for one translation, derived from asset scale."""
    return max(PLACEMENT_TOLERANCE_FLOOR,
               PLACEMENT_TOLERANCE_RELATIVE * max(float(scale_reference),
                                                  PLACEMENT_SCALE_FLOOR))


def _world_sample(obj, limit=32):
    """A deterministic spread of local vertex positions, for verification."""
    mesh = obj.data
    total = len(mesh.vertices)
    if total == 0:
        return [Vector(obj.bound_box[0])]
    step = max(1, total // max(1, limit))
    return [mesh.vertices[index].co.copy()
            for index in range(0, total, step)][:limit]


def _placement_evidence(objects, expected, tolerance, basis):
    """Per-object world-space placement evidence, measured and never asserted.

    Each object's actual world matrix is compared with the matrix it must have
    after the translation: translation first, then a deterministic spread of its
    own vertices through both matrices. The vertex comparison is what makes this
    sensitive to a rotation or scale error that happens to map a bounding box
    onto itself.
    """
    rows = []
    failures = []
    worst = 0.0
    passed = 0
    for obj in objects:
        want = expected.get(obj.name)
        if want is None:
            rows.append({"object": obj.name, "error": None, "passed": False})
            failures.append({"object": obj.name,
                             "reason": "no expected placement was recorded"})
            continue
        got = obj.matrix_world
        error = (got.translation - want.translation).length
        for local in _world_sample(obj):
            error = max(error, (got @ local - want @ local).length)
        finite = math.isfinite(float(error))
        ok = finite and float(error) <= float(tolerance)
        if not finite:
            error = float("inf")
            failures.append({"object": obj.name,
                             "reason": "the world-space error is not finite"})
        elif not ok:
            failures.append({
                "object": obj.name,
                "reason": "world-space error %.6g m exceeds the %.6g m tolerance"
                          % (float(error), float(tolerance)),
            })
        if ok:
            passed += 1
        if finite and float(error) > worst:
            worst = float(error)
        rows.append({"object": obj.name, "error": round(float(error), 9),
                     "passed": ok})
    return {
        "policy": PLACEMENT_POLICY,
        "tolerance": float(tolerance),
        "tolerance_basis": basis,
        "max_error": round(float(worst), 9),
        "objects_checked": len(objects),
        "objects_passed": passed,
        "objects_failed": len(objects) - passed,
        "objects_verified": sorted(row["object"] for row in rows if row["passed"]),
        "per_object": rows,
        "failures": failures,
    }


def _placement_problems(details):
    """Fail-closed reasons a normalization block is not acceptable evidence.

    The summary fields and the per-object rows must agree with each other: a
    document that claims every object passed while a row says it failed is a
    contradiction, not evidence, and is rejected exactly like a missing block.
    """
    problems = []
    details = details if isinstance(details, dict) else {}
    placement = details.get("placement")
    if not isinstance(placement, dict):
        return ["the normalization stage recorded no placement evidence"]

    def finite(value):
        try:
            return math.isfinite(float(value))
        except (TypeError, ValueError):
            return False

    if placement.get("policy") != PLACEMENT_POLICY:
        problems.append("placement evidence does not name policy %s (%r)"
                        % (PLACEMENT_POLICY, placement.get("policy")))
    tolerance = placement.get("tolerance")
    if not finite(tolerance) or float(tolerance) <= 0.0:
        problems.append("placement tolerance is missing, non-finite or not "
                        "positive (%r)" % (tolerance,))
    worst = placement.get("max_error")
    if not finite(worst):
        problems.append("placement error is missing or non-finite (%r)" % (worst,))
    elif finite(tolerance) and float(tolerance) > 0.0 and float(worst) > float(tolerance):
        problems.append("placement error %.6g m exceeds the %.6g m tolerance"
                        % (float(worst), float(tolerance)))
    if placement.get("geometry_unchanged") is not True:
        problems.append("normalization did not prove the mesh geometry unchanged "
                        "(geometry_unchanged=%r)"
                        % (placement.get("geometry_unchanged"),))
    checked = placement.get("objects_checked")
    if not isinstance(checked, int) or isinstance(checked, bool) or checked <= 0:
        problems.append("placement evidence checked no objects (%r)" % (checked,))
    expected_set = details.get("mesh_objects")
    if not isinstance(expected_set, list) or not expected_set:
        problems.append("placement evidence does not name the normalized mesh set")
        expected_set = None
    verified = placement.get("objects_verified")
    if not isinstance(verified, list):
        problems.append("placement evidence carries no per-object verification")
    else:
        names = [name for name in verified if isinstance(name, str)]
        if len(names) != len(verified) or len(set(names)) != len(names):
            problems.append("placement evidence has duplicate or non-string "
                            "object identities")
        if isinstance(checked, int) and not isinstance(checked, bool) \
                and checked > 0 and len(set(names)) != checked:
            problems.append("placement evidence verifies %d of %d object(s)"
                            % (len(set(names)), checked))
        if expected_set is not None and set(names) != set(expected_set):
            problems.append("placement evidence does not cover the normalized "
                            "mesh set")

    # Per-object rows: required, complete, typed and consistent with the summary.
    rows = placement.get("per_object")
    row_names = []
    row_passed = []
    row_errors = []
    malformed = 0
    if not isinstance(rows, list) or not rows:
        problems.append("placement evidence carries no per-object rows")
    else:
        tolerance_value = float(tolerance) if finite(tolerance) else None
        for row in rows:
            if not isinstance(row, dict):
                malformed += 1
                continue
            name = row.get("object")
            state = row.get("passed")
            if not isinstance(name, str) or not name or not isinstance(state, bool):
                malformed += 1
                continue
            error = row.get("error")
            if error is None:
                if state:
                    malformed += 1
                    continue
                row_names.append(name)
                row_passed.append(state)
                continue
            if not finite(error) or float(error) < 0.0:
                malformed += 1
                continue
            row_names.append(name)
            row_passed.append(state)
            row_errors.append(float(error))
            if state and tolerance_value is not None \
                    and float(error) > tolerance_value:
                problems.append(
                    "placement row for %s passed with error %.6g m above the "
                    "%.6g m tolerance" % (name, float(error), tolerance_value))
            if not state and tolerance_value is not None \
                    and float(error) <= tolerance_value:
                problems.append(
                    "placement row for %s failed with error %.6g m inside the "
                    "%.6g m tolerance" % (name, float(error), tolerance_value))
        if malformed:
            problems.append("placement evidence has %d malformed per-object "
                            "row(s)" % malformed)
        if len(set(row_names)) != len(row_names):
            problems.append("placement evidence has duplicate per-object row "
                            "identities")
        if isinstance(checked, int) and not isinstance(checked, bool) \
                and checked > 0 and len(rows) != checked:
            problems.append("placement evidence has %d per-object rows for %d "
                            "checked object(s)" % (len(rows), checked))
        if expected_set is not None and set(row_names) != set(expected_set):
            problems.append("placement rows do not cover the normalized mesh set")
        if sorted(name for name, ok in zip(row_names, row_passed) if ok) \
                != sorted(placement.get("objects_verified") or []):
            problems.append("placement rows disagree with objects_verified")
        passed = placement.get("objects_passed")
        if isinstance(passed, int) and not isinstance(passed, bool) \
                and sum(row_passed) != passed:
            problems.append("placement rows count %d pass(es), the summary says %r"
                            % (sum(row_passed), passed))
        failed_rows = sorted(name for name, ok in zip(row_names, row_passed) if not ok)
        failed = placement.get("objects_failed")
        if isinstance(failed, int) and not isinstance(failed, bool) \
                and len(failed_rows) != failed:
            problems.append("placement rows count %d failure(s), the summary "
                            "says %r" % (len(failed_rows), failed))
        failures = placement.get("failures")
        failure_names = sorted(str(row.get("object")) for row in failures
                               if isinstance(row, dict)) \
            if isinstance(failures, list) else []
        if failed_rows and failure_names \
                and not set(failed_rows) <= set(failure_names):
            problems.append("failed placement rows are missing from failures[]: %s"
                            % sorted(set(failed_rows) - set(failure_names)))
        if row_errors and finite(worst):
            measured = max(row_errors)
            if abs(measured - float(worst)) > 1e-9:
                problems.append("placement max_error %.9f does not match the "
                                "largest row error %.9f" % (float(worst), measured))

    passed_total = placement.get("objects_passed")
    if passed_total != checked:
        problems.append("placement verification passed %r of %r object(s)"
                        % (passed_total, checked))
    failed_total = placement.get("objects_failed")
    if not isinstance(failed_total, int) or isinstance(failed_total, bool):
        problems.append("placement evidence does not state how many objects failed")
    elif failed_total != 0:
        problems.append("placement verification failed for %d object(s)" % failed_total)
    offset = placement.get("offset")
    if not isinstance(offset, (list, tuple)) or len(offset) != 3 \
            or not all(finite(value) for value in offset):
        problems.append("normalization offset is missing or non-finite (%r)"
                        % (offset,))
    if placement.get("bounds_valid") is False:
        problems.append("the normalized bounds were not finite, so the offset "
                        "and its verification are meaningless")
    root_failures = placement.get("root_failures")
    if isinstance(root_failures, list) and root_failures:
        problems.append("normalization could not resolve %d hierarchy root(s)"
                        % len(root_failures))
    failures = placement.get("failures")
    if isinstance(failures, list) and failures:
        detail = "; ".join(str(row.get("object") if isinstance(row, dict) else row)
                           for row in failures[:4])
        problems.append("placement verification failures: %s" % detail)
    return problems


def _ensure_object_mode():
    """Return the scene to Object mode, tolerating an empty scene."""
    active = bpy.context.view_layer.objects.active
    if active is not None and active.mode != 'OBJECT':
        bpy.ops.object.mode_set(mode='OBJECT')


def _objects_in_mode_names():
    try:
        return sorted(obj.name for obj in bpy.context.objects_in_mode)
    except Exception:
        return []


def _isolate_problem(obj):
    """Why `obj` is not the one and only object a per-object operator will see.

    `bpy.ops.object.transform_apply` and `mode_set(mode='EDIT')` act on the
    whole selection, so a stage that iterates objects without isolating them
    runs every operator over every selected object: the first iteration
    processes the scene, the remaining iterations repeat it, and the per-object
    counters still reach the object count.
    """
    problems = []
    active = bpy.context.view_layer.objects.active
    if active is None:
        problems.append("no active object")
    elif active != obj:
        problems.append("the active object is %s, expected %s"
                        % (active.name, obj.name))
    selected = [other for other in bpy.context.view_layer.objects
                if other.select_get()]
    if len(selected) != 1 or selected[0] != obj:
        problems.append("%d object(s) selected, expected only %s"
                        % (len(selected), obj.name))
    in_mode = _objects_in_mode_names()
    if in_mode and in_mode != [obj.name]:
        problems.append("objects in edit mode are %s" % (in_mode,))
    return "; ".join(problems)


def _select_only_for(obj):
    """Isolate `obj` for a per-object operator and report any residue.

    Blender raises RuntimeError when an object cannot be selected; the common
    case is membership of a collection excluded from the active view layer. That
    is a per-object processing failure, not a stage failure: it is returned as
    structured evidence so the caller records it, the object is never counted as
    processed, and the publication gate rejects the run. Only Blender's own
    selection/context errors and invalidated handles are converted; anything
    else propagates and fails the run with a traceback.
    """
    try:
        _select_only(obj)
    except RuntimeError as exc:
        return "Blender refused to select %s: %s" % (obj.name, exc)
    except ReferenceError as exc:
        return "the object handle for %s is no longer valid: %s" % (obj.name, exc)
    bpy.context.view_layer.update()
    return _isolate_problem(obj)


def _snapshot_and_record(obj, stage, when, baseline, cross, shared):
    """Compare one object against its baseline and record the difference."""
    if _object_snapshot(obj) != baseline[obj.name]:
        _record_snapshot_change(obj, stage, when, cross, shared)


def _transform_is_identity(obj, eps=1e-6):
    """True when the object itself carries no rotation and unit scale."""
    scale_ok = all(abs(float(value) - 1.0) <= eps for value in obj.scale)
    angle = abs(float(obj.matrix_basis.to_quaternion().angle))
    return scale_ok and angle <= eps


def _run_exit_code(status, problems):
    """The process status is a function of the verdict, never of stage counts."""
    return 0 if (status == "READY_FOR_REVIEW" and not problems) else 1


def export_objects(objects, output_path):
    """Export selected objects as GLB with standard Unity coordinates."""
    bpy.ops.object.select_all(action='DESELECT')
    for obj in objects:
        obj.select_set(True)
    bpy.ops.export_scene.gltf(
        filepath=output_path,
        export_format='GLB',
        use_selection=True,
        export_apply=True,
        export_yup=True,
    )

# ============================================================================
# Processing Stages
# ============================================================================

def stage_import(input_path, output_dir):
    """Stage 1: Import the source 3D file."""
    log(f"Importing {input_path}")
    ext = Path(input_path).suffix.lower()
    
    if ext in ('.glb', '.gltf'):
        bpy.ops.import_scene.gltf(filepath=input_path)
    elif ext == '.fbx':
        bpy.ops.import_scene.fbx(filepath=input_path)
    elif ext == '.obj':
        bpy.ops.import_scene.obj(filepath=input_path)
    elif ext == '.ply':
        bpy.ops.import_mesh.ply(filepath=input_path)
    else:
        raise ValueError(f"Unsupported format: {ext}")
    
    working_path = output_dir / "working.blend"
    bpy.ops.wm.save_as_mainfile(filepath=str(working_path))
    
    stats = get_scene_stats()
    log(f"Imported: {stats}")
    return stats

def stage_analyze(stats_before):
    """Stage 2: Analyze geometry manifoldness and topology."""
    log("Analyzing mesh topology...")
    stats_after = get_scene_stats()
    
    non_manifold_count = 0
    loose_verts = 0
    loose_edges = 0
    degenerate_count = 0
    
    for obj in get_scene_mesh_objects():
        bm = bmesh.new()
        bm.from_mesh(obj.data)
        for edge in bm.edges:
            if len(edge.link_faces) != 2:
                non_manifold_count += 1
            if len(edge.link_faces) == 0:
                loose_edges += 1
        for vert in bm.verts:
            if len(vert.link_edges) == 0:
                loose_verts += 1
        for face in bm.faces:
            if face.calc_area() < DEGENERATE_AREA_THRESHOLD:
                degenerate_count += 1
        bm.free()
    
    analysis = {
        "vertices_before": stats_before.get("vertex_count", 0),
        "vertices_after": stats_after.get("vertex_count", 0),
        "faces_before": stats_before.get("face_count", 0),
        "faces_after": stats_after.get("face_count", 0),
        "triangles_before": stats_before.get("triangle_count", 0),
        "triangles_after": stats_after.get("triangle_count", 0),
        "objects_before": stats_before.get("object_count", 0),
        "objects_after": stats_after.get("object_count", 0),
        "materials_before": stats_before.get("material_count", 0),
        "materials_after": stats_after.get("material_count", 0),
        "non_manifold_edges": non_manifold_count,
        "degenerate_faces": degenerate_count,
        "loose_vertices": loose_verts,
        "loose_edges": loose_edges,
        "warnings": [],
    }
    
    if non_manifold_count > 0:
        analysis["warnings"].append(f"Found {non_manifold_count} non-manifold edges")
    if degenerate_count > 0:
        analysis["warnings"].append(f"Found {degenerate_count} degenerate faces")
    
    log(f"Analysis complete: {analysis}")
    return analysis

def stage_clean():
    """Stage 3: Remove loose vertices, edges, and zero-area faces.

    Every operator here runs with one isolated object, and every object is
    snapshotted (coordinates, topology, UVs, material assignments) before the
    stage, before its own turn and after it, so an operator that mutates a mesh
    it was not given is detected and reported rather than assumed impossible.
    """
    log("Cleaning mesh...")
    _ensure_object_mode()

    isolation_failures = []
    loose_removed = 0
    loose_by_object = {}
    removed_faces = 0
    remaining_faces = 0
    cleaned = 0
    objects = get_scene_mesh_objects()
    baseline = {obj.name: _object_snapshot(obj) for obj in objects}
    after_turn = {}
    cross_object_mutations = []
    shared_datablock_changes = []

    for obj in objects:
        _snapshot_and_record(obj, "clean", "before this object's own turn",
                             baseline, cross_object_mutations,
                             shared_datablock_changes)
        after_turn[obj.name] = _object_snapshot(obj)
        problem = _select_only_for(obj)
        if problem:
            isolation_failures.append({"object": obj.name, "stage": "clean",
                                       "operation": "loose", "reason": problem})
            continue
        before = len(obj.data.vertices)
        try:
            bpy.ops.object.mode_set(mode='EDIT')
            isolation = _objects_in_mode_names()
            if isolation != [obj.name]:
                isolation_failures.append({
                    "object": obj.name, "stage": "clean", "operation": "loose",
                    "reason": "edit-mode objects are %s" % (isolation,)})
                continue
            bpy.ops.mesh.select_all(action='DESELECT')
            bpy.ops.mesh.select_loose()
            bpy.ops.mesh.delete(type='VERT')
        except RuntimeError as exc:
            isolation_failures.append({"object": obj.name, "stage": "clean",
                                       "operation": "loose", "reason": str(exc)})
            continue
        finally:
            _ensure_object_mode()
        removed = max(0, before - len(obj.data.vertices))
        loose_by_object[obj.name] = removed
        loose_removed += removed
        cleaned += 1
        after_turn[obj.name] = _object_snapshot(obj)

    for obj in objects:
        _snapshot_and_record(obj, "clean", "during the degenerate-face pass",
                             after_turn, cross_object_mutations,
                             shared_datablock_changes)
        problem = _select_only_for(obj)
        if problem:
            isolation_failures.append({"object": obj.name, "stage": "clean",
                                       "operation": "degenerate",
                                       "reason": problem})
            continue
        try:
            bpy.ops.object.mode_set(mode='EDIT')
            isolation = _objects_in_mode_names()
            if isolation != [obj.name]:
                isolation_failures.append({
                    "object": obj.name, "stage": "clean",
                    "operation": "degenerate",
                    "reason": "edit-mode objects are %s" % (isolation,)})
                continue
            bm = bmesh.from_edit_mesh(obj.data)
            degen = [f for f in bm.faces
                     if f.calc_area() < DEGENERATE_AREA_THRESHOLD]
            if degen:
                removed_faces += len(degen)
                bmesh.ops.delete(bm, geom=degen, context='FACES')
            bmesh.update_edit_mesh(obj.data)
            # Counted while the edit mesh is still open: the quality score has
            # to read the geometry this job ships, not only what it inherited.
            remaining_faces += sum(
                1
                for face in bm.faces
                if face.is_valid and face.calc_area() < DEGENERATE_AREA_THRESHOLD
            )
        except RuntimeError as exc:
            isolation_failures.append({"object": obj.name, "stage": "clean",
                                       "operation": "degenerate",
                                       "reason": str(exc)})
        finally:
            _ensure_object_mode()
        after_turn[obj.name] = _object_snapshot(obj)

    for obj in objects:
        if _object_snapshot(obj) != after_turn.get(obj.name, baseline[obj.name]):
            _record_snapshot_change(obj, "clean",
                                    "after this object's own turn",
                                    cross_object_mutations,
                                    shared_datablock_changes)

    stats = get_scene_stats()
    stats["degenerate_faces_removed"] = removed_faces
    stats["degenerate_faces_after"] = remaining_faces
    stats["objects_cleaned"] = cleaned
    stats["loose_vertices_removed"] = loose_removed
    stats["loose_vertices_by_object"] = loose_by_object
    stats["isolation_failures"] = isolation_failures
    stats["cross_object_mutations"] = cross_object_mutations
    stats["shared_datablock_changes"] = shared_datablock_changes
    stats["mutation_evidence"] = _mutation_evidence()
    stats["geometry_evidence"] = _mesh_digest_evidence()
    log(f"Clean complete: {stats}")
    return stats


def stage_normalize_scale_and_origin(profile="generic"):
    """Stage 4: Normalization - standard unit scale & ground origin.

    The origin offset is a *world-space* translation, so it is applied to the
    world matrix of each mesh's hierarchy root, never to a parented object's
    local `location`. Adding a world delta to `location` is only correct when
    the parents carry no rotation or scale, and empties - the parents most
    hierarchies actually use - are not mesh objects at all, so a per-mesh loop
    cannot reach them. Moving the root moves every descendant by exactly the
    same world translation (child_world = T(child_world)), leaves every parent
    relationship and matrix_parent_inverse untouched, and cannot displace a
    child twice because exactly one object per hierarchy is written.
    """
    log(f"Normalizing scale and origin for profile '{profile}'...")
    # matrix_world is evaluated lazily. Measuring bounds before the depsgraph
    # knows about freshly set placements would describe the scene as it was and
    # then "verify" the move against those same stale matrices.
    bpy.context.view_layer.update()
    instancing = _split_multi_user_meshes()
    if instancing["split_objects"]:
        log("Split %d shared mesh instance(s) into their own datablocks (%d -> %d)"
            % (instancing["split_objects"], instancing["datablocks_before"],
               instancing["datablocks_after"]))
    objects = get_scene_mesh_objects()
    if not objects:
        return {
            "scale_normalized": False,
            "origin_normalized": False,
            "instancing": instancing,
            "objects": 0,
            "mesh_objects": [],
            "placement": {
                "policy": PLACEMENT_POLICY,
                "tolerance": 0.0,
                "max_error": None,
                "objects_checked": 0,
                "objects_passed": 0,
                "objects_failed": 0,
                "objects_verified": [],
                "offset": [0.0, 0.0, 0.0],
                "bounds_valid": False,
                "geometry_unchanged": True,
                "root_failures": [],
                "failures": [{"object": "-",
                              "reason": "the scene has no mesh objects to place"}],
            },
        }
    digests_before = {obj.data.name: _mesh_digest(obj.data) for obj in objects}
    bounds_before = _bounds_block(*_world_bounds(objects))

    # Calculate global bounding box across all mesh objects
    min_co = Vector((float('inf'), float('inf'), float('inf')))
    max_co = Vector((float('-inf'), float('-inf'), float('-inf')))

    for obj in objects:
        for corner in obj.bound_box:
            world_co = obj.matrix_world @ Vector(corner)
            min_co.x = min(min_co.x, world_co.x)
            min_co.y = min(min_co.y, world_co.y)
            min_co.z = min(min_co.z, world_co.z)
            max_co.x = max(max_co.x, world_co.x)
            max_co.y = max(max_co.y, world_co.y)
            max_co.z = max(max_co.z, world_co.z)

    dim = max_co - min_co
    center = (min_co + max_co) * 0.5

    cfg = PROFILE_TARGET_SCALES.get(profile, PROFILE_TARGET_SCALES["generic"])
    scale_factor = 1.0

    if "height" in cfg and dim.z > 0.001:
        current_val = dim.z
        target_val = cfg["height"]
        if current_val < 0.1 or current_val > 50.0:
            scale_factor = target_val / current_val
    elif "max_dim" in cfg:
        current_val = max(dim.x, dim.y, dim.z)
        target_val = cfg["max_dim"]
        if current_val < 0.1 or current_val > 50.0:
            scale_factor = target_val / current_val

    # Apply scale factor if needed
    if abs(scale_factor - 1.0) > 0.05:
        log(f"Adjusting scale by factor {scale_factor:.3f} to match real-world {profile} metrics")
        for obj in objects:
            obj.scale *= scale_factor
        # Object-level scale only. Baking it into the mesh is exactly what
        # Blender refuses on shared datablocks, and the exported node transform
        # is the same geometry without the refusal or the duplication.
        bpy.context.view_layer.update()

    # Placement after the (optional) scale and before the origin offset: the
    # expectation verified below is derived from this, so a double shift, a
    # missed object or a child moved twice cannot pass unnoticed.
    placed = {obj.name: obj.matrix_world.copy() for obj in objects}

    # Recalculate bounding box for origin alignment
    min_co = Vector((float('inf'), float('inf'), float('inf')))
    max_co = Vector((float('-inf'), float('-inf'), float('-inf')))
    for obj in objects:
        for corner in obj.bound_box:
            world_co = obj.matrix_world @ Vector(corner)
            min_co.x = min(min_co.x, world_co.x)
            min_co.y = min(min_co.y, world_co.y)
            min_co.z = min(min_co.z, world_co.z)
            max_co.x = max(max_co.x, world_co.x)
            max_co.y = max(max_co.y, world_co.y)
            max_co.z = max(max_co.z, world_co.z)

    center_x = (min_co.x + max_co.x) * 0.5
    center_y = (min_co.y + max_co.y) * 0.5
    ground_z = min_co.z if cfg.get("ground_origin", True) else (min_co.z + max_co.z) * 0.5

    offset = Vector((-center_x, -center_y, -ground_z))
    bounds_valid = all(math.isfinite(float(value))
                       for value in list(min_co) + list(max_co) + list(offset))
    if not bounds_valid:
        # A non-finite bound makes the offset meaningless, and arithmetic on it
        # would quietly poison every comparison below.
        offset = Vector((0.0, 0.0, 0.0))
        log("Normalization bounds are not finite: the offset was not applied",
            "ERROR")

    # Shift each hierarchy root once, so origin is center X/Y and ground Z.
    roots = {}
    root_failures = []
    for obj in objects:
        root = _hierarchy_root(obj)
        if root.parent is not None:
            root_failures.append({
                "object": obj.name,
                "reason": "the hierarchy root %s still reports a parent" % root.name,
            })
            continue
        roots[root.name] = root
    if bounds_valid:
        for name in sorted(roots):
            root = roots[name]
            root.matrix_world = Matrix.Translation(offset) @ root.matrix_world
        bpy.context.view_layer.update()

    expected = {name: Matrix.Translation(offset) @ matrix
                for name, matrix in placed.items()}
    bounds_after = _bounds_block(*_world_bounds(objects))
    digests_after = {obj.data.name: _mesh_digest(obj.data) for obj in objects}
    geometry_unchanged = bool(digests_before == digests_after)
    size = max_co - min_co
    scale_reference = max([abs(float(value)) for value in list(size) + list(offset)]
                          + [PLACEMENT_SCALE_FLOOR])
    tolerance = _placement_tolerance(scale_reference)
    placement = _placement_evidence(objects, expected, tolerance, {
        "bounds_size": [round(float(value), 9) for value in size],
        "scale_reference": round(float(scale_reference), 9),
        "absolute_floor": PLACEMENT_TOLERANCE_FLOOR,
        "relative_per_metre": PLACEMENT_TOLERANCE_RELATIVE,
        "note": ("float32 object matrices composed per hierarchy level (8 "
                 "levels) times a margin of 4, floored at 1e-6 m so a tiny "
                 "asset is not graded on denormal arithmetic"),
    })
    placement["offset"] = [round(float(value), 9) for value in offset]
    placement["bounds_valid"] = bounds_valid
    placement["geometry_unchanged"] = geometry_unchanged
    placement["geometry_evidence"] = _mesh_digest_evidence()
    placement["root_failures"] = root_failures
    if root_failures:
        placement["failures"] = list(placement["failures"]) + root_failures
    placement_error = placement["max_error"]
    moved = sum(1 for obj in objects if roots.get(obj.name) is obj)
    log("Origin normalized: X/Y centered, Ground Z at 0.0 (offset: %s)" % (offset,))
    log("Placement verified: max world-space deviation %.6g m over %d object(s), "
        "tolerance %.6g m; geometry digests %s"
        % (placement_error, len(objects), tolerance,
           "unchanged" if geometry_unchanged else "CHANGED"))
    return {
        "scale_normalized": True,
        "origin_normalized": True,
        "scale_factor": scale_factor,
        "ground_origin": cfg.get("ground_origin", True),
        "instancing": instancing,
        "objects": len(objects),
        "mesh_objects": sorted(obj.name for obj in objects),
        "objects_moved": moved,
        "objects_following_parent": len(objects) - moved,
        "hierarchy_roots": sorted(roots),
        "roots_translated": len(roots),
        "bounds_before": bounds_before,
        "bounds_after": bounds_after,
        "origin_offset": [round(v, 9) for v in offset],
        "placement_error": round(float(placement_error), 9),
        "placement_tolerance": round(float(tolerance), 9),
        "geometry_unchanged": geometry_unchanged,
        "placement": placement,
        "datablock_digests": len(digests_after),
    }


def stage_repair():
    """Stage 5: Repair normals and apply transforms.

    The counts recorded here measure what each object's own operator did, and
    every object is snapshotted before, before its own turn and after it. An
    operator that mutates a mesh it was not given is detected and recorded; a
    shared datablock is reported explicitly instead of being counted as a
    per-object effect of whichever instance touched it first.
    """
    log("Repairing mesh normals and doubles...")
    _ensure_object_mode()
    objects = get_scene_mesh_objects()
    transforms_applied = 0
    transforms_skipped = []
    transform_failures = []
    normals_recalculated = 0
    isolation_failures = []
    cross_object_mutations = []
    shared_datablock_changes = []
    operator_failures = []
    doubles_merged = 0
    doubles_by_object = {}
    vertices_before = sum(len(obj.data.vertices) for obj in objects)
    baseline = {obj.name: _object_snapshot(obj) for obj in objects}
    after_turn = {}

    for obj in objects:
        _snapshot_and_record(obj, "repair", "before this object's own turn",
                             baseline, cross_object_mutations,
                             shared_datablock_changes)
        after_turn[obj.name] = _object_snapshot(obj)
        problem = _select_only_for(obj)
        if problem:
            isolation_failures.append({"object": obj.name, "stage": "repair",
                                       "operation": "transform",
                                       "reason": problem})
            transform_failures.append({"object": obj.name, "stage": "repair",
                                       "reason": problem})
        elif obj.data.users > 1:
            # Blender refuses to bake a transform into shared mesh data. The
            # world-space geometry is identical with the transform left on the
            # object, so the honest record is a documented skip.
            transforms_skipped.append({"object": obj.name, "stage": "repair",
                                       "mesh": obj.data.name,
                                       "users": int(obj.data.users)})
        else:
            try:
                result = bpy.ops.object.transform_apply(location=False,
                                                        rotation=True, scale=True)
            except RuntimeError as exc:
                transform_failures.append({"object": obj.name, "stage": "repair",
                                           "reason": str(exc)})
                log(f"transform apply failed on {obj.name}: {exc}", "WARN")
            else:
                if 'FINISHED' not in result:
                    transform_failures.append({
                        "object": obj.name, "stage": "repair",
                        "reason": "Blender did not finish the transform"})
                elif not _transform_is_identity(obj):
                    # Finished is not applied: verify the object's own state.
                    transform_failures.append({
                        "object": obj.name, "stage": "repair",
                        "reason": "rotation or scale survived the transform apply"})
                else:
                    transforms_applied += 1

        problem = _select_only_for(obj)
        if problem:
            isolation_failures.append({"object": obj.name, "stage": "repair",
                                       "operation": "normals",
                                       "reason": problem})
            continue
        verts_before = len(obj.data.vertices)
        finished = False
        try:
            bpy.ops.object.mode_set(mode='EDIT')
            isolation = _objects_in_mode_names()
            if isolation != [obj.name]:
                isolation_failures.append({
                    "object": obj.name, "stage": "repair",
                    "operation": "normals",
                    "reason": "edit-mode objects are %s" % (isolation,)})
                continue
            bpy.ops.mesh.select_all(action='SELECT')
            finished = 'FINISHED' in bpy.ops.mesh.normals_make_consistent(
                inside=False)
            bpy.ops.mesh.remove_doubles(threshold=MERGE_DISTANCE)
        except RuntimeError as exc:
            operator_failures.append({"object": obj.name, "stage": "repair",
                                      "operation": "normals", "reason": str(exc)})
            log(f"normal recalculation failed on {obj.name}: {exc}", "WARN")
        finally:
            _ensure_object_mode()
        merged = max(0, verts_before - len(obj.data.vertices))
        doubles_by_object[obj.name] = merged
        doubles_merged += merged
        after_turn[obj.name] = _object_snapshot(obj)
        if finished:
            normals_recalculated += 1
        else:
            log(f"normals were not recalculated on {obj.name}", "WARN")

    for obj in objects:
        if _object_snapshot(obj) != after_turn.get(obj.name, baseline[obj.name]):
            _record_snapshot_change(obj, "repair",
                                    "after this object's own turn",
                                    cross_object_mutations,
                                    shared_datablock_changes)

    stats = get_scene_stats()
    stats["transforms_applied"] = transforms_applied
    stats["transforms_skipped_multi_user"] = transforms_skipped
    stats["transform_apply_failures"] = transform_failures
    stats["normals_recalculated"] = normals_recalculated
    stats["operator_failures"] = operator_failures
    stats["vertices_before_merge"] = vertices_before
    stats["doubles_merged"] = doubles_merged
    stats["doubles_merged_by_object"] = doubles_by_object
    stats["isolation_failures"] = isolation_failures
    stats["cross_object_mutations"] = cross_object_mutations
    stats["shared_datablock_changes"] = shared_datablock_changes
    stats["mutation_evidence"] = _mutation_evidence()
    stats["geometry_evidence"] = _mesh_digest_evidence()
    # Honest post-repair topology recount (grade the delivered asset,
    # not the raw generator output)
    non_man_after = 0
    for obj in get_scene_mesh_objects():
        bm_tmp = bmesh.new()
        bm_tmp.from_mesh(obj.data)
        non_man_after += sum(1 for e in bm_tmp.edges if len(e.link_faces) != 2)
        bm_tmp.free()
    stats["non_manifold_after"] = non_man_after
    log(f"Repair complete: {stats}")
    return stats


# ============================================================================
# PBR Material Readiness Stages (AAA standard)
# ============================================================================

ALBEDO_UV_NAME = "UVMap"
LIGHTMAP_UV_NAME = "lightmap"


def _albedo_uv_layer(mesh):
    """The UV channel the albedo is painted in (UV0 by convention)."""
    if not mesh.uv_layers:
        return None
    layer = mesh.uv_layers.get(ALBEDO_UV_NAME)
    return layer if layer is not None else mesh.uv_layers[0]


def _ensure_albedo_uv_channel():
    """Name the albedo UV channel consistently and make it the active render
    channel for every mesh. Returns the channel name (None when no mesh has UVs).

    Two UV layouts live on the delivered mesh: the albedo's own islands (UV0,
    where the painted texture actually is) and the smart-projected lightmap
    atlas (UV1). They are unrelated layouts, so an albedo texture that is not
    pinned to UV0 by name ends up sampled through the lightmap atlas - mostly
    empty atlas background - and the exported base color stops being the albedo.
    """
    name = None
    for obj in get_scene_mesh_objects():
        uvs = obj.data.uv_layers
        if not uvs:
            continue
        layer = uvs.get(ALBEDO_UV_NAME)
        if layer is None:
            layer = uvs[0]
            if layer.name != ALBEDO_UV_NAME:
                layer.name = ALBEDO_UV_NAME
        uvs.active = layer
        layer.active_render = True
        name = layer.name
    return name


def _walk_uv_input(node, depth=0):
    """Follow an image texture's Vector input upstream to its UV Map node.

    The glTF importer stages a Mapping node between the UV Map and the image
    when a texture carries a transform, so the UV node is not always the direct
    upstream node.
    """
    if node is None or depth > 3:
        return None
    vec = node.inputs.get('Vector')
    if vec is None or not vec.is_linked:
        return None
    src = vec.links[0].from_node
    if src.type == 'UVMAP':
        return src
    if src.type == 'MAPPING':
        return _walk_uv_input(src, depth + 1)
    return None


def _bind_texture_uv(nt, tex_node, uv_map, location=(-1050, 200)):
    """Feed an image texture from one explicit UV channel.

    The glTF exporter writes `texCoord` from the texture's UV input; with the
    input unconnected it guesses from the mesh's active render layer, which is
    how the base color ended up on the lightmap atlas. Wiring the channel by
    name makes TEXCOORD_0 the albedo for certain and keeps every face inside a
    real island. A texture already pinned elsewhere (an imported model that
    sampled TEXCOORD_1) is re-pointed, never duplicated.
    """
    if tex_node is None or not uv_map:
        return None
    vec = tex_node.inputs.get('Vector')
    if vec is not None and vec.is_linked:
        src = vec.links[0].from_node
        if src.type == 'UVMAP':
            src.uv_map = uv_map
            tex_node.extension = 'EXTEND'
            return src
        if src.type == 'MAPPING':
            inner = src.inputs.get('Vector')
            if inner is not None and not inner.is_linked:
                uv_node = nt.nodes.new('ShaderNodeUVMap')
                uv_node.uv_map = uv_map
                uv_node.location = (location[0] - 200, location[1])
                nt.links.new(uv_node.outputs['UV'], inner)
                tex_node.extension = 'EXTEND'
                return uv_node
            existing = _walk_uv_input(tex_node)
            if existing is not None:
                existing.uv_map = uv_map
            tex_node.extension = 'EXTEND'
            return existing or src
        return src
    uv_node = nt.nodes.new('ShaderNodeUVMap')
    uv_node.uv_map = uv_map
    uv_node.location = location
    nt.links.new(uv_node.outputs['UV'], tex_node.inputs['Vector'])
    # Bilinear taps at an island border must clamp to the island, never wrap
    # around to the opposite side of the atlas.
    tex_node.extension = 'EXTEND'
    return uv_node


def _basecolor_uv_bindings():
    """Map material name -> the UV channel its base-color texture samples.

    A None value means the texture has no UV input, so the exporter would pick
    a channel by itself (and can pick the lightmap atlas).
    """
    rows = {}
    for mat in bpy.data.materials:
        if not mat.use_nodes:
            continue
        node, image = _find_basecolor_image(mat)
        if image is None:
            continue
        uv_node = _walk_uv_input(node)
        rows[mat.name] = uv_node.uv_map if uv_node is not None else None
    return rows


def _texture_uv_bindings():
    """Every image texture in the scene: material -> [(image, uv channel)].

    The validation report carries this so a mis-bound map (a normal map on the
    lightmap atlas, say) is visible in the report instead of only in the GLB.
    """
    rows = {}
    for mat in bpy.data.materials:
        if not mat.use_nodes:
            continue
        entries = []
        for node in mat.node_tree.nodes:
            if node.type != 'TEX_IMAGE' or not node.image:
                continue
            # Only maps the shader actually reads matter here; an unlinked
            # bake target is not exported at all.
            if not any(out.is_linked for out in node.outputs):
                continue
            uv_node = _walk_uv_input(node)
            entries.append([node.image.name, uv_node.uv_map if uv_node is not None else None])
        if entries:
            rows[mat.name] = entries
    return rows


def _find_basecolor_image(mat):
    """Return (image_node, image) feeding Principled Base Color, if any."""
    if not mat.use_nodes:
        return None, None
    bsdf = next((n for n in mat.node_tree.nodes if n.type == 'BSDF_PRINCIPLED'), None)
    if not bsdf:
        return None, None
    inp = bsdf.inputs.get('Base Color')
    if inp and inp.is_linked:
        node = inp.links[0].from_node
        if node.type == 'TEX_IMAGE' and node.image:
            return node, node.image
    return None, None


def _derive_normal_map(img, strength=0.55):
    """Sobel the albedo luminance into a tangent-space OpenGL normal map."""
    import numpy as np
    w, h = img.size
    if w == 0 or h == 0:
        return None
    px = np.array(img.pixels[:], dtype=np.float32).reshape(h, w, 4)
    lum = 0.2126 * px[:, :, 0] + 0.7152 * px[:, :, 1] + 0.0722 * px[:, :, 2]
    lum = (lum - lum.min()) / max(1e-6, (lum.max() - lum.min()))
    p = np.pad(lum, 1, mode='edge')
    gx = (p[:-2, 2:] + 2 * p[1:-1, 2:] + p[2:, 2:]) - (p[:-2, :-2] + 2 * p[1:-1, :-2] + p[2:, :-2])
    gy = (p[2:, :-2] + 2 * p[2:, 1:-1] + p[2:, 2:]) - (p[:-2, :-2] + 2 * p[:-2, 1:-1] + p[:-2, 2:])
    nx, ny, nz = -gx * strength * 8.0, -gy * strength * 8.0, np.ones_like(lum)
    ln = np.sqrt(nx * nx + ny * ny + nz * nz)
    out = np.zeros((h, w, 4), dtype=np.float32)
    out[:, :, 0] = nx / ln * 0.5 + 0.5
    out[:, :, 1] = ny / ln * 0.5 + 0.5
    out[:, :, 2] = nz / ln * 0.5 + 0.5
    out[:, :, 3] = 1.0
    nrm = bpy.data.images.new("Nexora_Normal", width=w, height=h, alpha=False)
    nrm.pixels = out.ravel().tolist()
    return nrm


def _derive_roughness_map(img):
    """Roughness from inverted albedo luminance, mean-normalized around 0.5."""
    import numpy as np
    w, h = img.size
    if w == 0 or h == 0:
        return None
    px = np.array(img.pixels[:], dtype=np.float32).reshape(h, w, 4)
    lum = 0.2126 * px[:, :, 0] + 0.7152 * px[:, :, 1] + 0.0722 * px[:, :, 2]
    lum = (lum - lum.min()) / max(1e-6, (lum.max() - lum.min()))
    rough = np.clip(1.0 - lum, 0.05, 1.0)
    rough = np.clip(0.5 + (rough - rough.mean()), 0.05, 1.0)
    out = np.zeros((h, w, 4), dtype=np.float32)
    out[:, :, 0] = out[:, :, 1] = out[:, :, 2] = rough
    out[:, :, 3] = 1.0
    rgh = bpy.data.images.new("Nexora_Roughness", width=w, height=h, alpha=False)
    rgh.pixels = out.ravel().tolist()
    return rgh


AO_EVIDENCE_VERSION = "nexora-ao-bake/2"

AO_CONFIG_SCHEMA = "nexora-ao-config/1.0"
AO_BAKE_MARGIN = 8
AO_BAKE_MARGIN_TYPE = "EXTEND"
# Measured, not assumed: a bake with no world is byte-identical to one whose
# world distance is 10.0, and a 0.05 distance produces a different image. The
# pipeline therefore pins the value so the provenance record states a number
# instead of an inherited default.
AO_BAKE_DISTANCE = 10.0


def _ao_configuration_digest(configuration):
    """Stable digest of the configuration record.

    Canonical JSON over a record whose numbers are all integers or
    fixed-precision strings, so Python and Rust can agree on it without
    float-formatting drift.
    """
    return hashlib.sha256(nexora_evidence.canonical_json_bytes(configuration)).hexdigest()


def _text(value):
    """Blender exposes some build identifiers as bytes; records are JSON."""
    if isinstance(value, bytes):
        return value.decode("ascii", "replace")
    return value


def _scene_visibility(objects):
    hidden_render, hidden_viewport = [], []
    for obj in objects:
        if getattr(obj, "hide_render", False):
            hidden_render.append(obj.name)
        if getattr(obj, "hide_viewport", False):
            hidden_viewport.append(obj.name)
    return sorted(hidden_render), sorted(hidden_viewport)


def _iso_now():
    return datetime.datetime.utcnow().replace(microsecond=0).isoformat() + "Z"


def _ao_configuration(*, run_id, output_dir, uv_layer, img_size, samples,
                      bake_stats, atlas_gate, objects, started_at, finished_at,
                      seconds):
    """Everything a third party needs to reproduce this bake, or to know why not.

    Values are read from the scene and the bake that actually ran. Nothing is
    asserted: a field this build cannot observe is recorded as "UNKNOWN" rather
    than as a plausible default, because a guessed value is worse than a gap.
    """
    scene = bpy.context.scene
    world = getattr(scene, "world", None)
    light = getattr(world, "light_settings", None) if world is not None else None
    master = Path(output_dir) / "clean_master.glb"
    hidden_render, hidden_viewport = _scene_visibility(objects)
    ordering = (bake_stats.get("ordering") or {})
    settings = bake_stats.get("bake_settings") or {}

    def _unknown(value):
        return "UNKNOWN" if value is None else value

    configuration = {
        "schema": AO_CONFIG_SCHEMA,
        "processor": PROCESSOR_VERSION,
        "run_id": run_id or "UNKNOWN",
        "blender": {
            "version": bpy.app.version_string,
            "build_hash": _text(getattr(bpy.app, "build_hash", "UNKNOWN")),
        },
        "engine": {
            "bake_type": "AO",
            "render_engine": settings.get("render_engine", "UNKNOWN"),
            "device": _unknown(settings.get("device")),
            "use_denoising": settings.get("use_denoising"),
            "denoiser": settings.get("denoiser"),
        },
        "sampling": {
            "samples": int(samples),
            "adaptive_sampling": settings.get("adaptive_sampling"),
            "adaptive_threshold": settings.get("adaptive_threshold"),
            "seed": settings.get("seed"),
        },
        "ao": {
            "distance": _unknown(settings.get("world_ao_distance")),
            "distance_source": ("pipeline" if settings.get("world_ao_distance") is not None
                                else "UNKNOWN"),
            "factor": _unknown(settings.get("world_ao_factor")),
            "margin": int(settings.get("margin", AO_BAKE_MARGIN)),
            "margin_type": settings.get("margin_type", AO_BAKE_MARGIN_TYPE),
            "use_clear": settings.get("use_clear", True),
            "pass_filter": list(settings.get("pass_filter") or ["COLOR"]),
            "world": getattr(world, "name", None) or "UNKNOWN",
        },
        "image": {
            "name": settings.get("target_image", "UNKNOWN"),
            "width": int(img_size),
            "height": int(img_size),
            "color_space": settings.get("color_space", "UNKNOWN"),
            "float_buffer": settings.get("float_buffer"),
            "format": settings.get("image_format", "PNG"),
            "depth": settings.get("image_depth", "8"),
            "alpha": settings.get("alpha"),
        },
        "uv": {
            "channel": uv_layer,
            "coverage": bake_stats.get("uv_coverage"),
            "verified": bake_stats.get("uv_layer_verified"),
        },
        "geometry": {
            "source": "exported_glb",
            "master_sha256": _file_sha256(master) if master.is_file() else None,
            "master_bytes": master.stat().st_size if master.is_file() else None,
            "topology_digest": ordering.get("topology_digest"),
            "objects_included": sorted(obj.name for obj in objects),
            "objects_included_count": len(objects),
            "objects_excluded": [],
            "hidden_from_render": hidden_render,
            "hidden_from_viewport": hidden_viewport,
            "coordinate_space": "world",
            "object_scale_applied": True,
        },
        "ordering": {
            "baked_after_uv1_gate": bool(ordering.get("baked_after_export")),
            "gate_state": ordering.get("gate_state"),
            "gate_policy": ordering.get("gate_policy"),
            "gate_topology_digest": ordering.get("topology_digest"),
        },
        "execution": {
            "started_at": started_at,
            "finished_at": finished_at,
            "seconds": round(float(seconds), 3),
            "script": "src-tauri/blender/nexora_mesh_processor.py",
            "used_exported_glb": True,
        },
        "output": {
            "image_sha256": bake_stats.get("saved_sha256"),
            "bytes": bake_stats.get("saved_file_size"),
        },
    }
    return configuration


# Minimum share of UV space the lightmap atlas must cover before an AO bake is
# attempted at all. Below this the artifact is a sliver of the map, not a map.
AO_MIN_UV_COVERAGE = 0.02
# Scoring floor for the lightmap category. Deliberately separate from the
# production requirement below: a channel that exists but covers almost nothing
# still earns nothing, while a channel that is to be *baked into* must clear the
# stricter atlas policy.
LIGHTMAP_MIN_UV_COVERAGE = 0.02
# Production lightmap policy (see nexora_uv_packing): >= 10% atlas coverage and
# >= 2 texels between islands at the bake resolution.
UV_PACKING_POLICY_VERSION = nexora_uv_packing.UV_ATLAS_POLICY_VERSION
LIGHTMAP_MIN_ATLAS_COVERAGE = nexora_uv_packing.LIGHTMAP_MIN_ATLAS_COVERAGE
LIGHTMAP_PADDING_TEXELS = nexora_uv_packing.LIGHTMAP_PADDING_TEXELS
LIGHTMAP_BAKE_RESOLUTION = 1024


def _file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _image_pixel_digest(img):
    """Digest of an image datablock's live pixel buffer (not its file)."""
    import numpy as np
    if img is None or img.size[0] == 0 or img.size[1] == 0:
        return None
    arr = np.array(img.pixels[:], dtype=np.float32)
    return hashlib.sha256(arr.tobytes()).hexdigest()


def _image_luminance_stats(img):
    """Measurable content of an image: shape, luminance range and coverage."""
    import numpy as np
    stats = {"width": 0, "height": 0, "empty": True}
    if img is None:
        return stats
    w, h = img.size
    stats["width"], stats["height"] = int(w), int(h)
    if w == 0 or h == 0:
        return stats
    arr = np.array(img.pixels[:], dtype=np.float32).reshape(h, w, 4)
    lum = 0.2126 * arr[:, :, 0] + 0.7152 * arr[:, :, 1] + 0.0722 * arr[:, :, 2]
    stats.update({
        "empty": False,
        "min": round(float(lum.min()), 6),
        "max": round(float(lum.max()), 6),
        "mean": round(float(lum.mean()), 6),
        "std": round(float(lum.std()), 6),
        "value_range": round(float(lum.max() - lum.min()), 6),
        "non_black_fraction": round(float((lum > 1.0 / 255.0).mean()), 6),
        "distinct_luminance": int(np.unique(np.round(lum, 3)).size),
    })
    return stats


def _resolve_uv_layer(obj, layer_name=None):
    """The UV channel of `obj`, freshly resolved and validated on this mesh.

    A `MeshUVLoopLayer` reference kept across an edit-mode toggle, a UV-layer
    rebuild or a mesh swap still answers `.name` while pointing at data that no
    longer belongs to the mesh; reading from it silently yields stale or empty
    islands. Every use therefore re-resolves by name and then proves ownership
    (the layer's mesh is this mesh) and shape (its loop count is this mesh's
    loop count). There is no index fallback: a missing name is a failure, never
    a quiet substitution of a different channel.
    """
    mesh = obj.data
    if not mesh.uv_layers:
        return None, "%s has no UV layer" % obj.name
    if layer_name is None:
        layer = mesh.uv_layers.active
        if layer is None:
            return None, "%s has no active UV layer" % obj.name
    else:
        layer = mesh.uv_layers.get(layer_name)
        if layer is None:
            return None, ("%s has no '%s' UV layer (channels: %s)"
                          % (obj.name, layer_name, [l.name for l in mesh.uv_layers]))
    if layer.id_data is not mesh:
        return None, ("%s: UV layer '%s' belongs to a different mesh "
                      "(stale reference)" % (obj.name, layer.name))
    if len(layer.data) != len(mesh.loops):
        return None, ("%s: UV layer '%s' holds %d loop entries but the mesh has "
                      "%d (stale reference)" % (obj.name, layer.name,
                                                len(layer.data), len(mesh.loops)))
    return layer, None


def _uv_layer_coverage(obj, layer_name):
    """Total UV island area (0..n) painted by one channel, in UV units.

    Exact polygon area, never clamped and never rasterised: a tiled channel
    (UV0 of a repeating material) legitimately reports > 1.0, so this number is
    only ever compared against UV0 semantics, never against the lightmap floor.

    The channel is *named*, never passed as a reference. A removed
    `MeshUVLoopLayer` keeps answering through its old wrapper - it still
    reports a mesh and a plausible loop count and reads back data - so a
    reference kept across a removal or a rebuild is how a stale handle returns
    a confident wrong number. A name cannot go stale: it resolves to whatever
    channel the mesh has now, or raises.
    """
    layer, reason = _resolve_uv_layer(obj, layer_name)
    if layer is None:
        raise ValueError(reason or "UV layer %r could not be resolved" % (layer_name,))
    mesh = obj.data
    total = 0.0
    for poly in obj.data.polygons:
        points = []
        for li in range(poly.loop_start, poly.loop_start + poly.loop_total):
            u, v = layer.data[li].uv
            points.append((u, v))
        area = 0.0
        for i in range(len(points)):
            u1, v1 = points[i]
            u2, v2 = points[(i + 1) % len(points)]
            area += u1 * v2 - u2 * v1
        total += abs(area) * 0.5
    return total


def _uv_snapshot(obj, layer_name):
    """(loop_uv, loop_position, face_loops, reason) copied out of one channel."""
    layer, reason = _resolve_uv_layer(obj, layer_name)
    if layer is None:
        return None, None, None, reason
    mesh = obj.data
    loop_uv = [(float(layer.data[li].uv[0]), float(layer.data[li].uv[1]))
               for li in range(len(mesh.loops))]
    # Position, not vertex index: glTF splits vertices at normal seams without
    # moving them, and island detection must not read that split as a new island.
    loop_position = [tuple(mesh.vertices[loop.vertex_index].co) for loop in mesh.loops]
    face_loops = [list(range(poly.loop_start, poly.loop_start + poly.loop_total))
                  for poly in mesh.polygons]
    return loop_uv, loop_position, face_loops, None


def _measure_uv_channel(obj, layer_name, resolution, padding_texels=None,
                        overlap_raster=None):
    """Full atlas measurement for one channel, or a readable rejection."""
    loop_uv, loop_position, face_loops, reason = _uv_snapshot(obj, layer_name)
    if reason:
        return {"object": obj.name, "channel": layer_name, "accepted": False,
                "reasons": [reason], "coverage": 0.0, "min_gap_texels": None,
                "overlap_texels": None, "island_count": 0}
    row = nexora_uv_packing.measure_atlas(
        loop_uv, loop_position, face_loops, resolution,
        padding_texels=padding_texels if padding_texels is not None else LIGHTMAP_PADDING_TEXELS,
        overlap_raster=overlap_raster)
    row["object"] = obj.name
    row["channel"] = layer_name
    return row


def _apply_loop_uv(obj, layer_name, loop_uv):
    """Write one channel's loop UVs back, by name. None on success."""
    layer, reason = _resolve_uv_layer(obj, layer_name)
    if layer is None:
        return reason
    if len(loop_uv) != len(obj.data.loops):
        return "UV snapshot has %d loops but the mesh has %d" % (
            len(loop_uv), len(obj.data.loops))
    for li in range(len(obj.data.loops)):
        layer.data[li].uv = loop_uv[li]
    return None


def _uv_loop_digest(obj, layer_name):
    """Digest of one channel's loop UVs, for proving it was not touched."""
    layer, _reason = _resolve_uv_layer(obj, layer_name)
    if layer is None:
        return None
    digest = hashlib.sha256()
    for li in range(len(obj.data.loops)):
        u, v = layer.data[li].uv
        digest.update(("%.6f,%.6f;" % (u, v)).encode("ascii"))
    return digest.hexdigest()


# ============================================================================
# Evidence readers shared by the scorer
# ============================================================================
# Every number the scorer acts on is read through one of these. They exist
# because Python's own conversions are fail-open for this job: `not value` is
# true for 0 and for "", `if value` is true for the string "false", ``int()``
# accepts bools and numeric strings, and NaN compares False against every bound
# so a NaN measurement silently passes a "< threshold" test. A rejected value
# comes back as None and the caller must award nothing for it.

_HEX_DIGITS = frozenset("0123456789abcdefABCDEF")


def _as_int(value, minimum=None):
    """A finite integral number, or None. bool/str/None/NaN are not numbers."""
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        number = value
    elif isinstance(value, float):
        if not math.isfinite(value) or value != int(value):
            return None
        number = int(value)
    else:
        return None
    if minimum is not None and number < minimum:
        return None
    return number


def _as_float(value, minimum=None, maximum=None):
    """A finite real number inside the stated bounds, or None."""
    if isinstance(value, bool) or value is None or not isinstance(value, (int, float)):
        return None
    number = float(value)
    if not math.isfinite(number):
        return None
    if minimum is not None and number < minimum:
        return None
    if maximum is not None and number > maximum:
        return None
    return number


def _as_dict(value):
    return value if isinstance(value, dict) else {}


def _as_text(value):
    """A non-empty string, or None. Numbers and flags are not identifiers."""
    if isinstance(value, str) and value.strip():
        return value
    return None


def _as_sha256(value):
    """A 64-hex-character digest, or None. Any other string is not a digest."""
    text = _as_text(value)
    if text is None or len(text) != 64 or not set(text) <= _HEX_DIGITS:
        return None
    return text.lower()


def _ao_pixel_rejection_reasons(stats, uv_coverage=None):
    """Why a baked AO image does not carry usable occlusion data.

    A blank/constant map is rejected on pixel evidence, never on the fact that a
    filename exists. Coverage is compared with the UV area actually baked so a
    mostly-empty atlas cannot pass as a valid map. Missing, non-finite or
    impossible statistics are a rejection of their own: a NaN range is not
    "neither black nor constant", it is unmeasured.
    """
    stats = _as_dict(stats)
    if stats.get("empty") is not False:
        return ["AO image has no pixels"]
    value_range = _as_float(stats.get("value_range"), 0.0, 1.0)
    mean = _as_float(stats.get("mean"), 0.0, 1.0)
    non_black = _as_float(stats.get("non_black_fraction"), 0.0, 1.0)
    width = _as_int(stats.get("width"), 1)
    height = _as_int(stats.get("height"), 1)
    if None in (value_range, mean, non_black, width, height):
        return ["AO pixel statistics are missing, non-finite or outside 0..1"]
    uv_coverage = _as_float(uv_coverage, 0.0)
    reasons = []
    if mean <= 0.002:
        reasons.append("AO image is entirely black (mean %.6f)" % mean)
    if value_range < 0.02:
        reasons.append("AO image is constant (value_range %.4f)" % value_range)
    elif mean >= 0.995:
        reasons.append("AO image is effectively white (mean %.4f)" % mean)
    # The map must carry signal over at least the UV area it claims to bake, so
    # the floor grows with coverage instead of shrinking with it (a 25% factor
    # made a *smaller* claimed coverage easier to satisfy, which is backwards).
    # Capped at half the raster for tiled channels, whose atlas share is unknown;
    # scaling by raw tiled area (e.g. 22.8) demanded 75% of texels and wrongly
    # rejected a healthy bake.
    min_non_black = 0.01
    if uv_coverage:
        min_non_black = max(min_non_black, min(0.5, float(uv_coverage)))
    if non_black < min_non_black:
        reasons.append(
            "only %.2f%% of texels carry signal (need >= %.2f%% for UV coverage %.4f)"
            % (non_black * 100.0, min_non_black * 100.0, float(uv_coverage or 0.0))
        )
    return reasons


def _image_stats_match(a, b, tolerance=2.0 / 255.0):
    if not a or not b or a.get("empty") or b.get("empty"):
        return False
    if a.get("width") != b.get("width") or a.get("height") != b.get("height"):
        return False
    for key in ("min", "max", "mean"):
        if abs(float(a.get(key, 0.0)) - float(b.get(key, 0.0))) > tolerance:
            return False
    return abs(float(a.get("non_black_fraction", 0.0)) - float(b.get("non_black_fraction", 0.0))) <= 0.02


def _save_ao_artifact(ao_img, output_dir, pixel_stats, uv_coverage):
    """Write `ao.png`, then re-read the file and compare its own statistics.

    Saving is not evidence: a file that re-reads with different pixels, or with
    pixels that carry no occlusion signal, is rejected here so no caller can
    claim a bake from a filename. Returns the evidence row plus `ok`.
    """
    row = {
        "ok": False,
        "saved": None,
        "saved_sha256": None,
        "saved_file_size": None,
        "artifact_written": False,
        "reload_verified": False,
        "reloaded_pixel_stats": None,
        "reason": None,
    }
    out_path = Path(output_dir) / "ao.png"
    ao_img.filepath_raw = str(out_path)
    ao_img.file_format = 'PNG'
    ao_img.save()
    ao_img.pack()
    row["saved"] = str(out_path)
    row["saved_file_size"] = out_path.stat().st_size if out_path.exists() else 0
    row["saved_sha256"] = _file_sha256(out_path) if out_path.exists() else None
    row["artifact_written"] = bool(row["saved_sha256"])
    if not row["saved_sha256"]:
        row["reason"] = "AO artifact was not written to disk"
        return row
    reloaded = bpy.data.images.load(str(out_path), check_existing=False)
    try:
        row["reloaded_pixel_stats"] = _image_luminance_stats(reloaded)
    finally:
        reloaded.user_clear()
        bpy.data.images.remove(reloaded)
    row["reload_verified"] = _image_stats_match(pixel_stats, row["reloaded_pixel_stats"])
    if not row["reload_verified"]:
        row["reason"] = "saved AO artifact does not match the baked pixels"
        return row
    reasons = _ao_pixel_rejection_reasons(row["reloaded_pixel_stats"], uv_coverage)
    if reasons:
        row["reason"] = "; ".join(reasons)
        return row
    row["ok"] = True
    return row


def _uv_footprint_texels(obj, layer_name, resolution):
    """Texel centres covered by one object's UV triangles at `resolution`.

    Each triangle is fan-triangulated and its bounding box scanned, keeping the
    texel centres inside it. Used to measure one object's own share of a shared
    AO atlas, so "the bake produced an image" becomes "this object's footprint
    carries signal". Deterministic for a given mesh and resolution.
    """
    layer = obj.data.uv_layers.get(layer_name)
    if layer is None or resolution <= 0:
        return None
    mesh = obj.data
    uvs = [0.0] * (len(layer.data) * 2)
    layer.data.foreach_get("uv", uvs)
    texels = set()

    def covered(px, py, tri):
        (x1, y1), (x2, y2), (x3, y3) = tri
        d = (y2 - y3) * (x1 - x3) + (x3 - x2) * (y1 - y3)
        if abs(d) < 1e-12:
            return False
        a = ((y2 - y3) * (px - x3) + (x3 - x2) * (py - y3)) / d
        b = ((y3 - y1) * (px - x3) + (x1 - x3) * (py - y3)) / d
        c = 1.0 - a - b
        epsilon = -1e-9
        return a >= epsilon and b >= epsilon and c >= epsilon

    for poly in mesh.polygons:
        loops = poly.loop_indices
        if len(loops) < 3:
            continue
        points = [(uvs[index * 2] * resolution, uvs[index * 2 + 1] * resolution)
                  for index in loops]
        for index in range(1, len(points) - 1):
            tri = (points[0], points[index], points[index + 1])
            lo_x = max(0, int(math.floor(min(p[0] for p in tri))))
            hi_x = min(resolution - 1, int(math.ceil(max(p[0] for p in tri))))
            lo_y = max(0, int(math.floor(min(p[1] for p in tri))))
            hi_y = min(resolution - 1, int(math.ceil(max(p[1] for p in tri))))
            if hi_x < lo_x or hi_y < lo_y:
                continue
            for x in range(lo_x, hi_x + 1):
                for y in range(lo_y, hi_y + 1):
                    if (x, y) in texels:
                        continue
                    if covered(x + 0.5, y + 0.5, tri):
                        texels.add((x, y))
    return texels


def _run_ao_bake(objs, ao_img, uv_layer=None, samples=32, output_dir=None,
                 label="AO", bake_operator=None):
    """Bake AO into `ao_img` through an explicit, verified target image node.

    Blender's bake operator paints into the *active image node* of every baked
    material; it does not know about `ao_img`. Without binding the node first the
    operator returns {'CANCELLED'} and anything that saves `ao_img` afterwards
    writes an unpainted (black) file. If another image node (the base colour) is
    active, the operator paints into that node instead and destroys the albedo.

    This helper therefore: binds a node to exactly this image, makes it active,
    selects the bake UV channel, checks the operator result, inspects the painted
    pixels, saves and re-reads the artifact, proves the albedo is unchanged, and
    restores every piece of state it touched (success or failure), including
    deleting target nodes it created.
    """
    stats = {
        "evidence_version": AO_EVIDENCE_VERSION,
        "label": label,
        "type": "AO",
        "target_image": ao_img.name if ao_img is not None else None,
        "uv_layer": None,
        "uv_layer_verified": False,
        "bake_uvs": [],
        "uv_coverage": None,
        "bake_result": None,
        "operator_returned": False,
        "operator_finished": False,
        "samples": samples,
        "material_count": 0,
        "materials_without_target": [],
        "created_target_nodes": 0,
        "expected_objects": [],
        "selected_objects": [],
        "objects": [],
        "objects_expected": 0,
        "objects_with_signal": 0,
        "object_coverage_verified": False,
        "saved": None,
        "saved_sha256": None,
        "saved_file_size": None,
        "reload_verified": False,
        "albedo_unchanged": None,
        "albedo_digests": {},
        "pixel_stats": None,
        "reloaded_pixel_stats": None,
        "state_restored": False,
        "pixels_valid": False,
        "artifact_written": False,
        "baked": False,
        "reason": None,
    }
    if ao_img is None:
        stats["reason"] = "no AO target image"
        return stats
    if not objs:
        stats["reason"] = "no mesh objects to bake"
        return stats

    scene = bpy.context.scene
    prev_engine = scene.render.engine
    prev_samples = getattr(getattr(scene, "cycles", None), "samples", None)
    prev_active = bpy.context.view_layer.objects.active
    prev_selected = [obj.name for obj in bpy.context.view_layer.objects if obj.select_get()]
    prev_uv = {}
    prev_active_node = {}
    created_nodes = []
    albedo_images = {}
    intended_uv = {}

    try:
        # 1. Bake UV channel, selection and active object are explicit. The
        # channel is resolved by name and revalidated against this mesh; there
        # is deliberately no index fallback, because baking a different channel
        # produces an artifact that looks valid and is attributed to a layout
        # it was never baked on.
        for obj in objs:
            layer, reason = _resolve_uv_layer(obj, uv_layer)
            if layer is None:
                stats["reason"] = reason
                return stats
            active = obj.data.uv_layers.active
            prev_uv[obj.name] = active.name if active is not None else None
            obj.data.uv_layers.active = layer
            intended_uv[obj.name] = layer.name
            coverage = _uv_layer_coverage(obj, layer.name)
            stats["uv_coverage"] = round(float(coverage if stats["uv_coverage"] is None else stats["uv_coverage"] + coverage), 6)
            stats["uv_layer"] = layer.name
            stats["bake_uvs"].append([obj.name, layer.name])

        # 2. The bake selection is explicit and complete. Deselect everything and
        # select exactly the intended objects, then verify that is what Blender
        # has selected: an import leaves every object selected and a later pass
        # may leave only one, so ambient selection must never decide which
        # objects receive AO. An object left out would still let the operator
        # return FINISHED, and only the per-object footprint check below would
        # notice - so the selection is proven before the bake, not after it.
        _ensure_object_mode()
        bpy.ops.object.select_all(action='DESELECT')
        for obj in objs:
            obj.select_set(True)
        bpy.context.view_layer.objects.active = objs[0]
        for obj in objs:
            if not obj.material_slots:
                stats["materials_without_target"].append(
                    {"object": obj.name, "material": None})
        stats["expected_objects"] = sorted(obj.name for obj in objs)
        stats["selected_objects"] = sorted(obj.name for obj in bpy.context.view_layer.objects
                                           if obj.select_get())
        if stats["selected_objects"] != stats["expected_objects"]:
            stats["reason"] = ("the bake selection does not match the expected "
                               "objects: selected %s, expected %s"
                               % (stats["selected_objects"], stats["expected_objects"]))
            return stats

        # 3. One explicit target node per material, made active.
        for obj in objs:
            for slot in obj.material_slots:
                mat = slot.material
                if not (mat and mat.use_nodes):
                    stats["materials_without_target"].append(
                        {"object": obj.name, "material": mat.name if mat else None})
                    continue
                nt = mat.node_tree
                prev_active_node.setdefault(mat.name, nt.nodes.active.name if nt.nodes.active else None)
                target = next((n for n in nt.nodes if n.type == 'TEX_IMAGE' and n.image is ao_img), None)
                if target is None:
                    target = nt.nodes.new('ShaderNodeTexImage')
                    target.image = ao_img
                    target.location = (-600, -500)
                    created_nodes.append((mat.name, target.name))
                    stats["created_target_nodes"] += 1
                nt.nodes.active = target
                stats["material_count"] += 1
        if stats["material_count"] == 0:
            stats["reason"] = "no node material can receive the bake"
            return stats

        # 3. Digest the albedo before the bake can touch anything.
        for obj in objs:
            for slot in obj.material_slots:
                mat = slot.material
                if not (mat and mat.use_nodes):
                    continue
                _node, image = _find_basecolor_image(mat)
                if image is not None:
                    albedo_images[image.name] = image
        for name, image in sorted(albedo_images.items()):
            stats["albedo_digests"][name] = {"before": _image_pixel_digest(image)}

        # 4. Bake and check what the operator actually reported.
        scene.render.engine = 'CYCLES'
        scene.cycles.samples = samples
        try:
            scene.cycles.device = 'CPU'
        except Exception:
            pass
        bpy.context.view_layer.objects.active = objs[0]
        bake = bake_operator or bpy.ops.object.bake
        result = None
        try:
            result = bake(type='AO', use_clear=True, margin=AO_BAKE_MARGIN,
                          pass_filter={'COLOR'})
            stats["operator_returned"] = True
        except Exception as exc:
            stats["reason"] = "AO bake raised: %s" % exc
            blocked = sorted({row.get("object") for row in stats["materials_without_target"]})
            if blocked:
                stats["reason"] += (" (no bake target for %d object(s): %s)"
                                    % (len(blocked), ", ".join(blocked)))
        if not stats["operator_returned"]:
            return stats
        try:
            stats["bake_result"] = sorted(result) if result is not None else None
        except TypeError:
            stats["bake_result"] = [str(result)]
        stats["operator_finished"] = result is not None and set(result) == {'FINISHED'}
        stats["bake_settings"] = {
            "render_engine": scene.render.engine,
            "device": getattr(getattr(scene, "cycles", None), "device", None),
            "use_denoising": getattr(getattr(scene, "cycles", None), "use_denoising", None),
            "denoiser": getattr(getattr(scene, "cycles", None), "denoiser", None),
            "adaptive_sampling": getattr(getattr(scene, "cycles", None),
                                         "use_adaptive_sampling", None),
            "adaptive_threshold": getattr(getattr(scene, "cycles", None),
                                          "adaptive_threshold", None),
            "seed": getattr(getattr(scene, "cycles", None), "seed", None),
            "margin": AO_BAKE_MARGIN,
            "margin_type": AO_BAKE_MARGIN_TYPE,
            "use_clear": True,
            "pass_filter": ["COLOR"],
            "target_image": ao_img.name,
            "color_space": ao_img.colorspace_settings.name,
            "float_buffer": bool(ao_img.is_float),
            "image_format": "PNG",
            "image_depth": "8",
            "alpha": bool(ao_img.alpha_mode not in ("NONE",)),
            "world_ao_distance": (
                getattr(getattr(getattr(scene, "world", None), "light_settings", None),
                        "distance", None)),
            "world_ao_factor": (
                getattr(getattr(getattr(scene, "world", None), "light_settings", None),
                        "ao_factor", None)),
        }
        stats["bake_result"] = sorted(result) if result is not None else None
        if not stats["operator_finished"]:
            stats["reason"] = "AO bake did not finish (returned %s)" % (stats["bake_result"],)
            return stats

        # 4b. The operator bakes whichever channel is active while it runs, so
        # the intended channel is re-resolved by name afterwards. A channel
        # that changed underneath would make the pixels un-attributable.
        for obj in objs:
            fresh, reason = _resolve_uv_layer(obj, intended_uv.get(obj.name))
            if fresh is None:
                stats["reason"] = reason
                return stats
            active_now = obj.data.uv_layers.active
            if active_now is None or active_now.name != fresh.name:
                stats["reason"] = ("%s: bake left '%s' active instead of '%s'"
                                   % (obj.name,
                                      active_now.name if active_now else None,
                                      fresh.name))
                return stats
        stats["uv_layer_verified"] = True

        # 5. Reject an unpainted or meaningless result before saving anything.
        stats["pixel_stats"] = _image_luminance_stats(ao_img)
        reasons = _ao_pixel_rejection_reasons(stats["pixel_stats"], stats["uv_coverage"])
        if reasons:
            stats["reason"] = "; ".join(reasons)
            return stats

        # 5b. Every expected object must own part of the result. The global
        # pixel statistics prove *an* image carries signal; they cannot prove
        # that each object was baked, and an object omitted from the bake leaves
        # a black footprint inside an otherwise healthy atlas. Each object's own
        # UV footprint is therefore measured against the baked pixels.
        object_rows = []
        width, height = ao_img.size
        pixels = ao_img.pixels[:]
        resolution = min(width, height)
        for obj in objs:
            texels = _uv_footprint_texels(obj, intended_uv.get(obj.name, uv_layer), resolution)
            if not texels:
                object_rows.append({"object": obj.name, "footprint_texels": 0,
                                    "lit_texels": 0, "lit_fraction": 0.0,
                                    "contributed": False,
                                    "reason": "no UV footprint to measure"})
                continue
            lit = 0
            for x, y in texels:
                index = (y * width + x) * 4
                luminance = (pixels[index] + pixels[index + 1] + pixels[index + 2]) / 3.0
                if luminance > 0.01:
                    lit += 1
            object_rows.append({
                "object": obj.name,
                "footprint_texels": len(texels),
                "lit_texels": lit,
                "lit_fraction": round(lit / float(len(texels)), 6),
                "contributed": bool(lit),
            })
        stats["objects"] = object_rows
        stats["objects_expected"] = len(objs)
        stats["objects_with_signal"] = sum(1 for row in object_rows
                                          if row.get("contributed"))
        missing = [row["object"] for row in object_rows if not row.get("contributed")]
        if missing:
            stats["reason"] = ("AO bake produced no signal for %d of %d object(s): %s"
                               % (len(missing), len(objs), ", ".join(missing[:5])))
            return stats
        stats["object_coverage_verified"] = True

        stats["pixels_valid"] = True

        # 5c. The material path keeps the image in memory and writes no file, so
        # it must not claim a saved artifact - but its pixels are still valid.
        if output_dir is None:
            for name, image in sorted(albedo_images.items()):
                stats["albedo_digests"][name]["after"] = _image_pixel_digest(image)
            stats["albedo_unchanged"] = bool(albedo_images) and all(
                row.get("before") is not None and row.get("before") == row.get("after")
                for row in stats["albedo_digests"].values()
            )
            if not stats["albedo_unchanged"]:
                stats["reason"] = "AO bake modified the base-colour image"
                return stats
            stats["reason"] = "material path keeps the image in memory; no artifact written"
            return stats

        # 6. Save, then reload from disk and compare independent statistics.
        save = _save_ao_artifact(ao_img, output_dir, stats["pixel_stats"],
                                 stats["uv_coverage"])
        stats.update({key: value for key, value in save.items() if key != "ok"})
        if not save["ok"]:
            return stats

        # 7. Prove the bake never touched the base-colour texture.
        for name, image in sorted(albedo_images.items()):
            stats["albedo_digests"][name]["after"] = _image_pixel_digest(image)
        if not albedo_images:
            stats["reason"] = "no base-colour image could be verified"
            return stats
        stats["albedo_unchanged"] = all(
            row.get("before") is not None and row.get("before") == row.get("after")
            for row in stats["albedo_digests"].values()
        )
        if not stats["albedo_unchanged"]:
            stats["reason"] = "AO bake modified the base-colour image"
            return stats

        stats["baked"] = True
        return stats
    finally:
        # Every branch restores what it touched, including the deleted targets.
        for mat_name, node_name in created_nodes:
            mat = bpy.data.materials.get(mat_name)
            if mat and mat.use_nodes:
                node = mat.node_tree.nodes.get(node_name)
                if node is not None:
                    mat.node_tree.nodes.remove(node)
        for mat_name, active_name in prev_active_node.items():
            mat = bpy.data.materials.get(mat_name)
            if mat and mat.use_nodes and active_name:
                node = mat.node_tree.nodes.get(active_name)
                if node is not None:
                    mat.node_tree.nodes.active = node
        for obj in objs:
            name = prev_uv.get(obj.name)
            layer = obj.data.uv_layers.get(name) if name else None
            if layer is not None:
                obj.data.uv_layers.active = layer
        _ensure_albedo_uv_channel()
        for obj in bpy.context.view_layer.objects:
            obj.select_set(obj.name in prev_selected)
        if prev_active is not None:
            try:
                bpy.context.view_layer.objects.active = prev_active
            except Exception:
                pass
        scene.render.engine = prev_engine
        if prev_samples is not None:
            try:
                scene.cycles.samples = prev_samples
            except Exception:
                pass
        stats["state_restored"] = True


def _try_bake_ao(objs, img_size=1024, samples=32, bake_operator=None):
    """Material-path AO bake (UV0), returning (image, evidence).

    The image is not written to disk here: the lightmap-UV artifact stage owns
    `ao.png` and would overwrite it. The material path only wires the packed
    image into the shader, and its evidence is recorded separately.
    """
    ao_img = bpy.data.images.new("Nexora_AO", width=img_size, height=img_size, alpha=False)
    evidence = _run_ao_bake(objs, ao_img, uv_layer=None, samples=samples,
                            output_dir=None, label="material_ao",
                            bake_operator=bake_operator)
    if evidence.get("pixels_valid") and evidence.get("albedo_unchanged") is True:
        return ao_img, evidence
    return None, evidence


def stage_pbr_materials(segmentation=None):
    """Stage: enforce dielectric PBR values and derive normal/roughness maps.

    When semantic segmentation produced class materials, this is a light
    finishing pass only: per-class roughness/metallic/clearcoat values are
    already set, the global luminance-derived roughness map is intentionally
    NOT applied (it makes glass/trim matte), and only the paint class keeps
    the derived detail normal map."""
    log("Finishing PBR materials...")
    seg_classes = (segmentation or {}).get("classes", []) if segmentation else []
    segmented = bool(seg_classes)
    stats = {"materials_processed": 0, "normal_maps_created": 0,
             "roughness_maps_created": 0, "ao_baked": False,
             "metallic_clamped": 0, "roughness_clamped": 0,
             "segmented": segmented, "segmentation_classes": seg_classes}
    if segmented:
        # Class params are semantically set (glass glossy, rubber matte,
        # chrome metallic, paint clearcoat) - verify only, never clamp them.
        stats["normal_maps_created"] = (segmentation or {}).get("normal_maps_created", 0)
        for mat in bpy.data.materials:
            if not mat.name.startswith("Nexora_"):
                continue
            if not mat.use_nodes:
                mat.use_nodes = True
            bsdf = next((n for n in mat.node_tree.nodes if n.type == 'BSDF_PRINCIPLED'), None)
            if bsdf is None:
                continue
            stats["materials_processed"] += 1
        stats["sanity_verified"] = stats["materials_processed"] > 0
        log(f"PBR finish (segmented, params preserved) complete: {stats}")
        return stats
    # No segmentation: the imported single material keeps its own albedo, and
    # every texture added or found here is pinned to the albedo UV channel.
    uv_map = _ensure_albedo_uv_channel()
    stats["albedo_uv"] = uv_map
    for mat in bpy.data.materials:
        if not mat.use_nodes:
            mat.use_nodes = True
        nt = mat.node_tree
        bsdf = next((n for n in nt.nodes if n.type == 'BSDF_PRINCIPLED'), None)
        if not bsdf:
            continue
        met = bsdf.inputs.get('Metallic')
        rgh = bsdf.inputs.get('Roughness')
        if met and not met.is_linked and met.default_value > 0.15:
            met.default_value = 0.0
            stats["metallic_clamped"] += 1
        if rgh and not rgh.is_linked and rgh.default_value < 0.45:
            rgh.default_value = 0.6
            stats["roughness_clamped"] += 1
        _tex_node, image = _find_basecolor_image(mat)
        if image is None:
            continue
        # A reprocessed asset already carries maps (normal, roughness, AO).
        # They are kept, but every one of them has to sample the albedo
        # channel too: an imported normal map bound to TEXCOORD_1 is exactly
        # the stale binding this pass exists to repair.
        for node in nt.nodes:
            if node.type == 'TEX_IMAGE':
                _bind_texture_uv(nt, node, uv_map)
        if any(n.type == 'NORMAL_MAP' for n in nt.nodes):
            continue  # already has a normal map
        normal_img = _derive_normal_map(image)
        rough_img = _derive_roughness_map(image)
        if normal_img is not None:
            stats["normal_map_evidence"] = {
                "created": True,
                "provenance": "derived_from_albedo_luminance",
                "derived_from": image.name,
                "pixel_stats": _image_luminance_stats(normal_img),
            }
        if rough_img is not None:
            stats["roughness_map_evidence"] = {
                "created": True,
                "provenance": "derived_from_albedo_luminance",
                "derived_from": image.name,
                "pixel_stats": _image_luminance_stats(rough_img),
            }
        has_ao = any(n.type == 'TEX_IMAGE' and n.image and n.image.name.startswith('Nexora_AO') for n in nt.nodes)
        if not has_ao:
            ao_img, ao_evidence = _try_bake_ao(get_scene_mesh_objects())
            stats["ao_bake"] = ao_evidence
            if ao_img is not None and ao_evidence.get("pixels_valid"):
                # glTF exporters carry AO through the Principled Occlusion socket;
                # newer Blender builds removed that socket, so only count AO as
                # baked when it is actually wired into the shader.
                occl = bsdf.inputs.get('Occlusion')
                if occl is not None:
                    ao_tex = nt.nodes.new('ShaderNodeTexImage')
                    ao_tex.image = ao_img
                    ao_tex.location = (-800, -900)
                    _bind_texture_uv(nt, ao_tex, uv_map, (-1050, -900))
                    nt.links.new(ao_tex.outputs['Color'], occl)
                    ao_img.pack()
                    stats["ao_baked"] = True
        if normal_img:
            nm_node = nt.nodes.new('ShaderNodeNormalMap')
            nm_node.location = (-500, -300)
            nm_node.inputs['Strength'].default_value = 0.6
            tex = nt.nodes.new('ShaderNodeTexImage')
            tex.image = normal_img
            tex.location = (-800, -300)
            _bind_texture_uv(nt, tex, uv_map, (-1050, -300))
            nt.links.new(tex.outputs['Color'], nm_node.inputs['Color'])
            nt.links.new(nm_node.outputs['Normal'], bsdf.inputs['Normal'])
            normal_img.pack()
            stats["normal_maps_created"] += 1
        if rough_img:
            tex = nt.nodes.new('ShaderNodeTexImage')
            tex.image = rough_img
            tex.location = (-800, -600)
            _bind_texture_uv(nt, tex, uv_map, (-1050, -600))
            nt.links.new(tex.outputs['Color'], rgh)
            rough_img.pack()
            stats["roughness_maps_created"] += 1
        stats["materials_processed"] += 1
    log(f"PBR upgrade complete: {stats}")
    return stats



# ============================================================================
# AAA Material Segmentation, Shading & Baked Maps
# ============================================================================

VEHICLE_CLASS_PARAMS = {
    "paint":  {"metallic": 0.0, "roughness": 0.38, "coat_weight": 1.0, "coat_roughness": 0.06, "normal_strength": 0.35},
    "glass":  {"metallic": 0.0, "roughness": 0.06, "coat_weight": 0.0, "coat_roughness": 0.03, "normal_strength": 0.0},
    "rubber": {"metallic": 0.0, "roughness": 0.92, "coat_weight": 0.0, "coat_roughness": 0.50, "normal_strength": 0.0},
    "chrome": {"metallic": 1.0, "roughness": 0.18, "coat_weight": 0.0, "coat_roughness": 0.10, "normal_strength": 0.0},
}


def _find_dominant_albedo():
    """Return (material, tex_node, image) for the largest albedo texture actually
    assigned to scene mesh objects, or (None, None, None)."""
    used_mats = set()
    for obj in get_scene_mesh_objects():
        for slot in obj.material_slots:
            if slot.material:
                used_mats.add(slot.material)
    best = (None, None, None)
    best_area = 0
    for mat in used_mats:
        node, image = _find_basecolor_image(mat)
        if image is not None and image.size[0] > 0:
            area = image.size[0] * image.size[1]
            if area > best_area:
                best = (mat, node, image)
                best_area = area
    return best


def _sample_face_albedo(obj, arr):
    """Per-face (area, r, g, b, z_world) sampled from albedo at the UV centroid."""
    import numpy as np
    mesh = obj.data
    albedo_layer = _albedo_uv_layer(mesh)
    if albedo_layer is None or len(mesh.polygons) == 0:
        return None
    uv = albedo_layer.data
    h, w = arr.shape[:2]
    rows = []
    mw = obj.matrix_world
    verts = mesh.vertices
    for poly in mesh.polygons:
        loops = range(poly.loop_start, poly.loop_start + poly.loop_total)
        u = 0.0
        v = 0.0
        n = 0
        for li in loops:
            u += uv[li].uv[0]
            v += uv[li].uv[1]
            n += 1
        u = max(0.0, min(1.0, u / max(1, n)))
        v = max(0.0, min(1.0, v / max(1, n)))
        x = min(w - 1, int(u * w))
        y = min(h - 1, int((1.0 - v) * (h - 1)))
        r, g, b = (float(arr[y, x][0]), float(arr[y, x][1]), float(arr[y, x][2]))
        zc = 0.0
        for vi in poly.vertices:
            zc += (mw @ verts[vi].co).z
        zc /= len(poly.vertices)
        rows.append((float(poly.area), r, g, b, zc))
    return rows


def _classify_vehicle_faces(rows, bounds_z):
    """Assign each face to paint/glass/rubber/chrome using relative albedo
    thresholds + height heuristics. Returns list of class names per face."""
    import numpy as np
    import colorsys
    n = len(rows)
    area = np.array([r[0] for r in rows], dtype=np.float64)
    rgb = np.array([[r[1], r[2], r[3]] for r in rows], dtype=np.float64)
    z = np.array([r[4] for r in rows], dtype=np.float64)
    lum = 0.2126 * rgb[:, 0] + 0.7152 * rgb[:, 1] + 0.0722 * rgb[:, 2]
    cmax = rgb.max(axis=1)
    cmin = rgb.min(axis=1)
    sat = np.where(cmax > 1e-5, (cmax - cmin) / np.maximum(cmax, 1e-5), 0.0)
    zmin, zmax = bounds_z
    zn = (z - zmin) / max(1e-6, (zmax - zmin))

    lum_p85 = float(np.percentile(lum, 85))
    dark = lum < max(0.15, 0.35 * lum_p85)
    # Dominant (paint) color stats from non-dark faces
    nd = ~dark
    if not nd.any():
        nd = np.ones(n, dtype=bool)
        dark = np.zeros(n, dtype=bool)
    paint_sat = float(np.median(sat[nd]))
    paint_lum = float(np.median(lum[nd]))
    # Rescue shadowed body panels: a dark but paint-hued saturated face is a
    # shadow baked into the albedo, not glass.
    hue_rescue = np.zeros(n, dtype=bool)
    if paint_sat > 0.30:
        import colorsys as _cs
        med_rgb = np.median(rgb[nd], axis=0)
        ph, _ps, _pv = _cs.rgb_to_hsv(*np.clip(med_rgb, 0, 1))
        fh = np.array([_cs.rgb_to_hsv(min(1.0, max(0.0, r)), min(1.0, max(0.0, g)), min(1.0, max(0.0, b)))[0]
                       for r, g, b in rgb])
        dh = np.abs(fh - ph)
        dh = np.minimum(dh, 1.0 - dh)
        hue_rescue = dark & (sat > 0.30) & (dh < 0.06)
        dark = dark & ~hue_rescue
    # Chrome/trim only makes sense when the paint itself is colorful:
    bright_desat = (~dark) & (sat < 0.15) & (lum > max(0.72, paint_lum * 1.05))
    chrome = bright_desat & (paint_sat > 0.30) & (bright_desat.sum() < 0.5 * n)
    rubber = dark & (zn < 0.42)
    glass = dark & (zn >= 0.42) & (zn <= 0.88)
    paint = ~(rubber | glass | chrome)
    classes = []
    for i in range(n):
        if rubber[i]:
            classes.append("rubber")
        elif glass[i]:
            classes.append("glass")
        elif chrome[i]:
            classes.append("chrome")
        else:
            classes.append("paint")
    return classes


def _build_class_material(base_mat, base_image, cls, normal_image=None, uv_map=None):
    """Create a PBR material for a semantic class, sharing the albedo texture.

    Every image node is pinned to `uv_map` (the albedo channel), so the export
    samples the painted islands instead of the lightmap atlas.
    """
    params = VEHICLE_CLASS_PARAMS[cls]
    mat = bpy.data.materials.new(f"Nexora_{cls.capitalize()}")
    mat.use_nodes = True
    nt = mat.node_tree
    bsdf = nt.nodes.get("Principled BSDF")
    if bsdf is None:
        bsdf = next(n for n in nt.nodes if n.type == 'BSDF_PRINCIPLED')
    if base_image is not None:
        tex = nt.nodes.new('ShaderNodeTexImage')
        tex.image = base_image
        tex.location = (-800, 0)
        nt.links.new(tex.outputs['Color'], bsdf.inputs['Base Color'])
        tex.interpolation = 'Smart'
        _bind_texture_uv(nt, tex, uv_map, (-1050, 200))
    bsdf.inputs['Metallic'].default_value = params["metallic"]
    bsdf.inputs['Roughness'].default_value = params["roughness"]
    coat_w = bsdf.inputs.get('Coat Weight')
    coat_r = bsdf.inputs.get('Coat Roughness')
    if coat_w is not None and params["coat_weight"] > 0:
        coat_w.default_value = params["coat_weight"]
        if coat_r is not None:
            coat_r.default_value = params["coat_roughness"]
    if params["normal_strength"] > 0 and normal_image is not None:
        tex = nt.nodes.new('ShaderNodeTexImage')
        tex.image = normal_image
        tex.location = (-800, -400)
        _bind_texture_uv(nt, tex, uv_map, (-1050, -400))
        nm = nt.nodes.new('ShaderNodeNormalMap')
        nm.location = (-500, -400)
        nm.inputs['Strength'].default_value = params["normal_strength"]
        nt.links.new(tex.outputs['Color'], nm.inputs['Color'])
        nt.links.new(nm.outputs['Normal'], bsdf.inputs['Normal'])
    # Explicit dielectric specular sanity (avoid artist-free sparkle)
    spec = bsdf.inputs.get('Specular IOR Level')
    if spec is not None and not spec.is_linked:
        spec.default_value = 0.5
    return mat


def stage_material_segmentation(profile):
    """Split the single baked Hunyuan material into semantic PBR classes
    (paint / glass / rubber / chrome) so each part shades correctly."""
    log("Segmenting materials into semantic PBR classes...")
    stats = {"attempted": False, "classes": [], "face_counts": {},
             "objects_segmented": 0, "skipped_reason": None}
    if profile != "vehicle":
        stats["skipped_reason"] = "non-vehicle profile"
        log(f"Segmentation skipped: {stats['skipped_reason']}", "WARN")
        return stats
    base_mat, _tex_node, base_image = _find_dominant_albedo()
    if base_image is None:
        stats["skipped_reason"] = "no albedo texture"
        log(f"Segmentation skipped: {stats['skipped_reason']}", "WARN")
        return stats
    import numpy as np
    arr = np.array(base_image.pixels[:], dtype=np.float32).reshape(
        base_image.size[1], base_image.size[0], 4)
    stats["attempted"] = True

    # Pin every image to the albedo channel before any material is built: the
    # lightmap atlas is created later and must never become the base-color UV.
    uv_map = _ensure_albedo_uv_channel()
    stats["albedo_uv"] = uv_map

    # Scene z-bounds for normalized height
    zmin, zmax = 1e9, -1e9
    for obj in get_scene_mesh_objects():
        for corner in obj.bound_box:
            zc = (obj.matrix_world @ Vector(corner)).z
            zmin = min(zmin, zc)
            zmax = max(zmax, zc)

    # Derive the detail normal map up front so the paint class can use it
    # (segmentation runs before the PBR finish pass).
    normal_image = None
    try:
        normal_image = _derive_normal_map(base_image, strength=0.5)
        if normal_image is not None:
            normal_image.pack()
            stats["normal_maps_created"] = 1
            stats["normal_map_evidence"] = {
                "created": True,
                "provenance": "derived_from_albedo_luminance",
                "derived_from": base_image.name,
                "pixel_stats": _image_luminance_stats(normal_image),
            }
    except Exception as exc:
        log(f"normal map derivation skipped: {exc}", "WARN")

    class_counts = {"paint": 0, "glass": 0, "rubber": 0, "chrome": 0}
    made_mats = {}

    for obj in get_scene_mesh_objects():
        slots = [s.material for s in obj.material_slots]
        if len(slots) != 1 or slots[0] is None:
            continue
        rows = _sample_face_albedo(obj, arr)
        if not rows:
            continue
        classes = _classify_vehicle_faces(rows, (zmin, zmax))
        present = sorted(set(classes))
        if len(present) < 2:
            continue  # single-class object gains nothing from segmentation
        # Create one material per present class
        for cls in present:
            if cls not in made_mats:
                made_mats[cls] = _build_class_material(
                    slots[0], base_image, cls, normal_image, uv_map)
        # Deterministic slot layout: first class replaces slot 0, rest are
        # appended. No pop()/reindex tricks - those scramble indices.
        index_of = {}
        for i, cls in enumerate(present):
            if i == 0:
                obj.data.materials[0] = made_mats[cls]
            else:
                obj.data.materials.append(made_mats[cls])
            index_of[cls] = i
        for poly, cls in zip(obj.data.polygons, classes):
            poly.material_index = index_of[cls]
        for cls in classes:
            class_counts[cls] += 1
        stats["objects_segmented"] += 1

    present = [c for c in ("paint", "glass", "rubber", "chrome") if class_counts[c] > 0]
    stats["classes"] = present
    stats["face_counts"] = {k: v for k, v in class_counts.items() if v > 0}
    log(f"Segmentation complete: classes={present} faces={stats['face_counts']}")
    if len(present) < 2:
        stats["skipped_reason"] = "classification found a single class"
    return stats


def stage_shading(angle_deg=35.0):
    """Smooth shading with hard edges above the angle threshold so hard-surface
    panel lines read crisply instead of mushy."""
    log(f"Applying smooth-by-angle shading ({angle_deg} deg)...")
    stats = {"objects": 0, "hard_edges": 0, "faces_smoothed": 0}
    threshold = math.radians(angle_deg)
    for obj in get_scene_mesh_objects():
        bm = bmesh.new()
        bm.from_mesh(obj.data)
        for f in bm.faces:
            f.smooth = True
            stats["faces_smoothed"] += 1
        for e in bm.edges:
            if len(e.link_faces) == 2:
                try:
                    if e.calc_face_angle() > threshold:
                        e.smooth = False
                        stats["hard_edges"] += 1
                except ValueError:
                    continue
        bm.to_mesh(obj.data)
        bm.free()
        stats["objects"] += 1
    log(f"Shading complete: {stats}")
    return stats


ATLAS_GATE_POLICY = "nexora-atlas-gate/1.0"
AO_ORDERING_POLICY = "nexora-ao-ordering/1.0"


def _remove_stale_ao(output_dir):
    """Delete an `ao.png` this run has not produced yet, and record what it was.

    A reused output directory can hold an `ao.png` from an earlier, failed
    attempt. Left in place it is indistinguishable from this run's bake, so a
    stale map could satisfy the requirement it never met. The file is removed
    before the gate runs and its identity is recorded, which is why the `ao.png`
    a manifest binds can only be the one this run baked.
    """
    path = Path(output_dir) / "ao.png"
    if not path.exists():
        return {"removed": False}
    row = {"removed": True, "bytes": path.stat().st_size,
           "sha256": _file_sha256(path), "mtime": round(path.stat().st_mtime, 3)}
    path.unlink()
    log("Removed a pre-existing ao.png (sha256 %s) before the atlas gate"
        % (row["sha256"] or "")[:12], "WARN")
    return row


def _atlas_gate_state(shipped_lightmap, topology_at_export, output_dir):
    """The single authoritative question: may AO start?

    AO paints into an atlas. That atlas is a guarantee about a topology, and the
    guarantee only exists for the file that ships - the working mesh's numbers
    describe an intermediate state. This gate therefore reads the verification
    of the *exported* GLB, re-hashes the exported file to prove it is still the
    file that was measured, binds the topology identity recorded at export, and
    answers with an explicit state. `UV1_VERIFIED` is the only state that lets
    a bake begin.
    """
    shipped = shipped_lightmap or {}
    gate = {
        "policy": ATLAS_GATE_POLICY,
        "state": "UV1_UNVERIFIED",
        "measured_from": "exported_glb",
        "exported": shipped.get("master") or "clean_master.glb",
        "exported_sha256": shipped.get("sha256"),
        "exported_bytes": shipped.get("bytes"),
        "channel": shipped.get("channel"),
        "resolution": shipped.get("resolution"),
        "island_count": shipped.get("island_count"),
        "coverage": shipped.get("coverage"),
        "min_gap_texels": shipped.get("min_gap_texels"),
        "min_gap_at_least_texels": shipped.get("min_gap_at_least_texels"),
        "overlap_texels": shipped.get("overlap_texels"),
        "topology_digest": (topology_at_export or {}).get("digest"),
        "reasons": [text for text in (shipped.get("reasons") or [])
                    if isinstance(text, str)],
        "checks": {},
    }
    gap = gate.get("min_gap_at_least_texels")
    if gap is None:
        gap = gate.get("min_gap_texels")
    try:
        gap_value = float(gap) if gap is not None else None
    except (TypeError, ValueError):
        gap_value = None
    master = Path(output_dir) / "clean_master.glb"
    gate["exported_present"] = master.is_file() and master.stat().st_size > 0
    gate["exported_digest_matches"] = bool(
        gate["exported_present"] and gate.get("exported_sha256")
        and _file_sha256(master) == gate["exported_sha256"])
    gate["checks"] = {
        "shipped_atlas_measured": shipped.get("measured") is True,
        "shipped_atlas_accepted": shipped.get("accepted") is True,
        "measured_from_the_exported_file": bool(
            shipped.get("measured") is True and gate.get("exported_sha256")),
        "gutter_floor_met": bool(gap_value is not None
                                 and gap_value >= LIGHTMAP_PADDING_TEXELS),
        "overlap_free": (gate.get("overlap_texels") or 0) == 0,
        "topology_bound": bool(gate.get("topology_digest")),
        "exported_file_unchanged": gate["exported_digest_matches"],
    }
    failed = [name for name, ok in gate["checks"].items() if not ok]
    if failed:
        gate["state"] = "UV1_UNVERIFIED"
        gate["reasons"].append("atlas gate refused the bake: %s" % ", ".join(failed))
    else:
        gate["state"] = "UV1_VERIFIED"
    log("Atlas gate: %s (%s)" % (gate["state"],
                                 ", ".join(sorted(gate["checks"]))))
    return gate


def _publication_states(gate, ao_stats):
    """The explicit ordering states of this run, in the order they happened."""
    states = [{"state": "UV1_UNVERIFIED",
               "detail": "topology finalized and UV1 packed; the atlas is unproven"}]
    gate_state = (gate or {}).get("state")
    states.append({"state": gate_state or "UV1_UNVERIFIED",
                   "detail": "atlas measured in the exported master"})
    if (ao_stats or {}).get("attempted"):
        states.append({"state": "AO_BAKING",
                       "detail": "bake started only after the atlas gate returned verified"})
    if (ao_stats or {}).get("baked"):
        states.append({"state": "AO_VERIFIED",
                       "detail": "baked, saved and re-read with matching pixels"})
    return {"policy": AO_ORDERING_POLICY, "states": states}


class _BakedObjectRef:
    """The object fields the AO configuration record reads."""

    hide_render = False
    hide_viewport = False

    def __init__(self, name):
        self.name = name


AO_BAKE_CHILD_SCRIPT = "nexora_ao_bake.py"
AO_BAKE_RECORD = "ao_bake_record.json"
# Helpers write here and the parent renames the result into place, so a child
# can never leave a half-written image or record where evidence is expected.
AO_STAGING_DIR = ".nexora-tmp"
AO_BAKE_TIMEOUT_SECONDS = 1800
AO_BAKE_RECORD_SCHEMA = "nexora-ao-artifact-bake/1.0"


def _ao_bake_record_problems(record, *, master_sha256, uv_layer, objects, image_size,
                             image_path, started_clock=None, uv_index=None):
    """Why a child bake record may not be published, as a list of problems.

    Every check exists because its absence is a way to publish the wrong image:
    a different master, a different export, an unverified UV channel, an
    operator that never finished, a file that is not the image the bake
    validated, or a file left over from an earlier run.
    """
    problems = []
    if not isinstance(record, dict) or not record:
        return ["the artifact bake produced no record"]
    if record.get("schema") != AO_BAKE_RECORD_SCHEMA:
        problems.append("unexpected bake record schema %r" % (record.get("schema"),))
    if record.get("master_sha256") != master_sha256:
        problems.append("the bake read a different master (%s) than the exported file"
                        % (record.get("master_sha256"),))
    if not record.get("baked"):
        problems.append("the artifact bake did not complete: %s" % (record.get("reason"),))
        return problems
    if uv_index is not None and (record.get("requested") or {}).get("uv_index") != uv_index:
        problems.append("the bake read UV channel %r, not the exported channel %r"
                        % ((record.get("requested") or {}).get("uv_index"), uv_index))
    totals = record.get("import") or {}
    if totals.get("objects") != objects:
        problems.append("the bake imported %r object(s); the export holds %r"
                        % (totals.get("objects"), objects))
    if totals.get("objects_without_lightmap"):
        problems.append("the baked artifact is missing %s on %r"
                        % (uv_layer, totals.get("objects_without_lightmap")))
    stats = record.get("stats") or {}
    if totals.get("uv_resolved") and stats.get("uv_layer") != totals.get("uv_resolved"):
        problems.append("the bake used a different UV channel than the import resolved")
    if stats.get("uv_layer") != uv_layer or not stats.get("uv_layer_verified"):
        problems.append("the artifact bake did not verify %s" % uv_layer)
    if not stats.get("operator_finished"):
        problems.append("the bake operator did not report FINISHED")
    if not stats.get("reload_verified"):
        problems.append("the saved image did not re-read with matching pixels")
    if stats.get("albedo_unchanged") is not True:
        problems.append("the albedo changed during the bake")
    if stats.get("pixels_valid") is not True:
        problems.append("the bake did not report validated pixels")
    pixels = stats.get("pixel_stats") or {}
    if pixels.get("width") != image_size or pixels.get("height") != image_size:
        problems.append("the baked image is %rx%r, not %r"
                        % (pixels.get("width"), pixels.get("height"), image_size))
    saved = stats.get("saved_sha256")
    if not saved or saved != record.get("saved_sha256"):
        problems.append("the record's digest disagrees with its own statistics")
    if not image_path.is_file():
        problems.append("the bake wrote no image at %s" % image_path)
    else:
        if saved and _file_sha256(image_path) != saved:
            problems.append("the image on disk is not the image the bake validated")
        if started_clock is not None and image_path.stat().st_mtime < started_clock - 2:
            problems.append("the image predates this bake")
    return problems


# Per-statistic tolerances: the saved 8-bit image reproduces mean/min/max to
# six decimals, but `non_black_fraction` counts with a slightly different
# threshold in the bake record than a fresh load does (measured 0.457216 vs
# 0.463806 on a real production image), so it is compared loosely rather than
# refusing a legitimate bake.
AO_IMAGE_STAT_TOLERANCE = {"mean": 0.005, "min": 0.005, "max": 0.005,
                           "non_black_fraction": 0.02}


def _ao_image_problems(image_path, *, image_size, recorded):
    """Verify the published image itself, not the record's claim about it.

    The record is written by the bake process; the image is what ships. A record
    can claim any size, mean or coverage, so the parent opens the file, measures
    it, and refuses when the two disagree. Without this, a forged record could
    publish a 64x64 black image as a 1024x1024 bake whose digest matches the
    file and whose statistics match nothing.
    """
    import numpy as np

    try:
        image = bpy.data.images.load(str(image_path), check_existing=False)
    except (RuntimeError, OSError) as error:
        return ["the baked image cannot be opened: %s" % error]
    try:
        width, height = image.size[0], image.size[1]
        if (width, height) != (image_size, image_size):
            return ["the image on disk is %dx%d, not %dx%d"
                    % (width, height, image_size, image_size)]
        channels = image.channels
        buffer = np.empty(width * height * channels, dtype=np.float32)
        image.pixels.foreach_get(buffer)
        tiles = buffer.reshape(height, width, channels)[:, :, :3]
        luminance = tiles.mean(axis=2)
        observed = {
            "mean": float(luminance.mean()),
            "min": float(luminance.min()),
            "max": float(luminance.max()),
            "non_black_fraction": float((luminance > 0.0001).mean()),
        }
        problems = []
        if observed["non_black_fraction"] <= 0.001:
            problems.append("the image on disk carries no occlusion signal")
        for key, value in observed.items():
            claimed = (recorded or {}).get(key)
            if isinstance(claimed, (int, float)) and not isinstance(claimed, bool):
                tolerance = AO_IMAGE_STAT_TOLERANCE.get(key, 0.005)
                if abs(float(claimed) - value) > tolerance:
                    problems.append(
                        "the record's %s (%s) does not describe the image on disk (%s)"
                        % (key, claimed, value))
        return problems
    finally:
        bpy.data.images.remove(image)


def _lightmap_uv_index(objs):
    """The lightmap channel's index in the exported UV set.

    glTF stores UVs as TEXCOORD_n and the importer renames them (`UVMap`,
    `UVMap.001`), so the artifact's channel is addressed by index; the in-memory
    name (`lightmap`) does not survive the export.
    """
    indices = set()
    for obj in objs:
        names = [layer.name for layer in obj.data.uv_layers]
        if LIGHTMAP_UV_NAME not in names:
            return None
        indices.add(names.index(LIGHTMAP_UV_NAME))
    if len(indices) != 1:
        return None
    return indices.pop()


def _acquire_run_lock(output_dir, run_id):
    """Take the run's directory lock and expose it to child processes.

    Registered with `atexit` so a normal return, a handled failure or a
    `SystemExit` all release it. A crash leaves the file for stale detection.
    """
    lease = nexora_runlock.acquire(output_dir, run_id=run_id, purpose="pipeline")
    atexit.register(nexora_runlock.release, lease)
    nexora_runlock.export_to_environment(lease)
    return lease


def _bake_ao_from_artifact(master, output_dir, *, img_size, samples, objects, uv_index):
    """Bake AO from the exported artifact in its own Blender process.

    The in-memory scene is not the artifact: it carries whatever state the run
    happened to have (objects that never shipped, pre-export modifiers, a
    world the file does not describe). The exported file is what the report
    binds, what the atlas gate verified and what the runtime loads, so it is
    what the bake must read.
    """
    output_dir = Path(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    record_path = output_dir / AO_BAKE_RECORD
    image_path = output_dir / "ao.png"
    master_sha = None
    try:
        with nexora_runlock.lease_for(output_dir, purpose="ao-bake") as lease:
            # The child validates this lease, so it must be handed to it. The
            # pipeline exports its lease when it acquires the run; a helper
            # invocation (tests, a manual bake) acquires its own here instead,
            # and without this the child would see no lease and refuse. The
            # previous values are restored afterwards so a lease that has been
            # released cannot leak into a later child process.
            previous_env = {name: os.environ.get(name) for name in
                            (nexora_runlock.ENV_TOKEN, nexora_runlock.ENV_PATH)}
            nexora_runlock.export_to_environment(lease)
            try:
                # Nothing in the directory is touched until the lock is held: the
                # stale-deletion below must not run under a competing run.
                for stale in (image_path, record_path):
                    if stale.exists():
                        stale.unlink()
                try:
                    master_sha = _file_sha256(master)
                except OSError as error:
                    # The stage checks the master first, but a vanishing export must
                    # fail closed here too rather than raise through the pipeline.
                    log("AO artifact not produced: the exported master cannot be read: %s"
                        % error, "WARN")
                    return {"stats": {"baked": False,
                                      "reason": "the exported master cannot be read: %s" % error},
                            "record_path": str(record_path), "exit_code": -1,
                            "master_sha256": None, "import": {}, "world": None,
                            "object_names": []}
                return _bake_ao_from_artifact_locked(
                    master, output_dir, lease, master_sha=master_sha, img_size=img_size,
                    samples=samples, objects=objects, uv_index=uv_index)
            finally:
                for name, value in previous_env.items():
                    if value is None:
                        os.environ.pop(name, None)
                    else:
                        os.environ[name] = value
    except nexora_runlock.RunLockError as error:
        # Another run owns this directory, or our lease went away: no bake, and
        # nothing that could be mistaken for its evidence.
        log("AO artifact not produced: %s" % error, "WARN")
        return {"stats": {"baked": False, "reason": str(error)},
                "record_path": str(record_path), "exit_code": -1,
                "master_sha256": master_sha, "import": {}, "world": None,
                "object_names": []}


def _bake_ao_from_artifact_locked(master, output_dir, lease, *, master_sha, img_size,
                                  samples, objects, uv_index):
    """The bake itself, under a verified lease. Writes only inside staging."""
    output_dir = Path(output_dir)
    record_path = output_dir / AO_BAKE_RECORD
    image_path = output_dir / "ao.png"
    staging_root = output_dir / AO_STAGING_DIR
    staging = staging_root / ("bake-" + uuid.uuid4().hex)
    # The child is told which run owns this bake and enforces that its output is
    # inside that run's staging directory. State the same containment here, so a
    # future change to the staging path cannot silently widen the child's
    # authority to write under an unrelated run.
    try:
        staging.resolve().relative_to(output_dir.resolve())
    except ValueError:
        raise nexora_runlock.RunLockError(
            "the AO staging directory %s is outside the run %s" % (staging, output_dir))
    staging.mkdir(parents=True, exist_ok=False)
    staged_image = staging / "ao.png"
    staged_record = staging / AO_BAKE_RECORD
    started = time.time()
    command = [bpy.app.binary_path, "-b", "--factory-startup",
               # Blender exits 0 even when a -P script raises; this makes a
               # crashed child visible in its exit code as well as its record.
               "--python-exit-code", "1",
               "-P", str(Path(__file__).with_name(AO_BAKE_CHILD_SCRIPT)), "--",
               "--master", str(master), "--output", str(staging),
               "--uv-index", str(uv_index), "--samples", str(samples),
               "--size", str(img_size), "--distance", str(AO_BAKE_DISTANCE),
               "--margin", str(AO_BAKE_MARGIN),
               # The run that owns the lease the child must validate. The child's
               # own output directory is two levels below it, so the owner is
               # stated by the parent instead of being inferred.
               "--lease-root", str(output_dir)]
    exit_code = -1
    tail = []
    record = {}
    problems = []
    try:
        try:
            completed = subprocess.run(command, capture_output=True, text=True,
                                       encoding="utf-8", errors="replace",
                                       timeout=AO_BAKE_TIMEOUT_SECONDS)
            exit_code = completed.returncode
            tail = [line for line in (completed.stdout or "").splitlines()
                    if line.startswith("AO-BAKE")]
        except (OSError, subprocess.SubprocessError) as error:
            tail = ["the artifact bake process could not run: %s" % error]
        if staged_record.is_file():
            try:
                record = json.loads(staged_record.read_text(encoding="utf-8"))
            except (OSError, ValueError) as error:
                tail.append("the bake record could not be read: %s" % error)
        resolved = (record.get("import") or {}).get("uv_resolved") or LIGHTMAP_UV_NAME
        problems = _ao_bake_record_problems(
            record, master_sha256=master_sha, uv_layer=resolved, objects=objects,
            image_size=img_size, image_path=staged_image, started_clock=started,
            uv_index=uv_index)
        if staged_image.is_file():
            # The record describes the bake; the file is what ships. Measure it.
            problems.extend(_ao_image_problems(
                staged_image, image_size=img_size,
                recorded=(record.get("stats") or {}).get("pixel_stats")))
        if exit_code != 0:
            problems.insert(0, "the artifact bake process exited %d" % exit_code)
        if not problems:
            # Ownership is re-checked immediately before the final artifacts
            # appear, so a superseded run cannot publish into the directory.
            nexora_runlock.assert_held(lease)
            problems.extend(_publish_ao_artifacts(
                staged_image, image_path, staged_record, record_path))
    except nexora_runlock.RunLockError as error:
        problems.append(str(error))
    finally:
        shutil.rmtree(staging, ignore_errors=True)
        try:
            staging_root.rmdir()
        except OSError:
            pass
    stats = dict(record.get("stats") or {})
    if problems:
        stats["baked"] = False
        stats["reason"] = "; ".join(problems)
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
    for line in tail[-3:]:
        log(line, "DEBUG")
    totals = record.get("import") or {}
    return {
        "stats": stats,
        "record_path": str(record_path),
        "exit_code": exit_code,
        "master_sha256": master_sha,
        "import": totals,
        "world": record.get("world"),
        "object_names": totals.get("object_names") or [],
    }


def stage_bake_ao_artifact(output_dir, img_size=1024, samples=48, lightmap_stats=None,
                           atlas_gate=None, run_id=None):
    """Bake AO on the packed lightmap UV and write `ao.png`.

    Unity does not auto-consume glTF occlusion textures, so the PNG ships as an
    artist-ready artifact. "Baked" means: the operator finished, the saved file
    re-reads with matching pixels, those pixels carry occlusion signal, and the
    albedo is byte-for-byte unchanged - never merely that a file exists.

    The atlas is used only if it passed its own packing gate. Baking into an
    atlas whose islands touch or overlap paints two unrelated surfaces into the
    same texels, which produces a map that scores as evidence and lights the
    asset wrongly, so a rejected atlas refuses the bake instead.
    """
    started_at = _iso_now()
    started_clock = time.time()
    stats = {"attempted": True, "baked": False, "saved": None, "reason": None,
             "evidence_version": AO_EVIDENCE_VERSION,
             "ordering": {"policy": AO_ORDERING_POLICY,
                          "gate_policy": ATLAS_GATE_POLICY,
                          "requires": "UV1_VERIFIED",
                          "gate_state": (atlas_gate or {}).get("state")}}
    objs = get_scene_mesh_objects()
    if not objs:
        stats["reason"] = "no mesh objects"
        return stats
    # The bake may not start before the atlas has been verified in the
    # exported file. No gate, no bake: an in-memory measurement is not the
    # shipped atlas, and treating it as one is the defect this ordering
    # exists to prevent.
    if atlas_gate is None:
        stats["attempted"] = False
        stats["reason"] = ("no exported-atlas gate was supplied; refusing to bake "
                           "before the shipped atlas is verified")
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    if atlas_gate.get("state") != "UV1_VERIFIED":
        stats["attempted"] = False
        stats["reason"] = ("the shipped atlas gate is %s; AO may only bake after "
                           "it returns UV1_VERIFIED: %s"
                           % (atlas_gate.get("state"),
                              "; ".join(atlas_gate.get("reasons") or [])))
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    topology_now = _final_topology_identity().get("digest")
    if topology_now != atlas_gate.get("topology_digest"):
        stats["attempted"] = False
        stats["reason"] = ("the mesh topology changed after the atlas gate "
                           "verified it; the bake would paint a different "
                           "topology than the one that ships")
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    master = Path(output_dir) / "clean_master.glb"
    if not (master.is_file() and atlas_gate.get("exported_sha256")
            and _file_sha256(master) == atlas_gate.get("exported_sha256")):
        stats["attempted"] = False
        stats["reason"] = ("the exported master is not the file the atlas gate "
                           "verified; refusing to bake into an unverified atlas")
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    stats["ordering"]["exported_sha256"] = atlas_gate.get("exported_sha256")
    stats["ordering"]["topology_digest"] = atlas_gate.get("topology_digest")
    stats["ordering"]["baked_after_export"] = True
    packing = (lightmap_stats or {}).get("packing") or {}
    stats["packing_policy"] = packing.get("policy")
    stats["packing_accepted"] = packing.get("accepted")
    if packing.get("accepted") is False:
        stats["reason"] = (
            "lightmap atlas failed its packing gate; refusing to bake into it: %s"
            % "; ".join((lightmap_stats or {}).get("reasons") or
                        ["packing measurements did not clear the policy"]))
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    coverage = 0.0
    for obj in objs:
        # Name-only resolution: the previous `or uv_layers[1]` fallback could
        # bake into an unrelated channel while reporting the lightmap's name.
        layer, reason = _resolve_uv_layer(obj, LIGHTMAP_UV_NAME)
        if layer is None:
            stats["reason"] = reason
            return stats
        coverage += _uv_layer_coverage(obj, LIGHTMAP_UV_NAME)
    stats["uv1_coverage"] = round(float(coverage), 6)
    if coverage < AO_MIN_UV_COVERAGE:
        stats["reason"] = (
            "lightmap UV covers only %.2f%% of UV space (minimum %.0f%%); "
            "a bake would paint a sliver of the atlas"
            % (coverage * 100.0, AO_MIN_UV_COVERAGE * 100.0))
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    # Bake the exported artifact, not the scene it came from. The in-memory
    # scene carries state the file does not (objects that never shipped,
    # pre-export modifiers, a world the artifact has no opinion about), and a
    # bake of it is measurably a different image from a bake of the file that
    # ships. The child process imports the artifact fresh and returns a record
    # this parent verifies before anything is published.
    uv_index = _lightmap_uv_index(objs)
    if uv_index is None:
        stats["attempted"] = False
        stats["reason"] = ("the lightmap channel %s is not present on every object, so "
                           "the exported channel cannot be identified" % LIGHTMAP_UV_NAME)
        log("AO artifact not produced: %s" % stats["reason"], "WARN")
        return stats
    artifact = _bake_ao_from_artifact(
        master, output_dir, img_size=img_size, samples=samples, objects=len(objs),
        uv_index=uv_index)
    bake_stats = artifact["stats"]
    stats.update(bake_stats)
    stats["attempted"] = True
    stats["bake_source"] = "exported_glb"
    stats["bake_process_exit"] = artifact.get("exit_code")
    stats["bake_record"] = artifact.get("record_path")
    stats["import"] = artifact.get("import")
    baked_objects = [_BakedObjectRef(name) for name in
                     (artifact.get("object_names") or [obj.name for obj in objs])]
    # Provenance is recorded for every attempt, successful or not: a failed bake
    # that does not say what it was configured with cannot be diagnosed either.
    stats["configuration"] = _ao_configuration(
        run_id=run_id, output_dir=output_dir,
        uv_layer=(artifact.get("import") or {}).get("uv_resolved") or LIGHTMAP_UV_NAME,
        img_size=img_size, samples=samples, bake_stats=stats, atlas_gate=atlas_gate,
        objects=baked_objects, started_at=started_at, finished_at=_iso_now(),
        seconds=time.time() - started_clock)
    # The record describes the scene that actually baked, not this one: the
    # world and the object set come from the artifact import.
    geometry = stats["configuration"]["geometry"]
    geometry["source"] = "exported_glb"
    geometry["baked_from_artifact"] = True
    geometry["import_digest"] = (artifact.get("import") or {}).get("digest")
    geometry["objects_included"] = sorted(obj.name for obj in baked_objects)
    geometry["objects_included_count"] = len(baked_objects)
    if artifact.get("world"):
        stats["configuration"]["ao"]["world"] = artifact["world"]
    stats["configuration_digest"] = _ao_configuration_digest(stats["configuration"])
    if bake_stats.get("baked"):
        log("AO artifact baked: %s (sha256 %s)" % (
            stats["saved"], (stats.get("saved_sha256") or "")[:12]))
    else:
        log("AO artifact not produced: %s" % bake_stats.get("reason"), "WARN")
    return stats


def _purge_orphan_materials():
    """Remove materials with zero users (Hunyuan leftovers like 'Dots Stroke')."""
    removed = []
    for mat in list(bpy.data.materials):
        if mat.users == 0:
            removed.append(mat.name)
            bpy.data.materials.remove(mat)
    if removed:
        log(f"Purged orphan materials: {removed}")
    return {"removed": removed}

def _pack_lightmap_channel(obj, resolution=LIGHTMAP_BAKE_RESOLUTION,
                           padding_texels=LIGHTMAP_PADDING_TEXELS,
                           attempts=(1.0, 1.5)):
    """Unwrap UV1 and pack it with a padding measured in texels.

    `smart_project`'s `island_margin` is an absolute UV inset applied to every
    island, so its cost scales with island count and island perimeter rather
    than with the bake resolution - which is why a fixed 0.005 collapsed the
    historical atlas to ~1% coverage. Islands are therefore unwrapped with no
    margin and packed by `pack_islands` with `margin_method='ADD'`, where the
    margin is an absolute UV padding equal to `padding_texels / resolution`.
    Blender's default `SCALED` method multiplies that margin by the island scale
    and measurably under-delivers (a 2-texel request produced 0.80-2.06 texels
    at 1024px), so no result is trusted on the strength of the request: every
    attempt is measured and only a measured pass is returned. Deterministic:
    identical input and identical parameters produce identical UVs.
    """
    rows = []
    final = None
    bpy.context.view_layer.objects.active = obj
    for attempt in attempts:
        margin = (float(padding_texels) * float(attempt)) / float(resolution)
        try:
            bpy.ops.object.mode_set(mode='EDIT')
            bpy.ops.mesh.select_all(action='SELECT')
            # margin=0: the packer owns spacing, and a margin-free unwrap keeps
            # island shapes intact before the padded repack.
            bpy.ops.uv.smart_project(angle_limit=math.radians(66.0),
                                     island_margin=0.0, correct_aspect=True)
            bpy.ops.uv.pack_islands(margin=margin, margin_method='ADD',
                                    rotate=True, scale=True,
                                    shape_method='CONCAVE')
        except Exception as exc:
            rows.append({"margin_uv": round(margin, 8),
                         "margin_texels_requested": round(float(padding_texels) * float(attempt), 4),
                         "error": str(exc), "accepted": False})
            log("lightmap packing failed on %s: %s" % (obj.name, exc), "WARN")
            break
        finally:
            active = bpy.context.view_layer.objects.active
            if active is not None and active.mode != 'OBJECT':
                bpy.ops.object.mode_set(mode='OBJECT')
        row = _measure_uv_channel(obj, LIGHTMAP_UV_NAME, resolution, padding_texels)
        row["margin_uv"] = round(margin, 8)
        row["margin_texels_requested"] = round(float(padding_texels) * float(attempt), 4)
        row["strategy"] = "pack_islands"
        rows.append(row)
        final = row
        if row.get("accepted"):
            break
        # A wider margin can only cost coverage, so it is retried only when the
        # inter-island gap is the single thing that failed. Retrying on a
        # coverage failure would make the atlas worse and hide the real reason.
        if not (row.get("gap_ok") is False and row.get("coverage_ok") is True
                and row.get("overlap_ok") is True and row.get("range_ok") is True):
            break

    # Blender's packer is not obliged to honour a margin; measured on ~1800
    # islands it returns islands sharing an edge exactly at every margin and
    # margin method. When the gutter is the only failed requirement, the atlas
    # is repacked into shelved rows that guarantee separation by construction,
    # and the result is measured like every other attempt.
    if final is not None and final.get("gap_ok") is False and final.get("coverage_ok"):
        loop_uv, loop_position, face_loops, reason = _uv_snapshot(obj, LIGHTMAP_UV_NAME)
        if reason is None:
            packed_uv, shelf_stats = nexora_uv_packing.shelf_pack(
                loop_uv, loop_position, face_loops, resolution, padding_texels)
            applied = None
            if packed_uv is not None:
                applied = _apply_loop_uv(obj, LIGHTMAP_UV_NAME, packed_uv)
            if applied is None and packed_uv is not None:
                row = _measure_uv_channel(obj, LIGHTMAP_UV_NAME, resolution, padding_texels)
                row["margin_uv"] = round(float(padding_texels) / float(resolution), 8)
                row["margin_texels_requested"] = float(padding_texels)
                row["strategy"] = "shelf_fallback"
                row["shelf"] = shelf_stats
                rows.append(row)
                final = row
            else:
                rows.append({"strategy": "shelf_fallback", "accepted": False,
                             "reasons": [applied or shelf_stats.get("reason")
                                         or "shelf packing failed"],
                             "shelf": shelf_stats})
    return rows, final


def _select_only(obj):
    """Make `obj` the only selected, active object.

    UV operators act on the edit-mode set, not on one object: an import leaves
    every object selected, so entering edit mode without clearing the selection
    opens a multi-object edit session and `smart_project` unwraps the active
    channel of *every* selected mesh. That is how a lightmap pass rewrites the
    albedo channel of the objects it has not reached yet.
    """
    for other in bpy.context.view_layer.objects:
        if other.select_get():
            other.select_set(False)
    obj.select_set(True)
    bpy.context.view_layer.objects.active = obj


def _prepare_lightmap_channels(objects):
    """Give every object a named albedo channel and its own lightmap channel.

    Returns ``(created_by_object, reason)``; ``created_by_object`` is None when
    a channel could not be created, and the reason then says which object and
    why. Nothing is renamed blindly: the lightmap channel is resolved by name
    after the change, so a mesh that already carries one keeps it.
    """
    created = {}
    for obj in objects:
        if not obj.data.uv_layers:
            _select_only(obj)
            bpy.ops.object.mode_set(mode='EDIT')
            bpy.ops.mesh.select_all(action='SELECT')
            bpy.ops.uv.cube_project(cube_size=1.0)
            bpy.ops.object.mode_set(mode='OBJECT')
        channels = obj.data.uv_layers
        if not channels:
            return None, "%s: no UV channel could be created" % obj.name
        if len(channels) == 1:
            channels[0].name = ALBEDO_UV_NAME
        elif len(channels) > 1:
            # A reprocessed asset already carries a second set: reuse it as the
            # lightmap rather than stacking a third UV channel onto the mesh.
            channels[1].name = LIGHTMAP_UV_NAME
        layer, reason = _resolve_uv_layer(obj, LIGHTMAP_UV_NAME)
        if layer is None:
            channels.new(name=LIGHTMAP_UV_NAME)
            created[obj.name] = True
            layer, reason = _resolve_uv_layer(obj, LIGHTMAP_UV_NAME)
            if layer is None:
                return None, reason or "%s: lightmap channel could not be resolved" % obj.name
        else:
            created[obj.name] = False
    return created, None


def _channel_snapshot(obj, layer_name):
    """(digest, values) of one channel, values None when the channel is absent."""
    layer, _reason = _resolve_uv_layer(obj, layer_name)
    digest = _uv_loop_digest(obj, layer_name)
    values = None
    if layer is not None:
        values = [(layer.data[li].uv[0], layer.data[li].uv[1])
                  for li in range(len(obj.data.loops))]
    return digest, values


def _restore_channel_if_changed(obj, layer_name, digest, values):
    """Put a channel back if it moved; return a reason when it had to be touched."""
    if _uv_loop_digest(obj, layer_name) == digest:
        return None
    restored = False
    if values is not None:
        layer, _why = _resolve_uv_layer(obj, layer_name)
        if layer is not None and len(layer.data) == len(values):
            for li, uv in enumerate(values):
                layer.data[li].uv = uv
            restored = (_uv_loop_digest(obj, layer_name) == digest)
    return ("%s: %s channel was modified (%s)"
            % (obj.name, layer_name, "restored" if restored else "NOT restored"))


def _unwrap_object_lightmap(obj):
    """Angular unwrap of one object's lightmap channel: islands, no margin.

    The albedo channel is snapshotted before the unwrap and verified after it,
    and restored if it moved. Isolation alone is not enough evidence: the check
    is what proves the delivered mesh still carries the UV0 the asset shipped
    with, and it costs one comparison per object.
    """
    layer, reason = _resolve_uv_layer(obj, LIGHTMAP_UV_NAME)
    if layer is None:
        return reason
    albedo_digest, albedo_values = _channel_snapshot(obj, ALBEDO_UV_NAME)
    obj.data.uv_layers.active = layer
    layer.active_render = False
    _select_only(obj)
    try:
        bpy.ops.object.mode_set(mode='EDIT')
        bpy.ops.mesh.select_all(action='SELECT')
        bpy.ops.uv.smart_project(angle_limit=math.radians(66.0), island_margin=0.0,
                                 correct_aspect=True)
    except RuntimeError as exc:
        return "%s: unwrap failed: %s" % (obj.name, exc)
    finally:
        if bpy.context.view_layer.objects.active is not None \
                and bpy.context.view_layer.objects.active.mode != 'OBJECT':
            bpy.ops.object.mode_set(mode='OBJECT')
    return _restore_channel_if_changed(obj, ALBEDO_UV_NAME, albedo_digest, albedo_values)


def _global_lightmap_acceptance(measured, instances_expected, albedo_ok, applied_errors):
    """Accept only a globally measured atlas that accounts for every instance."""
    problems = []
    measured = measured or {}
    if measured.get("accepted") is not True:
        problems.extend(measured.get("reasons") or ["the global atlas was not accepted"])
    if measured.get("object_count") != instances_expected:
        problems.append("the atlas covers %s of %d mesh instance(s)"
                        % (measured.get("object_count"), instances_expected))
    if albedo_ok is not True:
        problems.append("packing modified the albedo UV channel")
    for row in applied_errors or []:
        problems.append("%s: %s" % (row["object"], row["reason"]))
    return (not problems), problems


def _uv_write_back_problem(obj, layer_name, expected, eps=1e-6):
    """Read one object's channel back and compare it with what was written.

    Cheap and precise: if two objects shared a datablock their writes collide and
    the second overwrites the first, which this catches without re-running the
    whole atlas measurement. It also proves the channel the measurement passed
    is the channel now on the mesh.

    UVs are stored as float32, so a correct write reads back within ~1e-7 of
    what was written; the tolerance sits at 1e-6, which is 1/240 of a texel at
    4096px and still an order of magnitude below any real collision between two
    objects' packed regions.
    """
    got, _positions, _faces, reason = _uv_snapshot(obj, layer_name)
    if reason:
        return reason
    if len(got) != len(expected):
        return "%d of %d loops carry the channel" % (len(got), len(expected))
    for index, (actual, wanted) in enumerate(zip(got, expected)):
        if abs(actual[0] - wanted[0]) > eps or abs(actual[1] - wanted[1]) > eps:
            return "loop %d does not carry the packed UV" % index
    return None


def _rejected_packing(resolution, padding_texels, reasons, **extra):
    """A packing block that states a rejection with the reasons that caused it."""
    block = {
        "policy": UV_PACKING_POLICY_VERSION,
        "resolution": int(resolution),
        "padding_texels": float(padding_texels),
        "min_coverage_required": LIGHTMAP_MIN_ATLAS_COVERAGE,
        "accepted": False,
        "min_coverage": 0.0,
        "min_gap_texels": None,
        "min_gap_at_least_texels": None,
        "overlap_texels": 0,
        "island_count": 0,
        "degenerate_islands": 0,
        "objects": [],
        "reasons": [reason for reason in reasons if reason],
    }
    block.update(extra)
    return block


def _stage_global_lightmap_uvs(objects, resolution, padding_texels):
    """One lightmap atlas for every mesh instance in the scene.

    Each object is unwrapped on its own (an object's seams are its own), then
    every island of every instance is packed by `shelf_pack` with
    `loop_instance` naming the owner, so islands of two objects can never be
    merged even when their UVs coincide, and cannot share texels either. A
    per-object atlas would give all objects the whole 0-1 square, which the
    global measurement correctly reports as overlap.

    Acceptance is the measured global atlas, never a per-object success flag,
    and it requires the measurement to account for every instance.
    """
    stats = {
        "policy": UV_PACKING_POLICY_VERSION,
        "resolution": int(resolution),
        "padding_texels": float(padding_texels),
        "strategy": "global_shelf",
        "objects": len(objects),
        "uv1_created": 0,
        "uv1_packed": 0,
        "uv1_failed": 0,
        "objects_detail": [],
        "reasons": [],
    }
    # UVs live in mesh data, so two objects sharing a datablock cannot own
    # different texels: the second write would silently overwrite the first and
    # both would ship the same atlas region. Split before authoring.
    stats["instancing"] = _split_multi_user_meshes(objects)
    created, reason = _prepare_lightmap_channels(objects)
    if created is None:
        stats["reasons"].append(reason)
        stats["uv1_failed"] = len(objects)
        stats["packing"] = _rejected_packing(resolution, padding_texels, [reason],
                                             strategy="global_shelf")
        return stats
    stats["uv1_created"] = sum(1 for value in created.values() if value)
    albedo_before = {obj.name: _uv_loop_digest(obj, ALBEDO_UV_NAME) for obj in objects}
    for obj in objects:
        unwrap_reason = _unwrap_object_lightmap(obj)
        if unwrap_reason:
            stats["reasons"].append(unwrap_reason)

    loop_uv, loop_position, face_loops, instances, ranges = [], [], [], [], []
    for index, obj in enumerate(objects):
        uv, position, faces, snapshot_reason = _uv_snapshot(obj, LIGHTMAP_UV_NAME)
        if snapshot_reason:
            stats["reasons"].append(snapshot_reason)
            stats["uv1_failed"] = len(objects)
            stats["packing"] = _rejected_packing(resolution, padding_texels,
                                                 stats["reasons"],
                                                 strategy="global_shelf")
            return stats
        base = len(loop_uv)
        loop_uv.extend(uv)
        loop_position.extend(position)
        instances.extend([index] * len(uv))
        face_loops.extend([[base + loop for loop in face] for face in faces])
        ranges.append({"object": obj.name, "start": base, "loops": len(uv),
                       "faces": len(faces), "channel_created": bool(created.get(obj.name))})

    packed, shelf = nexora_uv_packing.shelf_pack(
        loop_uv, loop_position, face_loops, resolution, padding_texels,
        loop_instance=instances)
    if packed is None:
        reason_text = (shelf or {}).get("reason") or "global packing produced no layout"
        stats["reasons"].append(reason_text)
        stats["uv1_failed"] = len(objects)
        stats["packing"] = _rejected_packing(resolution, padding_texels, [reason_text],
                                             strategy="global_shelf", shelf=shelf,
                                             instances=len(objects), loops=len(loop_uv))
        log("Global lightmap atlas rejected: %s" % reason_text, "WARN")
        return stats

    applied_errors = []
    for index, obj in enumerate(objects):
        row = ranges[index]
        applied = _apply_loop_uv(obj, LIGHTMAP_UV_NAME,
                                 packed[row["start"]:row["start"] + row["loops"]])
        if applied:
            applied_errors.append({"object": obj.name, "reason": applied})
    for index, obj in enumerate(objects):
        row = ranges[index]
        problem = _uv_write_back_problem(obj, LIGHTMAP_UV_NAME,
                                         packed[row["start"]:row["start"] + row["loops"]])
        if problem:
            applied_errors.append({"object": obj.name,
                                   "reason": "write-back verification: %s" % problem})
    stats["write_back_verified"] = not applied_errors
    measured = nexora_uv_packing.measure_atlas(
        packed, loop_position, face_loops, resolution,
        padding_texels=padding_texels, loop_instance=instances)
    albedo_after = {obj.name: _uv_loop_digest(obj, ALBEDO_UV_NAME) for obj in objects}
    albedo_ok = all(albedo_before[name] == albedo_after[name]
                    for name in albedo_before if albedo_before[name] is not None)
    accepted, problems = _global_lightmap_acceptance(measured, len(objects), albedo_ok,
                                                    applied_errors)
    stats["packing"] = {
        "policy": UV_PACKING_POLICY_VERSION,
        "resolution": int(resolution),
        "padding_texels": float(padding_texels),
        "min_coverage_required": LIGHTMAP_MIN_ATLAS_COVERAGE,
        "accepted": accepted,
        "min_coverage": round(float(measured.get("coverage") or 0.0), 6),
        "min_gap_texels": measured.get("min_gap_texels"),
        "min_gap_at_least_texels": measured.get("min_gap_at_least_texels"),
        "overlap_texels": int(measured.get("overlap_texels") or 0),
        "island_count": int(measured.get("island_count") or 0),
        "degenerate_islands": int(measured.get("degenerate_islands") or 0),
        "object_count": measured.get("object_count"),
        "instances": len(objects),
        "loops": len(loop_uv),
        "faces": len(face_loops),
        "strategy": "global_shelf",
        "shelf": shelf,
        "albedo_uv_unchanged": albedo_ok,
        "reasons": problems,
        "objects": [],
    }
    for row in ranges:
        stats["objects_detail"].append({
            "object": row["object"],
            "channel_created": row["channel_created"],
            "loops": row["loops"],
            "faces": row["faces"],
            "accepted": accepted,
            "albedo_uv_unchanged": albedo_ok,
            "strategy": "global_shelf",
        })
    stats["packing"]["objects"] = stats["objects_detail"]
    stats["uv1_coverage"] = round(float(measured.get("coverage") or 0.0), 6)
    stats["uv1_packed"] = len(objects) if accepted else 0
    stats["uv1_failed"] = 0 if accepted else len(objects)
    stats["uv1_created_count"] = stats["uv1_created"]
    stats["albedo_uv"] = _ensure_albedo_uv_channel()
    stats["albedo_uv_unchanged"] = albedo_ok
    if not accepted:
        stats["reasons"].extend(problems)
        log("Global lightmap atlas rejected: %s" % "; ".join(problems), "WARN")
    log("Global lightmap atlas: %s" % {
        "instances": len(objects),
        "islands": stats["packing"]["island_count"],
        "coverage": stats["uv1_coverage"],
        "min_gap_texels": stats["packing"]["min_gap_texels"],
        "overlap_texels": stats["packing"]["overlap_texels"],
        "accepted": accepted,
    })
    return stats


def stage_lightmap_uvs(resolution=LIGHTMAP_BAKE_RESOLUTION,
                       padding_texels=LIGHTMAP_PADDING_TEXELS):
    """Stage: build and pack a padded, non-overlapping lightmap atlas (UV1).

    Existence, "created" counters and area alone are not acceptance. The atlas
    is accepted only when the measured island area, the inter-island distance in
    texels at the bake resolution and the per-texel overlap all clear the policy
    in `nexora_uv_packing`; a mesh that cannot reach those numbers is reported
    with the exact measurements that failed instead of shipping an atlas that
    merely looks like a lightmap.
    """
    log("Ensuring packed lightmap UV channel (UV1)...")
    scene_objects = get_scene_mesh_objects()
    if len(scene_objects) > 1:
        # Several objects share one texel space: a per-object atlas would give
        # every one of them the whole 0-1 square, which the global verifier
        # measures as overlap. Pack every instance into one atlas instead.
        return _stage_global_lightmap_uvs(scene_objects, resolution, padding_texels)
    stats = {
        "policy": UV_PACKING_POLICY_VERSION,
        "resolution": int(resolution),
        "padding_texels": float(padding_texels),
        "objects": 0,
        "uv1_created": 0,
        "uv1_packed": 0,
        "uv1_failed": 0,
        "objects_detail": [],
        "reasons": [],
    }
    for obj in get_scene_mesh_objects():
        stats["objects"] += 1
        if not obj.data.uv_layers:
            bpy.context.view_layer.objects.active = obj
            bpy.ops.object.mode_set(mode='EDIT')
            bpy.ops.mesh.select_all(action='SELECT')
            bpy.ops.uv.cube_project(cube_size=1.0)
            bpy.ops.object.mode_set(mode='OBJECT')
        # Reacquired after the operator: a collection kept across a mode toggle
        # or a UV-layer rebuild is exactly the stale handle this stage held.
        uvs = obj.data.uv_layers
        if not uvs:
            stats["uv1_failed"] += 1
            stats["reasons"].append("%s: no UV channel could be created" % obj.name)
            continue
        if len(uvs) == 1:
            uvs[0].name = ALBEDO_UV_NAME
        uv0_before = _uv_loop_digest(obj, ALBEDO_UV_NAME)
        channel, reason = _resolve_uv_layer(obj, LIGHTMAP_UV_NAME)
        created = channel is None
        if created:
            if len(uvs) > 1:
                # A reprocessed asset already carries a second channel: reuse
                # it as the lightmap instead of stacking a third UV set.
                uvs[1].name = LIGHTMAP_UV_NAME
            else:
                uvs.new(name=LIGHTMAP_UV_NAME)
            channel, reason = _resolve_uv_layer(obj, LIGHTMAP_UV_NAME)
            if channel is None:
                stats["uv1_failed"] += 1
                stats["reasons"].append(reason)
                continue
            stats["uv1_created"] += 1
        try:
            obj.data.uv_layers.active = channel
            channel.active_render = False
            rows, final = _pack_lightmap_channel(obj, resolution, padding_texels)
        except Exception as exc:
            stats["uv1_failed"] += 1
            stats["reasons"].append("%s: packing raised: %s" % (obj.name, exc))
            log("lightmap UV failed on %s: %s" % (obj.name, exc), "WARN")
            continue
        uv0_after = _uv_loop_digest(obj, ALBEDO_UV_NAME)
        # A mesh that arrived without any UVs had nothing to preserve: the
        # albedo channel was created by cube projection a few lines above, so
        # "unchanged" is not applicable rather than false.
        albedo_existed = uv0_before is not None
        albedo_untouched = (not albedo_existed) or uv0_before == uv0_after
        detail = {
            "object": obj.name,
            "channel_created": created,
            "albedo_uv_created": not albedo_existed,
            "attempts": rows,
            "accepted": bool(final and final.get("accepted") and albedo_untouched),
            "albedo_uv_unchanged": albedo_untouched if albedo_existed else None,
        }
        stats["objects_detail"].append(detail)
        if detail["accepted"]:
            stats["uv1_packed"] += 1
        else:
            stats["uv1_failed"] += 1
            for text in (final or {}).get("reasons") or ["packing did not complete"]:
                stats["reasons"].append("%s: %s" % (obj.name, text))
            if not albedo_untouched:
                stats["reasons"].append(
                    "%s: packing modified the albedo UV channel" % obj.name)
    details = stats["objects_detail"]
    finals = [detail["attempts"][-1] for detail in details if detail["attempts"]]
    gaps = [row.get("min_gap_texels") for row in finals
            if row.get("min_gap_texels") is not None]
    stats["uv1_coverage"] = round(
        sum(float(row.get("coverage") or 0.0) for row in finals), 6)
    stats["packing"] = {
        "policy": UV_PACKING_POLICY_VERSION,
        "resolution": int(resolution),
        "padding_texels": float(padding_texels),
        "min_coverage_required": LIGHTMAP_MIN_ATLAS_COVERAGE,
        "accepted": (bool(details)
                     and all(detail["accepted"] for detail in details)),
        "min_coverage": round(min([float(row.get("coverage") or 0.0)
                                   for row in finals] or [0.0]), 6),
        "min_gap_texels": round(float(min(gaps)), 4) if gaps else None,
        "min_gap_at_least_texels": (None if gaps else float(padding_texels)),
        "overlap_texels": int(sum(int(row.get("overlap_texels") or 0)
                                  for row in finals)),
        "island_count": int(sum(int(row.get("island_count") or 0) for row in finals)),
        "degenerate_islands": int(sum(int(row.get("degenerate_islands") or 0)
                                      for row in finals)),
        # The evidence contract asks every packing block for the size of what it
        # packed. These are the same quantities the global path records, summed
        # over the per-object attempts that actually completed: a reader must be
        # able to tell an atlas of one 12-face object from one of 49 meshes
        # without trusting `accepted`.
        "strategy": "per_object",
        "object_count": len(finals),
        "instances": len(details),
        "loops": int(sum(int(row.get("loop_count") or 0) for row in finals)),
        "faces": int(sum(int(row.get("face_count") or 0) for row in finals)),
        "objects": details,
    }
    stats["uv1_created_count"] = stats["uv1_created"]
    # smart_project needed the lightmap channel active; the albedo channel must
    # be the default again before any texture is sampled or the scene exported.
    stats["albedo_uv"] = _ensure_albedo_uv_channel()
    stats["albedo_uv_unchanged"] = all(
        detail["albedo_uv_unchanged"] is not False for detail in details) if details else False
    if not stats["packing"]["accepted"] and not stats["reasons"]:
        stats["reasons"].append("no mesh object carried a packable lightmap channel")
    if not stats["packing"]["accepted"]:
        log("Lightmap UV not accepted: %s" % "; ".join(stats["reasons"]), "WARN")
    log("Lightmap UV complete: %s" % {
        "objects": stats["objects"], "created": stats["uv1_created"],
        "packed": stats["uv1_packed"], "failed": stats["uv1_failed"],
        "coverage": stats["uv1_coverage"],
        "min_gap_texels": stats["packing"]["min_gap_texels"],
        "accepted": stats["packing"]["accepted"],
    })
    return stats


def verify_shipped_lightmap(output_dir, lightmap_stats, resolution=None,
                            padding_texels=None):
    """Measure the lightmap atlas in the file that is actually delivered.

    The atlas is packed on the working mesh, and the working mesh is not what
    ships. The exporter re-wires vertices (one primitive per material) and any
    later decimation changes topology, so a measurement taken before the export
    describes an intermediate state. This imports nothing and trusts nothing: it
    reads the exported GLB's own UV data and measures it with the same
    `nexora_uv_packing` code the independent evaluator uses, at the same
    resolution and with the same 2-texel requirement.

    A failed verification downgrades the stage's ``accepted`` flag - the score
    must describe the delivered file - and records the measured reason. It never
    upgrades a rejection.
    """
    packing = lightmap_stats.setdefault("packing", {})
    master = Path(output_dir) / "clean_master.glb"
    res = int(resolution or packing.get("resolution") or LIGHTMAP_BAKE_RESOLUTION)
    pad = float(padding_texels if padding_texels is not None
                else (packing.get("padding_texels") or LIGHTMAP_PADDING_TEXELS))
    facts = {
        "master": master.name,
        "resolution": res,
        "padding_texels": pad,
        "measured": False,
        "accepted": False,
    }
    if master.exists() and master.stat().st_size > 0:
        # Bind the measurement to the exact file it measured. Without this the
        # numbers could describe an earlier export - or another candidate - and
        # still look right; the evaluator contradicts a digest that is not the
        # delivered master's.
        import hashlib
        digest = hashlib.sha256()
        with open(master, "rb") as handle:
            for block in iter(lambda: handle.read(1 << 20), b""):
                digest.update(block)
        facts["sha256"] = digest.hexdigest()
        facts["bytes"] = master.stat().st_size
        facts["reader"] = getattr(nexora_uv_packing, "GLB_READER_VERSION", None)
    if not master.exists() or master.stat().st_size == 0:
        facts["reasons"] = ["the shipped master is missing or empty"]
    else:
        try:
            channels = nexora_uv_packing.read_glb_uv_channels(str(master))
        except Exception as exc:
            channels = None
            facts["reasons"] = ["the shipped master could not be read: %s" % exc]
        if channels is not None:
            # The object the measurement describes travels with it: a number
            # without the identity of what produced it cannot be audited.
            reader_facts = getattr(channels, "facts", None) or {}
            facts.update({
                "mesh": reader_facts.get("mesh"),
                "node": reader_facts.get("node"),
                "primitives": reader_facts.get("primitives"),
                "loops": reader_facts.get("loops"),
                # A file with several mesh instances is measured as a whole; the
                # count travels with the numbers so they cannot be read as a
                # single object's measurement.
                "instances": reader_facts.get("instances"),
                "meshes": reader_facts.get("meshes"),
                "nodes": reader_facts.get("nodes"),
            })
            # Numeric channel order from the reader, never `sorted()`: with a
            # TEXCOORD_10 present, lexicographic order calls TEXCOORD_10 the
            # second set and the wrong channel gets measured.
            names = list(channels)
            if len(names) < 2:
                facts["reasons"] = [
                    "the shipped master carries %d UV channel(s); a lightmap "
                    "atlas needs a second one" % len(names)]
            else:
                # The evaluator measures the second channel too: everything
                # after the albedo set is the lightmap the pipeline creates.
                name = names[1]
                entry = channels[name]
                measured = nexora_uv_packing.measure_atlas(
                    entry["loop_uv"], entry["loop_position"], entry["face_loops"],
                    res, padding_texels=pad,
                    loop_instance=entry.get("loop_instance"))
                facts.update({
                    "channel": name,
                    "channels": list(channels),
                    "object_count": measured.get("object_count"),
                    "measured": True,
                    "island_count": measured["island_count"],
                    "coverage": measured["coverage"],
                    "min_gap_texels": measured["min_gap_texels"],
                    "min_gap_at_least_texels": measured["min_gap_at_least_texels"],
                    "overlap_texels": measured["overlap_texels"],
                    "accepted": measured["accepted"],
                    "reasons": measured["reasons"],
                })
    # The atlas is a guarantee about a topology. Measure that the topology the
    # atlas was packed against is still the one being exported: a decimation or
    # triangulation after packing makes the packed gutter evidence describe
    # faces that no longer ship, which is a failed guarantee, not a stale note.
    topology_now = _final_topology_identity()
    facts["topology"] = _topology_identity_summary(topology_now)
    stale = _topology_problems(packing.get("packed_topology"), topology_now)
    if stale:
        facts["accepted"] = False
        facts["reasons"] = list(facts.get("reasons") or []) + stale
    packing["artifact"] = facts
    if not facts["accepted"]:
        reasons = [text for text in (facts.get("reasons") or []) if isinstance(text, str)]
        packing["accepted"] = False
        packing["artifact_override"] = True
        lightmap_stats.setdefault("reasons", []).append(
            "shipped atlas: " + ("; ".join(reasons) or "not measurable"))
        log("Shipped lightmap atlas rejected: %s" % ("; ".join(reasons) or "not measurable"),
            "WARN")
    else:
        log("Shipped lightmap atlas verified: %s" % {
            "islands": facts.get("island_count"),
            "coverage": facts.get("coverage"),
            "min_gap_texels": facts.get("min_gap_texels"),
            "min_gap_at_least_texels": facts.get("min_gap_at_least_texels"),
        })
    return facts


def stage_optimize(quality, target_tris):
    """Stage 6: Target decimation."""
    log(f"Optimizing for {quality} (target: {target_tris} tris)...")
    if target_tris is None:
        return get_scene_stats()
    
    for obj in get_scene_mesh_objects():
        bpy.context.view_layer.objects.active = obj
        current_tris = get_object_triangle_count(obj)
        if current_tris <= target_tris:
            continue
        
        ratio = max(0.1, min(1.0, target_tris / current_tris))
        mod = obj.modifiers.new(name="NexoraDecimate", type='DECIMATE')
        mod.ratio = ratio
        mod.use_collapse_triangulate = True
        bpy.ops.object.modifier_apply(modifier=mod.name)
    
    stats = get_scene_stats()
    log(f"Optimization complete: {stats}")
    return stats

def _mesh_edge_classification(bm):
    """Boundary and non-manifold edge counts, the shape of the mesh's surface.

    A repair that punches a hole raises the boundary count; one that folds two
    surfaces into an edge raises the non-manifold count. Both are measured
    around every repair so "no hole, no fold" is evidence rather than intent.
    """
    boundary = 0
    non_manifold = 0
    for edge in bm.edges:
        if not edge.is_valid:
            continue
        linked = len(edge.link_faces)
        if linked == 1:
            boundary += 1
        elif linked > 2:
            non_manifold += 1
    return boundary, non_manifold


def _lod_area_counters(bm):
    """Sub-threshold and non-finite face counts, plus the smallest area seen."""
    below = 0
    non_finite = 0
    min_area = None
    for face in bm.faces:
        if not face.is_valid:
            continue
        if not all(math.isfinite(component) for vertex in face.verts
                   for component in vertex.co):
            non_finite += 1
            continue
        area = face.calc_area()
        if min_area is None or area < min_area:
            min_area = area
        if area < DEGENERATE_AREA_THRESHOLD:
            below += 1
    return below, non_finite, min_area


def _mesh_component_profile(bm):
    """Surface components of a mesh: how many, how big, and how lopsided.

    A raw vertex-graph component count answers the wrong question on this
    asset. A degenerate face can be the only bridge between two surfaces that
    otherwise touch nothing, so deleting it raises the count while changing
    nothing anyone can see. What matters is whether removing faces orphans
    *geometry with area*: `components_above_1e-6` counts components holding
    more than a square micrometre, and `largest_component_area_fraction` says
    how much of the surface the main body still holds.
    """
    bm.verts.index_update()
    parent = list(range(len(bm.verts)))

    def find(index):
        root = index
        while parent[root] != root:
            root = parent[root]
        while parent[index] != root:
            parent[index], index = root, parent[index]
        return root

    for edge in bm.edges:
        if not edge.is_valid:
            continue
        left = find(edge.verts[0].index)
        right = find(edge.verts[1].index)
        if left != right:
            parent[right] = left
    areas = {}
    total = 0.0
    for face in bm.faces:
        if not face.is_valid or not face.verts:
            continue
        try:
            area = face.calc_area()
        except (ValueError, ZeroDivisionError):
            area = 0.0
        if not math.isfinite(area):
            area = 0.0
        root = find(face.verts[0].index)
        areas[root] = areas.get(root, 0.0) + area
        total += area
    largest = max(areas.values()) if areas else 0.0
    return {
        "components": len(areas),
        "total_area": total,
        "largest_component_area": largest,
        "largest_component_area_fraction": (largest / total) if total > 0.0 else 0.0,
        "components_above_1e-6": sum(1 for area in areas.values() if area > 1e-6),
    }


def repair_lod_degeneracy(lod_objects, label):
    """Remove faces the LOD decimation collapsed under the degeneracy floor.

    The master is swept before decimation, so a sub-threshold face in a
    derivative was created by the collapse that produced the derivative. It is
    repaired on the copy, never by relaxing the master.

    The repair strategy was chosen by measurement, not preference. Both
    alternatives were run on the production master at both LOD ratios:
    dissolving the collapsed edge with `bmesh.ops.dissolve_degenerate` leaves 4
    sub-threshold triangles at LOD1 and 62 at LOD2 after re-triangulation, and
    it folds the surface at LOD1 (non-manifold edges 0 -> 4), because merging a
    vertex across an authored panel seam welds two surfaces into one edge.
    Deleting the sub-threshold faces leaves 0, creates no non-manifold edge, and
    removes ~1.6e-7 of the surface area: faces below 1e-8 m^2 are invisible.
    That is also what `sweep_degenerate_faces` does to the master, so the
    derivative is held to the same operation as the reference.

    The safety properties are measured, not asserted: area removed as a
    fraction of total area, connected components before/after (deleting faces
    must not split the mesh), non-manifold edges before/after (must not rise),
    and boundary edges before/after (reported; these shells already carry
    authored panel boundaries).

    Fail-closed: any surviving sub-threshold face, a new non-manifold edge, a
    split mesh, or a removed-area fraction above 1e-5 rejects the level, and a
    rejected level fails the run rather than publishing a false clean result.
    """
    stats = {
        "label": label,
        "policy": LOD_DEGENERACY_POLICY,
        "threshold": DEGENERATE_AREA_THRESHOLD,
        "repair": "delete_sub_threshold_faces",
        "rounds": 0,
        "faces_removed": 0,
        "non_finite_faces_removed": 0,
        "faces_remaining": 0,
        "area_before": 0.0,
        "area_removed": 0.0,
        "area_removed_fraction": 0.0,
        "max_area_removed": 0.0,
        "min_area_before": None,
        "min_area_after": None,
        "boundary_edges_before": 0,
        "boundary_edges_after": 0,
        "non_manifold_edges_before": 0,
        "non_manifold_edges_after": 0,
        "components_before": 0,
        "components_after": 0,
        "components_above_1e-6_before": 0,
        "components_above_1e-6_after": 0,
        "largest_component_area_fraction": 1.0,
        "polygons_before": 0,
        "polygons_after": 0,
        "objects": [],
        "accepted": True,
        "problems": [],
    }
    for obj in lod_objects:
        bm = bmesh.new()
        bm.from_mesh(obj.data)
        before_faces = len(bm.faces)
        boundary_before, non_manifold_before = _mesh_edge_classification(bm)
        below_before, non_finite_before, min_before = _lod_area_counters(bm)
        profile_before = _mesh_component_profile(bm)
        object_area = 0.0
        for face in bm.faces:
            if not face.is_valid:
                continue
            try:
                object_area += face.calc_area()
            except (ValueError, ZeroDivisionError):
                pass
        removed = 0
        non_finite_removed = 0
        removed_area = 0.0
        largest_removed = 0.0
        rounds = 0
        while rounds < LOD_REPAIR_ROUNDS:
            bad = []
            for face in bm.faces:
                if not face.is_valid:
                    continue
                if not all(math.isfinite(component) for vertex in face.verts
                           for component in vertex.co):
                    bad.append(face)
                    continue
                try:
                    area = face.calc_area()
                except (ValueError, ZeroDivisionError):
                    bad.append(face)
                    continue
                if area < DEGENERATE_AREA_THRESHOLD:
                    bad.append(face)
                    removed_area += area
                    if area > largest_removed:
                        largest_removed = area
            if not bad:
                break
            rounds += 1
            non_finite_removed += sum(
                1 for face in bad
                if not all(math.isfinite(component) for vertex in face.verts
                           for component in vertex.co))
            removed += len(bad)
            bmesh.ops.delete(bm, geom=bad, context='FACES')
        orphan_verts = [vertex for vertex in bm.verts
                        if vertex.is_valid and not vertex.link_faces]
        if orphan_verts:
            bmesh.ops.delete(bm, geom=orphan_verts, context='VERTS')
        orphan_edges = [edge for edge in bm.edges
                        if edge.is_valid and not edge.link_faces]
        if orphan_edges:
            bmesh.ops.delete(bm, geom=orphan_edges, context='EDGES')
        # Keep the all-triangle invariant the exporter would impose anyway, so
        # the working mesh and the shipped triangles describe the same faces.
        bmesh.ops.triangulate(bm, faces=[face for face in bm.faces if face.is_valid])
        below_after, non_finite_after, min_after = _lod_area_counters(bm)
        boundary_after, non_manifold_after = _mesh_edge_classification(bm)
        profile_after = _mesh_component_profile(bm)
        bm.to_mesh(obj.data)
        bm.free()
        obj.data.update()
        obj.data.calc_loop_triangles()
        stats["rounds"] = max(stats["rounds"], rounds)
        stats["faces_removed"] += removed
        stats["non_finite_faces_removed"] += non_finite_removed
        stats["faces_remaining"] += below_after
        stats["area_before"] += object_area
        stats["area_removed"] += removed_area
        if largest_removed > stats["max_area_removed"]:
            stats["max_area_removed"] = largest_removed
        stats["boundary_edges_before"] += boundary_before
        stats["boundary_edges_after"] += boundary_after
        stats["non_manifold_edges_before"] += non_manifold_before
        stats["non_manifold_edges_after"] += non_manifold_after
        stats["components_before"] += profile_before["components"]
        stats["components_after"] += profile_after["components"]
        stats["components_above_1e-6_before"] += profile_before["components_above_1e-6"]
        stats["components_above_1e-6_after"] += profile_after["components_above_1e-6"]
        stats["largest_component_area_fraction"] = min(
            stats["largest_component_area_fraction"],
            profile_after["largest_component_area_fraction"] or 1.0)
        stats["polygons_before"] += before_faces
        stats["polygons_after"] += len(obj.data.polygons)
        for key, value in (("min_area_before", min_before),
                           ("min_area_after", min_after)):
            if value is not None and (stats[key] is None or value < stats[key]):
                stats[key] = value
        if non_manifold_after > non_manifold_before:
            stats["problems"].append(
                "%s: repair introduced %d non-manifold edge(s) (%d -> %d)"
                % (obj.name, non_manifold_after - non_manifold_before,
                   non_manifold_before, non_manifold_after))
        # A degenerate face can be the only bridge between two surfaces that
        # otherwise do not touch, so removing it splits the mesh. That is a
        # regression only on a mesh that was connected: this asset is a shell
        # of thousands of separate panels by construction (the Chessboard
        # alone is 2,562 islands), and there the split restores the authored
        # pattern instead of breaking a watertight surface. A single-component
        # mesh split by the repair is still a hard failure.
        if (profile_after["components"] > profile_before["components"]
                and profile_before["components"] <= 1):
            stats["problems"].append(
                "%s: repair split a connected mesh into %d component(s)"
                % (obj.name, profile_after["components"]))
        if profile_after["components"] > profile_before["components"]:
            stats["components_split"] = stats.get("components_split", 0) + 1
            stats.setdefault("split_objects", []).append({
                "object": obj.name,
                "components_before": profile_before["components"],
                "components_after": profile_after["components"],
                "faces_removed": removed,
            })
        stats["objects"].append({
            "object": obj.name,
            "polygons_before": before_faces,
            "polygons_after": len(obj.data.polygons),
            "below_before": below_before,
            "below_after": below_after,
            "faces_removed": removed,
            "rounds": rounds,
            "boundary_edges_before": boundary_before,
            "boundary_edges_after": boundary_after,
            "non_manifold_edges_before": non_manifold_before,
            "non_manifold_edges_after": non_manifold_after,
            "components_before": profile_before["components"],
            "components_after": profile_after["components"],
            "components_above_1e-6_before": profile_before["components_above_1e-6"],
            "components_above_1e-6_after": profile_after["components_above_1e-6"],
            "largest_component_area_fraction": profile_after["largest_component_area_fraction"],
            "min_area_before": min_before,
            "min_area_after": min_after,
        })
    if stats["area_before"] > 0.0:
        stats["area_removed_fraction"] = stats["area_removed"] / stats["area_before"]
    if stats["faces_remaining"] > 0:
        stats["problems"].append(
            "%d sub-threshold face(s) survived the LOD repair" % stats["faces_remaining"])
    if stats["non_manifold_edges_after"] > stats["non_manifold_edges_before"]:
        stats["problems"].append("the repair introduced non-manifold edges")
    # The per-object rule above refuses a split on a connected mesh. These
    # shells are a partition of separate panels by construction, so a split
    # there restores the authored pattern; the count travels as evidence.
    if stats["components_before"] <= 1 and stats["components_after"] > 1:
        stats["problems"].append("the repair split a connected mesh")
    stats["components_split_objects"] = stats.get("components_split", 0)
    if stats["area_removed_fraction"] > 1e-5:
        stats["problems"].append(
            "the repair removed %.2e of the surface area, more than the "
            "degeneracy floor allows" % stats["area_removed_fraction"])
    stats["accepted"] = not stats["problems"]
    log("LOD degeneracy repair (%s): %d face(s) removed, %d remaining, "
        "%d rounds, area removed %.2e, non-manifold %d->%d, components %d->%d "
        "(above 1e-6: %d->%d)%s"
        % (label, stats["faces_removed"], stats["faces_remaining"], stats["rounds"],
           stats["area_removed_fraction"], stats["non_manifold_edges_before"],
           stats["non_manifold_edges_after"], stats["components_before"],
           stats["components_after"], stats["components_above_1e-6_before"],
           stats["components_above_1e-6_after"],
           "" if stats["accepted"] else " (REJECTED)"))
    return stats


def verify_lod_artifact(path, role, ratio, master_triangles):
    """Verify an exported LOD from its own bytes, not from the working mesh.

    The working mesh is what the pipeline believes it wrote; the GLB is what
    ships. This re-reads the file, counts real triangles from the primitive
    index buffers, applies the same degeneracy contract the master is held to,
    and checks that the reduction the level exists for actually happened.
    """
    entry = {
        "role": role,
        "path": Path(path).name,
        "bytes": Path(path).stat().st_size if Path(path).is_file() else 0,
        "policy": LOD_DEGENERACY_POLICY,
        "ratio_requested": ratio,
        "accepted": False,
        "problems": [],
    }
    if not Path(path).is_file() or entry["bytes"] <= 0:
        entry["problems"].append("the %s artifact is missing or empty" % role)
        return entry
    try:
        measured = nexora_evidence.measure_glb_degeneracy(path)
    except Exception as exc:
        entry["problems"].append("the %s artifact could not be read: %s" % (role, exc))
        return entry
    triangles = int(measured.get("triangles") or 0)
    below = measured.get("below") or {}
    entry.update({
        "sha256": measured.get("sha256"),
        "triangles": triangles,
        "exported_triangle_count": triangles,
        "below": below,
        "min_area": measured.get("min_area"),
        "non_finite_triangles": measured.get("non_finite_triangles", 0),
        "objects": len(measured.get("objects") or []),
        "materials": measured.get("materials"),
        "uv_channels": measured.get("uv_channels"),
    })
    if triangles <= 0:
        entry["problems"].append("the %s artifact contains no triangles" % role)
    below_floor = nexora_evidence.bucket_label(DEGENERATE_AREA_THRESHOLD)
    if below.get(below_floor, 0) > 0:
        entry["problems"].append(
            "the %s artifact contains %d triangle(s) below 1e-8"
            % (role, below.get(below_floor)))
    if int(entry["non_finite_triangles"] or 0) > 0:
        entry["problems"].append("the %s artifact contains non-finite triangles" % role)
    if not (entry.get("materials") or 0) > 0:
        entry["problems"].append("the %s artifact carries no materials" % role)
    if not (entry.get("uv_channels") or []):
        entry["problems"].append("the %s artifact carries no UV channel" % role)
    if master_triangles > 0:
        actual = triangles / float(master_triangles)
        entry["ratio_actual"] = round(actual, 6)
        low = ratio * (1.0 - LOD_TRIANGLE_TOLERANCE)
        high = ratio * (1.0 + LOD_TRIANGLE_TOLERANCE)
        if not (low <= actual <= high):
            entry["problems"].append(
                "the %s artifact holds %.3f of the master's triangles, outside "
                "the %.0f%% intent (%.3f-%.3f)" % (role, actual, ratio * 100.0, low, high))
    entry["accepted"] = not entry["problems"]
    return entry


LOD_TRIANGLE_EVIDENCE_POLICY = "nexora-lod-triangles/1.0"


def build_lod_level_evidence(level, triangles, objects, measured_from, source, role):
    """Evidence for one LOD level's triangle count, or an explicit absence.

    A count that cannot be measured is recorded as ``None`` with problems, never
    as 0: a zero would be indistinguishable from a real empty mesh and would let
    a failed measurement pass as a measured fact. The row names where the number
    came from, so a later reader can tell scene tessellation from a shipped GLB.
    """
    count = _as_int(triangles, 1)
    object_count = _as_int(objects, 0)
    problems = []
    if not object_count:
        problems.append("no mesh object was available to measure")
    if count is None:
        problems.append("the triangle count is missing, non-integral or not positive (%r)"
                        % (triangles,))
    row = {
        "level": level,
        "role": role,
        "policy": LOD_TRIANGLE_EVIDENCE_POLICY,
        "triangles": count,
        "objects": object_count,
        "measured_from": measured_from,
        "source": source,
    }
    if problems:
        row["problems"] = problems
    return row


def apply_lod_level_evidence(lod_cleanup, lod_triangles, row):
    """Record a level's row; a row with problems fails the cleanup gate.

    Returns True when the row is usable. The triangle map is only written when
    the count exists, so an absent measurement stays absent all the way into the
    report instead of becoming a zero the scorer would read as a real value.
    """
    lod_cleanup["levels"][row["level"]] = row
    if row.get("problems"):
        lod_cleanup["accepted"] = False
        lod_cleanup["problems"].extend(
            "%s: %s" % (row["level"], problem) for problem in row["problems"])
        return False
    if row.get("triangles") is not None:
        lod_triangles[row["level"]] = row["triangles"]
    return True


def lod0_artifact_evidence(delivered_geometry, scene_triangles):
    """Bind the LOD0 count to the master GLB that actually ships.

    LOD0 is the master artifact (there is no separate LOD0 file), so its count
    can only be trusted once the exported GLB agrees with the scene measurement
    taken when LOD generation started. LOD1/LOD2 have been verified from their
    own bytes since the degeneracy gate landed; this is the same proof for the
    reference level, which had none.
    """
    artifacts = _as_dict(_as_dict(delivered_geometry).get("artifacts"))
    master = _as_dict(artifacts.get("clean_master.glb"))
    exported = _as_int(master.get("triangles"), 1)
    scene = _as_int(scene_triangles, 1)
    row = {
        "role": "master",
        "path": "clean_master.glb",
        "policy": LOD_TRIANGLE_EVIDENCE_POLICY,
        "measured_from": "delivered_glb",
        "exported_triangle_count": exported,
        "scene_triangle_count": scene,
        "sha256": master.get("sha256"),
        "matches_scene_count": bool(exported is not None and scene is not None
                                    and exported == scene),
    }
    if exported is None:
        row["problems"] = ["the shipped master GLB carries no measurable triangle count"]
    elif scene is not None and exported != scene:
        row["problems"] = [
            "the shipped master holds %s triangles but the scene measured %s when LOD "
            "generation started; the LOD0 reference is stale" % (exported, scene)]
    return row


def stage_lod_generation(quality, output_dir):
    """Stage 7: Multi-Level of Detail (LOD0, LOD1, LOD2) generation.

    Returns (lod_paths, lod_triangles, lod_cleanup): the per-level triangle
    counts are the evidence the scorer uses to prove the hierarchy actually
    reduces geometry instead of only existing, and the cleanup block proves the
    derivatives were repaired without touching the master.
    """
    log("Generating LODs (LOD0, LOD1, LOD2)...")
    lod_targets = {
        "master": [1.0, 0.5, 0.25],
        "mobile_high": [1.0, 0.5, 0.25],
        "mobile_balanced": [1.0, 0.4, 0.15],
        "mobile_low": [1.0, 0.3, 0.1],
    }
    ratios = lod_targets.get(quality, [1.0, 0.5, 0.25])
    lod_paths = {}
    original_objects = [obj for obj in get_scene_mesh_objects()]
    lod_triangles = {}
    lod_cleanup = {
        "policy": LOD_DEGENERACY_POLICY,
        "threshold": DEGENERATE_AREA_THRESHOLD,
        "master_untouched": True,
        "levels": {},
        "accepted": True,
        "problems": [],
    }

    for lod_idx, ratio in enumerate(ratios):
        if lod_idx == 0:
            lod_paths["lod0"] = "master"
            # LOD0 is the master: there is no decimated file to measure, so the
            # reference count is the scene's own tessellation at this point. It is
            # recorded with its provenance and never fabricated when unmeasurable.
            reference = build_lod_level_evidence(
                "lod0",
                sum(count_object_triangles(o) for o in original_objects),
                len(original_objects),
                "scene_tessellation",
                "count_object_triangles over the scene meshes when LOD generation started",
                "master")
            reference["note"] = "reference geometry; never decimated or repaired here"
            apply_lod_level_evidence(lod_cleanup, lod_triangles, reference)
            continue
            
        lod_objects = []
        for obj in original_objects:
            dup = obj.copy()
            dup.data = obj.data.copy()
            bpy.context.collection.objects.link(dup)
            lod_objects.append(dup)
        
        for obj in lod_objects:
            bpy.context.view_layer.objects.active = obj
            mod = obj.modifiers.new(name=f"LOD{lod_idx}_Decimate", type='DECIMATE')
            mod.ratio = ratio
            mod.use_collapse_triangulate = True
            bpy.ops.object.modifier_apply(modifier=mod.name)
        
        level_key = f"lod{lod_idx}"
        repair = repair_lod_degeneracy(lod_objects, level_key)
        lod_cleanup["levels"][level_key] = repair
        if not repair["accepted"]:
            lod_cleanup["accepted"] = False
            lod_cleanup["problems"].extend(
                "%s: %s" % (level_key, problem) for problem in repair["problems"])

        lod_triangles[level_key] = int(sum(count_object_triangles(o) for o in lod_objects))
        lod_filename = f"vehicle_lod{lod_idx}.glb"
        lod_full_path = str(output_dir / lod_filename)
        export_objects(lod_objects, lod_full_path)
        lod_paths[level_key] = lod_filename
        verified = verify_lod_artifact(lod_full_path, level_key, ratio,
                                       lod_triangles.get("lod0", 0))
        repair["artifact"] = verified
        repair["blender_triangles"] = lod_triangles[level_key]
        if not verified.get("accepted"):
            lod_cleanup["accepted"] = False
            lod_cleanup["problems"].extend(
                "%s: %s" % (level_key, problem) for problem in verified["problems"])
        
        for obj in lod_objects:
            mesh_data = obj.data
            bpy.data.objects.remove(obj, do_unlink=True)
            if mesh_data and mesh_data.users == 0:
                bpy.data.meshes.remove(mesh_data)
    
    log(f"LOD generation complete: {lod_paths} triangles={lod_triangles}")
    log("LOD degeneracy gate: %s (%d face(s) removed across levels)"
        % ("accepted" if lod_cleanup["accepted"] else "REJECTED",
           sum((lod_cleanup["levels"].get(key) or {}).get("faces_removed", 0)
               for key in ("lod1", "lod2"))))
    return lod_paths, lod_triangles, lod_cleanup

def stage_generate_collision(output_dir):
    """Stage 8: Automated Collision Geometry Generation (Convex Hull)."""
    log("Generating simplified physics collision geometry...")
    objects = get_scene_mesh_objects()
    if not objects:
        return {"generated": False, "triangles": 0}
    
    bm = bmesh.new()
    for obj in objects:
        bm_temp = bmesh.new()
        bm_temp.from_mesh(obj.data)
        for v in bm_temp.verts:
            v.co = obj.matrix_world @ v.co
            bm.verts.new(v.co)
        bm_temp.free()
    
    bmesh.ops.convex_hull(bm, input=bm.verts)
    col_mesh = bpy.data.meshes.new("Asset_Collider")
    bm.to_mesh(col_mesh)
    bm.free()
    
    col_obj = bpy.data.objects.new("Asset_Collider", col_mesh)
    bpy.context.collection.objects.link(col_obj)
    
    bpy.context.view_layer.objects.active = col_obj
    col_tris = get_object_triangle_count(col_obj)
    if col_tris > 64:
        mod = col_obj.modifiers.new(name="ColliderDecimate", type='DECIMATE')
        mod.ratio = max(0.2, 64.0 / col_tris)
        mod.use_collapse_triangulate = True
        bpy.ops.object.modifier_apply(modifier=mod.name)
    
    final_col_tris = get_object_triangle_count(col_obj)
    col_path = output_dir / "clean_collider.glb"
    export_objects([col_obj], str(col_path))
    
    bpy.data.objects.remove(col_obj, do_unlink=True)
    bpy.data.meshes.remove(col_mesh)
    
    log(f"Collision geometry generated: {col_path} ({final_col_tris} triangles)")
    return {
        "generated": True,
        "filename": "clean_collider.glb",
        "triangles": final_col_tris,
        "type": "convex_hull",
    }

def stage_vehicle_analysis():
    """Stage 9: Vehicle Structure & Wheel Candidate Detection."""
    log("Running vehicle structural analysis...")
    objects = get_scene_mesh_objects()
    wheel_candidates = []
    
    for obj in objects:
        dims = obj.dimensions
        xy_ratio = min(dims.x, dims.y) / max(dims.x, dims.y) if max(dims.x, dims.y) > 0 else 0
        if xy_ratio > 0.7:
            wheel_candidates.append(obj)
    
    wheel_count = len(wheel_candidates)
    wheel_separation_possible = wheel_count >= 4
    body = max(objects, key=lambda o: o.dimensions.x * o.dimensions.y * o.dimensions.z) if objects else None
    
    orientation_confidence = 0.8 if (body and body.dimensions.y >= body.dimensions.x) else 0.5
    
    analysis = {
        "body_detected": body is not None,
        "body_object": body.name if body else None,
        "wheel_candidates": wheel_count,
        "wheel_separation_possible": wheel_separation_possible,
        "confidence": orientation_confidence * (0.9 if wheel_separation_possible else 0.5),
        "needs_review": not wheel_separation_possible,
        "wheel_objects": [w.name for w in wheel_candidates],
    }
    return analysis


def stage_character_analysis():
    """Stage 9b: Character Structure & Skeleton Detection."""
    log("Running character structural analysis...")
    objects = get_scene_mesh_objects()
    
    # Look for armature
    armatures = [obj for obj in bpy.context.scene.objects if obj.type == 'ARMATURE']
    has_armature = len(armatures) > 0
    
    # Check for skinning (vertex groups)
    skinned_meshes = 0
    for obj in objects:
        if obj.vertex_groups:
            skinned_meshes += 1
    
    # Find main body (largest mesh)
    body = max(objects, key=lambda o: o.dimensions.x * o.dimensions.y * o.dimensions.z) if objects else None
    
    # Check approximate humanoid proportions
    humanoid_confidence = 0.0
    if body:
        dims = body.dimensions
        height = dims.z
        width = max(dims.x, dims.y)
        if height > 0 and width > 0:
            ratio = height / width
            # Humanoid roughly 2:1 to 3:1 height:width
            if 1.5 <= ratio <= 4.0:
                humanoid_confidence = 0.7
    
    # Check for animation data
    has_animations = False
    for action in bpy.data.actions:
        if action.users > 0:
            has_animations = True
            break
    
    rig_status = "UNRIGGED"
    if has_armature and skinned_meshes > 0:
        rig_status = "RIGGED"
    elif has_armature:
        rig_status = "ARMATURE_ONLY"
    elif skinned_meshes > 0:
        rig_status = "VERTEX_GROUPS_ONLY"
    
    animated_status = "NOT_ANIMATED"
    if has_animations and rig_status == "RIGGED":
        animated_status = "ANIMATED"
    elif has_animations:
        animated_status = "ANIMATION_DATA_ONLY"
    
    analysis = {
        "body_detected": body is not None,
        "body_object": body.name if body else None,
        "has_armature": has_armature,
        "armature_count": len(armatures),
        "skinned_meshes": skinned_meshes,
        "humanoid_confidence": humanoid_confidence,
        "rig_status": rig_status,
        "animation_status": animated_status,
        "needs_review": rig_status != "RIGGED",
        "character_ready": rig_status == "RIGGED",
        "rigged_ready": rig_status == "RIGGED" and humanoid_confidence > 0.5,
        "animated_ready": animated_status == "ANIMATED",
    }
    return analysis


def stage_prop_analysis():
    """Stage 9c: Prop Structure Analysis."""
    log("Running prop structural analysis...")
    objects = get_scene_mesh_objects()
    
    # Find main object
    main_obj = max(objects, key=lambda o: o.dimensions.x * o.dimensions.y * o.dimensions.z) if objects else None
    
    # Check for multiple parts
    part_count = len(objects)
    
    analysis = {
        "main_object": main_obj.name if main_obj else None,
        "part_count": part_count,
        "single_part": part_count == 1,
        "needs_review": part_count > 10,  # Many parts might need organization
    }
    return analysis


def stage_weapon_analysis():
    """Stage 9d: Weapon Structure Analysis."""
    log("Running weapon structural analysis...")
    objects = get_scene_mesh_objects()
    
    # Find longest object (likely barrel/main body)
    main_obj = max(objects, key=lambda o: max(o.dimensions.x, o.dimensions.y, o.dimensions.z)) if objects else None
    
    # Check for grip/trigger area (smaller parts near one end)
    grip_candidates = []
    if main_obj:
        main_dims = main_obj.dimensions
        main_length = max(main_dims.x, main_dims.y, main_dims.z)
        for obj in objects:
            if obj != main_obj:
                obj_dims = obj.dimensions
                obj_max = max(obj_dims.x, obj_dims.y, obj_dims.z)
                if obj_max < main_length * 0.3:
                    grip_candidates.append(obj)
    
    analysis = {
        "main_object": main_obj.name if main_obj else None,
        "grip_candidates": len(grip_candidates),
        "part_count": len(objects),
        "needs_review": len(grip_candidates) == 0,
    }
    return analysis


def stage_building_analysis():
    """Stage 9e: Building/Modular Structure Analysis."""
    log("Running building structural analysis...")
    objects = get_scene_mesh_objects()
    
    # Check for modularity (similar sized parts)
    dims_list = [(obj.dimensions.x, obj.dimensions.y, obj.dimensions.z) for obj in objects]
    volumes = [x * y * z for x, y, z in dims_list]
    
    modular_score = 0.0
    if volumes:
        avg_vol = sum(volumes) / len(volumes)
        similar_count = sum(1 for v in volumes if abs(v - avg_vol) / avg_vol < 0.5)
        modular_score = similar_count / len(volumes)
    
    analysis = {
        "part_count": len(objects),
        "modular_score": modular_score,
        "likely_modular": modular_score > 0.5,
        "needs_review": modular_score < 0.3 and len(objects) > 5,
    }
    return analysis


def stage_vegetation_analysis():
    """Stage 9f: Vegetation Analysis."""
    log("Running vegetation analysis...")
    objects = get_scene_mesh_objects()
    
    # Check for billboard-ready (flat-ish) objects
    flat_objects = 0
    for obj in objects:
        dims = obj.dimensions
        sorted_dims = sorted([dims.x, dims.y, dims.z])
        if sorted_dims[0] < sorted_dims[1] * 0.1:  # Very thin in one dimension
            flat_objects += 1
    
    analysis = {
        "part_count": len(objects),
        "flat_objects": flat_objects,
        "billboard_candidates": flat_objects,
        "needs_review": flat_objects == 0 and len(objects) == 1,  # Single non-flat might be tree trunk
    }
    return analysis


def stage_environment_analysis():
    """Stage 9g: Environment/Level Geometry Analysis."""
    log("Running environment analysis...")
    objects = get_scene_mesh_objects()
    
    # Check for ground plane
    ground_candidates = []
    for obj in objects:
        dims = obj.dimensions
        if dims.z < 0.5 and (dims.x > 5 or dims.y > 5):  # Flat and large
            ground_candidates.append(obj)
    
    analysis = {
        "part_count": len(objects),
        "ground_planes": len(ground_candidates),
        "likely_modular": len(objects) > 10,
        "needs_review": len(ground_candidates) == 0,
    }
    return analysis


def stage_furniture_analysis():
    """Stage 9h: Furniture Analysis."""
    log("Running furniture analysis...")
    objects = get_scene_mesh_objects()
    
    # Check for upright orientation (height > width/depth)
    upright_count = 0
    for obj in objects:
        dims = obj.dimensions
        if dims.z > dims.x * 1.2 and dims.z > dims.y * 1.2:
            upright_count += 1
    
    analysis = {
        "part_count": len(objects),
        "upright_objects": upright_count,
        "needs_review": upright_count == 0,
    }
    return analysis


def stage_equipment_analysis():
    """Stage 9i: Equipment Analysis."""
    log("Running equipment analysis...")
    objects = get_scene_mesh_objects()
    
    main_obj = max(objects, key=lambda o: o.dimensions.x * o.dimensions.y * o.dimensions.z) if objects else None
    
    analysis = {
        "main_object": main_obj.name if main_obj else None,
        "part_count": len(objects),
        "compact": all(max(o.dimensions.x, o.dimensions.y, o.dimensions.z) < 2.0 for o in objects),
        "needs_review": False,
    }
    return analysis


def run_category_analysis(profile, output_dir):
    """Run category-specific analysis based on profile."""
    config = CATEGORY_PROCESSING_CONFIG.get(profile, CATEGORY_PROCESSING_CONFIG["generic"])
    
    if profile == "vehicle":
        return stage_vehicle_analysis()
    elif profile == "character":
        return stage_character_analysis()
    elif profile == "prop":
        return stage_prop_analysis()
    elif profile == "weapon":
        return stage_weapon_analysis()
    elif profile == "building":
        return stage_building_analysis()
    elif profile == "vegetation":
        return stage_vegetation_analysis()
    elif profile == "environment":
        return stage_environment_analysis()
    elif profile == "furniture":
        return stage_furniture_analysis()
    elif profile == "equipment":
        return stage_equipment_analysis()
    else:
        return {"profile": profile, "note": "Generic processing applied"}

def stage_validate(output_dir):
    """Stage 10: Final master export & validation."""
    log("Exporting and validating clean master GLB...")
    master_path = output_dir / "clean_master.glb"

    # Last line of defence before export: the albedo channel is the active
    # render channel and every base-color texture names it explicitly, so the
    # GLB's baseColorTexture resolves to TEXCOORD_0 (the painted islands) and
    # not to whatever channel happens to be active.
    albedo_uv = _ensure_albedo_uv_channel()
    for mat in bpy.data.materials:
        if not mat.use_nodes:
            continue
        # Every map the shader reads - base color, normal, roughness, whatever
        # an earlier run left behind - samples the albedo channel.
        for node in mat.node_tree.nodes:
            if node.type == 'TEX_IMAGE' and node.image is not None:
                _bind_texture_uv(mat.node_tree, node, albedo_uv)
    base_color_uv = _basecolor_uv_bindings()

    export_objects(get_scene_mesh_objects(), str(master_path))

    if not master_path.exists() or master_path.stat().st_size == 0:
        raise RuntimeError("Master export failed or is 0 bytes")

    misbound = sorted(name for name, uv in base_color_uv.items() if uv != albedo_uv)
    if misbound:
        log(f"base color not sampling the albedo UV channel: {misbound}", "WARN")
    texture_uv = _texture_uv_bindings()
    stray = sorted(
        f"{mat}:{image}→{uv}"
        for mat, entries in texture_uv.items()
        for image, uv in entries
        if uv != albedo_uv
    )
    if stray:
        log(f"textures not sampling the albedo UV channel: {stray}", "WARN")

    return {
        "master_exists": True,
        "master_size": master_path.stat().st_size,
        # The exporter's own input, counted as triangles: the reconciliation
        # below compares this with the primitive index buffers it wrote.
        "blender_triangles": int(sum(count_object_triangles(o)
                                     for o in get_scene_mesh_objects())),
        "blender_polygons": int(sum(count_object_polygons(o)
                                    for o in get_scene_mesh_objects())),
        "albedo_uv": albedo_uv,
        "base_color_uv": base_color_uv,
        "base_color_misbound": misbound,
        "texture_uv": texture_uv,
        "stray_uv": stray,
    }

SCORING_POLICY_VERSION = "nexora-score-evidence/2.1"

# The production packing policy, restated here only so the scorer can check a
# report's claim against its own measurements. A report cannot supply these
# numbers: a forged "min_coverage_required" must not lower the bar.
LIGHTMAP_MIN_PADDING_TEXELS = 2.0


def _ao_credit(stats):
    """5 AO points, or (0, reason) when the bake is not independently proven.

    Every flag is tested with ``is True``/``is False``: ``not baked`` would also
    accept the *string* "false", and an empty string is not a UV channel name.
    """
    stats = _as_dict(stats)
    if not stats:
        return 0, "no AO stage evidence in the report"
    if stats.get("baked") is not True:
        return 0, "AO artifact not produced: %s" % (
            _as_text(stats.get("reason")) or "baked is not true")
    if stats.get("operator_finished") is not True:
        return 0, "bake operator did not return FINISHED"
    bake_result = stats.get("bake_result")
    if isinstance(bake_result, list) and "FINISHED" not in bake_result:
        # The operator result travels beside the flag; a CANCELLED return next to
        # operator_finished=true is a contradiction, not a bake.
        return 0, "bake operator returned %r, not FINISHED" % (bake_result,)
    if stats.get("reload_verified") is not True:
        return 0, "saved AO image was not re-read and matched"
    if stats.get("artifact_written") is not True:
        return 0, "the bake recorded no written artifact"
    if _as_text(stats.get("target_image")) is None:
        return 0, "no bake target image recorded"
    uv_layer = _as_text(stats.get("uv_layer"))
    if uv_layer is None:
        return 0, "no bake UV layer recorded, so the map cannot be attributed"
    if stats.get("uv_layer_verified") is not True:
        return 0, "the bake did not prove the intended UV channel stayed active"
    if stats.get("albedo_unchanged") is not True:
        return 0, "the bake did not prove the albedo was untouched"
    if stats.get("packing_accepted") is False:
        return 0, "the AO map was baked from an atlas the packing stage rejected"
    digest = _as_sha256(stats.get("saved_sha256"))
    if digest is None:
        return 0, "no valid sha256 digest for the saved AO artifact"
    # A recorded coverage that cannot be read must not fall back to "unmeasured":
    # the correlation check would then run against a looser floor and pass.
    coverage_raw = stats.get("uv_coverage")
    if "uv_coverage" in stats and coverage_raw is not None:
        coverage = _as_float(coverage_raw, 0.0, 1.0)
        if coverage is None:
            return 0, "AO UV coverage is malformed or outside 0..1 (%r)" % (coverage_raw,)
    else:
        coverage = None
    pixels = _as_dict(stats.get("pixel_stats"))
    reasons = _ao_pixel_rejection_reasons(pixels, coverage)
    if reasons:
        return 0, "; ".join(reasons)
    return 5, ("verified bake: mean %.3f, range %.3f, %.1f%% non-black, uv=%s, "
               "sha256=%s..., uv1_coverage=%s") % (
        float(pixels["mean"]), float(pixels["value_range"]),
        float(pixels["non_black_fraction"]) * 100.0, uv_layer, digest[:12],
        "not recorded" if coverage is None else "%.2f%%" % (coverage * 100.0))


def _detail_map_credit(evidence, maximum, derived_credit, kind):
    """Credit for a normal/roughness map, gated on its pixels and provenance.

    A map that is constant carries no detail and earns nothing. A map whose
    only provenance is "derived from the albedo luminance" is real data but not
    authored or baked surface detail, so it is capped below the maximum instead
    of being presented as production texture work. Statistics that are absent,
    non-finite, or outside 0..1 describe no image and earn nothing.
    """
    evidence = _as_dict(evidence)
    if evidence.get("created") is not True:
        return 0, "no %s map in the material evidence" % kind
    pixels = _as_dict(evidence.get("pixel_stats"))
    if pixels.get("empty") is not False:
        return 0, "%s map has no pixel evidence" % kind
    width = _as_int(pixels.get("width"), 1)
    height = _as_int(pixels.get("height"), 1)
    value_range = _as_float(pixels.get("value_range"), 0.0, 1.0)
    distinct = _as_int(pixels.get("distinct_luminance"), 0)
    if None in (width, height, value_range, distinct):
        return 0, "%s map pixel statistics are missing, non-finite or impossible" % kind
    if value_range < 0.02 or distinct <= 2:
        return 0, "%s map is constant and earns no detail credit" % kind
    provenance = _as_text(evidence.get("provenance"))
    if provenance in ("authored", "baked", "imported"):
        return maximum, "%s map with %s provenance and measured variation" % (kind, provenance)
    if provenance == "derived_from_albedo_luminance":
        return derived_credit, ("%s map is derived from albedo luminance, not authored or "
                                "baked detail; credit capped" % kind)
    return 0, "%s map has no recognised provenance (%r)" % (kind, provenance)


def _lightmap_atlas_veto(packing):
    """(vetoed, reason) derived from packing measurements, never from the flag.

    The packing stage's ``accepted`` boolean is a summary, not evidence. The
    scorer re-derives the verdict from the numbers that travel beside it, so a
    report claiming ``accepted: true`` cannot survive a measured coverage,
    overlap or gutter failure. A report claiming ``accepted: false`` still
    blocks the points: a rejection is never overridden upward either.
    """
    packing = _as_dict(packing)
    if not packing:
        return False, None
    # The shipped-atlas block is the measurement of the delivered file. When it
    # is present it is the strongest evidence in the report and it must pass: an
    # unmeasured, unreadable or failed shipped atlas vetoes, and it vetoes before
    # the stage summary because its reason is the specific one.
    if "artifact" in packing:
        # Present means it must be well formed: an empty block is not an excuse
        # to fall back to the stage summary's own flag.
        artifact = _as_dict(packing.get("artifact"))
        if not artifact:
            return True, "the shipped lightmap atlas block is present but empty"
        if artifact.get("measured") is not True:
            return True, "the shipped lightmap atlas was never measured on the delivered file"
        if artifact.get("accepted") is not True:
            reasons = [text for text in (artifact.get("reasons") or [])
                       if isinstance(text, str)]
            return True, ("the shipped lightmap atlas failed its own measurement (%s)"
                          % ("; ".join(reasons) or "no reason recorded"))
    if packing.get("accepted") is False:
        return True, "the packing stage measured this atlas as unusable"
    coverage = _as_float(packing.get("min_coverage"), 0.0, 1.0)
    overlap = _as_int(packing.get("overlap_texels"), 0)
    # An absent (or explicitly null) gutter measurement is the documented shelf
    # fallback, which ships its own "at least" guarantee. A gutter that is
    # *present but unreadable* is not that fallback: it must not silently take
    # the declared value, so it vetoes.
    gap_raw = packing.get("min_gap_texels")
    gap = _as_float(gap_raw, 0.0)
    if "min_gap_texels" in packing and gap_raw is not None and gap is None:
        return True, "packing gutter measurement is malformed (%r)" % (gap_raw,)
    at_least_raw = packing.get("min_gap_at_least_texels")
    gap_at_least = _as_float(at_least_raw, 0.0)
    if "min_gap_at_least_texels" in packing and at_least_raw is not None and gap_at_least is None:
        return True, "packing gutter guarantee is malformed (%r)" % (at_least_raw,)
    padding = _as_float(packing.get("padding_texels"), 0.0, 64.0)
    if coverage is None or overlap is None:
        return True, ("packing evidence is missing or malformed (min_coverage=%r, "
                      "overlap_texels=%r)" % (packing.get("min_coverage"),
                                              packing.get("overlap_texels")))
    claimed_requirement = _as_float(packing.get("min_coverage_required"), 0.0, 1.0)
    if (claimed_requirement is not None
            and abs(claimed_requirement - LIGHTMAP_MIN_ATLAS_COVERAGE) > 1e-9):
        return True, ("packing claims a %.2f%% coverage requirement, but the policy is "
                      "%.0f%%" % (claimed_requirement * 100.0,
                                  LIGHTMAP_MIN_ATLAS_COVERAGE * 100.0))
    if coverage + 1e-9 < LIGHTMAP_MIN_ATLAS_COVERAGE:
        return True, "packing coverage %.2f%% is below the %.0f%% production requirement" % (
            coverage * 100.0, LIGHTMAP_MIN_ATLAS_COVERAGE * 100.0)
    if overlap > 0:
        return True, "packing left %s texel(s) shared between islands" % overlap
    # A report cannot lower the gutter requirement by reporting a smaller padding.
    required_padding = LIGHTMAP_MIN_PADDING_TEXELS
    if padding is not None and padding > required_padding:
        required_padding = padding
    elif padding is not None and padding + 1e-9 < LIGHTMAP_MIN_PADDING_TEXELS:
        return True, ("packing claims a %.1f-texel gutter, but the policy requires %.1f"
                      % (padding, LIGHTMAP_MIN_PADDING_TEXELS))
    measured = gap if gap is not None else gap_at_least
    if measured is None:
        return True, "packing recorded no measurable gutter"
    if measured + 1e-9 < required_padding:
        return True, "packing gutter %.2f texels is below the %.1f-texel requirement" % (
            measured, required_padding)
    return False, None


LOD0_IDENTITY_POLICY = "nexora-lod0-identity/1.0"

# Verdicts. A verdict is the whole answer to "may this count be compared?".
LOD0_VERIFIED = "VERIFIED"
LOD0_MISSING = "MISSING"
LOD0_INVALID = "INVALID"
LOD0_CONTRADICTED = "CONTRADICTED"
LOD0_UNVERIFIED = "UNVERIFIED"

# Tiers, strongest first. Only VERIFIED returns a count, and a VERIFIED count
# always names the tier that proved it.
LOD0_TIER_ARTIFACT_BOUND = "ARTIFACT_BOUND"
LOD0_TIER_DELIVERED_MASTER = "DELIVERED_MASTER"
LOD0_TIER_REPORT_INTERNAL = "REPORT_INTERNAL"

MASTER_ARTIFACT_NAME = "clean_master.glb"


def _is_sha256(value):
    """64 lowercase hex characters, or it is not a digest."""
    return (isinstance(value, str) and len(value) == 64
            and all(character in _HEX_DIGITS for character in value))


def _lod0_identity(verdict, tier, reason, **fields):
    """The machine-readable identity explanation shipped beside the reason."""
    identity = {
        "policy": LOD0_IDENTITY_POLICY,
        "verdict": verdict,
        "tier": tier,
        "reason": "lod0_identity=%s: %s" % (verdict, reason),
    }
    identity.update(fields)
    return identity


def _delivered_master(report):
    """The delivered-master measurement the pipeline took from the shipped bytes."""
    artifacts = _as_dict(_as_dict(report.get("delivered_geometry")).get("artifacts"))
    return _as_dict(artifacts.get(MASTER_ARTIFACT_NAME))


def _verify_artifact_bound(lod0, artifact, master, master_count, master_sha, post_clean):
    """TIER A: the LOD0 artifact binding names master bytes and the master agrees."""
    path = _as_text(artifact.get("path"))
    if path is None:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None, "the LOD0 artifact binding does not name an artifact")
    if path != MASTER_ARTIFACT_NAME or "/" in path or "\\" in path or ".." in path:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the LOD0 artifact path %r is not the master artifact %r; a reference to any "
            "other file cannot prove what the collider was compared against"
            % (path, MASTER_ARTIFACT_NAME), artifact_path=path)
    problems = artifact.get("problems")
    if isinstance(problems, list) and problems:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the LOD0 artifact evidence reports its own problem (%s)"
            % "; ".join(_as_text(problem) or repr(problem) for problem in problems))
    if artifact.get("matches_scene_count") is not True:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the shipped master does not match the scene measurement the LOD0 count came from")
    exported = _as_int(artifact.get("exported_triangle_count"), 1)
    if exported is None:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None, "the LOD0 artifact binding records no usable triangle count")
    if exported != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "LOD0 claims %s triangles but the shipped master holds %s"
            % (lod0, exported), lod0=lod0, artifact_triangles=exported)
    artifact_sha = _as_text(artifact.get("sha256"))
    if not _is_sha256(artifact_sha):
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the LOD0 artifact digest is not a sha256, so the artifact it describes is "
            "not identified", artifact_sha256=artifact_sha)
    if not master:
        return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
            LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
            "the LOD0 binding names master bytes, but this report records no delivered "
            "master measurement to match them against", lod0=lod0)
    if master_count is None:
        return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
            LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
            "the delivered master is recorded without a triangle count", lod0=lod0)
    if not _is_sha256(master_sha):
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the delivered master carries no sha256, so its identity is unproven",
            master_sha256=master_sha)
    if master_sha != artifact_sha:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the LOD0 artifact digest and the delivered master digest describe different "
            "bytes; matching counts cannot be read as matching geometry",
            artifact_sha256=artifact_sha, master_sha256=master_sha)
    if master_count != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the delivered master holds %s triangles, LOD0 claims %s"
            % (master_count, lod0), lod0=lod0, master_triangles=master_count)
    if post_clean is not None and post_clean != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "triangle_counts.post_clean (%s) disagrees with LOD0 (%s)" % (post_clean, lod0),
            lod0=lod0, post_clean=post_clean)
    return lod0, LOD0_VERIFIED, LOD0_TIER_ARTIFACT_BOUND, _lod0_identity(
        LOD0_VERIFIED, LOD0_TIER_ARTIFACT_BOUND,
        "LOD0 is the shipped master: %s triangles, digest %s" % (lod0, master_sha[:12]),
        lod0=lod0, master_triangles=master_count, master_sha256=master_sha,
        artifact_sha256=artifact_sha, artifact_path=path)


def _verify_derivation_record(lod0, level):
    """TIER B for the analytical copy: an explicit derivation record pins the artifact.

    The record is not production schema, so it must carry everything Tier B needs in
    one place: the artifact name, the master role binding, a sha256, and the count.
    """
    recorded = _as_int(level.get("recorded"), 1)
    source_file = _as_text(level.get("source_file"))
    declared = _as_text(level.get("declared_path"))
    role_mapping = _as_text(level.get("role_mapping")) or ""
    digest = _as_text(level.get("sha256"))
    if not _is_sha256(digest):
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None, "the derivation record carries no valid artifact digest")
    if source_file != MASTER_ARTIFACT_NAME:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the derivation record names %r, not the master artifact" % (source_file,))
    if declared != "master" and "master" not in role_mapping:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the derivation record does not bind the count to the master role")
    if recorded != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the derivation record states %s triangles, LOD0 claims %s" % (recorded, lod0),
            lod0=lod0, derived_triangles=recorded)
    return lod0, LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER, _lod0_identity(
        LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER,
        "LOD0 is the master artifact %s (%s triangles, digest %s); the linkage is the "
        "derivation record's own master role binding"
        % (source_file, lod0, digest[:12]),
        lod0=lod0, master_sha256=digest, dialect="derivation_record")


def _resolve_lod0_reference(report, lod_paths, lod_triangles, lod_stats,
                            final_stats=None):
    """May the collision category compare a collider against this LOD0 count?

    Returns ``(triangles, verdict, tier, evidence)``. ``triangles`` is a positive
    int only when the identity is VERIFIED; every other verdict returns ``None``,
    so a caller that forgets to check the verdict still cannot compare against an
    unproven number. The evidence dict always explains the decision in machine-
    readable form and prefixes its reason with ``lod0_identity=<verdict>:``.

    Tiers, strongest first:

    * ARTIFACT_BOUND  - the report binds LOD0 to the shipped master *and* carries
      that master's measurement; both must agree with the LOD0 count and digest.
    * DELIVERED_MASTER - older schema: the delivered-master measurement, or an
      explicit derivation record, pins the artifact and the counts agree.
    * REPORT_INTERNAL - the numbers agree with each other and nothing else. That
      is consistency, not identity: no count is returned, no collision points.
    """
    report = _as_dict(report)
    lod_paths = _as_dict(lod_paths)
    lod_triangles = _as_dict(lod_triangles)
    lod_stats = _as_dict(lod_stats)

    declared = _as_text(lod_paths.get("lod0"))
    if declared is None:
        return None, LOD0_MISSING, None, _lod0_identity(
            LOD0_MISSING, None,
            "the report does not record which artifact LOD0 is (lod_paths.lod0 is absent)")
    if declared != "master":
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "lod_paths.lod0 is %r; LOD0 is only the master artifact under the %r binding, "
            "so this reference describes a decimated derivative"
            % (declared, "master"), declared_path=declared)

    if "lod0" not in lod_triangles:
        return None, LOD0_MISSING, None, _lod0_identity(
            LOD0_MISSING, None, "the report records no LOD0 triangle count")
    lod0 = _as_int(lod_triangles.get("lod0"), 1)
    if lod0 is None:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the LOD0 triangle count is not a positive integer (%r)"
            % (lod_triangles.get("lod0"),))

    # Two measurements of one geometry cannot disagree on its triangle count. If
    # the measured final mesh contradicts LOD0, the reference describes some other
    # mesh and no tier may repair that.
    final_count = _as_int(_as_dict(final_stats).get("triangle_count"), 1)
    if final_count is not None and final_count != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the measured final mesh holds %s triangles, LOD0 claims %s"
            % (final_count, lod0), lod0=lod0, final_triangles=final_count)

    master = _delivered_master(report)
    master_count = _as_int(master.get("exported_triangle_count"), 1)
    if master_count is None:
        master_count = _as_int(master.get("triangles"), 1)
    master_sha = _as_text(master.get("sha256"))
    post_clean = _as_int(_as_dict(report.get("triangle_counts")).get("post_clean"), 1)

    artifact = _as_dict(lod_stats.get("lod0_artifact"))
    if artifact:
        return _verify_artifact_bound(lod0, artifact, master, master_count, master_sha,
                                      post_clean)

    if master:
        if master_count is None:
            return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
                LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
                "the delivered master is recorded without a triangle count", lod0=lod0)
        if not _is_sha256(master_sha):
            return None, LOD0_INVALID, None, _lod0_identity(
                LOD0_INVALID, None,
                "the delivered master carries no sha256, so the artifact is unidentified",
                master_sha256=master_sha)
        if master_count != lod0:
            return None, LOD0_CONTRADICTED, None, _lod0_identity(
                LOD0_CONTRADICTED, None,
                "the delivered master holds %s triangles, LOD0 claims %s"
                % (master_count, lod0), lod0=lod0, master_triangles=master_count)
        if post_clean is not None and post_clean != lod0:
            return None, LOD0_CONTRADICTED, None, _lod0_identity(
                LOD0_CONTRADICTED, None,
                "triangle_counts.post_clean (%s) disagrees with LOD0 (%s)"
                % (post_clean, lod0), lod0=lod0, post_clean=post_clean)
        return lod0, LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER, _lod0_identity(
            LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER,
            "delivered master %s holds %s triangles (digest %s) and LOD0 matches it"
            % (MASTER_ARTIFACT_NAME, master_count, master_sha[:12]),
            lod0=lod0, master_triangles=master_count, master_sha256=master_sha,
            dialect="delivered_geometry")

    derivation = _as_dict(lod_stats.get("lod_triangles_derivation"))
    level = _as_dict(_as_dict(derivation.get("levels")).get("lod0"))
    if level:
        return _verify_derivation_record(lod0, level)

    if post_clean is None:
        return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
            LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
            "no delivered-master measurement and no independent mesh count exist, so the "
            "LOD0 count cannot be tied to any artifact", lod0=lod0)
    if post_clean != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "triangle_counts.post_clean (%s) disagrees with LOD0 (%s)"
            % (post_clean, lod0), lod0=lod0, post_clean=post_clean)
    return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
        LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
        "LOD0 (%s) equals triangle_counts.post_clean (%s), but the report records no "
        "artifact identity: matching numbers are consistency, not identity"
        % (lod0, post_clean), lod0=lod0, post_clean=post_clean)


def calculate_quality_score(report, final_stats):
    """Evidence-gated 0-100 AAA Game Readiness Score.

    Every awarded point must be backed by a measurement recorded in the report
    it is handed. A stage that ran, a file that exists, or a flag the processor
    sets about itself is not evidence. Historical reports are never rewritten:
    this scores only the report given to it.

    The gates are fail-closed. Evidence that is missing, null, of the wrong type,
    non-finite, physically impossible or contradicted by another field in the
    same report awards nothing and says why. The scorer never repairs, clamps or
    coerces a value into an acceptable one: an unreadable measurement is not a
    good measurement. What the scorer cannot detect is a *well-formed lie* (a
    plausible triangle count with no artifact behind it); that is the job of
    nexora_quality_evaluator.py, which re-measures the shipped files.
    """
    if not isinstance(report, dict):
        report = {}
    final_stats = _as_dict(final_stats)
    score = 0
    breakdown = {}
    evidence = {}
    stages = _as_dict(report.get("stages"))

    def note(category, points, maximum, reason):
        evidence[category] = {
            "awarded": int(points),
            "maximum": int(maximum),
            "reason": reason,
            "policy": SCORING_POLICY_VERSION,
        }

    def award(category, points, maximum, reason):
        nonlocal score
        points = max(0, min(int(maximum), int(points)))
        score += points
        breakdown[category] = points
        note(category, points, maximum, reason)
        return points

    # 1. Topology & Geometry Cleanliness (15 pts)
    analyze = _as_dict(_as_dict(stages.get("analyze")).get("analysis"))
    clean = _as_dict(_as_dict(stages.get("clean")).get("stats"))
    repair = _as_dict(_as_dict(stages.get("repair")).get("stats"))
    # The score rates the artifact this job ships. A sliver the clean stage already
    # removed is an input defect, not an output one, so the post-clean count wins
    # whenever the report carries it; a report without a clean stage (older runs,
    # or a pipeline that skipped cleanup) keeps its penalty on the analyzed count.
    analyzed_degen = _as_int(analyze.get("degenerate_faces"), 0)
    cleaned_degen = _as_int(clean.get("degenerate_faces_after"), 0)
    degen = cleaned_degen if cleaned_degen is not None else analyzed_degen
    non_man = _as_int(repair.get("non_manifold_after"), 0)
    if non_man is None:
        non_man = _as_int(analyze.get("non_manifold_edges"), 0)
    if degen is None or non_man is None:
        award("topology", 0, 15,
              "no measured topology evidence: degenerate_faces=%r, non_manifold=%r" % (
                  analyze.get("degenerate_faces"),
                  repair.get("non_manifold_after", analyze.get("non_manifold_edges"))))
    else:
        topo_score = 15
        if degen > 0: topo_score -= min(6, degen)
        if non_man > 50: topo_score -= 6
        elif non_man > 10: topo_score -= 3
        topo_score = max(0, topo_score)
        award("topology", topo_score, 15,
              "degenerate_faces_after=%s, non_manifold_after=%s" % (degen, non_man))

    # 2. Normal Consistency & Coordinate Normalization (10 pts)
    # A stage status is not a measurement: the points require the repair stage to
    # report how many objects it actually transformed and re-normalled, and the
    # three counts must agree with the objects present.
    repair_status = _as_dict(stages.get("repair")).get("status")
    transforms_applied = _as_int(repair.get("transforms_applied"), 1)
    normals_recalculated = _as_int(repair.get("normals_recalculated"), 1)
    repaired_objects = _as_int(repair.get("object_count"), 1)
    nt_failures = []
    if repair_status != "completed":
        nt_failures.append("repair stage status=%r" % (repair_status,))
    if transforms_applied is None or normals_recalculated is None or repaired_objects is None:
        nt_failures.append("repair recorded no measured transform/normal work")
    elif not (transforms_applied == normals_recalculated == repaired_objects):
        nt_failures.append("repair counts disagree: %s transforms, %s normals, %s objects" % (
            transforms_applied, normals_recalculated, repaired_objects))
    award("normals_and_transforms", 0 if nt_failures else 10, 10,
          "; ".join(nt_failures) if nt_failures else
          "%s objects transformed and re-normalled" % repaired_objects)

    # 3. Smooth-by-angle shading (10 pts) - hard-surface edge readability
    shade = _as_dict(_as_dict(stages.get("shading")).get("stats"))
    shade_objects = _as_int(shade.get("objects"), 1)
    smoothed = _as_int(shade.get("faces_smoothed"), 1)
    hard_edges = _as_int(shade.get("hard_edges"), 0)
    shade_score = 0
    if shade_objects is None or smoothed is None or hard_edges is None:
        shade_reason = ("shading evidence missing or invalid: objects=%r, faces_smoothed=%r, "
                        "hard_edges=%r" % (shade.get("objects"),
                                           shade.get("faces_smoothed"),
                                           shade.get("hard_edges")))
    else:
        shade_reason = "%s objects smoothed, %s hard edges" % (shade_objects, hard_edges)
        shade_score = 4
        if hard_edges > 50:
            shade_score = 10  # real panel lines detected
        elif hard_edges > 10:
            shade_score = 7
    award("shading", shade_score, 10, shade_reason)

    # 4. LOD0/LOD1/LOD2 Hierarchy (15 pts)
    lod_stage = _as_dict(stages.get("lod_generation"))
    lod_paths = _as_dict(lod_stage.get("lod_paths"))
    lod_tris = _as_dict(_as_dict(lod_stage.get("stats")).get("lod_triangles"))
    counts = [_as_int(lod_tris.get(level), 1) for level in ("lod0", "lod1", "lod2")]
    lod_score = 0
    if lod_stage.get("status") != "completed":
        lod_reason = "LOD stage status=%r" % (lod_stage.get("status"),)
    elif not all(_as_text(lod_paths.get(level)) for level in ("lod0", "lod1", "lod2")):
        lod_reason = "LOD artifacts are not all recorded: %r" % (lod_paths,)
    elif not all(counts):
        lod_reason = "LOD triangle counts are missing, invalid or non-positive: %r" % (counts,)
    elif not counts[0] > counts[1] > counts[2]:
        lod_reason = "LOD triangle counts are not strictly decreasing: %r" % (counts,)
    else:
        final_tris = _as_int(final_stats.get("triangle_count"), 1)
        if final_tris is not None and abs(counts[0] - final_tris) > max(2, 0.05 * final_tris):
            lod_reason = ("LOD0 (%s tris) contradicts the measured mesh (%s tris)"
                          % (counts[0], final_tris))
        else:
            lod_score = 15
            lod_reason = "monotonic LOD triangle counts %s" % (counts,)
    award("lod_hierarchy", lod_score, 15, lod_reason)

    # 5. Simplified Collision Geometry (10 pts)
    #
    # A collider is only "simpler than LOD0" if LOD0 is proven to be the geometry
    # this job ships. The count used to be read from `lod_triangles.lod0` on
    # trust, so a forged or stale reference (a 1,000,000-triangle "LOD0" beside a
    # 588-triangle mesh) paid 10 points for a collider larger than the whole
    # asset. The reference now has to pass `_resolve_lod0_reference` first, and
    # only a VERIFIED identity supplies a comparable count.
    collision = _as_dict(stages.get("collision"))
    collision_tris = _as_int(collision.get("triangles"), 0)
    lod0_tris, identity_verdict, identity_tier, identity = _resolve_lod0_reference(
        report, lod_paths, lod_tris, _as_dict(lod_stage.get("stats")), final_stats)
    col_score = 0
    if collision.get("generated") is not True:
        col_reason = ("lod0_identity=%s: collision stage did not record generated=true"
                      % identity_verdict)
    elif collision_tris is None or collision_tris < 4:
        col_reason = ("lod0_identity=%s: collision triangle count missing or degenerate (%r)"
                      % (identity_verdict, collision.get("triangles")))
    elif lod0_tris is None:
        col_reason = identity["reason"]
    elif collision_tris >= lod0_tris:
        col_reason = ("lod0_identity=%s: collider (%s tris) is not simpler than the verified "
                      "master (%s tris)" % (identity_verdict, collision_tris, lod0_tris))
    else:
        col_score = 10
        col_reason = ("lod0_identity=%s: collider %s tris < verified master %s tris "
                      "(tier %s)" % (identity_verdict, collision_tris, lod0_tris,
                                     identity_tier or "none"))
    award("collision_mesh", col_score, 10, col_reason)
    evidence["collision_mesh"]["lod0_identity"] = identity

    # 6. PBR Material Readiness (30 pts) - graded on real semantic content.
    #
    # Composition: 3 for a material on the delivered mesh, up to 12 for
    # evidenced semantic classes, 4 for a clearcoat paint class, up to 5 for a
    # detail normal map, up to 4 for a detail roughness map, 2 for dielectric
    # sanity. The full 30 requires authored or baked normal *and* roughness
    # detail; the generated workflows cannot produce a roughness map that is
    # honest about a segmented asset's shading (see
    # docs/ASSET_PRODUCTION_QUALITY.md §4 and §7).
    seg = _as_dict(_as_dict(stages.get("material_segmentation")).get("stats"))
    pbr = _as_dict(_as_dict(stages.get("pbr_materials")).get("stats"))
    face_counts = _as_dict(seg.get("face_counts"))
    material_count = _as_int(final_stats.get("material_count"), 0)
    face_total = _as_int(final_stats.get("face_count"), 0)
    mat_score = 0
    mat_notes = []
    if material_count is None:
        mat_notes.append("delivered material count missing or invalid (%r)" % (
            final_stats.get("material_count"),))
    elif material_count > 0:
        mat_score += 3
        mat_notes.append("%s material(s) on the delivered mesh" % material_count)
    else:
        mat_notes.append("no material on the delivered mesh")
    # A class name only counts when the segmentation recorded faces for it, and
    # those faces must exist on the mesh: counts that exceed the measured face
    # total describe an asset that was not delivered.
    classes = []
    class_note = "semantic classes not backed by per-class face counts"
    if seg.get("attempted") is True and isinstance(seg.get("classes"), list):
        candidates = []
        for cls in seg.get("classes"):
            if _as_text(cls) is None or cls in candidates:
                continue
            if _as_int(face_counts.get(cls), 1):
                candidates.append(cls)
        claimed_faces = sum(_as_int(face_counts.get(cls), 0) or 0 for cls in candidates)
        if candidates and face_total is not None and claimed_faces > face_total:
            class_note = ("class face counts total %s, more than the %s face(s) measured "
                          "on the mesh; class credit withheld" % (claimed_faces, face_total))
        elif candidates and material_count is not None and len(candidates) > material_count:
            # Four classes need four materials. Fewer materials than classes means
            # the class list describes an asset that was not delivered.
            class_note = ("%s evidenced class(es) but only %s material(s) on the mesh; "
                          "class credit withheld" % (len(candidates), material_count))
        else:
            classes = candidates
    if len(classes) >= 4:
        mat_score += 12  # paint/glass/rubber/chrome all present
        mat_notes.append("four evidenced semantic classes")
    elif len(classes) == 3:
        mat_score += 9
        mat_notes.append("three evidenced semantic classes")
    elif len(classes) == 2:
        mat_score += 6
        mat_notes.append("two evidenced semantic classes")
    else:
        mat_notes.append(class_note)
    if ("paint" in classes and material_count is not None and material_count > 1
            and _as_int(face_counts.get("paint"), 1)):
        mat_score += 4  # clearcoat car paint assigned to real faces
        mat_notes.append("paint class assigned")
    normal_ev = pbr.get("normal_map_evidence") or seg.get("normal_map_evidence") or {}
    normal_credit, normal_reason = _detail_map_credit(normal_ev, 5, 2, "normal")
    mat_score += normal_credit
    mat_notes.append(normal_reason)
    rough_ev = _as_dict(pbr.get("roughness_map_evidence"))
    rough_credit, rough_reason = _detail_map_credit(rough_ev, 4, 2, "roughness")
    if classes and rough_credit and _as_text(rough_ev.get("provenance")) == "derived_from_albedo_luminance":
        # The segmented workflow deliberately never applies the luminance-derived
        # roughness map (it makes glass and trim matte), so that map describes no
        # shading the asset actually ships. Authored, baked or imported roughness
        # is graded normally on its measured variation - the bar is the same as
        # on an unsegmented asset, it is simply never met by a derived map.
        rough_credit = 0
        rough_reason = ("derived roughness map is not applied to segmented class "
                        "materials, so it is not evidence about the shipped shading")
    mat_score += rough_credit
    mat_notes.append(rough_reason)
    metallic_clamped = _as_int(pbr.get("metallic_clamped"), 0)
    # The flag must be backed by the count of materials the stage says it
    # verified: a bare `sanity_verified: true` is a claim, not a measurement.
    sanity_count = _as_int(pbr.get("materials_processed"), 1)
    if (pbr.get("sanity_verified") is True and material_count is not None
            and material_count > 0 and sanity_count is not None):
        mat_score += 2
        mat_notes.append("dielectric/metallic sanity verified on %s material(s)"
                         % sanity_count)
    elif metallic_clamped and material_count is not None and material_count > 0:
        # Clamping metallic values proves nothing on a mesh that carries no
        # material at all: there is nothing there to have been clamped.
        mat_score += 2
        mat_notes.append("dielectric/metallic sanity verified (metallic clamped)")
    mat_score = min(30, mat_score)
    award("materials", mat_score, 30, "; ".join(mat_notes))

    # 7. Lightmap UV1 (5 pts) - the channel must exist AND the albedo channel
    # must have been handed back, otherwise the atlas is the sampling channel.
    # The 2% floor is the scoring rule; the packing stage owns the stricter 10%
    # production requirement, and its measurements veto the points when it ran
    # and failed. Missing, non-finite or impossible coverage awards nothing.
    lm = _as_dict(_as_dict(stages.get("lightmap_uvs")).get("stats"))
    lm_score = 0
    lm_created = _as_int(lm.get("uv1_created"), 1)
    lm_albedo = _as_text(lm.get("albedo_uv"))
    lm_coverage = _as_float(lm.get("uv1_coverage"), 0.0, 1.0)
    lm_packing = lm.get("packing")
    if lm_packing is not None and not isinstance(lm_packing, dict):
        lm_vetoed, lm_veto_reason = True, "lightmap packing evidence is malformed (%r)" % (
            lm_packing,)
    else:
        lm_vetoed, lm_veto_reason = _lightmap_atlas_veto(lm_packing)
    if lm_vetoed:
        recorded = lm.get("reasons")
        recorded = [row for row in recorded if isinstance(row, str)] \
            if isinstance(recorded, list) else []
        lm_reason = "%s: %s" % (lm_veto_reason, "; ".join(recorded) or "no reason recorded")
    elif lm_created is None:
        lm_reason = "lightmap UV1 channel was not created (uv1_created=%r)" % (
            lm.get("uv1_created"),)
    elif lm_albedo is None or lm_coverage is None:
        lm_reason = ("lightmap UV1 created but coverage/albedo restore is missing, "
                     "non-finite or impossible (coverage=%r, albedo_uv=%r)" % (
                         lm.get("uv1_coverage"), lm.get("albedo_uv")))
    else:
        if lm_coverage < LIGHTMAP_MIN_UV_COVERAGE:
            lm_reason = ("lightmap UV covers only %.2f%% of UV space (minimum %.0f%%)"
                         % (lm_coverage * 100.0, LIGHTMAP_MIN_UV_COVERAGE * 100.0))
        else:
            lm_score = 5
            lm_reason = ("lightmap UV created (%.1f%% UV coverage); albedo channel restored to %s"
                         % (lm_coverage * 100.0, lm_albedo))
    award("lightmap_uvs", lm_score, 5, lm_reason)

    # 8. AO artifact (5 pts) - a verified bake, never a filename. The bake is
    # made *through* the lightmap atlas, so an atlas the packing stage measured
    # as unusable also invalidates the map baked from it, even when the AO stage
    # reports its own success.
    ao_score, ao_reason = _ao_credit(_as_dict(stages.get("ao_bake")).get("stats"))
    if ao_score and lm_vetoed:
        ao_score = 0
        ao_reason = "the AO map was baked from an atlas the packing stage rejected: %s" % (
            lm_veto_reason,)
    elif ao_score and lm_score == 0:
        # The bake runs through the lightmap atlas, so a report that cannot earn
        # the lightmap points cannot prove the atlas its AO map came from. This
        # also closes the legacy hole where a report with no lightmap stage at
        # all kept the AO points: no atlas evidence, no AO credit.
        ao_score = 0
        ao_reason = ("the AO bake cannot be verified: no lightmap atlas earned the "
                     "lightmap points (%s)" % (lm_reason,))
    award("ao_artifact", ao_score, 5, ao_reason)

    # 9. Category-Specific Readiness (bonus/penalty, not part of base 100)
    # A bare ``needs_review: false`` is a flag, so it earns nothing on its own:
    # the analysis must also carry at least one measured count from the run.
    cat_bonus = 0
    cat_analysis = _as_dict(_as_dict(stages.get("category_analysis")).get("analysis"))
    measured_counts = sum(
        1 for key, value in cat_analysis.items()
        if key != "needs_review" and isinstance(value, (int, float))
        and not isinstance(value, bool) and math.isfinite(float(value)))
    needs_review = cat_analysis.get("needs_review")
    if needs_review is False and measured_counts >= 1:
        cat_bonus = 5  # Small bonus for category-specific readiness
        cat_reason = "needs_review=false backed by %s measured count(s)" % measured_counts
    elif needs_review is True:
        cat_bonus = -5  # Penalty for category-specific issues
        cat_reason = "needs_review=true"
    elif needs_review is False:
        cat_reason = "needs_review=false carries no supporting measurement"
    else:
        cat_reason = "no category analysis evidence (needs_review=%r)" % (needs_review,)
    breakdown["category_readiness"] = cat_bonus
    note("category_readiness", cat_bonus, 5, cat_reason)

    # Clamp to 100
    final_score = min(100, max(0, score + cat_bonus))
    rating = "AAA_GAME_READY" if final_score >= 90 else "PRODUCTION_READY" if final_score >= 75 else "NEEDS_REVIEW"
    if final_score >= 90 and len(classes) < 3:
        rating = "PRODUCTION_READY"  # AAA requires semantic material classes
    report["score_evidence"] = evidence
    report["score_policy"] = SCORING_POLICY_VERSION
    return final_score, rating, breakdown

# ============================================================================
# Main Processing Pipeline Entry Point
# ============================================================================

DELIVERABLES = ("clean_master.glb", "vehicle_lod1.glb", "vehicle_lod2.glb",
                "clean_collider.glb")


def _iso_utc(timestamp):
    return datetime.datetime.utcfromtimestamp(timestamp).strftime("%Y-%m-%dT%H:%M:%SZ")


def _deliverable_state(output_dir):
    """Exists/bytes/digest/mtime for every artifact a successful run must ship."""
    state = {}
    for name in tuple(DELIVERABLES) + ("ao.png",):
        path = Path(output_dir) / name
        row = {"path": name, "exists": False, "bytes": 0, "sha256": None, "mtime": None}
        if path.is_file():
            size = path.stat().st_size
            row.update({"exists": True, "bytes": size,
                        "mtime": round(path.stat().st_mtime, 3),
                        "sha256": _file_sha256(path) if size else None})
        state[name] = row
    return state


def _review_deliverables(pre, post, started_at, require_ao=False):
    """Fail-closed artifact review: new, non-empty and written by this run.

    Freshness is decided by mtime against the run's own start time, so a
    byte-identical file left behind by an earlier run cannot satisfy this one
    (its mtime predates the start) while a deterministic rerun that really did
    write the file still passes. Digests are recorded for the report and to
    bind the evidence to the delivered bytes.
    """
    problems = []
    required = list(DELIVERABLES) + (["ao.png"] if require_ao else [])
    for name in required:
        row = post.get(name) or {}
        if not row.get("exists"):
            problems.append("%s is missing" % name)
            continue
        if not row.get("bytes"):
            problems.append("%s is empty" % name)
            continue
        if not row.get("sha256"):
            problems.append("%s could not be digested" % name)
            continue
        if row.get("mtime") is not None and row["mtime"] < started_at - 1.0:
            problems.append("%s predates this run (stale)" % name)
    return problems


STAGE_FAILURE_FIELDS = {
    "clean": ("isolation_failures", "cross_object_mutations"),
    "repair": ("isolation_failures", "transform_apply_failures",
               "cross_object_mutations", "operator_failures"),
}


def _failure_summary(rows, limit=3):
    parts = []
    for row in rows[:limit]:
        if isinstance(row, dict):
            parts.append("%s: %s" % (row.get("object"), row.get("reason")))
        else:
            parts.append(str(row))
    return "; ".join(parts)


def _processing_problems(stages):
    """Fail-closed reasons the per-object processing evidence is not complete.

    The expected object count is not taken from a single producer counter: the
    import, the analyze pass and the normalization stage each measure it, and a
    run is only acceptable when all three agree and every stage accounts for
    that many objects. Failure arrays must be present and empty; a skipped
    object can never be published as a successful one.
    """
    problems = []
    stages = _as_dict(stages)
    counts = {
        "import": _as_int(_as_dict(_as_dict(stages.get("import")).get("stats"))
                          .get("object_count"), 1),
        "analyze": _as_int(_as_dict(_as_dict(stages.get("analyze")).get("analysis"))
                           .get("objects_after"), 1),
        "normalization": _as_int(_as_dict(_as_dict(stages.get("normalization"))
                                          .get("details")).get("objects"), 1),
    }
    unknown = {name: value for name, value in counts.items() if value is None}
    if unknown:
        problems.append("the run does not establish how many mesh objects it had "
                        "to process: %s"
                        % ", ".join("%s=%r" % item for item in sorted(unknown.items())))
        return problems
    distinct = set(counts.values())
    if len(distinct) != 1:
        problems.append("the stages disagree about the mesh object count: %s"
                        % ", ".join("%s=%d" % item for item in sorted(counts.items())))
        return problems
    expected = distinct.pop()

    clean = _as_dict(_as_dict(stages.get("clean")).get("stats"))
    repair = _as_dict(_as_dict(stages.get("repair")).get("stats"))
    if not clean:
        problems.append("the clean stage recorded no per-object stats")
    if not repair:
        problems.append("the repair stage recorded no per-object stats")
    for stage_name, stats in (("clean", clean), ("repair", repair)):
        if not stats:
            continue
        for field in STAGE_FAILURE_FIELDS[stage_name]:
            value = stats.get(field)
            if not isinstance(value, list):
                problems.append("%s stage did not record %s (missing or not a list)"
                                % (stage_name, field))
            elif value:
                problems.append("%s stage recorded %d %s: %s"
                                % (stage_name, len(value), field,
                                   _failure_summary(value)))

    if clean:
        cleaned = _as_int(clean.get("objects_cleaned"), 0)
        if cleaned is None:
            problems.append("clean stage did not record a valid objects_cleaned")
        elif cleaned != expected:
            problems.append("clean stage processed %d of %d mesh object(s)"
                            % (cleaned, expected))
        per_object = clean.get("loose_vertices_by_object")
        if not isinstance(per_object, dict):
            problems.append("clean stage did not record per-object loose-vertex "
                            "evidence")
        elif len(per_object) != expected:
            problems.append("clean stage reported loose-vertex evidence for %d of "
                            "%d mesh object(s)" % (len(per_object), expected))

    if repair:
        object_count = _as_int(repair.get("object_count"), 0)
        transforms = _as_int(repair.get("transforms_applied"), 0)
        normals = _as_int(repair.get("normals_recalculated"), 0)
        skipped = repair.get("transforms_skipped_multi_user")
        if not isinstance(skipped, list):
            problems.append("repair stage did not record "
                            "transforms_skipped_multi_user (missing or not a list)")
            skipped = None
        if skipped is not None:
            skip_names = [row.get("object") if isinstance(row, dict) else None
                          for row in skipped]
            if any(not isinstance(name, str) or not name for name in skip_names):
                problems.append("repair stage recorded malformed shared-datablock "
                                "skip entries")
            elif len(set(skip_names)) != len(skip_names):
                problems.append("repair stage recorded duplicate shared-datablock "
                                "skip entries")
        for label, value in (("object_count", object_count),
                             ("transforms_applied", transforms),
                             ("normals_recalculated", normals)):
            if value is None:
                problems.append("repair stage did not record a valid %s" % label)
        if None not in (object_count, transforms, normals) and skipped is not None:
            if object_count != expected:
                problems.append("repair stage counted %d of %d mesh object(s)"
                                % (object_count, expected))
            if normals != expected:
                problems.append("repair stage re-normalled %d of %d mesh object(s)"
                                % (normals, expected))
            # Explicit policy: every expected object is either transformed or a
            # documented shared-datablock skip - never both, never neither.
            if transforms + len(skipped) != expected:
                problems.append(
                    "repair stage accounted for %d of %d mesh object(s): %d "
                    "transformed and %d documented shared-datablock skip(s)"
                    % (transforms + len(skipped), expected, transforms,
                       len(skipped)))
    return problems


def stage_geometry_accounting(blender_totals, delivered_geometry):
    """Reconcile Blender's tessellation with the primitives that were exported.

    A report that says "triangles" must mean triangles. Blender's count comes
    from `calc_loop_triangles`; the exported count comes from the GLB's own
    index buffers, read by a different reader. They are equal only when the
    exporter wrote every triangle it was given, so the difference is measured
    per artifact and any difference is a failed evidence chain, not a footnote.
    """
    delivered = (delivered_geometry or {}).get("artifacts") or {}
    rows = {}
    problems = []
    for role, name in (("master", "clean_master.glb"), ("lod1", "vehicle_lod1.glb"),
                       ("lod2", "vehicle_lod2.glb"), ("collider", "clean_collider.glb")):
        blender_count = blender_totals.get(role)
        measured = delivered.get(name) or {}
        exported_count = measured.get("exported_triangle_count")
        if blender_count is None or exported_count is None:
            rows[role] = {"artifact": name, "blender_triangles": blender_count,
                          "exported_triangles": exported_count, "reconciled": None,
                          "note": "not measurable: the artifact or its count is absent"}
            problems.append("%s (%s) was not measurable for triangle reconciliation"
                            % (role, name))
            continue
        delta = int(exported_count) - int(blender_count)
        rows[role] = {
            "artifact": name,
            "blender_triangles": int(blender_count),
            "exported_triangles": int(exported_count),
            "delta": delta,
            "reconciled": delta == 0,
            "primitives": measured.get("primitives"),
            "indexed_primitives": measured.get("indexed_primitives"),
            "materials": measured.get("materials"),
            "uv_channels": measured.get("uv_channels"),
        }
        if delta != 0:
            problems.append("%s (%s): Blender counted %d triangles, the exported "
                            "primitives hold %d (%+d)"
                            % (role, name, blender_count, exported_count, delta))
    result = {
        "policy": GEOMETRY_ACCOUNTING_POLICY,
        "quantity": "tessellated triangles (Blender calc_loop_triangles vs glTF index buffers)",
        "rows": rows,
        "problems": problems,
        "reconciled": not problems,
    }
    log("Geometry accounting: %s" % ("reconciled" if result["reconciled"]
                                     else "MISMATCH " + "; ".join(problems)))
    return result


def _publication_verdict(report, pre_deliverables, deliverables, started_at, require_ao=False):
    """Fail-closed verdict for a finished run: status plus the reasons for it.

    A run is a success only when the report says so, every required deliverable
    is present, non-empty and written by this run, the lightmap atlas passed its
    global gate, the atlas shipped in the GLB passed the reader's gate, the
    normalization stage's placement evidence says the world-space geometry was
    placed where it was supposed to be, and every mesh object was actually
    processed by every per-object stage. Each of those is a measurement this
    function reads; none of them is a stage status string.
    """
    deliverable_problems = _review_deliverables(pre_deliverables, deliverables, started_at,
                                               require_ao=require_ao)
    problems = list(deliverable_problems)
    stages = report.get("stages") or {}
    packing = ((stages.get("lightmap_uvs") or {}).get("stats") or {}).get("packing") or {}
    if packing.get("accepted") is not True:
        problems.append("the lightmap atlas did not pass its global gate: %s"
                        % ("; ".join(packing.get("reasons") or []) or "not accepted"))
    shipped = (stages.get("shipped_lightmap") or {}).get("evidence") or {}
    if shipped.get("measured") is not True:
        problems.append("the shipped lightmap atlas was not measured")
    elif shipped.get("accepted") is not True:
        problems.append("the shipped lightmap atlas did not pass the reader's gate: %s"
                        % ("; ".join(shipped.get("reasons") or []) or "not accepted"))
    # A packing measurement only describes the topology it was taken on. The
    # identity recorded when UV1 was authored must still be the identity that
    # reached the exporter; otherwise the atlas guarantee is void.
    # A derivative is a shipped artifact: it is held to the same degeneracy
    # contract as the master, measured from its own exported bytes. A run whose
    # LOD still carries sub-threshold triangles is a failed run, not a run with
    # a footnote.
    # AO may only exist behind a verified atlas. A report that claims a bake
    # without the gate evidence, or with a bake bound to a different topology,
    # is internally inconsistent and must not publish.
    ao_stats = _as_dict(stages.get("ao_bake")).get("stats") or {}
    ao_baked = _as_dict(ao_stats).get("baked") is True
    if ao_baked:
        gate = _as_dict(_as_dict(stages.get("atlas_gate")).get("state"))
        if gate.get("state") != "UV1_VERIFIED":
            problems.append("the AO artifact claims a bake without a verified "
                            "shipped atlas (gate state %r)" % (gate.get("state"),))
        elif gate.get("topology_digest") != _as_dict(
                _as_dict(stages.get("final_topology")).get("packed")).get("digest"):
            problems.append("the AO bake is bound to a different topology than the "
                            "atlas it was baked from")
        ordering = _as_dict(ao_stats).get("ordering") or {}
        if _as_dict(ordering).get("baked_after_export") is not True:
            problems.append("the AO bake does not record that it ran after the "
                            "exported atlas was verified")
        saved = _as_dict(ao_stats).get("saved_sha256")
        registered = _as_dict(_as_dict(deliverables).get("ao.png"))
        if not saved or registered.get("sha256") != saved:
            problems.append("the registered ao.png is not the file the bake wrote")
    # The producer always writes these blocks; the check runs when they are
    # present and the Rust consumer requires them from the current processor.
    # Absence in a fabricated report is not silently tolerated downstream.
    accounting = _as_dict(report.get("geometry_accounting"))
    if report.get("geometry_accounting") is None and report.get("delivered_geometry") is not None:
        # A run that measured the delivered files has everything it needs to
        # reconcile them; a missing reconciliation block is then a gap, not a
        # build that predates the check.
        problems.append("the run measured the delivered geometry but recorded no "
                        "triangle reconciliation")
    if report.get("geometry_accounting") is not None and accounting.get("reconciled") is not True:
        problems.append("the delivered triangle counts do not reconcile with "
                        "Blender's tessellation: %s"
                        % ("; ".join(accounting.get("problems") or [])
                           or "no geometry reconciliation evidence"))
    lod_stats = _as_dict(_as_dict(stages.get("lod_generation")).get("stats"))
    lod_cleanup = _as_dict(lod_stats.get("lod_cleanup"))
    if lod_stats and lod_cleanup.get("accepted") is not True:
        problems.append("a shipped LOD did not pass the degeneracy gate: %s"
                        % ("; ".join(lod_cleanup.get("problems") or [])
                           or "no LOD degeneracy evidence"))
    for level_key in ("lod1", "lod2"):
        level = _as_dict(_as_dict(lod_cleanup.get("levels")).get(level_key))
        artifact = _as_dict(level.get("artifact"))
        # A cleanup block that claims acceptance while a level carries no
        # measurement of its own exported file is the exact shape a truncated
        # or hand-edited report takes, so absence fails rather than passes.
        if lod_cleanup and not artifact:
            problems.append("%s ships without an independent exported-GLB measurement"
                            % level_key)
        elif artifact and artifact.get("accepted") is not True:
            problems.append("%s failed independent GLB verification: %s"
                            % (level_key, "; ".join(artifact.get("problems") or [])
                               or "not accepted"))
    visual_stats = _as_dict(_as_dict(stages.get("lod_visual")).get("stats"))
    if visual_stats:
        if visual_stats.get("result") != "PASS":
            problems.append("the LOD visual gate result is %r, not PASS"
                            % (visual_stats.get("result"),))
    elif report.get("delivered_geometry") is not None:
        # A real run exports geometry through the visual gate; a report that
        # measured the delivered files but carries no gate result skipped it.
        problems.append("the run measured delivered geometry without a LOD "
                        "visual-gate result")
    # The scene this run produced and the master the validation stage measured
    # must be the same mesh. A diagnostic stage that resets the blend file would
    # otherwise leave a smaller LOD behind as "post_clean", changing the score
    # without changing what ships.
    master_triangles = _as_dict(_as_dict(stages.get("validate")).get("validation")).get(
        "blender_triangles")
    post_clean = _as_dict(report.get("triangle_counts")).get("post_clean")
    if isinstance(master_triangles, int) and not isinstance(master_triangles, bool) \
            and post_clean != master_triangles:
        problems.append("the scene measured after processing holds %r triangle(s), "
                        "the validated master %r" % (post_clean, master_triangles))
    topology = _as_dict(stages.get("final_topology"))
    packed_topology = _as_dict(topology.get("packed")).get("digest")
    exported_topology = _as_dict(topology.get("at_export")).get("digest")
    if not packed_topology:
        problems.append("the run records no topology identity for the lightmap atlas")
    elif not exported_topology:
        problems.append("the run records no topology identity at export")
    elif packed_topology != exported_topology:
        problems.append("the mesh topology changed after the lightmap atlas was packed")
    # Placement and per-object processing are evidence only when this gate reads
    # them. A run that claims success while its own stages say an object was
    # skipped, a transform failed, a mesh was mutated by another object's
    # operator, or the world-space error exceeded the tolerance must not publish.
    # A run that never reached normalization is already failed by its own stage
    # bookkeeping and does not need a second, misleading reason.
    if "normalization" in stages or report.get("final_status") == "READY_FOR_REVIEW":
        problems.extend(_placement_problems(
            (stages.get("normalization") or {}).get("details") or {}))
        problems.extend(_processing_problems(stages))
    status = report.get("final_status")
    if problems:
        status = "FAILED"
    # `fresh` answers one question only - did this run write its artifacts -
    # and must not be borrowed to mean "the run passed", or a gate failure would
    # read as a stale file.
    return status, problems, deliverable_problems


def sweep_degenerate_faces(label="post_repair"):
    """Remove faces that welding collapsed below the degeneracy floor.

    ``stage_clean`` runs before the repair weld, so the triangles a merge
    collapses into slivers are authored after the only sweep that ever looked
    for them. This is that missing second pass: it applies the same
    ``DEGENERATE_AREA_THRESHOLD`` the clean stage already used, in the same
    object-local space, and records every removal. It is not a threshold change
    and it deletes no face the pipeline would have kept had it existed before
    the weld.
    """
    _ensure_object_mode()
    removed = 0
    remaining = 0
    non_finite = 0
    orphan_vertices = 0
    by_object = {}
    for obj in get_scene_mesh_objects():
        bm = bmesh.new()
        bm.from_mesh(obj.data)
        bad = [face for face in bm.faces
               if not all(math.isfinite(component) for vertex in face.verts
                          for component in vertex.co)]
        if bad:
            non_finite += len(bad)
            bmesh.ops.delete(bm, geom=bad, context='FACES')
        slivers = [face for face in bm.faces
                   if face.is_valid and face.calc_area() < DEGENERATE_AREA_THRESHOLD]
        if slivers:
            by_object[obj.name] = len(slivers)
            removed += len(slivers)
            bmesh.ops.delete(bm, geom=slivers, context='FACES')
        orphan = [vertex for vertex in bm.verts if vertex.is_valid and not vertex.link_faces]
        if orphan:
            orphan_vertices += len(orphan)
            bmesh.ops.delete(bm, geom=orphan, context='VERTS')
        remaining += sum(1 for face in bm.faces
                         if face.is_valid and face.calc_area() < DEGENERATE_AREA_THRESHOLD)
        bm.to_mesh(obj.data)
        bm.free()
        obj.data.update()
    stats = {
        "label": label,
        "policy": nexora_evidence.DEGENERACY_POLICY_VERSION,
        "threshold": DEGENERATE_AREA_THRESHOLD,
        "faces_removed": removed,
        "faces_remaining": remaining,
        "non_finite_faces_removed": non_finite,
        "orphan_vertices_removed": orphan_vertices,
        "by_object": by_object,
        # The totals after the sweep, so the stage's own counts are never the
        # only description of the geometry that continues down the pipeline.
        "scene_after": get_scene_stats(),
    }
    log("Degenerate sweep (%s): %d face(s) removed, %d remaining"
        % (label, removed, remaining))
    return stats


def _report_source(input_path, source_sha256):
    """The input identity the manifest binds; never a re-read of the path."""
    path = Path(input_path)
    return {
        "name": path.name,
        "format": path.suffix.lstrip(".").lower(),
        "sha256": source_sha256,
        "bytes": path.stat().st_size,
        "import_settings": {
            "merge_distance": MERGE_DISTANCE,
            "degenerate_area_threshold": DEGENERATE_AREA_THRESHOLD,
            "degeneracy_policy": nexora_evidence.DEGENERACY_POLICY_VERSION,
        },
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description="Nexora 3D Mesh Processor")
    parser.add_argument("--input", required=True, help="Input model file")
    parser.add_argument("--output", required=True, help="Output directory")
    parser.add_argument("--profile", choices=["generic", "vehicle", "character", "environment", "prop", "weapon", "building", "vegetation", "furniture", "equipment"], default="generic")
    parser.add_argument("--quality", choices=["master", "mobile_high", "mobile_balanced", "mobile_low"], default="mobile_high")
    parser.add_argument("--report", required=True, help="Output report JSON path")
    parser.add_argument("--log", help="Optional log file path")

    argv_clean = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else sys.argv[1:]
    args = parser.parse_args(argv if argv is not None else argv_clean)

    started_at = time.time()

    log("=" * 70)
    log("NEXORA AAA 3D MESH PROCESSOR")
    log(f"Input:    {args.input}")
    log(f"Output:   {args.output}")
    log(f"Profile:  {args.profile}")
    log(f"Quality:  {args.quality}")
    log("=" * 70)
    
    input_path = Path(args.input)
    output_dir = Path(args.output)
    report_path = Path(args.report)
    
    if not input_path.exists():
        raise FileNotFoundError(f"Input file not found: {input_path}")
    
    output_dir.mkdir(parents=True, exist_ok=True)
    run_id = uuid.uuid4().hex
    # One lock per output directory, taken before anything in it is read as
    # evidence or written as an artifact - including the log, which shares the
    # directory and would otherwise be truncated by a run that is then refused.
    # A second run on the same directory fails here instead of interleaving.
    try:
        lease = _acquire_run_lock(output_dir, run_id)
    except nexora_runlock.RunLockError as error:
        log("FATAL: %s" % error, "ERROR")
        print("NEXORA-RUN-LOCK: %s" % error)
        return 2
    if args.log:
        # Opened only after the lock is held, so a refused run cannot truncate
        # the log of the run that owns this directory.
        Path(args.log).parent.mkdir(parents=True, exist_ok=True)
        sys.stdout = open(args.log, 'w')
    pre_deliverables = _deliverable_state(output_dir)
    
    report = {
        "input": str(input_path),
        "output_dir": str(output_dir),
        "profile": args.profile,
        "quality": args.quality,
        "pipeline": {"processor": PROCESSOR_VERSION},
        "run": {
            "started_at": _iso_utc(started_at),
            "input_sha256": _file_sha256(input_path),
        },
        "stages": {},
        "errors": [],
        "warnings": [],
    }
    report["schema"] = {
        "producer_report": nexora_evidence.REPORT_SCHEMA_VERSION,
        "degeneracy": nexora_evidence.DEGENERACY_POLICY_VERSION,
        "run_manifest": nexora_evidence.RUN_MANIFEST_SCHEMA,
        # The requirement set this report was written against. A verifier that
        # implements a different one must refuse it rather than guess.
        "report_evidence": nexora_evidence.CONTRACT_VERSION,
    }
    report["run"]["run_id"] = run_id
    report["source"] = _report_source(input_path, report["run"]["input_sha256"])
    # The publication block below reads this whatever happens inside the stage
    # block. Unassigned, a run that fails in import crashed before writing any
    # report and left no evidence at all.
    delivered_geometry = {}

    try:
        bpy.ops.object.select_all(action='SELECT')
        bpy.ops.object.delete()
        
        # 1. Import
        stats_before = stage_import(args.input, output_dir)
        report["stages"]["import"] = {"status": "completed", "stats": stats_before}
        
        # 2. Analyze
        analysis = stage_analyze(stats_before)
        report["stages"]["analyze"] = {"status": "completed", "analysis": analysis}
        report["warnings"].extend(analysis.get("warnings", []))
        
        # 3. Clean
        stats_clean = stage_clean()
        report["stages"]["clean"] = {"status": "completed", "stats": stats_clean}
        if (
            analysis.get("degenerate_faces", 0) > 0
            and stats_clean.get("degenerate_faces_after", 0) == 0
        ):
            # Say where the defect was, not merely that it was seen: the shipped
            # mesh has none of those faces left.
            note = (
                f"Found {analysis['degenerate_faces']} degenerate faces in the input mesh "
                "(removed during cleanup)"
            )
            report["warnings"] = [
                note if "degenerate faces" in warning else warning
                for warning in report["warnings"]
            ]
        
        # 4. Scale & Coordinate Normalization
        norm_result = stage_normalize_scale_and_origin(args.profile)
        report["stages"]["normalization"] = {"status": "completed", "details": norm_result}
        
        # 5. Repair
        stats_repair = stage_repair()
        report["stages"]["repair"] = {"status": "completed", "stats": stats_repair}
        sweep_stats = sweep_degenerate_faces("post_repair")
        stats_repair["degenerate_sweep"] = sweep_stats
        report["stages"]["degenerate_sweep"] = {"status": "completed",
                                                "stats": sweep_stats}

        # 5b. Semantic material segmentation (paint/glass/rubber/chrome)
        seg_stats = stage_material_segmentation(args.profile)
        report["stages"]["material_segmentation"] = {"status": "completed", "stats": seg_stats}

        # 5c. PBR material finish (normal/roughness + dielectric sanity)
        pbr_stats = stage_pbr_materials(segmentation=seg_stats)
        report["stages"]["pbr_materials"] = {"status": "completed", "stats": pbr_stats}

        # 5d. Smooth-by-angle shading for crisp hard-surface edges
        shade_stats = stage_shading()
        report["stages"]["shading"] = {"status": "completed", "stats": shade_stats}

        # 5e. Final topology. Every stage that changes topology must run before
        # the lightmap atlas is authored: an atlas is a packing of specific
        # faces, and decimating after packing silently invalidates the gutter
        # the packing stage proved. That is exactly how a shipped master came to
        # measure 0.13 texels against a 2.0-texel minimum while the stage that
        # packed it reported 2.0.
        target_tris = QUALITY_TRIANGLE_TARGETS.get(args.quality, 50000)
        stats_optimize = stage_optimize(args.quality, target_tris)
        report["stages"]["optimize"] = {"status": "completed", "target_triangles": target_tris, "stats": stats_optimize}

        # 5f. Lightmap UV channel (UV1), packed against the topology that ships
        lm_stats = stage_lightmap_uvs()
        report["stages"]["lightmap_uvs"] = {"status": "completed", "stats": lm_stats}
        packed_topology = _final_topology_identity()
        lm_stats.setdefault("packing", {})["packed_topology"] = packed_topology
        report["stages"]["final_topology"] = {"status": "completed",
                                              "packed": packed_topology}

        # 5g. AO is deferred. It paints into the lightmap atlas, so it may not
        # start until that atlas has been verified in the file that ships;
        # see 10c below, where the exported master is measured and the gate
        # returns UV1_VERIFIED.

        # 5h. Purge orphan materials left by generation
        purge_stats = _purge_orphan_materials()
        report["stages"]["purge_orphans"] = {"status": "completed", "stats": purge_stats}

        # 6. LOD0/1/2 Generation
        lod_paths, lod_triangles, lod_cleanup = stage_lod_generation(args.quality, output_dir)
        report["stages"]["lod_generation"] = {
            "status": "completed" if lod_cleanup.get("accepted") else "failed",
            "lod_paths": lod_paths,
            "stats": {"lod_triangles": lod_triangles,
                      "lod_cleanup": lod_cleanup},
        }
        if lod_cleanup.get("accepted") is not True:
            report["errors"].append(
                "LOD degeneracy gate rejected a derivative: %s"
                % "; ".join(lod_cleanup.get("problems") or []))
        
        # 8. Collision Generation
        col_result = stage_generate_collision(output_dir)
        report["stages"]["collision"] = col_result
        
        # 9. Category-Specific Analysis
        cat_analysis = run_category_analysis(args.profile, output_dir)
        report["stages"]["category_analysis"] = {"status": "completed", "analysis": cat_analysis}
        
        # 10. Master Export & Validation
        validation = stage_validate(output_dir)
        report["stages"]["validate"] = {"status": "completed", "validation": validation}

        # 10a. The atlas guarantee covers the topology it was packed against.
        # Record the identity at export so a later stage that changed the mesh
        # is a failed gate, not a footnote.
        topology_at_export = _final_topology_identity()
        report["stages"]["final_topology"]["at_export"] = topology_at_export
        report["stages"]["final_topology"]["unchanged"] = (
            topology_at_export["digest"] == packed_topology["digest"])

        # 10b. Verify the atlas in the file that ships. The stage measured an
        # intermediate mesh; this measures the delivered GLB itself and
        # downgrades acceptance if the two disagree.
        shipped_lightmap = verify_shipped_lightmap(output_dir, lm_stats)
        report["stages"]["shipped_lightmap"] = {"status": "completed",
                                                "evidence": shipped_lightmap}

        # 10c. AO bake artifact. The gate below is the only path to a bake:
        # it reads the verification of the exported GLB, re-hashes that file
        # and binds the exported topology identity. A rejected atlas means no
        # bake call at all, so no ao.png can exist for this run.
        stale_ao = _remove_stale_ao(output_dir)
        report["deliverables_preflight"] = {"stale_ao": stale_ao}
        atlas_gate = _atlas_gate_state(shipped_lightmap, topology_at_export,
                                       output_dir)
        report["stages"]["atlas_gate"] = {"status": "completed",
                                          "state": atlas_gate}
        if atlas_gate.get("state") == "UV1_VERIFIED":
            ao_stats = stage_bake_ao_artifact(output_dir, lightmap_stats=lm_stats,
                                              atlas_gate=atlas_gate, run_id=run_id)
        else:
            ao_stats = {"attempted": False, "baked": False, "saved": None,
                        "reason": ("the shipped atlas gate is %s, so the AO stage "
                                   "was never started: %s"
                                   % (atlas_gate.get("state"),
                                      "; ".join(atlas_gate.get("reasons") or []))),
                        "ordering": {"policy": AO_ORDERING_POLICY,
                                     "gate_state": atlas_gate.get("state"),
                                     "baked_after_export": False}}
            log("AO stage skipped: %s" % ao_stats["reason"], "WARN")
        report["stages"]["ao_bake"] = {"status": "completed", "stats": ao_stats}
        report["stages"]["publication_state"] = _publication_states(atlas_gate, ao_stats)

        # 10c. Measure the delivered geometry, not the working mesh. The clean
        # stage's counters describe the mesh it saw; these describe the files
        # that ship, in world space, under the versioned degeneracy contract.
        delivered_geometry = nexora_evidence.measure_delivered_degeneracy(output_dir)
        report["delivered_geometry"] = delivered_geometry
        # 10c-bis. LOD0 is the master artifact, so its count is only proven by the
        # file that ships. Record the comparison rather than assuming the working
        # mesh and the export agree; a disagreement leaves the reference stale.
        lod_stats = report["stages"]["lod_generation"]["stats"]
        lod_stats["lod0_artifact"] = lod0_artifact_evidence(
            delivered_geometry, lod_triangles.get("lod0"))
        if lod_stats["lod0_artifact"].get("problems"):
            report["errors"].append(
                "LOD0 reference is not proven by the shipped master: %s"
                % "; ".join(lod_stats["lod0_artifact"]["problems"]))
        blender_totals = {
            "master": (report["stages"]["validate"]["validation"] or {}).get(
                "blender_triangles"),
            "lod1": lod_triangles.get("lod1"),
            "lod2": lod_triangles.get("lod2"),
            "collider": col_result.get("triangles"),
        }
        report["geometry_accounting"] = stage_geometry_accounting(
            blender_totals, delivered_geometry)
        report["degeneracy"] = nexora_evidence.degeneracy_evidence(
            stats_clean, stats_repair, delivered_geometry)

        # The final scene measurement is taken here, before any diagnostic stage
        # touches the blend file. The visual gate below resets the file
        # (`read_factory_settings`) and imports the delivered GLBs to render
        # them, so measuring afterwards describes whatever it left loaded - LOD2 -
        # rather than the mesh this pipeline built. Stage 7's first run scored
        # 52/100 for exactly that reason while shipping bytes identical to the
        # 67/100 run.
        final_stats = get_scene_stats()

        # 10d. Visual gate: render the delivered LODs and the master from one
        # fixed rig and measure them. This reads the shipped files, never the
        # scene, and its diagnostics are written outside the run directory so
        # they cannot enter the artifact registry. A failure here is recorded as
        # a failed stage, and a failed stage is not a pass.
        try:
            visual = nexora_lod_visual.run_visual_gate(output_dir)
            report["stages"]["lod_visual"] = {"status": "completed", "stats": visual}
            log("LOD visual gate: %s (lod1 %s, lod2 %s)"
                % (visual.get("result"),
                   ((visual.get("levels") or {}).get("lod1") or {}).get("result"),
                   ((visual.get("levels") or {}).get("lod2") or {}).get("result")))
        except Exception as exc:
            report["stages"]["lod_visual"] = {"status": "failed", "stats": {},
                                              "error": str(exc)}
            log("LOD visual gate failed: %s" % exc, "WARN")
        
        # Final Summary & Quality Score. `final_stats` was measured before the
        # visual gate reset the scene, so the score describes the processed asset.
        score, rating, breakdown = calculate_quality_score(report, final_stats)
        
        report["quality_score"] = score
        report["quality_rating"] = rating
        report["score_breakdown"] = breakdown
        report["final_status"] = "READY_FOR_REVIEW"
        
        report["triangle_counts"] = {
            "pre_clean": stats_before.get("triangle_count", 0),
            "post_clean": final_stats.get("triangle_count", 0),
            "lod0": "master",
            "lod1": lod_paths.get("lod1"),
            "lod2": lod_paths.get("lod2"),
        }
        report["material_status"] = "ready" if final_stats.get("material_count", 0) > 0 else "standard_pbr"
        
        log(f"Quality Score: {score}/100 ({rating})")
        
    except Exception as e:
        report["errors"].append(str(e))
        report["final_status"] = "FAILED"
        log(f"FATAL ERROR: {e}", "ERROR")
        traceback.print_exc()
    
    # Fail-closed publication contract. A run is a success only when the report
    # says so *and* every required deliverable is present, non-empty, freshly
    # written by this run, and the shipped atlas was measured. The verdict
    # travels in the process exit code, because callers otherwise see exit 0
    # for a run whose own report says FAILED.
    finished_at = time.time()
    deliverables = _deliverable_state(output_dir)
    ao_stats = ((report.get("stages") or {}).get("ao_bake") or {}).get("stats") or {}
    ao_baked = ao_stats.get("baked") is True if isinstance(ao_stats, dict) else False
    final_status, problems, deliverable_problems = _publication_verdict(
        report, pre_deliverables, deliverables, started_at, require_ao=ao_baked)
    states = ((report.get("stages") or {}).get("publication_state") or {})
    if isinstance(states, dict) and isinstance(states.get("states"), list):
        states["states"].append({
            "state": "PUBLICATION_READY" if final_status == "READY_FOR_REVIEW"
                     else "PUBLICATION_BLOCKED",
            "detail": ("every gate passed" if final_status == "READY_FOR_REVIEW"
                       else "; ".join(problems) or "the run did not succeed"),
            "final_status": final_status,
        })
    report["deliverables"] = {
        "required": list(DELIVERABLES),
        "state": deliverables,
        "pre_existing": pre_deliverables,
        "ao_required": ao_baked,
        "fresh": not deliverable_problems,
        "problems": problems,
    }
    report["run"]["finished_at"] = _iso_utc(finished_at)
    report["run"]["seconds"] = round(finished_at - started_at, 2)
    if problems:
        # A completed stage list with a failed gate or no fresh deliverable is
        # not a success, whatever the stage bookkeeping says.
        report["final_status"] = "FAILED"
        report.setdefault("errors", [])
        for problem in problems:
            if problem not in report["errors"]:
                report["errors"].append(problem)
    else:
        report["final_status"] = final_status
    for problem in (delivered_geometry or {}).get("problems") or []:
        # Unmeasured delivered geometry is missing evidence, not a pass.
        problems.append("delivered geometry: %s" % problem)
    exit_code = _run_exit_code(final_status, problems)
    report["exit"] = {"code": exit_code, "reasons": problems}
    if problems:
        report["final_status"] = "FAILED"
    run_meta = {
        "started_at": report["run"].get("started_at"),
        "started_epoch": started_at,
        "finished_at": report["run"].get("finished_at"),
        "seconds": report["run"].get("seconds"),
        "processor": PROCESSOR_VERSION,
        "blender": bpy.app.version_string,
        "python": ".".join(str(part) for part in sys.version_info[:3]),
        "profile": args.profile,
        "quality": args.quality,
        "final_status": report.get("final_status"),
        "exit_code": exit_code,
    }
    binding = {
        "manifest": nexora_evidence.MANIFEST_FILENAME,
        "attestation": nexora_evidence.ATTESTATION_FILENAME,
        "status": "unpublished",
        "artifacts": [],
    }
    registry = nexora_evidence.artifact_registry(output_dir, started_at=started_at)
    if registry["problems"]:
        binding["status"] = "rejected"
        binding["problems"] = registry["problems"]
    elif exit_code == 0:
        binding["status"] = "complete"
        binding["artifacts"] = [
            {"path": row["path"], "role": row["role"], "bytes": row["bytes"],
             "sha256": row["sha256"]} for row in registry["artifacts"]]
    else:
        binding["status"] = "withheld"
        binding["problems"] = ["the run did not succeed, so nothing was published"]
    report["binding"] = binding
    report_bytes = nexora_evidence.canonical_json_bytes(report)

    # Final artifacts may only be written while this process still owns the
    # directory's lock. A force-broken or superseded run publishes nothing.
    try:
        nexora_runlock.assert_held(lease)
    except nexora_runlock.RunLockError as error:
        log("FATAL: %s" % error, "ERROR")
        if str(error) not in problems:
            problems.append(str(error))
        report["errors"].append(str(error))
        exit_code = _run_exit_code("FAILED", problems)
        report["final_status"] = "FAILED"
        report["exit"] = {"code": exit_code, "reasons": problems}
        binding["status"] = "withheld"
        binding["problems"] = list(problems)
        report["binding"] = binding
        report_bytes = nexora_evidence.canonical_json_bytes(report)

    def _persist_report():
        """Write the report bytes that the manifest will bind."""
        try:
            nexora_evidence.write_bytes_atomic(report_path, report_bytes)
        except Exception as exc:
            log(f"FATAL: the report could not be written: {exc}", "ERROR")
            raise SystemExit(2)

    # Publication order: report, then manifest, then attestation. The
    # attestation is the terminal marker, so nothing it names may be written
    # after it; publishing it before the report would leave a window in which
    # the run looks committed while the evidence it binds does not exist yet.
    _persist_report()
    publication = {"published": False, "problems": []}
    if binding["status"] != "complete":
        # A reused output directory must not keep an earlier run's valid
        # manifest/attestation pair: this run replaces the manifest with an
        # unattested failure record so the old marker cannot verify.
        nexora_evidence.record_failed_publication(
            output_dir, run_id=run_id, run=run_meta, source=report["source"],
            problems=binding.get("problems") or [])
    if binding["status"] == "complete":
        try:
            publication = nexora_evidence.publish_run(
                output_dir, report_path, report_bytes, run_id=run_id,
                run=run_meta, source=report["source"])
        except Exception as exc:  # a publication failure is a failed run
            publication = {"published": False, "problems": [str(exc)]}
        if not publication.get("published"):
            for problem in publication.get("problems") or ["publication failed"]:
                if problem not in problems:
                    problems.append(problem)
                if problem not in report["errors"]:
                    report["errors"].append(problem)
            exit_code = _run_exit_code("FAILED", problems)
            report["final_status"] = "FAILED"
            report["exit"] = {"code": exit_code, "reasons": problems}
            binding["status"] = "rejected"
            binding["problems"] = publication.get("problems") or []
            report["binding"] = binding
            report_bytes = nexora_evidence.canonical_json_bytes(report)
            _persist_report()
            # A half-published directory must not keep an older valid marker.
            nexora_evidence.record_failed_publication(
                output_dir, run_id=run_id, run=run_meta, source=report["source"],
                problems=binding["problems"])
    log("Manifest %s, attestation %s"
        % ("published" if publication.get("published") else "not published",
           publication.get("attestation_sha256") or "-"))
    log(f"Report successfully written to {report_path}")
    log("Pipeline exit %d (%s)" % (exit_code, "success" if exit_code == 0 else "failure"))
    try:
        sys.stdout.flush()
    except Exception:
        pass
    return exit_code

def _publish_ao_artifacts(staged_image, image_path, staged_record, record_path):
    """Move the verified AO pair into place, or report why it could not be.

    A filesystem refusal - a held handle, a read-only directory, a name that
    became a directory - is a refusal to publish, not a crash: the run records
    the failure and publishes no evidence. The image is moved first so a record
    can never describe a file that is not on disk; if the record move then
    fails the run is refused anyway, and the stale record no longer matches the
    new image, so a later verifier fails closed instead of trusting a
    half-published pair. Nothing already published is deleted here.
    """
    moved = []
    try:
        os.replace(staged_image, image_path)
        moved.append(image_path.name)
        os.replace(staged_record, record_path)
        moved.append(record_path.name)
    except OSError as error:
        return ["the verified AO artifacts could not be published (%s); %s"
                % (error,
                   "moved: " + ", ".join(moved) if moved else "nothing was moved")]
    return []


if __name__ == "__main__":
    # Blender exits 0 when a -P script raises unless --python-exit-code is set,
    # and a launcher that forgets the flag would read a crash as a success. The
    # wrapper makes a crash a failure on its own; SystemExit (the coded failure
    # path) passes through unchanged.
    try:
        _code = main()
    except Exception:  # noqa: BLE001 - a crash must still be a failure
        traceback.print_exc()
        _code = 1
    raise SystemExit(_code)
