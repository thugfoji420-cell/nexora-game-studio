"""NEXORA re-materialization pass.

Imports an existing GLB, replaces its materials with a procedural node graph and
exports a NEW file. Geometry is read, measured before and after, and never
edited; the source file is never written to.

    blender --background --factory-startup --python nexora_rematerialize.py -- \
        --spec spec.json --output out.glb --report report.json --log pass.log
"""

import argparse
import json
import math
import sys
import traceback

import bpy
from mathutils import Vector

LOG = []


def log(message):
    LOG.append(str(message))


def parse_args():
    argv = sys.argv
    argv = argv[argv.index("--") + 1 :] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--report", required=True)
    parser.add_argument("--log", required=True)
    return parser.parse_args(argv)


# preset: (roughness, metallic, noise scale, bump strength, fallback colour, pattern)
PRESETS = {
    "wood": (0.55, 0.0, 6.0, 0.25, (0.32, 0.19, 0.09), "grain"),
    "weathered_wood": (0.78, 0.0, 9.0, 0.45, (0.25, 0.17, 0.11), "grain"),
    "stone": (0.85, 0.0, 4.0, 0.4, (0.35, 0.34, 0.32), "noise"),
    "brick": (0.8, 0.0, 5.0, 0.35, (0.46, 0.22, 0.16), "brick"),
    "concrete": (0.75, 0.0, 8.0, 0.2, (0.45, 0.45, 0.44), "noise"),
    "metal": (0.3, 1.0, 10.0, 0.08, (0.6, 0.62, 0.66), "brushed"),
    "rusted_metal": (0.7, 0.85, 12.0, 0.35, (0.36, 0.2, 0.12), "brushed"),
    "plastic": (0.25, 0.0, 15.0, 0.05, (0.2, 0.35, 0.5), "noise"),
    "fabric": (0.9, 0.0, 24.0, 0.3, (0.3, 0.28, 0.34), "noise"),
    "dirt": (0.95, 0.0, 7.0, 0.45, (0.28, 0.21, 0.14), "noise"),
    "sand": (0.92, 0.0, 18.0, 0.2, (0.62, 0.55, 0.38), "noise"),
    "snow": (0.55, 0.0, 5.0, 0.12, (0.85, 0.88, 0.92), "noise"),
    "painted": (0.45, 0.0, 11.0, 0.1, (0.35, 0.45, 0.4), "noise"),
}


def clamp(value, low, high):
    return max(low, min(high, value))


def hex_to_rgb(value, fallback):
    if not value or len(value) != 7 or not value.startswith("#"):
        return fallback
    try:
        return tuple(int(value[index : index + 2], 16) / 255.0 for index in (1, 3, 5))
    except ValueError:
        return fallback


def shade(rgb, factor):
    return (clamp(rgb[0] * factor, 0.0, 1.0), clamp(rgb[1] * factor, 0.0, 1.0), clamp(rgb[2] * factor, 0.0, 1.0), 1.0)


def build_material(spec):
    preset_name = spec.get("preset", "concrete")
    roughness, metallic, noise_scale, bump_strength, fallback, pattern = PRESETS.get(
        preset_name, PRESETS["concrete"]
    )
    base = hex_to_rgb(spec.get("baseColor", ""), fallback)
    wear = clamp(float(spec.get("wear", 0.0) or 0.0), 0.0, 1.0)
    variation = int(spec.get("variation", 0) or 0)
    if spec.get("roughness") is not None:
        roughness = clamp(float(spec["roughness"]), 0.0, 1.0)
    if spec.get("metallic") is not None:
        metallic = clamp(float(spec["metallic"]), 0.0, 1.0)
    if spec.get("noiseScale") is not None:
        noise_scale = max(0.1, float(spec["noiseScale"]))
    if spec.get("bumpStrength") is not None:
        bump_strength = clamp(float(spec["bumpStrength"]), 0.0, 1.0)

    material = bpy.data.materials.new(name=f"nexora_{preset_name}_remat")
    material.use_nodes = True
    tree = material.node_tree
    nodes, links = tree.nodes, tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    output.location = (700, 0)
    principled = nodes.new("ShaderNodeBsdfPrincipled")
    principled.location = (380, 0)
    principled.inputs["Roughness"].default_value = clamp(roughness + wear * 0.15, 0.0, 1.0)
    principled.inputs["Metallic"].default_value = metallic

    # Object coordinates: an imported mesh without UVs still gets a stable,
    # world-scaled pattern instead of a flat colour.
    coords = nodes.new("ShaderNodeTexCoord")
    coords.location = (-900, 0)
    mapping = nodes.new("ShaderNodeMapping")
    mapping.location = (-700, 0)
    mapping.inputs["Scale"].default_value = (1.0 + variation * 0.05, 1.0 + variation * 0.05, 1.0 + variation * 0.05)
    links.new(coords.outputs["Object"], mapping.inputs["Vector"])

    noise = nodes.new("ShaderNodeTexNoise")
    noise.location = (-480, 0)
    noise.inputs["Scale"].default_value = noise_scale
    noise.inputs["Detail"].default_value = 5.0
    noise.inputs["Roughness"].default_value = clamp(0.5 + wear * 0.4, 0.0, 1.0)
    links.new(mapping.outputs["Vector"], noise.inputs["Vector"])

    ramp = nodes.new("ShaderNodeValToRGB")
    ramp.location = (-180, 0)
    ramp.color_ramp.elements[0].position = clamp(0.25 + wear * 0.2, 0.02, 0.9)
    ramp.color_ramp.elements[1].position = clamp(0.8 - wear * 0.1, 0.1, 0.98)
    ramp.color_ramp.elements[0].color = shade(base, 0.55 - wear * 0.15)
    ramp.color_ramp.elements[1].color = shade(base, 1.1)

    # Where the base colour comes from. The Color Ramp node has no colour input
    # (only Fac) in Blender 5.2, so patterns that produce colour are wired
    # straight to the shader instead of through it.
    base_output = ramp.outputs["Color"]
    if pattern == "brick":
        brick = nodes.new("ShaderNodeTexBrick")
        brick.location = (-480, -260)
        brick.inputs["Scale"].default_value = max(1.0, noise_scale * 0.8)
        brick.inputs["Mortar Size"].default_value = 0.03 + wear * 0.03
        brick.inputs["Color1"].default_value = shade(base, 1.05)
        brick.inputs["Color2"].default_value = shade(base, 0.8)
        brick.inputs["Mortar"].default_value = shade(base, 0.55)
        links.new(mapping.outputs["Vector"], brick.inputs["Vector"])
        base_output = brick.outputs["Color"]
    elif pattern == "grain":
        wave = nodes.new("ShaderNodeTexWave")
        wave.location = (-480, -260)
        wave.inputs["Scale"].default_value = max(0.5, noise_scale * 0.6)
        wave.inputs["Distortion"].default_value = 8.0 + wear * 8.0
        wave.inputs["Detail"].default_value = 3.0
        stretch = nodes.new("ShaderNodeMapping")
        stretch.location = (-700, -260)
        stretch.inputs["Scale"].default_value = (1.0, 9.0, 1.0)
        links.new(coords.outputs["Object"], stretch.inputs["Vector"])
        links.new(stretch.outputs["Vector"], wave.inputs["Vector"])
        links.new(wave.outputs["Fac"], ramp.inputs["Fac"])
    elif pattern == "brushed":
        wave = nodes.new("ShaderNodeTexWave")
        wave.location = (-480, -260)
        wave.inputs["Scale"].default_value = max(1.0, noise_scale)
        wave.inputs["Distortion"].default_value = 1.0 + wear * 5.0
        links.new(mapping.outputs["Vector"], wave.inputs["Vector"])
        links.new(wave.outputs["Fac"], ramp.inputs["Fac"])
    else:
        links.new(noise.outputs["Fac"], ramp.inputs["Fac"])

    if wear > 0.01:
        # Grime: a second, coarser noise darkens the crevices.
        grime = nodes.new("ShaderNodeTexNoise")
        grime.location = (-480, -520)
        grime.inputs["Scale"].default_value = max(0.5, noise_scale * 0.35)
        grime.inputs["Detail"].default_value = 3.0
        links.new(mapping.outputs["Vector"], grime.inputs["Vector"])
        mix = nodes.new("ShaderNodeMixRGB")
        mix.location = (100, 0)
        mix.blend_type = "MULTIPLY"
        mix.inputs["Fac"].default_value = wear * 0.6
        mix.inputs["Color2"].default_value = (0.32, 0.28, 0.24, 1.0)
        links.new(base_output, mix.inputs["Color1"])
        links.new(grime.outputs["Fac"], mix.inputs["Fac"])
        links.new(mix.outputs["Color"], principled.inputs["Base Color"])
    else:
        links.new(base_output, principled.inputs["Base Color"])

    bump = nodes.new("ShaderNodeBump")
    bump.location = (150, -320)
    bump.inputs["Strength"].default_value = bump_strength
    links.new(noise.outputs["Fac"], bump.inputs["Height"])
    links.new(bump.outputs["Normal"], principled.inputs["Normal"])
    links.new(principled.outputs["BSDF"], output.inputs["Surface"])
    return material, {
        "preset": preset_name,
        "roughness": round(principled.inputs["Roughness"].default_value, 4),
        "metallic": round(metallic, 4),
        "noiseScale": round(noise_scale, 4),
        "bumpStrength": round(bump_strength, 4),
        "wear": round(wear, 4),
        "variation": variation,
        "baseColor": spec.get("baseColor", "") or "#%02x%02x%02x" % tuple(int(c * 255) for c in base),
    }


def mesh_stats(objects):
    meshes = 0
    vertices = 0
    triangles = 0
    material_slots = 0
    uvs = True
    minimum = [math.inf, math.inf, math.inf]
    maximum = [-math.inf, -math.inf, -math.inf]
    for obj in objects:
        if obj.type != "MESH":
            continue
        meshes += 1
        mesh = obj.data
        mesh.calc_loop_triangles()
        vertices += len(mesh.vertices)
        triangles += len(mesh.loop_triangles)
        material_slots += len(obj.material_slots)
        if not mesh.uv_layers:
            uvs = False
        for corner in obj.bound_box:
            world = obj.matrix_world @ Vector(corner)
            for axis in range(3):
                minimum[axis] = min(minimum[axis], world[axis])
                maximum[axis] = max(maximum[axis], world[axis])
    if meshes == 0:
        raise ValueError("the imported file contains no mesh objects")
    return {
        "objects": meshes,
        "meshes": meshes,
        "vertices": vertices,
        "triangles": triangles,
        "materialSlots": material_slots,
        "dimensions": {
            "width": round(maximum[0] - minimum[0], 4),
            "height": round(maximum[2] - minimum[2], 4),
            "depth": round(maximum[1] - minimum[1], 4),
        },
        "uvsPresent": uvs,
    }


def geometry_key(stats):
    """What must not change when only materials are replaced."""
    return (
        stats["meshes"],
        stats["vertices"],
        stats["triangles"],
        tuple(round(value, 3) for value in stats["dimensions"].values()),
    )


def assign(objects, material):
    applied = 0
    for obj in objects:
        if obj.type != "MESH":
            continue
        obj.data.materials.clear()
        obj.data.materials.append(material)
        for polygon in obj.data.polygons:
            polygon.material_index = 0
        applied += 1
    return applied


def main():
    args = parse_args()
    with open(args.spec, "r", encoding="utf-8") as handle:
        spec = json.load(handle)
    source = spec["sourcePath"]
    log(f"source={source}")

    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.import_scene.gltf(filepath=source)
    objects = list(bpy.context.scene.objects)
    before = mesh_stats(objects)

    material, effective = build_material(spec)
    applied = assign(objects, material)
    after = mesh_stats(objects)

    for obj in objects:
        obj.select_set(obj.type == "MESH")
    bpy.ops.export_scene.gltf(
        filepath=args.output,
        export_format="GLB",
        use_selection=True,
        export_apply=False,
    )

    report = {
        "status": "COMPLETED",
        "sourcePath": source,
        "before": before,
        "after": after,
        "appliedMeshes": applied,
        "material": {
            "name": material.name,
            "shader": "procedural_nodes",
            "bakedMaps": [],
            "parameters": effective,
        },
        "geometryPreserved": geometry_key(before) == geometry_key(after),
        "blenderVersion": bpy.app.version_string,
        "errors": [],
    }
    with open(args.report, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2)
    with open(args.log, "w", encoding="utf-8") as handle:
        handle.write("\n".join(LOG) + "\n")
    print(json.dumps({"status": "COMPLETED", "preset": effective["preset"]}))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:  # noqa: BLE001 - the report is the error channel
        trace = traceback.format_exc()
        try:
            args = parse_args()
            with open(args.report, "w", encoding="utf-8") as handle:
                json.dump({"status": "FAILED", "errors": [str(error)], "traceback": trace}, handle, indent=2)
            with open(args.log, "w", encoding="utf-8") as handle:
                handle.write(trace)
        except Exception:
            pass
        print(json.dumps({"status": "FAILED", "errors": [str(error)]}))
        sys.exit(1)
