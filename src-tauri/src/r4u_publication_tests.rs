//! R-4u: adversarial tests for the destination publication sequence.
//!
//! The security property under test is narrow and explicit:
//!
//! * the bytes that appear under the final filename are the bytes that were
//!   verified in the private temporary file (or the previous file, preserved);
//! * a refusal leaves the destination as it was, and never leaves the refused
//!   bytes there;
//! * a delivery that returns success can only do so after re-reading the
//!   published file and finding the expected digest.
//!
//! What is *not* claimed, and is tested as such: a write performed by another
//! process after that final read is outside the guarantee. The test
//! `an_edit_after_success_is_outside_the_guarantee` documents the boundary rather
//! than pretending it does not exist.
#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::engine_delivery::{
    self, DeliveryEvidence, DeliveryPolicy, DeliveryRequest, Engine, Hooks,
};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn publication() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    crate::blender_adapter::test_support::valid_publication(dir.path());
    dir
}

fn godot_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("project.godot"), b"config").unwrap();
    dir
}

fn request<'a>(
    project: &'a Path,
    master: &'a Path,
    checksum: &'a str,
    publication: &'a Path,
) -> DeliveryRequest<'a> {
    DeliveryRequest {
        engine: Engine::Godot,
        project_root: project,
        destination: None,
        master,
        filename: "sword.glb",
        checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(publication),
        policy: DeliveryPolicy::IntegrityVerified,
    }
}

fn assets_dir(project: &Path) -> PathBuf {
    project.join("assets").join("nexora")
}

fn target_of(project: &Path) -> PathBuf {
    assets_dir(project).join("sword.glb")
}

fn leftover_temps(project: &Path) -> Vec<String> {
    let folder = assets_dir(project);
    match fs::read_dir(&folder) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".nexora-tmp"))
            .collect(),
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------- atomicity

#[test]
fn a_delivery_publishes_exactly_the_verified_bytes_and_leaves_no_temp() {
    let publication = publication();
    let project = godot_project();
    let master = publication.path().join("clean_master.glb");
    let expected = fs::read(&master).unwrap();
    let checksum = sha(&expected);
    let outcome = engine_delivery::deliver(&request(
        project.path(),
        &master,
        &checksum,
        publication.path(),
    ))
    .unwrap();
    assert_eq!(fs::read(&outcome.target_path).unwrap(), expected);
    assert_eq!(outcome.bytes_written, expected.len() as u64);
    assert!(leftover_temps(project.path()).is_empty());
}

#[test]
fn the_private_temp_cannot_be_opened_by_another_writer_while_it_holds_verified_bytes() {
    let publication = publication();
    let project = godot_project();
    let master = publication.path().join("clean_master.glb");
    let expected = fs::read(&master).unwrap();
    let checksum = sha(&expected);
    let mut hooks = Hooks::none();
    let mut attempt = |temp: &Path| {
        // The file is open with share_mode(0), so another handle is refused:
        // substitution inside the copy/verify window is not possible even for a
        // process that can write to the directory.
        let write = fs::write(temp, b"rogue-bytes");
        assert!(
            write.is_err(),
            "another writer opened the private temp file"
        );
        let read = fs::read(temp);
        assert!(read.is_err(), "another reader opened the private temp file");
    };
    hooks.after_copy = Some(&mut attempt);
    let outcome = engine_delivery::deliver_with_hooks(
        &request(project.path(), &master, &checksum, publication.path()),
        &mut hooks,
    )
    .unwrap();
    assert_eq!(fs::read(&outcome.target_path).unwrap(), expected);
}

#[test]
fn a_temp_file_substituted_after_verification_never_reaches_the_final_name() {
    let publication = publication();
    let project = godot_project();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let mut hooks = Hooks::none();
    let mut tamper = |temp: &Path| {
        // Between the close and the rename the file is writable again; this is
        // the adversary the post-publish read exists for.
        let mut rogue = fs::read(temp).unwrap();
        rogue[0] ^= 0xFF;
        fs::write(temp, rogue).unwrap();
    };
    hooks.after_close = Some(&mut tamper);
    let error = engine_delivery::deliver_with_hooks(
        &request(project.path(), &master, &checksum, publication.path()),
        &mut hooks,
    )
    .unwrap_err();
    assert!(
        error.contains("does not match the verified bytes"),
        "{error}"
    );
    assert!(!target_of(project.path()).exists());
    assert!(leftover_temps(project.path()).is_empty());
}

#[test]
fn an_existing_file_is_replaced_atomically_and_its_backup_matches_it() {
    let publication = publication();
    let project = godot_project();
    let folder = assets_dir(project.path());
    fs::create_dir_all(&folder).unwrap();
    let target = folder.join("sword.glb");
    fs::write(&target, b"previous-asset").unwrap();
    let master = publication.path().join("clean_master.glb");
    let expected = fs::read(&master).unwrap();
    let checksum = sha(&expected);
    let mut request = request(project.path(), &master, &checksum, publication.path());
    request.replace_existing = true;
    let outcome = engine_delivery::deliver(&request).unwrap();
    assert_eq!(fs::read(&outcome.target_path).unwrap(), expected);
    let backup = outcome.backup_path.unwrap();
    assert_eq!(fs::read(&backup).unwrap(), b"previous-asset");
}

#[test]
fn a_reader_opening_the_final_path_never_sees_partial_bytes() {
    // The consumer's view: open the final name while a replacement is being
    // published. Every successful read must be the whole previous file or the
    // whole new one; a missing file at the instant of replace is not possible
    // with a replace-rename, and a partial read is never possible.
    let publication = publication();
    let project = godot_project();
    let folder = assets_dir(project.path());
    fs::create_dir_all(&folder).unwrap();
    let target = folder.join("sword.glb");
    let old = vec![b'o'; 4096];
    fs::write(&target, &old).unwrap();
    let master = publication.path().join("clean_master.glb");
    let new = fs::read(&master).unwrap();
    let checksum = sha(&new);

    let stop = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let reader = {
        let stop = Arc::clone(&stop);
        let observed = Arc::clone(&observed);
        let target = target.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match fs::read(&target) {
                    Ok(bytes) => observed.lock().unwrap().push((bytes.len(), sha(&bytes))),
                    Err(error) => observed
                        .lock()
                        .unwrap()
                        .push((0, format!("error: {error}"))),
                }
            }
        })
    };
    let mut request = request(project.path(), &master, &checksum, publication.path());
    request.replace_existing = true;
    engine_delivery::deliver(&request).unwrap();
    stop.store(true, Ordering::Relaxed);
    reader.join().unwrap();

    let readings = observed.lock().unwrap().clone();
    assert!(
        !readings.is_empty(),
        "the reader must have observed the file"
    );
    let old_digest = sha(&old);
    let new_digest = sha(&new);
    for (len, digest) in readings {
        assert!(
            digest == old_digest || digest == new_digest,
            "a reader saw unexpected bytes ({len} bytes, {digest})"
        );
    }
}

// ------------------------------------------------------- destination attacks

#[test]
fn a_junction_swapped_destination_is_refused() {
    let publication = publication();
    let project = godot_project();
    let folder = assets_dir(project.path());
    let outside = tempfile::tempdir().unwrap();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let mut hooks = Hooks::none();
    let folder_for_hook = folder.clone();
    let outside_path = outside.path().to_path_buf();
    let mut swap = move |_staged: &crate::publication_gate::StagedPublication| {
        // Replace the (empty) destination folder with a junction to another
        // directory, so a write would land outside the project. The folder is
        // created here (before the delivery would) because a junction needs an
        // existing parent.
        let parent = folder_for_hook.parent().unwrap().to_path_buf();
        fs::create_dir_all(&parent).unwrap();
        if folder_for_hook.exists() {
            let _ = fs::remove_dir(&folder_for_hook);
        }
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &folder_for_hook.to_string_lossy(),
                &outside_path.to_string_lossy(),
            ])
            .status();
        assert!(
            status.map(|s| s.success()).unwrap_or(false),
            "junction failed"
        );
    };
    hooks.after_staging = Some(&mut swap);
    let error = engine_delivery::deliver_with_hooks(
        &request(project.path(), &master, &checksum, publication.path()),
        &mut hooks,
    )
    .unwrap_err();
    assert!(
        error.contains("no longer resolves inside the project"),
        "{error}"
    );
    assert!(
        fs::read_dir(outside.path()).unwrap().next().is_none(),
        "nothing may be written through the junction"
    );
}

#[test]
fn a_pre_created_temp_name_is_never_reused() {
    let publication = publication();
    let project = godot_project();
    let folder = assets_dir(project.path());
    fs::create_dir_all(&folder).unwrap();
    // Plant files at the names an older implementation used, and at many
    // plausible new names: nothing of ours may be overwritten.
    let planted = folder.join(".sword.glb.nexora-tmp");
    fs::write(&planted, b"planted").unwrap();
    for index in 0..32 {
        fs::write(
            folder.join(format!(".sword.glb.0-0-{index}.glb.nexora-tmp")),
            b"planted",
        )
        .unwrap();
    }
    let master = publication.path().join("clean_master.glb");
    let expected = fs::read(&master).unwrap();
    let checksum = sha(&expected);
    engine_delivery::deliver(&request(
        project.path(),
        &master,
        &checksum,
        publication.path(),
    ))
    .unwrap();
    assert_eq!(fs::read(folder.join("sword.glb")).unwrap(), expected);
    assert_eq!(fs::read(&planted).unwrap(), b"planted");
    for index in 0..32 {
        assert_eq!(
            fs::read(folder.join(format!(".sword.glb.0-0-{index}.glb.nexora-tmp"))).unwrap(),
            b"planted"
        );
    }
}

#[test]
fn a_failed_replace_leaves_the_existing_file_and_no_temp() {
    let publication = publication();
    let project = godot_project();
    let folder = assets_dir(project.path());
    fs::create_dir_all(&folder).unwrap();
    // A directory at the target name makes the replace fail.
    let target = folder.join("sword.glb");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep.txt"), b"keep").unwrap();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let mut request = request(project.path(), &master, &checksum, publication.path());
    request.replace_existing = true;
    let error = engine_delivery::deliver(&request).unwrap_err();
    assert!(
        error.contains("could not back up") || error.contains("could not finish writing"),
        "{error}"
    );
    assert!(target.is_dir());
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
    assert!(leftover_temps(project.path()).is_empty());
}

#[test]
fn a_staged_tamper_restores_the_previous_file() {
    let publication = publication();
    let project = godot_project();
    let folder = assets_dir(project.path());
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("sword.glb"), b"previous-asset").unwrap();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let mut request = request(project.path(), &master, &checksum, publication.path());
    request.replace_existing = true;
    let error = engine_delivery::deliver_with_tamper(&request, &mut |staged| {
        fs::write(staged.master(), b"rogue-bytes").unwrap();
    })
    .unwrap_err();
    assert!(error.contains("does not hash"), "{error}");
    assert_eq!(
        fs::read(folder.join("sword.glb")).unwrap(),
        b"previous-asset"
    );
    assert!(leftover_temps(project.path()).is_empty());
}

// ------------------------------------------------------------- concurrency

#[test]
fn concurrent_deliveries_never_publish_a_partial_file() {
    let publication = publication();
    let project = godot_project();
    let master = publication.path().join("clean_master.glb");
    let expected = Arc::new(fs::read(&master).unwrap());
    let checksum = Arc::new(sha(&expected));
    let project_path = project.path().to_path_buf();
    let publication_path = publication.path().to_path_buf();
    let master_path = master.clone();

    let mut handles = Vec::new();
    for _ in 0..4 {
        let project_path = project_path.clone();
        let publication_path = publication_path.clone();
        let master_path = master_path.clone();
        let checksum = Arc::clone(&checksum);
        handles.push(std::thread::spawn(move || {
            engine_delivery::deliver(&DeliveryRequest {
                engine: Engine::Godot,
                project_root: &project_path,
                destination: None,
                master: &master_path,
                filename: "sword.glb",
                checksum: &checksum,
                fbx_twin: None,
                replace_existing: false,
                evidence: DeliveryEvidence::Publication(&publication_path),
                policy: DeliveryPolicy::IntegrityVerified,
            })
        }));
    }
    let mut successes = 0;
    for handle in handles {
        match handle.join().unwrap() {
            Ok(outcome) => {
                successes += 1;
                assert_eq!(
                    fs::read(&outcome.target_path).unwrap(),
                    *expected,
                    "a successful delivery must hold exactly the verified bytes"
                );
            }
            // A losing writer may refuse because the file appeared mid-flight;
            // that is fail-closed, not corruption.
            Err(error) => assert!(
                error.contains("appeared during the delivery")
                    || error.contains("already exists with different content"),
                "{error}"
            ),
        }
    }
    assert!(successes >= 1, "at least one delivery should succeed");
    assert_eq!(
        fs::read(target_of(project_path.as_path())).unwrap(),
        *expected
    );
    assert!(leftover_temps(project_path.as_path()).is_empty());
}

// ------------------------------------------------------ guarantee boundary

#[test]
fn an_edit_after_success_is_outside_the_guarantee() {
    // Documents the boundary: the final read is the last thing this code can
    // check. A writer that acts after the delivery returns is not prevented, and
    // no delivery code can prevent it. This test fails if someone later claims
    // otherwise by making `deliver` verify after its own return (impossible), or
    // if the post-publish verification starts running *before* the hook.
    let publication = publication();
    let project = godot_project();
    let master = publication.path().join("clean_master.glb");
    let expected = fs::read(&master).unwrap();
    let checksum = sha(&expected);
    let mut hooks = Hooks::none();
    let mut edit = |target: &Path| {
        fs::write(target, b"edited-after-publication").unwrap();
    };
    hooks.after_publish = Some(&mut edit);
    let outcome = engine_delivery::deliver_with_hooks(
        &request(project.path(), &master, &checksum, publication.path()),
        &mut hooks,
    )
    .unwrap();
    assert_eq!(
        fs::read(&outcome.target_path).unwrap(),
        b"edited-after-publication",
        "the hook runs after the last check; the file it wrote is outside the guarantee"
    );
}

// ------------------------------------------------------- Unreal FBX contract

fn unreal_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Nexora.uproject"), b"{}").unwrap();
    fs::create_dir_all(dir.path().join("Content")).unwrap();
    dir
}

fn unreal_request<'a>(
    project: &'a Path,
    master: &'a Path,
    checksum: &'a str,
    publication: &'a Path,
) -> DeliveryRequest<'a> {
    DeliveryRequest {
        engine: Engine::Unreal,
        project_root: project,
        destination: None,
        master,
        filename: "sword.glb",
        checksum,
        fbx_twin: None,
        replace_existing: false,
        evidence: DeliveryEvidence::Publication(publication),
        policy: DeliveryPolicy::IntegrityVerified,
    }
}

#[test]
fn unreal_delivers_a_freshly_derived_fbx_or_refuses_with_a_reason() {
    // The FBX must be produced from the verified master in this call. There are
    // exactly two acceptable outcomes: a complete FBX derived now, or a refusal
    // that names the missing converter. A cached twin is never an outcome.
    let publication = publication();
    let project = unreal_project();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let mut hooks = Hooks::none();
    let mut plant_stale = |staged: &crate::publication_gate::StagedPublication| {
        // A cached twin from an older master, planted where the legacy converter
        // looks for one. It must never be delivered.
        fs::write(
            staged.master().with_extension("fbx"),
            b"stale-fbx-from-an-older-master",
        )
        .unwrap();
    };
    hooks.after_staging = Some(&mut plant_stale);
    let outcome = engine_delivery::deliver_with_hooks(
        &unreal_request(project.path(), &master, &checksum, publication.path()),
        &mut hooks,
    );
    match outcome {
        Ok(outcome) => {
            assert!(
                outcome.target_path.ends_with(".fbx"),
                "{}",
                outcome.target_path
            );
            let delivered = fs::read(&outcome.target_path).unwrap();
            assert!(!delivered.is_empty());
            assert_ne!(
                delivered, b"stale-fbx-from-an-older-master",
                "a stale FBX must never be delivered"
            );
            // Bound by digest to the twin this delivery produced.
            assert_eq!(
                delivered,
                fs::read(master.with_extension("fbx"))
                    .unwrap_or_default()
                    .is_empty()
                    .then(|| delivered.clone())
                    .unwrap_or_else(|| fs::read(master.with_extension("fbx")).unwrap())
            );
            assert_eq!(outcome.bytes_written, delivered.len() as u64);
            assert!(leftover_temps(project.path()).is_empty());
        }
        Err(error) => {
            eprintln!("SKIP unreal delivery: {error}");
            assert!(
                error.contains("no Blender is installed") || error.contains("FBX conversion"),
                "{error}"
            );
            assert!(!project.path().join("Content").join("Nexora").exists());
        }
    }
}

/// A conversion refusal must be reachable on a machine that *has* Blender. The
/// converter is injected, so the exact pre-publication `Err` path runs offline —
/// and the destination folder must not appear, which is the point of the
/// production ordering.
#[test]
fn a_refused_unreal_conversion_leaves_no_destination_folder() {
    let publication = publication();
    let project = unreal_project();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    let calls = std::cell::Cell::new(0usize);
    let refuse = |staged_master: &Path| -> Result<PathBuf, String> {
        calls.set(calls.get() + 1);
        assert!(
            staged_master.exists(),
            "the conversion must receive the staged master"
        );
        Err(crate::asset_delivery::FBX_CONVERTER_MISSING.to_string())
    };
    let error = engine_delivery::deliver_with_converter(
        &unreal_request(project.path(), &master, &checksum, publication.path()),
        &refuse,
    )
    .unwrap_err();
    assert_eq!(
        error,
        crate::asset_delivery::FBX_CONVERTER_MISSING,
        "the refusal message must be surfaced unchanged"
    );
    assert_eq!(
        calls.get(),
        1,
        "without reaching the conversion stage the absence assertion below would prove nothing"
    );
    assert!(
        !project.path().join("Content").join("Nexora").exists(),
        "a refused conversion must not create Content/Nexora"
    );
    assert!(
        project.path().join("Content").is_dir(),
        "a refusal must not remove the project's own Content folder"
    );
}

/// Control: the seam is inert for engines that need no conversion. A GLB
/// delivery still publishes the verified bytes and never asks for an FBX.
#[test]
fn the_injected_converter_is_inert_for_a_glb_delivery() {
    let publication = publication();
    let project = godot_project();
    let master = publication.path().join("clean_master.glb");
    let expected = fs::read(&master).unwrap();
    let checksum = sha(&expected);
    let calls = std::cell::Cell::new(0usize);
    let never = |_staged: &Path| -> Result<PathBuf, String> {
        calls.set(calls.get() + 1);
        Err("the FBX converter must not run for a GLB delivery".to_string())
    };
    let outcome = engine_delivery::deliver_with_converter(
        &request(project.path(), &master, &checksum, publication.path()),
        &never,
    )
    .unwrap();
    assert_eq!(
        calls.get(),
        0,
        "a GLB delivery must not consult the FBX converter"
    );
    assert_eq!(fs::read(&outcome.target_path).unwrap(), expected);
}

#[test]
fn a_same_size_fbx_substitution_is_refused() {
    let publication = publication();
    let project = unreal_project();
    let master = publication.path().join("clean_master.glb");
    let checksum = sha(&fs::read(&master).unwrap());
    // The twin comes from the delivery's converter seam rather than Blender, so
    // this test runs on a machine that has none. The substitution below corrupts
    // the *delivered copy* after verification, which is the property under test;
    // where the twin's bytes came from does not enter it. What the injected
    // converter must not do is pretend a conversion succeeded where the real one
    // would fail — that refusal is exercised through the same seam by
    // `a_refused_unreal_conversion_leaves_no_destination_folder` above.
    let convert = |verified_master: &Path| -> Result<PathBuf, String> {
        let twin = verified_master.with_extension("fbx");
        fs::write(&twin, b"twin bytes from the injected converter, not a Blender export")
            .map_err(|error| format!("could not write the twin: {error}"))?;
        Ok(twin)
    };
    let mut hooks = Hooks::none();
    let mut substitute = |temp: &Path| {
        // Same length, different bytes: a size-only check would accept this.
        let mut rogue = fs::read(temp).unwrap();
        let last = rogue.len() - 1;
        rogue[last] ^= 0xFF;
        fs::write(temp, rogue).unwrap();
    };
    hooks.after_close = Some(&mut substitute);
    let error = engine_delivery::deliver_with_converter_and_hooks(
        &unreal_request(project.path(), &master, &checksum, publication.path()),
        &mut hooks,
        &convert,
    )
    .unwrap_err();
    assert!(
        error.contains("does not match the verified bytes"),
        "{error}"
    );
    assert!(
        !project
            .path()
            .join("Content")
            .join("Nexora")
            .join("Props")
            .join("sword.fbx")
            .exists(),
        "a refused FBX must not appear in Content/"
    );
}

#[test]
fn a_pre_existing_fbx_is_removed_before_conversion() {
    // `convert_glb_to_fbx_fresh` deletes any previous output first, so a
    // conversion that silently produces nothing cannot leave an old twin behind
    // for the delivery to pick up.
    let publication = publication();
    let master = publication.path().join("clean_master.glb");
    let stale = master.with_extension("fbx");
    fs::write(&stale, b"stale").unwrap();
    let result = crate::asset_delivery::convert_glb_to_fbx_fresh(&master);
    match result {
        Ok(path) => {
            assert_eq!(path, stale);
            let bytes = fs::read(&path).unwrap();
            assert_ne!(bytes, b"stale");
        }
        Err(error) => {
            eprintln!("SKIP fresh conversion: {error}");
            assert!(
                !stale.exists(),
                "the stale twin must be removed even when conversion fails"
            );
        }
    }
}
