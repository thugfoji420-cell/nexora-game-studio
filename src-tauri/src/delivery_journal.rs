//! Durable delivery journal and crash recovery (R-4v).
//!
//! The publication sequence in [`crate::engine_delivery`] renames a verified
//! temporary file over the destination in one filesystem operation. That makes
//! the *visible* result atomic, but a process can still die between two
//! operations that touch several files: a temporary file may be left behind, a
//! backup may exist without a recorded decision, or a rename may have happened
//! without anyone recording that it did.
//!
//! This module records those decisions durably, and rebuilds the truth from the
//! disk afterwards. It deliberately keeps the record small: one line-oriented
//! file per delivery, holding a schema line, a SHA-256 of the payload, and the
//! payload itself.
//!
//! Guarantees this module does and does not provide:
//!
//! * **Detected corruption** — the payload checksum catches truncated or
//!   flattened writes. It is not authentication: anyone who can write the
//!   journal can also recompute it. A journal is trusted only as a *hint*; every
//!   file it mentions is re-identified and re-hashed from disk before recovery
//!   acts.
//! * **Process-crash recovery** — the journal is flushed before each state
//!   advance and before the rename, so a killed process leaves a record that a
//!   later process can read. Recovery is idempotent and refuses to guess.
//! * **Power-loss durability** — not claimed. `sync_all` plus `WRITE_THROUGH`
//!   is what the local filesystem offers; directory-entry persistence after a
//!   machine loss is outside what this code can test here.
//!
//! Recovery never publishes a temporary file (a delivery that did not record
//! its publication intent is abandoned), never restores a backup without
//! matching its recorded digest, never deletes the only verified copy of the
//! previous destination, and never treats a missing journal as evidence that a
//! delivery succeeded.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const JOURNAL_HEADER: &str = "NEXORA-DELIVERY-JOURNAL/1";
pub const JOURNAL_VERSION: u32 = 1;
pub const JOURNAL_DIR: &str = "delivery-journal";
const LOCK_NAME: &str = ".delivery.lock";
/// How long a delivery or recovery waits for the project's delivery lock before
/// refusing. Five seconds is long enough for a normal delivery in the same
/// project to finish and short enough that a stuck holder is reported promptly.
pub const LOCK_WAIT_MILLIS: u64 = 5_000;
/// Machine-readable prefix for "the lock is held by someone else". The Tauri
/// recovery sweep defers on exactly this result and on nothing else.
pub const LOCK_TIMEOUT: &str = "nexora-lock-timeout";
const RETAINED_DIR: &str = "retained";
const MAX_JOURNAL_BYTES: u64 = 64 * 1024;

/// The state machine. Every state is written durably before the operation it
/// describes, so a crash always leaves a state at or after the last completed
/// step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalState {
    /// Chosen target and expected bytes; no temporary file is authoritative.
    Planned,
    /// A temporary file exists but has not been verified yet.
    TempAllocated,
    /// The temporary file exists and hashed to the expected bytes; the
    /// destination has not been touched.
    TempVerified,
    /// A digest-verified copy of the previous destination exists.
    BackupReady,
    /// Publication intent recorded: the rename may now happen.
    Replacing,
    /// The rename happened and the destination was re-read successfully.
    Published,
    /// Terminal: the destination is authoritative and the journal may go.
    Committed,
    /// Terminal: this attempt was abandoned before the destination changed.
    RolledBack,
    /// Recovery found evidence it cannot act on. Nothing is touched.
    NeedsAttention,
}

impl JournalState {
    fn as_str(self) -> &'static str {
        match self {
            JournalState::Planned => "planned",
            JournalState::TempAllocated => "temp_allocated",
            JournalState::TempVerified => "temp_verified",
            JournalState::BackupReady => "backup_ready",
            JournalState::Replacing => "replacing",
            JournalState::Published => "published",
            JournalState::Committed => "committed",
            JournalState::RolledBack => "rolled_back",
            JournalState::NeedsAttention => "needs_attention",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalRecord {
    pub version: u32,
    pub delivery_id: String,
    pub state: JournalState,
    pub project_root: String,
    pub destination_folder: String,
    pub target: String,
    pub temp: Option<String>,
    pub backup: Option<String>,
    pub expected_digest: String,
    pub expected_size: u64,
    pub previous_digest: Option<String>,
    pub previous_size: Option<u64>,
    pub engine: String,
    pub created_unix: i64,
    pub updated_unix: i64,
    pub note: Option<String>,
}

/// The journal belonging to one in-flight delivery.
///
/// The `Drop` implementation is the fallback cleanup for a delivery that
/// returned early (or unwound) without finishing: it removes the record, but
/// only while the destination provably never changed (`planned`,
/// `temp_allocated`, `temp_verified`). From `backup_ready` onwards the journal
/// is the only record that a backup, a replacement or a published artifact may
/// exist, so it is left in place for recovery to settle; deleting it there would
/// discard evidence of bytes that are already visible. A crash skips `Drop`
/// entirely, which is exactly when the record must survive.
pub struct DeliveryJournal {
    path: PathBuf,
    record: JournalRecord,
    finished: bool,
    /// Held for the whole delivery so recovery can never mistake an in-flight
    /// delivery for a crashed one, and so two deliveries cannot interleave
    /// their journal, temporary and backup files.
    _lock: TransactionLock,
}

impl DeliveryJournal {
    pub fn begin(
        project_root: &Path,
        target: &Path,
        destination_folder: &Path,
        expected_digest: &str,
        expected_size: u64,
        previous_digest: Option<String>,
        previous_size: Option<u64>,
        engine: &str,
    ) -> Result<Self, String> {
        let dir = journal_dir(project_root);
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("could not create the delivery journal folder: {error}"))?;
        validate_journal_dir(project_root, &dir)?;
        let id = uuid::Uuid::now_v7().to_string();
        let record = JournalRecord {
            version: JOURNAL_VERSION,
            delivery_id: id.clone(),
            state: JournalState::Planned,
            project_root: project_root.to_string_lossy().into_owned(),
            destination_folder: destination_folder.to_string_lossy().into_owned(),
            target: target.to_string_lossy().into_owned(),
            temp: None,
            backup: None,
            expected_digest: expected_digest.to_string(),
            expected_size,
            previous_digest,
            previous_size,
            engine: engine.to_string(),
            created_unix: now(),
            updated_unix: now(),
            note: None,
        };
        let lock = acquire_lock(&dir, LockWait::UntilFree)?;
        let journal = Self {
            path: dir.join(format!("{id}.journal")),
            record,
            finished: false,
            _lock: lock,
        };
        journal.persist()?;
        Ok(journal)
    }

    pub fn id(&self) -> &str {
        &self.record.delivery_id
    }

    pub fn advance(
        &mut self,
        state: JournalState,
        temp: Option<&Path>,
        backup: Option<&Path>,
    ) -> Result<(), String> {
        if fault("journal_backup_state_fail") && state == JournalState::BackupReady {
            // In-memory state moves first (exactly as a real failed persist
            // would leave it), while the on-disk record stays at the previous
            // state. This is the shape a failed state write produces.
            self.record.state = state;
            return Err("could not record the backup state: injected failure".into());
        }
        self.record.state = state;
        if let Some(temp) = temp {
            self.record.temp = Some(temp.to_string_lossy().into_owned());
        }
        if let Some(backup) = backup {
            self.record.backup = Some(backup.to_string_lossy().into_owned());
        }
        self.persist()
    }

    /// Record the terminal state and remove the record.
    pub fn finish(mut self) -> Result<(), String> {
        if let Err(error) = self.advance(JournalState::Committed, None, None) {
            // Keep the last durable record (state `published`): a later recovery
            // re-verifies the destination and clears it, instead of losing the
            // only note that this delivery happened.
            self.finished = true;
            return Err(error);
        }
        self.finished = true;
        if fault("journal_remove_fail") {
            return Err("could not remove the committed journal: injected cleanup failure".into());
        }
        std::fs::remove_file(&self.path)
            .map_err(|error| format!("could not remove the committed journal: {error}"))
    }

    fn persist(&self) -> Result<(), String> {
        write_durable(&self.path, &self.record)
    }
}

impl Drop for DeliveryJournal {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // Fallback cleanup is only safe while the destination cannot have been
        // touched. `backup_ready` already names a backup file, and `replacing`
        // or later may already be visible at the destination: those records are
        // left for `recover`, which re-hashes every file before acting.
        let destination_untouched = matches!(
            self.record.state,
            JournalState::Planned | JournalState::TempAllocated | JournalState::TempVerified
        );
        if destination_untouched && !fault("journal_drop_remove_fail") {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn journal_dir(project_root: &Path) -> PathBuf {
    project_root.join(".nexora").join(JOURNAL_DIR)
}

fn validate_journal_dir(project_root: &Path, dir: &Path) -> Result<(), String> {
    let root = std::fs::canonicalize(project_root)
        .map_err(|error| format!("the project folder cannot be resolved: {error}"))?;
    let resolved = std::fs::canonicalize(dir)
        .map_err(|error| format!("the journal folder cannot be resolved: {error}"))?;
    if !resolved.starts_with(&root) {
        return Err(format!(
            "the journal folder {} resolves outside the project (a junction or symlink was refused)",
            dir.display()
        ));
    }
    if resolved != root {
        let meta = std::fs::symlink_metadata(&resolved)
            .map_err(|error| format!("the journal folder cannot be inspected: {error}"))?;
        if meta.file_type().is_symlink() {
            return Err("the journal folder is a link; refusing to record a delivery there".into());
        }
    }
    Ok(())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Controlled failure injection, test builds only. Production compiles this to
/// `false`, so no environment variable can influence a shipped binary.
///
/// This is an *injected* error, not a real disk fault: it exercises the code
/// path but cannot prove anything about real hardware behaviour.
pub(crate) fn fault(name: &str) -> bool {
    #[cfg(test)]
    {
        // A comma-separated list lets one test combine faults, e.g. a failed
        // publication read followed by a failed rollback.
        return std::env::var("NEXORA_R4W_FAULT")
            .map(|value| value.split(',').any(|item| item == name))
            .unwrap_or(false);
    }
    #[allow(unreachable_code)]
    {
        let _ = name;
        false
    }
}

/// Serialise a record and replace the journal file durably.
///
/// The record is written to an exclusive temporary file in the same folder,
/// flushed, and renamed over the journal. A reader therefore sees either the
/// previous complete record or the new complete record.
fn journal_body(record: &JournalRecord) -> Result<Vec<u8>, String> {
    let payload = serde_json::to_vec(record)
        .map_err(|error| format!("could not serialise the delivery journal: {error}"))?;
    let digest = format!("{:x}", Sha256::digest(&payload));
    let mut body = Vec::with_capacity(payload.len() + 128);
    body.extend_from_slice(JOURNAL_HEADER.as_bytes());
    body.push(b'\n');
    body.extend_from_slice(digest.as_bytes());
    body.push(b'\n');
    body.extend_from_slice(&payload);
    Ok(body)
}

fn write_durable(path: &Path, record: &JournalRecord) -> Result<(), String> {
    let body = journal_body(record)?;
    let dir = path
        .parent()
        .ok_or_else(|| "the journal path has no parent".to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "the journal path has no file name".to_string())?;
    let temp = dir.join(format!(".{name}.writing"));

    // The temporary name belongs to this journal alone (it is derived from the
    // journal's own name), so a leftover from a crashed write can be replaced;
    // anything else at that path is refused rather than written through.
    if temp.exists() {
        let meta = std::fs::symlink_metadata(&temp).map_err(|error| {
            format!("the journal's temporary file cannot be inspected: {error}")
        })?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err("the journal's temporary path is not a plain file".into());
        }
        std::fs::remove_file(&temp)
            .map_err(|error| format!("the journal's temporary file cannot be cleared: {error}"))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let mut file = options
        .open(&temp)
        .map_err(|error| format!("could not open the journal for writing: {error}"))?;
    file.write_all(&body)
        .map_err(|error| format!("could not write the delivery journal: {error}"))?;
    // Injected short and zero writes: the checksum must catch both.
    if fault("journal_short_write") {
        file.set_len(body.len() as u64 / 2)
            .map_err(|error| format!("could not shorten the journal write: {error}"))?;
    }
    if fault("journal_zero_write") {
        file.set_len(0)
            .map_err(|error| format!("could not empty the journal write: {error}"))?;
    }
    if fault("journal_flush_fail") {
        return Err("could not flush the delivery journal: injected flush failure".into());
    }
    file.sync_all()
        .map_err(|error| format!("could not flush the delivery journal: {error}"))?;
    drop(file);
    crate::engine_delivery::crash_boundary("journal_write");
    if fault("journal_replace_fail") {
        return Err("could not replace the delivery journal: injected rename failure".into());
    }
    crate::engine_delivery::atomic_replace(&temp, path)
        .map_err(|error| format!("could not replace the delivery journal: {error}"))?;
    crate::engine_delivery::crash_boundary("journal_replace");
    Ok(())
}

/// The audit folder for completed rollbacks. Records here are terminal: recovery
/// never treats them as active transactions.
pub fn retained_dir(project_root: &Path) -> PathBuf {
    journal_dir(project_root).join(RETAINED_DIR)
}

/// A retained, immutable record of a completed rollback.
#[derive(Debug, Clone)]
pub struct RetainedRollback {
    pub path: PathBuf,
    pub record: JournalRecord,
}

/// Write one retained rollback record, exclusively and without overwriting.
///
/// A record with this delivery id that already exists and validates is accepted
/// as already retained (that is what makes retention idempotent across a crash).
/// A corrupt file at the expected name is an error: the evidence is not replaced.
fn ensure_retained_dir(project_root: &Path) -> Result<PathBuf, String> {
    let dir = retained_dir(project_root);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create the rollback audit folder: {error}"))?;
    let root = std::fs::canonicalize(project_root)
        .map_err(|error| format!("the project folder cannot be resolved: {error}"))?;
    let resolved = std::fs::canonicalize(&dir)
        .map_err(|error| format!("the rollback audit folder cannot be resolved: {error}"))?;
    if !resolved.starts_with(&root) {
        return Err(format!(
            "the rollback audit folder {} resolves outside the project (a junction or symlink was refused)",
            dir.display()
        ));
    }
    let meta = std::fs::symlink_metadata(&resolved)
        .map_err(|error| format!("the rollback audit folder cannot be inspected: {error}"))?;
    if meta.file_type().is_symlink() {
        return Err("the rollback audit folder is a link; refusing to write an audit record there".into());
    }
    Ok(resolved)
}

fn retain_rollback(record: &JournalRecord) -> Result<PathBuf, String> {
    if fault("retention_write_fail") {
        return Err("the rollback audit record could not be written: injected failure".into());
    }
    let dir = ensure_retained_dir(Path::new(&record.project_root))?;

    let mut terminal = record.clone();
    terminal.state = JournalState::RolledBack;
    terminal.updated_unix = now();
    if terminal.note.is_none() {
        terminal.note = Some("rollback completed".into());
    }
    let body = journal_body(&terminal)?;

    // The name is the delivery id, so it is collision-resistant by construction.
    // An existing file is either the same record (retention already happened) or
    // evidence that must not be replaced: in that case the active journal stays
    // pending for an operator instead.
    let path = dir.join(format!("{}.rolledback", terminal.delivery_id));
    if path.exists() {
        return match read_journal(&path) {
            Ok(existing) if existing.delivery_id == terminal.delivery_id => Ok(path),
            Ok(_) => Err(format!(
                "the rollback audit record {} belongs to another delivery; it was left untouched",
                path.display()
            )),
            Err(error) => Err(format!(
                "the rollback audit record {} exists but is not valid ({error}); it was left untouched",
                path.display()
            )),
        };
    }

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    match options.open(&path) {
        Ok(mut file) => {
            file.write_all(&body)
                .map_err(|error| format!("could not write the rollback audit record: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("could not flush the rollback audit record: {error}"))?;
            drop(file);
            crate::engine_delivery::crash_boundary("retention_written");
            Ok(path)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err("a rollback audit record appeared while it was being written".into())
        }
        Err(error) => Err(format!("could not create the rollback audit record: {error}")),
    }
}

/// Every retained rollback in a project, validated. Corrupt entries are
/// reported with their path instead of being skipped or deleted.
pub fn retained_records(project_root: &Path) -> Result<Vec<RetainedRollback>, String> {
    let dir = retained_dir(project_root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let root = std::fs::canonicalize(project_root)
        .map_err(|error| format!("the project folder cannot be resolved: {error}"))?;
    ensure_retained_dir(project_root)?;
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|error| format!("the rollback audit folder cannot be listed: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rolledback"))
        .collect();
    entries.sort();
    let mut records = Vec::new();
    for path in entries {
        let record = read_journal(&path).map_err(|error| {
            format!("the rollback audit record {} is not valid: {error}", path.display())
        })?;
        if record.state != JournalState::RolledBack {
            return Err(format!(
                "the rollback audit record {} is in state {}",
                path.display(),
                record.state.as_str()
            ));
        }
        if path.file_stem().and_then(|stem| stem.to_str()) != Some(record.delivery_id.as_str()) {
            return Err(format!(
                "the rollback audit record {} does not carry its own delivery id",
                path.display()
            ));
        }
        let recorded_root = std::fs::canonicalize(&record.project_root).map_err(|error| {
            format!(
                "the rollback audit record {} has no resolvable project: {error}",
                path.display()
            )
        })?;
        if recorded_root != root {
            return Err(format!(
                "the rollback audit record {} belongs to a different project ({})",
                path.display(),
                recorded_root.display()
            ));
        }
        records.push(RetainedRollback { path, record });
    }
    Ok(records)
}

/// Finish a completed rollback: retain its audit record, then clear the active
/// journal. A retention failure leaves the journal in place (state
/// `rolled_back`) so the next sweep retries retention without touching files.
fn finish_rollback(path: &Path, record: &mut JournalRecord) -> Result<PathBuf, String> {
    record.state = JournalState::RolledBack;
    record.updated_unix = now();
    write_durable(path, record)?;
    let retained = retain_rollback(record)?;
    crate::engine_delivery::crash_boundary("recovery_before_journal_removal");
    std::fs::remove_file(path)
        .map_err(|error| format!("could not remove the rolled-back journal: {error}"))?;
    Ok(retained)
}

/// Write a record through the production writer. Test builds only: the corpus
/// needs to construct every state the delivery itself can produce, including
/// states that are only reachable across a crash.
#[cfg(test)]
pub(crate) fn write_record_for_test(path: &Path, record: &JournalRecord) -> Result<(), String> {
    write_durable(path, record)
}

/// Read and strictly validate a journal file. Returns the record and its path.
pub(crate) fn read_journal(path: &Path) -> Result<JournalRecord, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|error| format!("the journal cannot be inspected: {error}"))?;
    if meta.file_type().is_symlink() {
        return Err("the journal is a symbolic link; refusing to follow it".into());
    }
    if !meta.is_file() {
        return Err("the journal is not a regular file".into());
    }
    if meta.len() > MAX_JOURNAL_BYTES {
        return Err(format!(
            "the journal is larger than {MAX_JOURNAL_BYTES} bytes"
        ));
    }
    let bytes =
        std::fs::read(path).map_err(|error| format!("the journal cannot be read: {error}"))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "the journal is not UTF-8".to_string())?;
    let mut lines = text.splitn(3, '\n');
    let header = lines.next().unwrap_or_default();
    if header != JOURNAL_HEADER {
        return Err(format!(
            "unknown or unsupported journal header {header:?} (expected {JOURNAL_HEADER})"
        ));
    }
    let claimed = lines
        .next()
        .ok_or_else(|| "the journal has no payload checksum".to_string())?;
    let payload = lines
        .next()
        .ok_or_else(|| "the journal has no payload".to_string())?;
    let actual = format!("{:x}", Sha256::digest(payload.as_bytes()));
    if claimed != actual {
        return Err(
            "the journal payload does not match its checksum (truncated or corrupted)".into(),
        );
    }
    let record: JournalRecord = serde_json::from_str(payload)
        .map_err(|error| format!("the journal payload is not a valid record: {error}"))?;
    if record.version != JOURNAL_VERSION {
        return Err(format!(
            "unsupported journal version {} (this build understands {JOURNAL_VERSION})",
            record.version
        ));
    }
    Ok(record)
}

/// One recovery outcome, one per journal examined.
#[derive(Debug, Clone, Serialize)]
pub struct RecoveryReport {
    pub delivery_id: String,
    pub action: String,
    pub detail: String,
}

/// Hold an exclusive handle on the project's delivery lock for as long as this
/// lives. Windows releases it if the process dies, so there is no stale lock
/// file to age out, and the lock is held by a live delivery for its whole
/// lifetime so recovery cannot act on a transaction that is still in progress.
struct TransactionLock {
    _file: std::fs::File,
}

enum LockWait {
    /// A delivery or recovery waits within `LOCK_WAIT_MILLIS` for the lock.
    UntilFree,
}

/// Windows sharing/lock violations only. `ERROR_ACCESS_DENIED` (5) is an ACL
/// denial, not contention: waiting five seconds for it and then calling it a
/// timeout would hide a permission problem behind the wrong classification.
fn is_sharing_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32) | Some(33))
}

fn acquire_lock(dir: &Path, wait: LockWait) -> Result<TransactionLock, String> {
    let path = dir.join(LOCK_NAME);
    let start = std::time::Instant::now();
    let deadline = start + std::time::Duration::from_millis(LOCK_WAIT_MILLIS);
    let mut backoff = std::time::Duration::from_millis(20);
    loop {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        match options.open(&path) {
            Ok(file) => return Ok(TransactionLock { _file: file }),
            Err(error) => {
                // Only a sharing violation means "someone else holds it"; every
                // other error (a missing folder, a denied path) is reported as
                // itself and is never mistaken for contention.
                if !is_sharing_error(&error) {
                    return Err(format!(
                        "the delivery journal lock could not be opened: {error}"
                    ));
                }
                let waiting = matches!(wait, LockWait::UntilFree);
                if waiting && std::time::Instant::now() < deadline {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    std::thread::sleep(backoff.min(remaining));
                    backoff = (backoff * 2).min(std::time::Duration::from_millis(200));
                    continue;
                }
                return Err(format!(
                    "{LOCK_TIMEOUT}: the delivery journal lock was held for {} ms{}. Nothing was                      changed.",
                    start.elapsed().as_millis(),
                    if waiting { "" } else { " and recovery does not wait past its bound" }
                ));
            }
        }
    }
}

/// The one backup path a journal can own: `<stem>.<delivery-id>.<format>.bak`
/// beside its destination. The name is derived from validated journal fields,
/// never guessed from a directory listing.
fn derived_backup(record: &JournalRecord) -> Option<PathBuf> {
    let target = Path::new(&record.target);
    let stem = target.file_stem().and_then(|stem| stem.to_str())?;
    let format = target.extension().and_then(|ext| ext.to_str())?;
    Some(
        Path::new(&record.destination_folder)
            .join(format!("{stem}.{}.{format}.bak", record.delivery_id)),
    )
}

/// Why this backup is not provably a redundant copy of the unchanged
/// destination. `None` means it is safe to remove.
fn backup_not_redundant(record: &JournalRecord, path: &Path) -> Option<String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => return Some(format!("cannot be inspected: {error}")),
    };
    if meta.file_type().is_symlink() {
        return Some("is a link".into());
    }
    if !meta.is_file() {
        return Some("is not a regular file".into());
    }
    let (Some(previous_digest), Some(previous_size)) =
        (record.previous_digest.as_deref(), record.previous_size)
    else {
        return Some("the journal records no previous version to compare against".into());
    };
    if !matches(path, Some(previous_size), Some(previous_digest)) {
        return Some("does not match the journal's recorded previous digest and size".into());
    }
    if !matches(
        Path::new(&record.target),
        Some(previous_size),
        Some(previous_digest),
    ) {
        return Some("the destination no longer matches the recorded previous version".into());
    }
    None
}

/// Reconcile the backup that a failed journal write left unnamed.
///
/// A backup is an **orphan** when the journal records a previous version and a
/// backup-shaped file exists beside the destination, but the journal does not
/// name it (its `backup` field is empty) and the delivery never reached the
/// publication intent. Ownership comes from four pieces of evidence together:
/// the validated journal (delivery id, project, destination, previous digest
/// and size), the exact derived name, a regular file at that name, and a
/// destination that still hashes to the same previous version. Only then is the
/// file a provable duplicate of an intact destination, and only then is it
/// removed. Everything else is reported and left untouched.
///
/// This runs *before* the journal is removed. Once the marker is gone an
/// unreconciled backup could never be identified again, so a crash between
/// verification and unlink leaves the marker for the next sweep, and a backup
/// that cannot be proven redundant keeps the marker (and its binding) in place.
///
/// A backup-shaped file with no journal at all cannot be reconciled: no
/// destination is known and nothing binds the name to a delivery, so the sweep
/// never scans for or touches it.
fn reconcile_orphaned_backup(record: &JournalRecord) -> Option<RecoveryReport> {
    if record.backup.is_some() {
        return None;
    }
    if !matches!(
        record.state,
        JournalState::Planned | JournalState::TempAllocated | JournalState::TempVerified
    ) {
        return None;
    }
    let path = derived_backup(record)?;
    if !path.exists() {
        return None;
    }
    let delivery_id = record.delivery_id.clone();
    if let Some(problem) = backup_not_redundant(record, &path) {
        return Some(RecoveryReport {
            delivery_id,
            action: "orphaned_backup_kept".into(),
            detail: format!(
                "the unnamed backup {} {problem}; it was left untouched and the journal is kept so it can be found again",
                path.display()
            ),
        });
    }
    crate::engine_delivery::crash_boundary("orphan_backup_before_unlink");
    match std::fs::remove_file(&path) {
        Ok(()) => {
            crate::engine_delivery::crash_boundary("orphan_backup_after_unlink");
            Some(RecoveryReport {
                delivery_id,
                action: "orphaned_backup_removed".into(),
                detail: format!(
                    "the unnamed backup {} duplicated the unchanged destination and was removed",
                    path.display()
                ),
            })
        }
        Err(error) => Some(RecoveryReport {
            delivery_id,
            action: "orphaned_backup_kept".into(),
            detail: format!(
                "the unnamed backup {} could not be removed: {error}; the journal is kept",
                path.display()
            ),
        }),
    }
}

/// Outcome of the bounded sweep a project open performs.
#[derive(Debug, Clone, Serialize)]
pub struct SweepOutcome {
    /// One entry per journal examined plus one per backup reconciled.
    pub reports: Vec<RecoveryReport>,
    /// A live delivery holds the project lock; nothing was read or changed.
    pub deferred: bool,
    pub detail: Option<String>,
}

/// The startup/pre-open sweep: the existing recovery engine, with the bounded
/// lock policy. Lock contention is a deferral (a live delivery owns the
/// project), never an error and never a mutation. Every other failure is
/// reported as itself so a permission problem cannot look like contention.
pub fn sweep_on_open(project_root: &Path) -> Result<SweepOutcome, String> {
    match recover(project_root) {
        Ok(reports) => Ok(SweepOutcome {
            reports,
            deferred: false,
            detail: None,
        }),
        Err(error) if error.starts_with(LOCK_TIMEOUT) => Ok(SweepOutcome {
            reports: Vec::new(),
            deferred: true,
            detail: Some(error),
        }),
        Err(error) => Err(error),
    }
}

/// Recover every pending delivery in a project. Repeated calls are safe: a
/// finished journal is gone, and an ambiguous one is reported again without
/// anything being changed.
pub fn recover(project_root: &Path) -> Result<Vec<RecoveryReport>, String> {
    let root = std::fs::canonicalize(project_root)
        .map_err(|error| format!("the project folder cannot be resolved: {error}"))?;
    let dir = journal_dir(&root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    validate_journal_dir(&root, &dir)?;
    let _lock = acquire_lock(&dir, LockWait::UntilFree)?;

    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|error| format!("the journal folder cannot be listed: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("journal") && path.is_file()
        })
        .collect();
    entries.sort();

    let mut reports = Vec::new();
    for path in entries {
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("unknown")
            .to_string();
        // Only a journal that cannot be parsed or validated is quarantined.
        // A journal whose *action* fails (a sharing violation, a restore that
        // cannot be written) is evidence of a real pending transaction and is
        // left exactly where it is.
        let prepared = read_and_validate(&root, &path);
        match prepared {
            Err(error) => {
                let action = quarantine(&path);
                reports.push(RecoveryReport {
                    delivery_id: id,
                    action,
                    detail: error,
                });
            }
            Ok((record, resolved)) => {
                // The backup this journal may own is reconciled before the
                // marker is removed; a kept backup also keeps the marker.
                if let Some(report) = reconcile_orphaned_backup(&record) {
                    let kept = report.action == "orphaned_backup_kept";
                    reports.push(report);
                    if kept {
                        continue;
                    }
                }
                match act(&root, &path, record, resolved) {
                Ok(report) => reports.push(report),
                Err(error) => reports.push(RecoveryReport {
                    delivery_id: id,
                    action: "failed".into(),
                    detail: error,
                }),
                }
            }
        }
    }
    // Every journal's own backup was reconciled above, while its marker still
    // existed. The project lock is held throughout, so no delivery can create a
    // new backup while this pass looks.
    Ok(reports)
}

/// Move a journal that cannot be validated aside. The destination name is made
/// unique, so quarantining one journal never destroys an earlier quarantine.
fn quarantine(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("journal");
    let mut target = path.to_path_buf();
    for attempt in 0u32..16 {
        let candidate = if attempt == 0 {
            format!("{name}.corrupt")
        } else {
            format!("{name}.corrupt.{attempt}")
        };
        target.set_file_name(candidate);
        if !target.exists() {
            break;
        }
    }
    crate::engine_delivery::crash_boundary("recovery_quarantine");
    if crate::engine_delivery::atomic_replace(path, &target).is_err() {
        return "quarantine_failed".into();
    }
    "quarantined".into()
}

fn digest(path: &Path) -> Option<(u64, String)> {
    let bytes = std::fs::read(path).ok()?;
    Some((bytes.len() as u64, format!("{:x}", Sha256::digest(&bytes))))
}

fn inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

/// Compare a recorded file's parent with the canonical destination folder.
fn parent_is(parent: Option<&Path>, destination: &Path) -> bool {
    parent
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .is_some_and(|resolved| resolved == destination)
}

/// Re-derive and validate every path the journal names. Nothing here trusts the
/// journal's own strings: the destination and the project are canonicalised
/// again, and every file is checked to be inside the project and to carry this
/// delivery's id in its name, so a journal cannot point recovery at a user's
/// unrelated file.
fn resolve(record: &JournalRecord, project_root: &Path) -> Result<Resolved, String> {
    if record.state == JournalState::NeedsAttention {
        return Ok(Resolved {
            target: PathBuf::from(&record.target),
            temp: record.temp.as_ref().map(PathBuf::from),
            backup: record.backup.as_ref().map(PathBuf::from),
        });
    }
    let recorded_root = std::fs::canonicalize(&record.project_root)
        .map_err(|error| format!("the journal's project folder does not exist: {error}"))?;
    if recorded_root != project_root {
        return Err(format!(
            "the journal belongs to a different project ({})",
            recorded_root.display()
        ));
    }
    let destination = std::fs::canonicalize(&record.destination_folder).map_err(|error| {
        format!(
            "the journal's destination folder {} cannot be resolved: {error}",
            record.destination_folder
        )
    })?;
    if !inside(&destination, project_root) {
        return Err("the journal's destination resolves outside the project".into());
    }
    let target_name = Path::new(&record.target)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "the journal's target has no file name".to_string())?;
    // Windows canonical paths carry a \?\ prefix, so paths are compared by
    // identity (resolved parent + name), never as strings.
    let target = destination.join(target_name);
    if Path::new(&record.target).file_name() != Some(std::ffi::OsStr::new(target_name)) {
        return Err("the journal's target name does not match its recorded destination".into());
    }
    let mut temp = None;
    if let Some(path) = record.temp.as_ref() {
        let candidate = PathBuf::from(path);
        let name = candidate
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "the journal's temporary file has no name".to_string())?;
        if !name.contains(&record.delivery_id) {
            return Err("the journal's temporary file does not belong to this delivery".into());
        }
        if !parent_is(candidate.parent(), &destination) {
            return Err("the journal's temporary file is not beside its destination".into());
        }
        temp = Some(candidate);
    }
    let mut backup = None;
    if let Some(path) = record.backup.as_ref() {
        let candidate = PathBuf::from(path);
        let name = candidate
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "the journal's backup has no name".to_string())?;
        if !name.contains(&record.delivery_id) {
            return Err("the journal's backup does not belong to this delivery".into());
        }
        if !parent_is(candidate.parent(), &destination) {
            return Err("the journal's backup is not beside its destination".into());
        }
        backup = Some(candidate);
    }
    Ok(Resolved {
        target,
        temp,
        backup,
    })
}

struct Resolved {
    target: PathBuf,
    temp: Option<PathBuf>,
    backup: Option<PathBuf>,
}

fn matches(path: &Path, size: Option<u64>, expected_digest: Option<&str>) -> bool {
    let (actual_size, actual_digest) = match digest(path) {
        Some(value) => value,
        None => return false,
    };
    size.is_none_or(|size| size == actual_size)
        && expected_digest.is_none_or(|value| value == actual_digest)
}

fn remove_if_owned(path: &Option<PathBuf>, id: &str) -> (bool, Option<String>) {
    let Some(path) = path else {
        return (false, None);
    };
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.contains(id))
    {
        return (
            false,
            Some(format!(
                "{} does not belong to this delivery",
                path.display()
            )),
        );
    }
    match std::fs::remove_file(path) {
        Ok(()) => (true, None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (false, None),
        Err(error) => (
            false,
            Some(format!("{} could not be removed: {error}", path.display())),
        ),
    }
}

/// Parse and validate a journal before anything acts on it.
fn read_and_validate(project_root: &Path, path: &Path) -> Result<(JournalRecord, Resolved), String> {
    let record = read_journal(path)?;
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("");
    if stem != record.delivery_id {
        return Err(format!(
            "the journal file name {stem:?} does not match its delivery id {:?}",
            record.delivery_id
        ));
    }
    if record
        .target
        .to_ascii_lowercase()
        .contains("..")
        || record.project_root.contains("..")
        || record.temp.as_deref().is_some_and(|temp| temp.contains(".."))
        || record
            .backup
            .as_deref()
            .is_some_and(|backup| backup.contains(".."))
    {
        return Err("the journal contains a path with a parent component".into());
    }
    let resolved = resolve(&record, project_root)?;
    Ok((record, resolved))
}

fn act(
    project_root: &Path,
    path: &Path,
    mut record: JournalRecord,
    resolved: Resolved,
) -> Result<RecoveryReport, String> {
    crate::engine_delivery::crash_boundary("recovery_before_decision");
    let _ = project_root;
    let id = record.delivery_id.clone();

    let needs_attention =
        |record: &mut JournalRecord, detail: String| -> Result<RecoveryReport, String> {
            record.state = JournalState::NeedsAttention;
            record.updated_unix = now();
            record.note = Some(detail.clone());
            write_durable(path, &record_clone(record))?;
            Ok(RecoveryReport {
                delivery_id: id.clone(),
                action: "needs_attention".into(),
                detail,
            })
        };

    match record.state {
        JournalState::Planned => {
            // No publication intent was ever recorded, so the temporary file is
            // not authoritative, whatever its contents are.
            let (_, problem) = remove_if_owned(&resolved.temp, &id);
            std::fs::remove_file(path)
                .map_err(|error| format!("could not remove the journal: {error}"))?;
            Ok(RecoveryReport {
                delivery_id: id,
                action: "aborted_before_publication".into(),
                detail: problem
                    .unwrap_or_else(|| "temporary file discarded; destination untouched".into()),
            })
        }
        JournalState::TempAllocated => {
            let (_, problem) = remove_if_owned(&resolved.temp, &id);
            std::fs::remove_file(path)
                .map_err(|error| format!("could not remove the journal: {error}"))?;
            Ok(RecoveryReport {
                delivery_id: id,
                action: "aborted_after_temp_allocated".into(),
                detail: problem.unwrap_or_else(|| {
                    "an unverified temporary file was discarded; destination untouched".into()
                }),
            })
        }
        JournalState::TempVerified => {
            // The bytes were verified, but publishing them was never recorded
            // as intended. Discarding is the only action that cannot surprise
            // the caller.
            let (_, problem) = remove_if_owned(&resolved.temp, &id);
            std::fs::remove_file(path)
                .map_err(|error| format!("could not remove the journal: {error}"))?;
            Ok(RecoveryReport {
                delivery_id: id,
                action: "aborted_after_verification".into(),
                detail: problem.unwrap_or_else(|| {
                    "verified but unpublished bytes discarded; destination untouched".into()
                }),
            })
        }
        JournalState::BackupReady => {
            // The destination was never replaced, so it is authoritative. The
            // backup is only deleted when it is proven to be a copy of that
            // destination: otherwise it may be the only remaining copy of data
            // the user cares about.
            let destination_unchanged = match (&record.previous_digest, record.previous_size) {
                (Some(expected), Some(size)) => {
                    matches(&resolved.target, Some(size), Some(expected))
                }
                _ => !resolved.target.exists(),
            };
            if !destination_unchanged {
                return needs_attention(
                    &mut record,
                    "the destination changed after its backup was taken; the backup was kept"
                        .into(),
                );
            }
            let (_, backup_problem) = remove_if_owned(&resolved.backup, &id);
            let (_, temp_problem) = remove_if_owned(&resolved.temp, &id);
            std::fs::remove_file(path)
                .map_err(|error| format!("could not remove the journal: {error}"))?;
            Ok(RecoveryReport {
                delivery_id: id,
                action: "aborted_with_verified_backup".into(),
                detail: backup_problem.or(temp_problem).unwrap_or_else(|| {
                    "destination untouched; backup and temporary file removed".into()
                }),
            })
        }
        JournalState::Replacing => {
            let target_is_new = matches(
                &resolved.target,
                Some(record.expected_size),
                Some(&record.expected_digest),
            );
            let target_is_old = match (&record.previous_digest, record.previous_size) {
                (Some(expected), Some(size)) => {
                    matches(&resolved.target, Some(size), Some(expected))
                }
                _ => !resolved.target.exists(),
            };
            if target_is_new {
                // The rename happened. The destination is the verified artifact.
                // A leftover temporary is this delivery's own stale copy.
                let _ = remove_if_owned(&resolved.temp, &id);
                crate::engine_delivery::crash_boundary("recovery_before_journal_removal");
                std::fs::remove_file(path)
                    .map_err(|error| format!("could not remove the journal: {error}"))?;
                return Ok(RecoveryReport {
                    delivery_id: id,
                    action: "completed_publication".into(),
                    detail: "the destination already holds the verified artifact; the journal is cleared"
                        .into(),
                });
            }
            if target_is_old {
                let (_, temp_problem) = remove_if_owned(&resolved.temp, &id);
                // A backup of the still-present previous file is redundant.
                if let Some(backup) = resolved.backup.as_ref() {
                    if record.previous_digest.as_deref().is_some_and(|expected| {
                        matches(backup, record.previous_size, Some(expected))
                    }) {
                        let _ = std::fs::remove_file(backup);
                    }
                }
                record.note = Some("the previous destination was still in place; no replacement happened".into());
                let retained = finish_rollback(path, &mut record)?;
                return Ok(RecoveryReport {
                    delivery_id: id,
                    action: "rolled_back_before_replacement".into(),
                    detail: format!(
                        "{}; audit record retained at {}",
                        temp_problem.unwrap_or_else(|| {
                            "the previous destination is intact; temporary file removed".into()
                        }),
                        retained.display()
                    ),
                });
            }
            // The destination is neither the old nor the new content. Restore
            // the backup only when the destination is *gone*: an existing
            // unrecognised file may be a newer delivery or a user's edit, and
            // replacing it would destroy data this transaction did not create.
            if !resolved.target.exists() {
                if let (Some(backup), Some(previous_digest), Some(previous_size)) = (
                    resolved.backup.as_ref(),
                    record.previous_digest.as_deref(),
                    record.previous_size,
                ) {
                    if matches(backup, Some(previous_size), Some(previous_digest)) {
                        crate::engine_delivery::crash_boundary("recovery_before_restore");
                        if fault("recovery_restore_fail") {
                            return Err(
                                "could not restore the previous destination: injected failure"
                                    .into(),
                            );
                        }
                        crate::engine_delivery::atomic_replace(backup, &resolved.target).map_err(
                            |error| format!("could not restore the previous destination: {error}"),
                        )?;
                        let restored =
                            matches(&resolved.target, Some(previous_size), Some(previous_digest));
                        if !restored {
                            return needs_attention(
                                &mut record,
                                "the restored file does not match the backup; the destination was left as found".into(),
                            );
                        }
                        crate::engine_delivery::crash_boundary("recovery_after_restore");
                        let (_, temp_problem) = remove_if_owned(&resolved.temp, &id);
                        record.note = Some(
                            "the previous destination was restored from its verified backup".into(),
                        );
                        let retained = finish_rollback(path, &mut record)?;
                        return Ok(RecoveryReport {
                            delivery_id: id,
                            action: "restored_previous_destination".into(),
                            detail: format!(
                                "{}; audit record retained at {}",
                                temp_problem.unwrap_or_else(|| {
                                    "the previous file was restored from its verified backup"
                                        .into()
                                }),
                                retained.display()
                            ),
                        });
                    }
                }
            }
            let expected = record.expected_digest.clone();
            let previous = record
                .previous_digest
                .clone()
                .unwrap_or_else(|| "none".into());
            needs_attention(
                &mut record,
                format!(
                    "the destination matches neither the published artifact ({expected}) nor the previous file ({previous}); nothing was changed"
                ),
            )
        }
        JournalState::Published => {
            if matches(
                &resolved.target,
                Some(record.expected_size),
                Some(&record.expected_digest),
            ) {
                std::fs::remove_file(path)
                    .map_err(|error| format!("could not remove the journal: {error}"))?;
                Ok(RecoveryReport {
                    delivery_id: id,
                    action: "confirmed_published".into(),
                    detail: "the destination holds the verified artifact; the journal is cleared"
                        .into(),
                })
            } else {
                needs_attention(
                    &mut record,
                    "the destination no longer matches the verified artifact; nothing was changed"
                        .into(),
                )
            }
        }
        JournalState::Committed => {
            if matches(
                &resolved.target,
                Some(record.expected_size),
                Some(&record.expected_digest),
            ) {
                let _ = remove_if_owned(&resolved.temp, &id);
                std::fs::remove_file(path)
                    .map_err(|error| format!("could not remove the journal: {error}"))?;
                Ok(RecoveryReport {
                    delivery_id: id,
                    action: "finalized_committed".into(),
                    detail: "the committed delivery was verified again; the journal is cleared"
                        .into(),
                })
            } else {
                needs_attention(
                    &mut record,
                    "a committed delivery's destination no longer matches the verified artifact"
                        .into(),
                )
            }
        }
        JournalState::RolledBack => {
            // A journal that reached `rolled_back` but did not finish retaining
            // its audit record: retention is idempotent, so retry it and clear.
            let retained = finish_rollback(path, &mut record)?;
            Ok(RecoveryReport {
                delivery_id: id,
                action: "cleared_rolled_back".into(),
                detail: format!(
                    "the finished rollback was retained at {} and cleared",
                    retained.display()
                ),
            })
        }
        JournalState::NeedsAttention => Ok(RecoveryReport {
            delivery_id: id,
            action: "needs_attention".into(),
            detail: record.note.clone().unwrap_or_else(|| {
                "this delivery was already flagged for manual inspection".into()
            }),
        }),
    }
}

fn record_clone(record: &JournalRecord) -> JournalRecord {
    record.clone()
}
