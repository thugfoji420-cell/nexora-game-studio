//! Engine-agnostic asset delivery.
//!
//! One delivery model and one set of safety rules, with engine adapters that
//! differ only in what they validate, which format they can use and where the
//! approved master lands:
//!
//! - **Unity** — delegates to the existing prefab/meta deployer in
//!   [`crate::asset_delivery`], which writes the GLB, its `.meta` GUID, LODs,
//!   collider and a preconfigured prefab.
//! - **Unreal** — Unreal does not import glTF without a plugin, so the asset
//!   travels as the FBX twin Blender already produces for Unity, into `Content/`.
//! - **Godot** — glTF 2.0 is native; the GLB lands inside the project folder.
//! - **Blender** — the GLB is placed beside the `.blend` project for Blender's
//!   own glTF importer.
//! - **Generic** — a plain file export into any folder the user picks.
//!
//! The rules every adapter follows:
//!
//! - a project is only accepted when its own marker file/folder proves it is
//!   that engine's project (never "a folder that exists");
//! - destinations are relative and resolved inside the project root, so a
//!   crafted folder name cannot write elsewhere;
//! - an existing *different* file is never replaced without explicit approval,
//!   and a replaced file is kept as a timestamped `.bak` beside it;
//! - copies are written to a temporary name and renamed, so a failure never
//!   leaves a half-written asset in the user's project;
//! - `status = ready_for_import` means the files are in the project and the
//!   engine has not confirmed the import. Only engine evidence (Unity's own
//!   `.meta`, Godot's `.import`, Unreal's `.uasset`) upgrades that.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::project::ProjectState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Unity,
    Unreal,
    Godot,
    Blender,
    Generic,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::Unity => "Unity",
            Engine::Unreal => "Unreal Engine",
            Engine::Godot => "Godot",
            Engine::Blender => "Blender",
            Engine::Generic => "Generic export",
        }
    }

    /// Where imported assets conventionally live in this engine's project.
    pub fn asset_root(self, project_root: &Path) -> PathBuf {
        match self {
            Engine::Unity => project_root.join("Assets"),
            Engine::Unreal => project_root.join("Content"),
            Engine::Godot | Engine::Blender | Engine::Generic => project_root.to_path_buf(),
        }
    }

    /// Default destination folder inside the asset root.
    pub fn default_destination(self) -> &'static str {
        match self {
            Engine::Unity => "Nexora/Props",
            Engine::Unreal => "Nexora/Props",
            Engine::Godot => "assets/nexora",
            Engine::Blender => "nexora_assets",
            Engine::Generic => "",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineProjectEvidence {
    pub engine: Engine,
    pub label: String,
    pub root: String,
    pub asset_root: String,
    /// The concrete markers that proved this is that project, shown to the user.
    pub evidence: Vec<String>,
}

fn find_with_extension(dir: &Path, extension: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        {
            return Some(path);
        }
    }
    None
}

fn contains_gltf_importer(manifest: &str) -> bool {
    let lowered = manifest.to_ascii_lowercase();
    ["gltfast", "gltf", "unitygltf", "gltf-import"]
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Detect which engine project `path` really is, with the evidence that proved it.
pub fn detect_engine_project(path: &Path) -> Result<EngineProjectEvidence, String> {
    if !path.exists() {
        return Err(format!("folder does not exist: {}", path.display()));
    }
    if !path.is_dir() {
        return Err("select the project folder itself, not a file inside it".into());
    }

    // Unreal: the project file is the marker, Content/ is where assets go.
    if let Some(uproject) = find_with_extension(path, "uproject") {
        let content = path.join("Content");
        if !content.is_dir() {
            return Err(format!(
                "{} has a .uproject but no Content/ folder — not a complete Unreal project",
                path.display()
            ));
        }
        let mut evidence = vec![format!(
            "{} found",
            uproject.file_name().unwrap_or_default().to_string_lossy()
        )];
        evidence.push("Content/ folder present".to_string());
        return Ok(EngineProjectEvidence {
            engine: Engine::Unreal,
            label: Engine::Unreal.label().into(),
            root: path.to_string_lossy().into_owned(),
            asset_root: content.to_string_lossy().into_owned(),
            evidence,
        });
    }

    // Godot: project.godot at the root.
    if path.join("project.godot").is_file() {
        return Ok(EngineProjectEvidence {
            engine: Engine::Godot,
            label: Engine::Godot.label().into(),
            root: path.to_string_lossy().into_owned(),
            asset_root: path.to_string_lossy().into_owned(),
            evidence: vec!["project.godot found".to_string()],
        });
    }

    // Unity: Assets/ + ProjectSettings/ (Packages/ adds confidence).
    if path.join("Assets").is_dir() && path.join("ProjectSettings").is_dir() {
        let mut evidence = vec![
            "Assets/ folder present".to_string(),
            "ProjectSettings/ folder present".to_string(),
        ];
        let manifest = path.join("Packages").join("manifest.json");
        if manifest.is_file() {
            evidence.push("Packages/manifest.json present".to_string());
            match std::fs::read_to_string(&manifest) {
                Ok(content) if contains_gltf_importer(&content) => {
                    evidence.push("a glTF importer package is listed".to_string())
                }
                Ok(_) => evidence.push(
                    "no glTF importer package is listed — GLB imports need one; an FBX twin is written when Blender is available"
                        .to_string(),
                ),
                Err(_) => {}
            }
        }
        return Ok(EngineProjectEvidence {
            engine: Engine::Unity,
            label: Engine::Unity.label().into(),
            root: path.to_string_lossy().into_owned(),
            asset_root: path.join("Assets").to_string_lossy().into_owned(),
            evidence,
        });
    }

    // Blender: a project folder holding at least one .blend file.
    if let Some(blend) = find_with_extension(path, "blend") {
        return Ok(EngineProjectEvidence {
            engine: Engine::Blender,
            label: Engine::Blender.label().into(),
            root: path.to_string_lossy().into_owned(),
            asset_root: path.to_string_lossy().into_owned(),
            evidence: vec![format!(
                "{} found",
                blend.file_name().unwrap_or_default().to_string_lossy()
            )],
        });
    }

    Err(format!(
        "{} is not a Unity, Unreal, Godot or Blender project — use Generic export to copy into any folder",
        path.display()
    ))
}

/// How the approved master reaches one engine, and whether that is really possible.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatPlan {
    pub source_format: String,
    pub target_format: String,
    pub conversion: Option<String>,
    pub available: bool,
    pub note: String,
}

pub fn plan_format(engine: Engine, source: &Path, fbx_twin: Option<&Path>) -> FormatPlan {
    let source_format = source
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_else(|| "glb".into());
    match engine {
        Engine::Unity => FormatPlan {
            source_format,
            target_format: "glb".into(),
            conversion: fbx_twin.map(|_| "FBX twin with embedded textures".into()),
            available: true,
            note: fbx_twin
                .map(|_| "GLB + .meta + prefab are written; an FBX twin is included for native import".into())
                .unwrap_or_else(|| "GLB + .meta + prefab are written; a glTF importer package is needed for GLB, or Blender for an FBX twin".into()),
        },
        Engine::Unreal => FormatPlan {
            source_format,
            target_format: "fbx".into(),
            conversion: Some("FBX twin with embedded textures (Blender)".into()),
            available: fbx_twin.is_some(),
            note: if fbx_twin.is_some() {
                "Unreal imports FBX natively; the twin from the Blender pass is delivered into Content/"
                    .into()
            } else {
                "Unreal has no native glTF importer and no FBX twin exists — run the Blender pass (or install Blender) before delivering"
                    .into()
            },
        },
        Engine::Godot => FormatPlan {
            source_format,
            target_format: "glb".into(),
            conversion: None,
            available: true,
            note: "Godot imports glTF 2.0 natively; the editor generates the .import entry on scan".into(),
        },
        Engine::Blender => FormatPlan {
            source_format,
            target_format: "glb".into(),
            conversion: None,
            available: true,
            note: "The GLB is placed in the Blender project folder for its built-in glTF importer".into(),
        },
        Engine::Generic => FormatPlan {
            source_format,
            target_format: "glb".into(),
            conversion: None,
            available: true,
            note: "Plain file export: the copy itself is the result, no engine import is involved".into(),
        },
    }
}

/// A relative destination folder, refusing absolute paths and traversal.
fn sanitize_relative(folder: &str) -> Result<String, String> {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let normalized = trimmed.replace('\\', "/");
    // A drive prefix (`C:/...`) or a leading slash is an absolute path, not a
    // folder inside the project.
    if normalized.starts_with('/') || normalized.contains("..") || normalized.contains(':') {
        return Err("destination must be a relative folder inside the project".into());
    }
    Ok(normalized.trim_matches('/').to_string())
}

fn safe_stem(filename: &str, fallback: &str) -> String {
    let stem = Path::new(filename)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| fallback.to_string());
    let cleaned: String = stem
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim_matches('_').is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn sha256_of(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{:x}", Sha256::digest(&bytes)))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryOutcome {
    pub engine: Engine,
    pub project_root: String,
    pub destination_folder: String,
    pub target_path: String,
    pub target_format: String,
    pub conversion: Option<String>,
    pub status: String,
    pub message: String,
    pub bytes_written: u64,
    pub replaced_existing: bool,
    pub backup_path: Option<String>,
    pub import_confirmed: bool,
}

pub struct DeliveryRequest<'a> {
    pub engine: Engine,
    pub project_root: &'a Path,
    pub destination: Option<&'a str>,
    pub master: &'a Path,
    pub filename: &'a str,
    pub checksum: &'a str,
    pub fbx_twin: Option<&'a Path>,
    pub replace_existing: bool,
}

/// Copy the approved master (or its engine-specific twin) into a detected project.
pub fn deliver(request: &DeliveryRequest<'_>) -> Result<DeliveryOutcome, String> {
    if !request.master.is_file() {
        return Err(format!(
            "approved master file not found on disk: {}",
            request.master.display()
        ));
    }
    if request.engine == Engine::Generic {
        // A generic export has no engine marker to validate; the chosen folder
        // is created when missing and is the only thing written to.
        std::fs::create_dir_all(request.project_root).map_err(|error| {
            format!(
                "could not create the export folder {}: {error}",
                request.project_root.display()
            )
        })?;
    } else {
        let project = detect_engine_project(request.project_root)?;
        if project.engine != request.engine {
            return Err(format!(
                "that folder is a {} project, not {}",
                project.label,
                request.engine.label()
            ));
        }
    }

    let plan = plan_format(request.engine, request.master, request.fbx_twin);
    if !plan.available {
        return Err(plan.note);
    }

    let relative = sanitize_relative(request.destination.unwrap_or_default())?;
    let relative = if relative.is_empty() {
        request.engine.default_destination().to_string()
    } else {
        relative
    };
    let destination_folder = if relative.is_empty() {
        request.engine.asset_root(request.project_root)
    } else {
        request
            .engine
            .asset_root(request.project_root)
            .join(&relative)
    };
    if !destination_folder.starts_with(request.project_root) {
        return Err("destination resolves outside the project root".into());
    }
    std::fs::create_dir_all(&destination_folder)
        .map_err(|error| format!("could not create destination folder: {error}"))?;

    let source = match request.engine {
        Engine::Unreal => request
            .fbx_twin
            .ok_or_else(|| "an FBX twin is required for Unreal delivery".to_string())?,
        _ => request.master,
    };
    let stem = safe_stem(request.filename, "asset");
    let target_path = destination_folder.join(format!("{stem}.{}", plan.target_format));

    let mut replaced_existing = false;
    let mut backup_path = None;
    if target_path.exists() {
        let same_content = sha256_of(&target_path)
            .zip(Some(request.checksum.to_string()))
            .is_some_and(|(existing, approved)| existing == approved);
        if same_content {
            return Ok(DeliveryOutcome {
                engine: request.engine,
                project_root: request.project_root.to_string_lossy().into_owned(),
                destination_folder: destination_folder.to_string_lossy().into_owned(),
                target_path: target_path.to_string_lossy().into_owned(),
                target_format: plan.target_format,
                conversion: plan.conversion,
                status: "ready_for_import".into(),
                message: format!(
                    "{} already contains this exact asset; nothing was rewritten",
                    target_path.display()
                ),
                bytes_written: 0,
                replaced_existing: false,
                backup_path: None,
                import_confirmed: import_confirmed(request.engine, &target_path),
            });
        }
        if !request.replace_existing {
            return Err(format!(
                "{} already exists with different content — enable replace to overwrite it (a backup is kept)",
                target_path.display()
            ));
        }
        // Replacing is explicit, and the previous file is preserved beside it.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let backup = destination_folder.join(format!("{stem}.{}.{stamp}.bak", plan.target_format));
        std::fs::copy(&target_path, &backup)
            .map_err(|error| format!("could not back up the existing file: {error}"))?;
        backup_path = Some(backup.to_string_lossy().into_owned());
        replaced_existing = true;
    }

    // Temporary name + rename: a failed copy can never leave a partial asset.
    let temp_path = destination_folder.join(format!(".{stem}.{}.nexora-tmp", plan.target_format));
    std::fs::copy(source, &temp_path)
        .map_err(|error| format!("could not copy the approved asset into the project: {error}"))?;
    if target_path.exists() {
        std::fs::remove_file(&target_path)
            .map_err(|error| format!("could not replace the existing asset: {error}"))?;
    }
    std::fs::rename(&temp_path, &target_path).map_err(|error| {
        let _ = std::fs::remove_file(&temp_path);
        format!("could not finish writing the asset: {error}")
    })?;
    // Success is only reported for a file that is really on disk with the
    // approved bytes. A short or empty copy must not look like a delivery.
    let bytes_written = std::fs::metadata(&target_path)
        .map_err(|error| format!("the deployed file could not be read back: {error}"))?
        .len();
    if bytes_written == 0 {
        return Err(format!(
            "the deployed file {} is empty; the approved asset was kept",
            target_path.display()
        ));
    }
    if source == request.master {
        let expected = std::fs::metadata(request.master)
            .map_err(|error| format!("could not re-read the approved asset: {error}"))?
            .len();
        if bytes_written != expected {
            return Err(format!(
                "the deployed file is {bytes_written} bytes but the approved asset is {expected} bytes"
            ));
        }
    }

    let import_confirmed = import_confirmed(request.engine, &target_path);
    let status = if import_confirmed {
        "delivered"
    } else {
        "ready_for_import"
    };
    let mut message = match request.engine {
        Engine::Unity => {
            "Unity files are in the project; open Unity to import them (its own .meta confirms the import)"
        }
        Engine::Unreal => {
            "FBX is in Content/; import it in Unreal (the .uasset it creates confirms the import)"
        }
        Engine::Godot => {
            "GLB is inside the Godot project; the editor imports it on scan (the .import file confirms it)"
        }
        Engine::Blender => "GLB is in the Blender project folder; import it with Blender's glTF importer",
        Engine::Generic => "File exported; this is a copy, not an engine import",
    }
    .to_string();
    if let Some(backup) = backup_path.as_deref() {
        message.push_str(&format!(" Previous file kept at {backup}."));
    }

    Ok(DeliveryOutcome {
        engine: request.engine,
        project_root: request.project_root.to_string_lossy().into_owned(),
        destination_folder: destination_folder.to_string_lossy().into_owned(),
        target_path: target_path.to_string_lossy().into_owned(),
        target_format: plan.target_format,
        conversion: plan.conversion,
        status: status.into(),
        message,
        bytes_written,
        replaced_existing,
        backup_path,
        import_confirmed,
    })
}

/// Engine-side evidence that the file was really imported.
///
/// Unity's `.meta` is written by the deployer itself, so Unity never
/// auto-confirms an import. Godot writes `.import` when its editor scans the
/// project and Unreal writes a `.uasset` in `Content/` when it imports the FBX;
/// those are the only markers treated as proof.
pub fn import_confirmed(engine: Engine, target_path: &Path) -> bool {
    let file_name = target_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match engine {
        // Unity's `.meta` is written by the deployer itself, so it proves the
        // file was placed — not that Unity imported it. Library/ artifacts are
        // not per-asset, so Unity stays "exported, import pending" rather than
        // pretending an import we cannot see.
        Engine::Unity => false,
        Engine::Godot => target_path
            .with_file_name(format!("{file_name}.import"))
            .is_file(),
        Engine::Unreal => {
            let stem = target_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            target_path
                .with_file_name(format!("{stem}.uasset"))
                .is_file()
        }
        Engine::Blender | Engine::Generic => false,
    }
}

// ---------------------------------------------------------------------------
// Delivery history
// ---------------------------------------------------------------------------

/// The approved model asset as delivery needs it.
pub struct ApprovedModel {
    pub master: PathBuf,
    pub checksum: String,
    pub filename: String,
    pub approved_job_id: String,
}

/// Enforce the final approval gate and return what may be delivered.
///
/// Both halves must agree: the asset row says `processing_status = approved`
/// and the approval audit row says `approved`. The same check the Unity path
/// uses, so no engine can accept an unapproved mesh.
pub fn approved_model_for_delivery(
    project: &ProjectState,
    asset_id: &str,
) -> Result<ApprovedModel, String> {
    let db = project.db.lock().map_err(|error| error.to_string())?;
    type DeliveryAssetRow = (
        Option<String>,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<DeliveryAssetRow> = db
        .query_row(
            "SELECT managed_master_path, checksum, original_filename, media_kind,
                    processing_status,
                    (SELECT status FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')),
                    (SELECT approved_job_id FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output'))
             FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .ok();
    let (
        master,
        checksum,
        filename,
        media_kind,
        processing_status,
        approval_status,
        approved_job_id,
    ) = row.ok_or_else(|| "asset not found or not ready".to_string())?;
    if media_kind != "model3d" {
        return Err("only 3D assets can be delivered to a game engine".into());
    }
    if processing_status.as_deref() != Some("approved")
        || approval_status.as_deref() != Some("approved")
    {
        return Err("3D asset must pass the final approval gate before engine delivery".into());
    }
    let approved_job_id = approved_job_id
        .ok_or_else(|| "approved asset has no processing job to trace".to_string())?;
    let master = master.map(PathBuf::from).unwrap_or_else(|| {
        project
            .root
            .join("assets/masters")
            .join(format!("{asset_id}.glb"))
    });
    if !master.is_file() {
        return Err(format!(
            "approved master file is missing from disk: {}",
            master.display()
        ));
    }
    Ok(ApprovedModel {
        master,
        checksum,
        filename,
        approved_job_id,
    })
}

/// The Blender FBX twin produced by the processing pass, when it exists.
pub fn fbx_twin_for(
    project: &ProjectState,
    approved_job_id: &str,
    master: &Path,
) -> Option<PathBuf> {
    let job_dir = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(approved_job_id)
        .join("model3d_processing");
    [
        job_dir.join("processed-model.fbx"),
        master.with_extension("fbx"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// Record one delivery attempt so the Asset Library can show real history.
///
/// The table predates multi-engine delivery; `unity_project_root` and
/// `unity_destination_folder` hold the project and destination for every engine,
/// and `engine` says which one. Nothing here claims an import.
#[allow(clippy::too_many_arguments)]
pub fn record_delivery(
    project: &ProjectState,
    asset_id: &str,
    engine: Engine,
    outcome: &DeliveryOutcome,
) -> Result<String, String> {
    let db = project.db.lock().map_err(|error| error.to_string())?;
    // `asset_approvals` is keyed by asset_id, which is the approval reference a
    // delivery row can always carry.
    let has_approval: Option<String> = db
        .query_row(
            "SELECT status FROM valid_asset_approvals WHERE asset_id=?1 AND approval_stage IN ('model3d_final','texture_output')",
            [asset_id],
            |row| row.get(0),
        )
        .ok();
    if has_approval.as_deref() != Some("approved") {
        return Err("asset has no approval record".to_string());
    }
    let approval_id = asset_id.to_string();
    let processing_job_id: String = db
        .query_row(
            "SELECT approved_job_id FROM valid_asset_approvals WHERE asset_id=?1 AND approval_stage IN ('model3d_final','texture_output')",
            [asset_id],
            |row| row.get(0),
        )
        .ok()
        .flatten()
        .ok_or_else(|| "asset has no processing job to trace".to_string())?;
    let revision: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(delivery_revision), 0) + 1 FROM unity_deliveries
             WHERE asset_id=?1 AND engine=?2 AND unity_project_root=?3",
            rusqlite::params![asset_id, engine_slug(engine), outcome.project_root.clone()],
            |row| row.get(0),
        )
        .unwrap_or(1);
    let delivery_id = uuid::Uuid::now_v7().to_string();
    let now = now_ms();
    let approved_checksum: String = db
        .query_row(
            "SELECT checksum FROM assets WHERE asset_id=?1",
            [asset_id],
            |row| row.get(0),
        )
        .unwrap_or_default();
    db.execute(
        "INSERT INTO unity_deliveries (
            delivery_id, asset_id, approval_id, processing_job_id, target_id,
            approved_artifact_checksum, unity_project_root, unity_destination_folder,
            delivery_revision, status, error_message, imported_asset_path, prefab_path,
            validation_report, created_at_ms, updated_at_ms, completed_at_ms,
            engine, target_path, target_format, conversion_note, verification_note
         ) VALUES (
            ?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9, NULL, ?10, NULL, NULL,
            ?11, ?11, NULL, ?12, ?13, ?14, ?15, ?16
         )",
        rusqlite::params![
            delivery_id,
            asset_id,
            approval_id,
            processing_job_id,
            approved_checksum,
            outcome.project_root,
            outcome.destination_folder,
            revision,
            outcome.status,
            outcome.target_path,
            now,
            engine_slug(engine),
            outcome.target_path,
            outcome.target_format,
            outcome.conversion.clone(),
            outcome.message.clone(),
        ],
    )
    .map_err(|error| format!("could not record the delivery: {error}"))?;
    Ok(delivery_id)
}

pub fn parse_engine(value: &str) -> Result<Engine, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "unity" => Ok(Engine::Unity),
        "unreal" | "ue5" | "ue4" => Ok(Engine::Unreal),
        "godot" => Ok(Engine::Godot),
        "blender" => Ok(Engine::Blender),
        "generic" | "export" => Ok(Engine::Generic),
        other => Err(format!(
            "unknown engine '{other}' — choose Unity, Unreal, Godot, Blender or Generic"
        )),
    }
}

pub fn engine_slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Unity => "unity",
        Engine::Unreal => "unreal",
        Engine::Godot => "godot",
        Engine::Blender => "blender",
        Engine::Generic => "generic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(markers: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for marker in markers {
            let path = dir.path().join(marker);
            if marker.ends_with('/') {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&path, b"marker").unwrap();
            }
        }
        dir
    }

    fn approved_master() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let master = dir.path().join("sword.glb");
        std::fs::write(&master, b"glb-bytes").unwrap();
        let checksum = format!("{:x}", Sha256::digest(b"glb-bytes"));
        (dir, master, checksum)
    }

    #[test]
    fn a_unity_project_needs_both_assets_and_project_settings() {
        let good = temp_project(&["Assets/", "ProjectSettings/", "Packages/"]);
        assert_eq!(
            detect_engine_project(good.path()).unwrap().engine,
            Engine::Unity
        );

        let assets_only = temp_project(&["Assets/"]);
        assert!(detect_engine_project(assets_only.path()).is_err());
    }

    #[test]
    fn each_engine_is_detected_from_its_own_marker() {
        let unreal = temp_project(&["MyGame.uproject", "Content/"]);
        assert_eq!(
            detect_engine_project(unreal.path()).unwrap().engine,
            Engine::Unreal
        );

        let godot = temp_project(&["project.godot"]);
        assert_eq!(
            detect_engine_project(godot.path()).unwrap().engine,
            Engine::Godot
        );

        let blender = temp_project(&["game.blend"]);
        assert_eq!(
            detect_engine_project(blender.path()).unwrap().engine,
            Engine::Blender
        );

        let empty = temp_project(&[]);
        let error = detect_engine_project(empty.path()).unwrap_err();
        assert!(error.contains("not a Unity"), "{error}");
    }

    #[test]
    fn a_unity_project_is_never_mistaken_for_another_engine() {
        let unity = temp_project(&["Assets/", "ProjectSettings/"]);
        let (_dir, master, checksum) = approved_master();
        let request = DeliveryRequest {
            engine: Engine::Godot,
            project_root: unity.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        };
        let error = deliver(&request).unwrap_err();
        assert!(error.contains("Unity project"), "{error}");
    }

    #[test]
    fn unreal_refuses_a_glb_without_an_fbx_twin() {
        let unreal = temp_project(&["MyGame.uproject", "Content/"]);
        let (_dir, master, checksum) = approved_master();
        let request = DeliveryRequest {
            engine: Engine::Unreal,
            project_root: unreal.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        };
        let error = deliver(&request).unwrap_err();
        assert!(error.contains("FBX"), "{error}");
        assert!(!unreal.path().join("Content/Nexora").exists());
    }

    #[test]
    fn a_godot_delivery_writes_the_glb_inside_the_project() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = approved_master();
        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: Some("assets/weapons"),
            master: &master,
            filename: "iron sword!.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        })
        .unwrap();

        assert_eq!(outcome.status, "ready_for_import");
        assert!(!outcome.import_confirmed);
        let target = PathBuf::from(&outcome.target_path);
        assert!(target.is_file());
        assert!(target.ends_with("assets/weapons/iron_sword_.glb"));
        assert_eq!(std::fs::read(&target).unwrap(), b"glb-bytes");
    }

    #[test]
    fn an_existing_different_asset_is_never_overwritten_without_approval() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = approved_master();
        let target = godot.path().join("assets/nexora/sword.glb");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"someone-elses-model").unwrap();

        let error = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        })
        .unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"someone-elses-model");
    }

    #[test]
    fn an_approved_replacement_keeps_the_previous_file() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = approved_master();
        let target = godot.path().join("assets/nexora/sword.glb");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"old-model").unwrap();

        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: true,
        })
        .unwrap();

        assert!(outcome.replaced_existing);
        assert_eq!(std::fs::read(&target).unwrap(), b"glb-bytes");
        let backup = PathBuf::from(outcome.backup_path.unwrap());
        assert_eq!(std::fs::read(backup).unwrap(), b"old-model");
    }

    #[test]
    fn identical_content_is_reused_instead_of_rewritten() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = approved_master();
        let target = godot.path().join("assets/nexora/sword.glb");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"glb-bytes").unwrap();
        let before = std::fs::metadata(&target).unwrap().modified().unwrap();

        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        })
        .unwrap();

        assert_eq!(outcome.bytes_written, 0);
        assert_eq!(
            std::fs::metadata(&target).unwrap().modified().unwrap(),
            before
        );
    }

    #[test]
    fn a_destination_cannot_escape_the_project() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = approved_master();
        for folder in ["../../outside", "/etc", "C:/Windows"] {
            let error = deliver(&DeliveryRequest {
                engine: Engine::Godot,
                project_root: godot.path(),
                destination: Some(folder),
                master: &master,
                filename: "sword.glb",
                checksum: &checksum,
                fbx_twin: None,
                replace_existing: false,
            })
            .unwrap_err();
            assert!(error.contains("relative folder"), "{folder}: {error}");
        }
    }

    #[test]
    fn engine_import_evidence_is_read_from_the_engine_side_only() {
        let godot = temp_project(&["project.godot"]);
        let target = godot.path().join("assets/nexora/sword.glb");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"glb").unwrap();
        assert!(!import_confirmed(Engine::Godot, &target));

        std::fs::write(target.with_file_name("sword.glb.import"), b"import").unwrap();
        assert!(import_confirmed(Engine::Godot, &target));

        let unreal = temp_project(&["MyGame.uproject", "Content/"]);
        let fbx = unreal.path().join("Content/sword.fbx");
        std::fs::write(&fbx, b"fbx").unwrap();
        assert!(!import_confirmed(Engine::Unreal, &fbx));
        std::fs::write(unreal.path().join("Content/sword.uasset"), b"uasset").unwrap();
        assert!(import_confirmed(Engine::Unreal, &fbx));
    }

    #[test]
    fn a_generic_export_lands_in_a_plain_folder() {
        let dir = tempfile::tempdir().unwrap();
        let export_root = dir.path().join("exports");
        let (_master_dir, master, checksum) = approved_master();

        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Generic,
            project_root: &export_root,
            destination: Some("models"),
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        })
        .unwrap();

        let target = PathBuf::from(&outcome.target_path);
        assert!(target.is_file(), "{}", target.display());
        assert!(target.ends_with("exports/models/sword.glb"));
        assert!(!outcome.import_confirmed);
        assert!(!outcome.message.contains("imported"));
    }

    #[test]
    fn a_delivery_row_records_the_engine_and_never_claims_an_import() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Delivery History").unwrap();
        let asset_id = "asset-deliver";
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES ('job-deliver', 'model3d.processing', 'completed', '{}', 1, 2, 1)",
                    [],
                )?;
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, media_kind, processing_status) VALUES (?1, ?2, 'sword.glb', 'assets/masters/sword.glb', 9, 'checksum-1', 1, 'ready', 'model3d', 'approved')",
                    rusqlite::params![asset_id, project.manifest.project_id],
                )?;
                db.execute(
                    "INSERT INTO asset_approvals (asset_id, status, approved_job_id, created_at_ms, updated_at_ms, actor_type, decision_source) VALUES (?1, 'approved', 'job-deliver', 1, 2, 'user', 'user')",
                    [asset_id],
                )?;
                Ok(())
            })
            .unwrap();

        let outcome = DeliveryOutcome {
            engine: Engine::Godot,
            project_root: "C:/Games/MyGodotGame".into(),
            destination_folder: "C:/Games/MyGodotGame/assets/nexora".into(),
            target_path: "C:/Games/MyGodotGame/assets/nexora/sword.glb".into(),
            target_format: "glb".into(),
            conversion: None,
            status: "ready_for_import".into(),
            message: "GLB is inside the Godot project".into(),
            bytes_written: 9,
            replaced_existing: false,
            backup_path: None,
            import_confirmed: false,
        };
        let delivery_id = record_delivery(&project, asset_id, Engine::Godot, &outcome).unwrap();

        let stored: (String, String, String, i64, String, i64) = project
            .with_db(|db| {
                Ok(db.query_row(
                    "SELECT engine, status, target_format, delivery_revision, target_path,
                            (SELECT COUNT(*) FROM unity_deliveries WHERE asset_id=?2)
                     FROM unity_deliveries WHERE delivery_id=?1",
                    rusqlite::params![delivery_id, asset_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )?)
            })
            .unwrap();

        assert_eq!(stored.0, "godot");
        assert_eq!(stored.1, "ready_for_import");
        assert_eq!(stored.2, "glb");
        assert_eq!(stored.3, 1);
        assert_eq!(stored.4, outcome.target_path);
        assert_eq!(stored.5, 1);
    }

    fn python_path(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    fn blender_executable() -> Option<PathBuf> {
        let info = crate::blender::find_and_validate_blender(None);
        if info.valid {
            info.executable_path.map(PathBuf::from)
        } else {
            None
        }
    }

    fn run_blender(blender: &Path, python: &str) -> std::process::Output {
        std::process::Command::new(blender)
            .args(["--background", "--python-expr", python])
            .output()
            .expect("blender should start")
    }

    /// Real walkthrough of the stages that can run on this machine: the app's
    /// own Blender processor cleans a generated model, the delivery adapter
    /// writes the processed master into an actual Blender project, and Blender
    /// itself imports the delivered file. Skipped when Blender is not installed.
    #[test]
    fn processed_asset_reaches_a_blender_project() {
        let Some(blender) = blender_executable() else {
            return;
        };
        let work = tempfile::tempdir().unwrap();
        let project_dir = work.path().join("MyGame");
        std::fs::create_dir_all(&project_dir).unwrap();
        let blend = project_dir.join("MyGame.blend");
        let saved = run_blender(
            &blender,
            &format!(
                "import bpy; bpy.ops.wm.read_factory_settings(use_empty=True); bpy.ops.wm.save_as_mainfile(filepath='{}')",
                python_path(&blend)
            ),
        );
        assert!(saved.status.success(), "could not create the test .blend");

        // A generated model, then the real pipeline processor on it.
        let job_dir = work.path().join("job");
        std::fs::create_dir_all(&job_dir).unwrap();
        let generated = job_dir.join("generated.glb");
        let exported = run_blender(
            &blender,
            &format!(
                "import bpy; bpy.ops.wm.read_factory_settings(use_empty=True); bpy.ops.mesh.primitive_cube_add(); bpy.ops.export_scene.gltf(filepath='{}', export_format='GLB')",
                python_path(&generated)
            ),
        );
        assert!(exported.status.success(), "could not export the test GLB");

        let out_dir = job_dir.join("model3d_processing");
        std::fs::create_dir_all(&out_dir).unwrap();
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("blender")
            .join("nexora_mesh_processor.py");
        let report_path = out_dir.join("processing_report.json");
        let processed = std::process::Command::new(&blender)
            .arg("--background")
            .arg("--python")
            .arg(&script)
            .arg("--")
            .arg("--input")
            .arg(&generated)
            .arg("--output")
            .arg(&out_dir)
            .arg("--profile")
            .arg("generic")
            .arg("--quality")
            .arg("mobile_high")
            .arg("--report")
            .arg(&report_path)
            .output()
            .expect("the processor should run");
        assert!(
            processed.status.success(),
            "processor failed: {}",
            String::from_utf8_lossy(&processed.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
        assert_eq!(report["stages"]["import"]["status"], "completed");
        assert_eq!(
            report["stages"]["validate"]["validation"]["master_exists"],
            true
        );
        assert!(report["final_status"].is_string());

        let master = out_dir.join("clean_master.glb");
        assert!(
            master.is_file(),
            "the processor must write a cleaned master"
        );
        assert!(
            out_dir.join("vehicle_lod1.glb").is_file(),
            "LOD1 must be generated"
        );
        let checksum = format!("{:x}", Sha256::digest(std::fs::read(&master).unwrap()));

        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Blender,
            project_root: &project_dir,
            destination: None,
            master: &master,
            filename: "wooden crate.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
        })
        .unwrap();
        assert!(
            !outcome.import_confirmed,
            "Blender never reports an import itself"
        );

        let opened = run_blender(
            &blender,
            &format!(
                "import bpy; bpy.ops.import_scene.gltf(filepath='{}'); print('NEXORA_MESHES=%d' % len([o for o in bpy.data.objects if o.type=='MESH']))",
                python_path(Path::new(&outcome.target_path))
            ),
        );
        let stdout = String::from_utf8_lossy(&opened.stdout);
        let mesh_count = stdout
            .split("NEXORA_MESHES=")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        assert!(
            mesh_count >= 1,
            "Blender did not import the delivered asset: {stdout}"
        );
    }

    #[test]
    fn format_plan_never_claims_a_conversion_it_cannot_do() {
        let (_dir, master, _) = approved_master();
        let unreal = plan_format(Engine::Unreal, &master, None);
        assert!(!unreal.available);
        assert!(unreal.note.contains("no FBX twin"));

        let twin_dir = tempfile::tempdir().unwrap();
        let twin = twin_dir.path().join("processed.fbx");
        std::fs::write(&twin, b"fbx").unwrap();
        let unreal_with_twin = plan_format(Engine::Unreal, &master, Some(&twin));
        assert!(unreal_with_twin.available);
        assert_eq!(unreal_with_twin.target_format, "fbx");

        assert!(
            plan_format(Engine::Godot, &master, None)
                .conversion
                .is_none()
        );
    }
}
