"""LOD material preservation: parity rules and real GLB evidence.

Run with a plain Python interpreter; no Blender and no bpy. Every artifact in
this file is a real GLB written here, then measured by the shipping reader
(`nexora_evidence.measure_glb_degeneracy`) and judged by the shipping rules
(`nexora_lod_materials`). The defect these tests cover is the packaged E2E
failure where the LOD gate demanded a material from a master that carries none.
"""
import json
import math
import struct
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
BLENDER_DIR = HERE.parent / "src-tauri" / "blender"
sys.path.insert(0, str(BLENDER_DIR))

import nexora_evidence  # noqa: E402
import nexora_lod_materials as lod_materials  # noqa: E402

CHECKS = [0]
FAILURES = []


def check(name, condition, detail=""):
    CHECKS[0] += 1
    if condition:
        print("PASS  %s%s" % (name, (" — %s" % detail) if detail else ""))
    else:
        FAILURES.append((name, detail))
        print("FAIL  %s — %s" % (name, detail))


# ---------------------------------------------------------------------------
# A minimal but real GLB writer.
# ---------------------------------------------------------------------------

def glb(path, primitives, materials=(), textures=(), uv0=True, uv1=True, image_uris=()):
    """Write a GLB whose primitives are the callers' own triangles.

    Each primitive entry is (triangles, material_index_or_None), where triangles
    is a list of ((x, y, z), (x, y, z), (x, y, z)).
    """
    blob = bytearray()
    views, accessors = [], []

    def add_view(data, target):
        while len(blob) % 4:
            blob.append(0)
        views.append({"buffer": 0, "byteOffset": len(blob), "byteLength": len(data),
                      "target": target})
        blob.extend(data)
        return len(views) - 1

    def add_accessor(view, component, kind, count, minimum=None, maximum=None):
        accessor = {"bufferView": view, "componentType": component,
                    "count": count, "type": kind}
        if minimum is not None:
            accessor["min"] = minimum
            accessor["max"] = maximum
        accessors.append(accessor)
        return len(accessors) - 1

    json_primitives = []
    for triangles, material in primitives:
        positions, uvs0, uvs1, indices = [], [], [], []
        for triangle in triangles:
            for vertex in triangle:
                indices.append(len(positions))
                positions.append(vertex)
                uvs0.append((0.25, 0.25))
                uvs1.append((0.5, 0.5))
        pos_bytes = b"".join(struct.pack("<3f", *p) for p in positions)
        pos_view = add_view(pos_bytes, 34962)
        low = [min(p[i] for p in positions) for i in range(3)]
        high = [max(p[i] for p in positions) for i in range(3)]
        attributes = {"POSITION": add_accessor(pos_view, 5126, "VEC3", len(positions),
                                               low, high)}
        if uv0:
            uv_view = add_view(b"".join(struct.pack("<2f", *u) for u in uvs0), 34962)
            attributes["TEXCOORD_0"] = add_accessor(uv_view, 5126, "VEC2", len(uvs0))
        if uv1:
            uv_view = add_view(b"".join(struct.pack("<2f", *u) for u in uvs1), 34962)
            attributes["TEXCOORD_1"] = add_accessor(uv_view, 5126, "VEC2", len(uvs1))
        index_view = add_view(b"".join(struct.pack("<I", i) for i in indices), 34963)
        primitive = {"attributes": attributes,
                     "indices": add_accessor(index_view, 5125, "SCALAR", len(indices)),
                     "mode": 4}
        if material is not None:
            primitive["material"] = material
        json_primitives.append(primitive)

    gltf = {
        "asset": {"version": "2.0", "generator": "nexora-lod-material-test"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "LOD"}],
        "meshes": [{"name": "LOD", "primitives": json_primitives}],
        "buffers": [{"byteLength": len(blob)}],
        "bufferViews": views,
        "accessors": accessors,
    }
    if materials:
        gltf["materials"] = list(materials)
    if textures:
        gltf["textures"] = list(textures)
        if image_uris:
            # External images: the texture points at a file next to the GLB, so
            # there is no bufferView to read. The reader must not trip on that.
            gltf["images"] = [{"uri": uri} for uri in image_uris]
        else:
            gltf["images"] = [{"bufferView": 0, "mimeType": "image/png"}] * len(textures)
    if not blob:
        raise AssertionError("a GLB needs geometry")
    body = bytearray(blob)
    while len(body) % 4:
        body.append(0)
    text = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    while len(text) % 4:
        text += b" "
    total = 12 + 8 + len(text) + 8 + len(body)
    with open(path, "wb") as handle:
        handle.write(struct.pack("<III", 0x46546C67, 2, total))
        handle.write(struct.pack("<II", len(text), 0x4E4F534A))
        handle.write(text)
        handle.write(struct.pack("<II", len(body), 0x004E4942))
        handle.write(body)
    return path


TRIANGLE = (((0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0)),)
DEGENERATE = (((0.0, 0.0, 0.0), (0.0, 0.0, 0.0), (1.0, 1.0, 1.0)),)

MATERIALS_TWO = [{"name": "Paint", "pbrMetallicRoughness": {"baseColorFactor": [1, 0, 0, 1]}},
                 {"name": "Glass", "pbrMetallicRoughness": {"metallicFactor": 0.0}}]


def measured(path):
    return nexora_evidence.measure_glb_degeneracy(str(path))


def main():
    work = Path(tempfile.mkdtemp(prefix="lod_materials_"))
    try:
        # --- the reader records what the file really says -------------------
        two = glb(work / "two.glb", [(TRIANGLE, 0), (TRIANGLE, 1)],
                  materials=MATERIALS_TWO)
        m_two = measured(two)
        check("the reader counts two materials from two primitives",
              m_two["materials"] == 2 and m_two["material_indices"] == [0, 1],
              "%r" % (m_two["material_indices"],))
        check("no primitive is reported without a material",
              m_two["primitives_without_material"] == 0 and m_two["primitives"] == 2,
              "%d/%d" % (m_two["primitives_without_material"], m_two["primitives"]))
        check("the reader records both UV channels",
              m_two["uv_channels"] == ["TEXCOORD_0", "TEXCOORD_1"],
              m_two["uv_channels"])

        master_two = lod_materials.profile_from_measured(m_two)
        # 8 triangles in the master, 4 in LOD1 and 2 in LOD2: the reduction the
        # level exists for, with the same two materials at every level.
        master_glb = glb(work / "master.glb",
                         [(TRIANGLE * 4, 0), (TRIANGLE * 4, 1)],
                         materials=MATERIALS_TWO)
        master_two_counted = lod_materials.profile_from_measured(measured(master_glb))
        check("the master carries both materials at full count",
              master_two_counted["materials"] == 2 and master_two_counted["primitives"] == 2,
              "%d materials / %d primitives" % (master_two_counted["materials"],
                                                master_two_counted["primitives"]))
        lod1 = glb(work / "lod1.glb", [(TRIANGLE * 2, 0), (TRIANGLE * 2, 1)],
                   materials=MATERIALS_TWO)
        m_lod1 = measured(lod1)
        check("LOD1 holds half the master's triangles",
              m_lod1["triangles"] == 4 and m_lod1["materials"] == 2,
              "%d triangles" % m_lod1["triangles"])
        problems = lod_materials.lod_artifact_problems(m_lod1, master_two_counted, "lod1", 0.5, 8)
        check("LOD1 with the master's materials passes", problems == [], problems)

        # --- LOD2 is judged by the same rule --------------------------------
        lod2 = glb(work / "lod2.glb", [(TRIANGLE, 0), (TRIANGLE, 1)],
                   materials=MATERIALS_TWO)
        m_lod2 = measured(lod2)
        problems = lod_materials.lod_artifact_problems(m_lod2, master_two_counted, "lod2", 0.25, 8)
        check("LOD2 with the master's materials passes", problems == [], problems)

        # --- a derivative that drops the master's materials -----------------
        bare = glb(work / "bare.glb", [(TRIANGLE, None)])
        m_bare = measured(bare)
        problems = lod_materials.lod_artifact_problems(m_bare, master_two, "lod1", 0.5, 4)
        check("a LOD that drops the master's materials fails",
              any("carries no material although the master carries 2" in p for p in problems),
              problems)

        # --- the packaged E2E case: a master with no material --------------
        master_none = lod_materials.master_profile([], {"TEXCOORD_0", "TEXCOORD_1"}, 1)
        problems = lod_materials.lod_artifact_problems(m_bare, master_none, "lod1", 0.5, 2)
        check("a material-less master makes a material-less LOD faithful",
              problems == [], problems)
        check("the source diagnostic names the untextured asset",
              "carries no material" in (lod_materials.source_material_diagnostic(
                  master_none, "asset") or ""),
              lod_materials.source_material_diagnostic(master_none, "asset"))
        check("a sourced master produces no such diagnostic",
              lod_materials.source_material_diagnostic(master_two, "asset") is None)

        # --- a derivative that invents a material --------------------------
        invented = glb(work / "invented.glb", [(TRIANGLE, 0)], materials=MATERIALS_TWO[:1])
        m_invented = measured(invented)
        problems = lod_materials.lod_artifact_problems(m_invented, master_none, "lod1", 0.5, 2)
        check("a LOD that invents a material the master lacks fails",
              any("assigns 1 material(s) the master does not carry" in p for p in problems),
              problems)

        # --- several materials and one primitive assignment missing --------
        three = [{"name": "A"}, {"name": "B"}, {"name": "C"}]
        partial = glb(work / "partial.glb",
                      [(TRIANGLE, 0), (TRIANGLE, 1), (TRIANGLE, None)],
                      materials=three)
        master_three = lod_materials.profile_from_measured(
            measured(glb(work / "three.glb",
                         [(TRIANGLE, 0), (TRIANGLE, 1), (TRIANGLE, 2)],
                         materials=three)))
        m_partial = measured(partial)
        problems = lod_materials.material_problems(
            lod_materials.profile_from_measured(m_partial), master_three, "lod1")
        check("a missing material index is named",
              any("never references the master's material index(es) 2" in p
                  for p in problems), problems)
        check("a primitive left without a material is counted",
              any("reference no material, 1 more than the master's 0" in p
                  for p in problems), problems)

        # --- UV/material correspondence ------------------------------------
        no_uv1 = glb(work / "no_uv1.glb", [(TRIANGLE, 0), (TRIANGLE, 1)],
                     materials=MATERIALS_TWO, uv1=False)
        problems = lod_materials.lod_artifact_problems(
            measured(no_uv1), master_two_counted, "lod1", 0.5, 8)
        check("a LOD that drops the master's UV1 fails",
              any("drops the master's UV channel(s) TEXCOORD_1" in p for p in problems),
              problems)

        # --- texture references survive and do not change parity -----------
        textured = [
            {"name": "Paint", "pbrMetallicRoughness": {
                "baseColorTexture": {"index": 0},
                "metallicRoughnessTexture": {"index": 0}}},
            {"name": "Glass", "pbrMetallicRoughness": {
                "baseColorTexture": {"index": 1}}},
        ]
        with_textures = glb(work / "textured.glb",
                            [(TRIANGLE, 0), (TRIANGLE, 1)], materials=textured,
                            textures=[{"source": 0}, {"source": 1}])
        m_textured = measured(with_textures)
        check("textured materials keep their indices",
              m_textured["material_indices"] == [0, 1], m_textured["material_indices"])
        problems = lod_materials.lod_artifact_problems(
            m_textured, lod_materials.profile_from_measured(m_textured),
            "lod1", 0.5, 4)
        check("two materials with embedded textures pass parity", problems == [], problems)
        gltf_text = json.loads(Path(with_textures).read_bytes()[20:20 + struct.unpack(
            "<I", Path(with_textures).read_bytes()[12:16])[0]].decode("utf-8"))
        check("the texture references are in the shipped file",
              gltf_text["materials"][0]["pbrMetallicRoughness"]
              ["baseColorTexture"]["index"] == 0 and len(gltf_text["textures"]) == 2,
              len(gltf_text.get("textures") or []))

        # --- external texture files are handled, not assumed embedded -----
        external = glb(work / "external.glb", [(TRIANGLE, 0), (TRIANGLE, 1)],
                       materials=textured, textures=[{"source": 0}, {"source": 1}],
                       image_uris=("paint.png", "glass.png"))
        m_external = measured(external)
        check("external image URIs are read without a bufferView",
              m_external["material_indices"] == [0, 1], m_external["material_indices"])
        check("external-texture materials keep their primitive links",
              m_external["primitives_without_material"] == 0, m_external["primitives_without_material"])
        problems = lod_materials.lod_artifact_problems(
            m_external, lod_materials.profile_from_measured(m_external), "lod1", 0.5, 4)
        check("external-texture materials pass parity", problems == [], problems)
        gltf_ext = json.loads(Path(external).read_bytes()[20:20 + struct.unpack(
            "<I", Path(external).read_bytes()[12:16])[0]].decode("utf-8"))
        check("the external image URI is preserved in the file",
              [image.get("uri") for image in gltf_ext["images"]] == ["paint.png", "glass.png"],
              gltf_ext["images"])

        # --- a material reference the file cannot honour --------------------
        # The reader must not turn an index it cannot resolve into a faithful
        # material, nor into an ordinary unassigned primitive: either reading
        # lets a malformed artifact pass parity. Each case is a real GLB whose
        # materials array is shorter than the index a primitive references, or
        # whose reference is not an index at all.
        one_material = MATERIALS_TWO[:1]
        dangling = glb(work / "dangling.glb", [(TRIANGLE, 0), (TRIANGLE, 1)],
                       materials=one_material)
        m_dangling = measured(dangling)
        check("a dangling material index is not counted as a material",
              m_dangling["materials"] == 1 and m_dangling["material_indices"] == [0],
              m_dangling["material_indices"])
        check("a dangling material index is invalid, not an unassigned primitive",
              m_dangling["material_references_invalid"] == 1
              and m_dangling["primitives_without_material"] == 0, m_dangling)
        problems = lod_materials.material_problems(
            lod_materials.profile_from_measured(m_dangling), master_two_counted, "lod1")
        check("a dangling material index fails parity with an actionable reason",
              any("cannot honour" in problem for problem in problems), problems)

        wrong_type = glb(work / "wrong_type.glb", [(TRIANGLE, "0")],
                         materials=one_material)
        m_wrong_type = measured(wrong_type)
        check("a string material reference is invalid, not an unassigned primitive",
              m_wrong_type["material_references_invalid"] == 1
              and m_wrong_type["primitives_without_material"] == 0, m_wrong_type)

        negative = glb(work / "negative.glb", [(TRIANGLE, -1)], materials=one_material)
        m_negative = measured(negative)
        check("a negative material reference is invalid and counts no material",
              m_negative["material_references_invalid"] == 1
              and m_negative["primitives_without_material"] == 0
              and m_negative["materials"] == 0, m_negative)

        unassigned = glb(work / "unassigned.glb", [(TRIANGLE, None)])
        m_unassigned = measured(unassigned)
        check("a genuinely unassigned primitive is not an invalid reference",
              m_unassigned["primitives_without_material"] == 1
              and m_unassigned["material_references_invalid"] == 0, m_unassigned)

        geometry_only = glb(work / "geometry_only.glb", [(TRIANGLE, None), (TRIANGLE, None)])
        m_geometry_only = measured(geometry_only)
        check("a geometry-only GLB stays valid",
              m_geometry_only["materials"] == 0
              and m_geometry_only["material_references_invalid"] == 0, m_geometry_only)
        geometry_master = lod_materials.master_profile([], {"TEXCOORD_0", "TEXCOORD_1"}, 2)
        check("geometry-only parity stays green with the guard in place",
              lod_materials.material_problems(
                  lod_materials.profile_from_measured(m_geometry_only), geometry_master,
                  "lod1") == [])

        # The verdict, not only the reader: a malformed derivative is never READY.
        state = lod_materials.material_state(
            master_two_counted,
            {"lod1": lod_materials.profile_from_measured(m_dangling),
             "lod2": lod_materials.profile_from_measured(m_lod2)},
            "asset", geometry_accepted=True, quality_rating="PRODUCTION_READY",
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a dangling reference is never production-ready",
              state["production_ready"] is False and state["parity"] is False,
              state["not_ready_reasons"])
        check("the readiness basis names the LOD with the invalid reference",
              state["readiness_basis"]["parity_unproven_levels"] == ["lod1"],
              state["readiness_basis"]["parity_unproven_levels"])
        check("the level problem names the reference it cannot honour",
              any("cannot honour" in problem
                  for problem in state["levels"]["lod1"]["problems"]),
              state["levels"]["lod1"]["problems"])

        # The guard holds for a geometry-only master too: zero materials does not
        # make a broken reference acceptable.
        malformed_on_geometry = glb(work / "malformed_geometry.glb", [(TRIANGLE, "0")])
        m_malformed_geometry = measured(malformed_on_geometry)
        state = lod_materials.material_state(
            geometry_master,
            {"lod1": lod_materials.profile_from_measured(m_malformed_geometry),
             "lod2": lod_materials.profile_from_measured(m_geometry_only)},
            "asset", geometry_accepted=True, quality_rating="PRODUCTION_READY",
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a geometry-only master does not excuse an invalid reference",
              state["parity"] is False and state["production_ready"] is False, state)

        # --- the remaining invalid forms -----------------------------------
        # The same guard, with the cases a reviewer tries next: a bool Python
        # would happily treat as 1, a float that is not an index, an index with
        # no materials array at all, several bad references in one file, and a
        # file that mixes one good reference with a broken one.
        # Two materials are declared here, so index 1 is inside the array: the
        # bool exclusion is the only rule that can reject `true`. The integer 1
        # in the same shape is the control that proves the range test alone would
        # accept it, so this case cannot pass for the wrong reason.
        boolean_index = glb(work / "boolean_index.glb", [(TRIANGLE, True)],
                            materials=MATERIALS_TWO)
        m_boolean = measured(boolean_index)
        check("a boolean material reference is not accepted as an index",
              m_boolean["material_references_invalid"] == 1
              and m_boolean["materials"] == 0
              and m_boolean["material_indices"] == []
              and m_boolean["primitives_without_material"] == 0, m_boolean)
        boolean_control = glb(work / "boolean_control.glb", [(TRIANGLE, 1)],
                              materials=MATERIALS_TWO)
        m_boolean_control = measured(boolean_control)
        check("the integer 1 in the same shape is a valid material reference",
              m_boolean_control["materials"] == 1
              and m_boolean_control["material_indices"] == [1]
              and m_boolean_control["material_references_invalid"] == 0,
              m_boolean_control)
        check("a boolean material reference fails parity",
              bool(lod_materials.material_problems(
                  lod_materials.profile_from_measured(m_boolean),
                  master_two_counted, "lod1")))

        float_index = glb(work / "float_index.glb", [(TRIANGLE, 1.0)],
                          materials=MATERIALS_TWO)
        m_float = measured(float_index)
        check("a floating-point material reference is not accepted as index 1",
              m_float["material_references_invalid"] == 1
              and m_float["material_indices"] == []
              and m_float["materials"] == 0, m_float)
        check("a floating-point material reference fails parity",
              any("carries no material" in problem for problem in
                  lod_materials.material_problems(
                      lod_materials.profile_from_measured(m_float),
                      master_two_counted, "lod1")))

        # No materials array at all, and the primitive still names index 0.
        empty_array = glb(work / "empty_array_index.glb", [(TRIANGLE, 0)])
        m_empty_array = measured(empty_array)
        check("an index against an empty materials array is invalid",
              m_empty_array["material_references_invalid"] == 1
              and m_empty_array["primitives_without_material"] == 0
              and m_empty_array["materials"] == 0, m_empty_array)
        check("the geometry-only early return does not skip it",
              any("cannot honour" in problem for problem in
                  lod_materials.material_problems(
                      lod_materials.profile_from_measured(m_empty_array),
                      geometry_master, "lod1")))

        many_invalid = glb(work / "many_invalid.glb",
                           [(TRIANGLE, "0"), (TRIANGLE, -1), (TRIANGLE, 5)],
                           materials=one_material)
        m_many_invalid = measured(many_invalid)
        check("every invalid reference is counted, not just the first",
              m_many_invalid["material_references_invalid"] == 3
              and m_many_invalid["primitives_without_material"] == 0
              and m_many_invalid["primitives"] == 3, m_many_invalid)
        many_problems = lod_materials.material_problems(
            lod_materials.profile_from_measured(m_many_invalid), master_two_counted, "lod1")
        check("the diagnostic names the number of bad references",
              any("3 material reference(s)" in problem for problem in many_problems),
              many_problems)
        # --- the guard as the only reason a LOD fails ----------------------
        # Three fixtures whose materials match the master exactly: same count,
        # same indices, no unassigned primitive. The single bad reference is the
        # only thing that can stop parity, so nothing here can be explained by a
        # count mismatch. The clean file of the same shape is the control.
        guard_only_clean = glb(work / "guard_only_clean.glb",
                               [(TRIANGLE, 0), (TRIANGLE, 1)], materials=MATERIALS_TWO)
        guard_only_string = glb(work / "guard_only_string.glb",
                                [(TRIANGLE, 0), (TRIANGLE, 1), (TRIANGLE, "x")],
                                materials=MATERIALS_TWO)
        guard_only_dangling = glb(work / "guard_only_dangling.glb",
                                  [(TRIANGLE, 0), (TRIANGLE, 1), (TRIANGLE, 5)],
                                  materials=MATERIALS_TWO)
        m_guard_clean = measured(guard_only_clean)
        m_guard_string = measured(guard_only_string)
        m_guard_dangling = measured(guard_only_dangling)
        check("the clean control of this shape passes parity",
              lod_materials.material_problems(
                  lod_materials.profile_from_measured(m_guard_clean),
                  master_two_counted, "lod1") == [])
        check("materials still match the master with one bad reference present",
              m_guard_string["materials"] == master_two_counted["materials"]
              and m_guard_string["material_indices"] == master_two_counted["indices"]
              and m_guard_string["primitives_without_material"] == 0, m_guard_string)
        guard_problems = lod_materials.material_problems(
            lod_materials.profile_from_measured(m_guard_string),
            master_two_counted, "lod1")
        check("the invalid reference is the only problem left",
              len(guard_problems) == 1 and "cannot honour" in guard_problems[0],
              guard_problems)
        state = lod_materials.material_state(
            master_two_counted,
            {"lod1": lod_materials.profile_from_measured(m_guard_string),
             "lod2": lod_materials.profile_from_measured(m_lod2)},
            "asset", geometry_accepted=True, quality_rating="PRODUCTION_READY",
            blocking_failures=[], required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("the guard alone keeps a matching LOD out of READY",
              state["production_ready"] is False and state["parity"] is False
              and state["readiness_basis"]["parity_unproven_levels"] == ["lod1"],
              state["readiness_basis"])
        state_dangling = lod_materials.material_state(
            master_two_counted,
            {"lod1": lod_materials.profile_from_measured(m_guard_dangling),
             "lod2": lod_materials.profile_from_measured(m_lod2)},
            "asset", geometry_accepted=True, quality_rating="PRODUCTION_READY",
            blocking_failures=[], required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a dangling index alone keeps a matching LOD out of READY",
              state_dangling["production_ready"] is False
              and state_dangling["parity"] is False
              and state_dangling["readiness_basis"]["parity_unproven_levels"] == ["lod1"],
              state_dangling["readiness_basis"])

        mixed = glb(work / "mixed.glb", [(TRIANGLE, 0), (TRIANGLE, "1")],
                    materials=MATERIALS_TWO)
        m_mixed = measured(mixed)
        check("a valid reference beside an invalid one is still counted",
              m_mixed["materials"] == 1 and m_mixed["material_indices"] == [0], m_mixed)
        check("the invalid reference beside it stays separate",
              m_mixed["material_references_invalid"] == 1
              and m_mixed["primitives_without_material"] == 0, m_mixed)
        mixed_problems = lod_materials.material_problems(
            lod_materials.profile_from_measured(m_mixed), master_two_counted, "lod1")
        check("the mixed file fails parity for both reasons",
              any("cannot honour" in problem for problem in mixed_problems)
              and any("never references the master's material index(es) 1" in problem
                      for problem in mixed_problems), mixed_problems)
        # The same guard on the second required level: lod1 is faithful here, so
        # only lod2's dangling reference can keep the asset out of READY.
        state = lod_materials.material_state(
            master_two_counted,
            {"lod1": lod_materials.profile_from_measured(m_lod1),
             "lod2": lod_materials.profile_from_measured(m_guard_dangling)},
            "asset", geometry_accepted=True, quality_rating="PRODUCTION_READY",
            blocking_failures=[], required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("the guard blocks READY on the second level too",
              state["production_ready"] is False
              and state["readiness_basis"]["parity_unproven_levels"] == ["lod2"],
              state["readiness_basis"])

        # --- degenerate geometry is still rejected -------------------------
        degenerate = glb(work / "degenerate.glb",
                         [(DEGENERATE, 0), (TRIANGLE, 1)], materials=MATERIALS_TWO)
        m_degenerate = measured(degenerate)
        problems = lod_materials.lod_artifact_problems(
            m_degenerate, master_two_counted, "lod1", 0.5, 8)
        check("a degenerate triangle is still rejected",
              any("below 1e-8" in p for p in problems), problems)
        check("the degeneracy rejection is separate from material parity",
              not lod_materials.material_problems(
                  lod_materials.profile_from_measured(m_degenerate), master_two, "lod1"),
              "materials still match")

        # --- the reduction gate is unchanged -------------------------------
        problems = lod_materials.lod_artifact_problems(m_lod1, master_two_counted, "lod1", 0.5, 8)
        check("the correct reduction ratio passes", problems == [], problems)
        problems = lod_materials.lod_artifact_problems(m_lod2, master_two_counted, "lod1", 0.5, 8)
        check("a derivative at the wrong ratio is rejected",
              any("outside the 50% intent" in p for p in problems), problems)

        # --- one shared material verdict for every consumer ----------------
        bare_profile_early = lod_materials.profile_from_measured(m_bare)
        state = lod_materials.material_state(
            master_none, {"lod1": bare_profile_early, "lod2": bare_profile_early}, "asset")
        check("a geometry-only master keeps parity with its derivatives",
              state["parity"] is True and state["geometry_only"] is True, state)
        check("a geometry-only master is not production-ready",
              state["production_ready"] is False, state["production_ready"])
        check("the geometry-only verdict carries its diagnostic",
              "carries no material" in (state["note"] or ""), state["note"])
        state = lod_materials.material_state(master_none, {
            "lod1": lod_materials.profile_from_measured(measured(invented))}, "asset")
        check("a material-less master with an invented material fails the verdict",
              state["parity"] is False and state["levels"]["lod1"]["problems"], state)
        bare_profile = lod_materials.profile_from_measured(m_bare)
        state = lod_materials.material_state(master_two_counted,
                                            {"lod1": bare_profile}, "asset")
        check("a textured master with a material-less LOD fails the verdict",
              state["parity"] is False and state["production_ready"] is False,
              state["levels"]["lod1"]["problems"])
        faithful = {
            "lod1": lod_materials.profile_from_measured(m_lod1),
            "lod2": lod_materials.profile_from_measured(m_lod2),
        }
        state = lod_materials.material_state(master_two_counted, faithful, "asset")
        check("faithful LODs pass material parity on their own",
              state["parity"] is True, state)
        check("carrying a material is not production readiness",
              state["production_ready"] is False
              and "carries no material" not in " ".join(state["not_ready_reasons"]),
              state["not_ready_reasons"])
        state = lod_materials.material_state(
            master_two_counted, faithful, "asset",
            geometry_accepted=True, quality_rating="PRODUCTION_READY",
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a textured master with faithful LODs and full evidence passes the verdict",
              state["parity"] is True and state["geometry_only"] is False
              and state["production_ready"] is True and state["note"] is None, state)
        state = lod_materials.material_state(
            master_two_counted, faithful, "asset",
            geometry_accepted=True, quality_rating="NEEDS_REVIEW",
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a non-production rating blocks production readiness",
              state["production_ready"] is False
              and any("NEEDS_REVIEW" in reason for reason in state["not_ready_reasons"]), state)
        state = lod_materials.material_state(
            master_two_counted, faithful, "asset",
            geometry_accepted=False, quality_rating="PRODUCTION_READY",
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a failed geometry verdict blocks production readiness",
              state["production_ready"] is False
              and state["readiness_basis"]["geometry_accepted"] is False, state)
        state = lod_materials.material_state(
            master_two_counted, faithful, "asset",
            geometry_accepted=True, quality_rating="PRODUCTION_READY",
            blocking_failures=["the LOD visual gate result is REVIEW_REQUIRED"],
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a blocking gate failure blocks production readiness",
              state["production_ready"] is False
              and "REVIEW_REQUIRED" in " ".join(state["readiness_basis"]["blocking_failures"]),
              state["readiness_basis"])
        state = lod_materials.material_state(
            master_two_counted, {"lod1": faithful["lod1"]}, "asset",
            geometry_accepted=True, quality_rating="PRODUCTION_READY",
            required_levels=lod_materials.REQUIRED_LOD_LEVELS)
        check("a missing required LOD is not complete parity",
              state["production_ready"] is False and state["parity"] is False,
              state["readiness_basis"])

        # --- a failed verdict carries its evidence -------------------------
        verdict = {
            "materials": 0, "material_indices": [], "primitives": 1,
            "primitives_without_material": 1, "uv_channels": ["TEXCOORD_0", "TEXCOORD_1"],
        }
        derived = lod_materials.profile_from_measured(verdict)
        check("a profile keeps the master's baseline out of the derivative",
              derived["materials"] == 0 and master_none["materials"] == 0,
              "both empty, both faithful")
    finally:
        import shutil

        shutil.rmtree(work, ignore_errors=True)

    print()
    print("LOD material preservation: %d checks, %d failed" % (CHECKS[0], len(FAILURES)))
    for name, detail in FAILURES:
        print("FAILED %s — %s" % (name, detail))
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
