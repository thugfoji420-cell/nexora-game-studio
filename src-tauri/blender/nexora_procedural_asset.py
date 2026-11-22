"""NEXORA procedural asset generator.

One parameterized Blender pass, driven by a JSON spec:

    blender --background --factory-startup --python nexora_procedural_asset.py -- \
        --spec spec.json --output asset.glb --report report.json --log pass.log

Every kind here produces real geometry (no primitives glued together as a fake
"asset"): dimensions, segment counts, damage and style come from the spec, and
the material is a real node graph built in this file. No image maps are claimed
unless the pass actually wrote them -- it never does, so reports say
"procedural shader, no baked maps".
"""

import argparse
import json
import math
import random
import sys
import traceback

import bpy
import bmesh
from mathutils import Vector

LOG_LINES = []


def log(message):
    LOG_LINES.append(str(message))


def parse_args():
    argv = sys.argv
    argv = argv[argv.index("--") + 1 :] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--report", required=True)
    parser.add_argument("--log", required=True)
    return parser.parse_args(argv)


def reset_scene():
    bpy.ops.wm.read_factory_settings(use_empty=True)


def new_object(name, bm):
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.collection.objects.link(obj)
    return obj


def box(name, size, location=(0, 0, 0), rotation=(0, 0, 0)):
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    for vert in bm.verts:
        vert.co.x *= size[0]
        vert.co.y *= size[1]
        vert.co.z *= size[2]
    obj = new_object(name, bm)
    obj.location = Vector(location)
    obj.rotation_euler = rotation
    return obj


def cylinder(name, radius, depth, location=(0, 0, 0), segments=16, rotation=(0, 0, 0)):
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=max(3, segments),
        radius1=radius,
        radius2=radius,
        depth=depth,
    )
    obj = new_object(name, bm)
    obj.location = Vector(location)
    obj.rotation_euler = rotation
    return obj


def tapered(name, radius_bottom, radius_top, depth, location=(0, 0, 0), segments=16):
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=max(3, segments),
        radius1=radius_bottom,
        radius2=radius_top,
        depth=depth,
    )
    obj = new_object(name, bm)
    obj.location = Vector(location)
    return obj


def cone(name, radius, depth, location=(0, 0, 0), segments=12):
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=max(3, segments),
        radius1=radius,
        radius2=0.0,
        depth=depth,
    )
    obj = new_object(name, bm)
    obj.location = Vector(location)
    return obj


def sphere(name, radius, location=(0, 0, 0), subdivisions=2):
    bm = bmesh.new()
    bmesh.ops.create_icosphere(bm, subdivisions=max(1, subdivisions), radius=radius)
    obj = new_object(name, bm)
    obj.location = Vector(location)
    return obj


def jitter_mesh(obj, amount, rng):
    """Deterministic vertex noise: the only "damage" that stays mesh-real."""
    if amount <= 0:
        return
    mesh = obj.data
    for vert in mesh.vertices:
        vert.co.x += rng.uniform(-amount, amount)
        vert.co.y += rng.uniform(-amount, amount)
        vert.co.z += rng.uniform(-amount, amount)


def join(name, objects):
    """Join parts into one mesh object so the exported GLB is one asset."""
    if not objects:
        raise ValueError("nothing to join")
    for obj in objects:
        obj.select_set(True)
    bpy.context.view_layer.objects.active = objects[0]
    bpy.ops.object.join()
    merged = bpy.context.view_layer.objects.active
    merged.name = name
    merged.data.name = name
    for poly in merged.data.polygons:
        poly.use_smooth = False
    return merged


# ── Generators ──────────────────────────────────────────────────────────────
# Each returns a list of objects; the caller joins them and applies the material.


def build_crate(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    plank = max(0.02, min(w, h, d) * 0.06)
    parts = [box("crate_body", (w * 0.94, d * 0.94, h * 0.94), (0, 0, h / 2))]
    # Real framing: four corner posts plus top and bottom rails on every face.
    for sx in (-1, 1):
        for sy in (-1, 1):
            parts.append(
                box(
                    "crate_post",
                    (plank, plank, h),
                    (sx * (w / 2 - plank / 2), sy * (d / 2 - plank / 2), h / 2),
                )
            )
    for sz in (plank / 2, h - plank / 2):
        parts.append(box("crate_rail_x", (w, plank, plank), (0, d / 2, sz)))
        parts.append(box("crate_rail_y", (plank, d, plank), (w / 2, 0, sz)))
    for index in range(max(1, int(spec["segments"]))):
        z = (index + 0.5) * h / max(1, int(spec["segments"]))
        parts.append(box("crate_slat", (w * 0.96, plank * 0.6, plank * 0.6), (0, -d / 2, z)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.02, rng)
    return parts


def build_barrel(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    radius = min(w, d) / 2
    segments = 16 if not spec["low_poly"] else 10
    parts = [
        tapered("barrel_body", radius * 0.86, radius, h * 0.46, (0, 0, h * 0.5), segments),
        tapered("barrel_body_top", radius, radius * 0.86, h * 0.46, (0, 0, h * 0.5 + h * 0.46), segments),
        tapered("barrel_body_bottom", radius * 0.86, radius, h * 0.46, (0, 0, h * 0.04), segments),
    ]
    # Barrel geometry is mirrored: build the lower half and the upper half.
    parts[1].rotation_euler = (math.pi, 0, 0)
    parts[1].location = (0, 0, h * 0.5 + h * 0.02)
    for index in range(3):
        z = h * (0.2 + index * 0.3)
        ring = cylinder(f"barrel_hoop_{index}", radius * 1.02, h * 0.05, (0, 0, z), segments)
        parts.append(ring)
    parts.append(cylinder("barrel_lid", radius * 0.9, h * 0.04, (0, 0, h * 0.99), segments))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.012, rng)
    return parts


def build_container(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    wall = max(0.04, min(w, h, d) * 0.02)
    parts = [
        box("container_floor", (w, d, wall), (0, 0, wall / 2)),
        box("container_roof", (w, d, wall), (0, 0, h - wall / 2)),
        box("container_wall_x_a", (wall, d, h), (w / 2 - wall / 2, 0, h / 2)),
        box("container_wall_x_b", (wall, d, h), (-w / 2 + wall / 2, 0, h / 2)),
        box("container_wall_y_a", (w, wall, h), (0, d / 2 - wall / 2, h / 2)),
        box("container_wall_y_b", (w, wall, h), (0, -d / 2 + wall / 2, h / 2)),
    ]
    ribs = max(3, int(spec["segments"]))
    for index in range(ribs):
        y = -d / 2 + (index + 0.5) * d / ribs
        for sx in (-1, 1):
            parts.append(box("container_rib", (wall * 0.8, wall * 1.6, h * 0.92), (sx * (w / 2 + wall * 0.3), y, h / 2)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.01, rng)
    return parts


def build_table(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    top = max(0.03, h * 0.06)
    leg = max(0.04, min(w, d) * 0.06)
    parts = [box("table_top", (w, d, top), (0, 0, h - top / 2))]
    inset_x, inset_y = w / 2 - leg, d / 2 - leg
    for sx in (-1, 1):
        for sy in (-1, 1):
            parts.append(box("table_leg", (leg, leg, h - top), (sx * inset_x, sy * inset_y, (h - top) / 2)))
    parts.append(box("table_apron_x", (w * 0.9, leg * 0.6, top * 0.9), (0, inset_y, h - top * 1.6)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.008, rng)
    return parts


def build_chair(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    leg = max(0.03, min(w, d) * 0.08)
    seat = h * 0.45
    parts = [box("chair_seat", (w, d, leg * 1.4), (0, 0, seat))]
    for sx in (-1, 1):
        for sy in (-1, 1):
            parts.append(box("chair_leg", (leg, leg, seat), (sx * (w / 2 - leg), sy * (d / 2 - leg), seat / 2)))
    back = max(0.04, h * 0.06)
    for sx in (-1, 1):
        parts.append(box("chair_back_post", (leg * 0.8, leg * 0.8, h - seat), (sx * (w / 2 - leg), -d / 2 + leg, seat + (h - seat) / 2)))
    slats = max(1, int(spec["segments"]))
    for index in range(slats):
        z = seat + (index + 0.5) * (h - seat - back) / slats
        parts.append(box("chair_back_slat", (w * 0.92, back * 0.8, back), (0, -d / 2 + leg, z)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.006, rng)
    return parts


def build_shelf(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    panel = max(0.02, min(w, h, d) * 0.04)
    parts = [
        box("shelf_side_a", (panel, d, h), (w / 2 - panel / 2, 0, h / 2)),
        box("shelf_side_b", (panel, d, h), (-w / 2 + panel / 2, 0, h / 2)),
        box("shelf_back", (w, panel * 0.6, h), (0, d / 2 - panel * 0.3, h / 2)),
    ]
    levels = max(2, int(spec["segments"]))
    for index in range(levels):
        z = panel / 2 + index * (h - panel) / max(1, levels - 1)
        parts.append(box("shelf_board", (w - panel * 2, d * 0.94, panel), (0, 0, z)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.006, rng)
    return parts


def build_wall(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    parts = [box("wall_body", (w, d, h), (0, 0, h / 2))]
    courses = 4 if spec["low_poly"] else 8
    bricks = max(3, int(spec["segments"]) * 2)
    for course in range(courses):
        z = (course + 0.5) * h / courses
        offset = 0.5 if course % 2 else 0.0
        for index in range(bricks):
            x = -w / 2 + (index + 0.5 + offset) * w / bricks
            if abs(x) > w / 2 - w / bricks * 0.4:
                continue
            parts.append(box("wall_brick", (w / bricks * 0.86, d * 0.08, h / courses * 0.8), (x, -d / 2, z)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.012, rng)
    return parts


def build_door(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    frame = max(0.04, min(w, h) * 0.08)
    parts = [
        box("door_slab", (w - frame * 2, d, h - frame), (0, 0, (h - frame) / 2 + frame)),
        box("door_frame_a", (frame, d, h), (w / 2 - frame / 2, 0, h / 2)),
        box("door_frame_b", (frame, d, h), (-w / 2 + frame / 2, 0, h / 2)),
        box("door_frame_top", (w, d, frame), (0, 0, h - frame / 2)),
    ]
    panels = max(1, int(spec["segments"]))
    for index in range(panels):
        z = frame + (index + 0.5) * (h - frame * 2) / panels
        parts.append(box("door_panel", (w - frame * 3, d * 0.4, (h - frame * 2) / panels * 0.7), (0, -d * 0.6, z)))
    parts.append(cylinder("door_handle", max(0.015, w * 0.02), d * 1.6, (w * 0.28, -d, h * 0.42), 10, (math.pi / 2, 0, 0)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.004, rng)
    return parts


def build_window(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    frame = max(0.04, min(w, h) * 0.08)
    parts = [
        box("window_frame_a", (frame, d, h), (w / 2 - frame / 2, 0, h / 2)),
        box("window_frame_b", (frame, d, h), (-w / 2 + frame / 2, 0, h / 2)),
        box("window_frame_top", (w, d, frame), (0, 0, h - frame / 2)),
        box("window_frame_bottom", (w, d, frame), (0, 0, frame / 2)),
        box("window_glass", (w - frame * 2, d * 0.35, h - frame * 2), (0, 0, h / 2)),
    ]
    mullions = max(1, int(spec["segments"]))
    for index in range(1, mullions + 1):
        x = -w / 2 + index * w / (mullions + 1)
        parts.append(box("window_mullion", (frame * 0.5, d * 0.6, h - frame * 2), (x, 0, h / 2)))
    parts.append(box("window_transom", (w - frame * 2, d * 0.6, frame * 0.5), (0, 0, h * 0.62)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.004, rng)
    return parts


def build_stairs(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    steps = max(2, int(spec["segments"]))
    rise, run = h / steps, d / steps
    parts = []
    for index in range(steps):
        parts.append(
            box(
                "stair_step",
                (w, run, rise * (index + 1)),
                (0, -d / 2 + run * (index + 0.5), rise * (index + 1) / 2),
            )
        )
    parts.append(box("stair_stringer_a", (w * 0.08, d, h * 0.06), (w / 2 - w * 0.04, 0, h * 0.5)))
    parts.append(box("stair_stringer_b", (w * 0.08, d, h * 0.06), (-w / 2 + w * 0.04, 0, h * 0.5)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.006, rng)
    return parts


def build_platform(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    parts = [box("platform_deck", (w, h, d), (0, 0, h / 2))]
    trim = max(0.03, h * 0.6)
    for sx in (-1, 1):
        parts.append(box("platform_trim_x", (trim, h * 1.2, d), (sx * (w / 2 - trim / 2), 0, h / 2)))
    for sy in (-1, 1):
        parts.append(box("platform_trim_y", (w, h * 1.2, trim), (0, sy * (d / 2 - trim / 2), h / 2)))
    legs = max(2, int(spec["segments"]))
    if h > 0.4:
        for index in range(legs):
            x = -w / 2 + (index + 1) * w / (legs + 1)
            parts.append(cylinder("platform_leg", max(0.05, min(w, d) * 0.03), h, (x, 0, -h / 2), 8))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.006, rng)
    return parts


def build_pipe(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    radius = min(w, d) / 2
    segments = 12 if spec["low_poly"] else 20
    parts = [
        cylinder("pipe_body", radius, h, (0, 0, h / 2), segments),
        cylinder("pipe_flange_a", radius * 1.16, h * 0.05, (0, 0, h * 0.04), segments),
        cylinder("pipe_flange_b", radius * 1.16, h * 0.05, (0, 0, h * 0.96), segments),
    ]
    joint_count = max(1, int(spec["segments"]) // 2)
    for index in range(joint_count):
        z = h * (index + 1) / (joint_count + 1)
        parts.append(cylinder("pipe_collar", radius * 1.08, h * 0.03, (0, 0, z), segments))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.006, rng)
    return parts


def build_fence(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    post = max(0.04, min(w, h) * 0.06)
    pickets = max(2, int(spec["segments"]))
    parts = []
    for sx in (-1, 1):
        parts.append(box("fence_post", (post, post, h), (sx * (w / 2 - post / 2), 0, h / 2)))
    for height_ratio in (0.35, 0.75):
        parts.append(box("fence_rail", (w, d, post * 0.5), (0, 0, h * height_ratio)))
    for index in range(pickets):
        x = -w / 2 + post + (index + 0.5) * (w - post * 2) / pickets
        parts.append(box("fence_picket", (post * 0.6, d * 0.8, h * 0.9), (x, 0, h * 0.45)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.01, rng)
    return parts


def build_road_segment(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    parts = [box("road_surface", (w, h, d), (0, 0, h / 2))]
    for sx in (-1, 1):
        parts.append(box("road_shoulder", (w * 0.06, h * 1.1, d), (sx * (w * 0.44), 0, h / 2)))
    marks = max(2, int(spec["segments"]))
    for index in range(marks):
        z = -d / 2 + (index + 0.5) * d / marks
        parts.append(box("road_marking", (w * 0.05, h * 1.2, d / marks * 0.4), (0, 0, h / 2)))
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.004, rng)
    return parts


def build_rock(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    subdivisions = 1 if spec["low_poly"] else 2 + min(2, int(spec["segments"]) // 6)
    shards = max(1, int(spec["segments"]) // 4)
    parts = []
    for index in range(shards):
        shard = sphere(f"rock_shard_{index}", 1.0, (0, 0, h * 0.5), subdivisions)
        spread = min(w, d) * 0.22
        shard.scale = (w / 2 * rng.uniform(0.55, 1.0), d / 2 * rng.uniform(0.55, 1.0), h / 2 * rng.uniform(0.6, 1.0))
        shard.location = (
            rng.uniform(-spread, spread) * index,
            rng.uniform(-spread, spread) * index,
            h * 0.5,
        )
        jitter_mesh(shard, 0.08 + spec["damage"] * 0.25, rng)
        parts.append(shard)
    return parts


def build_tree(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    trunk_radius = max(0.04, min(w, d) * 0.09)
    trunk_height = h * 0.55
    parts = [tapered("tree_trunk", trunk_radius * 1.25, trunk_radius * 0.7, trunk_height, (0, 0, trunk_height / 2), 10)]
    layers = 2 if spec["low_poly"] else 3 + min(2, int(spec["segments"]) // 8)
    segments = 6 if spec["low_poly"] else 10
    for index in range(layers):
        ratio = index / max(1, layers)
        radius = (min(w, d) / 2) * (0.85 - ratio * 0.45)
        depth = (h - trunk_height) / layers * 1.5
        z = trunk_height + ratio * (h - trunk_height) + depth * 0.35
        canopy = cone(f"tree_canopy_{index}", radius, depth, (0, 0, z), segments)
        canopy.rotation_euler = (0, 0, rng.uniform(0, math.tau))
        parts.append(canopy)
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.02, rng)
    return parts


def build_bush(spec, rng):
    w, h, d = spec["width"], spec["height"], spec["depth"]
    clusters = max(1, int(spec["segments"]) // 3 + 1)
    subdivisions = 1 if spec["low_poly"] else 2
    parts = []
    for index in range(clusters):
        blob = sphere(f"bush_blob_{index}", 1.0, (0, 0, h * 0.45), subdivisions)
        blob.scale = (w / 2 * rng.uniform(0.55, 0.85), d / 2 * rng.uniform(0.55, 0.85), h / 2 * rng.uniform(0.5, 0.9))
        blob.location = (
            rng.uniform(-w * 0.2, w * 0.2),
            rng.uniform(-d * 0.2, d * 0.2),
            h * rng.uniform(0.35, 0.6),
        )
        parts.append(blob)
    for part in parts:
        jitter_mesh(part, spec["damage"] * 0.05, rng)
    return parts


BUILDERS = {
    "crate": build_crate,
    "barrel": build_barrel,
    "container": build_container,
    "table": build_table,
    "chair": build_chair,
    "shelf": build_shelf,
    "wall": build_wall,
    "door": build_door,
    "window": build_window,
    "stairs": build_stairs,
    "platform": build_platform,
    "pipe": build_pipe,
    "fence": build_fence,
    "road_segment": build_road_segment,
    "rock": build_rock,
    "tree": build_tree,
    "bush": build_bush,
}


# ── Procedural materials ────────────────────────────────────────────────────
# Real node graphs; no image textures are created or claimed.

PRESETS = {
    # roughness, metallic, noise scale, bump strength, base tint fallback
    "wood": (0.55, 0.0, 6.0, 0.25, (0.32, 0.19, 0.09)),
    "weathered_wood": (0.78, 0.0, 9.0, 0.45, (0.25, 0.17, 0.11)),
    "stone": (0.85, 0.0, 4.0, 0.4, (0.35, 0.34, 0.32)),
    "brick": (0.8, 0.0, 5.0, 0.35, (0.46, 0.22, 0.16)),
    "concrete": (0.75, 0.0, 8.0, 0.2, (0.45, 0.45, 0.44)),
    "metal": (0.3, 1.0, 10.0, 0.08, (0.6, 0.62, 0.66)),
    "rusted_metal": (0.7, 0.85, 12.0, 0.35, (0.36, 0.2, 0.12)),
    "plastic": (0.25, 0.0, 15.0, 0.05, (0.2, 0.35, 0.5)),
    "fabric": (0.9, 0.0, 24.0, 0.3, (0.3, 0.28, 0.34)),
    "dirt": (0.95, 0.0, 7.0, 0.45, (0.28, 0.21, 0.14)),
    "sand": (0.92, 0.0, 18.0, 0.2, (0.62, 0.55, 0.38)),
    "snow": (0.55, 0.0, 5.0, 0.12, (0.85, 0.88, 0.92)),
    "painted": (0.45, 0.0, 11.0, 0.1, (0.35, 0.45, 0.4)),
}


def hex_to_rgb(value, fallback):
    if not value or len(value) != 7 or not value.startswith("#"):
        return fallback
    try:
        return tuple(int(value[index : index + 2], 16) / 255.0 for index in (1, 3, 5))
    except ValueError:
        return fallback


def build_material(preset_name, color_hex):
    preset = PRESETS.get(preset_name, PRESETS["concrete"])
    roughness, metallic, noise_scale, bump_strength, fallback_color = preset
    base = hex_to_rgb(color_hex, fallback_color)

    material = bpy.data.materials.new(name=f"nexora_{preset_name}")
    material.use_nodes = True
    tree = material.node_tree
    nodes, links = tree.nodes, tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    output.location = (600, 0)
    principled = nodes.new("ShaderNodeBsdfPrincipled")
    principled.location = (300, 0)
    principled.inputs["Roughness"].default_value = roughness
    principled.inputs["Metallic"].default_value = metallic

    tex = nodes.new("ShaderNodeTexNoise")
    tex.location = (-300, 0)
    tex.inputs["Scale"].default_value = noise_scale
    tex.inputs["Detail"].default_value = 4.0 if preset_name not in ("plastic", "snow") else 1.5

    ramp = nodes.new("ShaderNodeValToRGB")
    ramp.location = (0, 0)
    ramp.color_ramp.elements[0].position = 0.25
    ramp.color_ramp.elements[1].position = 0.8

    def shade(rgb, factor):
        return (min(1.0, rgb[0] * factor), min(1.0, rgb[1] * factor), min(1.0, rgb[2] * factor), 1.0)

    # Preset-specific pattern: brick joints, metal rust streaks, wood grain.
    # The Color Ramp node takes only a Fac input in Blender 5.2, so a pattern
    # that produces its own colour is wired straight to the shader.
    base_output = ramp.outputs["Color"]
    if preset_name == "brick":
        pattern = nodes.new("ShaderNodeTexBrick")
        pattern.location = (-300, -260)
        pattern.inputs["Scale"].default_value = 5.0
        pattern.inputs["Mortar Size"].default_value = 0.04
        pattern.inputs["Color1"].default_value = shade(base, 1.05)
        pattern.inputs["Color2"].default_value = shade(base, 0.82)
        pattern.inputs["Mortar"].default_value = (0.62, 0.6, 0.56, 1.0)
        base_output = pattern.outputs["Color"]
    elif preset_name in ("metal", "rusted_metal"):
        wave = nodes.new("ShaderNodeTexWave")
        wave.location = (-300, -260)
        wave.inputs["Scale"].default_value = noise_scale * 0.7
        wave.inputs["Distortion"].default_value = 6.0 if preset_name == "rusted_metal" else 1.0
        links.new(wave.outputs["Fac"], ramp.inputs["Fac"])
        if preset_name == "rusted_metal":
            principled.inputs["Metallic"].default_value = 0.6
    elif preset_name in ("wood", "weathered_wood"):
        wave = nodes.new("ShaderNodeTexWave")
        wave.location = (-300, -260)
        wave.inputs["Scale"].default_value = noise_scale
        wave.inputs["Distortion"].default_value = 12.0
        wave.inputs["Detail"].default_value = 3.0
        mapping = nodes.new("ShaderNodeMapping")
        mapping.location = (-520, -260)
        mapping.inputs["Scale"].default_value = (1.0, 8.0, 1.0)
        links.new(mapping.outputs["Vector"], wave.inputs["Vector"])
        links.new(wave.outputs["Fac"], ramp.inputs["Fac"])
    else:
        links.new(tex.outputs["Fac"], ramp.inputs["Fac"])

    ramp.color_ramp.elements[0].color = shade(base, 0.62)
    ramp.color_ramp.elements[1].color = shade(base, 1.15)
    links.new(base_output, principled.inputs["Base Color"])

    bump = nodes.new("ShaderNodeBump")
    bump.location = (60, -320)
    bump.inputs["Strength"].default_value = bump_strength
    links.new(tex.outputs["Fac"], bump.inputs["Height"])
    links.new(bump.outputs["Normal"], principled.inputs["Normal"])
    links.new(principled.outputs["BSDF"], output.inputs["Surface"])
    return material


def apply_material(obj, material):
    obj.data.materials.clear()
    obj.data.materials.append(material)
    for poly in obj.data.polygons:
        poly.material_index = 0


def main():
    args = parse_args()
    log(f"spec={args.spec}")
    with open(args.spec, "r", encoding="utf-8") as handle:
        spec = json.load(handle)
    # The Rust spec is serialized camelCase; accept both spellings so a hand-
    # written spec behaves exactly like one the app wrote.
    spec.setdefault("low_poly", spec.get("lowPoly", False))
    kind = spec["kind"]
    builder = BUILDERS.get(kind)
    if builder is None:
        raise ValueError(f"unsupported procedural kind: {kind}")
    rng = random.Random(int(spec.get("variation", 0)) * 7919 + len(kind))
    reset_scene()
    parts = builder(spec, rng)
    obj = join(f"nexora_{kind}", parts)
    material = build_material(spec.get("material", "concrete"), spec.get("materialColor", ""))
    apply_material(obj, material)
    # A UV unwrap keeps the asset usable by engines that require one. Failure is
    # reported, not hidden: the GLB is still geometric without UVs.
    uv_warning = None
    try:
        bpy.context.view_layer.objects.active = obj
        bpy.ops.object.mode_set(mode="EDIT")
        bpy.ops.mesh.select_all(action="SELECT")
        bpy.ops.uv.smart_project(angle_limit=math.radians(66.0), island_margin=0.02)
        bpy.ops.object.mode_set(mode="OBJECT")
    except Exception as error:  # noqa: BLE001 - reported in the pass report
        uv_warning = f"UV unwrap skipped: {error}"
        log(uv_warning)
        try:
            bpy.ops.object.mode_set(mode="OBJECT")
        except Exception:
            pass

    bpy.ops.object.select_all(action="DESELECT")
    obj.select_set(True)
    bpy.context.view_layer.objects.active = obj
    bpy.ops.export_scene.gltf(
        filepath=args.output,
        export_format="GLB",
        use_selection=True,
        export_apply=True,
    )

    mesh = obj.data
    mesh.calc_loop_triangles()
    report = {
        "status": "COMPLETED",
        "kind": kind,
        "objects": 1,
        "vertices": len(mesh.vertices),
        "triangles": len(mesh.loop_triangles),
        "dimensions": {
            "width": round(float(obj.dimensions.x), 4),
            "height": round(float(obj.dimensions.y), 4),
            "depth": round(float(obj.dimensions.z), 4),
        },
        "material": {
            "name": material.name,
            "shader": "procedural_nodes",
            "preset": spec.get("material"),
            "bakedMaps": [],
        },
        "uvs": uv_warning is None,
        "uvWarning": uv_warning,
        "blenderVersion": bpy.app.version_string,
        "errors": [],
    }
    with open(args.report, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2)
    with open(args.log, "w", encoding="utf-8") as handle:
        handle.write("\n".join(LOG_LINES) + "\n")
    print(json.dumps({"status": "COMPLETED", "kind": kind}))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:  # noqa: BLE001 - the report is the error channel
        detail = f"{error}"
        trace = traceback.format_exc()
        payload = {"status": "FAILED", "errors": [detail], "traceback": trace}
        try:
            args = parse_args()
            with open(args.report, "w", encoding="utf-8") as handle:
                json.dump(payload, handle, indent=2)
            with open(args.log, "w", encoding="utf-8") as handle:
                handle.write("\n".join(LOG_LINES) + "\n" + trace)
        except Exception:
            pass
        print(json.dumps(payload))
        sys.exit(1)
