"""Bake AO from an exported GLB in a dedicated Blender process.

    blender -b --factory-startup -P nexora_ao_bake.py -- \
        --master clean_master.glb --output <dir> --uv UVMap.001 \
        --samples 48 --size 1024 --distance 10.0 --margin 8

The production processor used to bake the in-memory scene that preceded the
export. That scene is not the artifact it ships: the exported file is what the
report binds, what the runtime loads and what the atlas gate verified, and a
bake of it differs from an in-memory bake. This process bakes *only* the
artifact, in a fresh scene, and writes a record the caller can verify before it
publishes anything:

* the master's hash and import totals,
* the full bake statistics produced by the production helper,
* the world, engine, device and colour management of the scene that ran.

Nothing here is best-effort: any failure is written into the record and the
caller refuses to publish.
"""
import atexit
import hashlib
import json
import os
import pathlib
import sys
import time

import bpy

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
import nexora_mesh_processor as proc  # noqa: E402


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse(argv):
    values = {}
    index = 0
    while index + 1 < len(argv):
        values[argv[index].lstrip("-")] = argv[index + 1]
        index += 2
    return values


def _is_inside(parent, child):
    """True when `child` is strictly below `parent` after resolving both."""
    try:
        pathlib.Path(child).resolve().relative_to(pathlib.Path(parent).resolve())
        return True
    except ValueError:
        return False


def inherited_run_lease(lease_root, output):
    """Validate the parent run's lease for a bake staged inside that run.

    `--lease-root` names the run directory whose lock the parent owns. The child
    must not infer its owner from its own `--output`: that path is
    `<run>/<AO staging dir>/<token>`, two levels below the lock, so inference
    either fails (the defect this contract fixes) or, if it walked ancestors,
    would accept whichever lock happened to be above the write path. Exactly one
    lock is considered - the one at the declared run root - and the output must
    be inside that run's AO staging directory, so the inherited token can never
    authorize a write into an unrelated directory.
    """
    root = os.path.realpath(os.path.abspath(lease_root))
    write = os.path.realpath(os.path.abspath(output))
    staging_root = os.path.join(root, proc.AO_STAGING_DIR)
    if not os.path.isdir(root):
        raise proc.nexora_runlock.RunLockError(
            "the declared lease root %s is not a directory" % (lease_root,))
    if not _is_inside(root, write):
        raise proc.nexora_runlock.RunLockError(
            "the bake output %s is outside the declared run %s"
            % (output, lease_root))
    if not _is_inside(staging_root, write):
        raise proc.nexora_runlock.RunLockError(
            "the bake output %s is not inside the run's staging directory %s"
            % (output, staging_root))
    lease = proc.nexora_runlock.inherited_lease(root)
    if lease is None:
        raise proc.nexora_runlock.RunLockError(
            "no inherited run lease was passed, so %s cannot be verified as the "
            "owner of this bake" % (lease_root,))
    # `inherited_lease` also accepts the lock of the parent directory (a helper
    # writing directly into a subdirectory). This child is stricter: the declared
    # run's own lock is the only owner it will accept, so a lock above the run
    # can never authorize a bake staged inside it.
    expected = pathlib.Path(root) / proc.nexora_runlock.LOCK_FILENAME
    if pathlib.Path(lease.path).resolve() != expected.resolve():
        raise proc.nexora_runlock.RunLockError(
            "the inherited lease %s is not the lock of the declared run %s"
            % (lease.path, expected))
    return lease


def import_totals(objects, uv_index):
    vertices = edges = polygons = loops = triangles = slots = 0
    uv_sets = set()
    missing_lightmap = []
    for obj in objects:
        mesh = obj.data
        vertices += len(mesh.vertices)
        edges += len(mesh.edges)
        polygons += len(mesh.polygons)
        loops += len(mesh.loops)
        triangles += sum(max(len(poly.vertices) - 2, 0) for poly in mesh.polygons)
        slots += len(obj.material_slots)
        for layer in mesh.uv_layers:
            uv_sets.add(layer.name)
        if len(mesh.uv_layers) <= uv_index:
            missing_lightmap.append(obj.name)
    totals = {
        "objects": len(objects),
        "meshes": len({obj.data.name for obj in objects}),
        "vertices": vertices,
        "edges": edges,
        "polygons": polygons,
        "loops": loops,
        "triangles": triangles,
        "material_slots": slots,
        "uv_channels": sorted(uv_sets),
        "objects_without_lightmap": sorted(missing_lightmap),
        "object_names": sorted(obj.name for obj in objects),
    }
    totals["digest"] = hashlib.sha256(json.dumps(
        {key: value for key, value in totals.items() if key != "object_names"},
        sort_keys=True).encode()).hexdigest()
    return totals


def main():
    args = parse(sys.argv[sys.argv.index("--") + 1:])
    master = os.path.abspath(args["master"])
    output = os.path.abspath(args["output"])
    # glTF carries UVs as TEXCOORD_n and the importer renames them, so the
    # exported channel is identified by index, not by the in-memory name.
    uv_index = int(args.get("uv-index", 1))
    samples = int(args.get("samples", 48))
    size = int(args.get("size", 1024))
    distance = float(args.get("distance", 10.0))
    margin = int(args.get("margin", 8))

    os.makedirs(output, exist_ok=True)
    # Either this process inherits the run's lock (the production parent holds
    # it and passed the token down) or it takes its own for a standalone bake.
    # An inherited lease is only verified, never released: the parent owns it.
    lease_root = args.get("lease-root")
    try:
        if lease_root:
            # The parent declares the run it owns. A declared root means a run
            # exists, so there is no fallback acquisition: a missing or invalid
            # lease is refused instead of becoming a new owner.
            lease = inherited_run_lease(lease_root, output)
        else:
            lease = proc.nexora_runlock.inherited_lease(output)
            if lease is None:
                lease = proc.nexora_runlock.acquire(output, run_id="ao-bake-standalone",
                                                    purpose="ao-bake-child")
                atexit.register(proc.nexora_runlock.release, lease)
        proc.nexora_runlock.assert_held(lease)
    except proc.nexora_runlock.RunLockError as error:
        print("AO-BAKE baked=False sha= reason=%s" % error)
        return 2
    record_path = os.path.join(output, "ao_bake_record.json")
    started = time.time()
    record = {
        "schema": "nexora-ao-artifact-bake/1.0",
        "master": master,
        "master_sha256": sha256(master),
        "master_bytes": os.path.getsize(master),
        "requested": {"uv_index": uv_index, "samples": samples, "size": size,
                      "distance": distance, "margin": margin},
        "started_clock": started,
        "baked": False,
        "reason": None,
        "stats": None,
        "import": None,
        "blender": {"version": bpy.app.version_string,
                    "build_hash": str(getattr(bpy.app, "build_hash", "UNKNOWN"))},
    }

    try:
        proc.AO_BAKE_MARGIN = margin
        proc.AO_BAKE_DISTANCE = distance

        bpy.ops.wm.read_factory_settings(use_empty=True)
        bpy.ops.import_scene.gltf(filepath=master)
        scene = bpy.context.scene
        objects = [obj for obj in bpy.data.objects if obj.type == "MESH"]
        totals = import_totals(objects, uv_index)
        record["import"] = totals
        record["world"] = None
        if totals["objects_without_lightmap"]:
            record["reason"] = ("the artifact does not carry UV channel %d on: %s"
                                % (uv_index, totals["objects_without_lightmap"]))
            return finish(record, record_path)
        names = sorted({obj.data.uv_layers[uv_index].name for obj in objects})
        if len(names) != 1:
            record["reason"] = ("the imported artifacts disagree about UV channel %d: %s"
                                % (uv_index, names))
            return finish(record, record_path)
        uv = names[0]
        totals["uv_resolved"] = uv
        proc.LIGHTMAP_UV_NAME = uv

        world = bpy.data.worlds.new("Nexora_AO_World")
        scene.world = world
        world.light_settings.distance = distance
        record["world"] = world.name
        record["engine"] = {
            "render_engine": scene.render.engine,
            "device": str(getattr(scene.cycles, "device", "")),
            "view_transform": scene.view_settings.view_transform,
            "display_device": scene.display_settings.display_device,
        }

        image = bpy.data.images.new("Nexora_AO", width=size, height=size, alpha=False)
        stats = proc._run_ao_bake(objects, image, uv_layer=uv, samples=samples,
                                  output_dir=output, label="ao_artifact")
        record["stats"] = stats
        record["baked"] = bool(stats.get("baked"))
        record["reason"] = stats.get("reason")
    except Exception as error:  # noqa: BLE001 - the record must survive any failure
        record["reason"] = "%s: %s" % (type(error).__name__, error)
    return finish(record, record_path)


def finish(record, record_path):
    record["seconds"] = round(time.time() - record.pop("started_clock", time.time()), 2)
    if record.get("stats"):
        record["saved_sha256"] = record["stats"].get("saved_sha256")
        record["saved"] = record["stats"].get("saved")
    with open(record_path, "w", encoding="utf-8") as handle:
        json.dump(record, handle, indent=1, default=str)
    print("AO-BAKE baked=%s sha=%s reason=%s" % (
        record.get("baked"), (record.get("saved_sha256") or "")[:16], record.get("reason")))
    # The record is the caller's evidence; the exit status is the process
    # contract. A bake that did not complete must not exit 0: the parent checks
    # both, but a standalone invocation (`blender -b -P nexora_ao_bake.py`) would
    # otherwise read a refusal as success.
    return 0 if record.get("baked") is True else 1


sys.exit(main())
