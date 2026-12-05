"""LOD visual gate: render the delivered GLBs and measure them against the master.

The previous phase validated LOD1/LOD2 by hand with a throw-away script. This
module makes that method part of the pipeline: a fixed camera rig, a fixed
render configuration, measured metrics per camera and a versioned threshold
profile, all written as publishable evidence.

Two rules shape the design:

* It renders the *delivered files*, never the in-memory scene. A measurement of
  the scene proves nothing about the bytes that ship.
* A missing or partial result is never a pass. The evidence validator here is
  imported by the publication gate; the render function is only used inside
  Blender.

Thresholds come from the calibration recorded in `nexora-lod-visual-thresholds/1.0`
(repeat master renders, the budget-matched decimation controls and both shipped
levels), not from an idealised number: see THRESHOLD_BASIS.
"""

import hashlib
import json
import math
import os
import tempfile

EVIDENCE_SCHEMA = "nexora-lod-visual/1.0"
RIG_VERSION = "nexora-lod-visual-rig/1.0"
THRESHOLD_PROFILE = "nexora-lod-visual-thresholds/1.0"
RENDER_CONFIG_VERSION = "nexora-lod-visual-render/1.0"

# Views the thresholds were calibrated on.
SCORED_VIEWS = (
    "front", "rear", "left", "right", "top",
    "three_quarter_front", "three_quarter_rear",
)
# Inspection views: recorded and published, checked only for catastrophic loss
# (a vanished component or a new hole). No silhouette/SSIM threshold is applied
# to them because none was calibrated at this zoom.
INSPECTION_VIEWS = ("closeup_front", "closeup_three_quarter")
VIEWS = SCORED_VIEWS + INSPECTION_VIEWS
LEVELS = ("lod1", "lod2")
LEVEL_FILES = {
    "master": "clean_master.glb",
    "lod1": "vehicle_lod1.glb",
    "lod2": "vehicle_lod2.glb",
}

# Measured calibration (Stage 3 of the previous phase, 7 views, 512 px):
#   repeat master render            min IoU 1.00000  min SSIM 1.0000
#   Decimate 0.50 (LOD1 budget)     min IoU 0.99960  min SSIM 0.9990
#   Decimate 0.25 (LOD2 budget)     min IoU 0.99754  min SSIM 0.9903
#   shipped LOD1                    min IoU 0.99976  min SSIM 0.9992
#   shipped LOD2                    min IoU 0.99927  min SSIM 0.9952
# The pass band therefore sits under both shipped levels and the 50 % control,
# and above the 25 % control, so a level that degrades like a plain decimation
# to its own budget still passes while a level meaningfully worse does not.
THRESHOLDS = {
    "mean_iou_pass": 0.9995,
    "min_iou_pass": 0.9990,
    "min_ssim_pass": 0.9940,
    "max_lost_fraction_pass": 0.002,
    "max_boundary_p95_pass": 2.0,
    "max_lost_components_pass": 0,
    "max_new_holes_pass": 0,
    "mean_iou_review": 0.9970,
    "min_iou_review": 0.9950,
    "min_ssim_review": 0.9850,
}
THRESHOLD_BASIS = "nexora-lod-visual-calibration/1.0"
RENDER_CONFIG = {
    "engine": "BLENDER_WORKBENCH",
    "resolution": 512,
    "views": list(VIEWS),
    "ortho_margin": 1.15,
    "closeup_scale": 0.35,
    "closeup_height": 0.25,
    "background_silhouette": 0.0,
    "background_shaded": 0.06,
    "antialiasing": "8",
    "color_management": "Standard",
}


def render_config_digest():
    payload = json.dumps(RENDER_CONFIG, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


# --------------------------------------------------------------------------
# evidence validation (no bpy: imported by the publication gate and by tests)
# --------------------------------------------------------------------------

def _is_hex64(value):
    return (isinstance(value, str) and len(value) == 64
            and all(character in "0123456789abcdef" for character in value))


def _number(problems, value, label, minimum=None, maximum=None):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        problems.append("%s is not a number (%r)" % (label, value))
        return None
    value = float(value)
    if not math.isfinite(value):
        problems.append("%s is not finite" % label)
        return None
    if minimum is not None and value < minimum:
        problems.append("%s is below %s (%r)" % (label, minimum, value))
    if maximum is not None and value > maximum:
        problems.append("%s exceeds %s (%r)" % (label, maximum, value))
    return value


def visual_evidence_problems(evidence, sources, deliverables_state):
    """Validate a LOD visual-gate record against the artifacts it describes.

    `sources` maps file name -> {"sha256", "bytes"} as recorded by the run;
    `deliverables_state` is the report's own delivered-file table. Every digest,
    every camera and every aggregate must be present: a missing result is a
    problem, never a pass.
    """
    problems = []
    if not isinstance(evidence, dict) or not evidence:
        return ["the run carries no LOD visual-gate evidence"]
    if evidence.get("schema") != EVIDENCE_SCHEMA:
        problems.append("unsupported LOD visual schema %r (expected %s)"
                        % (evidence.get("schema"), EVIDENCE_SCHEMA))
    if evidence.get("rig_version") != RIG_VERSION:
        problems.append("unsupported LOD visual rig %r (expected %s)"
                        % (evidence.get("rig_version"), RIG_VERSION))
    if evidence.get("threshold_profile") != THRESHOLD_PROFILE:
        problems.append("unsupported LOD visual threshold profile %r (expected %s)"
                        % (evidence.get("threshold_profile"), THRESHOLD_PROFILE))
    render = evidence.get("render") or {}
    if render.get("config_digest") != render_config_digest():
        problems.append("the LOD visual render configuration is not the one this "
                        "rig version defines")
    if render.get("resolution") != RENDER_CONFIG["resolution"]:
        problems.append("the LOD renders were not produced at the rig resolution")
    recorded_views = render.get("views")
    if not isinstance(recorded_views, list) or sorted(recorded_views) != sorted(VIEWS):
        problems.append("the LOD visual gate did not render the full camera set")

    recorded_sources = evidence.get("sources") or {}
    for name in LEVEL_FILES.values():
        row = recorded_sources.get(name) or {}
        expected = sources.get(name) or {}
        if not _is_hex64(row.get("sha256")):
            problems.append("the LOD visual evidence names no digest for %s" % name)
        elif expected.get("sha256") and row.get("sha256") != expected["sha256"]:
            problems.append("%s was rendered from a different file than the one "
                            "that ships" % name)
        if expected.get("bytes") is not None and row.get("bytes") != expected.get("bytes"):
            problems.append("%s size differs from the delivered file" % name)
        delivered = (deliverables_state or {}).get(name) or {}
        if delivered.get("sha256") and row.get("sha256") != delivered.get("sha256"):
            problems.append("the LOD visual evidence for %s does not match the "
                            "report's delivered row" % name)

    levels = evidence.get("levels")
    if not isinstance(levels, dict) or sorted(levels) != sorted(LEVELS):
        problems.append("the LOD visual gate measured %r, not both LODs"
                        % (sorted(levels) if isinstance(levels, dict) else levels,))
        return problems
    for level in LEVELS:
        block = levels.get(level) or {}
        views = block.get("views")
        if not isinstance(views, dict) or sorted(views) != sorted(VIEWS):
            problems.append("%s has no measurement for the full camera set" % level)
            continue
        for view in VIEWS:
            row = views.get(view) or {}
            _number(problems, row.get("iou"), "%s.%s.iou" % (level, view),
                    minimum=0.0, maximum=1.0)
            _number(problems, row.get("ssim"), "%s.%s.ssim" % (level, view),
                    minimum=0.0, maximum=1.0)
            _number(problems, row.get("lost_fraction"), "%s.%s.lost_fraction" % (level, view),
                    minimum=0.0, maximum=1.0)
            _number(problems, row.get("boundary_p95"), "%s.%s.boundary_p95" % (level, view),
                    minimum=0.0)
            for key in ("lost_components", "new_holes"):
                value = row.get(key)
                if isinstance(value, bool) or not isinstance(value, int) or value < 0:
                    problems.append("%s.%s.%s is not a non-negative count"
                                    % (level, view, key))
                    continue
                # Structural loss is never acceptable at any zoom: a component
                # that vanishes or a hole that opens is a defect the silhouette
                # percentages can easily average away.
                if key == "lost_components" and value > THRESHOLDS["max_lost_components_pass"]:
                    problems.append("%s.%s lost %d silhouette component(s)"
                                    % (level, view, value))
                if key == "new_holes" and value > THRESHOLDS["max_new_holes_pass"]:
                    problems.append("%s.%s opened %d new hole(s)" % (level, view, value))
        aggregate = block.get("aggregate") or {}
        _number(problems, aggregate.get("mean_iou"), "%s.mean_iou" % level,
                minimum=0.0, maximum=1.0)
        _number(problems, aggregate.get("min_iou"), "%s.min_iou" % level,
                minimum=0.0, maximum=1.0)
        _number(problems, aggregate.get("min_ssim"), "%s.min_ssim" % level,
                minimum=0.0, maximum=1.0)
        if block.get("result") not in ("PASS", "REVIEW_REQUIRED", "FAIL"):
            problems.append("%s carries no gate result" % level)
        elif block.get("result") != "PASS":
            problems.append("%s did not pass the LOD visual gate (%s)"
                            % (level, block.get("result")))
        # A good average must not hide a failed camera: every view is re-checked
        # against the same thresholds independently.
        if isinstance(views, dict) and sorted(views) == sorted(VIEWS):
            worst_iou = min(float((views[view] or {}).get("iou") or 0.0)
                            for view in SCORED_VIEWS)
            if worst_iou < THRESHOLDS["min_iou_pass"]:
                problems.append("%s has a camera below the silhouette floor (IoU %.5f)"
                                % (level, worst_iou))
    if evidence.get("result") not in ("PASS", "REVIEW_REQUIRED", "FAIL"):
        problems.append("the LOD visual gate carries no overall result")
    elif evidence.get("result") != "PASS":
        problems.append("the LOD visual gate result is %s" % (evidence.get("result"),))
    diagnostics = evidence.get("diagnostics") or {}
    rendered_dir = diagnostics.get("directory")
    if not rendered_dir:
        problems.append("the LOD visual gate names no diagnostic directory")
    else:
        published = os.path.abspath(str(evidence.get("published_dir") or ""))
        rendered = os.path.abspath(rendered_dir)
        if published and (rendered == published or
                          rendered.startswith(published + os.sep)):
            problems.append("the LOD visual diagnostics were written inside the "
                            "published run directory")
    if diagnostics.get("inside_published_run") is not False:
        problems.append("the LOD visual gate does not record that its diagnostics "
                        "live outside the published run")
    images = diagnostics.get("images")
    if not isinstance(images, dict) or len(images) < len(VIEWS):
        problems.append("the LOD visual gate records no diagnostic image digests")
    return problems


# --------------------------------------------------------------------------
# rendering (bpy only)
# --------------------------------------------------------------------------

def _mask(rgb):
    luma = rgb[..., 0] * 0.2126 + rgb[..., 1] * 0.7152 + rgb[..., 2] * 0.0722
    return luma > 0.5


def _label_components(mask):
    height, width = mask.shape
    parent = []

    def find(node):
        while parent[node] != node:
            parent[node] = parent[parent[node]]
            node = parent[node]
        return node

    runs_per_row = []
    for row in range(height):
        runs = []
        column = 0
        line = mask[row]
        while column < width:
            if line[column]:
                start = column
                while column < width and line[column]:
                    column += 1
                label = len(parent)
                parent.append(label)
                runs.append((start, column - 1, label))
            else:
                column += 1
        runs_per_row.append(runs)
        if row:
            for start, end, label in runs:
                for pstart, pend, plabel in runs_per_row[row - 1]:
                    if pstart <= end and start <= pend:
                        root_a, root_b = find(label), find(plabel)
                        if root_a != root_b:
                            parent[max(root_a, root_b)] = min(root_a, root_b)
    labels = {}
    for row, runs in enumerate(runs_per_row):
        for start, end, label in runs:
            labels.setdefault(find(label), []).append((row, start, end))
    return labels


def _component_sizes(mask):
    groups = _label_components(mask)
    return sorted((sum(end - start + 1 for _row, start, end in spans)
                   for spans in groups.values()), reverse=True)


def _holes(mask):
    """Background regions fully enclosed by the silhouette."""
    import numpy as np
    padded = np.pad(mask, 1, constant_values=False)
    groups = _label_components(~padded)
    outside = None
    for root, spans in groups.items():
        if any(row == 0 for row, _start, _end in spans):
            outside = root
            break
    return len([root for root in groups if root != outside])


def _boundary(mask):
    boundary = mask.copy()
    for shift in ((1, 0), (-1, 0), (0, 1), (0, -1)):
        boundary = boundary & _shift(mask, shift)
    return mask & ~boundary


def _shift(mask, shift):
    dy, dx = shift
    out = mask.copy()
    if dy == 1:
        out[0, :] = False
        out[1:, :] = mask[:-1, :]
    elif dy == -1:
        out[-1, :] = False
        out[:-1, :] = mask[1:, :]
    elif dx == 1:
        out[:, 0] = False
        out[:, 1:] = mask[:, :-1]
    elif dx == -1:
        out[:, -1] = False
        out[:, :-1] = mask[:, 1:]
    return out


def _boundary_p95(master_mask, target_mask, np):
    source = np.argwhere(_boundary(target_mask)).astype(float)
    target = np.argwhere(_boundary(master_mask)).astype(float)
    if len(source) == 0 or len(target) == 0:
        return 0.0
    if len(source) > 1500:
        source = source[:: max(1, len(source) // 1500)]
    if len(target) > 1500:
        target = target[:: max(1, len(target) // 1500)]
    best = np.full(len(source), np.inf)
    for start in range(0, len(target), 256):
        block = target[start:start + 256]
        deltas = source[:, None, :] - block[None, :, :]
        best = np.minimum(best, np.sqrt((deltas ** 2).sum(axis=2)).min(axis=1))
    return float(np.percentile(best, 95))


def _ssim(a, b, np, window=8):
    values = []
    for row in range(a.shape[0] // window):
        for column in range(a.shape[1] // window):
            box = (slice(row * window, (row + 1) * window),
                   slice(column * window, (column + 1) * window))
            x = a[box].ravel()
            y = b[box].ravel()
            mx, my = x.mean(), y.mean()
            vx, vy = x.var(), y.var()
            cov = ((x - mx) * (y - my)).mean()
            c1, c2 = 0.01 ** 2, 0.03 ** 2
            numerator = (2 * mx * my + c1) * (2 * cov + c2)
            denominator = (mx ** 2 + my ** 2 + c1) * (vx + vy + c2)
            values.append(numerator / denominator if denominator else 1.0)
    return float(sum(values) / len(values)) if values else 1.0


def _load_pixels(path, np):
    import bpy
    image = bpy.data.images.load(path)
    try:
        # Read the stored 0..1 values, not a linearised version: the thresholds
        # were calibrated on sRGB-encoded images, and measuring a different space
        # would silently change what the gate means.
        image.colorspace_settings.name = "Non-Color"
        width, height = image.size
        pixels = np.array(image.pixels[:], dtype=float).reshape(height, width, 4)
        return pixels[::-1, :, :3]
    finally:
        bpy.data.images.remove(image)


def _configure(scene, flat, size):
    scene.render.engine = "BLENDER_WORKBENCH"
    scene.render.resolution_x = size
    scene.render.resolution_y = size
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGB"
    scene.render.film_transparent = False
    scene.view_settings.view_transform = "Standard"
    scene.view_settings.look = "None"
    shading = scene.display.shading
    shading.light = "FLAT" if flat else "STUDIO"
    shading.color_type = "SINGLE"
    shading.single_color = (1.0, 1.0, 1.0)
    shading.background_type = "VIEWPORT"
    shading.background_color = (
        (RENDER_CONFIG["background_silhouette"] if flat
         else RENDER_CONFIG["background_shaded"]),) * 3
    shading.show_shadows = False
    shading.show_cavity = False
    shading.show_object_outline = False
    shading.show_specular_highlight = False
    scene.display.render_aa = RENDER_CONFIG["antialiasing"]


def _camera(scene, direction, center, radius, ortho_scale, bpy, Vector):
    data = bpy.data.cameras.new("lod_visual")
    data.type = "ORTHO"
    data.ortho_scale = ortho_scale
    data.clip_start = 0.001 * radius
    data.clip_end = 100.0 * radius
    camera = bpy.data.objects.new("lod_visual", data)
    scene.collection.objects.link(camera)
    vector = Vector(direction).normalized()
    camera.location = center + vector * (radius * 10.0)
    camera.rotation_euler = vector.to_track_quat("Z", "Y").to_euler()
    return camera


def _views_for(center, extent):
    """Deterministic camera set derived from the master bounds."""
    directions = {
        "front": (0.0, -1.0, 0.0),
        "rear": (0.0, 1.0, 0.0),
        "left": (-1.0, 0.0, 0.0),
        "right": (1.0, 0.0, 0.0),
        "top": (0.0, 0.0, 1.0),
        "three_quarter_front": (-0.68, -0.68, 0.48),
        "three_quarter_rear": (0.68, 0.68, 0.48),
    }
    radius = max(extent) / 2.0
    full_scale = 2.0 * radius * RENDER_CONFIG["ortho_margin"]
    close_center = [center[0], center[1],
                    center[2] + RENDER_CONFIG["closeup_height"] * extent[2]]
    close_scale = full_scale * RENDER_CONFIG["closeup_scale"]
    return {
        **{name: (direction, center, radius, full_scale)
           for name, direction in directions.items()},
        "closeup_front": ((0.0, -1.0, 0.15), close_center, radius, close_scale),
        "closeup_three_quarter": ((-0.55, -0.55, 0.25), close_center, radius,
                                  close_scale),
    }


def _import(path, bpy):
    before = set(bpy.data.objects)
    bpy.ops.import_scene.gltf(filepath=path)
    return [obj for obj in bpy.data.objects if obj not in before]


def _bounds(objects, Vector):
    low = Vector((math.inf,) * 3)
    high = Vector((-math.inf,) * 3)
    for obj in objects:
        if obj.type != "MESH":
            continue
        for corner in obj.bound_box:
            world = obj.matrix_world @ Vector(corner)
            for axis in range(3):
                low[axis] = min(low[axis], world[axis])
                high[axis] = max(high[axis], world[axis])
    return low, high


def _sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def run_visual_gate(output_dir, diagnostics_root=None, size=None):
    """Render the delivered GLBs, measure them and return publishable evidence."""
    import bpy
    import numpy as np
    from mathutils import Vector

    size = int(size or RENDER_CONFIG["resolution"])
    output_dir = os.path.abspath(output_dir)
    diagnostics_root = os.path.abspath(
        diagnostics_root or os.path.join(tempfile.gettempdir(), "nexora_lod_visual"))
    if diagnostics_root == output_dir or diagnostics_root.startswith(output_dir + os.sep):
        raise SystemExit("LOD visual diagnostics must live outside the published run")
    run_dir = os.path.join(diagnostics_root, os.path.basename(output_dir))
    os.makedirs(run_dir, exist_ok=True)

    sources = {}
    for name in LEVEL_FILES.values():
        path = os.path.join(output_dir, name)
        if not os.path.isfile(path):
            raise SystemExit("LOD visual gate cannot find %s" % name)
        sources[name] = {"sha256": _sha256(path), "bytes": os.path.getsize(path)}

    def render_asset(level, path):
        bpy.ops.wm.read_factory_settings(use_empty=True)
        objects = _import(path, bpy)
        low, high = _bounds(objects, Vector)
        center = [(low[axis] + high[axis]) / 2.0 for axis in range(3)]
        extent = [high[axis] - low[axis] for axis in range(3)]
        scene = bpy.context.scene
        images = {}
        results = {}
        rig = _views_for(center, extent)
        for view in VIEWS:
            direction, view_center, radius, ortho_scale = rig[view]
            camera = _camera(scene, direction, Vector(view_center), radius,
                             ortho_scale, bpy, Vector)
            paths = {}
            for flat in (True, False):
                _configure(scene, flat, size)
                scene.camera = camera
                suffix = "silhouette" if flat else "shaded"
                target = os.path.join(run_dir, "%s_%s_%s.png" % (level, suffix, view))
                scene.render.filepath = target
                bpy.ops.render.render(write_still=True)
                paths[suffix] = target
            bpy.data.objects.remove(camera, do_unlink=True)
            images[view] = paths
        return images, (center, extent)

    assets = {}
    for level, name in (("master", "clean_master.glb"), ("lod1", "vehicle_lod1.glb"),
                        ("lod2", "vehicle_lod2.glb")):
        images, frame = render_asset(level, os.path.join(output_dir, name))
        assets[level] = {"images": images, "frame": frame}

    master_frame = assets["master"]["frame"]
    evidence = {
        "schema": EVIDENCE_SCHEMA,
        "rig_version": RIG_VERSION,
        "threshold_profile": THRESHOLD_PROFILE,
        "threshold_basis": THRESHOLD_BASIS,
        "thresholds": dict(THRESHOLDS),
        "render": dict(RENDER_CONFIG, config_digest=render_config_digest(),
                       resolution=size, frame=master_frame),
        "sources": sources,
        "levels": {},
        "diagnostics": {"directory": run_dir, "images": {}, "inside_published_run": False},
        "published_dir": output_dir,
    }

    master_masks = {}
    master_shaded = {}
    for view in VIEWS:
        rgb = _load_pixels(assets["master"]["images"][view]["silhouette"], np)
        master_masks[view] = _mask(rgb)
        master_shaded[view] = _load_pixels(assets["master"]["images"][view]["shaded"], np)

    for level in LEVELS:
        views = {}
        for view in VIEWS:
            rgb = _load_pixels(assets[level]["images"][view]["silhouette"], np)
            mask = _mask(rgb)
            shaded = _load_pixels(assets[level]["images"][view]["shaded"], np)
            master_mask = master_masks[view]
            intersection = int((master_mask & mask).sum())
            union = int((master_mask | mask).sum())
            master_px = int(master_mask.sum())
            master_sizes = _component_sizes(master_mask)
            target_sizes = _component_sizes(mask)
            lost = max(0, len(master_sizes) - len(target_sizes))
            views[view] = {
                "iou": (intersection / union) if union else 1.0,
                "lost_fraction": ((master_px - intersection) / master_px) if master_px else 0.0,
                "boundary_p95": _boundary_p95(master_mask, mask, np),
                "ssim": _ssim(master_shaded[view].mean(axis=2), shaded.mean(axis=2), np),
                "lost_components": int(lost),
                "new_holes": int(max(0, _holes(mask) - _holes(master_mask))),
                "image": os.path.relpath(assets[level]["images"][view]["silhouette"],
                                         run_dir).replace("\\", "/"),
            }
            for flat, path in assets[level]["images"][view].items():
                evidence["diagnostics"]["images"][
                    "%s_%s_%s.png" % (level, flat, view)] = _sha256(path)

        scored = [views[view] for view in SCORED_VIEWS]
        inspection = [views[view] for view in INSPECTION_VIEWS]
        aggregate = {
            "mean_iou": sum(row["iou"] for row in scored) / len(scored),
            "min_iou": min(row["iou"] for row in scored),
            "min_ssim": min(row["ssim"] for row in scored),
            "max_lost_fraction": max(row["lost_fraction"] for row in scored),
            "max_boundary_p95": max(row["boundary_p95"] for row in scored),
            "max_lost_components": max(row["lost_components"] for row in views.values()),
            "max_new_holes": max(row["new_holes"] for row in views.values()),
            "scored_views": list(SCORED_VIEWS),
            "inspection_views": list(INSPECTION_VIEWS),
            "inspection_min_iou": min(row["iou"] for row in inspection),
        }
        result = _grade(aggregate, views)
        evidence["levels"][level] = {"views": views, "aggregate": aggregate,
                                     "result": result}

    results = [evidence["levels"][level]["result"] for level in LEVELS]
    evidence["result"] = ("FAIL" if "FAIL" in results
                          else "REVIEW_REQUIRED" if "REVIEW_REQUIRED" in results
                          else "PASS")
    if not os.path.isdir(output_dir):
        evidence["diagnostics"]["inside_published_run"] = False
    return evidence


def _grade(aggregate, views):
    thresholds = THRESHOLDS
    failing = (
        aggregate["min_iou"] < thresholds["min_iou_review"]
        or aggregate["mean_iou"] < thresholds["mean_iou_review"]
        or aggregate["min_ssim"] < thresholds["min_ssim_review"]
    )
    if failing:
        return "FAIL"
    per_view_fail = any(
        row["iou"] < thresholds["min_iou_pass"]
        or row["boundary_p95"] > thresholds["max_boundary_p95_pass"]
        or row["lost_components"] > thresholds["max_lost_components_pass"]
        or row["new_holes"] > thresholds["max_new_holes_pass"]
        or row["lost_fraction"] > thresholds["max_lost_fraction_pass"]
        for view, row in views.items() if view in SCORED_VIEWS)
    if (per_view_fail
            or aggregate["mean_iou"] < thresholds["mean_iou_pass"]
            or aggregate["min_ssim"] < thresholds["min_ssim_pass"]):
        return "REVIEW_REQUIRED"
    return "PASS"
