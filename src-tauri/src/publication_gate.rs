//! Publication evidence gate for engine delivery.
//!
//! Why this exists
//! ---------------
//! `engine_delivery::deliver` copies one file. It used to trust the path it was
//! handed: if `request.master` pointed at a processed master, the copy happened
//! and the delivery row said "ready". Nothing checked that the file was the one
//! the run's manifest bound, that the run's own attestation still matched that
//! manifest, or that the directory had not gained files after the run.
//!
//! This module is the delivery-side boundary. It stages the publication into a
//! private directory, copies only files the manifest registers (plus the three
//! evidence documents), re-hashes every staged byte, and runs the same
//! `run_manifest_problem` the processing pipeline already uses. Delivery then
//! copies **from the staging directory**, so the bytes that reach the engine are
//! the bytes that were verified — a source directory that changes after staging
//! cannot change the delivery.
//!
//! What it proves and what it does not
//! -----------------------------------
//! It proves artifact identity and evidence integrity: every required artifact
//! exists, is named by the manifest, matches its digest and size, and the report
//! and attestation still bind this exact manifest. It proves **nothing** about a
//! cryptographic signature (there is no trust store in the product), nothing
//! about human approval (that is `approved_model_for_delivery`), and nothing
//! about asset quality (that is the scoring gate). Those are separate decisions
//! and are named separately in `DeliveryEvidence`.
//!
//! Policy
//! ------
//! `POLICY_VERSION` names the rule set. A publication directory must contain:
//! the three evidence documents, a manifest that registers `master`, `lod1`,
//! `lod2` and `collider`, and no file outside the producer's by-product list.
//! Anything else is refused rather than shipped.

use crate::blender_adapter;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// The rule set this module implements. Bump on any policy change.
pub const POLICY_VERSION: &str = "nexora-delivery-evidence/1.1";

pub const MANIFEST: &str = "run_manifest.json";
pub const REPORT: &str = "processing_report.json";
pub const ATTESTATION: &str = "run_attestation.json";

/// Roles a publication must register. The producer writes exactly these.
pub const REQUIRED_ROLES: [&str; 4] = ["master", "lod1", "lod2", "collider"];

/// Producer by-products that may share the publication directory. Anything not
/// in this list is refused: an unlisted executable or script would otherwise
/// travel with the attested set.
pub const ALLOWED_SUFFIXES: [&str; 14] = [
    "glb", "gltf", "json", "png", "jpg", "jpeg", "exr", "hdr", "blend", "log", "txt", "bin",
    "ktx2", "md",
];

/// Geometry that must be registered in the manifest, not merely allowed.
const DELIVERABLE_SUFFIXES: [&str; 2] = ["glb", "gltf"];

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn suffix_of(path: &Path) -> String {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// A manifest artifact name must be a bare file name. No separators, no drive
/// letters, no parent hops, no normalization tricks.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c.is_control())
        && name == name.trim()
}

/// The physical identity of a file, so two names for one file can be refused.
/// A manifest that names a hard link twice claims more artifacts than it ships.
///
/// Exposed to the crate because the conversion contract answers the same question
/// for a publication receipt: a canonical path cannot tell a hard link from a copy,
/// so "is this receipt already one of the publication's own files" needs the file
/// index, not the spelling.
pub(crate) fn file_identity(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use winapi::um::fileapi::GetFileInformationByHandle;
        use winapi::um::fileapi::BY_HANDLE_FILE_INFORMATION;
        let _ = meta;
        let file = fs::File::open(path).ok()?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
        if ok == 0 {
            return None;
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        Some((info.dwVolumeSerialNumber as u64, index))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        None
    }
}

fn file_bytes(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Verify the source publication's structure and files, then copy it into a
/// private staging directory and verify the staged bytes with `verify`.
///
/// `verify` is what makes this a gate rather than a copier; production passes
/// [`verify_staged_evidence`], tests pass a closure so the copy mechanics can be
/// exercised without a full processing report.
pub fn stage_and_copy<F>(
    source: &Path,
    staging_parent: &Path,
    mut verify: F,
) -> Result<StagedPublication, String>
where
    F: FnMut(&Path) -> Option<String>,
{
    if !source.is_dir() {
        return Err(format!(
            "publication directory not found: {}",
            source.display()
        ));
    }
    let source_meta = fs::symlink_metadata(source)
        .map_err(|error| format!("publication directory unreadable: {error}"))?;
    if source_meta.file_type().is_symlink() {
        return Err("the publication directory is a symlink".into());
    }
    let source = fs::canonicalize(source)
        .map_err(|error| format!("publication directory cannot be resolved: {error}"))?;

    let manifest_path = source.join(MANIFEST);
    if fs::symlink_metadata(&manifest_path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err("run_manifest.json is a symlink".into());
    }
    let manifest_bytes =
        file_bytes(&manifest_path).map_err(|_| format!("the publication carries no {MANIFEST}"))?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| format!("{MANIFEST} is not valid JSON: {error}"))?;
    let artifacts = manifest["artifacts"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or_else(|| format!("{MANIFEST} registers no artifacts"))?;

    let mut rows: Vec<(String, String, String, u64)> = Vec::new();
    for row in artifacts {
        let name = row["path"].as_str().unwrap_or("");
        if !plain_name(name) {
            return Err(format!(
                "manifest artifact path {name:?} is not a plain file name"
            ));
        }
        let role = row["role"].as_str().unwrap_or("");
        if !REQUIRED_ROLES.contains(&role) {
            return Err(format!(
                "manifest artifact {name:?} has unknown role {role:?}"
            ));
        }
        let digest = row["sha256"].as_str().unwrap_or("");
        if !is_sha256_hex(digest) {
            return Err(format!("manifest artifact {name:?} has no sha256"));
        }
        let size = row["bytes"]
            .as_u64()
            .ok_or_else(|| format!("manifest artifact {name:?} has no integer size"))?;
        if rows.iter().any(|(existing, _, _, _)| existing == name) {
            return Err(format!("manifest registers {name:?} more than once"));
        }
        if rows.iter().any(|(_, existing, _, _)| existing == role) {
            return Err(format!("two artifacts claim the {role:?} role"));
        }
        let identity = file_identity(&source.join(name))
            .ok_or_else(|| format!("manifest artifact {name:?} cannot be inspected"))?;
        if let Some((other, ..)) = rows.iter().find(|(candidate, ..)| {
            file_identity(&source.join(candidate)).as_ref() == Some(&identity)
        }) {
            return Err(format!(
                "manifest artifacts {other:?} and {name:?} are the same physical file"
            ));
        }
        rows.push((name.to_string(), role.to_string(), digest.to_string(), size));
    }
    for role in REQUIRED_ROLES {
        if !rows.iter().any(|(_, existing, _, _)| existing == role) {
            return Err(format!(
                "the manifest does not register a {role:?} artifact"
            ));
        }
    }

    // Every directory entry must be a producer by-product; every deliverable
    // must be registered.
    let registered: Vec<&str> = rows.iter().map(|(name, _, _, _)| name.as_str()).collect();
    for entry in
        fs::read_dir(&source).map_err(|error| format!("cannot list publication: {error}"))?
    {
        let entry = entry.map_err(|error| format!("cannot read publication entry: {error}"))?;
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{} is a symlink",
                entry.file_name().to_string_lossy()
            ));
        }
        if meta.is_dir() {
            return Err(format!(
                "{} is a directory; a publication contains files only",
                entry.file_name().to_string_lossy()
            ));
        }
        let suffix = suffix_of(&path);
        if !ALLOWED_SUFFIXES.contains(&suffix.as_str()) {
            return Err(format!(
                "{} is not a permitted publication file type",
                entry.file_name().to_string_lossy()
            ));
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if DELIVERABLE_SUFFIXES.contains(&suffix.as_str()) && !registered.contains(&name.as_str()) {
            return Err(format!(
                "unregistered deliverable {name:?} is present in the publication"
            ));
        }
    }

    for document in [REPORT, ATTESTATION] {
        let path = source.join(document);
        let meta = fs::symlink_metadata(&path)
            .map_err(|_| format!("the publication carries no {document}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("{document} is not a regular file"));
        }
    }
    let attestation: Value = serde_json::from_slice(&file_bytes(&source.join(ATTESTATION))?)
        .map_err(|error| format!("{ATTESTATION} is not valid JSON: {error}"))?;
    if attestation["schema"].as_str() != Some("nexora-run-attestation/1.0") {
        return Err("unsupported run attestation schema".into());
    }
    if attestation["manifest"]["sha256"]
        .as_str()
        .map(str::to_ascii_lowercase)
        != Some(sha256_hex(&manifest_bytes))
    {
        return Err("run_attestation.json names a different manifest".into());
    }
    if attestation["run_id"].as_str() != manifest["run"]["run_id"].as_str() {
        return Err("run_attestation.json and the manifest name different runs".into());
    }
    if manifest["schema"].as_str() != Some("nexora-run-manifest/1.0") {
        return Err("unsupported run manifest schema".into());
    }

    // `create_dir` (not `create_dir_all`) refuses an existing entry: a staging
    // name that someone else planted cannot be reused, and a pre-made junction
    // is never followed. Concurrent deliveries in one process can land on the
    // same clock tick (Windows timers are coarse), so a taken name is retried
    // with the next counter value rather than failing the delivery.
    let mut staging = staging_root(staging_parent);
    let mut created = false;
    for _ in 0..16 {
        match fs::create_dir(&staging) {
            Ok(()) => {
                created = true;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                staging = staging_root(staging_parent);
            }
            Err(error) => {
                return Err(format!("could not create staging directory: {error}"));
            }
        }
    }
    if !created {
        return Err("could not create a staging directory: every candidate name exists".into());
    }
    if fs::symlink_metadata(&staging)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(true)
    {
        let _ = fs::remove_dir_all(&staging);
        return Err("the staging path is not a plain directory".into());
    }
    let result = (|| -> Result<StagedPublication, String> {
        let mut names: Vec<String> = rows.iter().map(|(name, ..)| name.clone()).collect();
        names.push(MANIFEST.to_string());
        names.push(REPORT.to_string());
        names.push(ATTESTATION.to_string());
        for name in &names {
            let from = source.join(name);
            if !from.is_file() {
                return Err(format!("registered file {name:?} is missing"));
            }
            let destination = staging.join(name);
            fs::copy(&from, &destination)
                .map_err(|error| format!("could not stage {name:?}: {error}"))?;
            // Re-read what was staged. A copy that silently shortens, and a
            // source that changed between listing and reading, both surface here.
            let staged_bytes = file_bytes(&destination)?;
            let row = rows.iter().find(|(candidate, ..)| candidate == name);
            if let Some((_, _, digest, size)) = row {
                if staged_bytes.len() as u64 != *size {
                    return Err(format!("staged {name:?} has the wrong size"));
                }
                if sha256_hex(&staged_bytes) != *digest {
                    return Err(format!(
                        "staged {name:?} does not match the manifest digest"
                    ));
                }
            }
            if name == MANIFEST && sha256_hex(&staged_bytes) != sha256_hex(&manifest_bytes) {
                return Err("the staged manifest differs from the one that was read".into());
            }
        }
        if let Some(problem) = verify(&staging) {
            return Err(problem);
        }
        Ok(StagedPublication {
            root: staging.clone(),
        })
    })();
    match result {
        Ok(staged_ok) => Ok(staged_ok),
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

/// Production verifier: the manifest/evidence policy the processing pipeline uses,
/// plus the LOD0 tier check R-4s added.
///
/// Every step runs on the staging copy, so the tier verdict describes the bytes
/// that will be copied. Failures are returned as problems, never as `None`: an
/// unreadable staged report used to make this function return "no problem".
pub fn verify_staged_evidence(directory: &Path) -> Option<String> {
    let report_bytes = match fs::read(directory.join(REPORT)) {
        Ok(bytes) => bytes,
        Err(error) => return Some(format!("the staged report cannot be read: {error}")),
    };
    let report: Value = match serde_json::from_slice(&report_bytes) {
        Ok(value) => value,
        Err(error) => return Some(format!("the staged report is not valid JSON: {error}")),
    };
    if let Some(problem) = blender_adapter::run_manifest_problem(directory, REPORT, &report) {
        return Some(problem);
    }
    let verified = match crate::lod0_evidence::verify(
        &directory.join(crate::lod0_evidence::MASTER_ARTIFACT),
        &report,
    ) {
        Ok(verified) => verified,
        Err(error) => return Some(format!("LOD0 tier verification refused: {error}")),
    };
    if verified.tier != crate::lod0_evidence::REQUIRED_TIER {
        return Some(format!(
            "the publication's LOD0 tier is {} ({} triangles), and {} is required",
            verified.tier,
            verified.triangles,
            crate::lod0_evidence::REQUIRED_TIER
        ));
    }
    // The tier must belong to the artifact the manifest registers, not merely to
    // a file that happens to be named clean_master.glb.
    let staged_digest = {
        let manifest: Value =
            match serde_json::from_slice(&fs::read(directory.join(MANIFEST)).unwrap_or_default()) {
                Ok(value) => value,
                Err(_) => return Some("the staged manifest cannot be read".into()),
            };
        manifest["artifacts"].as_array().and_then(|rows| {
            rows.iter()
                .find(|row| row["role"].as_str() == Some("master"))
                .and_then(|row| row["sha256"].as_str())
                .map(|text| text.to_ascii_lowercase())
        })
    };
    if staged_digest.as_deref() != Some(verified.sha256.as_str()) {
        return Some("the LOD0 verdict does not belong to the manifest's master artifact".into());
    }
    None
}

fn staging_root(parent: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".nexora-stage-{}-{nanos}-{sequence}",
        std::process::id()
    ))
}

/// A verified copy of a publication. Dropping it removes the staging directory.
#[derive(Debug)]
pub struct StagedPublication {
    root: PathBuf,
}

impl StagedPublication {
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The staged master. These are the bytes that were verified.
    pub fn master(&self) -> PathBuf {
        self.root.join("clean_master.glb")
    }

    /// SHA-256 of the verified `run_manifest.json`, as staged.
    pub fn manifest_digest(&self) -> Option<String> {
        fs::read(self.root.join(MANIFEST))
            .ok()
            .map(|bytes| sha256_hex(&bytes))
    }

    /// The staged artifacts, re-read from the manifest that was verified.
    pub fn artifacts(&self) -> Option<Vec<(String, String, u64)>> {
        let manifest: Value =
            serde_json::from_slice(&fs::read(self.root.join(MANIFEST)).ok()?).ok()?;
        let rows = manifest["artifacts"].as_array()?;
        let mut out = Vec::new();
        for row in rows {
            out.push((
                row["path"].as_str()?.to_string(),
                row["sha256"].as_str()?.to_string(),
                row["bytes"].as_u64()?,
            ));
        }
        Some(out)
    }

    /// The digest recorded by the verified manifest for the master.
    pub fn master_digest(&self) -> Option<String> {
        let manifest: Value =
            serde_json::from_slice(&fs::read(self.root.join(MANIFEST)).ok()?).ok()?;
        manifest["artifacts"]
            .as_array()?
            .iter()
            .find(|row| row["role"].as_str() == Some("master"))
            .and_then(|row| row["sha256"].as_str())
            .map(str::to_string)
    }

    pub fn sha256_of(&self, path: &Path) -> Option<String> {
        fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
    }
}

impl Drop for StagedPublication {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// How a delivery proves the bytes it ships.
///
/// There is exactly one production variant. R-4q's `Unverified` escape is gone
/// from every non-test build: a caller cannot express "deliver these bytes
/// without evidence", so no adapter, IPC route, retry or direct internal call
/// can opt out by naming it. The test-only variant exists so the refusal itself
/// stays under test (see `r4r_escape_tests`), and it is refused unconditionally.
#[derive(Debug, Clone)]
pub enum DeliveryEvidence<'a> {
    /// The only production path: a publication directory whose staged copy is
    /// verified and then delivered.
    Publication(&'a Path),
    /// Tests only. Constructible only in a test build, and always refused.
    #[cfg(test)]
    Unverified(&'static str),
}

impl DeliveryEvidence<'_> {
    pub fn label(&self) -> String {
        match self {
            DeliveryEvidence::Publication(path) => {
                format!(
                    "{POLICY_VERSION} verified publication {} (LOD0 tier {} verified against the shipped bytes)",
                    path.display(),
                    crate::lod0_evidence::REQUIRED_TIER
                )
            }
            #[cfg(test)]
            DeliveryEvidence::Unverified(reason) => format!(
                "{POLICY_VERSION} unverified delivery ({reason}); no publication evidence was checked"
            ),
        }
    }
}

/// What a delivery is allowed to claim, as a separate decision from evidence
/// integrity, signer authenticity, approval and quality.
#[derive(Debug, Clone, Copy)]
pub enum DeliveryPolicy<'a> {
    /// Artifacts and evidence were verified; no signer was checked. This is the
    /// current production policy and the receipt says so explicitly.
    IntegrityVerified,
    /// Integrity plus an Ed25519 signature over an attestation that binds the
    /// staged manifest, verified against `trust_store`. A missing or unusable
    /// store, an unknown signer or a bad signature refuses the delivery.
    SignerAuthenticated {
        trust_store: &'a Path,
        attestation: &'a Path,
    },
}

impl DeliveryPolicy<'_> {
    pub fn label(&self) -> String {
        match self {
            DeliveryPolicy::IntegrityVerified => {
                format!("{POLICY_VERSION} integrity-verified; signer authenticity not established")
            }
            DeliveryPolicy::SignerAuthenticated { trust_store, .. } => format!(
                "{POLICY_VERSION} signer-authenticated via {}",
                trust_store.display()
            ),
        }
    }
}

/// Check that a signed payload describes exactly this staged publication.
///
/// The signature proves who wrote the payload; this proves the payload is about
/// the bytes in hand. Both are required, and neither substitutes for the other.
pub fn bind_payload(payload: &Value, staged: &StagedPublication) -> Result<(), String> {
    let manifest_digest = staged
        .manifest_digest()
        .ok_or_else(|| "the staged manifest cannot be read".to_string())?;
    let signed_manifest = (payload["publication"]["manifest"]["sha256"])
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    if signed_manifest != manifest_digest {
        return Err("the signed attestation names a different manifest".into());
    }
    let rows = staged
        .artifacts()
        .ok_or_else(|| "the staged manifest registers no artifacts".to_string())?;
    let signed_rows = payload["publication"]["artifacts"]
        .as_array()
        .ok_or_else(|| "the signed attestation lists no artifacts".to_string())?;
    for (name, digest, size) in &rows {
        let row = signed_rows
            .iter()
            .find(|row| row["name"].as_str() == Some(name.as_str()))
            .ok_or_else(|| format!("the signed attestation omits {name:?}"))?;
        if row["sha256"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref()
            != Some(digest.as_str())
            || row["bytes"].as_u64() != Some(*size)
        {
            return Err(format!("the signed attestation disagrees about {name:?}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        dir: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let glb = dir.path().join("clean_master.glb");
        fs::write(&glb, b"master-bytes").unwrap();
        for (name, role) in [
            ("vehicle_lod1.glb", "lod1"),
            ("vehicle_lod2.glb", "lod2"),
            ("clean_collider.glb", "collider"),
        ] {
            fs::write(dir.path().join(name), format!("{role}-bytes")).unwrap();
        }
        let report = serde_json::json!({
            "schema": {"producer_report": "nexora-producer-report/1.3.0"},
            "run": {"run_id": "r1"},
            "final_status": "READY_FOR_REVIEW",
            "exit": {"code": 0}
        });
        fs::write(
            dir.path().join(REPORT),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        write_manifest(dir.path(), "r1");
        Fixture { dir }
    }

    fn write_manifest(root: &Path, run_id: &str) {
        let mut rows = Vec::new();
        for (name, role) in [
            ("clean_master.glb", "master"),
            ("vehicle_lod1.glb", "lod1"),
            ("vehicle_lod2.glb", "lod2"),
            ("clean_collider.glb", "collider"),
        ] {
            let bytes = fs::read(root.join(name)).unwrap();
            rows.push(serde_json::json!({
                "path": name, "role": role, "required": true,
                "sha256": sha256_hex(&bytes), "bytes": bytes.len() as u64
            }));
        }
        let manifest = serde_json::json!({
            "schema": "nexora-run-manifest/1.0",
            "run": {"run_id": run_id},
            "report": {"path": REPORT, "run_id": run_id},
            "artifacts": rows
        });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(root.join(MANIFEST), &bytes).unwrap();
        let attestation = serde_json::json!({
            "schema": "nexora-run-attestation/1.0",
            "run_id": run_id,
            "manifest": {"path": MANIFEST, "sha256": sha256_hex(&bytes)}
        });
        fs::write(
            root.join(ATTESTATION),
            serde_json::to_vec(&attestation).unwrap(),
        )
        .unwrap();
    }

    fn staging() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn stages_and_accepts_a_valid_publication() {
        let fixture = fixture();
        let stage_root = staging();
        let staged = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap();
        assert_eq!(staged.master_digest().unwrap(), sha256_hex(b"master-bytes"));
        assert!(staged.master().is_file());
        assert_eq!(fs::read(staged.master()).unwrap(), b"master-bytes");
    }

    #[test]
    fn staging_directory_is_inside_the_caller_named_parent() {
        let fixture = fixture();
        let stage_root = staging();
        let staged = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap();
        assert!(staged.root().starts_with(stage_root.path()));
    }

    #[test]
    fn rejects_an_unregistered_deliverable() {
        let fixture = fixture();
        fs::write(fixture.dir.path().join("vehicle_lod3.glb"), b"extra").unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(error.contains("unregistered deliverable"), "{error}");
    }

    #[test]
    fn rejects_an_executable_by_product() {
        let fixture = fixture();
        fs::write(fixture.dir.path().join("payload.exe"), b"MZ").unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(error.contains("not a permitted"), "{error}");
    }

    #[test]
    fn rejects_a_missing_manifest() {
        let fixture = fixture();
        fs::remove_file(fixture.dir.path().join(MANIFEST)).unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(error.contains("no run_manifest.json"), "{error}");
    }

    #[test]
    fn rejects_a_traversing_artifact_name() {
        let fixture = fixture();
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(fixture.dir.path().join(MANIFEST)).unwrap()).unwrap();
        manifest["artifacts"][0]["path"] = Value::String("../clean_master.glb".into());
        fs::write(
            fixture.dir.path().join(MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(error.contains("plain file name"), "{error}");
    }

    #[test]
    fn rejects_a_duplicate_manifest_row() {
        let fixture = fixture();
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(fixture.dir.path().join(MANIFEST)).unwrap()).unwrap();
        let row = manifest["artifacts"][0].clone();
        manifest["artifacts"].as_array_mut().unwrap().push(row);
        fs::write(
            fixture.dir.path().join(MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(error.contains("more than once"), "{error}");
    }

    #[test]
    fn rejects_a_substituted_artifact() {
        let fixture = fixture();
        fs::write(fixture.dir.path().join("vehicle_lod1.glb"), b"tampered").unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(
            error.contains("does not match the manifest digest") || error.contains("wrong size"),
            "{error}"
        );
    }

    #[test]
    fn rejects_a_stale_producer_attestation() {
        let fixture = fixture();
        let mut attestation: Value =
            serde_json::from_slice(&fs::read(fixture.dir.path().join(ATTESTATION)).unwrap())
                .unwrap();
        attestation["manifest"]["sha256"] = Value::String("0".repeat(64));
        fs::write(
            fixture.dir.path().join(ATTESTATION),
            serde_json::to_vec(&attestation).unwrap(),
        )
        .unwrap();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap_err();
        assert!(error.contains("different manifest"), "{error}");
    }

    #[test]
    fn staged_bytes_survive_a_source_mutation() {
        let fixture = fixture();
        let stage_root = staging();
        let staged = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| None).unwrap();
        // The source changes after staging; the delivered bytes must not.
        fs::write(
            fixture.dir.path().join("clean_master.glb"),
            b"replaced-after-staging",
        )
        .unwrap();
        assert_eq!(fs::read(staged.master()).unwrap(), b"master-bytes");
        assert_eq!(staged.master_digest().unwrap(), sha256_hex(b"master-bytes"));
    }

    #[test]
    fn a_failed_verification_removes_the_staging_directory() {
        let fixture = fixture();
        let stage_root = staging();
        let error = stage_and_copy(fixture.dir.path(), stage_root.path(), |_| {
            Some("evidence rejected".into())
        })
        .unwrap_err();
        assert_eq!(error, "evidence rejected");
        let leftovers: Vec<_> = fs::read_dir(stage_root.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .collect();
        assert!(leftovers.is_empty(), "staging directory was not cleaned up");
    }

    #[test]
    fn the_verifier_sees_what_was_staged_not_the_source() {
        let fixture = fixture();
        let stage_root = staging();
        let mut seen = Vec::new();
        let staged = stage_and_copy(fixture.dir.path(), stage_root.path(), |dir| {
            seen.push(fs::read(dir.join("clean_master.glb")).unwrap());
            None
        })
        .unwrap();
        assert_eq!(seen, vec![b"master-bytes".to_vec()]);
        assert!(staged.root().is_dir());
    }

    #[test]
    fn policy_names_the_unverified_case_explicitly() {
        let label = DeliveryEvidence::Unverified("unit test").label();
        assert!(label.contains("unverified"), "{label}");
        assert!(label.contains(POLICY_VERSION), "{label}");
    }
}
