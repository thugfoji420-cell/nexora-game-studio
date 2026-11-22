"""Apply texture maps to an existing GLB as a glTF-compatible PBR material.

The pass is deliberately additive: geometry, topology, transforms, object
hierarchy and LOD/collider files are never rewritten. It only

  * imports the source GLB,
  * makes sure every mesh has a usable UV map (existing ones are kept; missing
    ones are unwrapped with Smart UV Project and that method is reported),
  * builds one Principled BSDF material that samples the supplied base colour
    and, when they exist, the normal / roughness / metallic maps,
  * exports a *new* GLB next to the job, leaving the source file untouched.

Only maps that were actually supplied are wired. Everything else is reported as
missing instead of being filled with a guessed value; roughness/metallic fall
back to plain scalar values, never fabricated textures.
"""

import argparse
import json
import os
import sys
import traceback

import bpy

# Base colour is a colour map; the other three encode data and must not be
# gamma-corrected on import, or the material would be physically wrong.
DATA_MAPS = ("normal", "roughness", "metallic")


def log(line, handle):
    handle.write(str(line) + "\n")
    handle.flush()


def parse_args():
    argv = sys.argv
    if "--" in argv:
        argv = argv[argv.index("--") + 1:]
    else:
        argv = []
    parser = argparse.ArgumentParser(description="NEXORA material application")
    parser.add_argument("--input", required=True)
    parser.add_argument("--base-color", required=True)
    parser.add_argument("--normal", default=None)
    parser.add_argument("--roughness-map", default=None)
    parser.add_argument("--metallic-map", default=None)
    parser.add_argument("--output", required=True)
    parser.add_argument("--resolution", type=int, default=1024)
    parser.add_argument("--style", default="pbr")
    parser.add_argument("--roughness", type=float, default=0.5)
    parser.add_argument("--metallic", type=float, default=0.0)
    parser.add_argument("--uv-mode", default="auto", choices=["auto", "require"])
    parser.add_argument("--report", required=True)
    parser.add_argument("--log", required=True)
    return parser.parse_args(argv)


def mesh_objects():
    return [obj for obj in bpy.data.objects if obj.type == "MESH"]


def uv_layer_for(obj):
    if not obj.data.uv_layers:
        return None
    return obj.data.uv_layers.active or obj.data.uv_layers[0]


def unwrap(obj):
    """Smart UV Project on one object, returning the method actually used."""
    view_layer = bpy.context.view_layer
    for candidate in view_layer.objects:
        try:
            candidate.select_set(False)
        except RuntimeError:
            pass
    view_layer.objects.active = obj
    obj.select_set(True)
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.smart_project(angle_limit=1.1519173063162575, island_margin=0.005)
    bpy.ops.object.mode_set(mode="OBJECT")
    obj.select_set(False)
    return "smart_uv_project"


def uv_bounds(obj):
    """Sampled UV range; a zero-area range means the layout is unusable."""
    layer = uv_layer_for(obj)
    if layer is None:
        return None
    uvs = layer.data
    if len(uvs) == 0:
        return {"minU": 0.0, "maxU": 0.0, "minV": 0.0, "maxV": 0.0}
    us = [loop.uv[0] for loop in uvs]
    vs = [loop.uv[1] for loop in uvs]
    return {"minU": min(us), "maxU": max(us), "minV": min(vs), "maxV": max(vs)}


def load_map(path, data_map):
    if path is None:
        return None
    if not os.path.isfile(path):
        raise RuntimeError("map file not found: %s" % path)
    image = bpy.data.images.load(path, check_existing=True)
    if data_map:
        image.colorspace_settings.name = "Non-Color"
    else:
        image.colorspace_settings.name = "sRGB"
    return image


def build_material(args, report):
    material = bpy.data.materials.new(name="NEXORA_Material")
    material.use_nodes = True
    nodes = material.node_tree.nodes
    links = material.node_tree.links
    nodes.clear()

    output = nodes.new("ShaderNodeOutputMaterial")
    output.location = (700, 0)
    shader = nodes.new("ShaderNodeBsdfPrincipled")
    shader.location = (300, 0)
    shader.inputs["Roughness"].default_value = max(0.0, min(1.0, args.roughness))
    shader.inputs["Metallic"].default_value = max(0.0, min(1.0, args.metallic))
    links.new(shader.outputs["BSDF"], output.inputs["Surface"])

    applied = []

    base = load_map(args.base_color, data_map=False)
    tex = nodes.new("ShaderNodeTexImage")
    tex.location = (-400, 200)
    tex.image = base
    tex.interpolation = "Linear"
    tex.label = "base_color"
    links.new(tex.outputs["Color"], shader.inputs["Base Color"])
    applied.append("baseColor")
    report["maps"].append(
        {
            "id": "base_color",
            "path": args.base_color,
            "width": base.size[0],
            "height": base.size[1],
            "colorspace": base.colorspace_settings.name,
        }
    )
    # The texture was delivered at this resolution by the provider stage; record
    # it rather than resampling silently here.
    base["nexora_resolution"] = args.resolution
    base["nexora_style"] = args.style

    normal = load_map(args.normal, data_map=True)
    if normal is not None:
        normal_tex = nodes.new("ShaderNodeTexImage")
        normal_tex.location = (-400, -80)
        normal_tex.image = normal
        normal_tex.label = "normal"
        normal_map = nodes.new("ShaderNodeNormalMap")
        normal_map.location = (-100, -80)
        normal_map.inputs["Strength"].default_value = 1.0
        links.new(normal_tex.outputs["Color"], normal_map.inputs["Color"])
        links.new(normal_map.outputs["Normal"], shader.inputs["Normal"])
        applied.append("normal")
        report["maps"].append(
            {
                "id": "normal",
                "path": args.normal,
                "width": normal.size[0],
                "height": normal.size[1],
                "colorspace": normal.colorspace_settings.name,
            }
        )

    roughness_map = load_map(args.roughness_map, data_map=True)
    if roughness_map is not None:
        roughness_tex = nodes.new("ShaderNodeTexImage")
        roughness_tex.location = (-400, -360)
        roughness_tex.image = roughness_map
        roughness_tex.label = "roughness"
        links.new(roughness_tex.outputs["Color"], shader.inputs["Roughness"])
        applied.append("roughness")
        report["maps"].append(
            {
                "id": "roughness",
                "path": args.roughness_map,
                "width": roughness_map.size[0],
                "height": roughness_map.size[1],
                "colorspace": roughness_map.colorspace_settings.name,
            }
        )

    metallic_map = load_map(args.metallic_map, data_map=True)
    if metallic_map is not None:
        metallic_tex = nodes.new("ShaderNodeTexImage")
        metallic_tex.location = (-400, -640)
        metallic_tex.image = metallic_map
        metallic_tex.label = "metallic"
        links.new(metallic_tex.outputs["Color"], shader.inputs["Metallic"])
        applied.append("metallic")
        report["maps"].append(
            {
                "id": "metallic",
                "path": args.metallic_map,
                "width": metallic_map.size[0],
                "height": metallic_map.size[1],
                "colorspace": metallic_map.colorspace_settings.name,
            }
        )

    return material, applied


def main():
    args = parse_args()
    report = {
        "schemaVersion": 2,
        "status": "FAILED",
        "style": args.style,
        "resolution": args.resolution,
        "uvMode": args.uv_mode,
        "objects": [],
        "maps": [],
        "mapsApplied": [],
        # Reported as missing because nothing in this pipeline generates them.
        "mapsMissing": ["ambientOcclusion", "height"],
        "warnings": [],
        "errors": [],
        "outputPath": None,
        "sourceGeometryPreserved": None,
    }
    with open(args.log, "w", encoding="utf-8") as handle:
        try:
            log(
                "nexora material apply: input=%s base=%s normal=%s roughness=%s metallic=%s"
                % (
                    args.input,
                    args.base_color,
                    args.normal,
                    args.roughness_map,
                    args.metallic_map,
                ),
                handle,
            )
            if not os.path.isfile(args.input):
                raise RuntimeError("source model not found: %s" % args.input)

            bpy.ops.wm.read_factory_settings(use_empty=True)
            bpy.ops.import_scene.gltf(filepath=args.input)

            objects = mesh_objects()
            if not objects:
                raise RuntimeError("source GLB contains no mesh objects")
            before = {
                "objects": len(objects),
                "vertices": sum(len(obj.data.vertices) for obj in objects),
                "polygons": sum(len(obj.data.polygons) for obj in objects),
            }
            report["sourceGeometryPreserved"] = before

            for obj in objects:
                layer = uv_layer_for(obj)
                method = "existing"
                if layer is None:
                    if args.uv_mode == "require":
                        raise RuntimeError(
                            "mesh '%s' has no UV map and uv mode is 'require'" % obj.name
                        )
                    method = unwrap(obj)
                    layer = uv_layer_for(obj)
                bounds = uv_bounds(obj)
                usable = bool(
                    layer is not None
                    and bounds is not None
                    and (bounds["maxU"] - bounds["minU"]) > 1e-6
                    and (bounds["maxV"] - bounds["minV"]) > 1e-6
                )
                if not usable:
                    raise RuntimeError("mesh '%s' has no usable UV layout" % obj.name)
                report["objects"].append(
                    {
                        "name": obj.name,
                        "uvMethod": method,
                        "uvBounds": bounds,
                        "materialSlots": len(obj.material_slots),
                    }
                )
                log("uv %s: %s" % (obj.name, method), handle)

            material, applied = build_material(args, report)
            for obj in objects:
                obj.data.materials.clear()
                obj.data.materials.append(material)
            report["mapsApplied"] = applied

            out_dir = os.path.dirname(args.output)
            if out_dir:
                os.makedirs(out_dir, exist_ok=True)
            bpy.ops.export_scene.gltf(
                filepath=args.output,
                export_format="GLB",
                use_selection=False,
                export_apply=False,
                export_materials="EXPORT",
                export_image_format="AUTO",
                export_yup=True,
            )

            if not os.path.isfile(args.output) or os.path.getsize(args.output) == 0:
                raise RuntimeError("glTF export produced no file")

            after = {
                "objects": len(mesh_objects()),
                "vertices": sum(len(obj.data.vertices) for obj in mesh_objects()),
                "polygons": sum(len(obj.data.polygons) for obj in mesh_objects()),
            }
            report["sourceGeometryPreserved"] = {
                "before": before,
                "after": after,
                "unchanged": before == after,
            }
            if before["polygons"] != after["polygons"]:
                report["warnings"].append("polygon count changed during texturing")
            elif before != after:
                report["warnings"].append(
                    "vertex count changed during export (UV or normal seam splits); polygon count is unchanged"
                )
            report["outputPath"] = args.output
            report["status"] = "COMPLETED"
            log("material apply completed: %s" % args.output, handle)
        except Exception as error:  # noqa: BLE001 - the report is the contract
            report["errors"].append(str(error))
            log("material apply failed: %s" % error, handle)
            log(traceback.format_exc(), handle)

    with open(args.report, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2)
    return 0 if report["status"] == "COMPLETED" else 1


if __name__ == "__main__":
    sys.exit(main())
