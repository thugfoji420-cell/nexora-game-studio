# engine: required=blender reason=runs inside Blender because the processor imports bpy
"""Focused regression test for the mesh processor's quality score.

The processor imports bpy at module level, so this runs inside Blender:

    blender --background --python scripts/test_mesh_processor_score.py

It covers the one scoring rule with an input/output distinction: a degenerate
face the clean stage already removed is an input defect and must not be charged
to the shipped mesh, while a report with residual degenerates (or with no clean
stage at all) keeps its penalty.
"""

import importlib.util
import pathlib
import sys

REPO = pathlib.Path(__file__).resolve().parent.parent
MODULE_PATH = REPO / "src-tauri" / "blender" / "nexora_mesh_processor.py"


def load_processor():
    spec = importlib.util.spec_from_file_location("nexora_mesh_processor", MODULE_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def report_with(analyzed, cleaned=None):
    stages = {
        "analyze": {
            "status": "completed",
            "analysis": {"degenerate_faces": analyzed, "non_manifold_edges": 0},
        },
    }
    if cleaned is not None:
        stages["clean"] = {
            "status": "completed",
            "stats": {"degenerate_faces_after": cleaned, "degenerate_faces_removed": analyzed - cleaned},
        }
    return {"stages": stages, "warnings": []}


def main():
    processor = load_processor()
    cases = [
        ("removed sliver is not charged to the cleaned output", report_with(1, 0), 15),
        ("a report without a clean stage keeps the input penalty", report_with(1), 14),
        ("residual degenerates still cost points", report_with(5, 3), 12),
        ("clean input and clean output", report_with(0, 0), 15),
    ]
    failures = []
    for name, report, expected in cases:
        _, _, breakdown = processor.calculate_quality_score(report, {})
        actual = breakdown["topology"]
        print(f"{name}: topology={actual} expected={expected}")
        if actual != expected:
            failures.append(f"{name}: topology {actual} != {expected}")
    if failures:
        for failure in failures:
            print(f"FAIL {failure}")
        sys.exit(1)
    print(f"mesh processor score: {len(cases)}/{len(cases)} passed")


main()
