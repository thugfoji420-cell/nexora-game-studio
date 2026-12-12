"""Material and UV parity between a LOD derivative and its master.


The LOD gate used to demand that every derivative carry at least one material.
That rule is impossible to satisfy for a mesh whose master carries none, and it
failed the packaged E2E (run 202612111213215-8272-ae7ea1) on a Hunyuan3D asset
that ships geometry only: the master GLB has zero materials, both derivatives
have zero, and the gate reported "the lod1 artifact carries no materials" while
the master passed. The message named the derivatives for a property of the
source.

Nothing can be preserved from a material-less source, so the rule here is
parity with the master instead of an absolute count:

* the master carries materials -> every derivative must carry the same set, and
  every derivative primitive that the master gives a material must reference one;
* the master carries no material -> the derivative must carry none either, so a
  derivative that invents one is rejected, not rewarded;
* UV channels the master carries must survive.

Degeneracy rules are unchanged and live here too, so one verdict covers one
artifact. This module imports no ``bpy`` and no file format reader: it works on
plain dictionaries, which makes every rule testable without Blender.
"""

import math

# Reported when a derivative disagrees with its master about materials.
MATERIAL_PARITY_POLICY = "nexora-lod-material-parity/1.0"

# The ratings that may ship. NEEDS_REVIEW is not one of them.
PRODUCTION_RATINGS = ("AAA_GAME_READY", "PRODUCTION_READY")

# The score floors each rating tier starts at, highest first. They are the
# shipping thresholds; nothing here may lower them.
RATING_FLOORS = (("AAA_GAME_READY", 90.0), ("PRODUCTION_READY", 75.0))

# The derivatives every processed asset must deliver.
REQUIRED_LOD_LEVELS = ("lod1", "lod2")


def rating_for_score(score):
    """The rating a numeric score yields under the shipping thresholds.

    Returns None when the score is not a finite number: a missing score is not
    a rating, and it is never rounded up to a shipping tier.
    """
    if isinstance(score, bool) or not isinstance(score, (int, float)):
        return None
    if not math.isfinite(float(score)):
        return None
    for rating, floor in RATING_FLOORS:
        if float(score) >= floor:
            return rating
    return "NEEDS_REVIEW"


def profile(materials, indices, primitives, primitives_without_material, uv_channels,
            material_references_invalid=0):
    """One normalized profile for a master or a derivative.

    `materials` is the number of distinct materials the file (or the scene the
    file was exported from) assigns, `indices` the material indices any
    primitive references, `primitives` the primitive count and
    `primitives_without_material` how many of those reference no material.

    `material_references_invalid` counts the references a file cannot honour: a
    value that is not a non-negative integer, or an index past the end of its own
    materials array. They are kept apart from both of the other counts on
    purpose. A malformed reference reported as an ordinary unassigned primitive
    would read as a faithful untextured mesh, and one reported as a material
    would read as parity the file does not have.
    """
    return {
        "policy": MATERIAL_PARITY_POLICY,
        "materials": int(materials),
        "indices": sorted(int(index) for index in indices),
        "primitives": int(primitives),
        "primitives_without_material": int(primitives_without_material),
        "material_references_invalid": int(material_references_invalid),
        "uv_channels": sorted(str(channel) for channel in uv_channels),
    }


def profile_from_measured(measured):
    """Profile of an artifact from `nexora_evidence.measure_glb_degeneracy`."""
    return profile(
        measured.get("materials") or 0,
        measured.get("material_indices") or [],
        measured.get("primitives") or 0,
        measured.get("primitives_without_material") or 0,
        measured.get("uv_channels") or [],
        measured.get("material_references_invalid") or 0,
    )


def master_profile(material_names, uv_channels, primitives, primitives_without_material=0):
    """Profile of the master as the exporter will write it.

    `material_names` is the flat, ordered list of the materials the scene objects
    assign. The exporter numbers them from zero in that order, so the index set
    is derived, never guessed: a master with no material has no index at all.
    """
    names = [name for name in material_names if name]
    return profile(
        len(set(names)),
        range(len(set(names))),
        primitives,
        primitives_without_material,
        uv_channels,
    )


def material_problems(derivative, master, role):
    """Every way a derivative's materials disagree with its master's."""
    problems = []
    # A reference the file cannot honour is a defect of that file, not a
    # disagreement with the master, so it is reported before any parity rule and
    # whatever the master carries. A geometry-only master does not excuse it.
    for holder, subject in ((master, "the master artifact"),
                            (derivative, "the %s artifact" % role)):
        invalid = holder.get("material_references_invalid") or 0
        if invalid:
            problems.append(
                "%s carries %d material reference(s) it cannot honour (an index "
                "outside its own materials array, or not a non-negative integer)"
                % (subject, invalid)
            )
    derivative_count = derivative["materials"]
    master_count = master["materials"]
    if master_count == 0:
        if derivative_count > 0:
            problems.append(
                "the %s artifact assigns %d material(s) the master does not carry"
                % (role, derivative_count)
            )
        return problems
    if derivative_count == 0:
        problems.append(
            "the %s artifact carries no material although the master carries %d"
            % (role, master_count)
        )
        return problems
    if derivative_count < master_count:
        problems.append(
            "the %s artifact carries %d of the master's %d material(s)"
            % (role, derivative_count, master_count)
        )
    elif derivative_count > master_count:
        problems.append(
            "the %s artifact carries %d material(s), more than the master's %d"
            % (role, derivative_count, master_count)
        )
    missing = sorted(set(master["indices"]) - set(derivative["indices"]))
    if missing:
        problems.append(
            "the %s artifact never references the master's material index(es) %s"
            % (role, ", ".join(str(index) for index in missing))
        )
    extra_unmaterialed = (derivative["primitives_without_material"]
                          - master["primitives_without_material"])
    if extra_unmaterialed > 0:
        problems.append(
            "%d of the %s artifact's %d primitive(s) reference no material, %d "
            "more than the master's %d"
            % (derivative["primitives_without_material"], role,
               derivative["primitives"], extra_unmaterialed,
               master["primitives_without_material"])
        )
    return problems


def uv_problems(derivative, master, role):
    """The derivative must keep every UV channel the master carries."""
    missing = sorted(set(master["uv_channels"]) - set(derivative["uv_channels"]))
    if not missing:
        return []
    return [
        "the %s artifact drops the master's UV channel(s) %s"
        % (role, ", ".join(missing))
    ]


def degeneracy_problems(measured, role, ratio, master_triangles,
                        tolerance=0.10, floor_key="below_1e-8"):
    """The existing degeneracy and reduction rules, unchanged.

    `below_1e-8` is the bucket label of the area floor; the caller passes the
    label so this module never has to own the bucket table.
    """
    problems = []
    triangles = int(measured.get("triangles") or 0)
    if triangles <= 0:
        problems.append("the %s artifact contains no triangles" % role)
    below = measured.get("below") or {}
    if (below.get(floor_key) or 0) > 0:
        problems.append(
            "the %s artifact contains %d triangle(s) below 1e-8"
            % (role, below.get(floor_key))
        )
    if int(measured.get("non_finite_triangles") or 0) > 0:
        problems.append("the %s artifact contains non-finite triangles" % role)
    if master_triangles and master_triangles > 0:
        actual = triangles / float(master_triangles)
        low = ratio * (1.0 - tolerance)
        high = ratio * (1.0 + tolerance)
        if not (low <= actual <= high):
            problems.append(
                "the %s artifact holds %.3f of the master's triangles, outside "
                "the %.0f%% intent (%.3f-%.3f)"
                % (role, actual, ratio * 100.0, low, high)
            )
    return problems


def lod_artifact_problems(measured, master, role, ratio, master_triangles,
                          tolerance=0.10, floor_key="below_1e-8"):
    """Every reason a LOD artifact cannot ship, in one list."""
    derivative = profile_from_measured(measured)
    return (
        degeneracy_problems(measured, role, ratio, master_triangles,
                            tolerance=tolerance, floor_key=floor_key)
        + material_problems(derivative, master, role)
        + uv_problems(derivative, master, role)
    )


def material_state(master, derivatives, label="asset", geometry_accepted=None,
                   quality_rating=None, blocking_failures=None, required_levels=None):
    """One material verdict for a whole run, from one set of profiles.

    The producer, the evidence validator and the independent evaluator each
    measure what they trust, but they must not each invent a rule. They pass
    their own measurements here and read the same answer:

    * `geometry_only` - the master carries no material, so the asset is a
      geometry-only source and zero materials is its correct baseline;
    * `parity` - every required derivative is present, measured, and carries
      the master's materials and UVs;
    * `production_ready` - the asset may ship: the geometry was accepted, the
      parity across every required LOD is complete, the quality rating is a
      production rating (not NEEDS_REVIEW), and no blocking gate failed.
      Carrying a material is one condition among those. It is never the only
      one: a caller with no such evidence passes nothing, and the verdict then
      says not ready.

    Geometry integrity is not measured from these profiles: the degeneracy gate
    and the delivered-GLB validation prove it, so the caller states its outcome
    in `geometry_accepted` instead of hiding a constant in this block. A
    geometry-only asset can be geometry-correct and not production-ready at the
    same time, and this block says so instead of collapsing the two.
    """
    levels = {}
    for role in sorted(derivatives):
        derivative = derivatives[role]
        problems = (material_problems(derivative, master, role)
                    + uv_problems(derivative, master, role))
        levels[role] = {
            "materials": derivative["materials"],
            "material_indices": derivative["indices"],
            "uv_channels": derivative["uv_channels"],
            "parity": not problems,
            "problems": problems,
        }
    roles = sorted(derivatives)
    required = tuple(required_levels) if required_levels else tuple(roles)
    missing_levels = [role for role in required if role not in levels]
    unproven_levels = [role for role in required
                       if role in levels and levels[role]["parity"] is not True]
    parity_complete = bool(required) and not missing_levels and not unproven_levels
    # A run-level parity claim means every measured derivative agrees too: a
    # failure on a derivative nobody required is still a failure.
    parity = parity_complete and all(levels[role]["parity"] for role in roles)
    blocking = [str(reason) for reason in (blocking_failures or []) if str(reason).strip()]
    rating = quality_rating if isinstance(quality_rating, str) else None
    geometry_ok = geometry_accepted is True
    geometry_only = master["materials"] == 0
    production_ready = (not geometry_only and parity_complete and geometry_ok
                        and rating in PRODUCTION_RATINGS and not blocking)
    # Geometry validation and production readiness are different questions, so
    # the basis names which one was measured: an asset can pass geometry and
    # still not be production ready, and "no verdict supplied" is not a failure.
    geometry_state = ("accepted" if geometry_accepted is True
                      else "rejected" if geometry_accepted is False
                      else "unknown")
    reasons = []
    if geometry_only:
        reasons.append("the source carries no material")
    if missing_levels:
        reasons.append("no measured profile for the required LOD(s): %s"
                       % ", ".join(missing_levels))
    elif unproven_levels:
        reasons.append("material parity is not accepted on: %s"
                       % ", ".join(unproven_levels))
    elif not parity_complete:
        reasons.append("material parity across every required LOD is not proven")
    if geometry_state == "rejected":
        reasons.append("the geometry verdict is a rejection")
    elif geometry_state == "unknown":
        reasons.append("no geometry verdict was supplied, so geometry acceptance "
                       "is unverified")
    if rating not in PRODUCTION_RATINGS:
        reasons.append("the quality rating is %s" % (rating or "unknown"))
    reasons.extend(blocking)
    return {
        "policy": MATERIAL_PARITY_POLICY,
        "geometry_only": geometry_only,
        "parity": parity,
        "production_ready": production_ready,
        "readiness_basis": {
            "geometry": geometry_state,
            "geometry_accepted": geometry_ok,
            "parity_complete": parity_complete,
            "parity_missing_levels": missing_levels,
            "parity_unproven_levels": unproven_levels,
            "quality_rating": rating,
            "blocking_failures": blocking,
            "required_levels": list(required),
        },
        "not_ready_reasons": [] if production_ready else reasons,
        "master_materials": master["materials"],
        "master_uv_channels": master["uv_channels"],
        "levels": levels,
        "note": source_material_diagnostic(master, label),
    }


def source_material_diagnostic(master, label):
    """A plain statement when the source itself carries no material.

    The derivatives are then faithful, not faulty, and the operator needs to
    know which asset to texture. Returns None when the master has materials.
    """
    if master["materials"] > 0:
        return None
    return (
        "the source %s carries no material, so the LODs cannot preserve one; "
        "the asset ships untextured geometry" % label
    )
