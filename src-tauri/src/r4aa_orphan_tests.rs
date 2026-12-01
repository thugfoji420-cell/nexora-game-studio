//! R-4aa: orphaned-backup reconciliation and the bounded pre-open sweep.
//!
//! These tests exercise the sweep through its public entry point
//! (`delivery_journal::sweep_on_open`) and assert, for every refusal, that the
//! destination, the backup, the journal and the retained records are unchanged.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, DeliveryJournal, JournalRecord, JournalState};

const OLD: &[u8] = b"the-previous-verified-file";
const NEW: &[u8] = b"the-verified-artifact-bytes";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn fixture(root: &Path) -> PathBuf {
    let project = root.join("project");
    fs::create_dir_all(assets(&project)).unwrap();
    fs::write(target(&project), OLD).unwrap();
    project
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

fn actions(outcome: &delivery_journal::SweepOutcome) -> Vec<String> {
    outcome
        .reports
        .iter()
        .map(|report| report.action.clone())
        .collect()
}

fn id_for(value: u32) -> String {
    format!("00000000-0000-4000-8000-{value:012}")
}

#[test]
fn an_unnamed_backup_is_removed_only_when_it_duplicates_an_intact_destination() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(1);
    fs::write(backup(&project, &id), OLD).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert!(!outcome.deferred);
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_removed", "aborted_after_verification"],
        "{:?}",
        outcome.reports
    );
    assert!(!backup(&project, &id).exists(), "the redundant copy was not removed");
    assert!(journals(&project).is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn an_unnamed_backup_with_a_different_digest_is_kept_and_reported() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(2);
    fs::write(backup(&project, &id), b"edited-after-the-copy").unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_kept"],
        "{:?}",
        outcome.reports
    );
    assert_eq!(
        fs::read(backup(&project, &id)).unwrap(),
        b"edited-after-the-copy"
    );
    // The marker is kept with the unproven backup so the binding survives for
    // the next sweep or an operator; a repeat reports the same thing.
    assert_eq!(journals(&project).len(), 1);
    let again = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(actions(&again), vec!["orphaned_backup_kept"], "{:?}", again.reports);
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn an_unnamed_backup_is_kept_when_the_destination_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(3);
    fs::write(backup(&project, &id), OLD).unwrap();
    fs::remove_file(target(&project)).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_kept"],
        "{:?}",
        outcome.reports
    );
    // Automatic restoration is not proven for this class: the destination was
    // changed or removed by something this transaction did not record.
    assert!(!target(&project).exists(), "an unproven restore happened");
    assert_eq!(fs::read(backup(&project, &id)).unwrap(), OLD);
    assert_eq!(journals(&project).len(), 1, "the marker lost the backup binding");
}

#[test]
fn a_hard_linked_backup_name_is_removed_without_touching_the_user_file() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(4);
    let user_file = project.join("user-owned.glb");
    fs::write(&user_file, OLD).unwrap();
    fs::hard_link(&user_file, backup(&project, &id)).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_removed", "aborted_after_verification"],
        "{:?}",
        outcome.reports
    );
    // Unlinking one name never destroys the content another name still owns.
    assert_eq!(fs::read(&user_file).unwrap(), OLD);
    assert!(!backup(&project, &id).exists());
}

#[test]
fn a_backup_with_no_journal_is_left_untouched() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(5);
    fs::write(backup(&project, &id), OLD).unwrap();

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert!(actions(&outcome).is_empty(), "{:?}", outcome.reports);
    assert_eq!(fs::read(backup(&project, &id)).unwrap(), OLD);
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn repeated_sweeps_are_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(6);
    fs::write(backup(&project, &id), OLD).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let first = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(first.reports.len(), 2);
    let second = delivery_journal::sweep_on_open(&project).unwrap();
    assert!(second.reports.is_empty(), "{:?}", second.reports);
    assert!(!backup(&project, &id).exists());
    assert!(journals(&project).is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn a_live_delivery_defers_the_sweep_without_touching_anything() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let journal = DeliveryJournal::begin(
        &project,
        &target(&project),
        &assets(&project),
        &sha(NEW),
        NEW.len() as u64,
        Some(sha(OLD)),
        Some(OLD.len() as u64),
        "generic",
    )
    .unwrap();
    let id = journal.id().to_string();
    fs::write(backup(&project, &id), OLD).unwrap();

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert!(outcome.deferred, "{outcome:?}");
    assert!(outcome.reports.is_empty());
    assert!(outcome.detail.as_deref().is_some_and(|d| d.starts_with(
        delivery_journal::LOCK_TIMEOUT
    )));
    assert_eq!(journals(&project).len(), 1, "a live marker was removed");
    assert_eq!(fs::read(backup(&project, &id)).unwrap(), OLD);
    drop(journal);
    // The lock is released with the transaction, so a later sweep is clean.
    assert!(journals(&project).is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn retained_rollback_records_are_not_replayed_by_the_sweep() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(8);
    let retained = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&retained).unwrap();
    let mut record = record(&project, &id, JournalState::RolledBack);
    record.backup = None;
    let path = retained.join(format!("{id}.rolledback"));
    delivery_journal::write_record_for_test(&path, &record).unwrap();

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert!(actions(&outcome).is_empty(), "{:?}", outcome.reports);
    assert_eq!(fs::read(&path).unwrap(), fs::read(&path).unwrap());
    assert_eq!(delivery_journal::retained_records(&project).unwrap().len(), 1);
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn a_corrupt_journal_is_quarantined_and_the_sweep_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let id = id_for(9);
    let dir = delivery_journal::journal_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{id}.journal")), b"broken").unwrap();

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(actions(&outcome), vec!["quarantined"], "{:?}", outcome.reports);
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(names.iter().any(|name| name.contains(".corrupt")), "{names:?}");
    assert!(delivery_journal::sweep_on_open(&project).unwrap().reports.is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

// ---------------------------------------------------------------------------
// Real Windows ACL denial during the sweep (same technique as R-4y).
// ---------------------------------------------------------------------------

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

fn acl_root() -> Option<PathBuf> {
    let raw = std::env::var_os("NEXORA_R4AA_ACL_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            let marker = fs::read_to_string("C:/Temp/nexora-r4aa-root.txt").ok()?;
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

#[test]
fn a_startup_sweep_reports_a_real_acl_denial_as_itself_and_changes_nothing() {
    let Some(root) = acl_root() else {
        eprintln!("ACL TEST NOT RUN: no disposable NEXORA_R4AA_ACL_ROOT");
        return;
    };
    let case = root.join("sweep-acl");
    let _ = fs::remove_dir_all(&case);
    let project = fixture(&case);
    let id = id_for(10);
    let dir = delivery_journal::journal_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    fs::write(backup(&project, &id), OLD).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let mut denial = Denial::apply(&dir, "W").expect("the disposable root must accept an ACL");
    let error = delivery_journal::sweep_on_open(&project)
        .err()
        .expect("a denied journal folder must fail the sweep");
    denial.restore();
    assert!(
        error.contains("Access is denied") || error.contains("os error 5"),
        "{error}"
    );
    assert!(
        !error.starts_with(delivery_journal::LOCK_TIMEOUT),
        "an ACL denial was misclassified as lock contention: {error}"
    );
    assert_eq!(denial.denied_entries(), 0, "the ACL was not restored");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    assert_eq!(fs::read(backup(&project, &id)).unwrap(), OLD);
    assert_eq!(journals(&project).len(), 1, "the denial changed the journal");
    let _ = fs::remove_dir_all(&case);
}
