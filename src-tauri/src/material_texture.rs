//! Universal material & texture pipeline.
//!
//! A texture job takes an existing `model3d` asset, an existing image asset that
//! supplies the texture maps, and produces a *new* GLB with a glTF-compatible
//! PBR material. The source model is read-only here: its asset row, file,
//! geometry, transforms, approvals and LOD/collider outputs are never modified.
//!
//! Two things are deliberately explicit rather than implied:
//!
//! * **UV capability.** A model whose primitives all carry `TEXCOORD_0` keeps
//!   its authored layout (`uvMode = require`, Blender refuses to proceed if a
//!   mesh has none). A model without usable UVs is unwrapped by Blender's Smart
//!   UV Project and that method is reported per object — the pass never claims
//!   an authored layout it did not have.
//! * **Map honesty.** Only maps that were actually supplied are wired. The
//!   missing ones are listed in the result, never synthesised.
//!
//! Prompt-to-texture generation needs a provider that can actually do it.
//! [`select_texture_provider`] only offers a provider whose declared capability
//! matches the task; when none is installed the request is blocked with the
//! missing capability named, and no texture is invented.

use crate::blender_adapter;
use crate::hardware::HardwareSnapshot;
use crate::project::ProjectState;
use crate::providers::{Capability, ExecutionMode, ProviderRegistry};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

pub const MATERIAL_TEXTURE_JOB_TYPE: &str = "material.texture";
pub const MATERIAL_TEXTURE_SCHEMA_VERSION: u32 = 1;
/// Resolutions the pipeline implements and can apply without resampling the
/// source texture. 4096 is intentionally absent: the provider surface exposes
/// no 4K texture model, so offering it would be a fake control.
pub const SUPPORTED_RESOLUTIONS: [u32; 3] = [512, 1024, 2048];
pub const STYLE_PRESETS: [&str; 8] = [
    "realistic",
    "stylized",
    "hand_painted",
    "low_poly",
    "cartoon",
    "anime",
    "pbr",
    "custom",
];
pub const SUPPORTED_MAPS: [&str; 6] = [
    "base_color",
    "roughness",
    "metallic",
    "normal",
    "ambient_occlusion",
    "height",
];

#[derive(Debug, Error)]
pub enum MaterialTextureError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("source asset not found")]
    SourceAssetNotFound,
    #[error("texture asset not found")]
    TextureAssetNotFound,
    #[error("source asset is not a model3d asset")]
    SourceNotModel3d,
    #[error("texture asset is not an image asset")]
    TextureNotImage,
    #[error("texture file is missing from disk")]
    TextureFileMissing,
    #[error(
        "prompt-to-texture needs a texture-capable provider; this build has no provider that can \
         generate a texture image, so a texture asset from the library is required"
    )]
    TextureGenerationUnavailable,
    #[error("Blender failed: {0}")]
    Blender(String),
    #[error("material job not found")]
    JobNotFound,
    #[error("job did not produce a textured model")]
    MissingOutput,
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid glTF: {0}")]
    InvalidGlb(String),
}

impl MaterialTextureError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "MATERIAL_INVALID_INPUT",
            Self::SourceAssetNotFound => "MATERIAL_SOURCE_NOT_FOUND",
            Self::TextureAssetNotFound => "MATERIAL_TEXTURE_NOT_FOUND",
            Self::SourceNotModel3d => "MATERIAL_SOURCE_NOT_MODEL3D",
            Self::TextureNotImage => "MATERIAL_TEXTURE_NOT_IMAGE",
            Self::TextureFileMissing => "MATERIAL_TEXTURE_FILE_MISSING",
            Self::TextureGenerationUnavailable => "MATERIAL_PROVIDER_UNAVAILABLE",
            Self::Blender(_) => "MATERIAL_BLENDER_FAILED",
            Self::JobNotFound => "MATERIAL_JOB_NOT_FOUND",
            Self::MissingOutput => "MATERIAL_OUTPUT_MISSING",
            Self::Database(_) => "MATERIAL_DATABASE_ERROR",
            Self::Io(_) => "MATERIAL_IO_ERROR",
            Self::InvalidGlb(_) => "MATERIAL_INVALID_GLB",
        }
    }

    /// Only a killed Blender pass is worth another attempt; a missing texture or
    /// an invalid model repeats exactly.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Blender(_))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialTextureRequest {
    pub schema_version: u32,
    pub source_asset_id: String,
    #[serde(default)]
    pub texture_asset_id: Option<String>,
    #[serde(default)]
    pub prompt: String,
    pub style: String,
    pub resolution: u32,
    pub quality: String,
    #[serde(default = "default_maps")]
    pub maps: Vec<String>,
}

fn default_maps() -> Vec<String> {
    vec!["base_color".into()]
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialTextureJobPayload {
    pub request: MaterialTextureRequest,
    /// Set only when the texture image itself was produced by a provider, so the
    /// textured asset inherits that provenance instead of pretending the texture
    /// was authored in NEXORA.
    #[serde(default)]
    pub texture_provider_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UvInspection {
    pub mesh_count: usize,
    pub primitive_count: usize,
    pub primitives_with_uv: usize,
    pub primitives_without_uv: usize,
    pub has_usable_uvs: bool,
    pub requires_unwrap: bool,
    pub existing_materials: usize,
    pub existing_textures: usize,
    pub uv_overlap_checked: bool,
    pub notes: Vec<String>,
}

/// Style presets only steer scalar PBR values the pipeline can honestly set.
/// They never claim a texture that was not generated.
pub fn style_pbr_values(style: &str) -> (f32, f32) {
    match style {
        "realistic" | "pbr" => (0.55, 0.0),
        "stylized" | "hand_painted" | "cartoon" | "anime" | "low_poly" => (0.7, 0.0),
        _ => (0.5, 0.0),
    }
}

pub fn validate_request(request: &MaterialTextureRequest) -> Result<(), MaterialTextureError> {
    if request.schema_version != MATERIAL_TEXTURE_SCHEMA_VERSION {
        return Err(MaterialTextureError::InvalidInput(
            "request schemaVersion must be 1".into(),
        ));
    }
    if request.source_asset_id.trim().is_empty() {
        return Err(MaterialTextureError::InvalidInput(
            "sourceAssetId is required".into(),
        ));
    }
    if !STYLE_PRESETS.contains(&request.style.as_str()) {
        return Err(MaterialTextureError::InvalidInput(format!(
            "style must be one of: {}",
            STYLE_PRESETS.join(", ")
        )));
    }
    if !SUPPORTED_RESOLUTIONS.contains(&request.resolution) {
        return Err(MaterialTextureError::InvalidInput(format!(
            "resolution must be one of: {}",
            SUPPORTED_RESOLUTIONS
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if !matches!(request.quality.as_str(), "draft" | "standard" | "high") {
        return Err(MaterialTextureError::InvalidInput(
            "quality must be one of: draft, standard, high".into(),
        ));
    }
    if request.maps.is_empty() {
        return Err(MaterialTextureError::InvalidInput(
            "at least one map type is required".into(),
        ));
    }
    for map in &request.maps {
        if !SUPPORTED_MAPS.contains(&map.as_str()) {
            return Err(MaterialTextureError::InvalidInput(format!(
                "unsupported map type: {map}"
            )));
        }
    }
    if request.texture_asset_id.is_none() && request.prompt.trim().is_empty() {
        return Err(MaterialTextureError::InvalidInput(
            "a texture asset or a material prompt is required".into(),
        ));
    }
    Ok(())
}

/// Read the JSON chunk of a GLB and describe its UV/material surface.
///
/// Overlap analysis is reported as *not checked*: NEXORA has no reliable
/// overlap test for arbitrary imported meshes, and guessing would be worse than
/// saying so.
pub fn inspect_glb(bytes: &[u8]) -> Result<UvInspection, MaterialTextureError> {
    if bytes.len() < 20 || &bytes[0..4] != b"glTF" {
        return Err(MaterialTextureError::InvalidGlb(
            "missing glTF binary header".into(),
        ));
    }
    let chunk_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let chunk_type = &bytes[16..20];
    if chunk_type != b"JSON" {
        return Err(MaterialTextureError::InvalidGlb(
            "first chunk is not JSON".into(),
        ));
    }
    let end = (20 + chunk_len).min(bytes.len());
    let json: serde_json::Value = serde_json::from_slice(&bytes[20..end])
        .map_err(|error| MaterialTextureError::InvalidGlb(error.to_string()))?;

    let accessors = json
        .get("accessors")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let meshes = json
        .get("meshes")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();

    let mut primitive_count = 0usize;
    let mut primitives_with_uv = 0usize;
    for mesh in &meshes {
        for primitive in mesh
            .get("primitives")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
        {
            primitive_count += 1;
            let has_uv = primitive
                .get("attributes")
                .and_then(|value| value.get("TEXCOORD_0"))
                .and_then(|value| value.as_u64())
                .and_then(|index| accessors.get(index as usize))
                .and_then(|accessor| accessor.get("count"))
                .and_then(|value| value.as_u64())
                .map(|count| count > 0)
                .unwrap_or(false);
            if has_uv {
                primitives_with_uv += 1;
            }
        }
    }

    let existing_materials = json
        .get("materials")
        .and_then(|value| value.as_array())
        .map(|value| value.len())
        .unwrap_or(0);
    let existing_textures = json
        .get("textures")
        .and_then(|value| value.as_array())
        .map(|value| value.len())
        .unwrap_or(0);

    let primitives_without_uv = primitive_count.saturating_sub(primitives_with_uv);
    let mut notes = Vec::new();
    if primitive_count == 0 {
        notes.push("no mesh primitives were found in the model".into());
    }
    if primitives_without_uv > 0 && primitive_count > 0 {
        notes.push(format!(
            "{primitives_without_uv} of {primitive_count} primitives have no TEXCOORD_0; Blender will unwrap them with Smart UV Project"
        ));
    }
    if existing_textures > 0 {
        notes.push(format!(
            "the source already carries {existing_textures} texture(s); the textured output is a separate asset and the source keeps its own"
        ));
    }

    Ok(UvInspection {
        mesh_count: meshes.len(),
        primitive_count,
        primitives_with_uv,
        primitives_without_uv,
        // Usable means every primitive has a populated UV set *and* there is at
        // least one primitive: a partial layout is completed by an unwrap, not
        // silently stretched.
        has_usable_uvs: primitive_count > 0 && primitives_without_uv == 0,
        requires_unwrap: primitive_count > 0 && primitives_without_uv > 0,
        existing_materials,
        existing_textures,
        uv_overlap_checked: false,
        notes,
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialSourceInspection {
    pub asset_id: String,
    pub filename: String,
    pub media_kind: String,
    pub file_size: u64,
    pub uv: UvInspection,
}

fn asset_row(
    project: &ProjectState,
    asset_id: &str,
) -> Result<(String, String, String), MaterialTextureError> {
    let db = project.db.lock().unwrap();
    let row = db
        .query_row(
            "SELECT managed_master_path, media_kind, original_filename FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .ok();
    row.ok_or(MaterialTextureError::SourceAssetNotFound)
}

pub fn inspect_source(
    project: &ProjectState,
    asset_id: &str,
) -> Result<MaterialSourceInspection, MaterialTextureError> {
    let (path, media_kind, filename) = asset_row(project, asset_id)?;
    if media_kind != "model3d" {
        return Err(MaterialTextureError::SourceNotModel3d);
    }
    let path = PathBuf::from(path);
    let bytes = fs::read(&path)?;
    let uv = inspect_glb(&bytes)?;
    Ok(MaterialSourceInspection {
        asset_id: asset_id.to_string(),
        filename,
        media_kind,
        file_size: bytes.len() as u64,
        uv,
    })
}

/// What a texture provider can honestly do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextureProviderKind {
    /// A model whose output is a UV-mapped texture set.
    UvAwareTexture,
    /// An ordinary image model. Its output is a flat texture image that has to
    /// be applied to UVs NEXORA generates; it must never be presented as
    /// UV-aware.
    ImageGeneration,
}

impl TextureProviderKind {
    fn rank(self) -> u8 {
        match self {
            Self::UvAwareTexture => 2,
            Self::ImageGeneration => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::UvAwareTexture => "UV-aware texture model",
            Self::ImageGeneration => "image model (not UV-aware)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextureProviderCandidate {
    pub provider_id: String,
    pub kind: TextureProviderKind,
    pub available: bool,
    pub max_resolution: u32,
    pub note: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextureProviderDecision {
    pub selected_provider_id: Option<String>,
    pub selected_kind: Option<TextureProviderKind>,
    pub blocked_reason: Option<String>,
}

/// Smart Brain's choice for a texturing task: prefer a genuine UV-aware texture
/// model, fall back to an image model only for a flat texture image, and refuse
/// when neither is available or the requested resolution is beyond what the
/// chosen provider can produce.
pub fn select_texture_provider(
    candidates: &[TextureProviderCandidate],
    resolution: u32,
) -> TextureProviderDecision {
    let mut usable: Vec<&TextureProviderCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.available && candidate.max_resolution >= resolution)
        .collect();
    usable.sort_by(|left, right| {
        right
            .kind
            .rank()
            .cmp(&left.kind.rank())
            .then_with(|| right.max_resolution.cmp(&left.max_resolution))
            .then_with(|| left.provider_id.cmp(&right.provider_id))
    });
    if let Some(provider) = usable.first() {
        return TextureProviderDecision {
            selected_provider_id: Some(provider.provider_id.clone()),
            selected_kind: Some(provider.kind),
            blocked_reason: None,
        };
    }
    let blocked = if candidates.iter().all(|candidate| !candidate.available) {
        "no texture-capable provider is installed and available (needs TextureGeneration or TextToImage capability)".to_string()
    } else {
        format!(
            "no available texture provider can produce {resolution}px textures; lower the resolution or configure a provider with that capability"
        )
    };
    TextureProviderDecision {
        selected_provider_id: None,
        selected_kind: None,
        blocked_reason: Some(blocked),
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOptionReport {
    pub provider_id: String,
    pub capability: &'static str,
    pub uv_aware: bool,
    pub available: bool,
    pub note: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialCapabilityReport {
    pub options: Vec<ProviderOptionReport>,
    pub decision: TextureProviderDecision,
    pub supported_resolutions: Vec<u32>,
    pub supported_maps: Vec<String>,
    pub mesh_ffi_note: String,
}

/// Build the capability report Smart Brain shows before a prompt-to-texture run.
/// Availability comes from the same provider selection the queue uses, so a
/// report cannot claim readiness a job would not get.
pub fn capability_report(
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    resolution: u32,
) -> MaterialCapabilityReport {
    let mut options = Vec::new();
    let mut candidates = Vec::new();
    for (capability, kind) in [
        (Capability::TextureGeneration, TextureProviderKind::UvAwareTexture),
        (Capability::TextToImage, TextureProviderKind::ImageGeneration),
    ] {
        match registry.select(capability, snapshot) {
            Ok(selection) => {
                let provider_id = selection.manifest.provider_id.clone();
                // A mock provider answers selection but generates nothing real;
                // presenting it as a texture source would fabricate readiness.
                let is_mock = selection.manifest.execution_mode == ExecutionMode::InternalMock;
                options.push(ProviderOptionReport {
                    provider_id: provider_id.clone(),
                    capability: match capability {
                        Capability::TextureGeneration => "TextureGeneration",
                        _ => "TextToImage",
                    },
                    uv_aware: kind == TextureProviderKind::UvAwareTexture,
                    available: !is_mock,
                    note: if is_mock {
                        "mock provider (test fixture) — generates no real texture".to_string()
                    } else {
                        kind.label().to_string()
                    },
                });
                if !is_mock {
                    candidates.push(TextureProviderCandidate {
                        provider_id,
                        kind,
                        available: true,
                        max_resolution: 2048,
                        note: kind.label().to_string(),
                    });
                }
            }
            Err(_) => options.push(ProviderOptionReport {
                provider_id: String::new(),
                capability: match capability {
                    Capability::TextureGeneration => "TextureGeneration",
                    _ => "TextToImage",
                },
                uv_aware: kind == TextureProviderKind::UvAwareTexture,
                available: false,
                note: "no compatible provider is configured for this capability".into(),
            }),
        }
    }
    MaterialCapabilityReport {
        options,
        decision: select_texture_provider(&candidates, resolution),
        supported_resolutions: SUPPORTED_RESOLUTIONS.to_vec(),
        supported_maps: SUPPORTED_MAPS.iter().map(|map| map.to_string()).collect(),
        mesh_ffi_note: "A texture image is applied to the model's own UV layout, or to Smart UV \
                        Project UVs when it has none; NEXORA does not claim UV-aware generation \
                        from an image model."
            .into(),
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialTextureResult {
    pub job_id: String,
    pub status: String,
    pub processing_stage: Option<String>,
    pub source_asset_id: String,
    pub texture_asset_id: Option<String>,
    pub output_asset_id: Option<String>,
    pub mode: String,
    pub prompt: Option<String>,
    pub style: String,
    pub resolution: u32,
    pub quality: String,
    pub applied_maps: Vec<String>,
    pub missing_maps: Vec<String>,
    pub uv: Option<UvInspection>,
    pub uv_method: Option<String>,
    pub output_glb_path: Option<String>,
    pub blender_log_path: Option<String>,
    pub report_path: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at_ms: i64,
    pub completed_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialTextureJobSummary {
    pub job_id: String,
    pub status: String,
    pub source_asset_id: String,
    pub output_asset_id: Option<String>,
    pub style: String,
    pub resolution: u32,
    pub created_at_ms: i64,
}

pub fn get_result(
    project: &ProjectState,
    job_id: &str,
) -> Result<MaterialTextureResult, MaterialTextureError> {
    let db = project.db.lock().unwrap();
    let row = db
        .query_row(
            "SELECT m.job_id, COALESCE(j.status,'completed'), m.processing_stage, m.source_asset_id, \
                    m.texture_asset_id, m.output_asset_id, m.mode, m.prompt, m.style, m.resolution, \
                    m.quality, m.applied_maps_json, m.missing_maps_json, m.uv_report_json, \
                    m.uv_method, m.output_glb_path, m.blender_log_path, m.report_path, \
                    m.error_code, m.error_message, m.created_at_ms, m.completed_at_ms \
             FROM material_texture_jobs m LEFT JOIN jobs j ON j.job_id = m.job_id \
             WHERE m.job_id=?1",
            rusqlite::params![job_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, Option<String>>(15)?,
                    row.get::<_, Option<String>>(16)?,
                    row.get::<_, Option<String>>(17)?,
                    row.get::<_, Option<String>>(18)?,
                    row.get::<_, Option<String>>(19)?,
                    row.get::<_, i64>(20)?,
                    row.get::<_, Option<i64>>(21)?,
                ))
            },
        )
        .ok()
        .ok_or(MaterialTextureError::JobNotFound)?;

    let parse_list = |value: Option<String>| -> Vec<String> {
        value
            .and_then(|json| serde_json::from_str::<Vec<String>>(&json).ok())
            .unwrap_or_default()
    };
    let uv = row
        .13
        .as_deref()
        .and_then(|json| serde_json::from_str::<UvInspection>(json).ok());

    Ok(MaterialTextureResult {
        job_id: row.0,
        status: row.1,
        processing_stage: row.2,
        source_asset_id: row.3,
        texture_asset_id: row.4,
        output_asset_id: row.5,
        mode: row.6,
        prompt: row.7,
        style: row.8,
        resolution: row.9 as u32,
        quality: row.10,
        applied_maps: parse_list(row.11),
        missing_maps: parse_list(row.12),
        uv,
        uv_method: row.14,
        output_glb_path: row.15,
        blender_log_path: row.16,
        report_path: row.17,
        error_code: row.18,
        error_message: row.19,
        created_at_ms: row.20,
        completed_at_ms: row.21,
    })
}

pub fn list_jobs(
    project: &ProjectState,
) -> Result<Vec<MaterialTextureJobSummary>, MaterialTextureError> {
    let db = project.db.lock().unwrap();
    let mut statement = db.prepare(
        "SELECT m.job_id, COALESCE(j.status,'completed'), m.source_asset_id, m.output_asset_id, \
                m.style, m.resolution, m.created_at_ms \
         FROM material_texture_jobs m LEFT JOIN jobs j ON j.job_id = m.job_id \
         ORDER BY m.created_at_ms DESC, m.job_id DESC LIMIT 50",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(MaterialTextureJobSummary {
            job_id: row.get(0)?,
            status: row.get(1)?,
            source_asset_id: row.get(2)?,
            output_asset_id: row.get(3)?,
            style: row.get(4)?,
            resolution: row.get(5)?,
            created_at_ms: row.get(6)?,
        })
    })?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(row?);
    }
    Ok(jobs)
}

fn update_stage(project: &ProjectState, job_id: &str, stage: &str, progress: u32) {
    let db = project.db.lock().unwrap();
    let now = now_ms();
    let _ = db.execute(
        "UPDATE material_texture_jobs SET processing_stage=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, stage, now],
    );
    let _ = db.execute(
        "UPDATE jobs SET progress=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, progress, now],
    );
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Run one material job: inspect the source, apply the texture in Blender and
/// register the result. The job row itself is transitioned by the queue.
pub fn execute(
    project: &ProjectState,
    job_id: &str,
    payload: &MaterialTextureJobPayload,
) -> Result<(), MaterialTextureError> {
    let request = &payload.request;
    validate_request(request)?;

    let (source_path, source_kind, _) = asset_row(project, &request.source_asset_id)?;
    if source_kind != "model3d" {
        return Err(MaterialTextureError::SourceNotModel3d);
    }
    let source_path = PathBuf::from(source_path);
    let source_bytes = fs::read(&source_path)?;
    let uv = inspect_glb(&source_bytes)?;
    {
        let db = project.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE material_texture_jobs SET uv_report_json=?2, uv_method=?3, started_at_ms=?4, \
                    updated_at_ms=?4, processing_stage='uv_validated' WHERE job_id=?1",
            rusqlite::params![
                job_id,
                serde_json::to_string(&uv).ok(),
                if uv.has_usable_uvs {
                    Some("existing")
                } else {
                    Some("smart_uv_project")
                },
                now_ms(),
            ],
        );
    }
    update_stage(project, job_id, "uv_validated", 25);

    let texture_asset_id = request
        .texture_asset_id
        .as_deref()
        .ok_or(MaterialTextureError::TextureGenerationUnavailable)?;
    let (texture_path, texture_kind, _) = asset_row(project, texture_asset_id)?;
    if texture_kind != "image" {
        return Err(MaterialTextureError::TextureNotImage);
    }
    let texture_path = PathBuf::from(texture_path);
    if !texture_path.exists() {
        return Err(MaterialTextureError::TextureFileMissing);
    }

    update_stage(project, job_id, "blender_material_apply", 45);
    let (roughness, metallic) = style_pbr_values(&request.style);
    let uv_mode = if uv.has_usable_uvs { "require" } else { "auto" };
    let outcome = blender_adapter::apply_material_texture(
        project,
        job_id,
        &source_path,
        &texture_path,
        &request.style,
        request.resolution,
        roughness,
        metallic,
        uv_mode,
    )
    .map_err(|error| MaterialTextureError::Blender(error.to_string()))?;

    let applied_maps: Vec<String> = outcome
        .report
        .get("mapsApplied")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(|text| text.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let missing_maps: Vec<String> = outcome
        .report
        .get("mapsMissing")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(|text| text.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if applied_maps.is_empty() {
        return Err(MaterialTextureError::MissingOutput);
    }
    let uv_method = outcome
        .report
        .get("objects")
        .and_then(|value| value.as_array())
        .map(|objects| {
            let mut methods: Vec<String> = objects
                .iter()
                .filter_map(|object| object.get("uvMethod").and_then(|value| value.as_str()))
                .map(|method| method.to_string())
                .collect();
            methods.sort();
            methods.dedup();
            methods.join(", ")
        })
        .filter(|methods| !methods.is_empty());

    update_stage(project, job_id, "registering_output", 85);

    // Register the textured GLB as a new, reviewable asset. The source asset
    // row is read above and never written.
    let output_bytes = fs::read(&outcome.output_glb)?;
    if output_bytes.is_empty() {
        return Err(MaterialTextureError::MissingOutput);
    }
    let output_asset_id = Uuid::now_v7().to_string();
    let masters = project.root.join("assets").join("masters");
    fs::create_dir_all(&masters)?;
    let master_path = masters.join(format!("{output_asset_id}.glb"));
    let temp_path = masters.join(format!(".{output_asset_id}.glb.tmp"));
    fs::write(&temp_path, &output_bytes)?;
    fs::rename(&temp_path, &master_path)?;
    let checksum = format!("{:x}", Sha256::digest(&output_bytes));
    let original_filename = format!(
        "{}.textured.glb",
        Path::new(&source_path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "model".into())
    );
    let provider_id = payload
        .texture_provider_id
        .clone()
        .unwrap_or_else(|| "asset_library".to_string());
    // Provenance requires a real prompt and a provider version; neither is
    // invented — an empty prompt records where the texture came from instead of
    // claiming the user wrote one.
    let mut provenance_prompt = if request.prompt.trim().is_empty() {
        format!("Texture applied from image asset {texture_asset_id}")
    } else {
        request.prompt.trim().to_string()
    };
    provenance_prompt.truncate(2000);
    let now = now_ms();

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
                output_asset_id,
                project.manifest.project_id,
                original_filename,
                master_path.to_string_lossy(),
                output_bytes.len() as u64,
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
             VALUES (?1,?2,'generated',?3,'material-texture-v1',NULL,'unknown',NULL,'unknown',NULL,NULL,?4,NULL,0,1,?5,?6,?7)",
            rusqlite::params![
                output_asset_id,
                request.source_asset_id,
                provider_id,
                provenance_prompt,
                serde_json::json!({
                    "schemaVersion": 1,
                    "mode": "texture_apply",
                    "textureAssetId": texture_asset_id,
                    "style": request.style,
                    "resolution": request.resolution,
                    "quality": request.quality,
                    "mapsRequested": request.maps,
                    "mapsApplied": applied_maps,
                    "mapsMissing": missing_maps,
                    "uvMethod": uv_method,
                })
                .to_string(),
                job_id,
                now,
            ],
        )?;
        tx.execute(
            "UPDATE material_texture_jobs SET output_asset_id=?2, applied_maps_json=?3, \
                    missing_maps_json=?4, output_glb_path=?5, blender_log_path=?6, report_path=?7, \
                    uv_method=COALESCE(?8, uv_method), processing_stage='completed', \
                    updated_at_ms=?9, completed_at_ms=?9 WHERE job_id=?1",
            rusqlite::params![
                job_id,
                output_asset_id,
                serde_json::to_string(&applied_maps).ok(),
                serde_json::to_string(&missing_maps).ok(),
                master_path.to_string_lossy(),
                outcome.log_path.to_string_lossy(),
                outcome.report_path.to_string_lossy(),
                uv_method,
                now,
            ],
        )?;
        tx.commit()?;
    }
    update_stage(project, job_id, "completed", 100);
    Ok(())
}

/// Failure path used by the queue so a job never stays `running` forever.
pub fn record_failure(project: &ProjectState, job_id: &str, error: &MaterialTextureError) {
    let db = project.db.lock().unwrap();
    let _ = db.execute(
        "UPDATE material_texture_jobs SET processing_stage='failed', error_code=?2, \
                error_message=?3, updated_at_ms=?4, completed_at_ms=?4 WHERE job_id=?1",
        rusqlite::params![job_id, error.code(), error.to_string(), now_ms()],
    );
}

/// Approve a textured asset. Mirrors the model approval gate: the asset must be
/// the output this material job produced, must still be `ready_for_review`, and
/// only then is it promoted.
pub fn approve_textured_asset(
    project: &ProjectState,
    asset_id: &str,
    job_id: &str,
) -> Result<(), MaterialTextureError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let expected: Option<String> = tx
        .query_row(
            "SELECT output_asset_id FROM material_texture_jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten();
    if expected.as_deref() != Some(asset_id) {
        return Err(MaterialTextureError::InvalidInput(
            "this material job did not produce that asset".into(),
        ));
    }
    let status: Option<String> = tx
        .query_row(
            "SELECT processing_status FROM assets WHERE asset_id=?1 AND media_kind='model3d'",
            rusqlite::params![asset_id],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    if status.as_deref() != Some("ready_for_review") {
        return Err(MaterialTextureError::InvalidInput(
            "asset is not waiting for review".into(),
        ));
    }
    let now = now_ms();
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, \
                approved_job_id, created_at_ms, updated_at_ms) VALUES (?1,'approved','user',?2,?3,?2,?2) \
         ON CONFLICT(asset_id) DO UPDATE SET status='approved', approved_by='user', \
                approved_at_ms=excluded.approved_at_ms, approved_job_id=excluded.approved_job_id, \
                rejection_reason=NULL, updated_at_ms=excluded.updated_at_ms",
        rusqlite::params![asset_id, now, job_id],
    )?;
    tx.execute(
        "UPDATE assets SET processing_status='approved' WHERE asset_id=?1",
        rusqlite::params![asset_id],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn reject_textured_asset(
    project: &ProjectState,
    asset_id: &str,
    job_id: &str,
    reason: Option<&str>,
) -> Result<(), MaterialTextureError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let expected: Option<String> = tx
        .query_row(
            "SELECT output_asset_id FROM material_texture_jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten();
    if expected.as_deref() != Some(asset_id) {
        return Err(MaterialTextureError::InvalidInput(
            "this material job did not produce that asset".into(),
        ));
    }
    let now = now_ms();
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, \
                rejection_reason, approved_job_id, created_at_ms, updated_at_ms) \
         VALUES (?1,'rejected','user',?2,?3,?4,?2,?2) \
         ON CONFLICT(asset_id) DO UPDATE SET status='rejected', approved_by='user', \
                approved_at_ms=excluded.approved_at_ms, rejection_reason=excluded.rejection_reason, \
                updated_at_ms=excluded.updated_at_ms",
        rusqlite::params![asset_id, now, reason, job_id],
    )?;
    tx.execute(
        "UPDATE assets SET processing_status='rejected' WHERE asset_id=?1",
        rusqlite::params![asset_id],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glb_with(json: serde_json::Value) -> Vec<u8> {
        let json = serde_json::to_vec(&json).unwrap();
        let mut padded = json.clone();
        while padded.len() % 4 != 0 {
            padded.push(b' ');
        }
        let total = 12 + 8 + padded.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(padded.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(&padded);
        bytes
    }

    fn request() -> MaterialTextureRequest {
        MaterialTextureRequest {
            schema_version: 1,
            source_asset_id: "asset-1".into(),
            texture_asset_id: Some("image-1".into()),
            prompt: "worn oak".into(),
            style: "realistic".into(),
            resolution: 1024,
            quality: "standard".into(),
            maps: vec!["base_color".into()],
        }
    }

    #[test]
    fn rejects_invalid_requests() {
        let mut bad = request();
        bad.resolution = 4096;
        assert!(validate_request(&bad).is_err());
        let mut bad = request();
        bad.style = "cyberpunk".into();
        assert!(validate_request(&bad).is_err());
        let mut bad = request();
        bad.maps = vec!["emissive".into()];
        assert!(validate_request(&bad).is_err());
        let mut bad = request();
        bad.texture_asset_id = None;
        bad.prompt = "  ".into();
        assert!(validate_request(&bad).is_err());
        assert!(validate_request(&request()).is_ok());
    }

    #[test]
    fn inspects_uv_and_material_surface() {
        let with_uv = glb_with(serde_json::json!({
            "accessors": [{"count": 24}],
            "meshes": [{"primitives": [
                {"attributes": {"POSITION": 0, "TEXCOORD_0": 0}},
                {"attributes": {"POSITION": 0, "TEXCOORD_0": 0}}
            ]}],
            "materials": [{}, {}],
            "textures": [{}]
        }));
        let inspection = inspect_glb(&with_uv).unwrap();
        assert_eq!(inspection.primitive_count, 2);
        assert_eq!(inspection.primitives_with_uv, 2);
        assert!(inspection.has_usable_uvs);
        assert!(!inspection.requires_unwrap);
        assert_eq!(inspection.existing_materials, 2);
        assert_eq!(inspection.existing_textures, 1);
        assert!(!inspection.uv_overlap_checked);

        let without_uv = glb_with(serde_json::json!({
            "accessors": [{"count": 24}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]
        }));
        let inspection = inspect_glb(&without_uv).unwrap();
        assert!(!inspection.has_usable_uvs);
        assert!(inspection.requires_unwrap);
        assert_eq!(inspection.primitives_without_uv, 1);

        let empty_uv = glb_with(serde_json::json!({
            "accessors": [{"count": 0}],
            "meshes": [{"primitives": [{"attributes": {"TEXCOORD_0": 0}}]}]
        }));
        assert!(inspect_glb(&empty_uv).unwrap().requires_unwrap);

        assert!(inspect_glb(b"not a glb file").is_err());
    }

    fn candidate(provider_id: &str, kind: TextureProviderKind, available: bool, max: u32) -> TextureProviderCandidate {
        TextureProviderCandidate {
            provider_id: provider_id.into(),
            kind,
            available,
            max_resolution: max,
            note: String::new(),
        }
    }

    #[test]
    fn provider_selection_prefers_uv_aware_and_refuses_when_missing() {
        let decision = select_texture_provider(
            &[
                candidate("sd", TextureProviderKind::ImageGeneration, true, 2048),
                candidate("tex", TextureProviderKind::UvAwareTexture, true, 1024),
            ],
            1024,
        );
        assert_eq!(decision.selected_provider_id.as_deref(), Some("tex"));

        // The UV-aware model cannot reach 2048, so the image model is chosen and
        // labelled honestly as non-UV-aware.
        let decision = select_texture_provider(
            &[
                candidate("sd", TextureProviderKind::ImageGeneration, true, 2048),
                candidate("tex", TextureProviderKind::UvAwareTexture, true, 1024),
            ],
            2048,
        );
        assert_eq!(decision.selected_provider_id.as_deref(), Some("sd"));
        assert_eq!(decision.selected_kind, Some(TextureProviderKind::ImageGeneration));

        let decision = select_texture_provider(&[], 1024);
        assert!(decision.selected_provider_id.is_none());
        assert!(decision.blocked_reason.unwrap().contains("no texture-capable provider"));

        let decision = select_texture_provider(
            &[candidate("sd", TextureProviderKind::ImageGeneration, true, 512)],
            2048,
        );
        assert!(decision.selected_provider_id.is_none());
        assert!(decision.blocked_reason.unwrap().contains("2048px"));
    }

    #[test]
    fn style_presets_stay_within_pbr_bounds() {
        for style in STYLE_PRESETS {
            let (roughness, metallic) = style_pbr_values(style);
            assert!((0.0..=1.0).contains(&roughness));
            assert!((0.0..=1.0).contains(&metallic));
        }
        assert_eq!(style_pbr_values("realistic").0, 0.55);
        assert_eq!(style_pbr_values("unknown-style"), (0.5, 0.0));
    }
}
