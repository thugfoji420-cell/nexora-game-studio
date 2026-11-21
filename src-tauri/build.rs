fn main() {
    embed_test_harness_manifest();
    tauri_build::build();
}

/// Give Windows test harnesses the manifest the application already gets.
///
/// Tauri links `comctl32` symbols (`TaskDialogIndirect`) that only resolve when
/// the image's own manifest activates the Common-Controls 6.0 side-by-side
/// assembly. `tauri_build::build()` embeds that manifest into the application
/// binary, but a test harness is a separate image built from the library target
/// and gets no manifest at all — so on Windows every `cargo test` binary died
/// at load time with `STATUS_ENTRYPOINT_NOT_FOUND` (0xC0000139) before a single
/// test ran, and the previous workaround was a hand-patched binary.
///
/// The manifest is generated into `OUT_DIR` — a build artifact, not a committed
/// file — and `/MANIFEST:EMBED` merges each `/MANIFESTINPUT` fragment into the
/// image's manifest.
///
/// The flag goes through `rustc-link-arg`, not `rustc-link-arg-tests`: cargo
/// scopes the latter to declared test *targets* (`tests/`), so it never reaches
/// the unit-test harness built from `src/lib.rs` — which is exactly the binary
/// that failed to start. `rustc-link-arg` applies to every target of this
/// package, so the application binary opts back out of the linker manifest it
/// already carries as a resource (see the bin argument below) — its embedded
/// manifest stays byte-identical to what it was before this change.
fn embed_test_harness_manifest() {
    // `/MANIFESTINPUT` is an MSVC linker flag; other toolchains need nothing.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let manifest = std::path::Path::new(&out_dir).join("nexora-test-harness.manifest");
    if std::fs::write(&manifest, TEST_HARNESS_MANIFEST).is_err() {
        // A test-only convenience must never fail a release build.
        return;
    }
    // Both flags are needed: the linker rejects `/MANIFESTINPUT` without an
    // explicit `/MANIFEST:EMBED` (LNK1220), and rustc does not pass one.
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    // The application binary already carries its manifest as a resource
    // (`resource.rc`, written by tauri-build), and asking the linker to also
    // embed one makes cvtres refuse the duplicate resource (CVT1100). Bin
    // targets therefore keep their resource manifest and opt out of the
    // linker-generated one; test harnesses have no resource and take it.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
    println!("cargo:rerun-if-changed=build.rs");
}

const TEST_HARNESS_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*" />
    </dependentAssembly>
  </dependency>
</assembly>
"#;
