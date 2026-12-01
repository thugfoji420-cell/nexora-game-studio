//! R-4z: the `Drop` fallback that removes an in-flight delivery marker.
//!
//! The `*.journal` file is the marker that a delivery is (or was) in flight.
//! The normal path removes it in `DeliveryJournal::finish`; the fallback removes
//! it when a journal is dropped without being finished. These tests pin the
//! boundary of that fallback: it may only delete a marker whose destination
//! provably never changed, and must leave every later record for `recover`.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, DeliveryJournal, JournalState};

const OLD: &[u8] = b"the-previous-verified-file";
const NEW: &[u8] = b"the-verified-artifact-bytes";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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

fn project(root: &Path, previous: bool) -> PathBuf {
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    if previous {
        fs::write(project.join("asset.glb"), OLD).unwrap();
    }
    project
}

fn begin(project: &Path, previous: bool) -> DeliveryJournal {
    DeliveryJournal::begin(
        project,
        &project.join("asset.glb"),
        project,
        &sha(NEW),
        NEW.len() as u64,
        previous.then(|| sha(OLD)),
        previous.then_some(OLD.len() as u64),
        "generic",
    )
    .unwrap()
}

#[test]
fn a_marker_dropped_before_publication_intent_is_removed() {
    let root = tempfile::tempdir().unwrap();
    let project = project(root.path(), false);
    let mut journal = begin(&project, false);
    journal
        .advance(JournalState::TempAllocated, None, None)
        .unwrap();
    drop(journal);

    assert!(
        journals(&project).is_empty(),
        "a marker that never named a destination change must not survive its delivery"
    );
    let reports = delivery_journal::recover(&project).unwrap();
    assert!(reports.is_empty(), "{reports:?}");
}

#[test]
fn a_marker_dropped_at_backup_ready_is_left_for_recovery() {
    let root = tempfile::tempdir().unwrap();
    let project = project(root.path(), true);
    let mut journal = begin(&project, true);
    let backup = project.join(format!("asset.{}.glb.bak", journal.id()));
    fs::write(&backup, OLD).unwrap();
    journal
        .advance(JournalState::BackupReady, None, Some(&backup))
        .unwrap();
    drop(journal);

    assert_eq!(
        journals(&project).len(),
        1,
        "the only record naming the backup was removed with the journal"
    );
    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "aborted_with_verified_backup", "{reports:?}");
    assert_eq!(fs::read(project.join("asset.glb")).unwrap(), OLD);
    assert!(journals(&project).is_empty());
}

#[test]
fn a_marker_dropped_after_replacement_intent_is_recovered_as_a_rollback() {
    let root = tempfile::tempdir().unwrap();
    let project = project(root.path(), true);
    let mut journal = begin(&project, true);
    journal
        .advance(JournalState::Replacing, None, None)
        .unwrap();
    drop(journal);

    assert_eq!(
        journals(&project).len(),
        1,
        "a dropped marker past the publication intent must survive"
    );
    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(
        reports[0].action, "rolled_back_before_replacement",
        "{reports:?}"
    );
    assert_eq!(fs::read(project.join("asset.glb")).unwrap(), OLD);
    assert!(journals(&project).is_empty());
    assert_eq!(delivery_journal::retained_records(&project).unwrap().len(), 1);
}

#[test]
fn a_marker_dropped_after_publication_is_kept_and_confirmed_by_recovery() {
    let root = tempfile::tempdir().unwrap();
    let project = project(root.path(), false);
    fs::write(project.join("asset.glb"), NEW).unwrap();
    let mut journal = begin(&project, false);
    journal
        .advance(JournalState::Published, None, None)
        .unwrap();
    drop(journal);

    assert_eq!(
        journals(&project).len(),
        1,
        "the only record of a published delivery was removed with the journal"
    );
    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "confirmed_published", "{reports:?}");
    assert_eq!(fs::read(project.join("asset.glb")).unwrap(), NEW);
    assert!(journals(&project).is_empty());
}

#[test]
fn a_journal_folder_junction_is_refused_and_nothing_is_written_outside() {
    let root = tempfile::tempdir().unwrap();
    let project = project(root.path(), true);
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(project.join(".nexora")).unwrap();
    let dir = delivery_journal::journal_dir(&project);
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &dir.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );

    let error = DeliveryJournal::begin(
        &project,
        &project.join("asset.glb"),
        &project,
        &sha(NEW),
        NEW.len() as u64,
        None,
        None,
        "generic",
    )
    .err()
    .expect("a junction journal folder must be refused");
    assert!(error.contains("resolves outside the project"), "{error}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert_eq!(fs::read(project.join("asset.glb")).unwrap(), OLD);
}

#[test]
fn a_marker_for_another_project_is_quarantined_and_never_acted_on() {
    let root = tempfile::tempdir().unwrap();
    let project = project(root.path(), true);
    let foreign = root.path().join("foreign");
    fs::create_dir_all(&foreign).unwrap();
    fs::create_dir_all(delivery_journal::journal_dir(&project)).unwrap();

    let id = "00000000-0000-4000-8000-0000000000aa";
    let mut record = delivery_journal::JournalRecord {
        version: delivery_journal::JOURNAL_VERSION,
        delivery_id: id.into(),
        state: JournalState::Replacing,
        project_root: foreign.to_string_lossy().into_owned(),
        destination_folder: project.to_string_lossy().into_owned(),
        target: project.join("asset.glb").to_string_lossy().into_owned(),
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
    };
    record.delivery_id = id.into();
    let path = delivery_journal::journal_dir(&project).join(format!("{id}.journal"));
    delivery_journal::write_record_for_test(&path, &record).unwrap();

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "quarantined", "{reports:?}");
    assert_eq!(fs::read(project.join("asset.glb")).unwrap(), OLD);
    assert!(journals(&project).is_empty());
    let names: Vec<String> = fs::read_dir(delivery_journal::journal_dir(&project))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name.contains(".corrupt")),
        "the foreign marker was discarded instead of quarantined: {names:?}"
    );
}
