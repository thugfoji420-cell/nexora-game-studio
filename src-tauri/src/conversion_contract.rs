//! The shared, engine-independent converter contract.
//!
//! A conversion (GLB → FBX today, any other derived artifact later) is a
//! *derivation*: bytes in, one file out, published where the caller says. The
//! engine that does the work is the least trustworthy part of that sentence — it
//! is a child process with its own idea of paths, it can exit non-zero after
//! writing, and it can write somewhere other than where it was told. So the
//! contract here never lets the converter choose a name, a folder or a moment of
//! publication:
//!
//! 1. identities are resolved and compared **before** any work starts
//!    ([`convert_and_publish`]);
//! 2. the converter is handed an exclusive staging path it must write to;
//! 3. the staged artifact is validated (regular file, non-empty, inside staging,
//!    not a reparse point) and the source is re-identified;
//! 4. only then is anything moved into place, and an existing destination is
//!    preserved as a backup rather than deleted.
//!
//! Refusals are explicit [`ConversionRefusal`] values with stable codes: a
//! caller cannot mistake "I could not establish identity" for "the conversion
//! failed", and no refusal deletes user data or touches the source.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::engine_delivery::sha256_of;
use crate::publication_gate::file_identity;

/// What may already be at the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplacePolicy {
    /// The destination must not exist. The default: a conversion is an addition.
    Refuse,
    /// The destination is this delivery's own previous derived output and may be
    /// replaced. The old bytes are moved to a backup first, never deleted.
    ReplaceDerived,
}

/// Everything the contract needs to know, all of it explicit.
#[derive(Clone, Debug)]
pub struct ConversionSpec {
    /// The project root every path must stay inside.
    pub root: PathBuf,
    /// The verified input. Must be an existing regular file, not a link.
    pub source: PathBuf,
    /// Where the derived file belongs. Its parent must exist and be real.
    pub destination: PathBuf,
    /// The declared relationship to any existing destination.
    pub replace: ReplacePolicy,
}

/// What the converter is allowed to touch: the verified source, and one path.
#[derive(Clone, Debug)]
pub struct ConversionInput<'a> {
    pub source: &'a Path,
    pub staging: &'a Path,
}

/// The injected operation. A deterministic fake is a valid implementation; the
/// Blender child process is one too, through [`crate::asset_delivery`].
pub trait Converter {
    fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a published conversion carries whether its journal was finalised; report it instead of dropping it"]
pub struct PublishedConversion {
    pub destination: PathBuf,
    /// The verified source that was converted, exactly as the contract resolved it.
    /// Carried so a side-record can name its input without a second resolution.
    pub source: PathBuf,
    /// The digest the contract took of the source **before** conversion and
    /// re-checked after it. A receipt records this value rather than a new
    /// measurement, so it can never disagree with what was actually converted.
    pub source_digest: String,
    /// Where the previous destination bytes were preserved, when there were any.
    pub backup: Option<PathBuf>,
    pub bytes: u64,
    pub digest: String,
    /// Whether the transaction record was finalised durably before it was removed.
    ///
    /// `false` means the publication itself happened and was observed at its
    /// destination (see [`Self::verified`]), but the record of it could not be
    /// written. Nothing on disk is left ambiguous: the destination is authoritative,
    /// and no later recovery rolls the publication back.
    pub record_finalised: bool,
    /// Whether the artifact was re-observed **at its final destination** after the
    /// publication rename: a regular file, of the staged size, with the staged sha256.
    ///
    /// `false` means the publication happened but could not be proven. The bytes stay
    /// where they were published — a verification failure never rolls back or deletes
    /// them, and it never rolls back either — but nothing may vouch for them: no
    /// derivation receipt is recorded for an unverified artifact, and a caller must
    /// report the difference instead of claiming a verified publication. The staging
    /// digest is what the destination is *compared against* here, never the evidence
    /// that it matches.
    pub verified: bool,
    /// The journal transaction this publication recorded, for correlating a
    /// side-record (the derivation receipt) with the publication it describes.
    pub transaction: String,
    /// What happened to the publication's evidence, if any was requested.
    ///
    /// Evidence is a *side-record*: a failure here never means the publication
    /// failed, and never rolls published bytes back.
    pub evidence: EvidenceOutcome,
}

impl PublishedConversion {
    /// The record state, derived from [`Self::record_finalised`] so the two can never
    /// disagree.
    pub fn record(&self) -> PublicationRecord {
        if self.record_finalised {
            PublicationRecord::Finalised
        } else {
            PublicationRecord::Unconfirmed
        }
    }
}

/// What happened to a publication's side-record (the derivation receipt).
///
/// Separate from [`PublicationRecord`] on purpose: the publication and its evidence
/// are two different facts, and a receipt that could not be written must never be
/// reported as a conversion that could not be published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvidenceOutcome {
    /// No evidence was requested for this publication.
    NotApplicable,
    /// The record was published durably beside the destination.
    Recorded,
    /// The record could not be written; the publication itself is unaffected.
    NotRecorded(String),
}

impl EvidenceOutcome {
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::NotRecorded(reason) => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// Where a publication's durable side-record comes from.
///
/// The encoder is deliberately **not** given [`FsOps`], the [`Claim`], or the
/// [`Transaction`]: it can describe a record but cannot publish one, move a file,
/// or take part in recovery. The contract validates the path it returns and performs
/// the single durable write itself, at the one safe point in the publication.
pub trait PublicationEvidence {
    /// Called at most once, on the successful publication path, after the
    /// `published` journal record is durable and before the journal is removed.
    fn encode(&self, published: &PublishedConversion) -> Result<(PathBuf, String), String>;
}

impl std::fmt::Display for PublishedConversion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "published {} ({} bytes) to {}; {}",
            self.digest,
            self.bytes,
            self.destination.display(),
            self.record().summary()
        )?;
        if !self.verified {
            write!(
                formatter,
                "; UNVERIFIED: the published artifact was not observed as staged at its \
                 destination, so it is not vouched for"
            )?;
        }
        Ok(())
    }
}

/// How the publication's transaction journal ended.
///
/// Both variants describe a **complete** publication: the destination holds exactly
/// the artifact and the previous bytes are preserved. They differ only in whether the
/// final journal record reached disk — which is what a later recovery would have read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PublicationRecord {
    /// The journal recorded `published` durably before it was removed.
    Finalised,
    /// The journal's final record could not be written. The destination is
    /// authoritative and verified by digest, the published bytes are kept, and no
    /// later recovery rolls the publication back.
    Unconfirmed,
}

impl PublicationRecord {
    pub fn is_finalised(self) -> bool {
        matches!(self, Self::Finalised)
    }

    /// One line for logs and delivery notes that never hides the difference.
    pub fn summary(self) -> &'static str {
        match self {
            Self::Finalised => "publication journal finalised",
            Self::Unconfirmed => {
                "publication journal NOT finalised (destination verified by digest; nothing is \
                 rolled back)"
            }
        }
    }
}

/// A refusal with a stable code. `Display` renders `code: detail`, which is what
/// the delivery surfaces verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversionRefusal {
    pub code: &'static str,
    pub detail: String,
}

impl ConversionRefusal {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self { code, detail: detail.into() }
    }
}

impl std::fmt::Display for ConversionRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.detail)
    }
}

/// A file's identity: where it resolves to.
///
/// Handle-level identity (volume serial + file index) would be the stronger
/// answer, but it is unstable on this toolchain (`windows_by_handle`), so the
/// contract does not use it. What it has instead: canonical-path equality, and a
/// content-identity guard for an existing destination (see
/// [`convert_and_publish`]), which is what catches hard links — a link shares the
/// source's bytes, and a derived file never does.
#[derive(Clone, Debug)]
struct Identity {
    /// The publication target: a canonical parent joined with the *normalized*
    /// file name. Every namespace path (claim, allocation lock, journal, backups,
    /// staging) is derived from this, never from the raw input spelling.
    canonical: PathBuf,
    /// `normalize_for_compare(canonical)`: the authoritative identity key. Windows
    /// compares case-insensitively and ignores trailing dots and spaces, so two
    /// spellings of one file must produce one key.
    key: String,
}

impl Identity {
    fn new(canonical: PathBuf) -> Self {
        let key = normalize_for_compare(&canonical);
        Self { canonical, key }
    }

    fn same_file(&self, other: &Identity) -> bool {
        self.key == other.key
    }
}

/// Windows reserved device names. `CON`, `NUL`, `COM1` and their `NUL.fbx` forms
/// are not files: Win32 routes them to devices, so no path identity can be proven
/// for them and they are refused rather than normalized.
const RESERVED_DEVICE_NAMES: [&str; 24] = [
    "con", "prn", "aux", "nul", "conin$", "conout$", "com1", "com2", "com3", "com4", "com5",
    "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7",
    "lpt8", "lpt9",
];

/// `\\?\` and `\\.\` (and their forward-slash forms) reach the object manager
/// directly, so Win32 no longer trims trailing dots or spaces. A path in that
/// namespace means something different from the normal form of the same text, and
/// the contract refuses it instead of guessing which one the caller meant.
fn is_verbatim_namespace(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy();
    text.starts_with(r"\\?\") || text.starts_with(r"\\.\") || text.starts_with("//?/") || text.starts_with("//./")
}

/// `\\.\` names a device (`\\.\C:`, `\\.\NUL`), never a file, so nothing about it can
/// be proven and it is always refused. `\\?\`, by contrast, is the extended-length
/// spelling of an ordinary path — the form `fs::canonicalize` returns on Windows, and
/// therefore the form a receipt path derived from the canonical destination carries.
fn is_device_namespace(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy();
    text.starts_with(r"\\.\") || text.starts_with("//./")
}

/// The one normalized name every path in the contract's namespace derives from.
///
/// Windows strips trailing dots and spaces from a name before resolving it, so
/// `master.fbx`, `master.fbx.` and `master.fbx  ` are one file and must be one
/// identity. Names that name no file, cannot be written, or are device names are
/// refused rather than repaired. `what` names the thing being normalized, so a
/// refusal reads correctly for both a destination and a publication receipt.
fn normalized_file_name(path: &Path, what: &str) -> Result<String, ConversionRefusal> {
    let raw = path.file_name().ok_or_else(|| {
        ConversionRefusal::new(
            "unsupported_path",
            format!("{what} {} names a folder, not a file", path.display()),
        )
    })?;
    let text = raw.to_string_lossy().into_owned();
    if text == "." || text == ".." {
        return Err(ConversionRefusal::new(
            "unsupported_path",
            format!("{what} {} names a folder, not a file", path.display()),
        ));
    }
    let trimmed = text.trim_end_matches(['.', ' ']).to_string();
    if trimmed.is_empty() {
        return Err(ConversionRefusal::new(
            "unsupported_path",
            format!(
                "{what} {} names no file once Windows trims trailing dots and spaces",
                path.display()
            ),
        ));
    }
    if let Some(character) = trimmed.chars().find(|c| matches!(c, '\\' | '/' | ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
        return Err(ConversionRefusal::new(
            "unsupported_path",
            format!(
                "{what} {} contains {character:?}, which Windows does not allow in a file name",
                path.display()
            ),
        ));
    }
    let stem = trimmed.split('.').next().unwrap_or_default().to_lowercase();
    if RESERVED_DEVICE_NAMES.contains(&stem.as_str()) {
        return Err(ConversionRefusal::new(
            "unsupported_path",
            format!(
                "{what} {} is the reserved Windows device name {stem:?}",
                path.display()
            ),
        ));
    }
    Ok(trimmed)
}

/// Path equality that follows the platform's own rules: Windows compares case
/// insensitively and ignores trailing dots and spaces, so `A.FBX`, `a.fbx` and
/// `a.fbx.` name the same file and must never be treated as two destinations.
fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        normalize_for_compare(left) == normalize_for_compare(right)
    } else {
        left == right
    }
}

fn normalize_for_compare(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !cfg!(windows) {
        return text.into_owned();
    }
    text.split(['\\', '/'])
        .map(|component| component.trim_end_matches(['.', ' ']).to_lowercase())
        .collect::<Vec<_>>()
        .join("\\")
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// Resolve one path to an identity, refusing anything a caller could not reason
/// about later: a relative path, a missing file, a link or junction anywhere on
/// the way, or a component that does not resolve.
fn identify(path: &Path, what: &str) -> Result<Identity, ConversionRefusal> {
    if !path.is_absolute() {
        return Err(ConversionRefusal::new(
            "relative_path",
            format!("{what} {} is relative, so its identity depends on the working directory", path.display()),
        ));
    }
    refuse_reparse_ancestors(path, what)?;
    let canonical = fs::canonicalize(path).map_err(|error| {
        ConversionRefusal::new("unresolved_path", format!("{what} {} cannot be resolved: {error}", path.display()))
    })?;
    fs::metadata(&canonical).map_err(|error| {
        ConversionRefusal::new("unresolved_path", format!("{what} {} cannot be read: {error}", path.display()))
    })?;
    Ok(Identity::new(canonical))
}

/// A link or junction on the way to a path means the path a caller wrote is not
/// the path the bytes land in. Refused instead of followed.
fn refuse_reparse_ancestors(path: &Path, what: &str) -> Result<(), ConversionRefusal> {
    let mut current = Some(path);
    while let Some(candidate) = current {
        if let Ok(metadata) = fs::symlink_metadata(candidate) {
            if is_reparse_point(&metadata) {
                return Err(ConversionRefusal::new(
                    "reparse_point",
                    format!("{what} {} passes through the link or junction {}", path.display(), candidate.display()),
                ));
            }
        }
        current = candidate.parent();
    }
    Ok(())
}

/// Resolve an **untrusted** path to the ordinary file it names, inside a trusted
/// `root`, using the contract's own identity rules.
///
/// This is the read-side counterpart of [`identify`]: the same refusals (non-absolute
/// spellings, missing paths, links and junctions anywhere on the way, the `\\.\`
/// device namespace) plus two the read side adds — the resolved path must stay inside
/// the caller's root, and it must be a regular file rather than a folder.
///
/// Nothing is created, opened, repaired or removed, so it is safe to call on untrusted
/// input (a publication receipt's `source` field): it either names a file this `root`
/// really contains, or it names nothing usable. `\..` components, alternate separators,
/// case variants and the `\\?\` extended-length spelling are resolved by
/// `fs::canonicalize`, exactly as everywhere else in this module, so one file has one
/// identity however it is written.
pub(crate) fn resolve_file_inside(path: &Path, root: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() || is_device_namespace(path) {
        return None;
    }
    if !path.is_absolute() {
        return None;
    }
    let root = identify(root, "the trusted root").ok()?;
    let file = identify(path, "the referenced file").ok()?;
    // Component-wise, on canonical paths: `\proj` does not contain `\proj-2`, and a
    // path that resolved out of the root (through `..` or a link) is not inside it.
    if !file.canonical.starts_with(&root.canonical) {
        return None;
    }
    let metadata = fs::symlink_metadata(&file.canonical).ok()?;
    if is_reparse_point(&metadata) || !metadata.is_file() {
        return None;
    }
    Some(file.canonical)
}

fn destination_identity(spec: &ConversionSpec) -> Result<Identity, ConversionRefusal> {
    if !spec.destination.is_absolute() {
        return Err(ConversionRefusal::new(
            "relative_path",
            format!("destination {} is relative, so its identity depends on the working directory",
                    spec.destination.display()),
        ));
    }
    if is_verbatim_namespace(&spec.destination) {
        return Err(ConversionRefusal::new(
            "unsupported_path",
            format!(
                "the destination {} uses the verbatim or device namespace, where Windows does not \
                 apply the normalisation this contract's identity relies on",
                spec.destination.display()
            ),
        ));
    }
    let parent = spec.destination.parent().ok_or_else(|| {
        ConversionRefusal::new("unresolved_path", "the destination has no parent folder")
    })?;
    refuse_reparse_ancestors(parent, "the destination folder")?;
    let parent = fs::canonicalize(parent).map_err(|error| {
        ConversionRefusal::new(
            "destination_parent_missing",
            format!("the destination folder {} does not exist yet or cannot be resolved: {error}", parent.display()),
        )
    })?;
    let name = normalized_file_name(&spec.destination, "the destination")?;
    let canonical = parent.join(&name);
    // Normalisation is a name operation, never a redirect: the result must still be
    // a direct child of the verified parent. Anything else would publish elsewhere.
    if canonical.parent() != Some(parent.as_path()) {
        return Err(ConversionRefusal::new(
            "unresolved_path",
            format!(
                "normalising the destination {} moved it out of its verified folder {}",
                spec.destination.display(),
                parent.display()
            ),
        ));
    }
    Ok(Identity::new(canonical))
}

/// The root check. A destination outside the project is refused whether or not it
/// exists, and the comparison is canonical, so `..` and case cannot escape.
fn inside_root(spec: &ConversionSpec, destination: &Identity) -> Result<(), ConversionRefusal> {
    let root = fs::canonicalize(&spec.root).map_err(|error| {
        ConversionRefusal::new("unresolved_path", format!("the project root cannot be resolved: {error}"))
    })?;
    // Compared through the same identity key, so case and trailing dots cannot be
    // used to make an escape look like it is inside the root (or the reverse).
    let mut prefix = normalize_for_compare(&root);
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    // Both checks are required. The canonical prefix alone would let a
    // case-sensitive folder tree hide an escape; the identity key alone would let
    // the case folding itself manufacture one. Disagreement between them refuses.
    if !destination.canonical.starts_with(&root) || !destination.key.starts_with(&prefix) {
        return Err(ConversionRefusal::new(
            "outside_root",
            format!("the destination {} resolves outside the project root", destination.canonical.display()),
        ));
    }
    Ok(())
}

/// How many preserved generations a destination may accumulate before the
/// contract refuses to add another. Hitting this is a signal that a project is
/// being converted over and over, not a reason to destroy the oldest backup.
const MAX_BACKUP_ATTEMPTS: usize = 64;

/// How many exclusive temporary names a single side-record write may walk past
/// before it gives up. A bounded retry, never a spin: an occupied name is someone
/// else's file, and a directory full of them is a reason to report a failure rather
/// than to keep creating names.
const EVIDENCE_TEMP_ATTEMPTS: usize = 8;

/// The filesystem operations the backup and publication steps depend on.
///
/// Injected so the failure paths (a restore that fails, a reservation that cannot
/// be removed) are testable without relying on host permissions or on a race the
/// test cannot stage.
pub trait FsOps {
    /// Create `candidate` exclusively. `AlreadyExists` means it is occupied.
    fn reserve(&self, candidate: &Path) -> std::io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()>;
    fn remove(&self, path: &Path) -> std::io::Result<()>;
    /// True when `path` is demonstrably a directory (so a failed reservation on it
    /// means "occupied", not "forbidden").
    fn is_dir(&self, path: &Path) -> bool;
    /// True when anything (file, directory, symlink) occupies `path`.
    fn exists(&self, path: &Path) -> bool;
    /// The generation journal's text, or `None` when it does not exist yet.
    fn read_state(&self, path: &Path) -> std::io::Result<Option<String>>;
    /// Replace the journal's contents durably.
    fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()>;
    /// Publish `source` at `link` **only if `link` does not exist**, atomically.
    ///
    /// This is how a fully written record appears under a lock name: one exclusive
    /// filesystem operation creates the name, so a reader never sees a partial
    /// record and two processes cannot both create it. It needs no capability beyond
    /// rename support — see [`exclusive_rename`].
    fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()>;
    /// Move `from` to `to` **only if `to` is absent**, without touching anything at
    /// `to`. Recovery restores a previous destination with this, so a file that
    /// appeared while the transaction was in flight is never replaced.
    fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()>;
    /// Re-observe a file this contract has just put in place: whether it is a regular
    /// file, how large it is, and its sha256.
    ///
    /// The default reads the real filesystem through the same metadata and hashing
    /// the rest of the contract uses; an injected filesystem overrides it so a
    /// *verification* failure is deterministic without depending on host permissions.
    /// The contract still decides, from what is returned, whether the publication is
    /// verified.
    fn observe_artifact(&self, path: &Path) -> std::io::Result<ObservedArtifact> {
        let metadata = fs::symlink_metadata(path)?;
        if is_reparse_point(&metadata) || !metadata.is_file() {
            return Ok(ObservedArtifact { regular: false, len: metadata.len(), digest: None });
        }
        let digest = sha256_of(path).ok_or_else(|| {
            std::io::Error::new(ErrorKind::InvalidData, "the file could not be hashed")
        })?;
        Ok(ObservedArtifact { regular: true, len: metadata.len(), digest: Some(digest) })
    }

    /// Publish a completed side-record (a publication receipt) at `final_path`.
    ///
    /// The text is written to a fresh sibling this call created **exclusively**,
    /// flushed to disk, and only then placed at `final_path` in one atomic step.
    /// Two properties matter and are both load-bearing: a temporary this call did
    /// not create is never removed, and a reader sees the previous record or the new
    /// one, never a partial file.
    fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()>;
}

/// What a published file actually is, as observed **at the destination** after the
/// publication rename.
///
/// Deliberately not a digest of the staging file: the staging digest is the
/// expectation the destination is checked against, and this is the measurement it is
/// checked with.
pub struct ObservedArtifact {
    /// True only for a regular file that is not a link or junction.
    pub regular: bool,
    /// The size on disk, whatever the path turned out to hold.
    pub len: u64,
    /// The sha256 of the bytes at the path, or `None` when there was no file there to
    /// read.
    pub digest: Option<String>,
}

pub struct RealFs;

impl FsOps for RealFs {
    fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
        OpenOptions::new().write(true).create_new(true).open(candidate).map(|_| ())
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> std::io::Result<()> {
        fs::remove_file(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).map(|metadata| metadata.is_dir()).unwrap_or(false)
    }

    fn exists(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// One exclusive rename ([`exclusive_rename`]). On non-Windows targets `link(2)`
    /// is the equivalent — atomic and mutually exclusive — where `rename` would
    /// replace an existing claim.
    fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            exclusive_rename(source, link)
        }
        #[cfg(not(windows))]
        {
            fs::hard_link(source, link)
        }
    }

    fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            exclusive_rename(from, to)
        }
        #[cfg(not(windows))]
        {
            // `link` then `unlink` is the POSIX no-replace move: the target name is
            // created exclusively first, and only then is the source dropped.
            fs::hard_link(from, to)?;
            fs::remove_file(from)
        }
    }

    fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
        let unique = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = path.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
        let temp = path.with_file_name(format!("{name}.tmp-{}-{unique}", std::process::id()));
        {
            let mut file = OpenOptions::new().create(true).truncate(true).write(true).open(&temp)?;
            std::io::Write::write_all(&mut file, value.as_bytes())?;
            file.sync_all()?;
        }
        match replace_durably(&temp, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temp);
                Err(error)
            }
        }
    }

    /// Exclusive temporary, complete write, sync, then one atomic replacement.
    ///
    /// Uses `create_new` (never `truncate`) so an existing name is a collision this
    /// call walks past, not a file it silently reuses. The retry is bounded, and the
    /// only name ever removed is the exact temporary this attempt created.
    fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
        let parent = final_path.parent().ok_or_else(|| {
            std::io::Error::new(ErrorKind::InvalidInput, "the evidence path has no parent folder")
        })?;
        let name = final_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut collisions = 0usize;
        loop {
            let unique = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
            let temp = parent.join(format!("{name}.tmp-{}-{unique}", std::process::id()));
            let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => file,
                Err(error)
                    if error.kind() == ErrorKind::AlreadyExists
                        && collisions < EVIDENCE_TEMP_ATTEMPTS =>
                {
                    collisions += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let written = (|| -> std::io::Result<()> {
                std::io::Write::write_all(&mut file, text.as_bytes())?;
                file.sync_all()
            })();
            drop(file);
            if let Err(error) = written {
                let _ = fs::remove_file(&temp);
                return Err(error);
            }
            return match replace_durably(&temp, final_path) {
                Ok(()) => Ok(()),
                Err(error) => {
                    let _ = fs::remove_file(&temp);
                    Err(error)
                }
            };
        }
    }
}

/// Publish `source` at `link` **only if `link` is absent**, atomically.
///
/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` is a single directory
/// operation: it either creates the name around the already complete record, or
/// fails because the name is taken — exactly one of any number of racers wins.
/// `std::fs::rename` cannot be used for this, because it always passes the replace
/// flag. `MOVEFILE_WRITE_THROUGH` commits the rename before returning, so the name
/// cannot outlive a power loss without its contents.
///
/// A hard link would give the same exclusivity, but only on a volume that supports
/// them: `CreateHardLinkW` refuses FAT32, exFAT and some network volumes with an
/// error that is not "already exists", which would turn every claim on such a volume
/// into `claim_failed`. A rename needs nothing a lock name can live without.
#[cfg(windows)]
fn exclusive_rename(source: &Path, link: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::errhandlingapi::GetLastError;
    use winapi::um::winbase::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    // Win32 error numbers, spelled here because this crate does not enable the
    // `winerror` module of `winapi`.
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_SHARING_VIOLATION: u32 = 32;
    const ERROR_FILE_EXISTS: u32 = 80;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }
    let (from, to) = (wide(source), wide(link));
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
        return Ok(());
    }
    let code = unsafe { GetLastError() };
    // Only an occupied name means "another owner is here, keep the claim". A denial
    // with nothing at the name is a permission failure and must stay `claim_failed`;
    // a name that cannot be replaced at all (a directory, or a read-only occupant)
    // is occupied.
    let occupied = match code {
        ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => true,
        // "In use" and "denied" can only be an occupied name here: the source is a
        // closed file this process just wrote, so they describe the target. Only an
        // occupant turns them into a held claim; with nothing at the name they stay
        // permission failures.
        ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED => fs::symlink_metadata(link).is_ok(),
        _ => false,
    };
    if occupied {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("{} is already occupied (Win32 error {code})", link.display()),
        ));
    }
    Err(std::io::Error::from_raw_os_error(code as i32))
}

/// Replace `target` with `source` in one durable step.
///
/// `MOVEFILE_REPLACE_EXISTING` makes the replacement atomic (a reader sees the old
/// record or the new one) and `MOVEFILE_WRITE_THROUGH` commits it to disk before
/// this returns, so a journal update that authorises a mutation is on disk before
/// that mutation is attempted.
#[cfg(windows)]
fn replace_durably(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::winbase::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }
    let (from, to) = (wide(source), wide(target));
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } != 0 {
        return Ok(());
    }
    let code = unsafe { winapi::um::errhandlingapi::GetLastError() };
    Err(std::io::Error::from_raw_os_error(code as i32))
}

    #[cfg(not(windows))]
    fn replace_durably(source: &Path, target: &Path) -> std::io::Result<()> {
        fs::rename(source, target)
    }

    // --- publication evidence (side-record) tests ---------------------------

    #[cfg(test)]
    mod evidence_tests {
        use super::*;
        use std::cell::RefCell;

        struct Sandbox {
            root: PathBuf,
        }

        impl Sandbox {
            fn new(name: &str) -> Self {
                let root = std::env::temp_dir().join(format!(
                    "nexora-evidence-{name}-{}-{}",
                    std::process::id(),
                    STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                let _ = fs::remove_dir_all(&root);
                fs::create_dir_all(root.join("project").join("out")).expect("sandbox");
                Self { root }
            }

            fn project(&self) -> PathBuf {
                self.root.join("project")
            }

            fn source(&self) -> PathBuf {
                let path = self.project().join("master.glb");
                fs::write(&path, b"glb-bytes").expect("source");
                path
            }

            fn destination(&self) -> PathBuf {
                self.project().join("out").join("master.fbx")
            }

            fn receipt(&self) -> PathBuf {
                self.destination().with_file_name("master.fbx.derivation")
            }

            fn spec(&self, source: PathBuf) -> ConversionSpec {
                ConversionSpec {
                    root: self.project(),
                    source,
                    destination: self.destination(),
                    replace: ReplacePolicy::ReplaceDerived,
                }
            }
        }

        impl Drop for Sandbox {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        struct FakeConverter;

        impl Converter for FakeConverter {
            fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String> {
                fs::write(input.staging, b"fbx-derived").map_err(|error| error.to_string())
            }
        }

        /// Encodes fixed text and records the journal state observed at encode time,
        /// which is how the ordering guarantee is asserted rather than assumed.
        struct ObservingEvidence {
            text: String,
            observed: RefCell<Vec<String>>,
            fail: bool,
            path: Option<PathBuf>,
        }

        impl ObservingEvidence {
            fn new(text: &str) -> Self {
                Self {
                    text: text.to_string(),
                    observed: RefCell::new(Vec::new()),
                    fail: false,
                    path: None,
                }
            }

            fn failing() -> Self {
                Self { fail: true, ..Self::new("unused") }
            }

            fn at(path: PathBuf) -> Self {
                Self { path: Some(path), ..Self::new("unused") }
            }

            fn at_with(path: PathBuf, text: &str) -> Self {
                Self { path: Some(path), ..Self::new(text) }
            }
        }

        impl PublicationEvidence for ObservingEvidence {
            fn encode(
                &self,
                published: &PublishedConversion,
            ) -> Result<(PathBuf, String), String> {
                let observed = fs::read_to_string(transaction_journal_path(&published.destination))
                    .ok()
                    .and_then(|text| Transaction::parse(&text).ok())
                    .map(|record| record.state.as_str().to_string())
                    .unwrap_or_else(|| "absent".to_string());
                self.observed.borrow_mut().push(observed);
                if self.fail {
                    return Err("scripted evidence failure".into());
                }
                let path = self.path.clone().unwrap_or_else(|| {
                    let name = published
                        .destination
                        .file_name()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    published.destination.with_file_name(format!("{name}.derivation"))
                });
                Ok((path, self.text.clone()))
            }
        }

        /// Writes text that mirrors the publication's own record, so an unconfirmed
        /// publication cannot be recorded as anything else.
        struct RecordEvidence;

        impl PublicationEvidence for RecordEvidence {
            fn encode(
                &self,
                published: &PublishedConversion,
            ) -> Result<(PathBuf, String), String> {
                let record = match published.record() {
                    PublicationRecord::Finalised => "finalised",
                    PublicationRecord::Unconfirmed => "unconfirmed",
                };
                let name = published
                    .destination
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok((
                    published.destination.with_file_name(format!("{name}.derivation")),
                    format!("record={record}\n"),
                ))
            }
        }

        /// Real filesystem with only the evidence write refused, so the publication's
        /// own success is proven independent of it.
        struct EvidenceWriteFails;

        impl FsOps for EvidenceWriteFails {
            fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
                RealFs.reserve(candidate)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.rename(from, to)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                RealFs.remove(path)
            }
            fn is_dir(&self, path: &Path) -> bool {
                RealFs.is_dir(path)
            }
            fn exists(&self, path: &Path) -> bool {
                RealFs.exists(path)
            }
            fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
                RealFs.read_state(path)
            }
            fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
                RealFs.write_state(path, value)
            }
            fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
                RealFs.publish_exclusive(source, link)
            }
            fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.relocate(from, to)
            }
            fn publish_evidence(&self, _final_path: &Path, _text: &str) -> std::io::Result<()> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted evidence write failure",
                ))
            }
        }

        /// Real filesystem whose `published` journal record cannot be written, which is
        /// the only way to reach an unconfirmed publication without a crash.
        struct PublishedRecordFails;

        impl FsOps for PublishedRecordFails {
            fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
                RealFs.reserve(candidate)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.rename(from, to)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                RealFs.remove(path)
            }
            fn is_dir(&self, path: &Path) -> bool {
                RealFs.is_dir(path)
            }
            fn exists(&self, path: &Path) -> bool {
                RealFs.exists(path)
            }
            fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
                RealFs.read_state(path)
            }
            fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
                if value.contains("state=published") {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "scripted published-record failure",
                    ));
                }
                RealFs.write_state(path, value)
            }
            fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
                RealFs.publish_exclusive(source, link)
            }
            fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.relocate(from, to)
            }
            fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
                RealFs.publish_evidence(final_path, text)
            }
        }

        fn prepared_journal(destination: &Path) {
            let name = destination
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            let staging = destination.with_file_name(format!(".{name}.conversion-1-1.tmp"));
            let record = Transaction {
                transaction: transaction_id(),
                operation: "convert".to_string(),
                owner: "nonce".to_string(),
                pid: std::process::id(),
                created: 0,
                source: destination
                    .with_file_name("master.glb")
                    .to_string_lossy()
                    .into_owned(),
                source_digest: "a".repeat(64),
                staging: staging.to_string_lossy().into_owned(),
                artifact_digest: "b".repeat(64),
                destination: destination.to_string_lossy().into_owned(),
                destination_digest: Some("c".repeat(64)),
                backup: None,
                generation: None,
                state: TxState::Prepared,
            };
            fs::write(transaction_journal_path(destination), record.encode()).expect("journal");
        }

        fn recovery_outcome(destination: &Path, with_receipt: bool) -> String {
            prepared_journal(destination);
            if with_receipt {
                let name = destination
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                fs::write(
                    destination.with_file_name(format!("{name}.derivation")),
                    "nexora-fbx-derivation/1\nrecord=finalised\n",
                )
                .expect("receipt");
            }
            let claim = Claim::take(&RealFs, destination).expect("claim");
            match recover_transaction(&RealFs, destination, &claim) {
                Ok(action) => format!("ok:{action:?}"),
                Err(refusal) => format!("{}: {}", refusal.code, refusal.detail),
            }
        }

        #[test]
        fn the_receipt_is_written_only_after_the_published_record_is_durable() {
            let sandbox = Sandbox::new("ordering");
            let evidence = ObservingEvidence::new("receipt-text\n");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&evidence),
            )
            .expect("published");

            assert_eq!(
                evidence.observed.borrow().first().map(String::as_str),
                Some("published"),
                "the encoder must observe exactly the durable published state"
            );
            assert_eq!(evidence.observed.borrow().len(), 1, "encoded exactly once");
            assert_eq!(published.evidence, EvidenceOutcome::Recorded);
            assert_eq!(fs::read(sandbox.receipt()).unwrap(), b"receipt-text\n");
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
            assert!(
                !transaction_journal_path(&sandbox.destination()).exists(),
                "the journal is removed after the receipt is written"
            );
            assert!(published.record().is_finalised());
        }

        #[test]
        fn a_receipt_write_failure_leaves_the_publication_published() {
            let sandbox = Sandbox::new("write-fails");
            fs::write(sandbox.destination(), b"previous-bytes").expect("previous");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &EvidenceWriteFails,
                Some(&ObservingEvidence::new("unused")),
            )
            .expect("a receipt failure is not a conversion failure");

            assert!(
                matches!(published.evidence, EvidenceOutcome::NotRecorded(_)),
                "the failure is reported explicitly, not swallowed"
            );
            assert!(published.record().is_finalised());
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
            assert!(!sandbox.receipt().exists());
            let backup = sandbox.destination().with_file_name("master.fbx.bak");
            assert_eq!(
                fs::read(&backup).unwrap(),
                b"previous-bytes",
                "the previous destination stays preserved, never rolled back"
            );
        }

        #[test]
        fn an_encoder_failure_is_reported_and_never_rolls_back() {
            let sandbox = Sandbox::new("encode-fails");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::failing()),
            )
            .expect("published");
            assert_eq!(
                published.evidence,
                EvidenceOutcome::NotRecorded("scripted evidence failure".into())
            );
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
            assert!(!sandbox.receipt().exists());
        }

        /// Real filesystem whose journal removal fails, which is the observable
        /// state a crash between the receipt and the journal removal leaves behind.
        struct JournalRemoveFails;

        impl FsOps for JournalRemoveFails {
            fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
                RealFs.reserve(candidate)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.rename(from, to)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                let is_journal = path
                    .file_name()
                    .map(|name| name.to_string_lossy().ends_with(".conversion.journal"))
                    .unwrap_or(false);
                if is_journal {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "scripted journal removal failure",
                    ));
                }
                RealFs.remove(path)
            }
            fn is_dir(&self, path: &Path) -> bool {
                RealFs.is_dir(path)
            }
            fn exists(&self, path: &Path) -> bool {
                RealFs.exists(path)
            }
            fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
                RealFs.read_state(path)
            }
            fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
                RealFs.write_state(path, value)
            }
            fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
                RealFs.publish_exclusive(source, link)
            }
            fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.relocate(from, to)
            }
            fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
                RealFs.publish_evidence(final_path, text)
            }
        }

        #[test]
        fn a_receipt_survives_the_journal_not_being_removed() {
            let sandbox = Sandbox::new("journal-left");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &JournalRemoveFails,
                Some(&ObservingEvidence::new("receipt\n")),
            )
            .expect("published");

            assert_eq!(published.evidence, EvidenceOutcome::Recorded);
            assert!(published.record().is_finalised());
            assert_eq!(fs::read(sandbox.receipt()).unwrap(), b"receipt\n");
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
            assert!(
                transaction_journal_path(&sandbox.destination()).exists(),
                "the crash-equivalent state: the receipt and twin stand, the journal remains"
            );
        }

        #[test]
        fn evidence_may_not_enter_the_conversion_namespace() {
            for suffix in [".bak", ".bak.1", ".conversion.journal", ".conversion-1-1.tmp"] {
                let sandbox = Sandbox::new("namespace");
                let path = sandbox.destination().with_file_name(format!("master.fbx{suffix}"));
                let published = convert_and_publish_recording(
                    &sandbox.spec(sandbox.source()),
                    &FakeConverter,
                    &RealFs,
                    Some(&ObservingEvidence::at(path.clone())),
                )
                .expect("published");
                let detail = published.evidence.detail().unwrap_or_default().to_string();
                assert!(
                    detail.contains("namespace"),
                    "{suffix} must be refused as contract-owned: {detail}"
                );
                assert!(!path.exists());
                assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
            }
        }

        #[test]
        fn evidence_must_be_a_sibling_derivative_of_the_destination() {
            let sandbox = Sandbox::new("sibling");
            // The destination's parent is what the contract canonicalises, so a
            // sibling has to be built from the same resolved folder.
            let out = fs::canonicalize(sandbox.project().join("out")).expect("out folder");
            for (path, expected) in [
                (sandbox.project().join("elsewhere.derivation"), "not beside"),
                (out.join("other.derivation"), "not a derivative"),
            ] {
                let published = convert_and_publish_recording(
                    &sandbox.spec(sandbox.source()),
                    &FakeConverter,
                    &RealFs,
                    Some(&ObservingEvidence::at(path.clone())),
                )
                .expect("published");
                let detail = published.evidence.detail().unwrap_or_default().to_string();
                assert!(detail.contains(expected), "{detail}");
                assert!(!path.exists());
            }
        }

        #[test]
        fn a_finalised_publication_records_finalised() {
            let sandbox = Sandbox::new("finalised");
            convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&RecordEvidence),
            )
            .expect("published");
            assert_eq!(fs::read_to_string(sandbox.receipt()).unwrap(), "record=finalised\n");
        }

        #[test]
        fn an_unconfirmed_publication_records_unconfirmed_and_stays_unconfirmed() {
            let sandbox = Sandbox::new("unconfirmed");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &PublishedRecordFails,
                Some(&RecordEvidence),
            )
            .expect("the publication itself succeeded");

            assert!(!published.record_finalised);
            assert_eq!(published.record(), PublicationRecord::Unconfirmed);
            assert_eq!(fs::read_to_string(sandbox.receipt()).unwrap(), "record=unconfirmed\n");
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
        }

        #[test]
        fn a_receipt_cannot_change_a_journal_recovery_decision() {
            let sandbox = Sandbox::new("recovery");
            let destination = sandbox.destination();
            fs::write(&destination, b"current-bytes").expect("destination");

            let without = recovery_outcome(&destination, false);
            let with = recovery_outcome(&destination, true);

            assert!(
                without.starts_with("recovery_required"),
                "the unprepared journal is unsettled: {without}"
            );
            assert_eq!(
                without, with,
                "recovery must read the journal, never the receipt beside it"
            );
            assert_eq!(fs::read(&destination).unwrap(), b"current-bytes");
        }

        #[test]
        fn a_foreign_temporary_is_walked_past_and_never_deleted() {
            let sandbox = Sandbox::new("temp-collision");
            let final_path = sandbox.receipt();
            fs::create_dir_all(final_path.parent().unwrap()).expect("parent");
            // Occupying the counter this call is about to use makes the first
            // `create_new` collide. If another test advances the counter first the
            // call simply succeeds without a collision; either way nothing foreign
            // may be removed.
            let next = STAGING_COUNTER.load(Ordering::Relaxed);
            let foreign = final_path.with_file_name(format!(
                "master.fbx.derivation.tmp-{}-{next}",
                std::process::id()
            ));
            fs::write(&foreign, b"someone-else").expect("foreign");

            RealFs.publish_evidence(&final_path, "receipt\n").expect("evidence");

            assert_eq!(fs::read_to_string(&final_path).unwrap(), "receipt\n");
            assert_eq!(
                fs::read(&foreign).unwrap(),
                b"someone-else",
                "a temporary this call did not create is never removed or reused"
            );
        }

        #[test]
        fn a_receipt_replacement_leaves_no_temporary_behind() {
            let sandbox = Sandbox::new("temp-cleanup");
            let final_path = sandbox.receipt();
            fs::create_dir_all(final_path.parent().unwrap()).expect("parent");
            fs::write(&final_path, "previous-record\n").expect("previous");

            RealFs.publish_evidence(&final_path, "new-record\n").expect("evidence");

            assert_eq!(fs::read_to_string(&final_path).unwrap(), "new-record\n");
            let leftovers: Vec<String> = fs::read_dir(final_path.parent().unwrap())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".tmp-"))
                .collect();
            assert!(leftovers.is_empty(), "temporaries left behind: {leftovers:?}");
        }

        #[test]
        fn evidence_is_not_requested_by_default() {
            let sandbox = Sandbox::new("no-evidence");
            let published = convert_and_publish_with(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
            )
            .expect("published");
            assert_eq!(published.evidence, EvidenceOutcome::NotApplicable);
            assert!(!sandbox.receipt().exists());
        }

        #[test]
        fn the_publication_carries_the_source_it_converted() {
            let sandbox = Sandbox::new("source");
            let source = sandbox.source();
            let published = convert_and_publish_with(
                &sandbox.spec(source.clone()),
                &FakeConverter,
                &RealFs,
            )
            .expect("published");
            assert_eq!(published.source, fs::canonicalize(&source).unwrap());
            assert_eq!(published.source_digest, sha256_of(&published.source).unwrap());
            assert!(!published.transaction.is_empty());
        }

        // --- a receipt may never alias a file the publication depends on (M1) ---

        #[test]
        fn a_receipt_may_not_be_the_source_it_converted() {
            let sandbox = Sandbox::new("receipt-is-source");
            // The finding's shape: the master carries the name the twin's receipt would
            // use, so the receipt path and the source are the same file.
            let source = sandbox.project().join("out").join("master.fbx.derivation");
            fs::write(&source, b"glb-source-bytes").expect("source");

            let published = convert_and_publish_recording(
                &sandbox.spec(source.clone()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::new("receipt\n")),
            )
            .expect("the publication itself succeeded");

            let detail = published.evidence.detail().unwrap_or_default().to_string();
            assert!(detail.contains("is the source"), "{detail}");
            assert_eq!(
                fs::read(&source).unwrap(),
                b"glb-source-bytes",
                "a refused receipt never overwrites the source"
            );
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
        }

        #[test]
        fn a_receipt_may_not_be_the_preserved_backup() {
            let sandbox = Sandbox::new("receipt-is-backup");
            fs::write(sandbox.destination(), b"previous-bytes").expect("previous");
            // On Windows `master.fbx.BAK` *is* the backup, and the name rule cannot see
            // it (the suffix is not `.bak`): only the identity comparison can refuse it.
            #[cfg(windows)]
            let path = sandbox.destination().with_file_name("master.fbx.BAK");
            #[cfg(not(windows))]
            let path = sandbox.destination().with_file_name("master.fbx.bak");

            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::at(path.clone())),
            )
            .expect("the publication itself succeeded");

            let detail = published.evidence.detail().unwrap_or_default().to_string();
            assert!(
                detail.contains("backup") || detail.contains("namespace"),
                "{detail}"
            );
            let backup = published.backup.clone().expect("a backup is kept");
            assert_eq!(
                fs::read(&backup).unwrap(),
                b"previous-bytes",
                "the preserved bytes are never replaced by a receipt"
            );
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
        }

        #[test]
        fn a_receipt_that_is_a_hard_link_to_the_source_is_refused() {
            let sandbox = Sandbox::new("receipt-hard-link");
            let source = sandbox.source();
            let link = sandbox.receipt();
            fs::create_dir_all(link.parent().unwrap()).expect("parent");
            if let Err(error) = fs::hard_link(&source, &link) {
                eprintln!("skipped: this host refuses to create a hard link: {error}");
                return;
            }

            let published = convert_and_publish_recording(
                &sandbox.spec(source.clone()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::new("receipt\n")),
            )
            .expect("the publication itself succeeded");

            let detail = published.evidence.detail().unwrap_or_default().to_string();
            assert!(detail.contains("same physical file"), "{detail}");
            assert_eq!(fs::read(&source).unwrap(), b"glb-bytes");
            assert_eq!(
                fs::read(&link).unwrap(),
                b"glb-bytes",
                "the link name still holds the source's bytes"
            );
        }

        #[test]
        fn a_receipt_that_is_a_link_or_junction_is_refused() {
            let sandbox = Sandbox::new("receipt-reparse");
            let source = sandbox.source();
            let link = sandbox.receipt();
            fs::create_dir_all(link.parent().unwrap()).expect("parent");
            #[cfg(windows)]
            let created = std::os::windows::fs::symlink_file(&source, &link).is_ok();
            #[cfg(unix)]
            let created = std::os::unix::fs::symlink(&source, &link).is_ok();
            #[cfg(not(any(windows, unix)))]
            let created = false;
            if !created {
                eprintln!("skipped: this host does not permit creating a file symbolic link");
                return;
            }

            let published = convert_and_publish_recording(
                &sandbox.spec(source.clone()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::new("receipt\n")),
            )
            .expect("the publication itself succeeded");

            let detail = published.evidence.detail().unwrap_or_default().to_string();
            assert!(
                detail.contains("link or junction") || detail.contains("reparse"),
                "{detail}"
            );
            assert_eq!(fs::read(&source).unwrap(), b"glb-bytes");
            assert!(
                fs::symlink_metadata(&link).is_ok(),
                "the link is left exactly where it was"
            );
        }

        #[test]
        fn a_receipt_whose_identity_cannot_be_established_is_refused() {
            let sandbox = Sandbox::new("receipt-unverifiable");
            let out = fs::canonicalize(sandbox.project().join("out")).expect("out folder");
            let cases: Vec<(PathBuf, &str)> = vec![
                (PathBuf::from("master.fbx.derivation"), "is relative"),
                (out.join("absent").join("master.fbx.derivation"), "cannot be resolved"),
            ];
            for (path, expected) in cases {
                let published = convert_and_publish_recording(
                    &sandbox.spec(sandbox.source()),
                    &FakeConverter,
                    &RealFs,
                    Some(&ObservingEvidence::at(path.clone())),
                )
                .expect("the publication itself succeeded");
                let detail = published.evidence.detail().unwrap_or_default().to_string();
                assert!(detail.contains(expected), "{path:?}: {detail}");
                assert!(!path.exists(), "{path:?} must not be created");
            }

            // An occupant that is not a regular file is refused, never written through.
            let folder = sandbox.receipt();
            fs::create_dir_all(&folder).expect("folder");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::at(folder.clone())),
            )
            .expect("the publication itself succeeded");
            let detail = published.evidence.detail().unwrap_or_default().to_string();
            assert!(detail.contains("folder"), "{detail}");
            assert!(folder.is_dir(), "the folder is untouched");
        }

        #[test]
        fn a_refused_receipt_leaves_source_destination_and_backup_byte_identical() {
            let sandbox = Sandbox::new("receipt-refusal-intact");
            let source = sandbox.project().join("out").join("master.fbx.derivation");
            fs::write(&source, b"glb-source-bytes").expect("source");
            fs::write(sandbox.destination(), b"previous-bytes").expect("previous");

            let published = convert_and_publish_recording(
                &sandbox.spec(source.clone()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::new("receipt\n")),
            )
            .expect("the publication itself succeeded");

            assert!(matches!(published.evidence, EvidenceOutcome::NotRecorded(_)));
            assert!(
                published.record().is_finalised(),
                "publication semantics are unchanged"
            );
            assert_eq!(fs::read(&source).unwrap(), b"glb-source-bytes", "source");
            assert_eq!(
                fs::read(sandbox.destination()).unwrap(),
                b"fbx-derived",
                "destination"
            );
            let backup = published
                .backup
                .clone()
                .expect("the previous destination is preserved");
            assert_eq!(fs::read(&backup).unwrap(), b"previous-bytes", "backup");
            let leftovers: Vec<String> = fs::read_dir(sandbox.project().join("out"))
                .expect("out folder")
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".tmp-"))
                .collect();
            assert!(
                leftovers.is_empty(),
                "no receipt temporary was ever created: {leftovers:?}"
            );
        }

        #[test]
        fn an_ordinary_sibling_receipt_is_recorded_and_replaced_in_place() {
            let sandbox = Sandbox::new("receipt-ordinary");
            let first = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::at_with(sandbox.receipt(), "first\n")),
            )
            .expect("published");
            assert_eq!(first.evidence, EvidenceOutcome::Recorded);
            assert_eq!(fs::read_to_string(sandbox.receipt()).unwrap(), "first\n");

            let second = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::at_with(sandbox.receipt(), "second\n")),
            )
            .expect("published");
            assert_eq!(
                second.evidence,
                EvidenceOutcome::Recorded,
                "an existing receipt is replaced, not refused"
            );
            assert_eq!(fs::read_to_string(sandbox.receipt()).unwrap(), "second\n");
            let backup = second.backup.clone().expect("a backup is kept");
            assert_eq!(fs::read(&backup).unwrap(), b"fbx-derived");
        }

        #[test]
        fn a_receipt_spelling_is_resolved_rather_than_compared_as_text() {
            let sandbox = Sandbox::new("receipt-spelling");
            let out = fs::canonicalize(sandbox.project().join("out")).expect("out folder");
            // Redundant components that resolve to the ordinary sibling are accepted,
            // and the write lands on the resolved name.
            let spelling = out.join("..").join("out").join("master.fbx.derivation");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::at_with(spelling, "resolved\n")),
            )
            .expect("published");
            assert_eq!(published.evidence, EvidenceOutcome::Recorded);
            assert_eq!(fs::read_to_string(sandbox.receipt()).unwrap(), "resolved\n");

            // A spelling that resolves away from the destination folder is not beside
            // it, and nothing is written there.
            let escaping = sandbox.project().join("master.fbx.derivation");
            let published = convert_and_publish_recording(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &RealFs,
                Some(&ObservingEvidence::at_with(escaping.clone(), "escaped\n")),
            )
            .expect("published");
            assert!(published
                .evidence
                .detail()
                .unwrap_or_default()
                .contains("not beside"));
            assert!(!escaping.exists());
        }

        // --- the superseded receipt is disposed of inside the claim (L1) ---------

        /// Delegates to the real filesystem, but records every receipt disposal and
        /// whether the destination claim was still held at that moment.
        struct ObservingDisposal {
            claim: PathBuf,
            receipt: PathBuf,
            observed: RefCell<Vec<bool>>,
        }

        impl ObservingDisposal {
            fn new(claim: PathBuf, receipt: PathBuf) -> Self {
                Self { claim, receipt, observed: RefCell::new(Vec::new()) }
            }

            fn receipt_name(&self) -> std::ffi::OsString {
                self.receipt.file_name().map(|name| name.to_os_string()).unwrap_or_default()
            }
        }

        impl FsOps for ObservingDisposal {
            fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
                RealFs.reserve(candidate)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.rename(from, to)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                if path.file_name() == Some(self.receipt_name().as_os_str()) {
                    self.observed.borrow_mut().push(self.claim.exists());
                }
                RealFs.remove(path)
            }
            fn is_dir(&self, path: &Path) -> bool {
                RealFs.is_dir(path)
            }
            fn exists(&self, path: &Path) -> bool {
                RealFs.exists(path)
            }
            fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
                RealFs.read_state(path)
            }
            fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
                RealFs.write_state(path, value)
            }
            fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
                RealFs.publish_exclusive(source, link)
            }
            fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.relocate(from, to)
            }
            fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
                RealFs.publish_evidence(final_path, text)
            }
        }

        struct Fails;

        impl Converter for Fails {
            fn convert(&self, _input: &ConversionInput<'_>) -> Result<(), String> {
                Err("scripted derivation failure".into())
            }
        }

        /// Real filesystem whose receipt removal is denied, so the disposal itself fails.
        struct DisposalFails;

        impl FsOps for DisposalFails {
            fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
                RealFs.reserve(candidate)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.rename(from, to)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                let receipt = path
                    .extension()
                    .map(|extension| extension == "derivation")
                    .unwrap_or(false);
                if receipt {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "scripted receipt removal failure",
                    ));
                }
                RealFs.remove(path)
            }
            fn is_dir(&self, path: &Path) -> bool {
                RealFs.is_dir(path)
            }
            fn exists(&self, path: &Path) -> bool {
                RealFs.exists(path)
            }
            fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
                RealFs.read_state(path)
            }
            fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
                RealFs.write_state(path, value)
            }
            fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
                RealFs.publish_exclusive(source, link)
            }
            fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFs.relocate(from, to)
            }
            fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
                RealFs.publish_evidence(final_path, text)
            }
        }

        #[test]
        fn the_superseded_receipt_is_disposed_of_while_the_claim_is_held() {
            let sandbox = Sandbox::new("dispose-in-claim");
            let receipt = sandbox.receipt();
            fs::write(&receipt, "stale-record\n").expect("stale receipt");
            let fs_ops = ObservingDisposal::new(claim_path(&sandbox.destination()), receipt.clone());

            let published = convert_and_publish_recording_with(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &fs_ops,
                Some(&ObservingEvidence::failing()),
                Some(receipt.as_path()),
            )
            .expect("the publication itself succeeded");

            assert!(matches!(published.evidence, EvidenceOutcome::NotRecorded(_)));
            assert!(!receipt.exists(), "the superseded receipt is gone");
            assert_eq!(
                fs_ops.observed.borrow().as_slice(),
                [true],
                "exactly one disposal, and the destination claim was still held for it"
            );
        }

        #[test]
        fn a_recorded_receipt_is_never_disposed_of() {
            let sandbox = Sandbox::new("dispose-not-needed");
            let receipt = sandbox.receipt();
            fs::write(&receipt, "stale-record\n").expect("stale receipt");
            let fs_ops = ObservingDisposal::new(claim_path(&sandbox.destination()), receipt.clone());

            let published = convert_and_publish_recording_with(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &fs_ops,
                Some(&ObservingEvidence::new("fresh-record\n")),
                Some(receipt.as_path()),
            )
            .expect("published");

            assert_eq!(published.evidence, EvidenceOutcome::Recorded);
            assert!(
                fs_ops.observed.borrow().is_empty(),
                "the receipt this publication recorded replaced the old one atomically"
            );
            assert_eq!(fs::read_to_string(&receipt).unwrap(), "fresh-record\n");
        }

        #[test]
        fn a_failed_conversion_never_reaches_the_disposal() {
            let sandbox = Sandbox::new("dispose-after-failure");
            let receipt = sandbox.receipt();
            fs::write(&receipt, "stale-record\n").expect("stale receipt");
            let fs_ops = ObservingDisposal::new(claim_path(&sandbox.destination()), receipt.clone());

            let outcome = convert_and_publish_recording_with(
                &sandbox.spec(sandbox.source()),
                &Fails,
                &fs_ops,
                Some(&ObservingEvidence::new("fresh-record\n")),
                Some(receipt.as_path()),
            );

            assert!(outcome.is_err(), "a derivation failure is a conversion failure");
            assert_eq!(
                fs::read_to_string(&receipt).unwrap(),
                "stale-record\n",
                "nothing was published, so nothing superseded it"
            );
            assert!(fs_ops.observed.borrow().is_empty());
        }

        #[test]
        fn a_failed_disposal_is_reported_and_never_fails_the_publication() {
            let sandbox = Sandbox::new("dispose-fails");
            let receipt = sandbox.receipt();
            fs::write(&receipt, "stale-record\n").expect("stale receipt");

            let published = convert_and_publish_recording_with(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &DisposalFails,
                Some(&ObservingEvidence::failing()),
                Some(receipt.as_path()),
            )
            .expect("a receipt problem is not a publication problem");

            let detail = published.evidence.detail().unwrap_or_default().to_string();
            assert!(detail.contains("could not be removed"), "{detail}");
            assert!(published.record().is_finalised());
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
            assert!(
                receipt.exists(),
                "a receipt that cannot be removed is left exactly where it is"
            );

            // The same failure on a publication that never asked for evidence must not
            // be reported as "no evidence was requested": the old receipt is still there.
            let skipped = convert_and_publish_recording_with(
                &sandbox.spec(sandbox.source()),
                &FakeConverter,
                &DisposalFails,
                None,
                Some(receipt.as_path()),
            )
            .expect("published");
            let detail = skipped.evidence.detail().unwrap_or_default().to_string();
            assert!(
                detail.contains("no evidence was recorded for this publication"),
                "{detail}"
            );
            assert_eq!(fs::read(sandbox.destination()).unwrap(), b"fbx-derived");
        }
    }

/// Reserve a backup name that does not exist, by creating it exclusively.
///
/// `fs::rename` replaces its target on Windows, so checking that a name is free
/// and then renaming is not safe: the name is created with `create_new` first,
/// which makes it ours before any bytes move. An existing backup is therefore
/// never a candidate, and earlier generations stay byte-for-byte intact across
/// any number of replacements.
///
/// How long allocation waits for the per-destination generation lock before it
/// refuses. Recovery from a lock left behind by a crash belongs to F4.
const ALLOCATION_LOCK_SPINS: usize = 512;

// --- ownership records ---------------------------------------------------

/// A lock's owner, written into the lock file itself. PID alone is not enough: a
/// PID is reused, so the process creation time is recorded and compared, and a
/// nonce distinguishes two records from the same process instance.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    operation: String,
    pid: u32,
    created: u64,
    nonce: String,
}

const OWNER_MAGIC: &str = "nexora-lock 1";

impl Owner {
    fn current(operation: &str) -> Result<Self, ConversionRefusal> {
        let pid = std::process::id();
        let created = process_created(pid).ok_or_else(|| {
            ConversionRefusal::new(
                "claim_failed",
                "this process' creation time cannot be read, so its lock ownership could not be \
                 recorded",
            )
        })?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0);
        let counter = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            operation: operation.to_string(),
            pid,
            created,
            nonce: format!("{nanos:x}{counter:x}{pid:x}"),
        })
    }

    fn encode(&self) -> String {
        format!(
            "{OWNER_MAGIC}\noperation={}\npid={}\ncreated={}\nnonce={}\n",
            self.operation, self.pid, self.created, self.nonce
        )
    }

    /// Strict: exactly the magic line and the three known keys, once each, with
    /// parseable numbers and a non-empty nonce. Anything else is unreadable — and an
    /// unreadable record is never treated as stale.
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != OWNER_MAGIC {
            return None;
        }
        let (mut operation, mut pid, mut created, mut nonce) = (None, None, None, None);
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            match key {
                "operation" if operation.is_none() && !value.is_empty() => operation = Some(value.to_string()),
                "pid" if pid.is_none() => pid = Some(value.parse::<u32>().ok()?),
                "created" if created.is_none() => created = Some(value.parse::<u64>().ok()?),
                "nonce" if nonce.is_none() && !value.is_empty() => nonce = Some(value.to_string()),
                _ => return None,
            }
        }
        Some(Self {
            operation: operation?,
            pid: pid?,
            created: created?,
            nonce: nonce?,
        })
    }
}

/// What can be proven about a recorded owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Liveness {
    Alive,
    Dead,
    /// Access denied, unsupported platform, or an incomplete check. Never stale.
    Unknown,
}

fn owner_of(fs_ops: &dyn FsOps, lock: &Path) -> Option<Owner> {
    fs_ops.read_state(lock).ok().flatten().and_then(|text| Owner::parse(&text))
}

/// The creation time of a process, in 100 ns FILETIME units.
#[cfg(windows)]
fn process_created(pid: u32) -> Option<u64> {
    use winapi::shared::minwindef::FILETIME;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::{GetProcessTimes, OpenProcess};
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
}

#[cfg(not(windows))]
fn process_created(_pid: u32) -> Option<u64> {
    None
}

/// Prove whether a recorded owner is still running.
///
/// The handle is held across the whole check, so the creation time and the exit
/// code describe one process instance for the lifetime of the verification. A
/// suspended or descheduled process is still alive and is never stale.
#[cfg(windows)]
fn liveness(owner: &Owner) -> Liveness {
    // Win32 error numbers, spelled here because this crate does not enable the
    // `winerror` module of `winapi`. ERROR_ACCESS_DENIED = 5, ERROR_INVALID_PARAMETER = 87.
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    use winapi::shared::minwindef::FILETIME;
    use winapi::um::errhandlingapi::GetLastError;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::minwinbase::STILL_ACTIVE;
    use winapi::um::processthreadsapi::{GetExitCodeProcess, GetProcessTimes, OpenProcess};
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;

    if owner.pid == std::process::id() {
        // Our own lock: compare the recorded instance too, so a record from another
        // run of this same PID is still recognised as a different owner.
        return match process_created(owner.pid) {
            Some(created) if created == owner.created => Liveness::Alive,
            Some(_) => Liveness::Dead,
            None => Liveness::Unknown,
        };
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, owner.pid) };
    if handle.is_null() {
        let code = unsafe { GetLastError() };
        return match code {
            ERROR_INVALID_PARAMETER => Liveness::Dead,
            ERROR_ACCESS_DENIED => Liveness::Unknown,
            _ => Liveness::Unknown,
        };
    }
    let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let times = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if times == 0 {
        unsafe { CloseHandle(handle) };
        return Liveness::Unknown;
    }
    let created = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
    if created != owner.created {
        // The PID exists, but it is a different process instance: PID reuse.
        unsafe { CloseHandle(handle) };
        return Liveness::Dead;
    }
    let mut code: u32 = 0;
    let queried = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe { CloseHandle(handle) };
    if queried == 0 {
        return Liveness::Unknown;
    }
    if code == STILL_ACTIVE as u32 {
        Liveness::Alive
    } else {
        Liveness::Dead
    }
}

#[cfg(not(windows))]
fn liveness(_owner: &Owner) -> Liveness {
    Liveness::Unknown
}

/// Write a complete owner record, then publish it at `lock` exclusively. The record
/// is fully written before the name exists, so a crash can never leave a lock that
/// is present but unreadable — and two processes cannot both publish one name.
fn publish_record(fs_ops: &dyn FsOps, lock: &Path, operation: &str) -> Result<Owner, ConversionRefusal> {
    let owner = Owner::current(operation)?;
    let unique = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = lock.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = lock.with_file_name(format!("{name}.new-{}-{unique}", std::process::id()));
    fs_ops.write_state(&temp, &owner.encode()).map_err(|error| {
        ConversionRefusal::new(
            "claim_failed",
            format!("the owner record {} could not be written: {error}", temp.display()),
        )
    })?;
    let published = fs_ops.publish_exclusive(&temp, lock);
    let _ = fs_ops.remove(&temp);
    published.map_err(|error| {
        if error.kind() == ErrorKind::AlreadyExists {
            ConversionRefusal::new("claim_held", format!("{} is already owned", lock.display()))
        } else {
            ConversionRefusal::new(
                "claim_failed",
                format!("the lock {} could not be published: {error}", lock.display()),
            )
        }
    })?;
    Ok(owner)
}

/// Recover a stale lock, or report that nothing was recovered.
///
/// Order matters: take the recovery lock first (so two recoverers cannot both act),
/// re-read the record, re-verify it is *the same* stale record, and only then remove
/// it. A newer owner has a different nonce and a live process, so both checks fail.
/// Removal is the last step before the caller publishes its own record; a fresh
/// acquirer can only create its lock once this one is gone, and its record is never
/// touched by this function.
fn recover_stale(fs_ops: &dyn FsOps, lock: &Path, expected: &Owner, operation: &str) -> Result<bool, ConversionRefusal> {
    let name = lock.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
    let recovery = lock.with_file_name(format!("{name}.recover"));
    match publish_record(fs_ops, &recovery, operation) {
        Ok(_) => {}
        Err(refusal) if refusal.code == "claim_held" => {
            // Another recoverer is active. If *its* record is provably dead, clear it
            // once; otherwise leave the work to it. No recursion beyond this level.
            if let Some(owner) = owner_of(fs_ops, &recovery) {
                if liveness(&owner) == Liveness::Dead {
                    let _ = fs_ops.remove(&recovery);
                }
            }
            return Ok(false);
        }
        Err(refusal) => return Err(refusal),
    }

    let outcome = (|| -> Result<bool, ConversionRefusal> {
        let Some(current) = owner_of(fs_ops, lock) else {
            return Ok(false);
        };
        if &current != expected {
            return Ok(false);
        }
        if liveness(&current) != Liveness::Dead {
            return Ok(false);
        }
        match fs_ops.remove(lock) {
            Ok(()) => Ok(true),
            Err(_) => Ok(false),
        }
    })();
    let _ = fs_ops.remove(&recovery);
    outcome
}

// --- the transaction journal (F3) ----------------------------------------

/// The journal for one destination. Derived from the F5 canonical identity exactly
/// as the claim, allocation lock, staging name and backups are, so every alias
/// spelling shares one journal and one transaction.
fn transaction_journal_path(destination: &Path) -> PathBuf {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    parent.join(format!(".{name}.conversion.journal"))
}

const JOURNAL_MAGIC: &str = "nexora-conversion-journal 1";

fn is_hex(value: &str, width: usize) -> bool {
    value.len() == width && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A unique id for one conversion attempt.
fn transaction_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    let counter = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:016x}{counter:016x}")
}

/// How far the publication has been recorded as going. Each state is an *intent*
/// written before the mutation it authorises, never a confirmation after it: a
/// crash therefore leaves "not yet started" or "already done", and the two are
/// told apart by which names exist, not by guessing which rename returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxState {
    /// Validation passed and nothing user-visible has moved.
    Prepared,
    /// This exact backup name is this transaction's empty reservation.
    Reserved,
    /// The previous bytes are at the backup; the artifact is at the staging path.
    Publishing,
    /// The artifact is at the destination.
    Published,
}

impl TxState {
    fn as_str(self) -> &'static str {
        match self {
            TxState::Prepared => "prepared",
            TxState::Reserved => "reserved",
            TxState::Publishing => "publishing",
            TxState::Published => "published",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "prepared" => Some(TxState::Prepared),
            "reserved" => Some(TxState::Reserved),
            "publishing" => Some(TxState::Publishing),
            "published" => Some(TxState::Published),
            _ => None,
        }
    }
}

/// One conversion attempt as it exists on disk.
///
/// This is **not** a lock: it records what the claim holder began, so a later
/// process can finish or undo it by observation. Ownership is the claim (F4); the
/// journal is only its record, and recovery refuses to act without the claim.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Transaction {
    transaction: String,
    operation: String,
    owner: String,
    pid: u32,
    created: u64,
    source: String,
    source_digest: String,
    staging: String,
    artifact_digest: String,
    destination: String,
    destination_digest: Option<String>,
    backup: Option<String>,
    generation: Option<usize>,
    state: TxState,
}

impl Transaction {
    fn encode(&self) -> String {
        let mut text = String::from(JOURNAL_MAGIC);
        text.push('\n');
        let fields = [
            ("transaction", self.transaction.clone()),
            ("operation", self.operation.clone()),
            ("owner", self.owner.clone()),
            ("pid", self.pid.to_string()),
            ("created", self.created.to_string()),
            ("source", self.source.clone()),
            ("source_digest", self.source_digest.clone()),
            ("staging", self.staging.clone()),
            ("artifact_digest", self.artifact_digest.clone()),
            ("destination", self.destination.clone()),
            (
                "destination_digest",
                self.destination_digest.clone().unwrap_or_else(|| "absent".to_string()),
            ),
            ("backup", self.backup.clone().unwrap_or_else(|| "none".to_string())),
            (
                "generation",
                self.generation.map(|value| value.to_string()).unwrap_or_else(|| "none".to_string()),
            ),
            ("state", self.state.as_str().to_string()),
        ];
        for (key, value) in fields {
            text.push_str(key);
            text.push('=');
            text.push_str(&value);
            text.push('\n');
        }
        text
    }

    /// Strict, like [`Owner::parse`]: exactly this schema's keys, once each, with
    /// parseable values. Anything else is unreadable, and an unreadable journal is
    /// never acted on.
    fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        match lines.next() {
            Some(magic) if magic == JOURNAL_MAGIC => {}
            Some(other) => {
                return Err(format!("its first line is {other:?}, which is not {JOURNAL_MAGIC:?}"))
            }
            None => return Err("it is empty".to_string()),
        }

        let (mut transaction, mut operation, mut owner) = (None, None, None);
        let (mut pid, mut created) = (None, None);
        let (mut source, mut source_digest, mut staging) = (None, None, None);
        let (mut artifact_digest, mut destination) = (None, None);
        let (mut destination_digest, mut backup) = (None, None);
        let (mut generation, mut state) = (None, None);
        let mut seen: Vec<String> = Vec::new();

        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("the line {line:?} is not a key=value pair"))?;
            if seen.iter().any(|seen| seen == key) {
                return Err(format!("the key {key:?} appears twice"));
            }
            seen.push(key.to_string());
            match key {
                "transaction" => {
                    if !is_hex(value, 32) {
                        return Err(format!("the transaction id {value:?} is not 32 hex characters"));
                    }
                    transaction = Some(value.to_string());
                }
                "operation" => {
                    if value.is_empty() {
                        return Err("the operation is empty".to_string());
                    }
                    operation = Some(value.to_string());
                }
                "owner" => {
                    if value.is_empty() {
                        return Err("the owner nonce is empty".to_string());
                    }
                    owner = Some(value.to_string());
                }
                "pid" => {
                    pid = Some(value.parse::<u32>().map_err(|_| format!("the pid {value:?} is not a number"))?);
                }
                "created" => {
                    created = Some(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("the creation time {value:?} is not a number"))?,
                    );
                }
                "source" => {
                    if value.is_empty() {
                        return Err("the source path is empty".to_string());
                    }
                    source = Some(value.to_string());
                }
                "source_digest" => {
                    if !is_hex(value, 64) {
                        return Err(format!("the source digest {value:?} is not a sha256"));
                    }
                    source_digest = Some(value.to_string());
                }
                "staging" => {
                    if value.is_empty() {
                        return Err("the staging path is empty".to_string());
                    }
                    staging = Some(value.to_string());
                }
                "artifact_digest" => {
                    if !is_hex(value, 64) {
                        return Err(format!("the artifact digest {value:?} is not a sha256"));
                    }
                    artifact_digest = Some(value.to_string());
                }
                "destination" => {
                    if value.is_empty() {
                        return Err("the destination path is empty".to_string());
                    }
                    destination = Some(value.to_string());
                }
                "destination_digest" => {
                    if value == "absent" {
                        destination_digest = Some(None);
                    } else if is_hex(value, 64) {
                        destination_digest = Some(Some(value.to_string()));
                    } else {
                        return Err(format!("the destination digest {value:?} is neither a sha256 nor \"absent\""));
                    }
                }
                "backup" => {
                    if value == "none" {
                        backup = Some(None);
                    } else if !value.is_empty() {
                        backup = Some(Some(value.to_string()));
                    } else {
                        return Err("the backup field is empty".to_string());
                    }
                }
                "generation" => {
                    if value == "none" {
                        generation = Some(None);
                    } else {
                        generation = Some(Some(
                            value
                                .parse::<usize>()
                                .map_err(|_| format!("the generation {value:?} is not a number"))?,
                        ));
                    }
                }
                "state" => {
                    state = Some(
                        TxState::parse(value)
                            .ok_or_else(|| format!("the state {value:?} is not one schema 1 knows"))?,
                    );
                }
                _ => return Err(format!("the key {key:?} is not part of schema 1")),
            }
        }

        let missing = |key: &str| format!("the key {key:?} is missing");
        let record = Self {
            transaction: transaction.ok_or_else(|| missing("transaction"))?,
            operation: operation.ok_or_else(|| missing("operation"))?,
            owner: owner.ok_or_else(|| missing("owner"))?,
            pid: pid.ok_or_else(|| missing("pid"))?,
            created: created.ok_or_else(|| missing("created"))?,
            source: source.ok_or_else(|| missing("source"))?,
            source_digest: source_digest.ok_or_else(|| missing("source_digest"))?,
            staging: staging.ok_or_else(|| missing("staging"))?,
            artifact_digest: artifact_digest.ok_or_else(|| missing("artifact_digest"))?,
            destination: destination.ok_or_else(|| missing("destination"))?,
            destination_digest: destination_digest.ok_or_else(|| missing("destination_digest"))?,
            backup: backup.ok_or_else(|| missing("backup"))?,
            generation: generation.ok_or_else(|| missing("generation"))?,
            state: state.ok_or_else(|| missing("state"))?,
        };
        if record.backup.is_some() != record.generation.is_some() {
            return Err("its backup and generation fields disagree".to_string());
        }
        Ok(record)
    }

    fn is_self(&self) -> bool {
        self.pid == std::process::id() && process_created(self.pid) == Some(self.created)
    }

    fn liveness(&self) -> Liveness {
        liveness(&Owner {
            operation: self.operation.clone(),
            pid: self.pid,
            created: self.created,
            nonce: self.owner.clone(),
        })
    }
}

fn read_transaction(fs_ops: &dyn FsOps, path: &Path) -> Result<Option<Transaction>, ConversionRefusal> {
    match fs_ops.read_state(path) {
        Ok(None) => Ok(None),
        Ok(Some(text)) => Transaction::parse(&text).map(Some).map_err(|why| {
            ConversionRefusal::new(
                "recovery_required",
                format!(
                    "the conversion journal {} cannot be interpreted ({why}); a publication it \
                     recorded may be half done, so nothing was changed",
                    path.display()
                ),
            )
        }),
        Err(error) => Err(ConversionRefusal::new(
            "recovery_required",
            format!(
                "the conversion journal {} cannot be read: {error}; an unfinished publication \
                 cannot be excluded, so nothing was changed",
                path.display()
            ),
        )),
    }
}

fn write_transaction(
    fs_ops: &dyn FsOps,
    path: &Path,
    record: &Transaction,
) -> Result<(), ConversionRefusal> {
    fs_ops.write_state(path, &record.encode()).map_err(|error| {
        ConversionRefusal::new(
            "journal_failed",
            format!("the conversion journal {} could not be recorded: {error}", path.display()),
        )
    })
}

/// The generation a backup name encodes, or `None` when the name is not one of this
/// destination's backup names. The inverse of [`backup_name`].
fn generation_of(destination: &Path, backup: &Path) -> Option<usize> {
    let stem = destination.file_name()?.to_string_lossy().into_owned();
    let candidate = backup.file_name()?.to_string_lossy().into_owned();
    let suffix = candidate.strip_prefix(&format!("{stem}.bak"))?;
    if suffix.is_empty() {
        return Some(0);
    }
    let digits = suffix.strip_prefix('.')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn digest_or_refuse(path: &Path) -> Result<String, ConversionRefusal> {
    sha256_of(path).ok_or_else(|| {
        ConversionRefusal::new(
            "recovery_required",
            format!(
                "{} could not be read to verify it, so no recovery decision can be made about it \
                 and nothing was changed",
                path.display()
            ),
        )
    })
}

fn is_empty_regular_file(fs_ops: &dyn FsOps, path: &Path) -> bool {
    fs_ops.exists(path) && !fs_ops.is_dir(path) && fs::metadata(path).map(|m| m.is_file() && m.len() == 0).unwrap_or(false)
}

/// Make the generation high-water cover `generation`, so a generation a transaction
/// named can never be handed out again, and report whether it now does.
///
/// Extending the record is always safe — it only ever increases, and a gap is
/// harmless — but a record that cannot be read or interpreted is never rewritten:
/// the reservation then stays in place instead.
fn ensure_generation_recorded(fs_ops: &dyn FsOps, destination: &Path, generation: usize) -> bool {
    let journal = journal_path(destination);
    let recorded = match fs_ops.read_state(&journal) {
        Ok(value) => value,
        Err(_) => return false,
    };
    match recorded.as_deref().map(str::trim) {
        None => fs_ops.write_state(&journal, &format!("{generation}\n")).is_ok(),
        Some(text) => match text.parse::<usize>() {
            Ok(highest) => {
                highest >= generation || fs_ops.write_state(&journal, &format!("{generation}\n")).is_ok()
            }
            // Empty or corrupt: F2R-4 refuses to allocate on this record, and
            // recovery must not rewrite what it cannot interpret.
            Err(_) => false,
        },
    }
}

/// Every recorded path must stay in this destination's namespace with an exact
/// documented name shape. A forged or transplanted journal therefore cannot make
/// recovery move a file outside the asset folder.
fn verify_transaction_binds(destination: &Path, record: &Transaction) -> Result<(), ConversionRefusal> {
    let refuse = |why: String| Err(ConversionRefusal::new("recovery_required", why));
    if Path::new(&record.destination) != destination {
        return refuse(format!(
            "the conversion journal names {} as its destination, not {}; it is not this \
             destination's transaction, so nothing was changed",
            record.destination,
            destination.display()
        ));
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    match (&record.backup, record.generation) {
        (Some(backup), Some(generation)) => {
            let path = Path::new(backup);
            if path.parent() != Some(parent) || generation_of(destination, path) != Some(generation) {
                return refuse(format!(
                    "the conversion journal names {backup} as backup generation {generation}, which \
                     is not a backup name of {}; nothing was moved",
                    destination.display()
                ));
            }
        }
        (None, None) => {}
        _ => {
            return refuse(
                "the conversion journal's backup and generation fields disagree; nothing was moved"
                    .to_string(),
            )
        }
    }
    let staging = Path::new(&record.staging);
    let stem = destination
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = format!(".{stem}.conversion-");
    let named = staging.parent() == Some(parent)
        && staging
            .file_name()
            .map(|value| {
                let value = value.to_string_lossy();
                value.starts_with(&prefix) && value.ends_with(".tmp")
            })
            .unwrap_or(false);
    if !named {
        return refuse(format!(
            "the conversion journal names {} as staging, which is not a staging name of {}; \
             nothing was moved",
            record.staging,
            destination.display()
        ));
    }
    Ok(())
}

fn restore_backup(
    fs_ops: &dyn FsOps,
    backup: &Path,
    destination: &Path,
) -> Result<(), ConversionRefusal> {
    fs_ops.relocate(backup, destination).map_err(|error| {
        if error.kind() == ErrorKind::AlreadyExists {
            ConversionRefusal::new(
                "recovery_required",
                format!(
                    "{} reappeared while it was being restored from {}, so neither was \
                     overwritten and nothing else was changed",
                    destination.display(),
                    backup.display()
                ),
            )
        } else {
            ConversionRefusal::new(
                "recovery_required",
                format!(
                    "the previous destination could not be restored from {} to {}: {error}; the \
                     bytes are still at {}",
                    backup.display(),
                    destination.display(),
                    backup.display()
                ),
            )
        }
    })
}

/// Finish or undo an interrupted transaction by observing which files exist.
///
/// Every branch either returns the state to one the contract can vouch for, or
/// refuses without touching anything. It never deletes a backup, never overwrites a
/// destination, and never re-publishes bytes it cannot identify.
fn resolve_transaction(
    fs_ops: &dyn FsOps,
    destination: &Path,
    record: &Transaction,
) -> Result<&'static str, ConversionRefusal> {
    let refuse = |why: String| ConversionRefusal::new("recovery_required", why);
    let staging = PathBuf::from(&record.staging);
    let backup = record.backup.as_ref().map(PathBuf::from);
    let destination_here = fs_ops.exists(destination);
    let staging_here = fs_ops.exists(&staging);
    let backup_here = backup.as_ref().map(|path| fs_ops.exists(path)).unwrap_or(false);
    let held = if destination_here { Some(digest_or_refuse(destination)?) } else { None };
    // `true` when the destination holds exactly the bytes it held when the
    // transaction began (or is absent, when it was recorded absent).
    let original_here = match record.destination_digest.as_deref() {
        Some(expected) => held.as_deref() == Some(expected),
        None => !destination_here,
    };

    match record.state {
        TxState::Prepared => {
            if original_here {
                return Ok("nothing had been moved, so the unfinished transaction was discarded");
            }
            Err(refuse(format!(
                "the conversion journal recorded that {} held the bytes it converted, but it {}; \
                 nothing was changed and nothing was published",
                destination.display(),
                if destination_here { "now holds other bytes" } else { "is gone" }
            )))
        }
        TxState::Reserved => {
            if original_here {
                // The destination move has not happened, so the only thing that can sit
                // at the reserved generation is this transaction's empty reservation.
                // Consume the number first, whether or not a file is there: a
                // generation this record named is never handed out again.
                if let Some(generation) = record.generation {
                    if !ensure_generation_recorded(fs_ops, destination, generation) {
                        return Ok(
                            "nothing had been moved; its reserved generation was left in place \
                             because the generation record does not cover it and could not be \
                             extended",
                        );
                    }
                }
                let Some(path) = backup.as_ref().filter(|_| backup_here) else {
                    return Ok("nothing had been moved, so the unfinished transaction was discarded");
                };
                if !is_empty_regular_file(fs_ops, path) {
                    return Err(refuse(format!(
                        "the conversion journal reserved {} but the destination still holds the \
                         bytes it converted and that name holds something this transaction did not \
                         leave; nothing was changed",
                        path.display()
                    )));
                }
                fs_ops.remove(path).map_err(|error| {
                    refuse(format!(
                        "the empty reservation {} could not be removed: {error}; nothing was changed",
                        path.display()
                    ))
                })?;
                return Ok("nothing had been moved; its empty reservation was removed");
            }

            // The destination is gone, so the only thing that explains it is the
            // destination-to-backup move — and only if the backup holds the bytes the
            // destination was recorded to hold.
            match backup.as_ref().filter(|_| backup_here) {
                Some(path) => {
                    let preserved = digest_or_refuse(path)?;
                    if record.destination_digest.as_deref() != Some(preserved.as_str()) {
                        return Err(refuse(format!(
                            "{} is gone and {} does not hold the bytes the journal recorded for it, \
                             so the previous destination cannot be identified; nothing was moved",
                            destination.display(),
                            path.display()
                        )));
                    }
                    restore_backup(fs_ops, path, destination)?;
                    Ok("the previous destination was restored from its backup")
                }
                None => Err(refuse(format!(
                    "{} is gone and the journal's backup {} does not exist, so where its bytes went \
                     cannot be established; nothing was changed",
                    destination.display(),
                    record
                        .backup
                        .as_ref()
                        .map(|path| path.clone())
                        .unwrap_or_else(|| "none".to_string())
                ))),
            }
        }
        TxState::Publishing => {
            if held.as_deref() == Some(record.artifact_digest.as_str()) {
                return Ok("the artifact was already published, so the transaction was completed");
            }
            // A rollback that crashed after its restore leaves exactly this.
            if held.is_some() && held == record.destination_digest && !backup_here {
                return Ok("the previous destination was already restored, so the transaction was undone");
            }
            if held.is_some() {
                return Err(refuse(format!(
                    "{} holds bytes that are neither this transaction's artifact nor the bytes it \
                     recorded, so it will not be replaced and nothing was changed",
                    destination.display()
                )));
            }
            match backup.as_ref() {
                Some(path) if backup_here => {
                    let preserved = digest_or_refuse(path)?;
                    if record.destination_digest.as_deref() != Some(preserved.as_str()) {
                        return Err(refuse(format!(
                            "{} is gone and {} does not hold the bytes the journal recorded for it, \
                             so the previous destination cannot be identified; nothing was moved",
                            destination.display(),
                            path.display()
                        )));
                    }
                    restore_backup(fs_ops, path, destination)?;
                    Ok("the artifact was not published; the previous destination was restored")
                }
                Some(path) => Err(refuse(format!(
                    "{} is gone, its backup {} is gone and the staged artifact {} may be the only \
                     copy: the previous bytes cannot be restored, so nothing was changed",
                    destination.display(),
                    path.display(),
                    if staging_here { "still exists" } else { "is gone too" }
                ))),
                None if record.destination_digest.is_none() => Ok(
                    "the transaction had no previous destination, so its unfinished publication was \
                     abandoned",
                ),
                None => Err(refuse(format!(
                    "{} is gone and the journal recorded no backup, so the bytes it held cannot be \
                     restored; nothing was changed",
                    destination.display()
                ))),
            }
        }
        TxState::Published => {
            if held.as_deref() == Some(record.artifact_digest.as_str()) {
                Ok("the transaction was already published")
            } else {
                Err(refuse(format!(
                    "the conversion journal recorded {} as published, but it {} ; nothing was \
                     changed and nothing was re-published",
                    destination.display(),
                    if destination_here { "no longer holds that artifact" } else { "is gone" }
                )))
            }
        }
    }
}

/// Resolve whatever an earlier attempt at this destination left behind.
///
/// Takes the claim by reference on purpose: the claim is the authorisation, so this
/// cannot be called by a process that does not own the destination, and two
/// recoverers cannot interleave. Returns what was done, or `None` when there was no
/// record to resolve.
/// What sits at the staging path a transaction record names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Staged {
    /// Nothing at the recorded staging path.
    Absent,
    /// A zero-length file: the reservation was made, the converter never wrote.
    Empty,
    /// Exactly the bytes the record captured as this transaction's artifact.
    Artifact,
}

/// Decide whether the staging path a record names is provably this transaction's own
/// leftover, *before* anything is moved. Bytes this transaction did not produce are
/// never removed: a record whose staged file holds something else is a contradiction.
fn inspect_staging(fs_ops: &dyn FsOps, record: &Transaction) -> Result<Staged, ConversionRefusal> {
    let staging = Path::new(&record.staging);
    if !fs_ops.exists(staging) {
        return Ok(Staged::Absent);
    }
    if fs_ops.is_dir(staging) {
        return Err(ConversionRefusal::new(
            "recovery_required",
            format!(
                "the staged path {} is a folder this transaction never created, so nothing was \
                 removed and nothing was changed",
                staging.display()
            ),
        ));
    }
    let length = std::fs::metadata(staging)
        .map(|metadata| metadata.len())
        .map_err(|error| {
            ConversionRefusal::new(
                "recovery_required",
                format!(
                    "the staged path {} could not be inspected: {error}; nothing was changed",
                    staging.display()
                ),
            )
        })?;
    if length == 0 {
        return Ok(Staged::Empty);
    }
    let digest = digest_or_refuse(staging)?;
    if digest != record.artifact_digest {
        return Err(ConversionRefusal::new(
            "recovery_required",
            format!(
                "the staged path {} holds bytes this transaction did not produce, so it was left \
                 alone and nothing was changed",
                staging.display()
            ),
        ));
    }
    Ok(Staged::Artifact)
}

/// Remove the inert staged leftover, now that the transaction has been settled.
fn discard_staging(
    fs_ops: &dyn FsOps,
    record: &Transaction,
    staged: Staged,
) -> Result<(), ConversionRefusal> {
    if staged == Staged::Absent {
        return Ok(());
    }
    let staging = Path::new(&record.staging);
    fs_ops.remove(staging).map_err(|error| {
        ConversionRefusal::new(
            "recovery_required",
            format!(
                "the transaction was settled but its inert staging file {} could not be removed: \
                 {error}; it holds no published bytes",
                staging.display()
            ),
        )
    })
}

fn recover_transaction(
    fs_ops: &dyn FsOps,
    destination: &Path,
    _claim: &Claim,
) -> Result<Option<&'static str>, ConversionRefusal> {
    let path = transaction_journal_path(destination);
    let Some(record) = read_transaction(fs_ops, &path)? else {
        return Ok(None);
    };
    verify_transaction_binds(destination, &record)?;
    // A live *foreign* owner contradicts the claim this process holds: refuse rather
    // than act on a transaction someone else may still be driving. A record from this
    // same process instance is an earlier attempt that already returned.
    if !record.is_self() && record.liveness() == Liveness::Alive {
        return Err(ConversionRefusal::new(
            "recovery_required",
            format!(
                "the conversion journal {} belongs to pid {}, which is still running although this \
                 process holds the destination; nothing was changed",
                path.display(),
                record.pid
            ),
        ));
    }
    let staged = inspect_staging(fs_ops, &record)?;
    let action = resolve_transaction(fs_ops, destination, &record)?;
    discard_staging(fs_ops, &record, staged)?;
    fs_ops.remove(&path).map_err(|error| {
        ConversionRefusal::new(
            "recovery_required",
            format!(
                "the transaction was resolved ({action}) but its journal {} could not be removed: \
                 {error}",
                path.display()
            ),
        )
    })?;
    Ok(Some(action))
}

fn sibling(destination: &Path, suffix: &str) -> PathBuf {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    parent.join(format!("{name}{suffix}"))
}

/// `destination.bak` is generation 0, `destination.bak.N` is generation N.
fn backup_name(destination: &Path, generation: usize) -> PathBuf {
    if generation == 0 {
        sibling(destination, ".bak")
    } else {
        sibling(destination, &format!(".bak.{generation}"))
    }
}

/// The generation journal: a plain file holding the highest generation ever
/// allocated for this destination. A folder scan cannot prove prior allocation
/// (a deleted `.bak.2` leaves no trace), so the journal is the durable evidence.
fn journal_path(destination: &Path) -> PathBuf {
    sibling(destination, ".bak.generations")
}

fn allocation_lock_path(destination: &Path) -> PathBuf {
    sibling(destination, ".bak.allocate")
}

/// The claim this conversion holds on one destination. Defined once, because the
/// evidence check has to recognise it as a name the transaction owns.
fn claim_path(destination: &Path) -> PathBuf {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
    parent.join(format!(".{name}.conversion.lock"))
}

/// Take the short-lived allocation lock. A held lock (another process, or a stale
/// one after a crash) makes allocation refuse; it is never broken here.
/// How many times an absent-path reservation failure is retried before it is
/// treated as a genuine permission problem. A holder that releases between our
/// attempt and the existence check resolves within a few retries; a real ACL
/// denial exhausts the budget and fails closed.
const TRANSIENT_RESERVATION_RETRIES: usize = 64;

fn acquire_generation_lock(fs_ops: &dyn FsOps, destination: &Path) -> Result<PathBuf, ConversionRefusal> {
    let lock = allocation_lock_path(destination);
    let mut absent_failures = 0usize;
    let mut last_absent: Option<String> = None;
    let mut spins = 0usize;
    let mut recovery_offered = false;
    while spins < ALLOCATION_LOCK_SPINS * 2 {
        match publish_record(fs_ops, &lock, "allocate") {
            Ok(_) => return Ok(lock),
            Err(refusal) if refusal.code == "claim_held" => {
                if fs_ops.is_dir(&lock) {
                    return Err(ConversionRefusal::new(
                        "backup_failed",
                        format!(
                            "the generation lock {} for {} is a directory; allocation history \
                             cannot be established",
                            lock.display(),
                            destination.display()
                        ),
                    ));
                }
                spins += 1;
                // One bounded attempt to recover a lock whose owner is provably gone.
                if spins >= ALLOCATION_LOCK_SPINS && !recovery_offered {
                    recovery_offered = true;
                    if let Some(owner) = owner_of(fs_ops, &lock) {
                        let _ = recover_stale(fs_ops, &lock, &owner, "allocate")?;
                    }
                }
                std::thread::yield_now();
            }
            Err(refusal) => {
                // The name may be absent because a holder released between our
                // attempt and the check; retry a bounded number of times.
                if fs_ops.exists(&lock) {
                    spins += 1;
                    std::thread::yield_now();
                    continue;
                }
                absent_failures += 1;
                last_absent = Some(refusal.detail);
                if absent_failures > TRANSIENT_RESERVATION_RETRIES {
                    break;
                }
                std::thread::yield_now();
            }
        }
    }
    match last_absent {
        Some(error) => Err(ConversionRefusal::new(
            "backup_failed",
            format!(
                "the generation lock {} for {} could not be reserved: {error}",
                lock.display(),
                destination.display()
            ),
        )),
        None => Err(ConversionRefusal::new(
            "backup_failed",
            format!(
                "the generation lock {} for {} is held by another conversion; refusing to allocate \
                 a generation number that might already be in use",
                lock.display(),
                destination.display()
            ),
        )),
    }
}

/// Allocate the next generation for this destination, monotonically.
///
/// The number is always `max(journal, highest name on disk) + 1`, so a generation
/// that has ever been allocated is never reused, and a journal that lags the
/// folder can never hand back an occupied name.
/// `plan` is called with a generation **before** its name is created, so the attempt
/// is recorded before the reservation exists. That is what lets a later process
/// attribute an empty `{name}.bak.N` to this transaction instead of guessing at it.
fn allocate_backup_path(
    fs_ops: &dyn FsOps,
    destination: &Path,
    plan: &mut dyn FnMut(usize) -> Result<(), ConversionRefusal>,
) -> Result<PathBuf, ConversionRefusal> {
    let lock = acquire_generation_lock(fs_ops, destination)?;
    let outcome = allocate_locked(fs_ops, destination, plan);
    if let Err(release) = fs_ops.remove(&lock) {
        if let Err(refusal) = &outcome {
            return Err(ConversionRefusal::new(
                refusal.code.clone(),
                format!(
                    "{}; the generation lock {} could not be released either: {release}",
                    refusal.detail,
                    lock.display()
                ),
            ));
        }
    }
    outcome
}

fn allocate_locked(
    fs_ops: &dyn FsOps,
    destination: &Path,
    plan: &mut dyn FnMut(usize) -> Result<(), ConversionRefusal>,
) -> Result<PathBuf, ConversionRefusal> {
    let journal = journal_path(destination);
    let recorded = match fs_ops.read_state(&journal) {
        Ok(value) => value,
        Err(error) => {
            return Err(ConversionRefusal::new(
                "generation_state_unavailable",
                format!(
                    "the backup generation journal {} for {} could not be read: {error}",
                    journal.display(),
                    destination.display()
                ),
            ));
        }
    };

    let mut observed: Option<usize> = None;
    for generation in 0..MAX_BACKUP_ATTEMPTS {
        if fs_ops.exists(&backup_name(destination, generation)) {
            observed = Some(generation);
        }
    }

    let mut next = match recorded.as_deref().map(str::trim) {
        None => observed.map(|highest| highest + 1).unwrap_or(0),
        Some("") => {
            return Err(ConversionRefusal::new(
                "generation_state_corrupt",
                format!(
                    "the backup generation journal {} for {} is empty; refusing to allocate, because a \
                     prior generation cannot be excluded",
                    journal.display(),
                    destination.display()
                ),
            ));
        }
        Some(text) => match text.parse::<usize>() {
            Ok(highest) => highest.saturating_add(1),
            Err(_) => {
                return Err(ConversionRefusal::new(
                    "generation_state_corrupt",
                    format!(
                        "the backup generation journal {} for {} does not hold a generation number \
                         ({text:?}); refusing to allocate, because a prior generation cannot be excluded",
                        journal.display(),
                        destination.display()
                    ),
                ));
            }
        },
    };
    if let Some(highest) = observed {
        if next <= highest {
            next = highest + 1;
        }
    }

    while next < MAX_BACKUP_ATTEMPTS {
        let candidate = backup_name(destination, next);
        // Recorded before it exists: an empty name a crash leaves behind is then this
        // transaction's reservation, never a user file that happens to be empty.
        plan(next)?;
        match fs_ops.reserve(&candidate) {
            Ok(()) => {
                // Record the number before handing it out: a crash after this point
                // leaves a gap, never a number that can be handed out twice.
                if let Err(error) = fs_ops.write_state(&journal, &format!("{next}\n")) {
                    let residue = match fs_ops.remove(&candidate) {
                        Ok(()) => String::new(),
                        Err(remove_error) => format!(
                            "; the empty reservation at {} could not be removed either: {remove_error}",
                            candidate.display()
                        ),
                    };
                    return Err(ConversionRefusal::new(
                        "generation_state_unavailable",
                        format!(
                            "the backup generation journal {} could not record generation {next}: \
                             {error}{residue}",
                            journal.display()
                        ),
                    ));
                }
                return Ok(candidate);
            }
            // An existing name is an occupant — a file, a directory, or a file held
            // open by another tool (which Windows reports as `Access is denied`).
            // None of them is overwritten; a permission error on a name that does not
            // exist still fails closed.
            Err(_) if fs_ops.exists(&candidate) => next += 1,
            Err(error) => {
                return Err(ConversionRefusal::new(
                    "backup_failed",
                    format!(
                        "the backup name {} for {} could not be reserved: {error}",
                        candidate.display(),
                        destination.display()
                    ),
                ));
            }
        }
    }
    Err(ConversionRefusal::new(
        "backup_failed",
        format!(
            "the backup chain for {} is exhausted at {} generations; refusing to reuse one",
            destination.display(),
            MAX_BACKUP_ATTEMPTS
        ),
    ))
}

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

fn staging_path(destination: &Path) -> Result<PathBuf, ConversionRefusal> {
    let parent = destination.parent().ok_or_else(|| {
        ConversionRefusal::new("unresolved_path", "the destination has no parent folder")
    })?;
    let name = destination.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
    let unique = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{name}.conversion-{}-{unique}.tmp", std::process::id())))
}

/// Claim the destination for this conversion. One exclusive publication of the owner
/// record is the whole mechanism: two processes racing here cannot both win, and the
/// loser refuses rather than publishing over the winner.
struct Claim {
    path: PathBuf,
    /// The record this claim published. The transaction journal names the same
    /// owner, which is how a later process can tell whose aborted attempt it found.
    owner: Owner,
}

impl Claim {
    fn owner(&self) -> &Owner {
        &self.owner
    }

    fn take(fs_ops: &dyn FsOps, destination: &Path) -> Result<Self, ConversionRefusal> {
        let path = claim_path(destination);
        let in_progress = |reason: String| {
            ConversionRefusal::new(
                "conversion_in_progress",
                format!(
                    "another conversion is already targeting {} ({reason})",
                    destination.display()
                ),
            )
        };

        match publish_record(fs_ops, &path, "convert") {
            Ok(owner) => return Ok(Self { path, owner }),
            Err(refusal) if refusal.code == "claim_held" => {}
            Err(refusal) => {
                return Err(ConversionRefusal::new(
                    "claim_failed",
                    format!("the destination {} could not be claimed: {}", destination.display(), refusal.detail),
                ));
            }
        }

        // The lock exists. Only a record that proves a dead process may be recovered;
        // anything unreadable, denied or alive is left exactly where it is.
        let Some(owner) = owner_of(fs_ops, &path) else {
            return Err(in_progress(
                "its ownership record is missing or unreadable, so it is never treated as stale".into(),
            ));
        };
        match liveness(&owner) {
            Liveness::Alive => Err(in_progress(format!("its owner, pid {}, is still running", owner.pid))),
            Liveness::Unknown => Err(in_progress(format!(
                "whether its owner, pid {}, is still running cannot be established, so it is not stolen",
                owner.pid
            ))),
            Liveness::Dead => {
                if !recover_stale(fs_ops, &path, &owner, "convert")? {
                    return Err(in_progress(
                        "its owner is gone, but ownership could not be recovered safely".into(),
                    ));
                }
                match publish_record(fs_ops, &path, "convert") {
                    Ok(owner) => Ok(Self { path, owner }),
                    Err(_) => Err(in_progress("recovery raced another conversion".into())),
                }
            }
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Derive `spec.destination` from `spec.source` with the injected converter, or
/// refuse without touching the source, the destination or the project.
pub fn convert_and_publish(
    spec: &ConversionSpec,
    converter: &dyn Converter,
) -> Result<PublishedConversion, ConversionRefusal> {
    convert_and_publish_with(spec, converter, &RealFs)
}

/// The contract body with injected filesystem operations.
pub(crate) fn convert_and_publish_with(
    spec: &ConversionSpec,
    converter: &dyn Converter,
    fs_ops: &dyn FsOps,
) -> Result<PublishedConversion, ConversionRefusal> {
    convert_and_publish_recording(spec, converter, fs_ops, None)
}

/// The same publication, with a durable side-record written at the safe point.
///
/// The side-record is written **after** the `published` journal record is durable,
/// **before** the journal is removed, and while this process still holds the
/// destination claim — so it can never describe bytes recovery may still roll back.
pub(crate) fn convert_and_publish_recording(
    spec: &ConversionSpec,
    converter: &dyn Converter,
    fs_ops: &dyn FsOps,
    evidence: Option<&dyn PublicationEvidence>,
) -> Result<PublishedConversion, ConversionRefusal> {
    convert_and_publish_recording_with(spec, converter, fs_ops, evidence, None)
}

/// The same publication, also responsible for the side-record it supersedes.
///
/// `superseded` is where the **previous** publication of this destination put its
/// receipt. It is removed inside the destination claim when this publication does not
/// record one of its own, and left alone when it does (a recorded receipt replaces it
/// atomically). Doing this under the claim is what makes the disposal race-free: a
/// later publication cannot slip in, record a fresh receipt, and then have it deleted
/// by this call, because no other publication can hold the destination between this
/// publication's `published` record and the removal.
pub(crate) fn convert_and_publish_recording_with(
    spec: &ConversionSpec,
    converter: &dyn Converter,
    fs_ops: &dyn FsOps,
    evidence: Option<&dyn PublicationEvidence>,
    superseded: Option<&Path>,
) -> Result<PublishedConversion, ConversionRefusal> {
    // 1. The source: absolute, real, a regular file, not a link.
    let source = identify(&spec.source, "the source")?;
    let source_metadata = fs::metadata(&source.canonical).map_err(|error| {
        ConversionRefusal::new("source_missing", format!("the source cannot be read: {error}"))
    })?;
    if !source_metadata.is_file() {
        return Err(ConversionRefusal::new(
            "source_not_a_file",
            format!("the source {} is not a regular file", source.canonical.display()),
        ));
    }
    let source_digest = sha256_of(&source.canonical).ok_or_else(|| {
        ConversionRefusal::new("source_missing", format!("the source {} cannot be hashed", source.canonical.display()))
    })?;

    // 2. The destination: absolute, inside the root, and not the source.
    let destination = destination_identity(spec)?;
    inside_root(spec, &destination)?;
    if source.same_file(&destination) {
        return Err(ConversionRefusal::new(
            "source_destination_alias",
            format!("the destination {} is the source file", destination.canonical.display()),
        ));
    }
    // The bytes the destination holds right now. They are recorded in the
    // transaction journal because they are the only proof a later recovery has that
    // the destination still holds what this conversion set out to preserve.
    let mut destination_digest: Option<String> = None;
    if let Ok(metadata) = fs::symlink_metadata(&destination.canonical) {
        if is_reparse_point(&metadata) {
            return Err(ConversionRefusal::new(
                "reparse_point",
                format!("the destination {} is a link or junction", destination.canonical.display()),
            ));
        }
        if metadata.is_dir() {
            return Err(ConversionRefusal::new(
                "destination_not_a_file",
                format!("the destination {} is a folder", destination.canonical.display()),
            ));
        }
        // Content identity: a destination holding exactly the source's bytes is
        // the source — a hard link, a copy, or a caller mistake — and replacing it
        // would destroy the input. A derived artifact never equals its source.
        let existing = sha256_of(&destination.canonical).ok_or_else(|| {
            ConversionRefusal::new(
                "destination_unreadable",
                format!(
                    "the existing destination {} cannot be hashed, so what it holds cannot be \
                     recorded or preserved safely",
                    destination.canonical.display()
                ),
            )
        })?;
        if existing == source_digest {
            return Err(ConversionRefusal::new(
                "source_destination_alias",
                format!("the destination {} holds the source's bytes", destination.canonical.display()),
            ));
        }
        destination_digest = Some(existing);
        if spec.replace == ReplacePolicy::Refuse {
            return Err(ConversionRefusal::new(
                "destination_exists",
                format!("{} already exists and this conversion may not replace it", destination.canonical.display()),
            ));
        }
    }

    // 3. Claim the destination before doing any work.
    let claim = Claim::take(fs_ops, &destination.canonical)?;

    // 3b. Whatever an earlier attempt at this destination left behind is resolved
    //     now, under this claim — the claim is the authorisation, the journal is
    //     only its record. A record that observation cannot settle refuses here,
    //     with the exact paths, before anything new is created.
    recover_transaction(fs_ops, &destination.canonical, &claim)?;

    // 4. The converter writes only to the staging path, exclusively created here.
    let staging = staging_path(&destination.canonical)?;
    fs_ops.reserve(&staging).map_err(|error| {
        ConversionRefusal::new("staging_unavailable", format!("the staging file could not be created: {error}"))
    })?;
    let cleanup = StagingCleanup { path: staging.clone() };

    let result = converter.convert(&ConversionInput { source: &source.canonical, staging: &staging });
    if let Err(detail) = result {
        return Err(ConversionRefusal::new("converter_failed", detail));
    }

    // 5. Validate the artifact the converter claims to have produced.
    let artifact = fs::symlink_metadata(&staging).map_err(|error| {
        ConversionRefusal::new("staging_missing", format!("the converter produced no artifact: {error}"))
    })?;
    if is_reparse_point(&artifact) {
        return Err(ConversionRefusal::new(
            "staging_reparse",
            "the converter produced a link instead of a file",
        ));
    }
    if !artifact.is_file() {
        return Err(ConversionRefusal::new("staging_not_a_file", "the converter produced no regular file"));
    }
    if artifact.len() == 0 {
        return Err(ConversionRefusal::new("staging_empty", "the converter produced an empty file"));
    }
    let staging_canonical = fs::canonicalize(&staging).map_err(|error| {
        ConversionRefusal::new("staging_missing", format!("the artifact cannot be resolved: {error}"))
    })?;
    if staging_canonical != staging {
        return Err(ConversionRefusal::new(
            "staging_outside",
            format!("the converter wrote {} instead of the staging path", staging_canonical.display()),
        ));
    }
    let digest = sha256_of(&staging).ok_or_else(|| {
        ConversionRefusal::new("staging_unreadable", "the produced artifact cannot be hashed")
    })?;

    // 6. The source must be the one that was converted.
    let after = sha256_of(&source.canonical).ok_or_else(|| {
        ConversionRefusal::new("source_changed", "the source disappeared during the conversion")
    })?;
    if after != source_digest {
        return Err(ConversionRefusal::new(
            "source_changed",
            "the source changed while it was being converted; nothing was published",
        ));
    }

    // 7. Publication, recorded before every move. Each record is an intent written
    //    before the mutation it authorises, so a crash leaves "not yet started" or
    //    "already done" — and a later recovery tells them apart by which names
    //    exist, never by guessing which rename returned.
    let journal = transaction_journal_path(&destination.canonical);
    let mut record = Transaction {
        transaction: transaction_id(),
        operation: "convert".to_string(),
        owner: claim.owner().nonce.clone(),
        pid: claim.owner().pid,
        created: claim.owner().created,
        source: source.canonical.to_string_lossy().into_owned(),
        source_digest: source_digest.clone(),
        staging: staging.to_string_lossy().into_owned(),
        artifact_digest: digest.clone(),
        destination: destination.canonical.to_string_lossy().into_owned(),
        destination_digest: destination_digest.clone(),
        backup: None,
        generation: None,
        state: TxState::Prepared,
    };
    write_transaction(fs_ops, &journal, &record)?;

    let mut backup = None;
    if spec.replace == ReplacePolicy::ReplaceDerived && destination.canonical.exists() {
        // The reservation is recorded before it exists (F2R-5), so a crash that leaves
        // an empty `{name}.bak.N` leaves a record naming exactly that generation.
        let mut reserve_generation = |generation: usize| -> Result<(), ConversionRefusal> {
            record.backup = Some(
                backup_name(&destination.canonical, generation)
                    .to_string_lossy()
                    .into_owned(),
            );
            record.generation = Some(generation);
            record.state = TxState::Reserved;
            write_transaction(fs_ops, &journal, &record)
        };
        let backup_path = match allocate_backup_path(
            fs_ops,
            &destination.canonical,
            &mut reserve_generation,
        ) {
            Ok(path) => path,
            Err(refusal) => {
                let _ = fs_ops.remove(&journal);
                return Err(refusal);
            }
        };
        let Some(generation) = generation_of(&destination.canonical, &backup_path) else {
            // Not a name this destination's allocator produces: nothing is moved.
            let _ = fs_ops.remove(&backup_path);
            let _ = fs_ops.remove(&journal);
            return Err(ConversionRefusal::new(
                "backup_failed",
                format!(
                    "the allocated backup name {} does not encode a generation for {}",
                    backup_path.display(),
                    destination.canonical.display()
                ),
            ));
        };
        if record.generation != Some(generation) {
            // Attribution depends on the record and the reservation naming one
            // generation. If they disagree, nothing may be published on a guess.
            let _ = fs_ops.remove(&backup_path);
            let _ = fs_ops.remove(&journal);
            return Err(ConversionRefusal::new(
                "backup_failed",
                format!(
                    "the reservation at {} does not match the generation the journal recorded, so \
                     it was dropped and nothing was moved",
                    backup_path.display()
                ),
            ));
        }
        if let Err(error) = fs_ops.rename(&destination.canonical, &backup_path) {
            // The reservation is ours and still empty: drop it, so a failed
            // preservation leaves no placeholder that looks like a generation.
            let cleanup = fs_ops.remove(&backup_path);
            let residue = match cleanup {
                Ok(()) => String::new(),
                Err(error) => format!(
                    "; the empty reservation at {} could not be removed either: {error}",
                    backup_path.display()
                ),
            };
            let _ = fs_ops.remove(&journal);
            return Err(ConversionRefusal::new(
                "backup_failed",
                format!(
                    "the previous destination could not be preserved at {}: {error}{residue}",
                    backup_path.display()
                ),
            ));
        }
        backup = Some(backup_path);
    }
    record.state = TxState::Publishing;
    if let Err(refusal) = write_transaction(fs_ops, &journal, &record) {
        // Publishing without a record of it is the state F3 exists to prevent: put
        // the previous destination back and refuse.
        if let Some(previous) = backup.take() {
            let _ = fs_ops.relocate(&previous, &destination.canonical);
        }
        let _ = fs_ops.remove(&journal);
        return Err(refusal);
    }
    if let Err(error) = fs_ops.rename(&staging, &destination.canonical) {
        if let Some(previous) = backup.take() {
            match fs_ops.relocate(&previous, &destination.canonical) {
                Ok(()) => {
                    let _ = fs_ops.remove(&journal);
                    return Err(ConversionRefusal::new(
                        "publish_failed",
                        format!(
                            "the artifact could not be published at {}: {error}; the previous \
                             destination was restored from {} and nothing was published",
                            destination.canonical.display(),
                            previous.display()
                        ),
                    ));
                }
                Err(restore_error) => {
                    // The destination stays absent and the bytes stay in the backup,
                    // and the record stays behind: the next conversion restores them
                    // from it instead of guessing.
                    return Err(ConversionRefusal::new(
                        "publish_failed",
                        format!(
                            "the artifact could not be published at {}: {error}; restoring the \
                             previous destination from {} also failed: {restore_error}; the \
                             previous bytes remain at {} and were not deleted",
                            destination.canonical.display(),
                            previous.display(),
                            previous.display()
                        ),
                    ));
                }
            }
        }
        let _ = fs_ops.remove(&journal);
        return Err(ConversionRefusal::new(
            "publish_failed",
            format!("the artifact could not be published at {}: {error}", destination.canonical.display()),
        ));
    }
    // 8. The publication is verified where it now **is**. The staging validation and
    //    its digest are the expectation, never the evidence: between the rename and
    //    this point the destination is an ordinary file that anything else on the
    //    machine can replace, truncate, move or delete, so it is resolved again,
    //    inspected again and re-hashed.
    let verification = verify_destination(fs_ops, &destination, artifact.len(), &digest);
    record.state = TxState::Published;
    // The publication has happened. A record that cannot be finalised is reported —
    // `record_finalised` is false — instead of being swallowed, while the bytes stay
    // published and no later recovery rolls them back. A destination that could not be
    // verified is published for exactly the same reason, and the difference is carried
    // in `verified` rather than repaired by rolling back.
    let record_finalised = write_transaction(fs_ops, &journal, &record).is_ok();
    // The publication is a fact from here on, so its side-record may be written.
    // This is the only safe point: the destination is published and verified, the
    // record of it is known to be durable or not, the claim is still held, and the
    // journal is still on disk. A record written any earlier could describe bytes
    // that a rollback still owns; a record written any later would be outside the
    // claim, where a newer publication could replace the destination first.
    let published = PublishedConversion {
        destination: destination.canonical.clone(),
        source: source.canonical.clone(),
        source_digest: source_digest.clone(),
        backup: backup.clone(),
        bytes: artifact.len(),
        digest: digest.clone(),
        record_finalised,
        verified: verification.is_ok(),
        transaction: record.transaction.clone(),
        evidence: EvidenceOutcome::NotApplicable,
    };
    let evidence = match (verification.as_ref(), evidence) {
        // A receipt is evidence *about* an artifact. When the artifact at the
        // destination is not the one that was staged, no receipt may be recorded for
        // it at all: the publication is reported as unverified instead of being
        // described by a receipt that would be false.
        (Err(problem), _) => EvidenceOutcome::NotRecorded(format!(
            "the published artifact could not be verified at its destination after \
             publication, so no receipt was recorded for it: {problem}"
        )),
        (Ok(()), Some(encoder)) => record_evidence(encoder, fs_ops, &published),
        (Ok(()), None) => EvidenceOutcome::NotApplicable,
    };
    // The claim is still held here, and it is held until this function returns, so the
    // disposal of a superseded receipt and the publication it belongs to are one
    // exclusive operation on this destination.
    let evidence = discard_superseded_evidence(fs_ops, &destination, superseded, evidence);
    let _ = fs_ops.remove(&journal);
    cleanup.disarm();

    Ok(PublishedConversion { evidence, ..published })
}

/// Re-observe the artifact at its **final destination** and prove it is the one this
/// publication staged.
///
/// Four questions, in the order that costs least and proves most:
///
/// 1. does the destination path still resolve, and to the destination this conversion
///    claimed (the same canonical identity every other step uses)?
/// 2. can what is there be re-read at all — a read that fails is not a verification;
/// 3. is it a regular file, of exactly the size that was staged;
/// 4. does it hash to exactly the digest that was staged.
///
/// All four are answered from the destination, not from the staging path and not from
/// the digest taken before the rename. The staging values are passed in as the
/// *expectation* only.
fn verify_destination(
    fs_ops: &dyn FsOps,
    destination: &Identity,
    expected_len: u64,
    expected_digest: &str,
) -> Result<(), String> {
    let observed = identify(&destination.canonical, "the published destination").map_err(|refusal| {
        format!(
            "the published destination {} could not be resolved again: {}",
            destination.canonical.display(),
            refusal.detail
        )
    })?;
    if !observed.same_file(destination) {
        return Err(format!(
            "the published path {} now resolves to {}, which is not the destination this \
             conversion claimed",
            destination.canonical.display(),
            observed.canonical.display()
        ));
    }
    let artifact = fs_ops.observe_artifact(&observed.canonical).map_err(|error| {
        format!(
            "the published artifact at {} could not be read: {error}",
            observed.canonical.display()
        )
    })?;
    if !artifact.regular {
        return Err(format!(
            "the published path {} is not a regular file",
            observed.canonical.display()
        ));
    }
    if artifact.len != expected_len {
        return Err(format!(
            "the published artifact at {} is {} bytes, not the {} bytes that were staged",
            observed.canonical.display(),
            artifact.len,
            expected_len
        ));
    }
    match artifact.digest.as_deref() {
        Some(digest) if digest == expected_digest => Ok(()),
        Some(digest) => Err(format!(
            "the published artifact at {} hashes to {digest}, not the staged {expected_digest}",
            observed.canonical.display()
        )),
        None => Err(format!(
            "the published artifact at {} could not be hashed",
            observed.canonical.display()
        )),
    }
}

/// Write the publication's side-record, or report why it could not be written.
///
/// Every failure is returned as [`EvidenceOutcome::NotRecorded`]: the publication has
/// already happened and verified, so a record that cannot be written is reported, not
/// turned into a failed conversion and never rolled back.
fn record_evidence(
    encoder: &dyn PublicationEvidence,
    fs_ops: &dyn FsOps,
    published: &PublishedConversion,
) -> EvidenceOutcome {
    let (path, text) = match encoder.encode(published) {
        Ok(pair) => pair,
        Err(reason) => return EvidenceOutcome::NotRecorded(reason),
    };
    // Resolved and proven distinct from everything this publication owns **before**
    // any temporary file exists, so a refused receipt cannot touch a byte: not the
    // source, not the preserved backup, not the destination, not a journal or a claim.
    let path = match evidence_path(published, &path) {
        Ok(path) => path,
        Err(problem) => return EvidenceOutcome::NotRecorded(problem),
    };
    match fs_ops.publish_evidence(&path, &text) {
        Ok(()) => EvidenceOutcome::Recorded,
        Err(error) => EvidenceOutcome::NotRecorded(format!(
            "the publication evidence at {} could not be written: {error}",
            path.display()
        )),
    }
}

/// Remove the receipt a superseded publication left behind, inside this publication's
/// destination claim.
///
/// Called only from the successful publication path, after the receipt attempt, while
/// the claim that authorised both is still held. Three properties follow from that
/// placement and are the whole point of it:
///
/// * a receipt this publication recorded is left exactly where it was written — the
///   write replaced the old one atomically, so there is nothing to remove;
/// * a receipt this publication did **not** record (no evidence requested, encoder
///   refused, path refused, write failed) is removed before the claim is released, so
///   no later publication can record a fresh receipt in that window and then have it
///   deleted here;
/// * a removal that cannot be done leaves the old receipt where it is — never the
///   destination, its backup or the journal — and is reported in the outcome instead
///   of failing a publication that has already happened and verified.
///
/// The path is re-validated with the same identity and namespace rules the receipt
/// write obeys, so this can only ever delete a side-record of *this* destination, never
/// the destination itself, a backup, a journal or a claim.
fn discard_superseded_evidence(
    fs_ops: &dyn FsOps,
    destination: &Identity,
    superseded: Option<&Path>,
    outcome: EvidenceOutcome,
) -> EvidenceOutcome {
    let Some(superseded) = superseded else {
        return outcome;
    };
    if matches!(outcome, EvidenceOutcome::Recorded) {
        return outcome;
    }
    let identity = match evidence_identity(superseded, &destination.canonical) {
        Ok(identity) => identity,
        Err(problem) => return superseded_evidence_outcome(outcome, problem),
    };
    if let Some(problem) = evidence_name_problem(&destination.canonical, &identity) {
        return superseded_evidence_outcome(outcome, problem);
    }
    match fs_ops.remove(&identity.canonical) {
        Ok(()) => outcome,
        // Nothing was there: the publication had no receipt of its own to supersede.
        Err(error) if error.kind() == ErrorKind::NotFound => outcome,
        Err(error) => superseded_evidence_outcome(
            outcome,
            format!(
                "the superseded receipt {} could not be removed: {error}",
                identity.canonical.display()
            ),
        ),
    }
}

/// Fold a disposal problem into the evidence outcome without touching the publication.
///
/// `NotApplicable` becomes `NotRecorded` because the filesystem now holds a receipt this
/// publication did not write: reporting "no evidence was requested" while an older
/// receipt still sits beside the artifact would be the one thing the outcome must never
/// do — describe the evidence state as cleaner than it is.
fn superseded_evidence_outcome(outcome: EvidenceOutcome, problem: String) -> EvidenceOutcome {
    match outcome {
        EvidenceOutcome::Recorded => EvidenceOutcome::Recorded,
        EvidenceOutcome::NotRecorded(reason) => EvidenceOutcome::NotRecorded(format!("{reason}; {problem}")),
        EvidenceOutcome::NotApplicable => EvidenceOutcome::NotRecorded(format!(
            "no evidence was recorded for this publication; {problem}"
        )),
    }
}

/// The canonical path a receipt may be written at, or why it may not be written.
///
/// A side-record may sit beside the destination, but never *on* it, never on the file
/// it was derived from, never on the preserved backup, and never inside the
/// journal/claim/allocation/staging namespace: those names are the authority recovery
/// reads, and evidence must not be able to become — or overwrite — one of them.
///
/// The question is answered from identity, not from spelling. The parent is compared
/// canonically, the name after Windows normalisation, and an existing file at the path
/// physically (volume serial and file index), so a hard link, a junction, a case
/// variant or a stray `..` cannot smuggle a receipt onto a file the publication
/// depends on. Anything that cannot be proven distinct is refused.
fn evidence_path(published: &PublishedConversion, path: &Path) -> Result<PathBuf, String> {
    let destination = &published.destination;
    let receipt = evidence_identity(path, destination)?;
    if let Some(problem) = evidence_name_problem(destination, &receipt) {
        return Err(problem);
    }
    // Every name the transaction derives under one identity. Compared through that
    // identity, so a case, trailing-dot or relative spelling of one of them is the
    // same file and never a new destination for a receipt.
    for (what, owned) in [
        ("the published destination", destination.clone()),
        ("the transaction journal", transaction_journal_path(destination)),
        ("the generation journal", journal_path(destination)),
        ("the allocation lock", allocation_lock_path(destination)),
        ("the destination claim", claim_path(destination)),
    ] {
        if same_path(&receipt.canonical, &owned) {
            return Err(format!(
                "the evidence path {} is {what}, which the conversion contract owns",
                receipt.canonical.display()
            ));
        }
    }
    // The files that exist in their own right rather than under a derived name: the
    // source this publication actually converted, and the backup it preserved. When
    // either cannot be identified the receipt is refused, because it cannot be shown
    // to be a different file.
    match identify(&published.source, "the source") {
        Ok(source) if source.same_file(&receipt) => {
            return Err(format!(
                "the evidence path {} is the source {} this publication converted",
                receipt.canonical.display(),
                source.canonical.display()
            ));
        }
        Ok(_) => {}
        Err(refusal) => {
            return Err(format!(
                "the evidence path {} cannot be compared with the source: {refusal}",
                receipt.canonical.display()
            ));
        }
    }
    if let Some(backup) = &published.backup {
        match identify(backup, "the preserved backup") {
            Ok(identity) if identity.same_file(&receipt) => {
                return Err(format!(
                    "the evidence path {} is the preserved backup {}",
                    receipt.canonical.display(),
                    identity.canonical.display()
                ));
            }
            Ok(_) => {}
            Err(refusal) => {
                return Err(format!(
                    "the evidence path {} cannot be compared with the preserved backup at {}: \
                     {refusal}",
                    receipt.canonical.display(),
                    backup.display()
                ));
            }
        }
    }
    evidence_occupant_problem(published, &receipt)?;
    Ok(receipt.canonical)
}

/// Resolve a receipt path to an identity without requiring it to exist yet.
///
/// A receipt is normally a *new* name, so it cannot be `identify`d the way an existing
/// file is. What is proven instead: an absolute path, no link or junction anywhere on
/// the way, a parent that resolves to the destination's own folder, and a name Windows
/// resolves exactly as written. The returned identity is the path the write uses, so
/// no relative component survives into the write.
fn evidence_identity(path: &Path, destination: &Path) -> Result<Identity, String> {
    if !path.is_absolute() {
        return Err(format!(
            "the evidence path {} is relative, so its identity depends on the working directory",
            path.display()
        ));
    }
    if is_device_namespace(path) {
        return Err(format!(
            "the evidence path {} uses the device namespace, which names a device rather than a \
             file, so no identity can be established for it",
            path.display()
        ));
    }
    // The canonical destination is a `\\?\` path on Windows, so the receipt path built
    // from it carries that prefix and must be accepted. It is accepted only with a name
    // Win32 would not have changed: in the extended-length namespace trailing dots and
    // spaces are significant, so a name that has them names a *different* file from the
    // one the normalised identity describes, and is refused rather than guessed at.
    if is_verbatim_namespace(path) {
        let raw = path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        if raw != raw.trim_end_matches(['.', ' ']) {
            return Err(format!(
                "the evidence path {} ends in a dot or space inside the extended-length \
                 namespace, where Windows does not trim it, so the identity this contract's \
                 normalisation describes cannot be established",
                path.display()
            ));
        }
    }
    refuse_reparse_ancestors(path, "the evidence path").map_err(|refusal| format!("{refusal}"))?;
    let parent = path.parent().ok_or_else(|| {
        format!(
            "the evidence path {} has no parent folder, so it has no sibling namespace",
            path.display()
        )
    })?;
    let canonical_parent = fs::canonicalize(parent).map_err(|error| {
        format!(
            "the evidence folder {} cannot be resolved, so the receipt's identity cannot be \
             established: {error}",
            parent.display()
        )
    })?;
    let destination_parent = destination.parent().ok_or_else(|| {
        "the destination has no parent folder, so it has no sibling namespace".to_string()
    })?;
    if !same_path(&canonical_parent, destination_parent) {
        return Err(format!(
            "the evidence path {} is not beside the destination",
            path.display()
        ));
    }
    let name = normalized_file_name(path, "the evidence path")
        .map_err(|refusal| format!("{refusal}"))?;
    let canonical = canonical_parent.join(&name);
    // Normalisation is a name operation, never a redirect: the result must still be a
    // direct child of the verified parent. Anything else would write elsewhere.
    if canonical.parent() != Some(canonical_parent.as_path()) {
        return Err(format!(
            "normalising the evidence path {} moved it out of its verified folder {}",
            path.display(),
            canonical_parent.display()
        ));
    }
    Ok(Identity::new(canonical))
}

/// The names this contract owns for one destination.
///
/// A side-record may sit beside the destination, but never *on* it and never inside
/// the journal/claim/allocation/staging namespace: those names are the authority
/// recovery reads, and evidence must not be able to become one of them.
fn evidence_name_problem(destination: &Path, receipt: &Identity) -> Option<String> {
    let destination_name = destination
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = receipt
        .canonical
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some(suffix) = name.strip_prefix(&destination_name) else {
        return Some(format!(
            "the evidence path {} is not a derivative of {}",
            receipt.canonical.display(),
            destination_name
        ));
    };
    if suffix.is_empty()
        || name.starts_with('.')
        || suffix.starts_with(".bak")
        || suffix.starts_with(".conversion")
    {
        return Some(format!(
            "the evidence path {} is inside the conversion contract's own namespace",
            receipt.canonical.display()
        ));
    }
    None
}

/// What is already at the receipt path, if anything.
///
/// A fresh name is fine. An existing *regular file* is fine too — a receipt is
/// replaced in place — but only once it is proven not to be one of the files this
/// publication depends on. A canonical path cannot tell a hard link from a copy, so
/// the physical identity is compared; when any of those identities cannot be
/// established the receipt is refused, because a receipt that cannot be proven
/// distinct must not be written.
fn evidence_occupant_problem(published: &PublishedConversion, receipt: &Identity) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(&receipt.canonical) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "the evidence path {} cannot be inspected, so it cannot be proven distinct from \
                 the publication's own files: {error}",
                receipt.canonical.display()
            ));
        }
    };
    // Checked again after resolution, because the name could have been replaced by a
    // link between the two observations.
    if is_reparse_point(&metadata) {
        return Err(format!(
            "the evidence path {} is a link or junction, so it cannot be written safely",
            receipt.canonical.display()
        ));
    }
    if metadata.is_dir() {
        return Err(format!(
            "the evidence path {} is a folder, not a receipt file",
            receipt.canonical.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "the evidence path {} is not a regular file",
            receipt.canonical.display()
        ));
    }
    let existing = file_identity(&receipt.canonical).ok_or_else(|| {
        format!(
            "the identity of the existing file {} cannot be established, so it cannot be proven \
             distinct from the source, the destination or the preserved backup",
            receipt.canonical.display()
        )
    })?;
    let mut depended_on: Vec<(&str, &Path)> = vec![
        ("the source this publication converted", published.source.as_path()),
        ("the published destination", published.destination.as_path()),
    ];
    if let Some(backup) = &published.backup {
        depended_on.push(("the preserved backup", backup.as_path()));
    }
    for (what, owned) in depended_on {
        match file_identity(owned) {
            Some(identity) if identity == existing => {
                return Err(format!(
                    "the evidence path {} is the same physical file as {what} {}",
                    receipt.canonical.display(),
                    owned.display()
                ));
            }
            Some(_) => {}
            None => {
                return Err(format!(
                    "the identity of {what} {} cannot be established, so the evidence path {} \
                     cannot be proven distinct from it",
                    owned.display(),
                    receipt.canonical.display()
                ));
            }
        }
    }
    Ok(())
}

/// Remove a staging file on any path that does not publish it. It only ever holds
/// a path the contract itself created, so this cannot delete a user file.
struct StagingCleanup {
    path: PathBuf,
}

impl StagingCleanup {
    fn disarm(mut self) {
        self.path = PathBuf::new();
    }
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// The engine step, as a seam: derive `source` into **exactly** `output`.
///
/// A derivation may write nothing else and may delete nothing: it receives a path
/// the contract created and owns. The Blender implementation is one of these; the
/// adapter tests inject a fake.
pub trait FbxDerivation {
    fn derive(&self, source: &Path, output: &Path) -> Result<(), String>;
}

/// The real derivation: the existing Blender invocation, aimed at the given path.
pub struct BlenderFbxDerivation;

impl FbxDerivation for BlenderFbxDerivation {
    fn derive(&self, source: &Path, output: &Path) -> Result<(), String> {
        crate::asset_delivery::convert_glb_to_fbx_at(source, output)
    }
}

/// The adapter: turns a derivation into a [`Converter`].
///
/// It removes only the empty staging file the contract handed it (the Blender
/// script is invoked with no pre-existing output, exactly as before), never the
/// destination, and never derives or renames any path of its own.
pub struct FbxConverter<D: FbxDerivation> {
    pub derivation: D,
}

impl<D: FbxDerivation> Converter for FbxConverter<D> {
    fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String> {
        // The contract created this file empty and exclusively; the script expects
        // to create its output, not to overwrite one. Removing it here touches only
        // the contract's own staging path.
        match fs::remove_file(input.staging) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("the staging file could not be cleared: {error}"));
            }
        }
        self.derivation.derive(input.source, input.staging)
    }
}

impl<D: FbxDerivation> FbxConverter<D> {
    /// Derive, publish and return the **publication result**, record state attached.
    ///
    /// This is the adapter's result entry point. The legacy derivation seam returns
    /// `Result<PathBuf, String>`, which has nowhere to put [`PublishedConversion`]'s
    /// record state; going through here is what makes the distinction impossible to
    /// drop by accident.
    pub fn publish(
        &self,
        spec: &ConversionSpec,
    ) -> Result<PublishedConversion, ConversionRefusal> {
        convert_and_publish(spec, self)
    }
}

/// The real converter, with the Blender derivation.
pub type BlenderFbxConverter = FbxConverter<BlenderFbxDerivation>;

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox {
        root: PathBuf,
    }

    impl Sandbox {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "nexora-conversion-{name}-{}-{}",
                std::process::id(),
                STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("project").join("out")).expect("sandbox");
            Self { root }
        }

        fn project(&self) -> PathBuf {
            self.root.join("project")
        }

        fn source(&self) -> PathBuf {
            let path = self.project().join("master.glb");
            fs::write(&path, b"glb-bytes").expect("source");
            path
        }

        fn spec(&self, source: PathBuf, destination: PathBuf, replace: ReplacePolicy) -> ConversionSpec {
            ConversionSpec { root: self.project(), source, destination, replace }
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// Writes fixed bytes to the staging path. Deterministic, no engine.
    struct FakeConverter {
        bytes: Vec<u8>,
        fail: bool,
        write_elsewhere: Option<PathBuf>,
        touch_source: bool,
    }

    impl FakeConverter {
        fn ok() -> Self {
            Self { bytes: b"fbx-derived".to_vec(), fail: false, write_elsewhere: None, touch_source: false }
        }
    }

    impl Converter for FakeConverter {
        fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String> {
            if self.fail {
                // A failed converter may leave a partial file behind; the contract
                // must clean it and leave the destination alone.
                let _ = fs::write(input.staging, b"partial");
                return Err("the fake converter refused".into());
            }
            if let Some(elsewhere) = &self.write_elsewhere {
                fs::write(elsewhere, b"elsewhere").expect("elsewhere");
                return Ok(());
            }
            if self.touch_source {
                fs::write(input.source, b"changed-during-conversion").expect("mutate");
            }
            fs::write(input.staging, &self.bytes).expect("staging");
            Ok(())
        }
    }

    fn codes(result: Result<PublishedConversion, ConversionRefusal>) -> &'static str {
        match result {
            Ok(_) => "ok",
            Err(refusal) => refusal.code,
        }
    }

    #[test]
    fn a_conversion_publishes_exactly_the_staged_artifact() {
        let sandbox = Sandbox::new("happy");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let published = convert_and_publish(
            &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        )
        .expect("published");
        assert_eq!(fs::read(&published.destination).unwrap(), b"fbx-derived");
        assert_eq!(published.destination, fs::canonicalize(&destination).unwrap());
        assert_eq!(published.backup, None);
        assert_eq!(published.bytes, 11);
        assert_eq!(fs::read(&source).unwrap(), b"glb-bytes", "the source is untouched");
        assert!(published.digest.starts_with("sha256:") || published.digest.len() == 64);
        // No staging or claim files survive a successful conversion.
        let leftovers: Vec<_> = fs::read_dir(sandbox.project().join("out"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("conversion"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    }

    #[test]
    fn the_source_can_never_be_the_destination() {
        let sandbox = Sandbox::new("alias-self");
        let source = sandbox.source();
        let result = convert_and_publish(
            &sandbox.spec(source.clone(), source.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "source_destination_alias");
        assert_eq!(fs::read(&source).unwrap(), b"glb-bytes");
    }

    #[test]
    fn case_and_trailing_dot_aliases_are_the_same_destination() {
        let sandbox = Sandbox::new("alias-case");
        let source = sandbox.source();
        let destination = sandbox.project().join("MASTER.GLB");
        // Windows would resolve MASTER.GLB to master.glb: same file, so refused.
        if cfg!(windows) {
            let result = convert_and_publish(
                &sandbox.spec(source, destination, ReplacePolicy::ReplaceDerived),
                &FakeConverter::ok(),
            );
            assert_eq!(codes(result), "source_destination_alias");
        }
    }

    #[test]
    fn a_dotdot_alias_resolves_to_the_same_file() {
        let sandbox = Sandbox::new("alias-dotdot");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("..").join("master.glb");
        let result = convert_and_publish(
            &sandbox.spec(source, destination, ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "source_destination_alias");
    }

    #[test]
    fn hard_links_to_the_source_are_refused_when_the_filesystem_reports_identity() {
        let sandbox = Sandbox::new("alias-hardlink");
        let source = sandbox.source();
        let link = sandbox.project().join("out").join("linked.fbx");
        if fs::hard_link(&source, &link).is_err() {
            return; // the filesystem refuses hard links; nothing to prove here
        }
        let result = convert_and_publish(
            &sandbox.spec(source.clone(), link.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "source_destination_alias");
        assert_eq!(fs::read(&source).unwrap(), b"glb-bytes");
    }

    #[test]
    fn a_relative_source_is_refused_before_anything_is_written() {
        let sandbox = Sandbox::new("relative");
        let destination = sandbox.project().join("out").join("x.fbx");
        let result = convert_and_publish(
            &sandbox.spec(PathBuf::from("master.glb"), destination, ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "relative_path");
        assert!(!sandbox.project().join("out").join("x.fbx").exists());
    }

    #[test]
    fn a_destination_outside_the_project_is_refused() {
        let sandbox = Sandbox::new("outside");
        let source = sandbox.source();
        let destination = sandbox.root.join("outside.fbx");
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "outside_root");
        assert!(!destination.exists());
    }

    #[test]
    fn a_missing_destination_folder_is_refused_rather_than_created() {
        let sandbox = Sandbox::new("missing-parent");
        let source = sandbox.source();
        let destination = sandbox.project().join("nowhere").join("x.fbx");
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "destination_parent_missing");
        assert!(!sandbox.project().join("nowhere").exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_destination_folder_is_refused() {
        let sandbox = Sandbox::new("junction");
        let source = sandbox.source();
        let real = sandbox.project().join("real");
        fs::create_dir_all(&real).unwrap();
        let link = sandbox.project().join("linked");
        let failed = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .map(|output| !output.status.success())
            .unwrap_or(true);
        if failed || !link.exists() {
            return; // junctions unavailable here; the symlink test still covers links
        }
        let destination = link.join("x.fbx");
        let result = convert_and_publish(
            &sandbox.spec(source, destination, ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "reparse_point");
        assert!(!real.join("x.fbx").exists(), "nothing is written through the junction");
    }

    #[cfg(windows)]
    #[test]
    fn a_symlinked_source_is_refused() {
        let sandbox = Sandbox::new("symlink");
        let source = sandbox.source();
        let link = sandbox.project().join("source-link.glb");
        if std::os::windows::fs::symlink_file(&source, &link).is_err() {
            return; // creating symlinks needs a privilege this machine may not have
        }
        let destination = sandbox.project().join("out").join("x.fbx");
        let result = convert_and_publish(
            &sandbox.spec(link, destination, ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "reparse_point");
    }

    #[test]
    fn an_existing_destination_is_refused_under_the_default_policy() {
        let sandbox = Sandbox::new("collision");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"user-output").unwrap();
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "destination_exists");
        assert_eq!(fs::read(&destination).unwrap(), b"user-output");
    }

    #[test]
    fn replacing_a_derived_output_preserves_the_previous_bytes_as_a_backup() {
        let sandbox = Sandbox::new("replace");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"older-derivation").unwrap();
        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("published");
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        let backup = published.backup.expect("a backup is kept");
        assert_eq!(fs::read(&backup).unwrap(), b"older-derivation");
    }

    #[test]
    fn a_converter_failure_leaves_the_destination_and_the_source_untouched() {
        let sandbox = Sandbox::new("fail");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"kept").unwrap();
        let mut failing = FakeConverter::ok();
        failing.fail = true;
        let result = convert_and_publish(
            &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &failing,
        );
        assert_eq!(codes(result), "converter_failed");
        assert_eq!(fs::read(&destination).unwrap(), b"kept");
        assert_eq!(fs::read(&source).unwrap(), b"glb-bytes");
        let leftovers: Vec<_> = fs::read_dir(sandbox.project().join("out"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("conversion"))
            .collect();
        assert!(leftovers.is_empty(), "partial output was left behind: {leftovers:?}");
    }

    #[test]
    fn an_empty_artifact_is_refused_as_partial_output() {
        let sandbox = Sandbox::new("empty");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let mut empty = FakeConverter::ok();
        empty.bytes = Vec::new();
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &empty,
        );
        assert_eq!(codes(result), "staging_empty");
        assert!(!destination.exists());
    }

    #[test]
    fn a_converter_that_writes_elsewhere_produces_no_artifact_and_no_publish() {
        let sandbox = Sandbox::new("elsewhere");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let mut sneaky = FakeConverter::ok();
        sneaky.write_elsewhere = Some(sandbox.project().join("out").join("sneaky.fbx"));
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &sneaky,
        );
        // The contract's own staging file is still there and empty: refused.
        assert_eq!(codes(result), "staging_empty");
        assert!(!destination.exists());
        assert!(sandbox.project().join("out").join("sneaky.fbx").exists());
    }

    #[test]
    fn a_source_changed_during_conversion_is_refused() {
        let sandbox = Sandbox::new("changed");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let mut mutating = FakeConverter::ok();
        mutating.touch_source = true;
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &mutating,
        );
        assert_eq!(codes(result), "source_changed");
        assert!(!destination.exists(), "nothing is published from a source that moved");
    }

    #[test]
    fn a_second_conversion_targeting_the_same_destination_is_refused() {
        let sandbox = Sandbox::new("concurrent");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let claim = Claim::take(&RealFs, &destination).expect("first claim");
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "conversion_in_progress");
        assert!(!destination.exists());
        drop(claim);
        // Once the claim is released the conversion is possible again.
        let published = convert_and_publish(
            &sandbox.spec(sandbox.source(), destination, ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        );
        assert!(published.is_ok());
    }

    #[test]
    fn a_converter_that_reports_success_without_writing_is_refused() {
        let sandbox = Sandbox::new("nofile");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        struct Silent;
        impl Converter for Silent {
            fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String> {
                fs::remove_file(input.staging).expect("the contract creates the staging file");
                Ok(())
            }
        }
        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &Silent,
        );
        assert_eq!(codes(result), "staging_missing");
        assert!(!destination.exists());
    }

    #[test]
    fn the_digest_of_the_published_bytes_is_the_digest_of_the_artifact() {
        let sandbox = Sandbox::new("digest");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &FakeConverter::ok(),
        )
        .expect("published");
        assert_eq!(Some(published.digest.clone()), sha256_of(&destination));
    }

    #[test]
    fn the_claim_is_released_even_when_the_converter_fails() {
        let sandbox = Sandbox::new("claim-release");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        let mut failing = FakeConverter::ok();
        failing.fail = true;
        let _ = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::Refuse),
            &failing,
        );
        assert!(Claim::take(&RealFs, &destination).is_ok(), "the claim leaked");
    }

    /// A derivation that records what the world looked like while it ran, so the
    /// adapter's behaviour is asserted from inside the engine step.
    struct RecordingDerivation {
        destination: PathBuf,
        bytes: Vec<u8>,
        fail: bool,
        observed: std::cell::RefCell<Vec<(PathBuf, PathBuf, Vec<u8>, bool)>>,
    }

    impl RecordingDerivation {
        fn new(destination: PathBuf, bytes: &[u8]) -> Self {
            Self {
                destination,
                bytes: bytes.to_vec(),
                fail: false,
                observed: std::cell::RefCell::new(Vec::new()),
            }
        }
    }

    impl FbxDerivation for RecordingDerivation {
        fn derive(&self, source: &Path, output: &Path) -> Result<(), String> {
            let (existed, at_derive) = match fs::read(&self.destination) {
                Ok(bytes) => (true, bytes),
                Err(_) => (false, Vec::new()),
            };
            self.observed.borrow_mut().push((
                source.to_path_buf(),
                output.to_path_buf(),
                at_derive,
                existed,
            ));
            if self.fail {
                return Err("the derivation refused".into());
            }
            fs::write(output, &self.bytes).expect("the derivation writes the staging path");
            Ok(())
        }
    }

    #[test]
    fn the_adapter_writes_only_staging_and_never_disturbs_the_destination() {
        let sandbox = Sandbox::new("adapter-preserve");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"previous-derivation").unwrap();

        let converter = FbxConverter {
            derivation: RecordingDerivation::new(destination.clone(), b"fresh-derivation"),
        };
        let published = convert_and_publish(
            &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &converter,
        )
        .expect("published");

        let observed = converter.derivation.observed.borrow();
        assert_eq!(observed.len(), 1, "the derivation must run exactly once");
        let (derived_from, derived_into, destination_at_derive, existed) = &observed[0];
        // The contract hands over canonical paths (verbatim on Windows), so compare
        // identities rather than spellings.
        assert_eq!(
            fs::canonicalize(derived_from).unwrap(),
            fs::canonicalize(&source).unwrap(),
            "the adapter derives from the verified source"
        );
        assert!(
            derived_into.file_name() != destination.file_name(),
            "the adapter must not write the destination: {}",
            derived_into.display()
        );
        assert!(
            derived_into.file_name().unwrap().to_string_lossy().contains("conversion"),
            "the adapter writes into the contract's staging file: {}",
            derived_into.display()
        );
        assert!(*existed, "the destination existed while the adapter ran");
        assert_eq!(
            destination_at_derive, b"previous-derivation",
            "the destination was byte-identical while the adapter prepared its output"
        );

        // And the contract then did its own job: preserve the old bytes, publish the new.
        assert_eq!(fs::read(&destination).unwrap(), b"fresh-derivation");
        let backup = published.backup.expect("the previous output is preserved");
        assert_eq!(fs::read(&backup).unwrap(), b"previous-derivation");
    }

    #[test]
    fn a_failing_derivation_leaves_the_destination_byte_identical() {
        let sandbox = Sandbox::new("adapter-fail");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"previous-derivation").unwrap();
        let mut derivation = RecordingDerivation::new(destination.clone(), b"unused");
        derivation.fail = true;

        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FbxConverter { derivation },
        );

        assert_eq!(codes(result), "converter_failed");
        assert_eq!(fs::read(&destination).unwrap(), b"previous-derivation");
        assert!(
            !destination.with_file_name("master.fbx.0.bak").exists(),
            "a failed derivation must not leave a backup it did not make"
        );
        let leftovers: Vec<_> = fs::read_dir(sandbox.project().join("out"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("conversion"))
            .collect();
        assert!(leftovers.is_empty(), "staging was left behind: {leftovers:?}");
    }

    #[test]
    fn the_adapter_clears_the_contract_staging_file_before_deriving() {
        // The legacy script is invoked with no pre-existing output; the adapter is
        // the only thing that may remove the empty staging file, and it does so
        // before the derivation runs.
        let sandbox = Sandbox::new("adapter-clear");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        struct ExistenceProbe {
            seen: std::cell::Cell<Option<bool>>,
        }
        impl FbxDerivation for ExistenceProbe {
            fn derive(&self, _source: &Path, output: &Path) -> Result<(), String> {
                self.seen.set(Some(output.exists()));
                fs::write(output, b"fresh-derivation").expect("derive");
                Ok(())
            }
        }
        let converter = FbxConverter {
            derivation: ExistenceProbe { seen: std::cell::Cell::new(None) },
        };
        convert_and_publish(
            &sandbox.spec(source, destination, ReplacePolicy::Refuse),
            &converter,
        )
        .expect("published");
        assert_eq!(
            converter.derivation.seen.get(),
            Some(false),
            "the derivation must start with no pre-existing output"
        );
    }

    #[test]
    fn repeated_replacement_keeps_every_generation_byte_identical() {
        let sandbox = Sandbox::new("generations");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"generation-0").unwrap();

        let mut backups = Vec::new();
        for generation in 1..=3u8 {
            let mut converter = FakeConverter::ok();
            converter.bytes = format!("generation-{generation}").into_bytes();
            let published = convert_and_publish(
                &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::ReplaceDerived),
                &converter,
            )
            .unwrap_or_else(|refusal| panic!("generation {generation} refused: {refusal}"));
            backups.push(published.backup.expect("each replacement preserves its predecessor"));
        }

        // The destination holds the newest bytes; every earlier generation is still
        // on disk, byte-identical, under its own name.
        assert_eq!(fs::read(&destination).unwrap(), b"generation-3");
        assert_eq!(fs::read(&backups[0]).unwrap(), b"generation-0");
        assert_eq!(fs::read(&backups[1]).unwrap(), b"generation-1");
        assert_eq!(fs::read(&backups[2]).unwrap(), b"generation-2");

        let mut names: Vec<String> = backups
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 3, "backup names must be distinct: {names:?}");
        assert!(backups[0].ends_with("master.fbx.bak"));
        assert!(backups[1].ends_with("master.fbx.bak.1"));
        assert!(backups[2].ends_with("master.fbx.bak.2"));
    }

    #[test]
    fn an_existing_backup_name_is_never_overwritten() {
        let sandbox = Sandbox::new("backup-collision");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let pre_existing = destination.with_file_name("master.fbx.bak");
        fs::write(&pre_existing, b"user-preserved-earlier").unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("published");

        assert_eq!(
            fs::read(&pre_existing).unwrap(),
            b"user-preserved-earlier",
            "a backup that already existed is not this conversion's to overwrite"
        );
        let chosen = published.backup.expect("the current output is preserved");
        assert_eq!(
            fs::canonicalize(&chosen).unwrap(),
            fs::canonicalize(destination.with_file_name("master.fbx.bak.1")).unwrap(),
            "the next free name is chosen, not the occupied one"
        );
        assert_eq!(fs::read(&chosen).unwrap(), b"current-output");
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
    }

    #[test]
    fn every_backup_name_taken_fails_closed_without_overwriting_any() {
        let sandbox = Sandbox::new("backup-exhausted");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        for attempt in 0..MAX_BACKUP_ATTEMPTS {
            let name = if attempt == 0 {
                "master.fbx.bak".to_string()
            } else {
                format!("master.fbx.bak.{attempt}")
            };
            fs::write(destination.with_file_name(name), format!("preserved-{attempt}")).unwrap();
        }

        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );

        assert_eq!(codes(result), "backup_failed");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(
            fs::read(destination.with_file_name("master.fbx.bak")).unwrap(),
            b"preserved-0"
        );
        assert_eq!(
            fs::read(destination.with_file_name(format!("master.fbx.bak.{}", MAX_BACKUP_ATTEMPTS - 1)))
                .unwrap(),
            format!("preserved-{}", MAX_BACKUP_ATTEMPTS - 1).into_bytes()
        );
    }

    #[test]
    fn a_failed_conversion_preserves_existing_backups() {
        let sandbox = Sandbox::new("backup-on-failure");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let earlier = destination.with_file_name("master.fbx.bak");
        fs::write(&earlier, b"earlier-generation").unwrap();
        let mut failing = FakeConverter::ok();
        failing.fail = true;

        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &failing,
        );

        assert_eq!(codes(result), "converter_failed");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(&earlier).unwrap(), b"earlier-generation");
        assert!(
            !destination.with_file_name("master.fbx.bak.1").exists(),
            "a refused conversion must not consume a backup name"
        );
    }

    /// What another process does to the destination in the window between the
    /// publication rename and the contract's verification of it.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Tamper {
        /// The published artifact is moved or deleted.
        Delete,
        /// Different bytes, same length: only a digest can tell.
        RewriteSameLength,
        /// Different bytes and a different length.
        Truncate,
        /// A directory where the artifact should be.
        ReplaceWithDirectory,
    }

    impl Tamper {
        fn apply(self, destination: &Path) {
            match self {
                Self::Delete => {
                    fs::remove_file(destination).expect("tamper: remove the published artifact");
                }
                Self::RewriteSameLength => {
                    let mut bytes = fs::read(destination).expect("tamper: read the published artifact");
                    bytes[0] ^= 0xff;
                    fs::write(destination, bytes).expect("tamper: rewrite the published artifact");
                }
                Self::Truncate => {
                    fs::write(destination, b"short").expect("tamper: truncate the artifact");
                }
                Self::ReplaceWithDirectory => {
                    fs::remove_file(destination).expect("tamper: remove the published artifact");
                    fs::create_dir(destination).expect("tamper: replace the artifact with a folder");
                }
            }
        }
    }

    /// An encoder that records whether it was reached at all, and where it would have
    /// written. The strongest assertion about an unverified artifact is that its
    /// receipt was never even encoded.
    struct SpyEvidence {
        path: PathBuf,
        calls: std::cell::Cell<usize>,
    }

    impl SpyEvidence {
        fn new(path: PathBuf) -> Self {
            Self { path, calls: std::cell::Cell::new(0) }
        }
    }

    impl PublicationEvidence for SpyEvidence {
        fn encode(&self, _published: &PublishedConversion) -> Result<(PathBuf, String), String> {
            self.calls.set(self.calls.get() + 1);
            Ok((self.path.clone(), "spy-receipt".to_string()))
        }
    }

    /// Real filesystem, with individual operations scripted to fail. Failures are
    /// chosen by path shape, so a test never depends on host permissions.
    struct ScriptedFs {
        inner: RealFs,
        fail_reserve: std::cell::Cell<Option<std::io::ErrorKind>>,
        fail_publish: std::cell::Cell<bool>,
        fail_publish_exclusive: std::cell::Cell<bool>,
        fail_restore: std::cell::Cell<bool>,
        fail_backup_rename: std::cell::Cell<bool>,
        fail_remove: std::cell::Cell<bool>,
        fail_state_read: std::cell::Cell<bool>,
        fail_state_write: std::cell::Cell<bool>,
        fail_published_record: std::cell::Cell<bool>,
        fail_evidence: std::cell::Cell<bool>,
        stale_state: std::cell::Cell<Option<String>>,
        /// Applied to the destination inside the publish rename, before the contract
        /// can observe it again.
        tamper_after_publish: std::cell::Cell<Option<Tamper>>,
        /// Makes the post-rename verification read itself fail.
        fail_observe: std::cell::Cell<bool>,
    }

    impl ScriptedFs {
        fn new() -> Self {
            Self {
                inner: RealFs,
                fail_reserve: std::cell::Cell::new(None),
                fail_publish: std::cell::Cell::new(false),
                fail_publish_exclusive: std::cell::Cell::new(false),
                fail_restore: std::cell::Cell::new(false),
                fail_backup_rename: std::cell::Cell::new(false),
                fail_remove: std::cell::Cell::new(false),
                fail_state_read: std::cell::Cell::new(false),
                fail_state_write: std::cell::Cell::new(false),
                fail_published_record: std::cell::Cell::new(false),
                fail_evidence: std::cell::Cell::new(false),
                stale_state: std::cell::Cell::new(None),
                tamper_after_publish: std::cell::Cell::new(None),
                fail_observe: std::cell::Cell::new(false),
            }
        }
    }

    fn named(path: &Path, needle: &str) -> bool {
        path.file_name()
            .map(|name| name.to_string_lossy().contains(needle))
            .unwrap_or(false)
    }

    impl FsOps for ScriptedFs {
        fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
            // Scoped to backup names: the staging reservation is the same operation
            // and the fault is meant for the generation the test names.
            if let Some(kind) = self.fail_reserve.get() {
                if named(candidate, ".bak") {
                    return Err(std::io::Error::new(kind, "scripted reservation failure"));
                }
            }
            self.inner.reserve(candidate)
        }

        fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
            if self.fail_evidence.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted evidence write failure",
                ));
            }
            self.inner.publish_evidence(final_path, text)
        }

        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if named(to, ".bak") && self.fail_backup_rename.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted backup rename failure",
                ));
            }
            if named(from, ".bak") && self.fail_restore.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted restore failure",
                ));
            }
            if named(from, ".conversion-") && self.fail_publish.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted publish failure",
                ));
            }
            let result = self.inner.rename(from, to);
            // The tamper runs after the rename succeeded and before the contract
            // observes the destination again: the exact window a post-rename
            // verification exists to close.
            if result.is_ok() && named(from, ".conversion-") {
                if let Some(tamper) = self.tamper_after_publish.take() {
                    tamper.apply(to);
                }
            }
            result
        }

        fn observe_artifact(
            &self,
            path: &Path,
        ) -> std::io::Result<crate::conversion_contract::ObservedArtifact> {
            if self.fail_observe.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted verification read failure",
                ));
            }
            self.inner.observe_artifact(path)
        }

        fn remove(&self, path: &Path) -> std::io::Result<()> {
            if self.fail_remove.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted remove failure",
                ));
            }
            self.inner.remove(path)
        }

        fn is_dir(&self, path: &Path) -> bool {
            self.inner.is_dir(path)
        }

        fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
            if self.fail_publish_exclusive.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted lock publication failure",
                ));
            }
            self.inner.publish_exclusive(source, link)
        }

        fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if named(from, ".bak") && self.fail_restore.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted restore failure",
                ));
            }
            self.inner.relocate(from, to)
        }

        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }

        fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
            if self.fail_state_read.get() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted journal read failure",
                ));
            }
            // A stale *generation* journal, not any record: the knob exists to lag
            // the allocation high-water behind a concurrent writer.
            let generations = path
                .file_name()
                .map(|name| name.to_string_lossy().ends_with(".generations"))
                .unwrap_or(false);
            if generations {
                if let Some(text) = self.stale_state.take() {
                    return Ok(Some(text));
                }
            }
            self.inner.read_state(path)
        }

        fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
            // Only the journal, so the fault targets one step: the owner records that
            // claim and allocation locks are published from are written normally.
            if self.fail_published_record.get() && value.contains("state=published") {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted final-record failure",
                ));
            }
            let is_journal = path
                .file_name()
                .map(|name| name.to_string_lossy().ends_with(".generations"))
                .unwrap_or(false);
            if self.fail_state_write.get() && is_journal {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted journal write failure",
                ));
            }
            self.inner.write_state(path, value)
        }
    }

    #[test]
    fn a_directory_occupying_the_first_backup_name_does_not_block_replacement() {
        let sandbox = Sandbox::new("backup-dir-occupant");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let occupied = destination.with_file_name("master.fbx.bak");
        fs::create_dir_all(&occupied).unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a directory at the first name must not block the replacement");

        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert!(occupied.is_dir(), "the occupying directory is untouched");
        let backup = published.backup.expect("the output is preserved under the next name");
        assert!(backup.ends_with("master.fbx.bak.1"), "chosen {}", backup.display());
        assert_eq!(fs::read(&backup).unwrap(), b"current-output");
    }

    #[test]
    fn a_genuine_reservation_error_fails_closed_and_names_the_candidate() {
        let sandbox = Sandbox::new("reserve-error");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let earlier = destination.with_file_name("master.fbx.bak");
        fs::write(&earlier, b"earlier-generation").unwrap();
        let scripted = ScriptedFs::new();
        scripted
            .fail_reserve
            .set(Some(std::io::ErrorKind::PermissionDenied));

        let result = convert_and_publish_with(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        );

        let refusal = result.expect_err("a non-directory reservation failure must refuse");
        assert_eq!(refusal.code, "backup_failed");
        assert!(
            refusal.detail.contains("master.fbx.bak"),
            "the detail names the candidate: {}",
            refusal.detail
        );
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(&earlier).unwrap(), b"earlier-generation");
    }

    #[test]
    fn a_failed_publish_restores_the_destination_and_frees_the_backup() {
        let sandbox = Sandbox::new("publish-restored");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_publish.set(true);

        let result = convert_and_publish_with(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        );

        let refusal = result.expect_err("the publish failure is refused");
        assert_eq!(refusal.code, "publish_failed");
        assert!(
            refusal.detail.contains("was restored"),
            "the detail says the destination was restored: {}",
            refusal.detail
        );
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert!(
            !destination.with_file_name("master.fbx.bak").exists(),
            "a successful restore moves the bytes back, leaving no backup behind"
        );
        let leftovers: Vec<_> = fs::read_dir(sandbox.project().join("out"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("conversion"))
            .collect();
        assert!(leftovers.is_empty(), "staging was left behind: {leftovers:?}");
    }

    #[test]
    fn a_failed_restore_names_the_backup_holding_the_previous_bytes() {
        let sandbox = Sandbox::new("restore-failed");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_publish.set(true);
        scripted.fail_restore.set(true);

        let result = convert_and_publish_with(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        );

        let refusal = result.expect_err("the publish failure is refused");
        assert_eq!(refusal.code, "publish_failed");
        let backup = destination.with_file_name("master.fbx.bak");
        assert!(
            refusal.detail.contains("master.fbx.bak"),
            "the detail names the preserved file: {}",
            refusal.detail
        );
        assert!(
            refusal.detail.contains("were not deleted"),
            "the detail does not claim the backup was consumed: {}",
            refusal.detail
        );
        assert!(!destination.exists(), "the destination was not restored");
        assert_eq!(
            fs::read(&backup).unwrap(),
            b"current-output",
            "the previous bytes are still there, untouched"
        );
    }

    #[test]
    fn an_unremovable_reservation_is_reported_and_leaves_no_lie() {
        let sandbox = Sandbox::new("reserve-residue");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_backup_rename.set(true);
        scripted.fail_remove.set(true);

        let result = convert_and_publish_with(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        );

        let refusal = result.expect_err("the failed preservation is refused");
        assert_eq!(refusal.code, "backup_failed");
        assert!(
            refusal.detail.contains("could not be removed either"),
            "the residue is reported, not hidden: {}",
            refusal.detail
        );
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        let residue = destination.with_file_name("master.fbx.bak");
        assert!(residue.exists(), "the unremovable reservation is still there");
        assert_eq!(fs::metadata(&residue).unwrap().len(), 0, "and it is empty");
    }

    #[test]
    fn a_restored_failure_does_not_reuse_its_generation() {
        let sandbox = Sandbox::new("no-generation-consumed");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_publish.set(true);
        let _ = convert_and_publish_with(
            &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        );

        // After the restore the name is free again, so the next conversion uses it
        // rather than leaving a gap that looks like a lost generation.
        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a second attempt succeeds");
        // The restored failure did allocate generation 0, so the name is not handed
        // out again; the second conversion takes generation 1. This assertion used to
        // require `.bak` reuse, which is exactly the F2R-4 defect.
        let backup = published.backup.expect("preserved");
        assert!(backup.ends_with("master.fbx.bak.1"), "chosen {}", backup.display());
        assert!(
            !destination.with_file_name("master.fbx.bak").exists(),
            "the restored generation is not re-created"
        );
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
    }

    #[test]
    fn backup_generations_increase_monotonically() {
        let sandbox = Sandbox::new("monotonic");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();

        let mut chosen = Vec::new();
        for _ in 0..3 {
            let published = convert_and_publish(
                &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::ReplaceDerived),
                &FakeConverter::ok(),
            )
            .expect("conversion succeeds");
            chosen.push(published.backup.expect("the output is preserved"));
        }

        assert!(chosen[0].ends_with("master.fbx.bak"), "chosen {}", chosen[0].display());
        assert!(chosen[1].ends_with("master.fbx.bak.1"), "chosen {}", chosen[1].display());
        assert!(chosen[2].ends_with("master.fbx.bak.2"), "chosen {}", chosen[2].display());
        for path in &chosen {
            assert!(path.exists(), "{} disappeared", path.display());
        }
        assert_eq!(
            fs::read_to_string(destination.with_file_name("master.fbx.bak.generations")).unwrap(),
            "2\n",
            "the journal records the highest allocated generation"
        );
    }

    #[test]
    fn a_sparse_legacy_chain_is_adopted_above_its_highest_generation() {
        let sandbox = Sandbox::new("sparse-legacy");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let sparse = destination.with_file_name("master.fbx.bak.5");
        fs::write(&sparse, b"legacy-5").unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a sparse legacy chain does not block conversion");

        let backup = published.backup.expect("preserved");
        assert!(backup.ends_with("master.fbx.bak.6"), "chosen {}", backup.display());
        assert_eq!(fs::read(&sparse).unwrap(), b"legacy-5");
        assert_eq!(
            fs::read_to_string(destination.with_file_name("master.fbx.bak.generations")).unwrap(),
            "6\n"
        );
    }

    #[test]
    fn legacy_backups_are_never_reused_or_overwritten() {
        let sandbox = Sandbox::new("legacy-adopted");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let legacy = [
            ("master.fbx.bak", b"legacy-0".as_slice()),
            ("master.fbx.bak.1", b"legacy-1".as_slice()),
            ("master.fbx.bak.3", b"legacy-3".as_slice()),
        ];
        for (name, bytes) in legacy {
            fs::write(destination.with_file_name(name), bytes).unwrap();
        }

        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("legacy backups are adopted, not overwritten");

        let backup = published.backup.expect("preserved");
        assert!(backup.ends_with("master.fbx.bak.4"), "chosen {}", backup.display());
        for (name, bytes) in legacy {
            assert_eq!(fs::read(destination.with_file_name(name)).unwrap(), bytes, "{name} changed");
        }
    }

    #[test]
    fn a_deleted_generation_is_not_reused() {
        let sandbox = Sandbox::new("deleted-generation");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        for _ in 0..3 {
            convert_and_publish(
                &sandbox.spec(source.clone(), destination.clone(), ReplacePolicy::ReplaceDerived),
                &FakeConverter::ok(),
            )
            .expect("conversion succeeds");
        }
        let removed = destination.with_file_name("master.fbx.bak.1");
        fs::remove_file(&removed).unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a removed generation does not block conversion");

        let backup = published.backup.expect("preserved");
        assert!(
            backup.ends_with("master.fbx.bak.3"),
            "the deleted number must not be handed out again, chose {}",
            backup.display()
        );
        assert!(!removed.exists(), "the deleted generation stays deleted");
        assert!(destination.with_file_name("master.fbx.bak").exists());
        assert!(destination.with_file_name("master.fbx.bak.2").exists());
    }

    #[test]
    fn concurrent_allocations_never_share_a_generation() {
        let sandbox = Sandbox::new("concurrent-alloc");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = std::sync::Arc::new(out.join("master.fbx"));
        fs::write(&*destination, b"current-output").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let destination = std::sync::Arc::clone(&destination);
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut names = Vec::new();
                for _ in 0..10 {
                    let allocated = allocate_backup_path(&RealFs, &destination, &mut |_| Ok(()))
                        .expect("a concurrent allocation succeeds");
                    names.push(allocated.file_name().unwrap().to_string_lossy().into_owned());
                }
                names
            }));
        }
        let mut all = Vec::new();
        for handle in handles {
            all.extend(handle.join().expect("the allocating thread completes"));
        }
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 40, "every allocation got its own generation: {all:?}");
    }

    #[test]
    fn a_held_generation_lock_fails_closed() {
        let sandbox = Sandbox::new("held-lock");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let lock = destination.with_file_name("master.fbx.bak.allocate");
        fs::write(&lock, b"held").unwrap();

        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );

        let refusal = result.expect_err("a held allocation lock must refuse");
        assert_eq!(refusal.code, "backup_failed");
        assert!(
            refusal.detail.contains("held by another conversion"),
            "the detail explains the lock: {}",
            refusal.detail
        );
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert!(!destination.with_file_name("master.fbx.bak").exists());
    }

    #[test]
    fn a_corrupt_generation_journal_fails_closed() {
        let sandbox = Sandbox::new("corrupt-journal");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let earlier = destination.with_file_name("master.fbx.bak");
        fs::write(&earlier, b"earlier-generation").unwrap();
        let journal = destination.with_file_name("master.fbx.bak.generations");
        fs::write(&journal, b"not-a-number").unwrap();

        let result = convert_and_publish(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );

        let refusal = result.expect_err("a corrupt journal must refuse");
        assert_eq!(refusal.code, "generation_state_corrupt");
        assert!(
            refusal.detail.contains("master.fbx.bak.generations"),
            "the detail names the journal: {}",
            refusal.detail
        );
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(&earlier).unwrap(), b"earlier-generation");
        assert!(!destination.with_file_name("master.fbx.bak.1").exists());
        assert_eq!(fs::read_to_string(&journal).unwrap(), "not-a-number", "the journal is not rewritten");
    }

    #[test]
    fn a_stale_journal_cannot_hand_back_an_occupied_generation() {
        let sandbox = Sandbox::new("stale-journal");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let occupied = destination.with_file_name("master.fbx.bak.6");
        fs::write(&occupied, b"allocated-elsewhere").unwrap();
        let scripted = ScriptedFs::new();
        // A concurrent writer allocated 7 but this reader still sees 5.
        scripted.stale_state.set(Some("5\n".to_string()));

        let published = convert_and_publish_with(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        )
        .expect("a stale journal does not block allocation");

        let backup = published.backup.expect("preserved");
        assert!(
            backup.ends_with("master.fbx.bak.7"),
            "the occupied generation is skipped, chose {}",
            backup.display()
        );
        assert_eq!(fs::read(&occupied).unwrap(), b"allocated-elsewhere");
        assert_eq!(
            fs::read_to_string(destination.with_file_name("master.fbx.bak.generations")).unwrap(),
            "7\n"
        );
    }

    #[test]
    fn a_journal_write_failure_leaves_no_generation() {
        let sandbox = Sandbox::new("journal-write-failed");
        let source = sandbox.source();
        let destination = sandbox.project().join("out").join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_state_write.set(true);

        let result = convert_and_publish_with(
            &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        );

        let refusal = result.expect_err("an unrecordable generation must refuse");
        assert_eq!(refusal.code, "generation_state_unavailable");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert!(
            !destination.with_file_name("master.fbx.bak").exists(),
            "the unrecorded reservation was removed"
        );
        assert!(!destination.with_file_name("master.fbx.bak.1").exists());
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn trailing_dots_and_spaces_share_the_destination_identity() {
        let sandbox = Sandbox::new("identity-trailing");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let plain = out.join("master.fbx");
        fs::write(&plain, b"current-output").unwrap();

        let first = convert_and_publish(
            &sandbox.spec(source.clone(), out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a trailing dot names the same file");
        assert_eq!(first.destination, fs::canonicalize(&plain).unwrap());
        assert_eq!(fs::read(&plain).unwrap(), b"fbx-derived");
        assert!(
            first.backup.expect("preserved").ends_with("master.fbx.bak"),
            "the backup uses the normalized name"
        );

        let second = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx  "), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("trailing spaces name the same file");
        assert!(
            second.backup.expect("preserved").ends_with("master.fbx.bak.1"),
            "and share one generation chain"
        );
        assert!(!out.join("master.fbx..bak").exists(), "no dotted namespace was created");
    }

    #[test]
    fn case_variants_share_one_generation_chain_and_one_journal() {
        let sandbox = Sandbox::new("identity-case");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();

        let first = convert_and_publish(
            &sandbox.spec(source.clone(), out.join("MASTER.FBX"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a case variant is the same file");
        let first_backup = first.backup.expect("preserved");
        assert!(
            first_backup.file_name().unwrap().to_string_lossy().to_lowercase().ends_with("master.fbx.bak"),
            "chosen {}",
            first_backup.display()
        );

        let second = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("the canonical spelling continues the chain");
        let second_backup = second.backup.expect("preserved");
        assert!(
            second_backup.file_name().unwrap().to_string_lossy().to_lowercase().ends_with("master.fbx.bak.1"),
            "chosen {}",
            second_backup.display()
        );
        let journals: Vec<_> = file_names(&out)
            .into_iter()
            .filter(|name| name.to_lowercase().ends_with(".generations"))
            .collect();
        assert_eq!(journals.len(), 1, "one identity means one journal: {journals:?}");
    }

    #[test]
    fn equivalent_normalized_paths_share_one_chain() {
        let sandbox = Sandbox::new("identity-equivalent");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(out.join("decoy")).unwrap();
        fs::write(out.join("x.fbx"), b"current-output").unwrap();

        let spellings = [
            out.join("x.fbx"),
            out.join(".").join("x.fbx"),
            out.join("decoy").join("..").join("x.fbx"),
        ];
        let mut chosen = Vec::new();
        for spelling in spellings {
            let published = convert_and_publish(
                &sandbox.spec(source.clone(), spelling, ReplacePolicy::ReplaceDerived),
                &FakeConverter::ok(),
            )
            .expect("an equivalent spelling is the same destination");
            chosen.push(published.backup.expect("preserved"));
        }
        assert!(chosen[0].ends_with("x.fbx.bak"));
        assert!(chosen[1].ends_with("x.fbx.bak.1"));
        assert!(chosen[2].ends_with("x.fbx.bak.2"));
    }

    #[test]
    fn different_destinations_do_not_share_a_chain() {
        let sandbox = Sandbox::new("identity-distinct");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("a.fbx"), b"a-output").unwrap();
        fs::write(out.join("b.fbx"), b"b-output").unwrap();

        let a = convert_and_publish(
            &sandbox.spec(source.clone(), out.join("a.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a converts");
        let b = convert_and_publish(
            &sandbox.spec(source, out.join("b.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("b converts");
        assert!(a.backup.expect("preserved").ends_with("a.fbx.bak"));
        assert!(b.backup.expect("preserved").ends_with("b.fbx.bak"));
        let journals = file_names(&out).into_iter().filter(|name| name.ends_with(".generations")).count();
        assert_eq!(journals, 2, "each destination keeps its own journal");
    }

    #[test]
    fn legacy_backups_survive_an_alias_conversion() {
        let sandbox = Sandbox::new("identity-legacy");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let legacy = out.join("master.fbx.bak");
        fs::write(&legacy, b"user-preserved").unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("the alias conversion succeeds");

        assert!(published.backup.expect("preserved").ends_with("master.fbx.bak.1"));
        assert_eq!(fs::read(&legacy).unwrap(), b"user-preserved", "the legacy backup is untouched");
    }

    #[test]
    fn an_alias_never_resets_an_existing_journal() {
        let sandbox = Sandbox::new("identity-journal");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let earlier = out.join("master.fbx.bak.4");
        fs::write(&earlier, b"generation-4").unwrap();
        let journal = out.join("master.fbx.bak.generations");
        fs::write(&journal, b"4\n").unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("the alias conversion succeeds");

        assert!(published.backup.expect("preserved").ends_with("master.fbx.bak.5"));
        assert_eq!(fs::read_to_string(&journal).unwrap(), "5\n", "the journal advanced, it was not reset");
        assert_eq!(fs::read(&earlier).unwrap(), b"generation-4");
    }

    #[test]
    fn an_alias_cannot_take_a_second_claim() {
        let sandbox = Sandbox::new("identity-claim");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let claim = out.join(".master.fbx.conversion.lock");
        fs::write(&claim, b"pid=0\n").unwrap();

        let result = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );

        let refusal = result.expect_err("the alias maps to the claimed identity");
        assert_eq!(refusal.code, "conversion_in_progress", "{}", refusal.detail);
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
        assert!(!out.join("master.fbx.bak").exists(), "no generation was allocated");
        assert!(
            !out.join("master.fbx.bak.generations").exists(),
            "no journal was created"
        );
    }

    #[test]
    fn concurrent_alias_conversions_share_one_claim_and_one_chain() {
        let sandbox = Sandbox::new("identity-race");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let specs = [
            sandbox.spec(source.clone(), out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            sandbox.spec(source, out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
        ];
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for spec in specs {
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                convert_and_publish(&spec, &FakeConverter::ok()).map(|published| published.backup)
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();

        let mut generations = Vec::new();
        for result in results {
            match result {
                Ok(backup) => generations.push(backup.expect("preserved")),
                Err(refusal) => assert_eq!(refusal.code, "conversion_in_progress", "{}", refusal.detail),
            }
        }
        assert!(!generations.is_empty(), "at least one conversion publishes");
        let mut names: Vec<String> = generations
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), generations.len(), "two aliases allocated one generation");
        let journals: Vec<_> = file_names(&out)
            .into_iter()
            .filter(|name| name.to_lowercase().ends_with(".generations"))
            .collect();
        assert_eq!(journals.len(), 1, "aliases must share one journal: {journals:?}");
    }

    #[test]
    fn unsupported_spellings_refuse_without_touching_state() {
        let sandbox = Sandbox::new("identity-unsupported");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let before = file_names(&out);

        let verbatim = PathBuf::from(format!(r"\\?\{}", out.join("master.fbx").display()));
        let cases = [
            (verbatim, "verbatim namespace"),
            (out.join("CON.fbx"), "reserved device name"),
            (out.join(".."), "a folder"),
            (out.join("bad:name.fbx"), "an illegal character"),
        ];
        for (destination, why) in cases {
            let result = convert_and_publish(
                &sandbox.spec(source.clone(), destination, ReplacePolicy::ReplaceDerived),
                &FakeConverter::ok(),
            );
            let refusal = result.expect_err(why);
            assert_eq!(refusal.code, "unsupported_path", "{why}: {}", refusal.detail);
        }

        assert_eq!(file_names(&out), before, "a refused spelling created nothing");
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
    }

    #[test]
    fn an_alias_spelling_cannot_escape_the_root() {
        let sandbox = Sandbox::new("identity-escape");
        let source = sandbox.source();
        let outside = sandbox.root.join("outside.fbx.");
        let result = convert_and_publish(
            &sandbox.spec(source, outside, ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "outside_root");
        assert!(!sandbox.root.join("outside.fbx").exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_destination_is_refused_under_any_spelling() {
        let sandbox = Sandbox::new("junction-alias");
        let source = sandbox.source();
        let real = sandbox.project().join("real");
        fs::create_dir_all(&real).unwrap();
        let link = sandbox.project().join("linked");
        let failed = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .map(|output| !output.status.success())
            .unwrap_or(true);
        if failed || !link.exists() {
            return;
        }
        for spelling in [
            link.join("x.fbx"),
            link.join("x.fbx."),
            link.join("X.FBX"),
        ] {
            let result = convert_and_publish(
                &sandbox.spec(source.clone(), spelling, ReplacePolicy::Refuse),
                &FakeConverter::ok(),
            );
            assert_eq!(codes(result), "reparse_point", "a junction is refused under any spelling");
        }
        assert!(!real.join("x.fbx").exists(), "nothing is written through the junction");
    }

    /// A helper process that is alive briefly, so its creation time can be read
    /// while it still exists, and which is dead by the time this returns.
    #[cfg(windows)]
    fn spawn_briefly_live_process() -> (u32, u64) {
        let child = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "2", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a short-lived helper");
        let pid = child.id();
        let created = process_created(pid).expect("read the helper's creation time");
        let (_, timed_out) = reap_workers_by(vec![child], WORKER_EXIT_TIMEOUT);
        assert!(
            timed_out.is_empty(),
            "the short-lived helper did not exit within the deadline and was killed"
        );
        (pid, created)
    }

    fn record(operation: &str, pid: u32, created: u64, nonce: &str) -> String {
        Owner { operation: operation.to_string(), pid, created, nonce: nonce.to_string() }.encode()
    }

    fn claim_in(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!(".{name}.conversion.lock"))
    }

    #[cfg(windows)]
    #[test]
    fn an_active_owner_is_never_stolen() {
        let sandbox = Sandbox::new("f4-active");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();

        let mut holder = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a live helper");
        let created = process_created(holder.id()).expect("read the live owner's creation time");
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, record("convert", holder.id(), created, "live-owner")).unwrap();

        let result = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        let _ = holder.kill();
        let _ = holder.wait();

        let refusal = result.expect_err("a live owner is never stolen");
        assert_eq!(refusal.code, "conversion_in_progress", "{}", refusal.detail);
        assert!(
            fs::read_to_string(&claim).unwrap().contains("live-owner"),
            "the live owner's record is untouched"
        );
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
        assert!(!out.join("master.fbx.bak").exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_confirmed_dead_owner_is_recovered() {
        let sandbox = Sandbox::new("f4-dead");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let (pid, created) = spawn_briefly_live_process();
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, record("convert", pid, created, "crashed-owner")).unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a crash does not block the destination forever");

        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"fbx-derived");
        assert!(published.backup.expect("preserved").ends_with("master.fbx.bak"));
        assert!(!claim.exists(), "the recovered claim is gone");
    }

    #[cfg(windows)]
    #[test]
    fn pid_reuse_does_not_make_a_different_process_own_the_lock() {
        let sandbox = Sandbox::new("f4-pid-reuse");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        // This PID is live — it is this test process — but the recorded instance is
        // from another run, which is exactly what PID reuse looks like.
        let created = process_created(std::process::id()).expect("own creation time");
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, record("convert", std::process::id(), created - 1, "older-run")).unwrap();

        convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a different process instance is a stale owner");

        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"fbx-derived");
    }

    #[cfg(windows)]
    #[test]
    // engine: free reason=child worker of two_recovery_workers_have_one_winner; races one stale conversion lock over RealFs and exits by status code conditional=NEXORA_F4_LOCK
    #[ignore = "spawned by two_recovery_workers_have_one_winner"]
    fn recovery_worker() {
        let Some(lock) = std::env::var_os("NEXORA_F4_LOCK") else {
            return;
        };
        let lock = PathBuf::from(lock);
        // Two-phase test barrier. Phase 1: announce, then wait for the start file.
        // Phase 2: read the record, announce the read, then wait for the recover file.
        // Ordering comes from the files, never from a sleep.
        let start = std::env::var_os("NEXORA_F4_START").map(PathBuf::from);
        let recover = std::env::var_os("NEXORA_F4_RECOVER").map(PathBuf::from);
        if let Some(start) = &start {
            barrier_phase(start, "ready");
        }
        // An absent lock means the winner already removed the stale record: there is
        // nothing left to recover, which is not an error. A lock that is present but
        // unreadable or malformed is damage and stays an error.
        let text = match fs::read_to_string(&lock) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => std::process::exit(3),
            Err(_) => std::process::exit(4),
        };
        let Some(owner) = Owner::parse(&text) else {
            std::process::exit(4);
        };
        if let Some(recover) = &recover {
            barrier_phase(recover, "read");
        }
        match recover_stale(&RealFs, &lock, &owner, "convert") {
            Ok(true) => std::process::exit(0),
            Ok(false) => std::process::exit(3),
            Err(_) => std::process::exit(4),
        }
    }

    #[cfg(windows)]
    #[test]
    fn two_recovery_workers_have_one_winner() {
        let sandbox = Sandbox::new("f4-recovery-race");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let (pid, created) = spawn_briefly_live_process();
        let lock = claim_in(&out, "master.fbx");
        fs::write(&lock, record("convert", pid, created, "stale-race")).unwrap();

        let exe = std::env::current_exe().expect("the test binary");
        let children: Vec<_> = (0..2)
            .map(|_| {
                std::process::Command::new(&exe)
                    .args(["--exact", "conversion_contract::tests::recovery_worker", "--ignored"])
                    .env("NEXORA_F4_LOCK", &lock)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn a recovery worker")
            })
            .collect();
        let (codes, timed_out) = reap_workers_by(children, WORKER_EXIT_TIMEOUT);
        assert!(
            timed_out.is_empty(),
            "the workers {timed_out:?} did not exit within the deadline and were killed"
        );

        assert_eq!(
            codes.iter().filter(|code| **code == 0).count(),
            1,
            "exactly one recovery wins across processes: {codes:?}"
        );
        assert!(
            codes.iter().all(|code| *code == 0 || *code == 3),
            "the loser reports that it recovered nothing: {codes:?}"
        );
        assert!(!lock.exists(), "the stale lock was removed exactly once");
    }

    /// The outcomes the race test accepts: exactly one recovery, and every other
    /// worker reporting that there was nothing left to recover.
    fn recovery_outcomes_are_expected(codes: &[i32]) -> bool {
        codes.iter().filter(|code| **code == 0).count() == 1
            && codes.iter().all(|code| *code == 0 || *code == 3)
    }

    #[test]
    fn the_race_accepts_only_one_winner_and_nothing_to_recover() {
        assert!(recovery_outcomes_are_expected(&[0, 3]));
        assert!(recovery_outcomes_are_expected(&[3, 0]));
        assert!(!recovery_outcomes_are_expected(&[0, 4]), "an unexpected error is never accepted");
        assert!(!recovery_outcomes_are_expected(&[0, 0]), "two winners are never accepted");
        assert!(!recovery_outcomes_are_expected(&[3, 3]), "no winner is never accepted");
    }

    /// Announce that this worker reached a phase (`<barrier>.<suffix>-<pid>`), then
    /// wait, bounded, for the parent to open that phase's barrier. Ordering comes
    /// from the files, never from a sleep.
    #[cfg(windows)]
    fn barrier_phase(barrier: &Path, suffix: &str) {
        let name = barrier.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
        let marker = barrier.with_file_name(format!("{name}.{suffix}-{}", std::process::id()));
        fs::write(&marker, suffix.as_bytes()).expect("announce the worker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !barrier.exists() {
            if std::time::Instant::now() > deadline {
                eprintln!("the worker timed out waiting for the {suffix} barrier");
                std::process::exit(5);
            }
            std::thread::yield_now();
        }
    }

    #[cfg(windows)]
    fn spawn_recovery_worker(lock: &Path, start: Option<&Path>, recover: Option<&Path>) -> std::process::Child {
        let exe = std::env::current_exe().expect("the test binary");
        let mut command = std::process::Command::new(&exe);
        command
            .args(["--exact", "conversion_contract::tests::recovery_worker", "--ignored"])
            .env("NEXORA_F4_LOCK", lock)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(start) = start {
            command.env("NEXORA_F4_START", start);
        }
        if let Some(recover) = recover {
            command.env("NEXORA_F4_RECOVER", recover);
        }
        command.spawn().expect("spawn a recovery worker")
    }

    #[cfg(windows)]
    fn run_recovery_worker(lock: &Path) -> i32 {
        let (codes, timed_out) =
            reap_workers_by(vec![spawn_recovery_worker(lock, None, None)], WORKER_EXIT_TIMEOUT);
        assert!(
            timed_out.is_empty(),
            "the worker did not exit within the deadline and was killed"
        );
        codes.first().copied().unwrap_or(-1)
    }

    /// Wait, bounded, until `count` workers reached a phase. On timeout the children
    /// are killed and reaped before the test fails, so no worker outlives the test.
    #[cfg(windows)]
    fn wait_for_markers(barrier: &Path, suffix: &str, count: usize, children: &mut [std::process::Child]) {
        let parent = barrier.parent().expect("the barrier has a parent");
        let name = barrier.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
        let prefix = format!("{name}.{suffix}-");
        let reached = || {
            fs::read_dir(parent)
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                        .count()
                })
                .unwrap_or(0)
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while reached() < count {
            if std::time::Instant::now() > deadline {
                for child in children.iter_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                panic!("the workers did not reach the {suffix} barrier");
            }
            std::thread::yield_now();
        }
    }

    /// Wait, bounded, for every worker to exit, one at a time. Returns the exit codes
    /// of the workers that finished and the pids of the workers that had to be killed.
    /// A worker that passes its own deadline is killed and reaped on the spot, so a
    /// stuck worker never outlives the test and the caller learns exactly which one it
    /// was. One worker hanging never hides another worker's result.
    #[cfg(windows)]
    fn reap_workers_by(
        children: Vec<std::process::Child>,
        timeout: std::time::Duration,
    ) -> (Vec<i32>, Vec<u32>) {
        let mut codes = Vec::with_capacity(children.len());
        let mut timed_out = Vec::new();
        for mut child in children {
            let pid = child.id();
            let deadline = std::time::Instant::now() + timeout;
            let mut status = None;
            while std::time::Instant::now() <= deadline {
                match child.try_wait() {
                    Ok(Some(finished)) => {
                        status = Some(finished);
                        break;
                    }
                    Ok(None) => std::thread::yield_now(),
                    Err(_) => break,
                }
            }
            match status {
                Some(finished) => codes.push(finished.code().unwrap_or(-1)),
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out.push(pid);
                }
            }
        }
        (codes, timed_out)
    }

    /// How long a worker gets to exit once the barrier releases it.
    #[cfg(windows)]
    const WORKER_EXIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    #[cfg(windows)]
    #[test]
    fn a_worker_that_arrives_after_recovery_reports_nothing_to_recover() {
        let sandbox = Sandbox::new("f4-late-worker");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let (pid, created) = spawn_briefly_live_process();
        let lock = claim_in(&out, "master.fbx");
        fs::write(&lock, record("convert", pid, created, "late-race")).unwrap();

        assert_eq!(run_recovery_worker(&lock), 0, "the first worker recovers the stale lock");
        assert!(!lock.exists(), "the recovered lock is gone");
        assert_eq!(
            run_recovery_worker(&lock),
            3,
            "a worker that arrives after the removal has nothing to recover, not an error"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_worker_refuses_a_present_but_malformed_lock() {
        let sandbox = Sandbox::new("f4-malformed-worker");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let lock = claim_in(&out, "master.fbx");
        fs::write(&lock, "not a lock record\n").unwrap();

        assert_eq!(run_recovery_worker(&lock), 4, "a malformed record is an error");
        assert_eq!(fs::read_to_string(&lock).unwrap(), "not a lock record\n", "the record is untouched");
    }

    #[cfg(windows)]
    #[test]
    fn a_worker_refuses_a_present_but_unreadable_lock() {
        let sandbox = Sandbox::new("f4-unreadable-worker");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let lock = claim_in(&out, "master.fbx");
        // A directory where a record belongs: present, and unreadable as a record.
        fs::create_dir_all(&lock).unwrap();

        assert_eq!(run_recovery_worker(&lock), 4, "an unreadable record is an error");
        assert!(lock.is_dir(), "the unreadable record is left in place");
    }

    #[cfg(windows)]
    #[test]
    fn two_workers_read_before_either_recovers_have_one_winner() {
        let sandbox = Sandbox::new("f4-recovery-barrier");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let (pid, created) = spawn_briefly_live_process();
        let lock = claim_in(&out, "master.fbx");
        fs::write(&lock, record("convert", pid, created, "barrier-race")).unwrap();
        let start = out.join("start");
        let recover = out.join("recover");

        let mut children: Vec<_> =
            (0..2).map(|_| spawn_recovery_worker(&lock, Some(&start), Some(&recover))).collect();

        // Phase 1: both workers are running and waiting.
        wait_for_markers(&start, "ready", 2, &mut children);
        fs::write(&start, b"go").unwrap();

        // Phase 2: both workers have read the same stale record and neither has
        // recovered yet, so the lock is still there.
        wait_for_markers(&recover, "read", 2, &mut children);
        assert!(lock.exists(), "both workers read the record before either recovered");

        fs::write(&recover, b"go").unwrap();
        let (mut codes, timed_out) = reap_workers_by(children, WORKER_EXIT_TIMEOUT);
        assert!(
            timed_out.is_empty(),
            "the workers {timed_out:?} did not exit within the deadline and were killed"
        );
        codes.sort();
        assert_eq!(codes, vec![0, 3], "the forced interleaving yields one recovery and one no-op: {codes:?}");
        assert!(!lock.exists(), "the stale lock was removed exactly once");
    }

    /// A worker that never exits is killed, reaped and named, while a worker that
    /// finished keeps its own exit code. A wedged process fails the test instead of
    /// hanging it, and only the processes this test created are touched.
    #[cfg(windows)]
    #[test]
    fn a_wedged_worker_is_killed_and_a_finished_one_keeps_its_code() {
        // Spawn the sleeper directly, not through `cmd /C`: killing a shell would
        // leave its child running, and this test must leave nothing behind.
        let wedged = std::process::Command::new("ping")
            .args(["-n", "3", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a worker that will not finish");
        let wedged_pid = wedged.id();
        let finished = std::process::Command::new("cmd")
            .args(["/C", "exit", "7"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a worker that finishes");

        let (codes, timed_out) = reap_workers_by(vec![wedged, finished], std::time::Duration::from_millis(500));

        assert_eq!(codes, vec![7], "the finished worker keeps its exit code");
        assert_eq!(timed_out, vec![wedged_pid], "only the wedged worker is killed and named");
        let wedged_owner =
            Owner { operation: "convert".into(), pid: wedged_pid, created: 0, nonce: "wedged".into() };
        assert_eq!(liveness(&wedged_owner), Liveness::Dead, "the wedged worker was killed and reaped");
    }

    #[test]
    fn corrupt_and_partial_records_fail_closed() {
        let sandbox = Sandbox::new("f4-corrupt");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let claim = claim_in(&out, "master.fbx");

        let bad_records = [
            "",
            "nexora-lock 1\n",
            "some other lock\npid=1\ncreated=2\nnonce=3\n",
            "nexora-lock 1\noperation=convert\npid=not-a-number\ncreated=2\nnonce=3\n",
            "nexora-lock 1\noperation=convert\npid=1\ncreated=2\nnonce=3\nextra=4\n",
            "nexora-lock 1\noperation=convert\npid=1\ncreated=2\n",
        ];
        for text in bad_records {
            fs::write(&claim, text).unwrap();
            let result = convert_and_publish(
                &sandbox.spec(source.clone(), out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
                &FakeConverter::ok(),
            );
            let refusal = result.expect_err("an unreadable record is never stale");
            assert_eq!(refusal.code, "conversion_in_progress", "{text:?}: {}", refusal.detail);
            assert_eq!(fs::read_to_string(&claim).unwrap(), text, "the record is untouched");
            assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
            assert!(!out.join("master.fbx.bak").exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn access_denied_fails_closed() {
        // pid 4 is the System process: opening it is denied for a normal user, which
        // must mean "unknown", never "stale".
        let owner = Owner { operation: "convert".into(), pid: 4, created: 1, nonce: "denied".into() };
        if liveness(&owner) != Liveness::Unknown {
            return; // an elevated runner can read it; nothing to assert about denial
        }
        let sandbox = Sandbox::new("f4-denied");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, owner.encode()).unwrap();

        let result = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        let refusal = result.expect_err("an unverifiable owner is not stolen");
        assert_eq!(refusal.code, "conversion_in_progress");
        assert!(claim.exists(), "the unverifiable lock is left alone");
    }

    #[test]
    fn recovery_never_changes_destination_or_backup_bytes() {
        let sandbox = Sandbox::new("f4-bytes");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let earlier = out.join("master.fbx.bak");
        fs::write(&earlier, b"generation-0").unwrap();
        let (pid, created) = if cfg!(windows) {
            spawn_briefly_live_process()
        } else {
            (0, 0)
        };
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, record("convert", pid, created, "recovered-in-place")).unwrap();

        let held = Claim::take(&RealFs, &destination).expect("the stale claim is recovered");

        assert_eq!(fs::read(&destination).unwrap(), b"current-output", "recovery is not a conversion");
        assert_eq!(fs::read(&earlier).unwrap(), b"generation-0");
        drop(held);
        assert!(!claim.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_stale_allocation_lock_is_recovered() {
        let sandbox = Sandbox::new("f4-alloc-lock");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let (pid, created) = spawn_briefly_live_process();
        fs::write(out.join("master.fbx.bak.allocate"), record("allocate", pid, created, "crashed-alloc"))
            .unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a stale allocation lock does not block allocation forever");

        assert!(published.backup.expect("preserved").ends_with("master.fbx.bak"));
        assert_eq!(
            fs::read_to_string(out.join("master.fbx.bak.generations")).unwrap(),
            "0\n",
            "monotonic allocation still records the generation"
        );
        assert!(!out.join("master.fbx.bak.allocate").exists());
    }

    #[cfg(windows)]
    #[test]
    fn aliases_share_one_lock_and_one_recovery() {
        let sandbox = Sandbox::new("f4-alias-recovery");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let (pid, created) = spawn_briefly_live_process();
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, record("convert", pid, created, "alias-stale")).unwrap();

        let published = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("the alias finds and recovers the same claim");

        assert!(published.backup.expect("preserved").ends_with("master.fbx.bak"));
        assert!(!claim.exists());
        let journals = file_names(&out)
            .into_iter()
            .filter(|name| name.to_lowercase().ends_with(".generations"))
            .count();
        assert_eq!(journals, 1);
    }

    /// The publication primitive itself: a name that is already taken is never
    /// replaced, and the record that lost the race keeps its bytes.
    #[test]
    fn publication_never_replaces_an_occupied_claim_name() {
        let sandbox = Sandbox::new("f4-no-replace");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, b"another-owner-complete-record").unwrap();

        let candidate = out.join(".master.fbx.conversion.lock.new-test");
        fs::write(&candidate, b"our-record").unwrap();
        let error = RealFs
            .publish_exclusive(&candidate, &claim)
            .expect_err("an occupied claim name is never replaced");
        assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{error}");
        assert_eq!(
            fs::read(&claim).unwrap(),
            b"another-owner-complete-record",
            "the occupant keeps its bytes"
        );
        assert_eq!(fs::read(&candidate).unwrap(), b"our-record", "a refused publication moves nothing");

        let result = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        assert_eq!(codes(result), "conversion_in_progress");
        assert_eq!(fs::read(&claim).unwrap(), b"another-owner-complete-record");
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
        assert!(!out.join("master.fbx.bak").exists());
    }

    /// A directory at the claim name is a held claim, not a permission error: the
    /// publication reports "already exists", `is_dir` confirms occupancy, and the
    /// folder is left exactly where it is.
    #[test]
    fn a_directory_at_the_claim_name_is_a_held_claim_not_a_permission_error() {
        let sandbox = Sandbox::new("f4-dir-claim");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let claim = claim_in(&out, "master.fbx");
        fs::create_dir(&claim).unwrap();
        fs::write(claim.join("keep.txt"), b"not ours").unwrap();

        let result = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        let refusal = result.expect_err("a directory is never an owner");
        assert_eq!(refusal.code, "conversion_in_progress", "{}", refusal.detail);
        assert!(claim.is_dir(), "the occupying folder is untouched");
        assert_eq!(fs::read(claim.join("keep.txt")).unwrap(), b"not ours");
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
    }

    /// A crash between writing the record and publishing the name leaves no lock at
    /// all — the failure mode a hard link and an exclusive rename share, and the one
    /// a create-then-write lock could not offer.
    #[test]
    fn a_refused_lock_publication_leaves_no_lock_and_no_partial_record() {
        let sandbox = Sandbox::new("f4-publish-refused");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();

        let fs_ops = ScriptedFs::new();
        fs_ops.fail_publish_exclusive.set(true);
        let result = convert_and_publish_with(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &fs_ops,
        );

        let refusal = result.expect_err("a lock that cannot be published is a refusal");
        assert_eq!(refusal.code, "claim_failed", "{}", refusal.detail);
        assert!(!claim_in(&out, "master.fbx").exists(), "no lock is visible");
        let residue: Vec<String> = file_names(&out)
            .into_iter()
            .filter(|name| name.contains(".new-"))
            .collect();
        assert!(residue.is_empty(), "the record temporary is cleaned up: {residue:?}");
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
        assert!(!out.join("master.fbx.bak").exists());
    }

    /// A newer owner that published after the recovery decision is never removed by
    /// that recovery: the record it verified is not the record that is there.
    #[test]
    fn recovery_cannot_remove_a_claim_that_changed_after_it_was_judged_stale() {
        let sandbox = Sandbox::new("f4-recovery-newer");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let claim = claim_in(&out, "master.fbx");
        let stale = Owner {
            operation: "convert".into(),
            pid: 4242,
            created: 7,
            nonce: "stale-owner".into(),
        };
        fs::write(&claim, stale.encode()).unwrap();
        let newer = Owner {
            operation: "convert".into(),
            pid: 5252,
            created: 9,
            nonce: "newer-owner".into(),
        };
        fs::write(&claim, newer.encode()).unwrap();

        let recovered = recover_stale(&RealFs, &claim, &stale, "convert").expect("no refusal");
        assert!(!recovered, "a record that changed is not the record that was verified");
        assert_eq!(
            fs::read_to_string(&claim).unwrap(),
            newer.encode(),
            "the newer owner's claim is untouched"
        );
        assert!(!sibling(&claim, ".recover").exists(), "the recovery lock is released");
    }

    #[cfg(windows)]
    #[test]
    // engine: free reason=child worker of one_publisher_wins_across_processes; contends for the publication claim through publish_record over RealFs conditional=NEXORA_F4_PUBLISH_LOCK
    #[ignore = "spawned by one_publisher_wins_across_processes"]
    fn exclusive_publisher_worker() {
        let Some(lock) = std::env::var_os("NEXORA_F4_PUBLISH_LOCK") else {
            return;
        };
        let lock = PathBuf::from(lock);
        match publish_record(&RealFs, &lock, "convert") {
            Ok(_) => {
                // Hold the claim briefly, so a late starter still meets it, and leave
                // it behind for the parent to inspect.
                std::thread::sleep(std::time::Duration::from_millis(250));
                std::process::exit(0)
            }
            Err(refusal) if refusal.code == "claim_held" => std::process::exit(3),
            Err(_) => std::process::exit(4),
        }
    }

    /// Exclusive acquisition across processes: one name, five publishers, one owner.
    #[cfg(windows)]
    #[test]
    fn one_publisher_wins_across_processes() {
        let sandbox = Sandbox::new("f4-publish-race");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let lock = claim_in(&out, "master.fbx");
        let exe = std::env::current_exe().expect("the test binary");

        let children: Vec<_> = (0..5)
            .map(|_| {
                std::process::Command::new(&exe)
                    .args(["--exact", "conversion_contract::tests::exclusive_publisher_worker", "--ignored"])
                    .env("NEXORA_F4_PUBLISH_LOCK", &lock)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn a publisher")
            })
            .collect();
        let (codes, timed_out) = reap_workers_by(children, WORKER_EXIT_TIMEOUT);
        assert!(
            timed_out.is_empty(),
            "the publishers {timed_out:?} did not exit within the deadline and were killed"
        );

        assert_eq!(
            codes.iter().filter(|code| **code == 0).count(),
            1,
            "exactly one publisher wins: {codes:?}"
        );
        assert!(
            codes.iter().all(|code| *code == 0 || *code == 3),
            "every loser reports a held claim: {codes:?}"
        );
        let text = fs::read_to_string(&lock).expect("the winner's record is readable");
        let owner = Owner::parse(&text).expect("the published record is complete");
        assert!(!owner.nonce.is_empty());
        assert_eq!(owner.encode(), text, "the lock holds exactly one complete record");
        let residue: Vec<String> = file_names(&out)
            .into_iter()
            .filter(|name| name.contains(".new-"))
            .collect();
        assert!(residue.is_empty(), "every publisher cleaned its temporary: {residue:?}");
    }

    /// Reports its own thread id, then waits to be suspended or killed.
    #[cfg(windows)]
    #[test]
    // engine: free reason=child worker of a_suspended_owner_is_still_alive_and_never_stolen; reports its thread id and sleeps until the parent suspends or kills it conditional=NEXORA_F4_SUSPEND_REPORT
    #[ignore = "spawned by a_suspended_owner_is_still_alive_and_never_stolen"]
    fn suspendable_worker() {
        let Some(report) = std::env::var_os("NEXORA_F4_SUSPEND_REPORT") else {
            return;
        };
        let tid = unsafe { winapi::um::processthreadsapi::GetCurrentThreadId() };
        let _ = fs::write(PathBuf::from(report), tid.to_string());
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    /// A suspended process is alive. Its claim is never stolen, which is what the
    /// liveness check exists for — a suspended owner looks idle but owns the file.
    #[cfg(windows)]
    #[test]
    fn a_suspended_owner_is_still_alive_and_never_stolen() {
        use winapi::um::handleapi::CloseHandle;
        use winapi::um::processthreadsapi::{OpenThread, SuspendThread};
        use winapi::um::winnt::THREAD_SUSPEND_RESUME;

        let sandbox = Sandbox::new("f4-suspended");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        let report = sandbox.root.join("thread-id.txt");
        let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", "conversion_contract::tests::suspendable_worker", "--ignored"])
            .env("NEXORA_F4_SUSPEND_REPORT", &report)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a suspendable worker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let tid = loop {
            if let Some(text) = fs::read_to_string(&report).ok().filter(|text| !text.trim().is_empty()) {
                break text.trim().parse::<u32>().expect("the worker reports its thread id");
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("the worker never reported its thread id");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let created = process_created(child.id()).expect("the live owner's creation time");
        let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, tid) };
        assert!(!thread.is_null(), "the worker's thread can be opened");
        let suspended = unsafe { SuspendThread(thread) };
        unsafe { CloseHandle(thread) };
        assert_ne!(suspended, u32::MAX, "the worker's thread is suspended");

        let claim = claim_in(&out, "master.fbx");
        fs::write(&claim, record("convert", child.id(), created, "suspended-owner")).unwrap();
        let result = convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        );
        let _ = child.kill();
        let _ = child.wait();

        let refusal = result.expect_err("a suspended owner is alive, so it is never stolen");
        assert_eq!(refusal.code, "conversion_in_progress", "{}", refusal.detail);
        assert!(
            fs::read_to_string(&claim).unwrap().contains("suspended-owner"),
            "the suspended owner's record is untouched"
        );
        assert_eq!(fs::read(out.join("master.fbx")).unwrap(), b"current-output");
        assert!(!out.join("master.fbx.bak").exists());
    }

    // --- F3: crash-safe publication --------------------------------------

    fn staged(destination: &Path) -> PathBuf {
        let name = destination.file_name().unwrap().to_string_lossy().into_owned();
        destination.with_file_name(format!(".{name}.conversion-4242-0.tmp"))
    }

    fn digest_of(bytes: &[u8]) -> String {
        let scratch = std::env::temp_dir().join(format!(
            "nexora-f3-digest-{}-{}",
            std::process::id(),
            STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&scratch, bytes).expect("digest scratch");
        let digest = sha256_of(&scratch).expect("digest");
        let _ = fs::remove_file(&scratch);
        digest
    }

    fn record_from(
        destination: &Path,
        state: TxState,
        original: Option<&str>,
        backup: Option<usize>,
        artifact: &str,
        pid: u32,
        created: u64,
    ) -> Transaction {
        // The contract records the canonical destination, so a fixture must too.
        let canonical = fs::canonicalize(destination).unwrap_or_else(|_| destination.to_path_buf());
        let destination = canonical.as_path();
        Transaction {
            transaction: "0123456789abcdef0123456789abcdef".to_string(),
            operation: "convert".to_string(),
            owner: "test-owner".to_string(),
            pid,
            created,
            source: destination
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("master.glb")
                .to_string_lossy()
                .into_owned(),
            source_digest: "0".repeat(64),
            staging: staged(destination).to_string_lossy().into_owned(),
            artifact_digest: artifact.to_string(),
            destination: destination.to_string_lossy().into_owned(),
            destination_digest: original.map(str::to_string),
            backup: backup.map(|generation| backup_name(destination, generation).to_string_lossy().into_owned()),
            generation: backup,
            state,
        }
    }

    fn journal_record(
        destination: &Path,
        state: TxState,
        original: Option<&str>,
        backup: Option<usize>,
        artifact: &str,
    ) -> Transaction {
        record_from(destination, state, original, backup, artifact, 4242, 7)
    }

    fn place(destination: &Path, record: &Transaction) {
        RealFs
            .write_state(&journal_at(destination), &record.encode())
            .expect("the journal is recorded");
    }

    fn journal_at(destination: &Path) -> PathBuf {
        transaction_journal_path(destination)
    }

    /// Production only ever recovers the canonical destination, so a fixture that
    /// compares against a journal must name it the same way.
    fn canonical(path: &Path) -> PathBuf {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    /// Recovery as production runs it: under the claim, and only under the claim.
    fn recover(destination: &Path) -> Result<Option<&'static str>, ConversionRefusal> {
        let claim = Claim::take(&RealFs, destination)?;
        let outcome = recover_transaction(&RealFs, destination, &claim);
        drop(claim);
        outcome
    }

    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut entries: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
            .expect("snapshot")
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap_or_default(),
                )
            })
            .collect();
        entries.sort();
        entries
    }

    /// A preparation helper: `project/out/master.fbx`, its generation-0 backup, and a
    /// complete staged artifact beside them.
    fn publication_fixture(name: &str) -> (Sandbox, PathBuf, PathBuf, String, String) {
        let sandbox = Sandbox::new(name);
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        fs::write(out.join("master.fbx.bak"), b"earlier-generation").unwrap();
        let destination = canonical(&destination);
        let original = digest_of(b"current-output");
        let artifact = digest_of(b"fbx-derived");
        (sandbox, out, destination, original, artifact)
    }

    #[test]
    fn a_prepared_transaction_is_discarded_without_touching_the_destination() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f3-prepared");
        let staging = staged(&destination);
        fs::write(&staging, b"fbx-derived").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Prepared, Some(&original), None, &artifact),
        );

        let action = recover(&destination).expect("a prepared transaction is resolvable");
        assert!(action.expect("resolved").contains("discarded"), "{action:?}");
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
        assert!(!staging.exists(), "its inert staged artifact was removed");
    }

    #[test]
    fn a_reserved_transaction_removes_only_its_proven_empty_reservation() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f3-reserved");
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"").unwrap();
        fs::write(journal_path(&destination), b"1\n").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        recover(&destination).expect("a reserved transaction is resolvable");
        assert!(!reserved.exists(), "the proven empty reservation is removed");
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
        assert_eq!(fs::read_to_string(journal_path(&destination)).unwrap(), "1\n", "the high-water is never rolled back");
    }

    #[test]
    fn a_lagging_generation_record_is_extended_before_the_empty_reservation_is_removed() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-reserved-lag");
        let reserved = backup_name(&destination, 4);
        fs::write(&reserved, b"").unwrap();
        // The high-water still says 2. The reservation is provably this transaction's
        // (the record names generation 4 and the destination is untouched), so recovery
        // extends the record to 4 *before* removing the file: without that, a later
        // allocation could hand generation 4 out again.
        fs::write(journal_path(&destination), b"2\n").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(4), &artifact),
        );

        recover(&destination).expect("a reserved transaction is resolvable");
        assert!(!reserved.exists(), "the proven empty reservation is removed");
        assert_eq!(
            fs::read_to_string(journal_path(&destination)).unwrap(),
            "4\n",
            "the generation record was extended before the name was dropped"
        );
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");

        let next = allocate_backup_path(&RealFs, &destination, &mut |_| Ok(())).unwrap();
        assert!(
            next.ends_with("master.fbx.bak.5"),
            "a removed reservation never permits reuse, chose {}",
            next.display()
        );
    }

    #[test]
    fn a_reserved_transaction_with_the_destination_moved_restores_it() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f3-rollback");
        let preserved = backup_name(&destination, 1);
        fs::rename(&destination, &preserved).unwrap();
        let staging = staged(&destination);
        fs::write(&staging, b"fbx-derived").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        let action = recover(&destination).expect("the move is resolvable");
        assert!(action.expect("resolved").contains("restored"), "{action:?}");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output", "the previous bytes are back");
        assert!(!preserved.exists(), "the backup name was consumed by the restore");
        assert!(!journal_at(&destination).exists());
        assert!(!staging.exists(), "its inert staged artifact was removed");
        assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
    }

    #[test]
    fn a_published_transaction_is_completed_and_never_republished() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f3-published");
        let preserved = backup_name(&destination, 1);
        fs::rename(&destination, &preserved).unwrap();
        fs::write(&destination, b"fbx-derived").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Publishing, Some(&original), Some(1), &artifact),
        );

        let action = recover(&destination).expect("an already published transaction is resolvable");
        assert!(action.expect("resolved").contains("already published"), "{action:?}");
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert_eq!(fs::read(&preserved).unwrap(), b"current-output");
        assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
    }

    #[test]
    fn a_publishing_transaction_with_the_destination_missing_restores_the_backup() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-publishing");
        let preserved = backup_name(&destination, 1);
        fs::rename(&destination, &preserved).unwrap();
        let staging = staged(&destination);
        fs::write(&staging, b"fbx-derived").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Publishing, Some(&original), Some(1), &artifact),
        );

        recover(&destination).expect("the interrupted publication is resolvable");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert!(!preserved.exists());
        assert!(!journal_at(&destination).exists());
        assert!(!staging.exists(), "its inert staged artifact was removed");
    }

    #[test]
    fn a_rollback_that_already_happened_is_completed_rather_than_refused() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-rolled-back");
        // Exactly what a crash in the middle of a rollback leaves behind.
        place(
            &destination,
            &journal_record(&destination, TxState::Publishing, Some(&original), Some(1), &artifact),
        );
        assert!(!backup_name(&destination, 1).exists());

        let action = recover(&destination).expect("a completed rollback is not a refusal");
        assert!(action.expect("resolved").contains("already restored"), "{action:?}");
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    #[test]
    fn an_ambiguous_transaction_refuses_and_preserves_every_byte() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-ambiguous");
        let preserved = backup_name(&destination, 1);
        fs::write(&preserved, b"current-output").unwrap();
        // The destination holds bytes that are neither the artifact nor the bytes the
        // journal recorded, while the recorded backup exists: nothing can be decided.
        fs::write(&destination, b"written-by-someone-else").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );
        let before = snapshot(destination.parent().unwrap());

        let refusal = recover(&destination).expect_err("an ambiguous state is never resolved");
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
        assert_eq!(snapshot(destination.parent().unwrap()), before, "every byte is preserved");
    }

    #[test]
    fn a_published_record_with_a_missing_destination_refuses() {
        let (_sandbox, _out, destination, _original, artifact) = publication_fixture("f3-published-missing");
        let preserved = backup_name(&destination, 1);
        fs::rename(&destination, &preserved).unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Published, Some(&artifact), Some(1), &artifact),
        );

        let refusal = recover(&destination).expect_err("a missing published destination is refused");
        assert_eq!(refusal.code, "recovery_required");
        assert!(!destination.exists(), "nothing is re-published");
        assert_eq!(fs::read(&preserved).unwrap(), b"current-output");
        assert!(journal_at(&destination).exists(), "the record is kept for a human");
    }

    #[test]
    fn a_journal_that_names_another_destination_is_refused() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-foreign-destination");
        let mut record = journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact);
        record.destination = destination.with_file_name("other.fbx").to_string_lossy().into_owned();
        place(&destination, &record);
        let before = snapshot(destination.parent().unwrap());

        let refusal = recover(&destination).expect_err("a foreign destination is refused");
        assert_eq!(refusal.code, "recovery_required");
        assert_eq!(snapshot(destination.parent().unwrap()), before);
    }

    #[test]
    fn a_journal_that_names_a_path_outside_the_folder_is_refused() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f3-forged-path");
        let outside = out.parent().unwrap().join("elsewhere.fbx.bak");
        fs::write(&outside, b"outside-bytes").unwrap();
        let mut record = journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact);
        record.backup = Some(outside.to_string_lossy().into_owned());
        record.generation = Some(1);
        place(&destination, &record);

        let refusal = recover(&destination).expect_err("a backup outside the folder is refused");
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
        assert_eq!(fs::read(&outside).unwrap(), b"outside-bytes", "nothing outside the namespace is touched");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    #[test]
    fn a_journal_whose_generation_disagrees_with_its_backup_name_is_refused() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-generation-mismatch");
        let mut record = journal_record(&destination, TxState::Reserved, Some(&original), Some(3), &artifact);
        record.generation = Some(2);
        place(&destination, &record);

        let refusal = recover(&destination).expect_err("a mismatched generation is refused");
        assert_eq!(refusal.code, "recovery_required");
        assert!(!backup_name(&destination, 3).exists());
    }

    #[test]
    fn a_journal_that_names_a_foreign_staging_path_is_refused() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f3-foreign-staging");
        let mut record = journal_record(&destination, TxState::Prepared, Some(&original), None, &artifact);
        record.staging = out.join("someone-elses.tmp").to_string_lossy().into_owned();
        place(&destination, &record);

        let refusal = recover(&destination).expect_err("a foreign staging path is refused");
        assert_eq!(refusal.code, "recovery_required");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    #[test]
    fn corrupt_and_version_unknown_journals_refuse_and_are_preserved() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-corrupt");
        let good = journal_record(&destination, TxState::Prepared, Some(&original), None, &artifact).encode();
        let cases = vec![
            "".to_string(),
            "nexora-conversion-journal 2\nstate=prepared\n".to_string(),
            "nexora-conversion-journal 1\n".to_string(),
            good.replace("state=prepared", "state=halfway"),
            good.replace("state=prepared", "state=prepared\nstate=prepared"),
            good.replace(&artifact, "not-a-digest"),
            format!("{good}unknown=1\n"),
            good.replace("transaction=", "transaction=zz"),
        ];
        for text in cases {
            fs::write(journal_at(&destination), &text).unwrap();
            let refusal = recover(&destination).expect_err("an unreadable journal is never acted on");
            assert_eq!(refusal.code, "recovery_required", "{text:?}: {}", refusal.detail);
            assert_eq!(fs::read_to_string(journal_at(&destination)).unwrap(), text, "the record is untouched");
            assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        }
    }

    #[test]
    fn an_unreadable_journal_is_not_treated_as_absent() {
        let (_sandbox, _out, destination, _original, _artifact) = publication_fixture("f3-unreadable");
        let scripted = ScriptedFs::new();
        scripted.fail_state_read.set(true);
        let claim = Claim::take(&scripted, &destination).expect("a claim needs no journal read");
        let refusal = recover_transaction(&scripted, &destination, &claim)
            .expect_err("an unreadable journal is unknown, not absent");
        drop(claim);
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
    }

    #[test]
    fn recovery_twice_is_idempotent() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-idempotent");
        let preserved = backup_name(&destination, 1);
        fs::rename(&destination, &preserved).unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        recover(&destination).expect("the first recovery resolves it");
        let after_first = snapshot(destination.parent().unwrap());
        let second = recover(&destination).expect("the second recovery has nothing to refuse");
        assert!(second.is_none(), "there is no transaction left to resolve");
        assert_eq!(snapshot(destination.parent().unwrap()), after_first, "the second recovery changed nothing");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    #[cfg(windows)]
    #[test]
    fn a_live_foreign_owner_in_the_journal_is_refused() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f3-live-owner");
        let mut holder = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a live helper");
        let created = process_created(holder.id()).expect("the helper's creation time");
        place(
            &destination,
            &record_from(&destination, TxState::Prepared, Some(&original), None, &artifact, holder.id(), created),
        );

        let refusal = recover(&destination).expect_err("a live owner contradicts the claim");
        let _ = holder.kill();
        let _ = holder.wait();
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
        assert!(journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    #[test]
    fn aliases_recover_the_same_transaction() {
        let sandbox = Sandbox::new("f3-alias");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        let original = digest_of(b"current-output");
        let artifact = digest_of(b"fbx-derived");
        fs::write(&destination, b"fbx-derived").unwrap();
        let destination = canonical(&destination);
        fs::write(backup_name(&destination, 1), b"current-output").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Publishing, Some(&original), Some(1), &artifact),
        );

        let published = convert_and_publish(
            &sandbox.spec(sandbox.source(), out.join("master.fbx."), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("the alias spelling finds and settles the same transaction");

        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert!(!journal_at(&destination).exists(), "one journal, one transaction");
        assert_eq!(fs::read(backup_name(&destination, 1)).unwrap(), b"current-output");
        assert!(
            published.backup.expect("preserved").ends_with("master.fbx.bak.2"),
            "the settled transaction does not disturb the generation chain"
        );
    }

    // --- L2: the published artifact is observed at its destination ------------

    /// Publish `master.fbx` over a previous destination through the recording path,
    /// with a scripted tamper applied inside the publish rename and a spy receipt
    /// encoder, and return what the contract reported.
    fn publish_unverified_probe(
        name: &str,
        tamper: Option<Tamper>,
        fail_observe: bool,
    ) -> (Sandbox, PathBuf, PathBuf, SpyEvidence, PublishedConversion) {
        let sandbox = Sandbox::new(name);
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let receipt = destination.with_file_name("master.fbx.derivation");
        let scripted = ScriptedFs::new();
        scripted.tamper_after_publish.set(tamper);
        scripted.fail_observe.set(fail_observe);
        let spy = SpyEvidence::new(receipt.clone());
        let published = convert_and_publish_recording_with(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
            Some(&spy),
            None,
        )
        .expect("the publication happened, so the call succeeds even when it is unverified");
        (sandbox, destination, receipt, spy, published)
    }

    /// The three things an unverified publication must report, in one place.
    fn assert_unverified(published: &PublishedConversion) {
        assert!(
            !published.verified,
            "the destination was not re-observed as the staged artifact"
        );
        assert_eq!(
            published.record(),
            PublicationRecord::Finalised,
            "the publication happened and its journal says so; verification does not rewrite that"
        );
        match &published.evidence {
            EvidenceOutcome::NotRecorded(reason) => {
                assert!(
                    reason.contains("could not be verified")
                        && reason.contains("no receipt was recorded"),
                    "the outcome must name verification as the reason: {reason}"
                );
            }
            other => panic!("an unverified publication carries no evidence: {other:?}"),
        }
        assert!(
            published.to_string().contains("UNVERIFIED"),
            "the publication's own description never hides it: {published}"
        );
    }

    #[test]
    fn a_verified_publication_records_its_receipt_after_the_destination_is_observed() {
        let sandbox = Sandbox::new("l2-verified");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let receipt = destination.with_file_name("master.fbx.derivation");
        let spy = SpyEvidence::new(receipt.clone());

        let published = convert_and_publish_recording_with(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &ScriptedFs::new(),
            Some(&spy),
            None,
        )
        .expect("a verified publication");

        assert!(published.verified);
        assert_eq!(published.record(), PublicationRecord::Finalised);
        assert_eq!(published.evidence, EvidenceOutcome::Recorded);
        assert_eq!(spy.calls.get(), 1, "a verified publication records exactly once");
        assert_eq!(fs::read(&receipt).unwrap(), b"spy-receipt");
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert_eq!(published.bytes, fs::metadata(&destination).unwrap().len());
        assert_eq!(published.digest, sha256_of(&destination).unwrap());
        assert_eq!(
            fs::read(backup_name(&destination, 0)).unwrap(),
            b"current-output",
            "the previous destination is still preserved"
        );
    }

    #[test]
    fn a_destination_that_disappeared_after_the_rename_is_unverified() {
        let (_sandbox, destination, receipt, spy, published) =
            publish_unverified_probe("l2-disappeared", Some(Tamper::Delete), false);

        assert_unverified(&published);
        assert_eq!(spy.calls.get(), 0, "an unverified artifact gets no receipt");
        assert!(!receipt.exists(), "no receipt may describe an unverified publication");
        assert!(
            !destination.exists(),
            "verification observes what is there; it never re-creates the artifact"
        );
        assert_eq!(
            fs::read(backup_name(&destination, 0)).unwrap(),
            b"current-output",
            "the previous bytes are preserved, neither restored over nor deleted"
        );
        assert!(!journal_at(&destination).exists(), "no transaction journal is left behind");
    }

    #[test]
    fn a_destination_with_other_bytes_of_the_same_length_is_unverified() {
        let (_sandbox, destination, receipt, spy, published) =
            publish_unverified_probe("l2-wrong-bytes", Some(Tamper::RewriteSameLength), false);

        assert_unverified(&published);
        assert_eq!(spy.calls.get(), 0);
        assert!(!receipt.exists());
        assert_eq!(
            fs::metadata(&destination).unwrap().len(),
            published.bytes,
            "only the digest can tell these bytes apart from the staged ones"
        );
        assert_ne!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert_eq!(
            fs::read(backup_name(&destination, 0)).unwrap(),
            b"current-output",
            "a verification failure never rolls the publication back"
        );
    }

    #[test]
    fn a_destination_of_the_wrong_size_is_unverified() {
        let (_sandbox, destination, receipt, spy, published) =
            publish_unverified_probe("l2-wrong-size", Some(Tamper::Truncate), false);

        assert_unverified(&published);
        assert_eq!(spy.calls.get(), 0);
        assert!(!receipt.exists());
        assert_eq!(
            fs::read(&destination).unwrap(),
            b"short",
            "the published bytes are left exactly as they are, never repaired or deleted"
        );
        assert_ne!(fs::metadata(&destination).unwrap().len(), published.bytes);
    }

    #[test]
    fn a_non_regular_destination_is_unverified() {
        let (_sandbox, destination, receipt, spy, published) =
            publish_unverified_probe("l2-not-a-file", Some(Tamper::ReplaceWithDirectory), false);

        assert_unverified(&published);
        assert_eq!(spy.calls.get(), 0);
        assert!(!receipt.exists());
        assert!(destination.is_dir(), "the folder is reported, not removed");
    }

    #[test]
    fn a_verification_read_failure_is_unverified_and_never_a_receipt() {
        let (_sandbox, destination, receipt, spy, published) =
            publish_unverified_probe("l2-read-failure", None, true);

        assert_unverified(&published);
        assert_eq!(spy.calls.get(), 0, "a receipt requires a successful verification");
        assert!(!receipt.exists());
        assert_eq!(
            fs::read(&destination).unwrap(),
            b"fbx-derived",
            "the bytes may well be right; without a read they are not proven, and are not vouched for"
        );
        assert!(!journal_at(&destination).exists());
    }

    #[test]
    fn a_record_that_cannot_be_finalised_after_publication_still_publishes() {
        let sandbox = Sandbox::new("f3-final-record");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_published_record.set(true);

        let published = convert_and_publish_with(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        )
        .expect("a publication is not withheld because its record could not be finalised");

        assert!(
            !published.record_finalised,
            "a failed final record is reported, not swallowed"
        );
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert!(published.backup.expect("preserved").ends_with("master.fbx.bak"));
        let destination = canonical(&destination);
        assert!(!journal_at(&destination).exists(), "the unfinalised record is dropped");
        let after = recover(&destination).expect("nothing to refuse");
        assert!(after.is_none(), "and a later recovery does not roll it back");
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
    }

    // ---- F1: the publication record reaches the caller -------------------------

    #[test]
    fn a_finalised_publication_reports_a_finalised_record() {
        let sandbox = Sandbox::new("f1-finalised");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();

        let published = convert_and_publish(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("a first publication succeeds");

        assert!(published.record_finalised);
        assert_eq!(published.record(), PublicationRecord::Finalised);
        assert!(published.record().is_finalised());
        assert_eq!(published.record().summary(), "publication journal finalised");
        let line = published.to_string();
        assert!(line.contains("publication journal finalised"), "{line}");
        assert!(!line.contains("NOT finalised"), "{line}");
        assert_eq!(fs::read(&published.destination).unwrap(), b"fbx-derived");
    }

    /// A publication whose final record could not be written is **not** a conversion
    /// failure: it is reported, the bytes stay published, and nothing rolls it back.
    #[test]
    fn a_published_but_unfinalised_conversion_is_reported_not_refused() {
        let sandbox = Sandbox::new("f1-unconfirmed");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_published_record.set(true);

        let published = convert_and_publish_with(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        )
        .expect("an unfinalised record is not a conversion failure");

        assert!(!published.record_finalised);
        assert_eq!(published.record(), PublicationRecord::Unconfirmed);
        assert!(!published.record().is_finalised());
        assert!(published.to_string().contains("NOT finalised"), "{published}");
        assert_eq!(published.bytes, 11);
        assert_eq!(
            fs::read(&published.destination).unwrap(),
            b"fbx-derived",
            "the published bytes are kept"
        );
        let backup = published.backup.clone().expect("the previous bytes are preserved");
        assert_eq!(fs::read(&backup).unwrap(), b"current-output");

        // No later recovery undoes a publication that already happened.
        let destination = canonical(&destination);
        assert!(recover(&destination).expect("nothing to refuse").is_none());
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert_eq!(fs::read(&backup).unwrap(), b"current-output");
    }

    /// The adapter exposes the publication result, not a bare path: the record state
    /// survives the derivation boundary.
    #[test]
    fn the_adapter_publishes_and_keeps_the_record_state() {
        let sandbox = Sandbox::new("f1-adapter-result");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let converter = FbxConverter {
            derivation: RecordingDerivation::new(destination.clone(), b"fbx-derived"),
        };

        let published = converter
            .publish(&sandbox.spec(
                sandbox.source(),
                destination.clone(),
                ReplacePolicy::ReplaceDerived,
            ))
            .expect("the adapter publishes through the contract");

        assert_eq!(published.record(), PublicationRecord::Finalised);
        assert_eq!(fs::read(&published.destination).unwrap(), b"fbx-derived");
        let backup = published.backup.as_ref().expect("the previous bytes are preserved");
        assert_eq!(fs::read(backup).unwrap(), b"current-output");
    }

    /// A delivery result for the end-to-end assertions: the same shape the Tauri
    /// command flattens onto the wire.
    fn delivery_outcome(
        record: Option<PublicationRecord>,
    ) -> crate::engine_delivery::DeliveryOutcome {
        crate::engine_delivery::DeliveryOutcome {
            engine: crate::engine_delivery::Engine::Godot,
            project_root: "C:/Games/Game".into(),
            destination_folder: "C:/Games/Game/assets/nexora".into(),
            target_path: "C:/Games/Game/assets/nexora/master.fbx".into(),
            target_format: "fbx".into(),
            conversion: Some("FBX twin".into()),
            status: "ready_for_import".into(),
            message: "written".into(),
            bytes_written: 11,
            replaced_existing: true,
            backup_path: None,
            import_confirmed: false,
            fbx_publication: None,
        }
        .with_fbx_publication(record)
    }

    /// The publication record crosses the delivery-result boundary intact, and the
    /// three states stay distinguishable on the wire.
    #[test]
    fn the_publication_record_survives_the_delivery_boundary() {
        let absent = delivery_outcome(None);
        let finalised = delivery_outcome(Some(PublicationRecord::Finalised));
        let unconfirmed = delivery_outcome(Some(PublicationRecord::Unconfirmed));

        assert_eq!(absent.fbx_publication, None);
        assert_ne!(absent.fbx_publication, finalised.fbx_publication);
        assert_ne!(finalised.fbx_publication, unconfirmed.fbx_publication);
        assert_eq!(
            unconfirmed.status, "ready_for_import",
            "status drives delete-blocking and the autopilot, so it is never repurposed"
        );
        assert!(
            unconfirmed.message.contains("journal was not finalised")
                && unconfirmed.message.contains("will not be rolled back"),
            "{}",
            unconfirmed.message
        );
        assert!(!finalised.message.contains("not finalised"));

        assert!(
            serde_json::to_value(&absent)
                .unwrap()
                .get("fbxPublication")
                .is_none(),
            "no information is not a state"
        );
        assert_eq!(
            serde_json::to_value(&finalised).unwrap()["fbxPublication"],
            serde_json::json!("finalised")
        );
        assert_eq!(
            serde_json::to_value(&unconfirmed).unwrap()["fbxPublication"],
            serde_json::json!("unconfirmed")
        );
    }

    /// A real unconfirmed publication reaches the delivery result, keeps both files,
    /// and is never rolled back.
    #[test]
    fn an_unconfirmed_publication_reaches_the_delivery_result_without_rollback() {
        let sandbox = Sandbox::new("e2e-unconfirmed");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_published_record.set(true);

        let published = convert_and_publish_with(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &scripted,
        )
        .expect("the conversion publishes");

        let outcome = delivery_outcome(Some(published.record()));
        assert_eq!(outcome.fbx_publication, Some(PublicationRecord::Unconfirmed));
        assert!(outcome.message.contains("will not be rolled back"));
        assert_eq!(fs::read(&published.destination).unwrap(), b"fbx-derived");
        let backup = published.backup.clone().expect("the previous bytes are preserved");
        assert_eq!(fs::read(&backup).unwrap(), b"current-output");

        let destination = canonical(&destination);
        assert!(recover(&destination).expect("nothing to refuse").is_none());
        assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
        assert_eq!(fs::read(&backup).unwrap(), b"current-output");
    }

    // ---- Unity twin (F1): the production deployment path ----------------------

    /// The approved master at the legacy managed location, with whatever twin is
    /// already beside it.
    fn unity_twin_fixture(name: &str) -> (Sandbox, PathBuf, PathBuf) {
        let sandbox = Sandbox::new(name);
        let project = sandbox.project();
        let masters = project.join("assets").join("masters");
        fs::create_dir_all(&masters).unwrap();
        let master = masters.join("sword.glb");
        fs::write(&master, b"glb-master").unwrap();
        (sandbox, project, master)
    }

    #[test]
    fn the_unity_twin_is_published_to_the_exact_legacy_destination() {
        let (_sandbox, root, master) = unity_twin_fixture("unity-twin-dest");
        let twin_path = crate::asset_delivery::fbx_twin_path(&master);
        assert_eq!(
            twin_path,
            master.with_extension("fbx"),
            "the destination must be exactly the legacy twin path"
        );
        fs::write(&twin_path, b"previous-twin").unwrap();

        let twin = crate::asset_delivery::publish_fbx_twin_recording_with(
            &root,
            &master,
            &FakeConverter::ok(),
            &RealFs,
            None,
        );

        assert_eq!(
            twin,
            crate::asset_delivery::FbxTwin::Published(PublicationRecord::Finalised)
        );
        assert_eq!(fs::read(&twin_path).unwrap(), b"fbx-derived");
        assert_eq!(
            fs::read(master.with_extension("fbx.bak")).unwrap(),
            b"previous-twin",
            "the previous twin is preserved, never overwritten in place"
        );
        assert_eq!(fs::read(&master).unwrap(), b"glb-master", "the master is untouched");
        assert!(master.with_extension("fbx").is_file(), "legacy readers resolve this path");

        let outcome = delivery_outcome(twin.record());
        assert_eq!(outcome.fbx_publication, Some(PublicationRecord::Finalised));
        assert!(!outcome.message.contains("not finalised"));
    }

    #[test]
    fn an_unconfirmed_unity_twin_is_kept_and_reported_as_unconfirmed() {
        let (_sandbox, root, master) = unity_twin_fixture("unity-twin-unconfirmed");
        let twin_path = crate::asset_delivery::fbx_twin_path(&master);
        fs::write(&twin_path, b"previous-twin").unwrap();
        let scripted = ScriptedFs::new();
        scripted.fail_published_record.set(true);

        let twin = crate::asset_delivery::publish_fbx_twin_recording_with(
            &root,
            &master,
            &FakeConverter::ok(),
            &scripted,
            None,
        );

        assert_eq!(
            twin,
            crate::asset_delivery::FbxTwin::Published(PublicationRecord::Unconfirmed)
        );
        assert_eq!(fs::read(&twin_path).unwrap(), b"fbx-derived", "the published twin is kept");
        assert_eq!(
            fs::read(master.with_extension("fbx.bak")).unwrap(),
            b"previous-twin"
        );
        // A completed publication is never rolled back by a later recovery.
        assert!(
            recover(&canonical(&twin_path))
                .expect("nothing to refuse")
                .is_none()
        );
        assert_eq!(fs::read(&twin_path).unwrap(), b"fbx-derived");

        let outcome = delivery_outcome(twin.record());
        assert_eq!(outcome.fbx_publication, Some(PublicationRecord::Unconfirmed));
        assert!(outcome.message.contains("will not be rolled back"));
        assert_ne!(outcome.fbx_publication, Some(PublicationRecord::Finalised));
    }

    #[test]
    fn a_refused_unity_twin_is_never_replaced_by_the_legacy_derivation() {
        let (_sandbox, root, master) = unity_twin_fixture("unity-twin-refused");
        let twin_path = crate::asset_delivery::fbx_twin_path(&master);
        fs::write(&twin_path, b"previous-twin").unwrap();
        let failing = FakeConverter {
            bytes: Vec::new(),
            fail: true,
            write_elsewhere: None,
            touch_source: false,
        };

        let twin = crate::asset_delivery::publish_fbx_twin_recording_with(
            &root,
            &master,
            &failing,
            &RealFs,
            None,
        );

        assert_eq!(
            twin,
            crate::asset_delivery::FbxTwin::NotPublished("converter_failed".into())
        );
        assert_eq!(
            fs::read(&twin_path).unwrap(),
            b"previous-twin",
            "a refusal leaves the previous twin byte-identical instead of falling back"
        );
        assert!(
            !master.with_extension("fbx.bak").exists(),
            "nothing was replaced, so nothing was preserved"
        );
        assert_eq!(fs::read(&master).unwrap(), b"glb-master");
        assert_eq!(twin.record(), None, "a refusal is not a publication");
        assert_eq!(twin.refusal(), Some("converter_failed"));
        assert_eq!(delivery_outcome(twin.record()).fbx_publication, None);
    }

    #[test]
    fn no_twin_and_a_refused_twin_are_never_a_finalised_publication() {
        assert_eq!(crate::asset_delivery::FbxTwin::Legacy.record(), None);
        assert_eq!(
            crate::asset_delivery::FbxTwin::NotPublished("converter_failed".into()).record(),
            None
        );
        assert_ne!(
            crate::asset_delivery::FbxTwin::NotPublished("converter_failed".into()),
            crate::asset_delivery::FbxTwin::Published(PublicationRecord::Finalised)
        );
        assert_eq!(delivery_outcome(None).fbx_publication, None);
        assert_ne!(
            delivery_outcome(None).fbx_publication,
            delivery_outcome(Some(PublicationRecord::Finalised)).fbx_publication
        );
    }

    // ---- F2R-5: empty reservations and inert staged leftovers --------------------

    /// The reservation a record names is removed, and the generation it used is never
    /// handed out again.
    #[test]
    fn a_proven_empty_reservation_is_removed_and_its_generation_is_never_reused() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f5-remove");
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"").unwrap();
        fs::write(journal_path(&destination), b"1\n").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        let action = recover(&destination).expect("a reserved transaction is resolvable");
        assert!(action.expect("resolved").contains("removed"), "{action:?}");
        assert!(!reserved.exists(), "the empty reservation was removed");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
        assert_eq!(
            fs::read_to_string(journal_path(&destination)).unwrap(),
            "1\n",
            "the high-water is never rolled back"
        );

        let next = allocate_backup_path(&RealFs, &destination, &mut |_| Ok(())).unwrap();
        assert!(
            next.ends_with("master.fbx.bak.2"),
            "generation 1 must not return, chose {}",
            next.display()
        );
    }

    /// A zero-byte backup that no record names is a user's file: a successful
    /// conversion whose backup the user later emptied looks exactly like it.
    #[test]
    fn an_empty_backup_no_record_names_is_preserved() {
        let (_sandbox, out, destination, original, artifact) = publication_fixture("f5-unowned-empty");
        let emptied = backup_name(&destination, 1);
        fs::write(&emptied, b"").unwrap();
        fs::write(journal_path(&destination), b"1\n").unwrap();
        // The attempt died before it allocated anything, so no generation is named.
        place(
            &destination,
            &journal_record(&destination, TxState::Prepared, Some(&original), None, &artifact),
        );

        recover(&destination).expect("a prepared transaction is resolvable");
        assert!(
            emptied.exists(),
            "an empty backup the record does not name is never removed"
        );
        assert_eq!(fs::read(&emptied).unwrap(), b"", "byte-identical, not merely present");
        assert_eq!(fs::read(journal_path(&destination)).unwrap(), b"1\n");
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
        assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
    }

    /// An occupant at the reserved name that this transaction could not have left is
    /// a contradiction: refuse and keep every byte.
    #[test]
    fn a_non_empty_file_at_the_reserved_generation_refuses() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f5-occupied");
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"someone-else").unwrap();
        fs::write(journal_path(&destination), b"1\n").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        let refusal = recover(&destination).expect_err("a contradiction must refuse");
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
        assert_eq!(
            fs::read(&reserved).unwrap(),
            b"someone-else",
            "an unverified backup is never overwritten or removed"
        );
        assert!(journal_at(&destination).exists(), "nothing was settled on a contradiction");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    /// A generation record recovery cannot interpret is never rewritten to free a name.
    #[test]
    fn a_corrupt_generation_record_keeps_its_empty_reservation() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f5-corrupt");
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"").unwrap();
        fs::write(journal_path(&destination), b"not-a-number\n").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        recover(&destination).expect("the transaction itself is still resolvable");
        assert!(
            reserved.exists(),
            "the reservation is kept when the generation record cannot be extended"
        );
        assert_eq!(
            fs::read_to_string(journal_path(&destination)).unwrap(),
            "not-a-number\n",
            "a record it cannot read is never rewritten"
        );
        assert!(!journal_at(&destination).exists(), "the transaction is settled");
    }

    /// A live converter's empty reservation belongs to it.
    #[test]
    fn a_live_owner_keeps_its_empty_reservation() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f5-live");
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"").unwrap();
        fs::write(journal_path(&destination), b"1\n").unwrap();
        let mut holder = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a live helper");
        let created = process_created(holder.id()).expect("the helper's creation time");
        place(
            &destination,
            &record_from(
                &destination,
                TxState::Reserved,
                Some(&original),
                Some(1),
                &artifact,
                holder.id(),
                created,
            ),
        );

        let refusal = recover(&destination).expect_err("a live owner contradicts the claim");
        let _ = holder.kill();
        let _ = holder.wait();
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
        assert!(reserved.exists(), "an active reservation is never removed");
        assert_eq!(fs::read(&reserved).unwrap(), b"");
        assert!(journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    /// A pid that a different live process has since reused is not a live owner of the
    /// record: the recorded creation time cannot be that process's, so the reservation
    /// is settled instead of being left to a stranger.
    #[test]
    fn a_reused_pid_does_not_keep_its_reservation_alive() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f5-pid-reuse");
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"").unwrap();
        fs::write(journal_path(&destination), b"1\n").unwrap();
        let mut holder = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a live helper");
        let created = process_created(holder.id()).expect("the helper's creation time");
        place(
            &destination,
            &record_from(
                &destination,
                TxState::Reserved,
                Some(&original),
                Some(1),
                &artifact,
                holder.id(),
                created.wrapping_sub(1),
            ),
        );

        let action = recover(&destination).expect("the recorded instance is provably gone");
        let _ = holder.kill();
        let _ = holder.wait();
        assert!(action.expect("resolved").contains("removed"), "{action:?}");
        assert!(!reserved.exists(), "the dead instance's reservation was settled");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    /// The staged reservation the record names is removed even when the converter never
    /// wrote: an empty file at that exact name is this transaction's own leftover.
    #[test]
    fn an_empty_staged_reservation_named_by_the_record_is_removed() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f5-empty-staging");
        let staging = staged(&destination);
        fs::write(&staging, b"").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Prepared, Some(&original), None, &artifact),
        );

        recover(&destination).expect("a prepared transaction is resolvable");
        assert!(!staging.exists(), "its empty staged reservation was removed");
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    /// Staged bytes this transaction did not produce are not its leftover.
    #[test]
    fn a_staged_file_holding_other_bytes_refuses_and_is_preserved() {
        let (_sandbox, _out, destination, original, artifact) = publication_fixture("f5-foreign-staging");
        let staging = staged(&destination);
        fs::write(&staging, b"someone-else").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Prepared, Some(&original), None, &artifact),
        );

        let refusal = recover(&destination).expect_err("a foreign staged file must refuse");
        assert_eq!(refusal.code, "recovery_required", "{}", refusal.detail);
        assert_eq!(fs::read(&staging).unwrap(), b"someone-else");
        assert!(journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output");
    }

    /// Zero-byte files and temporaries nothing names are never adopted, whatever they
    /// look like: a name is not ownership.
    #[test]
    fn foreign_empty_files_and_temporaries_are_preserved() {
        let sandbox = Sandbox::new("f5-foreign-siblings");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        fs::write(&destination, b"current-output").unwrap();
        let user_empty = out.join("notes.txt");
        fs::write(&user_empty, b"").unwrap();
        let lock_temp = out.join("master.fbx.bak.allocate.new-999999-0");
        fs::write(&lock_temp, b"complete-owner-record").unwrap();
        let journal_temp = out.join("master.fbx.bak.generations.tmp-999999-0");
        fs::write(&journal_temp, b"7\n").unwrap();
        let staging_shaped = out.join(".master.fbx.conversion-999999-0.tmp");
        fs::write(&staging_shaped, b"").unwrap();

        let published = convert_and_publish_with(
            &sandbox.spec(sandbox.source(), destination.clone(), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &RealFs,
        )
        .expect("foreign siblings do not block a conversion");
        assert_eq!(published.bytes, 11);
        recover(&canonical(&destination)).expect("there is nothing to refuse");

        assert_eq!(fs::read(&user_empty).unwrap(), b"", "a foreign empty file is untouched");
        assert_eq!(fs::read(&lock_temp).unwrap(), b"complete-owner-record");
        assert_eq!(fs::read(&journal_temp).unwrap(), b"7\n");
        assert_eq!(
            fs::read(&staging_shaped).unwrap(),
            b"",
            "a staging-shaped name no record names is not adopted"
        );
    }

    /// A conversion and a recovery of one destination run against each other: the
    /// loser changes nothing, and neither may lose the destination or a reservation.
    #[test]
    fn a_conversion_racing_recovery_keeps_its_own_reservation() {
        let sandbox = Sandbox::new("f5-race");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let plain = out.join("master.fbx");
        fs::write(&plain, b"current-output").unwrap();
        let source = sandbox.source();
        // The contract records the canonical identity; its *input* must be the ordinary
        // spelling, because a verbatim namespace path is refused by design.
        let destination = canonical(&plain);
        let original = digest_of(b"current-output");
        let artifact = digest_of(b"fbx-derived");
        fs::write(journal_path(&destination), b"0\n").unwrap();
        let reserved = backup_name(&destination, 1);
        fs::write(&reserved, b"").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );

        let recovery = {
            let destination = destination.clone();
            std::thread::spawn(move || recover(&destination))
        };
        let conversion = convert_and_publish_with(
            &sandbox.spec(source, plain, ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
            &RealFs,
        );
        let _ = recovery.join().expect("the recovery thread completes without panicking");

        let settled = fs::read(&destination).unwrap();
        assert!(
            settled == b"current-output" || settled == b"fbx-derived",
            "the destination is never lost or half-written: {:?}",
            String::from_utf8_lossy(&settled)
        );
        match conversion {
            Ok(published) => {
                assert_eq!(settled, b"fbx-derived");
                assert!(!reserved.exists(), "the empty reservation was settled");
                let backup = published.backup.expect("the previous bytes are preserved");
                assert!(
                    backup.ends_with("master.fbx.bak.2"),
                    "the settled generation is skipped, chose {}",
                    backup.display()
                );
                assert_eq!(fs::read(&backup).unwrap(), b"current-output");
            }
            Err(refusal) => {
                assert_eq!(settled, b"current-output", "a refused conversion changes nothing");
                assert!(
                    matches!(refusal.code, "conversion_in_progress" | "recovery_required"),
                    "{}",
                    refusal.code
                );
                // The recovery thread may have settled the reservation first; if the
                // file is still there it must still be the empty reservation.
                if reserved.exists() {
                    assert_eq!(fs::read(&reserved).unwrap(), b"");
                }
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum When {
        Before,
        After,
    }

    /// Stops the process at the Nth mutation, before or after it. `exit` is the
    /// point: no `Drop` runs, no staging cleanup runs, nothing unwinds — which is
    /// what a crash is, and what an unwinding panic would not be.
    struct CrashAt {
        inner: RealFs,
        point: usize,
        when: When,
        seen: std::cell::Cell<usize>,
    }

    impl CrashAt {
        fn new(point: usize, when: When) -> Self {
            Self { inner: RealFs, point, when, seen: std::cell::Cell::new(0) }
        }

        fn enter(&self) {
            let seen = self.seen.get() + 1;
            self.seen.set(seen);
            if seen == self.point && self.when == When::Before {
                std::process::exit(9);
            }
        }

        fn leave(&self) {
            if self.seen.get() == self.point && self.when == When::After {
                std::process::exit(9);
            }
        }
    }

    impl FsOps for CrashAt {
        fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.reserve(candidate);
            self.leave();
            outcome
        }

        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.rename(from, to);
            self.leave();
            outcome
        }

        fn remove(&self, path: &Path) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.remove(path);
            self.leave();
            outcome
        }

        fn is_dir(&self, path: &Path) -> bool {
            self.inner.is_dir(path)
        }

        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }

        fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
            self.inner.read_state(path)
        }

        fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.write_state(path, value);
            self.leave();
            outcome
        }

        fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.publish_exclusive(source, link);
            self.leave();
            outcome
        }

        fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.relocate(from, to);
            self.leave();
            outcome
        }

        fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
            self.enter();
            let outcome = self.inner.publish_evidence(final_path, text);
            self.leave();
            outcome
        }
    }

    #[cfg(windows)]
    #[test]
    // engine: free reason=child worker of a_crash_at_every_publication_mutation_is_recoverable; runs publication over FakeConverter and exits at the injected crash point conditional=NEXORA_F3_ROOT
    #[ignore = "spawned by a_crash_at_every_publication_mutation_is_recoverable"]
    fn crash_worker() {
        let Ok(root) = std::env::var("NEXORA_F3_ROOT") else {
            return;
        };
        let point: usize = std::env::var("NEXORA_F3_POINT")
            .expect("a crash point")
            .parse()
            .expect("a number");
        let when = if std::env::var("NEXORA_F3_WHEN").as_deref() == Ok("before") {
            When::Before
        } else {
            When::After
        };
        let project = PathBuf::from(root).join("project");
        let spec = ConversionSpec {
            root: project.clone(),
            source: project.join("master.glb"),
            destination: project.join("out").join("master.fbx"),
            replace: ReplacePolicy::ReplaceDerived,
        };
        let _ = convert_and_publish_with(&spec, &FakeConverter::ok(), &CrashAt::new(point, when));
        // Reaching here means the run finished before the injected point.
        std::process::exit(0);
    }

    #[cfg(windows)]
    #[test]
    fn a_crash_at_every_publication_mutation_is_recoverable() {
        let exe = std::env::current_exe().expect("the test binary");
        let mut crashed = 0usize;
        'points: for point in 1..=40 {
            for when in ["before", "after"] {
                let sandbox = Sandbox::new(&format!("f3-crash-{point}-{when}"));
                let out = sandbox.project().join("out");
                let destination = out.join("master.fbx");
                fs::create_dir_all(&out).unwrap();
                fs::write(&destination, b"current-output").unwrap();
                fs::write(out.join("master.fbx.bak"), b"earlier-generation").unwrap();
                // The conversion is called with the ordinary spelling (a verbatim path
                // is refused as an input); recovery names the canonical one, as
                // production does.
                let canonical_destination = canonical(&destination);
                let source = sandbox.source();

                let status = std::process::Command::new(&exe)
                    .args(["--exact", "conversion_contract::tests::crash_worker", "--ignored"])
                    .env("NEXORA_F3_ROOT", &sandbox.root)
                    .env("NEXORA_F3_POINT", point.to_string())
                    .env("NEXORA_F3_WHEN", when)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .expect("spawn the crash worker");
                let code = status.code().unwrap_or(-1);
                if code == 0 {
                    // The conversion completed before this point was reached.
                    continue 'points;
                }
                assert_eq!(code, 9, "crash point {point} {when} did not terminate the worker");
                crashed += 1;

                // 1. No byte is lost: every file that existed still exists with its
                //    bytes, and the destination's original bytes are still on disk
                //    somewhere — at the destination, or in a backup.
                assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");
                let original_somewhere = fs::read_dir(&out)
                    .unwrap()
                    .flatten()
                    .any(|entry| fs::read(entry.path()).map(|bytes| bytes == b"current-output").unwrap_or(false));
                assert!(original_somewhere, "crash point {point} {when} lost the previous bytes");
                for entry in fs::read_dir(&out).unwrap().flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.contains(".conversion-") && name.ends_with(".tmp") {
                        // Empty means the crash came before the converter wrote; the
                        // fake writes in one call, so anything else must be complete.
                        let bytes = fs::read(entry.path()).unwrap();
                        assert!(
                            bytes.is_empty() || bytes == b"fbx-derived",
                            "crash point {point} {when} left {name} holding {} bytes the converter never wrote",
                            bytes.len()
                        );
                    }
                }
                if journal_at(&canonical_destination).exists() {
                    let text = fs::read_to_string(journal_at(&canonical_destination)).unwrap();
                    assert!(
                        Transaction::parse(&text).is_ok(),
                        "crash point {point} {when} left a torn journal: {text:?}"
                    );
                }

                // 2. Recovery settles the crash, and settles it the same way twice.
                recover(&canonical_destination).unwrap_or_else(|refusal| {
                    panic!("crash point {point} {when} is not resolvable: {refusal}")
                });
                let settled = snapshot(&out);
                let again = recover(&canonical_destination).expect("the second recovery has nothing to refuse");
                assert!(again.is_none(), "crash point {point} {when} left work behind");
                assert_eq!(snapshot(&out), settled, "crash point {point} {when}: recovery is not idempotent");

                // 3. The destination holds the previous bytes or the artifact, never a mixture.
                let held = fs::read(&destination).expect("the destination exists after recovery");
                assert!(
                    held == b"current-output" || held == b"fbx-derived",
                    "crash point {point} {when} left the destination holding neither"
                );
                assert_eq!(fs::read(out.join("master.fbx.bak")).unwrap(), b"earlier-generation");

                // 4. A fresh conversion still works, and no generation is reused: its
                //    backup must be above every generation that survived the crash.
                let survived = fs::read_dir(&out)
                    .unwrap()
                    .flatten()
                    .filter_map(|entry| generation_of(&destination, &entry.path()))
                    .max();
                let published = convert_and_publish(
                    &sandbox.spec(source, destination.clone(), ReplacePolicy::ReplaceDerived),
                    &FakeConverter::ok(),
                )
                .unwrap_or_else(|refusal| {
                    panic!("crash point {point} {when} blocks the next conversion: {refusal}")
                });
                assert_eq!(fs::read(&destination).unwrap(), b"fbx-derived");
                let generation = generation_of(&destination, &published.backup.expect("preserved"))
                    .expect("a generation");
                assert!(
                    generation > survived.unwrap_or(0),
                    "crash point {point} {when} handed back generation {generation} over {survived:?}"
                );
                assert!(!journal_at(&canonical_destination).exists());
            }
        }
        assert!(crashed >= 20, "only {crashed} crash points were exercised");
        println!("crash points exercised: {crashed}");
    }

    #[cfg(windows)]
    #[test]
    // engine: free reason=child worker of concurrent_recovery_has_one_owner; races Claim::take plus recover_transaction over RealFs and exits by status code conditional=NEXORA_F3_RECOVER
    #[ignore = "spawned by concurrent_recovery_has_one_owner"]
    fn journal_recovery_worker() {
        let Some(destination) = std::env::var_os("NEXORA_F3_RECOVER") else {
            return;
        };
        let destination = PathBuf::from(destination);
        match Claim::take(&RealFs, &destination) {
            Ok(claim) => match recover_transaction(&RealFs, &destination, &claim) {
                Ok(Some(_)) => std::process::exit(0),
                Ok(None) => std::process::exit(3),
                Err(_) => std::process::exit(4),
            },
            // Another recoverer is inside it: nothing done, nothing unsafe.
            Err(_) => std::process::exit(3),
        }
    }

    #[cfg(windows)]
    #[test]
    fn concurrent_recovery_has_one_owner() {
        let sandbox = Sandbox::new("f3-concurrent");
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        let destination = out.join("master.fbx");
        let original = digest_of(b"current-output");
        let artifact = digest_of(b"fbx-derived");
        fs::write(&destination, b"current-output").unwrap();
        let destination = canonical(&destination);
        // Exactly the state a crash between the two publication renames leaves: the
        // destination moved away, the artifact still staged, the record on disk.
        fs::write(backup_name(&destination, 1), b"current-output").unwrap();
        fs::remove_file(&destination).unwrap();
        fs::write(staged(&destination), b"fbx-derived").unwrap();
        place(
            &destination,
            &journal_record(&destination, TxState::Reserved, Some(&original), Some(1), &artifact),
        );
        // And the claim its dead owner left, so the two recoverers race for real.
        let (pid, created) = spawn_briefly_live_process();
        fs::write(
            out.join(".master.fbx.conversion.lock"),
            record("convert", pid, created, "crashed-converter"),
        )
        .unwrap();

        let exe = std::env::current_exe().expect("the test binary");
        let children: Vec<_> = (0..2)
            .map(|_| {
                std::process::Command::new(&exe)
                    .args(["--exact", "conversion_contract::tests::journal_recovery_worker", "--ignored"])
                    .env("NEXORA_F3_RECOVER", &destination)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn a recovery worker")
            })
            .collect();
        let (codes, timed_out) = reap_workers_by(children, WORKER_EXIT_TIMEOUT);
        assert!(
            timed_out.is_empty(),
            "the workers {timed_out:?} did not exit within the deadline and were killed"
        );

        assert_eq!(
            codes.iter().filter(|code| **code == 0).count(),
            1,
            "exactly one recovery owns the transaction: {codes:?}"
        );
        assert!(codes.iter().all(|code| *code == 0 || *code == 3), "the loser does nothing: {codes:?}");
        assert!(!journal_at(&destination).exists());
        assert_eq!(fs::read(&destination).unwrap(), b"current-output", "restored exactly once");
        assert!(!backup_name(&destination, 1).exists(), "and not restored twice");
    }

    #[test]
    fn unrelated_orphans_are_not_deleted_without_ownership() {
        let sandbox = Sandbox::new("f4-orphans");
        let source = sandbox.source();
        let out = sandbox.project().join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("master.fbx"), b"current-output").unwrap();
        // A staging file and a generation belonging to someone else.
        let foreign_staging = out.join(".master.fbx.conversion-999999-0.tmp");
        fs::write(&foreign_staging, b"someone else's artifact").unwrap();
        let foreign_generation = out.join("master.fbx.bak");
        fs::write(&foreign_generation, b"someone else's backup").unwrap();

        convert_and_publish(
            &sandbox.spec(source, out.join("master.fbx"), ReplacePolicy::ReplaceDerived),
            &FakeConverter::ok(),
        )
        .expect("the conversion succeeds beside the orphans");

        assert_eq!(fs::read(&foreign_staging).unwrap(), b"someone else's artifact");
        assert_eq!(fs::read(&foreign_generation).unwrap(), b"someone else's backup");
    }

    #[test]
    fn the_blender_adapter_satisfies_the_contract_without_being_invoked() {
        // A type-level relation only: the engine path stays a separate validation
        // layer, and no test in this module can start Blender.
        fn assert_converter<T: Converter>() {}
        assert_converter::<BlenderFbxConverter>();
    }
}
