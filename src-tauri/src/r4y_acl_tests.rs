//! R-4y: genuine Windows ACL-denied tests, retention crash windows, and audit listing.
//!
//! The ACL cases change permissions only on disposable directories under
//! `NEXORA_R4Y_ACL_ROOT` (the runner points this at `C:\Temp\nexora-r4y-…\acl-tests`).
//! Every denial is removed in a drop guard, and restoration is verified.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::delivery_journal::{self, JournalRecord, JournalState};
use crate::engine_delivery;

const OLD: &[u8] = b"the-previous-verified-file";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn account() -> String {
    format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_else(|_| "UNKNOWN".into()),
        std::env::var("USERNAME").unwrap_or_else(|_| "unknown".into())
    )
}

fn acl_root() -> Option<PathBuf> {
    // The runner may pass the root as an environment variable or as this marker
    // file (some wrappers drop custom variables). Both point at a disposable
    // folder under C:\Temp.
    let raw = std::env::var_os("NEXORA_R4Y_ACL_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            let marker = fs::read_to_string("C:/Temp/nexora-r4y-root.txt").ok()?;
            Some(PathBuf::from(marker.trim()))
        });
    let Some(root) = raw else {
        eprintln!("acl_root: no root supplied (env or marker file)");
        return None;
    };
    let canonical = match fs::canonicalize(&root) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("acl_root: {} cannot be canonicalised: {error}", root.display());
            return None;
        }
    };
    let allowed: Vec<PathBuf> = [std::env::temp_dir(), PathBuf::from("C:/Temp")]
        .into_iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect();
    if !allowed.iter().any(|path| canonical.starts_with(path)) {
        eprintln!("acl_root: {} is outside the allowed temp roots", canonical.display());
        return None;
    }
    Some(canonical)
}

fn log(root: &Path, line: &str) {
    eprintln!("{line}");
    if let Some(parent) = root.parent() {
        let _ = fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("acl-log.txt"))
    {
        let _ = writeln!(file, "{line}");
    }
}

fn icacls(args: &[&str]) -> std::process::Output {
    Command::new("icacls")
        .args(args)
        .output()
        .expect("icacls should be available on Windows")
}

/// A temporary denial on one path, removed on drop.
struct Denial {
    path: PathBuf,
    user: String,
    root: PathBuf,
    applied: bool,
}

impl Denial {
    fn apply(root: &Path, path: &Path, rights: &str) -> Option<Self> {
        let user = account();
        let spec = format!("{user}:({rights})");
        let output = icacls(&[
            &path.to_string_lossy(),
            "/deny",
            &spec,
        ]);
        log(
            root,
            &format!(
                "icacls deny {rights} on {} -> rc={} {}",
                path.display(),
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout).trim()
            ),
        );
        if !output.status.success() {
            return None;
        }
        Some(Self {
            path: path.to_path_buf(),
            user,
            root: root.to_path_buf(),
            applied: true,
        })
    }

    fn restore(&mut self) {
        if !self.applied {
            return;
        }
        let output = icacls(&[
            &self.path.to_string_lossy(),
            "/remove:d",
            self.user.as_str(),
        ]);
        self.applied = false;
        let check = icacls(&[&self.path.to_string_lossy()]);
        let listing = String::from_utf8_lossy(&check.stdout).to_string();
        log(&self.root, &format!(
            "icacls restore on {} -> rc={} denied_entries_remaining={}",
            self.path.display(),
            output.status.code().unwrap_or(-1),
            listing.matches("(DENY)").count()
        ));
        assert_eq!(
            listing.matches("(DENY)").count(),
            0,
            "ACL restoration failed for {}",
            self.path.display()
        );
    }
}

impl Drop for Denial {
    fn drop(&mut self) {
        self.restore();
    }
}

fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let publication = root.join("pub");
    let project = root.join("project");
    fs::create_dir_all(&publication).unwrap();
    fs::create_dir_all(assets(&project)).unwrap();
    crate::blender_adapter::test_support::valid_publication(&publication);
    fs::write(project.join("project.godot"), b"config").unwrap();
    fs::write(assets(&project).join("sword.glb"), OLD).unwrap();
    (publication, project)
}

fn assets(project: &Path) -> PathBuf {
    project.join("assets").join("nexora")
}

fn target(project: &Path) -> PathBuf {
    assets(project).join("sword.glb")
}

fn request<'a>(
    project: &'a Path,
    publication: &'a Path,
    master: &'a Path,
    checksum: &'a str,
) -> engine_delivery::DeliveryRequest<'a> {
    engine_delivery::DeliveryRequest {
        engine: engine_delivery::Engine::Godot,
        project_root: project,
        destination: None,
        master,
        filename: "sword.glb",
        checksum,
        fbx_twin: None,
        replace_existing: true,
        evidence: engine_delivery::DeliveryEvidence::Publication(publication),
        policy: engine_delivery::DeliveryPolicy::IntegrityVerified,
    }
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

fn id_for(index: u32) -> String {
    format!("00000000-0000-4000-8000-{index:012}")
}

#[test]
fn real_windows_acl_denials_are_fail_closed_and_not_misclassified() {
    let Some(root) = acl_root() else {
        eprintln!("ACL TEST NOT RUN: NEXORA_R4Y_ACL_ROOT is not set to a disposable temp folder");
        return;
    };
    log(&root, &format!("account={} filesystem=NTFS root={}", account(), root.display()));

    // ---- 1. destination folder denies writes ---------------------------------
    let case = root.join("case1");
    let (publication, project) = fixture(&case);
    let checksum = sha(&fs::read(publication.join("clean_master.glb")).unwrap());
    let mut denial = match Denial::apply(&root, &assets(&project), "W") {
        Some(denial) => denial,
        None => {
            eprintln!("ACL TEST NOT RUN: this account cannot apply a deny ACE");
            return;
        }
    };
    let error = engine_delivery::deliver(&request(
        &project,
        &publication,
        &publication.join("clean_master.glb"),
        &checksum,
    ))
        .err()
        .expect("a denied destination folder must refuse delivery");
    log(&root, &format!("destination deny -> error={error}"));
    assert!(
        error.contains("Access is denied") || error.contains("os error 5"),
        "{error}"
    );
    assert!(!error.starts_with(delivery_journal::LOCK_TIMEOUT), "{error}");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    denial.restore();
    fs::write(assets(&project).join("probe.txt"), b"x").unwrap();
    fs::remove_file(assets(&project).join("probe.txt")).unwrap();
    drop(denial);

    // ---- 2. journal folder denies writes -------------------------------------
    let case = root.join("case2");
    let (publication, project) = fixture(&case);
    let checksum = sha(&fs::read(publication.join("clean_master.glb")).unwrap());
    let journal_dir = delivery_journal::journal_dir(&project);
    fs::create_dir_all(&journal_dir).unwrap();
    let mut denial = Denial::apply(&root, &journal_dir, "W").unwrap();
    let error = engine_delivery::deliver(&request(
        &project,
        &publication,
        &publication.join("clean_master.glb"),
        &checksum,
    ))
        .err()
        .expect("a denied journal folder must refuse delivery");
    log(&root, &format!("journal deny -> error={error}"));
    assert!(
        error.contains("Access is denied") || error.contains("os error 5"),
        "{error}"
    );
    assert!(!error.starts_with(delivery_journal::LOCK_TIMEOUT), "{error}");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    denial.restore();
    drop(denial);

    // ---- 3. active journal cannot be removed after retention ------------------
    let case = root.join("case3");
    let (publication, project) = fixture(&case);
    let id = id_for(31);
    write_journal(&project, &record(&project, &publication, &id, JournalState::Replacing));
    let journal = journals(&project).pop().unwrap();
    let mut denial = Denial::apply(&root, &journal, "DE").unwrap();
    let reports = delivery_journal::recover(&project).unwrap();
    log(&root, &format!("journal delete deny -> reports={reports:?}"));
    assert_eq!(reports[0].action, "failed", "{reports:?}");
    assert!(journal.is_file(), "the journal was removed despite the denial");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    denial.restore();
    drop(denial);
    let reports = delivery_journal::recover(&project).unwrap();
    // A denied DELETE also blocks the journal's own replace, so the rollback may
    // not have reached its terminal state before the denial. Either terminal
    // action is correct here; what matters is that nothing is lost or published.
    assert!(
        reports[0].action == "cleared_rolled_back"
            || reports[0].action == "rolled_back_before_replacement",
        "{reports:?}"
    );
    assert!(journals(&project).is_empty());
    assert!(!delivery_journal::retained_records(&project).unwrap().is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);

    // ---- 4. retained folder denies the audit record ---------------------------
    let case = root.join("case4");
    let (publication, project) = fixture(&case);
    let id = id_for(32);
    write_journal(&project, &record(&project, &publication, &id, JournalState::Replacing));
    let retained = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&retained).unwrap();
    let mut denial = Denial::apply(&root, &retained, "W").unwrap();
    let reports = delivery_journal::recover(&project).unwrap();
    log(&root, &format!("retained deny -> reports={reports:?}"));
    assert_eq!(reports[0].action, "failed", "{reports:?}");
    assert_eq!(journals(&project).len(), 1, "the active journal must be kept");
    assert!(
        delivery_journal::retained_records(&project).is_err(),
        "the audit folder must not be readable under the denial"
    );
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
    denial.restore();
    drop(denial);
    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "cleared_rolled_back", "{reports:?}");
    assert_eq!(delivery_journal::retained_records(&project).unwrap().len(), 1);

    // ---- 5. ACL denial on the lock file is not a timeout ----------------------
    let case = root.join("case5");
    let (publication, project) = fixture(&case);
    write_journal(&project, &record(&project, &publication, &id_for(33), JournalState::Planned));
    let lock = delivery_journal::journal_dir(&project).join(".delivery.lock");
    fs::write(&lock, b"").unwrap();
    let mut denial = Denial::apply(&root, &lock, "R").unwrap();
    let started = Instant::now();
    let error = delivery_journal::recover(&project).unwrap_err();
    let elapsed = started.elapsed();
    log(&root, &format!("lock ACL deny -> error={error} elapsed={}ms", elapsed.as_millis()));
    assert!(
        error.contains("could not be opened"),
        "an ACL denial was not reported as a lock-open failure: {error}"
    );
    assert!(!error.starts_with(delivery_journal::LOCK_TIMEOUT), "{error}");
    assert!(elapsed < Duration::from_secs(2), "an ACL denial waited for the timeout");
    denial.restore();
    drop(denial);
    assert_eq!(journals(&project).len(), 1, "the journal must be untouched");

    // ---- 6. a real sharing violation is still a timeout ----------------------
    let held = {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        options.open(&lock).unwrap()
    };
    let started = Instant::now();
    let error = delivery_journal::recover(&project).unwrap_err();
    let elapsed = started.elapsed();
    log(&root, &format!("sharing violation -> error={error} elapsed={}ms", elapsed.as_millis()));
    assert!(error.starts_with(delivery_journal::LOCK_TIMEOUT), "{error}");
    assert!(elapsed >= Duration::from_millis(4_000), "contention did not use the 5 s bound");
    drop(held);

    // Cleanup only the case folders, inside the disposable root. The ACL log is
    // kept as evidence.
    for case in ["case1", "case2", "case3", "case4", "case5"] {
        let _ = fs::remove_dir_all(root.join(case));
    }
}

#[test]
fn a_crash_after_retention_before_journal_removal_converges() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path());
    let id = id_for(41);
    write_journal(&project, &record(&project, &publication, &id, JournalState::Replacing));

    let output = run_child(
        root.path(),
        "recover",
        "recovery_before_journal_removal",
        "",
    );
    assert!(!output.status.success(), "the child should have been killed");

    assert_eq!(journals(&project).len(), 1);
    let pending = delivery_journal::read_journal(&journals(&project)[0]).unwrap();
    assert_eq!(pending.state, JournalState::RolledBack);
    let retained_before = delivery_journal::retained_records(&project).unwrap();
    assert_eq!(retained_before.len(), 1);
    let bytes = fs::read(&retained_before[0].path).unwrap();

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "cleared_rolled_back", "{reports:?}");
    assert!(journals(&project).is_empty());
    let retained_after = delivery_journal::retained_records(&project).unwrap();
    assert_eq!(retained_after.len(), 1);
    assert_eq!(fs::read(&retained_after[0].path).unwrap(), bytes);
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn a_foreign_valid_record_at_the_canonical_name_blocks_retention() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path());
    let id = id_for(42);
    let dir = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    let mut foreign = record(&project, &publication, &id_for(43), JournalState::RolledBack);
    foreign.delivery_id = id_for(43);
    delivery_journal::write_record_for_test(&dir.join(format!("{id}.rolledback")), &foreign).unwrap();
    write_journal(&project, &record(&project, &publication, &id, JournalState::Replacing));

    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "failed", "{reports:?}");
    assert_eq!(journals(&project).len(), 1);
    let siblings = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains(".rolledback."))
        .count();
    assert_eq!(siblings, 0, "a sibling audit record was created");
}

#[test]
fn a_retained_record_copied_from_another_project_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path());
    let other = root.path().join("other");
    fs::create_dir_all(&other).unwrap();
    let id = id_for(44);
    let dir = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    let mut record = record(&project, &publication, &id, JournalState::RolledBack);
    record.project_root = other.to_string_lossy().into_owned();
    delivery_journal::write_record_for_test(&dir.join(format!("{id}.rolledback")), &record).unwrap();

    let error = delivery_journal::retained_records(&project).unwrap_err();
    assert!(error.contains("different project"), "{error}");
}

#[test]
fn a_retained_record_under_the_wrong_name_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path());
    let dir = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    let record = record(&project, &publication, &id_for(45), JournalState::RolledBack);
    delivery_journal::write_record_for_test(&dir.join(format!("{}.rolledback", id_for(46))), &record)
        .unwrap();

    let error = delivery_journal::retained_records(&project).unwrap_err();
    assert!(error.contains("own delivery id"), "{error}");
}

#[test]
fn a_junction_retained_folder_is_refused_and_nothing_is_written_outside() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path());
    let outside = root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let retained = delivery_journal::retained_dir(&project);
    fs::create_dir_all(retained.parent().unwrap()).unwrap();
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &retained.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stdout));

    let id = id_for(48);
    write_journal(&project, &record(&project, &publication, &id, JournalState::Replacing));
    let reports = delivery_journal::recover(&project).unwrap();
    assert_eq!(reports[0].action, "failed", "{reports:?}");
    assert_eq!(journals(&project).len(), 1, "the journal must stay pending");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "a record escaped the project");
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}

#[test]
fn retained_records_are_never_replayed_by_recovery() {
    let root = tempfile::tempdir().unwrap();
    let (publication, project) = fixture(root.path());
    let id = id_for(47);
    let dir = delivery_journal::retained_dir(&project);
    fs::create_dir_all(&dir).unwrap();
    delivery_journal::write_record_for_test(
        &dir.join(format!("{id}.rolledback")),
        &record(&project, &publication, &id, JournalState::RolledBack),
    )
    .unwrap();

    assert!(delivery_journal::recover(&project).unwrap().is_empty());
    assert!(delivery_journal::recover(&project).unwrap().is_empty());
    assert_eq!(fs::read(target(&project)).unwrap(), OLD);
}
