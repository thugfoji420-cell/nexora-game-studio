//! R-4ae: full `open_project` command-orchestration harness.
//!
//! These tests call `open_project_orchestrated`, the exact function the Tauri
//! command wraps: recovery-action parsing, the repair lock and repairs, force
//! unlock, root validation, project-lock acquisition, the delivery sweep, the
//! structured result, publication and recents. Only the `tauri::State` argument
//! marshalling stays outside (it cannot be constructed without a Tauri runtime);
//! there is no second implementation.
//!
//! Concurrency cases use `std::thread::scope` and a `Barrier`, never sleeps.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, DeliveryJournal, JournalRecord, JournalState};
use crate::logging::JsonLogger;
use crate::project::{self, ProjectState};
use crate::{open_project_orchestrated, CreateProjectResult, OpenSinks, RecentProjectInfo};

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

fn record(project: &Path, id: &str) -> JournalRecord {
    JournalRecord {
        version: delivery_journal::JOURNAL_VERSION,
        delivery_id: id.into(),
        state: JournalState::TempVerified,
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

/// One command environment: a logger, the publication slot, recents and the
/// recents file. Slots are `Arc` so the ordering hook can observe the real slot.
struct Harness {
    _temp: Option<tempfile::TempDir>,
    base: PathBuf,
    logger: JsonLogger,
    log_path: PathBuf,
    current: Arc<Mutex<Option<Arc<ProjectState>>>>,
    recent: Arc<Mutex<Vec<RecentProjectInfo>>>,
    recent_path: PathBuf,
}

impl Harness {
    fn at(base: PathBuf, temp: Option<tempfile::TempDir>) -> Self {
        let log_path = base.join("app.jsonl");
        let logger = JsonLogger::new(log_path.clone()).unwrap();
        fs::create_dir_all(&base).unwrap();
        Self {
            _temp: temp,
            recent_path: base.join("recent-projects.json"),
            base,
            logger,
            log_path,
            current: Arc::new(Mutex::new(None)),
            recent: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        Self::at(base, Some(temp))
    }

    fn sinks(&self) -> OpenSinks<'_> {
        OpenSinks {
            logger: &self.logger,
            current_project: &self.current,
            recent_projects: &self.recent,
            recent_projects_path: &self.recent_path,
        }
    }

    fn open(
        &self,
        root: &Path,
        recoveries: Option<Vec<&str>>,
        force: Option<&str>,
    ) -> Result<CreateProjectResult, String> {
        open_project_orchestrated(
            root.to_string_lossy().into_owned(),
            None,
            recoveries.map(|list| list.into_iter().map(str::to_string).collect()),
            force.map(str::to_string),
            self.sinks(),
        )
    }

    fn current_root(&self) -> Option<PathBuf> {
        self.current
            .lock()
            .unwrap()
            .as_ref()
            .map(|project| project.info().root)
    }

    fn recent_roots(&self) -> Vec<PathBuf> {
        self.recent
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.root.clone())
            .collect()
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log_path).unwrap_or_default()
    }

    fn release_current(&self) {
        let previous = self.current.lock().unwrap().take();
        drop(previous);
    }
}

/// A project the command can open: created by the production API, then closed
/// so its lock is free.
fn project_at(root: &Path) -> PathBuf {
    fs::create_dir_all(assets(root)).unwrap();
    let project = ProjectState::create_scoped(root, "R4ae", None).unwrap();
    // The canonical root the production open reports (Windows prefixes it with
    // the verbatim `\\?\` form, so every assertion uses this value).
    let canonical = project.info().root;
    fs::write(target(&canonical), OLD).unwrap();
    project.close().unwrap();
    canonical
}

/// A lock file that this host cannot verify (written by another host), which is
/// the state an operator-approved force unlock is allowed to displace.
fn write_foreign_lock(root: &Path) {
    let lock = serde_json::json!({
        "pid": 4242,
        "acquired_at_ms": 1_700_000_000_000u128,
        "host": "someone",
        "machine": "another-machine",
    });
    fs::write(root.join(".nexora.lock"), serde_json::to_vec(&lock).unwrap()).unwrap();
}

fn lock_bytes(root: &Path) -> Vec<u8> {
    fs::read(root.join(".nexora.lock")).unwrap_or_default()
}

/// Installs the thread-local ordering seam. Another test running in parallel is
/// untouched (the seam is per-thread), and the guard removes it on every exit
/// path, including a panic inside the hook.
struct InstalledHook;

impl InstalledHook {
    fn install(body: impl Fn() + 'static) -> Self {
        crate::install_open_before_publication_seam(Some(Box::new(body)));
        Self
    }
}

impl Drop for InstalledHook {
    fn drop(&mut self) {
        crate::install_open_before_publication_seam(None);
    }
}

// ---------------------------------------------------------------------------
// 1-3. Clean open, and refusal without publishing.

#[test]
fn a_valid_project_opens_and_publishes_exactly_once() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    assert!(harness.current_root().is_none());

    let result = harness.open(&root, None, None).unwrap();

    assert_eq!(result.project.root, root);
    let summary = result.delivery_recovery.expect("the command always reports the sweep");
    assert!(!summary.deferred);
    assert!(summary.actions.is_empty());
    assert!(summary.error.is_none());
    assert_eq!(harness.current_root(), Some(root.clone()));
    assert_eq!(harness.recent_roots(), vec![root.clone()]);
    let logged = harness.log();
    assert_eq!(logged.matches("\"project_opened\"").count(), 1, "{logged}");
    assert!(logged.contains("nothing pending"), "{logged}");

    // Re-opening the same project is a second, still single publication.
    harness.release_current();
    harness.open(&root, None, None).unwrap();
    assert_eq!(harness.recent_roots(), vec![root]);
}

#[test]
fn a_missing_root_is_refused_and_the_current_project_is_untouched() {
    let harness = Harness::new();
    let first = project_at(&harness.base.join("first"));
    harness.open(&first, None, None).unwrap();
    let recent_before = harness.recent_roots();
    let log_before = harness.log();

    let error = harness
        .open(&harness.base.join("does-not-exist"), None, None)
        .err()
        .expect("a missing root must be refused");

    assert!(
        error.contains("invalid project root")
            || error.contains("not found")
            || error.contains("manifest error"),
        "{error}"
    );
    assert_eq!(harness.current_root(), Some(first));
    assert_eq!(harness.recent_roots(), recent_before);
    let log_after = harness.log();
    assert!(
        log_after.len() > log_before.len(),
        "the refusal was not logged"
    );
    assert!(log_after.contains("project_open_failed"), "{log_after}");
    assert_eq!(
        log_after.matches("\"project_opened\"").count(),
        1,
        "a refused open logged a successful open"
    );
}

#[test]
fn a_file_as_root_is_refused_without_publishing() {
    let harness = Harness::new();
    let file = harness.base.join("not-a-project");
    fs::write(&file, b"x").unwrap();

    let error = harness.open(&file, None, None).err().expect("a file is not a root");

    assert!(!error.is_empty());
    assert!(harness.current_root().is_none());
    assert!(harness.recent_roots().is_empty());
    assert!(!harness.base.join("recent-projects.json").exists());
}

// ---------------------------------------------------------------------------
// 4-6. Repairs (pre-open recovery actions).

#[test]
fn an_unknown_recovery_action_is_refused_before_any_open() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));

    let error = harness
        .open(&root, Some(vec!["not_a_real_action"]), None)
        .err()
        .expect("an unknown action must be refused");

    assert!(error.contains("unknown recovery action"), "{error}");
    assert!(harness.current_root().is_none());
    assert_eq!(lock_bytes(&root), b"", "the refusal claimed the project lock");
    assert!(journals(&root).is_empty());
}

#[test]
fn a_manifest_repair_opens_the_project_and_is_released_before_the_open() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let manifest = root.join("nexora.project.json");
    let original = fs::read(&manifest).unwrap();
    fs::write(&manifest, b"{ not json").unwrap();

    let result = harness
        .open(&root, Some(vec!["restore_manifest"]), None)
        .expect("the repair must make the project openable");

    assert_eq!(result.project.root, root);
    let restored = fs::read(&manifest).unwrap();
    assert_ne!(restored, b"{ not json");
    assert_eq!(harness.current_root(), Some(root.clone()));
    // The repair lock was released and the open re-claimed it for itself.
    let held: serde_json::Value = serde_json::from_slice(&lock_bytes(&root)).unwrap();
    assert_eq!(held["pid"].as_u64(), Some(std::process::id() as u64));
    assert!(
        original.len() > 0,
        "the original manifest was empty; the test proves nothing"
    );
}

#[test]
fn a_failing_repair_is_refused_and_publishes_nothing() {
    let harness = Harness::new();
    let root = harness.base.join("broken");
    fs::create_dir_all(&root).unwrap();
    // A manifest with no database: the manifest cannot be rebuilt from one.
    fs::write(root.join("nexora.project.json"), b"{ not json").unwrap();

    let error = harness
        .open(&root, Some(vec!["restore_manifest"]), None)
        .err()
        .expect("the repair must fail");

    assert!(error.contains("manifest") || error.contains("database"), "{error}");
    assert!(harness.current_root().is_none());
    assert!(harness.recent_roots().is_empty());
    assert_eq!(lock_bytes(&root), b"", "a failed repair left the lock claimed");
}

// ---------------------------------------------------------------------------
// 7-8. Force unlock permitted and refused.

#[test]
fn a_force_unlock_with_the_diagnosis_confirmation_opens_and_audits() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    write_foreign_lock(&root);
    let diagnosis = project::diagnose(&root);
    assert!(
        diagnosis.recoveries.contains(&"force_unlock".to_string()),
        "{:?}",
        diagnosis.recoveries
    );
    let confirmation = diagnosis.lock.expect("a foreign lock is reported").confirmation;

    let result = harness
        .open(&root, Some(vec!["force_unlock"]), Some(&confirmation))
        .expect("a confirmed takeover must open");

    assert_eq!(result.project.root, root);
    assert_eq!(harness.current_root(), Some(root.clone()));
    assert!(harness.log().contains("\"project_force_unlock\""), "{}", harness.log());
    // The lock now belongs to this session, not to the foreign host.
    let held: serde_json::Value = serde_json::from_slice(&lock_bytes(&root)).unwrap();
    assert_eq!(held["pid"].as_u64(), Some(std::process::id() as u64));
    assert_eq!(held["machine"].as_str().map(str::to_string), Some(whoami::hostname()));
}

#[test]
fn a_force_unlock_with_the_wrong_confirmation_is_refused() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    write_foreign_lock(&root);
    let before = lock_bytes(&root);

    let error = harness
        .open(&root, Some(vec!["force_unlock"]), Some("not-the-confirmation"))
        .err()
        .expect("a wrong confirmation must be refused");

    assert!(error.contains("not confirmed"), "{error}");
    assert!(harness.current_root().is_none());
    assert_eq!(lock_bytes(&root), before, "the foreign lock was touched");
}

#[test]
fn a_live_owner_cannot_be_displaced_even_with_force_and_the_digest() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let holder = ProjectState::open(&root).unwrap();
    let confirmation = project::diagnose(&root)
        .lock
        .expect("a live lock is reported")
        .confirmation;
    let before = lock_bytes(&root);

    let error = harness
        .open(&root, Some(vec!["force_unlock"]), Some(&confirmation))
        .err()
        .expect("a live owner must not be displaced");

    assert!(error.contains("stale lock"), "{error}");
    assert!(harness.current_root().is_none());
    assert_eq!(lock_bytes(&root), before, "the live lock was changed");
    assert!(journals(&root).is_empty());
    drop(holder);
}

// ---------------------------------------------------------------------------
// 9. Lock contention.

#[test]
fn a_project_held_by_another_session_refuses_the_open_and_keeps_the_slot() {
    let harness = Harness::new();
    let first = project_at(&harness.base.join("first"));
    harness.open(&first, None, None).unwrap();
    let second = project_at(&harness.base.join("second"));
    let holder = ProjectState::open(&second).unwrap();
    let recent_before = harness.recent_roots();

    let error = harness.open(&second, None, None).err().expect("a held lock refuses the open");

    assert!(error.contains("stale lock") || error.contains("locked"), "{error}");
    assert_eq!(harness.current_root(), Some(first), "the slot changed on a refusal");
    assert_eq!(harness.recent_roots(), recent_before);
    drop(holder);
    // The holder released the lock on drop, so the same command now succeeds.
    harness.open(&second, None, None).unwrap();
    assert_eq!(harness.current_root(), Some(second));
}

// ---------------------------------------------------------------------------
// 10-11. Pending and corrupt journals.

#[test]
fn a_pending_journal_is_recovered_before_the_project_is_published() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let id = id_for(1);
    let temp = assets(&root).join(format!("sword.{id}.nexora-tmp"));
    fs::write(&temp, NEW).unwrap();
    let mut pending = record(&root, &id);
    pending.temp = Some(temp.to_string_lossy().into_owned());
    write_journal(&root, &pending);

    let observed_empty = Arc::new(AtomicBool::new(false));
    let slot = Arc::clone(&harness.current);
    let journal_dir = delivery_journal::journal_dir(&root);
    let flag = Arc::clone(&observed_empty);
    let hook = InstalledHook::install(move || {
        assert!(
            slot.lock().unwrap().is_none(),
            "the project was published before the sweep finished"
        );
        let pending_left = fs::read_dir(&journal_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .any(|entry| {
                        entry.path().extension().and_then(|ext| ext.to_str()) == Some("journal")
                    })
            })
            .unwrap_or(false);
        assert!(!pending_left, "the sweep had not run when publication was reached");
        flag.store(true, Ordering::SeqCst);
    });

    let result = harness.open(&root, None, None).unwrap();
    drop(hook);

    assert!(observed_empty.load(Ordering::SeqCst), "the hook never ran");
    assert_eq!(
        result.delivery_recovery.unwrap().actions,
        vec![format!("aborted_after_verification:{id}")]
    );
    assert!(!temp.exists());
    assert_eq!(fs::read(target(&root)).unwrap(), OLD);
    assert_eq!(harness.current_root(), Some(root));
}

#[test]
fn a_corrupt_journal_is_quarantined_by_the_command() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let id = id_for(2);
    let dir = delivery_journal::journal_dir(&root);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{id}.journal")), b"broken").unwrap();

    let result = harness.open(&root, None, None).unwrap();

    assert_eq!(
        result.delivery_recovery.unwrap().actions,
        vec![format!("quarantined:{id}")]
    );
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(names.iter().any(|name| name.contains(".corrupt")), "{names:?}");
    assert_eq!(harness.current_root(), Some(root));
}

// ---------------------------------------------------------------------------
// 12-14. Ambiguous backup, live-delivery deferral, ACL denial.

#[test]
fn an_ambiguous_backup_is_preserved_and_surfaced_by_the_command() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let id = id_for(3);
    let backup_path = backup(&root, &id);
    let bytes = b"edited-after-the-copy".to_vec();
    fs::write(&backup_path, &bytes).unwrap();
    let journal_path = write_journal(&root, &record(&root, &id));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let result = harness.open(&root, None, None).unwrap();

    let summary = result.delivery_recovery.unwrap();
    assert_eq!(summary.actions, vec![format!("orphaned_backup_kept:{id}")]);
    assert!(summary.error.is_none());
    assert_eq!(fs::read(&backup_path).unwrap(), bytes);
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(fs::read(target(&root)).unwrap(), OLD);
}

#[test]
fn a_live_delivery_defers_and_the_next_command_open_recovers() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let id = id_for(4);
    fs::write(backup(&root, &id), OLD).unwrap();
    let journal_path = write_journal(&root, &record(&root, &id));
    let holder = DeliveryJournal::begin(
        &root,
        &target(&root),
        &assets(&root),
        &sha(NEW),
        NEW.len() as u64,
        Some(sha(OLD)),
        Some(OLD.len() as u64),
        "generic",
    )
    .unwrap();

    let deferred = harness.open(&root, None, None).unwrap().delivery_recovery.unwrap();
    assert!(deferred.deferred);
    assert!(deferred.actions.is_empty(), "{:?}", deferred.actions);
    assert!(deferred.error.is_none());
    assert!(journal_path.exists(), "a deferred open changed the marker");
    assert_eq!(fs::read(backup(&root, &id)).unwrap(), OLD);

    drop(holder);
    harness.release_current();
    let recovered = harness.open(&root, None, None).unwrap().delivery_recovery.unwrap();
    assert!(!recovered.deferred);
    assert_eq!(
        recovered.actions,
        vec![
            format!("orphaned_backup_removed:{id}"),
            format!("aborted_after_verification:{id}"),
        ]
    );
    assert!(!journal_path.exists());
  }

#[test]
fn an_acl_denied_sweep_is_an_access_error_not_a_lock_timeout() {
    let Some(root) = acl_root() else {
        eprintln!("ACL TEST NOT RUN: no disposable NEXORA_R4AE_ACL_ROOT");
        return;
    };
    let case = root.join("open-command-acl");
    let _ = fs::remove_dir_all(&case);
    fs::create_dir_all(&case).unwrap();
    let harness = Harness::at(case.clone(), None);
    let project_root = project_at(&case.join("project"));
    let id = id_for(5);
    fs::write(backup(&project_root, &id), OLD).unwrap();
    let journal_path = write_journal(&project_root, &record(&project_root, &id));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let mut denial = Denial::apply(&delivery_journal::journal_dir(&project_root), "W")
        .expect("the disposable root must accept an ACL denial");
    let result = harness.open(&project_root, None, None);
    denial.restore();
    assert_eq!(denial.denied_entries(), 0, "the ACL was not restored");

    let summary = result.unwrap().delivery_recovery.unwrap();
    let error = summary.error.expect("an ACL denial must be reported");
    assert!(
        error.contains("Access is denied") || error.contains("os error 5"),
        "{error}"
    );
    assert!(!error.starts_with(delivery_journal::LOCK_TIMEOUT), "{error}");
    assert!(summary.actions.is_empty());
    assert!(!summary.deferred);
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(fs::read(target(&project_root)).unwrap(), OLD);
    assert_eq!(harness.current_root(), Some(project_root));
    let _ = fs::remove_dir_all(&case);
}

// ---------------------------------------------------------------------------
// 15. Repeated open.

#[test]
fn repeated_command_opens_are_idempotent() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let id = id_for(6);
    let backup_path = backup(&root, &id);
    let bytes = b"edited-after-the-copy".to_vec();
    fs::write(&backup_path, &bytes).unwrap();
    let journal_path = write_journal(&root, &record(&root, &id));
    let journal_bytes = fs::read(&journal_path).unwrap();

    let first = harness.open(&root, None, None).unwrap();
    assert_eq!(
        first.delivery_recovery.unwrap().actions,
        vec![format!("orphaned_backup_kept:{id}")]
    );
    harness.release_current();
    let second = harness.open(&root, None, None).unwrap();
    assert_eq!(
        second.delivery_recovery.unwrap().actions,
        vec![format!("orphaned_backup_kept:{id}")]
    );
    assert_eq!(fs::read(&backup_path).unwrap(), bytes);
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(harness.recent_roots(), vec![root]);
}

// ---------------------------------------------------------------------------
// 16-17. Concurrency, with a barrier rather than sleeps.

#[test]
fn two_concurrent_opens_of_one_project_allow_exactly_one_session() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    let id = id_for(7);
    fs::write(backup(&root, &id), OLD).unwrap();
    let journal_path = write_journal(&root, &record(&root, &id));
    let barrier = Barrier::new(2);

    let (first, second) = thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            open_project_orchestrated(
                root.to_string_lossy().into_owned(),
                None,
                None,
                None,
                harness.sinks(),
            )
        });
        let b = scope.spawn(|| {
            barrier.wait();
            open_project_orchestrated(
                root.to_string_lossy().into_owned(),
                None,
                None,
                None,
                harness.sinks(),
            )
        });
        (a.join().unwrap(), b.join().unwrap())
    });

    let successes = usize::from(first.is_ok()) + usize::from(second.is_ok());
    assert_eq!(
        successes,
        1,
        "one session must win; results: {:?} / {:?}",
        first.as_ref().err(),
        second.as_ref().err()
    );
    let loser = first.err().or(second.err()).expect("one open must fail");
    // A racing claimant may meet the winner's half-written lock and fail closed
    // as "cannot be verified"; what must never happen is two winners.
    assert!(loser.to_lowercase().contains("lock"), "{loser}");
    assert_eq!(harness.current_root(), Some(root.clone()));
    // Exactly one sweep ran: the pending journal is recovered, not doubled.
    assert!(!journal_path.exists(), "the pending journal survived the winner");
    assert!(!backup(&root, &id).exists());
    assert_eq!(harness.log().matches("\"project_opened\"").count(), 1);
}

#[test]
fn two_concurrent_opens_of_different_projects_keep_state_and_locks_isolated() {
    let harness = Harness::new();
    let first = project_at(&harness.base.join("first"));
    let second = project_at(&harness.base.join("second"));
    let barrier = Barrier::new(2);

    let (a, b) = thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            open_project_orchestrated(
                first.to_string_lossy().into_owned(),
                None,
                None,
                None,
                harness.sinks(),
            )
        });
        let b = scope.spawn(|| {
            barrier.wait();
            open_project_orchestrated(
                second.to_string_lossy().into_owned(),
                None,
                None,
                None,
                harness.sinks(),
            )
        });
        (a.join().unwrap(), b.join().unwrap())
    });

    a.expect("the first project must open");
    b.expect("the second project must open");
    let current = harness.current_root().expect("a project is published");
    assert!(current == first || current == second, "{current:?}");
    // The retired project released its lock, so it can be opened again.
    let other = if current == first { second } else { first };
    harness.release_current();
    harness
        .open(&other, None, None)
        .expect("the retired project's lock must be released");
}

// ---------------------------------------------------------------------------
// 18-19. Publication failure and non-fatal recents/logging failure.

#[test]
fn a_publication_failure_leaves_the_previous_project_published_and_no_half_state() {
    let harness = Harness::new();
    let first = project_at(&harness.base.join("first"));
    harness.open(&first, None, None).unwrap();
    let second = project_at(&harness.base.join("second"));

    crate::arm_open_publication_fault();
    let error = harness
        .open(&second, None, None)
        .err()
        .expect("the injected publication failure must surface");

    assert!(error.contains("injected publication failure"), "{error}");
    assert_eq!(
        harness.current_root(),
        Some(first.clone()),
        "the slot was left contradictory"
    );
    assert_eq!(harness.recent_roots(), vec![first]);
    assert_eq!(harness.log().matches("\"project_opened\"").count(), 1);
    // The failed open gave its lock back; the project is openable later.
    harness.release_current();
    harness.open(&second, None, None).unwrap();
    assert_eq!(harness.current_root(), Some(second));
}

#[test]
fn a_recents_write_failure_does_not_break_the_publication() {
    let harness = Harness::new();
    let root = project_at(&harness.base.join("project"));
    // A directory where the recents file would go: the write fails, silently by
    // design — recents are a convenience, never a gate on the open.
    fs::create_dir_all(&harness.recent_path).unwrap();

    let result = harness.open(&root, None, None).unwrap();

    assert_eq!(result.project.root, root);
    assert_eq!(result.recent.len(), 1);
    assert_eq!(harness.current_root(), Some(root.clone()));
    assert_eq!(harness.recent_roots(), vec![root]);
    assert!(harness.log().contains("\"project_opened\""));
}

// ---------------------------------------------------------------------------
// Real Windows ACL denial helper (same technique as R-4y/R-4aa).

fn acl_root() -> Option<PathBuf> {
    let raw = std::env::var_os("NEXORA_R4AE_ACL_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            let marker = fs::read_to_string("C:/Temp/nexora-r4ae-root.txt").ok()?;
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
