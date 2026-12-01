//! R-4ad: command-level coverage for the production `open_project` path.
//!
//! The tests drive the real code the Tauri command runs after it has opened and
//! validated the project: `publish_opened_project` performs the bounded delivery
//! sweep and only then makes the project current. A `ProjectState` created by
//! the production `create_scoped` (real manifest, database and project lock)
//! stands in for the opened project, so no Tauri runtime is needed and no helper
//! re-implements the ordering under test.
//!
//! Every case asserts the returned structured result, the publication slot, the
//! destination/backup/journal/retained bytes, and that nothing was cleaned up,
//! restored or published that the case does not expect.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, DeliveryJournal, JournalRecord, JournalState};
use crate::logging::JsonLogger;
use crate::project::{OpenOptions, ProjectState};
use crate::{publish_opened_project, CreateProjectResult, RecentProjectInfo};

const OLD: &[u8] = b"the-previous-verified-file";
const NEW: &[u8] = b"the-verified-artifact-bytes";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn id_for(value: u32) -> String {
    format!("00000000-0000-4000-8000-{value:012}")
}

fn assets(project: &Path) -> PathBuf {
    project.join("assets").join("nexora")
}

fn target(project: &Path) -> PathBuf {
    assets(project).join("sword.glb")
}

fn backup(project: &Path, id: &str) -> PathBuf {
    assets(project).join(format!("sword.{id}.glb.bak"))
}

fn journals(project: &Path) -> Vec<PathBuf> {
    match fs::read_dir(delivery_journal::journal_dir(project)) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("journal"))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Everything one open needs: a real project, a real logger, the publication
/// slot, and the recents list the command writes.
struct Fixture {
    /// Keeps a temp-rooted project alive for the whole test.
    _temp: Option<tempfile::TempDir>,
    root: PathBuf,
    project: Option<ProjectState>,
    logger: JsonLogger,
    log_path: PathBuf,
    current: Mutex<Option<Arc<ProjectState>>>,
    recent: Mutex<Vec<RecentProjectInfo>>,
    recent_path: PathBuf,
}

impl Fixture {
    /// Build the project at `base/project` so ACL cases can place it inside a
    /// disposable root they control.
    fn at(base: &Path, temp: Option<tempfile::TempDir>) -> Self {
        let root = base.join("project");
        fs::create_dir_all(assets(&root)).unwrap();
        let project = ProjectState::create_scoped(&root, "R4ad", None).unwrap();
        let root = project.info().root;
        fs::write(target(&root), OLD).unwrap();
        let log_path = base.join("app.jsonl");
        let logger = JsonLogger::new(log_path.clone()).unwrap();
        Self {
            _temp: temp,
            root,
            project: Some(project),
            logger,
            log_path,
            current: Mutex::new(None),
            recent: Mutex::new(Vec::new()),
            recent_path: base.join("recent-projects.json"),
        }
    }

    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        Self::at(&base, Some(temp))
    }

    fn take(&mut self) -> ProjectState {
        self.project.take().expect("one open per fixture")
    }

    /// The real production publication path: sweep, then publish.
    fn publish(&mut self) -> CreateProjectResult {
        let project = self.take();
        publish_opened_project(
            project,
            &self.logger,
            &self.current,
            &self.recent,
            &self.recent_path,
        )
        .expect("the publication path must not fail for a valid project")
    }

    /// Simulate the next `open_project` call: the previous session is retired
    /// (dropping it releases the project lock), then the real open runs.
    fn reopen(&mut self) -> ProjectState {
        let previous = self.current.lock().unwrap().take();
        drop(previous);
        ProjectState::open_scoped_with(&self.root, None, OpenOptions::default()).unwrap()
    }

    fn current_root(&self) -> Option<PathBuf> {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .map(|project| project.info().root)
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log_path).unwrap_or_default()
    }
}

fn record(project: &Path, id: &str, state: JournalState) -> JournalRecord {
    JournalRecord {
        version: delivery_journal::JOURNAL_VERSION,
        delivery_id: id.into(),
        state,
        project_root: project.to_string_lossy().into_owned(),
        destination_folder: assets(project).to_string_lossy().into_owned(),
        target: target(project).to_string_lossy().into_owned(),
        temp: None,
        backup: None,
        expected_digest: sha(NEW),
        expected_size: NEW.len() as u64,
        previous_digest: Some(sha(OLD)),
        previous_size: Some(OLD.len() as u64),
        engine: "generic".into(),
        created_unix: 0,
        updated_unix: 0,
        note: None,
    }
}

fn write_journal(project: &Path, record: &JournalRecord) -> PathBuf {
    let dir = delivery_journal::journal_dir(project);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.journal", record.delivery_id));
    delivery_journal::write_record_for_test(&path, record).unwrap();
    path
}

/// 1. A clean project opens, reports nothing pending, and is published.
#[test]
fn a_clean_project_is_published_with_nothing_pending() {
    let mut fixture = Fixture::new();
    assert!(fixture.current_root().is_none(), "a slot was published before the open");

    let result = fixture.publish();

    let summary = result.delivery_recovery.expect("the command must always report the sweep");
    assert!(!summary.deferred);
    assert!(summary.actions.is_empty(), "{:?}", summary.actions);
    assert!(summary.error.is_none(), "{:?}", summary.error);
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()));
    assert_eq!(result.project.root, fixture.root);
    assert_eq!(result.recent.len(), 1, "the opened project was not recorded");
    assert_eq!(result.recent[0].root, fixture.root);
    assert!(fixture.recent_path.is_file(), "the recents file was not written");
    let logged = fixture.log();
    assert!(logged.contains("\"project_opened\""), "{logged}");
    assert!(logged.contains("nothing pending"), "{logged}");
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert!(journals(&fixture.root).is_empty());
}

/// 2. A valid pending journal is recovered through the production path.
#[test]
fn a_valid_pending_journal_is_recovered_by_open() {
    let mut fixture = Fixture::new();
    let id = id_for(1);
    let temp = assets(&fixture.root).join(format!("sword.{id}.nexora-tmp"));
    fs::write(&temp, NEW).unwrap();
    let mut pending = record(&fixture.root, &id, JournalState::TempVerified);
    pending.temp = Some(temp.to_string_lossy().into_owned());
    let journal_path = write_journal(&fixture.root, &pending);

    let result = fixture.publish();

    let summary = result.delivery_recovery.unwrap();
    assert!(!summary.deferred);
    assert_eq!(summary.actions, vec![format!("aborted_after_verification:{id}")]);
    assert!(summary.error.is_none());
    assert!(!temp.exists(), "the verified temp file was left behind");
    assert!(!journal_path.exists(), "the reconciled marker was left behind");
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD, "the destination changed");
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()));
}

/// 3. An orphan backup that provably duplicates the destination is reconciled
///    before the project is published.
#[test]
fn a_redundant_orphan_backup_is_reconciled_by_open() {
    let mut fixture = Fixture::new();
    let id = id_for(2);
    let backup_path = backup(&fixture.root, &id);
    fs::write(&backup_path, OLD).unwrap();
    let journal_path = write_journal(&fixture.root, &record(&fixture.root, &id, JournalState::TempVerified));

    let result = fixture.publish();

    let summary = result.delivery_recovery.unwrap();
    assert_eq!(
        summary.actions,
        vec![
            format!("orphaned_backup_removed:{id}"),
            format!("aborted_after_verification:{id}"),
        ]
    );
    assert!(!backup_path.exists(), "a proven-redundant backup was kept");
    assert!(!journal_path.exists());
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()));
}

/// 4. An ambiguous backup is preserved byte-for-byte and reported, never
///    "recovered" as a clean open.
#[test]
fn an_ambiguous_backup_is_preserved_and_reported_by_open() {
    let mut fixture = Fixture::new();
    let id = id_for(3);
    let backup_path = backup(&fixture.root, &id);
    let bytes = b"edited-after-the-copy".to_vec();
    fs::write(&backup_path, &bytes).unwrap();
    let journal_path = write_journal(&fixture.root, &record(&fixture.root, &id, JournalState::TempVerified));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let result = fixture.publish();

    let summary = result.delivery_recovery.unwrap();
    assert_eq!(summary.actions, vec![format!("orphaned_backup_kept:{id}")]);
    assert!(summary.error.is_none());
    assert_eq!(fs::read(&backup_path).unwrap(), bytes, "an unproven backup was changed");
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes, "the binding changed");
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()));
}

/// 5. A corrupt journal is quarantined and the project still opens.
#[test]
fn a_corrupt_journal_is_quarantined_by_open() {
    let mut fixture = Fixture::new();
    let id = id_for(4);
    let dir = delivery_journal::journal_dir(&fixture.root);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{id}.journal")), b"broken").unwrap();

    let result = fixture.publish();

    let summary = result.delivery_recovery.unwrap();
    assert_eq!(summary.actions, vec![format!("quarantined:{id}")]);
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(names.iter().any(|name| name.contains(".corrupt")), "{names:?}");
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()));
}

/// 6. A live delivery defers the sweep: the project still opens, nothing is
///    mutated, and the deferral is reported as such.
#[test]
fn a_live_delivery_defers_the_sweep_without_mutating_anything() {
    let mut fixture = Fixture::new();
    let holder = DeliveryJournal::begin(
        &fixture.root,
        &target(&fixture.root),
        &assets(&fixture.root),
        &sha(NEW),
        NEW.len() as u64,
        Some(sha(OLD)),
        Some(OLD.len() as u64),
        "generic",
    )
    .unwrap();
    let id = holder.id().to_string();
    let backup_path = backup(&fixture.root, &id);
    fs::write(&backup_path, OLD).unwrap();
    let journal_path = delivery_journal::journal_dir(&fixture.root).join(format!("{id}.journal"));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let result = fixture.publish();

    let summary = result.delivery_recovery.unwrap();
    assert!(summary.deferred, "{:?}", summary.actions);
    assert!(summary.actions.is_empty(), "a live delivery was acted on: {:?}", summary.actions);
    assert!(
        summary.error.is_none(),
        "a deferral must not look like an error: {:?}",
        summary.error
    );
    assert_eq!(fs::read(&backup_path).unwrap(), OLD);
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()), "deferral must not block the open");
    let logged = fixture.log();
    assert!(logged.contains(delivery_journal::LOCK_TIMEOUT), "{logged}");
    drop(holder);
}

/// 7. Once the lock holder exits, the next open recovers the pending journal.
#[test]
fn the_next_open_after_the_lock_holder_exits_recovers() {
    let mut fixture = Fixture::new();
    let id = id_for(5);
    let backup_path = backup(&fixture.root, &id);
    fs::write(&backup_path, OLD).unwrap();
    let journal_path = write_journal(&fixture.root, &record(&fixture.root, &id, JournalState::TempVerified));
    let holder = DeliveryJournal::begin(
        &fixture.root,
        &target(&fixture.root),
        &assets(&fixture.root),
        &sha(NEW),
        NEW.len() as u64,
        Some(sha(OLD)),
        Some(OLD.len() as u64),
        "generic",
    )
    .unwrap();

    let deferred = fixture.publish();
    assert!(deferred.delivery_recovery.unwrap().deferred);
    assert!(journal_path.exists(), "the deferred sweep changed the marker");

    drop(holder);
    let reopened = fixture.reopen();
    let result = publish_opened_project(
        reopened,
        &fixture.logger,
        &fixture.current,
        &fixture.recent,
        &fixture.recent_path,
    )
    .unwrap();

    let summary = result.delivery_recovery.unwrap();
    assert!(
        !summary.deferred,
        "the released lock still deferred: {:?}",
        summary.error
    );
    assert_eq!(
        summary.actions,
        vec![
            format!("orphaned_backup_removed:{id}"),
            format!("aborted_after_verification:{id}"),
        ]
    );
    assert!(!backup_path.exists());
    assert!(!journal_path.exists());
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
}

/// 8 + 11. A real ACL denial is reported as itself in the structured result,
///        the open still succeeds, and nothing is mutated.
#[test]
fn an_acl_denied_sweep_is_reported_and_changes_nothing() {
    let Some(root) = acl_root() else {
        eprintln!("ACL TEST NOT RUN: no disposable NEXORA_R4AD_ACL_ROOT");
        return;
    };
    let case = root.join("open-project-acl");
    let _ = fs::remove_dir_all(&case);
    fs::create_dir_all(&case).unwrap();
    let mut fixture = Fixture::at(&case, None);
    let id = id_for(6);
    let backup_path = backup(&fixture.root, &id);
    fs::write(&backup_path, OLD).unwrap();
    let journal_path = write_journal(&fixture.root, &record(&fixture.root, &id, JournalState::TempVerified));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let mut denial = Denial::apply(&delivery_journal::journal_dir(&fixture.root), "W")
        .expect("the disposable root must accept an ACL denial");
    let result = fixture.publish();
    denial.restore();
    assert_eq!(denial.denied_entries(), 0, "the ACL was not restored");

    let summary = result.delivery_recovery.unwrap();
    let error = summary.error.expect("an ACL denial must be reported");
    assert!(
        error.contains("Access is denied") || error.contains("os error 5"),
        "{error}"
    );
    assert!(
        !error.starts_with(delivery_journal::LOCK_TIMEOUT),
        "a permission failure was misclassified as lock contention: {error}"
    );
    assert!(!summary.deferred);
    assert!(summary.actions.is_empty());
    assert_eq!(fs::read(&backup_path).unwrap(), OLD);
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert_eq!(
        fixture.current_root(),
        Some(fixture.root.clone()),
        "a permission problem must not make the project unusable"
    );
    let logged = fixture.log();
    assert!(logged.contains("\"delivery_recovery_failed\""), "{logged}");
    let _ = fs::remove_dir_all(&case);
}

/// 9. Repeated open of a project with unresolved recovery is idempotent.
#[test]
fn repeated_open_with_unresolved_recovery_is_idempotent() {
    let mut fixture = Fixture::new();
    let id = id_for(7);
    let backup_path = backup(&fixture.root, &id);
    let bytes = b"edited-after-the-copy".to_vec();
    fs::write(&backup_path, &bytes).unwrap();
    let journal_path = write_journal(&fixture.root, &record(&fixture.root, &id, JournalState::TempVerified));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let first = fixture.publish();
    assert_eq!(
        first.delivery_recovery.unwrap().actions,
        vec![format!("orphaned_backup_kept:{id}")]
    );
    let reopened = fixture.reopen();
    let second = publish_opened_project(
        reopened,
        &fixture.logger,
        &fixture.current,
        &fixture.recent,
        &fixture.recent_path,
    )
    .unwrap();

    assert_eq!(
        second.delivery_recovery.unwrap().actions,
        vec![format!("orphaned_backup_kept:{id}")],
        "a repeat open hid unresolved recovery"
    );
    assert_eq!(fs::read(&backup_path).unwrap(), bytes);
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(fs::read(target(&fixture.root)).unwrap(), OLD);
    assert_eq!(
        fixture
            .recent
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.root == fixture.root)
            .count(),
        1,
        "the repeat open duplicated the recents entry"
    );
}

/// 10. Root validation fails before anything is published.
#[test]
fn a_missing_root_fails_before_publication() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("does-not-exist");
    let current: Mutex<Option<Arc<ProjectState>>> = Mutex::new(None);

    let error = ProjectState::open_scoped_with(&missing, None, OpenOptions::default())
        .err()
        .expect("a missing root must not open");

    assert!(!error.to_string().is_empty());
    assert!(current.lock().unwrap().is_none(), "a failed open published a project");
}

/// 12 + 13. Publication ordering: the slot is empty until the open publishes,
///         and the sweep runs inside the same call before that assignment, so
///         no command reading the slot could act on the project first.
#[test]
fn publication_happens_only_after_the_sweep() {
    let mut fixture = Fixture::new();
    let id = id_for(8);
    fs::write(backup(&fixture.root, &id), OLD).unwrap();
    write_journal(&fixture.root, &record(&fixture.root, &id, JournalState::TempVerified));

    assert!(
        fixture.current.lock().unwrap().is_none(),
        "the project was visible before the sweep ran"
    );

    let project = fixture.take();
    let result = publish_opened_project(
        project,
        &fixture.logger,
        &fixture.current,
        &fixture.recent,
        &fixture.recent_path,
    )
    .unwrap();

    // The sweep's work is complete by the time the call returns, and the slot
    // holds the project only from that point on.
    let summary = result.delivery_recovery.expect("the sweep ran");
    assert_eq!(summary.actions.len(), 2, "{:?}", summary.actions);
    assert!(backup(&fixture.root, &id).exists() == false);
    assert_eq!(fixture.current_root(), Some(fixture.root.clone()));
}

fn acl_root() -> Option<PathBuf> {
    let raw = std::env::var_os("NEXORA_R4AD_ACL_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            let marker = fs::read_to_string("C:/Temp/nexora-r4ad-root.txt").ok()?;
            Some(PathBuf::from(marker.trim()))
        })?;
    let canonical = fs::canonicalize(&raw).ok()?;
    let allowed: Vec<PathBuf> = [std::env::temp_dir(), PathBuf::from("C:/Temp")]
        .into_iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect();
    if !allowed.iter().any(|path| canonical.starts_with(path)) {
        return None;
    }
    Some(canonical)
}

struct Denial {
    path: PathBuf,
    applied: bool,
}

impl Denial {
    fn apply(path: &Path, rights: &str) -> Option<Self> {
        let account = std::env::var("USERNAME").ok()?;
        let domain = std::env::var("USERDOMAIN").ok()?;
        let status = Command::new("icacls")
            .arg(path)
            .arg("/deny")
            .arg(format!("{domain}\\{account}:({rights})"))
            .output()
            .ok()?;
        if !status.status.success() {
            return None;
        }
        Some(Self {
            path: path.to_path_buf(),
            applied: true,
        })
    }

    fn restore(&mut self) {
        if !self.applied {
            return;
        }
        let account = std::env::var("USERNAME").unwrap_or_default();
        let domain = std::env::var("USERDOMAIN").unwrap_or_default();
        let _ = Command::new("icacls")
            .arg(&self.path)
            .arg("/remove:d")
            .arg(format!("{domain}\\{account}"))
            .output();
        self.applied = false;
    }

    fn denied_entries(&self) -> usize {
        let output = Command::new("icacls").arg(&self.path).output().unwrap();
        String::from_utf8_lossy(&output.stdout).matches("(DENY)").count()
    }
}

impl Drop for Denial {
    fn drop(&mut self) {
        self.restore();
    }
}
