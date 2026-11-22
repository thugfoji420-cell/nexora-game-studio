//! Re-materialize an existing mesh.
//!
//! The free procedural recipes already existed, but only while creating a new
//! asset. This module applies them to an asset that already exists: Blender
//! imports the source GLB, replaces its materials with a node graph and exports
//! a NEW file. The source asset is only read; geometry is measured before and
//! after and a pass that changes it is refused rather than registered.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::blender_adapter::{self, BlenderProcessingConfig};
use crate::creation_factory::MaterialPreset;
use crate::project::ProjectState;

pub const REMATERIALIZE_JOB_TYPE: &str = "material.rematerialize";
pub const SCHEMA_VERSION: u32 = 1;
pub const PROVIDER_ID: &str = "nexora.procedural";
pub const PROVIDER_VERSION: &str = "blender-rematerialize-v1";
/// Material replacement must not move geometry; 1 mm is already generous for a
/// float round-trip through glTF.
const DIMENSION_TOLERANCE_M: f32 = 0.001;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialSettings {
    pub preset: MaterialPreset,
    /// `#RRGGBB`, or empty to use the recipe's own colour.
    #[serde(default)]
    pub base_color: String,
    /// `None` keeps the recipe's value; `Some` overrides it.
    #[serde(default)]
    pub roughness: Option<f32>,
    #[serde(default)]
    pub metallic: Option<f32>,
    #[serde(default)]
    pub noise_scale: Option<f32>,
    #[serde(default)]
    pub bump_strength: Option<f32>,
    #[serde(default)]
    pub wear: f32,
    #[serde(default)]
    pub variation: u32,
}

impl MaterialSettings {
    pub fn preset_only(preset: MaterialPreset) -> Self {
        Self {
            preset,
            base_color: String::new(),
            roughness: None,
            metallic: None,
            noise_scale: None,
            bump_strength: None,
            wear: 0.0,
            variation: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RematerializeSpec {
    pub schema_version: u32,
    pub source_asset_id: String,
    pub material: MaterialSettings,
}

pub fn validate_spec(spec: &RematerializeSpec) -> Result<(), String> {
    if spec.schema_version != SCHEMA_VERSION {
        return Err("spec schemaVersion must be 1".into());
    }
    if spec.source_asset_id.trim().is_empty() {
        return Err("choose a source asset".into());
    }
    for (name, value) in [
        ("roughness", spec.material.roughness),
        ("metallic", spec.material.metallic),
        ("bumpStrength", spec.material.bump_strength),
        ("wear", Some(spec.material.wear)),
    ] {
        if let Some(value) = value
            && (!value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            return Err(format!("{name} must be between 0 and 1"));
        }
    }
    if let Some(scale) = spec.material.noise_scale
        && (!scale.is_finite() || !(0.1..=200.0).contains(&scale))
    {
        return Err("noiseScale must be between 0.1 and 200".into());
    }
    let color = spec.material.base_color.trim();
    if !color.is_empty()
        && (color.len() != 7
            || !color.starts_with('#')
            || !color[1..].chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err("baseColor must be a #RRGGBB hex colour".into());
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeometryStats {
    pub objects: u64,
    pub meshes: u64,
    pub vertices: u64,
    pub triangles: u64,
    #[serde(default)]
    pub material_slots: u64,
    #[serde(rename = "dimensions")]
    pub dimensions: Dimensions,
    #[serde(default)]
    pub uvs_present: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dimensions {
    pub width: f32,
    pub height: f32,
    pub depth: f32,
}

/// Geometry may not change when only materials are replaced.
///
/// Counts must match exactly and every bounding dimension within 1 mm. Material
/// slots are allowed to change: replacing a multi-slot setup with one recipe is
/// the point of the pass.
pub fn geometry_preserved(before: &GeometryStats, after: &GeometryStats) -> Result<(), String> {
    if before.meshes != after.meshes {
        return Err(format!(
            "mesh count changed from {} to {}",
            before.meshes, after.meshes
        ));
    }
    if before.vertices != after.vertices {
        return Err(format!(
            "vertex count changed from {} to {}",
            before.vertices, after.vertices
        ));
    }
    if before.triangles != after.triangles {
        return Err(format!(
            "triangle count changed from {} to {}",
            before.triangles, after.triangles
        ));
    }
    for (name, a, b) in [
        ("width", before.dimensions.width, after.dimensions.width),
        ("height", before.dimensions.height, after.dimensions.height),
        ("depth", before.dimensions.depth, after.dimensions.depth),
    ] {
        if (a - b).abs() > DIMENSION_TOLERANCE_M {
            return Err(format!(
                "{name} changed from {a:.4} m to {b:.4} m; the material pass must not move geometry"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum RematerializeError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("Blender is not available: {0}")]
    BlenderUnavailable(String),
    #[error("the material pass failed: {0}")]
    BlenderFailed(String),
    #[error("the material pass was refused: {0}")]
    GeometryChanged(String),
    #[error("the material pass produced no usable model: {0}")]
    InvalidOutput(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl RematerializeError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "REMATERIALIZE_INVALID_INPUT",
            Self::BlenderUnavailable(_) => "REMATERIALIZE_BLENDER_UNAVAILABLE",
            Self::BlenderFailed(_) => "REMATERIALIZE_BLENDER_FAILED",
            Self::GeometryChanged(_) => "REMATERIALIZE_GEOMETRY_CHANGED",
            Self::InvalidOutput(_) => "REMATERIALIZE_INVALID_OUTPUT",
            Self::Database(_) => "REMATERIALIZE_DATABASE_ERROR",
            Self::Io(_) => "REMATERIALIZE_IO_ERROR",
            Self::Json(_) => "REMATERIALIZE_INVALID_SPEC",
        }
    }

    /// Free and local: a Blender failure is safe to retry, but a pass that
    /// changed geometry must not be repeated blindly.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::BlenderFailed(_))
    }
}

pub fn resolve_script_path() -> Result<PathBuf, RematerializeError> {
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_rematerialize.py"),
        PathBuf::from("blender/nexora_rematerialize.py"),
        PathBuf::from("../src-tauri/blender/nexora_rematerialize.py"),
        PathBuf::from("../../src-tauri/blender/nexora_rematerialize.py"),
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
            .join("nexora_rematerialize.py");
        if resource.exists() {
            return Ok(resource);
        }
    }
    Err(RematerializeError::BlenderUnavailable(
        "nexora_rematerialize.py was not found beside the application".into(),
    ))
}

/// Read the source asset's GLB path. Only a `model3d` asset is eligible: a
/// texture or image cannot be re-materialized.
pub fn source_path(project: &ProjectState, asset_id: &str) -> Result<(PathBuf, String), RematerializeError> {
    let db = project.db.lock().unwrap();
    let row = db
        .query_row(
            "SELECT managed_master_path, media_kind, original_filename FROM assets \
             WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .map_err(|_| RematerializeError::InvalidInput("source asset not found".into()))?;
    if row.1 != "model3d" {
        return Err(RematerializeError::InvalidInput(
            "only 3D model assets can be re-materialized".into(),
        ));
    }
    let path = PathBuf::from(&row.0);
    if !path.exists() {
        return Err(RematerializeError::InvalidInput(
            "the source model file is missing from the project".into(),
        ));
    }
    Ok((path, row.2))
}

pub fn record_failure(project: &ProjectState, job_id: &str, error: &RematerializeError) {
    let db = project.db.lock().unwrap();
    let now = crate::material_texture::now_ms();
    let _ = db.execute(
        "UPDATE material_rematerialize_jobs SET stage='failed', error_code=?2, error_message=?3, \
                updated_at_ms=?4 WHERE job_id=?1",
        rusqlite::params![job_id, error.code(), error.to_string(), now],
    );
}

fn stage(project: &ProjectState, job_id: &str, value: &str, progress: u32) {
    let db = project.db.lock().unwrap();
    let now = crate::material_texture::now_ms();
    let _ = db.execute(
        "UPDATE jobs SET progress=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, progress as i64, now],
    );
    let _ = db.execute(
        "UPDATE material_rematerialize_jobs SET stage=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, value, now],
    );
}

struct PassOutcome {
    output: PathBuf,
    report: serde_json::Value,
    log_path: PathBuf,
}

fn run_blender_pass(
    project: &ProjectState,
    job_id: &str,
    spec: &RematerializeSpec,
    source: &Path,
) -> Result<PassOutcome, RematerializeError> {
    let job = uuid::Uuid::parse_str(job_id)
        .map_err(|_| RematerializeError::InvalidInput("invalid job id".into()))?;
    let dir = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job.to_string())
        .join("rematerialize");
    std::fs::create_dir_all(&dir)?;
    let output = dir.join("rematerialized.glb");
    let report_path = dir.join("rematerialize_report.json");
    let log_path = dir.join("rematerialize.log");
    let spec_path = dir.join("spec.json");
    std::fs::write(
        &spec_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "sourcePath": source,
            "preset": spec.material.preset.as_str(),
            "baseColor": spec.material.base_color,
            "roughness": spec.material.roughness,
            "metallic": spec.material.metallic,
            "noiseScale": spec.material.noise_scale,
            "bumpStrength": spec.material.bump_strength,
            "wear": spec.material.wear,
            "variation": spec.material.variation,
        }))?,
    )?;
    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&report_path);

    let config = BlenderProcessingConfig::default();
    let blender = blender_adapter::resolve_blender_executable(Some(&config.blender_executable))
        .map_err(|error| RematerializeError::BlenderUnavailable(error.to_string()))?;
    let script = resolve_script_path()?;

    let mut cmd = Command::new(&blender);
    cmd.arg("--background")
        .arg("--factory-startup")
        .arg("--python")
        .arg(&script)
        .arg("--")
        .arg("--spec")
        .arg(&spec_path)
        .arg("--output")
        .arg(&output)
        .arg("--report")
        .arg(&report_path)
        .arg("--log")
        .arg(&log_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    let deadline = std::time::Duration::from_secs(config.timeout_seconds.min(600));
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let report = std::fs::read_to_string(&report_path).unwrap_or_default();
                let detail = serde_json::from_str::<serde_json::Value>(&report)
                    .ok()
                    .and_then(|value| {
                        value["errors"]
                            .as_array()
                            .and_then(|errors| errors.first())
                            .and_then(|first| first.as_str())
                            .map(|text| text.to_string())
                    })
                    .unwrap_or_else(|| format!("Blender exited with {status:?}"));
                return Err(RematerializeError::BlenderFailed(detail));
            }
            break;
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RematerializeError::BlenderFailed(
                "the material pass exceeded its deadline".into(),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    let report: serde_json::Value = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    if report["status"].as_str() != Some("COMPLETED") {
        return Err(RematerializeError::BlenderFailed(
            report["errors"]
                .as_array()
                .and_then(|errors| errors.first())
                .and_then(|value| value.as_str())
                .unwrap_or("the material pass did not report COMPLETED")
                .to_string(),
        ));
    }
    let bytes = std::fs::read(&output)?;
    if bytes.len() < 1024 || !bytes.starts_with(b"glTF") {
        return Err(RematerializeError::InvalidOutput(
            "the pass wrote no valid GLB".into(),
        ));
    }
    Ok(PassOutcome {
        output,
        report,
        log_path,
    })
}

/// Apply a recipe to a copy of an existing asset.
pub fn execute(
    project: &ProjectState,
    job_id: &str,
    spec: &RematerializeSpec,
) -> Result<(), RematerializeError> {
    validate_spec(spec).map_err(RematerializeError::InvalidInput)?;
    let (source, source_name) = source_path(project, &spec.source_asset_id)?;
    stage(project, job_id, "applying_material", 15);
    let outcome = run_blender_pass(project, job_id, spec, &source)?;
    stage(project, job_id, "validating_output", 70);

    let before: GeometryStats = serde_json::from_value(outcome.report["before"].clone())
        .map_err(|_| RematerializeError::InvalidOutput("the pass reported no source geometry".into()))?;
    let after: GeometryStats = serde_json::from_value(outcome.report["after"].clone())
        .map_err(|_| RematerializeError::InvalidOutput("the pass reported no output geometry".into()))?;
    geometry_preserved(&before, &after).map_err(RematerializeError::GeometryChanged)?;
    if outcome.report["geometryPreserved"].as_bool() != Some(true) {
        return Err(RematerializeError::GeometryChanged(
            "the pass reported that geometry changed".into(),
        ));
    }

    let bytes = std::fs::read(&outcome.output)?;
    register(project, job_id, spec, &source_name, &before, &after, &outcome, &bytes)?;
    stage(project, job_id, "completed", 100);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn register(
    project: &ProjectState,
    job_id: &str,
    spec: &RematerializeSpec,
    source_name: &str,
    before: &GeometryStats,
    after: &GeometryStats,
    outcome: &PassOutcome,
    bytes: &[u8],
) -> Result<(), RematerializeError> {
    let asset_id = uuid::Uuid::now_v7().to_string();
    let masters = project.root.join("assets").join("masters");
    std::fs::create_dir_all(&masters)?;
    let master = masters.join(format!("{asset_id}.glb"));
    let temp = masters.join(format!(".{asset_id}.glb.tmp"));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, &master)?;
    let checksum = format!("{:x}", Sha256::digest(bytes));
    let now = crate::material_texture::now_ms();
    let stem = Path::new(source_name)
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "asset".into());
    let name = format!("{stem}-{}.glb", spec.material.preset.as_str());
    let settings = serde_json::json!({
        "schemaVersion": 1,
        "mode": "rematerialize",
        "generator": PROVIDER_VERSION,
        "preset": spec.material.preset.as_str(),
        "parameters": spec.material,
        "sourceAssetId": spec.source_asset_id,
        "geometryBefore": before,
        "geometryAfter": after,
        "blenderVersion": outcome.report["blenderVersion"],
        "reportPath": outcome.report.to_string(),
    });

    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, \
                    file_size, checksum, imported_at_ms, status, source_type, media_kind, \
                    media_container, media_format, validation_level, processing_status) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,'ready','generated','model3d','GLB','glTF 2.0',\
                    'structural','ready_for_review')",
            rusqlite::params![
                asset_id,
                project.manifest.project_id,
                name,
                master.to_string_lossy(),
                bytes.len() as u64,
                checksum,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO asset_provenance (asset_id, parent_asset_id, source_type, provider_id, \
                    provider_version, model_identifier, provider_license_state, provider_license_ref, \
                    model_license_state, model_license_ref, commercial_use_allowed, prompt, \
                    negative_prompt, actual_seed, generation_settings_version, \
                    generation_settings_json, generating_job_id, generated_at_ms) \
             VALUES (?1,?2,'generated',?3,?4,'blender-rematerialize','known','https://www.blender.org/about/license/',\
                    'known','https://www.blender.org/about/license/',1,?5,NULL,?6,1,?7,?8,?9)",
            rusqlite::params![
                asset_id,
                spec.source_asset_id,
                PROVIDER_ID,
                PROVIDER_VERSION,
                format!(
                    "{} material re-applied to an existing mesh",
                    spec.material.preset.as_str()
                ),
                spec.material.variation as i64,
                settings.to_string(),
                job_id,
                now,
            ],
        )?;
        tx.execute(
            "UPDATE material_rematerialize_jobs SET asset_id=?2, output_glb_path=?3, report_path=?4, \
                    log_path=?5, geometry_before_json=?6, geometry_after_json=?7, stage='completed', \
                    updated_at_ms=?8 WHERE job_id=?1",
            rusqlite::params![
                job_id,
                asset_id,
                master.to_string_lossy(),
                outcome
                    .output
                    .parent()
                    .map(|dir| dir.join("rematerialize_report.json").to_string_lossy().to_string()),
                outcome.log_path.to_string_lossy(),
                serde_json::to_string(before)?,
                serde_json::to_string(after)?,
                now,
            ],
        )?;
        tx.commit()?;
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RematerializeJobDetails {
    pub job_id: String,
    pub source_asset_id: String,
    pub preset: String,
    pub stage: String,
    pub material: Option<MaterialSettings>,
    pub asset_id: Option<String>,
    pub output_glb_path: Option<String>,
    pub report_path: Option<String>,
    pub log_path: Option<String>,
    pub geometry_before: Option<GeometryStats>,
    pub geometry_after: Option<GeometryStats>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

pub fn job_details(project: &ProjectState, job_id: &str) -> Option<RematerializeJobDetails> {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT source_asset_id, preset, stage, params_json, asset_id, output_glb_path, \
                report_path, log_path, geometry_before_json, geometry_after_json, \
                error_code, error_message \
         FROM material_rematerialize_jobs WHERE job_id=?1",
        [job_id],
        |row| {
            let params: String = row.get(3)?;
            let before: Option<String> = row.get(8)?;
            let after: Option<String> = row.get(9)?;
            Ok(RematerializeJobDetails {
                job_id: job_id.to_string(),
                source_asset_id: row.get(0)?,
                preset: row.get(1)?,
                stage: row.get(2)?,
                material: serde_json::from_str(&params).ok(),
                asset_id: row.get(4)?,
                output_glb_path: row.get(5)?,
                report_path: row.get(6)?,
                log_path: row.get(7)?,
                geometry_before: before.and_then(|text| serde_json::from_str(&text).ok()),
                geometry_after: after.and_then(|text| serde_json::from_str(&text).ok()),
                error_code: row.get(10)?,
                error_message: row.get(11)?,
            })
        },
    )
    .ok()
}

/// Recipes the UI offers, with whether they exist in the Blender script.
pub fn presets() -> Vec<&'static str> {
    crate::creation_factory::material_presets()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(vertices: u64, triangles: u64, width: f32) -> GeometryStats {
        GeometryStats {
            objects: 1,
            meshes: 1,
            vertices,
            triangles,
            material_slots: 1,
            dimensions: Dimensions {
                width,
                height: 2.0,
                depth: 3.0,
            },
            uvs_present: true,
        }
    }

    fn spec() -> RematerializeSpec {
        RematerializeSpec {
            schema_version: 1,
            source_asset_id: "asset-1".into(),
            material: MaterialSettings::preset_only(MaterialPreset::Stone),
        }
    }

    #[test]
    fn accepts_a_preset_only_spec() {
        assert!(validate_spec(&spec()).is_ok());
    }

    #[test]
    fn refuses_unbounded_shader_parameters() {
        let mut invalid = spec();
        invalid.material.roughness = Some(1.5);
        assert!(validate_spec(&invalid).is_err());
        invalid.material.roughness = Some(0.4);
        invalid.material.metallic = Some(-0.1);
        assert!(validate_spec(&invalid).is_err());
        invalid.material.metallic = Some(1.0);
        invalid.material.noise_scale = Some(0.0);
        assert!(validate_spec(&invalid).is_err());
        invalid.material.noise_scale = Some(12.0);
        invalid.material.wear = 2.0;
        assert!(validate_spec(&invalid).is_err());
        invalid.material.wear = 0.3;
        invalid.material.base_color = "red".into();
        assert!(validate_spec(&invalid).is_err());
        invalid.material.base_color = "#112233".into();
        assert!(validate_spec(&invalid).is_ok());
    }

    #[test]
    fn refuses_an_empty_source_or_wrong_schema() {
        let mut invalid = spec();
        invalid.source_asset_id = "  ".into();
        assert!(validate_spec(&invalid).is_err());
        let mut invalid = spec();
        invalid.schema_version = 2;
        assert!(validate_spec(&invalid).is_err());
    }

    #[test]
    fn geometry_comparison_accepts_only_identical_meshes() {
        let before = stats(100, 180, 1.5);
        assert!(geometry_preserved(&before, &stats(100, 180, 1.5)).is_ok());
        assert!(geometry_preserved(&before, &stats(101, 180, 1.5)).is_err());
        assert!(geometry_preserved(&before, &stats(100, 181, 1.5)).is_err());
        let mut renumbered = stats(100, 180, 1.5);
        renumbered.meshes = 2;
        assert!(geometry_preserved(&before, &renumbered).is_err());
        let mut scaled = stats(100, 180, 1.5);
        scaled.dimensions.width = 1.6;
        assert!(geometry_preserved(&before, &scaled).is_err());
        // The material replacement is allowed to collapse material slots.
        let mut fewer_slots = stats(100, 180, 1.5);
        fewer_slots.material_slots = 1;
        assert!(geometry_preserved(&before, &fewer_slots).is_ok());
    }

    #[test]
    fn a_tiny_float_round_trip_is_tolerated() {
        let before = stats(100, 180, 1.5);
        let mut after = stats(100, 180, 1.5);
        after.dimensions.width = 1.5004;
        assert!(geometry_preserved(&before, &after).is_ok());
    }

    #[test]
    fn preset_only_settings_leave_recipe_defaults_alone() {
        let settings = MaterialSettings::preset_only(MaterialPreset::Wood);
        assert_eq!(settings.roughness, None);
        assert_eq!(settings.noise_scale, None);
        assert!(settings.base_color.is_empty());
    }

    #[test]
    fn every_advertised_preset_is_a_real_recipe() {
        let offered = presets();
        assert_eq!(offered.len(), 13);
        for preset in [
            "wood",
            "weathered_wood",
            "stone",
            "brick",
            "concrete",
            "metal",
            "rusted_metal",
            "plastic",
            "fabric",
            "dirt",
            "sand",
            "snow",
            "painted",
        ] {
            assert!(offered.contains(&preset), "{preset}");
        }
    }

    #[test]
    fn retry_is_only_offered_for_a_transient_blender_failure() {
        assert!(RematerializeError::BlenderFailed("crash".into()).retryable());
        assert!(!RematerializeError::GeometryChanged("moved".into()).retryable());
        assert!(!RematerializeError::InvalidInput("no".into()).retryable());
    }

    #[test]
    fn error_codes_are_stable_and_specific() {
        assert_eq!(
            RematerializeError::GeometryChanged("x".into()).code(),
            "REMATERIALIZE_GEOMETRY_CHANGED"
        );
        assert_eq!(
            RematerializeError::BlenderUnavailable("x".into()).code(),
            "REMATERIALIZE_BLENDER_UNAVAILABLE"
        );
    }
}
