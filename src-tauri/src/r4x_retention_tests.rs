//! R-4x: retained rollback audit records, bounded lock waiting, and lifecycle review.
//!
//! Fault injection here is either a real OS fault (a sharing-denied handle, a real
//! process abort) or an injected API failure inside the production code path.
//! No test claims disk-full, ACL or power-loss coverage.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, JournalRecord, JournalState};

const OLD: &[u8] = b"the-previous-verified-file";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn fixture(root: &Path, previous: bool) -> (PathBuf, PathBuf) {
    let publication = root.join("pub");
    let project = root.join("project");
    fs::create_dir_all(&publication).unwrap();
    fs::create_dir_all(&project).unwrap();
    crate::blender_adapter::test_support::valid_publication(&publication);
    fs::write(project.join("project.godot"), b"config").unwrap();
    if previous {
        let assets = assets(&project);
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("sword.glb"), OLD).unwrap();
    }
    (publication, project)
}

fn assets(project: &Path) -> PathBuf {
    project.join("assets").join("nexora")
}

fn target(project: &Path) -> PathBuf {
    assets(project).join("sword.glb")
}

fn id_for(index: u32) -> String {
    format!("00000000-0000-4000-8000-{index:012}")
}

fn record(project: &Path, publication: &Path, id: &str, state: JournalState) -> JournalRecord {
    let master = fs::read(publication.join("clean_master.glb")).unwrap();
    JournalRecord {
        version: 1,
        delivery_id: id.into(),
        state,
        project_root: project.to_string_lossy().into_owned(),
        destination_folder: assets(project).to_string_lossy().into_owned(),
        target: target(project).to_string_lossy().into_owned(),
        temp: None,
        backup: None,
        expected_digest: sha(&master),
        expected_size: master.len() as u64,
        previous_digest: Some(sha(OLD)),
        previous_size: Some(OLD.len() as u64),
        engine: "Godot".into(),
        created_unix: 1,
        updated_unix: 1,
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

fn hold_lock(project: &Path) -> std::fs::File {
    let dir = delivery_journal::journal_dir(project);
    fs::create_dir_all(&dir).unwrap();
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(dir.join(".delivery.lock")).unwrap()
}

#[test]
fn a_completed_rollback_leaves_an_immutable_audit_record() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(1);
    let mut journal = record(&project, &publication, &id, JournalState::Replacing);
    journal.backup = Some(assets(&project).join(format!("sword.{id}.glb.bak")).to_string_lossy().into_owned());
    fs::write(journal.backup.as_ref().unwrap(), OLD).unwrap();
    write_journal(&project, &journal);

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "rolled_back_before_replacement");
    assert!(journals(&project).is_empty(), "the active journal should be cleared");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);

    let retained = delivery_journal::retained_records(&project).unwrap();
    assert_eq!(retained.len(), 1);
    let audit = &retained[0].record;
    assert_eq!(audit.delivery_id, id);
    assert_eq!(audit.state, JournalState::RolledBack);
    assert_eq!(audit.previous_digest.as_deref(), Some(sha(OLD).as_str()));
    assert_eq!(audit.expected_digest, sha(&fs::read(publication.join("clean_master.glb")).unwrap()));
    assert!(audit.note.is_some());
    assert!(audit.updated_unix > 0);

    // Repeated recovery neither replays nor rewrites the retained record.
    let bytes = fs::read(&retained[0].path).unwrap();
    assert!(delivery_journal::recover(&project).unwrap().is_empty());
    assert_eq!(fs::read(&retained[0].path).unwrap(), bytes);
}

#[test]
fn a_restored_destination_is_also_retained() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(2);
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    fs::write(&backup, OLD).unwrap();
    fs::remove_file(target(&project)).unwrap();
    let mut journal = record(&project, &publication, &id, JournalState::Replacing);
    journal.backup = Some(backup.to_string_lossy().into_owned());
    write_journal(&project, &journal);

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "restored_previous_destination");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    let retained = delivery_journal::retained_records(&project).unwrap();
    assert_eq!(retained.len(), 1);
    assert!(retained[0].record.note.as_deref().unwrap().contains("restored"));
    assert!(journals(&project).is_empty());
}

#[test]
fn retention_failure_keeps_the_actionable_journal_and_a_later_sweep_retains_it() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(3);
    let mut journal = record(&project, &publication, &id, JournalState::Replacing);
    journal.backup = Some(assets(&project).join(format!("sword.{id}.glb.bak")).to_string_lossy().into_owned());
    write_journal(&project, &journal);

    let output = run_child(root.path(), "recover", "", "retention_write_fail");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("failed"), "retention failure was not reported: {stdout}");
    assert_eq!(journals(&project).len(), 1, "the journal must survive a failed retention");
    assert!(delivery_journal::retained_records(&project).unwrap().is_empty());

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "cleared_rolled_back", "{reports:?}");
    assert!(journals(&project).is_empty());
    assert_eq!(delivery_journal::retained_records(&project).unwrap().len(), 1);
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn a_failed_rollback_stays_pending_and_is_not_recorded_as_success() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(4);
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    fs::write(&backup, OLD).unwrap();
    fs::remove_file(target(&project)).unwrap();
    let mut journal = record(&project, &publication, &id, JournalState::Replacing);
    journal.backup = Some(backup.to_string_lossy().into_owned());
    write_journal(&project, &journal);

    let output = run_child(root.path(), "recover", "", "recovery_restore_fail");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("failed"), "{stdout}");
    assert!(delivery_journal::retained_records(&project).unwrap().is_empty());
    let pending = journals(&project);
    assert_eq!(pending.len(), 1);
    assert_eq!(
        delivery_journal::read_journal(&pending[0]).unwrap().state,
        JournalState::Replacing
    );
    assert!(!target(&project).exists());

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "restored_previous_destination");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    assert_eq!(delivery_journal::retained_records(&project).unwrap().len(), 1);
}

#[test]
fn retention_never_overwrites_an_earlier_audit_record() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(5);
    let dir = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    let earlier = dir.join(format!("{id}.rolledback"));
    let mut earlier_record = record(&project, &publication, &id, JournalState::RolledBack);
    earlier_record.note = Some("an earlier audit record".into());
    delivery_journal::write_record_for_test(&earlier, &earlier_record).unwrap();
    let earlier_bytes = fs::read(&earlier).unwrap();

    let mut journal = record(&project, &publication, &id, JournalState::Replacing);
    journal.backup = Some(assets(&project).join(format!("sword.{id}.glb.bak")).to_string_lossy().into_owned());
    write_journal(&project, &journal);

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "rolled_back_before_replacement");
    assert_eq!(fs::read(&earlier).unwrap(), earlier_bytes, "the earlier record was overwritten");
    assert!(journals(&project).is_empty());
}

#[test]
fn a_corrupt_audit_record_is_reported_and_never_replaced() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(6);
    let dir = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    let corrupt = dir.join(format!("{id}.rolledback"));
    fs::write(&corrupt, b"not a valid audit record").unwrap();

    let mut journal = record(&project, &publication, &id, JournalState::Replacing);
    journal.backup = Some(assets(&project).join(format!("sword.{id}.glb.bak")).to_string_lossy().into_owned());
    write_journal(&project, &journal);

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "failed", "{reports:?}");
    assert_eq!(fs::read(&corrupt).unwrap(), b"not a valid audit record");
    assert_eq!(journals(&project).len(), 1, "the pending journal must be kept");
    let error = delivery_journal::retained_records(&project).unwrap_err();
    assert!(error.contains("not valid"), "{error}");
}

#[test]
fn the_lock_timeout_is_machine_readable_and_permits_no_mutation() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let _held = hold_lock(&project);

    let started = Instant::now();
    let error = delivery_journal::recover(&project).unwrap_err();
    let elapsed = started.elapsed();
    assert!(error.starts_with(delivery_journal::LOCK_TIMEOUT), "{error}");
    eprintln!("MEASURED lock timeout after {} ms", elapsed.as_millis());
    assert!(
        elapsed >= Duration::from_millis(4_000) && elapsed <= Duration::from_millis(8_000),
        "the wait was {} ms, not the documented 5 s bound",
        elapsed.as_millis()
    );
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    assert!(journals(&project).is_empty());

    // A delivery is refused the same way, and again changes nothing.
    let started = Instant::now();
    let output = run_child(root.path(), "deliver", "", "");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("REFUSED"), "{stdout}");
    assert!(stdout.contains(delivery_journal::LOCK_TIMEOUT), "{stdout}");
    assert!(started.elapsed() <= Duration::from_millis(10_000));
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    assert!(journals(&project).is_empty());
    let _ = publication;
}

#[test]
fn a_delivery_acquires_the_lock_after_the_holder_releases_it() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let held = hold_lock(&project);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(held);
    });

    let output = run_child(root.path(), "deliver", "", "");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("DELIVERED"), "{stdout}");
    assert_eq!(
        sha(&fs::read(target(&project)).unwrap()),
        sha(&fs::read(publication.join("clean_master.glb")).unwrap())
    );
    assert!(journals(&project).is_empty());
}

#[test]
fn two_competing_deliveries_serialise_without_mixing_files() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let child = std::env::current_exe().unwrap();
    let spawn = || {
        Command::new(&child)
            .args([
                "--exact",
                "r4v_journal_tests::crash_child",
                "--ignored",
                "--nocapture",
            ])
            .env("NEXORA_R4V_WORK", root.path())
            .env("NEXORA_R4V_MODE", "deliver")
            .env("NEXORA_R4V_CRASH", "")
            .env("NEXORA_R4W_FAULT", "")
            .output()
            .unwrap()
    };
    let (first, second) = std::thread::scope(|scope| {
        let a = scope.spawn(spawn);
        let b = scope.spawn(spawn);
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(String::from_utf8_lossy(&first.stdout).contains("DELIVERED"));
    assert!(String::from_utf8_lossy(&second.stdout).contains("DELIVERED"));
    assert_eq!(
        sha(&fs::read(target(&project)).unwrap()),
        sha(&fs::read(publication.join("clean_master.glb")).unwrap())
    );
    assert!(journals(&project).is_empty());
}

#[test]
fn a_process_abort_releases_the_lock_for_the_next_delivery() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let aborted = run_child(root.path(), "deliver", "journal_write", "");
    assert!(!aborted.status.success(), "the child should have been killed");

    let started = Instant::now();
    let output = run_child(root.path(), "deliver", "", "");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("DELIVERED"), "{stdout}");
    assert!(
        started.elapsed() < Duration::from_millis(4_000),
        "the next delivery waited for the timeout instead of acquiring the released lock"
    );
    assert_eq!(
        sha(&fs::read(target(&project)).unwrap()),
        sha(&fs::read(publication.join("clean_master.glb")).unwrap())
    );
}
