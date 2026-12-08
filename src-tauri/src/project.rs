use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use uuid::Uuid;

pub const PROJECT_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILENAME: &str = "nexora.project.json";
pub const DATABASE_FILENAME: &str = "nexora.db";
const LOCK_FILENAME: &str = ".nexora.lock";
/// Project-scoped evidence for a lock takeover. Outside the lock file, so it
/// survives the displacement it records.
const RECOVERY_DIR: &str = ".nexora-recovery";
const RECOVERY_SCHEMA: &str = "nexora-project-recovery/1.0";

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("invalid project root: {0}")]
    InvalidRoot(String),
    #[error("path traversal detected: {0}")]
    PathTraversal(String),
    #[error("project already exists at: {0}")]
    AlreadyExists(PathBuf),
    #[error("project not found at: {0}")]
    NotFound(PathBuf),
    #[error("manifest error: {0}")]
    Manifest(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("lock error: {0}")]
    Lock(String),
    #[error("overlapping project: {0}")]
    Overlap(String),
    #[error("unsupported schema version: {0}")]
    SchemaVersion(u32),
    #[error("stale lock detected: {0}")]
    StaleLock(String),
    #[error("project database is missing: {0}")]
    MissingDatabase(PathBuf),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// User-approved recovery action applied just before an open attempt. Parsed
/// from the frontend's `open_project(root, scope, recovery)` argument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Recovery {
    /// Take over a lock that would otherwise block the open.
    ForceUnlock,
    /// Rebuild `nexora.project.json` from the database (keeps the project id).
    RestoreManifest,
    /// Archive a broken/missing database aside and start a fresh one.
    ResetDatabase,
}

impl Recovery {
    pub fn parse(raw: &str) -> Result<Self, ProjectError> {
        match raw {
            "force_unlock" => Ok(Self::ForceUnlock),
            "restore_manifest" => Ok(Self::RestoreManifest),
            "reset_database" => Ok(Self::ResetDatabase),
            other => Err(ProjectError::Manifest(format!(
                "unknown recovery action: {other}"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ForceUnlock => "force_unlock",
            Self::RestoreManifest => "restore_manifest",
            Self::ResetDatabase => "reset_database",
        }
    }
}

/// Per-open behavior switches used by the recovery flow (and the scratch
/// project, which self-heals its disposable database).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenOptions {
    /// Take over a held lock instead of refusing to open. Never enough on its
    /// own: the confirmation below must match the lock being displaced.
    pub force_unlock: bool,
    /// Identity digest of the lock the user was shown in the diagnosis.
    pub force_unlock_confirmation: Option<String>,
    /// Create a fresh database when the file is missing instead of refusing.
    pub create_missing_database: bool,
}

/// Read-only lock state for the open diagnosis shown by the UI.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockDiagnosis {
    pub pid: Option<u32>,
    pub host: Option<String>,
    pub acquired_at_ms: Option<u128>,
    /// Lock content could not be parsed or could not be read — holder cannot be
    /// verified.
    pub corrupt: bool,
    /// True when this lock would refuse an ordinary open. False for stale locks,
    /// which auto-recover. An `unavailable` lock blocks but cannot be taken over.
    pub blocking: bool,
    /// One of `live`, `stale`, `corrupt`, `unverifiable`, `unavailable`.
    pub state: String,
    /// Identity digest a takeover must echo back. Empty when there is nothing to
    /// displace (a free lock) or nothing that can be read.
    pub confirmation: String,
    /// Human-readable explanation of the state.
    pub detail: String,
}

/// Read-only open diagnosis: which project files are present/usable and which
/// recovery actions the UI may offer. `diagnose` never mutates the project.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDiagnosis {
    pub root: String,
    pub root_exists: bool,
    pub manifest_present: bool,
    pub manifest_ok: bool,
    pub database_present: bool,
    pub database_ok: bool,
    pub lock: Option<LockDiagnosis>,
    /// Lock state even when no holder exists: `free`, `unavailable`, … A path
    /// that is not a project directory is `unavailable`, never `free`.
    pub lock_state: String,
    /// Project id recovered from the database — what `restore_manifest` would
    /// rebuild the manifest with, so existing asset rows stay linked.
    pub recoverable_project_id: Option<String>,
    /// Available recovery actions (see [`Recovery`]), in UI-priority order.
    pub recoveries: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectManifest {
    pub schema_version: u32,
    pub project_id: String,
    pub name: String,
    pub created_at_ms: u128,
    pub format_version: String,
    #[serde(default)]
    pub engine_scope: Option<String>,
    /// Per-project opt-out: when false, this repo never self-edits — the
    /// automatic maintenance self-fix loop refuses to run here and the
    /// manual Fix button stays hidden. Existing manifests predate the flag
    /// and stay opted in (`serde(default)` = true).
    #[serde(default = "default_auto_self_edit")]
    pub auto_self_edit: bool,
}

fn default_auto_self_edit() -> bool {
    true
}

impl ProjectManifest {
    pub fn new_scoped(name: String, engine_scope: Option<String>) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            schema_version: PROJECT_SCHEMA_VERSION,
            project_id: Uuid::now_v7().to_string(),
            name,
            created_at_ms: now,
            format_version: env!("CARGO_PKG_VERSION").to_string(),
            engine_scope,
            auto_self_edit: true,
        }
    }

    pub fn new(name: String) -> Self {
        Self::new_scoped(name, None)
    }

    pub fn validate(&self) -> Result<(), ProjectError> {
        if self.schema_version != PROJECT_SCHEMA_VERSION {
            return Err(ProjectError::SchemaVersion(self.schema_version));
        }
        if self.project_id.is_empty() || self.name.is_empty() {
            return Err(ProjectError::Manifest("missing required fields".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub manifest: ProjectManifest,
    pub database_path: PathBuf,
    pub is_open: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct LockData {
    pid: u32,
    acquired_at_ms: u128,
    host: String,
    /// The machine that wrote the lock. `host` has always held the OS user
    /// name, so on its own it cannot tell two machines apart; this can. Absent
    /// in locks written before it existed, which keeps those classified
    /// exactly as they were (fail-closed for anything already unverifiable).
    #[serde(default)]
    machine: Option<String>,
    /// Process creation time (Windows FILETIME). Absent in locks written
    /// before Stage 17; an absent value cannot prove PID reuse, so such a lock
    /// is treated as live while its PID exists.
    #[serde(default)]
    process_created: Option<u64>,
}

/// How an existing project lock is classified at one point in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockState {
    /// No lock content: the project is not held.
    Free,
    /// A live process on this host owns it.
    Live,
    /// The owner is provably gone (dead PID, or the PID now belongs to a
    /// different process). Recovered automatically, as before.
    Stale,
    /// Content that cannot be parsed. Never taken over automatically.
    Corrupt,
    /// A lock this instance cannot verify: another host, or an owner whose
    /// creation time could not be read while it looks alive.
    Unverifiable,
    /// The path exists but the lock cannot be read at all (permissions, or a
    /// directory in its place).
    Unavailable,
}

impl LockState {
    pub fn as_str(self) -> &'static str {
        match self {
            LockState::Free => "free",
            LockState::Live => "live",
            LockState::Stale => "stale",
            LockState::Corrupt => "corrupt",
            LockState::Unverifiable => "unverifiable",
            LockState::Unavailable => "unavailable",
        }
    }

    /// An ordinary open refuses in these states.
    pub fn blocking(self) -> bool {
        !matches!(self, LockState::Free | LockState::Stale)
    }
}

/// One observation of a project lock: the policy decision, the bytes it was
/// based on, and the parsed owner when the content is well formed.
struct LockObservation {
    state: LockState,
    raw: Vec<u8>,
    data: Option<LockData>,
    detail: String,
}

impl LockObservation {
    /// The identity a takeover must echo back. Binds the resolved project
    /// directory and this exact lock: its owner fields when they parse, its
    /// bytes when they do not.
    fn confirmation(&self, root: &Path) -> String {
        lock_confirmation(root, &self.raw, self.data.as_ref())
    }

    fn refusal(&self, root: &Path, confirmation: &str) -> ProjectError {
        let path = root.join(LOCK_FILENAME);
        let detail = match (&self.data, self.state) {
            (Some(lock), LockState::Live) => format!(
                "project locked by pid {} on {} since {} (the process is still running)",
                lock.pid, lock.host, lock.acquired_at_ms
            ),
            (Some(lock), LockState::Unverifiable) => format!(
                "the project lock was written by {} pid {} on another host, so this \
                 instance cannot verify whether its owner is still running",
                lock.host, lock.pid
            ),
            _ => format!(
                "the project lock content cannot be verified ({})",
                self.detail
            ),
        };
        let message = format!(
            "{} ({}). It is not taken over automatically; taking it over requires the \
             recovery confirmation {}.",
            detail,
            path.display(),
            confirmation
        );
        if self.state == LockState::Live {
            ProjectError::StaleLock(message)
        } else {
            ProjectError::Lock(message)
        }
    }

    /// A live owner's refusal. There is deliberately no confirmation that
    /// changes this answer: a takeover is a recovery for an owner that is
    /// provably gone, and a running process is not.
    fn live_refusal(&self, root: &Path) -> ProjectError {
        let detail = match &self.data {
            Some(lock) => format!(
                "project locked by pid {} on {} since {} (the process is still running)",
                lock.pid, lock.host, lock.acquired_at_ms
            ),
            None => "the project lock is held by a live process".to_string(),
        };
        ProjectError::StaleLock(format!(
            "{} ({}). A live owner cannot be taken over, with or without a confirmation: \
             close that Nexora session (or quit it) so it releases the lock, then open \
             the project here.",
            detail,
            root.join(LOCK_FILENAME).display()
        ))
    }

    fn previous_owner(&self) -> serde_json::Value {
        match &self.data {
            Some(lock) => serde_json::json!({
                "pid": lock.pid,
                "host": lock.host,
                "machine": lock.machine,
                "acquired_at_ms": lock.acquired_at_ms,
                "process_created": lock.process_created,
                "metadata_readable": true,
            }),
            None => serde_json::json!({
                "metadata_readable": false,
                "lock_file_sha256": sha256_hex(&self.raw),
            }),
        }
    }
}

/// A takeover the application must report: recorded before the lock moves.
#[derive(Clone, Debug)]
pub struct RecoveryEvent {
    pub event_id: String,
    pub audit_dir: PathBuf,
    pub intent: PathBuf,
    pub result: Option<PathBuf>,
    pub lock_state: &'static str,
    pub previous_pid: Option<u32>,
    pub previous_host: Option<String>,
    pub previous_acquired_at_ms: Option<u128>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Process creation time in 100 ns units, or `None` when it cannot be read.
#[cfg(windows)]
fn process_created(pid: u32) -> Option<u64> {
    use winapi::shared::minwindef::FILETIME;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::{GetProcessTimes, OpenProcess};
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut created = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exited = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }
}

#[cfg(not(windows))]
fn process_created(_pid: u32) -> Option<u64> {
    None
}

fn classify_lock(lock: &LockData) -> LockState {
    if lock.host != whoami::username() {
        return LockState::Unverifiable;
    }
    // `host` is the OS user name, not a machine name. Two machines sharing a
    // project directory under the same account would otherwise be judged by
    // *this* machine's PID table: the remote owner's PID is absent here (or
    // belongs to something else), so a live session's lock would read as stale
    // and be displaced automatically, with no record and no user decision.
    // When the lock names its machine, a different machine is unverifiable.
    if let Some(recorded) = lock.machine.as_deref() {
        if !recorded.eq_ignore_ascii_case(&whoami::hostname()) {
            return LockState::Unverifiable;
        }
    }
    if !ProjectState::process_is_alive(lock.pid) {
        return LockState::Stale;
    }
    // A live PID whose creation time differs is a recycled PID: the lock's
    // owner is gone even though the number is in use again.
    match (lock.process_created, process_created(lock.pid)) {
        (Some(recorded), Some(actual)) if recorded != actual => LockState::Stale,
        _ => LockState::Live,
    }
}

fn observe_lock(root: &Path) -> LockObservation {
    let path = root.join(LOCK_FILENAME);
    if !root.is_dir() {
        return LockObservation {
            state: LockState::Unavailable,
            raw: Vec::new(),
            data: None,
            detail: format!("not a project directory: {}", root.display()),
        };
    }
    let raw = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return LockObservation {
                state: LockState::Free,
                raw: Vec::new(),
                data: None,
                detail: "no lock file".into(),
            };
        }
        Err(error) => {
            return LockObservation {
                state: LockState::Unavailable,
                raw: Vec::new(),
                data: None,
                detail: format!("the lock file cannot be read: {error}"),
            };
        }
    };
    if raw.iter().all(|byte| byte.is_ascii_whitespace()) {
        return LockObservation {
            state: LockState::Free,
            raw,
            data: None,
            detail: "the lock file is empty (released)".into(),
        };
    }
    match serde_json::from_slice::<LockData>(&raw) {
        Ok(lock) => {
            let state = classify_lock(&lock);
            let detail = format!(
                "owner pid {} on {} since {}, creation {:?}",
                lock.pid, lock.host, lock.acquired_at_ms, lock.process_created
            );
            LockObservation {
                state,
                raw,
                data: Some(lock),
                detail,
            }
        }
        Err(error) => LockObservation {
            state: LockState::Corrupt,
            raw,
            data: None,
            detail: format!("the lock content cannot be parsed: {error}"),
        },
    }
}

fn lock_confirmation(root: &Path, raw: &[u8], data: Option<&LockData>) -> String {
    let resolved = dunce::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let material = match data {
        Some(lock) => format!(
            "{}\nmetadata\n{}\n{}\n{}\n{:?}",
            resolved.display(),
            lock.pid,
            lock.host,
            lock.acquired_at_ms,
            lock.process_created
        ),
        None => format!("{}\nbytes\n{}", resolved.display(), sha256_hex(raw)),
    };
    sha256_hex(material.as_bytes())[..32].to_string()
}

struct Displaced {
    quarantine: PathBuf,
    bytes_sha256: String,
}

/// Move the observed lock aside and prove it is still the bytes examined. The
/// moved file is left in place: the caller records the result and only then
/// deletes it, so a failed record can put the lock back.
fn displace_lock(
    root: &Path,
    observation: &LockObservation,
    name: &str,
) -> Result<Displaced, ProjectError> {
    let path = root.join(LOCK_FILENAME);
    let quarantine = path.with_file_name(name);
    fs::rename(&path, &quarantine).map_err(|error| {
        ProjectError::Lock(format!(
            "the project lock could not be set aside: {error}. Nothing was changed."
        ))
    })?;
    let moved = match fs::read(&quarantine) {
        Ok(bytes) => bytes,
        Err(error) => {
            let restored = restore_lock(&quarantine, &path);
            return Err(ProjectError::Lock(format!(
                "the displaced lock could not be read back: {error}. {}",
                restore_note(restored, &quarantine)
            )));
        }
    };
    if moved != observation.raw {
        let restored = restore_lock(&quarantine, &path);
        return Err(ProjectError::Lock(format!(
            "the project lock changed while it was being recovered; {}. Nothing was \
             overwritten.",
            match restored {
                Ok(()) => "the newer lock was put back".to_string(),
                Err(error) => format!(
                    "the newer lock is preserved at {} ({error})",
                    quarantine.display()
                ),
            }
        )));
    }
    Ok(Displaced {
        bytes_sha256: sha256_hex(&moved),
        quarantine,
    })
}

fn restore_note(result: Result<(), String>, quarantine: &Path) -> String {
    match result {
        Ok(()) => "the original lock was restored".to_string(),
        Err(error) => format!(
            "the original lock could not be restored ({error}); it is preserved at {}",
            quarantine.display()
        ),
    }
}

/// Put a quarantined lock back. Never overwrites a lock that appeared meanwhile.
///
/// A hard link is the only portable primitive that *fails* when the destination
/// exists: `fs::rename` replaces it on both Windows and POSIX, which turns a
/// restore into a silent takeover of whatever session claimed the name while
/// the lock was set aside. The set-aside name is removed only after the link
/// succeeded, so a crash in between leaves the same bytes under two names — a
/// duplicate the next clear can see — never a lost or clobbered lock.
fn restore_lock(quarantine: &Path, path: &Path) -> Result<(), String> {
    match fs::hard_link(quarantine, path) {
        Ok(()) => {
            let _ = fs::remove_file(quarantine);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(format!("a new lock already occupies {}", path.display()))
        }
        // Some filesystems (a FAT volume, a network share) refuse hard links
        // outright. Distinguish "the name is taken" from "linking failed":
        // the caller keeps the quarantine in both cases and never overwrites.
        Err(_) if path.exists() => {
            Err(format!("a new lock already occupies {}", path.display()))
        }
        Err(error) => Err(format!(
            "the quarantined lock could not be put back ({error}); it is preserved at {}",
            quarantine.display()
        )),
    }
}

/// Clear a released (empty) lock file without ever deleting a lock another
/// session claimed in its place.
///
/// `observe_lock` seeing an empty file is an observation, not a reservation.
/// Deleting whatever sits at the name afterwards can delete a lock a second
/// session created in that window: Rust opens files with `FILE_SHARE_DELETE`,
/// so Windows permits the delete while the new owner still holds its handle,
/// and the opener would then take the freed name and believe it won. Moving the
/// name aside first makes the bytes that are inspected and the bytes that are
/// discarded the same file; anything that is no longer empty is put back and
/// the open fails closed instead.
fn clear_released_lock(root: &Path) -> Result<(), ProjectError> {
    let path = root.join(LOCK_FILENAME);
    let scratch = root.join(format!(
        ".nexora.lock.clear-{}",
        Uuid::now_v7().simple()
    ));
    match fs::rename(&path, &scratch) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ProjectError::Io(error)),
    }
    let released = fs::read(&scratch)
        .map(|bytes| bytes.iter().all(|byte| byte.is_ascii_whitespace()))
        .unwrap_or(false);
    if !released {
        let restored = restore_lock(&scratch, &path);
        return Err(ProjectError::Lock(format!(
            "another session claimed the project lock while it was being cleared; \
             {}. Nothing was overwritten.",
            match restored {
                Ok(()) => "its lock was put back".to_string(),
                Err(error) => format!(
                    "its lock is preserved at {} ({error})",
                    scratch.display()
                ),
            }
        )));
    }
    let _ = fs::remove_file(&scratch);
    Ok(())
}

/// Open an existing released lock for writing while allowing only readers.
///
/// Windows grants this write handle to exactly one opener when no write sharing
/// is offered, which is the atomic claim the empty-lock path needs: a second
/// claimant gets a sharing violation instead of taking the name. Readers
/// (`observe_lock`, `lock_ownership`) still see the record, so a live owner is
/// still classified as live rather than as an unreadable lock.
#[cfg(windows)]
fn open_released_lock_exclusively(path: &Path) -> Result<Option<fs::File>, ProjectError> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
            Err(ProjectError::Lock(
                "another session acquired the project lock at the same time".into(),
            ))
        }
        Err(error) => Err(ProjectError::Io(error)),
    }
}

/// Write a complete lock record into an already-open handle.
fn write_lock_record(file: &mut fs::File, data: &LockData) -> Result<(), ProjectError> {
    file.set_len(0)?;
    io::Seek::seek(file, io::SeekFrom::Start(0))?;
    serde_json::to_writer(&mut *file, data)?;
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

fn prepare_recovery_dir(root: &Path) -> Result<PathBuf, ProjectError> {
    let dir = root.join(RECOVERY_DIR);
    fs::create_dir_all(&dir).map_err(|error| {
        ProjectError::Lock(format!(
            "the recovery audit directory {} cannot be used: {error}",
            dir.display()
        ))
    })?;
    let probe = dir.join(format!(".probe-{}", Uuid::now_v7().simple()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .map_err(|error| {
            ProjectError::Lock(format!(
                "the recovery audit directory {} is not writable: {error}",
                dir.display()
            ))
        })?;
    let proof = file.write_all(b"ok").and_then(|_| file.sync_all());
    drop(file);
    let _ = fs::remove_file(&probe);
    proof.map_err(|error| {
        ProjectError::Lock(format!(
            "the recovery audit directory {} failed a write test: {error}",
            dir.display()
        ))
    })?;
    Ok(dir)
}

#[cfg(test)]
thread_local! {
    /// Deterministic failure injection for the record writer (tests only).
    static FAIL_RECOVERY_PHASE: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

fn write_record(
    dir: &Path,
    event_id: &str,
    phase: &str,
    record: &serde_json::Value,
) -> Result<PathBuf, ProjectError> {
    #[cfg(test)]
    if FAIL_RECOVERY_PHASE.with(|slot| *slot.borrow()) == Some(phase) {
        return Err(ProjectError::Lock(format!(
            "simulated {phase} record failure"
        )));
    }
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let path = dir.join(format!("recovery-{stamp}-{event_id}.{phase}.json"));
    let mut record = record.clone();
    record["phase"] = serde_json::Value::String(phase.to_string());
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| {
        ProjectError::Lock(format!("the recovery record cannot be encoded: {error}"))
    })?;
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(|error| {
            ProjectError::Lock(format!(
                "the recovery audit record {} could not be created: {error}",
                path.display()
            ))
        })?;
    if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(ProjectError::Lock(format!(
            "the recovery audit record {} could not be written: {error}",
            path.display()
        )));
    }
    Ok(path)
}

/// Audited takeover: intent record, quarantine, identity re-check, result
/// record, then the displaced file is deleted. Any failure before the result
/// record puts the original lock back.
fn recover_lock(
    root: &Path,
    observation: &LockObservation,
    confirmation: &str,
) -> Result<RecoveryEvent, ProjectError> {
    let audit_dir = prepare_recovery_dir(root)?;
    let event_id = Uuid::now_v7().simple().to_string();
    let user = whoami::username();
    let base = serde_json::json!({
        "schema": RECOVERY_SCHEMA,
        "event_id": event_id.clone(),
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "host": user.clone(),
        "operator": {
            "name": user,
            "source": "local-session",
            "identity_verified": false,
            "note": "a local user decision; this record proves what was displaced, not who ran it",
        },
        "target_project_dir": root.to_string_lossy(),
        "lock_path": root.join(LOCK_FILENAME).to_string_lossy(),
        "lock_state": observation.state.as_str(),
        "lock_identity": {
            "confirmation": confirmation,
            "sha256": sha256_hex(&observation.raw),
            "bytes": observation.raw.len(),
        },
        "previous_owner": observation.previous_owner(),
        "authorization": {
            "method": "user-approved-force-unlock",
            "confirmation": "matched the diagnosis identity",
            "identity_verified": false,
        },
        "recovery_reason": "the user took over this project lock from the recovery panel",
    });
    let intent = write_record(&audit_dir, &event_id, "intent", &base)?;
    let displaced = displace_lock(
        root,
        observation,
        &format!(".nexora.lock.recovery-{event_id}"),
    )?;
    let mut result_record = base.clone();
    result_record["result"] = serde_json::json!({
        "outcome": "removed",
        "removed": true,
        "displaced_lock_sha256": displaced.bytes_sha256,
        "displaced_lock_preview": String::from_utf8_lossy(
            &observation.raw[..observation.raw.len().min(512)]
        ),
        "quarantine": displaced.quarantine.to_string_lossy(),
    });
    let result = match write_record(&audit_dir, &event_id, "result", &result_record) {
        Ok(path) => path,
        Err(error) => {
            let restored = restore_lock(&displaced.quarantine, &root.join(LOCK_FILENAME));
            return Err(ProjectError::Lock(format!(
                "the takeover was not completed: its recovery record could not be written \
                 ({error}). {}",
                restore_note(restored, &displaced.quarantine)
            )));
        }
    };
    // The record exists: the displaced copy can go.
    let _ = fs::remove_file(&displaced.quarantine);
    Ok(RecoveryEvent {
        event_id,
        audit_dir,
        intent,
        result: Some(result),
        lock_state: observation.state.as_str(),
        previous_pid: observation.data.as_ref().map(|lock| lock.pid),
        previous_host: observation.data.as_ref().map(|lock| lock.host.clone()),
        previous_acquired_at_ms: observation.data.as_ref().map(|lock| lock.acquired_at_ms),
    })
}

/// One session's claim on a project's lock file, without a [`ProjectState`].
///
/// An open claims through this type, and a repair guarded by [`RepairLock`]
/// claims through the same code, so a repair can never take a lock with weaker
/// rules than an open does. It owns no state beyond the paths: the caller keeps
/// the returned handle and record.
struct LockClaim {
    root: PathBuf,
    lock_path: PathBuf,
}

impl LockClaim {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            lock_path: root.join(LOCK_FILENAME),
        }
    }

    /// Take the lock, honoring an already-held lock unless it is recoverable.
    ///
    /// `force` is the recovery panel's takeover action, and `confirmation` is
    /// the identity digest the diagnosis printed for *that* lock. A corrupt or
    /// unverifiable lock is displaced only with both, and only after its intent
    /// record exists; a provably stale lock (dead owner, or a recycled PID) is
    /// still recovered automatically. A live owner is never displaced, with or
    /// without either: only the owning session can release its own lock.
    fn claim(
        &self,
        force: bool,
        confirmation: Option<&str>,
    ) -> Result<(fs::File, LockData, Option<RecoveryEvent>), ProjectError> {
        let lock_data = LockData {
            pid: std::process::id(),
            acquired_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            host: whoami::username(),
            machine: Some(whoami::hostname()),
            process_created: process_created(std::process::id()),
        };
        let mut recovery = None;
        let observation = observe_lock(&self.root);
        match observation.state {
            LockState::Free => {
                // A released lock is an empty file (or no file at all). The
                // existing name is reused through a handle that offers no
                // write sharing, so exactly one claimant can hold it. Clearing
                // or renaming the name first left a window in which a second
                // opener took the freed name — or, worse, renamed a lock a
                // first opener had just written, so both failed and the file
                // was left holding a record nobody owned.
                #[cfg(windows)]
                if let Some(mut file) = open_released_lock_exclusively(&self.lock_path)? {
                    let mut existing = Vec::new();
                    io::Read::read_to_end(&mut file, &mut existing)?;
                    if !existing.iter().all(|byte| byte.is_ascii_whitespace()) {
                        return Err(ProjectError::Lock(
                            "another session claimed the project lock at the same time".into(),
                        ));
                    }
                    write_lock_record(&mut file, &lock_data)?;
                    return Ok((file, lock_data, None));
                }
                #[cfg(not(windows))]
                clear_released_lock(&self.root)?;
            }
            LockState::Stale => {
                // Provably gone: recover it under the same rename-and-verify
                // primitive as a forced takeover, without an operator record.
                let displaced = displace_lock(
                    &self.root,
                    &observation,
                    &format!(".nexora.lock.stale-{}", Uuid::now_v7().simple()),
                )?;
                let _ = fs::remove_file(&displaced.quarantine);
            }
            // A verified live owner is never displaced: not by force, not by a
            // matching identity digest, and not by a UI that supplies both.
            // A live session releases its own lock on close; taking it over
            // while it runs is how two writers end up on one project.
            LockState::Live => {
                return Err(observation.live_refusal(&self.root));
            }
            LockState::Corrupt | LockState::Unverifiable => {
                let expected = observation.confirmation(&self.root);
                if !force {
                    return Err(observation.refusal(&self.root, &expected));
                }
                match confirmation {
                    Some(given) if given == expected => {}
                    _ => {
                        return Err(ProjectError::Lock(format!(
                            "the takeover of {} was not confirmed for this lock: the \
                             confirmation must be the value the diagnosis printed ({}). \
                             Nothing was changed.",
                            self.root.display(),
                            expected
                        )));
                    }
                }
                recovery = Some(recover_lock(&self.root, &observation, &expected)?);
            }
            LockState::Unavailable => {
                return Err(ProjectError::Lock(format!(
                    "{} cannot be read ({}); refusing to open or overwrite it",
                    self.root.join(LOCK_FILENAME).display(),
                    observation.detail
                )));
            }
        }

        // Never truncating: a lock this session did not displace is not ours to
        // shorten. `create_new` proves the name was free when we claimed it.
        let mut lock_file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&self.lock_path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    ProjectError::Lock(
                        "another session acquired the project lock at the same time".into(),
                    )
                } else {
                    ProjectError::Io(error)
                }
            })?;
        serde_json::to_writer(&mut lock_file, &lock_data)?;
        lock_file.flush()?;
        lock_file.sync_all()?;

        // Verify-after-write: a second opener racing this one must not both
        // believe they hold the lock. Re-read what landed on disk; if it is
        // not ours we lost the race.
        let written: Option<LockData> = serde_json::from_slice(&fs::read(&self.lock_path)?).ok();
        if written.as_ref() != Some(&lock_data) {
            return Err(ProjectError::Lock(
                "another session acquired the project lock at the same time".into(),
            ));
        }

        Ok((lock_file, lock_data, recovery))
    }
}

/// A claimed lock held by an open that has not finished yet.
///
/// The manifest adoption, the database open and the migrations all run after
/// the claim, and every one of them can fail. Releasing on drop means a failed
/// open gives the project back instead of leaving a live-looking lock for a
/// session that never started.
struct HeldLock {
    path: PathBuf,
    file: Option<fs::File>,
    data: Option<LockData>,
    recovery: Option<RecoveryEvent>,
    handed_off: bool,
}

impl HeldLock {
    fn new(root: &Path, claimed: (fs::File, LockData, Option<RecoveryEvent>)) -> Self {
        let (file, data, recovery) = claimed;
        Self {
            path: root.join(LOCK_FILENAME),
            file: Some(file),
            data: Some(data),
            recovery,
            handed_off: false,
        }
    }

    /// Give the claim to the [`ProjectState`] that now owns it.
    fn into_parts(
        mut self,
    ) -> (Option<fs::File>, Option<LockData>, Option<RecoveryEvent>) {
        self.handed_off = true;
        (self.file.take(), self.data.take(), self.recovery.take())
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        if self.handed_off {
            return;
        }
        let _ = release_claimed(&self.path, &mut self.file, &mut self.data);
    }
}

// ---------------------------------------------------------------------------
// E2E release-failure seam (Stage 24.8, Scenario G)
// ---------------------------------------------------------------------------

/// Most injected failures that may be armed for one project root.
const MAX_ARMED_RELEASE_FAILURES: u32 = 8;

/// Per-project-root ledger of *injected* release failures.
///
/// Why this seam exists: the shipped binary opens its own lock handle with write
/// access, so nothing reachable from the UI or IPC can make `set_len(0)` fail.
/// Scenario G has to fail the release at the boundary where the claim is given
/// back — with the real error propagation, the real handle/record restoration
/// and the real "the lock is still taken" state afterwards — so the failure is
/// injected at that statement instead of being simulated in the frontend.
///
/// Safety: arming requires the E2E fixture gate (`NEXORA_E2E_FIXTURES=1`, the
/// same gate the Dashboard seeder uses) and a bounded count; each failure is
/// consumed once; the ledger is plain process memory — never persisted, never
/// read from a file, so it cannot cross into another process or another E2E run.
/// The seam can only turn a release INTO a failure, never a failure into a
/// success: it cannot force a release, bypass the ownership proof, or displace a
/// lock. When nothing is armed ([`ARMED_RELEASE_FAILURE_ANY`] false) the release
/// path is the production path plus one relaxed atomic load.
static ARMED_RELEASE_FAILURES: std::sync::OnceLock<Mutex<std::collections::BTreeMap<String, u32>>> =
    std::sync::OnceLock::new();
static ARMED_RELEASE_FAILURE_ANY: AtomicBool = AtomicBool::new(false);

/// Test-only gate override: 0 = defer to the fixture gate, 1 = force enabled,
/// 2 = force disabled. Force-disable matters because another test's fixture
/// override is process-wide, and a gate test must not race it.
#[cfg(test)]
static RELEASE_SEAM_TEST_GATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
const SEAM_GATE_FORCE_ON: u8 = 1;
#[cfg(test)]
const SEAM_GATE_FORCE_OFF: u8 = 2;

fn armed_release_ledger() -> &'static Mutex<std::collections::BTreeMap<String, u32>> {
    ARMED_RELEASE_FAILURES.get_or_init(|| Mutex::new(std::collections::BTreeMap::new()))
}

/// A root's ledger key: canonical when the root exists, so two spellings of the
/// same project cannot arm or consume each other's failures.
fn release_seam_key(root: &Path) -> String {
    fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .to_lowercase()
}

fn release_seam_enabled() -> bool {
    #[cfg(test)]
    match RELEASE_SEAM_TEST_GATE.load(Ordering::Relaxed) {
        SEAM_GATE_FORCE_ON => return true,
        SEAM_GATE_FORCE_OFF => return false,
        _ => {}
    }
    crate::jobs::fixtures_enabled()
}

/// Arm `count` injected release failures for `root`. Refused without the E2E
/// fixture gate and for counts outside `1..=MAX_ARMED_RELEASE_FAILURES`.
/// Returns the armed count.
pub fn arm_release_failure(root: &Path, count: u32) -> Result<u32, String> {
    if !release_seam_enabled() {
        return Err("lock-release fault injection requires NEXORA_E2E_FIXTURES=1".into());
    }
    if count == 0 || count > MAX_ARMED_RELEASE_FAILURES {
        return Err(format!(
            "lock-release fault injection count must be 1..={MAX_ARMED_RELEASE_FAILURES}"
        ));
    }
    armed_release_ledger()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(release_seam_key(root), count);
    ARMED_RELEASE_FAILURE_ANY.store(true, Ordering::Relaxed);
    Ok(count)
}

/// How many injected failures are still armed for `root` (0 = none).
pub fn armed_release_failure_count(root: &Path) -> u32 {
    if !ARMED_RELEASE_FAILURE_ANY.load(Ordering::Relaxed) {
        return 0;
    }
    *armed_release_ledger()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&release_seam_key(root))
        .unwrap_or(&0)
}

/// Consume one armed failure for the project owning `lock_path`, if any.
fn take_release_failure(lock_path: &Path) -> bool {
    if !ARMED_RELEASE_FAILURE_ANY.load(Ordering::Relaxed) {
        return false;
    }
    let Some(root) = lock_path.parent() else {
        return false;
    };
    let key = release_seam_key(root);
    let mut ledger = armed_release_ledger()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let consumed = match ledger.get_mut(&key) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    };
    if ledger.values().all(|count| *count == 0) {
        ARMED_RELEASE_FAILURE_ANY.store(false, Ordering::Relaxed);
    }
    consumed
}

/// Give a claimed lock back: truncate it only while the bytes on disk are still
/// this session's record.
///
/// A failed truncate is returned, and the handle and record are put back, so a
/// retry can still prove ownership. Swallowing the error left a live-looking
/// lock on disk until the process exited, which made the next open demand a
/// takeover of a lock nobody held.
fn release_claimed(
    lock_path: &Path,
    file: &mut Option<fs::File>,
    data: &mut Option<LockData>,
) -> Result<(), ProjectError> {
    let Some(mut handle) = file.take() else {
        let _ = data.take();
        return Ok(());
    };
    let is_ours = match (data.as_ref(), fs::read(lock_path)) {
        (Some(ours), Ok(raw)) => {
            serde_json::from_slice::<LockData>(&raw).ok().as_ref() == Some(ours)
        }
        _ => false,
    };
    if !is_ours {
        // The name belongs to another session now (a forced takeover): leave
        // its bytes untouched and forget our record.
        drop(handle);
        let _ = data.take();
        return Ok(());
    }
    // Stage 24.8: the E2E harness can ask for this exact release to fail. The
    // claim goes back untouched — the same state a failed truncate leaves — so
    // ownership stays provable and a retry can still succeed.
    if take_release_failure(lock_path) {
        *file = Some(handle);
        return Err(ProjectError::Lock(
            "the project lock could not be released: the release failure was injected by the \
             E2E seam (NEXORA_E2E_FIXTURES=1); the claim is unchanged and still held"
                .into(),
        ));
    }
    if let Err(error) = handle.set_len(0).and_then(|()| handle.flush()) {
        *file = Some(handle);
        return Err(ProjectError::Lock(format!(
            "the project lock could not be released: {error}"
        )));
    }
    drop(handle);
    let _ = data.take();
    Ok(())
}

/// The project lock held for the duration of a repair.
///
/// Recoveries used to run before the lock was claimed, so two sessions could
/// diagnose one project and both act on it — restoring a manifest or archiving
/// a database under each other. A repair now claims the lock first, through the
/// same [`LockClaim`] an open uses, and releases it on drop, so every early
/// return inside the repair path gives it back. A plain open (no recoveries)
/// never takes one: it claims the lock itself, as it always has.
pub struct RepairLock {
    path: PathBuf,
    file: Option<fs::File>,
    data: Option<LockData>,
    recovery: Option<RecoveryEvent>,
}

impl RepairLock {
    /// Claim the project lock for a repair, with an open's takeover rules.
    pub fn claim(
        root: &Path,
        force: bool,
        confirmation: Option<&str>,
    ) -> Result<Self, ProjectError> {
        let claim = LockClaim::new(root);
        let (file, data, recovery) = claim.claim(force, confirmation)?;
        Ok(Self {
            path: claim.lock_path,
            file: Some(file),
            data: Some(data),
            recovery,
        })
    }

    /// The takeover this claim performed, if any (for the durable app log).
    pub fn recovery(&self) -> Option<&RecoveryEvent> {
        self.recovery.as_ref()
    }

    /// Give the lock back. A second call finds nothing to release.
    pub fn release(&mut self) -> Result<(), ProjectError> {
        release_claimed(&self.path, &mut self.file, &mut self.data)
    }
}

impl Drop for RepairLock {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[derive(Debug)]
pub struct ProjectState {
    pub root: PathBuf,
    pub manifest: ProjectManifest,
    pub db: Mutex<rusqlite::Connection>,
    lock_path: PathBuf,
    _lock_file: Mutex<Option<fs::File>>,
    /// The lock record this session wrote, so release can prove ownership.
    lock_data: Mutex<Option<LockData>>,
    /// The takeover this open performed, if any (for the durable app log).
    recovery: Mutex<Option<RecoveryEvent>>,
    execution_enabled: AtomicBool,
    /// The ownership epoch this session published when it took the lock. `0`
    /// means nothing was published, and the fence treats it as never owning.
    fence_epoch: AtomicI64,
    /// Live mirror of the manifest's self-edit opt-out: the toggle updates
    /// this at once; [`Self::info`] reports it over the persisted snapshot.
    auto_self_edit: AtomicBool,
}

/// Proof that this session's own lock record is still the one on disk.
///
/// The field is private, so only [`ProjectState::lock_ownership`] can produce
/// one. Recovery APIs take it by reference: a caller cannot recover, expire or
/// claim project work without having established that the project session it
/// is acting for still owns the project.
pub struct LockOwnership {
    epoch: i64,
}

impl LockOwnership {
    /// The project epoch this proof was minted for: the generation this session
    /// published when it took the lock. A write fenced by this value can only
    /// commit while that generation is still the project's.
    pub fn epoch(&self) -> i64 {
        self.epoch
    }
}

impl ProjectState {
    /// Open the project database with a bounded busy timeout. Two writers
    /// (a second app instance, a backup tool, or a test holding its own
    /// connection) serialize through SQLite's file locks; without a timeout
    /// the loser fails immediately with `SQLITE_BUSY`, which callers could
    /// mistake for a logic error. A bounded 5-second wait keeps contention a
    /// retryable, observable condition instead: the driver surfaces a still-
    /// busy database as a retryable error and never reports silent success.
    /// Single-statement atomicity is unaffected — the timeout only bounds how
    /// long a writer waits for the file lock, never a transaction's scope.
    fn open_database(path: &Path) -> Result<rusqlite::Connection, ProjectError> {
        let db = rusqlite::Connection::open(path)?;
        db.pragma_update(None, "busy_timeout", 5_000)?;
        Ok(db)
    }

    pub fn open(root: &Path) -> Result<Self, ProjectError> {
        Self::open_scoped(root, None)
    }

    pub fn open_scoped(root: &Path, expected_scope: Option<&str>) -> Result<Self, ProjectError> {
        Self::open_scoped_with(root, expected_scope, OpenOptions::default())
    }

    pub fn open_scoped_with(
        root: &Path,
        expected_scope: Option<&str>,
        options: OpenOptions,
    ) -> Result<Self, ProjectError> {
        let canonical_root = canonicalize_path(root)?;
        let manifest_path = canonical_root.join(MANIFEST_FILENAME);
        let database_path = canonical_root.join(DATABASE_FILENAME);
        let lock_path = canonical_root.join(LOCK_FILENAME);

        // Validate the project file first so an unsupported manifest version
        // is rejected on its own terms — even when the database is gone too.
        let mut manifest = load_manifest(&manifest_path)?;
        manifest.validate()?;

        // A missing database is never silently recreated on a user-facing
        // open: an empty replacement would hide the data loss. The UI's
        // recovery panel offers `reset_database` (which archives the old file
        // and creates a fresh one) instead.
        if !database_path.exists() && !options.create_missing_database {
            return Err(ProjectError::MissingDatabase(database_path));
        }
        let mut adopt_scope = false;
        if let Some(expected_scope) = expected_scope {
            match manifest.engine_scope.as_deref() {
                Some(actual_scope) if actual_scope != expected_scope => {
                    return Err(ProjectError::InvalidRoot(format!(
                        "project belongs to the {actual_scope} engine, not {expected_scope}"
                    )));
                }
                None => {
                    // Written below, after the lock is claimed: a session that
                    // is refused the project must not change its manifest.
                    manifest.engine_scope = Some(expected_scope.to_string());
                    adopt_scope = true;
                }
                _ => {}
            }
        }

        // Claim the project lock BEFORE the database is opened or migrated.
        // The lock is what makes "one live writer per project database" true,
        // so a session that will be refused must not have written anything
        // first — and a successful claim is what every recovery below relies
        // on for its ownership proof.
        let claim = LockClaim::new(&canonical_root)
            .claim(options.force_unlock, options.force_unlock_confirmation.as_deref())?;
        let held = HeldLock::new(&canonical_root, claim);
        if adopt_scope {
            save_manifest(&manifest_path, &manifest)?;
        }

        let db = Self::open_database(&database_path)?;
        Self::run_migrations(&db)?;
        let (lock_file, lock_data, recovery) = held.into_parts();

        let state = Self {
            root: canonical_root,
            auto_self_edit: AtomicBool::new(manifest.auto_self_edit),
            manifest,
            db: Mutex::new(db),
            lock_path,
            _lock_file: Mutex::new(lock_file),
            lock_data: Mutex::new(lock_data),
            recovery: Mutex::new(recovery),
            execution_enabled: AtomicBool::new(true),
            fence_epoch: AtomicI64::new(0),
        };

        if let Err(error) = state.publish_fence_epoch() {
            let _ = state.release_lock();
            return Err(error);
        }
        if let Err(error) = crate::model3d_import::recover(&state) {
            let _ = state.release_lock();
            return Err(ProjectError::Manifest(format!(
                "model import recovery: {error}"
            )));
        }
        if let Err(error) = crate::jobs::recover(&state) {
            // A recovery that cannot prove this session owns the project must
            // not leave the lock behind: nothing was recovered, and the next
            // open (of this session or another) has nothing to inherit.
            let _ = state.release_lock();
            return Err(ProjectError::Manifest(error.to_string()));
        }
        Ok(state)
    }

    pub fn create(root: &Path, name: &str) -> Result<Self, ProjectError> {
        Self::create_scoped(root, name, None)
    }

    pub fn create_scoped(
        root: &Path,
        name: &str,
        engine_scope: Option<&str>,
    ) -> Result<Self, ProjectError> {
        let canonical_root = canonicalize_path(root)?;

        let manifest_path = canonical_root.join(MANIFEST_FILENAME);
        let database_path = canonical_root.join(DATABASE_FILENAME);
        let lock_path = canonical_root.join(LOCK_FILENAME);

        if manifest_path.exists() {
            return Err(ProjectError::AlreadyExists(canonical_root.clone()));
        }

        check_no_overlap(&canonical_root)?;

        fs::create_dir_all(&canonical_root)?;

        let mut manifest =
            ProjectManifest::new_scoped(name.to_string(), engine_scope.map(str::to_string));
        // Initializing a folder that already carries a database must adopt the
        // project id its rows use instead of minting a second identity that
        // would orphan every existing asset.
        if let Some(recovered) = recover_project_id(&database_path) {
            manifest.project_id = recovered;
        }
        save_manifest(&manifest_path, &manifest)?;

        let db = Self::open_database(&database_path)?;
        Self::run_migrations(&db)?;

        let state = Self {
            root: canonical_root,
            auto_self_edit: AtomicBool::new(manifest.auto_self_edit),
            manifest,
            db: Mutex::new(db),
            lock_path,
            _lock_file: Mutex::new(None),
            lock_data: Mutex::new(None),
            recovery: Mutex::new(None),
            execution_enabled: AtomicBool::new(true),
            fence_epoch: AtomicI64::new(0),
        };

        state.acquire_lock(false, None)?;
        if let Err(error) = state.publish_fence_epoch() {
            let _ = state.release_lock();
            return Err(error);
        }
        crate::model3d_import::recover(&state)
            .map_err(|error| ProjectError::Manifest(format!("model import recovery: {error}")))?;
        crate::jobs::recover(&state).map_err(|error| ProjectError::Manifest(error.to_string()))?;
        Ok(state)
    }

    fn run_migrations(db: &rusqlite::Connection) -> Result<(), ProjectError> {
        db.execute_batch(include_str!("../migrations/001_initial.sql"))?;
        db.execute_batch(include_str!("../migrations/002_assets.sql"))?;
        db.execute_batch(include_str!("../migrations/003_jobs.sql"))?;
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 4 {
            let migration = db.execute_batch(include_str!(
                "../migrations/004_provider_diagnostic_jobs.sql"
            ));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 5 {
            let migration =
                db.execute_batch(include_str!("../migrations/005_image_generation.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 6 {
            let migration =
                db.execute_batch(include_str!("../migrations/006_video_generation.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 7 {
            let migration =
                db.execute_batch(include_str!("../migrations/007_model3d_foundation.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 8 {
            let migration = db.execute_batch(include_str!("../migrations/008_3d_processing.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        db.pragma_update(None, "foreign_keys", true)?;
        let foreign_key_error = db
            .prepare("PRAGMA foreign_key_check")?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .next()
            .transpose()?;
        if let Some((table, rowid)) = foreign_key_error {
            // Orphaned rows (e.g. events referencing a deleted job) must not
            // brick the project: delete the offending row and continue.
            let deleted = db.execute(&format!("DELETE FROM {table} WHERE rowid=?1"), [rowid])?;
            if deleted == 0 {
                return Err(ProjectError::Manifest(format!(
                    "database foreign key violation in {table} row {rowid} could not be repaired"
                )));
            }
        }

        // Migration 9: unity_delivery
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 9 {
            let migration = db.execute_batch(include_str!("../migrations/009_unity_delivery.sql"));
            migration?;
        }

        // Migration 10: unity_project_targets
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 10 {
            let migration = db.execute_batch(include_str!("../migrations/010_unity_targets.sql"));
            migration?;
        }

        // Migration 11: add target_id to unity_deliveries
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 11 {
            db.execute(
                "ALTER TABLE unity_deliveries ADD COLUMN target_id TEXT REFERENCES unity_project_targets(target_id)",
                [],
            )?;
            db.execute(
                "CREATE INDEX IF NOT EXISTS idx_unity_deliveries_target ON unity_deliveries(target_id)",
                [],
            )?;
            db.execute(
                "INSERT INTO schema_version (version, applied_at_ms) VALUES (11, strftime('%s', 'now') * 1000)",
                [],
            )?;
        }

        // Migration 12: allow hunyuan.generate job type (feature shipped in
        // code but the jobs CHECK constraint was never updated)
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 12 {
            let migration = db.execute_batch(include_str!("../migrations/012_hunyuan_jobs.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 13: widen material_status on model3d_processing_jobs (the old
        // CHECK rejected real Blender states like 'standard_pbr', silently dropping
        // every persisted processing result)
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 13 {
            let migration =
                db.execute_batch(include_str!("../migrations/013_material_status_widen.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 14: code agent audit trail (runs / steps / file writes).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 14 {
            let migration = db.execute_batch(include_str!("../migrations/014_code_agent_runs.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 15: job-log retention. Drop the job foreign keys from
        // asset_provenance/asset_approvals so job records and their logs can
        // be deleted while asset history rows survive.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 15 {
            let migration =
                db.execute_batch(include_str!("../migrations/015_job_log_retention.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 16: allow the run_command step intent (user-approved
        // command execution shipped in code but the migration-14 CHECK
        // constraint rejects the new intent).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 16 {
            let migration =
                db.execute_batch(include_str!("../migrations/016_run_command_intent.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 17: post-run auto-check results per code-agent run (the
        // Autopilot self-fix watch data).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 17 {
            let migration =
                db.execute_batch(include_str!("../migrations/017_code_agent_checks.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 18: allow the 'repair' step intent (unparseable model
        // turns are retried with a repair nudge and audited as 'repair'
        // steps; the migration-16 CHECK rejects that intent).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 18 {
            let migration = db.execute_batch(include_str!(
                "../migrations/018_code_agent_repair_intent.sql"
            ));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 19: a queued job can be parked until the provider's own
        // quota reset time instead of failing a generation whose window
        // reopens hours later.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 19 {
            let migration = db.execute_batch(include_str!("../migrations/019_job_not_before.sql"));
            migration?;
        }

        // Migration 20: provider quota windows. One refusal names a reset for
        // a provider; every job aimed at it honours that window instead of
        // submitting into a closed quota and burning an attempt each.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 20 {
            let migration =
                db.execute_batch(include_str!("../migrations/020_provider_quota_windows.sql"));
            migration?;
        }

        // Migration 21: the consecutive-park streak. Parking refunds the
        // attempt, so a dead key could wait out window after window forever;
        // the streak bounds that without spending the budget a real generation
        // needs.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 21 {
            let migration =
                db.execute_batch(include_str!("../migrations/021_job_quota_park_streak.sql"));
            migration?;
        }

        // Migration 22: the exact provider/model/endpoint configuration each
        // job ran with. `Tested` evidence is scoped to that fingerprint, so a
        // later model or endpoint change cannot inherit an old success.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 22 {
            let migration =
                db.execute_batch(include_str!("../migrations/022_job_configurations.sql"));
            migration?;
        }

        // Migration 23: the resource admission evidence attached to a job at
        // creation (Phase 2A.12). Optional by design: jobs without a row keep
        // reading exactly as before, and nothing is back-filled.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 23 {
            let migration = db.execute_batch(include_str!(
                "../migrations/023_job_resource_admissions.sql"
            ));
            migration?;
        }

        // Migration 24: routing decision evidence (Phase 2A.14). Additive and
        // optional: projects that never asked the router have no rows, and no
        // historical decision is back-filled or re-derived.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 24 {
            let migration =
                db.execute_batch(include_str!("../migrations/024_routing_decisions.sql"));
            migration?;
        }

        // Migration 25: engine-agnostic delivery history. `unity_deliveries`
        // gains the engine, the concrete file written, the conversion note and
        // the engine-confirmation note, so one history serves every adapter.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 25 {
            // The columns may already exist when an older schema_version was
            // restored on top of a migrated database; ALTER TABLE has no
            // IF NOT EXISTS, so apply only when the first column is absent.
            let has_engine: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('unity_deliveries') WHERE name='engine'",
                [],
                |row| row.get(0),
            )?;
            if has_engine == 0 {
                db.execute_batch(include_str!("../migrations/025_engine_delivery.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (25, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 26: material & texture jobs. One row per texturing run,
        // naming the source model, the texture image and the separate output
        // asset, so the source can never be overwritten by its own texture.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 26 {
            let exists: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='material_texture_jobs'",
                [],
                |row| row.get(0),
            )?;
            if exists == 0 {
                db.execute_batch(include_str!("../migrations/026_material_texture.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (26, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 27: the jobs CHECK constraint gains the material texture
        // type, so the queue can hold a texturing job instead of refusing it.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 27 {
            let has_type: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='jobs' AND sql LIKE '%material.texture%'",
                [],
                |row| row.get(0),
            )?;
            if has_type == 0 {
                db.execute_batch(include_str!("../migrations/027_material_texture_jobs.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (27, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 28: a texture job can be produced by a real provider, so the
        // job row records the provider task, the provider's texture size versus
        // the delivered one, the credits it consumed and the structural geometry
        // comparison. Columns are added only when they are absent.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 28 {
            let has_column = {
                let mut present = false;
                let mut statement = db.prepare("PRAGMA table_info(material_texture_jobs)")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    if row.get::<_, String>(1)? == "provider_task_id" {
                        present = true;
                        break;
                    }
                }
                present
            };
            if !has_column {
                db.execute_batch(include_str!("../migrations/028_texture_provider.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (28, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }
        if version < 29 {
            let has_column = {
                let mut present = false;
                let mut statement = db.prepare("PRAGMA table_info(material_texture_jobs)")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    if row.get::<_, String>(1)? == "submission_state" {
                        present = true;
                        break;
                    }
                }
                present
            };
            if !has_column {
                db.execute_batch(include_str!("../migrations/029_paid_task_lifecycle.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (29, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 30: the free procedural asset factory keeps the parameter
        // spec and the real Blender output statistics of each job.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 30 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='procedural_asset_jobs'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/030_procedural_assets.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (30, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 31: re-materializing an existing mesh is its own job type,
        // so the jobs CHECK is rebuilt again and its before/after geometry row
        // is created.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 31 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='material_rematerialize_jobs'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/031_rematerialize_jobs.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (31, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 32: Blender-rendered video is its own job type; the jobs
        // CHECK is rebuilt again and the render statistics row is created.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 32 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='blender_video_jobs'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/032_blender_video.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (32, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 33 (Phase 1): approval provenance and autonomy consent.
        // The approval row must name who decided it, a system decision must
        // carry the consent that authorized it, and every mandatory gate reads
        // `valid_asset_approvals` instead of the raw table.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 33 {
            let has_column: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('asset_approvals') WHERE name='decision_source'",
                [],
                |row| row.get(0),
            )?;
            if has_column == 0 {
                db.execute_batch(include_str!("../migrations/033_approval_provenance.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (33, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 34 (Phase 2): the durable orchestration record. One plan
        // row per decomposed request and one task row per unit of work, both
        // additive, so the Smart Brain's decision and task graph survive a
        // restart.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 34 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='orchestration_plans'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/034_orchestration.sql"))?;
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (34, strftime('%s','now') * 1000)",
                    [],
                )?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (34, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 35 (Phase 1 remediation): legacy approvals stay readable
        // but can no longer open a gate, and an autonomy grant is bound to the
        // project that issued it.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 35 {
            let has_column: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('autonomy_consents') WHERE name='project_id'",
                [],
                |row| row.get(0),
            )?;
            if has_column == 0 {
                db.execute_batch(include_str!("../migrations/035_approval_hardening.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (35, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 36 (R10-G1): plan execution loop foundation. Additive
        // approval-audit columns on the existing orchestration_tasks table;
        // existing rows are untouched and keep their semantics (NULL means
        // the task was never released through plan approval).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 36 {
            let has_column: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('orchestration_tasks') WHERE name='approved_by'",
                [],
                |row| row.get(0),
            )?;
            if has_column == 0 {
                db.execute_batch(include_str!("../migrations/036_plan_execution.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (36, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 37 (R10-G3): genre-agnostic asset-pack orchestration.
        // Additive only: pack_plans + pack_members tables. Nothing alters
        // jobs, assets, orchestration plans/tasks, approvals or provenance.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 37 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='pack_plans'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/037_asset_packs.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (37, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 38 (sequential pipeline): pipeline runs + transition events.
        // Additive only: two new tables, nothing existing touched.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 38 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sequential_pipelines'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/038_sequential_pipeline.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (38, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // 039: a retired *or expired* grant stops authorizing, and the approval
        // state can say which happened and when.
        if version < 39 {
            // SQLite has no `ADD COLUMN IF NOT EXISTS`, and this project's
            // downgrade fixtures replay migrations over a schema that already
            // carries the column, so the column is added here behind a
            // presence check. The file re-creates the gate views either way.
            let has_column: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('autonomy_consents') WHERE name='retired_reason'",
                [],
                |row| row.get(0),
            )?;
            if has_column == 0 {
                db.execute("ALTER TABLE autonomy_consents ADD COLUMN retired_reason TEXT", [])?;
            }
            db.execute_batch(include_str!("../migrations/039_consent_retirement.sql"))?;
        }

        // 040: the gate and the state read agree, a malformed expiry cannot read
        // as live, and a clock rollback cannot revive a grant whose expiry this
        // app has already observed.
        if version < 40 {
            db.execute_batch(include_str!("../migrations/040_approval_view_consistency.sql"))?;
        }

        // 041: an expiry only authorizes as an INTEGER. 040's CAST fails closed
        // for non-numeric text but converts numeric text / REALs through their
        // value, so an overflowed representation could read as a live grant.
        // 040 may already be applied, so this is a new migration rather than an
        // edit; it changes view logic only and rewrites no fact.
        if version < 41 {
            db.execute_batch(include_str!("../migrations/041_expiry_storage_class.sql"))?;
        }

        // 042: a grant is only a grant if its *grant time* is a real timestamp.
        // 041's century ceiling trusted `granted_at_ms`, so corrupting that
        // column defeated it (both columns '1e18' authorized a dead grant). The
        // structural rule now lives in one view that both the gate and the
        // lifecycle read consume, and it also decides which expiry may be shown
        // as a date. View logic only; no stored fact is rewritten.
        if version < 42 {
            db.execute_batch(include_str!("../migrations/042_grant_time_domain.sql"))?;
        }

        // 043: a local image job must exist as a durable row before anything
        // may start its engine. `reserved_at_ms` marks the row the creating
        // command holds; it becomes claimable only when admission releases the
        // same row in place. Additive: NULL means "not reserved".
        if version < 43 {
            // ALTER TABLE has no IF NOT EXISTS, and a restored older
            // schema_version can sit on a database that already has the
            // column. Apply only when it is absent.
            let has_reserved: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('jobs') WHERE name='reserved_at_ms'",
                [],
                |row| row.get(0),
            )?;
            if has_reserved == 0 {
                db.execute_batch(include_str!(
                    "../migrations/043_job_engine_reservations.sql"
                ))?;
            } else {
                // The column is already there (a downgrade fixture or a restored
                // older ledger), so the ledger still has to learn 43 without
                // re-running the ALTER.
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (43, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // 044: one project-wide ownership epoch. A successful open advances it in
        // its own write transaction; pack writes name the epoch their session
        // published, so a superseded session writes nothing. Additive: one table,
        // one row, and the file is idempotent (`CREATE IF NOT EXISTS` +
        // `INSERT OR IGNORE`).
        if version < 44 {
            db.execute_batch(include_str!("../migrations/044_project_fence.sql"))?;
        }

        // The high-water mark only moves forward. Opening a project is an
        // observation of "now", so it is folded in here; consent writes advance
        // it too (approval::note_trusted_now). Guarded because a database from
        // an older build may not carry the table yet.
        let has_trusted_clock: i64 = db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='trusted_clock'",
            [],
            |row| row.get(0),
        )?;
        if has_trusted_clock > 0 {
            crate::approval::note_trusted_now(db, crate::settings::now_ms() as i64)?;
        }

        Ok(())
    }

    /// Take the project lock through the shared claim path.
    fn acquire_lock(&self, force: bool, confirmation: Option<&str>) -> Result<(), ProjectError> {
        let (file, data, recovery) = LockClaim::new(&self.root).claim(force, confirmation)?;
        *self._lock_file.lock().unwrap() = Some(file);
        *self.lock_data.lock().unwrap() = Some(data);
        if let Some(recovery) = recovery {
            *self.recovery.lock().unwrap() = Some(recovery);
        }
        Ok(())
    }

    /// Release this session's lock. Never truncates a lock this session does
    /// not own: after a forced takeover the file belongs to the new owner.
    pub fn release_lock(&self) -> Result<(), ProjectError> {
        let mut file = self._lock_file.lock().unwrap();
        let mut data = self.lock_data.lock().unwrap();
        release_claimed(&self.lock_path, &mut file, &mut data)
    }

    /// Whether the lock this session wrote is still the lock on disk.
    ///
    /// This is the ownership proof every recovery path requires. It compares
    /// the exact record this session claimed with the bytes at
    /// `<root>/.nexora.lock`, so a session whose lock was released or replaced
    /// can no longer recover, expire or claim anything in the project.
    pub fn owns_project_lock(&self) -> bool {
        self.lock_ownership().is_some()
    }

    /// [`Self::owns_project_lock`] as a value the recovery API requires, so a
    /// caller cannot forget to ask the question.
    pub fn lock_ownership(&self) -> Option<LockOwnership> {
        let epoch = self.fence_epoch();
        if epoch == 0 {
            // No ownership generation was published, so this session cannot prove
            // which generation it is: fail closed rather than mint a proof.
            return None;
        }
        let file_held = self._lock_file.lock().ok()?.is_some();
        if !file_held {
            return None;
        }
        let ours = self.lock_data.lock().ok()?.clone()?;
        let raw = fs::read(&self.lock_path).ok()?;
        let on_disk: LockData = serde_json::from_slice(&raw).ok()?;
        (on_disk == ours).then_some(LockOwnership { epoch })
    }

    /// Publish this session's ownership generation: advance the project fence
    /// epoch and remember it.
    ///
    /// Called only after a successful lock claim, so exactly one session can
    /// advance the epoch for one ownership generation — the claim is the
    /// serialization point (`create_new` plus verify-after-write, and a live
    /// owner is never displaced), so two sessions can never publish the same
    /// generation. A missing or duplicated fence row fails the open instead of
    /// inventing an epoch.
    fn publish_fence_epoch(&self) -> Result<i64, ProjectError> {
        let mut db = self
            .db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let advanced = tx.execute("UPDATE project_fence SET epoch = epoch + 1 WHERE id = 1", [])?;
        if advanced != 1 {
            return Err(ProjectError::Lock(
                "the project fence row is missing or duplicated; refusing to publish ownership"
                    .into(),
            ));
        }
        let epoch: i64 = tx.query_row(
            "SELECT epoch FROM project_fence WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        tx.commit()?;
        self.fence_epoch.store(epoch, Ordering::Release);
        Ok(epoch)
    }

    /// The ownership epoch this session published, for fencing SQL writes.
    pub fn fence_epoch(&self) -> i64 {
        self.fence_epoch.load(Ordering::Acquire)
    }

    /// The takeover this open performed, if any (for the durable app log).
    pub fn last_recovery(&self) -> Option<RecoveryEvent> {
        self.recovery.lock().unwrap().clone()
    }

    /// Best-effort check whether a process with the given PID exists on this
    /// machine. Used to detect stale project locks left by crashed or
    /// force-killed app instances. PIDs can be recycled, so this can rarely
    /// produce a false positive; the user can always remove `.nexora.lock`
    /// manually in that case.
    fn process_is_alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let output = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            match output {
                Ok(out) => String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")),
                Err(_) => true, // Cannot verify; assume alive rather than stealing an active lock.
            }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            true // Cannot verify portably; assume alive rather than stealing an active lock.
        }
    }

    pub fn execution_enabled(&self) -> bool {
        self.execution_enabled.load(Ordering::Acquire)
    }

    /// Per-project self-edit opt-out (live value — the toggle updates it at
    /// once). False means this repo never self-edits: the maintenance fix
    /// loop refuses to run here.
    pub fn self_edit_allowed(&self) -> bool {
        self.auto_self_edit.load(Ordering::Acquire)
    }

    /// Flip the self-edit opt-out and persist it in the manifest, so the
    /// choice survives restarts and follows the repo. Returns the new value.
    pub fn set_self_edit_allowed(&self, enabled: bool) -> Result<bool, ProjectError> {
        self.auto_self_edit.store(enabled, Ordering::Release);
        let mut manifest = self.manifest.clone();
        manifest.auto_self_edit = enabled;
        save_manifest(&self.root.join(MANIFEST_FILENAME), &manifest)?;
        Ok(enabled)
    }

    pub fn disable_execution(&self) {
        let _db = self.db.lock().unwrap();
        self.execution_enabled.store(false, Ordering::Release);
    }

    pub fn info(&self) -> ProjectInfo {
        // The live opt-out wins over the stored snapshot: the toggle updates
        // the manifest file, but this struct's copy is immutable by design.
        let mut manifest = self.manifest.clone();
        manifest.auto_self_edit = self.self_edit_allowed();
        ProjectInfo {
            root: self.root.clone(),
            manifest,
            database_path: self.root.join(DATABASE_FILENAME),
            is_open: true,
        }
    }

    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    pub fn manifest(&self) -> &ProjectManifest {
        &self.manifest
    }

    pub fn close(self) -> Result<(), ProjectError> {
        self.disable_execution();
        self.release_lock()
    }

    pub fn with_db<F, R>(&self, f: F) -> Result<R, ProjectError>
    where
        F: FnOnce(&mut rusqlite::Connection) -> Result<R, rusqlite::Error>,
    {
        // A poisoned mutex means a previous holder panicked mid-operation;
        // the SQLite connection itself remains valid (any open transaction
        // fails closed on next use), so proceed with the guard instead of
        // panicking a command thread. R10-G1: poisoned locks fail safely.
        let mut db = self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut db).map_err(ProjectError::Database)
    }
}

pub fn canonicalize_path(path: &Path) -> Result<PathBuf, ProjectError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let canonical = if absolute.exists() {
        dunce::canonicalize(&absolute).map_err(|e| {
            ProjectError::InvalidRoot(format!("cannot canonicalize {}: {}", absolute.display(), e))
        })?
    } else {
        let parent = absolute
            .parent()
            .ok_or_else(|| ProjectError::InvalidRoot("path has no parent".into()))?;
        let canonical_parent = dunce::canonicalize(parent).map_err(|e| {
            ProjectError::InvalidRoot(format!(
                "cannot canonicalize parent {}: {}",
                parent.display(),
                e
            ))
        })?;
        canonical_parent.join(absolute.file_name().unwrap())
    };

    let canonical_str = canonical.to_string_lossy();
    if canonical_str.contains("..") {
        return Err(ProjectError::PathTraversal(
            "canonical path contains parent references".into(),
        ));
    }

    Ok(canonical)
}

pub fn load_manifest(path: &Path) -> Result<ProjectManifest, ProjectError> {
    let content = fs::read_to_string(path).map_err(|e| ProjectError::Manifest(e.to_string()))?;
    let manifest: ProjectManifest =
        serde_json::from_str(&content).map_err(|e| ProjectError::Manifest(e.to_string()))?;
    Ok(manifest)
}

pub fn save_manifest(path: &Path, manifest: &ProjectManifest) -> Result<(), ProjectError> {
    let tmp = path.with_extension("json.tmp");
    let content = serde_json::to_vec_pretty(manifest)?;
    fs::write(&tmp, content)?;
    fs::rename(tmp, path)?;
    Ok(())
}

// ---------------- project-open recovery (user-approved repair) ----------------

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Rename a file aside with a `.broken-<timestamp>` suffix. Repairs archive
/// damaged files instead of deleting them so nothing is ever destroyed.
fn archive_aside(path: &Path) -> Result<(), ProjectError> {
    if !path.exists() {
        return Ok(());
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".broken-{}", now_ms()));
    fs::rename(path, path.with_file_name(name))?;
    Ok(())
}

/// Best-effort read of the project id recorded in a project database. Asset
/// rows carry the id the manifest must use to keep them linked; the most used
/// id wins if an earlier botched restore left rows with several ids behind.
fn recover_project_id_from(db: &rusqlite::Connection) -> Option<String> {
    db.query_row(
        "SELECT project_id FROM assets WHERE project_id IS NOT NULL AND project_id != '' GROUP BY project_id ORDER BY COUNT(*) DESC LIMIT 1",
        [],
        |row| row.get(0),
    )
    .ok()
}

fn recover_project_id(database_path: &Path) -> Option<String> {
    let db = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    recover_project_id_from(&db)
}

/// Read-only database probe: is this a usable Nexora database, and which
/// project id does it record? Never creates or migrates anything.
fn probe_database(database_path: &Path) -> (bool, Option<String>) {
    let Ok(db) = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return (false, None);
    };
    let healthy = db
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get::<_, Option<u32>>(0)
        })
        .is_ok();
    if !healthy {
        return (false, None);
    }
    (true, recover_project_id_from(&db))
}

/// Fields that still parse out of a broken manifest. Salvaging them keeps the
/// project name, scope and creation time across a repair instead of resetting
/// everything to defaults.
struct SalvagedManifest {
    project_id: Option<String>,
    name: Option<String>,
    engine_scope: Option<String>,
    created_at_ms: Option<u128>,
}

fn salvage_manifest(path: &Path) -> Option<SalvagedManifest> {
    let raw = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    };
    Some(SalvagedManifest {
        project_id: text("projectId"),
        name: text("name"),
        engine_scope: text("engineScope"),
        created_at_ms: value
            .get("createdAtMs")
            .and_then(|v| v.as_u64())
            .map(u128::from),
    })
}

/// Write a repaired manifest for `root`. The project id preference order is:
/// the id recovered from the database (so existing rows stay linked), then
/// whatever the broken manifest still says, then a fresh id.
fn write_restored_manifest(
    canonical_root: &Path,
    preferred_id: Option<String>,
) -> Result<ProjectManifest, ProjectError> {
    let manifest_path = canonical_root.join(MANIFEST_FILENAME);
    let salvaged = salvage_manifest(&manifest_path);

    let project_id = preferred_id
        .or_else(|| salvaged.as_ref().and_then(|s| s.project_id.clone()))
        .unwrap_or_else(|| Uuid::now_v7().to_string());
    let name = salvaged
        .as_ref()
        .and_then(|s| s.name.clone())
        .unwrap_or_else(|| {
            canonical_root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Nexora Project".to_string())
        });
    let manifest = ProjectManifest {
        schema_version: PROJECT_SCHEMA_VERSION,
        project_id,
        name,
        created_at_ms: salvaged
            .as_ref()
            .and_then(|s| s.created_at_ms)
            .unwrap_or_else(now_ms),
        format_version: env!("CARGO_PKG_VERSION").to_string(),
        engine_scope: salvaged.as_ref().and_then(|s| s.engine_scope.clone()),
        // The flag lives only in the manifest this rebuild replaces — a
        // restored project starts back at the default (self-editing allowed).
        auto_self_edit: true,
    };
    manifest.validate()?;

    // A manifest that exists but does not validate is kept aside, never
    // destroyed — the repair must stay reversible by hand.
    if manifest_path.exists()
        && load_manifest(&manifest_path)
            .and_then(|manifest| manifest.validate())
            .is_err()
    {
        archive_aside(&manifest_path)?;
    }
    save_manifest(&manifest_path, &manifest)?;
    Ok(manifest)
}

/// User-approved repair for a missing or damaged project file: rebuild
/// `nexora.project.json` from the database so every existing asset row keeps
/// its project id (and therefore stays visible) instead of being orphaned by a
/// freshly minted identity. A manifest that is already valid is returned
/// untouched — this action repairs, it never re-links a healthy project.
pub fn restore_manifest(root: &Path) -> Result<ProjectManifest, ProjectError> {
    let canonical_root = canonicalize_path(root)?;
    if let Ok(manifest) = load_manifest(&canonical_root.join(MANIFEST_FILENAME))
        && manifest.validate().is_ok()
    {
        return Ok(manifest);
    }
    let recovered = recover_project_id(&canonical_root.join(DATABASE_FILENAME));
    write_restored_manifest(&canonical_root, recovered)
}

/// User-approved repair for a missing or unusable database: the old file is
/// archived aside (never deleted) and a fresh database takes its place. When
/// the project file is missing or damaged too it is rebuilt in the same pass —
/// keeping the old project id when the archived database still records one —
/// so a single repair makes the project openable again.
pub fn reset_database(root: &Path) -> Result<ProjectManifest, ProjectError> {
    let canonical_root = canonicalize_path(root)?;
    let manifest_path = canonical_root.join(MANIFEST_FILENAME);
    let database_path = canonical_root.join(DATABASE_FILENAME);

    // Read the old identity before the old database moves aside.
    let old_id = recover_project_id(&database_path);

    for suffix in ["", "-wal", "-shm"] {
        let mut sidecar = database_path.clone().into_os_string();
        sidecar.push(suffix);
        archive_aside(&PathBuf::from(sidecar))?;
    }

    let db = rusqlite::Connection::open(&database_path)?;
    ProjectState::run_migrations(&db)?;
    drop(db);

    if load_manifest(&manifest_path)
        .and_then(|manifest| manifest.validate())
        .is_ok()
    {
        return load_manifest(&manifest_path);
    }
    write_restored_manifest(&canonical_root, old_id)
}

/// Read-only diagnosis of why a project root cannot be opened, plus the
/// user-approved repair options that would fix it. Never changes any file.
pub fn diagnose(root: &Path) -> ProjectDiagnosis {
    let manifest_path = root.join(MANIFEST_FILENAME);
    let database_path = root.join(DATABASE_FILENAME);

    let root_exists = root.is_dir();
    let manifest_present = manifest_path.exists();
    let manifest_ok = manifest_present
        && load_manifest(&manifest_path)
            .and_then(|manifest| manifest.validate())
            .is_ok();
    let database_present = database_path.exists();
    let (database_ok, recoverable_project_id) = probe_database(&database_path);

    let observation = observe_lock(root);
    let lock_state = observation.state;
    let lock = match lock_state {
        LockState::Free => None,
        // A path that is not a project directory has nothing to inspect.
        LockState::Unavailable if !root_exists => None,
        state => Some(LockDiagnosis {
            pid: observation.data.as_ref().map(|lock| lock.pid),
            host: observation.data.as_ref().map(|lock| lock.host.clone()),
            acquired_at_ms: observation.data.as_ref().map(|lock| lock.acquired_at_ms),
            corrupt: matches!(state, LockState::Corrupt | LockState::Unavailable),
            blocking: state.blocking(),
            state: state.as_str().to_string(),
            confirmation: if observation.raw.is_empty() {
                String::new()
            } else {
                observation.confirmation(root)
            },
            detail: observation.detail.clone(),
        }),
    };

    let mut recoveries = Vec::new();
    // Data-preserving repairs first, destructive ones last.
    if !manifest_ok && database_ok {
        recoveries.push(Recovery::RestoreManifest.as_str().to_string());
    }
    // Only a lock whose content can be read can be displaced and verified.
    let lock_recoverable = lock
        .as_ref()
        // Only an unreadable *owner record* (corrupt bytes, or a lock this
        // machine cannot verify) is offered as an operator-confirmed recovery.
        // A live owner is not: `LockClaim` refuses it outright, so offering
        // the action here would promise something the backend never does.
        .is_some_and(|lock| {
            matches!(lock.state.as_str(), "corrupt" | "unverifiable")
        });
    if lock_recoverable && (manifest_present || database_present) {
        recoveries.push(Recovery::ForceUnlock.as_str().to_string());
    }
    if !database_ok && (manifest_present || database_present) {
        recoveries.push(Recovery::ResetDatabase.as_str().to_string());
    }

    ProjectDiagnosis {
        root: root.to_string_lossy().into_owned(),
        root_exists,
        manifest_present,
        manifest_ok,
        database_present,
        database_ok,
        lock,
        lock_state: lock_state.as_str().to_string(),
        recoverable_project_id,
        recoveries,
    }
}

/// Characters Windows forbids in a file or directory name.
const INVALID_WINDOWS_NAME_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Windows reserved device names that cannot be used as a directory name.
const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a project name for use as a single directory name.
///
/// The trimmed name is used verbatim so the on-disk folder matches what the
/// user typed. Names that cannot be represented safely on the filesystem are
/// rejected with a clear error rather than silently rewritten.
pub fn sanitize_project_dir_name(name: &str) -> Result<String, ProjectError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ProjectError::InvalidRoot("project name is empty".into()));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' is not a valid folder name"
        )));
    }
    if trimmed
        .chars()
        .any(|c| (c as u32) < 0x20 || INVALID_WINDOWS_NAME_CHARS.contains(&c))
    {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' contains characters that are not allowed in a folder name"
        )));
    }
    if trimmed.ends_with('.') {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' cannot end with a dot"
        )));
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    if RESERVED_WINDOWS_NAMES.contains(&stem.to_ascii_uppercase().as_str()) {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' is a reserved Windows device name"
        )));
    }
    Ok(trimmed.to_string())
}

/// Build the final project root from a user-selected PARENT directory and the
/// project name: `<parent>/<sanitized name>`. Treating the selected location as
/// the parent gives every project its own independent directory, so creating a
/// second project under the same parent never collides with the first.
pub fn resolve_new_project_root(parent: &Path, name: &str) -> Result<PathBuf, ProjectError> {
    let dir_name = sanitize_project_dir_name(name)?;
    Ok(parent.join(dir_name))
}

fn check_no_overlap(root: &Path) -> Result<(), ProjectError> {
    let canonical_root = canonicalize_path(root)?;

    let mut current = Some(canonical_root.as_path());
    while let Some(path) = current {
        let manifest_path = path.join(MANIFEST_FILENAME);
        if manifest_path.exists()
            && let Ok(other) = load_manifest(&manifest_path)
        {
            return Err(ProjectError::Overlap(format!(
                "project '{}' at {} overlaps with requested root {}",
                other.name,
                path.display(),
                canonical_root.display()
            )));
        }
        current = path.parent();
    }

    if canonical_root.exists() {
        for entry in fs::read_dir(&canonical_root)? {
            let entry = entry?;
            if entry.path().is_dir() {
                let manifest_path = entry.path().join(MANIFEST_FILENAME);
                if manifest_path.exists()
                    && let Ok(other) = load_manifest(&manifest_path)
                {
                    return Err(ProjectError::Overlap(format!(
                        "project '{}' at {} overlaps with requested root {}",
                        other.name,
                        entry.path().display(),
                        canonical_root.display()
                    )));
                }
            }
        }
    }

    Ok(())
}

impl Drop for ProjectState {
    fn drop(&mut self) {
        let _ = self.release_lock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn canonicalize_rejects_traversal() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        let traversal = sub.join("..").join("sub");
        assert!(canonicalize_path(&traversal).is_ok());
    }

    #[test]
    fn create_and_open_project() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("TestProject");

        let state = ProjectState::create(&root, "Test Project").unwrap();
        assert_eq!(state.manifest.name, "Test Project");
        assert!(!state.manifest.project_id.is_empty());
        assert_eq!(state.manifest.schema_version, PROJECT_SCHEMA_VERSION);
        let project_id = state.manifest.project_id.clone();

        drop(state);

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn sanitize_rejects_unsafe_dir_names() {
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "a/b",
            "a\\b",
            "bad:name",
            "pipe|name",
            "star*name",
            "CON",
            "nul.txt",
            "trailing.",
        ] {
            assert!(
                matches!(
                    sanitize_project_dir_name(bad),
                    Err(ProjectError::InvalidRoot(_))
                ),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn sanitize_trims_and_accepts_safe_names() {
        assert_eq!(
            sanitize_project_dir_name("  Neon Racing  ").unwrap(),
            "Neon Racing"
        );
        assert_eq!(
            sanitize_project_dir_name("Project-B_1").unwrap(),
            "Project-B_1"
        );
    }

    #[test]
    fn resolve_new_project_root_joins_parent_and_name() {
        let root =
            resolve_new_project_root(Path::new("D:\\NexoraProjects"), "Neon Racing").unwrap();
        assert_eq!(root.file_name().unwrap(), "Neon Racing");
        assert_eq!(root.parent().unwrap(), Path::new("D:\\NexoraProjects"));
    }

    #[test]
    fn create_second_project_while_first_is_open_stays_independent() {
        let parent = tempdir().unwrap();
        let root_a = resolve_new_project_root(parent.path(), "Project A").unwrap();
        let a = ProjectState::create_scoped(&root_a, "Project A", Some("3d")).unwrap();
        let a_id = a.manifest.project_id.clone();
        let a_root = a.root().clone();
        // Project A is intentionally left open (its lock is held in A's folder).

        let root_b = resolve_new_project_root(parent.path(), "Project B").unwrap();
        let b = ProjectState::create_scoped(&root_b, "Project B", Some("image")).unwrap();
        let b_id = b.manifest.project_id.clone();
        let b_root = b.root().clone();

        // Independent identities, roots, and scopes — nothing reused from A.
        assert_ne!(a_id, b_id);
        assert_ne!(a_root, b_root);
        assert_eq!(a_root.parent(), b_root.parent());
        assert_eq!(a_root.file_name().unwrap(), "Project A");
        assert_eq!(b_root.file_name().unwrap(), "Project B");
        assert_eq!(b.manifest.engine_scope.as_deref(), Some("image"));
        assert!(a_root.join(MANIFEST_FILENAME).exists());
        assert!(b_root.join(MANIFEST_FILENAME).exists());
        assert!(b_root.join(DATABASE_FILENAME).exists());

        b.close().unwrap();
        a.close().unwrap();

        // Reopening each yields its own manifest/scope with no cross-leakage.
        let ra = ProjectState::open_scoped(&a_root, Some("3d")).unwrap();
        assert_eq!(ra.manifest.project_id, a_id);
        assert_eq!(ra.manifest.engine_scope.as_deref(), Some("3d"));
        ra.close().unwrap();
        let rb = ProjectState::open_scoped(&b_root, Some("image")).unwrap();
        assert_eq!(rb.manifest.project_id, b_id);
        assert_eq!(rb.manifest.engine_scope.as_deref(), Some("image"));
        rb.close().unwrap();
    }

    #[test]
    fn create_same_name_under_parent_reports_already_exists() {
        let parent = tempdir().unwrap();
        let root = resolve_new_project_root(parent.path(), "Dup").unwrap();
        ProjectState::create_scoped(&root, "Dup", None)
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create_scoped(&root, "Dup", None).unwrap_err();
        assert!(matches!(err, ProjectError::AlreadyExists(_)));
    }

    #[test]
    fn reject_duplicate_project() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("TestProject");
        ProjectState::create(&root, "Test Project")
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create(&root, "Another").unwrap_err();
        assert!(matches!(err, ProjectError::AlreadyExists(_)));
    }

    #[test]
    fn reject_nested_project() {
        let dir = tempdir().unwrap();
        let parent = dir.path().join("Parent");
        let child = parent.join("Child");
        ProjectState::create(&parent, "Parent")
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create(&child, "Child").unwrap_err();
        assert!(matches!(err, ProjectError::Overlap(_)));
    }

    #[test]
    fn reject_parent_of_existing() {
        let dir = tempdir().unwrap();
        let child = dir.path().join("Child");
        let parent = child.parent().unwrap().to_path_buf();
        ProjectState::create(&child, "Child")
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create(&parent, "Parent").unwrap_err();
        assert!(matches!(err, ProjectError::Overlap(_)));
    }

    #[test]
    fn lock_prevents_second_writer() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("LockedProject");
        let first = ProjectState::create(&root, "Locked").unwrap();
        let err = ProjectState::open(&root).unwrap_err();
        assert!(matches!(err, ProjectError::StaleLock(_)));
        first.close().unwrap();

        let second = ProjectState::open(&root).unwrap();
        second.close().unwrap();
    }

    #[test]
    fn manifest_version_validation() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("VersionTest");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest {
            schema_version: 999,
            project_id: Uuid::now_v7().to_string(),
            name: "Bad".into(),
            created_at_ms: 0,
            format_version: "0.0.0".into(),
            engine_scope: None,
            auto_self_edit: true,
        };
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let err = ProjectState::open(&root).unwrap_err();
        assert!(matches!(err, ProjectError::SchemaVersion(999)));
    }

    #[test]
    fn jobs_migration_preserves_existing_assets() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("MigratedProject");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Migrated".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_assets.sql"))
            .unwrap();
        db.execute(
            "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status) VALUES ('asset-1', ?1, 'kept.png', 'assets/masters/kept.png', 4, 'abcd', 1, 'ready')",
            [&manifest.project_id],
        ).unwrap();
        drop(db);

        let project = ProjectState::open(&root).unwrap();
        let (assets, jobs, events, version, source): (i64, i64, i64, i64, String) = project
            .with_db(|db| {
                Ok((
                    db.query_row(
                        "SELECT COUNT(*) FROM assets WHERE asset_id='asset-1'",
                        [],
                        |row| row.get(0),
                    )?,
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_events", [], |row| row.get(0))?,
                    db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                        row.get(0)
                    })?,
                    db.query_row(
                        "SELECT source_type FROM assets WHERE asset_id='asset-1'",
                        [],
                        |row| row.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(
            (assets, jobs, events, version, source.as_str()),
            (1, 0, 0, 44, "imported")
        );
    }

    #[test]
    fn provider_job_migration_preserves_phase4_history_and_assets() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Phase4Project");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Phase 4".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_assets.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/003_jobs.sql"))
            .unwrap();
        db.execute(
            "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status) VALUES ('asset-1', ?1, 'kept.png', 'assets/masters/kept.png', 4, 'abcd', 1, 'ready')",
            [&manifest.project_id],
        ).unwrap();
        db.execute("INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES ('job-1', 'diagnostic.delay', 'completed', '{\"durationMs\":10,\"failureMode\":\"none\",\"maxAttempts\":1}', 1, 2, 1)", []).unwrap();
        db.execute("INSERT INTO job_events (job_id, event_type, to_status, attempt_count, created_at_ms) VALUES ('job-1', 'completed', 'completed', 1, 2)", []).unwrap();
        drop(db);

        let project = ProjectState::open(&root).unwrap();
        let preserved: (i64, i64, i64, i64) = project.with_db(|db| Ok((
            db.query_row("SELECT COUNT(*) FROM assets WHERE asset_id='asset-1'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM jobs WHERE job_id='job-1' AND job_type='diagnostic.delay'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM job_events WHERE job_id='job-1'", [], |row| row.get(0))?,
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))?,
        ))).unwrap();
        assert_eq!(preserved,             (1, 1, 1, 44));
        project.with_db(|db| {
            db.execute("INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES ('job-2', 'provider.diagnostic', 'queued', '{}', 3, 3, 1)", [])?;
            Ok(())
        }).unwrap();
    }

    #[test]
    fn video_migration_preserves_generated_image_job_events_and_provenance() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Phase6Project");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Phase 6".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        for migration in [
            include_str!("../migrations/001_initial.sql"),
            include_str!("../migrations/002_assets.sql"),
            include_str!("../migrations/003_jobs.sql"),
            include_str!("../migrations/004_provider_diagnostic_jobs.sql"),
            include_str!("../migrations/005_image_generation.sql"),
        ] {
            db.execute_batch(migration).unwrap();
        }
        db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts) VALUES ('image-job','image.generate','completed','{}',1,2,2)", []).unwrap();
        db.execute("INSERT INTO job_events (job_id,event_type,to_status,attempt_count,created_at_ms) VALUES ('image-job','completed','completed',1,2)", []).unwrap();
        db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,image_width,image_height,image_format,imported_at_ms,status,source_type) VALUES ('image-asset',?1,'generated.png','assets/masters/generated.png',4,'abcd',64,64,'PNG',2,'ready','generated')", [&manifest.project_id]).unwrap();
        db.execute("INSERT INTO asset_provenance (asset_id,source_type,provider_id,provider_version,prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES ('image-asset','generated','local.a1111','1.0.0','fixture',7,1,'{}','image-job',2)", []).unwrap();
        drop(db);

        let project = ProjectState::open(&root).unwrap();
        let preserved: (i64, i64, i64, String, Option<i64>, i64) = project.with_db(|db| Ok((
            db.query_row("SELECT COUNT(*) FROM jobs WHERE job_id='image-job'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM job_events WHERE job_id='image-job'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM asset_provenance WHERE asset_id='image-asset' AND generating_job_id='image-job'", [], |row| row.get(0))?,
            db.query_row("SELECT media_kind FROM assets WHERE asset_id='image-asset'", [], |row| row.get(0))?,
            db.query_row("SELECT media_width FROM assets WHERE asset_id='image-asset'", [], |row| row.get(0))?,
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))?,
        ))).unwrap();
        assert_eq!(preserved, (1, 1, 1, "image".into(), Some(64), 44));
    }

    #[test]
    fn model3d_migration_preserves_video_assets_jobs_events_and_provenance() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Phase7Project");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Phase 7".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        for migration in [
            include_str!("../migrations/001_initial.sql"),
            include_str!("../migrations/002_assets.sql"),
            include_str!("../migrations/003_jobs.sql"),
            include_str!("../migrations/004_provider_diagnostic_jobs.sql"),
            include_str!("../migrations/005_image_generation.sql"),
            include_str!("../migrations/006_video_generation.sql"),
        ] {
            db.execute_batch(migration).unwrap();
        }
        db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts) VALUES ('video-job','video.generate','completed','{}',1,2,1)", []).unwrap();
        db.execute("INSERT INTO job_events (job_id,event_type,to_status,attempt_count,created_at_ms) VALUES ('video-job','completed','completed',1,2)", []).unwrap();
        db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,source_type,media_kind,media_container,media_format,validation_level) VALUES ('video-asset',?1,'generated.mp4','assets/masters/generated.mp4',4,'abcd',2,'ready','generated','video','MP4','H.264','structural')", [&manifest.project_id]).unwrap();
        db.execute("INSERT INTO asset_provenance (asset_id,source_type,provider_id,provider_version,prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES ('video-asset','generated','local.comfyui','1.0.0','fixture',7,1,'{}','video-job',2)", []).unwrap();
        drop(db);
        let project = ProjectState::open(&root).unwrap();
        let preserved: (String, String, i64, i64, i64) = project.with_db(|db| db.query_row("SELECT media_kind,media_container,(SELECT COUNT(*) FROM jobs WHERE job_id='video-job'),(SELECT COUNT(*) FROM job_events WHERE job_id='video-job'),(SELECT COUNT(*) FROM asset_provenance WHERE asset_id=assets.asset_id) FROM assets WHERE asset_id='video-asset'", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))).unwrap();
        assert_eq!(preserved, ("video".into(), "MP4".into(), 1, 1, 1));
        project.with_db(|db| {
            db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind,model_metadata_schema_version,model_metadata_json) VALUES ('model',?1,'model.glb','assets/masters/model.glb',4,'efgh',3,'ready','model3d',1,'{}')", [&manifest.project_id])?;
            db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES ('model-job','model3d.generate','queued','{}',1,3,3,1)", [])?;
            Ok(())
        }).unwrap();
    }

    // ---- open-failure recovery: stale/corrupt locks and missing files ----

    fn insert_asset_row(root: &Path, project_id: &str, asset_id: &str) {
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute(
            "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,image_width,image_height,image_format,imported_at_ms,status,source_type) VALUES (?1,?2,'shot.png','assets/masters/shot.png',4,'abcd',64,64,'PNG',2,'ready','generated')",
            [asset_id, project_id],
        )
        .unwrap();
    }

    /// Arms the record-writer failure injection for one phase on this thread.
    struct FailPhase;

    impl FailPhase {
        fn arm(phase: &'static str) -> Self {
            FAIL_RECOVERY_PHASE.with(|slot| *slot.borrow_mut() = Some(phase));
            Self
        }
    }

    impl Drop for FailPhase {
        fn drop(&mut self) {
            FAIL_RECOVERY_PHASE.with(|slot| *slot.borrow_mut() = None);
        }
    }

    fn forced_open(root: &Path, confirmation: &str) -> Result<ProjectState, ProjectError> {
        ProjectState::open_scoped_with(
            root,
            None,
            OpenOptions {
                force_unlock: true,
                force_unlock_confirmation: Some(confirmation.to_string()),
                ..Default::default()
            },
        )
    }

    fn lock_bytes(root: &Path) -> Vec<u8> {
        fs::read(root.join(LOCK_FILENAME)).unwrap()
    }

    fn audit_records(root: &Path, suffix: &str) -> Vec<String> {
        fs::read_dir(root.join(RECOVERY_DIR))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(suffix))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn restoring_a_lock_never_replaces_one_that_took_the_name() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RestoreOccupied");
        fs::create_dir_all(&root).unwrap();
        let path = root.join(LOCK_FILENAME);
        let quarantine = root.join(".nexora.lock.test-quarantine");
        fs::write(&quarantine, b"the quarantined owner").unwrap();
        fs::write(&path, b"the session that claimed it meanwhile").unwrap();

        let error = restore_lock(&quarantine, &path).expect_err("an occupied name is refused");
        assert!(error.contains("a new lock already occupies"), "{error}");
        assert_eq!(
            fs::read(&path).unwrap(),
            b"the session that claimed it meanwhile",
            "the newer lock is byte-for-byte untouched"
        );
        assert!(
            quarantine.exists(),
            "the quarantined lock is preserved, not consumed"
        );
    }

    #[test]
    fn restoring_a_lock_puts_the_quarantined_bytes_back() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RestoreFree");
        fs::create_dir_all(&root).unwrap();
        let path = root.join(LOCK_FILENAME);
        let quarantine = root.join(".nexora.lock.test-quarantine");
        fs::write(&quarantine, b"the original owner").unwrap();

        restore_lock(&quarantine, &path).expect("a free name accepts the original lock");
        assert_eq!(fs::read(&path).unwrap(), b"the original owner");
        assert!(!quarantine.exists(), "the set-aside name is cleaned up");
    }

    #[test]
    fn a_release_that_cannot_truncate_is_reported_and_retryable() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ReleaseError");
        let state = ProjectState::create(&root, "Release Error").unwrap();

        // A handle opened read-only cannot truncate, on Windows or POSIX.
        let read_only = fs::File::open(root.join(LOCK_FILENAME)).unwrap();
        *state._lock_file.lock().unwrap() = Some(read_only);

        let error = state
            .release_lock()
            .expect_err("a failed truncate is reported, not swallowed");
        assert!(
            error.to_string().contains("could not be released"),
            "{error}"
        );
        // The claim is kept, so a caller can correct the cause and retry.
        assert!(state._lock_file.lock().unwrap().is_some());
        assert!(state.lock_data.lock().unwrap().is_some());

        let written: LockData = serde_json::from_slice(&lock_bytes(&root)).unwrap();
        assert_eq!(written.pid, std::process::id());
    }

    /// Stage 24.8: the seam's gate is process-wide, so these tests serialise
    /// instead of racing each other's gate writes.
    static RELEASE_SEAM_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn seam_test_guard() -> std::sync::MutexGuard<'static, ()> {
        RELEASE_SEAM_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn seam_gate(on: bool) {
        RELEASE_SEAM_TEST_GATE.store(
            if on { SEAM_GATE_FORCE_ON } else { SEAM_GATE_FORCE_OFF },
            Ordering::Relaxed,
        );
    }

    fn arm_for_test(root: &Path, count: u32) -> u32 {
        seam_gate(true);
        arm_release_failure(root, count).expect("the test gate admits arming")
    }

    #[test]
    fn a_release_failure_is_injected_at_the_boundary_and_the_claim_survives() {
        let _serial = seam_test_guard();
        let dir = tempdir().unwrap();
        let root = dir.path().join("InjectedRelease");
        let state = ProjectState::create(&root, "Injected Release").unwrap();
        let before = lock_bytes(&root);
        assert!(!before.is_empty(), "the open project holds its lock");

        assert_eq!(arm_for_test(&root, 1), 1);
        let error = state
            .release_lock()
            .expect_err("the injected failure is reported, not swallowed");
        assert!(error.to_string().contains("could not be released"), "{error}");

        // Ownership is not discarded: handle and record are still here, and the
        // bytes on disk are still this session's claim.
        assert!(state._lock_file.lock().unwrap().is_some());
        assert!(state.lock_data.lock().unwrap().is_some());
        assert_eq!(lock_bytes(&root), before, "the record is untouched");
        assert_eq!(armed_release_failure_count(&root), 0, "consumed exactly once");

        // The existing retry contract: the next release succeeds.
        state
            .release_lock()
            .expect("a retry after the corrected cause succeeds");
        assert!(lock_bytes(&root).iter().all(|byte| byte.is_ascii_whitespace()));
        seam_gate(false);
    }

    #[test]
    fn injected_release_failures_are_scoped_to_one_project() {
        let _serial = seam_test_guard();
        let dir = tempdir().unwrap();
        let armed_root = dir.path().join("ScopedArmed");
        let other_root = dir.path().join("ScopedOther");
        let armed = ProjectState::create(&armed_root, "Scoped Armed").unwrap();
        let other = ProjectState::create(&other_root, "Scoped Other").unwrap();

        assert_eq!(arm_for_test(&armed_root, 2), 2);
        other.release_lock().expect("an unarmed project releases normally");
        assert!(lock_bytes(&other_root)
            .iter()
            .all(|byte| byte.is_ascii_whitespace()));
        assert_eq!(
            armed_release_failure_count(&armed_root),
            2,
            "another project's release consumed nothing"
        );

        armed.release_lock().expect_err("the armed project fails");
        assert_eq!(armed_release_failure_count(&armed_root), 1);
        armed.release_lock().expect_err("the second armed attempt fails");
        assert_eq!(armed_release_failure_count(&armed_root), 0);
        armed
            .release_lock()
            .expect("the next attempt is the production path");
        seam_gate(false);
    }

    #[test]
    fn an_armed_failure_never_fires_for_a_lock_this_session_does_not_own() {
        let _serial = seam_test_guard();
        let dir = tempdir().unwrap();
        let root = dir.path().join("ForeignLockArmed");
        let state = ProjectState::create(&root, "Foreign Lock Armed").unwrap();

        // Another session took the lock over while this one is open.
        let other = serde_json::to_vec(&LockData {
            pid: 4_294_967_294,
            acquired_at_ms: now_ms(),
            host: whoami::username(),
            machine: None,
            process_created: None,
        })
        .unwrap();
        fs::write(root.join(LOCK_FILENAME), &other).unwrap();
        assert_eq!(arm_for_test(&root, 2), 2);

        // The seam sits after the ownership proof, so it cannot fabricate a
        // release error for a lock this session does not own — and the foreign
        // record is neither truncated nor consumed against.
        state
            .release_lock()
            .expect("a foreign lock is left alone, not reported as a failure");
        assert_eq!(fs::read(root.join(LOCK_FILENAME)).unwrap(), other);
        assert_eq!(
            armed_release_failure_count(&root),
            2,
            "an unowned release consumed no armed failure"
        );
        seam_gate(false);
    }

    #[test]
    fn release_fault_injection_requires_the_fixture_gate_and_a_bounded_count() {
        let _serial = seam_test_guard();
        let dir = tempdir().unwrap();
        let root = dir.path().join("GateAndBound");

        // Force-disabled, so this is deterministic even when another test has
        // set the process-wide fixture override.
        seam_gate(false);
        let refused = arm_release_failure(&root, 1).expect_err("arming needs the fixture gate");
        assert!(refused.contains("NEXORA_E2E_FIXTURES=1"), "{refused}");

        seam_gate(true);
        assert!(arm_release_failure(&root, 0).is_err(), "0 is not a bounded arm");
        assert!(
            arm_release_failure(&root, MAX_ARMED_RELEASE_FAILURES + 1).is_err(),
            "the count is bounded"
        );
        assert_eq!(
            arm_release_failure(&root, MAX_ARMED_RELEASE_FAILURES),
            Ok(MAX_ARMED_RELEASE_FAILURES)
        );
        seam_gate(false);
    }

    #[test]
    fn a_release_is_unchanged_when_nothing_is_armed() {
        let _serial = seam_test_guard();
        let dir = tempdir().unwrap();
        let root = dir.path().join("UnarmedRelease");
        let state = ProjectState::create(&root, "Unarmed Release").unwrap();
        assert_eq!(armed_release_failure_count(&root), 0);
        state.release_lock().expect("the production release path runs");
        assert!(lock_bytes(&root).iter().all(|byte| byte.is_ascii_whitespace()));
    }

    #[test]
    fn a_repair_guard_holds_the_project_until_it_is_released() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RepairGuard");
        let created = ProjectState::create(&root, "Repair Guard").unwrap();
        drop(created);

        let mut guard = RepairLock::claim(&root, false, None).unwrap();
        let blocked = ProjectState::open(&root)
            .err()
            .expect("a repair holds the project");
        assert!(
            blocked.to_string().contains("lock"),
            "the refusal names the lock: {blocked}"
        );
        assert!(
            RepairLock::claim(&root, false, None).is_err(),
            "two repairs must not claim one project"
        );

        guard.release().unwrap();
        RepairLock::claim(&root, false, None).expect("the lock is free once the repair ends");
    }

    #[test]
    fn a_dropped_repair_guard_gives_the_lock_back() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RepairDrop");
        fs::create_dir_all(&root).unwrap();
        {
            let _guard = RepairLock::claim(&root, false, None).unwrap();
        }
        let again = RepairLock::claim(&root, false, None).expect("the guard released on drop");
        assert!(again.recovery().is_none());
    }

    #[test]
    fn a_repair_guard_performs_only_a_confirmed_takeover() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RepairTakeover");
        fs::create_dir_all(&root).unwrap();
        let claim = LockData {
            pid: 4242,
            acquired_at_ms: 1,
            host: "other-user".into(),
            machine: Some("other-machine".into()),
            process_created: Some(7),
        };
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&claim).unwrap(),
        )
        .unwrap();
        let expected = observe_lock(&root).confirmation(&root);

        let refused = RepairLock::claim(&root, false, None)
            .err()
            .expect("a repair never displaces a lock without force");
        assert!(refused.to_string().contains("lock"), "{refused}");
        assert!(
            RepairLock::claim(&root, true, Some("not-this-lock")).is_err(),
            "the confirmation must match the lock the diagnosis showed"
        );
        let guard = RepairLock::claim(&root, true, Some(&expected)).unwrap();
        let recovery = guard
            .recovery()
            .expect("the takeover is reported for the log");
        assert_eq!(recovery.previous_pid, Some(4242));
    }

    #[test]
    fn clearing_a_released_lock_never_deletes_a_claim_that_took_the_name() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ClearReleased");
        fs::create_dir_all(&root).unwrap();
        let path = root.join(LOCK_FILENAME);

        // No lock file at all: the name is already free.
        clear_released_lock(&root).expect("a missing lock file needs no clearing");
        assert!(!path.exists());

        // A released lock (empty bytes) is cleared so `create_new` can claim it.
        fs::write(&path, b"").unwrap();
        clear_released_lock(&root).expect("a released lock is clearable");
        assert!(!path.exists(), "the released file is gone");
        assert!(
            fs::read_dir(&root).unwrap().all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".nexora.lock.clear-")
            }),
            "no set-aside name is left behind"
        );

        // The race this helper exists for: the name holds another session's
        // lock although the caller observed it free. It must be put back
        // byte-for-byte and the clear must fail closed.
        let claim = LockData {
            pid: 4242,
            acquired_at_ms: 1,
            host: "other-user".into(),
            machine: Some("other-machine".into()),
            process_created: Some(7),
        };
        let bytes = serde_json::to_vec(&claim).unwrap();
        fs::write(&path, &bytes).unwrap();
        let refused = clear_released_lock(&root).expect_err("a claim is never deleted");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "the claimed lock is back, byte-identical"
        );
    }

// engine: free reason=lock helper child invoked with NEXORA_LOCK_HELPER conditional=NEXORA_LOCK_HELPER
    #[test]
    fn corrupt_lock_is_not_taken_over_automatically() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("CorruptLockProject");
        let project = ProjectState::create(&root, "Corrupt Lock").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();

        // Unparseable content proves nothing about the holder: it is never
        // taken over without a user-approved, identity-bound takeover.
        fs::write(root.join(LOCK_FILENAME), b"{definitely not json").unwrap();
        let before = lock_bytes(&root);

        let refused = ProjectState::open(&root).expect_err("corrupt content must fail closed");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&root), before, "the lock must not be touched");

        let diagnosis = diagnose(&root);
        let lock = diagnosis.lock.expect("a corrupt lock must be reported");
        assert_eq!(lock.state, "corrupt");
        assert!(lock.blocking && lock.corrupt);
        assert_eq!(lock.confirmation.len(), 32);
        assert!(diagnosis.recoveries.contains(&"force_unlock".to_string()));

        // A confirmation that does not match this lock changes nothing.
        let wrong = forced_open(&root, &"0".repeat(32)).expect_err("wrong confirmation");
        assert!(matches!(&wrong, ProjectError::Lock(_)), "{wrong:?}");
        assert_eq!(lock_bytes(&root), before);
        assert!(!root.join(RECOVERY_DIR).exists(), "no record for a refused takeover");

        let recovered = forced_open(&root, &lock.confirmation).expect("confirmed takeover");
        assert_eq!(recovered.manifest.project_id, project_id);
        let event = recovered.last_recovery().expect("the takeover is recorded");
        assert_eq!(event.lock_state, "corrupt");
        assert_eq!(event.previous_pid, None);
        assert!(event.intent.exists());
        assert!(event.audit_dir.starts_with(recovered.root()));
        let result = fs::read_to_string(event.result.expect("a result record exists")).unwrap();
        assert!(result.contains("displaced_lock_sha256"), "{result}");
        assert!(
            result.contains("definitely not json"),
            "the displaced content is preserved in the record: {result}"
        );
        assert!(!result.contains("token"), "{result}");
        recovered.close().unwrap();
    }

    #[test]
    fn a_lock_from_another_host_is_unverifiable_not_stale() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ForeignHost");
        let project = ProjectState::create(&root, "Foreign").unwrap();
        project.close().unwrap();

        // A dead PID alone cannot make a remote owner's lock safe to displace.
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: 4_294_967_294,
                acquired_at_ms: 7,
                host: "another-workstation".into(),
                machine: None,
                process_created: None,
            })
            .unwrap(),
        )
        .unwrap();
        let before = lock_bytes(&root);

        let refused = ProjectState::open(&root).expect_err("foreign locks fail closed");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&root), before);

        let diagnosis = diagnose(&root);
        assert_eq!(diagnosis.lock_state, "unverifiable");
        let lock = diagnosis.lock.expect("an unverifiable lock is reported");
        assert!(lock.blocking);
        assert!(diagnosis.recoveries.contains(&"force_unlock".to_string()));

        let recovered = forced_open(&root, &lock.confirmation).expect("confirmed takeover");
        assert_eq!(recovered.last_recovery().unwrap().lock_state, "unverifiable");
        recovered.close().unwrap();
    }

    #[test]
    fn a_lock_from_another_machine_is_unverifiable_not_stale() {
        // `host` holds the OS user name, so the same account opening the same
        // (shared) project on another machine must be recognised by machine.
        // Otherwise this machine's PID table decides, and a live remote
        // session's lock reads as stale and is displaced with no record.
        let dir = tempdir().unwrap();
        let root = dir.path().join("ForeignMachine");
        let project = ProjectState::create(&root, "Foreign machine").unwrap();
        project.close().unwrap();

        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: 4_294_967_294,
                acquired_at_ms: 9,
                host: whoami::username(),
                machine: Some("another-machine".into()),
                process_created: None,
            })
            .unwrap(),
        )
        .unwrap();
        let before = lock_bytes(&root);

        let refused = ProjectState::open(&root).expect_err("a foreign machine fails closed");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&root), before, "the lock must not be touched");

        let diagnosis = diagnose(&root);
        assert_eq!(diagnosis.lock_state, "unverifiable");
        assert!(diagnosis.lock.expect("reported").blocking);
        assert!(diagnosis.recoveries.contains(&"force_unlock".to_string()));

        // The same record without the machine field — a lock written before it
        // existed — is still classified from this machine's PID table, i.e. the
        // pre-fix behaviour for such a lock. That residual case is documented.
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: 4_294_967_294,
                acquired_at_ms: 9,
                host: whoami::username(),
                machine: None,
                process_created: None,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(diagnose(&root).lock_state, "stale");
    }

    #[test]
    fn a_lock_without_identity_fields_is_corrupt_not_recovered() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("MissingIdentity");
        let project = ProjectState::create(&root, "Missing").unwrap();
        project.close().unwrap();

        fs::write(root.join(LOCK_FILENAME), br#"{"host":"h","acquired_at_ms":1}"#).unwrap();
        let before = lock_bytes(&root);
        let refused = ProjectState::open(&root).expect_err("missing identity fails closed");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&root), before, "nothing may be displaced");
        assert_eq!(diagnose(&root).lock.unwrap().state, "corrupt");
    }

    #[test]
    fn an_unreadable_lock_blocks_and_is_never_offered_as_recoverable() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Unreadable");
        let project = ProjectState::create(&root, "Unreadable").unwrap();
        project.close().unwrap();

        // A directory where the lock file belongs: the content cannot be read,
        // so it cannot be verified, recorded or safely displaced.
        fs::remove_file(root.join(LOCK_FILENAME)).unwrap();
        fs::create_dir(root.join(LOCK_FILENAME)).unwrap();

        let diagnosis = diagnose(&root);
        assert_eq!(diagnosis.lock_state, "unavailable");
        assert!(
            !diagnosis.recoveries.contains(&"force_unlock".to_string()),
            "what cannot be read cannot be safely taken over"
        );
        let refused = ProjectState::open(&root).expect_err("unreadable lock fails closed");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert!(root.join(LOCK_FILENAME).is_dir(), "the lock path was not deleted");
    }

    #[test]
    fn confirmation_does_not_transfer_to_a_changed_lock() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ChangedLock");
        let project = ProjectState::create(&root, "Changed").unwrap();
        project.close().unwrap();

        // An unreadable owner record is the operator-recovery case: the digest
        // binds the takeover to these exact bytes.
        fs::write(root.join(LOCK_FILENAME), b"corrupt-first-record").unwrap();
        let confirmation = diagnose(&root).lock.unwrap().confirmation;

        // The bytes changed underneath the confirmation.
        fs::write(root.join(LOCK_FILENAME), b"corrupt-second-record").unwrap();
        let before = lock_bytes(&root);

        let refused = forced_open(&root, &confirmation).expect_err("stale confirmation");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&root), before, "the newer lock must survive");
    }

    #[test]
    fn confirmation_is_bound_to_its_own_project() {
        let dir = tempdir().unwrap();
        let first_root = dir.path().join("First");
        let second_root = dir.path().join("Second");
        let first = ProjectState::create(&first_root, "First").unwrap();
        first.close().unwrap();
        let second = ProjectState::create(&second_root, "Second").unwrap();
        second.close().unwrap();

        // Both locks are unreadable owner records: the state an operator may
        // confirm a takeover for. Their digests must still not be
        // interchangeable.
        fs::write(first_root.join(LOCK_FILENAME), b"corrupt-first-project").unwrap();
        fs::write(second_root.join(LOCK_FILENAME), b"corrupt-second-project").unwrap();

        let confirmation = diagnose(&first_root).lock.unwrap().confirmation;
        let before = lock_bytes(&second_root);
        let refused = forced_open(&second_root, &confirmation).expect_err("another lock's id");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&second_root), before);
        assert_eq!(
            first_root.join(LOCK_FILENAME).exists() && lock_bytes(&first_root).len() > 0,
            true,
            "the first project's lock is untouched"
        );
    }

    #[test]
    fn a_takeover_whose_intent_record_fails_changes_nothing() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("IntentFailure");
        let project = ProjectState::create(&root, "Intent Failure").unwrap();
        project.close().unwrap();
        fs::write(root.join(LOCK_FILENAME), b"corrupt-intent-probe").unwrap();
        let confirmation = diagnose(&root).lock.unwrap().confirmation;
        let before = lock_bytes(&root);

        let _guard = FailPhase::arm("intent");
        let refused = forced_open(&root, &confirmation).expect_err("no durable intent");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(
            lock_bytes(&root),
            before,
            "nothing may be mutated before the intent record exists"
        );
        assert_eq!(audit_records(&root, ".result.json").len(), 0);
    }

    #[test]
    fn a_takeover_without_an_audit_store_is_refused() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("NoAudit");
        let project = ProjectState::create(&root, "No Audit").unwrap();
        project.close().unwrap();
        fs::write(root.join(LOCK_FILENAME), b"corrupt-audit-probe").unwrap();
        let confirmation = diagnose(&root).lock.unwrap().confirmation;
        // A file where the audit directory must be.
        fs::write(root.join(RECOVERY_DIR), b"not a directory").unwrap();
        let before = lock_bytes(&root);

        let refused = forced_open(&root, &confirmation).expect_err("no durable intent");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(lock_bytes(&root), before, "fails closed before any mutation");
    }

    #[test]
    fn a_takeover_whose_result_record_fails_restores_the_lock() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ResultFailure");
        let project = ProjectState::create(&root, "Result Failure").unwrap();
        project.close().unwrap();
        fs::write(root.join(LOCK_FILENAME), b"corrupt-result-probe").unwrap();
        let confirmation = diagnose(&root).lock.unwrap().confirmation;
        let before = lock_bytes(&root);

        let _guard = FailPhase::arm("result");
        let refused = forced_open(&root, &confirmation).expect_err("no result record");
        assert!(matches!(&refused, ProjectError::Lock(_)), "{refused:?}");
        assert_eq!(
            lock_bytes(&root),
            before,
            "a failed result record must put the original lock back"
        );
        assert_eq!(audit_records(&root, ".intent.json").len(), 1);
        assert_eq!(audit_records(&root, ".result.json").len(), 0);
    }

    #[test]
    fn a_replacement_lock_is_never_deleted_by_a_finishing_recovery() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ReplacementLock");
        fs::create_dir_all(&root).unwrap();
        let path = root.join(LOCK_FILENAME);
        fs::write(&path, br#"{"pid":1,"acquired_at_ms":1,"host":"h"}"#).unwrap();
        let observation = observe_lock(&root);
        let displaced = displace_lock(&root, &observation, ".nexora.lock.recovery-test").unwrap();

        // A new session claims the freed name while the recovery finishes.
        let replacement = br#"{"pid":2,"acquired_at_ms":2,"host":"h"}"#;
        fs::write(&path, replacement).unwrap();
        assert!(restore_lock(&displaced.quarantine, &path).is_err());
        assert_eq!(fs::read(&path).unwrap(), replacement, "never overwritten");
        assert!(displaced.quarantine.exists(), "the displaced lock is preserved");
    }

    #[test]
    fn a_lock_that_changes_before_the_rename_is_put_back() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RacedLock");
        fs::create_dir_all(&root).unwrap();
        let path = root.join(LOCK_FILENAME);
        fs::write(&path, br#"{"pid":1,"acquired_at_ms":1,"host":"h"}"#).unwrap();
        let observation = observe_lock(&root);

        let newer = br#"{"pid":2,"acquired_at_ms":2,"host":"h"}"#;
        fs::write(&path, newer).unwrap();
        let outcome = displace_lock(&root, &observation, ".nexora.lock.recovery-raced");
        assert!(outcome.is_err(), "a changed lock must not be displaced");
        assert_eq!(fs::read(&path).unwrap(), newer, "the newer lock is back in place");
    }

    #[test]
    fn releasing_lets_the_next_open_skip_the_takeover_panel() {
        // The app now releases the lock when a project is closed or retired.
        // Without that, the session's own live lock made the next open (even of
        // the same project) demand an identity-bound takeover.
        let dir = tempdir().unwrap();
        let root = dir.path().join("ReleaseThenOpen");
        let project = ProjectState::create(&root, "Release Then Open").unwrap();
        assert!(!lock_bytes(&root).is_empty(), "an open project holds its lock");
        project.release_lock().unwrap();
        assert!(
            lock_bytes(&root).iter().all(|byte| byte.is_ascii_whitespace()),
            "release leaves the lock free, not held"
        );

        let reopened = ProjectState::open(&root).expect("a released lock needs no takeover");
        assert!(reopened.last_recovery().is_none(), "no takeover was needed");
        reopened.release_lock().unwrap();
    }

    #[test]
    fn release_never_truncates_a_lock_it_does_not_own() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ReleaseGuard");
        let project = ProjectState::create(&root, "Release Guard").unwrap();

        // Another session takes the lock over while this one is open.
        let other = serde_json::to_vec(&LockData {
            pid: 4_294_967_294,
            acquired_at_ms: now_ms(),
            host: whoami::username(),
            machine: None,
            process_created: None,
        })
        .unwrap();
        fs::write(root.join(LOCK_FILENAME), &other).unwrap();

        project.release_lock().unwrap();
        assert_eq!(
            fs::read(root.join(LOCK_FILENAME)).unwrap(),
            other,
            "a lock we do not own survives our release"
        );
    }

    #[test]
    fn a_displaced_session_cannot_recover_expire_or_claim() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Displaced");
        let project = ProjectState::create(&root, "Displaced").unwrap();

        // Work that belongs to this session: one running job, one held
        // reservation, and the event that says the job started.
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES ('running-job','image.generate','running','{}',1,1,1,1)",
                    [],
                )?;
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,reserved_at_ms) VALUES ('held-job','image.generate','queued','{}',1,2,2,1,12345)",
                    [],
                )?;
                db.execute(
                    "INSERT INTO job_events (job_id,event_type,from_status,to_status,attempt_count,created_at_ms) VALUES ('running-job','started','queued','running',1,1)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let snapshot = |project: &ProjectState| {
            project
                .with_db(|db| {
                    Ok((
                        db.query_row(
                            "SELECT status FROM jobs WHERE job_id='running-job'",
                            [],
                            |row| row.get::<_, String>(0),
                        )?,
                        db.query_row(
                            "SELECT status || '/' || reserved_at_ms FROM jobs WHERE job_id='held-job'",
                            [],
                            |row| row.get::<_, String>(0),
                        )?,
                        db.query_row("SELECT COUNT(*) FROM job_events", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    ))
                })
                .unwrap()
        };
        let before = snapshot(&project);

        // A second session took the lock: the same bytes a real takeover would
        // leave on disk.
        let other = serde_json::to_vec(&LockData {
            pid: std::process::id(),
            acquired_at_ms: now_ms() + 1,
            host: whoami::username(),
            machine: None,
            process_created: process_created(std::process::id()),
        })
        .unwrap();
        fs::write(root.join(LOCK_FILENAME), &other).unwrap();

        assert!(!project.owns_project_lock(), "the lock is no longer ours");
        assert!(matches!(
            crate::jobs::recover(&project),
            Err(crate::jobs::JobError::NotProjectOwner)
        ));
        assert!(matches!(
            crate::jobs::recover_expired(&project),
            Err(crate::jobs::JobError::NotProjectOwner)
        ));
        assert_eq!(
            crate::jobs::expire_stale_engine_reservations(&project),
            0,
            "a displaced session must not expire anything"
        );
        assert!(matches!(
            crate::jobs::claim_job(&project, "worker"),
            Ok(None)
        ));
        assert_eq!(
            snapshot(&project),
            before,
            "no row or event may change for work another session owns"
        );

        // And it must not truncate the new owner's lock.
        project.release_lock().unwrap();
        assert_eq!(fs::read(root.join(LOCK_FILENAME)).unwrap(), other);
    }

    #[test]
    fn concurrent_claims_leave_exactly_one_owner() {
        for _ in 0..8 {
            let dir = tempdir().unwrap();
            let root = dir.path().join("ClaimRace");
            fs::create_dir_all(&root).unwrap();
            // The state every reopen starts from: a released (empty) lock.
            fs::write(root.join(LOCK_FILENAME), b"").unwrap();

            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let root = root.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        LockClaim::new(&root).claim(false, None)
                    })
                })
                .collect();
            let results: Vec<_> = handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect();
            let winners: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
            assert_eq!(
                winners.len(),
                1,
                "exactly one claimant may believe it owns the project"
            );
            let (_file, data, _recovery) = winners.into_iter().next().unwrap();
            let on_disk: LockData = serde_json::from_slice(&lock_bytes(&root))
                .expect("the surviving lock is the winner's record");
            assert_eq!(on_disk, data, "the winner's record is what is on disk");
        }
    }

    #[test]
    #[cfg(windows)]
    fn a_foreign_live_process_is_not_taken_over_and_is_recovered_when_dead() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("ForeignLive");
        let project = ProjectState::create(&root, "Foreign Live").unwrap();
        project.close().unwrap();

        let mut child = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a foreign process");
        let pid = child.id();
        // Bounded wait (not a sleep as synchronization): the lock must carry
        // the owner's real creation time, so `classify_lock` can tell a live
        // owner from a recycled PID.
        let created = (0..100)
            .find_map(|_| {
                let created = process_created(pid);
                if created.is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                created
            })
            .expect("the foreign process must be observable");

        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid,
                acquired_at_ms: now_ms(),
                host: whoami::username(),
                machine: None,
                process_created: Some(created),
            })
            .unwrap(),
        )
        .unwrap();
        let before = lock_bytes(&root);

        let diagnosis = diagnose(&root);
        let lock = diagnosis.lock.as_ref().expect("a live owner is reported");
        assert_eq!(lock.state, "live");
        assert!(!diagnosis.recoveries.contains(&"force_unlock".to_string()));
        let forced = forced_open(&root, &lock.confirmation);
        assert!(
            matches!(&forced, Err(ProjectError::StaleLock(_))),
            "a foreign live owner must not be displaced: {forced:?}"
        );
        assert_eq!(lock_bytes(&root), before);
        assert!(ProjectState::open(&root).is_err());

        // The owner dies. The same lock is now provably stale and recovers
        // without any confirmation.
        let _ = child.kill();
        let _ = child.wait();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while ProjectState::process_is_alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            !ProjectState::process_is_alive(pid),
            "the test's owner process is gone"
        );
        let reopened = ProjectState::open(&root).expect("a dead owner is recovered");
        assert!(reopened.last_recovery().is_none());
        reopened.close().unwrap();
    }

    /// Spawn the test binary as a real second process for the cross-process
    /// tests. The child has its own empty `LIVE_RESERVATIONS` registry, which
    /// is exactly the situation the independent review exploited.
    #[cfg(windows)]
    fn run_lock_helper(mode: &str, root: &Path, digest: Option<&str>) -> std::process::Output {
        let mut command = std::process::Command::new(
            std::env::current_exe().expect("the test binary is addressable"),
        );
        command
            .args([
                "--exact",
                "project::tests::lock_cross_process_helper",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("NEXORA_LOCK_HELPER", mode)
            .env("NEXORA_LOCK_ROOT", root);
        if let Some(digest) = digest {
            command.env("NEXORA_LOCK_DIGEST", digest);
        }
        command.output().expect("spawn the second process")
    }

    /// The second process. It is a no-op unless the driver sets
    /// `NEXORA_LOCK_HELPER`, so it costs nothing in an ordinary test run.
// engine: free reason=lock helper child process re-entry point conditional=NEXORA_LOCK_HELPER
    #[test]
    fn lock_cross_process_helper() {
        let Ok(mode) = std::env::var("NEXORA_LOCK_HELPER") else {
            return;
        };
        let root = PathBuf::from(
            std::env::var("NEXORA_LOCK_ROOT").expect("the driver passes the project root"),
        );
        match mode.as_str() {
            "probe" => {
                // The owner is alive. A normal open, a forced open carrying the
                // exact digest the owner's diagnosis printed, and the diagnosis
                // itself must all refuse to present a takeover.
                assert!(matches!(
                    ProjectState::open(&root),
                    Err(ProjectError::StaleLock(_))
                ));
                let digest = std::env::var("NEXORA_LOCK_DIGEST").expect("a digest is passed");
                let forced = ProjectState::open_scoped_with(
                    &root,
                    None,
                    OpenOptions {
                        force_unlock: true,
                        force_unlock_confirmation: Some(digest),
                        ..Default::default()
                    },
                );
                assert!(
                    matches!(forced, Err(ProjectError::StaleLock(_))),
                    "a live owner was displaced by force: {forced:?}"
                );
                assert!(!diagnose(&root)
                    .recoveries
                    .contains(&"force_unlock".to_string()));
                println!("PROBE=refused");
            }
            "recover" => {
                // The owner released the project: this process may now open it
                // and recover only the work that is genuinely abandoned.
                let project = ProjectState::open(&root).expect("a released project opens");
                let retired = crate::jobs::recover(&project).unwrap();
                println!("RECOVER={retired}");
                project.close().unwrap();
            }
            other => panic!("unknown helper mode {other}"),
        }
    }

    #[test]
    #[cfg(windows)]
    fn a_second_process_cannot_open_or_recover_a_live_session() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("CrossProcess");
        let project = ProjectState::create(&root, "Cross Process").unwrap();

        // Work that belongs to this live session.
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES ('running-job','image.generate','running','{}',1,1,1,1)",
                    [],
                )?;
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,reserved_at_ms) VALUES ('held-job','image.generate','queued','{}',1,2,2,1,12345)",
                    [],
                )?;
                db.execute(
                    "INSERT INTO job_events (job_id,event_type,from_status,to_status,attempt_count,created_at_ms) VALUES ('running-job','started','queued','running',1,1)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let snapshot = |project: &ProjectState| {
            project
                .with_db(|db| {
                    Ok((
                        db.query_row(
                            "SELECT status FROM jobs WHERE job_id='running-job'",
                            [],
                            |row| row.get::<_, String>(0),
                        )?,
                        db.query_row(
                            "SELECT status || '/' || reserved_at_ms FROM jobs WHERE job_id='held-job'",
                            [],
                            |row| row.get::<_, String>(0),
                        )?,
                        db.query_row("SELECT COUNT(*) FROM job_events", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    ))
                })
                .unwrap()
        };
        let before = snapshot(&project);
        let digest = diagnose(&root)
            .lock
            .expect("the live owner is reported")
            .confirmation;

        // The second process is alive and has no reservation in its registry;
        // it must still be unable to take the project or touch this work.
        let probe = run_lock_helper("probe", &root, Some(&digest));
        assert!(
            probe.status.success(),
            "the second process must only be refused, not crash: {}",
            String::from_utf8_lossy(&probe.stdout)
        );
        assert!(
            String::from_utf8_lossy(&probe.stdout).contains("PROBE=refused"),
            "{}",
            String::from_utf8_lossy(&probe.stdout)
        );
        assert_eq!(snapshot(&project), before, "the owner's work is untouched");
        assert!(project.owns_project_lock());

        // Once the owner closes, the same second process opens the project and
        // recovers genuinely abandoned work.
        project.close().unwrap();
        let recover = run_lock_helper("recover", &root, None);
        assert!(
            recover.status.success(),
            "the released project must open: {}{}",
            String::from_utf8_lossy(&recover.stdout),
            String::from_utf8_lossy(&recover.stderr)
        );
        assert!(
            String::from_utf8_lossy(&recover.stdout).contains("RECOVER="),
            "{}",
            String::from_utf8_lossy(&recover.stdout)
        );
    }

    #[test]
    fn a_takeover_can_be_retried_after_an_interruption() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Retry");
        let project = ProjectState::create(&root, "Retry").unwrap();
        project.close().unwrap();
        fs::write(root.join(LOCK_FILENAME), b"corrupt-retry-probe").unwrap();

        // An earlier attempt recorded its intent and died before moving the lock.
        fs::create_dir_all(root.join(RECOVERY_DIR)).unwrap();
        fs::write(
            root.join(RECOVERY_DIR)
                .join("recovery-20260101T000000Z-interrupted.intent.json"),
            b"{}",
        )
        .unwrap();

        let confirmation = diagnose(&root).lock.unwrap().confirmation;
        let state = forced_open(&root, &confirmation).expect("a retry must succeed");
        assert!(state.last_recovery().is_some());
        assert_eq!(audit_records(&root, ".intent.json").len(), 2);
        state.release_lock().unwrap();
    }

    #[test]
    fn concurrent_takeovers_never_leave_an_invalid_lock() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Concurrent");
        let project = ProjectState::create(&root, "Concurrent").unwrap();
        project.close().unwrap();
        fs::write(root.join(LOCK_FILENAME), b"corrupt-race-probe").unwrap();
        let confirmation = diagnose(&root).lock.unwrap().confirmation;

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let root = root.clone();
                let confirmation = confirmation.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    forced_open(&root, &confirmation)
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();
        for result in &results {
            if let Err(error) = result {
                assert!(matches!(error, ProjectError::Lock(_)), "{error:?}");
            }
        }
        assert!(results.iter().any(|result| result.is_ok()));
        for result in results {
            if let Ok(state) = result {
                state.release_lock().unwrap();
            }
        }
        let raw = fs::read(root.join(LOCK_FILENAME)).unwrap();
        if !raw.iter().all(|byte| byte.is_ascii_whitespace()) {
            serde_json::from_slice::<LockData>(&raw).expect("a leftover lock must be valid");
        }
    }

    #[test]
    #[cfg(windows)]
    fn a_recycled_pid_is_stale_and_recovers_without_a_confirmation() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("RecycledPid");
        let project = ProjectState::create(&root, "Recycled").unwrap();
        project.close().unwrap();

        let created = process_created(std::process::id()).expect("own creation time");
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: std::process::id(),
                acquired_at_ms: 1,
                host: whoami::username(),
                machine: None,
                // Alive PID, different process: the holder is gone.
                process_created: Some(created + 1),
            })
            .unwrap(),
        )
        .unwrap();

        assert_eq!(diagnose(&root).lock.unwrap().state, "stale");
        let reopened = ProjectState::open(&root).expect("stale locks still recover");
        assert!(reopened.last_recovery().is_none(), "no takeover was recorded");
        reopened.close().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn a_new_lock_records_the_owner_creation_time() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("CreationTime");
        let project = ProjectState::create(&root, "Creation").unwrap();
        let lock: LockData = serde_json::from_slice(&lock_bytes(&root)).unwrap();
        assert_eq!(lock.pid, std::process::id());
        assert_eq!(lock.process_created, process_created(std::process::id()));
        project.release_lock().unwrap();
    }

    #[test]
    fn a_missing_or_non_directory_root_is_never_reported_free() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("NoSuchProject");
        let diagnosis = diagnose(&missing);
        assert!(!diagnosis.root_exists);
        assert_eq!(diagnosis.lock_state, "unavailable");
        assert!(diagnosis.lock.is_none());
        assert!(diagnosis.recoveries.is_empty());

        let file = dir.path().join("a-file");
        fs::write(&file, b"x").unwrap();
        let diagnosis = diagnose(&file);
        assert!(!diagnosis.root_exists);
        assert_eq!(diagnosis.lock_state, "unavailable");
    }

    #[test]
    fn a_live_owner_is_never_taken_over_with_or_without_force() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("LiveLockProject");
        let project = ProjectState::create(&root, "Live Lock").unwrap();
        project.close().unwrap();

        // A lock held by a live process (here: this test process itself).
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: std::process::id(),
                acquired_at_ms: now_ms(),
                host: whoami::username(),
                machine: None,
                process_created: process_created(std::process::id()),
            })
            .unwrap(),
        )
        .unwrap();
        let before = lock_bytes(&root);

        // Ordinary open must refuse: the holder is alive.
        let refused = ProjectState::open(&root).unwrap_err();
        assert!(
            matches!(&refused, ProjectError::StaleLock(_)),
            "expected a locked refusal, got: {refused:?}"
        );
        assert!(
            refused.to_string().contains("live owner cannot be taken over"),
            "the refusal must say why: {refused}"
        );

        // The diagnosis reports the live owner as blocking and offers no
        // takeover action for it — the confirmation is still printed for the
        // backend's identity check, but it authorizes nothing.
        let diagnosis = diagnose(&root);
        let lock = diagnosis.lock.as_ref().expect("held lock is reported");
        assert!(lock.blocking);
        assert_eq!(lock.state, "live");
        assert_eq!(lock.confirmation.len(), 32);
        assert!(
            !diagnosis.recoveries.contains(&"force_unlock".to_string()),
            "a live owner must never be presented as recoverable"
        );

        // Force without the digest is refused.
        let unconfirmed = ProjectState::open_scoped_with(
            &root,
            None,
            OpenOptions {
                force_unlock: true,
                ..Default::default()
            },
        );
        assert!(matches!(&unconfirmed, Err(ProjectError::StaleLock(_))));

        // The digest without force is not an authorization either: the
        // confirmation identifies a lock, it never stands in for the flag
        // (and neither of them says the owner is gone).
        let digest_without_force = ProjectState::open_scoped_with(
            &root,
            None,
            OpenOptions {
                force_unlock: false,
                force_unlock_confirmation: Some(lock.confirmation.clone()),
                ..Default::default()
            },
        );
        assert!(matches!(
            &digest_without_force,
            Err(ProjectError::StaleLock(_))
        ));

        // Force WITH the exact digest the diagnosis printed is refused too:
        // the digest proves which lock is meant, never that its owner died.
        let forced = forced_open(&root, &lock.confirmation);
        assert!(
            matches!(&forced, Err(ProjectError::StaleLock(_))),
            "a live owner must not be displaced: {forced:?}"
        );
        assert_eq!(lock_bytes(&root), before, "the live lock is untouched");
        assert!(
            audit_records(&root, ".intent.json").is_empty(),
            "a refused takeover must not write a recovery record"
        );

        // A live session releases its own lock; then the same open succeeds
        // with no takeover at all.
        fs::write(root.join(LOCK_FILENAME), b"").unwrap();
        let reopened = ProjectState::open(&root).expect("a released lock opens normally");
        assert!(reopened.last_recovery().is_none());
        reopened.close().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn stale_lock_from_dead_process_is_recovered() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("StaleLockProject");
        let project = ProjectState::create(&root, "Stale Lock").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();

        // A PID far outside the valid range cannot be a live holder: the
        // lock left behind by a force-killed instance must not brick the open.
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: 4_294_967_294,
                acquired_at_ms: now_ms(),
                host: whoami::username(),
                machine: None,
                process_created: None,
            })
            .unwrap(),
        )
        .unwrap();

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn manifests_without_the_self_edit_flag_stay_opted_in() {
        // Manifests written before the flag existed must deserialize with
        // self-editing allowed (the flag is an opt-OUT), and false round-trips.
        let json = r#"{"schemaVersion":1,"projectId":"p1","name":"N","createdAtMs":1,"formatVersion":"1","engineScope":null}"#;
        let manifest: ProjectManifest = serde_json::from_str(json).unwrap();
        assert!(
            manifest.auto_self_edit,
            "legacy manifest must stay opted in"
        );
        let mut opted_out = manifest;
        opted_out.auto_self_edit = false;
        let round: ProjectManifest =
            serde_json::from_str(&serde_json::to_string(&opted_out).unwrap()).unwrap();
        assert!(!round.auto_self_edit);
    }

    #[test]
    fn missing_database_refuses_open_and_reset_database_recovers() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("MissingDbProject");
        let project = ProjectState::create(&root, "Missing DB").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();
        fs::remove_file(root.join(DATABASE_FILENAME)).unwrap();

        // A missing database is never silently replaced on open.
        let refused = ProjectState::open(&root).unwrap_err();
        assert!(
            matches!(refused, ProjectError::MissingDatabase(_)),
            "expected MissingDatabase, got: {refused:?}"
        );

        let diagnosis = diagnose(&root);
        assert!(diagnosis.manifest_ok);
        assert!(!diagnosis.database_present);
        assert!(diagnosis.recoveries.contains(&"reset_database".to_string()));

        reset_database(&root).unwrap();
        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn restore_manifest_keeps_project_id_and_asset_rows_linked() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("LostManifestProject");
        let project = ProjectState::create(&root, "Lost Manifest").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();
        insert_asset_row(&root, &project_id, "asset-1");

        // Manifest lost (e.g. crashed mid-write). The database still records
        // the project id the asset rows use.
        fs::remove_file(root.join(MANIFEST_FILENAME)).unwrap();

        let diagnosis = diagnose(&root);
        assert!(!diagnosis.manifest_present);
        assert!(diagnosis.database_ok);
        assert_eq!(
            diagnosis.recoverable_project_id.as_deref(),
            Some(project_id.as_str())
        );
        assert!(
            diagnosis
                .recoveries
                .contains(&"restore_manifest".to_string())
        );

        let restored = restore_manifest(&root).unwrap();
        assert_eq!(restored.project_id, project_id);

        let reopened = ProjectState::open(&root).unwrap();
        let linked: i64 = reopened
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE project_id=?1",
                    [&project_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(linked, 1, "restored manifest must keep asset rows linked");
        reopened.close().unwrap();
    }

    #[test]
    fn restore_manifest_salvages_name_from_broken_manifest() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("SalvageProject");
        let project = ProjectState::create(&root, "Original Name").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();
        insert_asset_row(&root, &project_id, "asset-1");

        // Broken but partially readable manifest: the name must survive.
        fs::write(root.join(MANIFEST_FILENAME), br#"{"name":"Salvaged Name"}"#).unwrap();
        let restored = restore_manifest(&root).unwrap();
        assert_eq!(restored.name, "Salvaged Name");
        assert_eq!(restored.project_id, project_id, "id comes from the db");
    }

    #[test]
    fn reset_database_archives_broken_database_aside() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("BrokenDbProject");
        let project = ProjectState::create(&root, "Broken DB").unwrap();
        project.close().unwrap();

        // Database corrupted on disk.
        fs::write(
            root.join(DATABASE_FILENAME),
            b"this is not a sqlite database",
        )
        .unwrap();

        let diagnosis = diagnose(&root);
        assert!(diagnosis.manifest_ok);
        assert!(!diagnosis.database_ok);
        assert!(diagnosis.recoveries.contains(&"reset_database".to_string()));

        reset_database(&root).unwrap();

        // The damaged file was archived, not destroyed.
        let archived = fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().contains(".broken-"));
        assert!(archived, "broken database must be archived aside");

        // And the project opens again on a fresh database.
        let reopened = ProjectState::open(&root).unwrap();
        let version: u32 = reopened
            .with_db(|db| {
                db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                    row.get(0)
                })
            })
            .unwrap();
        assert!(version >= 16);
        reopened.close().unwrap();
    }

    #[test]
    fn diagnose_reports_lock_state_and_plain_folders_offer_no_recovery() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("DiagnoseProject");
        let project = ProjectState::create(&root, "Diagnose").unwrap();
        project.close().unwrap();

        // Healthy project: nothing to repair.
        let healthy = diagnose(&root);
        assert!(healthy.manifest_ok && healthy.database_ok);
        assert!(healthy.lock.is_none(), "released locks are not holders");
        assert!(healthy.recoveries.is_empty());

        // Corrupt content cannot prove a holder is gone: it is a blocking lock
        // that only a confirmed takeover can displace.
        fs::write(root.join(LOCK_FILENAME), b"garbage").unwrap();
        let corrupt = diagnose(&root);
        let lock = corrupt
            .lock
            .as_ref()
            .expect("corrupt lock must be reported");
        assert!(lock.corrupt);
        assert!(lock.blocking);
        assert_eq!(lock.state, "corrupt");
        assert_eq!(lock.confirmation.len(), 32);
        assert!(corrupt.recoveries.contains(&"force_unlock".to_string()));

        // A lock held by a live process (this one) blocks an ordinary open.
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: std::process::id(),
                acquired_at_ms: now_ms(),
                host: whoami::username(),
                machine: None,
                process_created: process_created(std::process::id()),
            })
            .unwrap(),
        )
        .unwrap();
        let locked = diagnose(&root);
        let lock = locked.lock.as_ref().expect("held lock must be reported");
        assert!(lock.blocking);
        assert_eq!(lock.pid, Some(std::process::id()));
        assert!(
            !locked.recoveries.contains(&"force_unlock".to_string()),
            "a live owner is a blocking state, not a recoverable one"
        );

        // A plain folder is not a broken project: no repair is offered (the
        // UI falls back to "initialize in place" instead).
        let plain = dir.path().join("PlainFolder");
        fs::create_dir_all(&plain).unwrap();
        let plain_diagnosis = diagnose(&plain);
        assert!(!plain_diagnosis.manifest_present);
        assert!(!plain_diagnosis.database_present);
        assert!(plain_diagnosis.recoveries.is_empty());
    }

    // ---- migration 022: per-job configuration evidence ----

    fn schema_version_on_disk(root: &Path) -> u32 {
        rusqlite::Connection::open(root.join(DATABASE_FILENAME))
            .unwrap()
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn table_on_disk(root: &Path, name: &str) -> bool {
        rusqlite::Connection::open(root.join(DATABASE_FILENAME))
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [name],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            == 1
    }

    fn insert_completed_image_job(root: &Path, job_id: &str) {
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute(
            "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,completed_at_ms,progress,max_attempts,attempt_count) VALUES (?1,'image.generate','completed','{\"providerId\":\"local.a1111\"}',1,10,20,20,100,1,1)",
            [job_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO job_events (job_id,event_type,from_status,to_status,message,attempt_count,created_at_ms) VALUES (?1,'completed','running','completed',NULL,1,20)",
            [job_id],
        )
        .unwrap();
    }

    #[test]
    fn fresh_database_reaches_migration_25_and_stays_there() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("FreshMigration");
        let project = ProjectState::create(&root, "Fresh").unwrap();
        assert_eq!(schema_version_on_disk(&root), 44);
        assert!(table_on_disk(&root, "job_configurations"));
        assert!(table_on_disk(&root, "job_resource_admissions"));
        assert!(table_on_disk(&root, "routing_decisions"));
        project.close().unwrap();

        // Reopening an already-migrated database is a no-op, not a duplicate
        // schema_version row.
        let reopened = ProjectState::open(&root).unwrap();
        let rows: i64 = reopened
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM schema_version WHERE version=25",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(rows, 1);
        reopened.close().unwrap();
    }

    #[test]
    fn migration_022_upgrades_v021_and_legacy_jobs_prove_nothing() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V021Migration");
        let project = ProjectState::create(&root, "V021").unwrap();
        insert_completed_image_job(&root, "legacy-job");
        project.close().unwrap();

        // Downgrade past the configuration evidence: version 21 and neither
        // later table.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE job_configurations; DROP TABLE job_resource_admissions; DROP TABLE routing_decisions; DELETE FROM schema_version WHERE version>=22;",
            )
            .unwrap();
        }
        assert_eq!(schema_version_on_disk(&root), 21);
        assert!(!table_on_disk(&root, "job_configurations"));

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 44);
        assert!(table_on_disk(&root, "job_configurations"));
        assert!(table_on_disk(&root, "job_resource_admissions"));
        // Populated history survives the upgrade untouched.
        let (jobs, events, evidence_rows): (i64, i64, i64) = reopened
            .with_db(|db| {
                Ok((
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_events", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_configurations", [], |row| {
                        row.get(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!((jobs, events, evidence_rows), (1, 1, 0));
        // The completed legacy job has no recorded configuration, so it cannot
        // establish `Tested` for anything.
        let evidence =
            crate::jobs::successful_job_evidence(&reopened, &["image.generate"]).unwrap();
        assert!(evidence.is_empty());
        reopened.close().unwrap();
    }

    #[test]
    fn migration_022_failure_rolls_back_and_recovers() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("FailedMigration");
        let project = ProjectState::create(&root, "Failed").unwrap();
        insert_completed_image_job(&root, "kept-job");
        project.close().unwrap();

        // A conflicting artifact from an interrupted/manual migration: the
        // CREATE TABLE IF NOT EXISTS is skipped, the index cannot be created.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE job_configurations; DROP TABLE job_resource_admissions; DROP TABLE routing_decisions; DELETE FROM schema_version WHERE version>=22; CREATE TABLE job_configurations (job_id TEXT PRIMARY KEY);",
            )
            .unwrap();
        }

        let failed = ProjectState::open(&root);
        assert!(
            failed.is_err(),
            "a broken migration must not report success"
        );
        // The batch is one transaction: nothing half-applied, version stayed 21.
        assert_eq!(schema_version_on_disk(&root), 21);
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            let version_rows: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM schema_version WHERE version=22",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(version_rows, 0);
        }

        // Recovery is the documented one: remove the conflicting artifact and
        // reopen. History is still intact.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch("DROP TABLE job_configurations;").unwrap();
        }
        let recovered = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 44);
        assert!(table_on_disk(&root, "job_configurations"));
        assert!(table_on_disk(&root, "job_resource_admissions"));
        let jobs: i64 = recovered
            .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(jobs, 1);
        recovered.close().unwrap();
    }

    #[test]
    fn migration_024_upgrades_v023_without_backfilling_decisions() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V023Migration");
        let project = ProjectState::create(&root, "V023").unwrap();
        let job_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f";
        insert_completed_image_job(&root, job_id);
        project.close().unwrap();

        // Downgrade to exactly the v0.2.13 schema: version 23 and no routing
        // evidence table.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE routing_decisions; DELETE FROM schema_version WHERE version>=24;",
            )
            .unwrap();
        }
        assert_eq!(schema_version_on_disk(&root), 23);
        assert!(!table_on_disk(&root, "routing_decisions"));

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 44);
        assert!(table_on_disk(&root, "routing_decisions"));
        let (jobs, decisions, admissions): (i64, i64, i64) = reopened
            .with_db(|db| {
                Ok((
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM routing_decisions", [], |row| {
                        row.get(0)
                    })?,
                    db.query_row("SELECT COUNT(*) FROM job_resource_admissions", [], |row| {
                        row.get(0)
                    })?,
                ))
            })
            .unwrap();
        // Nothing is fabricated for history: the old job exists, but no
        // decision is invented for it.
        assert_eq!((jobs, decisions, admissions), (1, 0, 0));
        assert!(
            crate::routing_feedback::read(&reopened, job_id)
                .unwrap()
                .is_none()
        );
        reopened.close().unwrap();
    }

    #[test]
    fn migration_023_upgrades_v022_and_leaves_history_without_admission_evidence() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V022Migration");
        let project = ProjectState::create(&root, "V022").unwrap();
        let job_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f";
        insert_completed_image_job(&root, job_id);
        project.close().unwrap();

        // Downgrade to exactly the v0.2.13 schema: version 22, no admission
        // evidence table.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE routing_decisions; DROP TABLE job_resource_admissions; DELETE FROM schema_version WHERE version>=23;",
            )
            .unwrap();
        }
        assert_eq!(schema_version_on_disk(&root), 22);
        assert!(!table_on_disk(&root, "job_resource_admissions"));

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 44);
        assert!(table_on_disk(&root, "job_resource_admissions"));
        let (jobs, admissions): (i64, i64) = reopened
            .with_db(|db| {
                Ok((
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_resource_admissions", [], |row| {
                        row.get(0)
                    })?,
                ))
            })
            .unwrap();
        // Nothing is back-filled: the old job keeps existing and simply has
        // no admission record.
        assert_eq!((jobs, admissions), (1, 0));
        let stored = crate::jobs::resource_admission(&reopened, job_id).unwrap();
        assert!(stored.is_none());
        reopened.close().unwrap();
    }
}
