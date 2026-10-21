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

/// Run `executable args` with a hard deadline and bounded output; returns the
/// parsed version or None (missing, crashed, or timed out).
fn probe_version(executable: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: version probes must never flash a console.
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < PROBE_TIMEOUT => {
                thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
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
}
