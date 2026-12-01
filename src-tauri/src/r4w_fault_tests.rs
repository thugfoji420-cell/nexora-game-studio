//! R-4w: journal fault injection, adversarial corpus, and recovery crash campaign.
//!
//! Fault injection here is one of three kinds and every test says which:
//!
//! * **real OS fault** — a file where a directory is expected, a hard link, a
//!   sharing-denied handle, an actual NTFS junction.
//! * **injected API failure** — `delivery_journal::fault` returns an error at a
//!   named operation *inside the production code path*. It is not a real disk
//!   fault and is never described as one.
//! * **real process abort** — a child process is killed with `abort()`.
//!
//! No test here claims disk-full, power-loss or hardware behaviour.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, JournalRecord, JournalState};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

const OLD: &[u8] = b"the-previous-verified-file";
const NEWER: &[u8] = b"a-newer-file-the-user-or-another-delivery-wrote";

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

fn recover_twice(project: &Path) -> Vec<delivery_journal::RecoveryReport> {
    let first = delivery_journal::recover(project).unwrap();
    let second = delivery_journal::recover(project).unwrap();
    // A `needs_attention` delivery is deliberately re-reported, unchanged; every
    // other action is terminal and must not appear again.
    assert!(
        second.iter().all(|report| report.action == "needs_attention"),
        "recovery is not idempotent: {second:?} (first: {first:?})"
    );
    first
}

fn action(reports: &[delivery_journal::RecoveryReport]) -> String {
    reports
        .first()
        .map(|report| report.action.clone())
        .unwrap_or_else(|| "none".into())
}

/// Build a journal record for a fixture, with all paths named for `id`.
fn record(
    project: &Path,
    publication: &Path,
    id: &str,
    state: JournalState,
) -> JournalRecord {
    let target = target(project);
    let destination = assets(project);
    let master = fs::read(publication.join("clean_master.glb")).unwrap();
    JournalRecord {
        version: 1,
        delivery_id: id.into(),
        state,
        project_root: project.to_string_lossy().into_owned(),
        destination_folder: destination.to_string_lossy().into_owned(),
        target: target.to_string_lossy().into_owned(),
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

fn id_for(index: u32) -> String {
    format!("00000000-0000-4000-8000-{index:012}")
}

fn write_journal(project: &Path, record: &JournalRecord) -> PathBuf {
    fs::create_dir_all(journal_dir(project)).unwrap();
    let path = journal_dir(project).join(format!("{}.journal", record.delivery_id));
    delivery_journal::write_record_for_test(&path, record).unwrap();
    path
}

fn write_raw_journal(path: &Path, payload: &[u8]) {
    let mut body = Vec::new();
    body.extend_from_slice(delivery_journal::JOURNAL_HEADER.as_bytes());
    body.push(b'\n');
    body.extend_from_slice(format!("{:x}", Sha256::digest(payload)).as_bytes());
    body.push(b'\n');
    body.extend_from_slice(payload);
    fs::write(path, body).unwrap();
}

fn temp_for(project: &Path, id: &str, extension: &str) -> PathBuf {
    let path = assets(project).join(format!(".sword.{id}.0.{extension}.nexora-tmp"));
    fs::write(&path, b"partial").unwrap();
    path
}

fn backup_for(project: &Path, id: &str) -> PathBuf {
    let path = assets(project).join(format!("sword.{id}.glb.bak"));
    fs::write(&path, OLD).unwrap();
    path
}

fn write_new(project: &Path, publication: &Path) {
    let bytes = fs::read(publication.join("clean_master.glb")).unwrap();
    fs::write(target(project), bytes).unwrap();
}

/// Every state the delivery can leave on disk, with the action recovery must
/// take for it. Expectations are written here, before the code runs.
#[test]
fn every_supported_state_recovers_to_its_documented_action() {
    type Setup = fn(&Path, &Path, &str) -> (Option<PathBuf>, Option<PathBuf>);
    let cases: &[(JournalState, Setup, &str, &str)] = &[
        (JournalState::Planned, |_, _, _| (None, None), "aborted_before_publication", "old"),
        (
            JournalState::TempAllocated,
            |project, _, id| (Some(temp_for(project, id, "glb")), None),
            "aborted_after_temp_allocated",
            "old",
        ),
        (
            JournalState::TempVerified,
            |project, publication, id| {
                let temp = temp_for(project, id, "glb");
                fs::copy(publication.join("clean_master.glb"), &temp).unwrap();
                (Some(temp), None)
            },
            "aborted_after_verification",
            "old",
        ),
        (
            JournalState::BackupReady,
            |project, _, id| (Some(temp_for(project, id, "glb")), Some(backup_for(project, id))),
            "aborted_with_verified_backup",
            "old",
        ),
        (
            JournalState::Replacing,
            |project, publication, id| {
                fs::write(target(project), b"whatever").unwrap();
                write_new(project, publication);
                (Some(temp_for(project, id, "glb")), Some(backup_for(project, id)))
            },
            "completed_publication",
            "new",
        ),
        (
            JournalState::Published,
            |project, publication, _| {
                write_new(project, publication);
                (None, None)
            },
            "confirmed_published",
            "new",
        ),
        (
            JournalState::Committed,
            |project, publication, _| {
                write_new(project, publication);
                (None, None)
            },
            "finalized_committed",
            "new",
        ),
        (JournalState::RolledBack, |_, _, _| (None, None), "cleared_rolled_back", "old"),
        (
            JournalState::NeedsAttention,
            |_, _, _| (None, None),
            "needs_attention",
            "old",
        ),
    ];

    for (index, (state, setup, expected, destination)) in cases.iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let (publication, project) = fixture(root.path(), true);
        let id = id_for(index as u32);
        let mut record = record(&project, &publication, &id, *state);
        let (temp, backup) = setup(&project, &publication, &id);
        record.temp = temp.map(|path| path.to_string_lossy().into_owned());
        record.backup = backup.map(|path| path.to_string_lossy().into_owned());
        if *state == JournalState::NeedsAttention {
            record.note = Some("previous ambiguity".into());
        }
        write_journal(&project, &record);

        let reports = recover_twice(&project);
        assert_eq!(&action(&reports), expected, "state {state:?}: {reports:?}");
        let bytes = fs::read(target(&project)).unwrap();
        let digest = sha(&bytes);
        let publication_bytes = fs::read(publication.join("clean_master.glb")).unwrap();
        let wanted = if *destination == "new" {
            sha(&publication_bytes)
        } else {
            sha(OLD)
        };
        assert_eq!(digest, wanted, "state {state:?} left the wrong destination");
        if *state != JournalState::NeedsAttention {
            assert!(journals(&project).is_empty(), "state {state:?} kept its journal");
            assert!(leftover_temps(&project).is_empty(), "state {state:?} kept a temp");
        }
    }
}

/// Injected API failures along the delivery path. None may publish unverified
/// bytes. Failures before the publication intent leave no transaction at all;
/// failures at or after it leave the journal, because from that point the record
/// is the only evidence of the backup and of a possible replacement, and
/// recovery (not `Drop`) settles it.
#[test]
fn delivery_faults_never_publish_and_leave_no_transaction() {
    let faults = [
        "delivery_temp_create",
        "delivery_copy",
        "delivery_flush",
        "delivery_digest",
        "delivery_backup_copy",
        "delivery_backup_digest",
    ];
    for fault in faults {
        let root = tempfile::tempdir().unwrap();
        let (publication, project) = fixture(root.path(), true);
        let output = run_child(root.path(), "deliver", "", fault);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{fault} killed the child: {stdout}");
        assert!(
            stdout.contains("REFUSED"),
            "{fault} unexpectedly succeeded: {stdout}"
        );
        assert_eq!(
            fs::read(target(&project)).unwrap(),
            OLD,
            "{fault} changed the destination"
        );
        assert!(
            leftover_temps(&project).is_empty(),
            "{fault} left a temporary file"
        );
        assert!(journals(&project).is_empty(), "{fault} left a journal");
        assert!(recover_twice(&project).is_empty(), "{fault} left recovery work");
        assert!(!publication.join("clean_master.glb").with_extension("fbx").exists());
    }

    // At and after the publication intent the journal must survive the failed
    // delivery: it names the backup and the possible replacement.
    for fault in ["delivery_replace", "delivery_post_publish"] {
        let root = tempfile::tempdir().unwrap();
        let (publication, project) = fixture(root.path(), true);
        let output = run_child(root.path(), "deliver", "", fault);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("REFUSED"), "{fault}: {stdout}");
        assert_eq!(fs::read(target(&project)).unwrap(), OLD, "{fault} changed the destination");
        assert!(leftover_temps(&project).is_empty(), "{fault} left a temporary file");
        assert_eq!(journals(&project).len(), 1, "{fault} discarded the transaction record");
        let reports = recover_twice(&project);
        assert!(
            reports[0].action == "rolled_back_before_replacement"
                || reports[0].action == "restored_previous_destination",
            "{fault}: {reports:?}"
        );
        assert_eq!(fs::read(target(&project)).unwrap(), OLD, "{fault}: recovery changed the destination");
        assert!(journals(&project).is_empty(), "{fault}: recovery left the journal");
        assert_eq!(
            delivery_journal::retained_records(&project).unwrap().len(),
            1,
            "{fault}: the rollback was not retained"
        );
        assert!(!publication.join("clean_master.glb").with_extension("fbx").exists());
    }
}

#[test]
fn a_failed_rollback_keeps_the_backup_and_publishes_no_unverified_bytes() {
    // Post-publish verification fails *and* the restore fails: the destination
    // must not be left holding the rejected bytes, and the backup must remain as
    // the only copy of the previous file.
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let output = run_child(
        root.path(),
        "deliver",
        "",
        "delivery_post_publish,delivery_rollback",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("REFUSED"), "{stdout}");
    assert!(stdout.contains("not restored"), "{stdout}");
    // The rejected bytes are gone even though the restore failed. The previous
    // file survives only in the backup, which is exactly why the backup is kept.
    let destination = fs::read(target(&project)).ok();
    assert!(
        destination.is_none() || destination.as_deref() == Some(OLD),
        "the rejected bytes stayed at the destination"
    );
    let backups: Vec<PathBuf> = fs::read_dir(assets(&project))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".bak"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "the previous file's backup was lost: {backups:?}");
    assert_eq!(fs::read(&backups[0]).unwrap(), OLD);
    assert!(leftover_temps(&project).is_empty());
    // The marker is retained: it is the only record of which backup belongs to
    // this transaction, and recovery can finish the restore from it.
    assert_eq!(journals(&project).len(), 1, "the transaction record was discarded");
    let reports = recover_twice(&project);
    assert_eq!(reports[0].action, "restored_previous_destination", "{reports:?}");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD, "recovery did not restore the backup");
    assert!(journals(&project).is_empty());
    assert_eq!(delivery_journal::retained_records(&project).unwrap().len(), 1);
    let _ = publication;
}

#[test]
fn a_failed_commit_reports_failure_for_already_published_verified_bytes() {
    // Known and bounded: the bytes are published and verified, but the journal
    // commit write fails, so the caller is told the delivery failed. A retry
    // sees identical content and succeeds with "already contains this asset".
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let output = run_child(root.path(), "deliver", "", "delivery_commit");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("REFUSED"), "{stdout}");
    let bytes = fs::read(target(&project)).unwrap();
    assert_eq!(sha(&bytes), sha(&fs::read(publication.join("clean_master.glb")).unwrap()));
    // The published bytes are real, so their record must survive the failed
    // commit: recovery re-verifies the destination and only then clears it.
    assert_eq!(journals(&project).len(), 1, "the record of published bytes was discarded");
    let reports = recover_twice(&project);
    assert!(
        reports[0].action == "confirmed_published" || reports[0].action == "finalized_committed",
        "{reports:?}"
    );
    assert!(journals(&project).is_empty());
}

#[test]
fn journal_write_failures_fail_closed_before_publication() {
    for fault in ["journal_flush_fail", "journal_replace_fail"] {
        let root = tempfile::tempdir().unwrap();
        let (publication, project) = fixture(root.path(), true);
        let output = run_child(root.path(), "deliver", "", fault);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("REFUSED"), "{fault}: {stdout}");
        assert_eq!(fs::read(target(&project)).unwrap(), OLD, "{fault} changed the file");
        assert!(journals(&project).is_empty(), "{fault} left a journal");
        assert!(leftover_temps(&project).is_empty(), "{fault} left a temp");
        let _ = publication;
    }
}

#[test]
fn a_corrupt_journal_write_cannot_corrupt_the_published_bytes() {
    // Every journal write is zeroed: the journal is never usable, but the
    // artifact path is independent of it, so the published bytes are still the
    // verified ones and the record is gone afterwards.
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let output = run_child(root.path(), "deliver", "", "journal_zero_write");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("DELIVERED"), "{stdout}");
    assert_eq!(
        sha(&fs::read(target(&project)).unwrap()),
        sha(&fs::read(publication.join("clean_master.glb")).unwrap())
    );
    assert!(journals(&project).is_empty());
}

#[test]
fn a_journal_that_cannot_be_removed_is_cleared_by_a_later_recovery() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let output = run_child(root.path(), "deliver", "", "journal_remove_fail");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("REFUSED"), "{stdout}");
    assert_eq!(
        sha(&fs::read(target(&project)).unwrap()),
        sha(&fs::read(publication.join("clean_master.glb")).unwrap())
    );
    assert_eq!(journals(&project).len(), 1, "a committed record should remain");

    let reports = recover_twice(&project);
    assert!(
        reports[0].action == "finalized_committed" || reports[0].action == "confirmed_published",
        "{reports:?}"
    );
    assert!(journals(&project).is_empty());
}

#[test]
fn a_real_access_denied_journal_folder_fails_closed() {
    // Real OS fault: `.nexora` exists as a file, so the journal directory cannot
    // be created. Delivery must refuse before any temporary file exists.
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    fs::write(project.join(".nexora"), b"not a directory").unwrap();
    let output = run_child(root.path(), "deliver", "", "");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("REFUSED"), "{stdout}");
    assert!(stdout.contains("journal folder"), "{stdout}");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    assert!(leftover_temps(&project).is_empty());
    let _ = publication;
}

/// Malformed, unsupported and substituted journals. Every one must be
/// quarantined without touching the destination.
#[test]
fn malformed_and_substituted_journals_are_quarantined_without_mutation() {
    let root_root = tempfile::tempdir().unwrap();
    let other_project = root_root.path().join("other");
    fs::create_dir_all(&other_project).unwrap();

    enum Bad {
        Record(Box<dyn Fn(&Path, &Path, &str) -> JournalRecord>),
        Raw(Vec<u8>),
        RawPayload(&'static str),
        Rename(String),
        Oversized,
    }

    let cases: Vec<(&str, Bad)> = vec![
        (
            "unknown version",
            Bad::Record(Box::new(|project, publication, id| {
                let mut record = record(project, publication, id, JournalState::Planned);
                record.version = 99;
                record
            })),
        ),
        (
            "unknown state",
            Bad::RawPayload(r#"{"version":1,"delivery_id":"ID","state":"teleported"}"#.to_string().leak()),
        ),
        (
            "missing field",
            Bad::RawPayload(r#"{"version":1,"delivery_id":"ID","state":"planned"}"#.to_string().leak()),
        ),
        (
            "extra field",
            Bad::RawPayload(
                r#"{"version":1,"delivery_id":"ID","state":"planned","unexpected":true}"#
                    .to_string()
                    .leak(),
            ),
        ),
        ("invalid checksum", Bad::Raw(b"{\"version\":1}".to_vec())),
        ("truncated json", Bad::RawPayload(r#"{"version":1,"delivery_id":"ID","sta"#.to_string().leak())),
        ("invalid utf-8", Bad::Raw(vec![0xff, 0xfe, 0x00, 0x7b])),
        ("oversized", Bad::Oversized),
        ("file name does not match delivery id", Bad::Rename("ffffffff-ffff-4fff-8fff-ffffffffffff".into())),
        (
            "another project root",
            Bad::Record(Box::new(|_project, publication, id| {
                let root = publication.parent().unwrap();
                let mut record = record(root, publication, id, JournalState::Planned);
                record.project_root = root.join("elsewhere").to_string_lossy().into_owned();
                record
            })),
        ),
        (
            "traversal target",
            Bad::Record(Box::new(|project, publication, id| {
                let mut record = record(project, publication, id, JournalState::Planned);
                record.target = format!(
                    "{}\\..\\..\\..\\escape.glb",
                    assets(project).to_string_lossy()
                );
                record
            })),
        ),
    ];

    for (index, (name, bad)) in cases.into_iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let (publication, project) = fixture(root.path(), true);
        let id = id_for(100 + index as u32);
        let dir = journal_dir(&project);
        fs::create_dir_all(&dir).unwrap();

        let mut file_name = format!("{id}.journal");
        let mut record_value: Option<JournalRecord> = None;
        let mut raw: Option<Vec<u8>> = None;
        match bad {
            Bad::Record(build) => record_value = Some(build(&project, &publication, &id)),
            Bad::Raw(bytes) => raw = Some(bytes),
            Bad::RawPayload(text) => {
                raw = Some(text.replace("ID", &id).into_bytes());
                if text.contains("missing field") {
                    // (unreachable marker)
                }
            }
            Bad::Rename(name) => {
                record_value = Some(record(&project, &publication, &id, JournalState::Planned));
                file_name = format!("{name}.journal");
            }
            Bad::Oversized => {
                let mut record = record(&project, &publication, &id, JournalState::Planned);
                record.note = Some("x".repeat(70 * 1024));
                record_value = Some(record);
            }
        }
        let path = dir.join(&file_name);
        match (record_value, raw) {
            (Some(record), _) => {
                if delivery_journal::write_record_for_test(&path, &record).is_err() {
                    write_raw_journal(&path, b"{}");
                }
            }
            (None, Some(payload)) => {
                if name == "invalid checksum" {
                    let mut body = Vec::new();
                    body.extend_from_slice(delivery_journal::JOURNAL_HEADER.as_bytes());
                    body.push(b'\n');
                    body.extend_from_slice(b"0000000000000000000000000000000000000000000000000000000000000000");
                    body.push(b'\n');
                    body.extend_from_slice(&payload);
                    fs::write(&path, body).unwrap();
                } else {
                    write_raw_journal(&path, &payload);
                }
            }
            _ => unreachable!(),
        }

        let reports = delivery_journal::recover(&project).unwrap();
        let action = reports.first().map(|report| report.action.clone()).unwrap_or_default();
        assert!(
            action == "quarantined" || action == "quarantine_failed",
            "{name}: {reports:?}"
        );
        assert_eq!(fs::read(target(&project)).unwrap(), OLD, "{name} touched the destination");
        assert!(
            journals(&project).is_empty(),
            "{name} left a usable journal behind"
        );
        // Quarantine preserves evidence: the file is still there, renamed.
        let name_after = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect::<Vec<_>>();
        assert!(
            name_after.iter().any(|name| name.contains(".corrupt")),
            "{name}: quarantine left nothing: {name_after:?}"
        );
    }
}

#[test]
fn a_backup_that_does_not_match_its_record_is_never_restored() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(200);
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    fs::write(&backup, b"rogue-backup").unwrap();
    fs::remove_file(target(&project)).unwrap();
    let mut record = record(&project, &publication, &id, JournalState::Replacing);
    record.backup = Some(backup.to_string_lossy().into_owned());
    write_journal(&project, &record);

    let reports = recover_twice(&project);
    assert_eq!(action(&reports), "needs_attention", "{reports:?}");
    assert!(!target(&project).exists(), "an unverified backup was restored");
    assert!(backup.is_file(), "the only evidence of the previous file was deleted");
}

#[test]
fn a_missing_backup_is_not_invented() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(201);
    fs::remove_file(target(&project)).unwrap();
    let mut record = record(&project, &publication, &id, JournalState::Replacing);
    record.backup = Some(assets(&project).join(format!("sword.{id}.glb.bak")).to_string_lossy().into_owned());
    write_journal(&project, &record);

    let reports = recover_twice(&project);
    assert_eq!(action(&reports), "needs_attention", "{reports:?}");
    assert!(!target(&project).exists());
}

#[test]
fn a_hard_link_backup_is_removed_without_touching_the_linked_file() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(202);
    let user_file = assets(&project).join("user-library.glb");
    fs::copy(target(&project), &user_file).unwrap();
    let backup = assets(&project).join(format!("sword.{id}.glb.bak"));
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/H",
            &backup.to_string_lossy(),
            &user_file.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stdout));
    fs::remove_file(target(&project)).unwrap();
    let mut record = record(&project, &publication, &id, JournalState::Replacing);
    record.backup = Some(backup.to_string_lossy().into_owned());
    write_journal(&project, &record);

    let reports = recover_twice(&project);
    assert_eq!(action(&reports), "restored_previous_destination", "{reports:?}");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    assert_eq!(fs::read(&user_file).unwrap(), OLD, "the linked user file was damaged");
}

#[test]
fn quarantine_never_overwrites_an_earlier_quarantine() {
    let root = tempfile::tempdir().unwrap();
    let (_publication, project) = fixture(root.path(), true);
    let dir = journal_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    let id = id_for(203);
    let journal = dir.join(format!("{id}.journal"));
    fs::write(&journal, b"not a journal").unwrap();
    let earlier = dir.join(format!("{id}.journal.corrupt"));
    fs::write(&earlier, b"earlier evidence").unwrap();

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "quarantined");
    assert_eq!(fs::read(&earlier).unwrap(), b"earlier evidence");
    let quarantined = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.contains(".corrupt."))
        .count();
    assert_eq!(quarantined, 1, "the new quarantine did not get a unique name");
}

#[test]
fn recovery_crashes_are_recoverable_and_idempotent() {
    // A restore, a completion and a quarantine, each killed at its own boundary
    // and then recovered from scratch.
    for boundary in [
        "recovery_before_decision",
        "recovery_before_restore",
        "recovery_after_restore",
        "recovery_before_journal_removal",
        "recovery_quarantine",
    ] {
        for flavour in ["restore", "complete", "quarantine"] {
            // A malformed journal is rejected before any action boundary, and a
            // completed rename never reaches the restore boundaries.
            let applies = match flavour {
                "quarantine" => boundary == "recovery_quarantine",
                "complete" => {
                    boundary == "recovery_before_decision"
                        || boundary == "recovery_before_journal_removal"
                }
                _ => boundary != "recovery_quarantine",
            };
            if !applies {
                continue;
            }
            let root = tempfile::tempdir().unwrap();
            let (publication, project) = fixture(root.path(), true);
            let id = id_for(300);
            match flavour {
                "restore" => {
                    let backup = backup_for(&project, &id);
                    fs::remove_file(target(&project)).unwrap();
                    let mut record = record(&project, &publication, &id, JournalState::Replacing);
                    record.backup = Some(backup.to_string_lossy().into_owned());
                    write_journal(&project, &record);
                }
                "complete" => {
                    write_new(&project, &publication);
                    let mut record = record(&project, &publication, &id, JournalState::Replacing);
                    record.backup = Some(backup_for(&project, &id).to_string_lossy().into_owned());
                    write_journal(&project, &record);
                }
                _ => {
                    let dir = journal_dir(&project);
                    fs::create_dir_all(&dir).unwrap();
                    fs::write(dir.join(format!("{id}.journal")), b"broken").unwrap();
                }
            }

            let output = run_child(root.path(), "recover", boundary, "");
            assert!(
                !output.status.success(),
                "{boundary}/{flavour} did not kill the child"
            );
            let after_crash = fs::read(target(&project)).ok();
            if flavour == "restore" {
                assert!(after_crash.is_none() || after_crash.as_deref() == Some(OLD));
            } else if flavour == "complete" {
                let new = sha(&fs::read(publication.join("clean_master.glb")).unwrap());
                let digest = after_crash.as_deref().map(sha);
                assert!(digest.as_deref() == Some(new.as_str()) || digest.as_deref() == Some(sha(OLD).as_str()));
            }

            let reports = recover_twice(&project);
            if flavour == "quarantine" {
                assert!(
                    action(&reports) == "quarantined",
                    "{boundary}/{flavour}: {reports:?}"
                );
            } else {
                assert!(
                    action(&reports) == "restored_previous_destination"
                        || action(&reports) == "rolled_back_before_replacement"
                        || action(&reports) == "completed_publication"
                        // The rollback already completed and was retained; the
                        // crash only interrupted clearing the active journal.
                        || action(&reports) == "cleared_rolled_back",
                    "{boundary}/{flavour}: {reports:?}"
                );
            }
            let final_bytes = fs::read(target(&project)).unwrap_or_default();
            let new = sha(&fs::read(publication.join("clean_master.glb")).unwrap());
            let digest = sha(&final_bytes);
            assert!(
                digest == sha(OLD) || digest == new,
                "{boundary}/{flavour} left unverified bytes"
            );
            assert!(journals(&project).is_empty());
        }
    }
}

#[test]
fn two_recovery_processes_do_not_corrupt_a_pending_transaction() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(400);
    let mut record = record(&project, &publication, &id, JournalState::Replacing);
    record.backup = Some(backup_for(&project, &id).to_string_lossy().into_owned());
    fs::remove_file(target(&project)).unwrap();
    write_journal(&project, &record);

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
            .env("NEXORA_R4V_MODE", "recover")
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
    // Both processes either recover or are refused by the lock; neither may
    // leave the transaction half-done.
    assert!(first.status.success() || second.status.success());
    let bytes = fs::read(target(&project)).unwrap();
    assert_eq!(sha(&bytes), sha(OLD), "concurrent recovery changed the destination");
    assert!(journals(&project).is_empty());
    assert!(recover_twice(&project).is_empty());
}

#[test]
fn needs_attention_replays_without_changing_anything() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let id = id_for(401);
    let mut record = record(&project, &publication, &id, JournalState::NeedsAttention);
    record.note = Some("manual review required".into());
    write_journal(&project, &record);
    fs::write(target(&project), NEWER).unwrap();

    for _ in 0..3 {
        let reports = delivery_journal::recover(&project).unwrap();
        assert_eq!(action(&reports), "needs_attention");
        assert_eq!(fs::read(target(&project)).unwrap(), NEWER);
    }
    assert_eq!(journals(&project).len(), 1);
}
