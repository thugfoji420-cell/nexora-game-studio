//! REA ("Reverse Engineer Anything", npm package `rea-agents`) integration.
//!
//! REA is an open-source (MIT) reverse-engineering toolkit that runs fully
//! locally: JavaScript/Electron apps, .NET assemblies, Android APKs, Unity
//! IL2CPP metadata, Godot PCK archives, websites and — with an existing
//! Hopper/Ghidra/IDA install — native binaries. Nexora drives it through the
//! code agent's approval-gated `run_command` step, so every REA command the
//! model proposes is still shown to the user before it runs. This module
//! detects the local CLI so the UI can show whether REA is ready.

use serde::{Deserialize, Serialize};
use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// What the UI needs to know about the local REA installation. Serialized
/// camelCase like every other cross-boundary DTO.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaStatus {
    /// The `rea` CLI answered a version probe.
    pub available: bool,
    /// Parsed version, e.g. "1.4.2".
    pub version: Option<String>,
    /// Node.js is installed — REA requires Node 22.19+/24.11+/26+.
    pub node_available: bool,
    pub npm_available: bool,
    /// Exact next step when REA is missing.
    pub install_hint: String,
}

/// First semver-looking token of a `--version` reply ("rea 1.4.2", "v22.19.0"
/// -> "22.19.0"). Anything without a dotted numeric token is not a version.
pub fn parse_version_output(stdout: &str) -> Option<String> {
    stdout.split_whitespace().find_map(|token| {
        let trimmed = token.trim().trim_start_matches('v');
        let mut parts = trimmed.split('.');
        let first = parts.next()?;
        let second = parts.next()?;
        let rest_valid = parts
            .clone()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        (!first.is_empty()
            && first.chars().all(|c| c.is_ascii_digit())
            && !second.is_empty()
            && second.chars().all(|c| c.is_ascii_digit())
            && rest_valid)
            .then(|| trimmed.to_string())
    })
}

/// Executable names worth trying for a tool CLI on this platform. Windows
/// PATH lookup needs the suffix — npm installs ship `name.cmd`, which plain
/// `Command::new(name)` cannot spawn (this hid a real REA install behind a
/// "not installed" status). Unix keeps the bare name.
fn tool_candidate_names(executable: &str) -> Vec<String> {
    if cfg!(windows) {
        [".exe", ".cmd", ".bat", ".com"]
            .iter()
            .map(|ext| format!("{executable}{ext}"))
            .chain(std::iter::once(executable.to_string()))
            .collect()
    } else {
        vec![executable.to_string()]
    }
}

/// Run `executable args` with a hard deadline and drained output. Returns
/// `None` when no candidate name can be spawned (CLI missing) or the run
/// exceeds the deadline (killed). Stdout/stderr are drained while the
/// process runs, so an analysis report larger than a pipe buffer can never
/// deadlock the poll loop.
fn run_tool(
    executable: &str,
    args: &[&str],
    capture_stderr: bool,
    deadline: Duration,
) -> Option<std::process::Output> {
    for candidate in tool_candidate_names(executable) {
        let mut command = Command::new(&candidate);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(if capture_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: tool probes must never flash a console.
            command.creation_flags(0x0800_0000);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            // Not this candidate name — try the next PATHEXT shape.
            Err(_) => continue,
        };
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = stdout_pipe.map(|mut pipe| {
            thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = std::io::Read::read_to_end(&mut pipe, &mut buffer);
                buffer
            })
        });
        let stderr_reader = stderr_pipe.map(|mut pipe| {
            thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = std::io::Read::read_to_end(&mut pipe, &mut buffer);
                buffer
            })
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        return Some(std::process::Output {
            status,
            stdout: stdout_reader
                .and_then(|reader| reader.join().ok())
                .unwrap_or_default(),
            stderr: stderr_reader
                .and_then(|reader| reader.join().ok())
                .unwrap_or_default(),
        });
    }
    None
}

/// Run `executable args` with a hard deadline and bounded output; returns the
/// parsed version or None (missing, crashed, or timed out).
fn probe_version(executable: &str, args: &[&str]) -> Option<String> {
    let output = run_tool(executable, args, false, PROBE_TIMEOUT)?;
    if !output.status.success() {
        return None;
    }
    parse_version_output(&String::from_utf8_lossy(&output.stdout))
}

/// Detect the local REA installation. Never fails — a missing CLI is a
/// normal, actionable state (the install hint tells the user what to run).
pub fn detect() -> ReaStatus {
    let version = probe_version("rea", &["--version"]);
    let node_available = probe_version("node", &["--version"]).is_some();
    let npm_available = probe_version("npm", &["--version"]).is_some();
    let install_hint = if version.is_some() {
        String::new()
    } else if npm_available {
        "npm install --global rea-agents".to_string()
    } else {
        "Install Node.js 22.19+/24.11+/26+ (with npm), then: npm install --global rea-agents"
            .to_string()
    };
    ReaStatus {
        available: version.is_some(),
        version,
        node_available,
        npm_available,
        install_hint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_version_extracts_the_first_dotted_numeric_token() {
        assert_eq!(parse_version_output("rea 1.4.2\n"), Some("1.4.2".into()));
        assert_eq!(parse_version_output("v22.19.0"), Some("22.19.0".into()));
        assert_eq!(
            parse_version_output("rea-agents 0.9 (build 12)"),
            Some("0.9".into())
        );
    }

    #[test]
    fn parse_version_rejects_non_version_output() {
        assert_eq!(parse_version_output(""), None);
        assert_eq!(parse_version_output("not found"), None);
        assert_eq!(parse_version_output("rea latest"), None);
        assert_eq!(parse_version_output("1..2"), None);
    }

    #[test]
    fn rea_status_serializes_camel_case_for_the_webview() {
        let status = ReaStatus {
            available: true,
            version: Some("1.4.2".into()),
            node_available: true,
            npm_available: true,
            install_hint: String::new(),
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["available"], true);
        assert_eq!(json["version"], "1.4.2");
        assert_eq!(json["nodeAvailable"], true);
        assert_eq!(json["npmAvailable"], true);
        assert_eq!(json["installHint"], "");
    }

    /// End-to-end REA smoke: drive the REAL `rea` CLI against a tiny
    /// checked-in fixture app exactly the way the code agent documents it
    /// (`rea analyze-javascript-application <abs-path> --json`) and assert
    /// the evidence report really analyzed our fixture. Skips (with a
    /// message) when the CLI is not installed — REA is an optional tool, so
    /// the suite stays green either way. This is the only test that proves
    /// the documented workflow works on the machine running the suite.
    #[test]
    fn rea_e2e_analyzes_the_fixture_app_when_the_cli_is_present() {
        let status = detect();
        if !status.available {
            eprintln!(
                "SKIPPED rea e2e smoke: rea CLI not installed — {}",
                status.install_hint
            );
            return;
        }
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("rea-fixture-app");
        assert!(
            fixture.is_dir(),
            "fixture app must exist: {}",
            fixture.display()
        );
        // REA requires absolute paths (the code agent prompt says so too);
        // dunce keeps the Windows path free of UNC `\\?\` noise.
        let fixture = dunce::canonicalize(&fixture).expect("fixture path canonicalizes");
        assert!(fixture.is_absolute(), "REA requires absolute paths");

        // Hard deadline so a hung external tool can never wedge the suite.
        let output = run_tool(
            "rea",
            &[
                "analyze-javascript-application",
                fixture.to_str().expect("fixture path is UTF-8"),
                "--json",
            ],
            true,
            Duration::from_secs(120),
        )
        .expect("rea CLI must spawn and finish (detect() reported it installed)");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "rea analysis must succeed — stdout: {stdout} stderr: {stderr}"
        );
        // The evidence report must be the documented JSON shape, and it must
        // prove REA actually analyzed OUR fixture: the right operation, the
        // fixture itself, and its source symbols.
        let preview: String = stdout.chars().take(300).collect();
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
            panic!("rea --json must return a JSON evidence report ({error}): {preview}")
        });
        assert_eq!(report["operation"], "analyze_javascript_application");
        assert!(
            stdout.contains("rea-fixture-app") && stdout.contains("main.js"),
            "the analysis must reference the fixture app, got: {preview}"
        );
        assert!(
            stdout.contains("nexoraFixtureGreet") && stdout.contains("nexoraFixtureTotal"),
            "the analysis must contain the fixture's symbols, got: {preview}"
        );
    }
}
