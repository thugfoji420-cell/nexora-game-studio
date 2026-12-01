//! R-4ab: closing the remaining material test gaps around the delivery journal.
//!
//! Faults are labelled: `injected API failure` uses `delivery_journal::fault`
//! inside the production path; `real process abort` kills a child at a named
//! boundary; `real OS fault` uses a sharing-denied handle on the destination.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, JournalRecord, JournalState};

const OLD: &[u8] = b"the-previous-verified-file";
const NEW: &[u8] = b"the-verified-artifact-bytes";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn assets(project: &Path) -> PathBuf {
    project.join("assets").join("nexora")
}

fn target(project: &Path) -> PathBuf {
    assets(project).join("sword.glb")
}

/// Same layout the R-4w child harness uses (`root/pub`, `root/project`).
fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let publication = root.join("pub");
    let project = root.join("project");
    fs::create_dir_all(&publication).unwrap();
    fs::create_dir_all(assets(&project)).unwrap();
    crate::blender_adapter::test_support::valid_publication(&publication);
    fs::write(project.join("project.godot"), b"config").unwrap();
    fs::write(target(&project), OLD).unwrap();
    (publication, project)
}

fn journal_dir(project: &Path) -> PathBuf {
    delivery_journal::journal_dir(project)
}

fn journals(project: &Path) -> Vec<PathBuf> {
    match fs::read_dir(journal_dir(project)) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("journal"))
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn leftover_temps(project: &Path) -> Vec<PathBuf> {
    match fs::read_dir(assets(project)) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".nexora-tmp"))
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn run_child(root: &Path, mode: &str, crash: &str, fault: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "r4v_journal_tests::crash_child",
            "--ignored",
            "--nocapture",
        ])
        .env("NEXORA_R4V_WORK", root)
        .env("NEXORA_R4V_MODE", mode)
        .env("NEXORA_R4V_CRASH", crash)
        .env("NEXORA_R4W_FAULT", fault)
        .output()
        .expect("the child test process should start")
}

fn id_for(value: u32) -> String {
    format!("00000000-0000-4000-8000-{value:012}")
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
    let dir = journal_dir(project);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.journal", record.delivery_id));
    delivery_journal::write_record_for_test(&path, record).unwrap();
    path
}

fn actions(outcome: &delivery_journal::SweepOutcome) -> Vec<String> {
    outcome
        .reports
        .iter()
        .map(|report| report.action.clone())
        .collect()
}

/// Injected failure of the write that would record `backup_ready`, through the
/// real delivery path in a child process. The on-disk marker must remain at
/// `temp_verified`, the backup must exist and be named by nothing, and the
/// temporary file must not leak.
#[test]
fn a_failed_backup_state_write_leaves_a_recoverable_backup_and_no_temp() {
    let root = tempfile::tempdir().unwrap();
    let (_publication, project) = fixture(root.path());
    let output = run_child(root.path(), "deliver", "", "journal_backup_state_fail");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("REFUSED"), "{stdout}");

    assert_eq!(fs::read(target(&project)).unwrap(), OLD, "the destination changed");
    assert!(leftover_temps(&project).is_empty(), "the temporary file leaked");
    let pending = journals(&project);
    assert_eq!(pending.len(), 1, "the marker was discarded");
    let record = delivery_journal::read_journal(&pending[0]).unwrap();
    assert_eq!(record.state, JournalState::TempVerified, "durable state must lag the failed write");
    let id = record.delivery_id.clone();
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    assert_eq!(fs::read(&backup).unwrap(), OLD, "the unnamed backup is missing");

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_removed", "aborted_after_verification"],
        "{:?}",
        outcome.reports
    );
    assert!(!backup.exists());
    assert!(journals(&project).is_empty());
    assert!(leftover_temps(&project).is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

/// Real process abort between orphan verification and unlink. The marker must
/// survive, so the next sweep can finish the same decision and converge.
#[test]
fn a_crash_between_orphan_verification_and_unlink_converges() {
    let root = tempfile::tempdir().unwrap();
    let (_publication, project) = fixture(root.path());
    let id = id_for(20);
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    fs::write(&backup, OLD).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let output = run_child(root.path(), "recover", "orphan_backup_before_unlink", "");
    assert!(!output.status.success(), "the child was not killed at the boundary");

    assert_eq!(fs::read(&backup).unwrap(), OLD, "the backup changed before the unlink");
    assert_eq!(journals(&project).len(), 1, "the marker was removed before the backup decision");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_removed", "aborted_after_verification"],
        "{:?}",
        outcome.reports
    );
    assert!(!backup.exists());
    assert!(journals(&project).is_empty());
    assert!(delivery_journal::sweep_on_open(&project).unwrap().reports.is_empty());
}

/// Real process abort after the unlink but before the marker removal: the
/// backup is gone, the marker remains, and the next sweep clears it without
/// inventing anything.
#[test]
fn a_crash_after_the_orphan_unlink_before_marker_removal_converges() {
    let root = tempfile::tempdir().unwrap();
    let (_publication, project) = fixture(root.path());
    let id = id_for(21);
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    fs::write(&backup, OLD).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let output = run_child(root.path(), "recover", "orphan_backup_after_unlink", "");
    assert!(!output.status.success(), "the child was not killed at the boundary");

    assert!(!backup.exists(), "the redundant backup was not removed");
    assert_eq!(journals(&project).len(), 1, "the marker must survive the crash");
    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["aborted_after_verification"],
        "{:?}",
        outcome.reports
    );
    assert!(journals(&project).is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

/// Real OS fault: the destination is held with no sharing allowed, so its
/// digest cannot be read. The backup cannot be proven redundant, so it and the
/// marker are kept; after the handle closes the same sweep converges.
#[test]
fn a_destination_held_against_reads_keeps_the_backup_and_the_marker() {
    let root = tempfile::tempdir().unwrap();
    let (_publication, project) = fixture(root.path());
    let id = id_for(22);
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    fs::write(&backup, OLD).unwrap();
    write_journal(&project, &record(&project, &id, JournalState::TempVerified));

    let held = {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        options.open(target(&project)).unwrap()
    };

    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(actions(&outcome), vec!["orphaned_backup_kept"], "{:?}", outcome.reports);
    assert_eq!(fs::read(&backup).unwrap(), OLD, "an unverifiable backup was removed");
    assert_eq!(journals(&project).len(), 1, "the marker lost the backup binding");

    drop(held);
    // The destination itself was never touched by the sweep.
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    let outcome = delivery_journal::sweep_on_open(&project).unwrap();
    assert_eq!(
        actions(&outcome),
        vec!["orphaned_backup_removed", "aborted_after_verification"],
        "{:?}",
        outcome.reports
    );
    assert!(!backup.exists());
    assert!(journals(&project).is_empty());
}

/// Unresolved recovery work is part of the sweep result, so a startup caller can
/// never receive a silently clean result while a marker still needs attention.
#[test]
fn unresolved_needs_attention_is_reported_by_every_sweep() {
    let root = tempfile::tempdir().unwrap();
    let (_publication, project) = fixture(root.path());
    let id = id_for(23);
    let mut record = record(&project, &id, JournalState::NeedsAttention);
    record.note = Some("manual review required".into());
    let path = write_journal(&project, &record);
    let before = fs::read(&path).unwrap();

    for _ in 0..2 {
        let outcome = delivery_journal::sweep_on_open(&project).unwrap();
        assert_eq!(actions(&outcome), vec!["needs_attention"], "{:?}", outcome.reports);
        assert_eq!(fs::read(&path).unwrap(), before, "the marker changed");
        assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    }
}
