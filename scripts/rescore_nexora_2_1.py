#!/usr/bin/env python3
"""Standalone re-scorer for preserved Nexora processing reports.

Contract under test:  nexora-score-evidence/2.1
Source of truth (read, never imported): src-tauri/blender/nexora_mesh_processor.py @ HEAD 3992f0e6
  calculate_quality_score()            line 5180
  _ao_credit()                         line 5014
  _detail_map_credit()                 line 5071
  _lightmap_atlas_veto()               line 5103
  _ao_pixel_rejection_reasons()        line 5036
  _as_int / _as_float / _as_text / _as_sha256   lines 1931-1980
  SCORING_POLICY_VERSION               line 5006  ("nexora-score-evidence/2.0")
  LIGHTMAP_MIN_UV_COVERAGE             line 1743  (0.02)
  LIGHTMAP_MIN_ATLAS_COVERAGE          nexora_uv_packing.py:38 (0.10)
  LIGHTMAP_MIN_PADDING_TEXELS          line 5011  (2.0)

This module deliberately imports nothing but the standard library: no bpy, no
production module, no network, no subprocess. It reads one JSON report and
computes the score the production scorer would compute for that report, so a
preserved report can be re-scored without Blender.

Two differences from production, both diagnostic and neither able to change a
score:

1. `final_stats`. Production receives the scene measurement out of band.
   A preserved report does not always carry it, so `resolve_final_stats()`
   reconstructs it from the last stage that measured the delivered master, using
   a fixed precedence, and records which stage each run used. If no stage
   carries the two fields the scorer reads (`material_count`, `face_count`) the
   category is left unscorable rather than guessed.

2. Evidence state. Every category carries a `status` describing why it scored
   what it scored: MEASURED, MEASURED_PARTIAL, MEASURED_ZERO, MISSING_EVIDENCE,
   INVALID_EVIDENCE, CONTRADICTED, UNSUPPORTED_HISTORICAL. The status is derived
   from the same predicates the scoring code evaluates -- there is no second
   copy of the rules -- and it never feeds back into the points.

Usage:
    python rescore.py REPORT.json [--final-stats FINAL_STATS.json] [--json] [--quiet]

Exit codes: 0 scored, 2 unreadable/malformed input (fail closed, no score).
"""

import argparse
import json
import math
import sys

CONTRACT = "nexora-score-evidence/2.1"

LIGHTMAP_MIN_UV_COVERAGE = 0.02
LIGHTMAP_MIN_ATLAS_COVERAGE = 0.10
LIGHTMAP_MIN_PADDING_TEXELS = 2.0

CATEGORY_MAXIMUM = {
    "topology": 15,
    "normals_and_transforms": 10,
    "shading": 10,
    "lod_hierarchy": 15,
    "collision_mesh": 10,
    "materials": 30,
    "lightmap_uvs": 5,
    "ao_artifact": 5,
    "category_readiness": 5,
}

_HEX_DIGITS = frozenset("0123456789abcdefABCDEF")

# Evidence states, ordered by severity for the category summary.
MEASURED = "MEASURED"
MEASURED_PARTIAL = "MEASURED_PARTIAL"
MEASURED_ZERO = "MEASURED_ZERO"
MISSING_EVIDENCE = "MISSING_EVIDENCE"
INVALID_EVIDENCE = "INVALID_EVIDENCE"
CONTRADICTED = "CONTRADICTED"
UNSUPPORTED_HISTORICAL = "UNSUPPORTED_HISTORICAL"


# ---------------------------------------------------------------------------
# Coercers: exact ports of the production helpers (lines 1931-1980).
# ---------------------------------------------------------------------------

def _as_int(value, minimum=None):
    """A finite integral number, or None. bool/str/None/NaN are not numbers."""
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        number = value
    elif isinstance(value, float):
        if not math.isfinite(value) or value != int(value):
            return None
        number = int(value)
    else:
        return None
    if minimum is not None and number < minimum:
        return None
    return number


def _as_float(value, minimum=None, maximum=None):
    """A finite real number inside the stated bounds, or None."""
    if isinstance(value, bool) or value is None or not isinstance(value, (int, float)):
        return None
    number = float(value)
    if not math.isfinite(number):
        return None
    if minimum is not None and number < minimum:
        return None
    if maximum is not None and number > maximum:
        return None
    return number


def _as_dict(value):
    return value if isinstance(value, dict) else {}


def _as_text(value):
    """A non-empty string, or None. Numbers and flags are not identifiers."""
    if isinstance(value, str) and value.strip():
        return value
    return None


def _as_sha256(value):
    """A 64-hex-character digest, or None. Any other string is not a digest."""
    text = _as_text(value)
    if text is None or len(text) != 64 or not set(text) <= _HEX_DIGITS:
        return None
    return text.lower()


# ---------------------------------------------------------------------------
# Evidence probe. Records what the scoring predicates saw; never scores.
# ---------------------------------------------------------------------------

class Probe(object):
    """Collects why a category did or did not earn points."""

    def __init__(self, legacy_report):
        self.legacy_report = legacy_report
        self.events = []

    def _record(self, kind, path, note):
        self.events.append({"kind": kind, "path": path, "note": note})

    def absent(self, path, note=""):
        self._record("absent", path, note)

    def invalid(self, path, value):
        self._record("invalid", path, value)

    def contradiction(self, path, note):
        self._record("contradiction", path, note)

    def failure(self, path, note=""):
        """A legitimate negative measurement (bake failed, coverage too small)."""
        self._record("failure", path, note)

    def status(self, awarded, maximum):
        kinds = {event["kind"] for event in self.events}
        if "contradiction" in kinds:
            return CONTRADICTED
        if "invalid" in kinds:
            return INVALID_EVIDENCE
        if "absent" in kinds:
            # A field the modern contract requires but this report's era never
            # recorded is unsupported history, not a missing measurement.
            if self.legacy_report:
                return UNSUPPORTED_HISTORICAL
            return MISSING_EVIDENCE
        if "failure" in kinds:
            return MEASURED_ZERO
        if awarded <= 0:
            return MEASURED_ZERO
        if awarded >= maximum:
            return MEASURED
        return MEASURED_PARTIAL


# ---------------------------------------------------------------------------
# Ported credit helpers.
# ---------------------------------------------------------------------------

def _ao_pixel_rejection_reasons(stats, uv_coverage=None):
    stats = _as_dict(stats)
    if stats.get("empty") is not False:
        return ["AO image has no pixels"]
    value_range = _as_float(stats.get("value_range"), 0.0, 1.0)
    mean = _as_float(stats.get("mean"), 0.0, 1.0)
    non_black = _as_float(stats.get("non_black_fraction"), 0.0, 1.0)
    width = _as_int(stats.get("width"), 1)
    height = _as_int(stats.get("height"), 1)
    if None in (value_range, mean, non_black, width, height):
        return ["AO pixel statistics are missing, non-finite or outside 0..1"]
    uv_coverage = _as_float(uv_coverage, 0.0)
    reasons = []
    if mean <= 0.002:
        reasons.append("AO image is entirely black (mean %.6f)" % mean)
    if value_range < 0.02:
        reasons.append("AO image is constant (value_range %.4f)" % value_range)
    elif mean >= 0.995:
        reasons.append("AO image is effectively white (mean %.4f)" % mean)
    min_non_black = 0.01
    if uv_coverage:
        min_non_black = max(min_non_black, min(0.5, float(uv_coverage)))
    if non_black < min_non_black:
        reasons.append(
            "only %.2f%% of texels carry signal (need >= %.2f%% for UV coverage %.4f)"
            % (non_black * 100.0, min_non_black * 100.0, float(uv_coverage or 0.0))
        )
    return reasons


def _ao_credit(stats, probe):
    """5 AO points, or (0, reason) when the bake is not independently proven."""
    stats = _as_dict(stats)
    if not stats:
        probe.absent("ao_bake.stats", "no AO stage evidence in the report")
        return 0, "no AO stage evidence in the report"
    if stats.get("baked") is not True:
        if stats.get("baked") is None:
            probe.absent("ao_bake.stats.baked", "baked missing")
        else:
            probe.failure("ao_bake.stats.baked", "baked is not true")
        return 0, "AO artifact not produced: %s" % (
            _as_text(stats.get("reason")) or "baked is not true")
    if stats.get("operator_finished") is not True:
        if "operator_finished" not in stats:
            probe.absent("ao_bake.stats.operator_finished", "not recorded")
        else:
            probe.contradiction("ao_bake.stats.operator_finished",
                                "baked=true but operator_finished is not true")
        return 0, "bake operator did not return FINISHED"
    bake_result = stats.get("bake_result")
    if isinstance(bake_result, list) and "FINISHED" not in bake_result:
        probe.contradiction("ao_bake.stats.bake_result", "operator returned not FINISHED")
        return 0, "bake operator returned %r, not FINISHED" % (bake_result,)
    if stats.get("reload_verified") is not True:
        if "reload_verified" not in stats:
            probe.absent("ao_bake.stats.reload_verified", "not recorded")
        else:
            probe.contradiction("ao_bake.stats.reload_verified", "reload not verified")
        return 0, "saved AO image was not re-read and matched"
    if stats.get("artifact_written") is not True:
        if "artifact_written" not in stats:
            probe.absent("ao_bake.stats.artifact_written", "not recorded")
        else:
            probe.contradiction("ao_bake.stats.artifact_written", "no artifact written")
        return 0, "the bake recorded no written artifact"
    if _as_text(stats.get("target_image")) is None:
        probe.absent("ao_bake.stats.target_image", "no bake target image")
        return 0, "no bake target image recorded"
    uv_layer = _as_text(stats.get("uv_layer"))
    if uv_layer is None:
        probe.absent("ao_bake.stats.uv_layer", "no UV layer")
        return 0, "no bake UV layer recorded, so the map cannot be attributed"
    if stats.get("uv_layer_verified") is not True:
        if "uv_layer_verified" not in stats:
            probe.absent("ao_bake.stats.uv_layer_verified", "not recorded")
        else:
            probe.contradiction("ao_bake.stats.uv_layer_verified",
                                "intended UV channel not proven active")
        return 0, "the bake did not prove the intended UV channel stayed active"
    if stats.get("albedo_unchanged") is not True:
        if "albedo_unchanged" not in stats:
            probe.absent("ao_bake.stats.albedo_unchanged", "not recorded")
        else:
            probe.contradiction("ao_bake.stats.albedo_unchanged", "albedo changed")
        return 0, "the bake did not prove the albedo was untouched"
    if stats.get("packing_accepted") is False:
        probe.contradiction("ao_bake.stats.packing_accepted",
                            "baked from an atlas the packing stage rejected")
        return 0, "the AO map was baked from an atlas the packing stage rejected"
    digest = _as_sha256(stats.get("saved_sha256"))
    if digest is None:
        probe.absent("ao_bake.stats.saved_sha256", "no valid digest")
        return 0, "no valid sha256 digest for the saved AO artifact"
    coverage_raw = stats.get("uv_coverage")
    if "uv_coverage" in stats and coverage_raw is not None:
        coverage = _as_float(coverage_raw, 0.0, 1.0)
        if coverage is None:
            probe.invalid("ao_bake.stats.uv_coverage", coverage_raw)
            return 0, "AO UV coverage is malformed or outside 0..1 (%r)" % (coverage_raw,)
    else:
        coverage = None
    pixels = _as_dict(stats.get("pixel_stats"))
    reasons = _ao_pixel_rejection_reasons(pixels, coverage)
    if reasons:
        if not pixels:
            probe.absent("ao_bake.stats.pixel_stats", "no pixel evidence")
        else:
            probe.failure("ao_bake.stats.pixel_stats", "; ".join(reasons))
        return 0, "; ".join(reasons)
    return 5, ("verified bake: mean %.3f, range %.3f, %.1f%% non-black, uv=%s, "
               "sha256=%s..., uv1_coverage=%s") % (
        float(pixels["mean"]), float(pixels["value_range"]),
        float(pixels["non_black_fraction"]) * 100.0, uv_layer, digest[:12],
        "not recorded" if coverage is None else "%.2f%%" % (coverage * 100.0))


def _detail_map_credit(evidence, maximum, derived_credit, kind, probe, path):
    """Credit for a normal/roughness map, gated on its pixels and provenance."""
    evidence = _as_dict(evidence)
    if evidence.get("created") is not True:
        if "created" not in evidence:
            probe.absent(path, "no %s map in the material evidence" % kind)
        else:
            probe.failure(path, "%s map not created" % kind)
        return 0, "no %s map in the material evidence" % kind
    pixels = _as_dict(evidence.get("pixel_stats"))
    if pixels.get("empty") is not False:
        probe.absent(path + ".pixel_stats", "%s map has no pixel evidence" % kind)
        return 0, "%s map has no pixel evidence" % kind
    width = _as_int(pixels.get("width"), 1)
    height = _as_int(pixels.get("height"), 1)
    value_range = _as_float(pixels.get("value_range"), 0.0, 1.0)
    distinct = _as_int(pixels.get("distinct_luminance"), 0)
    if None in (width, height, value_range, distinct):
        probe.invalid(path + ".pixel_stats", "pixel statistics unusable")
        return 0, "%s map pixel statistics are missing, non-finite or impossible" % kind
    if value_range < 0.02 or distinct <= 2:
        probe.failure(path + ".pixel_stats", "%s map is constant" % kind)
        return 0, "%s map is constant and earns no detail credit" % kind
    provenance = _as_text(evidence.get("provenance"))
    if provenance in ("authored", "baked", "imported"):
        return maximum, "%s map with %s provenance and measured variation" % (kind, provenance)
    if provenance == "derived_from_albedo_luminance":
        return derived_credit, ("%s map is derived from albedo luminance, not authored or "
                                "baked detail; credit capped" % kind)
    probe.invalid(path + ".provenance", provenance)
    return 0, "%s map has no recognised provenance (%r)" % (kind, provenance)


def _lightmap_atlas_veto(packing, probe):
    """(vetoed, reason) derived from packing measurements, never from the flag."""
    packing = _as_dict(packing)
    if not packing:
        return False, None
    if "artifact" in packing:
        artifact = _as_dict(packing.get("artifact"))
        if not artifact:
            probe.contradiction("lightmap_uvs.stats.packing.artifact",
                                "shipped atlas block present but empty")
            return True, "the shipped lightmap atlas block is present but empty"
        if artifact.get("measured") is not True:
            probe.contradiction("lightmap_uvs.stats.packing.artifact.measured",
                                "shipped atlas never measured")
            return True, "the shipped lightmap atlas was never measured on the delivered file"
        if artifact.get("accepted") is not True:
            reasons = [text for text in (artifact.get("reasons") or [])
                       if isinstance(text, str)]
            probe.contradiction("lightmap_uvs.stats.packing.artifact.accepted",
                                "shipped atlas failed its own measurement")
            return True, ("the shipped lightmap atlas failed its own measurement (%s)"
                          % ("; ".join(reasons) or "no reason recorded"))
    if packing.get("accepted") is False:
        probe.failure("lightmap_uvs.stats.packing.accepted",
                      "packing measured this atlas as unusable")
        return True, "the packing stage measured this atlas as unusable"
    coverage = _as_float(packing.get("min_coverage"), 0.0, 1.0)
    overlap = _as_int(packing.get("overlap_texels"), 0)
    gap_raw = packing.get("min_gap_texels")
    gap = _as_float(gap_raw, 0.0)
    if "min_gap_texels" in packing and gap_raw is not None and gap is None:
        probe.invalid("lightmap_uvs.stats.packing.min_gap_texels", gap_raw)
        return True, "packing gutter measurement is malformed (%r)" % (gap_raw,)
    at_least_raw = packing.get("min_gap_at_least_texels")
    gap_at_least = _as_float(at_least_raw, 0.0)
    if "min_gap_at_least_texels" in packing and at_least_raw is not None and gap_at_least is None:
        probe.invalid("lightmap_uvs.stats.packing.min_gap_at_least_texels", at_least_raw)
        return True, "packing gutter guarantee is malformed (%r)" % (at_least_raw,)
    padding = _as_float(packing.get("padding_texels"), 0.0, 64.0)
    if coverage is None or overlap is None:
        probe.absent("lightmap_uvs.stats.packing",
                     "packing measurements missing or malformed")
        return True, ("packing evidence is missing or malformed (min_coverage=%r, "
                      "overlap_texels=%r)" % (packing.get("min_coverage"),
                                              packing.get("overlap_texels")))
    claimed_requirement = _as_float(packing.get("min_coverage_required"), 0.0, 1.0)
    if (claimed_requirement is not None
            and abs(claimed_requirement - LIGHTMAP_MIN_ATLAS_COVERAGE) > 1e-9):
        probe.contradiction("lightmap_uvs.stats.packing.min_coverage_required",
                            "claims a lower requirement than policy")
        return True, ("packing claims a %.2f%% coverage requirement, but the policy is "
                      "%.0f%%" % (claimed_requirement * 100.0,
                                  LIGHTMAP_MIN_ATLAS_COVERAGE * 100.0))
    if coverage + 1e-9 < LIGHTMAP_MIN_ATLAS_COVERAGE:
        probe.failure("lightmap_uvs.stats.packing.min_coverage",
                      "coverage below the production requirement")
        return True, "packing coverage %.2f%% is below the %.0f%% production requirement" % (
            coverage * 100.0, LIGHTMAP_MIN_ATLAS_COVERAGE * 100.0)
    if overlap > 0:
        probe.contradiction("lightmap_uvs.stats.packing.overlap_texels",
                            "islands share texels")
        return True, "packing left %s texel(s) shared between islands" % overlap
    required_padding = LIGHTMAP_MIN_PADDING_TEXELS
    if padding is not None and padding > required_padding:
        required_padding = padding
    elif padding is not None and padding + 1e-9 < LIGHTMAP_MIN_PADDING_TEXELS:
        probe.contradiction("lightmap_uvs.stats.packing.padding_texels",
                            "claims a gutter below policy")
        return True, ("packing claims a %.1f-texel gutter, but the policy requires %.1f"
                      % (padding, LIGHTMAP_MIN_PADDING_TEXELS))
    measured = gap if gap is not None else gap_at_least
    if measured is None:
        probe.absent("lightmap_uvs.stats.packing.min_gap_texels", "no measurable gutter")
        return True, "packing recorded no measurable gutter"
    if measured + 1e-9 < required_padding:
        probe.failure("lightmap_uvs.stats.packing.min_gap_texels",
                      "gutter below the requirement")
        return True, "packing gutter %.2f texels is below the %.1f-texel requirement" % (
            measured, required_padding)
    return False, None


# ---------------------------------------------------------------------------
# final_stats reconstruction (the one input production receives out of band).
# ---------------------------------------------------------------------------

FINAL_STATS_SOURCES = (
    ("report.final_stats", ("final_stats",)),
    ("stages.optimize.stats", ("stages", "optimize", "stats")),
    ("stages.degenerate_sweep.stats.scene_after",
     ("stages", "degenerate_sweep", "stats", "scene_after")),
    ("stages.repair.stats", ("stages", "repair", "stats")),
    ("stages.clean.stats", ("stages", "clean", "stats")),
)

FINAL_STATS_FIELDS = ("object_count", "vertex_count", "face_count",
                      "triangle_count", "material_count")


def _dig(node, path):
    for part in path:
        if not isinstance(node, dict):
            return None
        node = node.get(part)
    return node


def resolve_final_stats(report, override=None):
    """Return (final_stats, provenance, warnings).

    The scorer reads only `material_count` and `face_count` from final_stats, so
    a source qualifies only when it records those two as valid measurements.
    Nothing is invented: a source that lacks them is skipped, and a report with
    no qualifying source yields {} (both categories then score through the
    documented missing-evidence path rather than through a guess).
    """
    warnings = []
    if override is not None:
        stats = _as_dict(override)
        if _as_int(stats.get("material_count"), 0) is None or _as_int(stats.get("face_count"), 0) is None:
            warnings.append("supplied final_stats lack a valid material_count/face_count; "
                            "ignored")
        else:
            return {key: stats.get(key) for key in FINAL_STATS_FIELDS if key in stats}, "cli.final_stats", warnings
    for label, path in FINAL_STATS_SOURCES:
        candidate = _dig(report, path)
        if not isinstance(candidate, dict) or not candidate:
            continue
        if (_as_int(candidate.get("material_count"), 0) is not None
                and _as_int(candidate.get("face_count"), 0) is not None):
            return ({key: candidate.get(key) for key in FINAL_STATS_FIELDS
                     if key in candidate}, label, warnings)
    warnings.append("no stage records both material_count and face_count for the "
                    "delivered mesh; material credit falls to the missing-evidence path")
    return {}, "unresolved", warnings


# ---------------------------------------------------------------------------
# The scorer: a line-for-line port of calculate_quality_score().
# ---------------------------------------------------------------------------

LOD0_IDENTITY_POLICY = "nexora-lod0-identity/1.0"

# Verdicts. A verdict is the whole answer to "may this count be compared?".
LOD0_VERIFIED = "VERIFIED"
LOD0_MISSING = "MISSING"
LOD0_INVALID = "INVALID"
LOD0_CONTRADICTED = "CONTRADICTED"
LOD0_UNVERIFIED = "UNVERIFIED"

# Tiers, strongest first. Only VERIFIED returns a count, and a VERIFIED count
# always names the tier that proved it.
LOD0_TIER_ARTIFACT_BOUND = "ARTIFACT_BOUND"
LOD0_TIER_DELIVERED_MASTER = "DELIVERED_MASTER"
LOD0_TIER_REPORT_INTERNAL = "REPORT_INTERNAL"

MASTER_ARTIFACT_NAME = "clean_master.glb"

# Alias spelling used by the probe events below, so the port reads like production
# without importing it.
VERIFIED_IDENTITY = LOD0_VERIFIED
MISSING_IDENTITY = LOD0_MISSING
INVALID_IDENTITY = LOD0_INVALID
CONTRADICTED_IDENTITY = LOD0_CONTRADICTED
UNVERIFIED_IDENTITY = LOD0_UNVERIFIED


def _is_sha256(value):
    """64 lowercase hex characters, or it is not a digest."""
    return (isinstance(value, str) and len(value) == 64
            and all(character in _HEX_DIGITS for character in value))


def _lod0_identity(verdict, tier, reason, **fields):
    """The machine-readable identity explanation shipped beside the reason."""
    identity = {
        "policy": LOD0_IDENTITY_POLICY,
        "verdict": verdict,
        "tier": tier,
        "reason": "lod0_identity=%s: %s" % (verdict, reason),
    }
    identity.update(fields)
    return identity


def _delivered_master(report):
    """The delivered-master measurement the pipeline took from the shipped bytes."""
    artifacts = _as_dict(_as_dict(report.get("delivered_geometry")).get("artifacts"))
    return _as_dict(artifacts.get(MASTER_ARTIFACT_NAME))


def _verify_artifact_bound(lod0, artifact, master, master_count, master_sha, post_clean):
    """TIER A: the LOD0 artifact binding names master bytes and the master agrees."""
    path = _as_text(artifact.get("path"))
    if path is None:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None, "the LOD0 artifact binding does not name an artifact")
    if path != MASTER_ARTIFACT_NAME or "/" in path or "\\" in path or ".." in path:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the LOD0 artifact path %r is not the master artifact %r; a reference to any "
            "other file cannot prove what the collider was compared against"
            % (path, MASTER_ARTIFACT_NAME), artifact_path=path)
    problems = artifact.get("problems")
    if isinstance(problems, list) and problems:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the LOD0 artifact evidence reports its own problem (%s)"
            % "; ".join(_as_text(problem) or repr(problem) for problem in problems))
    if artifact.get("matches_scene_count") is not True:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the shipped master does not match the scene measurement the LOD0 count came from")
    exported = _as_int(artifact.get("exported_triangle_count"), 1)
    if exported is None:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None, "the LOD0 artifact binding records no usable triangle count")
    if exported != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "LOD0 claims %s triangles but the shipped master holds %s"
            % (lod0, exported), lod0=lod0, artifact_triangles=exported)
    artifact_sha = _as_text(artifact.get("sha256"))
    if not _is_sha256(artifact_sha):
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the LOD0 artifact digest is not a sha256, so the artifact it describes is "
            "not identified", artifact_sha256=artifact_sha)
    if not master:
        return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
            LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
            "the LOD0 binding names master bytes, but this report records no delivered "
            "master measurement to match them against", lod0=lod0)
    if master_count is None:
        return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
            LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
            "the delivered master is recorded without a triangle count", lod0=lod0)
    if not _is_sha256(master_sha):
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the delivered master carries no sha256, so its identity is unproven",
            master_sha256=master_sha)
    if master_sha != artifact_sha:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the LOD0 artifact digest and the delivered master digest describe different "
            "bytes; matching counts cannot be read as matching geometry",
            artifact_sha256=artifact_sha, master_sha256=master_sha)
    if master_count != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the delivered master holds %s triangles, LOD0 claims %s"
            % (master_count, lod0), lod0=lod0, master_triangles=master_count)
    if post_clean is not None and post_clean != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "triangle_counts.post_clean (%s) disagrees with LOD0 (%s)" % (post_clean, lod0),
            lod0=lod0, post_clean=post_clean)
    return lod0, LOD0_VERIFIED, LOD0_TIER_ARTIFACT_BOUND, _lod0_identity(
        LOD0_VERIFIED, LOD0_TIER_ARTIFACT_BOUND,
        "LOD0 is the shipped master: %s triangles, digest %s" % (lod0, master_sha[:12]),
        lod0=lod0, master_triangles=master_count, master_sha256=master_sha,
        artifact_sha256=artifact_sha, artifact_path=path)


def _verify_derivation_record(lod0, level):
    """TIER B for the analytical copy: an explicit derivation record pins the artifact.

    The record is not production schema, so it must carry everything Tier B needs in
    one place: the artifact name, the master role binding, a sha256, and the count.
    """
    recorded = _as_int(level.get("recorded"), 1)
    source_file = _as_text(level.get("source_file"))
    declared = _as_text(level.get("declared_path"))
    role_mapping = _as_text(level.get("role_mapping")) or ""
    digest = _as_text(level.get("sha256"))
    if not _is_sha256(digest):
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None, "the derivation record carries no valid artifact digest")
    if source_file != MASTER_ARTIFACT_NAME:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the derivation record names %r, not the master artifact" % (source_file,))
    if declared != "master" and "master" not in role_mapping:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the derivation record does not bind the count to the master role")
    if recorded != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the derivation record states %s triangles, LOD0 claims %s" % (recorded, lod0),
            lod0=lod0, derived_triangles=recorded)
    return lod0, LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER, _lod0_identity(
        LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER,
        "LOD0 is the master artifact %s (%s triangles, digest %s); the linkage is the "
        "derivation record's own master role binding"
        % (source_file, lod0, digest[:12]),
        lod0=lod0, master_sha256=digest, dialect="derivation_record")


def _resolve_lod0_reference(report, lod_paths, lod_triangles, lod_stats,
                            final_stats=None):
    """May the collision category compare a collider against this LOD0 count?

    Returns ``(triangles, verdict, tier, evidence)``. ``triangles`` is a positive
    int only when the identity is VERIFIED; every other verdict returns ``None``,
    so a caller that forgets to check the verdict still cannot compare against an
    unproven number. The evidence dict always explains the decision in machine-
    readable form and prefixes its reason with ``lod0_identity=<verdict>:``.

    Tiers, strongest first:

    * ARTIFACT_BOUND  - the report binds LOD0 to the shipped master *and* carries
      that master's measurement; both must agree with the LOD0 count and digest.
    * DELIVERED_MASTER - older schema: the delivered-master measurement, or an
      explicit derivation record, pins the artifact and the counts agree.
    * REPORT_INTERNAL - the numbers agree with each other and nothing else. That
      is consistency, not identity: no count is returned, no collision points.
    """
    report = _as_dict(report)
    lod_paths = _as_dict(lod_paths)
    lod_triangles = _as_dict(lod_triangles)
    lod_stats = _as_dict(lod_stats)

    declared = _as_text(lod_paths.get("lod0"))
    if declared is None:
        return None, LOD0_MISSING, None, _lod0_identity(
            LOD0_MISSING, None,
            "the report does not record which artifact LOD0 is (lod_paths.lod0 is absent)")
    if declared != "master":
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "lod_paths.lod0 is %r; LOD0 is only the master artifact under the %r binding, "
            "so this reference describes a decimated derivative"
            % (declared, "master"), declared_path=declared)

    if "lod0" not in lod_triangles:
        return None, LOD0_MISSING, None, _lod0_identity(
            LOD0_MISSING, None, "the report records no LOD0 triangle count")
    lod0 = _as_int(lod_triangles.get("lod0"), 1)
    if lod0 is None:
        return None, LOD0_INVALID, None, _lod0_identity(
            LOD0_INVALID, None,
            "the LOD0 triangle count is not a positive integer (%r)"
            % (lod_triangles.get("lod0"),))

    # Two measurements of one geometry cannot disagree on its triangle count. If
    # the measured final mesh contradicts LOD0, the reference describes some other
    # mesh and no tier may repair that.
    final_count = _as_int(_as_dict(final_stats).get("triangle_count"), 1)
    if final_count is not None and final_count != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "the measured final mesh holds %s triangles, LOD0 claims %s"
            % (final_count, lod0), lod0=lod0, final_triangles=final_count)

    master = _delivered_master(report)
    master_count = _as_int(master.get("exported_triangle_count"), 1)
    if master_count is None:
        master_count = _as_int(master.get("triangles"), 1)
    master_sha = _as_text(master.get("sha256"))
    post_clean = _as_int(_as_dict(report.get("triangle_counts")).get("post_clean"), 1)

    artifact = _as_dict(lod_stats.get("lod0_artifact"))
    if artifact:
        return _verify_artifact_bound(lod0, artifact, master, master_count, master_sha,
                                      post_clean)

    if master:
        if master_count is None:
            return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
                LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
                "the delivered master is recorded without a triangle count", lod0=lod0)
        if not _is_sha256(master_sha):
            return None, LOD0_INVALID, None, _lod0_identity(
                LOD0_INVALID, None,
                "the delivered master carries no sha256, so the artifact is unidentified",
                master_sha256=master_sha)
        if master_count != lod0:
            return None, LOD0_CONTRADICTED, None, _lod0_identity(
                LOD0_CONTRADICTED, None,
                "the delivered master holds %s triangles, LOD0 claims %s"
                % (master_count, lod0), lod0=lod0, master_triangles=master_count)
        if post_clean is not None and post_clean != lod0:
            return None, LOD0_CONTRADICTED, None, _lod0_identity(
                LOD0_CONTRADICTED, None,
                "triangle_counts.post_clean (%s) disagrees with LOD0 (%s)"
                % (post_clean, lod0), lod0=lod0, post_clean=post_clean)
        return lod0, LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER, _lod0_identity(
            LOD0_VERIFIED, LOD0_TIER_DELIVERED_MASTER,
            "delivered master %s holds %s triangles (digest %s) and LOD0 matches it"
            % (MASTER_ARTIFACT_NAME, master_count, master_sha[:12]),
            lod0=lod0, master_triangles=master_count, master_sha256=master_sha,
            dialect="delivered_geometry")

    derivation = _as_dict(lod_stats.get("lod_triangles_derivation"))
    level = _as_dict(_as_dict(derivation.get("levels")).get("lod0"))
    if level:
        return _verify_derivation_record(lod0, level)

    if post_clean is None:
        return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
            LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
            "no delivered-master measurement and no independent mesh count exist, so the "
            "LOD0 count cannot be tied to any artifact", lod0=lod0)
    if post_clean != lod0:
        return None, LOD0_CONTRADICTED, None, _lod0_identity(
            LOD0_CONTRADICTED, None,
            "triangle_counts.post_clean (%s) disagrees with LOD0 (%s)"
            % (post_clean, lod0), lod0=lod0, post_clean=post_clean)
    return None, LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL, _lod0_identity(
        LOD0_UNVERIFIED, LOD0_TIER_REPORT_INTERNAL,
        "LOD0 (%s) equals triangle_counts.post_clean (%s), but the report records no "
        "artifact identity: matching numbers are consistency, not identity"
        % (lod0, post_clean), lod0=lod0, post_clean=post_clean)

def score_report(report, final_stats=None, final_stats_override=False):
    """Score one report under nexora-score-evidence/2.0.

    Returns a result dict: total, rating, categories (points + reason + status +
    evidence paths), warnings, and the final_stats provenance. Raises TypeError
    only when handed something that is not a report mapping.
    """
    if not isinstance(report, dict):
        raise TypeError("report must be a JSON object, got %s" % type(report).__name__)
    legacy_report = not (_as_text(report.get("score_policy")) or _as_text(report.get("schema")))
    resolved, provenance, warnings = resolve_final_stats(
        report, final_stats if final_stats_override else None)
    if final_stats is not None and not final_stats_override:
        # An explicit mapping passed by a caller wins, as production's own
        # argument would; the precedence is stated, not inferred.
        resolved = _as_dict(final_stats)
        provenance = "caller.argument"
    stats = _as_dict(resolved)
    stages = _as_dict(report.get("stages"))

    score = 0
    breakdown = {}
    evidence = {}

    def note(category, points, maximum, reason):
        evidence[category] = {
            "awarded": int(points),
            "maximum": int(maximum),
            "reason": reason,
            "policy": CONTRACT,
        }

    def award(category, points, maximum, reason, probe):
        nonlocal score
        points = max(0, min(int(maximum), int(points)))
        score += points
        breakdown[category] = points
        note(category, points, maximum, reason)
        evidence[category]["status"] = probe.status(points, maximum)
        evidence[category]["observed"] = probe.events

    # 1. Topology & Geometry Cleanliness (15 pts)
    probe = Probe(legacy_report)
    analyze = _as_dict(_as_dict(stages.get("analyze")).get("analysis"))
    clean = _as_dict(_as_dict(stages.get("clean")).get("stats"))
    repair = _as_dict(_as_dict(stages.get("repair")).get("stats"))
    analyzed_degen = _as_int(analyze.get("degenerate_faces"), 0)
    cleaned_degen = _as_int(clean.get("degenerate_faces_after"), 0)
    degen = cleaned_degen if cleaned_degen is not None else analyzed_degen
    non_man = _as_int(repair.get("non_manifold_after"), 0)
    if non_man is None:
        non_man = _as_int(analyze.get("non_manifold_edges"), 0)
    if degen is None or non_man is None:
        probe.absent("stages.analyze.analysis / stages.repair.stats",
                     "no measured topology evidence")
        award("topology", 0, 15,
              "no measured topology evidence: degenerate_faces=%r, non_manifold=%r" % (
                  analyze.get("degenerate_faces"),
                  repair.get("non_manifold_after", analyze.get("non_manifold_edges"))),
              probe)
    else:
        if clean and cleaned_degen is None:
            if "degenerate_faces_after" in clean:
                probe.invalid("stages.clean.stats.degenerate_faces_after",
                              "post-clean count unreadable; analyzed count used")
            else:
                probe.absent("stages.clean.stats.degenerate_faces_after",
                             "post-clean count not recorded; analyzed count used")
        topo_score = 15
        if degen > 0:
            topo_score -= min(6, degen)
            probe.failure("stages.clean.stats.degenerate_faces_after", "degenerate faces")
        if non_man > 50:
            topo_score -= 6
            probe.failure("stages.repair.stats.non_manifold_after", "many non-manifold edges")
        elif non_man > 10:
            topo_score -= 3
            probe.failure("stages.repair.stats.non_manifold_after", "non-manifold edges")
        topo_score = max(0, topo_score)
        award("topology", topo_score, 15,
              "degenerate_faces_after=%s, non_manifold_after=%s" % (degen, non_man), probe)

    # 2. Normal Consistency & Coordinate Normalization (10 pts)
    probe = Probe(legacy_report)
    repair_status = _as_dict(stages.get("repair")).get("status")
    transforms_applied = _as_int(repair.get("transforms_applied"), 1)
    normals_recalculated = _as_int(repair.get("normals_recalculated"), 1)
    repaired_objects = _as_int(repair.get("object_count"), 1)
    nt_failures = []
    if repair_status != "completed":
        probe.failure("stages.repair.status", "repair stage did not complete")
        nt_failures.append("repair stage status=%r" % (repair_status,))
    if transforms_applied is None or normals_recalculated is None or repaired_objects is None:
        probe.absent("stages.repair.stats", "no measured transform/normal work")
        nt_failures.append("repair recorded no measured transform/normal work")
    elif not (transforms_applied == normals_recalculated == repaired_objects):
        probe.contradiction("stages.repair.stats", "repair counts disagree")
        nt_failures.append("repair counts disagree: %s transforms, %s normals, %s objects" % (
            transforms_applied, normals_recalculated, repaired_objects))
    award("normals_and_transforms", 0 if nt_failures else 10, 10,
          "; ".join(nt_failures) if nt_failures else
          "%s objects transformed and re-normalled" % repaired_objects, probe)

    # 3. Smooth-by-angle shading (10 pts)
    probe = Probe(legacy_report)
    shade = _as_dict(_as_dict(stages.get("shading")).get("stats"))
    shade_objects = _as_int(shade.get("objects"), 1)
    smoothed = _as_int(shade.get("faces_smoothed"), 1)
    hard_edges = _as_int(shade.get("hard_edges"), 0)
    shade_score = 0
    if shade_objects is None or smoothed is None or hard_edges is None:
        if not shade:
            probe.absent("stages.shading.stats", "no shading stage in the report")
        else:
            probe.invalid("stages.shading.stats", "shading evidence missing or invalid")
        shade_reason = ("shading evidence missing or invalid: objects=%r, faces_smoothed=%r, "
                        "hard_edges=%r" % (shade.get("objects"),
                                           shade.get("faces_smoothed"),
                                           shade.get("hard_edges")))
    else:
        shade_reason = "%s objects smoothed, %s hard edges" % (shade_objects, hard_edges)
        shade_score = 4
        if hard_edges > 50:
            shade_score = 10
        elif hard_edges > 10:
            shade_score = 7
    award("shading", shade_score, 10, shade_reason, probe)

    # 4. LOD0/LOD1/LOD2 Hierarchy (15 pts)
    probe = Probe(legacy_report)
    lod_stage = _as_dict(stages.get("lod_generation"))
    lod_paths = _as_dict(lod_stage.get("lod_paths"))
    lod_tris = _as_dict(_as_dict(lod_stage.get("stats")).get("lod_triangles"))
    counts = [_as_int(lod_tris.get(level), 1) for level in ("lod0", "lod1", "lod2")]
    lod_score = 0
    if lod_stage.get("status") != "completed":
        if not lod_stage:
            probe.absent("stages.lod_generation", "no LOD stage in the report")
        else:
            probe.failure("stages.lod_generation.status", "LOD stage did not complete")
        lod_reason = "LOD stage status=%r" % (lod_stage.get("status"),)
    elif not all(_as_text(lod_paths.get(level)) for level in ("lod0", "lod1", "lod2")):
        probe.absent("stages.lod_generation.lod_paths", "LOD artifacts are not all recorded")
        lod_reason = "LOD artifacts are not all recorded: %r" % (lod_paths,)
    elif not all(counts):
        if not lod_tris:
            probe.absent("stages.lod_generation.stats.lod_triangles",
                         "no per-level triangle counts")
        else:
            probe.invalid("stages.lod_generation.stats.lod_triangles",
                          "counts missing, invalid or non-positive")
        lod_reason = "LOD triangle counts are missing, invalid or non-positive: %r" % (counts,)
    elif not counts[0] > counts[1] > counts[2]:
        probe.contradiction("stages.lod_generation.stats.lod_triangles",
                            "counts are not strictly decreasing")
        lod_reason = "LOD triangle counts are not strictly decreasing: %r" % (counts,)
    else:
        final_tris = _as_int(stats.get("triangle_count"), 1)
        if final_tris is not None and abs(counts[0] - final_tris) > max(2, 0.05 * final_tris):
            probe.contradiction("stages.lod_generation.stats.lod_triangles",
                                "LOD0 contradicts the measured mesh")
            lod_reason = ("LOD0 (%s tris) contradicts the measured mesh (%s tris)"
                          % (counts[0], final_tris))
        else:
            lod_score = 15
            lod_reason = "monotonic LOD triangle counts %s" % (counts,)
    award("lod_hierarchy", lod_score, 15, lod_reason, probe)

    # 5. Simplified Collision Geometry (10 pts)
    #
    # Port of production's verified-reference rule (contract 2.1): the reference
    # count must pass `_resolve_lod0_reference`, which returns a count only for a
    # VERIFIED identity. Every other verdict withholds the 10 points.
    probe = Probe(legacy_report)
    collision = _as_dict(stages.get("collision"))
    collision_tris = _as_int(collision.get("triangles"), 0)
    lod0_tris, identity_verdict, identity_tier, identity = _resolve_lod0_reference(
        report, lod_paths, lod_tris, _as_dict(lod_stage.get("stats")), stats)
    col_score = 0
    if identity_verdict == CONTRADICTED_IDENTITY:
        probe.contradiction("stages.lod_generation.stats.lod0_identity", identity["reason"])
    elif identity_verdict in (MISSING_IDENTITY, UNVERIFIED_IDENTITY):
        probe.absent("stages.lod_generation.stats.lod0_identity", identity["reason"])
    elif identity_verdict == INVALID_IDENTITY:
        probe.invalid("stages.lod_generation.stats.lod0_identity", identity["reason"])
    if collision.get("generated") is not True:
        if not collision:
            probe.absent("stages.collision", "collision stage missing")
        else:
            probe.failure("stages.collision.generated", "did not record generated=true")
        col_reason = ("lod0_identity=%s: collision stage did not record generated=true"
                      % identity_verdict)
    elif collision_tris is None or collision_tris < 4:
        probe.failure("stages.collision.triangles", "count missing or degenerate")
        col_reason = ("lod0_identity=%s: collision triangle count missing or degenerate (%r)"
                      % (identity_verdict, collision.get("triangles")))
    elif lod0_tris is None:
        col_reason = identity["reason"]
    elif collision_tris >= lod0_tris:
        probe.contradiction("stages.collision.triangles",
                            "collider is not simpler than the verified master")
        col_reason = ("lod0_identity=%s: collider (%s tris) is not simpler than the verified "
                      "master (%s tris)" % (identity_verdict, collision_tris, lod0_tris))
    else:
        col_score = 10
        col_reason = ("lod0_identity=%s: collider %s tris < verified master %s tris "
                      "(tier %s)" % (identity_verdict, collision_tris, lod0_tris,
                                     identity_tier or "none"))
    award("collision_mesh", col_score, 10, col_reason, probe)
    evidence["collision_mesh"]["lod0_identity"] = identity

    # 6. PBR Material Readiness (30 pts)
    probe = Probe(legacy_report)
    seg = _as_dict(_as_dict(stages.get("material_segmentation")).get("stats"))
    pbr = _as_dict(_as_dict(stages.get("pbr_materials")).get("stats"))
    face_counts = _as_dict(seg.get("face_counts"))
    material_count = _as_int(stats.get("material_count"), 0)
    face_total = _as_int(stats.get("face_count"), 0)
    mat_score = 0
    mat_notes = []
    if material_count is None:
        probe.absent("final_stats.material_count", "delivered material count missing")
        mat_notes.append("delivered material count missing or invalid (%r)" % (
            stats.get("material_count"),))
    elif material_count > 0:
        mat_score += 3
        mat_notes.append("%s material(s) on the delivered mesh" % material_count)
    else:
        probe.failure("final_stats.material_count", "no material on the delivered mesh")
        mat_notes.append("no material on the delivered mesh")
    classes = []
    class_note = "semantic classes not backed by per-class face counts"
    if seg.get("attempted") is True and isinstance(seg.get("classes"), list):
        candidates = []
        for cls in seg.get("classes"):
            if _as_text(cls) is None or cls in candidates:
                continue
            if _as_int(face_counts.get(cls), 1):
                candidates.append(cls)
        claimed_faces = sum(_as_int(face_counts.get(cls), 0) or 0 for cls in candidates)
        if candidates and face_total is not None and claimed_faces > face_total:
            probe.contradiction("stages.material_segmentation.stats.face_counts",
                                "class counts exceed the measured mesh")
            class_note = ("class face counts total %s, more than the %s face(s) measured "
                          "on the mesh; class credit withheld" % (claimed_faces, face_total))
        elif candidates and material_count is not None and len(candidates) > material_count:
            probe.contradiction("stages.material_segmentation.stats",
                                "more classes than materials on the mesh")
            class_note = ("%s evidenced class(es) but only %s material(s) on the mesh; "
                          "class credit withheld" % (len(candidates), material_count))
        else:
            classes = candidates
    else:
        if not seg:
            probe.absent("stages.material_segmentation.stats", "no segmentation evidence")
        elif seg.get("attempted") is not True:
            probe.failure("stages.material_segmentation.stats.attempted",
                          "segmentation was not attempted")
        else:
            probe.invalid("stages.material_segmentation.stats.classes", "classes not a list")
    if len(classes) >= 4:
        mat_score += 12
        mat_notes.append("four evidenced semantic classes")
    elif len(classes) == 3:
        mat_score += 9
        mat_notes.append("three evidenced semantic classes")
    elif len(classes) == 2:
        mat_score += 6
        mat_notes.append("two evidenced semantic classes")
    else:
        mat_notes.append(class_note)
    if ("paint" in classes and material_count is not None and material_count > 1
            and _as_int(face_counts.get("paint"), 1)):
        mat_score += 4
        mat_notes.append("paint class assigned")
    normal_ev = pbr.get("normal_map_evidence") or seg.get("normal_map_evidence") or {}
    normal_credit, normal_reason = _detail_map_credit(
        normal_ev, 5, 2, "normal", probe, "stages.pbr_materials.stats.normal_map_evidence")
    mat_score += normal_credit
    mat_notes.append(normal_reason)
    rough_ev = _as_dict(pbr.get("roughness_map_evidence"))
    rough_credit, rough_reason = _detail_map_credit(
        rough_ev, 4, 2, "roughness", probe,
        "stages.pbr_materials.stats.roughness_map_evidence")
    if classes and rough_credit and _as_text(rough_ev.get("provenance")) == "derived_from_albedo_luminance":
        rough_credit = 0
        rough_reason = ("derived roughness map is not applied to segmented class "
                        "materials, so it is not evidence about the shipped shading")
    mat_score += rough_credit
    mat_notes.append(rough_reason)
    metallic_clamped = _as_int(pbr.get("metallic_clamped"), 0)
    sanity_count = _as_int(pbr.get("materials_processed"), 1)
    if (pbr.get("sanity_verified") is True and material_count is not None
            and material_count > 0 and sanity_count is not None):
        mat_score += 2
        mat_notes.append("dielectric/metallic sanity verified on %s material(s)" % sanity_count)
    elif metallic_clamped and material_count is not None and material_count > 0:
        mat_score += 2
        mat_notes.append("dielectric/metallic sanity verified (metallic clamped)")
    mat_score = min(30, mat_score)
    award("materials", mat_score, 30, "; ".join(mat_notes), probe)

    # 7. Lightmap UV1 (5 pts)
    probe = Probe(legacy_report)
    lm = _as_dict(_as_dict(stages.get("lightmap_uvs")).get("stats"))
    lm_score = 0
    lm_created = _as_int(lm.get("uv1_created"), 1)
    lm_albedo = _as_text(lm.get("albedo_uv"))
    lm_coverage = _as_float(lm.get("uv1_coverage"), 0.0, 1.0)
    lm_packing = lm.get("packing")
    if lm_packing is not None and not isinstance(lm_packing, dict):
        probe.invalid("stages.lightmap_uvs.stats.packing", lm_packing)
        lm_vetoed, lm_veto_reason = True, "lightmap packing evidence is malformed (%r)" % (
            lm_packing,)
    else:
        lm_vetoed, lm_veto_reason = _lightmap_atlas_veto(lm_packing, probe)
    if lm_vetoed:
        recorded = lm.get("reasons")
        recorded = [row for row in recorded if isinstance(row, str)] \
            if isinstance(recorded, list) else []
        lm_reason = "%s: %s" % (lm_veto_reason, "; ".join(recorded) or "no reason recorded")
    elif lm_created is None:
        if lm.get("uv1_created") is None and "uv1_created" not in lm:
            probe.absent("stages.lightmap_uvs.stats", "no lightmap stage in the report")
        else:
            probe.failure("stages.lightmap_uvs.stats.uv1_created", "UV1 not created")
        lm_reason = "lightmap UV1 channel was not created (uv1_created=%r)" % (
            lm.get("uv1_created"),)
    elif lm_albedo is None or lm_coverage is None:
        if "uv1_coverage" not in lm:
            probe.absent("stages.lightmap_uvs.stats.uv1_coverage",
                         "coverage/albedo restore not measured")
        else:
            probe.invalid("stages.lightmap_uvs.stats.uv1_coverage", lm.get("uv1_coverage"))
        lm_reason = ("lightmap UV1 created but coverage/albedo restore is missing, "
                     "non-finite or impossible (coverage=%r, albedo_uv=%r)" % (
                         lm.get("uv1_coverage"), lm.get("albedo_uv")))
    else:
        if lm_coverage < LIGHTMAP_MIN_UV_COVERAGE:
            probe.failure("stages.lightmap_uvs.stats.uv1_coverage",
                          "coverage below the scoring floor")
            lm_reason = "lightmap UV covers only %.2f%% of UV space (minimum %.0f%%)" % (
                lm_coverage * 100.0, LIGHTMAP_MIN_UV_COVERAGE * 100.0)
        else:
            lm_score = 5
            lm_reason = ("lightmap UV created (%.1f%% UV coverage); albedo channel restored "
                         "to %s" % (lm_coverage * 100.0, lm_albedo))
    award("lightmap_uvs", lm_score, 5, lm_reason, probe)

    # 8. AO artifact (5 pts)
    probe = Probe(legacy_report)
    ao_score, ao_reason = _ao_credit(_as_dict(stages.get("ao_bake")).get("stats"), probe)
    if ao_score and lm_vetoed:
        ao_score = 0
        ao_reason = "the AO map was baked from an atlas the packing stage rejected: %s" % (
            lm_veto_reason,)
    elif ao_score and lm_score == 0:
        ao_score = 0
        ao_reason = ("the AO bake cannot be verified: no lightmap atlas earned the "
                     "lightmap points (%s)" % (lm_reason,))
    award("ao_artifact", ao_score, 5, ao_reason, probe)

    # 9. Category-Specific Readiness (bonus/penalty, not part of base 100)
    probe = Probe(legacy_report)
    cat_bonus = 0
    cat_analysis = _as_dict(_as_dict(stages.get("category_analysis")).get("analysis"))
    measured_counts = sum(
        1 for key, value in cat_analysis.items()
        if key != "needs_review" and isinstance(value, (int, float))
        and not isinstance(value, bool) and math.isfinite(float(value)))
    needs_review = cat_analysis.get("needs_review")
    if needs_review is False and measured_counts >= 1:
        cat_bonus = 5
        cat_reason = "needs_review=false backed by %s measured count(s)" % measured_counts
    elif needs_review is True:
        cat_bonus = -5
        cat_reason = "needs_review=true"
        probe.failure("stages.category_analysis.analysis.needs_review",
                      "category analysis flagged review")
    elif needs_review is False:
        cat_reason = "needs_review=false carries no supporting measurement"
        probe.absent("stages.category_analysis.analysis",
                     "no measured category count backs the flag")
    else:
        cat_reason = "no category analysis evidence (needs_review=%r)" % (needs_review,)
        probe.absent("stages.category_analysis.analysis", "no category analysis")
    breakdown["category_readiness"] = cat_bonus
    note("category_readiness", cat_bonus, 5, cat_reason)
    # A penalty is a measured negative result, a silence is not; the status has
    # to tell them apart even though both are non-positive.
    evidence["category_readiness"]["status"] = (
        MEASURED_ZERO if cat_bonus > 0 else
        (MEASURED_ZERO if cat_bonus < 0 else probe.status(0, 5)))
    evidence["category_readiness"]["observed"] = probe.events

    # Clamp to 100
    final_score = min(100, max(0, score + cat_bonus))
    rating = "AAA_GAME_READY" if final_score >= 90 else \
        "PRODUCTION_READY" if final_score >= 75 else "NEEDS_REVIEW"
    rating_note = None
    if final_score >= 90 and len(classes) < 3:
        rating = "PRODUCTION_READY"
        rating_note = "AAA requires semantic material classes; only %s evidenced" % len(classes)

    # Score-level warnings: report history, never a change to the points.
    recorded = _as_int(report.get("quality_score"), 0)
    if recorded is not None and recorded != final_score:
        warnings.append("report records quality_score=%s; re-scored %s under %s"
                        % (recorded, final_score, CONTRACT))
    recorded_policy = report.get("score_policy")
    if recorded_policy is not None and recorded_policy != CONTRACT:
        warnings.append("report records score_policy=%r, contract is %r"
                        % (recorded_policy, CONTRACT))
    if legacy_report:
        warnings.append("report predates nexora-score-evidence/2.0 (no score_policy/schema); "
                        "modern-only measurements are classified UNSUPPORTED_HISTORICAL")

    indeterminate = [name for name, row in evidence.items()
                     if row.get("status") in (MISSING_EVIDENCE, INVALID_EVIDENCE,
                                              CONTRADICTED, UNSUPPORTED_HISTORICAL)]
    # A missing measurement is a definite zero under the contract, not an
    # ambiguity in this scorer. Invalid, contradictory or era-unsupported
    # evidence is where the number itself stops being fully measured.
    ambiguous = [name for name, row in evidence.items()
                 if row.get("status") in (INVALID_EVIDENCE, CONTRADICTED,
                                          UNSUPPORTED_HISTORICAL)]
    return {
        "contract": CONTRACT,
        "total": final_score,
        "rating": rating,
        "rating_note": rating_note,
        "categories": evidence,
        "breakdown": breakdown,
        "final_stats": stats,
        "final_stats_provenance": provenance,
        "warnings": warnings,
        "indeterminate": indeterminate,
        "ambiguous": ambiguous,
        "fully_measured": not ambiguous,
    }


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def _print_human(result, path, sha256=None, quiet=False):
    print("report:   %s" % path)
    if sha256:
        print("sha256:   %s" % sha256)
    print("contract: %s" % result["contract"])
    print("final_stats source: %s" % result["final_stats_provenance"])
    print("")
    print("%-24s %8s %8s  %-22s %s" % ("category", "awarded", "max", "status", "reason"))
    for name, row in result["categories"].items():
        print("%-24s %8s %8s  %-22s %s" % (name, row["awarded"], row["maximum"],
                                           row["status"], row["reason"]))
    print("")
    print("TOTAL %s/100  %s" % (result["total"], result["rating"]))
    if result["rating_note"]:
        print("note: %s" % result["rating_note"])
    print("fully measured: %s" % ("yes" if result["fully_measured"] else "no"))
    if result["indeterminate"]:
        print("categories without measured evidence: %s" % ", ".join(result["indeterminate"]))
    if result["ambiguous"]:
        print("categories whose points are era-ambiguous: %s" % ", ".join(result["ambiguous"]))
    if not quiet:
        for warning in result["warnings"]:
            print("warning: %s" % warning)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Re-score a preserved Nexora processing report under %s." % CONTRACT)
    parser.add_argument("report", help="path to a processing_report.json")
    parser.add_argument("--final-stats", help="JSON file holding measured final_stats")
    parser.add_argument("--json", action="store_true", help="emit the full result as JSON")
    parser.add_argument("--quiet", action="store_true", help="suppress warnings")
    args = parser.parse_args(argv)

    import hashlib
    import os

    path = os.path.abspath(args.report)
    try:
        with open(path, "rb") as handle:
            raw = handle.read()
    except OSError as exc:
        sys.stderr.write("FATAL cannot read %s: %s\n" % (path, exc))
        return 2
    sha256 = hashlib.sha256(raw).hexdigest()
    try:
        report = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        sys.stderr.write("FATAL %s is not valid UTF-8 JSON: %s\n" % (path, exc))
        return 2
    if not isinstance(report, dict):
        sys.stderr.write("FATAL %s holds a %s, not a report object\n"
                         % (path, type(report).__name__))
        return 2
    override = None
    if args.final_stats:
        try:
            with open(os.path.abspath(args.final_stats), "r", encoding="utf-8") as handle:
                override = json.load(handle)
        except (OSError, ValueError) as exc:
            sys.stderr.write("FATAL cannot read final_stats: %s\n" % exc)
            return 2
    result = score_report(report, override, final_stats_override=override is not None)
    if args.json:
        result["input"] = path
        result["input_sha256"] = sha256
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        _print_human(result, path, sha256, args.quiet)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
