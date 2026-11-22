"""NEXORA Blender video pass.

Builds a real animated scene around an existing model asset, renders the
animation and encodes a playable MP4 with Blender's own FFmpeg output.

    blender --background --factory-startup --python nexora_video.py -- \
        --spec spec.json --report report.json --log pass.log

No video AI model is involved: the motion is Blender animation, and the report
states exactly what was rendered. A failure writes status=FAILED and exits
non-zero so the caller never records a completed job.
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
    parser.add_argument("--report", required=True)
    parser.add_argument("--log", required=True)
    return parser.parse_args(argv)


MODES = {"turntable", "orbit", "dolly", "flythrough", "static"}


def scene_bounds(objects):
    minimum = Vector((math.inf,) * 3)
    maximum = Vector((-math.inf,) * 3)
    for obj in objects:
        for corner in obj.bound_box:
            world = obj.matrix_world @ Vector(corner)
            for axis in range(3):
                minimum[axis] = min(minimum[axis], world[axis])
                maximum[axis] = max(maximum[axis], world[axis])
    return minimum, maximum


def add_camera(center, radius, mode, frames):
    camera_data = bpy.data.cameras.new("nexora_camera")
    camera_data.lens = 50.0
    camera = bpy.data.objects.new("nexora_camera", camera_data)
    bpy.context.collection.objects.link(camera)
    bpy.context.scene.camera = camera

    target = bpy.data.objects.new("nexora_camera_target", None)
    bpy.context.collection.objects.link(target)
    target.location = center
    constraint = camera.constraints.new(type="TRACK_TO")
    constraint.target = target
    constraint.track_axis = "TRACK_NEGATIVE_Z"
    constraint.up_axis = "UP_Y"

    distance = radius * 2.6 + 0.6
    if mode == "orbit":
        for frame in (1, frames):
            angle = (frame - 1) / max(1, frames - 1) * math.tau
            camera.location = center + Vector((math.sin(angle) * distance, -math.cos(angle) * distance, radius * 0.6))
            camera.keyframe_insert("location", frame=frame)
    elif mode == "dolly":
        start = center + Vector((0.0, -distance * 1.9, radius * 0.5))
        end = center + Vector((0.0, -distance * 0.75, radius * 0.35))
        camera.location = start
        camera.keyframe_insert("location", frame=1)
        camera.location = end
        camera.keyframe_insert("location", frame=frames)
    elif mode == "flythrough":
        camera.location = center + Vector((-distance * 1.6, -distance * 0.9, radius * 0.55))
        camera.keyframe_insert("location", frame=1)
        camera.location = center + Vector((distance * 1.4, -distance * 0.6, radius * 0.5))
        camera.keyframe_insert("location", frame=frames)
    elif mode == "static":
        camera.location = center + Vector((distance * 0.75, -distance, radius * 0.55))
    else:  # turntable: the camera holds still and the model spins
        camera.location = center + Vector((0.0, -distance, radius * 0.45))
    return camera


def add_lighting(center, radius):
    sun_data = bpy.data.lights.new("nexora_sun", type="SUN")
    sun_data.energy = 3.0
    sun = bpy.data.objects.new("nexora_sun", sun_data)
    sun.location = center + Vector((radius * 2.0, -radius * 2.0, radius * 3.0))
    sun.rotation_euler = (math.radians(55), 0.0, math.radians(35))
    bpy.context.collection.objects.link(sun)

    area_data = bpy.data.lights.new("nexora_fill", type="AREA")
    area_data.energy = 220.0
    area_data.size = max(1.0, radius * 2.0)
    fill = bpy.data.objects.new("nexora_fill", area_data)
    fill.location = center + Vector((-radius * 2.0, -radius * 1.5, radius * 2.0))
    bpy.context.collection.objects.link(fill)

    world = bpy.data.worlds.new("nexora_world")
    world.use_nodes = True
    background = world.node_tree.nodes.get("Background")
    if background:
        background.inputs["Color"].default_value = (0.02, 0.03, 0.05, 1.0)
        background.inputs["Strength"].default_value = 0.6
    bpy.context.scene.world = world


def add_floor(center, radius):
    bpy.ops.mesh.primitive_plane_add(size=radius * 12.0, location=(center.x, center.y, 0.0))
    floor = bpy.context.active_object
    floor.name = "nexora_floor"
    material = bpy.data.materials.new("nexora_floor_material")
    material.use_nodes = True
    principled = material.node_tree.nodes.get("Principled BSDF")
    if principled:
        principled.inputs["Base Color"].default_value = (0.05, 0.06, 0.08, 1.0)
        principled.inputs["Roughness"].default_value = 0.6
    floor.data.materials.append(material)


def configure_render(spec, scene):
    # Blender renamed the EEVEE engine id between releases; pick whichever this
    # build actually exposes instead of assuming one spelling.
    available = {item.identifier for item in bpy.types.RenderSettings.bl_rna.properties["engine"].enum_items}
    scene.render.engine = "BLENDER_EEVEE_NEXT" if "BLENDER_EEVEE_NEXT" in available else "BLENDER_EEVEE"
    scene.render.resolution_x = int(spec["width"])
    scene.render.resolution_y = int(spec["height"])
    scene.render.resolution_percentage = 100
    scene.render.fps = int(spec["fps"])
    scene.render.film_transparent = False
    try:
        scene.eevee.taa_render_samples = int(spec.get("samples", 8))
    except AttributeError:
        log("this Blender exposes no taa_render_samples; using its default sampling")
    # This Blender build exposes no FFMPEG output format, so frames are rendered
    # as PNG and encoded afterwards with the ffmpeg the caller resolved.
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGB"
    scene.render.filepath = str(__import__("pathlib").Path(spec["framesDir"]) / "frame_")
    scene.frame_start = 1
    scene.frame_end = int(spec["frames"])


def main():
    args = parse_args()
    with open(args.spec, "r", encoding="utf-8") as handle:
        spec = json.load(handle)
    mode = spec.get("mode", "turntable")
    if mode not in MODES:
        raise ValueError(f"unsupported video mode: {mode}")
    frames = int(spec["frames"])
    if frames < 2:
        raise ValueError("a video needs at least two frames")

    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.import_scene.gltf(filepath=spec["assetPath"])
    meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH"]
    if not meshes:
        raise ValueError("the source asset contains no mesh objects")

    minimum, maximum = scene_bounds(meshes)
    center = (minimum + maximum) / 2.0
    radius = max((maximum - minimum).length / 2.0, 0.2)
    # Sit the asset on the floor so a turntable does not float.
    offset = -minimum.z
    for obj in meshes:
        if obj.parent is None:
            obj.location.z += offset
    center.z += offset

    if mode == "turntable":
        bpy.ops.object.empty_add(type="PLAIN_AXES", location=(center.x, center.y, center.z))
        pivot = bpy.context.active_object
        for obj in meshes:
            if obj.parent is None:
                obj.parent = pivot
                obj.matrix_parent_inverse = pivot.matrix_world.inverted()
        pivot.rotation_euler = (0.0, 0.0, 0.0)
        pivot.keyframe_insert("rotation_euler", frame=1)
        pivot.rotation_euler = (0.0, 0.0, math.tau)
        pivot.keyframe_insert("rotation_euler", frame=frames)

    add_camera(center, radius, mode, frames)
    add_lighting(center, radius)
    add_floor(center, radius)
    scene = bpy.context.scene
    configure_render(spec, scene)

    bpy.ops.render.render(animation=True)

    import os
    import subprocess

    frames_dir = spec["framesDir"]
    rendered = sorted(name for name in os.listdir(frames_dir) if name.endswith(".png"))
    if len(rendered) != frames:
        raise ValueError(f"rendered {len(rendered)} of {frames} frames")

    output = spec["output"]
    encode = subprocess.run(
        [
            spec.get("ffmpegPath") or "ffmpeg",
            "-y",
            "-loglevel",
            "error",
            "-framerate",
            str(int(spec["fps"])),
            "-i",
            os.path.join(frames_dir, "frame_%04d.png"),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            output,
        ],
        capture_output=True,
        text=True,
    )
    if encode.returncode != 0:
        raise ValueError(f"ffmpeg could not encode the frames: {encode.stderr.strip()[:400]}")
    if not os.path.exists(output) or os.path.getsize(output) == 0:
        raise ValueError("the encoder reported success but wrote no video file")
    report = {
        "status": "COMPLETED",
        "mode": mode,
        "output": output,
        "frames": frames,
        "fps": int(spec["fps"]),
        "width": int(spec["width"]),
        "height": int(spec["height"]),
        "durationSeconds": round(frames / float(spec["fps"]), 3),
        "bytes": os.path.getsize(output),
        "engine": scene.render.engine,
        "codec": "H264/libx264",
        "container": "MPEG4",
        "framesDirectory": frames_dir,
        "blenderVersion": bpy.app.version_string,
        "errors": [],
    }
    with open(args.report, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2)
    with open(args.log, "w", encoding="utf-8") as handle:
        handle.write("\n".join(LOG) + "\n")
    print(json.dumps({"status": "COMPLETED", "frames": frames}))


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
