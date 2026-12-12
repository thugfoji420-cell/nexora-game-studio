#!/usr/bin/env python3
"""Evidence binding for the Nexora production pipeline.

Two jobs, both deliberately bpy-free so they can be tested with a plain
interpreter and reused by any auditor:

1. ``nexora-degeneracy/1.0`` - one stated, versioned definition of a
   degenerate face, measured on the working mesh (Blender) and on the delivered
   GLB (this module's own reader). The producer report carries both
   measurements instead of one number whose scope the reader has to guess.

2. ``nexora-run-manifest/1.0`` - the run's artifact registry, its digest chain
   and its publication marker. The chain is acyclic by construction:

       source bytes -> source sha256        (input identity)
       artifacts    -> artifact sha256      (delivered bytes)
       report       -> report sha256        (evidence, references artifact
                                             and source digests)
       manifest     -> manifest sha256      (binds source + report + artifacts)
       attestation  -> manifest sha256      (terminal commit marker)

   Every digest covers data that already exists; nothing hashes a file that
   hashes it back. The attestation is written last with an atomic replace, so
   its presence means a complete, self-consistent artifact set was published
   and its absence means the run is unpublished. A report's own
   ``binding.status`` is intent, never proof.
"""

import hashlib
import json
import math

import nexora_lod_visual
import os
import struct
from pathlib import Path

# ============================================================================
# Schema and policy versions
# ============================================================================

# 1.3.0 adds `schema.report_evidence`, the contract identity the report was
# written against. Additive, so a minor bump; 1.2.0 documents remain valid for
# the series that were written before the field existed.
REPORT_SCHEMA_VERSION = "nexora-producer-report/1.3.0"
LEGACY_REPORT_SCHEMA = "nexora-producer-report/1.2.0"
RUN_MANIFEST_SCHEMA = "nexora-run-manifest/1.0"
RUN_ATTESTATION_SCHEMA = "nexora-run-attestation/1.0"
DEGENERACY_POLICY_VERSION = "nexora-degeneracy/1.0"
DEGENERACY_READER_VERSION = "nexora-glb-triangles/1.0"

MANIFEST_FILENAME = "run_manifest.json"
ATTESTATION_FILENAME = "run_attestation.json"

# Artifact identity, role and whether a successful run must ship it.
# Discovery is by this declared list only: a *.glb the registry does not name is
# an unregistered deliverable, never an extra one.
ARTIFACT_ROLES = (
    ("clean_master.glb", "master", True),
    ("vehicle_lod1.glb", "lod1", True),
    ("vehicle_lod2.glb", "lod2", True),
    ("clean_collider.glb", "collider", True),
    ("ao.png", "ao", False),
)
ARTIFACT_NAMES = tuple(row[0] for row in ARTIFACT_ROLES)
ROLE_BY_NAME = {row[0]: row[1] for row in ARTIFACT_ROLES}
REQUIRED_ROLES = tuple(row[1] for row in ARTIFACT_ROLES if row[2])

# Cumulative, strict "<" buckets. "below_1e-12" is a subset of "below_1e-9",
# and the table in the report says so explicitly.
DEGENERACY_BUCKETS = (1e-12, 1e-9, 1e-8, 1e-7)
# Stable, explicit keys: "%g" would render 1e-9 as "1e-09" and 1e-8 as "1e-08",
# so the names are stated once here and reused everywhere.
BUCKET_LABELS = {1e-12: "below_1e-12", 1e-9: "below_1e-9",
                 1e-8: "below_1e-8", 1e-7: "below_1e-7"}


def bucket_label(edge):
    return BUCKET_LABELS[edge]

DEGENERATE_AREA_THRESHOLD = 1e-8

DEGENERACY_POLICY = {
    "version": DEGENERACY_POLICY_VERSION,
    "quantity": "unsigned area of one face polygon",
    "formula": ("working mesh: BMeshFace.calc_area() (Newell normal magnitude); "
                "delivered GLB: 0.5 * |(b - a) x (c - a)| per glTF triangle"),
    "space": ("delivered: world space, node transforms composed; working mesh: "
              "object-local after the normalize stage bakes object transforms, "
              "so the two agree to float32 precision"),
    "units": "squared scene units (metres after normalization)",
    "precision": "float64 accumulation over float32 mesh coordinates",
    "triangulation": ("working mesh: polygons as stored (all triangles after "
                      "the glTF import); delivered: glTF triangle indices"),
    "threshold": DEGENERATE_AREA_THRESHOLD,
    "comparison": "area < threshold is degenerate (strict)",
    "buckets": list(DEGENERACY_BUCKETS),
    "buckets_semantics": "cumulative: a face counted below_1e-9 is also below_1e-7",
    "near_degenerate_threshold": 1e-7,
    "non_finite": ("counted separately as non_finite_faces; a non-finite area is "
                   "never compared against a threshold and never counted as zero"),
    "ngons": "measured as the stored polygon (Newell area), never as a triangle fan",
    "scale_aware": False,
}


# ============================================================================
# Small helpers
# ============================================================================

def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def canonical_json_bytes(value):
    """Deterministic JSON bytes: sorted keys, no padding, no NaN/Infinity."""
    return json.dumps(value, sort_keys=True, separators=(",", ":"),
                      ensure_ascii=False, allow_nan=False).encode("utf-8")


def write_bytes_atomic(path, payload):
    """Write ``payload`` and publish it with one atomic rename."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name("%s.tmp-%d" % (path.name, os.getpid()))
    try:
        with open(tmp, "wb") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            try:
                tmp.unlink()
            except OSError:
                pass


def artifact_root_digest(artifacts):
    """Digest of the artifact set alone, independent of the manifest listing it.

    The attestation records this so the terminal marker names the exact
    delivered set; it is derived data, recomputed from the manifest's rows at
    verification time and never trusted as stated.
    """
    rows = [{"path": row.get("path"), "sha256": row.get("sha256"),
             "bytes": row.get("bytes")}
            for row in (artifacts if isinstance(artifacts, list) else [])
            if isinstance(row, dict)]
    return hashlib.sha256(canonical_json_bytes(rows)).hexdigest()


def _is_hex64(value):
    if not isinstance(value, str) or len(value) != 64:
        return False
    return all(ch in "0123456789abcdef" for ch in value)


def _positive_int(value, allow_zero=False):
    if isinstance(value, bool) or not isinstance(value, int):
        return False
    return value >= 0 if allow_zero else value > 0


# ============================================================================
# Delivered GLB measurement (independent of Blender)
# ============================================================================

_GLB_MAGIC = 0x46546C67
_GLB_JSON = 0x4E4F534A
_GLB_BIN = 0x004E4942
_IDENTITY = (1.0, 0.0, 0.0, 0.0,
             0.0, 1.0, 0.0, 0.0,
             0.0, 0.0, 1.0, 0.0,
             0.0, 0.0, 0.0, 1.0)
# Float VEC3/VEC2 positions/UVs and the integer index component types.
_FLOAT = 5126
_INDEX_TYPES = (5121, 5123, 5125)
_INDEX_FORMATS = {5121: ("B", 1), 5123: ("H", 2), 5125: ("I", 4)}


class GlbError(ValueError):
    """The delivered GLB cannot be measured as stated."""


def _mat4_multiply(a, b):
    out = [0.0] * 16
    for column in range(4):
        for row in range(4):
            out[column * 4 + row] = sum(a[k * 4 + row] * b[column * 4 + k]
                                        for k in range(4))
    return tuple(out)


def _mat4_transform(matrix, point):
    x, y, z = point
    return (matrix[0] * x + matrix[4] * y + matrix[8] * z + matrix[12],
            matrix[1] * x + matrix[5] * y + matrix[9] * z + matrix[13],
            matrix[2] * x + matrix[6] * y + matrix[10] * z + matrix[14])


def _trs_matrix(translation, rotation, scale):
    x, y, z, w = rotation
    norm = math.sqrt(x * x + y * y + z * z + w * w)
    if norm <= 0.0:
        raise GlbError("node rotation is a zero quaternion")
    x, y, z, w = x / norm, y / norm, z / norm, w / norm
    r00 = 1.0 - 2.0 * (y * y + z * z)
    r01 = 2.0 * (x * y - z * w)
    r02 = 2.0 * (x * z + y * w)
    r10 = 2.0 * (x * y + z * w)
    r11 = 1.0 - 2.0 * (x * x + z * z)
    r12 = 2.0 * (y * z - x * w)
    r20 = 2.0 * (x * z - y * w)
    r21 = 2.0 * (y * z + x * w)
    r22 = 1.0 - 2.0 * (x * x + y * y)
    return (r00 * scale[0], r10 * scale[0], r20 * scale[0], 0.0,
            r01 * scale[1], r11 * scale[1], r21 * scale[1], 0.0,
            r02 * scale[2], r12 * scale[2], r22 * scale[2], 0.0,
            translation[0], translation[1], translation[2], 1.0)


def _numbers(value, size, label):
    if not isinstance(value, list) or len(value) != size:
        raise GlbError("%s must be an array of %d numbers" % (label, size))
    out = []
    for item in value:
        if isinstance(item, bool) or not isinstance(item, (int, float)):
            raise GlbError("%s holds a non-number (%r)" % (label, item))
        out.append(float(item))
    return out


def _node_matrix(node, index):
    if not isinstance(node, dict):
        raise GlbError("node %d is not an object" % index)
    has_matrix = "matrix" in node
    has_trs = any(key in node for key in ("translation", "rotation", "scale"))
    if has_matrix and has_trs:
        raise GlbError("node %d carries both matrix and TRS" % index)
    if has_matrix:
        matrix = _numbers(node["matrix"], 16, "node %d matrix" % index)
    else:
        translation = _numbers(node.get("translation", [0.0, 0.0, 0.0]), 3,
                               "node %d translation" % index)
        rotation = _numbers(node.get("rotation", [0.0, 0.0, 0.0, 1.0]), 4,
                            "node %d rotation" % index)
        scale = _numbers(node.get("scale", [1.0, 1.0, 1.0]), 3,
                         "node %d scale" % index)
        matrix = _trs_matrix(translation, rotation, scale)
    if (abs(matrix[3]) > 1e-9 or abs(matrix[7]) > 1e-9
            or abs(matrix[11]) > 1e-9 or abs(matrix[15] - 1.0) > 1e-9):
        raise GlbError("node %d transform is not affine" % index)
    return matrix


def _load_glb(path):
    data = Path(path).read_bytes()
    if len(data) < 12:
        raise GlbError("file is shorter than a GLB header")
    magic, version, declared = struct.unpack_from("<III", data, 0)
    if magic != _GLB_MAGIC:
        raise GlbError("not a GLB file (bad magic)")
    if version != 2:
        raise GlbError("unsupported GLB version %s" % version)
    if declared != len(data):
        raise GlbError("declared length %d != file size %d" % (declared, len(data)))
    offset = 12
    gltf = None
    binary = b""
    while offset + 8 <= len(data):
        length, kind = struct.unpack_from("<II", data, offset)
        offset += 8
        end = offset + length
        if end > len(data):
            raise GlbError("chunk runs past the end of the file")
        payload = data[offset:end]
        if kind == _GLB_JSON:
            if gltf is not None:
                raise GlbError("more than one JSON chunk")
            gltf = json.loads(payload.decode("utf-8"))
        elif kind == _GLB_BIN:
            if binary:
                raise GlbError("more than one binary chunk")
            binary = payload
        else:
            raise GlbError("unsupported GLB chunk type 0x%08X" % kind)
        offset = end
    if offset != len(data):
        raise GlbError("trailing bytes after the last chunk")
    if not isinstance(gltf, dict):
        raise GlbError("the JSON chunk is not an object")
    return gltf, binary, len(data)


def _accessor(gltf, binary, index, component_type, type_name, label):
    accessors = gltf.get("accessors")
    if not isinstance(accessors, list) or not accessors:
        raise GlbError("glTF has no accessors")
    if isinstance(index, bool) or not isinstance(index, int) or index < 0:
        raise GlbError("%s accessor index is not a non-negative integer" % label)
    if index >= len(accessors):
        raise GlbError("%s refers to accessor %d of %d" % (label, index, len(accessors)))
    accessor = accessors[index]
    if not isinstance(accessor, dict):
        raise GlbError("accessor %d is not an object" % index)
    if "sparse" in accessor:
        raise GlbError("accessor %d is sparse, which this reader does not apply" % index)
    if accessor.get("type") != type_name:
        raise GlbError("accessor %d is %r, expected %s"
                       % (index, accessor.get("type"), type_name))
    if accessor.get("componentType") != component_type:
        raise GlbError("accessor %d has componentType %r, expected %d"
                       % (index, accessor.get("componentType"), component_type))
    count = accessor.get("count")
    if isinstance(count, bool) or not isinstance(count, int) or count < 0:
        raise GlbError("accessor %d count is not a non-negative integer" % index)
    views = gltf.get("bufferViews")
    if not isinstance(views, list) or not views:
        raise GlbError("glTF has no bufferViews")
    view_index = accessor.get("bufferView")
    if isinstance(view_index, bool) or not isinstance(view_index, int) or view_index < 0:
        raise GlbError("accessor %d has no bufferView" % index)
    if view_index >= len(views):
        raise GlbError("accessor %d refers to bufferView %d of %d"
                       % (index, view_index, len(views)))
    view = views[view_index]
    if not isinstance(view, dict):
        raise GlbError("bufferView %d is not an object" % view_index)
    if view.get("buffer", 0) != 0:
        raise GlbError("bufferView %d refers to an external buffer" % view_index)
    if component_type == _FLOAT:
        fmt, size = "f", 4
    elif component_type in _INDEX_FORMATS:
        fmt, size = _INDEX_FORMATS[component_type]
    else:
        raise GlbError("unsupported componentType %r" % (component_type,))
    components = {"SCALAR": 1, "VEC2": 2, "VEC3": 3}[type_name]
    element = size * components
    view_offset = view.get("byteOffset", 0)
    view_length = view.get("byteLength")
    if (isinstance(view_offset, bool) or not isinstance(view_offset, int)
            or isinstance(view_length, bool) or not isinstance(view_length, int)):
        raise GlbError("bufferView %d has a non-integer offset/length" % view_index)
    if view_offset + view_length > len(binary):
        raise GlbError("bufferView %d runs past the binary chunk" % view_index)
    stride = view.get("byteStride") or element
    if not isinstance(stride, int) or stride < element:
        raise GlbError("bufferView %d has an invalid byteStride" % view_index)
    accessor_offset = accessor.get("byteOffset", 0)
    if isinstance(accessor_offset, bool) or not isinstance(accessor_offset, int):
        raise GlbError("accessor %d has a non-integer byteOffset" % index)
    base = view_offset + accessor_offset
    if count and base + (count - 1) * stride + element > view_offset + view_length:
        raise GlbError("accessor %d reads past bufferView %d" % (index, view_index))
    if count and base + (count - 1) * stride + element > len(binary):
        raise GlbError("accessor %d runs past the binary chunk" % index)
    rows = [struct.unpack_from("<" + fmt * components, binary, base + i * stride)
            for i in range(count)]
    return rows


def _scene_instances(gltf):
    """Mesh instances with composed world matrices, in scene order."""
    nodes = gltf.get("nodes") or []
    if not isinstance(nodes, list):
        raise GlbError("glTF nodes is not an array")
    meshes = gltf.get("meshes")
    if not isinstance(meshes, list) or not meshes:
        raise GlbError("GLB declares no meshes")
    scenes = gltf.get("scenes")
    if scenes is None:
        roots = list(range(len(nodes)))
    else:
        if not isinstance(scenes, list) or not scenes:
            raise GlbError("glTF declares no scenes")
        default = gltf.get("scene", 0)
        if isinstance(default, bool) or not isinstance(default, int) or default >= len(scenes):
            raise GlbError("glTF default scene index is invalid")
        scene = scenes[default]
        if not isinstance(scene, dict):
            raise GlbError("scene is not an object")
        roots = scene.get("nodes", [])
        if not isinstance(roots, list):
            raise GlbError("scene nodes is not an array")
    instances = []
    seen = set()

    def walk(index, parent):
        if isinstance(index, bool) or not isinstance(index, int) or index < 0:
            raise GlbError("node index %r is invalid" % (index,))
        if index >= len(nodes):
            raise GlbError("node index %d of %d" % (index, len(nodes)))
        if index in seen:
            raise GlbError("node %d is reached twice (cycle or second parent)" % index)
        seen.add(index)
        node = nodes[index]
        matrix = _mat4_multiply(parent, _node_matrix(node, index))
        mesh = node.get("mesh")
        if mesh is not None:
            if isinstance(mesh, bool) or not isinstance(mesh, int) or not 0 <= mesh < len(meshes):
                raise GlbError("node %d refers to mesh %r" % (index, mesh))
            instances.append({"node": index, "name": node.get("name") or "node%d" % index,
                              "mesh": mesh, "matrix": matrix})
        children = node.get("children", [])
        if not isinstance(children, list):
            raise GlbError("node %d children is not an array" % index)
        for child in children:
            walk(child, matrix)

    for root in roots:
        walk(root, _IDENTITY)
    if not instances:
        raise GlbError("the scene contains no mesh instance")
    return instances


def _triangle_area(a, b, c):
    ux, uy, uz = b[0] - a[0], b[1] - a[1], b[2] - a[2]
    vx, vy, vz = c[0] - a[0], c[1] - a[1], c[2] - a[2]
    cx = uy * vz - uz * vy
    cy = uz * vx - ux * vz
    cz = ux * vy - uy * vx
    return 0.5 * math.sqrt(cx * cx + cy * cy + cz * cz)


def measure_glb_degeneracy(path, detail_limit=25):
    """Measure every delivered triangle of one GLB under the stated policy."""
    gltf, binary, total_bytes = _load_glb(path)
    instances = _scene_instances(gltf)
    meshes = gltf["meshes"]
    result = {
        "path": Path(path).name,
        "bytes": total_bytes,
        "sha256": file_sha256(path),
        "reader": DEGENERACY_READER_VERSION,
        "policy": DEGENERACY_POLICY_VERSION,
        "triangles": 0,
        # The delivered triangle total, counted from the primitive index buffers
        # rather than from a polygon count in the producer's scene. This is the
        # number a consumer can reproduce from the file alone.
        "exported_triangle_count": 0,
        "primitives": 0,
        "indexed_primitives": 0,
        "materials": 0,
        # Which material indices the file actually references, and how many
        # primitives reference none. A count alone cannot tell a derivative that
        # keeps the master's two materials from one that keeps a different two.
        "material_indices": [],
        "primitives_without_material": 0,
        # A reference the file cannot honour: the wrong type, a negative index,
        # or an index past the end of its own `materials` array. It is neither an
        # unassigned primitive nor a material the file carries, and counting it as
        # either would let a malformed artifact look faithful.
        "material_references_invalid": 0,
        "uv_channels": [],
        "non_finite_triangles": 0,
        "below": {bucket_label(edge): 0 for edge in DEGENERACY_BUCKETS},
        "min_area": None,
        "objects": [],
        "details": [],
        "details_limit": detail_limit,
    }
    material_slots = set()
    uv_channels = set()
    # Only indices that name an entry in the file's own materials array count
    # as materials. The array is read once, so every primitive is checked
    # against the same length.
    declared_materials = gltf.get("materials")
    declared_materials = (len(declared_materials)
                          if isinstance(declared_materials, list) else 0)
    for instance in instances:
        mesh = meshes[instance["mesh"]]
        primitives = mesh.get("primitives") if isinstance(mesh, dict) else None
        if not isinstance(primitives, list) or not primitives:
            raise GlbError("mesh %d declares no primitives" % instance["mesh"])
        row = {"node": instance["name"], "mesh": mesh.get("name"),
               "triangles": 0, "non_finite_triangles": 0,
               "below": {bucket_label(edge): 0 for edge in DEGENERACY_BUCKETS},
               "min_area": None}
        for primitive_index, primitive in enumerate(primitives):
            if not isinstance(primitive, dict):
                raise GlbError("primitive %d is not an object" % primitive_index)
            if primitive.get("mode", 4) != 4:
                raise GlbError("primitive mode %r is not triangles"
                               % (primitive.get("mode"),))
            attributes = primitive.get("attributes")
            if not isinstance(attributes, dict) or "POSITION" not in attributes:
                raise GlbError("primitive has no POSITION attribute")
            label = "%s primitive %d" % (instance["name"], primitive_index)
            result["primitives"] += 1
            if "indices" in primitive:
                result["indexed_primitives"] += 1
            material = primitive.get("material")
            if material is None:
                result["primitives_without_material"] += 1
            elif (isinstance(material, int) and not isinstance(material, bool)
                  and 0 <= material < declared_materials):
                material_slots.add(material)
            else:
                result["material_references_invalid"] += 1
            for key, value in attributes.items():
                if key.startswith("TEXCOORD_") and isinstance(key, str):
                    uv_channels.add(key)
            positions = _accessor(gltf, binary, attributes["POSITION"], _FLOAT,
                                  "VEC3", label + " POSITION")
            world = [_mat4_transform(instance["matrix"], point) for point in positions]
            uv0 = uv1 = None
            for channel, key in (("uv0", "TEXCOORD_0"), ("uv1", "TEXCOORD_1")):
                if key in attributes:
                    uvs = _accessor(gltf, binary, attributes[key], _FLOAT, "VEC2",
                                    "%s %s" % (label, key))
                    if len(uvs) != len(positions):
                        raise GlbError("%s %s has %d UVs for %d positions"
                                       % (label, key, len(uvs), len(positions)))
                    if channel == "uv0":
                        uv0 = uvs
                    else:
                        uv1 = uvs
            if "indices" in primitive:
                accessors = gltf.get("accessors") or []
                raw_index = primitive["indices"]
                accessor = (accessors[raw_index]
                            if isinstance(raw_index, int) and not isinstance(raw_index, bool)
                            and 0 <= raw_index < len(accessors) else {})
                component = accessor.get("componentType") if isinstance(accessor, dict) else None
                if component not in _INDEX_TYPES:
                    raise GlbError("%s indices use componentType %r" % (label, component))
                index_rows = _accessor(gltf, binary, raw_index, component,
                                       "SCALAR", label + " indices")
                indices = [row[0] for row in index_rows]
            else:
                indices = list(range(len(positions)))
            if len(indices) % 3:
                raise GlbError("%s has %d indices, not whole triangles"
                               % (label, len(indices)))
            if any(index >= len(positions) or index < 0 for index in indices):
                raise GlbError("%s has an index outside POSITION" % label)
            for start in range(0, len(indices), 3):
                tri = indices[start:start + 3]
                a, b, c = world[tri[0]], world[tri[1]], world[tri[2]]
                coords = (a, b, c)
                if not all(all(math.isfinite(float(v)) for v in point) for point in coords):
                    result["non_finite_triangles"] += 1
                    row["non_finite_triangles"] += 1
                    continue
                area = _triangle_area(a, b, c)
                result["triangles"] += 1
                row["triangles"] += 1
                if result["min_area"] is None or area < result["min_area"]:
                    result["min_area"] = area
                if row["min_area"] is None or area < row["min_area"]:
                    row["min_area"] = area
                for edge in DEGENERACY_BUCKETS:
                    key = bucket_label(edge)
                    if area < edge:
                        result["below"][key] += 1
                        row["below"][key] += 1
                if area < DEGENERATE_AREA_THRESHOLD and len(result["details"]) < detail_limit:
                    result["details"].append({
                        "object": instance["name"],
                        "triangle": start // 3,
                        "area": area,
                        "world_positions": [[round(v, 9) for v in point] for point in coords],
                        "uv0": ([[round(float(v), 9) for v in uv0[i]] for i in tri]
                                if uv0 else None),
                        "uv1": ([[round(float(v), 9) for v in uv1[i]] for i in tri]
                                if uv1 else None),
                    })
        result["objects"].append(row)
    result["materials"] = len(material_slots)
    result["material_indices"] = sorted(material_slots)
    result["uv_channels"] = sorted(uv_channels)
    result["exported_triangle_count"] = result["triangles"]
    return result


def measure_delivered_degeneracy(output_dir):
    """Measure every declared GLB artifact in a run directory."""
    root = Path(output_dir)
    out = {
        "policy": DEGENERACY_POLICY,
        "reader": DEGENERACY_READER_VERSION,
        "artifacts": {},
        "problems": [],
        "measured": False,
    }
    for name, role, required in ARTIFACT_ROLES:
        if not name.lower().endswith(".glb"):
            continue
        path = root / name
        if not path.is_file() or path.stat().st_size <= 0:
            if required:
                out["problems"].append("%s is missing or empty" % name)
            continue
        try:
            measured = measure_glb_degeneracy(path)
        except (GlbError, OSError, ValueError) as exc:
            out["problems"].append("%s could not be measured: %s" % (name, exc))
            continue
        measured["role"] = role
        out["artifacts"][name] = measured
    out["measured"] = not out["problems"] and bool(out["artifacts"])
    return out


# ============================================================================
# Artifact registry and manifest
# ============================================================================

def _inside(root, path):
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def artifact_registry(output_dir, started_at=None, artifacts=None):
    """Registry of the artifacts this run produced, plus fail-closed problems.

    ``artifacts`` overrides the declared roles (tests and partial runs); the
    production caller uses the declaration. Freshness compares mtime with the
    run's start so a byte-identical leftover cannot pass as this run's output.
    """
    root = Path(output_dir).resolve()
    rows = []
    problems = []
    seen_paths = set()
    seen_roles = set()
    declared = artifacts if artifacts is not None else ARTIFACT_ROLES
    for name, role, required in declared:
        path = Path(output_dir) / name
        if path.is_symlink():
            problems.append("%s is a symlink, which the manifest never publishes" % name)
            continue
        if not path.exists():
            if required:
                problems.append("%s is missing" % name)
            continue
        resolved = path.resolve()
        if not _inside(root, resolved) or resolved.parent != root:
            problems.append("%s resolves outside the run directory" % name)
            continue
        if not resolved.is_file():
            problems.append("%s is not a regular file" % name)
            continue
        size = resolved.stat().st_size
        if size <= 0:
            problems.append("%s is empty" % name)
            continue
        if name in seen_paths:
            problems.append("%s is registered twice" % name)
            continue
        if role in seen_roles:
            problems.append("role %s is registered twice" % role)
            continue
        seen_paths.add(name)
        seen_roles.add(role)
        mtime = resolved.stat().st_mtime
        rows.append({
            "path": name,
            "role": role,
            "required": bool(required),
            "format": resolved.suffix.lstrip(".").lower(),
            "bytes": size,
            "sha256": file_sha256(resolved),
            "mtime": round(mtime, 3),
            "fresh": (None if started_at is None else mtime >= started_at - 1.0),
        })
    missing_roles = [role for role in REQUIRED_ROLES if role not in seen_roles]
    if artifacts is None:
        for role in missing_roles:
            problems.append("required artifact role %s is missing" % role)
        known = {row["path"] for row in rows}
        unregistered = sorted(
            path.name for path in root.iterdir()
            if path.is_file() and path.suffix.lower() == ".glb"
            and path.name not in known)
        if unregistered:
            problems.append("unregistered GLB deliverable(s): %s" % ", ".join(unregistered))
    return {"root": str(root), "artifacts": rows, "problems": problems}


def build_manifest(*, run_id, run, source, report, artifacts):
    """The manifest body: everything except its own digest."""
    return {
        "schema": RUN_MANIFEST_SCHEMA,
        "run": dict(run, run_id=run_id),
        "source": source,
        "report": report,
        "artifacts": artifacts,
    }


def _artifact_problems(root, artifacts):
    problems = []
    if not isinstance(artifacts, list) or not artifacts:
        return ["the manifest registers no artifacts"]
    root = Path(root).resolve()
    registered = {str(row.get("path")) for row in artifacts if isinstance(row, dict)}
    # Diagnostics live outside the run directory. An image next to the
    # deliverables that no manifest row names is a diagnostic that leaked into
    # publication, which is never part of a run.
    leaked = sorted(path.name for path in root.iterdir()
                    if path.is_file() and path.suffix.lower() in (".png", ".jpg", ".jpeg")
                    and path.name not in registered)
    if leaked:
        problems.append("unregistered image file(s) in the published run: %s"
                        % ", ".join(leaked))
    seen_paths = set()
    seen_roles = set()
    for index, row in enumerate(artifacts):
        if not isinstance(row, dict):
            problems.append("artifact %d is not an object" % index)
            continue
        name = row.get("path")
        role = row.get("role")
        if not isinstance(name, str) or not name:
            problems.append("artifact %d has no path" % index)
            continue
        if os.path.isabs(name) or ".." in Path(name).parts or name in (".", ""):
            problems.append("artifact %r is not a plain relative path" % name)
            continue
        if name in seen_paths:
            problems.append("artifact %r is registered twice" % name)
            continue
        seen_paths.add(name)
        if role not in ROLE_BY_NAME.values():
            problems.append("artifact %r has unknown role %r" % (name, role))
            continue
        if ROLE_BY_NAME.get(name) != role:
            # A role is the guarantee "this deliverable exists"; satisfying it
            # with a different file would let a missing master pass because an
            # lod was registered under its role.
            problems.append("artifact %r is registered as role %r, but that role "
                            "is %r" % (name, role, ROLE_BY_NAME.get(name)))
            continue
        if role in seen_roles:
            problems.append("artifact role %r is registered twice" % role)
            continue
        seen_roles.add(role)
        path = Path(root) / name
        if path.is_symlink():
            problems.append("artifact %r is a symlink" % name)
            continue
        if not path.is_file():
            problems.append("artifact %r is missing" % name)
            continue
        resolved = path.resolve()
        if resolved.parent != root:
            problems.append("artifact %r resolves outside the run directory" % name)
            continue
        size = row.get("bytes")
        if not isinstance(size, int) or isinstance(size, bool) or size != resolved.stat().st_size:
            problems.append("artifact %r size does not match the file" % name)
            continue
        if not _is_hex64(row.get("sha256")) or row["sha256"] != file_sha256(resolved):
            problems.append("artifact %r digest does not match the file" % name)
    for role in REQUIRED_ROLES:
        if role not in seen_roles:
            problems.append("required artifact role %s is missing" % role)
    known = {row.get("path") for row in artifacts if isinstance(row, dict)}
    unregistered = sorted(
        path.name for path in root.iterdir()
        if path.is_file() and path.suffix.lower() == ".glb"
        and path.name not in known)
    if unregistered:
        problems.append("unregistered GLB deliverable(s): %s" % ", ".join(unregistered))
    return problems


def validate_manifest(manifest, output_dir, report_bytes=None):
    """Fail-closed validation of a manifest against the directory it publishes."""
    problems = []
    # Parsed report body, bound to the manifest's digest below. Initialised here
    # so the evidence checks at the end run on an explicit value rather than a
    # name that only exists on one branch.
    body = None
    if not isinstance(manifest, dict):
        return ["the manifest is not a JSON object"]
    if manifest.get("schema") != RUN_MANIFEST_SCHEMA:
        problems.append("unsupported manifest schema %r (expected %s)"
                        % (manifest.get("schema"), RUN_MANIFEST_SCHEMA))
        return problems
    run = manifest.get("run")
    report = manifest.get("report")
    source = manifest.get("source")
    if not isinstance(run, dict) or not isinstance(run.get("run_id"), str) or not run["run_id"]:
        problems.append("the manifest states no run id")
        run = run if isinstance(run, dict) else {}
    if not isinstance(report, dict):
        problems.append("the manifest carries no report binding")
        report = {}
    if not isinstance(source, dict):
        problems.append("the manifest carries no source binding")
        source = {}
    if report.get("run_id") != run.get("run_id"):
        problems.append("report and manifest run ids differ")
    if not _is_hex64(source.get("sha256")):
        problems.append("the manifest source digest is not a sha256")
    if not _positive_int(source.get("bytes")):
        problems.append("the manifest source size is not a positive integer")
    report_path = report.get("path")
    if not isinstance(report_path, str) or not report_path or os.path.isabs(report_path) \
            or ".." in Path(report_path).parts:
        problems.append("the manifest report path is not a plain relative path")
    else:
        path = Path(output_dir) / report_path
        if not path.is_file():
            problems.append("the bound report %r is missing" % report_path)
        else:
            actual = report_bytes if report_bytes is not None else path.read_bytes()
            if report.get("bytes") != len(actual):
                problems.append("the bound report size does not match the file")
            if not _is_hex64(report.get("sha256")) or report["sha256"] != hashlib.sha256(actual).hexdigest():
                problems.append("the bound report digest does not match the file")
            else:
                try:
                    body = json.loads(actual.decode("utf-8"))
                except (ValueError, UnicodeDecodeError) as exc:
                    body = None
                    problems.append("the bound report is not valid JSON: %s" % exc)
                if isinstance(body, dict):
                    body_run = body.get("run") if isinstance(body.get("run"), dict) else {}
                    body_source = body.get("source") if isinstance(body.get("source"), dict) else {}
                    if body_run.get("run_id") != run.get("run_id"):
                        problems.append("the report's own run id differs from the manifest")
                    if body_source.get("sha256") != source.get("sha256"):
                        problems.append("the report's source digest differs from the manifest")
                    # Status is a claim that must agree everywhere it appears:
                    # in the report body, in the manifest's run block and in the
                    # manifest's report block. A verified publication whose own
                    # evidence says FAILED is a contradiction, not a pass.
                    if body.get("final_status") != report.get("final_status"):
                        problems.append("the report's final status differs from the "
                                        "manifest's report status")
                    if run.get("final_status") != report.get("final_status"):
                        problems.append("the manifest run status differs from the "
                                        "bound report status")
                    exit_block = body.get("exit") if isinstance(body.get("exit"), dict) else {}
                    if "code" in exit_block and exit_block.get("code") != report.get("exit_code"):
                        problems.append("the report's exit code differs from the manifest's")
                    if run.get("exit_code") != report.get("exit_code"):
                        problems.append("the manifest run exit code differs from the "
                                        "report block")
                    if report.get("final_status") != "READY_FOR_REVIEW" \
                            or report.get("exit_code") != 0:
                        problems.append(
                            "the manifest publishes a run that did not succeed "
                            "(final_status=%r, exit_code=%r)"
                            % (report.get("final_status"), report.get("exit_code")))
    problems.extend(_artifact_problems(output_dir, manifest.get("artifacts")))
    if isinstance(body, dict):
        problems.extend(report_evidence_problems(body))
        problems.extend(_deliverable_binding_problems(body, manifest.get("artifacts")))
    return problems


def _deliverable_binding_problems(report, artifacts):
    """The manifest's rows and the report's own deliverable rows must agree.

    A run can otherwise publish a manifest that binds one file while the report
    claims another, and every digest would still check out against the files.

    The report's state block describes *every declared deliverable*, present or
    not: ``_deliverable_state`` writes one row per name, carrying an ``exists``
    flag so that an optional output the run did not produce is still recorded.
    The manifest, by contrast, registers only files that exist. The binding rule
    therefore follows the flag:

    * ``exists: false`` -- the output was not produced (an optional deliverable
      such as an AO map on a run that did not bake one). No manifest row is
      required; a row for it would contradict the report.
    * ``exists: true`` -- the report claims the bytes exist, so the manifest must
      register that name and the digest and size must agree.

    Anything else -- no boolean ``exists``, a row that is not an object, a claim
    of existence without a digest or size -- is ambiguous and is refused rather
    than read as "absent". A report with no deliverables block at all is a
    legacy document and keeps its previous behaviour; a block that is present
    but malformed is not a legacy report and is refused.
    """
    problems = []
    deliverables = report.get("deliverables")
    if deliverables is None:
        return problems
    if not isinstance(deliverables, dict):
        return ["the report's deliverables block is not an object"]
    state = deliverables.get("state")
    if state is None:
        return problems
    if not isinstance(state, dict):
        return ["the report's deliverables.state block is not an object"]
    if not state:
        return problems
    by_path = {row.get("path"): row for row in (artifacts or [])
               if isinstance(row, dict)}
    for name, claim in state.items():
        if not isinstance(claim, dict):
            problems.append("the report's %r deliverable row is not an object" % name)
            continue
        exists = claim.get("exists")
        if not isinstance(exists, bool):
            problems.append("the report's %r deliverable row has no boolean 'exists'" % name)
            continue
        manifest_row = by_path.get(name)
        if not exists:
            if manifest_row is not None:
                problems.append("the report's %r row says it does not exist, but the "
                                "manifest registers it" % name)
            continue
        if manifest_row is None:
            problems.append("the report records %r as a deliverable but the manifest "
                            "does not register it" % name)
            continue
        if not _is_hex64(claim.get("sha256")):
            problems.append("the report's %r row claims existence without a digest" % name)
            continue
        size = claim.get("bytes")
        if not _positive_int(size):
            problems.append("the report's %r row claims existence without a size" % name)
            continue
        if claim["sha256"] != manifest_row.get("sha256"):
            problems.append("the report's %r digest differs from the manifest's" % name)
        if size != manifest_row.get("bytes"):
            problems.append("the report's %r size differs from the manifest's" % name)
    # The agreement is two-way: a manifest row with no report row describes a
    # file the report never accounted for. The declared set and the registry use
    # the same names, so this only fires on a report that lost a row.
    for row in (artifacts or []):
        if not isinstance(row, dict):
            continue
        path = row.get("path")
        if isinstance(path, str) and path not in state:
            problems.append("the manifest registers %r but the report has no "
                            "deliverable row for it" % path)
    return problems


def publish_run(output_dir, report_path, report_bytes, *, run_id, run, source):
    """Write the manifest, validate it, then publish the commit marker.

    Publication order is fixed so an interrupted run can never look complete:
    artifact digests are taken from the files, the manifest binds the report
    bytes, and the attestation (which names the manifest digest) is written
    last with one atomic replace.
    """
    registry = artifact_registry(output_dir, started_at=run.get("started_epoch"),
                                 artifacts=None)
    if registry["problems"]:
        return {"published": False, "problems": registry["problems"],
                "artifacts": registry["artifacts"]}
    report_path = Path(report_path)
    # The report is part of the published payload, so it must already be the
    # exact file the manifest names. Publication writes nothing after the
    # attestation, so the evidence has to be on disk before the marker is.
    if not report_path.is_file() or report_path.read_bytes() != report_bytes:
        return {"published": False,
                "problems": ["the report file on disk does not match the bytes "
                             "being published"],
                "artifacts": registry["artifacts"]}
    report = {
        "path": report_path.name,
        "sha256": hashlib.sha256(report_bytes).hexdigest(),
        "bytes": len(report_bytes),
        "schema": REPORT_SCHEMA_VERSION,
        "run_id": run_id,
        "final_status": run.get("final_status"),
        "exit_code": run.get("exit_code"),
    }
    manifest = build_manifest(run_id=run_id, run=run, source=source, report=report,
                              artifacts=registry["artifacts"])
    problems = validate_manifest(manifest, output_dir, report_bytes=report_bytes)
    if problems:
        return {"published": False, "problems": problems,
                "artifacts": registry["artifacts"]}
    manifest_bytes = canonical_json_bytes(manifest)
    manifest_sha = hashlib.sha256(manifest_bytes).hexdigest()
    attestation = {
        "schema": RUN_ATTESTATION_SCHEMA,
        "run_id": run_id,
        "manifest": {"path": MANIFEST_FILENAME, "sha256": manifest_sha},
        "report": {"path": report["path"], "sha256": report["sha256"]},
        "artifacts_root": artifact_root_digest(registry["artifacts"]),
        "committed_at": run.get("finished_at"),
    }
    write_bytes_atomic(Path(output_dir) / MANIFEST_FILENAME, manifest_bytes)
    write_bytes_atomic(Path(output_dir) / ATTESTATION_FILENAME,
                       canonical_json_bytes(attestation))
    return {"published": True, "problems": [],
            "manifest": MANIFEST_FILENAME, "manifest_sha256": manifest_sha,
            "attestation": ATTESTATION_FILENAME,
            "attestation_sha256": hashlib.sha256(
                canonical_json_bytes(attestation)).hexdigest(),
            "artifacts": registry["artifacts"]}


def record_failed_publication(output_dir, *, run_id, run, source, problems):
    """Invalidate any publication left in a reused output directory.

    Publishing nothing would leave an earlier run's manifest *and* attestation
    in place, so a failed run reusing the directory could still verify. Writing
    this run's own (unattested) manifest replaces it, and the old attestation
    stops matching the manifest it names, so verification fails closed.
    """
    registry = artifact_registry(output_dir, started_at=run.get("started_epoch"),
                                 artifacts=None)
    manifest = build_manifest(
        run_id=run_id,
        run=dict(run, run_id=run_id),
        source=source,
        report={"path": None, "sha256": None, "bytes": 0, "schema": None,
                "run_id": run_id, "final_status": run.get("final_status"),
                "exit_code": run.get("exit_code")},
        artifacts=registry["artifacts"],
    )
    manifest["publication"] = {
        "state": "failed",
        "reasons": list(problems or ["the run did not publish"]),
    }
    write_bytes_atomic(Path(output_dir) / MANIFEST_FILENAME,
                       canonical_json_bytes(manifest))
    attestation = Path(output_dir) / ATTESTATION_FILENAME
    if attestation.exists():
        # The stale marker is ours, not the user's, and leaving it would make a
        # failed run look published; the manifest above no longer matches it.
        try:
            attestation.unlink()
        except OSError:
            pass
    return {"published": False, "problems": list(problems or []),
            "manifest": MANIFEST_FILENAME}


def verify_source(manifest, source_path):
    """Check a source file against the digest the run bound to it.

    The source is not shipped inside the run directory, so this is the only
    check that notices the input changing after the run: it compares the file
    the caller names with the manifest's recorded identity.
    """
    if isinstance(manifest, (str, Path)):
        manifest = json.loads((Path(manifest) / MANIFEST_FILENAME).read_text(encoding="utf-8"))
    if not isinstance(manifest, dict):
        return ["the manifest is not an object"]
    source = manifest.get("source") or {}
    path = Path(source_path)
    problems = []
    if not path.is_file():
        return ["the source file %r is missing" % str(source_path)]
    if source.get("name") and path.name != source["name"]:
        problems.append("the source file name %r differs from the bound %r"
                        % (path.name, source["name"]))
    if source.get("bytes") != path.stat().st_size:
        problems.append("the source size differs from the bound size")
    if not _is_hex64(source.get("sha256")) or source["sha256"] != file_sha256(path):
        problems.append("the source digest differs from the bound digest")
    return problems


def verify_publication(output_dir):
    """Validate a published directory: attestation -> manifest -> report -> files."""
    root = Path(output_dir)
    problems = []
    manifest_path = root / MANIFEST_FILENAME
    attestation_path = root / ATTESTATION_FILENAME
    if not manifest_path.is_file():
        return ["the run manifest is missing"]
    if not attestation_path.is_file():
        return ["the run attestation is missing: the run is unpublished"]
    try:
        attestation = json.loads(attestation_path.read_text(encoding="utf-8"))
    except (ValueError, OSError) as exc:
        return ["the run attestation cannot be read: %s" % exc]
    if not isinstance(attestation, dict):
        return ["the run attestation is not an object"]
    if attestation.get("schema") != RUN_ATTESTATION_SCHEMA:
        problems.append("unsupported attestation schema %r" % (attestation.get("schema"),))
    declared = (attestation.get("manifest") or {}).get("sha256")
    if not _is_hex64(declared) or declared != file_sha256(manifest_path):
        problems.append("the attestation's manifest digest does not match the manifest")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (ValueError, OSError) as exc:
        return problems + ["the run manifest cannot be read: %s" % exc]
    manifest_run = manifest.get("run") if isinstance(manifest.get("run"), dict) else {}
    manifest_report = manifest.get("report") if isinstance(manifest.get("report"), dict) else {}
    if attestation.get("run_id") != manifest_run.get("run_id"):
        problems.append("the attestation and manifest run ids differ")
    # The terminal marker names the evidence it commits to; those names are
    # checked against the manifest and the artifact set is re-derived from the
    # manifest's own rows, never taken from the attestation on trust.
    attested_report = (attestation.get("report")
                       if isinstance(attestation.get("report"), dict) else {})
    if not _is_hex64(attested_report.get("sha256")) \
            or attested_report.get("sha256") != manifest_report.get("sha256"):
        problems.append("the attestation's report digest differs from the manifest's")
    if attested_report.get("path") != manifest_report.get("path"):
        problems.append("the attestation's report path differs from the manifest's")
    if attestation.get("artifacts_root") != artifact_root_digest(manifest.get("artifacts")):
        problems.append("the attestation's artifact root does not match the manifest's "
                        "artifacts")
    problems.extend(validate_manifest(manifest, output_dir))
    return problems


# ============================================================================
# Report evidence gate
# ============================================================================
#
# A published run is a set of claims, and the manifest only proves the bytes did
# not change after the report was written. This gate reads the report's own
# acceptance evidence and refuses a run whose claims are missing, malformed,
# contradictory, or bound to something other than what it ships. Rust enforces
# the same contract in `report_evidence_problem`; the two are deliberately
# written against the same field names so a divergence is a test failure rather
# than a silent asymmetry.
#
# These checks are internal-consistency checks, not proof of authorship: anyone
# able to rewrite the report can also rewrite the manifest and attestation. What
# they buy is that a consumer never has to trust an unstated number.

PROCESSOR_PREFIX = "nexora-mesh-processor/"
# One definition, referenced by the verifier and written by the producer. Two
# constants with the same value is a divergence waiting to happen: bumping one
# would make the producer and the gate disagree silently.
PRODUCER_REPORT_SCHEMA = REPORT_SCHEMA_VERSION
AO_CONFIG_SCHEMA = "nexora-ao-config/1.0"
# The shared Python/Rust evidence contract. Its identifier is versioned
# separately from the processor and from the report document because it names a
# *requirement set* that two implementations must agree on, not a build.
#
# 1.x -> 2.0 is a major bump. Stage 7 made `packing.loops`, `packing.strategy`
# and the per-object rows mandatory, required the LOD visual stage status, refused
# non-finite triangles and compared counts that were previously asserted
# independently. A report that verified under 1.0/1.1 can fail under 2.0, which
# is the definition of a breaking change, so the minor versions were not enough.
CONTRACT_VERSION = "nexora-report-evidence/2.0"
# Every series this verifier reads, and what the contract requires of it.
#   schemas          report documents accepted for the series
#   records_contract the report must name this contract in `schema`
#   ao_provenance / lod_visual  the 1.5 additions, now expressed as capabilities
#                               instead of a `version[:2] >= (1, 5)` comparison
EVIDENCE_SPEC = {
    (1, 4): {"schemas": (LEGACY_REPORT_SCHEMA,), "records_contract": False,
             "ao_provenance": False, "lod_visual": False},
    (1, 5): {"schemas": (LEGACY_REPORT_SCHEMA,), "records_contract": False,
             "ao_provenance": True, "lod_visual": True},
    (1, 6): {"schemas": (REPORT_SCHEMA_VERSION,), "records_contract": True,
             "ao_provenance": True, "lod_visual": True},
}
EVIDENCE_CONTRACT = {series: CONTRACT_VERSION for series in EVIDENCE_SPEC}
MODERN_EVIDENCE_MIN = (1, 4, 0)
REQUIRED_DELIVERABLES = ("clean_master.glb", "vehicle_lod1.glb",
                         "vehicle_lod2.glb", "clean_collider.glb")
# The reconciliation row that measures each delivered file. The same triangle
# count is stated by both blocks, so the two statements are compared.
DELIVERABLE_ROLES = {"clean_master.glb": "master", "vehicle_lod1.glb": "lod1",
                     "vehicle_lod2.glb": "lod2", "clean_collider.glb": "collider"}
LOD_LEVEL_FILES = {"lod1": "vehicle_lod1.glb", "lod2": "vehicle_lod2.glb"}
LOD_LEVELS = ("lod1", "lod2")
# The production floor, restated here so a report cannot lower the bar by
# shipping a smaller number: the verifier compares the measurement against this
# constant, never against a threshold the report supplies.
LIGHTMAP_MIN_PADDING_TEXELS = 2.0
# The two shapes a packing block can take. The producer picks `global_shelf`
# when the scene holds several instances and `per_object` when it holds one, and
# the name travels with the counts so a reader never has to infer from the
# numbers which of the two measurements it is looking at.
PACKING_STRATEGIES = ("global_shelf", "per_object")


def processor_evidence_version(value):
    """Parse `nexora-mesh-processor/<major>.<minor>.<patch>` or return None."""
    if not isinstance(value, str) or not value.startswith(PROCESSOR_PREFIX):
        return None
    parts = value[len(PROCESSOR_PREFIX):].split(".")
    if len(parts) != 3:
        return None
    try:
        numbers = tuple(int(part) for part in parts)
    except ValueError:
        return None
    if any(number < 0 for number in numbers):
        return None
    return numbers


def _dict(value):
    return value if isinstance(value, dict) else {}


def _int(value, label, problems, minimum=0, maximum=None):
    """An integer count: rejects bools, floats, negatives and out-of-range values."""
    if isinstance(value, bool) or not isinstance(value, int):
        problems.append("%s is not an integer (%r)" % (label, value))
        return None
    if value < minimum:
        problems.append("%s is negative or below its minimum (%r)" % (label, value))
        return None
    if maximum is not None and value > maximum:
        problems.append("%s is above its maximum (%r)" % (label, value))
        return None
    return value


def _number(value, label, problems, minimum=None, maximum=None):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        problems.append("%s is not a number (%r)" % (label, value))
        return None
    if not math.isfinite(float(value)):
        problems.append("%s is not finite (%r)" % (label, value))
        return None
    if minimum is not None and float(value) < minimum:
        problems.append("%s is below its minimum (%r)" % (label, value))
        return None
    if maximum is not None and float(value) > maximum:
        problems.append("%s is above its maximum (%r)" % (label, value))
        return None
    return float(value)


def _flag(container, key, label, problems):
    """`is True`/`is False` only: the string "false" must never pass as a pass."""
    value = container.get(key) if isinstance(container, dict) else None
    if value is not True:
        problems.append("%s is not true (%r)" % (label, value))
        return False
    return True


def report_evidence_problems(report):
    """Acceptance evidence carried by a modern processing report.

    Returns a list of human-readable problems; empty means the report's own
    evidence is complete, well-typed, internally consistent and bound to the
    topology and artifacts it names.

    A bound run written by an older processor is not retroactively failed for
    lacking evidence it never had: the series check below returns no problems
    for it, and the manifest's digests still bind whatever it does say. A report
    that claims the current series must satisfy every rule.
    """
    problems = []
    if not isinstance(report, dict):
        return ["the processing report is not a JSON object"]
    version = processor_evidence_version(_dict(report.get("pipeline")).get("processor"))
    if version is None:
        return ["the report does not name a supported processor version (%r)"
                % (_dict(report.get("pipeline")).get("processor"),)]
    if version < MODERN_EVIDENCE_MIN:
        # Legacy series: no evidence contract to enforce here. The report is
        # still digest-bound by the manifest, which is what makes it checkable.
        return []
    spec = EVIDENCE_SPEC.get(version[:2])
    if spec is None:
        # A newer series is not "modern": its fields are unknown to this reader,
        # and guessing at them would be exactly the permissive default a gate
        # must not have.
        return ["unsupported processor evidence series %s (this verifier reads %s)"
                % (version, ", ".join("%d.%d" % series
                                      for series in sorted(EVIDENCE_SPEC)))]
    schema = _dict(report.get("schema"))
    recorded_contract = schema.get("report_evidence")
    if schema.get("producer_report") not in spec["schemas"]:
        problems.append("series %d.%d must carry report schema %s, not %r"
                        % (version[0], version[1], " or ".join(spec["schemas"]),
                           schema.get("producer_report")))
    if spec["records_contract"]:
        # Without this, a report written by an older producer could be rewritten
        # to claim the current series and be read as if it had satisfied the
        # contract it never implemented.
        if recorded_contract != CONTRACT_VERSION:
            problems.append("series %d.%d must record evidence contract %s, not %r"
                            % (version[0], version[1], CONTRACT_VERSION,
                               recorded_contract))
    elif recorded_contract is not None and recorded_contract != CONTRACT_VERSION:
        problems.append("the report records evidence contract %r, which this verifier "
                        "does not implement (%s)"
                        % (recorded_contract, CONTRACT_VERSION))
    if report.get("final_status") != "READY_FOR_REVIEW":
        problems.append("the report does not claim a publishable status (%r)"
                        % (report.get("final_status"),))
    exit_block = _dict(report.get("exit"))
    if exit_block.get("code") != 0:
        problems.append("the report records a nonzero exit code (%r)"
                        % (exit_block.get("code"),))
    if exit_block.get("reasons"):
        problems.append("the report records exit reasons while claiming success: %r"
                        % (exit_block.get("reasons"),))
    stages = _dict(report.get("stages"))
    missing_stages = [name for name in ("lightmap_uvs", "shipped_lightmap",
                                        "final_topology", "lod_generation",
                                        "atlas_gate", "ao_bake", "validate")
                      if name not in stages]
    if missing_stages:
        problems.append("the report omits required stage evidence: %s"
                        % ", ".join(missing_stages))
        return problems

    # --- atlas -----------------------------------------------------------
    packing = _dict(_dict(stages.get("lightmap_uvs")).get("stats")).get("packing")
    packing = _dict(packing)
    if not packing:
        problems.append("the lightmap stage carries no packing evidence")
    if not _flag(packing, "accepted", "packing.accepted", problems):
        pass
    if packing.get("reasons"):
        problems.append("the packing stage recorded failures: %r" % (packing.get("reasons"),))
    _int(packing.get("island_count"), "packing.island_count", problems, minimum=1)
    # The size of what was packed. These counts are the only thing that tells an
    # atlas of one 12-face object from one of 49 meshes holding 1.25M faces, so
    # each one must be present, integral and consistent with the others: a
    # fabricated `instances` is contradicted by the per-object rows, and a
    # fabricated `faces` by the loop count that must cover at least three loops
    # per face.
    object_count = _int(packing.get("object_count"), "packing.object_count",
                        problems, minimum=1)
    instances = _int(packing.get("instances"), "packing.instances", problems, minimum=1)
    faces = _int(packing.get("faces"), "packing.faces", problems, minimum=1)
    loops = _int(packing.get("loops"), "packing.loops", problems, minimum=1)
    strategy = packing.get("strategy")
    if strategy not in PACKING_STRATEGIES:
        problems.append("the packing block names strategy %r, not one of %s"
                        % (strategy, ", ".join(PACKING_STRATEGIES)))
    if object_count is not None and instances is not None and object_count > instances:
        problems.append("the packing block claims %d packed object(s) of %d "
                        "instance(s)" % (object_count, instances))
    if loops is not None and faces is not None and loops < 3 * faces:
        problems.append("the packing block claims %d loop(s) for %d face(s), fewer "
                        "than three loops per face" % (loops, faces))
    object_rows = packing.get("objects")
    if not isinstance(object_rows, list):
        problems.append("the packing block does not enumerate the objects it packed")
    elif instances is not None and len(object_rows) != instances:
        problems.append("the packing block lists %d object row(s) for %d instance(s)"
                        % (len(object_rows), instances))
    coverage = _number(packing.get("min_coverage"), "packing.min_coverage", problems,
                       minimum=0.0, maximum=1.0)
    _number(packing.get("min_coverage_required"), "packing.min_coverage_required",
            problems, minimum=0.0, maximum=1.0)
    resolution = _int(packing.get("resolution"), "packing.resolution", problems, minimum=1)
    padding = _number(packing.get("padding_texels"), "packing.padding_texels", problems,
                      minimum=0.0)
    if padding is not None and padding < LIGHTMAP_MIN_PADDING_TEXELS:
        problems.append("the packing stage requested a %.2f-texel gutter, below the %.1f floor"
                        % (padding, LIGHTMAP_MIN_PADDING_TEXELS))
    packed_gap = packing.get("min_gap_at_least_texels")
    if packed_gap is None:
        packed_gap = packing.get("min_gap_texels")
    packed_gap_value = _number(packed_gap, "packing.gutter_texels", problems, minimum=0.0)
    if packed_gap_value is not None and packed_gap_value < LIGHTMAP_MIN_PADDING_TEXELS:
        problems.append("the packing gutter is below the %.1f-texel floor (%r)"
                        % (LIGHTMAP_MIN_PADDING_TEXELS, packed_gap_value))
    _number(packing.get("overlap_texels"), "packing.overlap_texels", problems, minimum=0.0)
    _int(packing.get("degenerate_islands"), "packing.degenerate_islands", problems)
    if coverage is not None and coverage <= 0.0:
        problems.append("the packing covers no UV space")
    _ = resolution

    shipped = _dict(_dict(stages.get("shipped_lightmap")).get("evidence"))
    if not shipped:
        problems.append("the shipped atlas was never measured")
    _flag(shipped, "measured", "shipped_lightmap.measured", problems)
    _flag(shipped, "accepted", "shipped_lightmap.accepted", problems)
    if shipped.get("reasons"):
        problems.append("the shipped atlas recorded failures: %r" % (shipped.get("reasons"),))
    if not _is_hex64(shipped.get("sha256")):
        problems.append("the shipped atlas measurement is not bound to a file digest")
    _int(shipped.get("bytes"), "shipped_lightmap.bytes", problems, minimum=1)
    gap = shipped.get("min_gap_at_least_texels")
    if gap is None:
        gap = shipped.get("min_gap_texels")
    gap_value = _number(gap, "shipped_lightmap.gutter_texels", problems, minimum=0.0)
    if gap_value is not None and gap_value < LIGHTMAP_MIN_PADDING_TEXELS:
        problems.append("the shipped atlas gutter is below the %.1f-texel floor (%r)"
                        % (LIGHTMAP_MIN_PADDING_TEXELS, gap_value))
    overlap = _number(shipped.get("overlap_texels"), "shipped_lightmap.overlap_texels",
                      problems, minimum=0.0)
    if overlap not in (None, 0.0):
        problems.append("the shipped atlas overlaps (%r texels)" % (overlap,))
    if shipped.get("channel") in (None, ""):
        problems.append("the shipped atlas names no UV channel")

    # --- topology --------------------------------------------------------
    topology = _dict(stages.get("final_topology"))
    packed_digest = _dict(topology.get("packed")).get("digest")
    export_digest = _dict(topology.get("at_export")).get("digest")
    if not _is_hex64(packed_digest):
        problems.append("no topology identity was recorded when the atlas was packed")
    if not _is_hex64(export_digest):
        problems.append("no topology identity was recorded at export")
    if packed_digest and export_digest and packed_digest != export_digest:
        problems.append("the mesh topology changed after the lightmap atlas was packed")
    if topology.get("unchanged") is not True:
        problems.append("the report does not record that the topology survived export")

    # --- LOD evidence ----------------------------------------------------
    lod_stats = _dict(_dict(stages.get("lod_generation")).get("stats"))
    cleanup = _dict(lod_stats.get("lod_cleanup"))
    if not cleanup:
        problems.append("the report carries no LOD degeneracy evidence")
    _flag(cleanup, "accepted", "lod_cleanup.accepted", problems)
    if cleanup.get("problems"):
        problems.append("the LOD cleanup recorded failures: %r" % (cleanup.get("problems"),))
    _number(cleanup.get("threshold"), "lod_cleanup.threshold", problems,
            minimum=0.0, maximum=1.0)
    for level in LOD_LEVELS:
        row = _dict(_dict(_dict(cleanup.get("levels")).get(level)))
        if not row:
            problems.append("%s carries no repair evidence" % level)
            continue
        _int(row.get("faces_removed"), "%s.faces_removed" % level, problems)
        remaining = _int(row.get("faces_remaining"), "%s.faces_remaining" % level, problems)
        if remaining not in (None, 0):
            problems.append("%s still holds %r sub-threshold face(s)" % (level, remaining))
        _number(row.get("area_removed_fraction"), "%s.area_removed_fraction" % level,
                problems, minimum=0.0, maximum=1e-5)
        if row.get("non_manifold_edges_before") is not None:
            before = _int(row.get("non_manifold_edges_before"),
                          "%s.non_manifold_edges_before" % level, problems)
            after = _int(row.get("non_manifold_edges_after"),
                         "%s.non_manifold_edges_after" % level, problems)
            if before is not None and after is not None and after > before:
                problems.append("%s gained non-manifold edges during repair (%d -> %d)"
                                % (level, before, after))
        artifact = _dict(row.get("artifact"))
        if not artifact:
            problems.append("%s has no independent GLB verification" % level)
            continue
        _flag(artifact, "accepted", "%s.artifact.accepted" % level, problems)
        if artifact.get("problems"):
            problems.append("%s artifact verification recorded failures: %r"
                            % (level, artifact.get("problems")))
        below = _dict(artifact.get("below"))
        count = _int(below.get("below_1e-8"), "%s.below_1e-8" % level, problems)
        if count not in (None, 0):
            problems.append("%s ships %d triangle(s) below 1e-8" % (level, count))
        _int(artifact.get("triangles"), "%s.triangles" % level, problems, minimum=1)
        non_finite = _int(artifact.get("non_finite_triangles"),
                          "%s.non_finite_triangles" % level, problems)
        if non_finite not in (None, 0):
            problems.append("%s ships %d non-finite triangle(s)" % (level, non_finite))
        # The delivered block measures the same file again; two different counts
        # for one artifact is a contradiction, not a rounding difference.
        shipped = _dict(_dict(_dict(report.get("delivered_geometry"))
                              .get("artifacts")).get(LOD_LEVEL_FILES[level]))
        shipped_triangles = shipped.get("triangles")
        if isinstance(shipped_triangles, int) and not isinstance(shipped_triangles, bool):
            counted = _int(artifact.get("triangles"), "%s.triangles" % level,
                           problems, minimum=1)
            if counted is not None and counted != shipped_triangles:
                problems.append("%s counts %d triangle(s), the delivered "
                                "measurement counts %d"
                                % (level, counted, shipped_triangles))
        ratio = _number(artifact.get("ratio_actual"), "%s.ratio_actual" % level,
                        problems, minimum=0.0, maximum=1.0)
        requested = _number(artifact.get("ratio_requested"), "%s.ratio_requested" % level,
                            problems, minimum=0.0, maximum=1.0)
        if ratio is not None and requested not in (None, 0.0):
            expected = float(requested)
            if not (expected * 0.9 <= ratio <= expected * 1.1):
                problems.append("%s holds %.4f of the master's triangles, outside the "
                                "%.0f%% intent" % (level, ratio, expected * 100.0))
        # Material parity with the master, not an absolute count. A master that
        # carries no material cannot hand one to its derivative: requiring one
        # failed the packaged E2E on a geometry-only Hunyuan3D asset while the
        # master itself passed. A derivative that invents a material is still a
        # contradiction, and so is dropping one the master has.
        lod_materials = _int(artifact.get("materials"), "%s.materials" % level, problems)
        master_materials = artifact.get("master_materials")
        if master_materials is None:
            # Evidence from before the parity rule: no baseline was recorded, so
            # the strict rule stays in force rather than being relaxed blindly.
            if lod_materials is not None and lod_materials < 1:
                problems.append("%s carries no material evidence" % level)
        else:
            baseline = _int(master_materials, "%s.master_materials" % level, problems)
            if baseline is not None and lod_materials is not None:
                if baseline > 0 and lod_materials < 1:
                    problems.append("%s carries no material although the master "
                                    "carries %d" % (level, baseline))
                elif lod_materials > baseline:
                    problems.append("%s carries %d material(s), more than the "
                                    "master's %d" % (level, lod_materials, baseline))
                elif lod_materials != baseline:
                    problems.append("%s carries %d of the master's %d "
                                    "material(s)" % (level, lod_materials, baseline))
        channels = artifact.get("uv_channels")
        if not isinstance(channels, list) or not channels:
            problems.append("%s carries no UV channel evidence" % level)
        else:
            # Only names count. A report is JSON read from disk, so a nested list
            # must be reported, not thrown at the set arithmetic below.
            named = [c for c in channels if isinstance(c, str)]
            if len(named) != len(channels):
                problems.append("%s records a UV channel that is not a name" % level)
            master_channels = artifact.get("master_uv_channels")
            if isinstance(master_channels, list):
                wanted = [c for c in master_channels if isinstance(c, str)]
                if len(wanted) != len(master_channels):
                    problems.append("%s records a master UV channel that is not a "
                                    "name" % level)
                missing = sorted(set(wanted) - set(named))
                if missing:
                    problems.append("%s drops the master's UV channel(s) %s"
                                    % (level, ", ".join(missing)))
        if not _is_hex64(artifact.get("sha256")):
            problems.append("%s artifact digest is not a sha256" % level)

    # --- one material verdict -------------------------------------------
    # The producer records one material verdict for the run. When it is there,
    # it must agree with itself and with the headline the report publishes: a
    # geometry-only asset is geometry-correct, never production-ready. Reports
    # written before this block existed are not reread under a stricter rule.
    material_profile = report.get("material_profile")
    if isinstance(material_profile, dict):
        geometry_only = material_profile.get("geometry_only")
        profile_master = _int(material_profile.get("master_materials"),
                              "material_profile.master_materials", problems)
        if not isinstance(geometry_only, bool):
            problems.append("the material profile does not say whether the source "
                            "is geometry-only")
        if material_profile.get("parity") is not True:
            problems.append("the material profile does not report LOD material parity")
        if geometry_only is True and profile_master not in (None, 0):
            problems.append("the material profile calls a master with %d "
                            "material(s) geometry-only" % profile_master)
        if geometry_only is False and profile_master == 0:
            # The flag says the master carries material and the count says it
            # carries none. That is the contradiction; readiness is not claimed.
            problems.append("the material profile is not geometry-only, yet its "
                            "master carries no material")
        claimed = report.get("quality_rating")
        if geometry_only is True and claimed in ("PRODUCTION_READY", "AAA_GAME_READY"):
            problems.append("a geometry-only asset is reported as %r" % (claimed,))
        # Production readiness is a claim about the whole run, so the report must
        # already carry the evidence for it. A block that says "ready" while the
        # rating says NEEDS_REVIEW, while parity is incomplete, or without an
        # accepted geometry verdict is contradicted here.
        if material_profile.get("production_ready") is True:
            if geometry_only is True:
                problems.append("the material profile calls a geometry-only asset "
                                "production-ready")
            if material_profile.get("parity") is not True:
                problems.append("the material profile calls an asset production-ready "
                                "without complete LOD material parity")
            basis = _dict(material_profile.get("readiness_basis"))
            if not basis:
                # Readiness is a claim about the whole run, so the evidence for
                # it must be there. An absent or empty basis is not a pass.
                problems.append("the material profile claims production readiness "
                                "without a readiness basis")
            else:
                if basis.get("geometry_accepted") is not True:
                    problems.append("the material profile calls an asset production-ready "
                                    "without an accepted geometry verdict")
                if basis.get("parity_complete") is not True:
                    problems.append("the material profile calls an asset production-ready "
                                    "without complete LOD material parity")
            if claimed not in ("PRODUCTION_READY", "AAA_GAME_READY"):
                problems.append("the material profile calls an asset production-ready "
                                "while the quality rating is %r" % (claimed,))
        # The run-level verdict and the per-artifact measurements describe the
        # same files. A report that carries both and disagrees with itself is
        # contradicted here instead of letting a reader pick the kinder number.
        profile_levels = _dict(material_profile.get("levels"))
        profile_channels = material_profile.get("master_uv_channels")
        for level in LOD_LEVELS:
            artifact_row = _dict(_dict(_dict(cleanup.get("levels")).get(level)).get("artifact"))
            level_row = _dict(profile_levels.get(level))
            if not level_row:
                problems.append("the material profile omits %s" % level)
                continue
            if level_row.get("parity") is not True:
                problems.append("the material profile records a %s parity failure "
                                "(- a run-level parity of true contradicts it)" % level)
            if artifact_row:
                if artifact_row.get("materials") != level_row.get("materials"):
                    problems.append("the material profile records %r material(s) for %s, "
                                    "the artifact %r" % (level_row.get("materials"), level,
                                                         artifact_row.get("materials")))
                artifact_master = artifact_row.get("master_materials")
                if artifact_master is not None and profile_master is not None \
                        and artifact_master != profile_master:
                    problems.append("the material profile records %d master material(s), "
                                    "the %s artifact %r"
                                    % (profile_master, level, artifact_master))
                artifact_channels = artifact_row.get("master_uv_channels")
                if isinstance(artifact_channels, list) and isinstance(profile_channels, list) \
                        and artifact_channels != profile_channels:
                    problems.append("the material profile records master UV channels %r, "
                                    "the %s artifact %r"
                                    % (profile_channels, level, artifact_channels))

    # --- AO gate and bake ------------------------------------------------
    gate = _dict(_dict(stages.get("atlas_gate")).get("state"))
    if gate.get("state") != "UV1_VERIFIED":
        problems.append("the AO gate is not verified (%r)" % (gate.get("state"),))
    checks = _dict(gate.get("checks"))
    if not checks:
        problems.append("the AO gate carries no individual checks")
    failed_checks = sorted(name for name, value in checks.items() if value is not True)
    if failed_checks:
        problems.append("the AO gate has failed checks: %s" % ", ".join(failed_checks))
    if packed_digest and gate.get("topology_digest") != packed_digest:
        problems.append("the AO gate is bound to a different topology than the packed atlas")

    ao = _dict(_dict(stages.get("ao_bake")).get("stats"))
    if not ao:
        problems.append("the report carries no AO evidence")
    deliverables = _dict(report.get("deliverables"))
    ao_required = deliverables.get("ao_required") is True
    ordering = _dict(ao.get("ordering"))
    if ao_required:
        _flag(ao, "baked", "ao_bake.baked", problems)
        _flag(ao, "attempted", "ao_bake.attempted", problems)
    if ao.get("baked") is True:
        if ordering.get("baked_after_export") is not True:
            problems.append("the AO bake does not record that it ran after export")
        if ordering.get("gate_state") != "UV1_VERIFIED":
            problems.append("the AO bake records gate state %r"
                            % (ordering.get("gate_state"),))
        if packed_digest and ordering.get("topology_digest") != packed_digest:
            problems.append("the AO bake is bound to a different topology than the atlas")
        saved = ao.get("saved_sha256")
        if not _is_hex64(saved):
            problems.append("the AO bake records no artifact digest")
        else:
            registered = _dict(_dict(deliverables.get("state")).get("ao.png"))
            if registered.get("sha256") != saved:
                problems.append("the report's ao.png row is not the file the bake wrote")
        for field in ("uv_layer_verified", "albedo_unchanged", "reload_verified"):
            if ao.get(field) is not True:
                problems.append("the AO bake does not record %s" % field)
    elif ao_required:
        problems.append("the run requires an AO artifact but records no bake")

    # --- triangle accounting --------------------------------------------
    accounting = _dict(report.get("geometry_accounting"))
    if not accounting:
        problems.append("the report carries no triangle reconciliation")
    _flag(accounting, "reconciled", "geometry_accounting.reconciled", problems)
    if accounting.get("problems"):
        problems.append("the triangle reconciliation recorded problems: %r"
                        % (accounting.get("problems"),))
    rows = _dict(accounting.get("rows"))
    for role, name in (("master", "clean_master.glb"), ("lod1", "vehicle_lod1.glb"),
                       ("lod2", "vehicle_lod2.glb"), ("collider", "clean_collider.glb")):
        row = _dict(rows.get(role))
        if not row:
            problems.append("the triangle reconciliation omits %s" % role)
            continue
        if row.get("artifact") != name:
            problems.append("the %s reconciliation names %r, not %r"
                            % (role, row.get("artifact"), name))
        blender = _int(row.get("blender_triangles"), "%s.blender_triangles" % role, problems)
        exported = _int(row.get("exported_triangles"), "%s.exported_triangles" % role,
                        problems, minimum=1)
        if blender is not None and exported is not None and blender != exported:
            problems.append("%s: Blender counted %d triangles, the exported primitives "
                            "hold %d" % (role, blender, exported))
        if row.get("delta") not in (0,) or isinstance(row.get("delta"), bool):
            problems.append("%s reconciliation delta is not zero (%r)"
                            % (role, row.get("delta")))
        if row.get("reconciled") is not True:
            problems.append("%s reconciliation is not marked reconciled" % role)

    # --- delivered geometry ---------------------------------------------
    delivered = _dict(report.get("delivered_geometry"))
    if delivered.get("problems"):
        problems.append("the delivered-geometry measurement recorded problems: %r"
                        % (delivered.get("problems"),))
    artifacts = _dict(delivered.get("artifacts"))
    for name in REQUIRED_DELIVERABLES:
        measured = _dict(artifacts.get(name))
        if not measured:
            problems.append("no delivered degeneracy measurement for %s" % name)
            continue
        below = _dict(measured.get("below"))
        count = _int(below.get("below_1e-8"), "%s.below_1e-8" % name, problems)
        if count not in (None, 0):
            problems.append("%s ships %d triangle(s) below 1e-8" % (name, count))
        # A non-finite triangle is a shipped defect, not a tolerated outlier:
        # Rust has always refused one, and the reconciliation leaves those
        # triangles out of its denominator, so nothing else here would notice.
        non_finite = _int(measured.get("non_finite_triangles"),
                          "%s.non_finite_triangles" % name, problems)
        if non_finite not in (None, 0):
            problems.append("%s ships %d non-finite triangle(s)" % (name, non_finite))
        triangles = _int(measured.get("triangles"), "%s.triangles" % name,
                         problems, minimum=1)
        # The same count is stated by the reconciliation row; a report that says
        # two different things about one file is refused rather than averaged.
        reconciled = _dict(rows.get(DELIVERABLE_ROLES.get(name))).get("exported_triangles")
        if triangles is not None and isinstance(reconciled, int) \
                and not isinstance(reconciled, bool) and triangles != reconciled:
            problems.append("%s: the delivered measurement counts %d triangle(s), "
                            "the reconciliation row %d" % (name, triangles, reconciled))

    # The score is computed from the scene the pipeline measured, so that count
    # is evidence too. A diagnostic stage that resets the blend file can leave a
    # smaller LOD behind as "post_clean"; a report that claims one is describing
    # a scene that is not the master it ships.
    counts = _dict(report.get("triangle_counts"))
    post_clean = _int(counts.get("post_clean"), "triangle_counts.post_clean",
                     problems, minimum=1)
    master_triangles = _dict(rows.get("master")).get("exported_triangles")
    if post_clean is not None and isinstance(master_triangles, int) \
            and not isinstance(master_triangles, bool) and post_clean != master_triangles:
        problems.append("the scene measured after processing holds %d triangle(s), the "
                        "validated master %d" % (post_clean, master_triangles))

    if spec["ao_provenance"]:
        problems.extend(ao_provenance_problems(report))
    if spec["lod_visual"]:
        problems.extend(lod_visual_problems(report))

    # --- deliverable agreement ------------------------------------------
    required = deliverables.get("required")
    if required != list(REQUIRED_DELIVERABLES):
        problems.append("the report's required deliverable set is %r, not %r"
                        % (required, list(REQUIRED_DELIVERABLES)))
    state = _dict(deliverables.get("state"))
    for name in REQUIRED_DELIVERABLES:
        row = _dict(state.get(name))
        if row.get("exists") is not True:
            problems.append("the report does not record %s as written" % name)
            continue
        if not _is_hex64(row.get("sha256")):
            problems.append("the report's %s row carries no digest" % name)
        _int(row.get("bytes"), "%s.bytes" % name, problems, minimum=1)
    degeneracy = _dict(report.get("degeneracy")).get("delivered")
    if _dict(degeneracy).get("problems"):
        problems.append("the report's degeneracy block recorded problems: %r"
                        % (_dict(degeneracy).get("problems"),))
    return problems


# ============================================================================
# Reporting assembly
# ============================================================================

def lod_visual_problems(report):
    """The 1.5 contract also requires the measured LOD visual gate."""
    stages = _dict(report.get("stages"))
    stage = _dict(stages.get("lod_visual"))
    visual = _dict(stage.get("stats"))
    if not visual:
        return ["the run carries no LOD visual-gate evidence, so LOD visual "
                "acceptance is unproven"]
    problems = []
    # The stage's own status is checked, not inferred from the presence of a
    # stats block: a record pasted into a report by anything other than the
    # pipeline stage is a claim about a gate that did not run.
    if stage.get("status") != "completed":
        problems.append("the LOD visual stage is recorded as %r, not completed"
                        % (stage.get("status"),))
    state = _dict(_dict(report.get("deliverables")).get("state"))
    sources = {}
    for name in ("clean_master.glb", "vehicle_lod1.glb", "vehicle_lod2.glb"):
        row = _dict(state.get(name))
        sources[name] = {"sha256": row.get("sha256"), "bytes": row.get("bytes")}
    return problems + nexora_lod_visual.visual_evidence_problems(visual, sources, state)


def ao_provenance_problems(report):
    """Is the AO bake reproducible from what the report records?

    The previous contract proved the map was baked, bound to the exported atlas
    and shipped as the file the bake wrote. It did not record the configuration,
    so an independent bake could not be recreated - which is exactly the failure
    the AO investigation measured. This checks the provenance record that closes
    that gap, binding it to the run, the master bytes, the export topology and
    the delivered image.
    """
    problems = []
    stages = _dict(report.get("stages"))
    ao = _dict(_dict(stages.get("ao_bake")).get("stats"))
    deliverables = _dict(report.get("deliverables"))
    required = deliverables.get("ao_required") is True
    baked = ao.get("baked") is True
    if not required and not baked:
        return problems
    config = _dict(ao.get("configuration"))
    if not config:
        return ["the AO bake records no configuration provenance, so its "
                "result cannot be reproduced"]
    if config.get("schema") != AO_CONFIG_SCHEMA:
        problems.append("unsupported AO configuration schema %r (expected %s)"
                        % (config.get("schema"), AO_CONFIG_SCHEMA))
    digest = ao.get("configuration_digest")
    if not _is_hex64(digest):
        problems.append("the AO configuration is not bound to a digest (%r)" % (digest,))
    else:
        recomputed = hashlib.sha256(canonical_json_bytes(config)).hexdigest()
        if recomputed != digest:
            problems.append("the AO configuration digest does not match the "
                            "configuration it claims to describe")
    run_id = _dict(report.get("run")).get("run_id")
    if config.get("run_id") != run_id:
        problems.append("the AO configuration belongs to run %r, not %r"
                        % (config.get("run_id"), run_id))

    geometry = _dict(config.get("geometry"))
    master_row = _dict(_dict(deliverables.get("state")).get("clean_master.glb"))
    if not geometry.get("master_sha256"):
        problems.append("the AO configuration names no master digest")
    elif geometry.get("master_sha256") != master_row.get("sha256"):
        problems.append("the AO configuration was baked against a different "
                        "clean_master.glb than the one that ships")
    if geometry.get("master_bytes") != master_row.get("bytes"):
        problems.append("the AO configuration records master size %r, the "
                        "delivered file is %r"
                        % (geometry.get("master_bytes"), master_row.get("bytes")))
    export_digest = _dict(_dict(stages.get("final_topology")).get("at_export")).get("digest")
    if not geometry.get("topology_digest"):
        problems.append("the AO configuration names no topology identity")
    elif geometry.get("topology_digest") != export_digest:
        problems.append("the AO configuration was baked on a different topology "
                        "than the exported mesh")
    if geometry.get("source") != "exported_glb":
        problems.append("the AO bake did not run against the exported file (%r)"
                        % (geometry.get("source"),))
    included = geometry.get("objects_included")
    if not isinstance(included, list) or not included:
        problems.append("the AO configuration names no baked objects")
    elif geometry.get("objects_included_count") != len(included):
        problems.append("the AO configuration's object count does not match its "
                        "object list")
    if not isinstance(geometry.get("objects_excluded"), list):
        problems.append("the AO configuration does not state its exclusions")

    uv = _dict(config.get("uv"))
    if not uv.get("channel"):
        problems.append("the AO configuration names no bake channel")
    if uv.get("verified") is not True:
        problems.append("the AO bake did not verify its channel")

    sampling = _dict(config.get("sampling"))
    _int(sampling.get("samples"), "ao.configuration.sampling.samples", problems, minimum=1)
    ao_block = _dict(config.get("ao"))
    _number(ao_block.get("distance"), "ao.configuration.ao.distance", problems,
            minimum=1e-9)
    _number(ao_block.get("margin"), "ao.configuration.ao.margin", problems, minimum=0.0)
    if not ao_block.get("margin_type"):
        problems.append("the AO configuration records no margin type")
    _number(ao_block.get("factor"), "ao.configuration.ao.factor", problems,
            minimum=1e-9, maximum=1.0)
    engine = _dict(config.get("engine"))
    if engine.get("render_engine") != "CYCLES":
        problems.append("the AO configuration records engine %r, not CYCLES"
                        % (engine.get("render_engine"),))
    if engine.get("device") not in ("CPU", "GPU"):
        problems.append("the AO configuration records device %r"
                        % (engine.get("device"),))
    image = _dict(config.get("image"))
    _int(image.get("width"), "ao.configuration.image.width", problems, minimum=64)
    _int(image.get("height"), "ao.configuration.image.height", problems, minimum=64)
    if not image.get("color_space"):
        problems.append("the AO configuration records no colour space")
    ordering = _dict(config.get("ordering"))
    if ordering.get("baked_after_uv1_gate") is not True:
        problems.append("the AO configuration does not record that it ran after "
                        "the UV1 gate")
    execution = _dict(config.get("execution"))
    if execution.get("used_exported_glb") is not True:
        problems.append("the AO configuration does not record the exported GLB "
                        "as its input")
    for key in ("started_at", "finished_at"):
        if not execution.get(key):
            problems.append("the AO configuration records no %s time" % key)
    _number(execution.get("seconds"), "ao.configuration.execution.seconds",
            problems, minimum=0.0)
    output = _dict(config.get("output"))
    ao_digest = _dict(_dict(deliverables.get("state")).get("ao.png")).get("sha256")
    if not output.get("image_sha256"):
        problems.append("the AO configuration names no output digest")
    elif output.get("image_sha256") != ao_digest:
        problems.append("the AO configuration describes a different image than "
                        "the delivered ao.png")
    return problems


def degeneracy_evidence(clean_stats, repair_stats, delivered):
    """The report's explicit, versioned degeneracy block.

    Each field names what it measures, so no reader has to interpret a bare
    number as "the delivered asset is clean".
    """
    clean_stats = clean_stats if isinstance(clean_stats, dict) else {}
    repair_stats = repair_stats if isinstance(repair_stats, dict) else {}
    delivered = delivered if isinstance(delivered, dict) else {}
    master = (delivered.get("artifacts") or {}).get("clean_master.glb") or {}
    return {
        "policy": DEGENERACY_POLICY,
        "pre_repair": {
            "scope": "input mesh, before cleanup (object-local area, < threshold)",
            "faces_removed": clean_stats.get("degenerate_faces_removed"),
            "faces_remaining_after_clean": clean_stats.get("degenerate_faces_after"),
            "measured_in": "stage.clean",
        },
        "post_repair": {
            "scope": "working mesh after repair and the sliver sweep",
            "faces_removed_by_sweep": (repair_stats.get("degenerate_sweep") or {}).get(
                "faces_removed"),
            "faces_remaining": (repair_stats.get("degenerate_sweep") or {}).get(
                "faces_remaining"),
        },
        "delivered": {
            "scope": "each exported GLB, world-space triangles measured after export",
            "measured": bool(delivered.get("measured")),
            "master": master or None,
            "artifacts": delivered.get("artifacts") or {},
            "problems": delivered.get("problems") or [],
        },
    }
