"""UV atlas measurement and lightmap packing policy - no `bpy` import.

The lightmap repair in `nexora_mesh_processor.py` needs numbers it can defend:
how much of the atlas the islands actually occupy, whether any two islands
share a texel, and how many texels separate the closest pair of islands. Those
are geometric questions about raw UV data, so they live here and are testable
with plain Python - no Blender session, no operator, no trust in the caller.

Definitions used everywhere in this module (and in the docs):

* **Coverage** is the exact sum of the absolute areas of the UV polygons of one
  channel, in UV-space units. One UV unit square is 1.0, so coverage is also
  the fraction of the atlas the islands occupy. It is *not* a raster estimate
  and it is *not* clamped: a tiled channel (UV0 of a material that repeats its
  texture) legitimately reports > 1.0 and must never be judged by lightmap
  thresholds.
* **Overlap** is counted at texel centres of a raster grid sized to the bake
  resolution: a texel centre claimed by two different islands means the bake
  would average two unrelated surfaces there. Overlap below one texel is below
  the resolution the bake samples at and is reported through the raster grid
  resolution instead of being silently claimed as "no overlap".
* **Inter-island gap** is the exact Euclidean distance, in texels at the bake
  resolution, between the closest pair of boundary segments belonging to two
  *different* islands. When no pair is closer than the requested padding the
  measurement reports that floor instead of inventing a larger number.
"""

import json
import math
import struct

UV_ATLAS_POLICY_VERSION = "nexora-uv-atlas/1.0"

# Production requirement for a lightmap atlas. The scoring policy's 2% floor
# (LIGHTMAP_MIN_UV_COVERAGE in the processor) is a *scoring* gate: a channel
# that exists but covers almost nothing earns no points. This is the stricter
# *production* gate a packed atlas must satisfy to be used for baking.
LIGHTMAP_MIN_ATLAS_COVERAGE = 0.10
# Blender's bake margin dilates edge pixels; islands must not sit closer than
# this or the dilation of one island reaches into its neighbour.
LIGHTMAP_PADDING_TEXELS = 2.0
# A UV polygon smaller than one texel cannot carry a readable lightmap texel.
DEGENERATE_AREA_FLOOR = 1e-12


def _signed_area(points):
    total = 0.0
    n = len(points)
    for i in range(n):
        u1, v1 = points[i]
        u2, v2 = points[(i + 1) % n]
        total += u1 * v2 - u2 * v1
    return total * 0.5


def build_islands(loop_uv, loop_position, face_loops, eps=1e-6, loop_instance=None):
    """Group mesh faces into UV islands.

    Two loops join the same island when they sit at the same position *and* the
    same UV, or when they belong to the same face. Position is used instead of
    a vertex index on purpose: glTF splits vertices at normal and tangent seams
    without changing position or UV, so vertex-index connectivity reports one
    island as several touching islands and their 0-texel "gap" would fail a
    perfectly healthy atlas. Loops at the same position with different UVs stay
    separate, which is exactly what a real UV seam is.

    ``loop_instance`` makes connectivity object-aware: loops only join across
    instances when they are the *same* instance. Two objects with identical
    local positions and identical UVs are two objects, not one island - they
    occupy the same texels, which the global overlap and gutter measurements
    then report. Without that identity the two objects would merge into one
    island and their genuine overlap would be invisible. Material-split
    primitives of one instance still share the instance id, so a surface split
    by material remains one island and does not acquire a false seam.
    """
    total = len(loop_uv)
    parent = list(range(total))

    def find(x):
        root = x
        while parent[root] != root:
            root = parent[root]
        while parent[x] != root:
            parent[x], x = root, parent[x]
        return root

    def union(a, b):
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[rb] = ra

    # Loops that are bit-identical in position (the same point of the same
    # surface, split or not). Within one such group, equal UVs are one island
    # point; the group is small (2-12 loops), so the pairwise compare is cheap.
    #
    # Every pair is compared, not every loop against the first one. A position
    # can hold three or more loops with two or more distinct UVs (a welded seam
    # between two UV islands that also carries a third loop), and comparing only
    # against members[0] leaves the loops that match *each other* but not the
    # first one unjoined. That made the island partition depend on loop order -
    # so exporting and re-importing the same mesh (which reorders loops and
    # splits vertices per material) reported one island as two, touching at
    # exactly 0.000 texels, while the same atlas measured >= 2 texels before the
    # export. The measured gutter must not depend on which file is measured.
    by_position = {}
    for li in range(total):
        key = tuple(loop_position[li])
        if loop_instance is not None:
            key = (loop_instance[li], key)
        by_position.setdefault(key, []).append(li)
    for members in by_position.values():
        if len(members) < 2:
            continue
        for i in range(len(members)):
            ui, vi = loop_uv[members[i]]
            for j in range(i + 1, len(members)):
                u, v = loop_uv[members[j]]
                if abs(u - ui) <= eps and abs(v - vi) <= eps:
                    union(members[i], members[j])

    for face in face_loops:
        if not face:
            continue
        for li in face[1:]:
            union(face[0], li)

    island_of_loop = [find(li) for li in range(total)]
    remap = {}
    for root in island_of_loop:
        if root not in remap:
            remap[root] = len(remap)
    island_of_loop = [remap[root] for root in island_of_loop]
    return island_of_loop, len(remap)


def _segment_distance(p1, p2, p3, p4):
    """Exact minimum distance between two segments."""
    def point_segment(p, a, b):
        ax, ay = a
        bx, by = b
        px, py = p
        dx, dy = bx - ax, by - ay
        d2 = dx * dx + dy * dy
        if d2 <= 1e-18:
            return math.hypot(px - ax, py - ay)
        t = ((px - ax) * dx + (py - ay) * dy) / d2
        if t < 0.0:
            t = 0.0
        elif t > 1.0:
            t = 1.0
        return math.hypot(px - (ax + t * dx), py - (ay + t * dy))

    def orient(a, b, c):
        return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])

    o1 = orient(p1, p2, p3)
    o2 = orient(p1, p2, p4)
    o3 = orient(p3, p4, p1)
    o4 = orient(p3, p4, p2)
    # Only a strict sign change on both segments is a proper crossing. Testing
    # "sign differs" instead reports every exactly collinear pair as touching,
    # and a packed atlas is full of collinear segment pairs (islands are aligned
    # to a grid), which silently turned a real 4-texel gutter into "gap 0".
    # Collinear and endpoint-touching cases are answered exactly by the
    # point-to-segment distances below.
    if ((o1 > 0 > o2) or (o2 > 0 > o1)) and ((o3 > 0 > o4) or (o4 > 0 > o3)):
        return 0.0
    return min(point_segment(p3, p1, p2), point_segment(p4, p1, p2),
               point_segment(p1, p3, p4), point_segment(p2, p3, p4))


def measure_gap_texels(boundary_segments, resolution, radius_texels):
    """Closest distance in texels between segments of different islands.

    `boundary_segments` is a list of (island_id, (u1, v1), (u2, v2)). Only pairs
    closer than `radius_texels` are resolved exactly; when none is found the
    caller learns the atlas is at least `radius_texels` apart, which is the
    question the padding requirement actually asks.
    """
    if not boundary_segments:
        return None
    scale = float(resolution)
    cell = max(float(radius_texels), 1e-6)
    buckets = {}
    cells_per_segment = []
    for idx, (_island, a, b) in enumerate(boundary_segments):
        au, av = a[0] * scale, a[1] * scale
        bu, bv = b[0] * scale, b[1] * scale
        lo_u, hi_u = min(au, bu), max(au, bu)
        lo_v, hi_v = min(av, bv), max(av, bv)
        cells = []
        for cx in range(int(math.floor(lo_u / cell)), int(math.floor(hi_u / cell)) + 1):
            for cy in range(int(math.floor(lo_v / cell)), int(math.floor(hi_v / cell)) + 1):
                buckets.setdefault((cx, cy), []).append(idx)
                cells.append((cx, cy))
        cells_per_segment.append(cells)

    seen = set()
    best = None
    for idx, (_island, a, b) in enumerate(boundary_segments):
        au, av = a[0] * scale, a[1] * scale
        bu, bv = b[0] * scale, b[1] * scale
        for cx, cy in cells_per_segment[idx]:
            for dx in (-1, 0, 1):
                for dy in (-1, 0, 1):
                    for other in buckets.get((cx + dx, cy + dy), ()):
                        if other == idx:
                            continue
                        oi, oa, ob = boundary_segments[other]
                        if oi == _island:
                            continue
                        key = (idx, other) if idx < other else (other, idx)
                        if key in seen:
                            continue
                        seen.add(key)
                        dist = _segment_distance((au, av), (bu, bv),
                                                 (oa[0] * scale, oa[1] * scale),
                                                 (ob[0] * scale, ob[1] * scale))
                        if best is None or dist < best:
                            best = dist
                            if best <= 0.0:
                                return 0.0
    return best


def _raster_overlap(polygons, island_ids, resolution):
    """Texels whose centre is claimed by more than one island."""
    if resolution <= 0:
        return {"overlap_texels": 0, "occupied_texels": 0, "island_pairs": 0}
    scale = float(resolution)
    owners = {}
    overlap_texels = 0
    pairs = set()
    for poly, island in zip(polygons, island_ids):
        pts = [(u * scale, v * scale) for u, v in poly]
        lo_u = max(0, int(math.floor(min(p[0] for p in pts))))
        hi_u = min(resolution - 1, int(math.ceil(max(p[0] for p in pts))))
        lo_v = max(0, int(math.floor(min(p[1] for p in pts))))
        hi_v = min(resolution - 1, int(math.ceil(max(p[1] for p in pts))))
        n = len(pts)
        for tx in range(lo_u, hi_u + 1):
            x = tx + 0.5
            for ty in range(lo_v, hi_v + 1):
                y = ty + 0.5
                inside = False
                for i in range(n):
                    x1, y1 = pts[i]
                    x2, y2 = pts[(i + 1) % n]
                    if (y1 > y) != (y2 > y):
                        xin = x1 + (y - y1) * (x2 - x1) / (y2 - y1)
                        if x < xin:
                            inside = not inside
                if not inside:
                    continue
                key = (tx, ty)
                owner = owners.get(key)
                if owner is None:
                    owners[key] = island
                elif owner != island:
                    overlap_texels += 1
                    pairs.add((min(owner, island), max(owner, island)))
    return {
        "overlap_texels": overlap_texels,
        "occupied_texels": len(owners),
        "island_pairs": len(pairs),
    }


def _shelf_layout(bbox, order, scale, gutter):
    """Place islands in rows. Returns placements or None when they do not fit.

    Every island keeps its shape (one common scale), is separated from its
    neighbours by at least `2 * gutter`, and starts at least `gutter` from the
    atlas border. Row order comes from `order`, so the result is a pure function
    of the island list.
    """
    placed = [None] * len(bbox)
    x = gutter
    y = gutter
    row_height = 0.0
    limit = 1.0 - gutter
    for island in order:
        x0, y0, x1, y1 = bbox[island]
        width = (x1 - x0) * scale
        height = (y1 - y0) * scale
        if x > gutter and x + width > limit:
            y += row_height + 2.0 * gutter
            x = gutter
            row_height = 0.0
        if x + width > limit + 1e-12 or y + height > limit + 1e-12:
            return None
        placed[island] = (x, y, width, height)
        x += width + 2.0 * gutter
        if height > row_height:
            row_height = height
    return placed


def shelf_pack(loop_uv, loop_position, face_loops, resolution,
               padding_texels=LIGHTMAP_PADDING_TEXELS, fits=40, loop_instance=None):
    """Deterministic packing that guarantees the padding by construction.

    Blender's `pack_islands` is the better packer for most meshes, but it is not
    obliged to honour a margin: measured on a 300-cube mesh (~1800 islands) it
    returns two islands sharing an edge exactly, at every margin and margin
    method. This fallback does what an operator cannot be trusted to do - it
    sorts the islands by height, shelves them into rows with a real gutter, and
    binary-searches one common scale so the whole set fits. Islands cannot touch
    or overlap, the gutter is at least `2 * padding_texels`, shapes are preserved
    (no distortion, no rotation) and the layout is a pure function of the island
    order, so repeated runs are byte-identical.

    It trades some efficiency for the guarantee, so its coverage is measured by
    the caller like any other attempt. Returns `(new_loop_uv, stats)`;
    `new_loop_uv` is None when the padding cannot fit at this resolution.
    """
    # `loop_instance` names which object each loop belongs to. With it, two
    # objects that happen to share UV coordinates keep separate islands and
    # therefore separate texels; without it a multi-object scene would be
    # packed as if every coincident island were the same island, which is how a
    # stacked albedo channel turns into a silently overlapping lightmap.
    island_of_loop, island_count = build_islands(loop_uv, loop_position, face_loops,
                                                 loop_instance=loop_instance)
    if island_count == 0:
        return None, {"reason": "no UV islands", "island_count": 0}
    loops_by_island = [[] for _ in range(island_count)]
    for face in face_loops:
        loops_by_island[island_of_loop[face[0]]].extend(face)
    loops_by_island = [sorted(set(loops)) for loops in loops_by_island]
    bbox = []
    for loops in loops_by_island:
        us = [loop_uv[li][0] for li in loops]
        vs = [loop_uv[li][1] for li in loops]
        bbox.append((min(us), min(vs), max(us), max(vs)))

    gutter = float(padding_texels) / float(resolution)
    if gutter <= 0.0 or 1.0 - 2.0 * gutter <= 0.0:
        return None, {"reason": "a %.1f-texel gutter does not fit at %dpx"
                                % (padding_texels, resolution),
                      "island_count": island_count}
    # Tall first, then wide, then island id: a total order, so the sort cannot
    # depend on dictionary or memory order.
    order = sorted(range(island_count),
                   key=lambda i: (-(bbox[i][3] - bbox[i][1]),
                                  -(bbox[i][2] - bbox[i][0]), i))
    largest = max(max(x1 - x0, y1 - y0) for x0, y0, x1, y1 in bbox)
    if largest <= 0.0:
        return None, {"reason": "no island with a positive extent",
                      "island_count": island_count}
    high = (1.0 - 2.0 * gutter) / largest
    low = 0.0
    best_scale = None
    best_layout = None
    if _shelf_layout(bbox, order, high, gutter) is not None:
        best_scale, best_layout = high, _shelf_layout(bbox, order, high, gutter)
    elif _shelf_layout(bbox, order, 0.0, gutter) is None:
        return None, {"reason": "%d islands cannot be shelved at %dpx"
                                % (island_count, resolution),
                      "island_count": island_count}
    for _ in range(int(fits)):
        mid = (low + high) * 0.5
        layout = _shelf_layout(bbox, order, mid, gutter)
        if layout is not None:
            low = mid
            best_scale, best_layout = mid, layout
        else:
            high = mid
    if best_layout is None or best_scale is None or best_scale <= 0.0:
        return None, {"reason": "no scale fits %d islands at %dpx"
                                % (island_count, resolution),
                      "island_count": island_count}

    new_uv = list(loop_uv)
    for island, loops in enumerate(loops_by_island):
        x0, y0, _x1, _y1 = bbox[island]
        origin_u, origin_v, _w, _h = best_layout[island]
        for li in loops:
            u, v = loop_uv[li]
            new_uv[li] = (origin_u + (u - x0) * best_scale,
                          origin_v + (v - y0) * best_scale)
    return new_uv, {
        "island_count": island_count,
        "gutter_uv": round(gutter, 8),
        "gutter_texels": float(padding_texels) * 2.0,
        "scale": round(best_scale, 8),
        "fit_iterations": int(fits),
    }


# ---------------------------------------------------------------------------
# Shipped-file reader
# ---------------------------------------------------------------------------

_GLB_MAGIC = 0x46546C67
_GLB_JSON = 0x4E4F534A
_GLB_BIN = 0x004E4942
_COMPONENT_FORMATS = {5120: ("b", 1), 5121: ("B", 1), 5122: ("h", 2),
                      5123: ("H", 2), 5125: ("I", 4), 5126: ("f", 4)}
_TYPE_COMPONENTS = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}
_INDEX_COMPONENTS = (5121, 5123, 5125)
_IDENTITY_TRS = {"translation": (0.0, 0.0, 0.0),
                 "rotation": (0.0, 0.0, 0.0, 1.0),
                 "scale": (1.0, 1.0, 1.0)}
_IDENTITY_MATRIX = (1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
                    0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0)

# Reader contract version. It travels with every measurement so a stored result
# can be attributed to the decoder that produced it. 2.0 added the validated
# scene graph and measured multi-object support, so a 1.x measurement and a 2.x
# measurement of the same file are not the same claim. 2.1 validates parent
# relationships over the whole declared graph (not just the reachable part) and
# refuses `scene` without `scenes`, so a file 2.0 accepted can be refused here.
GLB_READER_VERSION = "nexora-glb-scene/2.1"
# Resource limits. Generous for the pipeline's own exports (the largest generic
# master is ~2 MB / ~16k triangles) and small enough that a malicious header
# cannot ask for unbounded work. Exceeding one is a refusal with a reason, never
# a partial read.
GLB_LIMITS = {
    "file_bytes": 256 * 1024 * 1024,
    "json_bytes": 16 * 1024 * 1024,
    "loops": 5_000_000,
    "primitives": 256,
    "accessors": 4096,
    "buffer_views": 4096,
    "channels": 16,
    "nodes": 4096,
    "meshes": 1024,
    "instances": 1024,
    "scenes": 64,
    "depth": 32,
}


class UVChannels(dict):
    """``{channel: measurement input}`` plus the structure it was read from.

    A plain ``dict`` for every existing caller, with the mesh identity, channel
    list and file digest attached as ``facts`` so a measurement can be bound to
    the artifact it describes instead of floating free.
    """

    def __init__(self, *args, facts=None):
        super().__init__(*args)
        self.facts = facts or {}


def _glb_int(value, label, minimum=0):
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError("%s must be an integer (got %r)" % (label, value))
    if value < minimum:
        raise ValueError("%s must be >= %d (got %s)" % (label, minimum, value))
    return value


def _glb_identity_transform(node):
    """True when the node carries no transform, or an explicitly identity one."""
    try:
        if "matrix" in node:
            matrix = node["matrix"]
            if not isinstance(matrix, list) or len(matrix) != 16:
                return False
            return all(abs(float(a) - b) <= 1e-9 for a, b in zip(matrix, _IDENTITY_MATRIX))
        for key, identity in _IDENTITY_TRS.items():
            if key in node:
                value = node[key]
                if not isinstance(value, list) or len(value) != len(identity):
                    return False
                if not all(abs(float(a) - b) <= 1e-9 for a, b in zip(value, identity)):
                    return False
        return True
    except (TypeError, ValueError):
        return False


def _glb_accessor(gltf, binary, index, expected_type, label, channel=None):
    """Decode one accessor with every index, offset, length and type checked."""
    accessors = gltf.get("accessors")
    if not isinstance(accessors, list):
        raise ValueError("glTF has no accessors array")
    if len(accessors) > GLB_LIMITS["accessors"]:
        raise ValueError("glTF declares %d accessors (limit %d)"
                         % (len(accessors), GLB_LIMITS["accessors"]))
    index = _glb_int(index, "%s accessor index" % label)
    if index >= len(accessors):
        raise ValueError("%s refers to accessor %d of %d" % (label, index, len(accessors)))
    accessor = accessors[index]
    if not isinstance(accessor, dict):
        raise ValueError("accessor %d is not an object" % index)
    if "sparse" in accessor:
        # Presence, not truthiness: a sparse block this reader ignored would
        # silently measure the base values instead of the applied ones.
        raise ValueError("accessor %d is sparse, which this reader does not apply" % index)
    if accessor.get("normalized") is True:
        # Normalised integers are a different numeric space from float UVs; a
        # reader that returned the raw integers would measure the wrong atlas.
        raise ValueError("accessor %d is normalised, which this reader does not scale" % index)

    views = gltf.get("bufferViews")
    if not isinstance(views, list):
        raise ValueError("glTF has no bufferViews array")
    if len(views) > GLB_LIMITS["buffer_views"]:
        raise ValueError("glTF declares %d bufferViews (limit %d)"
                         % (len(views), GLB_LIMITS["buffer_views"]))
    if "bufferView" not in accessor:
        raise ValueError("accessor %d has no bufferView" % index)
    view_index = _glb_int(accessor["bufferView"], "accessor %d bufferView" % index)
    if view_index >= len(views):
        raise ValueError("accessor %d refers to bufferView %d of %d"
                         % (index, view_index, len(views)))
    view = views[view_index]
    if not isinstance(view, dict):
        raise ValueError("bufferView %d is not an object" % view_index)
    buffer_index = _glb_int(view.get("buffer", 0), "bufferView %d buffer" % view_index)
    if buffer_index != 0:
        # The GLB binary chunk is buffer 0. Another buffer is an external file
        # this reader never opened, so reading buffer 0's bytes instead would
        # produce plausible, wrong UVs - the worst possible failure.
        raise ValueError("bufferView %d refers to buffer %d; only the GLB binary "
                         "chunk (buffer 0) is supported" % (view_index, buffer_index))

    component_type = accessor.get("componentType")
    if component_type not in _COMPONENT_FORMATS:
        raise ValueError("accessor %d has unsupported componentType %r"
                         % (index, component_type))
    if accessor.get("type") != expected_type:
        raise ValueError("accessor %d is %r, expected %s"
                         % (index, accessor.get("type"), expected_type))
    fmt, size = _COMPONENT_FORMATS[component_type]
    components = _TYPE_COMPONENTS[expected_type]
    element = size * components
    count = _glb_int(accessor.get("count"), "accessor %d count" % index)

    view_offset = _glb_int(view.get("byteOffset", 0), "bufferView %d byteOffset" % view_index)
    view_length = _glb_int(view.get("byteLength"), "bufferView %d byteLength" % view_index, 1)
    if view_offset + view_length > len(binary):
        raise ValueError("bufferView %d runs past the binary chunk" % view_index)
    stride = view.get("byteStride")
    if stride is None:
        stride = element
    else:
        stride = _glb_int(stride, "bufferView %d byteStride" % view_index, 1)
        if stride < element:
            raise ValueError("bufferView %d has byteStride %d smaller than its %d-byte "
                             "elements" % (view_index, stride, element))
    base = view_offset + _glb_int(accessor.get("byteOffset", 0),
                                  "accessor %d byteOffset" % index)
    if base % size:
        raise ValueError("accessor %d starts at byte %d, not aligned to its %d-byte "
                         "component" % (index, base, size))
    end = base + (count - 1) * stride + element if count else base
    # The last element's end, not count * element: an interleaved accessor steps
    # by byteStride, so its real extent can leave the view while the packed size
    # would still fit, and the read would silently borrow another view's bytes.
    if count and end > view_offset + view_length:
        raise ValueError("accessor %d reads past bufferView %d" % (index, view_index))
    if end > len(binary):
        raise ValueError("accessor %d runs past the binary chunk" % index)
    rows = [struct.unpack_from("<" + fmt * components, binary, base + i * stride)
            for i in range(count)]
    if component_type == 5126:
        for row in rows:
            for value in row:
                if not math.isfinite(value):
                    where = ("%s.%s" % (channel, label)) if channel else label
                    raise ValueError("%s carries a non-finite value (%r)"
                                     % (where, value))
    return rows


def _glb_numbers(value, size, label):
    """A fixed-length array of finite numbers, or a refusal."""
    if not isinstance(value, list) or len(value) != size:
        raise ValueError("%s must be an array of %d numbers (got %r)"
                         % (label, size, value))
    numbers = []
    for item in value:
        if isinstance(item, bool) or not isinstance(item, (int, float)):
            raise ValueError("%s carries %r, which is not a number" % (label, item))
        number = float(item)
        if not math.isfinite(number):
            raise ValueError("%s carries a non-finite value (%r)" % (label, item))
        numbers.append(number)
    return tuple(numbers)


def _mat4_multiply(a, b):
    """Column-major 4x4 product ``a * b``, glTF's storage order."""
    out = [0.0] * 16
    for column in range(4):
        for row in range(4):
            out[column * 4 + row] = sum(a[k * 4 + row] * b[column * 4 + k]
                                        for k in range(4))
    return tuple(out)


def _mat4_determinant(matrix):
    """Determinant of the upper-left 3x3 block (column-major input)."""
    a, b, c = matrix[0], matrix[4], matrix[8]
    d, e, f = matrix[1], matrix[5], matrix[9]
    g, h, i = matrix[2], matrix[6], matrix[10]
    return a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)


def _mat4_transform(matrix, point):
    x, y, z = point
    return (matrix[0] * x + matrix[4] * y + matrix[8] * z + matrix[12],
            matrix[1] * x + matrix[5] * y + matrix[9] * z + matrix[13],
            matrix[2] * x + matrix[6] * y + matrix[10] * z + matrix[14])


def _trs_matrix(translation, rotation, scale):
    """Compose a column-major T*R*S matrix from validated TRS values."""
    x, y, z, w = rotation
    length = math.sqrt(x * x + y * y + z * z + w * w)
    if length <= 0.0:
        raise ValueError("node rotation is the zero quaternion, which has no "
                         "orientation")
    if abs(length - 1.0) > 1e-3:
        # glTF requires a unit quaternion. Renormalising an arbitrary 4-vector
        # would silently accept a value the file never meant; a value this close
        # to unit is float noise from an exporter and is normalised below.
        raise ValueError("node rotation is not a unit quaternion (|q| = %.6f)"
                         % length)
    x, y, z, w = x / length, y / length, z / length, w / length
    sx, sy, sz = scale
    r00 = 1.0 - 2.0 * (y * y + z * z)
    r01 = 2.0 * (x * y - z * w)
    r02 = 2.0 * (x * z + y * w)
    r10 = 2.0 * (x * y + z * w)
    r11 = 1.0 - 2.0 * (x * x + z * z)
    r12 = 2.0 * (y * z - x * w)
    r20 = 2.0 * (x * z - y * w)
    r21 = 2.0 * (y * z + x * w)
    r22 = 1.0 - 2.0 * (x * x + y * y)
    return (r00 * sx, r10 * sx, r20 * sx, 0.0,
            r01 * sy, r11 * sy, r21 * sy, 0.0,
            r02 * sz, r12 * sz, r22 * sz, 0.0,
            translation[0], translation[1], translation[2], 1.0)


def _glb_node_matrix(node, index):
    """One node's local matrix, from ``matrix`` or from TRS, never both."""
    has_matrix = "matrix" in node
    has_trs = any(key in node for key in ("translation", "rotation", "scale"))
    if has_matrix and has_trs:
        raise ValueError("node %d carries both a matrix and translation/rotation/"
                         "scale; glTF forbids combining them and the reader will "
                         "not guess which one is meant" % index)
    if has_matrix:
        matrix = _glb_numbers(node["matrix"], 16, "node %d matrix" % index)
    else:
        translation = _glb_numbers(node.get("translation", [0.0, 0.0, 0.0]), 3,
                                   "node %d translation" % index)
        rotation = _glb_numbers(node.get("rotation", [0.0, 0.0, 0.0, 1.0]), 4,
                                "node %d rotation" % index)
        scale = _glb_numbers(node.get("scale", [1.0, 1.0, 1.0]), 3,
                             "node %d scale" % index)
        matrix = _trs_matrix(translation, rotation, scale)
    if (abs(matrix[3]) > 1e-9 or abs(matrix[7]) > 1e-9 or abs(matrix[11]) > 1e-9
            or abs(matrix[15] - 1.0) > 1e-9):
        raise ValueError("node %d transform is not affine (its last row is not "
                         "0,0,0,1)" % index)
    if abs(_mat4_determinant(matrix)) <= 1e-12:
        # A singular transform collapses the object to a line or plane. Its
        # geometry is still measurable, but its world-space meaning is not the
        # one the file states, so it is refused rather than approximated.
        raise ValueError("node %d transform is singular (zero determinant)" % index)
    return matrix


def _glb_scene_instances(gltf):
    """Validate the scene graph and return its mesh instances in scene order.

    glTF's scene is a forest: a node may be reached from the scene roots exactly
    once. That single rule is what makes object identity well defined, so every
    way of breaking it is refused here - a node reached from two parents, a
    cycle, a root listed twice, an out-of-range index.

    Instances are ordered by a depth-first walk of the scene's roots, children
    in document order. The order is deterministic for a given file; it is *not*
    part of the measurement (island count, coverage and gutter are set
    properties of the geometry), which is why reordering nodes cannot change a
    verdict.
    """
    nodes = gltf.get("nodes", [])
    if nodes is None:
        nodes = []
    if not isinstance(nodes, list):
        raise ValueError("glTF nodes is not an array")
    if len(nodes) > GLB_LIMITS["nodes"]:
        raise ValueError("glTF declares %d nodes (limit %d)"
                         % (len(nodes), GLB_LIMITS["nodes"]))
    meshes = gltf.get("meshes")
    if not isinstance(meshes, list) or not meshes:
        raise ValueError("GLB declares no meshes")
    if len(meshes) > GLB_LIMITS["meshes"]:
        raise ValueError("glTF declares %d meshes (limit %d)"
                         % (len(meshes), GLB_LIMITS["meshes"]))
    for index, mesh in enumerate(meshes):
        if not isinstance(mesh, dict):
            raise ValueError("mesh %d is not an object" % index)
    if not nodes:
        # No node graph: every mesh is one instance at the origin, which is what
        # the reader has always done for such files and is the only reading that
        # neither invents a transform nor drops a mesh. Each mesh keeps its own
        # instance, so two meshes are still two objects.
        if "scenes" in gltf or gltf.get("scene") is not None:
            # Presence, not truthiness: `scenes: []` is still a scene declaration
            # with nowhere to point, and the path that accepts node-less files is
            # not the place to start ignoring one.
            raise ValueError("the file declares scenes/a default scene but no nodes "
                             "to place in them")
        instances = [{"node": None, "node_name": None, "mesh": index,
                      "mesh_name": meshes[index].get("name"), "depth": 0,
                      "matrix": _IDENTITY_MATRIX, "mirrored": False}
                     for index in range(len(meshes))]
        return instances, {
            "nodes": 0, "meshes": len(meshes), "scenes": 0, "default_scene": None,
            "instances": len(instances), "unreferenced_nodes": [],
            "unreferenced_meshes": [], "objects": [],
        }

    scenes = gltf.get("scenes")
    default_scene = None
    if scenes is None:
        # `scene` selects an entry of `scenes`. With no array there is nothing it
        # can mean, and treating it as absent would silently ignore a declaration
        # the file made. Explicit null is a different defect: the key claims to
        # carry an array and does not.
        if "scenes" in gltf:
            raise ValueError("glTF declares scenes as null; an array is required "
                             "when the key is present")
        if gltf.get("scene") is not None:
            raise ValueError("glTF declares a default scene (%r) but no scenes "
                             "array to select from" % (gltf.get("scene"),))
        # Neither key: every node is a root, which is the only reading that
        # cannot silently drop a node.
        root_list = list(range(len(nodes)))
    else:
        if not isinstance(scenes, list) or not scenes:
            raise ValueError("glTF declares no scenes")
        if len(scenes) > GLB_LIMITS["scenes"]:
            raise ValueError("glTF declares %d scenes (limit %d)"
                             % (len(scenes), GLB_LIMITS["scenes"]))
        default_scene = _glb_int(gltf.get("scene", 0), "default scene index")
        if default_scene >= len(scenes):
            raise ValueError("default scene %d of %d scenes"
                             % (default_scene, len(scenes)))
        scene = scenes[default_scene]
        if not isinstance(scene, dict):
            raise ValueError("scene %d is not an object" % default_scene)
        raw_roots = scene.get("nodes", [])
        if raw_roots is None:
            raw_roots = []
        if not isinstance(raw_roots, list):
            raise ValueError("scene %d nodes is not an array" % default_scene)
        root_list = []
        for raw in raw_roots:
            index = _glb_int(raw, "scene %d node index" % default_scene)
            if index >= len(nodes):
                raise ValueError("scene %d references node %d of %d"
                                 % (default_scene, index, len(nodes)))
            if index in root_list:
                raise ValueError("scene %d lists node %d more than once"
                                 % (default_scene, index))
            root_list.append(index)

    children = []
    local = []
    mesh_of = []
    for index, node in enumerate(nodes):
        if not isinstance(node, dict):
            raise ValueError("node %d is not an object" % index)
        raw_children = node.get("children", [])
        if raw_children is None:
            raw_children = []
        if not isinstance(raw_children, list):
            raise ValueError("node %d children is not an array" % index)
        kids = []
        for raw in raw_children:
            child = _glb_int(raw, "node %d child" % index)
            if child >= len(nodes):
                raise ValueError("node %d references child %d of %d"
                                 % (index, child, len(nodes)))
            if child == index:
                raise ValueError("node %d is its own child" % index)
            kids.append(child)
        children.append(kids)
        local.append(_glb_node_matrix(node, index))
        if node.get("mesh") is not None:
            mesh_index = _glb_int(node["mesh"], "node %d mesh" % index)
            if mesh_index >= len(meshes):
                raise ValueError("node %d references mesh %d of %d"
                                 % (index, mesh_index, len(meshes)))
            mesh_of.append(mesh_index)
        else:
            mesh_of.append(None)

    # Parent relationships are validated over the *whole* declared graph, not
    # only over what the selected scene reaches. A second parent or a duplicate
    # child reference is invalid structure whether or not a scene instantiates
    # it; tying the check to traversal let a malformed component parked outside
    # the scene go unreported, which is exactly how an attacker would hide it.
    parents = {}
    for index, kids in enumerate(children):
        seen_children = set()
        for child in kids:
            if child in seen_children:
                raise ValueError("node %d lists child %d more than once"
                                 % (index, child))
            seen_children.add(child)
            if child in parents:
                raise ValueError("node %d has more than one parent (nodes %d and %d)"
                                 % (child, parents[child], index))
            parents[child] = index

    # A cycle is invalid data whether or not the scene reaches it: accepting the
    # file would mean deciding which part of a contradictory graph to believe.
    state = [0] * len(nodes)
    for start in range(len(nodes)):
        if state[start]:
            continue
        state[start] = 1
        stack = [(start, iter(children[start]))]
        while stack:
            index, kids = stack[-1]
            descended = False
            for child in kids:
                if state[child] == 1:
                    raise ValueError("node graph has a cycle through node %d" % child)
                if state[child] == 0:
                    state[child] = 1
                    stack.append((child, iter(children[child])))
                    descended = True
                    break
            if not descended:
                state[index] = 2
                stack.pop()

    parent_of = {}
    world = {}
    depth_of = {}
    order = []
    stack = [(root, None, _IDENTITY_MATRIX, 0) for root in reversed(root_list)]
    while stack:
        index, parent_index, parent_matrix, depth = stack.pop()
        if index in parent_of:
            raise ValueError("node %d is reachable more than once (it has more "
                             "than one parent in the selected scene)" % index)
        if depth > GLB_LIMITS["depth"]:
            raise ValueError("node hierarchy is deeper than %d levels"
                             % GLB_LIMITS["depth"])
        parent_of[index] = parent_index
        depth_of[index] = depth
        world[index] = _mat4_multiply(parent_matrix, local[index])
        order.append(index)
        for child in reversed(children[index]):
            stack.append((child, index, world[index], depth + 1))

    instances = []
    for index in order:
        if mesh_of[index] is None:
            continue
        if len(instances) >= GLB_LIMITS["instances"]:
            raise ValueError("the scene holds more than %d mesh instances (limit)"
                             % GLB_LIMITS["instances"])
        instances.append({
            "node": index,
            "node_name": nodes[index].get("name"),
            "mesh": mesh_of[index],
            "mesh_name": meshes[mesh_of[index]].get("name"),
            "depth": depth_of[index],
            "matrix": world[index],
            "mirrored": _mat4_determinant(world[index]) < 0.0,
        })

    referenced_meshes = {instance["mesh"] for instance in instances}
    facts = {
        "nodes": len(nodes),
        "meshes": len(meshes),
        "scenes": len(scenes) if isinstance(scenes, list) else 0,
        "default_scene": default_scene,
        "instances": len(instances),
        "unreferenced_nodes": sorted(set(range(len(nodes))) - set(order)),
        "unreferenced_meshes": sorted(set(range(len(meshes))) - referenced_meshes),
        "objects": [],
    }
    return instances, facts


def read_glb_uv_channels(path):
    """Read every UV channel of a delivered GLB as measurement input.

    Contract - the asset shape this reader certifies:

    * GLB v2, declared length equal to the file size, JSON chunk first and
      exactly once, one BIN chunk, 4-byte aligned chunk lengths, no trailing
      bytes, no unknown chunk types;
    * one buffer (the BIN chunk, no URI), buffer 0 only;
    * a **scene graph** that is a forest: the default scene selects valid,
      unique roots; each node is reached at most once (no second parent, no
      cycle); every ``mesh`` reference names a declared mesh; every transform is
      finite, affine and non-singular, and is either a matrix or TRS, never
      both. A node without a mesh is a transform group and carries no geometry;
    * **any number of mesh instances**, each measured as its own object.
      Primitives of one mesh instance (material splits) are one object's
      surfaces; two instances are never merged, even when their local
      coordinates and UVs coincide, because two objects sharing texels is an
      overlap, not one island;
    * triangle primitives only, each with POSITION and the same numeric
      TEXCOORD set on every primitive of every instance - a channel missing
      from one primitive cannot be measured as a whole atlas;
    * float, non-normalised, non-sparse, finite accessors, in bounds.

    Transforms are validated and composed into world matrices, but **UV
    coordinates are never transformed**: the atlas is authored in UV space and
    glTF node transforms apply to positions only. Island identity uses local
    positions plus instance identity, so moving an object in world space cannot
    change which loops are one island, and two objects cannot be merged by a
    coordinate coincidence.

    Anything else is refused with a reason: an unsupported structure is not the
    same as a measured one. Returns ``UVChannels`` mapping each channel to
    ``{loop_uv, loop_position, loop_instance, face_loops}`` in triangle order,
    with ``.facts`` describing the file and its objects.
    """
    import hashlib
    import os

    try:
        size = os.path.getsize(str(path))
    except OSError as exc:
        raise ValueError("the shipped file cannot be read: %s" % exc)
    if size > GLB_LIMITS["file_bytes"]:
        raise ValueError("file is %d bytes (limit %d)"
                         % (size, GLB_LIMITS["file_bytes"]))
    with open(path, "rb") as handle:
        data = handle.read()
    if len(data) < 12:
        raise ValueError("file is shorter than a GLB header")
    magic, version, declared = struct.unpack_from("<III", data, 0)
    if magic != _GLB_MAGIC:
        raise ValueError("not a GLB file (bad magic)")
    if version != 2:
        raise ValueError("unsupported GLB version %s" % version)
    if declared != len(data):
        raise ValueError("declared length %s != file size %s" % (declared, len(data)))

    offset = 12
    gltf = None
    binary = b""
    seen_bin = False
    while offset + 8 <= len(data):
        length, kind = struct.unpack_from("<II", data, offset)
        header = offset
        offset += 8
        if length % 4:
            raise ValueError("chunk at %d has a length that is not 4-byte aligned (%d)"
                             % (header, length))
        end = offset + length
        if end > len(data):
            raise ValueError("chunk at %d runs past the end of the file" % header)
        payload = data[offset:end]
        if kind == _GLB_JSON:
            if gltf is not None:
                raise ValueError("GLB carries more than one JSON chunk")
            if header != 12:
                raise ValueError("the JSON chunk is not first")
            if length > GLB_LIMITS["json_bytes"]:
                raise ValueError("JSON chunk is %d bytes (limit %d)"
                                 % (length, GLB_LIMITS["json_bytes"]))
            gltf = json.loads(payload.decode("utf-8"))
        elif kind == _GLB_BIN:
            if seen_bin:
                raise ValueError("GLB carries more than one binary chunk")
            if gltf is None:
                raise ValueError("the binary chunk precedes the JSON chunk")
            seen_bin = True
            binary = payload
        else:
            raise ValueError("unsupported GLB chunk type 0x%08X at %d" % (kind, header))
        offset = end
    if offset != len(data):
        raise ValueError("file has %d trailing byte(s) after the last chunk"
                         % (len(data) - offset))
    if gltf is None:
        raise ValueError("GLB carries no JSON chunk")
    if not isinstance(gltf, dict):
        raise ValueError("the JSON chunk is not an object")

    buffers = gltf.get("buffers")
    if not isinstance(buffers, list) or len(buffers) != 1:
        raise ValueError("GLB must declare exactly one buffer (got %r)"
                         % (len(buffers) if isinstance(buffers, list) else buffers,))
    if not isinstance(buffers[0], dict):
        raise ValueError("buffer 0 is not an object")
    if buffers[0].get("uri") is not None:
        raise ValueError("buffer 0 has an external URI; only the GLB binary chunk "
                         "is supported")
    declared_bytes = _glb_int(buffers[0].get("byteLength"),
                              "buffer 0 byteLength", 1)
    if declared_bytes > len(binary) or len(binary) - declared_bytes > 3:
        raise ValueError("buffer 0 declares %d bytes but the binary chunk holds %d"
                         % (declared_bytes, len(binary)))

    instances, facts = _glb_scene_instances(gltf)
    if not instances:
        raise ValueError("the selected scene contains no mesh instance: the file "
                         "describes no geometry to measure")
    meshes = gltf["meshes"]

    def channel_order(name):
        suffix = name[len("TEXCOORD_"):]
        return int(suffix) if suffix.isdigit() else None

    expected_channels = None
    channels = UVChannels(facts={
        "reader": GLB_READER_VERSION,
        "bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "mesh": instances[0]["mesh_name"],
        "node": instances[0]["node_name"],
        "primitives": 0,
        "instances": len(instances),
        "nodes": facts["nodes"],
        "meshes": facts["meshes"],
        "scenes": facts["scenes"],
        "default_scene": facts["default_scene"],
        "unreferenced_nodes": facts["unreferenced_nodes"],
        "unreferenced_meshes": facts["unreferenced_meshes"],
        "objects": [],
        "channels": [],
        "loops": 0,
        "world_bounds": None,
    })
    total_loops = 0
    total_primitives = 0
    world_lo = [float("inf")] * 3
    world_hi = [float("-inf")] * 3
    for instance_index, instance in enumerate(instances):
        mesh = meshes[instance["mesh"]]
        primitives = mesh.get("primitives")
        if not isinstance(primitives, list) or not primitives:
            raise ValueError("mesh %d declares no primitives" % instance["mesh"])
        if len(primitives) > GLB_LIMITS["primitives"]:
            raise ValueError("mesh %d declares %d primitives (limit %d)"
                             % (instance["mesh"], len(primitives),
                                GLB_LIMITS["primitives"]))
        total_primitives += len(primitives)
        if total_primitives > GLB_LIMITS["primitives"]:
            raise ValueError("the scene declares more than %d primitives (limit)"
                             % GLB_LIMITS["primitives"])
        instance_loops = 0
        local_lo = [float("inf")] * 3
        local_hi = [float("-inf")] * 3
        for primitive_index, primitive in enumerate(primitives):
            label = "instance %d (mesh %d) primitive %d" % (
                instance_index, instance["mesh"], primitive_index)
            if not isinstance(primitive, dict):
                raise ValueError("%s is not an object" % label)
            if primitive.get("mode", 4) != 4:
                raise ValueError("%s has mode %r; only triangles describe surface "
                                 "area" % (label, primitive.get("mode")))
            attributes = primitive.get("attributes")
            if not isinstance(attributes, dict):
                raise ValueError("%s has no attributes" % label)
            if "POSITION" not in attributes:
                raise ValueError("%s has no POSITION" % label)
            names = sorted((key for key in attributes if key.startswith("TEXCOORD_")),
                           key=lambda key: (channel_order(key) is None,
                                            channel_order(key) or 0))
            for name in names:
                if channel_order(name) is None:
                    raise ValueError("%s declares %r, which is not a numeric "
                                     "TEXCOORD channel" % (label, name))
            if len(names) > GLB_LIMITS["channels"]:
                raise ValueError("%s declares %d UV channels (limit %d)"
                                 % (label, len(names), GLB_LIMITS["channels"]))
            # A channel on one primitive and not on another would measure part of
            # the scene and call it the whole atlas, which can hide a contact in
            # the part that was skipped - across primitives *and* across objects.
            if expected_channels is None:
                expected_channels = names
            elif names != expected_channels:
                raise ValueError("%s declares UV channels %r, the first primitive "
                                 "declares %r; a partial channel cannot be "
                                 "measured as a whole atlas"
                                 % (label, names, expected_channels))

            positions = _glb_accessor(gltf, binary, attributes["POSITION"], "VEC3",
                                      "%s POSITION" % label)
            if "indices" in primitive:
                raw = _glb_accessor(gltf, binary, primitive["indices"], "SCALAR",
                                    "%s indices" % label)
                index_type = gltf["accessors"][primitive["indices"]]["componentType"]
                if index_type not in _INDEX_COMPONENTS:
                    raise ValueError("%s indices use componentType %s, not an "
                                     "integer index type" % (label, index_type))
                indices = [row[0] for row in raw]
            else:
                indices = list(range(len(positions)))
            if len(indices) % 3:
                raise ValueError("%s has %d indices, not a whole number of "
                                 "triangles" % (label, len(indices)))
            if any(isinstance(index, bool) or index >= len(positions) or index < 0
                   for index in indices):
                raise ValueError("%s has an index outside its POSITION accessor"
                                 % label)
            instance_loops += len(indices)
            total_loops += len(indices)
            if total_loops > GLB_LIMITS["loops"]:
                raise ValueError("GLB describes more than %d loops (limit)"
                                 % GLB_LIMITS["loops"])
            for point in positions:
                for axis in range(3):
                    if point[axis] < local_lo[axis]:
                        local_lo[axis] = point[axis]
                    if point[axis] > local_hi[axis]:
                        local_hi[axis] = point[axis]

            for name in names:
                uvs = _glb_accessor(gltf, binary, attributes[name], "VEC2",
                                    "%s %s" % (label, name), channel=name)
                if len(uvs) != len(positions):
                    raise ValueError("%s %s has %d UVs for %d positions"
                                     % (label, name, len(uvs), len(positions)))
                entry = channels.setdefault(name, {"loop_uv": [], "loop_position": [],
                                                   "loop_instance": [], "face_loops": []})
                start = len(entry["loop_position"])
                for index in indices:
                    entry["loop_uv"].append((float(uvs[index][0]), float(uvs[index][1])))
                    entry["loop_position"].append(tuple(float(c) for c in positions[index]))
                    entry["loop_instance"].append(instance_index)
                for tri in range(0, len(indices) - 2, 3):
                    entry["face_loops"].append([start + tri, start + tri + 1,
                                                start + tri + 2])

        bounds = None
        if local_lo[0] <= local_hi[0]:
            corners = [(x, y, z) for x in (local_lo[0], local_hi[0])
                       for y in (local_lo[1], local_hi[1])
                       for z in (local_lo[2], local_hi[2])]
            moved = [_mat4_transform(instance["matrix"], corner) for corner in corners]
            lo = [min(point[axis] for point in moved) for axis in range(3)]
            hi = [max(point[axis] for point in moved) for axis in range(3)]
            bounds = {"min": [round(v, 6) for v in lo],
                      "max": [round(v, 6) for v in hi],
                      "size": [round(hi[axis] - lo[axis], 6) for axis in range(3)]}
            for axis in range(3):
                world_lo[axis] = min(world_lo[axis], lo[axis])
                world_hi[axis] = max(world_hi[axis], hi[axis])
        channels.facts["objects"].append({
            "node": instance["node"],
            "node_name": instance["node_name"],
            "mesh": instance["mesh"],
            "mesh_name": instance["mesh_name"],
            "primitives": len(primitives),
            "loops": instance_loops,
            "depth": instance["depth"],
            "mirrored": instance["mirrored"],
            "world_matrix": [round(v, 9) for v in instance["matrix"]],
            "world_bounds": bounds,
        })
    # Insertion order is numeric order (the primitive loop above sorts by the
    # numeric suffix); `sorted()` here would put TEXCOORD_10 before TEXCOORD_2 and
    # make "the second channel" ambiguous.
    channels.facts["channels"] = list(channels)
    channels.facts["loops"] = total_loops
    channels.facts["primitives"] = total_primitives
    if world_lo[0] <= world_hi[0]:
        channels.facts["world_bounds"] = {
            "min": [round(v, 6) for v in world_lo],
            "max": [round(v, 6) for v in world_hi],
            "size": [round(world_hi[axis] - world_lo[axis], 6) for axis in range(3)],
        }
    return channels


def measure_atlas(loop_uv, loop_position, face_loops, resolution,
                  padding_texels=LIGHTMAP_PADDING_TEXELS,
                  min_coverage=LIGHTMAP_MIN_ATLAS_COVERAGE,
                  overlap_raster=None, range_eps=1e-4, loop_instance=None):
    """Full acceptance measurement for one UV channel.

    ``loop_instance`` names the object each loop belongs to, so island
    connectivity stays object-aware while coverage, overlap and the gutter are
    measured across the complete atlas. Omit it for a single object.

    Returns a JSON-safe dict. `accepted` is True only when every requirement the
    policy states is proven by the measurements in the same dict - callers are
    not expected to re-derive pass/fail from individual numbers.
    """
    island_of_loop, island_count = build_islands(loop_uv, loop_position, face_loops,
                                                 eps=1e-6, loop_instance=loop_instance)
    object_count = len(set(loop_instance)) if loop_instance is not None else 1

    # Non-finite coordinates are the absence of a measurement, not a measurement.
    # NaN compares False against every threshold, so an unguarded policy check
    # reads "coverage is not below the floor" and the gap search then either
    # crashes on floor(NaN) or, for a single island, passes. Refuse explicitly,
    # before any geometry is computed.
    bad_uv = sum(1 for u, v in loop_uv
                 if not (math.isfinite(u) and math.isfinite(v)))
    bad_position = sum(1 for position in loop_position
                       if not all(math.isfinite(float(c)) for c in position))
    if bad_uv or bad_position:
        reasons = []
        if bad_uv:
            reasons.append("%d loop(s) carry non-finite UV coordinates" % bad_uv)
        if bad_position:
            reasons.append("%d loop(s) carry non-finite positions" % bad_position)
        return {
            "policy": UV_ATLAS_POLICY_VERSION,
            "resolution": int(resolution),
            "island_count": island_count,
            "object_count": object_count,
            "face_count": len(face_loops),
            "loop_count": len(loop_uv),
            "coverage": None,
            "min_coverage": min_coverage,
            "coverage_ok": False,
            "padding_texels_required": float(padding_texels),
            "min_gap_texels": None,
            "min_gap_at_least_texels": None,
            "gap_measured": False,
            "gap_ok": False,
            "overlap_texels": 0,
            "overlap_island_pairs": 0,
            "overlap_ok": False,
            "raster_resolution": int(overlap_raster or resolution),
            "occupied_texels": 0,
            "raster_coverage": 0.0,
            "faces_outside_range": 0,
            "range_ok": False,
            "degenerate_faces": 0,
            "degenerate_islands": 0,
            "finite_ok": False,
            "accepted": False,
            "reasons": reasons,
        }

    coverage = 0.0
    degenerate_faces = 0
    out_of_range = 0
    island_area = [0.0] * island_count
    polygons = []
    polygon_islands = []
    segments = []
    for face in face_loops:
        pts = [loop_uv[li] for li in face]
        area = abs(_signed_area(pts))
        coverage += area
        island = island_of_loop[face[0]]
        if area < DEGENERATE_AREA_FLOOR:
            degenerate_faces += 1
        island_area[island] += area
        polygons.append(pts)
        polygon_islands.append(island)
        for li in face:
            u, v = loop_uv[li]
            if u < -range_eps or u > 1.0 + range_eps or v < -range_eps or v > 1.0 + range_eps:
                out_of_range += 1
                break
        n = len(face)
        for i in range(n):
            a = loop_uv[face[i]]
            b = loop_uv[face[(i + 1) % n]]
            segments.append((island, a, b))

    singles = [ia for ia in island_area if ia < 1.0 / (resolution * resolution)]
    gap = measure_gap_texels(segments, resolution, padding_texels)
    raster = _raster_overlap(polygons, polygon_islands,
                             int(overlap_raster or resolution))
    raster_res = int(overlap_raster or resolution)

    reasons = []
    if island_count == 0:
        reasons.append("no UV islands")
    if coverage < min_coverage:
        reasons.append(
            "atlas covers %.2f%% of UV space (need >= %.2f%%)"
            % (coverage * 100.0, min_coverage * 100.0))
    if out_of_range:
        reasons.append("%d faces fall outside the 0..1 UV range" % out_of_range)
    if raster["overlap_texels"]:
        reasons.append("%d texels are claimed by two islands (%d island pairs)"
                       % (raster["overlap_texels"], raster["island_pairs"]))
    # A gap the search window never reaches is still a *measured* floor: the
    # window resolves every pair closer than `padding_texels`, so "not found"
    # proves the atlas is at least that far apart. Only a gap that was found
    # and is too small - or no gap evidence at all - fails.
    gap_ok = island_count <= 1 or gap is None or gap + 1e-9 >= padding_texels
    if island_count > 1 and gap is not None and gap + 1e-9 < padding_texels:
        reasons.append(
            "islands sit %.3f texels apart at %dpx (need >= %.1f)"
            % (gap, resolution, padding_texels))
    if island_count > 1 and gap is None and not segments:
        gap_ok = False
        reasons.append("inter-island gap could not be measured")
    if degenerate_faces:
        reasons.append("%d degenerate UV faces" % degenerate_faces)

    return {
        "policy": UV_ATLAS_POLICY_VERSION,
        "resolution": int(resolution),
        "island_count": island_count,
        "object_count": object_count,
        "face_count": len(face_loops),
        "loop_count": len(loop_uv),
        "finite_ok": True,
        "coverage": round(float(coverage), 6),
        "min_coverage": min_coverage,
        "coverage_ok": coverage >= min_coverage,
        "padding_texels_required": float(padding_texels),
        "min_gap_texels": None if gap is None else round(float(gap), 4),
        "min_gap_at_least_texels": float(padding_texels) if gap is None else None,
        "gap_measured": gap is not None,
        "gap_ok": gap_ok,
        "overlap_texels": raster["overlap_texels"],
        "overlap_island_pairs": raster["island_pairs"],
        "overlap_ok": raster["overlap_texels"] == 0,
        "raster_resolution": raster_res,
        "occupied_texels": raster["occupied_texels"],
        "raster_coverage": round(raster["occupied_texels"] / float(raster_res * raster_res), 6),
        "faces_outside_range": out_of_range,
        "range_ok": out_of_range == 0,
        "degenerate_faces": degenerate_faces,
        "degenerate_islands": len(singles),
        "accepted": not reasons,
        "reasons": reasons,
    }
