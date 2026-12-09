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
use crate::publication_gate::{self, StagedPublication};
pub use crate::publication_gate::{DeliveryEvidence, DeliveryPolicy};
use crate::publication_signature;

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

/// A process that reaches this point with `NEXORA_R4V_CRASH` naming it stops
/// immediately, without unwinding and without running any cleanup. Only the test
/// binary reads the variable; production builds compile the call away.
pub(crate) fn crash_boundary(name: &str) {
    #[cfg(test)]
    {
        if std::env::var("NEXORA_R4V_CRASH").ok().as_deref() == Some(name) {
            // The child is a separate process; aborting proves the state on disk
            // is all a later process has to go on.
            std::process::abort();
        }
    }
    let _ = name;
}

/// Replace `target` with the complete file `source` in one rename.
pub(crate) fn atomic_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    publish_replace(source, target)
}

pub(crate) fn sha256_of(path: &Path) -> Option<String> {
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
    /// How the FBX twin's publication ended, when it was produced through the
    /// converter contract. `None` means no contract publication took place — the
    /// legacy derivation, or no twin at all — and never "assume finalised".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fbx_publication: Option<crate::conversion_contract::PublicationRecord>,
}

impl DeliveryOutcome {
    /// Attach the record state of the FBX twin's publication, and say it in words.
    ///
    /// An unconfirmed record is **not** a failed publication: the file is in the
    /// project, verified, and kept. `status` is deliberately left alone because it
    /// drives `asset_delete`'s block list and the autopilot; the distinction is
    /// carried by this field and by `message`, which `finalize_delivery` persists as
    /// the delivery's verification note.
    pub fn with_fbx_publication(
        mut self,
        record: Option<crate::conversion_contract::PublicationRecord>,
    ) -> Self {
        if record == Some(crate::conversion_contract::PublicationRecord::Unconfirmed) {
            self.message.push_str(
                "; the FBX twin is published and verified, but its publication journal was not \
                 finalised — the published file is kept and will not be rolled back",
            );
        }
        self.fbx_publication = record;
        self
    }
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
    /// Where the evidence comes from. `Publication` is the only production
    /// variant; the test-only `Unverified` is always refused.
    pub evidence: DeliveryEvidence<'a>,
    /// What this delivery may claim. Integrity and signer authenticity are
    /// separate decisions; approval and quality are separate again.
    pub policy: DeliveryPolicy<'a>,
}

/// The publication directory of a processing job: where the producer wrote the
/// manifest, the report and the attestation that bind its artifacts.
pub fn publication_dir(project_root: &Path, job_id: &str) -> PathBuf {
    project_root
        .join(".nexora")
        .join("jobs")
        .join(job_id)
        .join("model3d_processing")
}

/// Test-only injection points along the publication sequence.
///
/// Each hook runs at one boundary, so a test can substitute a file, drop a
/// junction or fail a step exactly where an attacker would. Production builds
/// pass [`Hooks::none()`], so no hook is reachable from the shipped binary.
#[derive(Default)]
pub(crate) struct Hooks<'a> {
    pub after_staging: Option<&'a mut dyn FnMut(&StagedPublication)>,
    pub after_copy: Option<&'a mut dyn FnMut(&Path)>,
    pub after_verify: Option<&'a mut dyn FnMut(&Path)>,
    pub after_close: Option<&'a mut dyn FnMut(&Path)>,
    pub after_backup: Option<&'a mut dyn FnMut(&Path)>,
    pub after_publish: Option<&'a mut dyn FnMut(&Path)>,
}

impl Hooks<'_> {
    pub(crate) fn none() -> Self {
        Self::default()
    }
}

impl Hooks<'_> {
    fn staging(&mut self, staged: &StagedPublication) {
        if let Some(hook) = self.after_staging.as_mut() {
            hook(staged);
        }
    }

    fn copied(&mut self, temp: &Path) {
        if let Some(hook) = self.after_copy.as_mut() {
            hook(temp);
        }
    }

    fn verified(&mut self, temp: &Path) {
        if let Some(hook) = self.after_verify.as_mut() {
            hook(temp);
        }
    }

    fn closed(&mut self, temp: &Path) {
        if let Some(hook) = self.after_close.as_mut() {
            hook(temp);
        }
    }

    fn backed_up(&mut self, backup: &Path) {
        if let Some(hook) = self.after_backup.as_mut() {
            hook(backup);
        }
    }

    fn published(&mut self, target: &Path) {
        if let Some(hook) = self.after_publish.as_mut() {
            hook(target);
        }
    }
}

/// Copy the approved master (or its engine-specific twin) into a detected project.
pub fn deliver(request: &DeliveryRequest<'_>) -> Result<DeliveryOutcome, String> {
    deliver_inner(
        request,
        &mut Hooks::none(),
        &|path: &Path| crate::asset_delivery::convert_glb_to_fbx_fresh(path),
    )
}

/// The delivery path with a hook after staging (R-4t's seam, kept for those tests).
#[cfg(test)]
pub(crate) fn deliver_with_tamper(
    request: &DeliveryRequest<'_>,
    after_staging: &mut dyn FnMut(&StagedPublication),
) -> Result<DeliveryOutcome, String> {
    let mut hooks = Hooks::none();
    hooks.after_staging = Some(after_staging);
    deliver_inner(
        request,
        &mut hooks,
        &|path: &Path| crate::asset_delivery::convert_glb_to_fbx_fresh(path),
    )
}

/// The delivery path with arbitrary hooks (R-4u: every publication boundary).
#[cfg(test)]
pub(crate) fn deliver_with_hooks(
    request: &DeliveryRequest<'_>,
    hooks: &mut Hooks<'_>,
) -> Result<DeliveryOutcome, String> {
    deliver_inner(
        request,
        hooks,
        &|path: &Path| crate::asset_delivery::convert_glb_to_fbx_fresh(path),
    )
}

/// The delivery path with an injected FBX converter (R-4u: a conversion refusal
/// has to be reachable on a machine that *has* Blender, without pretending the
/// conversion succeeded). Test-only; production always uses the real converter.
#[cfg(test)]
pub(crate) fn deliver_with_converter(
    request: &DeliveryRequest<'_>,
    convert_fbx: &dyn Fn(&Path) -> Result<PathBuf, String>,
) -> Result<DeliveryOutcome, String> {
    deliver_inner(request, &mut Hooks::none(), convert_fbx)
}

/// The delivery path with an injected FBX converter *and* the publication hooks
/// (R-4u: the conversion runs offline while a file substituted at a publication
/// boundary still has to be caught by the verified-byte check). Test-only like
/// the two seams it combines: production always uses the real converter and
/// [`Hooks::none()`].
#[cfg(test)]
pub(crate) fn deliver_with_converter_and_hooks(
    request: &DeliveryRequest<'_>,
    hooks: &mut Hooks<'_>,
    convert_fbx: &dyn Fn(&Path) -> Result<PathBuf, String>,
) -> Result<DeliveryOutcome, String> {
    deliver_inner(request, hooks, convert_fbx)
}

/// The delivery body. `hooks` is empty in production; see [`Hooks`].
///
/// `convert_fbx` is the Unreal FBX derivation step: production passes the real
/// converter, tests inject one so a conversion refusal is exercised offline. No
/// other branch of the delivery consults it.
fn deliver_inner(
    request: &DeliveryRequest<'_>,
    hooks: &mut Hooks<'_>,
    convert_fbx: &dyn Fn(&Path) -> Result<PathBuf, String>,
) -> Result<DeliveryOutcome, String> {
    if !request.master.is_file() {
        return Err(format!(
            "approved master file not found on disk: {}",
            request.master.display()
        ));
    }

    // Evidence gate. Runs before the destination is touched: a publication whose
    // staged copy fails verification never reaches the engine folder, and the
    // bytes that are copied are the bytes that were verified.
    let publication: Option<StagedPublication> = match request.evidence {
        DeliveryEvidence::Publication(directory) => Some(
            publication_gate::stage_and_copy(
                directory,
                &std::env::temp_dir(),
                publication_gate::verify_staged_evidence,
            )
            .map_err(|error| format!("publication evidence refused: {error}"))?,
        ),
        // Test builds can name this variant; it never authorizes a copy. The
        // variant does not exist in a production build at all, so there is no
        // runtime path that can reach a delivery without evidence.
        #[cfg(test)]
        DeliveryEvidence::Unverified(reason) => {
            return Err(format!(
                "unverified delivery refused: {} names no publication, and every job artifact must be verified (policy {}; {reason})",
                request.master.display(),
                publication_gate::POLICY_VERSION
            ));
        }
    };

    if let Some(staged) = publication.as_ref() {
        hooks.staging(staged);
    }

    // Signer authenticity is a second, independent decision. When it is required
    // and the store or attestation is unusable, the delivery does not happen.
    let authenticated_by = match request.policy {
        DeliveryPolicy::IntegrityVerified => None,
        DeliveryPolicy::SignerAuthenticated {
            trust_store,
            attestation,
        } => {
            let store = publication_signature::TrustStore::load(trust_store)
                .map_err(|error| format!("signature verification refused: {error}"))?;
            let (payload, key_id) = publication_signature::verify_file(attestation, &store)
                .map_err(|error| format!("signature verification refused: {error}"))?;
            let staged = publication.as_ref().ok_or_else(|| {
                "signature verification refused: no staged publication to bind".to_string()
            })?;
            publication_gate::bind_payload(&payload, staged)
                .map_err(|error| format!("signature verification refused: {error}"))?;
            Some(key_id)
        }
    };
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

    let mut plan = plan_format(request.engine, request.master, request.fbx_twin);
    // Under publication evidence an Unreal twin is derived from the verified
    // master inside this delivery, so the caller does not need to have run the
    // Blender pass first. Without publication evidence there is nothing to
    // derive it from and the existing rule stands.
    if request.engine == Engine::Unreal
        && matches!(request.evidence, DeliveryEvidence::Publication(_))
    {
        plan.available = true;
        plan.note = "the FBX twin is derived from the verified master in this delivery".into();
    }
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
    // Unreal cannot import glTF, so its delivered file is an FBX conversion.
    // It is converted **fresh** from the verified master in this call and never
    // taken from a cache: a cached FBX could belong to an older master, and its
    // size says nothing about that. The master is re-hashed afterwards, so a
    // staged master swapped during the conversion is refused rather than
    // converted.
    let source: PathBuf = match (&publication, request.engine) {
        (Some(staged), Engine::Unreal) => {
            let before = staged
                .master_digest()
                .ok_or_else(|| "the staged manifest records no master digest".to_string())?;
            let fbx = convert_fbx(&staged.master())?;
            let after = sha256_of(&staged.master()).ok_or_else(|| {
                "the staged master could not be re-read after conversion".to_string()
            })?;
            if after != before {
                return Err(
                    "the staged master changed while the FBX was derived; nothing was delivered"
                        .into(),
                );
            }
            fbx
        }
        (Some(staged), _) => staged.master(),
        (None, Engine::Unreal) => request
            .fbx_twin
            .ok_or_else(|| "an FBX twin is required for Unreal delivery".to_string())?
            .to_path_buf(),
        (None, _) => request.master.to_path_buf(),
    };
    let stem = safe_stem(request.filename, "asset");
    let target_path = destination_folder.join(format!("{stem}.{}", plan.target_format));

    // The destination is created only now that the source — and, for Unreal, the
    // FBX conversion — has been resolved: a refusal before this point must not
    // leave an empty destination folder in the user's project. It must still come
    // before `check_destination_identity`, which canonicalizes the folder and so
    // needs it to exist.
    std::fs::create_dir_all(&destination_folder)
        .map_err(|error| format!("could not create destination folder: {error}"))?;

    // The destination must still be the approved one. A folder swapped for a
    // junction or symlink since it was created resolves outside the project, so
    // the publication is refused instead of writing through the link.
    check_destination_identity(request.project_root, &destination_folder)?;

    // The bytes that may be published, and the digest they must have.
    let source_digest = sha256_of(&source)
        .ok_or_else(|| format!("the approved source {} cannot be hashed", source.display()))?;
    let source_len = std::fs::metadata(&source)
        .map_err(|error| format!("could not measure the approved source: {error}"))?
        .len();
    if source_len == 0 {
        return Err(format!(
            "the approved source {} is empty; nothing was delivered",
            source.display()
        ));
    }
    // For a GLB the digest the publication must match is the manifest's master
    // digest — not merely the digest of whatever file happens to be at the
    // source path, which an attacker could have replaced after verification.
    if request.engine != Engine::Unreal {
        if let Some(digest) = publication
            .as_ref()
            .and_then(StagedPublication::master_digest)
        {
            if digest != source_digest {
                return Err(format!(
                    "the verified source does not hash to the manifest's master digest ({} != {}); nothing was delivered",
                    source_digest, digest
                ));
            }
        }
    }

    if target_path.exists() {
        let same_content =
            sha256_of(&target_path).is_some_and(|existing| existing == source_digest);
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
                fbx_publication: None,
            });
        }
        if !request.replace_existing {
            return Err(format!(
                "{} already exists with different content — enable replace to overwrite it (a backup is kept)",
                target_path.display()
            ));
        }
    }

    // 0. Record the delivery durably before any temporary file exists. The
    //    journal is what lets a later process tell a crashed attempt from a
    //    finished one; it is removed only after the publication is committed.
    let previous_digest = if target_path.exists() {
        sha256_of(&target_path)
    } else {
        None
    };
    let previous_size = previous_digest.as_ref().and_then(|_| {
        std::fs::metadata(&target_path)
            .ok()
            .map(|metadata| metadata.len())
    });
    crash_boundary("before_journal");
    let mut journal = crate::delivery_journal::DeliveryJournal::begin(
        request.project_root,
        &target_path,
        &destination_folder,
        &source_digest,
        source_len,
        previous_digest,
        previous_size,
        request.engine.label(),
    )?;

    // 1. A private temporary file on the destination volume, created exclusively
    //    so a name someone else planted cannot be reused or linked. Its name
    //    carries the delivery id, which is what lets recovery prove the file is
    //    its own before deleting it.
    if crate::delivery_journal::fault("delivery_temp_create") {
        return Err("could not create a private temporary file: injected failure".into());
    }
    let (temp_path, mut temp_file) = create_private_temp(
        &destination_folder,
        &stem,
        &plan.target_format,
        journal.id(),
    )?;
    journal.advance(
        crate::delivery_journal::JournalState::TempAllocated,
        Some(&temp_path),
        None,
    )?;
    crash_boundary("temp_created");
    let publish = (|| -> Result<(), String> {
        // 2. Copy the verified bytes into it.
        {
            if crate::delivery_journal::fault("delivery_copy") {
                return Err("could not copy the approved asset: injected copy failure".into());
            }
            let mut from = std::fs::File::open(&source)
                .map_err(|error| format!("could not open the approved source: {error}"))?;
            std::io::copy(&mut from, &mut temp_file)
                .map_err(|error| format!("could not copy the approved asset: {error}"))?;
        }
        if crate::delivery_journal::fault("delivery_flush") {
            return Err("could not flush the delivered copy: injected flush failure".into());
        }
        temp_file
            .sync_all()
            .map_err(|error| format!("could not flush the delivered copy: {error}"))?;
        hooks.copied(&temp_path);

        // 3. Verify the exact temporary file: size and digest of the bytes that
        //    are about to be published, read back through the same handle.
        if crate::delivery_journal::fault("delivery_digest") {
            return Err("the temporary copy could not be verified: injected read failure".into());
        }
        let (temp_len, temp_digest) = digest_of_open_file(&mut temp_file)?;
        if temp_len != source_len || temp_digest != source_digest {
            return Err(format!(
                "the temporary copy is not the verified source ({temp_len} bytes, {temp_digest}); nothing was published"
            ));
        }
        hooks.verified(&temp_path);
        // Re-check size and digest *after* the hook, so a file substituted in the
        // window between verification and publication is still caught. This is a
        // detection window of microseconds, and the check below is the last word
        // before the bytes become visible.
        let (temp_len, temp_digest) = digest_of_open_file(&mut temp_file)?;
        if temp_len != source_len || temp_digest != source_digest {
            return Err(format!(
                "the temporary copy changed after verification ({temp_len} bytes, {temp_digest}); nothing was published"
            ));
        }
        drop(temp_file);
        // The private handle is closed now: the file is still not at the final
        // name, and the last identity checks run before the rename.
        hooks.closed(&temp_path);
        journal.advance(
            crate::delivery_journal::JournalState::TempVerified,
            Some(&temp_path),
            None,
        )?;
        crash_boundary("temp_verified");
        // The handle is closed for the rename; re-check identity right before it.
        check_destination_identity(request.project_root, &destination_folder)?;
        if target_path.exists() && !request.replace_existing {
            return Err(format!(
                "{} appeared during the delivery; nothing was published",
                target_path.display()
            ));
        }
        Ok(())
    })();

    if let Err(error) = publish {
        return Err(cleanup_failure(&temp_path, error));
    }

    // 4. Back up an existing destination, then publish the verified temporary
    //    file under the final name in one filesystem operation.
    let mut replaced_existing = false;
    let mut backup_path: Option<String> = None;
    if target_path.exists() {
        // The backup name carries the delivery id: recovery may only delete a
        // backup it can prove belongs to this transaction.
        let backup = destination_folder.join(format!(
            "{stem}.{}.{}.bak",
            journal.id(),
            plan.target_format
        ));
        if crate::delivery_journal::fault("delivery_backup_copy") {
            return Err(cleanup_failure(
                &temp_path,
                "could not back up the existing file: injected copy failure".to_string(),
            ));
        }
        if let Err(error) = std::fs::copy(&target_path, &backup) {
            // Nothing was replaced: the existing file is untouched and the
            // verified temporary copy is removed rather than left behind.
            return Err(cleanup_failure(
                &temp_path,
                format!("could not back up the existing file: {error}"),
            ));
        }
        if crate::delivery_journal::fault("delivery_backup_digest") {
            let _ = std::fs::remove_file(&backup);
            return Err(cleanup_failure(
                &temp_path,
                "the backup cannot be read back: injected digest failure".to_string(),
            ));
        }
        let backup_digest =
            sha256_of(&backup).ok_or_else(|| "the backup cannot be read back".to_string())?;
        let original_digest = sha256_of(&target_path)
            .ok_or_else(|| "the existing file cannot be read".to_string())?;
        if backup_digest != original_digest {
            let _ = std::fs::remove_file(&backup);
            return Err(cleanup_failure(
                &temp_path,
                "the backup does not match the file it copied; nothing was replaced".to_string(),
            ));
        }
        hooks.backed_up(&backup);
        if let Err(error) = journal.advance(
            crate::delivery_journal::JournalState::BackupReady,
            Some(&temp_path),
            Some(&backup),
        ) {
            // The backup and the marker stay (recovery names them); the
            // temporary file is ours and must not leak.
            return Err(cleanup_failure(&temp_path, error));
        }
        crash_boundary("backup_ready");
        backup_path = Some(backup.to_string_lossy().into_owned());
        replaced_existing = true;
    }

    // Publication intent is durable before the rename: a later process that
    // finds this state may conclude the rename could have happened.
    if let Err(error) = journal.advance(
        crate::delivery_journal::JournalState::Replacing,
        Some(&temp_path),
        backup_path.as_deref().map(Path::new),
    ) {
        // Publication intent could not be recorded, so nothing was replaced;
        // the temporary file is removed and the marker is left for recovery.
        return Err(cleanup_failure(&temp_path, error));
    }
    crash_boundary("before_replace");
    if crate::delivery_journal::fault("delivery_replace") {
        return Err(cleanup_failure(
            &temp_path,
            "could not finish writing the asset: injected replace failure".to_string(),
        ));
    }
    if let Err(error) = publish_replace(&temp_path, &target_path) {
        return Err(cleanup_failure(
            &temp_path,
            format!("could not finish writing the asset: {error}"),
        ));
    }

    // 5. Confirmation after publication. The bytes were verified before the
    //    rename, so this cannot be what makes them trusted; it catches the
    //    narrow case where someone modified the file in the moment between the
    //    rename and this read, and it never leaves those bytes in place.
    let published = sha256_of(&target_path);
    let published_len = std::fs::metadata(&target_path)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if crate::delivery_journal::fault("delivery_post_publish")
        || published.as_deref() != Some(source_digest.as_str())
        || published_len != source_len
    {
        let mut detail = String::new();
        if let Err(remove) = std::fs::remove_file(&target_path) {
            detail.push_str(&format!(
                " (the rejected file could not be removed: {remove})"
            ));
        }
        if let Some(backup) = backup_path.as_deref() {
            if crate::delivery_journal::fault("delivery_rollback") {
                detail.push_str(" (the previous file was not restored: injected rollback failure)");
            } else if let Err(restore) = std::fs::copy(backup, &target_path) {
                detail.push_str(&format!(
                    " (the previous file could not be restored: {restore})"
                ));
            }
        }
        return Err(format!(
            "the published file {} does not match the verified bytes; it was removed and any previous file restored{detail}",
            target_path.display()
        ));
    }
    hooks.published(&target_path);
    crash_boundary("after_replace");
    journal.advance(
        crate::delivery_journal::JournalState::Published,
        Some(&temp_path),
        backup_path.as_deref().map(Path::new),
    )?;
    crash_boundary("after_publish_verified");

    let bytes_written = source_len;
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
    message.push_str(&format!(" Evidence: {}.", request.evidence.label()));
    message.push_str(&format!(" Policy: {}.", request.policy.label()));
    if let Some(key_id) = authenticated_by {
        message.push_str(&format!(" Signed by {key_id}."));
    }

    // Everything the caller will be told is true on disk. Commit the journal,
    // then remove it: a crash between the two leaves a `committed` record, which
    // recovery verifies and clears.
    if crate::delivery_journal::fault("delivery_commit") {
        return Err("could not record the delivery commit: injected failure".into());
    }
    journal.finish()?;
    crash_boundary("committed");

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
        // The twin's record state is attached by whoever publishes through the
        // converter adapter; this path never used the contract.
        fbx_publication: None,
    })
}

/// The destination folder must still resolve inside the project.
fn check_destination_identity(project_root: &Path, destination: &Path) -> Result<(), String> {
    let root = std::fs::canonicalize(project_root)
        .map_err(|error| format!("the project folder cannot be resolved: {error}"))?;
    let folder = std::fs::canonicalize(destination)
        .map_err(|error| format!("the destination folder cannot be resolved: {error}"))?;
    if !folder.starts_with(&root) {
        return Err(format!(
            "the destination folder {} no longer resolves inside the project (a junction, symlink \
             or replaced parent was refused)",
            destination.display()
        ));
    }
    Ok(())
}

/// Remove a temporary file and fold any failure into the caller's error.
///
/// A cleanup that fails silently would hide a file that is neither published nor
/// obviously abandoned; the message says where it is so it can be inspected.
fn cleanup_failure(temp: &Path, error: String) -> String {
    match std::fs::remove_file(temp) {
        Ok(()) => error,
        Err(cleanup) => format!(
            "{error} (the temporary file {} could not be removed: {cleanup})",
            temp.display()
        ),
    }
}

/// Create a uniquely named temporary file next to the destination, exclusively
/// and without sharing: another process cannot open it for writing while the
/// verified bytes are written and hashed.
fn create_private_temp(
    folder: &Path,
    stem: &str,
    extension: &str,
    delivery_id: &str,
) -> Result<(PathBuf, std::fs::File), String> {
    use std::io::ErrorKind;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    for attempt in 0..16u32 {
        let name = format!(".{stem}.{delivery_id}-{nanos}-{attempt}.{extension}.nexora-tmp");
        let path = folder.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Deny other processes read/write/delete while the file is open.
            options.share_mode(0);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not create a private temporary file in {}: {error}",
                    folder.display()
                ))
            }
        }
    }
    Err("could not create a private temporary file: every candidate name exists".into())
}

/// Length and SHA-256 of an open file, read from its current contents.
fn digest_of_open_file(file: &mut std::fs::File) -> Result<(u64, String), String> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("could not rewind the temporary copy: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("could not read the temporary copy: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((total, format!("{:x}", hasher.finalize())))
}

/// Publish `temp` at `target`, replacing an existing file in one operation.
#[cfg(windows)]
fn publish_replace(temp: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::winbase::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // A consumer (an engine, an editor) may hold the destination open for a few
    // milliseconds; Windows then refuses the replace with a sharing violation.
    // Retrying a bounded number of times turns that transient into success
    // without hiding a real failure: if it still fails, the delivery fails.
    let mut last = None;
    for attempt in 0..6 {
        let result = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        let code = error.raw_os_error().unwrap_or(0);
        // 5 = access denied (open without delete sharing), 32 = sharing violation.
        if code != 5 && code != 32 {
            return Err(error);
        }
        last = Some(error);
        if attempt < 5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("the replace failed")))
}

#[cfg(not(windows))]
fn publish_replace(temp: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(temp, target)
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
/// A delivery row written *before* the copy starts.
///
/// The reservation is the authorization decision and the durable evidence of
/// intent in one write: a long copy (Blender FBX conversion can take minutes)
/// can no longer outlive its own history, and a crash mid-copy leaves a
/// `preparing` row that says exactly what is known — the copy was started and
/// its outcome was never recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryReservation {
    pub delivery_id: String,
    pub revision: i64,
    /// The asset the authorization was granted for. Finalization checks this
    /// against the row, so one delivery's reservation cannot be used to record
    /// another asset's copy.
    pub asset_id: String,
    pub engine: Engine,
}

/// Authorize a delivery and persist its `preparing` row, before any file moves.
///
/// The same canonical gate every other delivery writer uses
/// (`valid_asset_approvals`, final stages), so an expired, revoked, retired or
/// malformed grant still refuses here and writes nothing.
/// The engine project root and destination folder are filled in on finalization:
/// this row records the authorization and the intent, not a copy that has not
/// happened yet.
pub fn begin_delivery(
    project: &ProjectState,
    asset_id: &str,
    engine: Engine,
    project_root: &str,
    destination_folder: &str,
    target_id: &str,
) -> Result<DeliveryReservation, String> {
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
    // Revision counts attempts for this asset and engine. It deliberately does
    // not key on the project root: a reservation is written before the root is
    // resolved, so keying on it would hand a retry the same number as the row it
    // finalized.
    let revision: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(delivery_revision), 0) + 1 FROM unity_deliveries
             WHERE asset_id=?1 AND engine=?2",
            rusqlite::params![asset_id, engine_slug(engine)],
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
            delivery_revision, status, created_at_ms, updated_at_ms, completed_at_ms, engine
         ) VALUES (?1, ?2, ?3, ?4, ?11, ?5, ?6, ?7, ?8, 'preparing', ?9, ?9, NULL, ?10)",
        rusqlite::params![
            delivery_id,
            asset_id,
            approval_id,
            processing_job_id,
            approved_checksum,
            project_root,
            destination_folder,
            revision,
            now,
            engine_slug(engine),
            // A reservation made before the target is resolved records no
            // target rather than pretending one.
            if target_id.is_empty() {
                None
            } else {
                Some(target_id)
            },
        ],
    )
    .map_err(|error| format!("could not record the delivery: {error}"))?;
    Ok(DeliveryReservation {
        delivery_id,
        revision,
        asset_id: asset_id.to_string(),
        engine,
    })
}

/// Record what the copy actually did on the row the reservation created.
///
/// Finalization is a fact-recording write, not an authorization decision: the
/// authorization already happened in [`begin_delivery`]. That is deliberate — a
/// grant that expires while Blender converts must not erase the evidence of a
/// copy the gate had already allowed.
///
/// The reservation is the identity: the update is bound to its delivery id,
/// asset and engine, and only a row still in `preparing` can be finalized. One
/// delivery's reservation therefore cannot record another delivery, and a retry
/// or a duplicate request can never rewrite a recorded outcome. The destination
/// is taken from the copy itself (the caller passes what actually happened) —
/// the reservation records the authorization, not the path.
pub fn finalize_delivery(
    project: &ProjectState,
    reservation: &DeliveryReservation,
    outcome: &DeliveryOutcome,
) -> Result<(), String> {
    let db = project.db.lock().map_err(|error| error.to_string())?;
    let now = now_ms();
    let changed = db
        .execute(
            "UPDATE unity_deliveries SET status=?2, error_message=NULL,
                 unity_project_root=?3, unity_destination_folder=?4,
                 target_path=?5, target_format=?6, conversion_note=?7, verification_note=?8,
                 updated_at_ms=?9,
                 completed_at_ms=CASE WHEN ?2 IN ('delivered','needs_review','failed') THEN ?9 ELSE NULL END
             WHERE delivery_id=?1 AND asset_id=?10 AND engine=?11 AND status='preparing'",
            rusqlite::params![
                reservation.delivery_id,
                outcome.status,
                outcome.project_root,
                outcome.destination_folder,
                outcome.target_path,
                outcome.target_format,
                outcome.conversion.clone(),
                outcome.message.clone(),
                now,
                reservation.asset_id,
                engine_slug(reservation.engine),
            ],
        )
        .map_err(|error| format!("could not record the delivery: {error}"))?;
    if changed == 0 {
        return Err(
            "the delivery record is not awaiting finalization for this asset and engine"
                .to_string(),
        );
    }
    Ok(())
}

/// Mark a reserved delivery failed: the copy did not happen.
///
/// Nothing on disk is touched — a failed copy owns no files, and recovery must
/// never delete anything it did not create. Bound to the same reservation
/// identity as finalization.
pub fn fail_delivery(
    project: &ProjectState,
    reservation: &DeliveryReservation,
    error: &str,
) -> Result<(), String> {
    let db = project.db.lock().map_err(|error| error.to_string())?;
    let now = now_ms();
    let changed = db
        .execute(
            "UPDATE unity_deliveries SET status='failed', error_message=?2, updated_at_ms=?3,
                 completed_at_ms=?3
             WHERE delivery_id=?1 AND asset_id=?4 AND engine=?5 AND status='preparing'",
            rusqlite::params![
                reservation.delivery_id,
                error,
                now,
                reservation.asset_id,
                engine_slug(reservation.engine),
            ],
        )
        .map_err(|error| error.to_string())?;
    if changed == 0 {
        return Err(
            "the delivery record is not awaiting a failure for this asset and engine".to_string(),
        );
    }
    Ok(())
}

// `record_delivery` (copy first, reserve afterwards) is deliberately gone: it
// was the shape of the delivered-but-unrecorded defect. A caller reserves with
// `begin_delivery`, copies, then calls `finalize_delivery`/`fail_delivery`.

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

    /// The delivery result can represent a published-but-unfinalised conversion, and
    /// saying so never changes `status` and never removes the published bytes.
    #[test]
    fn an_unconfirmed_publication_is_reported_without_becoming_a_failure() {
        use crate::conversion_contract::PublicationRecord;
        let base = || DeliveryOutcome {
            engine: Engine::Godot,
            project_root: "C:/Games/MyGame".into(),
            destination_folder: "C:/Games/MyGame/assets/nexora".into(),
            target_path: "C:/Games/MyGame/assets/nexora/sword.fbx".into(),
            target_format: "fbx".into(),
            conversion: Some("FBX twin".into()),
            status: "ready_for_import".into(),
            message: "the FBX twin is inside the Godot project".into(),
            bytes_written: 9,
            replaced_existing: true,
            backup_path: Some("C:/Games/MyGame/assets/nexora/sword.glb.bak".into()),
            import_confirmed: false,
            fbx_publication: None,
        };

        let finalised = base().with_fbx_publication(Some(PublicationRecord::Finalised));
        assert_eq!(finalised.fbx_publication, Some(PublicationRecord::Finalised));
        assert_eq!(finalised.status, "ready_for_import");
        assert_eq!(
            finalised.message,
            "the FBX twin is inside the Godot project",
            "a finalised record says nothing extra"
        );

        let unconfirmed = base().with_fbx_publication(Some(PublicationRecord::Unconfirmed));
        assert_eq!(
            unconfirmed.fbx_publication,
            Some(PublicationRecord::Unconfirmed)
        );
        assert_eq!(
            unconfirmed.status, "ready_for_import",
            "status drives delete-blocking and the autopilot, so it is never repurposed"
        );
        assert!(
            unconfirmed.message.contains("not finalised")
                && unconfirmed.message.contains("will not be rolled back"),
            "the delivery note must say what happened: {}",
            unconfirmed.message
        );
        assert_eq!(unconfirmed.bytes_written, 9);
        assert_eq!(
            unconfirmed.backup_path.as_deref(),
            Some("C:/Games/MyGame/assets/nexora/sword.glb.bak"),
            "the preserved bytes stay described"
        );

        // Absent means "no contract publication", and the serialized shape of every
        // delivery that has one is unchanged.
        let absent = serde_json::to_value(base()).unwrap();
        assert!(absent.get("fbxPublication").is_none(), "{absent}");
        let carried = serde_json::to_value(&unconfirmed).unwrap();
        assert_eq!(carried["fbxPublication"], serde_json::json!("unconfirmed"));
        assert_eq!(carried["status"], serde_json::json!("ready_for_import"));
    }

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
        let (_dir, master, checksum) = evidence_master();
        let request = DeliveryRequest {
            engine: Engine::Godot,
            project_root: unity.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        };
        let error = deliver(&request).unwrap_err();
        assert!(error.contains("Unity project"), "{error}");
    }

    /// R-4u: under publication evidence, Unreal's twin is derived here, so the
    /// caller no longer needs a pre-existing FBX. The only acceptable outcomes
    /// are a delivered FBX derived from the verified master, or a refusal that
    /// names the missing converter.
    #[test]
    fn unreal_derives_its_own_twin_or_refuses_without_a_converter() {
        let unreal = temp_project(&["MyGame.uproject", "Content/"]);
        let (_dir, master, checksum) = evidence_master();
        let request = DeliveryRequest {
            engine: Engine::Unreal,
            project_root: unreal.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        };
        match deliver(&request) {
            Ok(outcome) => {
                assert!(
                    outcome.target_path.ends_with(".fbx"),
                    "{}",
                    outcome.target_path
                );
                assert!(PathBuf::from(&outcome.target_path).is_file());
            }
            Err(error) => {
                assert!(error.contains("no Blender is installed"), "{error}");
                assert!(!unreal.path().join("Content/Nexora").exists());
            }
        }
    }

    // ------------------------------------------------------------------
    // Publication evidence gate (R-4q)
    // ------------------------------------------------------------------

    fn publication() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        crate::blender_adapter::test_support::valid_publication(dir.path());
        dir
    }

    /// A publication whose master is exactly `glb-bytes`, so delivery tests run
    /// through the real evidence path instead of an unverified shortcut.
    fn evidence_master() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let bytes = crate::blender_adapter::test_support::artifact_bytes("master");
        crate::blender_adapter::test_support::valid_publication_with_master(dir.path(), &bytes);
        let master = dir.path().join("clean_master.glb");
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        (dir, master, checksum)
    }

    fn master_checksum() -> String {
        let bytes = crate::blender_adapter::test_support::artifact_bytes("master");
        format!("{:x}", Sha256::digest(&bytes))
    }

    #[test]
    fn delivery_refuses_a_publication_with_no_manifest() {
        let publication = tempfile::tempdir().unwrap();
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = evidence_master();
        let error = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(publication.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap_err();
        assert!(error.contains("publication evidence refused"), "{error}");
        assert!(
            !godot.path().join("nexora").exists(),
            "a refused publication must not create the destination folder"
        );
    }

    #[test]
    fn delivery_refuses_unverified_bytes_when_a_manifest_is_present() {
        let publication = publication();
        let master = publication.path().join("clean_master.glb");
        let godot = temp_project(&["project.godot"]);
        let checksum = master_checksum();
        let error = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Unverified("test"),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap_err();
        assert!(error.contains("must be verified"), "{error}");
        assert!(!godot.path().join("nexora").exists());
    }

    #[test]
    fn a_job_output_cannot_escape_the_gate_by_lacking_a_manifest() {
        let job = tempfile::tempdir().unwrap();
        let run_dir = job.path().join(".nexora/jobs/j1/model3d_processing");
        std::fs::create_dir_all(&run_dir).unwrap();
        let master = run_dir.join("clean_master.glb");
        std::fs::write(&master, b"glb-bytes").unwrap();
        let checksum = format!("{:x}", Sha256::digest(b"glb-bytes"));
        let godot = temp_project(&["project.godot"]);
        let error = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Unverified("test"),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap_err();
        assert!(error.contains("must be verified"), "{error}");
        assert!(!godot.path().join("nexora").exists());
    }

    #[test]
    fn a_verified_publication_is_delivered_from_its_staged_copy() {
        let publication = publication();
        let master = publication.path().join("clean_master.glb");
        let godot = temp_project(&["project.godot"]);
        let checksum = master_checksum();
        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(publication.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap();
        let delivered = std::fs::read(&outcome.target_path).unwrap();
        assert_eq!(
            delivered,
            crate::blender_adapter::test_support::artifact_bytes("master")
        );
        assert!(
            outcome.message.contains(publication_gate::POLICY_VERSION),
            "{}",
            outcome.message
        );
        assert!(
            outcome.message.contains("verified publication"),
            "{}",
            outcome.message
        );
    }

    #[test]
    fn a_publication_with_an_unlisted_file_is_refused_before_any_copy() {
        let publication = publication();
        std::fs::write(publication.path().join("payload.exe"), b"MZ").unwrap();
        let master = publication.path().join("clean_master.glb");
        let godot = temp_project(&["project.godot"]);
        let checksum = master_checksum();
        let error = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(publication.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap_err();
        assert!(error.contains("not a permitted"), "{error}");
        assert!(!godot.path().join("nexora").exists());
    }

    #[test]
    fn a_tampered_artifact_is_refused_before_any_copy() {
        let publication = publication();
        std::fs::write(publication.path().join("vehicle_lod1.glb"), b"tampered").unwrap();
        let master = publication.path().join("clean_master.glb");
        let godot = temp_project(&["project.godot"]);
        let checksum = master_checksum();
        let error = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: None,
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(publication.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap_err();
        assert!(
            error.contains("does not match the manifest digest") || error.contains("wrong size"),
            "{error}"
        );
        assert!(!godot.path().join("nexora").exists());
    }

    #[test]
    fn a_godot_delivery_writes_the_glb_inside_the_project() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = evidence_master();
        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Godot,
            project_root: godot.path(),
            destination: Some("assets/weapons"),
            master: &master,
            filename: "iron sword!.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap();

        assert_eq!(outcome.status, "ready_for_import");
        assert!(!outcome.import_confirmed);
        let target = PathBuf::from(&outcome.target_path);
        assert!(target.is_file());
        assert!(target.ends_with("assets/weapons/iron_sword_.glb"));
        assert_eq!(
            std::fs::read(&target).unwrap(),
            crate::blender_adapter::test_support::artifact_bytes("master")
        );
    }

    #[test]
    fn an_existing_different_asset_is_never_overwritten_without_approval() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = evidence_master();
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
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"someone-elses-model");
    }

    #[test]
    fn an_approved_replacement_keeps_the_previous_file() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = evidence_master();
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
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
        })
        .unwrap();

        assert!(outcome.replaced_existing);
        assert_eq!(
            std::fs::read(&target).unwrap(),
            crate::blender_adapter::test_support::artifact_bytes("master")
        );
        let backup = PathBuf::from(outcome.backup_path.unwrap());
        assert_eq!(std::fs::read(backup).unwrap(), b"old-model");
    }

    #[test]
    fn identical_content_is_reused_instead_of_rewritten() {
        let godot = temp_project(&["project.godot"]);
        let (_dir, master, checksum) = evidence_master();
        let target = godot.path().join("assets/nexora/sword.glb");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(
            &target,
            crate::blender_adapter::test_support::artifact_bytes("master"),
        )
        .unwrap();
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
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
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
        let (_dir, master, checksum) = evidence_master();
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
                evidence: DeliveryEvidence::Publication(_dir.path()),
                policy: DeliveryPolicy::IntegrityVerified,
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
        let (_dir, master, checksum) = evidence_master();

        let outcome = deliver(&DeliveryRequest {
            engine: Engine::Generic,
            project_root: &export_root,
            destination: Some("models"),
            master: &master,
            filename: "sword.glb",
            checksum: &checksum,
            fbx_twin: None,
            replace_existing: false,
            evidence: DeliveryEvidence::Publication(_dir.path()),
            policy: DeliveryPolicy::IntegrityVerified,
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
            fbx_publication: None,
        };
        // Reserve first, then record: the row exists before the outcome is known.
        let reservation = begin_delivery(
            &project,
            asset_id,
            Engine::Godot,
            &outcome.project_root,
            &outcome.destination_folder,
            "",
        )
        .unwrap();
        finalize_delivery(&project, &reservation, &outcome).unwrap();
        let delivery_id = reservation.delivery_id.clone();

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

    // How much of a child process's output a failure message may show. Bounded
    // so a chatty processor cannot flood the test log, and fixed so two runs of
    // the same failure produce the same message.
    const DIAGNOSTIC_TAIL_LINES: usize = 40;
    const DIAGNOSTIC_TAIL_CHARS: usize = 4000;
    const DIAGNOSTIC_MAX_REASONS: usize = 12;
    const DIAGNOSTIC_REASON_CHARS: usize = 400;

    /// The last `max_lines` lines of `text`, clipped to `max_chars` characters
    /// counted from the end. Every bound that applies is named in the output, so
    /// a truncated diagnostic can never be read as the whole stream.
    fn bounded_tail(text: &str, max_lines: usize, max_chars: usize) -> String {
        let normalised = text.replace("\r\n", "\n");
        if normalised.trim().is_empty() {
            return "(no output)".to_string();
        }
        let lines: Vec<&str> = normalised.lines().collect();
        let first_shown = lines.len().saturating_sub(max_lines);
        let mut tail = lines[first_shown..].join("\n");
        if first_shown > 0 {
            tail = format!("…[{first_shown} earlier lines omitted]…\n{tail}");
        }
        let chars = tail.chars().count();
        if chars > max_chars {
            let omitted = chars - max_chars;
            let kept: String = tail.chars().skip(omitted).collect();
            tail = format!("…[{omitted} characters omitted]…\n{kept}");
        }
        tail
    }

    /// The exit status as words, including the numeric code. Windows reports
    /// every termination with a code, so `None` here means the platform did not
    /// expose one rather than a success.
    fn describe_exit(success: bool, code: Option<i32>) -> String {
        match (success, code) {
            (true, Some(0)) => "exit code 0 (success)".to_string(),
            (true, Some(code)) => format!("exit code {code} (status reported success)"),
            (true, None) => "no exit code (status reported success)".to_string(),
            (false, Some(code)) => format!("exit code {code} (failure)"),
            (false, None) => "no exit code (terminated without an exit status)".to_string(),
        }
    }

    fn describe_status(status: &std::process::ExitStatus) -> String {
        describe_exit(status.success(), status.code())
    }

    /// Why the processor's own report says the run failed. The processor writes
    /// `exit.reasons` there; the test used to drop that file with its tempdir.
    /// Read-only, bounded, and explicit about every way the report can be absent.
    fn report_diagnostics(report_path: &Path) -> String {
        let text = match std::fs::read_to_string(report_path) {
            Ok(text) => text,
            Err(error) => {
                return format!(
                    "processor report: unreadable at {} ({error})",
                    report_path.display()
                )
            }
        };
        let report: serde_json::Value = match serde_json::from_str(&text) {
            Ok(report) => report,
            Err(error) => {
                return format!(
                    "processor report: malformed JSON at {} ({error}); {} bytes were written",
                    report_path.display(),
                    text.len()
                )
            }
        };
        let final_status = report
            .get("final_status")
            .and_then(|value| value.as_str())
            .unwrap_or("<missing>");
        let exit_code = report
            .get("exit")
            .and_then(|exit| exit.get("code"))
            .and_then(|code| code.as_i64());
        let recorded: &[serde_json::Value] = report
            .get("exit")
            .and_then(|exit| exit.get("reasons"))
            .and_then(|reasons| reasons.as_array())
            .map(|reasons| reasons.as_slice())
            .unwrap_or(&[]);
        let mut described = format!(
            "processor report {}: final_status={final_status}, exit.code={}",
            report_path.display(),
            match exit_code {
                Some(code) => code.to_string(),
                None => "<missing>".to_string(),
            }
        );
        if recorded.is_empty() {
            described.push_str(
                "\n  exit.reasons: none recorded (the verdict came from elsewhere, \
                 or the report was cut short)",
            );
        } else {
            described.push_str(&format!(
                "\n  exit.reasons ({} recorded, showing at most {DIAGNOSTIC_MAX_REASONS}):",
                recorded.len()
            ));
            for reason in recorded.iter().take(DIAGNOSTIC_MAX_REASONS) {
                let reason_text = reason.as_str().unwrap_or("<not a string>");
                described.push_str(&format!(
                    "\n    - {}",
                    bounded_tail(reason_text, 4, DIAGNOSTIC_REASON_CHARS)
                ));
            }
            if recorded.len() > DIAGNOSTIC_MAX_REASONS {
                described.push_str(&format!(
                    "\n    …[{} more reasons omitted]…",
                    recorded.len() - DIAGNOSTIC_MAX_REASONS
                ));
            }
        }
        described
    }

    /// The whole failure message for the processor step: status first, because
    /// that is what the assertion tests, then both captured streams, then the
    /// processor's own verdict. Nothing here can turn a failure into a pass.
    fn describe_processor_failure(processed: &std::process::Output, report_path: &Path) -> String {
        format!(
            "processor failed: {status}\n\
             --- processor stdout (last {lines} lines / {chars} chars) ---\n{stdout}\n\
             --- processor stderr (last {lines} lines / {chars} chars) ---\n{stderr}\n\
             --- {report} ---",
            status = describe_status(&processed.status),
            lines = DIAGNOSTIC_TAIL_LINES,
            chars = DIAGNOSTIC_TAIL_CHARS,
            stdout = bounded_tail(
                &String::from_utf8_lossy(&processed.stdout),
                DIAGNOSTIC_TAIL_LINES,
                DIAGNOSTIC_TAIL_CHARS,
            ),
            stderr = bounded_tail(
                &String::from_utf8_lossy(&processed.stderr),
                DIAGNOSTIC_TAIL_LINES,
                DIAGNOSTIC_TAIL_CHARS,
            ),
            report = report_diagnostics(report_path),
        )
    }

    /// Real walkthrough of the stages that can run on this machine: the app's
    /// own Blender processor cleans a generated model, the delivery adapter
    /// writes the processed master into an actual Blender project, and Blender
    /// itself imports the delivered file. Skipped when Blender is not installed.
// engine: required=blender reason=launches the Blender mesh processor and imports the delivered GLB; needs a valid Blender install
    #[test]
    #[ignore = "requires an installed Blender: launches the mesh processor and imports the delivered GLB"]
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
        //
        // The fixture is subdivided and carries a material because the
        // processor's own gates describe the assets it accepts: a LOD must keep
        // the master's materials, and the visual gate measures each LOD against
        // the master from a fixed rig. A 12-triangle cube reduced to 50 % and
        // 25 % loses a third of its silhouette at LOD1 and its entire top view at
        // LOD2, which those gates correctly reject; a subdivided cube decimates
        // without changing its outline, so this test still walks the whole
        // pipeline instead of failing on a degenerate fixture.
        let job_dir = work.path().join("job");
        std::fs::create_dir_all(&job_dir).unwrap();
        let generated = job_dir.join("generated.glb");
        let exported = run_blender(
            &blender,
            &format!(
                "import bpy; bpy.ops.wm.read_factory_settings(use_empty=True); bpy.ops.mesh.primitive_cube_add(); bpy.ops.object.mode_set(mode='EDIT'); bpy.ops.mesh.select_all(action='SELECT'); bpy.ops.mesh.subdivide(number_cuts=6); bpy.ops.object.mode_set(mode='OBJECT'); material=bpy.data.materials.new('TestMaterial'); material.use_nodes=True; bpy.context.object.data.materials.append(material); bpy.ops.export_scene.gltf(filepath='{}', export_format='GLB')",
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
        // Opt-in evidence retention: the processor's report is the only record
        // of why a run was refused, and this test deletes its temp project. The
        // helper is inert unless the caller names a directory, so normal runs
        // are unchanged; when one is named, every registered artifact is
        // copied and re-hashed, and a gap is an explicit failure instead of
        // silently missing evidence. Nothing here can affect the assertions.
        let evidence_opt_in = std::env::var_os("NEXORA_BLENDER_EVIDENCE_DIR");
        if let Err(problem) = retain_evidence(
            evidence_opt_in.as_deref().map(std::path::Path::new),
            &out_dir,
        ) {
            panic!("evidence retention failed: {problem}");
        }
        // The assertion still requires a successful exit; only the failure
        // message changed. stderr alone was misleading: it carries Blender's
        // deprecation warnings whichever gate rejected the run, while the
        // real reason is in the exit code and the processor's report.
        assert!(
            processed.status.success(),
            "{}",
            describe_processor_failure(&processed, &report_path)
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
            evidence: DeliveryEvidence::Publication(&out_dir),
            policy: DeliveryPolicy::IntegrityVerified,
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

    /// The diagnostics themselves, exercised without Blender: bounded tails,
    /// every exit shape, and all three report states.
    #[test]
    fn processor_diagnostics_are_bounded_and_name_the_report_state() {
        assert_eq!(describe_exit(true, Some(0)), "exit code 0 (success)");
        assert!(describe_exit(false, Some(1)).contains("exit code 1"));
        assert!(describe_exit(false, None).contains("no exit code"));

        assert_eq!(bounded_tail(" \n\t\n", 5, 100), "(no output)");
        let chatty: String = (0..100)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tail = bounded_tail(&chatty, 5, 4000);
        assert!(tail.contains("[95 earlier lines omitted]"), "{tail}");
        assert!(!tail.contains("line 94"), "{tail}");
        assert!(tail.ends_with("line 99"), "{tail}");
        let clipped = bounded_tail(&"x".repeat(50), 5, 10);
        assert!(clipped.contains("40 characters omitted"), "{clipped}");
        assert_eq!(clipped.matches('x').count(), 10, "{clipped}");

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        assert!(report_diagnostics(&missing).contains("unreadable at "));
        assert!(report_diagnostics(dir.path()).contains("unreadable at "));

        let malformed = dir.path().join("malformed.json");
        std::fs::write(&malformed, b"{not json").unwrap();
        assert!(report_diagnostics(&malformed).contains("malformed JSON"));

        let good = dir.path().join("processing_report.json");
        std::fs::write(
            &good,
            serde_json::json!({
                "final_status": "FAILED",
                "exit": {
                    "code": 1,
                    "reasons": ["a gate rejected the artifact", "a count did not reconcile"],
                },
            })
            .to_string(),
        )
        .unwrap();
        let described = report_diagnostics(&good);
        assert!(described.contains("final_status=FAILED"), "{described}");
        assert!(described.contains("exit.code=1"), "{described}");
        assert!(described.contains("(2 recorded"), "{described}");
        assert!(
            described.contains("a gate rejected the artifact"),
            "{described}"
        );
        assert!(
            described.contains("a count did not reconcile"),
            "{described}"
        );

        let many: Vec<String> = (0..30).map(|i| format!("reason {i}")).collect();
        std::fs::write(
            &good,
            serde_json::json!({"final_status": "FAILED", "exit": {"code": 1, "reasons": many}})
                .to_string(),
        )
        .unwrap();
        let bounded = report_diagnostics(&good);
        assert!(bounded.contains("(30 recorded"), "{bounded}");
        assert!(bounded.contains("18 more reasons omitted"), "{bounded}");
        assert!(!bounded.contains("reason 12"), "{bounded}");

        std::fs::write(&good, b"{}").unwrap();
        let empty = report_diagnostics(&good);
        assert!(empty.contains("final_status=<missing>"), "{empty}");
        assert!(empty.contains("none recorded"), "{empty}");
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

        assert!(plan_format(Engine::Godot, &master, None)
            .conversion
            .is_none());
    }

    /// Retain a run's publication evidence, opt-in and read-only.
    ///
    /// Without a destination this is inert: no directory is created, nothing is
    /// read and nothing is written. With one, the report, manifest and
    /// attestation are copied, then every artifact the manifest registers is
    /// copied and checked against the digest and size the manifest recorded, so
    /// a truncated or substituted file cannot pass for evidence. Relative paths
    /// are preserved, and a manifest cannot place a file outside the directory
    /// the caller named.
    fn retain_evidence(
        destination: Option<&std::path::Path>,
        out_dir: &std::path::Path,
    ) -> Result<Vec<serde_json::Value>, String> {
        let Some(destination) = destination else {
            return Ok(Vec::new());
        };
        std::fs::create_dir_all(destination)
            .map_err(|e| format!("evidence directory {}: {e}", destination.display()))?;

        let manifest_path = out_dir.join("run_manifest.json");
        let manifest = if manifest_path.is_file() {
            let text = std::fs::read_to_string(&manifest_path)
                .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
            Some(
                serde_json::from_str::<serde_json::Value>(&text)
                    .map_err(|e| format!("{}: {e}", manifest_path.display()))?,
            )
        } else {
            None
        };

        let mut retained = Vec::new();
        for name in [
            "processing_report.json",
            "run_manifest.json",
            "run_attestation.json",
        ] {
            let from = out_dir.join(name);
            if !from.is_file() {
                continue;
            }
            retained.push(blind_copy(&from, &destination.join(name))?);
        }

        if let Some(manifest) = manifest {
            let rows = manifest["artifacts"]
                .as_array()
                .ok_or_else(|| "manifest carries no artifacts array".to_string())?;
            for row in rows {
                let relative = row["path"]
                    .as_str()
                    .ok_or_else(|| "manifest artifact row has no path".to_string())?;
                let source = safe_join(out_dir, relative)?;
                let target = safe_join(destination, relative)?;
                if !source.is_file() {
                    return Err(format!(
                        "registered artifact {relative} is missing from {}",
                        out_dir.display()
                    ));
                }
                let bytes = std::fs::read(&source)
                    .map_err(|e| format!("registered artifact {relative} is unreadable: {e}"))?;
                let digest = format!("{:x}", Sha256::digest(&bytes));
                let expected = row["sha256"]
                    .as_str()
                    .ok_or_else(|| format!("registered artifact {relative} has no digest"))?;
                if !expected.eq_ignore_ascii_case(&digest) {
                    return Err(format!(
                        "registered artifact {relative} no longer matches the manifest digest"
                    ));
                }
                let expected_bytes = row["bytes"]
                    .as_u64()
                    .ok_or_else(|| format!("registered artifact {relative} has no size"))?;
                if expected_bytes != bytes.len() as u64 {
                    return Err(format!(
                        "registered artifact {relative} no longer matches the manifest size"
                    ));
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                std::fs::write(&target, &bytes)
                    .map_err(|e| format!("{}: {e}", target.display()))?;
                let written =
                    std::fs::read(&target).map_err(|e| format!("{}: {e}", target.display()))?;
                if written != bytes {
                    return Err(format!(
                        "retained artifact {relative} does not match the source bytes"
                    ));
                }
                retained.push(serde_json::json!({
                    "path": relative,
                    "bytes": bytes.len(),
                    "sha256": digest,
                }));
            }
        }

        let index = destination.join("retained_files.json");
        let index_text = serde_json::to_string_pretty(&retained)
            .map_err(|e| format!("{}: {e}", index.display()))?;
        std::fs::write(&index, index_text).map_err(|e| format!("{}: {e}", index.display()))?;
        Ok(retained)
    }

    /// Copy one evidence record and prove the copy matches the bytes read.
    fn blind_copy(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> Result<serde_json::Value, String> {
        let bytes = std::fs::read(from).map_err(|e| format!("{}: {e}", from.display()))?;
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(to, &bytes).map_err(|e| format!("{}: {e}", to.display()))?;
        let written = std::fs::read(to).map_err(|e| format!("{}: {e}", to.display()))?;
        if written != bytes {
            return Err(format!(
                "retained copy {} does not match {}",
                to.display(),
                from.display()
            ));
        }
        Ok(serde_json::json!({
            "path": from.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
            "bytes": bytes.len(),
            "sha256": format!("{:x}", Sha256::digest(&bytes)),
        }))
    }

    /// A manifest is data, so its paths must not be able to escape the
    /// directory the caller named: only plain relative components are allowed.
    fn safe_join(base: &std::path::Path, relative: &str) -> Result<std::path::PathBuf, String> {
        let path = std::path::Path::new(relative);
        let plain = !relative.is_empty()
            && !path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !plain {
            return Err(format!("unsafe artifact path: {relative:?}"));
        }
        Ok(base.join(path))
    }

    fn sample_publication(root: &std::path::Path) {
        let master: &[u8] = b"master-bytes";
        let lod: &[u8] = b"lod1-bytes";
        std::fs::write(root.join("clean_master.glb"), master).unwrap();
        std::fs::write(root.join("vehicle_lod1.glb"), lod).unwrap();
        let manifest = serde_json::json!({
            "artifacts": [
                {
                    "path": "clean_master.glb",
                    "bytes": master.len(),
                    "sha256": format!("{:x}", Sha256::digest(master)),
                },
                {
                    "path": "vehicle_lod1.glb",
                    "bytes": lod.len(),
                    "sha256": format!("{:x}", Sha256::digest(lod)),
                },
            ],
        });
        std::fs::write(root.join("run_manifest.json"), manifest.to_string()).unwrap();
        std::fs::write(root.join("run_attestation.json"), b"{\"manifest\":{}}").unwrap();
        std::fs::write(
            root.join("processing_report.json"),
            b"{\"binding\":{\"status\":\"complete\"}}",
        )
        .unwrap();
    }

    fn listing(root: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn evidence_retention_is_inert_without_opt_in() {
        let source = tempfile::tempdir().unwrap();
        sample_publication(source.path());
        let before = listing(source.path());
        let holder = tempfile::tempdir().unwrap();
        let unused = holder.path().join("evidence");

        let retained = retain_evidence(None, source.path()).unwrap();
        assert!(retained.is_empty(), "no opt-in must retain nothing");
        assert_eq!(
            listing(source.path()),
            before,
            "an inert call touches nothing"
        );
        assert!(!unused.exists());
        assert_eq!(
            std::fs::read_dir(holder.path()).unwrap().count(),
            0,
            "an inert call creates no directory"
        );
    }

    #[test]
    fn evidence_retention_copies_records_and_registered_artifacts() {
        let source = tempfile::tempdir().unwrap();
        sample_publication(source.path());
        let holder = tempfile::tempdir().unwrap();
        let destination = holder.path().join("evidence");
        assert!(!destination.exists());

        let retained = retain_evidence(Some(destination.as_path()), source.path()).unwrap();
        assert_eq!(retained.len(), 5, "{retained:?}");
        for name in [
            "processing_report.json",
            "run_manifest.json",
            "run_attestation.json",
            "clean_master.glb",
            "vehicle_lod1.glb",
        ] {
            assert_eq!(
                std::fs::read(destination.join(name)).unwrap(),
                std::fs::read(source.path().join(name)).unwrap(),
                "{name} must be retained byte for byte"
            );
        }
        let index: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(destination.join("retained_files.json")).unwrap(),
        )
        .unwrap();
        let rows = index.as_array().unwrap();
        assert_eq!(rows.len(), 5);
        for row in rows {
            let name = row["path"].as_str().unwrap();
            let bytes = std::fs::read(destination.join(name)).unwrap();
            assert_eq!(row["bytes"].as_u64().unwrap(), bytes.len() as u64, "{name}");
            assert_eq!(
                row["sha256"].as_str().unwrap(),
                format!("{:x}", Sha256::digest(&bytes)),
                "{name}"
            );
        }
    }

    #[test]
    fn evidence_retention_refuses_a_missing_registered_artifact() {
        let source = tempfile::tempdir().unwrap();
        sample_publication(source.path());
        std::fs::remove_file(source.path().join("clean_master.glb")).unwrap();
        let holder = tempfile::tempdir().unwrap();
        let destination = holder.path().join("evidence");

        let error = retain_evidence(Some(destination.as_path()), source.path()).unwrap_err();
        assert!(error.contains("clean_master.glb"), "{error}");
        assert!(error.contains("missing"), "{error}");
    }

    #[test]
    fn evidence_retention_refuses_a_substituted_artifact() {
        let source = tempfile::tempdir().unwrap();
        sample_publication(source.path());
        std::fs::write(source.path().join("clean_master.glb"), b"tampered").unwrap();
        let holder = tempfile::tempdir().unwrap();
        let destination = holder.path().join("evidence");

        let error = retain_evidence(Some(destination.as_path()), source.path()).unwrap_err();
        assert!(
            error.contains("no longer matches the manifest digest"),
            "{error}"
        );
    }

    #[test]
    fn evidence_retention_refuses_paths_that_leave_the_destination() {
        for relative in [
            "../escape.glb",
            "C:/Windows/escape.glb",
            "..",
            "/etc/passwd",
        ] {
            let source = tempfile::tempdir().unwrap();
            sample_publication(source.path());
            let manifest = serde_json::json!({
                "artifacts": [{"path": relative, "bytes": 1, "sha256": "00"}],
            });
            std::fs::write(
                source.path().join("run_manifest.json"),
                manifest.to_string(),
            )
            .unwrap();
            let holder = tempfile::tempdir().unwrap();
            let destination = holder.path().join("evidence");

            let error = retain_evidence(Some(destination.as_path()), source.path()).unwrap_err();
            assert!(
                error.contains("unsafe artifact path"),
                "{relative}: {error}"
            );
        }
    }
}
