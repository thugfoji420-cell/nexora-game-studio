"""Production-readiness for the evaluator, from the one shared contract.

`nexora_quality_evaluator` measures the delivered artifacts itself, so its
readiness verdict has to be built from its own measurements, not from the
producer's block. This module is that thin seam, and it is deliberately free of
``bpy``: the rule it calls lives in `nexora_lod_materials`, and the tests can
run this file without Blender.

Nothing here reimplements a rule:

* `evaluator_material_readiness` calls the same `material_state` the producer
  calls, with the evaluator's own geometry verdict, its own production tier, its
  own blocking failures and the full required LOD list.
* `report_blocking_evidence` reads the blocking state a report records about
  itself (its error list and its LOD visual gate). The producer and the
  evaluator both call it, so neither can invent or drop that evidence.
* `readiness_claim_audit` only compares a report's claim with that measured
  verdict. It never edits either side.
"""

import nexora_lod_materials as _materials

# Geometry is a separate question from readiness. An asset can pass geometry and
# still not be production ready, and this wording says so in one place.
READINESS_POLICY = (
    "geometry validation and production readiness are different questions: "
    "readiness needs accepted geometry, complete material parity across every "
    "required LOD, a production quality rating, and no blocking failure"
)

# The states a report's readiness claim can be in. An absent claim is not an
# agreement and an invalid one is not a claim at all.
CLAIM_STATES = ("absent", "invalid", "asserted")


def production_rating(independent_score, allowance=0):
    """The evaluator's own rating tier, from its measured score."""
    score = independent_score
    if isinstance(score, (int, float)) and not isinstance(score, bool):
        score = float(score) + float(allowance or 0)
    return _materials.rating_for_score(score)


def evaluator_material_readiness(master_profile, lod_profiles, geometry_accepted,
                                 quality_rating, blocking_failures):
    """The shared readiness verdict, from the evaluator's own evidence.

    `geometry_accepted` is True when the evaluator measured an acceptable master,
    False when its own checks reject it, and None when it could not measure it.
    None is never treated as a pass.
    """
    return _materials.material_state(
        master_profile,
        dict(lod_profiles or {}),
        "asset",
        geometry_accepted=geometry_accepted,
        quality_rating=quality_rating,
        blocking_failures=blocking_failures or [],
        required_levels=_materials.REQUIRED_LOD_LEVELS,
    )


def evaluator_geometry_verdict(geometry, master_exists, master_unreadable):
    """The evaluator's geometry verdict as three states, not two.

    * True - the imported master was measured and every geometry gate passed;
    * False - the master was measured and a gate failed;
    * None - the master could not be measured (missing or unreadable), so no
      verdict exists. None is never read as accepted or as rejected.
    """
    if not master_exists or master_unreadable:
        return None
    geometry = geometry if isinstance(geometry, dict) else {}
    if int(geometry.get("triangles") or 0) <= 0:
        return False
    if int(geometry.get("non_finite_vertices") or 0) != 0:
        return False
    if int(geometry.get("zero_area_triangles") or 0) != 0:
        return False
    return True


def report_blocking_evidence(report):
    """The blocking state a report records about itself.

    This is the one reading of `report["errors"]` and the `lod_visual` stage
    verdict. The producer feeds its own readiness block from it and the
    evaluator feeds its blocking failures from it, so a run's recorded failure
    cannot be counted on one side and ignored on the other.

    Absent blocks add nothing: a report that never recorded a visual gate is not
    a failed gate. A present block that did not complete, or whose result is not
    "PASS", is a blocking failure.
    """
    report = report if isinstance(report, dict) else {}
    blocking = []
    errors = report.get("errors")
    if isinstance(errors, (list, tuple)) and errors:
        blocking.append("%d report error(s)" % len(errors))
    elif errors:
        blocking.append("the report records errors")
    stages = report.get("stages")
    visual = stages.get("lod_visual") if isinstance(stages, dict) else None
    if isinstance(visual, dict) and visual:
        if visual.get("status") != "completed":
            blocking.append("the LOD visual gate did not complete")
        else:
            stats = visual.get("stats")
            result = stats.get("result") if isinstance(stats, dict) else None
            if result not in (None, "PASS"):
                blocking.append("the LOD visual gate result is %s" % (result,))
    return blocking


def evaluator_readiness_evidence(master_profile, lod_profiles, geometry, failures,
                                 independent_score, allowance, report,
                                 master_exists, master_unreadable):
    """Assemble the evaluator's readiness verdict from its measured evidence.

    One call builds every input the shared rule needs, so the evaluator cannot
    pass a default in place of a measurement:

    * geometry - the three-state verdict above, from the measured facts;
    * rating - from this evaluator's own score and the validated allowance;
    * blocking - the evaluator's own failures plus the report's own recorded
      blocking state, read by `report_blocking_evidence`;
    * required LODs - always the complete shipping set.

    `master_exists` and `master_unreadable` are required, not defaulted: a
    caller that cannot say whether the master was measurable has not measured
    it, and a default here would silently turn missing evidence into a verdict.
    """
    report_blocking = report_blocking_evidence(report)
    blocking = [str(reason) for reason in (failures or [])] + report_blocking
    geometry_accepted = evaluator_geometry_verdict(geometry, master_exists,
                                                   master_unreadable)
    rating = production_rating(independent_score, allowance)
    state = evaluator_material_readiness(master_profile, lod_profiles,
                                         geometry_accepted, rating, blocking)
    return {
        "geometry_accepted": geometry_accepted,
        "rating": rating,
        "blocking_failures": blocking,
        "report_blocking": report_blocking,
        "state": state,
    }


def blocks_status(failures, internal_faults=(), report_faults=()):
    """Whether the evaluator's final status must be BLOCKED.

    The keywords are the existing ones: a missing artifact, a digest that does
    not match, or a report whose claims disagree with the measurements. A fault
    of the evaluator itself, or a failure the report records about its own run,
    blocks too.
    """
    missing_or_contradicted = any(
        "missing" in failure or "does not match" in failure or "disagree" in failure
        for failure in failures)
    return bool(missing_or_contradicted or internal_faults or report_faults)


def readiness_claim_audit(claimed_profile, claimed_rating, measured,
                          evaluator_rating=None, claimed_status=None):
    """One audit row: does the report's readiness claim fit the measurements?

    The claim is accepted only when it is a real boolean. A missing key, a
    string such as "true", a number, null or a malformed profile is recorded as
    an invalid claim and contradicts the measured evidence; it is never read as
    agreement. A report with no profile at all is recorded as `absent`: no claim
    was made, so none is accepted, and the row says so instead of staying silent.
    """
    measured_ready = (isinstance(measured, dict)
                      and measured.get("production_ready") is True)
    basis = (measured or {}).get("readiness_basis") if isinstance(measured, dict) else {}
    measured_geometry = (basis or {}).get("geometry") if isinstance(basis, dict) else None
    row = {
        "claimed_rating": claimed_rating,
        "claimed_status": claimed_status,
        "measured_production_ready": measured_ready,
        "measured_geometry": measured_geometry,
        "evaluator_rating": evaluator_rating,
    }

    if claimed_profile is None:
        row.update({
            "claim": "no material_profile",
            "claim_state": "absent",
            "claimed_production_ready": None,
            "claimed_geometry_only": None,
            "contradicted": False,
            "detail": ("the report carries no material_profile, so no production-readiness "
                       "claim was made; nothing is accepted as ready"),
        })
        return row

    if not isinstance(claimed_profile, dict):
        row.update({
            "claim": "material_profile is %s" % type(claimed_profile).__name__,
            "claim_state": "invalid",
            "claimed_production_ready": None,
            "claimed_geometry_only": None,
            "contradicted": True,
            "detail": ("material_profile is %s, not a JSON object, so its readiness "
                       "claim cannot be validated" % type(claimed_profile).__name__),
        })
        return row

    claimed_ready = claimed_profile.get("production_ready")
    claimed_geometry_only = claimed_profile.get("geometry_only")
    row.update({
        "claim": "material_profile.production_ready=%r" % (claimed_ready,),
        "claimed_production_ready": claimed_ready,
        "claimed_geometry_only": claimed_geometry_only,
    })
    if not isinstance(claimed_ready, bool):
        row.update({
            "claim_state": "invalid",
            "contradicted": True,
            "detail": ("the material profile's production_ready is %r, not a boolean, "
                       "so the readiness claim cannot be validated" % (claimed_ready,)),
        })
        return row

    row["claim_state"] = "asserted"
    problems = []
    if claimed_ready is True:
        if claimed_geometry_only is True:
            problems.append("a geometry-only asset is recorded as production-ready")
        if claimed_rating not in _materials.PRODUCTION_RATINGS:
            problems.append("production readiness is claimed while the quality rating is %r"
                            % (claimed_rating,))
        if not measured_ready:
            problems.append("the producer records production readiness, the measured "
                            "evidence does not: %s"
                            % ("; ".join((measured or {}).get("not_ready_reasons") or [])
                               or "no reason given"))
    elif claimed_ready is False:
        if measured_ready:
            problems.append("the report records production_ready=false, the measured "
                            "evidence accepts it")
    row.update({
        "contradicted": bool(problems),
        "detail": ("; ".join(problems) if problems
                   else "the readiness claim agrees with the measured evidence"),
    })
    return row
