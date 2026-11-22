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
//! Prompt-to-texture generation runs through [`crate::texture_providers`], the
//! Meshy Retexture adapter. [`select_texture_provider`] only offers a provider
//! whose declared capability matches the task; when none is configured the
//! request is blocked with the missing capability named, and no texture is
//! invented.
//!
//! The AI path never trusts the provider's mesh: the returned GLB must have the
//! source's own vertex and triangle counts, and the textured output is compared
//! against the source again after Blender runs. A provider that rebuilds or
//! decimates the mesh is rejected instead of silently replacing the asset.

use crate::blender_adapter;
use crate::hardware::HardwareSnapshot;
use crate::project::ProjectState;
use crate::providers::{Capability, ExecutionMode, ProviderRegistry};
use crate::texture_providers::{self, RetexturePlan, TextureProviderError};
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
/// Maps a prompt-to-texture provider can be asked for. Ambient occlusion and
/// height stay in [`SUPPORTED_MAPS`] for image-library application only; Meshy
/// does not return them, so an AI request naming them is refused rather than
/// silently dropped.
pub const AI_GENERATED_MAPS: [&str; 4] = ["base_color", "normal", "roughness", "metallic"];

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
        "prompt-to-texture needs a configured texture provider; set {MESHY_API_KEY_ENV} for Meshy \
         or apply a texture image from the asset library instead"
    )]
    TextureGenerationUnavailable,
    #[error("the texture provider is not configured: {0}")]
    ProviderNotConfigured(String),
    #[error("the texture provider failed: {0}")]
    ProviderFailed(String),
    #[error("the texture provider was cancelled before it produced a texture")]
    ProviderCancelled,
    #[error("the provider changed the model's geometry, so the result was rejected: {0}")]
    ProviderGeometryModified(String),
    #[error("the provider output was not usable: {0}")]
    ProviderOutputInvalid(String),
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
    /// The submission may have created (and billed) a Meshy task even though
    /// NEXORA never saw the answer. Never retried automatically.
    #[error("the Meshy submission outcome is unknown, so it was not retried: {0}")]
    SubmissionUnknown(String),
    /// The remote task exists but can no longer be read (expired or deleted).
    #[error("the provider task can no longer be read: {0}")]
    TaskUnavailable(String),
    /// The remote task exists and has not finished; recover it later.
    #[error("{0}")]
    ProviderPending(String),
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
            Self::ProviderNotConfigured(_) => "MATERIAL_PROVIDER_NOT_CONFIGURED",
            Self::ProviderFailed(_) => "MATERIAL_PROVIDER_FAILED",
            Self::ProviderCancelled => "MATERIAL_PROVIDER_CANCELLED",
            Self::ProviderGeometryModified(_) => "MATERIAL_GEOMETRY_MODIFIED",
            Self::ProviderOutputInvalid(_) => "MATERIAL_PROVIDER_OUTPUT_INVALID",
            Self::Blender(_) => "MATERIAL_BLENDER_FAILED",
            Self::JobNotFound => "MATERIAL_JOB_NOT_FOUND",
            Self::MissingOutput => "MATERIAL_OUTPUT_MISSING",
            Self::Database(_) => "MATERIAL_DATABASE_ERROR",
            Self::Io(_) => "MATERIAL_IO_ERROR",
            Self::InvalidGlb(_) => "MATERIAL_INVALID_GLB",
            Self::SubmissionUnknown(_) => "MATERIAL_PROVIDER_SUBMISSION_UNKNOWN",
            Self::TaskUnavailable(_) => "MATERIAL_PROVIDER_TASK_UNAVAILABLE",
            Self::ProviderPending(_) => "MATERIAL_PROVIDER_PENDING",
        }
    }

    /// Only a killed Blender pass is worth another attempt; a missing texture or
    /// an invalid model repeats exactly. A provider failure is never replayed
    /// automatically: the task may already be billed.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Blender(_))
    }
}

const MESHY_API_KEY_ENV: &str = texture_providers::MESHY_API_KEY_ENV;

impl From<TextureProviderError> for MaterialTextureError {
    fn from(error: TextureProviderError) -> Self {
        let code = error.code();
        match error {
            TextureProviderError::NotConfigured => {
                Self::ProviderNotConfigured(error.to_string())
            }
            TextureProviderError::Cancelled => Self::ProviderCancelled,
            TextureProviderError::InvalidMap { .. }
            | TextureProviderError::InvalidModel(_)
            | TextureProviderError::Malformed(_)
            | TextureProviderError::MissingMap(_) => {
                Self::ProviderOutputInvalid(format!("[{code}] {error}"))
            }
            TextureProviderError::SubmissionUnknown(detail) => {
                Self::SubmissionUnknown(format!("[{code}] {detail}"))
            }
            TextureProviderError::TaskUnavailable(detail) => {
                Self::TaskUnavailable(format!("[{code}] {detail}"))
            }
            other => Self::ProviderFailed(format!("[{code}] {other}")),
        }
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
    if request.texture_asset_id.is_none() {
        validate_ai_maps(&request.maps)?;
    }
    Ok(())
}

/// `texture_apply` uses an image from the asset library; `ai_generate` asks a
/// provider to paint the mesh.
pub fn request_mode(request: &MaterialTextureRequest) -> &'static str {
    if request.texture_asset_id.is_some() {
        "texture_apply"
    } else {
        "ai_generate"
    }
}

/// Refuse maps no provider can produce instead of silently ignoring them.
pub fn validate_ai_maps(maps: &[String]) -> Result<(), MaterialTextureError> {
    for map in maps {
        if !AI_GENERATED_MAPS.contains(&map.as_str()) {
            return Err(MaterialTextureError::InvalidInput(format!(
                "the configured texture provider cannot generate {map}; it produces {}. 
                 Remove it from the request.",
                AI_GENERATED_MAPS.join(", ")
            )));
        }
    }
    if !maps.iter().any(|map| map == "base_color") {
        return Err(MaterialTextureError::InvalidInput(
            "base_color is required: a texture job without base colour has nothing to apply"
                .into(),
        ));
    }
    Ok(())
}

/// A queued job can be cancelled while the provider works; the executor stops
/// polling and never registers an output for a cancelled job.
pub fn job_is_cancelled(project: &ProjectState, job_id: &str) -> bool {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT status, COALESCE(cancellation_requested,0) FROM jobs WHERE job_id=?1",
        rusqlite::params![job_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
    )
    .map(|(status, requested)| status == "cancelled" || requested == 1)
    .unwrap_or(false)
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

// ── Geometry preservation ───────────────────────────────────────────────────

/// Structural comparison between a source model and a candidate output.
///
/// A texture pass must not move vertices, drop faces or rebuild topology. The
/// counts come from the glTF accessors, and vertex positions are compared
/// numerically whenever both files store them as float32 `VEC3`; a file that
/// quantises or compresses positions is reported as `positionsCompared: false`
/// instead of pretending the geometry was verified.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeometryCheck {
    pub source_meshes: usize,
    pub output_meshes: usize,
    pub source_primitives: usize,
    pub output_primitives: usize,
    pub source_vertices: usize,
    pub output_vertices: usize,
    pub source_triangles: usize,
    pub output_triangles: usize,
    pub positions_compared: bool,
    pub max_position_delta: Option<f32>,
    /// The same vertices arrived in a different order. Shape is preserved, order
    /// is not — reported rather than silently treated as identical.
    pub positions_reordered: bool,
    pub tolerance: f32,
    pub detail: String,
}

impl GeometryCheck {
    fn counts_match(&self) -> bool {
        self.source_meshes == self.output_meshes
            && self.source_primitives == self.output_primitives
            && self.source_vertices == self.output_vertices
            && self.source_triangles == self.output_triangles
    }

    /// The material fact: the same number of vertices and faces, and every
    /// vertex still where it was. Mesh/primitive grouping may differ (a provider
    /// may merge primitives) and vertices may arrive in another order; both are
    /// recorded in `detail` instead of being called identical.
    pub fn shape_preserved(&self) -> bool {
        self.source_vertices == self.output_vertices
            && self.source_triangles == self.output_triangles
            && self.positions_match()
    }

    fn positions_match(&self) -> bool {
        match self.max_position_delta {
            Some(delta) => delta <= self.tolerance,
            // Positions could not be read: the count equality is all that was
            // proven, and `positionsCompared` says so.
            None => true,
        }
    }

    /// Every count matches, the vertices did not move and the vertex order is
    /// unchanged.
    pub fn exact(&self) -> bool {
        self.counts_match() && self.positions_match() && !self.positions_reordered
    }

    /// Triangles and (when comparable) vertex positions match. Vertex-count
    /// growth is allowed because a glTF round-trip may split vertices along UV
    /// or normal seams without changing a single face.
    pub fn topology_preserved(&self) -> bool {
        self.source_triangles == self.output_triangles
            && self.source_triangles > 0
            && self.positions_match()
    }
}

fn parse_glb(bytes: &[u8]) -> Result<(serde_json::Value, Vec<u8>), MaterialTextureError> {
    if bytes.len() < 12 || &bytes[0..4] != b"glTF" {
        return Err(MaterialTextureError::InvalidGlb(
            "missing glTF binary header".into(),
        ));
    }
    let mut offset = 12usize;
    let mut json: Option<serde_json::Value> = None;
    let mut bin = Vec::new();
    while offset + 8 <= bytes.len() {
        let length = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind = &bytes[offset + 4..offset + 8];
        let start = offset + 8;
        let end = (start + length).min(bytes.len());
        if start > end {
            break;
        }
        match kind {
            b"JSON" if json.is_none() => {
                json = Some(
                    serde_json::from_slice(&bytes[start..end])
                        .map_err(|error| MaterialTextureError::InvalidGlb(error.to_string()))?,
                );
            }
            b"BIN\0" => bin = bytes[start..end].to_vec(),
            _ => {}
        }
        offset = end + ((4 - end % 4) % 4);
    }
    let json = json.ok_or_else(|| MaterialTextureError::InvalidGlb("no JSON chunk".into()))?;
    Ok((json, bin))
}

fn read_vec3(json: &serde_json::Value, bin: &[u8], accessor_index: u64) -> Option<Vec<[f32; 3]>> {
    let accessor = json
        .get("accessors")?
        .as_array()?
        .get(accessor_index as usize)?;
    if accessor.get("componentType").and_then(|v| v.as_u64())? != 5126 {
        return None;
    }
    if accessor.get("type").and_then(|v| v.as_str())? != "VEC3" {
        return None;
    }
    if accessor.get("sparse").is_some() {
        return None;
    }
    let count = accessor.get("count").and_then(|v| v.as_u64())? as usize;
    let view = json
        .get("bufferViews")?
        .as_array()?
        .get(accessor.get("bufferView").and_then(|v| v.as_u64())? as usize)?;
    if view.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) != 0 {
        return None;
    }
    let view_offset = view.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let stride = view
        .get("byteStride")
        .and_then(|v| v.as_u64())
        .map(|value| value as usize)
        .unwrap_or(12);
    let start = view_offset + accessor.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let base = start + index * stride;
        let chunk = bin.get(base..base + 12)?;
        out.push([
            f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
        ]);
    }
    Some(out)
}

struct MeshStats {
    meshes: usize,
    primitives: usize,
    vertices: usize,
    triangles: usize,
    positions: Option<Vec<[f32; 3]>>,
}

fn mesh_stats(json: &serde_json::Value, bin: &[u8]) -> MeshStats {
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
    let mut stats = MeshStats {
        meshes: meshes.len(),
        primitives: 0,
        vertices: 0,
        triangles: 0,
        positions: Some(Vec::new()),
    };
    for mesh in &meshes {
        for primitive in mesh
            .get("primitives")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
        {
            stats.primitives += 1;
            let mode = primitive.get("mode").and_then(|v| v.as_u64()).unwrap_or(4);
            let position_accessor = primitive
                .get("attributes")
                .and_then(|value| value.get("POSITION"))
                .and_then(|value| value.as_u64());
            let vertex_count = position_accessor
                .and_then(|index| accessors.get(index as usize))
                .and_then(|accessor| accessor.get("count"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as usize;
            stats.vertices += vertex_count;
            let index_count = primitive
                .get("indices")
                .and_then(|value| value.as_u64())
                .and_then(|index| accessors.get(index as usize))
                .and_then(|accessor| accessor.get("count"))
                .and_then(|value| value.as_u64())
                .unwrap_or(vertex_count as u64);
            if mode != 4 {
                // Only triangle lists are comparable across files.
                stats.positions = None;
                continue;
            }
            stats.triangles += index_count as usize / 3;
            if stats.positions.is_some() {
                match position_accessor.and_then(|index| read_vec3(json, bin, index)) {
                    Some(positions) => {
                        stats.positions.as_mut().unwrap().extend(positions);
                    }
                    None => stats.positions = None,
                }
            }
        }
    }
    stats
}

fn bounding_diagonal(positions: &[[f32; 3]]) -> f32 {
    if positions.is_empty() {
        return 0.0;
    }
    let mut min = positions[0];
    let mut max = positions[0];
    for position in positions {
        for axis in 0..3 {
            min[axis] = min[axis].min(position[axis]);
            max[axis] = max[axis].max(position[axis]);
        }
    }
    let d = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// Compare a candidate output against the source model. Both files must be
/// GLBs; anything else is an invalid result rather than a silent pass.
pub fn verify_geometry(
    source: &[u8],
    candidate: &[u8],
) -> Result<GeometryCheck, MaterialTextureError> {
    let (source_json, source_bin) = parse_glb(source)?;
    let (output_json, output_bin) = parse_glb(candidate)?;
    let source_stats = mesh_stats(&source_json, &source_bin);
    let output_stats = mesh_stats(&output_json, &output_bin);

    fn max_delta(left: &[[f32; 3]], right: &[[f32; 3]]) -> f32 {
        let mut worst = 0f32;
        for (a, b) in left.iter().zip(right.iter()) {
            for axis in 0..3 {
                worst = worst.max((a[axis] - b[axis]).abs());
            }
        }
        worst
    }

    let diagonal = source_stats
        .positions
        .as_deref()
        .map(bounding_diagonal)
        .unwrap_or(0.0);
    let tolerance = (diagonal * 1e-4).max(1e-5);
    let (max_position_delta, positions_compared, positions_reordered) =
        match (&source_stats.positions, &output_stats.positions) {
            (Some(left), Some(right)) if left.len() == right.len() && !left.is_empty() => {
                let ordered = max_delta(left, right);
                if ordered <= tolerance {
                    (Some(ordered), true, false)
                } else {
                    // Providers are free to renumber vertices while keeping the
                    // shape; the vertex set is what the material pass depends on,
                    // so it is compared before geometry is called modified.
                    let mut sorted_source = left.clone();
                    let mut sorted_output = right.clone();
                    let by_position = |a: &[f32; 3], b: &[f32; 3]| {
                        a[0].total_cmp(&b[0])
                            .then(a[1].total_cmp(&b[1]))
                            .then(a[2].total_cmp(&b[2]))
                    };
                    sorted_source.sort_by(by_position);
                    sorted_output.sort_by(by_position);
                    let sorted = max_delta(&sorted_source, &sorted_output);
                    (Some(sorted), true, sorted <= tolerance)
                }
            }
            _ => (None, false, false),
        };

    let mut check = GeometryCheck {
        source_meshes: source_stats.meshes,
        output_meshes: output_stats.meshes,
        source_primitives: source_stats.primitives,
        output_primitives: output_stats.primitives,
        source_vertices: source_stats.vertices,
        output_vertices: output_stats.vertices,
        source_triangles: source_stats.triangles,
        output_triangles: output_stats.triangles,
        positions_compared,
        max_position_delta,
        positions_reordered,
        tolerance,
        detail: String::new(),
    };
    check.detail = if check.exact() {
        if positions_compared {
            "mesh counts and vertex positions match the source".to_string()
        } else {
            "mesh counts match the source; vertex positions could not be read from one of the files"
                .to_string()
        }
    } else if check.source_triangles != check.output_triangles {
        format!(
            "triangle count changed from {} to {}",
            check.source_triangles, check.output_triangles
        )
    } else if check.source_vertices != check.output_vertices {
        format!(
            "vertex count changed from {} to {} (UV or normal seams were split), triangle count is unchanged",
            check.source_vertices, check.output_vertices
        )
    } else if check.positions_match() && check.positions_reordered {
        "the same vertices arrived in a different order; shape and face count are unchanged"
            .to_string()
    } else if !check.positions_match() {
        format!(
            "vertices moved by up to {:.5} (tolerance {:.5})",
            max_position_delta.unwrap_or_default(),
            tolerance
        )
    } else {
        format!(
            "mesh or primitive count changed ({} -> {}, {} -> {})",
            check.source_meshes, check.output_meshes, check.source_primitives, check.output_primitives
        )
    };
    Ok(check)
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
    /// Registered with a credential. Separate from `available`, which also
    /// needs a healthy provider that fits this machine.
    pub configured: bool,
    pub note: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialCapabilityReport {
    pub options: Vec<ProviderOptionReport>,
    pub decision: TextureProviderDecision,
    pub supported_resolutions: Vec<u32>,
    pub supported_maps: Vec<String>,
    /// Maps a prompt-to-texture run can ask for, and the ones it cannot.
    pub ai_maps: Vec<&'static str>,
    /// The AI texture provider implementation itself: credential variable,
    /// documented limits and current status. Present even when unconfigured so
    /// the UI can say what is missing instead of hiding the capability.
    pub texture_provider: texture_providers::TextureProviderStatus,
    pub mesh_ffi_note: String,
}

fn max_texture_resolution(provider_id: &str) -> u32 {
    match provider_id {
        texture_providers::MESHY_PROVIDER_ID => texture_providers::PROVIDER_TEXTURE_RESOLUTION,
        _ => 2048,
    }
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
        let label = match capability {
            Capability::TextureGeneration => "TextureGeneration",
            _ => "TextToImage",
        };
        let mut reported = false;
        for view in registry.list(Some(capability), snapshot) {
            // A mock provider answers selection but generates nothing real;
            // presenting it as a texture source would fabricate readiness.
            if view.manifest.execution_mode == ExecutionMode::InternalMock
                || view.manifest.nature != crate::providers::ProviderNature::Real
            {
                continue;
            }
            let provider_id = view.manifest.provider_id.clone();
            let usable = view.manifest.enabled
                && matches!(
                    view.health.state,
                    crate::providers::HealthState::Healthy | crate::providers::HealthState::Degraded
                )
                && view.fit.status != crate::providers::CompatibilityStatus::Incompatible;
            options.push(ProviderOptionReport {
                provider_id: provider_id.clone(),
                capability: label,
                uv_aware: kind == TextureProviderKind::UvAwareTexture,
                available: usable,
                configured: view.manifest.enabled,
                note: if usable {
                    kind.label().to_string()
                } else if !view.manifest.enabled {
                    // Only the provider whose credential is a documented
                    // environment variable may name it; another provider's setup
                    // is its own business.
                    if provider_id == texture_providers::MESHY_PROVIDER_ID {
                        format!(
                            "requires configuration: set the {} environment variable",
                            texture_providers::MESHY_API_KEY_ENV
                        )
                    } else {
                        "registered but not configured, so it is not offered".to_string()
                    }
                } else {
                    format!("provider state is {:?}, so it is not offered", view.health.state)
                },
            });
            reported = true;
            if usable {
                candidates.push(TextureProviderCandidate {
                    provider_id: provider_id.clone(),
                    kind,
                    available: true,
                    max_resolution: max_texture_resolution(&provider_id),
                    note: kind.label().to_string(),
                });
            }
        }
        if !reported {
            options.push(ProviderOptionReport {
                provider_id: if capability == Capability::TextureGeneration {
                    texture_providers::MESHY_PROVIDER_ID.to_string()
                } else {
                    String::new()
                },
                capability: label,
                uv_aware: kind == TextureProviderKind::UvAwareTexture,
                available: false,
                configured: false,
                note: if capability == Capability::TextureGeneration {
                    format!(
                        "Meshy is the implemented texture provider; set {} to register it",
                        texture_providers::MESHY_API_KEY_ENV
                    )
                } else {
                    "no image provider is configured for this capability".to_string()
                },
            });
        }
    }
    let mut decision = select_texture_provider(&candidates, resolution);
    // A blocked decision that is only missing a credential should say which one
    // instead of repeating the generic capability message.
    if decision.selected_provider_id.is_none() && !texture_providers::is_configured() {
        decision.blocked_reason = Some(format!(
            "Meshy is the implemented UV-aware texture provider, but its credential is not \
             configured: set the {} environment variable to enable AI texturing",
            texture_providers::MESHY_API_KEY_ENV
        ));
    }
    MaterialCapabilityReport {
        options,
        decision,
        supported_resolutions: SUPPORTED_RESOLUTIONS.to_vec(),
        supported_maps: SUPPORTED_MAPS.iter().map(|map| map.to_string()).collect(),
        ai_maps: AI_GENERATED_MAPS.to_vec(),
        texture_provider: texture_providers::status(),
        mesh_ffi_note: "Meshy retextures the uploaded mesh with its own UV layout when the source has \
                        none; NEXORA verifies the returned geometry against the source and refuses \
                        a result that changed the mesh. An image model is never presented as \
                        UV-aware texturing."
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
    /// Maps the provider actually returned. Empty for an image-library job.
    pub generated_maps: Vec<String>,
    /// AI provider details; all `None` when the texture came from the library.
    pub provider_id: Option<String>,
    pub provider_model: Option<String>,
    pub provider_task_id: Option<String>,
    /// The base-colour size the provider produced (2048 for Meshy) and the
    /// size NEXORA delivered after a real resample.
    pub provider_resolution: Option<u32>,
    pub delivered_resolution: Option<u32>,
    pub consumed_credits: Option<i64>,
    /// Paid-task lifecycle. All `None` for an image-library job.
    pub submission_state: Option<String>,
    pub submission_at_ms: Option<i64>,
    pub remote_state: Option<String>,
    pub cancel_state: Option<String>,
    pub recovery_state: Option<String>,
    /// How the output was produced, from the job's own provider record:
    /// `local` (library image applied in Blender), `paid_cloud` (Meshy) or
    /// `unknown` for a row that never recorded a provider.
    pub provider_category: String,
    pub provider_is_paid: bool,
    /// True only when the job owns a remote task that never produced an asset,
    /// so reattaching to that task is the correct next action.
    pub recovery_available: bool,
    /// Provider files already staged on disk for this job (GLB and maps).
    pub staged_files: Vec<String>,
    pub geometry_check: Option<GeometryCheck>,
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
    /// Provider task this job owns, when one was persisted. The history list
    /// uses it to offer recovery for a job the queue can no longer run.
    pub provider_task_id: Option<String>,
    pub processing_stage: Option<String>,
    /// True when reattaching to that task is possible and no asset exists yet.
    pub recovery_available: bool,
}

/// Classify a material job by how it produces its output. Only a recorded
/// provider earns a category, and only Meshy is classified as paid here.
pub fn provider_billing(provider_id: Option<&str>, mode: &str) -> (&'static str, bool) {
    match provider_id.map(str::trim).filter(|value| !value.is_empty()) {
        Some(texture_providers::MESHY_PROVIDER_ID) => ("paid_cloud", true),
        Some(_) => ("unknown", false),
        None if mode == "texture_apply" => ("local", false),
        None => ("unknown", false),
    }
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
    // Provider columns live in migration 28; a project that has not run it yet
    // simply reports no provider instead of failing the whole result.
    let provider = db
        .query_row(
            "SELECT provider_id, provider_model, provider_task_id, provider_resolution, \
                    delivered_resolution, consumed_credits, generated_maps_json, geometry_check_json \
             FROM material_texture_jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .ok();
    let generated_maps = provider
        .as_ref()
        .and_then(|row| row.6.as_deref())
        .and_then(|json| serde_json::from_str::<Vec<String>>(json).ok())
        .unwrap_or_default();
    let geometry_check = provider
        .as_ref()
        .and_then(|row| row.7.as_deref())
        .and_then(|json| serde_json::from_str::<GeometryCheck>(json).ok());

    // Paid-task lifecycle columns live in migration 29; a project that has not
    // run it reports them as absent instead of failing the whole result.
    let lifecycle = db
        .query_row(
            "SELECT submission_state, submission_at_ms, remote_state, cancel_state, \
                    recovery_state \
             FROM material_texture_jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .ok();
    let provider_id = provider.as_ref().and_then(|row| row.0.clone());
    let provider_task_id = provider.as_ref().and_then(|row| row.2.clone());
    let output_asset_id = row.5.clone();
    let (provider_category, provider_is_paid) = provider_billing(provider_id.as_deref(), &row.6);
    // A job with no recorded provider is not classified as free: only a recorded
    // local workflow earns that label.
    let recovery_available = provider_task_id.is_some() && output_asset_id.is_none();
    let staged_files = staged_provider_files(project, job_id);

    Ok(MaterialTextureResult {
        job_id: row.0,
        status: row.1,
        processing_stage: row.2,
        source_asset_id: row.3,
        texture_asset_id: row.4,
        output_asset_id,
        mode: row.6,
        prompt: row.7,
        style: row.8,
        resolution: row.9 as u32,
        quality: row.10,
        applied_maps: parse_list(row.11),
        missing_maps: parse_list(row.12),
        generated_maps,
        provider_id: provider.as_ref().and_then(|row| row.0.clone()),
        provider_model: provider.as_ref().and_then(|row| row.1.clone()),
        provider_task_id: provider.as_ref().and_then(|row| row.2.clone()),
        provider_resolution: provider
            .as_ref()
            .and_then(|row| row.3)
            .map(|value| value as u32),
        delivered_resolution: provider
            .as_ref()
            .and_then(|row| row.4)
            .map(|value| value as u32),
        consumed_credits: provider.as_ref().and_then(|row| row.5),
        geometry_check,
        uv,
        uv_method: row.14,
        output_glb_path: row.15,
        blender_log_path: row.16,
        report_path: row.17,
        error_code: row.18,
        error_message: row.19,
        submission_state: lifecycle.as_ref().and_then(|row| row.0.clone()),
        submission_at_ms: lifecycle.as_ref().and_then(|row| row.1),
        remote_state: lifecycle.as_ref().and_then(|row| row.2.clone()),
        cancel_state: lifecycle.as_ref().and_then(|row| row.3.clone()),
        recovery_state: lifecycle.as_ref().and_then(|row| row.4.clone()),
        provider_category: provider_category.to_string(),
        provider_is_paid,
        recovery_available,
        staged_files,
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
                m.style, m.resolution, m.created_at_ms, m.provider_task_id, m.processing_stage \
         FROM material_texture_jobs m LEFT JOIN jobs j ON j.job_id = m.job_id \
         ORDER BY m.created_at_ms DESC, m.job_id DESC LIMIT 200",
    )?;
    let rows = statement.query_map([], |row| {
        let output_asset_id: Option<String> = row.get(3)?;
        let provider_task_id: Option<String> = row.get(7)?;
        Ok(MaterialTextureJobSummary {
            job_id: row.get(0)?,
            status: row.get(1)?,
            source_asset_id: row.get(2)?,
            recovery_available: provider_task_id.is_some() && output_asset_id.is_none(),
            output_asset_id,
            style: row.get(4)?,
            resolution: row.get(5)?,
            created_at_ms: row.get(6)?,
            provider_task_id,
            processing_stage: row.get(8)?,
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
    validate_request(&payload.request)?;
    if payload.request.texture_asset_id.is_some() {
        execute_texture_apply(project, job_id, payload)
    } else {
        execute_ai_generate(project, job_id, payload)
    }
}

/// Apply an image already in the asset library to the model's UV layout.
fn execute_texture_apply(
    project: &ProjectState,
    job_id: &str,
    payload: &MaterialTextureJobPayload,
) -> Result<(), MaterialTextureError> {
    let request = &payload.request;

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

/// Everything the paid-task lifecycle knows about one material job.
#[derive(Clone, Debug, Default)]
pub struct ProviderRecord {
    pub task_id: Option<String>,
    pub submission_state: Option<String>,
    pub output_asset_id: Option<String>,
}

impl ProviderRecord {
    /// A submission was sent but no task id came back: it may have been billed.
    pub fn submission_is_ambiguous(&self) -> bool {
        self.task_id.is_none()
            && matches!(
                self.submission_state.as_deref(),
                Some("requested") | Some("unknown")
            )
    }
}

pub fn provider_record(project: &ProjectState, job_id: &str) -> Option<ProviderRecord> {
    let db = project.db.lock().ok()?;
    db.query_row(
        "SELECT provider_task_id, submission_state, output_asset_id \
         FROM material_texture_jobs WHERE job_id=?1",
        rusqlite::params![job_id],
        |row| {
            Ok(ProviderRecord {
                task_id: row.get(0)?,
                submission_state: row.get(1)?,
                output_asset_id: row.get(2)?,
            })
        },
    )
    .ok()
}

fn set_submission_state(project: &ProjectState, job_id: &str, state: &str) {
    let db = project.db.lock().unwrap();
    let now = now_ms();
    let _ = db.execute(
        "UPDATE material_texture_jobs SET submission_state=?2, submission_at_ms=?3, \
                updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, state, now],
    );
}

fn set_remote_state(project: &ProjectState, job_id: &str, state: &str) {
    let db = project.db.lock().unwrap();
    let _ = db.execute(
        "UPDATE material_texture_jobs SET remote_state=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, state, now_ms()],
    );
}

fn set_recovery_state(project: &ProjectState, job_id: &str, state: &str) {
    let db = project.db.lock().unwrap();
    let _ = db.execute(
        "UPDATE material_texture_jobs SET recovery_state=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, state, now_ms()],
    );
}

fn record_recovery_message(project: &ProjectState, job_id: &str, code: &str, message: &str) {
    let db = project.db.lock().unwrap();
    let _ = db.execute(
        "UPDATE material_texture_jobs SET error_code=?2, error_message=?3, updated_at_ms=?4 \
         WHERE job_id=?1",
        rusqlite::params![job_id, code, message, now_ms()],
    );
}

/// Store the accepted task id the moment Meshy returns it. The caller turns a
/// failure here into an unknown-submission outcome, never a resubmit.
fn record_submission(project: &ProjectState, job_id: &str, task_id: &str) -> Result<(), String> {
    let db = project
        .db
        .lock()
        .map_err(|_| "database lock poisoned".to_string())?;
    let now = now_ms();
    let changed = db
        .execute(
            "UPDATE material_texture_jobs SET provider_id=?2, provider_model=?3, \
                    provider_task_id=?4, provider_resolution=?5, submission_state='accepted', \
                    submission_at_ms=COALESCE(submission_at_ms, ?6), remote_state='submitted', \
                    updated_at_ms=?6 WHERE job_id=?1",
            rusqlite::params![
                job_id,
                texture_providers::MESHY_PROVIDER_ID,
                texture_providers::MESHY_MODEL,
                task_id,
                texture_providers::PROVIDER_TEXTURE_RESOLUTION as i64,
                now,
            ],
        )
        .map_err(|error| error.to_string())?;
    if changed != 1 {
        return Err(format!("no material job row for {job_id}"));
    }
    Ok(())
}

/// Record a real cancellation: stop locally, ask Meshy only when a task exists,
/// and store what it actually answered. Returns the honest one-line reason.
pub fn record_cancelled(project: &ProjectState, job_id: &str) -> String {
    // Read what is already known so a repeated cancellation does not ask Meshy
    // twice and turn a confirmed cancellation into a stale refusal.
    let existing = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT provider_task_id, cancel_state, remote_state FROM material_texture_jobs \
             WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .ok()
    };
    let (state, detail) = match existing {
        Some((task_id, Some(state), remote)) => {
            let state = state.to_ascii_lowercase();
            if state == "confirmed" || state == "refused" || state == "local_only" {
                let detail = cancel_detail(&state);
                return store_cancellation(project, job_id, &state, &detail);
            }
            match task_id {
                // The provider already reports the task cancelled: nothing to ask.
                Some(_) if remote.as_deref() == Some("CANCELED") => {
                    ("confirmed".to_string(), cancel_detail("confirmed"))
                }
                Some(task_id) => {
                    let credential = texture_providers::credential().unwrap_or_default();
                    let outcome = texture_providers::cancel_task(&task_id, &credential, None);
                    (
                        outcome.as_str().to_string(),
                        outcome.detail().to_string(),
                    )
                }
                None => ("local_only".to_string(), cancel_detail("local_only")),
            }
        }
        Some((Some(task_id), None, remote)) => {
            if remote.as_deref() == Some("CANCELED") {
                ("confirmed".to_string(), cancel_detail("confirmed"))
            } else {
                let credential = texture_providers::credential().unwrap_or_default();
                let outcome = texture_providers::cancel_task(&task_id, &credential, None);
                (
                    outcome.as_str().to_string(),
                    outcome.detail().to_string(),
                )
            }
        }
        Some((None, _, _)) => ("local_only".to_string(), cancel_detail("local_only")),
        None => ("local_only".to_string(), "the material job could not be read".to_string()),
    };
    store_cancellation(project, job_id, &state, &detail)
}

fn cancel_detail(state: &str) -> String {
    match state {
        "confirmed" => "the local job stopped and Meshy accepted the cancellation of the queued task",
        "refused" => {
            "the local job stopped, but Meshy already started this task: it was not cancelled and may \
             still finish"
        }
        "not_reached" => {
            "the local job stopped, but the cancellation did not reach Meshy, so the remote task state \
             is unknown"
        }
        "local_only" => "the job stopped before any Meshy request, so nothing was charged",
        other => return format!("the job stopped; cancellation recorded as {other}"),
    }
    .to_string()
}

fn store_cancellation(
    project: &ProjectState,
    job_id: &str,
    state: &str,
    detail: &str,
) -> String {
    {
        let db = project.db.lock().unwrap();
        let _ = db.execute(
            "UPDATE material_texture_jobs SET cancel_state=?2, processing_stage='cancelled', \
                    submission_state=CASE WHEN provider_task_id IS NULL \
                                          AND submission_state='requested' \
                                          THEN 'rejected' ELSE submission_state END, \
                    error_code=NULL, error_message=?3, updated_at_ms=?4 WHERE job_id=?1",
            rusqlite::params![job_id, state, detail, now_ms()],
        );
    }
    detail.to_string()
}

/// Finish a job from a task Meshy already charged for. Never submits anything.
#[allow(clippy::too_many_arguments)]
fn resume_paid_task(
    project: &ProjectState,
    job_id: &str,
    request: &MaterialTextureRequest,
    source_bytes: &[u8],
    source_path: &Path,
    uv: &UvInspection,
    credential: &str,
    task_id: &str,
) -> Result<(), MaterialTextureError> {
    update_stage(project, job_id, "provider_recovered", 70);
    let task = texture_providers::fetch_task(task_id, credential, None)?;
    set_remote_state(project, job_id, &task.status);
    match task.status.as_str() {
        "SUCCEEDED" => {
            let download = match staged_provider_output(project, job_id, task.consumed_credits)? {
                Some(download) => download,
                None => {
                    let urls = texture_providers::urls_from_task(&task)?;
                    texture_providers::download_urls(&texture_providers::RetextureUrls {
                        task_id: task_id.to_string(),
                        ..urls
                    })?
                }
            };
            process_provider_output(
                project,
                job_id,
                request,
                source_bytes,
                source_path,
                uv,
                download,
            )
        }
        "FAILED" => Err(MaterialTextureError::ProviderFailed(format!(
            "Meshy reported task {task_id} as failed: {}",
            task.error_message.as_deref().unwrap_or("no reason given")
        ))),
        "CANCELED" => Err(MaterialTextureError::ProviderCancelled),
        other => Err(MaterialTextureError::ProviderPending(format!(
            "Meshy task {task_id} is still {other}; no new task was created. Recover this job \
             again once Meshy finishes"
        ))),
    }
}

/// Provider files an earlier attempt already wrote, so recovery does not
/// download the same output twice.
fn staged_provider_output(
    project: &ProjectState,
    job_id: &str,
    credits: Option<u64>,
) -> Result<Option<texture_providers::RetextureDownload>, MaterialTextureError> {
    let dir = provider_staging_dir(project, job_id)?;
    let glb_path = dir.join("provider_model.glb");
    if !glb_path.is_file() {
        return Ok(None);
    }
    let glb = fs::read(&glb_path)?;
    if !texture_providers::is_glb(&glb) {
        return Ok(None);
    }
    let mut maps: std::collections::BTreeMap<String, Vec<u8>> = std::collections::BTreeMap::new();
    let mut provider_maps = Vec::new();
    for map in AI_GENERATED_MAPS {
        let path = dir.join(format!("{map}.png"));
        if !path.is_file() {
            continue;
        }
        let bytes = fs::read(&path)?;
        if bytes.is_empty() {
            continue;
        }
        provider_maps.push(map.to_string());
        maps.insert(map.to_string(), bytes);
    }
    if !maps.contains_key("base_color") {
        return Ok(None);
    }
    Ok(Some(texture_providers::RetextureDownload {
        task_id: String::new(),
        glb,
        maps,
        provider_maps,
        consumed_credits: credits,
        polls: 0,
    }))
}

/// Reattach an interrupted material job to the Meshy task it already paid for.
///
/// Safe by construction: it reads the persisted task and never creates one. The
/// queue job keeps its terminal state; the material row records what happened
/// and `recoveryState` tells the UI whether the output was recovered.
pub fn recover_interrupted_job(
    project: &ProjectState,
    job_id: &str,
) -> Result<MaterialTextureResult, MaterialTextureError> {
    let result = recover_interrupted_job_inner(project, job_id);
    if let Err(error) = &result {
        record_failure(project, job_id, error);
        set_recovery_state(project, job_id, "failed");
    }
    result
}

fn recover_interrupted_job_inner(
    project: &ProjectState,
    job_id: &str,
) -> Result<MaterialTextureResult, MaterialTextureError> {
    let payload: MaterialTextureJobPayload = {
        let db = project.db.lock().unwrap();
        let raw: Option<String> = db
            .query_row(
                "SELECT payload_json FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
            .ok();
        serde_json::from_str(&raw.ok_or(MaterialTextureError::JobNotFound)?).map_err(|error| {
            MaterialTextureError::InvalidInput(format!(
                "the stored job payload is unreadable: {error}"
            ))
        })?
    };
    let record = provider_record(project, job_id).ok_or(MaterialTextureError::JobNotFound)?;
    if record.output_asset_id.is_some() {
        return get_result(project, job_id);
    }
    let Some(task_id) = record.task_id.clone() else {
        // No task id was ever recorded, so there is nothing to reattach to.
        let (state, code, message) = if record.submission_is_ambiguous() {
            (
                "submission_unknown",
                "MATERIAL_PROVIDER_SUBMISSION_UNKNOWN",
                "Meshy may have created a paid task for this job, but no task id reached NEXORA. \
                 It will not be submitted again: check the Meshy retexture tasks, and create a \
                 new generation only if none exists",
            )
        } else {
            (
                "not_submitted",
                "MATERIAL_PROVIDER_NOT_SUBMITTED",
                "this job never reached Meshy, so nothing was charged; create a new generation to \
                 try again",
            )
        };
        set_recovery_state(project, job_id, state);
        record_recovery_message(project, job_id, code, message);
        return get_result(project, job_id);
    };
    let credential = texture_providers::credential().ok_or_else(|| {
        MaterialTextureError::ProviderNotConfigured(format!(
            "set the {} environment variable to a Meshy API key",
            texture_providers::MESHY_API_KEY_ENV
        ))
    })?;
    let (source_path, source_kind, _) = asset_row(project, &payload.request.source_asset_id)?;
    if source_kind != "model3d" {
        return Err(MaterialTextureError::SourceNotModel3d);
    }
    let source_path = PathBuf::from(source_path);
    let source_bytes = fs::read(&source_path)?;
    let uv = inspect_glb(&source_bytes)?;
    match resume_paid_task(
        project,
        job_id,
        &payload.request,
        &source_bytes,
        &source_path,
        &uv,
        &credential,
        &task_id,
    ) {
        Ok(()) => {
            set_recovery_state(project, job_id, "recovered");
            get_result(project, job_id)
        }
        // Still running remotely is not a failure: keep the task tracked.
        Err(MaterialTextureError::ProviderPending(message)) => {
            set_recovery_state(project, job_id, "remote_running");
            record_recovery_message(project, job_id, "MATERIAL_PROVIDER_PENDING", &message);
            get_result(project, job_id)
        }
        // The documented result window passed: preserve the unresolved state.
        Err(MaterialTextureError::TaskUnavailable(detail)) => {
            set_recovery_state(project, job_id, "remote_unavailable");
            record_recovery_message(
                project,
                job_id,
                "MATERIAL_PROVIDER_TASK_UNAVAILABLE",
                &format!(
                    "Meshy task {task_id} can no longer be read ({detail}); nothing was \
                     regenerated and the charge stands"
                ),
            );
            get_result(project, job_id)
        }
        Err(error) => Err(error),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), MaterialTextureError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("tmp");
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)?;
    Ok(())
}

fn provider_staging_path(project: &ProjectState, job_id: &str) -> Option<PathBuf> {
    let job = Uuid::parse_str(job_id).ok()?;
    Some(
        project
            .root
            .join(".nexora")
            .join("jobs")
            .join(job.to_string())
            .join("material_texture")
            .join("provider"),
    )
}

fn provider_staging_dir(
    project: &ProjectState,
    job_id: &str,
) -> Result<PathBuf, MaterialTextureError> {
    let dir = provider_staging_path(project, job_id)
        .ok_or_else(|| MaterialTextureError::InvalidInput("invalid job id".into()))?;
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Provider files this job already staged. Read without creating the directory:
/// opening an old job must not write anything into the project.
fn staged_provider_files(project: &ProjectState, job_id: &str) -> Vec<String> {
    let Some(dir) = provider_staging_path(project, job_id) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect();
    files.sort();
    files
}

/// Paint an existing model with a real AI texture provider.
///
/// The provider never becomes the source of truth for the mesh: its returned GLB
/// must match the source's vertex and triangle counts before anything is wired,
/// and the final Blender output is compared against the source again. A result
/// that moved vertices or changed the face count is rejected, not registered.
fn execute_ai_generate(
    project: &ProjectState,
    job_id: &str,
    payload: &MaterialTextureJobPayload,
) -> Result<(), MaterialTextureError> {
    let request = &payload.request;
    validate_ai_maps(&request.maps)?;

    let provider_id = payload
        .texture_provider_id
        .as_deref()
        .unwrap_or(texture_providers::MESHY_PROVIDER_ID);
    if provider_id != texture_providers::MESHY_PROVIDER_ID {
        return Err(MaterialTextureError::ProviderNotConfigured(format!(
            "{provider_id} is not a texture provider this build implements; only {} can paint an \
             existing mesh",
            texture_providers::MESHY_PROVIDER_ID
        )));
    }
    let credential = texture_providers::credential().ok_or_else(|| {
        MaterialTextureError::ProviderNotConfigured(format!(
            "set the {} environment variable to a Meshy API key",
            texture_providers::MESHY_API_KEY_ENV
        ))
    })?;

    let (source_path, source_kind, _) = asset_row(project, &request.source_asset_id)?;
    if source_kind != "model3d" {
        return Err(MaterialTextureError::SourceNotModel3d);
    }
    let source_path = PathBuf::from(source_path);
    let source_bytes = fs::read(&source_path)?;
    let uv = inspect_glb(&source_bytes)?;
    if uv.primitive_count == 0 {
        return Err(MaterialTextureError::InvalidInput(
            "the source model has no mesh primitives to texture".into(),
        ));
    }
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
                    Some("provider_generated")
                },
                now_ms(),
            ],
        );
    }
    update_stage(project, job_id, "uv_validated", 8);

    // A job that already owns a Meshy task is resumed, never resubmitted: a
    // crash, a restart or a manual requeue must not buy a second paid task.
    if let Some(record) = provider_record(project, job_id) {
        if let Some(task_id) = record.task_id.clone() {
            return resume_paid_task(
                project,
                job_id,
                request,
                &source_bytes,
                &source_path,
                &uv,
                &credential,
                &task_id,
            );
        }
        if record.output_asset_id.is_some() {
            return Ok(());
        }
        // Sent but never acknowledged: Meshy may have billed it. Refuse to send
        // it again; only an explicit recovery or a new generation may proceed.
        if record.submission_is_ambiguous() {
            return Err(MaterialTextureError::SubmissionUnknown(
                "an earlier attempt may have created a paid Meshy task, so this job was not \
                 submitted again; recover the existing task instead"
                    .into(),
            ));
        }
    }

    let plan = RetexturePlan {
        prompt: request.prompt.clone(),
        style: request.style.clone(),
        resolution: request.resolution,
        maps: request.maps.clone(),
        keep_uv: uv.has_usable_uvs,
    };
    // Record the intent before the request leaves the machine: if NEXORA dies
    // mid-transmit, the next start must know that a paid task may exist.
    set_submission_state(project, job_id, "requested");
    let mut cancelled = || job_is_cancelled(project, job_id);
    let mut progress = |stage: &str, percent: u32| update_stage(project, job_id, stage, percent);
    let mut record_task = |task_id: &str| record_submission(project, job_id, task_id);
    let download = match texture_providers::execute_retexture(
        &source_bytes,
        &plan,
        &credential,
        None,
        &mut record_task,
        &mut cancelled,
        &mut progress,
    ) {
        Ok(download) => download,
        Err(error) => {
            if matches!(error, texture_providers::TextureProviderError::Cancelled) {
                // The job may already own a task, so the submission state is left
                // alone. The queue records the cancellation once, with what Meshy
                // actually answered.
                return Err(error.into());
            }
            let state = if error.may_have_created_task() {
                "unknown"
            } else {
                "rejected"
            };
            set_submission_state(project, job_id, state);
            return Err(error.into());
        }
    };
    // The provider finished this task, so the submission is no longer in doubt.
    set_submission_state(project, job_id, "accepted");
    process_provider_output(
        project,
        job_id,
        request,
        &source_bytes,
        &source_path,
        &uv,
        download,
    )
}

/// Turn a provider result into a reviewable asset. Shared by a live run and by
/// recovery, so a recovered paid task gets exactly the same validation.
#[allow(clippy::too_many_arguments)]
fn process_provider_output(
    project: &ProjectState,
    job_id: &str,
    request: &MaterialTextureRequest,
    source_bytes: &[u8],
    source_path: &Path,
    uv: &UvInspection,
    download: texture_providers::RetextureDownload,
) -> Result<(), MaterialTextureError> {
    // Persist the billed task, its credits and the provider's own status before
    // any further work: a crash now still leaves a trace of what was charged.
    {
        let db = project.db.lock().unwrap();
        let now = now_ms();
        let _ = db.execute(
            "UPDATE material_texture_jobs SET provider_id=?2, provider_model=?3, \
                    provider_task_id=COALESCE(NULLIF(?4,''), provider_task_id), \
                    provider_resolution=?5, consumed_credits=COALESCE(?6, consumed_credits), \
                    submission_state='accepted', remote_state='succeeded', recovery_state=NULL, \
                    processing_stage='provider_output_received', updated_at_ms=?7 WHERE job_id=?1",
            rusqlite::params![
                job_id,
                texture_providers::MESHY_PROVIDER_ID,
                texture_providers::MESHY_MODEL,
                download.task_id,
                texture_providers::PROVIDER_TEXTURE_RESOLUTION as i64,
                download.consumed_credits.map(|value| value as i64),
                now,
            ],
        );
    }

    // The provider may renumber vertices, but it may not move them, drop faces
    // or rebuild the mesh: a different shape is refused before any texture is
    // wired.
    let provider_geometry = verify_geometry(source_bytes, &download.glb)?;
    if !provider_geometry.shape_preserved() {
        return Err(MaterialTextureError::ProviderGeometryModified(format!(
            "the provider returned a different mesh: {}",
            provider_geometry.detail
        )));
    }

    let staging = provider_staging_dir(project, job_id)?;
    let provider_glb = staging.join("provider_model.glb");
    atomic_write(&provider_glb, &download.glb)?;

    update_stage(project, job_id, "preparing_textures", 76);
    let mut prepared: Vec<(texture_providers::PreparedMap, PathBuf)> = Vec::new();
    for (map, bytes) in &download.maps {
        let prepared_map = texture_providers::prepare_map(map, bytes, request.resolution)?;
        let path = staging.join(format!("{map}.png"));
        atomic_write(&path, &prepared_map.bytes)?;
        prepared.push((prepared_map, path));
    }
    let base_color = prepared
        .iter()
        .find(|(map, _)| map.map == "base_color")
        .map(|(_, path)| path.clone())
        .ok_or_else(|| {
            MaterialTextureError::ProviderOutputInvalid(
                "the provider returned no base colour map".into(),
            )
        })?;

    let mut paths = blender_adapter::MaterialMapPaths {
        base_color: base_color.clone(),
        ..Default::default()
    };
    for (map, path) in &prepared {
        mix_map(&mut paths, &map.map, path, request.maps.as_slice());
    }
    let applied_maps: Vec<String> = SUPPORTED_MAPS
        .into_iter()
        .filter(|map| {
            prepared.iter().any(|(entry, _)| entry.map == *map)
                && (*map == "base_color" || request.maps.iter().any(|asked| asked.as_str() == *map))
        })
        .map(|map| map.to_string())
        .collect();
    let missing_maps: Vec<String> = SUPPORTED_MAPS
        .into_iter()
        .filter(|map| !applied_maps.iter().any(|applied| applied == *map))
        .map(|map| map.to_string())
        .collect();

    update_stage(project, job_id, "blender_material_apply", 80);
    let (roughness, metallic) = style_pbr_values(&request.style);
    let outcome = blender_adapter::apply_material_maps(
        project,
        job_id,
        &provider_glb,
        &paths,
        &request.style,
        request.resolution,
        roughness,
        metallic,
        // The provider GLB must carry UVs: either the source's own layout or
        // the layout Meshy generated for an unwrapped mesh.
        "require",
    )
    .map_err(|error| MaterialTextureError::Blender(error.to_string()))?;

    let output_bytes = fs::read(&outcome.output_glb)?;
    if output_bytes.is_empty() {
        return Err(MaterialTextureError::MissingOutput);
    }
    let geometry_check = verify_geometry(source_bytes, &output_bytes)?;
    if !geometry_check.topology_preserved() {
        return Err(MaterialTextureError::ProviderGeometryModified(format!(
            "the textured output no longer matches the source: {}",
            geometry_check.detail
        )));
    }

    update_stage(project, job_id, "registering_output", 90);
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
        source_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "model".into())
    );
    let mut provenance_prompt = request.prompt.trim().to_string();
    provenance_prompt.truncate(2000);
    let prompt_sent = texture_providers::compose_prompt(&request.prompt, &request.style);
    let delivered_resolution = prepared.first().map(|(map, _)| map.width).unwrap_or(request.resolution);
    let generated_maps: Vec<String> = download.provider_maps.clone();
    let settings = serde_json::json!({
        "schemaVersion": 1,
        "mode": "ai_generate",
        "providerId": texture_providers::MESHY_PROVIDER_ID,
        "providerModel": texture_providers::MESHY_MODEL,
        "providerTaskId": download.task_id,
        "providerPollCount": download.polls,
        "promptSent": prompt_sent,
        "style": request.style,
        "requestedResolution": request.resolution,
        "providerTextureResolution": texture_providers::PROVIDER_TEXTURE_RESOLUTION,
        "deliveredResolution": delivered_resolution,
        "consumedCredits": download.consumed_credits,
        "mapsRequested": request.maps,
        "mapsGenerated": generated_maps,
        "mapsApplied": applied_maps,
        "mapsMissing": missing_maps,
        "uvMethod": if uv.has_usable_uvs { "existing" } else { "provider_generated" },
        "geometryCheck": geometry_check,
    });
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
             VALUES (?1,?2,'generated',?3,?4,?5,'known',?6,'known',?7,NULL,?8,NULL,0,1,?9,?10,?11)",
            rusqlite::params![
                output_asset_id,
                request.source_asset_id,
                texture_providers::MESHY_PROVIDER_ID,
                texture_providers::MESHY_ADAPTER_VERSION,
                texture_providers::MESHY_MODEL,
                "https://docs.meshy.ai/en/api/retexture",
                texture_providers::MESHY_MODEL,
                provenance_prompt,
                settings.to_string(),
                job_id,
                now,
            ],
        )?;
        tx.execute(
            "UPDATE material_texture_jobs SET output_asset_id=?2, applied_maps_json=?3, \
                    missing_maps_json=?4, generated_maps_json=?5, output_glb_path=?6, \
                    blender_log_path=?7, report_path=?8, uv_method=?9, geometry_check_json=?10, \
                    delivered_resolution=?11, processing_stage='completed', recovery_state=NULL, \
                    updated_at_ms=?12, completed_at_ms=?12 WHERE job_id=?1",
            rusqlite::params![
                job_id,
                output_asset_id,
                serde_json::to_string(&applied_maps).ok(),
                serde_json::to_string(&missing_maps).ok(),
                serde_json::to_string(&generated_maps).ok(),
                master_path.to_string_lossy(),
                outcome.log_path.to_string_lossy(),
                outcome.report_path.to_string_lossy(),
                if uv.has_usable_uvs {
                    "existing"
                } else {
                    "provider_generated"
                },
                serde_json::to_string(&geometry_check).ok(),
                delivered_resolution as i64,
                now,
            ],
        )?;
        tx.commit()?;
    }
    update_stage(project, job_id, "completed", 100);
    Ok(())
}

fn mix_map(
    paths: &mut blender_adapter::MaterialMapPaths,
    map: &str,
    path: &Path,
    requested: &[String],
) {
    match map {
        "normal" if requested.iter().any(|asked| asked == "normal") => {
            paths.normal = Some(path.to_path_buf())
        }
        "roughness" if requested.iter().any(|asked| asked == "roughness") => {
            paths.roughness = Some(path.to_path_buf())
        }
        "metallic" if requested.iter().any(|asked| asked == "metallic") => {
            paths.metallic = Some(path.to_path_buf())
        }
        _ => {}
    }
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
                approved_job_id, created_at_ms, updated_at_ms, decision_source, actor_type, \
                actor_id, approval_stage, decision_at_ms, provenance_json) \
         VALUES (?1,'approved','user',?2,?3,?2,?2,'user','user','local-user','texture_output',?2, \
                '{\"actorType\":\"user\",\"decisionSource\":\"user\",\"approvalStage\":\"texture_output\",\"detail\":\"explicit approval in the material review gate\"}') \
         ON CONFLICT(asset_id) DO UPDATE SET status='approved', approved_by='user', \
                approved_at_ms=excluded.approved_at_ms, approved_job_id=excluded.approved_job_id, \
                rejection_reason=NULL, updated_at_ms=excluded.updated_at_ms, \
                decision_source='user', actor_type='user', actor_id='local-user', \
                approval_stage='texture_output', decision_at_ms=excluded.decision_at_ms",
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
                rejection_reason, approved_job_id, created_at_ms, updated_at_ms, \
                decision_source, actor_type, actor_id, approval_stage, decision_at_ms) \
         VALUES (?1,'rejected','user',?2,?3,?4,?2,?2,'user','user','local-user','texture_output',?2) \
         ON CONFLICT(asset_id) DO UPDATE SET status='rejected', approved_by='user', \
                approved_at_ms=excluded.approved_at_ms, rejection_reason=excluded.rejection_reason, \
                updated_at_ms=excluded.updated_at_ms, decision_source='user', actor_type='user', \
                actor_id='local-user', approval_stage='texture_output', \
                decision_at_ms=excluded.decision_at_ms",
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

    fn glb_with_bin(json: serde_json::Value, bin: &[u8]) -> Vec<u8> {
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin_bytes = bin.to_vec();
        while bin_bytes.len() % 4 != 0 {
            bin_bytes.push(0);
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin_bytes.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(&json_bytes);
        bytes.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"BIN\0");
        bytes.extend_from_slice(&bin_bytes);
        bytes
    }

    fn tri_glb(positions: &[[f32; 3]], index_count: usize) -> Vec<u8> {
        let mut bin = Vec::new();
        for position in positions {
            for axis in position {
                bin.extend_from_slice(&axis.to_le_bytes());
            }
        }
        let position_bytes = bin.len();
        for index in 0..index_count {
            bin.extend_from_slice(&((index % positions.len()) as u16).to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "buffers": [{"byteLength": position_bytes + index_count * 2}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": position_bytes},
                {"buffer": 0, "byteOffset": position_bytes, "byteLength": index_count * 2}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": index_count, "type": "SCALAR"}
            ],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]}]
        });
        glb_with_bin(json, &bin)
    }

    const TRIANGLE: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];

    #[test]
    fn geometry_check_accepts_the_same_mesh_with_new_materials() {
        let source = tri_glb(&TRIANGLE, 3);
        let check = verify_geometry(&source, &source).unwrap();
        assert_eq!(check.source_triangles, 1);
        assert_eq!(check.output_triangles, 1);
        assert_eq!(check.source_vertices, 3);
        assert!(check.positions_compared);
        assert_eq!(check.max_position_delta, Some(0.0));
        assert!(check.exact());
        assert!(check.topology_preserved());
        assert!(check.detail.contains("match the source"));
    }

    #[test]
    fn geometry_check_rejects_a_rebuilt_or_decimated_mesh() {
        let source = tri_glb(&TRIANGLE, 3);
        let two_triangles = tri_glb(&TRIANGLE, 6);
        let check = verify_geometry(&source, &two_triangles).unwrap();
        assert!(!check.exact());
        assert!(!check.topology_preserved());
        assert!(check.detail.contains("triangle count changed from 1 to 2"));
    }

    #[test]
    fn geometry_check_rejects_moved_vertices() {
        let source = tri_glb(&TRIANGLE, 3);
        let moved = tri_glb(
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.5, 0.0]],
            3,
        );
        let check = verify_geometry(&source, &moved).unwrap();
        assert!(check.positions_compared);
        assert!(check.max_position_delta.unwrap() > check.tolerance);
        assert!(!check.exact());
        assert!(!check.topology_preserved());
        assert!(check.detail.contains("vertices moved"));
    }

    #[test]
    fn geometry_check_allows_vertex_splits_but_not_lost_faces() {
        let source = tri_glb(&TRIANGLE, 3);
        let split = tri_glb(
            &[
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            3,
        );
        let check = verify_geometry(&source, &split).unwrap();
        assert!(!check.exact());
        assert!(check.topology_preserved());
        assert!(!check.positions_compared);
        assert!(check.detail.contains("vertex count changed"));
    }

    #[test]
    fn geometry_check_accepts_reordered_vertices_but_reports_the_reorder() {
        let source = tri_glb(&TRIANGLE, 3);
        let reordered = tri_glb(&[TRIANGLE[2], TRIANGLE[0], TRIANGLE[1]], 3);
        let check = verify_geometry(&source, &reordered).unwrap();
        assert!(check.positions_compared);
        assert!(check.positions_reordered);
        assert!(check.positions_match());
        assert!(check.topology_preserved());
        // Order changed, so it is not reported as byte-for-byte identical.
        assert!(!check.exact());
        assert!(check.detail.contains("different order"));
    }

    #[test]
    fn geometry_check_refuses_files_that_are_not_glb() {
        let source = tri_glb(&TRIANGLE, 3);
        assert!(verify_geometry(&source, b"not a glb").is_err());
        assert!(verify_geometry(b"not a glb", &source).is_err());
    }

    #[test]
    fn ai_requests_refuse_maps_the_provider_cannot_produce() {
        assert!(validate_ai_maps(&["base_color".into(), "normal".into(), "roughness".into()]).is_ok());
        let blocked = validate_ai_maps(&["base_color".into(), "ambient_occlusion".into()]);
        assert!(blocked.unwrap_err().to_string().contains("ambient_occlusion"));
        assert!(validate_ai_maps(&["height".into()]).is_err());
        // Base colour is mandatory: a job with no colour map has nothing to apply.
        assert!(validate_ai_maps(&["normal".into()]).is_err());
    }

    #[test]
    fn request_mode_follows_the_texture_source() {
        assert_eq!(request_mode(&request()), "texture_apply");
        let mut generated = request();
        generated.texture_asset_id = None;
        assert_eq!(request_mode(&generated), "ai_generate");
        // A prompt alone is enough to queue an AI job; a prompt plus an image is
        // still an image-library job.
        assert!(validate_request(&generated).is_ok());
        let mut bad = generated.clone();
        bad.maps = vec!["height".into()];
        assert!(validate_request(&bad).is_err());
    }

    #[test]
    fn provider_errors_map_to_distinct_material_codes() {
        let cases = [
            (
                TextureProviderError::NotConfigured,
                "MATERIAL_PROVIDER_NOT_CONFIGURED",
            ),
            (
                TextureProviderError::Cancelled,
                "MATERIAL_PROVIDER_CANCELLED",
            ),
            (
                TextureProviderError::Malformed("bad output".into()),
                "MATERIAL_PROVIDER_OUTPUT_INVALID",
            ),
            (
                TextureProviderError::PaymentRequired("credits".into()),
                "MATERIAL_PROVIDER_FAILED",
            ),
        ];
        for (error, expected) in cases {
            let material: MaterialTextureError = error.into();
            assert_eq!(material.code(), expected);
            // A provider failure is never replayed automatically.
            assert!(!material.retryable());
        }
    }
    fn lifecycle_project() -> (tempfile::TempDir, crate::project::ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let project =
            crate::project::ProjectState::create(&dir.path().join("project"), "Lifecycle").unwrap();
        (dir, project)
    }

    /// A material job row as a crash would leave it: the queue job is terminal and
    /// the material row carries whatever the paid lifecycle managed to record.
    fn insert_material_job(
        project: &crate::project::ProjectState,
        submission_state: Option<&str>,
        task_id: Option<&str>,
    ) -> String {
        let job_id = uuid::Uuid::now_v7().to_string();
        let source_asset_id = uuid::Uuid::now_v7().to_string();
        let payload = serde_json::json!({
            "request": {
                "schemaVersion": 1,
                "sourceAssetId": source_asset_id,
                "prompt": "rusty painted metal",
                "style": "realistic",
                "resolution": 1024,
                "quality": "standard",
                "maps": ["base_color"]
            },
            "textureProviderId": "cloud.meshy"
        })
        .to_string();
        let now = 1_700_000_000_000i64;
        let db = project.db.lock().unwrap();
        db.execute(
            "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, \
                    created_at_ms, updated_at_ms, max_attempts) \
             VALUES (?1, 'material.texture', 'failed', ?2, 1, ?3, ?3, 1)",
            rusqlite::params![job_id, payload, now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO material_texture_jobs (job_id, source_asset_id, mode, prompt, style, \
                    resolution, quality, requested_maps_json, submission_state, provider_task_id, \
                    created_at_ms, updated_at_ms) \
             VALUES (?1, ?2, 'ai_generate', 'rusty painted metal', 'realistic', 1024, \
                    'standard', '[\"base_color\"]', ?3, ?4, ?5, ?5)",
            rusqlite::params![job_id, source_asset_id, submission_state, task_id, now],
        )
        .unwrap();
        job_id
    }

    #[test]
    fn recovery_marks_an_ambiguous_submission_unknown_and_never_resubmits() {
        let (_dir, project) = lifecycle_project();
        // The create request left the machine but no task id came back.
        let job_id = insert_material_job(&project, Some("requested"), None);
        let result = recover_interrupted_job(&project, &job_id).unwrap();
        assert_eq!(result.recovery_state.as_deref(), Some("submission_unknown"));
        assert_eq!(
            result.error_code.as_deref(),
            Some("MATERIAL_PROVIDER_SUBMISSION_UNKNOWN")
        );
        // Nothing was invented to fill the gap.
        assert!(result.provider_task_id.is_none());
        assert!(result.consumed_credits.is_none());
        assert!(result
            .error_message
            .as_deref()
            .unwrap()
            .contains("will not be submitted again"));
    }

    #[test]
    fn recovery_of_a_job_that_never_reached_the_provider_says_nothing_was_charged() {
        let (_dir, project) = lifecycle_project();
        let job_id = insert_material_job(&project, None, None);
        let result = recover_interrupted_job(&project, &job_id).unwrap();
        assert_eq!(result.recovery_state.as_deref(), Some("not_submitted"));
        assert!(result
            .error_message
            .as_deref()
            .unwrap()
            .contains("nothing was charged"));
    }

    #[test]
    fn a_local_cancellation_is_not_reported_as_a_cancelled_remote_task() {
        let (_dir, project) = lifecycle_project();
        let job_id = insert_material_job(&project, Some("requested"), None);
        let note = record_cancelled(&project, &job_id);
        assert!(note.contains("nothing was charged"));
        let (state, stage, submission): (String, String, String) = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT COALESCE(cancel_state,''), COALESCE(processing_stage,''), \
                        COALESCE(submission_state,'') \
                 FROM material_texture_jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(state, "local_only");
        assert_eq!(stage, "cancelled");
        // A cancellation that never reached Meshy leaves no ambiguous submission
        // behind, so recovery will not warn about a possible charge.
        assert_eq!(submission, "rejected");
    }

    #[test]
    fn a_persisted_task_id_is_recoverable_and_an_ambiguous_submission_is_not() {
        let (_dir, project) = lifecycle_project();
        let ambiguous = insert_material_job(&project, Some("unknown"), None);
        let record = provider_record(&project, &ambiguous).unwrap();
        assert!(record.submission_is_ambiguous());
        assert!(record.task_id.is_none());

        // A job that already owns a task is never in doubt: it is reattached.
        let submitted = insert_material_job(&project, Some("accepted"), Some("task-1"));
        let record = provider_record(&project, &submitted).unwrap();
        assert_eq!(record.task_id.as_deref(), Some("task-1"));
        assert!(!record.submission_is_ambiguous());
    }

    #[test]
    fn billing_and_recovery_flags_follow_the_recorded_provider() {
        assert_eq!(
            provider_billing(Some("cloud.meshy"), "ai_generate"),
            ("paid_cloud", true)
        );
        assert_eq!(provider_billing(Some("  "), "texture_apply"), ("local", false));
        assert_eq!(provider_billing(None, "texture_apply"), ("local", false));
        // No provider and no local workflow is not assumed to be free.
        assert_eq!(provider_billing(None, "ai_generate"), ("unknown", false));
        assert_eq!(provider_billing(Some("other"), "ai_generate"), ("unknown", false));
    }

    #[test]
    fn staged_provider_files_are_read_without_writing_to_the_project() {
        let (_dir, project) = lifecycle_project();
        let job_id = insert_material_job(&project, Some("accepted"), Some("task-1"));
        assert!(staged_provider_files(&project, &job_id).is_empty());
        let dir = provider_staging_path(&project, &job_id).unwrap();
        assert!(
            !dir.exists(),
            "inspecting an old job must not create project files"
        );
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("provider_model.glb"), b"glTF").unwrap();
        fs::write(dir.join("base_color.png"), b"png").unwrap();
        assert_eq!(
            staged_provider_files(&project, &job_id),
            vec!["base_color.png".to_string(), "provider_model.glb".to_string()]
        );
        assert!(staged_provider_files(&project, "not-a-uuid").is_empty());
    }

    #[test]
    fn an_interrupted_paid_job_reports_recovery_availability_from_persisted_state() {
        let (_dir, project) = lifecycle_project();
        let job_id = insert_material_job(&project, Some("accepted"), Some("task-7"));
        {
            let db = project.db.lock().unwrap();
            db.execute(
                "UPDATE material_texture_jobs SET provider_id='cloud.meshy' WHERE job_id=?1",
                rusqlite::params![job_id],
            )
            .unwrap();
        }
        let result = get_result(&project, &job_id).unwrap();
        assert!(result.recovery_available);
        assert_eq!(result.provider_category, "paid_cloud");
        assert!(result.provider_is_paid);
        assert_eq!(result.provider_task_id.as_deref(), Some("task-7"));
        assert_eq!(result.submission_state.as_deref(), Some("accepted"));
        // The history list carries the same facts without opening each job.
        let listed = list_jobs(&project).unwrap();
        let row = listed.iter().find(|row| row.job_id == job_id).unwrap();
        assert!(row.recovery_available);
        assert_eq!(row.provider_task_id.as_deref(), Some("task-7"));
    }

    #[test]
    fn recording_the_accepted_task_is_a_single_row_write_that_reports_failure() {
        let (_dir, project) = lifecycle_project();
        let job_id = insert_material_job(&project, Some("requested"), None);
        record_submission(&project, &job_id, "task-9").unwrap();
        let record = provider_record(&project, &job_id).unwrap();
        assert_eq!(record.task_id.as_deref(), Some("task-9"));
        assert_eq!(record.submission_state.as_deref(), Some("accepted"));
        // An unknown job is a real failure, so the caller can refuse to resubmit.
        assert!(record_submission(&project, "no-such-job", "task-10").is_err());
    }
}
