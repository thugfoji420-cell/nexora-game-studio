#!/usr/bin/env python3
"""Verify a report's LOD0 (master artifact) evidence against the actual bytes.

The scorer judges a report. This tool judges the *artifact*: it reads
``clean_master.glb`` from the supplied directory, hashes the real bytes, parses
the geometry itself, counts the triangles, and compares all of that with every
count and digest the report claims.

Why it exists
-------------
`_resolve_lod0_reference` (contract 2.1) can only establish that a report is
*internally consistent*: it reads JSON, and JSON can be written by hand. Tier A
and Tier B evidence both name a sha256; this tool is what turns that claim into
a proof by hashing the file. A consistent forgery passes the scorer and fails
here — deliberately, loudly, and with the contradiction named.

Geometry scope (identical to `nexora_evidence.measure_glb_degeneracy`)
----------------------------------------------------------------------
The authoritative delivered triangle count is the one the producer measured from
the GLB, so this reader reproduces that reader's scope rather than inventing a
new one:

* instances are walked from the glTF default scene through node children, with
  each instance's composed world matrix; a node reached twice is an error;
* every primitive of every instantiated mesh is counted, ``mode`` must be
  triangles (4) — strips, fans and points are **unsupported**, not guessed;
* a primitive is indexed when it declares ``indices`` (any integer component
  type), otherwise its POSITION order is the index list;
* the index list must be a whole number of triangles and every index must be in
  range;
* only triangles with finite world-space positions are counted, exactly as the
  producer counts them (a non-finite triangle is reported, not silently kept);
* node transforms, node scale and Y-up conversion do not change a count, so
  they are applied for degeneracy-style measurements and irrelevant here;
* unreferenced meshes are never counted (they are not in the scene);
* morph targets are not applied, sparse accessors are unsupported, external
  buffers are unsupported, and any compressed-geometry extension
  (Draco/meshopt) makes the file unverifiable rather than counted wrong.

A file this tool cannot count gets ``UNVERIFIABLE`` — never ``VERIFIED``.

Usage
-----
    python scripts/verify_lod0_evidence.py --report REPORT.json --dir ARTIFACTS
    python scripts/verify_lod0_evidence.py --report REPORT.json --dir ARTIFACTS --json

Exit codes: 0 VERIFIED, 2 MISSING, 3 INVALID, 4 CONTRADICTED, 5 UNVERIFIABLE.

The tool is read-only: it never writes into the artifacts directory, never
imports production scoring, and never runs Blender.
"""

import argparse
import hashlib
import json
import math
import os
import pathlib
import struct
import sys

CONTRACT = "nexora-score-evidence/2.1"
VERIFIER_POLICY = "nexora-lod0-verification/1.0"
MASTER_ARTIFACT = "clean_master.glb"

VERIFIED = "VERIFIED"
MISSING = "MISSING"
INVALID = "INVALID"
CONTRADICTED = "CONTRADICTED"
UNVERIFIABLE = "UNVERIFIABLE"

EXIT_CODES = {VERIFIED: 0, MISSING: 2, INVALID: 3, CONTRADICTED: 4, UNVERIFIABLE: 5}

GLB_MAGIC = 0x46546C67
CHUNK_JSON = 0x4E4F534A
CHUNK_BIN = 0x004E4942
FLOAT = 5126
INDEX_COMPONENTS = {5121: ("B", 1), 5123: ("H", 2), 5125: ("I", 4)}
TRIANGLES_MODE = 4
COMPRESSED_EXTENSIONS = ("KHR_draco_mesh_compression", "EXT_meshopt_compression",
                         "KHR_meshopt_compression")


class GlbInvalid(Exception):
    """The file is not a readable GLB under the supported profile."""


class GlbUnsupported(Exception):
    """The file is readable, but its geometry cannot be reproduced here."""


# --------------------------------------------------------------------------- io
def _sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _is_sha256(value):
    return (isinstance(value, str) and len(value) == 64
            and all(character in "0123456789abcdef" for character in value))


def _int(value, minimum=None):
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        number = value
    elif isinstance(value, float) and math.isfinite(value) and value == int(value):
        number = int(value)
    else:
        return None
    if minimum is not None and number < minimum:
        return None
    return number


def _dict(node):
    return node if isinstance(node, dict) else {}


def _text(node):
    return node if isinstance(node, str) and node.strip() else None


# ------------------------------------------------------------------------- glb
def _load_glb(data):
    if not isinstance(data, (bytes, bytearray)):
        data = pathlib.Path(data).read_bytes()
    data = bytes(data)
    if len(data) < 12:
        raise GlbInvalid("file is shorter than a GLB header")
    magic, version, declared = struct.unpack_from("<III", data, 0)
    if magic != GLB_MAGIC:
        raise GlbInvalid("not a GLB file (bad magic)")
    if version != 2:
        raise GlbUnsupported("unsupported GLB version %s" % version)
    if declared != len(data):
        raise GlbInvalid("declared length %d != file size %d" % (declared, len(data)))
    offset = 12
    gltf = None
    binary = b""
    while offset + 8 <= len(data):
        length, kind = struct.unpack_from("<II", data, offset)
        offset += 8
        end = offset + length
        if end > len(data):
            raise GlbInvalid("chunk runs past the end of the file")
        payload = data[offset:end]
        if kind == CHUNK_JSON:
            if gltf is not None:
                raise GlbInvalid("more than one JSON chunk")
            try:
                gltf = json.loads(payload.decode("utf-8"))
            except (UnicodeDecodeError, ValueError) as exc:
                raise GlbInvalid("the JSON chunk is not valid JSON: %s" % exc)
        elif kind == CHUNK_BIN:
            if binary:
                raise GlbInvalid("more than one binary chunk")
            binary = payload
        else:
            raise GlbInvalid("unsupported GLB chunk type 0x%08X" % kind)
        offset = end
    if offset != len(data):
        raise GlbInvalid("trailing bytes after the last chunk")
    if not isinstance(gltf, dict):
        raise GlbInvalid("the JSON chunk is not an object")
    return gltf, binary, len(data)


def _check_extensions(gltf):
    for key in ("extensionsRequired", "extensionsUsed"):
        used = gltf.get(key) or []
        if not isinstance(used, list):
            raise GlbInvalid("%s is not an array" % key)
        for name in used:
            if name in COMPRESSED_EXTENSIONS:
                raise GlbUnsupported("%s is used; compressed geometry cannot be "
                                     "counted from the file" % name)


def _accessor(gltf, binary, index, label):
    accessors = gltf.get("accessors")
    if not isinstance(accessors, list) or not accessors:
        raise GlbInvalid("glTF has no accessors")
    if isinstance(index, bool) or not isinstance(index, int) or index < 0:
        raise GlbInvalid("%s index is not a non-negative integer" % label)
    if index >= len(accessors):
        raise GlbInvalid("%s refers to accessor %d of %d" % (label, index, len(accessors)))
    accessor = accessors[index]
    if not isinstance(accessor, dict):
        raise GlbInvalid("accessor %d is not an object" % index)
    if "sparse" in accessor:
        raise GlbUnsupported("accessor %d is sparse" % index)
    count = accessor.get("count")
    if isinstance(count, bool) or not isinstance(count, int) or count < 0:
        raise GlbInvalid("accessor %d count is not a non-negative integer" % index)
    views = gltf.get("bufferViews")
    if not isinstance(views, list) or not views:
        raise GlbInvalid("glTF has no bufferViews")
    view_index = accessor.get("bufferView")
    if isinstance(view_index, bool) or not isinstance(view_index, int) or view_index < 0:
        raise GlbInvalid("accessor %d has no bufferView" % index)
    if view_index >= len(views):
        raise GlbInvalid("accessor %d refers to bufferView %d of %d"
                         % (index, view_index, len(views)))
    view = views[view_index]
    if not isinstance(view, dict):
        raise GlbInvalid("bufferView %d is not an object" % view_index)
    if view.get("buffer", 0) != 0:
        raise GlbInvalid("bufferView %d refers to an external buffer" % view_index)
    component = accessor.get("componentType")
    if component == FLOAT:
        fmt, size, components = "f", 4, {"SCALAR": 1, "VEC2": 2, "VEC3": 3}.get(
            accessor.get("type"))
        if components is None:
            raise GlbUnsupported("accessor %d is %r, not a supported float type"
                                 % (index, accessor.get("type")))
    elif component in INDEX_COMPONENTS:
        fmt, size = INDEX_COMPONENTS[component]
        components = 1
        if accessor.get("type") != "SCALAR":
            raise GlbInvalid("accessor %d is an index accessor but not SCALAR" % index)
    else:
        raise GlbUnsupported("accessor %d has componentType %r" % (index, component))
    element = size * components
    view_offset = view.get("byteOffset", 0)
    view_length = view.get("byteLength")
    if (isinstance(view_offset, bool) or not isinstance(view_offset, int)
            or isinstance(view_length, bool) or not isinstance(view_length, int)):
        raise GlbInvalid("bufferView %d has a non-integer offset/length" % view_index)
    if view_offset < 0 or view_length < 0 or view_offset + view_length > len(binary):
        raise GlbInvalid("bufferView %d runs past the binary chunk" % view_index)
    stride = view.get("byteStride") or element
    if not isinstance(stride, int) or stride < element:
        raise GlbInvalid("bufferView %d has an invalid byteStride" % view_index)
    accessor_offset = accessor.get("byteOffset", 0)
    if isinstance(accessor_offset, bool) or not isinstance(accessor_offset, int) \
            or accessor_offset < 0:
        raise GlbInvalid("accessor %d has a non-integer byteOffset" % index)
    base = view_offset + accessor_offset
    if count and base + (count - 1) * stride + element > min(view_offset + view_length,
                                                             len(binary)):
        raise GlbInvalid("accessor %d reads past bufferView %d" % (index, view_index))
    if count and base < 0:
        raise GlbInvalid("accessor %d has a negative base offset" % index)
    return [struct.unpack_from("<" + fmt * components, binary, base + i * stride)
            for i in range(count)]


def _mat4_multiply(a, b):
    out = [0.0] * 16
    for column in range(4):
        for row in range(4):
            out[column * 4 + row] = sum(a[k * 4 + row] * b[column * 4 + k]
                                        for k in range(4))
    return out


def _node_matrix(node, index):
    if not isinstance(node, dict):
        raise GlbInvalid("node %d is not an object" % index)
    if "matrix" in node:
        values = node["matrix"]
        if (not isinstance(values, list) or len(values) != 16
                or any(isinstance(v, bool) or not isinstance(v, (int, float))
                       for v in values)):
            raise GlbInvalid("node %d matrix is not 16 numbers" % index)
        return [float(v) for v in values]
    scale = node.get("scale", [1.0, 1.0, 1.0])
    if not isinstance(scale, list) or len(scale) != 3:
        raise GlbInvalid("node %d scale is invalid" % index)
    return [float(scale[0]), 0.0, 0.0, 0.0,
            0.0, float(scale[1]), 0.0, 0.0,
            0.0, 0.0, float(scale[2]), 0.0,
            0.0, 0.0, 0.0, 1.0]


def _scene_instances(gltf):
    nodes = gltf.get("nodes") or []
    if not isinstance(nodes, list):
        raise GlbInvalid("glTF nodes is not an array")
    meshes = gltf.get("meshes")
    if not isinstance(meshes, list) or not meshes:
        raise GlbInvalid("GLB declares no meshes")
    scenes = gltf.get("scenes")
    if scenes is None:
        # A GLB without a scene has no default scene to render; counting every
        # node would describe a file that is not what the exporter writes.
        raise GlbInvalid("glTF declares no scenes; there is no default scene to count")
    else:
        if not isinstance(scenes, list) or not scenes:
            raise GlbInvalid("glTF declares no scenes")
        default = gltf.get("scene", 0)
        if isinstance(default, bool) or not isinstance(default, int) or default >= len(scenes):
            raise GlbInvalid("glTF default scene index is invalid")
        scene = scenes[default]
        if not isinstance(scene, dict):
            raise GlbInvalid("scene is not an object")
        roots = scene.get("nodes", [])
        if not isinstance(roots, list):
            raise GlbInvalid("scene nodes is not an array")
    instances = []
    seen = set()
    # Iterative, not recursive: a hostile publication can nest more nodes than
    # Python's recursion limit, and a RecursionError would crash the verifier
    # instead of refusing the file. Depth-first order and the "reached twice"
    # rule are unchanged.
    stack = list(reversed(roots))
    while stack:
        index = stack.pop()
        if isinstance(index, bool) or not isinstance(index, int) or index < 0:
            raise GlbInvalid("node index %r is invalid" % (index,))
        if index >= len(nodes):
            raise GlbInvalid("node index %d of %d" % (index, len(nodes)))
        if index in seen:
            raise GlbInvalid("node %d is reached twice (cycle or second parent)" % index)
        seen.add(index)
        node = nodes[index]
        mesh = node.get("mesh")
        if mesh is not None:
            if isinstance(mesh, bool) or not isinstance(mesh, int) or not 0 <= mesh < len(meshes):
                raise GlbInvalid("node %d refers to mesh %r" % (index, mesh))
            instances.append({"node": index, "mesh": mesh,
                              "name": node.get("name") or "node%d" % index})
        children = node.get("children", [])
        if not isinstance(children, list):
            raise GlbInvalid("node %d children is not an array" % index)
        stack.extend(reversed(children))
    if not instances:
        raise GlbInvalid("the scene contains no mesh instance")
    return instances, meshes


def _check_buffers(gltf, binary=None):
    """A GLB may not point its geometry at a file this verifier cannot see.

    The glTF specification gives a GLB's first buffer the embedded BIN chunk and
    no uri. A buffer that declares a uri may be read from elsewhere by another
    loader, so counting the embedded chunk would describe a different mesh than
    the one that renders. That is loader-dependent, therefore unverifiable.
    """
    buffers = gltf.get("buffers")
    if not isinstance(buffers, list) or not buffers:
        raise GlbInvalid("glTF declares no buffers")
    for index, buffer in enumerate(buffers):
        if not isinstance(buffer, dict):
            raise GlbInvalid("buffer %d is not an object" % index)
        uri = buffer.get("uri")
        if uri not in (None, ""):
            raise GlbInvalid("buffer %d declares the external uri %r, so its geometry does "
                             "not come from this file" % (index, uri))
    # The first buffer is the BIN chunk. A length that disagrees with the chunk
    # describes a different file than the one being counted.
    declared = buffers[0].get("byteLength")
    if binary is not None and isinstance(declared, int) and not isinstance(declared, bool):
        if declared > len(binary) or len(binary) - declared > 3:
            raise GlbInvalid("buffer 0 declares %d bytes but the BIN chunk holds %d"
                             % (declared, len(binary)))


def count_triangles(data):
    """Count the delivered triangles, at the producer's scope, from bytes or a path."""
    if isinstance(data, (bytes, bytearray)):
        return count_triangles_bytes(bytes(data))
    return count_triangles_bytes(pathlib.Path(data).read_bytes())


def count_triangles_bytes(data):
    """Count triangles from bytes already read, so identity and geometry agree.

    Verifying by path reads the artifact twice — once to hash it, once to parse
    it — and a file swapped between those reads would be identified by one set of
    bytes and counted from another. Passing the bytes makes that window
    impossible.
    """
    gltf, binary, total_bytes = _load_glb(data)
    _check_extensions(gltf)
    _check_buffers(gltf, binary)
    instances, meshes = _scene_instances(gltf)
    result = {"bytes": total_bytes, "triangles": 0, "finite_triangles": 0,
              "non_finite_triangles": 0, "primitives": 0, "indexed_primitives": 0,
              "non_indexed_primitives": 0, "instances": len(instances),
              "mode": TRIANGLES_MODE, "scope": "scene-instances/primitives/triangles",
              "reader": "nexora-verify-glb/1.0"}
    for instance in instances:
        mesh = meshes[instance["mesh"]]
        primitives = mesh.get("primitives") if isinstance(mesh, dict) else None
        if not isinstance(primitives, list) or not primitives:
            raise GlbInvalid("mesh %d declares no primitives" % instance["mesh"])
        for primitive_index, primitive in enumerate(primitives):
            if not isinstance(primitive, dict):
                raise GlbInvalid("primitive %d is not an object" % primitive_index)
            mode = primitive.get("mode", TRIANGLES_MODE)
            if mode != TRIANGLES_MODE:
                raise GlbUnsupported("primitive mode %r is not triangles; strips, fans and "
                                     "points cannot be counted as triangles" % (mode,))
            attributes = primitive.get("attributes")
            if not isinstance(attributes, dict) or "POSITION" not in attributes:
                raise GlbInvalid("primitive has no POSITION attribute")
            label = "%s primitive %d" % (instance["name"], primitive_index)
            positions = _accessor(gltf, binary, attributes["POSITION"], label + " POSITION")
            result["primitives"] += 1
            if "indices" in primitive:
                result["indexed_primitives"] += 1
                indices = [row[0] for row in _accessor(gltf, binary, primitive["indices"],
                                                        label + " indices")]
            else:
                result["non_indexed_primitives"] += 1
                indices = list(range(len(positions)))
            if len(indices) % 3:
                raise GlbInvalid("%s has %d indices, not whole triangles"
                                 % (label, len(indices)))
            if any(index < 0 or index >= len(positions) for index in indices):
                raise GlbInvalid("%s has an index outside POSITION" % label)
            for start in range(0, len(indices), 3):
                corners = [positions[indices[start + k]] for k in range(3)]
                result["triangles"] += 1
                if all(math.isfinite(float(value)) for corner in corners for value in corner):
                    result["finite_triangles"] += 1
                else:
                    result["non_finite_triangles"] += 1
    return result


# ------------------------------------------------------------------------ report
def _evidence(report):
    """The LOD0 evidence a report carries, by tier, with every recorded claim."""
    stages = _dict(report.get("stages"))
    lod = _dict(stages.get("lod_generation"))
    stats = _dict(lod.get("stats"))
    paths = _dict(lod.get("lod_paths"))
    counts = _dict(stats.get("lod_triangles"))
    delivered = _dict(_dict(_dict(report.get("delivered_geometry")).get("artifacts"))
                      .get(MASTER_ARTIFACT))
    derivation = _dict(_dict(stats.get("lod_triangles_derivation")).get("levels"))
    binding = _dict(stats.get("lod0_artifact"))
    return {
        "lod_paths": paths,
        "lod0": _int(counts.get("lod0"), 1),
        "lod0_raw": counts.get("lod0"),
        "binding": binding,
        "delivered": delivered,
        "derivation": _dict(derivation.get("lod0")),
        "post_clean": _int(_dict(report.get("triangle_counts")).get("post_clean"), 1),
        "final_stats": _int(_dict(report.get("final_stats")).get("triangle_count"), 1),
    }


def _safe_artifact(directory, name):
    """Resolve one declared artifact name inside the directory, or refuse it."""
    root = pathlib.Path(directory).resolve()
    if os.path.isabs(name) or "/" in (name or "") or "\\" in (name or "") or ".." in (name or ""):
        return None, ("INVALID", "the artifact name %r is not a bare file name" % (name,))
    if _text(name) != MASTER_ARTIFACT:
        # A well-formed name that is not the master is a provenance contradiction,
        # not a syntax error: the evidence says LOD0 lives in another artifact.
        return None, ("CONTRADICTED", "the evidence binds LOD0 to %r, not the master artifact %r"
                      % (name, MASTER_ARTIFACT))
    target = root / name
    try:
        resolved = target.resolve(strict=False)
    except OSError as exc:
        return None, ("INVALID", "the artifact path cannot be resolved: %s" % exc)
    if root not in resolved.parents:
        return None, ("INVALID", "the artifact resolves outside the artifacts directory (%s)"
                      % resolved)
    if target.is_symlink():
        return None, ("INVALID", "%r is a symlink; evidence must name the real file" % name)
    if not target.exists():
        return None, ("MISSING", "the declared artifact %r is not present in %s"
                      % (name, root))
    if not target.is_file():
        return None, ("INVALID", "%r is not a regular file" % name)
    return target, None


def verify(report_path, directory):
    """Return the machine-readable outcome for one report and artifact directory."""
    outcome = {
        "policy": VERIFIER_POLICY,
        "contract": CONTRACT,
        "report": str(report_path),
        "directory": str(directory),
        "result": None,
        "tier": None,
        "artifact": None,
        "computed": None,
        "recorded": {},
        "checks": [],
        "reason": "",
        "warnings": [],
    }

    def note(name, ok, detail):
        outcome["checks"].append({"check": name, "ok": bool(ok), "detail": detail})
        return ok

    def finish(result, reason):
        outcome["result"] = result
        outcome["reason"] = reason
        return outcome

    try:
        report = json.loads(pathlib.Path(report_path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        return finish(INVALID, "the report is unreadable or not valid JSON: %s" % exc)
    if not isinstance(report, dict):
        return finish(INVALID, "the report is not a JSON object")

    evidence = _evidence(report)
    outcome["recorded"] = {
        "lod_paths_lod0": evidence["lod_paths"].get("lod0"),
        "lod0_triangles": evidence["lod0_raw"],
        "post_clean": evidence["post_clean"],
        "final_stats_triangle_count": evidence["final_stats"],
        "binding": evidence["binding"] or None,
        "delivered_master": evidence["delivered"] or None,
        "derivation_record": evidence["derivation"] or None,
    }

    declared = evidence["lod_paths"].get("lod0")
    if _text(declared) is None:
        note("lod0_declared", False, "the report records no lod_paths.lod0")
        return finish(MISSING, "the report does not say which artifact LOD0 is")
    if declared != "master":
        note("lod0_declared", False, "lod_paths.lod0 is %r, not 'master'" % (declared,))
        return finish(CONTRADICTED, "lod_paths.lod0 is %r; LOD0 is the master artifact only "
                                    "under the 'master' binding" % (declared,))
    note("lod0_declared", True, "lod_paths.lod0 == 'master'")

    if evidence["lod0"] is None:
        note("lod0_count", False, "lod_triangles.lod0 is missing or not a positive integer")
        return finish(MISSING, "the report records no usable LOD0 triangle count")
    note("lod0_count", True, "lod_triangles.lod0 = %s" % evidence["lod0"])

    binding = evidence["binding"]
    delivered = evidence["delivered"]
    derivation = evidence["derivation"]

    # A Tier A binding is a digest claim. Without its own sha256 it is malformed
    # evidence, even when some other record happens to carry a matching digest:
    # the tier would then be overstated by borrowing another tier's proof.
    if binding:
        if not _is_sha256(_text(binding.get("sha256"))):
            note("tier_a_digest", False, "the Tier A binding records no sha256 (%r)"
                 % (binding.get("sha256"),))
            return finish(INVALID, "the Tier A binding records no sha256, so it does not "
                                   "identify the artifact it claims to")
        problems = binding.get("problems")
        if isinstance(problems, list) and problems:
            note("tier_a_problems", False, "the binding reports its own problem: %s"
                 % "; ".join(str(problem) for problem in problems))
            return finish(CONTRADICTED, "the LOD0 artifact evidence contradicts itself: %s"
                          % "; ".join(str(problem) for problem in problems))
    if delivered:
        # `delivered_geometry` is keyed by artifact name, so a record whose own
        # path or role names another artifact is contradictory even when a Tier A
        # binding exists and the bytes match.
        delivered_path = _text(delivered.get("path"))
        delivered_role = _text(delivered.get("role"))
        if delivered_path not in (None, MASTER_ARTIFACT):
            note("delivered_identity", False,
                 "the delivered master record names %r" % (delivered_path,))
            return finish(CONTRADICTED, "the delivered master record describes %r, not %r"
                          % (delivered_path, MASTER_ARTIFACT))
        if delivered_role not in (None, "master"):
            note("delivered_identity", False,
                 "the delivered master record carries role %r" % (delivered_role,))
            return finish(CONTRADICTED, "the delivered master record carries role %r, not "
                                        "'master'" % (delivered_role,))
    if binding:
        outcome["tier"] = "ARTIFACT_BOUND"
        artifact_name = _text(binding.get("path"))
        if artifact_name is None:
            note("artifact_evidence", False, "lod0_artifact records no path")
            return finish(INVALID, "the Tier A binding records a digest and counts but names no "
                                   "artifact, so there is nothing to hash")
    elif delivered:
        outcome["tier"] = "DELIVERED_MASTER"
        artifact_name = _text(delivered.get("path")) or MASTER_ARTIFACT
    elif derivation:
        outcome["tier"] = "DELIVERED_MASTER"
        artifact_name = _text(derivation.get("source_file"))
    else:
        note("artifact_evidence", False,
             "no lod0_artifact, delivered master or derivation record identifies an artifact")
        return finish(MISSING, "the report carries no artifact-bound LOD0 evidence (report-internal "
                               "only), so no artifact can be verified")

    path, refusal = _safe_artifact(directory, artifact_name)
    if path is None:
        note("artifact_path", False, refusal[1])
        return finish(refusal[0], refusal[1])
    note("artifact_path", True, "resolved to %s" % path)

    # One read, used for both identity and geometry. Reading twice would let a
    # file be swapped between the hash and the parse.
    try:
        data = path.read_bytes()
    except OSError as exc:
        return finish(INVALID, "the artifact could not be read: %s" % exc)
    digest = hashlib.sha256(data).hexdigest()
    size = len(data)
    outcome["artifact"] = {"name": path.name, "path": str(path), "sha256": digest,
                           "bytes": size}

    claimed_digests = []
    if binding.get("sha256"):
        claimed_digests.append(("lod0_artifact.sha256", _text(binding.get("sha256"))))
    if delivered.get("sha256"):
        claimed_digests.append(("delivered_geometry.sha256", _text(delivered.get("sha256"))))
    if derivation.get("sha256"):
        claimed_digests.append(("lod_triangles_derivation.sha256",
                                _text(derivation.get("sha256"))))
    if not claimed_digests:
        note("artifact_digest", False, "no recorded digest to compare against")
        return finish(MISSING, "the evidence records no artifact digest, so identity cannot "
                               "be proven from bytes")
    contradictions = []
    for label, claimed in claimed_digests:
        if not _is_sha256(claimed):
            note("artifact_digest", False, "%s is not a sha256 (%r)" % (label, claimed))
            contradictions.append("%s is not a sha256" % label)
        elif claimed != digest:
            note("artifact_digest", False, "%s = %s, file = %s" % (label, claimed, digest))
            contradictions.append("%s does not match the file" % label)
    if contradictions:
        return finish(CONTRADICTED, "; ".join(contradictions))
    note("artifact_digest", True, "%d recorded digest(s) match the file"
         % len(claimed_digests))

    for label, recorded in (("delivered_geometry.bytes", _int(delivered.get("bytes"), 0)),
                            ("derivation.bytes", _int(derivation.get("bytes"), 0))):
        if recorded is not None and recorded != size:
            note("artifact_size", False, "%s = %s, file = %s" % (label, recorded, size))
            contradictions.append("%s does not match the file (%s != %s)"
                                  % (label, recorded, size))
    if contradictions:
        return finish(CONTRADICTED, "; ".join(contradictions))
    note("artifact_size", True, "recorded sizes agree (%d bytes)" % size)

    try:
        computed = count_triangles_bytes(data)
    except GlbUnsupported as exc:
        note("geometry", False, "unsupported geometry: %s" % exc)
        return finish(UNVERIFIABLE, "the artifact's geometry cannot be independently counted: %s"
                      % exc)
    except (GlbInvalid, OSError, ValueError, struct.error) as exc:
        note("geometry", False, "malformed artifact: %s" % exc)
        return finish(INVALID, "the artifact is not a readable GLB under the supported profile: %s"
                      % exc)
    outcome["computed"] = computed
    note("geometry", True, "%d triangles over %d instance(s), %d primitive(s)"
         % (computed["finite_triangles"], computed["instances"], computed["primitives"]))
    if computed["non_finite_triangles"]:
        outcome["warnings"].append("%d triangle(s) have non-finite positions and are excluded "
                                   "from the count, exactly as the producer excludes them"
                                   % computed["non_finite_triangles"])

    counts = [("lod_triangles.lod0", evidence["lod0"])]
    if evidence["post_clean"] is not None:
        counts.append(("triangle_counts.post_clean", evidence["post_clean"]))
    if evidence["final_stats"] is not None:
        counts.append(("final_stats.triangle_count", evidence["final_stats"]))
    if binding:
        if _int(binding.get("exported_triangle_count"), 0) is not None:
            counts.append(("lod0_artifact.exported_triangle_count",
                           _int(binding.get("exported_triangle_count"), 0)))
        if _int(binding.get("scene_triangle_count"), 0) is not None:
            counts.append(("lod0_artifact.scene_triangle_count",
                           _int(binding.get("scene_triangle_count"), 0)))
    if delivered:
        for key in ("exported_triangle_count", "triangles"):
            if _int(delivered.get(key), 0) is not None:
                counts.append(("delivered_geometry.%s" % key, _int(delivered.get(key), 0)))
    if derivation:
        if _int(derivation.get("recorded"), 0) is not None:
            counts.append(("derivation.recorded", _int(derivation.get("recorded"), 0)))

    computed_count = computed["finite_triangles"]
    mismatched = [(label, value) for label, value in counts if value != computed_count]
    for label, value in mismatched:
        note("count_agreement", False, "%s = %s, artifact = %s" % (label, value, computed_count))
    if mismatched:
        return finish(CONTRADICTED,
                      "the artifact holds %d triangles but %s" % (
                          computed_count,
                          "; ".join("%s records %s" % (label, value)
                                    for label, value in mismatched)))
    note("count_agreement", True, "every recorded count equals the artifact's %d triangles"
         % computed_count)

    if binding:
        if binding.get("matches_scene_count") is not True:
            note("tier_a_binding", False, "matches_scene_count is not true")
            return finish(CONTRADICTED, "the report states the shipped master does not match "
                                        "the scene measurement the LOD0 count came from")
        if _int(binding.get("scene_triangle_count"), 0) != computed_count:
            note("tier_a_binding", False, "scene_triangle_count disagrees with the artifact")
            return finish(CONTRADICTED, "lod0_artifact.scene_triangle_count is not the count in "
                                        "the shipped master")
        note("tier_a_binding", True, "Tier A binding agrees with the bytes")
    if derivation:
        source = _text(derivation.get("source_file"))
        declared = _text(derivation.get("declared_path"))
        role = _text(derivation.get("role_mapping")) or ""
        if source != MASTER_ARTIFACT:
            note("tier_b_binding", False, "the derivation record names %r" % (source,))
            return finish(CONTRADICTED, "the derivation record describes %r, not the artifact "
                                        "inspected here" % (source,))
        if declared != "master" and "master" not in role:
            note("tier_b_binding", False, "the derivation record does not bind the master role")
            return finish(CONTRADICTED, "the derivation record does not bind the count to the "
                                        "master role")
        note("tier_b_binding", True, "the derivation record names and hashes this artifact")
    if delivered and not binding:
        if _int(delivered.get("exported_triangle_count"), 0) != computed_count:
            note("tier_b_binding", False, "delivered exported_triangle_count disagrees")
            return finish(CONTRADICTED, "the delivered-master evidence does not describe these "
                                        "bytes")
        note("tier_b_binding", True, "delivered-master evidence agrees with the bytes")

    return finish(VERIFIED, "the artifact's bytes, size and %d-triangle geometry match every "
                            "recorded claim (tier %s)" % (computed_count, outcome["tier"]))


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Verify LOD0 artifact evidence against the actual artifact bytes.")
    parser.add_argument("--report", required=True, help="processing report JSON")
    parser.add_argument("--dir", required=True, help="directory holding the artifacts")
    parser.add_argument("--json", action="store_true", help="print the machine-readable result")
    parser.add_argument("--quiet", action="store_true", help="print nothing on success")
    args = parser.parse_args(argv)
    outcome = verify(args.report, args.dir)
    if args.json:
        print(json.dumps(outcome, indent=2, sort_keys=False))
    elif not args.quiet or outcome["result"] != VERIFIED:
        print("lod0 artifact verification: %s" % outcome["result"])
        print("  report:  %s" % outcome["report"])
        print("  dir:     %s" % outcome["directory"])
        print("  tier:    %s" % (outcome["tier"] or "none"))
        if outcome["artifact"]:
            print("  artifact: %s (%d bytes) sha256 %s"
                  % (outcome["artifact"]["name"], outcome["artifact"]["bytes"],
                     outcome["artifact"]["sha256"]))
        if outcome["computed"]:
            print("  computed: %d triangles (%d non-finite excluded)"
                  % (outcome["computed"]["finite_triangles"],
                     outcome["computed"]["non_finite_triangles"]))
        for check in outcome["checks"]:
            if not check["ok"]:
                print("  check %s: %s" % (check["check"], check["detail"]))
        for warning in outcome["warnings"]:
            print("  warning: %s" % warning)
        print("  reason:  %s" % outcome["reason"])
    return EXIT_CODES[outcome["result"]]


if __name__ == "__main__":
    sys.exit(main())
