//! R-4v: crash journal, real process termination, and recovery.
//!
//! The child process is the test binary itself, re-launched with
//! `NEXORA_R4V_CRASH` naming a boundary. `crash_boundary` aborts the process
//! there (no unwinding, no `Drop`), so everything the parent sees afterwards is
//! exactly what a killed process left on disk.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, JournalState};
use crate::engine_delivery::{self, DeliveryEvidence, DeliveryPolicy, DeliveryRequest, Engine};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

const OLD_BYTES: &[u8] = b"previous-sword-bytes";

/// A disposable project plus publication fixture. `previous` plants the file a
/// replacement would overwrite.
fn fixture(root: &Path, previous: bool) -> (PathBuf, PathBuf) {
    let publication = root.join("pub");
    let project = root.join("project");
    fs::create_dir_all(&publication).unwrap();
    fs::create_dir_all(&project).unwrap();
    crate::blender_adapter::test_support::valid_publication(&publication);
    fs::write(project.join("project.godot"), b"config").unwrap();
    if previous {
        let assets = project.join("assets").join("nexora");
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("sword.glb"), OLD_BYTES).unwrap();
    }
    (publication, project)
}

fn master_bytes(publication: &Path) -> Vec<u8> {
    fs::read(publication.join("clean_master.glb")).unwrap()
}

fn master(publication: &Path) -> PathBuf {
    publication.join("clean_master.glb")
}

fn request<'a>(
    project: &'a Path,
    publication: &'a Path,
    master: &'a Path,
    checksum: &'a str,
) -> DeliveryRequest<'a> {
    DeliveryRequest {
        engine: Engine::Godot,
        project_root: project,
        destination: None,
        master,
        filename: "sword.glb",
        checksum,
        fbx_twin: None,
        replace_existing: true,
        evidence: DeliveryEvidence::Publication(publication),
        policy: DeliveryPolicy::IntegrityVerified,
    }
}

fn target(project: &Path) -> PathBuf {
    project.join("assets").join("nexora").join("sword.glb")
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

fn temps(project: &Path) -> Vec<PathBuf> {
    match fs::read_dir(project.join("assets").join("nexora")) {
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

fn run_child(root: &Path, mode: &str, crash: &str) -> std::process::Output {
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
        .output()
        .expect("the child test process should start")
}

/// The child re-entry point. With `NEXORA_R4V_MODE=recover` it runs recovery and
/// exits; otherwise it performs a real delivery that aborts at the named
/// boundary, or completes normally when the boundary does not match.
// engine: free reason=child re-entry point, re-invoked by its parent test through NEXORA_R4V_*
#[test]
#[ignore]
pub(crate) fn crash_child() {
    let root = PathBuf::from(std::env::var("NEXORA_R4V_WORK").unwrap());
    let mode = std::env::var("NEXORA_R4V_MODE").unwrap_or_default();
    let publication = root.join("pub");
    let project = root.join("project");

    if mode == "recover" {
        let reports = delivery_journal::recover(&project).unwrap();
        println!("RECOVERED {reports:?}");
        return;
    }

    let master = publication.join("clean_master.glb");
    let bytes = fs::read(&master).unwrap();
    let checksum = sha(&bytes);
    let result = engine_delivery::deliver(&request(&project, &publication, &master, &checksum));
    match result {
        Ok(outcome) => println!("DELIVERED {}", outcome.target_path),
        Err(error) => println!("REFUSED {error}"),
    }
}

fn recover_twice(project: &Path) -> Vec<delivery_journal::RecoveryReport> {
    let first = delivery_journal::recover(project).unwrap();
    let second = delivery_journal::recover(project).unwrap();
    assert!(second.is_empty(), "recovery is not idempotent: {second:?}");
    first
}

const BOUNDARIES: &[&str] = &[
    "before_journal",
    "journal_write",
    "journal_replace",
    "temp_created",
    "temp_verified",
    "backup_ready",
    "before_replace",
    "after_replace",
    "after_publish_verified",
    "committed",
];

#[test]
fn a_real_crash_at_every_publication_boundary_recovers_to_a_verified_state() {
    let old_digest = sha(OLD_BYTES);
    for boundary in BOUNDARIES {
        let root = tempfile::tempdir().unwrap();
        let (publication, project) = fixture(root.path(), true);
        let new_digest = sha(&master_bytes(&publication));

        let output = run_child(root.path(), "deliver", boundary);
        assert!(
            !output.status.success(),
            "the child was expected to die at {boundary}: {:?}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );

        // What a killed process left behind: the destination is the old file,
        // the new file, or absent — never a partial artifact.
        let after_crash = fs::read(target(&project));
        if let Ok(bytes) = after_crash.as_ref() {
            let digest = sha(bytes);
            assert!(
                digest == old_digest || digest == new_digest,
                "crash at {boundary} left unverified bytes at the destination"
            );
        }

        let reports = recover_twice(&project);
        let bytes = fs::read(target(&project))
            .unwrap_or_else(|error| panic!("no destination after recovery at {boundary}: {error}"));
        let digest = sha(&bytes);
        assert!(
            digest == old_digest || digest == new_digest,
            "recovery at {boundary} left {digest} at the destination: {reports:?}"
        );
        assert!(
            !reports.iter().any(|report| report.action == "quarantined"),
            "recovery at {boundary} failed to act: {reports:?}"
        );
        assert!(
            journals(&project).is_empty(),
            "a journal survived recovery at {boundary}"
        );
        assert!(
            temps(&project).is_empty(),
            "a temporary file survived recovery at {boundary}: {:?}",
            temps(&project)
        );
    }
}

#[test]
fn recovery_never_publishes_bytes_that_were_verified_but_never_intended() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let new_digest = sha(&master_bytes(&publication));
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());

    // The temporary file exists and is exactly the new artifact, but the
    // publication was never recorded as intended: recovery must discard it.
    assert_eq!(temps(&project).len(), 1);
    let reports = recover_twice(&project);
    assert!(temps(&project).is_empty());
    assert_eq!(sha(&fs::read(target(&project)).unwrap()), sha(OLD_BYTES));
    assert_ne!(sha(&fs::read(target(&project)).unwrap()), new_digest);
    assert!(reports[0].action.starts_with("aborted"), "{reports:?}");
}

#[test]
fn recovery_confirms_a_rename_that_already_happened() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let new_digest = sha(&master_bytes(&publication));
    assert!(!run_child(root.path(), "deliver", "after_replace")
        .status
        .success());
    assert_eq!(sha(&fs::read(target(&project)).unwrap()), new_digest);

    let reports = recover_twice(&project);
    assert_eq!(reports[0].action, "completed_publication");
    assert_eq!(sha(&fs::read(target(&project)).unwrap()), new_digest);
}

#[test]
fn recovery_restores_the_verified_backup_when_the_destination_vanished() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "before_replace")
        .status
        .success());
    // Simulate the worst case: the rename started and the destination is gone.
    fs::remove_file(target(&project)).unwrap();

    let reports = recover_twice(&project);
    assert_eq!(reports[0].action, "restored_previous_destination");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD_BYTES);
}

#[test]
fn recovery_refuses_an_ambiguous_destination_instead_of_guessing() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "before_replace")
        .status
        .success());
    fs::write(target(&project), b"neither-the-old-nor-the-new").unwrap();

    let first = delivery_journal::recover(&project).unwrap();
    assert_eq!(first[0].action, "needs_attention", "{first:?}");
    assert_eq!(
        fs::read(target(&project)).unwrap(),
        b"neither-the-old-nor-the-new"
    );
    // Idempotent in the sense that matters: repeated runs change nothing.
    let second = delivery_journal::recover(&project).unwrap();
    assert_eq!(second[0].action, "needs_attention");
    assert_eq!(
        fs::read(target(&project)).unwrap(),
        b"neither-the-old-nor-the-new"
    );
}

#[test]
fn a_truncated_journal_is_quarantined_and_nothing_is_changed() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());
    let journal = journals(&project)[0].clone();
    let bytes = fs::read(&journal).unwrap();
    fs::write(&journal, &bytes[..bytes.len() / 2]).unwrap();

    let reports = recover_twice(&project);
    assert_eq!(reports[0].action, "quarantined");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD_BYTES);
    let quarantined = journal.with_file_name(format!(
        "{}.corrupt",
        journal.file_name().unwrap().to_string_lossy()
    ));
    assert!(quarantined.is_file());
}

#[test]
fn an_unknown_journal_version_is_quarantined() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());
    let journal = journals(&project)[0].clone();
    let text = fs::read_to_string(&journal).unwrap();
    let rewritten = text.replacen("NEXORA-DELIVERY-JOURNAL/1", "NEXORA-DELIVERY-JOURNAL/99", 1);
    fs::write(&journal, rewritten).unwrap();

    let reports = recover_twice(&project);
    assert_eq!(reports[0].action, "quarantined");
    assert!(reports[0]
        .detail
        .contains("unknown or unsupported journal header"));
    assert_eq!(fs::read(target(&project)).unwrap(), OLD_BYTES);
}

#[test]
fn a_stale_journal_cannot_touch_a_newer_destination() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());
    fs::write(target(&project), b"a-newer-delivery-or-user-edit").unwrap();

    let reports = recover_twice(&project);
    assert!(reports[0].action.starts_with("aborted"), "{reports:?}");
    assert_eq!(
        fs::read(target(&project)).unwrap(),
        b"a-newer-delivery-or-user-edit"
    );
}

#[test]
fn a_junction_swapped_destination_is_refused_by_recovery() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());

    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let assets = project.join("assets").join("nexora");
    fs::write(&assets.join("sword.glb"), OLD_BYTES).unwrap();
    fs::remove_dir_all(&assets).unwrap();
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &assets.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "quarantined", "{reports:?}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn unrelated_files_and_foreign_temporaries_are_never_deleted() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());
    let assets = project.join("assets").join("nexora");
    let keep = assets.join("keep.txt");
    fs::write(&keep, b"user data").unwrap();
    let foreign = assets.join(".sword.glb.someone-else-0.glb.nexora-tmp");
    fs::write(&foreign, b"not ours").unwrap();

    let reports = recover_twice(&project);
    assert!(reports[0].action.starts_with("aborted"), "{reports:?}");
    assert_eq!(fs::read(&keep).unwrap(), b"user data");
    assert_eq!(fs::read(&foreign).unwrap(), b"not ours");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD_BYTES);
}

#[test]
fn a_second_recovery_process_cannot_act_concurrently() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "temp_verified")
        .status
        .success());

    let dir = delivery_journal::journal_dir(&project);
    let lock_path = dir.join(".delivery.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let held = options.open(&lock_path).unwrap();
    let error = delivery_journal::recover(&project).unwrap_err();
    assert!(
        error.starts_with(delivery_journal::LOCK_TIMEOUT),
        "the lock result is not machine-readable: {error}"
    );
    drop(held);

    let reports = recover_twice(&project);
    assert!(reports[0].action.starts_with("aborted"), "{reports:?}");
}

#[test]
fn a_crash_during_recovery_is_itself_recoverable() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "before_replace")
        .status
        .success());

    let output = run_child(root.path(), "recover", "recovery_before_decision");
    assert!(
        !output.status.success(),
        "the recovery child should have died"
    );

    let reports = recover_twice(&project);
    assert!(
        reports[0].action == "rolled_back_before_replacement",
        "{reports:?}"
    );
    assert_eq!(fs::read(target(&project)).unwrap(), OLD_BYTES);
}

#[test]
fn a_successful_delivery_leaves_no_journal_behind() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), false);
    let bytes = master_bytes(&publication);
    let checksum = sha(&bytes);
    let outcome = engine_delivery::deliver(&request(
        &project,
        &publication,
        &master(&publication),
        &checksum,
    ))
    .unwrap();
    assert_eq!(outcome.bytes_written, bytes.len() as u64);
    assert_eq!(fs::read(target(&project)).unwrap(), bytes);
    assert!(journals(&project).is_empty());
    assert!(temps(&project).is_empty());
}

#[test]
fn the_journal_binds_the_expected_digest_and_the_previous_destination() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    let publication_bytes = master_bytes(&publication);
    assert!(!run_child(root.path(), "deliver", "backup_ready")
        .status
        .success());

    let journal = journals(&project).pop().unwrap();
    let record = delivery_journal::read_journal(&journal).unwrap();
    assert_eq!(record.state, JournalState::BackupReady);
    assert_eq!(record.expected_digest, sha(&publication_bytes));
    assert_eq!(record.expected_size, publication_bytes.len() as u64);
    assert_eq!(
        record.previous_digest.as_deref(),
        Some(sha(OLD_BYTES).as_str())
    );
    assert_eq!(record.previous_size, Some(OLD_BYTES.len() as u64));
    assert!(record
        .backup
        .as_deref()
        .is_some_and(|backup| backup.contains(&record.delivery_id)));
    assert!(record
        .temp
        .as_deref()
        .is_some_and(|temp| temp.contains(&record.delivery_id)));
}

#[test]
fn a_destination_change_after_the_backup_keeps_the_backup_and_refuses_to_act() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path(), true);
    assert!(!run_child(root.path(), "deliver", "backup_ready")
        .status
        .success());
    let journal = journals(&project).pop().unwrap();
    let record = delivery_journal::read_journal(&journal).unwrap();
    let backup = PathBuf::from(record.backup.clone().unwrap());
    assert!(backup.is_file());

    fs::write(target(&project), b"edited-after-the-backup").unwrap();
    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "needs_attention", "{reports:?}");
    assert!(
        backup.is_file(),
        "the only copy of the previous file was deleted"
    );
    assert_eq!(
        fs::read(target(&project)).unwrap(),
        b"edited-after-the-backup"
    );
}
