use crate::{blender::BlenderInfo, model3d_processing, project::ProjectState};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use thiserror::Error;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlenderProcessingConfig {
    pub blender_executable: PathBuf,
    pub script_path: PathBuf,
    pub timeout_seconds: u64,
}

pub fn resolve_blender_executable(
    configured: Option<&Path>,
) -> Result<PathBuf, BlenderAdapterError> {
    let info = crate::blender::find_and_validate_blender(configured);
    if let Some(path_str) = info.executable_path {
        let p = PathBuf::from(path_str);
        if p.exists() {
            return Ok(p);
        }
    }
    Err(BlenderAdapterError::NotFound(info.error.unwrap_or_else(
        || "Blender executable could not be found".into(),
    )))
}

pub fn resolve_script_path(configured: Option<&Path>) -> Result<PathBuf, BlenderAdapterError> {
    if let Some(p) = configured
        && p.is_absolute()
        && p.exists()
    {
        return Ok(p.to_path_buf());
    }
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_mesh_processor.py"),
        PathBuf::from("blender/nexora_mesh_processor.py"),
        PathBuf::from("../src-tauri/blender/nexora_mesh_processor.py"),
        PathBuf::from("../blender/nexora_mesh_processor.py"),
        PathBuf::from("../../src-tauri/blender/nexora_mesh_processor.py"),
        PathBuf::from("../../blender/nexora_mesh_processor.py"),
    ];
    if let Ok(current) = std::env::current_dir() {
        for candidate in &candidates {
            let full = current.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in &candidates {
            let full = parent.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
        // Installed layout: the script is bundled as a Tauri resource at
        // <exe_dir>/blender/nexora_mesh_processor.py. The relative
        // candidates above already cover "blender/nexora_mesh_processor.py"
        // under exe_dir, but try an explicit resources layout too.
        let resource = parent
            .join("resources")
            .join("blender")
            .join("nexora_mesh_processor.py");
        if resource.exists() {
            return Ok(resource);
        }
    }
    for candidate in &candidates {
        if candidate.exists() {
            return Ok(candidate.clone());
        }
    }
    Err(BlenderAdapterError::NotFound(
        "Blender script nexora_mesh_processor.py not found".into(),
    ))
}

impl Default for BlenderProcessingConfig {
    fn default() -> Self {
        let blender_executable = resolve_blender_executable(None).unwrap_or_else(|_| {
            PathBuf::from(r"C:\Program Files\Blender Foundation\Blender 5.2\blender.exe")
        });
        let script_path = resolve_script_path(None)
            .unwrap_or_else(|_| PathBuf::from("src-tauri/blender/nexora_mesh_processor.py"));
        Self {
            blender_executable,
            script_path,
            timeout_seconds: 3600,
        }
    }
}

pub struct BlenderAdapter {
    config: BlenderProcessingConfig,
}
/// Second witness for a processing run, independent of the process exit code.
///
/// A run is only a success when its own report says so *and* the master it
/// claims to have produced exists and is not empty. The processor used to exit
/// 0 for a run whose report said FAILED, so neither signal can be trusted on
/// its own; this function is used by `process_model`, and tested directly.
/// The smallest contradiction check the parent can make about a report's own
/// normalization evidence: a success claim whose placement block says the
/// world-space error exceeded the tolerance, or that the mesh geometry changed,
/// is not a success claim this process may act on.
fn placement_report_problem(report: &serde_json::Value) -> Option<String> {
    let placement = &report["stages"]["normalization"]["details"]["placement"];
    if !placement.is_object() {
        return Some("the run reported success without placement evidence".into());
    }
    if placement["geometry_unchanged"].as_bool() != Some(true) {
        return Some(
            "the run reported success but normalization changed the mesh geometry".into(),
        );
    }
    let tolerance = placement["tolerance"].as_f64();
    let worst = placement["max_error"].as_f64();
    let (tolerance, worst) = match (tolerance, worst) {
        (Some(tolerance), Some(worst)) => (tolerance, worst),
        _ => return Some("placement evidence is not numeric".into()),
    };
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Some(format!("placement tolerance is not usable ({tolerance})"));
    }
    if !worst.is_finite() || worst > tolerance {
        return Some(format!(
            "placement error {worst} exceeds the {tolerance} tolerance"
        ));
    }
    match placement["objects_failed"].as_u64() {
        Some(0) => {}
        Some(failed) => {
            return Some(format!(
                "placement verification failed for {failed} object(s)"
            ))
        }
        None => {
            return Some("placement evidence does not state how many objects failed".into())
        }
    }
    let checked = placement["objects_checked"].as_u64().unwrap_or(0);
    let verified = placement["objects_verified"]
        .as_array()
        .map(|rows| rows.len())
        .unwrap_or(0) as u64;
    if checked == 0 || verified != checked {
        return Some(format!(
            "placement evidence verifies {verified} of {checked} object(s)"
        ));
    }
    // The summary must not be believed against its own rows: each checked object
    // needs exactly one row, and the rows must agree with the verified set.
    let rows = match placement["per_object"].as_array() {
        Some(rows) if rows.len() as u64 == checked => rows,
        Some(rows) => {
            return Some(format!(
                "placement evidence has {} per-object rows for {checked} checked object(s)",
                rows.len()
            ))
        }
        None => return Some("placement evidence carries no per-object rows".into()),
    };
    let mut names: Vec<&str> = Vec::new();
    let mut passed_rows = 0u64;
    for row in rows {
        let name = match row["object"].as_str() {
            Some(name) if !name.is_empty() => name,
            _ => return Some("placement evidence has a malformed per-object row".into()),
        };
        match row["passed"].as_bool() {
            Some(true) => passed_rows += 1,
            Some(false) => {}
            None => return Some("placement evidence has a malformed per-object row".into()),
        }
        names.push(name);
    }
    names.sort_unstable();
    names.dedup();
    if names.len() as u64 != checked {
        return Some("placement evidence has duplicate per-object identities".into());
    }
    if placement["objects_passed"].as_u64() != Some(passed_rows) {
        return Some(format!(
            "placement rows count {passed_rows} pass(es), the summary disagrees"
        ));
    }
    None
}

/// Fail-closed check of the per-object processing evidence (R-01).
///
/// The Python gate refuses to publish a run whose stage failure arrays are
/// non-empty, whose counters do not account for every expected object, or whose
/// stages disagree about how many objects the run had. This mirrors those rules
/// independently: a report that found its way past the Python gate still cannot
/// be acted on as a success here.
fn stage_failure_problem(report: &serde_json::Value) -> Option<String> {
    let stages = &report["stages"];
    let counts = [
        ("import", stages["import"]["stats"]["object_count"].as_u64()),
        ("analyze", stages["analyze"]["analysis"]["objects_after"].as_u64()),
        (
            "normalization",
            stages["normalization"]["details"]["objects"].as_u64(),
        ),
    ];
    let mut expected: Option<u64> = None;
    for (name, value) in counts.iter() {
        match value {
            Some(value) if *value > 0 => match expected {
                Some(previous) if previous != *value => {
                    return Some(format!(
                        "the stages disagree about the mesh object count: {previous} and {value} ({name})"
                    ))
                }
                Some(_) => {}
                None => expected = Some(*value),
            },
            _ => {
                return Some(format!(
                    "the run reported success without a mesh object count from the {name} stage"
                ))
            }
        }
    }
    let expected = expected?;
    for (stage, fields) in [
        ("clean", &["isolation_failures", "cross_object_mutations"][..]),
        (
            "repair",
            &[
                "isolation_failures",
                "transform_apply_failures",
                "cross_object_mutations",
                "operator_failures",
            ][..],
        ),
    ] {
        let stats = &stages[stage]["stats"];
        if !stats.is_object() {
            return Some(format!(
                "the run reported success without {stage} stage stats"
            ));
        }
        for field in fields {
            match stats[*field].as_array() {
                Some(rows) if rows.is_empty() => {}
                Some(rows) => {
                    return Some(format!(
                        "the {stage} stage recorded {} {field} while the run reported success",
                        rows.len()
                    ))
                }
                None => return Some(format!("the {stage} stage did not record {field}")),
            }
        }
    }
    match stages["clean"]["stats"]["objects_cleaned"].as_u64() {
        Some(cleaned) if cleaned == expected => {}
        Some(cleaned) => {
            return Some(format!(
                "the clean stage processed {cleaned} of {expected} mesh object(s)"
            ))
        }
        None => return Some("the clean stage did not record objects_cleaned".into()),
    }
    let repair = &stages["repair"]["stats"];
    let transforms = repair["transforms_applied"].as_u64();
    let normals = repair["normals_recalculated"].as_u64();
    let skipped = repair["transforms_skipped_multi_user"]
        .as_array()
        .map(|rows| rows.len() as u64);
    match (
        transforms,
        normals,
        skipped,
        repair["object_count"].as_u64(),
    ) {
        (Some(transforms), Some(normals), Some(skipped), Some(count)) => {
            if count != expected {
                return Some(format!(
                    "the repair stage counted {count} of {expected} mesh object(s)"
                ));
            }
            if normals != expected {
                return Some(format!(
                    "the repair stage re-normalled {normals} of {expected} mesh object(s)"
                ));
            }
            if transforms + skipped != expected {
                return Some(format!(
                    "the repair stage accounted for {} of {expected} mesh object(s): {transforms} transformed and {skipped} documented shared-datablock skip(s)",
                    transforms + skipped
                ));
            }
        }
        _ => {
            return Some(
                "the repair stage did not record its per-object counters".into(),
            )
        }
    }
    None
}

fn processing_report_problem(
    report: &serde_json::Value,
    master_bytes: Option<u64>,
) -> Option<String> {
    let status = report["final_status"].as_str().unwrap_or("UNKNOWN");
    if status != "READY_FOR_REVIEW" {
        let detail = report["errors"]
            .as_array()
            .and_then(|errors| errors.iter().find_map(|value| value.as_str()))
            .map(|value| value.to_string())
            .unwrap_or_else(|| format!("the processing report says {status}"));
        return Some(detail);
    }
    match master_bytes {
        None => Some("the run reported success but produced no clean_master.glb".into()),
        Some(0) => Some("the run reported success but clean_master.glb is empty".into()),
        Some(_) => placement_report_problem(report)
            .or_else(|| stage_failure_problem(report)),
    }
}

const RUN_MANIFEST_SCHEMA: &str = "nexora-run-manifest/1.0";
const RUN_ATTESTATION_SCHEMA: &str = "nexora-run-attestation/1.0";
const MANIFEST_FILENAME: &str = "run_manifest.json";
const ATTESTATION_FILENAME: &str = "run_attestation.json";
const REQUIRED_ARTIFACTS: [(&str, &str); 4] = [
    ("master", "clean_master.glb"),
    ("lod1", "vehicle_lod1.glb"),
    ("lod2", "vehicle_lod2.glb"),
    ("collider", "clean_collider.glb"),
];
const KNOWN_ARTIFACT_ROLES: [&str; 5] = ["master", "lod1", "lod2", "collider", "ao"];

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sha256_file(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
}

/// Canonical digest of an artifact set: sorted keys, no padding, exactly what
/// the Python publisher writes. Recomputed from the manifest's rows, never
/// taken from the attestation's own claim.
fn artifact_root_digest(artifacts: &[serde_json::Value]) -> String {
    let rows: Vec<serde_json::Value> = artifacts
        .iter()
        .map(|artifact| {
            serde_json::json!({
                "bytes": artifact["bytes"],
                "path": artifact["path"],
                "sha256": artifact["sha256"],
            })
        })
        .collect();
    sha256_hex(&serde_json::to_vec(&rows).unwrap())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Resolve an artifact name to a file that is a direct child of the run
/// directory. Absolute paths, `..`, nested paths, symlinks and anything that
/// canonicalises outside the run directory are refused rather than read.
fn artifact_path(root: &Path, name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if name.is_empty() || candidate.is_absolute() {
        return None;
    }
    if !candidate
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return None;
    }
    let joined = root.join(candidate);
    if joined.is_symlink() || !joined.is_file() {
        return None;
    }
    let canonical_root = root.canonicalize().ok()?;
    let canonical = joined.canonicalize().ok()?;
    if canonical.parent() != Some(canonical_root.as_path()) {
        return None;
    }
    Some(canonical)
}

fn evidence_true(container: &serde_json::Value, key: &str) -> bool {
    container.get(key).and_then(|value| value.as_bool()) == Some(true)
}

fn evidence_number(container: &serde_json::Value, key: &str) -> Option<f64> {
    container.get(key).and_then(|value| value.as_f64())
}

fn evidence_empty(container: &serde_json::Value, key: &str) -> bool {
    match container.get(key) {
        None => true,
        Some(serde_json::Value::Array(rows)) => rows.is_empty(),
        Some(serde_json::Value::Null) => true,
        _ => false,
    }
}

/// The evidence Python checks before publication, checked again here.
///
/// These are the atlas, topology and delivered-geometry claims the phase added.
/// They live in Rust as well as Python because the consumer gate must not be
/// weaker than the producer's own verdict: a report that Python would refuse
/// must not deploy because Rust only read its LOD block.
/// The AO bake must be reproducible from what the report records.
///
/// Presence and binding are checked here rather than a recomputed configuration
/// digest: Python canonicalises the record and proves its digest, while Rust
/// proves that every binding the digest stands for actually points at the
/// delivered run, master, topology and image. Python float formatting is not
/// reproduced byte-for-byte in Rust, so a recomputation here would be a
/// different function, not the same check.
/// The 1.5 contract also requires the measured LOD visual gate.
///
/// Rust cannot render, so it does not re-measure: it proves the record is
/// complete, that it names every camera and both levels, that its sources are
/// the delivered files, and that its own verdict is a pass. A record that
/// claims a pass while carrying a camera below the floor is refused here, so a
/// good average cannot hide a failed view on the way to a deploy.
fn lod_visual_problem(report: &serde_json::Value) -> Option<String> {
    let Some(visual) = report
        .get("stages")
        .and_then(|value| value.get("lod_visual"))
        .and_then(|value| value.get("stats"))
        .filter(|value| value.is_object())
    else {
        return Some(
            "the run carries no LOD visual-gate evidence, so LOD visual acceptance is unproven"
                .into(),
        );
    };
    if visual["schema"].as_str() != Some("nexora-lod-visual/1.0") {
        return Some(format!("unsupported LOD visual schema {:?}", visual["schema"]));
    }
    if visual["rig_version"].as_str() != Some("nexora-lod-visual-rig/1.0") {
        return Some("unsupported LOD visual rig".into());
    }
    if visual["threshold_profile"].as_str() != Some("nexora-lod-visual-thresholds/1.0") {
        return Some("unsupported LOD visual threshold profile".into());
    }
    if visual["render"]["resolution"].as_u64() != Some(512) {
        return Some("the LOD renders were not produced at the rig resolution".into());
    }
    let views_recorded = visual["render"]["views"].as_array().cloned().unwrap_or_default();
    if views_recorded.len() != 9 {
        return Some("the LOD visual gate did not render the full camera set".into());
    }
    for name in ["clean_master.glb", "vehicle_lod1.glb", "vehicle_lod2.glb"] {
        let recorded = &visual["sources"][name]["sha256"];
        let delivered = &report["deliverables"]["state"][name]["sha256"];
        if !recorded.as_str().map(is_sha256_hex).unwrap_or(false) {
            return Some(format!("the LOD visual evidence names no digest for {name}"));
        }
        if recorded != delivered {
            return Some(format!(
                "{name} was rendered from a different file than the one that ships"
            ));
        }
    }
    let scored = [
        "front",
        "rear",
        "left",
        "right",
        "top",
        "three_quarter_front",
        "three_quarter_rear",
    ];
    for level in ["lod1", "lod2"] {
        let block = &visual["levels"][level];
        let views = block["views"].as_object();
        let Some(views) = views else {
            return Some(format!("{level} has no measurement for the full camera set"));
        };
        if views.len() != 9 {
            return Some(format!("{level} has no measurement for the full camera set"));
        }
        for view in scored {
            let row = views.get(view);
            let Some(row) = row else {
                return Some(format!("{level} has no measurement for {view}"));
            };
            for key in ["iou", "ssim", "lost_fraction"] {
                match row[key].as_f64() {
                    Some(value) if (0.0..=1.0).contains(&value) => {}
                    _ => return Some(format!("{level}.{view}.{key} is not a usable measurement")),
                }
            }
            match row["boundary_p95"].as_f64() {
                Some(value) if value >= 0.0 => {}
                _ => return Some(format!("{level}.{view}.boundary_p95 is not usable")),
            }
            for key in ["lost_components", "new_holes"] {
                if row[key].as_u64() != Some(0) {
                    return Some(format!("{level}.{view} lost structure ({key})"));
                }
            }
            if row["iou"].as_f64().unwrap_or(0.0) < 0.9990 {
                return Some(format!(
                    "{level} has a camera below the silhouette floor ({view})"
                ));
            }
        }
        if block["result"].as_str() != Some("PASS") {
            return Some(format!(
                "{level} did not pass the LOD visual gate ({:?})",
                block["result"]
            ));
        }
    }
    if visual["result"].as_str() != Some("PASS") {
        return Some(format!(
            "the LOD visual gate result is {:?}, not PASS",
            visual["result"]
        ));
    }
    if visual["diagnostics"]["inside_published_run"].as_bool() != Some(false) {
        return Some(
            "the LOD visual gate does not record that its diagnostics live outside the run"
                .into(),
        );
    }
    if visual["diagnostics"]["images"]
        .as_object()
        .map(|rows| rows.len())
        .unwrap_or(0)
        < 9
    {
        return Some("the LOD visual gate records no diagnostic image digests".into());
    }
    None
}

fn ao_provenance_problem(report: &serde_json::Value) -> Option<String> {
    let stages = report.get("stages");
    let ao = stages
        .and_then(|value| value.get("ao_bake"))
        .and_then(|value| value.get("stats"));
    let required = report["deliverables"]["ao_required"].as_bool() == Some(true);
    let baked = ao
        .and_then(|value| value.get("baked"))
        .and_then(|value| value.as_bool())
        == Some(true);
    if !required && !baked {
        return None;
    }
    let Some(config) = ao
        .and_then(|value| value.get("configuration"))
        .filter(|value| value.is_object())
    else {
        return Some(
            "the AO bake records no configuration provenance, so its result cannot be reproduced"
                .into(),
        );
    };
    if config["schema"].as_str() != Some("nexora-ao-config/1.0") {
        return Some(format!(
            "unsupported AO configuration schema {:?}",
            config["schema"]
        ));
    }
    if !config["configuration_digest"]
        .as_str()
        .map(is_sha256_hex)
        .unwrap_or(false)
        && !ao
            .and_then(|value| value.get("configuration_digest"))
            .and_then(|value| value.as_str())
            .map(is_sha256_hex)
            .unwrap_or(false)
    {
        return Some("the AO configuration is not bound to a digest".into());
    }
    if config["run_id"].as_str() != report["run"]["run_id"].as_str() {
        return Some("the AO configuration belongs to a different run".into());
    }
    let master = &report["deliverables"]["state"]["clean_master.glb"];
    if config["geometry"]["master_sha256"].as_str().unwrap_or("").is_empty() {
        return Some("the AO configuration names no master digest".into());
    }
    if config["geometry"]["master_sha256"] != master["sha256"] {
        return Some(
            "the AO configuration was baked against a different clean_master.glb".into(),
        );
    }
    if config["geometry"]["master_bytes"] != master["bytes"] {
        return Some("the AO configuration records a different master size".into());
    }
    let export_digest = stages
        .and_then(|value| value.get("final_topology"))
        .and_then(|value| value.get("at_export"))
        .and_then(|value| value.get("digest"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    match config["geometry"]["topology_digest"].as_str() {
        Some(digest) if digest == export_digest => {}
        Some(_) => {
            return Some(
                "the AO configuration was baked on a different topology than the export".into(),
            )
        }
        None => return Some("the AO configuration names no topology identity".into()),
    }
    if config["geometry"]["source"].as_str() != Some("exported_glb") {
        return Some("the AO bake did not run against the exported file".into());
    }
    let included = config["geometry"]["objects_included"].as_array();
    let Some(included) = included.filter(|rows| !rows.is_empty()) else {
        return Some("the AO configuration names no baked objects".into());
    };
    if config["geometry"]["objects_included_count"].as_u64() != Some(included.len() as u64) {
        return Some("the AO configuration object count does not match its list".into());
    }
    if !config["geometry"]["objects_excluded"].is_array() {
        return Some("the AO configuration does not state its exclusions".into());
    }
    if config["uv"]["channel"].as_str().unwrap_or("").is_empty() {
        return Some("the AO configuration names no bake channel".into());
    }
    if config["uv"]["verified"].as_bool() != Some(true) {
        return Some("the AO bake did not verify its channel".into());
    }
    if config["sampling"]["samples"].as_u64().unwrap_or(0) == 0 {
        return Some("the AO configuration records no sample count".into());
    }
    match config["ao"]["distance"].as_f64() {
        Some(value) if value > 0.0 => {}
        _ => {
            return Some(
                "the AO configuration records no usable ambient-occlusion distance".into(),
            )
        }
    }
    if config["ao"]["margin"].as_f64().unwrap_or(-1.0) < 0.0 {
        return Some("the AO configuration records no usable margin".into());
    }
    if config["ao"]["margin_type"].as_str().unwrap_or("").is_empty() {
        return Some("the AO configuration records no margin type".into());
    }
    match config["ao"]["factor"].as_f64() {
        Some(value) if value > 0.0 && value <= 1.0 => {}
        _ => return Some("the AO configuration records no usable AO factor".into()),
    }
    if config["engine"]["render_engine"].as_str() != Some("CYCLES") {
        return Some("the AO configuration does not record the Cycles engine".into());
    }
    match config["engine"]["device"].as_str() {
        Some("CPU") | Some("GPU") => {}
        _ => return Some("the AO configuration records no bake device".into()),
    }
    if config["image"]["width"].as_u64().unwrap_or(0) < 64
        || config["image"]["height"].as_u64().unwrap_or(0) < 64
    {
        return Some("the AO configuration records no usable resolution".into());
    }
    if config["image"]["color_space"].as_str().unwrap_or("").is_empty() {
        return Some("the AO configuration records no colour space".into());
    }
    if config["ordering"]["baked_after_uv1_gate"].as_bool() != Some(true) {
        return Some("the AO configuration does not record that it ran after the UV1 gate".into());
    }
    if config["execution"]["used_exported_glb"].as_bool() != Some(true) {
        return Some("the AO configuration does not record the exported GLB as its input".into());
    }
    for key in ["started_at", "finished_at"] {
        if config["execution"][key].as_str().unwrap_or("").is_empty() {
            return Some(format!("the AO configuration records no {key} time"));
        }
    }
    if config["execution"]["seconds"].as_f64().unwrap_or(-1.0) < 0.0 {
        return Some("the AO configuration records no duration".into());
    }
    let delivered = report["deliverables"]["state"]["ao.png"]["sha256"]
        .as_str()
        .unwrap_or("");
    match config["output"]["image_sha256"].as_str() {
        Some(digest) if digest == delivered => {}
        Some(_) => {
            return Some("the AO configuration describes a different image than ao.png".into())
        }
        None => return Some("the AO configuration names no output digest".into()),
    }
    None
}

/// The lightmap packing block's own claims, checked in isolation.
///
/// Split out from the report walk so the packing contract can be tested
/// directly: Stage 6 shipped a producer whose single-object block omitted
/// `object_count`, `instances` and `faces`, and nothing failed. The counts must
/// now be present, integral, and consistent with each other - the per-object
/// rows account for every instance, and the loop count covers at least three
/// loops per face.
fn packing_evidence_problem(packing: &serde_json::Value) -> Option<String> {
    if !evidence_true(packing, "accepted") {
        return Some("the lightmap packing gate is not accepted".into());
    }
    if !evidence_empty(packing, "reasons") {
        return Some("the lightmap packing stage recorded failures".into());
    }
    let padding = evidence_number(packing, "padding_texels").unwrap_or(0.0);
    if padding < 2.0 {
        return Some(format!(
            "the packing stage requested a {padding}-texel gutter, below the 2.0 floor"
        ));
    }
    let gap = evidence_number(packing, "min_gap_at_least_texels")
        .or_else(|| evidence_number(packing, "min_gap_texels"));
    match gap {
        Some(value) if value >= 2.0 => {}
        Some(value) => {
            return Some(format!(
                "the packing gutter {value} is below the 2.0-texel floor"
            ))
        }
        None => return Some("the packing stage reports no gutter measurement".into()),
    }
    match evidence_number(packing, "overlap_texels") {
        Some(value) if value == 0.0 => {}
        Some(value) if value < 0.0 => {
            return Some(format!("the packing stage reports a negative overlap ({value})"))
        }
        Some(value) => {
            return Some(format!("the lightmap atlas reports overlap ({value} texels)"))
        }
        None => return Some("the packing stage reports no overlap measurement".into()),
    }
    let mut counts = [0u64; 5];
    for (index, (key, label)) in [
        ("island_count", "islands"),
        ("object_count", "objects"),
        ("instances", "instances"),
        ("faces", "faces"),
        ("loops", "loops"),
    ]
    .into_iter()
    .enumerate()
    {
        match packing.get(key).and_then(|value| value.as_u64()) {
            Some(0) | None => {
                return Some(format!("the lightmap atlas reports no {label}"));
            }
            Some(value) => counts[index] = value,
        }
    }
    let (objects, instances, faces, loops) = (counts[1], counts[2], counts[3], counts[4]);
    if objects > instances {
        return Some(format!(
            "the packing block claims {objects} packed object(s) of {instances} instance(s)"
        ));
    }
    if loops < faces.saturating_mul(3) {
        return Some(format!(
            "the packing block claims {loops} loop(s) for {faces} face(s), fewer than \
             three loops per face"
        ));
    }
    match packing.get("strategy").and_then(|value| value.as_str()) {
        Some("global_shelf") | Some("per_object") => {}
        other => {
            return Some(format!(
                "the packing block names strategy {other:?}, not one of global_shelf, per_object"
            ))
        }
    }
    match packing.get("objects").and_then(|value| value.as_array()) {
        Some(rows) if rows.len() as u64 == instances => {}
        Some(rows) => {
            return Some(format!(
                "the packing block lists {} object row(s) for {instances} instance(s)",
                rows.len()
            ))
        }
        None => {
            return Some("the packing block does not enumerate the objects it packed".into())
        }
    }
    None
}

fn report_geometry_evidence_problem(report: &serde_json::Value) -> Option<String> {
    let status = report.get("final_status").and_then(|value| value.as_str()).unwrap_or("");
    if status != "READY_FOR_REVIEW" {
        return Some(format!("the report does not claim a publishable status ({status:?})"));
    }
    if report.get("exit").and_then(|value| value.get("code")).and_then(|v| v.as_u64()) != Some(0) {
        return Some("the report records a nonzero exit code".into());
    }
    if !evidence_empty(report.get("exit").unwrap_or(&serde_json::Value::Null), "reasons") {
        return Some("the report records exit reasons while claiming success".into());
    }
    let stages = report.get("stages");
    let Some(packing) = stages
        .and_then(|value| value.get("lightmap_uvs"))
        .and_then(|value| value.get("stats"))
        .and_then(|value| value.get("packing"))
    else {
        return Some("the report carries no lightmap packing evidence".into());
    };
    if let Some(problem) = packing_evidence_problem(packing) {
        return Some(problem);
    }

    let ao_required = report["deliverables"]["ao_required"].as_bool() == Some(true);
    let baked = stages
        .and_then(|value| value.get("ao_bake"))
        .and_then(|value| value.get("stats"))
        .and_then(|value| value.get("baked"))
        .and_then(|value| value.as_bool())
        == Some(true);
    if ao_required && !baked {
        return Some("the run requires an AO artifact but records no bake".into());
    }
    if baked {
        // The registered ao.png must be the bytes the bake wrote, not merely an
        // artifact of the right name: the AO hash is the only link between the
        // bake and the file a consumer loads.
        let saved = stages
            .and_then(|value| value.get("ao_bake"))
            .and_then(|value| value.get("stats"))
            .and_then(|value| value.get("saved_sha256"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let registered = report["deliverables"]["state"]["ao.png"]["sha256"]
            .as_str()
            .unwrap_or("");
        if !is_sha256_hex(saved) {
            return Some("the AO bake records no digest for the file it wrote".into());
        }
        if saved != registered {
            return Some("the registered ao.png is not the file the bake wrote".into());
        }
    }

    let Some(shipped) = stages
        .and_then(|value| value.get("shipped_lightmap"))
        .and_then(|value| value.get("evidence"))
    else {
        return Some("the shipped atlas was never measured".into());
    };
    if !evidence_true(shipped, "measured") || !evidence_true(shipped, "accepted") {
        return Some("the shipped atlas was not measured and accepted".into());
    }
    if !evidence_empty(shipped, "reasons") {
        return Some("the shipped atlas recorded failures".into());
    }
    let shipped_digest = shipped.get("sha256").and_then(|value| value.as_str()).unwrap_or("");
    if !is_sha256_hex(shipped_digest) {
        return Some("the shipped atlas is not bound to a file digest".into());
    }
    if shipped.get("bytes").and_then(|value| value.as_u64()).unwrap_or(0) == 0 {
        return Some("the shipped atlas reports no file size".into());
    }
    let shipped_gap = evidence_number(shipped, "min_gap_at_least_texels")
        .or_else(|| evidence_number(shipped, "min_gap_texels"));
    match shipped_gap {
        Some(value) if value >= 2.0 => {}
        Some(value) => {
            return Some(format!(
                "the shipped atlas gutter {value} is below the 2.0-texel floor"
            ))
        }
        None => return Some("the shipped atlas reports no gutter measurement".into()),
    }
    match evidence_number(shipped, "overlap_texels") {
        Some(value) if value == 0.0 => {}
        Some(value) if value < 0.0 => {
            return Some(format!("the shipped atlas reports a negative overlap ({value})"))
        }
        Some(value) => {
            return Some(format!("the shipped atlas reports overlap ({value} texels)"))
        }
        None => return Some("the shipped atlas reports no overlap measurement".into()),
    }
    if shipped.get("channel").and_then(|value| value.as_str()).unwrap_or("").is_empty() {
        return Some("the shipped atlas names no UV channel".into());
    }

    let topology = stages.and_then(|value| value.get("final_topology"));
    let packed_digest = topology
        .and_then(|value| value.get("packed"))
        .and_then(|value| value.get("digest"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let export_digest = topology
        .and_then(|value| value.get("at_export"))
        .and_then(|value| value.get("digest"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if !is_sha256_hex(packed_digest) || !is_sha256_hex(export_digest) {
        return Some("the run records no topology identity for the atlas".into());
    }
    if packed_digest != export_digest {
        return Some("the mesh topology changed after the lightmap atlas was packed".into());
    }
    if topology.and_then(|value| value.get("unchanged")).and_then(|v| v.as_bool()) != Some(true) {
        return Some("the report does not record that the topology survived export".into());
    }
    let ordering_digest = stages
        .and_then(|value| value.get("ao_bake"))
        .and_then(|value| value.get("stats"))
        .and_then(|value| value.get("ordering"))
        .and_then(|value| value.get("topology_digest"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if baked && ordering_digest != export_digest {
        return Some(
            "the AO bake is bound to a different topology than the exported mesh".into(),
        );
    }

    let delivered = report.get("delivered_geometry");
    if !evidence_empty(delivered.unwrap_or(&serde_json::Value::Null), "problems") {
        return Some("the delivered-geometry measurement recorded problems".into());
    }
    for name in [
        "clean_master.glb",
        "vehicle_lod1.glb",
        "vehicle_lod2.glb",
        "clean_collider.glb",
    ] {
        let Some(measured) = delivered
            .and_then(|value| value.get("artifacts"))
            .and_then(|value| value.get(name))
        else {
            return Some(format!("no delivered degeneracy measurement for {name}"));
        };
        if let Some(problem) = delivered_artifact_problem(name, measured) {
            return Some(problem);
        }
    }

    let required = report["deliverables"]["required"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.as_str())
                .collect::<Vec<&str>>()
        })
        .unwrap_or_default();
    let expected = [
        "clean_master.glb",
        "vehicle_lod1.glb",
        "vehicle_lod2.glb",
        "clean_collider.glb",
    ];
    if required != expected {
        return Some("the report's required-deliverable set is not the production set".into());
    }

    // Per-level repair evidence: a level that still holds slivers past the
    // threshold, or whose area removal is not tiny, is not a cleaned LOD.
    if let Some(levels) = stages
        .and_then(|value| value.get("lod_generation"))
        .and_then(|value| value.get("stats"))
        .and_then(|value| value.get("lod_cleanup"))
        .and_then(|value| value.get("levels"))
    {
        for level in ["lod1", "lod2"] {
            let Some(row) = levels.get(level) else {
                return Some(format!("{level} carries no repair evidence"));
            };
            // Absence is a problem, not a zero: Python refuses a level that does
            // not report how many degenerate faces survived the repair.
            let Some(remaining) = row.get("faces_remaining").and_then(|value| value.as_u64())
            else {
                return Some(format!("{level} reports no remaining degenerate-face count"));
            };
            if remaining > 0 {
                return Some(format!("{level} still holds degenerate faces after repair"));
            }
            let removed = row
                .get("area_removed_fraction")
                .and_then(|value| value.as_f64())
                .unwrap_or(1.0);
            if removed > 1e-5 {
                return Some(format!(
                    "{level} removed {removed} of its area while cleaning slivers"
                ));
            }
        }
    }
    None
}

/// The shared Python/Rust evidence contract this verifier implements.
///
/// Its identifier names a requirement set, not a build: Stage 7 made fields
/// mandatory and added cross-checks, so a report that verified under 1.x can
/// fail under 2.0 and the major version had to move.
const EVIDENCE_CONTRACT: &str = "nexora-report-evidence/2.0";

/// What a processor series must supply for that contract.
#[derive(Debug)]
struct EvidenceSpec {
    report_schemas: &'static [&'static str],
    records_contract: bool,
    ao_provenance: bool,
    lod_visual: bool,
}

/// The series this verifier reads, mirroring `EVIDENCE_SPEC` in
/// `nexora_evidence.py`. A series is added here only once its requirements are
/// implemented and tested, and a parity fixture pins each series' verdict.
fn evidence_spec(series: (u64, u64)) -> Option<EvidenceSpec> {
    match series {
        (1, 4) => Some(EvidenceSpec {
            report_schemas: &["nexora-producer-report/1.2.0"],
            records_contract: false,
            ao_provenance: false,
            lod_visual: false,
        }),
        (1, 5) => Some(EvidenceSpec {
            report_schemas: &["nexora-producer-report/1.2.0"],
            records_contract: false,
            ao_provenance: true,
            lod_visual: true,
        }),
        (1, 6) => Some(EvidenceSpec {
            report_schemas: &["nexora-producer-report/1.3.0"],
            records_contract: true,
            ao_provenance: true,
            lod_visual: true,
        }),
        _ => None,
    }
}

/// Parse `nexora-mesh-processor/<major>.<minor>.<patch>`.
///
/// The evidence contract is versioned by the producer, not by a string
/// comparison against one build: 1.4.x is read by this verifier, anything older
/// is a legacy run whose evidence it does not claim to understand, and anything
/// newer is refused rather than guessed at.
fn processor_version(value: &str) -> Option<(u64, u64, u64)> {
    let rest = value.strip_prefix("nexora-mesh-processor/")?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

/// The producer's own evidence must agree with the publication it claims.
///
/// Three findings closed in this phase are enforced here as well as in Python,
/// because a report is data a consumer reads, not a promise: an AO artifact
/// that claims a bake without a verified exported atlas, a LOD that ships with
/// sub-threshold triangles or that was never verified from its own bytes, and
/// triangle counts that do not reconcile with Blender's tessellation.
///
/// A report written by the current processor must carry that evidence. An older
/// report is not retroactively failed for lacking it, but if it carries the
/// evidence the evidence is checked rather than believed.
/// Resolve the series and check the identifiers that name it.
///
/// Three identifiers with three jobs: `pipeline.processor` names the build,
/// `schema.producer_report` names the document, `schema.report_evidence` names
/// the requirement set both verifiers implement. They must agree, and a report
/// from an older producer that has been relabelled with a newer series has no
/// contract identity to show for it.
///
/// `Ok(None)` is a pre-contract legacy run, which is still bound by the manifest
/// digests; `Err` is a report whose identity is inconsistent.
fn contract_identity(
    report: &serde_json::Value,
) -> Result<Option<((u64, u64, u64), EvidenceSpec)>, String> {
    let processor = report["pipeline"]["processor"].as_str().unwrap_or("");
    let Some(version) = processor_version(processor) else {
        return Err(format!(
            "the report does not name a supported processor version ({processor:?})"
        ));
    };
    if version < (1, 4, 0) {
        return Ok(None);
    }
    let Some(spec) = evidence_spec((version.0, version.1)) else {
        return Err(format!(
            "unsupported processor evidence series {version:?} (this verifier reads 1.4, 1.5 and 1.6)"
        ));
    };
    let schema = report.get("schema");
    let producer_schema = schema
        .and_then(|value| value.get("producer_report"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let recorded_contract = schema
        .and_then(|value| value.get("report_evidence"))
        .and_then(|value| value.as_str());
    if !spec.report_schemas.contains(&producer_schema) {
        return Err(format!(
            "series {}.{} must carry report schema {}, not {producer_schema:?}",
            version.0,
            version.1,
            spec.report_schemas.join(" or ")
        ));
    }
    if spec.records_contract {
        if recorded_contract != Some(EVIDENCE_CONTRACT) {
            return Err(format!(
                "series {}.{} must record evidence contract {EVIDENCE_CONTRACT}, not {recorded_contract:?}",
                version.0, version.1
            ));
        }
    } else if let Some(recorded) = recorded_contract {
        if recorded != EVIDENCE_CONTRACT {
            return Err(format!(
                "the report records evidence contract {recorded:?}, which this verifier \
                 does not implement ({EVIDENCE_CONTRACT})"
            ));
        }
    }
    Ok(Some((version, spec)))
}

/// One delivered artifact's degeneracy measurement.
///
/// Absence is a problem, not a zero: defaulting a missing measurement to 0 makes
/// a report that simply omits the count the only one that passes silently, and
/// the Python verifier refuses it.
fn delivered_artifact_problem(name: &str, measured: &serde_json::Value) -> Option<String> {
    let Some(below) = measured
        .get("below")
        .and_then(|value| value.get("below_1e-8"))
        .and_then(|value| value.as_u64())
    else {
        return Some(format!("{name} reports no sub-threshold triangle count"));
    };
    if below > 0 {
        return Some(format!("{name} ships {below} triangle(s) below 1e-8"));
    }
    let Some(non_finite) = measured
        .get("non_finite_triangles")
        .and_then(|value| value.as_u64())
    else {
        return Some(format!("{name} reports no non-finite triangle count"));
    };
    if non_finite > 0 {
        return Some(format!("{name} ships {non_finite} non-finite triangle(s)"));
    }
    if measured.get("triangles").and_then(|value| value.as_u64()).unwrap_or(0) == 0 {
        return Some(format!("{name} reports no triangles"));
    }
    None
}

/// The score's post-clean count must describe the master that ships.
///
/// A diagnostic stage that resets the blend file would otherwise let a report
/// present a smaller LOD as the pipeline's own output.
fn post_clean_problem(report: &serde_json::Value) -> Option<String> {
    let master = report["geometry_accounting"]["rows"]["master"]["exported_triangles"].as_u64();
    let Some(master) = master else {
        return None;
    };
    match report["triangle_counts"]["post_clean"].as_u64() {
        Some(post_clean) if post_clean == master => None,
        Some(post_clean) => Some(format!(
            "the scene measured after processing holds {post_clean} triangle(s), \
             the validated master {master}"
        )),
        None => Some("the report records no post-clean triangle count".into()),
    }
}

fn report_evidence_problem(report: &serde_json::Value) -> Option<String> {
    let stages = report.get("stages");
    let Some((_version, spec)) = (match contract_identity(report) {
        Ok(value) => value,
        Err(problem) => return Some(problem),
    }) else {
        // Legacy series: the manifest digests still bind whatever it says.
        return None;
    };
    let modern = true;
    if spec.ao_provenance {
        if let Some(problem) = ao_provenance_problem(report) {
            return Some(problem);
        }
    }
    if spec.lod_visual {
        if let Some(problem) = lod_visual_problem(report) {
            return Some(problem);
        }
    }

    let ao = stages
        .and_then(|value| value.get("ao_bake"))
        .and_then(|value| value.get("stats"));
    let baked = ao
        .and_then(|value| value.get("baked"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if baked {
        let gate = stages
            .and_then(|value| value.get("atlas_gate"))
            .and_then(|value| value.get("state"));
        let state = gate
            .and_then(|value| value.get("state"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if state != "UV1_VERIFIED" {
            return Some(format!(
                "the AO artifact claims a bake without a verified shipped atlas (gate state {state:?})"
            ));
        }
        let gate_digest = gate
            .and_then(|value| value.get("topology_digest"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let packed = stages
            .and_then(|value| value.get("final_topology"))
            .and_then(|value| value.get("packed"))
            .and_then(|value| value.get("digest"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if gate_digest.is_empty() || gate_digest != packed {
            return Some(
                "the AO bake is not bound to the topology the atlas was packed against".into(),
            );
        }
        let after_export = ao
            .and_then(|value| value.get("ordering"))
            .and_then(|value| value.get("baked_after_export"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !after_export {
            return Some(
                "the AO bake does not record that it ran after the exported atlas was verified"
                    .into(),
            );
        }
    }

    let lod = stages
        .and_then(|value| value.get("lod_generation"))
        .and_then(|value| value.get("stats"))
        .and_then(|value| value.get("lod_cleanup"));
    if let Some(cleanup) = lod {
        if cleanup.get("accepted").and_then(|value| value.as_bool()) != Some(true) {
            return Some("the processing report carries no accepted LOD degeneracy evidence".into());
        }
        for level in ["lod1", "lod2"] {
            let artifact = cleanup
                .get("levels")
                .and_then(|value| value.get(level))
                .and_then(|value| value.get("artifact"));
            match artifact {
                Some(artifact) => {
                    if artifact.get("accepted").and_then(|value| value.as_bool()) != Some(true) {
                        return Some(format!(
                            "{level} failed independent GLB verification in the processing report"
                        ));
                    }
                    let Some(below) = artifact
                        .get("below")
                        .and_then(|value| value.get("below_1e-8"))
                        .and_then(|value| value.as_u64())
                    else {
                        return Some(format!(
                            "{level} reports no sub-threshold triangle count"
                        ));
                    };
                    if below > 0 {
                        return Some(format!("{level} ships {below} triangle(s) below 1e-8"));
                    }
                }
                None => {
                    return Some(format!(
                        "the report declares {level} without verifying its artifact"
                    ))
                }
            }
        }
    } else if modern {
        return Some("the processing report carries no LOD degeneracy evidence".into());
    }

    match report.get("geometry_accounting") {
        Some(accounting) => {
            if accounting
                .get("reconciled")
                .and_then(|value| value.as_bool())
                != Some(true)
            {
                return Some(
                    "the delivered triangle counts do not reconcile with Blender's tessellation"
                        .into(),
                );
            }
            if accounting
                .get("problems")
                .and_then(|value| value.as_array())
                .map(|rows| !rows.is_empty())
                .unwrap_or(false)
            {
                return Some("the geometry reconciliation recorded problems".into());
            }
            for role in ["master", "lod1", "lod2", "collider"] {
                let Some(row) = accounting.get("rows").and_then(|rows| rows.get(role)) else {
                    return Some(format!("the geometry reconciliation omits {role}"));
                };
                if row.get("delta").and_then(|value| value.as_i64()) != Some(0) {
                    return Some(format!("the {role} triangle-count delta is not zero"));
                }
                if row.get("blender_triangles").and_then(|v| v.as_u64())
                    != row.get("exported_triangles").and_then(|v| v.as_u64())
                {
                    return Some(format!(
                        "the {role} exported triangles do not match Blender count"
                    ));
                }
            }
        }
        None => {
            if modern {
                return Some("the processing report carries no triangle reconciliation".into());
            }
        }
    }
    if let Some(problem) = post_clean_problem(report) {
        return Some(problem);
    }
    if modern {
        if let Some(problem) = report_geometry_evidence_problem(report) {
            return Some(problem);
        }
    }
    None
}

/// Fail-closed validation of the run manifest, the attestation and the
/// artifacts they bind. Rust re-hashes the bytes; it never trusts a digest the
/// manifest merely states about itself.
pub(crate) fn run_manifest_problem(
    output_dir: &Path,
    report_name: &str,
    report: &serde_json::Value,
) -> Option<String> {
    if report.get("binding").is_none() {
        return Some(
            "legacy unbound run: the report carries no artifact binding, so its artifacts              are not cryptographically verified"
                .into(),
        );
    }
    let manifest_path = output_dir.join(MANIFEST_FILENAME);
    let manifest_bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Some(
                "the run manifest run_manifest.json is missing: the run is not                  cryptographically bound"
                    .into(),
            )
        }
    };
    let manifest: serde_json::Value = match serde_json::from_slice(&manifest_bytes) {
        Ok(value) => value,
        Err(error) => return Some(format!("the run manifest cannot be read: {error}")),
    };
    if manifest["schema"].as_str() != Some(RUN_MANIFEST_SCHEMA) {
        return Some(format!(
            "unsupported run manifest schema {:?}",
            manifest["schema"]
        ));
    }
    let run_id = manifest["run"]["run_id"]
        .as_str()
        .filter(|value| !value.is_empty());
    let report_run_id = manifest["report"]["run_id"].as_str();
    if run_id.is_none() || run_id != report_run_id {
        return Some("the manifest's run and report run ids differ or are missing".into());
    }
    if report_run_id != report["run"]["run_id"].as_str() {
        return Some("the manifest's run id does not match the processing report".into());
    }
    if manifest["report"]["path"].as_str() != Some(report_name) {
        return Some("the manifest binds a different report path than the one read".into());
    }
    let report_bytes = match fs::read(output_dir.join(report_name)) {
        Ok(bytes) => bytes,
        Err(_) => return Some("the bound processing report is missing".into()),
    };
    let declared_report_digest = manifest["report"]["sha256"].as_str().unwrap_or("");
    if !is_sha256_hex(declared_report_digest) || sha256_hex(&report_bytes) != declared_report_digest
    {
        return Some("the manifest's report digest does not match the report file".into());
    }
    if manifest["report"]["bytes"].as_u64() != Some(report_bytes.len() as u64) {
        return Some("the manifest's report size does not match the report file".into());
    }
    // Status is a claim repeated in three places: the report body, the
    // manifest's run block and the manifest's report block. A verified
    // publication whose own evidence says FAILED is a contradiction.
    if manifest["report"]["final_status"].as_str() != report["final_status"].as_str()
        || manifest["run"]["final_status"].as_str() != report["final_status"].as_str()
    {
        return Some("the manifest's final status disagrees with the processing report".into());
    }
    if manifest["report"]["exit_code"].as_i64() != Some(0)
        || manifest["run"]["exit_code"].as_i64() != Some(0)
    {
        return Some("the manifest publishes a run whose exit code is not 0".into());
    }
    if let Some(code) = report["exit"]["code"].as_i64() {
        if manifest["report"]["exit_code"].as_i64() != Some(code) {
            return Some("the report's exit code differs from the manifest's".into());
        }
    }
    if let Some(problem) = report_evidence_problem(report) {
        return Some(problem);
    }
    let source_digest = manifest["source"]["sha256"].as_str().unwrap_or("");
    if !is_sha256_hex(source_digest) {
        return Some("the manifest's source digest is not a sha256".into());
    }
    if source_digest != report["source"]["sha256"].as_str().unwrap_or("") {
        return Some("the manifest's source digest differs from the processing report".into());
    }
    if manifest["source"]["bytes"].as_u64() != report["source"]["bytes"].as_u64() {
        return Some("the manifest's source size differs from the processing report".into());
    }
    let Some(artifacts) = manifest["artifacts"].as_array().filter(|rows| !rows.is_empty()) else {
        return Some("the run manifest registers no artifacts".into());
    };
    let mut seen_paths: Vec<&str> = Vec::new();
    let mut seen_roles: Vec<&str> = Vec::new();
    for artifact in artifacts {
        let Some(name) = artifact["path"].as_str() else {
            return Some("the run manifest has an artifact entry without a path".into());
        };
        let role = artifact["role"].as_str().unwrap_or("");
        if seen_paths.contains(&name) {
            return Some(format!("artifact {name:?} is registered more than once"));
        }
        if !KNOWN_ARTIFACT_ROLES.contains(&role) {
            return Some(format!("artifact {name:?} has unknown role {role:?}"));
        }
        if seen_roles.contains(&role) {
            return Some(format!("artifact role {role:?} is registered more than once"));
        }
        let Some(path) = artifact_path(output_dir, name) else {
            return Some(format!(
                "artifact {name:?} is not a regular file inside the run directory"
            ));
        };
        // A role means "this specific deliverable exists". Satisfying it with
        // another file would let a missing master pass because an LOD was
        // registered under the master's role. Checked after the path is
        // resolved, so a traversal is reported as a traversal.
        let expected_role = REQUIRED_ARTIFACTS
            .iter()
            .find(|(_, canonical)| *canonical == name)
            .map(|(role, _)| *role)
            .or_else(|| if name == "ao.png" { Some("ao") } else { None });
        if expected_role != Some(role) {
            return Some(format!(
                "artifact {name:?} is registered as role {role:?}, but that role is {expected_role:?}"
            ));
        }
        let Some(size) = artifact["bytes"].as_u64() else {
            return Some(format!("artifact {name:?} carries no integer size"));
        };
        if Some(size) != fs::metadata(&path).ok().map(|meta| meta.len()) {
            return Some(format!("artifact {name:?} size does not match the file"));
        }
        let digest = artifact["sha256"].as_str().unwrap_or("");
        if !is_sha256_hex(digest) || sha256_file(&path).as_deref() != Some(digest) {
            return Some(format!("artifact {name:?} digest does not match the file"));
        }
        seen_paths.push(name);
        seen_roles.push(role);
    }
    for (role, name) in REQUIRED_ARTIFACTS {
        if !seen_roles.contains(&role) {
            return Some(format!(
                "required artifact {name:?} (role {role:?}) is missing from the manifest"
            ));
        }
    }
    // The report's state block describes *every* declared deliverable, present
    // or not (``exists``); the manifest registers only files that exist. The
    // binding rule therefore follows the flag, exactly as the Python publisher
    // and verifier do: an optional output the run did not produce needs no row,
    // a claimed output must be bound digest-for-digest and size-for-size, and
    // ambiguous evidence is refused rather than read as "absent". A report with
    // no deliverables block is a legacy document; one that is present but
    // malformed is not.
    // An explicit null is the JSON spelling of "no block": legacy documents
    // omit the key, and both verifiers must read the two the same way.
    if let Some(deliverables) = report.get("deliverables").filter(|value| !value.is_null()) {
        let Some(deliverables) = deliverables.as_object() else {
            return Some("the report's deliverables block is not an object".into());
        };
        if let Some(state) = deliverables.get("state") {
            let Some(state) = state.as_object() else {
                return Some("the report's deliverables.state block is not an object".into());
            };
            // An empty state map declares nothing at all: it is not a report
            // that lost its rows, so the binding comparison is skipped -- and
            // only the comparison. The inventory and attestation checks that
            // follow still run: they are not the binding's to waive.
            if !state.is_empty() {
                for (name, claim) in state {
                    let Some(claim) = claim.as_object() else {
                        return Some(format!(
                            "the report's {name:?} deliverable row is not an object"
                        ));
                    };
                    let Some(exists) = claim.get("exists").and_then(|value| value.as_bool()) else {
                        return Some(format!(
                            "the report's {name:?} deliverable row has no boolean 'exists'"
                        ));
                    };
                    let row = artifacts
                        .iter()
                        .find(|row| row["path"].as_str() == Some(name.as_str()));
                    if !exists {
                        if row.is_some() {
                            return Some(format!(
                                "the report's {name:?} row says it does not exist, but the manifest registers it"
                            ));
                        }
                        continue;
                    }
                    let Some(row) = row else {
                        return Some(format!(
                            "the report records {name:?} as a deliverable but the manifest does not register it"
                        ));
                    };
                    let Some(digest) = claim
                        .get("sha256")
                        .and_then(|value| value.as_str())
                        .filter(|digest| is_sha256_hex(digest))
                    else {
                        return Some(format!(
                            "the report's {name:?} row claims existence without a digest"
                        ));
                    };
                    let Some(size) = claim
                        .get("bytes")
                        .and_then(|value| value.as_u64())
                        .filter(|size| *size > 0)
                    else {
                        return Some(format!(
                            "the report's {name:?} row claims existence without a size"
                        ));
                    };
                    if Some(digest) != row["sha256"].as_str() {
                        return Some(format!(
                            "the report's {name:?} digest differs from the manifest's"
                        ));
                    }
                    if Some(size) != row["bytes"].as_u64() {
                        return Some(format!(
                            "the report's {name:?} size differs from the manifest's"
                        ));
                    }
                }
                // The agreement is two-way: a registered artifact with no report
                // row describes a file the report never accounted for. The state
                // block names every declared artifact, so this can only fire on a
                // report that lost a row.
                for row in artifacts {
                    if let Some(path) = row["path"].as_str() {
                        if !state.contains_key(path) {
                            return Some(format!(
                                "the manifest registers {path:?} but the report has no deliverable row for it"
                            ));
                        }
                    }
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(output_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_glb = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.eq_ignore_ascii_case("glb"))
                .unwrap_or(false);
            if !is_glb || !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !seen_paths.contains(&file_name) {
                return Some(format!(
                    "unregistered GLB deliverable {file_name:?} is present in the run directory"
                ));
            }
        }
    }
    let attestation_path = output_dir.join(ATTESTATION_FILENAME);
    let attestation_bytes = match fs::read(&attestation_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Some(
                "the run attestation is missing: the run is unpublished or its publication                  was interrupted"
                    .into(),
            )
        }
    };
    let attestation: serde_json::Value = match serde_json::from_slice(&attestation_bytes) {
        Ok(value) => value,
        Err(error) => return Some(format!("the run attestation cannot be read: {error}")),
    };
    if attestation["schema"].as_str() != Some(RUN_ATTESTATION_SCHEMA) {
        return Some(format!(
            "unsupported run attestation schema {:?}",
            attestation["schema"]
        ));
    }
    if attestation["run_id"].as_str() != run_id {
        return Some("the attestation's run id differs from the manifest".into());
    }
    if attestation["manifest"]["sha256"].as_str() != Some(sha256_hex(&manifest_bytes).as_str()) {
        return Some("the attestation's manifest digest does not match the manifest".into());
    }
    if attestation["report"]["sha256"].as_str() != manifest["report"]["sha256"].as_str() {
        return Some("the attestation's report digest differs from the manifest's".into());
    }
    if attestation["artifacts_root"].as_str() != Some(artifact_root_digest(artifacts).as_str()) {
        return Some("the attestation's artifact root does not match the manifest's artifacts".into());
    }
    None
}

impl BlenderAdapter {
    pub fn new(mut config: BlenderProcessingConfig) -> Result<Self, BlenderAdapterError> {
        if !config.blender_executable.exists() {
            config.blender_executable = resolve_blender_executable(None)?;
        }
        if !config.script_path.exists() {
            config.script_path = resolve_script_path(Some(&config.script_path))?;
        }
        Ok(Self { config })
    }

    /// Runs `blender --version` and reports the resolved executable + version.
    /// Not part of the hot pipeline (the adapter only needs the executable to
    /// exist); kept for the diagnostics surface.
    #[allow(dead_code)]
    pub fn validate(&self) -> Result<BlenderInfo, BlenderAdapterError> {
        let mut cmd = Command::new(&self.config.blender_executable);
        cmd.arg("--version");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let output = cmd.output()?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let version = stdout
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .map(|s| s.to_string());

            Ok(BlenderInfo {
                installed: true,
                executable_path: Some(self.config.blender_executable.to_string_lossy().to_string()),
                version,
                valid: true,
                error: None,
            })
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Ok(BlenderInfo {
                installed: true,
                executable_path: Some(self.config.blender_executable.to_string_lossy().to_string()),
                version: None,
                valid: false,
                error: Some(format!("Blender exited with error: {}", stderr)),
            })
        }
    }

    pub fn process_model(
        &self,
        project: &ProjectState,
        job_id: &str,
        source_asset_path: &Path,
        profile: &str,
        quality: &str,
    ) -> Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError> {
        let job_id = Uuid::parse_str(job_id)
            .map_err(|_| BlenderAdapterError::ValidationFailed("invalid job UUID".into()))?;

        let job_output_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing");
        fs::create_dir_all(&job_output_dir)?;

        let input_path = if source_asset_path.is_absolute() {
            source_asset_path.to_path_buf()
        } else {
            project.root.join(source_asset_path)
        };

        if !input_path.exists() {
            return Err(BlenderAdapterError::ValidationFailed(format!(
                "Source asset not found: {}",
                input_path.display()
            )));
        }

        let report_path = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing")
            .join("processing_report.json");
        let log_path = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing")
            .join("processing.log");

        let script_path = resolve_script_path(Some(&self.config.script_path))?;

        eprintln!("Starting Blender processing for job {}", job_id);
        eprintln!("Input: {}", input_path.display());
        eprintln!("Output dir: {}", job_output_dir.display());
        eprintln!("Profile: {}, Quality: {}", profile, quality);

        let mut cmd = Command::new(&self.config.blender_executable);
        // Blender exits 0 when a -P script raises; without this a crashed run
        // looks like a successful process. The script also guards itself, so a
        // launcher that omits the flag still cannot read a crash as success.
        cmd.arg("--background")
            .arg("--python-exit-code")
            .arg("1")
            .arg("--python")
            .arg(&script_path)
            .arg("--")
            .arg("--input")
            .arg(&input_path)
            .arg("--output")
            .arg(&job_output_dir)
            .arg("--profile")
            .arg(profile)
            .arg("--quality")
            .arg(quality)
            .arg("--report")
            .arg(&*report_path.to_string_lossy())
            .arg("--log")
            .arg(&*log_path.to_string_lossy())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // Debug: persist the exact invocation next to the log so failures like
        // "the following arguments are required" can be diagnosed from disk.
        {
            let debug_path = job_output_dir.join("invocation.txt");
            let debug_line = format!(
                "exe={}\nscript={}\nargs={:?}\n",
                self.config.blender_executable.display(),
                script_path.display(),
                cmd,
            );
            let _ = fs::write(&debug_path, debug_line);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let deadline = std::time::Duration::from_secs(self.config.timeout_seconds);
        let mut child = cmd.spawn()?;
        // Drain both pipes on their own threads: the wait below polls the child
        // instead of parking in `wait_with_output()`, so nothing else would read
        // them and a chatty pass could deadlock on a full pipe buffer.
        let stdout_reader = child.stdout.take().map(spawn_pipe_reader);
        let stderr_reader = child.stderr.take().map(spawn_pipe_reader);
        let start = std::time::Instant::now();
        let exit_status = wait_for_child(&mut child, deadline)?;
        let elapsed = start.elapsed();

        let stdout_bytes = join_pipe_reader(stdout_reader);
        let stderr_bytes = join_pipe_reader(stderr_reader);
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);

        eprintln!(
            "Blender processing completed in {:.2}s with status: {}",
            elapsed.as_secs_f32(),
            exit_status
        );
        if !stderr.is_empty() {
            eprintln!("Blender stderr: {}", stderr);
        }
        eprintln!("Blender stdout: {}", stdout);

        if !exit_status.success() {
            return Err(BlenderAdapterError::ExecutionFailed(format!(
                "Blender exited with code {:?}: {}",
                exit_status.code(),
                stderr
            )));
        }

        // Read the processing report
        let report_path = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing")
            .join("processing_report.json");
        let report_content = fs::read_to_string(&report_path)?;
        let report: serde_json::Value = serde_json::from_str(&report_content)?;

        // Build the result
        let status = report["final_status"].as_str().unwrap_or("UNKNOWN");
        let job_output_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job_id.to_string())
            .join("model3d_processing");
        let asset_ids = self.collect_output_assets(&job_output_dir)?;
        let master_path = self.find_output_file(&job_output_dir, "clean_master.glb");

        // Fail closed on the report, not only on the process status: the
        // processor used to exit 0 for a run whose own report said FAILED, so
        // the report is the second witness and a success claim must also carry
        // the master it says it produced.
        let master_bytes = master_path
            .as_ref()
            .and_then(|path| fs::metadata(path).ok())
            .map(|meta| meta.len());
        if let Some(problem) = processing_report_problem(&report, master_bytes) {
            return Err(BlenderAdapterError::ExecutionFailed(problem));
        }
        // The report is the evidence; the manifest is what makes the evidence
        // tamper-evident. A success claim whose artifacts are not bound to the
        // report and source it describes is not a verified run.
        if let Some(problem) = run_manifest_problem(&job_output_dir, "processing_report.json", &report) {
            return Err(BlenderAdapterError::ExecutionFailed(problem));
        }

        Ok(model3d_processing::Model3dProcessingResult {
            job_id: job_id.to_string(),
            status: status.to_string(),
            asset_ids,
            pbr_stats: report
                .get("stages")
                .and_then(|s| s.get("pbr_materials"))
                .and_then(|s| s.get("stats"))
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            processing_stage: report["stages"]
                .get("complete")
                .and_then(|v| v["status"].as_str())
                .map(|s| s.to_string()),
            progress: report["stages"]
                .get("optimize")
                .and_then(|v| v["progress"].as_u64())
                .map(|v| v as u32)
                .unwrap_or(100),
            output_master_path: master_path.clone(),
            // The processor's LOD0 *is* the cleaned master (`lod0: "master"` in
            // the report); reporting it as missing hid the highest-detail mesh.
            lod0_path: self
                .find_output_file(&job_output_dir, "vehicle_lod0.glb")
                .or_else(|| master_path.clone()),
            lod1_path: self.find_output_file(&job_output_dir, "vehicle_lod1.glb"),
            lod2_path: self.find_output_file(&job_output_dir, "vehicle_lod2.glb"),
            vehicle_analysis_path: self.find_output_file(&job_output_dir, "vehicle_analysis.json"),
            material_status: report["material_status"].as_str().map(|s| s.to_string()),
            pre_analysis_report: report["stages"]
                .get("analyze")
                .and_then(|v| v.get("analysis"))
                .and_then(|v| {
                    serde_json::from_value::<model3d_processing::ProcessingReport>(v.clone()).ok()
                }),
            post_analysis_report: {
                let mut post_report = report["stages"]
                    .get("validate")
                    .and_then(|v| v.get("validation"))
                    .and_then(|v| {
                        serde_json::from_value::<model3d_processing::ProcessingReport>(v.clone())
                            .ok()
                    });
                // Merge category analysis into post report
                if let Some(cat_analysis) = report["stages"]
                    .get("category_analysis")
                    .and_then(|v| v.get("analysis"))
                    && let Some(ref mut pr) = post_report
                {
                    pr.category_detected = cat_analysis
                        .get("profile")
                        .or(cat_analysis.get("body_object"))
                        .or(cat_analysis.get("main_object"))
                        .or(cat_analysis.get("rig_status"))
                        .map(|v| v.as_str().unwrap_or("").to_string())
                        .unwrap_or_default();
                    pr.category_confidence = cat_analysis
                        .get("confidence")
                        .or(cat_analysis.get("humanoid_confidence"))
                        .or(cat_analysis.get("modular_score"))
                        .and_then(|v| v.as_f64())
                        .map(|v| v as f32)
                        .unwrap_or(0.0);
                    pr.category_needs_review = cat_analysis
                        .get("needs_review")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    pr.category_details = cat_analysis.clone();
                }
                post_report
            },
            error_code: None,
            error_message: if report["errors"]
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(true)
            {
                None
            } else {
                Some(
                    report["errors"][0]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_string(),
                )
            },
        })
    }

    fn collect_output_assets(&self, output_dir: &Path) -> Result<Vec<String>, BlenderAdapterError> {
        let mut assets = Vec::new();
        for entry in fs::read_dir(output_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map(|e| e == "glb").unwrap_or(false) {
                assets.push(path.to_string_lossy().to_string());
            }
        }
        Ok(assets)
    }

    fn find_output_file(&self, output_dir: &Path, filename: &str) -> Option<String> {
        let path = output_dir.join(filename);
        if path.exists() {
            Some(path.to_string_lossy().to_string())
        } else {
            None
        }
    }
}

#[derive(Debug, Error)]
pub enum BlenderAdapterError {
    #[error("Blender not found: {0}")]
    NotFound(String),
    #[error("Blender validation failed: {0}")]
    ValidationFailed(String),
    #[error("Blender execution failed: {0}")]
    ExecutionFailed(String),
    /// The pass outlived its deadline and was killed. Its own variant because
    /// it is recoverable: a retry may render fine, while a Blender error usually
    /// repeats.
    #[error("Blender pass exceeded its {0:?} deadline and was killed")]
    TimedOut(std::time::Duration),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("UTF-8 error: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
}

/// How often the wait loop looks at the child: short enough that a finished pass
/// is noticed at once, long enough to be a rounding error.
const CHILD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Wait for a child process to exit, polling it rather than parking in
/// `wait_with_output()`: callers own the pipes and drain them on their own
/// threads (see [`spawn_pipe_reader`]), so nothing here can block on a buffer.
///
/// Liveness is not this function's job. `jobs::run_claimed` renews the job's
/// lease every 5 s for as long as the body runs (`with_lease_keepalive`), so a
/// silent 30-minute pass keeps its job without a renewal here — and a second
/// renewal path would only hide a broken keeper.
fn wait_for_child(
    child: &mut std::process::Child,
    deadline: std::time::Duration,
) -> Result<std::process::ExitStatus, BlenderAdapterError> {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= deadline {
            // Nothing else can end this pass: the keeper renews the job's lease
            // for as long as the body runs, so a hung child would hold both its
            // lease and the single worker forever. Kill and reap it here.
            let _ = child.kill();
            let _ = child.wait();
            return Err(BlenderAdapterError::TimedOut(deadline));
        }
        std::thread::sleep(CHILD_POLL_INTERVAL);
    }
}

/// Read one piped stream to EOF on its own thread, so the wait loop can poll the
/// child without leaving a full pipe buffer to block it.
fn spawn_pipe_reader(
    mut pipe: impl std::io::Read + Send + 'static,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = std::io::Read::read_to_end(&mut pipe, &mut bytes);
        bytes
    })
}

fn join_pipe_reader(reader: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

// The run a test's Blender would have produced.
//
// A real Blender is not installed where the tests run, yet the worker's
// processing leg — persist, then its single `completed` transition — is exactly
// what a double write (the hunyuan leg's old bug) would break. Tests install the
// outcome their Blender would have returned; there is no production path into
// this slot (see [`stub_next_processing_run`]).
#[cfg(test)]
thread_local! {
    static STUBBED_RUN: std::cell::RefCell<
        Option<Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError>>,
    > = const { std::cell::RefCell::new(None) };
}

/// Install the result this thread's next Blender pass would return, in place of
/// spawning Blender. Test-only: it lets the worker's completion be exercised.
#[cfg(test)]
pub(crate) fn stub_next_processing_run(
    result: Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError>,
) {
    STUBBED_RUN.with(|slot| *slot.borrow_mut() = Some(result));
}

pub fn run_model3d_processing(
    project: &ProjectState,
    job_id: &str,
    payload: &crate::jobs::Model3dProcessingJobPayload,
    manual_executable: Option<&Path>,
) -> Result<model3d_processing::Model3dProcessingResult, BlenderAdapterError> {
    #[cfg(test)]
    if let Some(result) = STUBBED_RUN.with(|slot| slot.borrow_mut().take()) {
        return result;
    }
    // Use the same executable the canonical dispatch check just validated.
    // Falling back to unrelated discovery here could run a different Blender
    // than admission approved, so an explicit manual path stays explicit.
    let config = match manual_executable {
        Some(path) => BlenderProcessingConfig {
            blender_executable: resolve_blender_executable(Some(path))?,
            script_path: resolve_script_path(None).unwrap_or_else(|_| {
                PathBuf::from("src-tauri/blender/nexora_mesh_processor.py")
            }),
            timeout_seconds: 3600,
        },
        None => BlenderProcessingConfig::default(),
    };

    let adapter = BlenderAdapter::new(config)?;

    let source_asset_path = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT managed_master_path FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![payload.request.source_asset_id, project.manifest.project_id],
            |row| row.get::<_, String>(0),
        )
        .map_err(|_| BlenderAdapterError::ValidationFailed("source asset not found".into()))?
    };

    adapter.process_model(
        project,
        job_id,
        &PathBuf::from(source_asset_path),
        &payload.request.profile,
        &payload.request.quality,
    )
}

#[derive(Clone, Debug)]
pub struct MaterialApplyOutcome {
    pub report: serde_json::Value,
    pub report_path: PathBuf,
    pub log_path: PathBuf,
    pub output_glb: PathBuf,
}

/// Locate the material-application script (bundled beside the mesh processor).
pub fn resolve_material_script_path(
    configured: Option<&Path>,
) -> Result<PathBuf, BlenderAdapterError> {
    if let Some(path) = configured
        && path.is_absolute()
        && path.exists()
    {
        return Ok(path.to_path_buf());
    }
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_material_apply.py"),
        PathBuf::from("blender/nexora_material_apply.py"),
        PathBuf::from("../src-tauri/blender/nexora_material_apply.py"),
        PathBuf::from("../blender/nexora_material_apply.py"),
        PathBuf::from("../../src-tauri/blender/nexora_material_apply.py"),
        PathBuf::from("../../blender/nexora_material_apply.py"),
    ];
    if let Ok(current) = std::env::current_dir() {
        for candidate in &candidates {
            let full = current.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in &candidates {
            let full = parent.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
        let resource = parent
            .join("resources")
            .join("blender")
            .join("nexora_material_apply.py");
        if resource.exists() {
            return Ok(resource);
        }
    }
    for candidate in &candidates {
        if candidate.exists() {
            return Ok(candidate.clone());
        }
    }
    Err(BlenderAdapterError::NotFound(
        "nexora_material_apply.py was not found beside the application".into(),
    ))
}

/// The map files one material pass wires. Only `base_color` is mandatory; every
/// other map is wired only when the provider really produced it.
#[derive(Clone, Debug, Default)]
pub struct MaterialMapPaths {
    pub base_color: PathBuf,
    pub normal: Option<PathBuf>,
    pub roughness: Option<PathBuf>,
    pub metallic: Option<PathBuf>,
}

/// Apply one texture image to a model as a glTF-compatible PBR material.
///
/// Nothing is written over the source GLB: the pass reads it and writes a new
/// file under the job directory, which the material pipeline registers as its
/// own asset.
#[allow(clippy::too_many_arguments)]
pub fn apply_material_texture(
    project: &ProjectState,
    job_id: &str,
    source_path: &Path,
    texture_path: &Path,
    style: &str,
    resolution: u32,
    roughness: f32,
    metallic: f32,
    uv_mode: &str,
) -> Result<MaterialApplyOutcome, BlenderAdapterError> {
    let paths = MaterialMapPaths {
        base_color: texture_path.to_path_buf(),
        ..Default::default()
    };
    apply_material_maps(
        project, job_id, source_path, &paths, style, resolution, roughness, metallic, uv_mode,
    )
}

/// Apply a full map set (base colour plus whatever PBR maps exist) to a model.
/// Geometry is read-only: the script imports the GLB, wires materials and
/// exports a new file, and reports the mesh counts before and after.
#[allow(clippy::too_many_arguments)]
pub fn apply_material_maps(
    project: &ProjectState,
    job_id: &str,
    source_path: &Path,
    maps: &MaterialMapPaths,
    style: &str,
    resolution: u32,
    roughness: f32,
    metallic: f32,
    uv_mode: &str,
) -> Result<MaterialApplyOutcome, BlenderAdapterError> {
    let job_id = Uuid::parse_str(job_id)
        .map_err(|_| BlenderAdapterError::ValidationFailed("invalid job UUID".into()))?;
    let job_dir = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job_id.to_string())
        .join("material_texture");
    fs::create_dir_all(&job_dir)?;
    let output_glb = job_dir.join("textured_master.glb");
    let report_path = job_dir.join("material_report.json");
    let log_path = job_dir.join("material_apply.log");

    let config = BlenderProcessingConfig::default();
    let blender = resolve_blender_executable(Some(&config.blender_executable))?;
    let script = resolve_material_script_path(None)?;

    let mut cmd = Command::new(&blender);
    cmd.arg("--background")
        .arg("--python")
        .arg(&script)
        .arg("--")
        .arg("--input")
        .arg(source_path)
        .arg("--base-color")
        .arg(&maps.base_color)
        .arg("--output")
        .arg(&output_glb)
        .arg("--resolution")
        .arg(resolution.to_string())
        .arg("--style")
        .arg(style)
        .arg("--roughness")
        .arg(format!("{roughness:.3}"))
        .arg("--metallic")
        .arg(format!("{metallic:.3}"))
        .arg("--uv-mode")
        .arg(uv_mode)
        .arg("--report")
        .arg(&report_path)
        .arg("--log")
        .arg(&log_path);
    for (flag, path) in [
        ("--normal", maps.normal.as_ref()),
        ("--roughness-map", maps.roughness.as_ref()),
        ("--metallic-map", maps.metallic.as_ref()),
    ] {
        if let Some(path) = path {
            cmd.arg(flag).arg(path);
        }
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let deadline = std::time::Duration::from_secs(config.timeout_seconds);
    let mut child = cmd.spawn()?;
    let stdout_reader = child.stdout.take().map(spawn_pipe_reader);
    let stderr_reader = child.stderr.take().map(spawn_pipe_reader);
    let exit_status = wait_for_child(&mut child, deadline)?;
    let _stdout = join_pipe_reader(stdout_reader);
    let stderr = String::from_utf8_lossy(&join_pipe_reader(stderr_reader)).to_string();

    let report_text = fs::read_to_string(&report_path).unwrap_or_default();
    let report: serde_json::Value = serde_json::from_str(&report_text).unwrap_or_default();
    if !exit_status.success() || report["status"].as_str() != Some("COMPLETED") {
        let detail = report["errors"]
            .as_array()
            .and_then(|errors| errors.first())
            .and_then(|value| value.as_str())
            .map(|value| value.to_string())
            .unwrap_or_else(|| stderr.trim().to_string());
        return Err(BlenderAdapterError::ExecutionFailed(if detail.is_empty() {
            format!("Blender material pass failed with {exit_status:?}")
        } else {
            detail
        }));
    }
    if !output_glb.exists() || fs::metadata(&output_glb)?.len() == 0 {
        return Err(BlenderAdapterError::ValidationFailed(
            "the material pass reported success but produced no GLB".into(),
        ));
    }
    Ok(MaterialApplyOutcome {
        report,
        report_path,
        log_path,
        output_glb,
    })
}

/// Test-only fixture shared by the delivery gate tests.
///
/// It writes the same publication shape the producer leaves behind and that
/// [`run_manifest_problem`] accepts, so delivery tests exercise the real
/// verifier instead of a stub. Kept next to the verifier it satisfies.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn artifact_bytes(role: &str) -> Vec<u8> {
        if role == "master" {
            // A real GLB: the delivery gate now counts LOD0 triangles, so the
            // fixture master must be parseable geometry rather than a placeholder.
            return glb(2);
        }
        format!("glb-bytes-for-{role}").into_bytes()
    }

    /// A minimal indexed GLB with `triangles` triangles over four vertices.
    pub(crate) fn glb(triangles: usize) -> Vec<u8> {
        let positions: Vec<f32> = vec![
            0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0,
        ];
        let mut indices: Vec<u16> = Vec::new();
        for _ in 0..triangles {
            indices.extend_from_slice(&[0, 1, 2]);
        }
        let mut bin: Vec<u8> = Vec::new();
        for value in &positions {
            bin.extend_from_slice(&value.to_le_bytes());
        }
        let position_bytes = bin.len();
        for index in &indices {
            bin.extend_from_slice(&index.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "name": "node0"}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0},
                "indices": 1,
                "mode": 4
            }]}],
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": position_bytes},
                {"buffer": 0, "byteOffset": position_bytes, "byteLength": indices.len() * 2}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": indices.len(), "type": "SCALAR"}
            ]
        });
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut out = Vec::new();
        out.extend_from_slice(&0x4654_6c67u32.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    /// Write `root` as a publication that `run_manifest_problem` accepts.
    pub(crate) fn valid_publication(root: &Path) {
        valid_publication_with_master(root, &artifact_bytes("master"));
    }

    /// Same, with the master's bytes chosen by the caller.
    pub(crate) fn valid_publication_with_master(root: &Path, master_bytes: &[u8]) {
        let artifacts = [
            ("master", "clean_master.glb"),
            ("lod1", "vehicle_lod1.glb"),
            ("lod2", "vehicle_lod2.glb"),
            ("collider", "clean_collider.glb"),
        ];
        let mut rows = Vec::new();
        for (role, name) in artifacts {
            let bytes = if role == "master" {
                master_bytes.to_vec()
            } else {
                artifact_bytes(role)
            };
            fs::write(root.join(name), &bytes).unwrap();
            rows.push(serde_json::json!({
                "path": name,
                "role": role,
                "required": true,
                "format": "glb",
                "bytes": bytes.len(),
                "sha256": sha256_hex(&bytes),
            }));
        }
        let artifacts_root = artifact_root_digest(&rows);
        // The delivery gate counts LOD0 triangles, so the report carries the
        // claims a real producer writes, derived from the master actually
        // written: the fixture is Tier A by construction, not by assertion.
        let master_triangles = crate::lod0_evidence::count_triangles_bytes(master_bytes).ok();
        let master_digest = sha256_hex(master_bytes);
        let mut report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.3.0"},
            "run": {"run_id": "run-1"},
            "source": {"sha256": sha256_hex(b"source-bytes"), "bytes": 12},
            "final_status": "READY_FOR_REVIEW",
            "binding": {"manifest": MANIFEST_FILENAME, "status": "complete"},
        });
        if let Some(triangles) = master_triangles.filter(|count| *count > 0) {
            report["stages"] = serde_json::json!({"lod_generation": {
                "lod_paths": {"lod0": "master"},
                "stats": {
                    "lod_triangles": {"lod0": triangles},
                    "lod0_artifact": {
                        "path": "clean_master.glb",
                        "role": "master",
                        "policy": "nexora-lod-triangles/1.0",
                        "sha256": master_digest,
                        "exported_triangle_count": triangles,
                        "scene_triangle_count": triangles,
                        "matches_scene_count": true
                    }
                }
            }});
            report["delivered_geometry"] = serde_json::json!({"artifacts": {
                "clean_master.glb": {
                    "sha256": master_digest,
                    "bytes": master_bytes.len(),
                    "exported_triangle_count": triangles
                }
            }});
        }
        let report_bytes = serde_json::to_vec(&report).unwrap();
        fs::write(root.join("processing_report.json"), &report_bytes).unwrap();
        let manifest = serde_json::json!({
            "schema": RUN_MANIFEST_SCHEMA,
            "run": {
                "run_id": "run-1",
                "final_status": "READY_FOR_REVIEW",
                "exit_code": 0
            },
            "source": {"sha256": sha256_hex(b"source-bytes"), "bytes": 12},
            "report": {
                "path": "processing_report.json",
                "sha256": sha256_hex(&report_bytes),
                "bytes": report_bytes.len(),
                "schema": "nexora-producer-report/1.2.0",
                "run_id": "run-1",
                "final_status": "READY_FOR_REVIEW",
                "exit_code": 0
            },
            "artifacts_root": artifacts_root,
            "artifacts": rows,
        });
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(root.join(MANIFEST_FILENAME), &manifest_bytes).unwrap();
        let attestation = serde_json::json!({
            "schema": RUN_ATTESTATION_SCHEMA,
            "run_id": "run-1",
            "manifest": {"path": MANIFEST_FILENAME, "sha256": sha256_hex(&manifest_bytes)},
            "report": {"path": "processing_report.json", "sha256": sha256_hex(&report_bytes)},
            "artifacts_root": artifacts_root,
            "committed_at": "2026-01-01T00:00:00Z",
        });
        fs::write(
            root.join(ATTESTATION_FILENAME),
            serde_json::to_vec(&attestation).unwrap(),
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    // ------------------------------------------------------------------
    // Run manifest binding
    // ------------------------------------------------------------------

    struct RunFixture {
        dir: tempfile::TempDir,
        manifest: serde_json::Value,
        report: serde_json::Value,
    }

    fn fixture_artifact_bytes(role: &str) -> Vec<u8> {
        format!("glb-bytes-for-{role}").into_bytes()
    }

    fn write_run_fixture() -> RunFixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let artifacts = [
            ("master", "clean_master.glb"),
            ("lod1", "vehicle_lod1.glb"),
            ("lod2", "vehicle_lod2.glb"),
            ("collider", "clean_collider.glb"),
        ];
        let mut rows = Vec::new();
        for (role, name) in artifacts {
            let bytes = fixture_artifact_bytes(role);
            fs::write(root.join(name), &bytes).unwrap();
            rows.push(serde_json::json!({
                "path": name,
                "role": role,
                "required": true,
                "format": "glb",
                "bytes": bytes.len(),
                "sha256": sha256_hex(&bytes),
            }));
        }
        let report = serde_json::json!({
            // A legacy-shaped report: these fixtures exercise manifest binding,
            // not the modern evidence contract, which has its own tests.
            "pipeline": {"processor": "nexora-mesh-processor/1.3.0"},
            "run": {"run_id": "run-1"},
            "source": {"sha256": sha256_hex(b"source-bytes"), "bytes": 12},
            "final_status": "READY_FOR_REVIEW",
            "binding": {"manifest": MANIFEST_FILENAME, "status": "complete"},
        });
        let report_bytes = serde_json::to_vec(&report).unwrap();
        fs::write(root.join("processing_report.json"), &report_bytes).unwrap();
        let artifacts_root = artifact_root_digest(&rows);
        let manifest = serde_json::json!({
            "schema": RUN_MANIFEST_SCHEMA,
            "run": {
                "run_id": "run-1",
                "final_status": "READY_FOR_REVIEW",
                "exit_code": 0
            },
            "source": {"sha256": sha256_hex(b"source-bytes"), "bytes": 12},
            "report": {
                "path": "processing_report.json",
                "sha256": sha256_hex(&report_bytes),
                "bytes": report_bytes.len(),
                "schema": "nexora-producer-report/1.2.0",
                "run_id": "run-1",
                "final_status": "READY_FOR_REVIEW",
                "exit_code": 0
            },
            "artifacts": rows,
        });
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(root.join(MANIFEST_FILENAME), &manifest_bytes).unwrap();
        let attestation = serde_json::json!({
            "schema": RUN_ATTESTATION_SCHEMA,
            "run_id": "run-1",
            "manifest": {"path": MANIFEST_FILENAME, "sha256": sha256_hex(&manifest_bytes)},
            "report": {"path": "processing_report.json", "sha256": sha256_hex(&report_bytes)},
            "artifacts_root": artifacts_root,
            "committed_at": "2026-01-01T00:00:00Z",
        });
        fs::write(
            root.join(ATTESTATION_FILENAME),
            serde_json::to_vec(&attestation).unwrap(),
        )
        .unwrap();
        RunFixture { dir, manifest, report }
    }

    fn rewrite_manifest(fixture: &RunFixture, manifest: &serde_json::Value) {
        let root = fixture.dir.path();
        let bytes = serde_json::to_vec(manifest).unwrap();
        fs::write(root.join(MANIFEST_FILENAME), &bytes).unwrap();
        let attestation_path = root.join(ATTESTATION_FILENAME);
        let mut attestation: serde_json::Value =
            serde_json::from_slice(&fs::read(&attestation_path).unwrap()).unwrap();
        attestation["manifest"]["sha256"] = serde_json::json!(sha256_hex(&bytes));
        fs::write(attestation_path, serde_json::to_vec(&attestation).unwrap()).unwrap();
    }

    fn reject(fixture: &RunFixture, needle: &str) {
        let problem = run_manifest_problem(
            fixture.dir.path(),
            "processing_report.json",
            &fixture.report,
        );
        let detail = problem.unwrap_or_else(|| "accepted".into());
        assert!(detail.contains(needle), "expected {needle:?}, got {detail:?}");
    }

    /// Verify a real run directory named by `NEXORA_RUN_DIR`.
    ///
    /// The fixture tests prove the predicates; this proves the Rust verifier
    /// accepts an actual published production run, and that the same directory
    /// stops verifying once an artifact is touched. Skipped when no run is
    /// named, so the default suite stays hermetic.
    #[test]
    fn report_evidence_rejects_an_ao_bake_without_a_verified_atlas() {
        let report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
            "schema": {"producer_report": "nexora-producer-report/1.2.0"},
            "stages": {
                "final_topology": {"packed": {"digest": "abc"}},
                "atlas_gate": {"state": {"state": "UV1_UNVERIFIED", "topology_digest": "abc"}},
                "ao_bake": {"stats": {"baked": true,
                                      "ordering": {"baked_after_export": false}}}
            },
            "geometry_accounting": {"reconciled": true, "problems": []}
        });
        let problem = report_evidence_problem(&report).expect("a bake without a gate must be refused");
        assert!(problem.contains("verified shipped atlas"), "{problem}");
    }

    #[test]
    fn report_evidence_rejects_an_ao_bake_bound_to_another_topology() {
        let report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
            "schema": {"producer_report": "nexora-producer-report/1.2.0"},
            "stages": {
                "final_topology": {"packed": {"digest": "abc"}},
                "atlas_gate": {"state": {"state": "UV1_VERIFIED", "topology_digest": "other"}},
                "ao_bake": {"stats": {"baked": true,
                                      "ordering": {"baked_after_export": true}}}
            },
            "geometry_accounting": {"reconciled": true, "problems": []}
        });
        let problem = report_evidence_problem(&report).expect("a stale topology must be refused");
        assert!(problem.contains("not bound to the topology"), "{problem}");
    }

    #[test]
    fn report_evidence_rejects_a_lod_that_ships_degenerate_triangles() {
        let report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
            "schema": {"producer_report": "nexora-producer-report/1.2.0"},
            "stages": {"lod_generation": {"stats": {"lod_cleanup": {
                "accepted": true,
                "levels": {
                    "lod1": {"artifact": {"accepted": true, "below": {"below_1e-8": 0}}},
                    "lod2": {"artifact": {"accepted": false, "below": {"below_1e-8": 278}}}
                }
            }}}},
            "geometry_accounting": {"reconciled": true, "problems": []}
        });
        let problem = report_evidence_problem(&report).expect("a degenerate LOD must be refused");
        assert!(problem.contains("lod2"), "{problem}");
    }

    #[test]
    fn report_evidence_rejects_unreconciled_triangle_counts() {
        let report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
            "schema": {"producer_report": "nexora-producer-report/1.2.0"},
            "stages": {"lod_generation": {"stats": {"lod_cleanup": {
                "accepted": true,
                "levels": {
                    "lod1": {"artifact": {"accepted": true, "below": {"below_1e-8": 0}}},
                    "lod2": {"artifact": {"accepted": true, "below": {"below_1e-8": 0}}}
                }
            }}}},
            "geometry_accounting": {"reconciled": false,
                                    "problems": ["master: Blender counted 10, exported 9"]}
        });
        let problem = report_evidence_problem(&report).expect("a mismatch must be refused");
        assert!(problem.contains("do not reconcile"), "{problem}");
    }

    #[test]
    fn report_evidence_accepts_consistent_modern_evidence() {
        let digest = "a".repeat(64);
        let report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
            "schema": {"producer_report": "nexora-producer-report/1.2.0"},
            "final_status": "READY_FOR_REVIEW",
            "exit": {"code": 0, "reasons": []},
            "stages": {
                "lightmap_uvs": {"stats": {"packing": {
                    "accepted": true, "reasons": [], "island_count": 12151,
                    "object_count": 49, "instances": 49, "faces": 1250146,
                    "loops": 3750438, "strategy": "global_shelf",
                    "objects": (0..49)
                        .map(|index| serde_json::json!({"object": format!("Mesh{index}")}))
                        .collect::<Vec<_>>(),
                    "min_coverage": 0.2919, "min_coverage_required": 0.25,
                    "resolution": 1024, "padding_texels": 2.0,
                    "min_gap_at_least_texels": 2.0, "overlap_texels": 0,
                    "degenerate_islands": 0
                }}},
                "shipped_lightmap": {"evidence": {
                    "measured": true, "accepted": true, "reasons": [],
                    "sha256": "e".repeat(64), "bytes": 57956440,
                    "min_gap_at_least_texels": 2.0, "overlap_texels": 0,
                    "channel": "UVMap.001"
                }},
                "final_topology": {"packed": {"digest": digest},
                                   "at_export": {"digest": digest},
                                   "unchanged": true},
                "atlas_gate": {"state": {"state": "UV1_VERIFIED",
                                         "topology_digest": digest}},
                "ao_bake": {"stats": {"baked": true, "saved_sha256": "d".repeat(64),
                                      "ordering": {"baked_after_export": true,
                                                   "gate_state": "UV1_VERIFIED",
                                                   "topology_digest": digest}}},
                "lod_generation": {"stats": {"lod_cleanup": {
                    "accepted": true,
                    "levels": {
                        "lod1": {"faces_remaining": 0, "area_removed_fraction": 7.2e-7,
                                  "artifact": {"accepted": true,
                                                "below": {"below_1e-8": 0}}},
                        "lod2": {"faces_remaining": 0, "area_removed_fraction": 7.2e-7,
                                  "artifact": {"accepted": true,
                                                "below": {"below_1e-8": 0}}}
                    }
                }}}
            },
            "triangle_counts": {"pre_clean": 1498828, "post_clean": 1250146},
            "geometry_accounting": {"reconciled": true, "problems": [], "rows": {
                "master": {"blender_triangles": 1250146, "exported_triangles": 1250146, "delta": 0},
                "lod1": {"blender_triangles": 624824, "exported_triangles": 624824, "delta": 0},
                "lod2": {"blender_triangles": 312222, "exported_triangles": 312222, "delta": 0},
                "collider": {"blender_triangles": 102, "exported_triangles": 102, "delta": 0}
            }},
            "delivered_geometry": {
                "problems": [],
                "artifacts": {
                    "clean_master.glb": {"triangles": 1250146, "below": {"below_1e-8": 0},
                                         "non_finite_triangles": 0},
                    "vehicle_lod1.glb": {"triangles": 624824, "below": {"below_1e-8": 0},
                                         "non_finite_triangles": 0},
                    "vehicle_lod2.glb": {"triangles": 312222, "below": {"below_1e-8": 0},
                                         "non_finite_triangles": 0},
                    "clean_collider.glb": {"triangles": 102, "below": {"below_1e-8": 0},
                                           "non_finite_triangles": 0}
                }
            },
            "deliverables": {
                "required": ["clean_master.glb", "vehicle_lod1.glb",
                             "vehicle_lod2.glb", "clean_collider.glb"],
                "ao_required": true,
                "state": {"ao.png": {"sha256": "d".repeat(64), "bytes": 666269}}
            }
        });
        assert_eq!(report_evidence_problem(&report), None);
    }

    #[test]
    fn report_evidence_requires_reconciliation_from_the_current_processor() {
        let report = serde_json::json!({
            "pipeline": {"processor": "nexora-mesh-processor/1.4.0"},
            "schema": {"producer_report": "nexora-producer-report/1.2.0"},
            "stages": {}
        });
        let problem = report_evidence_problem(&report).expect("a modern report must carry evidence");
        assert!(problem.contains("LOD degeneracy evidence"), "{problem}");
    }

    #[test]
    fn report_evidence_refuses_an_unknown_processor_version() {
        let report = serde_json::json!({"pipeline": {"processor": "mystery/1.0.0"}});
        let problem = report_evidence_problem(&report).expect("an unknown producer must be refused");
        assert!(problem.contains("supported processor version"), "{problem}");
    }

    #[test]
    fn report_evidence_refuses_an_unsupported_future_series() {
        let report = serde_json::json!({"pipeline": {"processor": "nexora-mesh-processor/2.0.0"}});
        let problem = report_evidence_problem(&report).expect("a future series must be refused");
        assert!(problem.contains("unsupported processor evidence series"), "{problem}");
    }

    #[test]
    fn report_evidence_treats_a_legacy_bound_run_as_legacy() {
        let report = serde_json::json!({"pipeline": {"processor": "nexora-mesh-processor/1.3.0"}});
        assert_eq!(report_evidence_problem(&report), None);
    }

    #[test]
    fn processor_version_parses_three_components() {
        assert_eq!(
            processor_version("nexora-mesh-processor/1.4.0"),
            Some((1, 4, 0))
        );
        assert_eq!(processor_version("nexora-mesh-processor/1.4"), None);
        assert_eq!(processor_version("nexora-mesh-processor/x.y.z"), None);
        assert_eq!(processor_version("1.4.0"), None);
    }

    // ------------------------------------------------------------------
    // Contract versions
    // ------------------------------------------------------------------

    fn versioned_report(processor: &str, schema: &str, contract: Option<&str>) -> serde_json::Value {
        let mut report = serde_json::json!({
            "pipeline": {"processor": processor},
            "schema": {"producer_report": schema},
            "stages": {}
        });
        if let Some(contract) = contract {
            report["schema"]["report_evidence"] = serde_json::json!(contract);
        }
        report
    }

    #[test]
    fn a_consistent_contract_identity_is_accepted() {
        for (processor, schema, contract) in [
            ("nexora-mesh-processor/1.4.0", "nexora-producer-report/1.2.0", None),
            ("nexora-mesh-processor/1.5.0", "nexora-producer-report/1.2.0", None),
            ("nexora-mesh-processor/1.5.0", "nexora-producer-report/1.2.0",
             Some(EVIDENCE_CONTRACT)),
            ("nexora-mesh-processor/1.6.0", "nexora-producer-report/1.3.0",
             Some(EVIDENCE_CONTRACT)),
        ] {
            let identity = contract_identity(&versioned_report(processor, schema, contract));
            assert!(identity.is_ok(), "{processor} {schema} {contract:?}: {identity:?}");
            assert!(identity.unwrap().is_some());
        }
        // The current series carries the 1.5 capabilities as contract features.
        let (_, spec) = contract_identity(&versioned_report(
            "nexora-mesh-processor/1.6.0",
            "nexora-producer-report/1.3.0",
            Some(EVIDENCE_CONTRACT),
        ))
        .unwrap()
        .unwrap();
        assert!(spec.ao_provenance && spec.lod_visual && spec.records_contract);
    }

    #[test]
    fn a_pre_contract_series_is_still_legacy() {
        let identity =
            contract_identity(&versioned_report("nexora-mesh-processor/1.3.0", "", None));
        assert!(matches!(identity, Ok(None)), "{identity:?}");
    }

    #[test]
    fn an_inconsistent_contract_identity_is_refused() {
        let cases = [
            // A current series must name its contract.
            (versioned_report("nexora-mesh-processor/1.6.0",
                              "nexora-producer-report/1.3.0", None),
             "must record evidence contract"),
            // A current series must carry the current document schema.
            (versioned_report("nexora-mesh-processor/1.6.0",
                              "nexora-producer-report/1.2.0", Some(EVIDENCE_CONTRACT)),
             "must carry report schema"),
            // A superseded contract cannot be claimed.
            (versioned_report("nexora-mesh-processor/1.6.0",
                              "nexora-producer-report/1.3.0",
                              Some("nexora-report-evidence/1.1")),
             "must record evidence contract"),
            // A historical series cannot claim an unimplemented contract.
            (versioned_report("nexora-mesh-processor/1.5.0",
                              "nexora-producer-report/1.2.0",
                              Some("nexora-report-evidence/1.1")),
             "does not implement"),
            // An old report relabelled with the current series.
            (versioned_report("nexora-mesh-processor/1.6.0",
                              "nexora-producer-report/1.2.0", None),
             "must carry report schema"),
            // Unknown and future series are refused rather than guessed at.
            (versioned_report("nexora-mesh-processor/1.7.0",
                              "nexora-producer-report/1.3.0", Some(EVIDENCE_CONTRACT)),
             "unsupported processor evidence series"),
            (versioned_report("nexora-mesh-processor/2.0.0", "", None),
             "unsupported processor evidence series"),
        ];
        for (report, needle) in cases {
            let problem = contract_identity(&report).expect_err("must be refused");
            assert!(problem.contains(needle), "{needle}: {problem}");
        }
    }

    /// The shared Python/Rust parity corpus, read from the repository.
    ///
    /// These fixtures were once loaded only when `NEXORA_EVIDENCE_FIXTURES`
    /// named a temporary directory, so a normal `cargo test` silently skipped
    /// parity and could never fail on a disagreement. They are repository files
    /// now, this test fails when the corpus is missing or short, and every
    /// `.json` in the directory must be run: a skipped fixture is a failure, not
    /// a smaller number.
    fn parity_fixture_directory() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("evidence-parity")
    }

    /// The floor the corpus may not fall below without a deliberate decision.
    const PARITY_FIXTURE_FLOOR: usize = 36;

    // ------------------------------------------------------------------
    // Unsafe defaults
    // ------------------------------------------------------------------

    /// A missing measurement must not be read as a passing zero.
    #[test]
    fn absent_measurements_are_refused_rather_than_defaulted() {
        let mut block = valid_packing_block();
        block.as_object_mut().unwrap().remove("overlap_texels");
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("no overlap measurement"));

        let mut block = valid_packing_block();
        block["overlap_texels"] = serde_json::json!(-1);
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("negative overlap"));

        let mut measured = serde_json::json!({
            "triangles": 1250146,
            "below": {"below_1e-8": 0},
            "non_finite_triangles": 0,
        });
        measured["below"] = serde_json::json!({});
        assert!(delivered_artifact_problem("clean_master.glb", &measured)
            .unwrap_or_default()
            .contains("no sub-threshold"));

        let mut measured = serde_json::json!({
            "triangles": 1250146,
            "below": {"below_1e-8": 0},
        });
        measured.as_object_mut().unwrap().remove("non_finite_triangles");
        assert!(delivered_artifact_problem("clean_master.glb", &measured)
            .unwrap_or_default()
            .contains("no non-finite"));
    }

    /// The post-clean scene must be the master, not a LOD the visual gate left
    /// behind.
    #[test]
    fn a_post_clean_scene_that_is_not_the_master_is_refused() {
        let mut report = serde_json::json!({
            "triangle_counts": {"post_clean": 312222},
            "geometry_accounting": {"rows": {"master": {"exported_triangles": 1250146}}},
        });
        assert!(post_clean_problem(&report)
            .unwrap_or_default()
            .contains("the validated master"));
        report["triangle_counts"]["post_clean"] = serde_json::json!(1250146);
        assert_eq!(post_clean_problem(&report), None);
        report["triangle_counts"].as_object_mut().unwrap().remove("post_clean");
        assert!(post_clean_problem(&report)
            .unwrap_or_default()
            .contains("no post-clean"));
    }

    /// Every fixture in the shared deliverable-binding corpus is a complete run
    /// directory: report, manifest, attestation and artifact bytes, all bound by
    /// real digests. Materialise each case and hand it to the production
    /// verifier. The Python publisher reads the same files, so a disagreement
    /// fails in whichever language is wrong.
    const BINDING_FIXTURE_FLOOR: usize = 31;

    /// Cases the corpus must contain. A fixture that is deleted, renamed or
    /// silently skipped fails here instead of lowering a count, and these are
    /// the cases that prove an empty state cannot waive the inventory or the
    /// attestation checks.
    const REQUIRED_BINDING_CASES: [&str; 6] = [
        "absent optional output, no manifest row",
        "present optional output, fully bound",
        "report whose deliverable state block is empty",
        "empty state with no attestation",
        "empty state with an unregistered glb",
        "non-empty state with no attestation",
    ];

    #[test]
    fn deliverable_binding_parity_fixtures_agree() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("deliverable-binding");
        let entries = std::fs::read_dir(&directory).unwrap_or_else(|error| {
            panic!(
                "the shared binding corpus is missing from {}: {error}",
                directory.display()
            )
        });
        let mut checked = 0;
        let mut checked_names: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let fixture: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&path).expect("fixture"),
            )
            .expect("fixture json");
            let name = fixture["name"].as_str().unwrap_or("?");
            let dir = tempfile::tempdir().unwrap();
            checked_names.push(name.to_string());
            for (file_name, content) in fixture["files"].as_object().expect("files") {
                std::fs::write(
                    dir.path().join(file_name),
                    content.as_str().expect("text file").as_bytes(),
                )
                .unwrap();
            }
            let report: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.path().join("processing_report.json")).expect("report"),
            )
            .expect("report json");
            let problem = run_manifest_problem(dir.path(), "processing_report.json", &report);
            assert_eq!(
                problem.is_none(),
                fixture["expect"].as_str() == Some("accept"),
                "fixture {} ({name}) disagrees with Python: {problem:?}",
                path.display()
            );
            if let Some(needle) = fixture["problem"].as_str() {
                let text = problem.as_deref().unwrap_or("");
                assert!(
                    text.contains(needle),
                    "fixture {} ({name}): expected {needle:?}, got {text:?}",
                    path.display()
                );
            }
            checked += 1;
        }
        let present = std::fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
            .count();
        assert_eq!(checked, present, "every fixture in the corpus must be checked");
        for required in REQUIRED_BINDING_CASES {
            assert!(
                checked_names.iter().any(|name| name == required),
                "the corpus no longer covers the case {required:?}"
            );
        }
        assert!(
            checked >= BINDING_FIXTURE_FLOOR,
            "the binding corpus holds {checked} fixture(s), below the floor of {BINDING_FIXTURE_FLOOR}"
        );
    }

    #[test]
    fn evidence_parity_fixtures_agree() {
        let directory = parity_fixture_directory();
        let entries = std::fs::read_dir(&directory).unwrap_or_else(|error| {
            panic!(
                "the shared parity corpus is missing from {}: {error}",
                directory.display()
            )
        });
        let mut checked = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("fixture");
            let fixture: serde_json::Value = serde_json::from_str(&text).expect("fixture json");
            let name = fixture["name"].as_str().unwrap_or("?");
            let expect_accept = fixture["expect"].as_str() == Some("accept");
            let problem = report_evidence_problem(&fixture["report"]);
            assert_eq!(
                problem.is_none(),
                expect_accept,
                "fixture {} ({name}) disagrees with Python: {problem:?}",
                path.display()
            );
            checked += 1;
        }
        let present = std::fs::read_dir(&directory)
            .expect("fixture directory")
            .flatten()
            .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
            .count();
        assert_eq!(checked, present, "every fixture must be checked");
        assert!(
            checked >= PARITY_FIXTURE_FLOOR,
            "the shared corpus holds {checked} fixtures, below the {PARITY_FIXTURE_FLOOR} floor"
        );
    }

    /// Read-only observation of the production verifier against a retained run.
    ///
    /// Inert unless `NEXORA_VERIFY_RUN_DIR` names a directory; the report name is
    /// `NEXORA_VERIFY_REPORT` (default `processing_report.json`). It calls the
    /// same `run_manifest_problem` the adapter and the deployment gate call and
    /// prints its exact answer. It asserts nothing about the verdict, constructs
    /// no adapter and starts no engine.
// engine: free reason=offers a captured run to the verifier; constructs no adapter and starts no engine conditional=NEXORA_VERIFY_RUN_DIR
    #[test]
    fn captured_run_is_offered_to_the_production_verifier() {
        let Ok(directory) = std::env::var("NEXORA_VERIFY_RUN_DIR") else {
            return;
        };
        let name = std::env::var("NEXORA_VERIFY_REPORT")
            .unwrap_or_else(|_| "processing_report.json".into());
        let root = Path::new(&directory);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(&name)).expect("captured report"))
                .expect("captured report is JSON");
        match run_manifest_problem(root, &name, &report) {
            None => println!("VERIFIER_DECISION accept"),
            Some(problem) => println!("VERIFIER_DECISION reject: {problem}"),
        }
    }

// engine: free reason=verifies an already captured run directory conditional=NEXORA_RUN_DIR
    #[test]
    fn manifest_verifies_a_named_run_directory() {
        let Ok(dir) = std::env::var("NEXORA_RUN_DIR") else {
            return;
        };
        let root = Path::new(&dir);
        let report_name = "producer_report.json";
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(report_name)).unwrap()).unwrap();
        assert_eq!(
            run_manifest_problem(root, report_name, &report),
            None,
            "the published run must verify"
        );

        // Tampering with a delivered artifact must break the binding.
        let master = root.join("clean_master.glb");
        let original = fs::read(&master).unwrap();
        let mut tampered = original.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        fs::write(&master, &tampered).unwrap();
        let problem = run_manifest_problem(root, report_name, &report);
        fs::write(&master, &original).unwrap();
        assert!(
            problem.as_deref().unwrap_or("").contains("digest does not match"),
            "expected a digest rejection, got {problem:?}"
        );
        assert_eq!(run_manifest_problem(root, report_name, &report), None);
    }

    #[test]
    fn manifest_accepts_a_bound_run() {
        let fixture = write_run_fixture();
        assert_eq!(
            run_manifest_problem(fixture.dir.path(), "processing_report.json", &fixture.report),
            None
        );
    }

    #[test]
    fn artifact_root_uses_the_python_canonical_json() {
        // Same rows rendered exactly as `nexora_evidence.canonical_json_bytes`
        // does: sorted keys, no padding. If this changes, the two verifiers
        // stop agreeing on what the attestation commits to.
        let rows = vec![serde_json::json!({
            "path": "clean_master.glb",
            "sha256": "a".repeat(64),
            "bytes": 12,
        })];
        let canonical = concat!(
            "[{\"bytes\":12,\"path\":\"clean_master.glb\",\"sha256\":\"",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "\"}]"
        );
        assert_eq!(artifact_root_digest(&rows), sha256_hex(canonical.as_bytes()));
    }

    #[test]
    fn manifest_rejects_a_role_borrowed_from_another_artifact() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["artifacts"][0]["role"] = serde_json::json!("lod1");
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "is registered as role");
    }

    #[test]
    fn manifest_rejects_a_failed_status_presented_as_published() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["report"]["final_status"] = serde_json::json!("FAILED");
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "final status disagrees");
    }

    #[test]
    fn manifest_rejects_a_nonzero_exit_code() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["run"]["exit_code"] = serde_json::json!(1);
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "exit code is not 0");
    }

    #[test]
    fn manifest_rejects_a_report_size_that_disagrees_with_the_file() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        let bytes = manifest["report"]["bytes"].as_u64().unwrap();
        manifest["report"]["bytes"] = serde_json::json!(bytes + 1);
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "report size does not match");
    }

    #[test]
    fn manifest_rejects_a_tampered_artifact_root() {
        let fixture = write_run_fixture();
        let path = fixture.dir.path().join(ATTESTATION_FILENAME);
        let mut attestation: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        attestation["artifacts_root"] = serde_json::json!("0".repeat(64));
        fs::write(&path, serde_json::to_vec(&attestation).unwrap()).unwrap();
        reject(&fixture, "artifact root does not match");
    }

    #[test]
    fn manifest_rejects_an_attestation_naming_another_report() {
        let fixture = write_run_fixture();
        let path = fixture.dir.path().join(ATTESTATION_FILENAME);
        let mut attestation: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        attestation["report"]["sha256"] = serde_json::json!("1".repeat(64));
        fs::write(&path, serde_json::to_vec(&attestation).unwrap()).unwrap();
        reject(&fixture, "report digest differs");
    }

    #[test]
    fn manifest_rejects_a_legacy_report() {
        let fixture = write_run_fixture();
        let report = serde_json::json!({"final_status": "READY_FOR_REVIEW"});
        let problem =
            run_manifest_problem(fixture.dir.path(), "processing_report.json", &report).unwrap();
        assert!(problem.contains("legacy unbound run"));
    }

    #[test]
    fn manifest_rejects_a_missing_manifest() {
        let fixture = write_run_fixture();
        fs::remove_file(fixture.dir.path().join(MANIFEST_FILENAME)).unwrap();
        reject(&fixture, "run manifest run_manifest.json is missing");
    }

    #[test]
    fn manifest_rejects_an_old_schema() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["schema"] = serde_json::json!("nexora-run-manifest/0.9");
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "unsupported run manifest schema");
    }

    #[test]
    fn manifest_rejects_a_report_digest_mismatch() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["report"]["sha256"] = serde_json::json!("0".repeat(64));
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "report digest does not match the report file");
    }

    #[test]
    fn manifest_rejects_a_report_byte_change() {
        let fixture = write_run_fixture();
        fs::write(
            fixture.dir.path().join("processing_report.json"),
            b"{\"final_status\":\"READY_FOR_REVIEW\"} ",
        )
        .unwrap();
        reject(&fixture, "report digest does not match the report file");
    }

    #[test]
    fn manifest_rejects_a_run_id_mismatch() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["report"]["run_id"] = serde_json::json!("run-other");
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "run ids differ");
    }

    #[test]
    fn manifest_rejects_a_source_digest_mismatch() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["source"]["sha256"] = serde_json::json!("1".repeat(64));
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "source digest differs");
    }

    #[test]
    fn manifest_rejects_an_artifact_digest_mismatch() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["artifacts"][0]["sha256"] = serde_json::json!("f".repeat(64));
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "digest does not match the file");
    }

    #[test]
    fn manifest_rejects_a_same_size_artifact_replacement() {
        let fixture = write_run_fixture();
        let path = fixture.dir.path().join("clean_master.glb");
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&path, &bytes).unwrap();
        reject(&fixture, "digest does not match the file");
    }

    #[test]
    fn manifest_rejects_artifact_size_metadata() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["artifacts"][0]["bytes"] = serde_json::json!(12_345);
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "size does not match the file");
    }

    #[test]
    fn manifest_rejects_a_deleted_required_artifact() {
        let fixture = write_run_fixture();
        fs::remove_file(fixture.dir.path().join("clean_collider.glb")).unwrap();
        reject(&fixture, "is not a regular file inside the run directory");
    }

    #[test]
    fn manifest_rejects_a_duplicate_artifact_entry() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        let first = manifest["artifacts"][0].clone();
        manifest["artifacts"].as_array_mut().unwrap().push(first);
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "registered more than once");
    }

    #[test]
    fn manifest_rejects_path_traversal() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["artifacts"][0]["path"] = serde_json::json!("../clean_master.glb");
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "not a regular file inside the run directory");
    }

    #[test]
    fn manifest_rejects_an_unregistered_glb() {
        let fixture = write_run_fixture();
        fs::write(fixture.dir.path().join("old_run_copy.glb"), b"stale").unwrap();
        reject(&fixture, "unregistered GLB deliverable");
    }

    #[test]
    fn manifest_rejects_a_missing_attestation() {
        let fixture = write_run_fixture();
        fs::remove_file(fixture.dir.path().join(ATTESTATION_FILENAME)).unwrap();
        reject(&fixture, "run attestation is missing");
    }

    #[test]
    fn manifest_rejects_a_tampered_attestation() {
        let fixture = write_run_fixture();
        let path = fixture.dir.path().join(ATTESTATION_FILENAME);
        let mut attestation: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        attestation["manifest"]["sha256"] = serde_json::json!("2".repeat(64));
        fs::write(&path, serde_json::to_vec(&attestation).unwrap()).unwrap();
        reject(&fixture, "attestation's manifest digest does not match");
    }

    #[test]
    fn manifest_rejects_wrong_json_types() {
        let fixture = write_run_fixture();
        let mut manifest = fixture.manifest.clone();
        manifest["artifacts"] = serde_json::json!({});
        rewrite_manifest(&fixture, &manifest);
        reject(&fixture, "registers no artifacts");
    }

    #[test]
    fn processing_report_rejects_failed_status() {
        let report = serde_json::json!({
            "final_status": "FAILED",
            "errors": ["Error: Cannot apply to a multi user"]
        });
        let problem = processing_report_problem(&report, Some(1024));
        assert!(problem.is_some());
        assert!(problem.unwrap().contains("Cannot apply to a multi user"));
    }

    fn clean_stats(objects: u64) -> serde_json::Value {
        let per_object: serde_json::Map<String, serde_json::Value> = (0..objects)
            .map(|index| (format!("Obj{index}"), serde_json::json!(0)))
            .collect();
        serde_json::json!({
            "objects_cleaned": objects,
            "loose_vertices_by_object": per_object,
            "isolation_failures": [],
            "cross_object_mutations": [],
        })
    }

    fn repair_stats(objects: u64) -> serde_json::Value {
        serde_json::json!({
            "object_count": objects,
            "transforms_applied": objects,
            "transforms_skipped_multi_user": [],
            "transform_apply_failures": [],
            "normals_recalculated": objects,
            "operator_failures": [],
            "isolation_failures": [],
            "cross_object_mutations": [],
        })
    }

    /// A report that claims success with a consistent placement block, so the
    /// tests below differ only in the evidence they are challenging.
    fn ready_report(placement: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "stages": {
                "import": {"status": "completed", "stats": {"object_count": 2}},
                "analyze": {"status": "completed", "analysis": {"objects_after": 2}},
                "clean": {"status": "completed", "stats": clean_stats(2)},
                "repair": {"status": "completed", "stats": repair_stats(2)},
                "normalization": {"status": "completed", "details": {
                    "objects": 2,
                    "mesh_objects": ["A", "B"],
                    "placement": placement,
                }},
            },
        })
    }

    fn valid_placement() -> serde_json::Value {
        serde_json::json!({
            "policy": "nexora-placement/1.0",
            "tolerance": 2.2e-6,
            "max_error": 7.45e-9,
            "objects_checked": 2,
            "objects_passed": 2,
            "objects_failed": 0,
            "objects_verified": ["A", "B"],
            "per_object": [
                {"object": "A", "passed": true, "error": 7.45e-9},
                {"object": "B", "passed": true, "error": 7.45e-9},
            ],
            "offset": [0.0, 0.0, 5.6e-8],
            "bounds_valid": true,
            "geometry_unchanged": true,
            "failures": [],
        })
    }

    #[test]
    fn processing_report_requires_the_master_it_claims() {
        let report = ready_report(valid_placement());
        assert!(processing_report_problem(&report, None).is_some());
        assert!(processing_report_problem(&report, Some(0)).is_some());
        assert!(processing_report_problem(&report, Some(2048)).is_none());
    }

    #[test]
    fn processing_report_requires_placement_evidence() {
        let report = serde_json::json!({"final_status": "READY_FOR_REVIEW"});
        let problem = processing_report_problem(&report, Some(2048))
            .expect("a success claim without placement evidence must be rejected");
        assert!(problem.contains("placement evidence"), "{problem}");
    }

    #[test]
    fn processing_report_rejects_a_placement_error_above_tolerance() {
        let mut placement = valid_placement();
        placement["max_error"] = serde_json::json!(1e-3);
        let problem = processing_report_problem(&ready_report(placement), Some(2048))
            .expect("a placement error above the tolerance must be rejected");
        assert!(problem.contains("exceeds"), "{problem}");
    }

    #[test]
    fn processing_report_rejects_changed_geometry_or_missing_objects() {
        let mut placement = valid_placement();
        placement["geometry_unchanged"] = serde_json::json!(false);
        assert!(
            processing_report_problem(&ready_report(placement), Some(2048)).is_some(),
            "changed geometry must be rejected"
        );

        let mut incomplete = valid_placement();
        incomplete["objects_verified"] = serde_json::json!(["A"]);
        let problem = processing_report_problem(&ready_report(incomplete), Some(2048))
            .expect("incomplete per-object evidence must be rejected");
        assert!(problem.contains("verifies 1 of 2"), "{problem}");
    }

    #[test]
    fn processing_report_rejects_a_non_finite_or_negative_tolerance() {
        let mut placement = valid_placement();
        placement["tolerance"] = serde_json::json!(-1.0);
        assert!(processing_report_problem(&ready_report(placement), Some(2048)).is_some());

        let mut nan_error = valid_placement();
        nan_error["max_error"] = serde_json::json!(f64::NAN);
        assert!(processing_report_problem(&ready_report(nan_error), Some(2048)).is_some());
    }

    fn failure_row() -> serde_json::Value {
        serde_json::json!([{"object": "B", "stage": "repair", "reason": "injected"}])
    }

    #[test]
    fn processing_report_rejects_every_stage_failure_array() {
        let cases: [(&str, &str); 6] = [
            ("clean", "isolation_failures"),
            ("repair", "isolation_failures"),
            ("repair", "transform_apply_failures"),
            ("repair", "operator_failures"),
            ("clean", "cross_object_mutations"),
            ("repair", "cross_object_mutations"),
        ];
        for (stage, field) in cases {
            let mut report = ready_report(valid_placement());
            report["stages"][stage]["stats"][field] = failure_row();
            let problem = processing_report_problem(&report, Some(2048))
                .expect("a non-empty stage failure array must reject the run");
            assert!(problem.contains(field), "{stage}.{field}: {problem}");
        }
    }

    #[test]
    fn processing_report_rejects_a_missing_failure_array() {
        let mut report = ready_report(valid_placement());
        report["stages"]["repair"]["stats"]
            .as_object_mut()
            .unwrap()
            .remove("operator_failures");
        let problem = processing_report_problem(&report, Some(2048))
            .expect("a missing failure array is not a success");
        assert!(problem.contains("operator_failures"), "{problem}");
    }

    #[test]
    fn processing_report_rejects_incomplete_processing_counts() {
        let mut one_cleaned = ready_report(valid_placement());
        one_cleaned["stages"]["clean"]["stats"]["objects_cleaned"] = serde_json::json!(1);
        let problem = processing_report_problem(&one_cleaned, Some(2048))
            .expect("a short clean counter must be rejected");
        assert!(problem.contains("processed 1 of 2"), "{problem}");

        let mut one_transformed = ready_report(valid_placement());
        one_transformed["stages"]["repair"]["stats"]["transforms_applied"] =
            serde_json::json!(1);
        let problem = processing_report_problem(&one_transformed, Some(2048))
            .expect("an unaccounted object must be rejected");
        assert!(problem.contains("accounted for 1 of 2"), "{problem}");

        let mut one_normalled = ready_report(valid_placement());
        one_normalled["stages"]["repair"]["stats"]["normals_recalculated"] =
            serde_json::json!(1);
        let problem = processing_report_problem(&one_normalled, Some(2048))
            .expect("a short normals counter must be rejected");
        assert!(problem.contains("re-normalled 1 of 2"), "{problem}");
    }

    #[test]
    fn processing_report_rejects_disagreeing_object_counts() {
        let mut report = ready_report(valid_placement());
        report["stages"]["analyze"]["analysis"]["objects_after"] = serde_json::json!(3);
        let problem = processing_report_problem(&report, Some(2048))
            .expect("stages that disagree about the object count must be rejected");
        assert!(problem.contains("disagree"), "{problem}");

        let mut missing = ready_report(valid_placement());
        missing["stages"]["import"]["stats"]
            .as_object_mut()
            .unwrap()
            .remove("object_count");
        assert!(processing_report_problem(&missing, Some(2048)).is_some());
    }

    #[test]
    fn processing_report_accepts_a_documented_shared_datablock_skip() {
        let mut report = ready_report(valid_placement());
        report["stages"]["repair"]["stats"]["transforms_applied"] = serde_json::json!(1);
        report["stages"]["repair"]["stats"]["transforms_skipped_multi_user"] =
            serde_json::json!([{"object": "B", "mesh": "MeshB"}]);
        assert!(
            processing_report_problem(&report, Some(2048)).is_none(),
            "a documented skip accounts for its object"
        );
        report["stages"]["repair"]["stats"]["transforms_skipped_multi_user"] =
            serde_json::json!([{"object": "B"}, {"object": "B"}]);
        assert!(
            processing_report_problem(&report, Some(2048)).is_some(),
            "two skips for two objects with one transform is still consistent, but a forged pair must not pass"
        );
    }

    #[test]
    fn processing_report_rejects_contradictory_placement_rows() {
        let mut placement = valid_placement();
        placement["per_object"] = serde_json::json!([
            {"object": "A", "passed": true, "error": 7.45e-9},
            {"object": "B", "passed": false, "error": 1e-3},
        ]);
        let problem = processing_report_problem(&ready_report(placement), Some(2048))
            .expect("rows that contradict the summary must be rejected");
        assert!(problem.contains("pass(es)"), "{problem}");

        let mut short = valid_placement();
        short["per_object"] = serde_json::json!([{"object": "A", "passed": true, "error": 7.45e-9}]);
        assert!(processing_report_problem(&ready_report(short), Some(2048)).is_some());

        let mut duplicate = valid_placement();
        duplicate["per_object"] = serde_json::json!([
            {"object": "A", "passed": true, "error": 7.45e-9},
            {"object": "A", "passed": true, "error": 7.45e-9},
        ]);
        assert!(processing_report_problem(&ready_report(duplicate), Some(2048)).is_some());
    }

    #[test]
    fn processing_report_unknown_status_is_a_failure() {
        let report = serde_json::json!({});
        assert!(processing_report_problem(&report, Some(2048)).is_some());
    }

    #[test]
    fn test_default_config() {
        let config = BlenderProcessingConfig::default();
        assert!(
            config
                .blender_executable
                .to_string_lossy()
                .contains("Blender")
        );
    }

    /// A child that lives for roughly a second on every platform the app ships
    /// for, so the wait loop is exercised against a real process.
    fn sleeping_child() -> std::process::Child {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "ping -n 2 127.0.0.1 >NUL"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "sleep 1"]);
            command
        };
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn test child")
    }

    /// The wait still returns the child's real exit status: it replaced
    /// `wait_with_output()`, so a regression here would report a finished pass
    /// as a failure or return before the pass ended.
    #[test]
    fn a_pass_is_waited_for_until_its_child_exits() {
        let mut child = sleeping_child();
        let started = std::time::Instant::now();
        let status = wait_for_child(&mut child, std::time::Duration::from_secs(30))
            .expect("wait must succeed");
        assert!(status.success(), "the child must have run to completion");
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(500),
            "a wait must not return before its child exits"
        );
    }

    /// A wedged pass has to be ended here, because the job's lease is renewable
    /// for as long as the body runs: without this deadline the worker would wait
    /// on a dead child forever and the queue behind it would never move.
    /// A child that lives far longer than the deadline, so "returned at the
    /// deadline" and "returned when the child exited" are unmistakably
    /// different facts even on a loaded machine.
    fn long_running_child() -> std::process::Child {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            // ~5 s: ping sends one echo per second.
            command.args(["/C", "ping -n 6 127.0.0.1 >NUL"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "sleep 5"]);
            command
        };
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn test child")
    }

    #[test]
    fn a_pass_that_outlives_its_deadline_is_killed() {
        let deadline = std::time::Duration::from_millis(300);
        let mut child = long_running_child();
        let started = std::time::Instant::now();
        let error = wait_for_child(&mut child, deadline).expect_err("the pass must time out");
        let elapsed = started.elapsed();

        assert!(
            matches!(error, BlenderAdapterError::TimedOut(given) if given == deadline),
            "a deadline overrun must be reported as a timeout, got {error:?}"
        );
        // The child would run for ~5 s, so finishing well inside that window
        // proves the wait ended at its deadline rather than at the child's exit.
        // The bound is deliberately generous: a thread that sleeps 250 ms per
        // poll can be descheduled for seconds on a machine running the whole
        // suite, and the fact under test is "did not wait for the child", not
        // the scheduler's latency. The old 900 ms bound asserted the clock, not
        // the behaviour, and failed when the suite saturated the CPU.
        assert!(
            elapsed >= deadline && elapsed < std::time::Duration::from_millis(2_500),
            "the wait must end at its deadline, not when the child exits, took {elapsed:?}"
        );
        // Killed and reaped: no child left running, no zombie.
        assert!(
            child.try_wait().unwrap().is_some(),
            "the timed-out child must be reaped, not left running"
        );
    }

    /// The deadline is a policy value, not a wall-clock estimate: the error
    /// must report exactly the deadline the caller configured, and the child
    /// must be terminated and reaped immediately afterwards. This is separate
    /// from the timing bound above, so a slow machine can never hide a wrong
    /// deadline being used.
    #[test]
    fn the_configured_deadline_is_reported_and_its_child_is_terminated() {
        let deadline = std::time::Duration::from_millis(1);
        let mut child = long_running_child();
        let error = wait_for_child(&mut child, deadline).expect_err("a 1 ms deadline must time out");
        assert!(
            matches!(error, BlenderAdapterError::TimedOut(given) if given == deadline),
            "the reported deadline must be the configured one, got {error:?}"
        );
        // Reaped means the process handle observes an exit; a child left
        // running would return None here.
        assert!(
            child.try_wait().unwrap().is_some(),
            "a timed-out child must be terminated and reaped"
        );
        // Waiting again is not an error and does not hang: the handle is done.
        assert!(child.try_wait().is_ok());
    }

    // ------------------------------------------------------------------
    // Packing evidence
    // ------------------------------------------------------------------

    /// The packing block the producer writes, with every count it must state.
    /// The numbers are the delivered 1.4.0 run's own values.
    fn valid_packing_block() -> serde_json::Value {
        serde_json::json!({
            "accepted": true,
            "reasons": [],
            "island_count": 12151,
            "object_count": 49,
            "instances": 49,
            "faces": 1250146,
            "loops": 3750438,
            "strategy": "global_shelf",
            "padding_texels": 2.0,
            "min_gap_at_least_texels": 2.0,
            "overlap_texels": 0,
            "min_coverage": 0.2919,
            "min_coverage_required": 0.25,
            "resolution": 1024,
            "degenerate_islands": 0,
            "objects": (0..49)
                .map(|index| serde_json::json!({"object": format!("Mesh_{index}")}))
                .collect::<Vec<_>>(),
        })
    }

    /// The single-object shape `stage_lightmap_uvs` writes: one instance.
    fn single_object_packing_block() -> serde_json::Value {
        let mut block = valid_packing_block();
        block["strategy"] = serde_json::json!("per_object");
        block["instances"] = serde_json::json!(1);
        block["object_count"] = serde_json::json!(1);
        block["faces"] = serde_json::json!(12);
        block["loops"] = serde_json::json!(36);
        block["island_count"] = serde_json::json!(1);
        block["objects"] = serde_json::json!([{"object": "Board"}]);
        block
    }

    #[test]
    fn a_complete_packing_block_is_accepted_for_both_strategies() {
        assert_eq!(packing_evidence_problem(&valid_packing_block()), None);
        assert_eq!(packing_evidence_problem(&single_object_packing_block()), None);
    }

    /// The Stage 6 defect: the single-object block omitted the size of what it
    /// packed, and nothing failed. Each count must be load-bearing.
    #[test]
    fn a_packing_block_without_its_counts_is_refused() {
        for (key, needle) in [
            ("object_count", "no objects"),
            ("instances", "no instances"),
            ("faces", "no faces"),
            ("loops", "no loops"),
            ("island_count", "no islands"),
        ] {
            let mut block = single_object_packing_block();
            block.as_object_mut().unwrap().remove(key);
            let problem = packing_evidence_problem(&block).unwrap_or_default();
            assert!(problem.contains(needle), "{key} removed: {problem:?}");
        }
    }

    #[test]
    fn a_packing_block_with_a_wrong_typed_count_is_refused() {
        for bad in [
            serde_json::json!(null),
            serde_json::json!("49"),
            serde_json::json!(49.0),
            serde_json::json!(-1),
        ] {
            let mut block = valid_packing_block();
            block["object_count"] = bad.clone();
            assert!(
                packing_evidence_problem(&block).is_some(),
                "object_count {bad:?} must be refused"
            );
        }
        let mut block = valid_packing_block();
        block["loops"] = serde_json::json!(null);
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("no loops"));
    }

    #[test]
    fn inconsistent_packing_counts_are_refused() {
        let mut block = valid_packing_block();
        block["object_count"] = serde_json::json!(50);
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("packed object(s)"));

        let mut block = valid_packing_block();
        block["loops"] = serde_json::json!(3 * 1250146 - 1);
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("three loops per face"));

        let mut block = valid_packing_block();
        block["objects"] = serde_json::json!([{"object": "Board"}]);
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("object row(s)"));

        let mut block = valid_packing_block();
        block.as_object_mut().unwrap().remove("objects");
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("enumerate"));

        let mut block = valid_packing_block();
        block["strategy"] = serde_json::json!("shelf_pack");
        assert!(packing_evidence_problem(&block)
            .unwrap_or_default()
            .contains("strategy"));
    }
}
