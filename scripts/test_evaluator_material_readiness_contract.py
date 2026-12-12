"""Production-readiness contract: producer and evaluator, one rule set.

Run with a plain Python interpreter. No Blender, no ``bpy``, no artifacts: every
case here is a set of measured profiles, which is exactly the input the shared
rule takes. The evaluator-facing helper (`nexora_readiness`) is the same code the
evaluator calls, so this file tests the seam the evaluator uses, not a copy of
the rules.

The defect these tests cover: the evaluator called `material_state` without a
geometry verdict, a rating, its blocking failures or the required LOD list, so
its published readiness disagreed with the producer and it counted a missing LOD
as complete parity.
"""
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
BLENDER_DIR = HERE.parent / "src-tauri" / "blender"
sys.path.insert(0, str(BLENDER_DIR))

import nexora_lod_materials as materials  # noqa: E402
import nexora_readiness as readiness  # noqa: E402

CHECKS = [0]
FAILURES = []


def check(name, condition, detail=""):
    CHECKS[0] += 1
    if condition:
        print("PASS  %s%s" % (name, (" — %s" % detail) if detail else ""))
    else:
        FAILURES.append((name, detail))
        print("FAIL  %s — %s" % (name, detail))


def profile(count, uv=("TEXCOORD_0", "TEXCOORD_1")):
    """A measured profile with `count` materials."""
    return materials.profile(count, range(count), max(count, 1),
                             0 if count else 1, uv)


TEXTURED = profile(4)
BARE = profile(0)
FAITHFUL = {"lod1": profile(4), "lod2": profile(4)}
BARE_LODS = {"lod1": profile(0), "lod2": profile(0)}


def producer(master, levels, **evidence):
    """The producer's call, verbatim: nexora_mesh_processor.py material_state."""
    return materials.material_state(
        master, levels, "asset",
        geometry_accepted=evidence.get("geometry_accepted"),
        quality_rating=evidence.get("quality_rating"),
        blocking_failures=evidence.get("blocking_failures"),
        required_levels=materials.REQUIRED_LOD_LEVELS)


def evaluator(master, levels, **evidence):
    """The evaluator's call, verbatim: nexora_quality_evaluator.py."""
    return readiness.evaluator_material_readiness(
        master, levels,
        evidence.get("geometry_accepted"),
        evidence.get("quality_rating"),
        evidence.get("blocking_failures"))


def main():
    # --- 1. fully evidenced textured asset: both sides accept -------------
    full = dict(geometry_accepted=True, quality_rating="PRODUCTION_READY",
                blocking_failures=[])
    produced = producer(TEXTURED, FAITHFUL, **full)
    evaluated = evaluator(TEXTURED, FAITHFUL, **full)
    check("fully evidenced: producer accepts production readiness",
          produced["production_ready"] is True, produced["not_ready_reasons"])
    check("fully evidenced: evaluator accepts production readiness",
          evaluated["production_ready"] is True, evaluated["not_ready_reasons"])
    check("fully evidenced: producer and evaluator return the same verdict",
          produced == evaluated, evaluated)

    # --- 2. geometry-only: geometry may pass, readiness may not -----------
    geometry_only = evaluator(BARE, BARE_LODS, geometry_accepted=True,
                              quality_rating="NEEDS_REVIEW", blocking_failures=[])
    check("geometry-only: the geometry verdict is accepted",
          geometry_only["readiness_basis"]["geometry"] == "accepted"
          and geometry_only["geometry_only"] is True, geometry_only["readiness_basis"])
    check("geometry-only: production readiness is false",
          geometry_only["production_ready"] is False,
          geometry_only["not_ready_reasons"])
    check("geometry-only: parity can still be complete and is reported as such",
          geometry_only["parity"] is True, geometry_only["levels"])

    # --- 3. missing required LOD -----------------------------------------
    missing = producer(TEXTURED, {"lod1": profile(4)}, geometry_accepted=True,
                       quality_rating="PRODUCTION_READY", blocking_failures=[])
    check("missing required LOD: parity is not accepted",
          missing["parity"] is False and missing["production_ready"] is False,
          missing["readiness_basis"])
    check("missing required LOD: the basis names the missing level",
          missing["readiness_basis"]["parity_missing_levels"] == ["lod2"],
          missing["readiness_basis"]["parity_missing_levels"])
    check("missing required LOD: the reason names it too",
          any("lod2" in reason for reason in missing["not_ready_reasons"]),
          missing["not_ready_reasons"])

    # --- 4. unreadable required LOD --------------------------------------
    unreadable = evaluator(TEXTURED, {"lod1": profile(4)}, geometry_accepted=True,
                           quality_rating="PRODUCTION_READY",
                           blocking_failures=["LOD artifact missing: lod2"])
    check("unreadable required LOD: parity is not accepted",
          unreadable["parity"] is False and unreadable["production_ready"] is False,
          unreadable["readiness_basis"])
    check("unreadable required LOD: the unreadable level is still required",
          unreadable["readiness_basis"]["required_levels"] == ["lod1", "lod2"],
          unreadable["readiness_basis"]["required_levels"])
    check("unreadable required LOD: the blocking failure is carried as a reason",
          any("LOD artifact missing" in reason for reason in unreadable["not_ready_reasons"]),
          unreadable["not_ready_reasons"])

    # --- 5. geometry rejected --------------------------------------------
    rejected = evaluator(TEXTURED, FAITHFUL, geometry_accepted=False,
                         quality_rating="PRODUCTION_READY", blocking_failures=[])
    check("geometry rejected: production readiness is false",
          rejected["production_ready"] is False, rejected["not_ready_reasons"])
    check("geometry rejected: the basis says rejected, not unknown",
          rejected["readiness_basis"]["geometry"] == "rejected",
          rejected["readiness_basis"]["geometry"])

    # --- 6. non-production rating ----------------------------------------
    review = evaluator(TEXTURED, FAITHFUL, geometry_accepted=True,
                       quality_rating="NEEDS_REVIEW", blocking_failures=[])
    check("rating NEEDS_REVIEW: production readiness is false",
          review["production_ready"] is False, review["not_ready_reasons"])
    check("rating NEEDS_REVIEW: the reason names the rating",
          any("NEEDS_REVIEW" in reason for reason in review["not_ready_reasons"]),
          review["not_ready_reasons"])

    # --- 7. report errors and blocking failures --------------------------
    blocked = evaluator(TEXTURED, FAITHFUL, geometry_accepted=True,
                        quality_rating="AAA_GAME_READY",
                        blocking_failures=["report claims disagree with measured artifacts"])
    check("blocking failure: production readiness is false",
          blocked["production_ready"] is False, blocked["not_ready_reasons"])
    check("blocking failure: the evaluator's own failure text is carried through",
          any("disagree" in reason for reason in blocked["not_ready_reasons"]),
          blocked["not_ready_reasons"])

    # --- 8. contradictory production_ready claim -------------------------
    contradiction = readiness.readiness_claim_audit(
        {"production_ready": True, "geometry_only": True},
        "PRODUCTION_READY", blocked, "AAA_GAME_READY")
    check("contradictory claim: the audit detects it",
          contradiction is not None and contradiction["contradicted"] is True,
          contradiction)
    check("contradictory claim: the audit names both causes",
          "geometry-only" in contradiction["detail"]
          and "measured evidence does not" in contradiction["detail"],
          contradiction["detail"])
    agreed_claim = readiness.readiness_claim_audit(
        {"production_ready": True, "geometry_only": False},
        "PRODUCTION_READY", produced, "PRODUCTION_READY")
    check("true claim: the audit reports agreement, not a contradiction",
          agreed_claim["contradicted"] is False, agreed_claim["detail"])
    under_claim = readiness.readiness_claim_audit(
        {"production_ready": False}, "PRODUCTION_READY", produced, "PRODUCTION_READY")
    check("a report that claims less than the evidence is reported",
          under_claim["contradicted"] is True, under_claim["detail"])
    absent_claim = readiness.readiness_claim_audit(None, "PRODUCTION_READY", produced)
    check("no material profile: an explicit absent disposition, not silence",
          absent_claim is not None and absent_claim["claim_state"] == "absent"
          and absent_claim["contradicted"] is False, absent_claim)
    check("no material profile: absence is not reported as agreement",
          "agrees" not in absent_claim["detail"], absent_claim["detail"])

    # --- 9. missing geometry and rating evidence -------------------------
    unknown = evaluator(TEXTURED, FAITHFUL, geometry_accepted=None,
                        quality_rating=None, blocking_failures=[])
    check("missing evidence: production readiness is false",
          unknown["production_ready"] is False, unknown["not_ready_reasons"])
    check("missing evidence: geometry is unverified, not rejected",
          unknown["readiness_basis"]["geometry"] == "unknown",
          unknown["readiness_basis"]["geometry"])
    check("missing evidence: the reasons distinguish the two causes",
          any("no geometry verdict" in reason for reason in unknown["not_ready_reasons"])
          and any("quality rating is unknown" in reason for reason in unknown["not_ready_reasons"]),
          unknown["not_ready_reasons"])

    # --- 10. identical evidence, identical verdict ------------------------
    same = dict(geometry_accepted=True, quality_rating="AAA_GAME_READY",
                blocking_failures=[])
    check("identical complete evidence: producer and evaluator agree exactly",
          producer(TEXTURED, FAITHFUL, **same) == evaluator(TEXTURED, FAITHFUL, **same))

    # --- the evaluator's own rating tier ---------------------------------
    check("rating tier: 94 scores AAA", readiness.production_rating(94) == "AAA_GAME_READY")
    check("rating tier: 76 scores PRODUCTION_READY",
          readiness.production_rating(76) == "PRODUCTION_READY")
    check("rating tier: 74 scores NEEDS_REVIEW",
          readiness.production_rating(74) == "NEEDS_REVIEW")
    check("rating tier: the readiness allowance is added, not ignored",
          readiness.production_rating(73, 5) == "PRODUCTION_READY")
    check("rating tier: no score is no tier", readiness.production_rating(None) is None)
    check("rating floors are unchanged",
          materials.RATING_FLOORS == (("AAA_GAME_READY", 90.0), ("PRODUCTION_READY", 75.0)),
          repr(materials.RATING_FLOORS))

    # --- the parity failure path the evaluator already had ----------------
    broken = evaluator(TEXTURED, {"lod1": profile(4), "lod2": profile(0)},
                       geometry_accepted=True, quality_rating="AAA_GAME_READY",
                       blocking_failures=[])
    check("parity failure: the verdict is not accepted",
          broken["parity"] is False and broken["production_ready"] is False,
          broken["readiness_basis"])
    check("parity failure: the failing level keeps its problem",
          broken["levels"]["lod2"]["problems"], broken["levels"]["lod2"])

    print()
    print("Evaluator material readiness contract: %d checks, %d failed"
          % (CHECKS[0], len(FAILURES)))
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
