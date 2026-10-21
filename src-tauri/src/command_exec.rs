//! User-approved shell command execution for the code agent.
//!
//! The agent may propose `run_command` tool calls; nothing runs without the
//! user's blessing. A policy decides what happens per command:
//!
//! - `off`   — command execution is disabled in Settings; every command is denied.
//! - `ask`   — (default) the user is prompted per new command with the Codex /
//!   Antigravity-style choices "Allow this time", "Always allow `tool`" and
//!   "Deny". "Always allow" trusts commands by PROGRAM NAME (not arguments),
//!   see [`trust_key`].
//! - `always`— commands run without prompting (explicit opt-in).
//!
//! In EVERY mode, destructive command patterns (`rm -rf` and friends) are
//! refused outright by [`restricted_reason`] — this guard cannot be opted
//! out of, not even by "Always allow" or `always` mode.
//!
//! The approval prompt is an event round-trip: [`ApprovalPrompt::Interactive`]
//! emits `command-approval-requested` and blocks until the frontend invokes
//! `command_approval_resolve` (or the request times out / the run is
//! cancelled, both of which count as Deny — fail-safe, never fail-open).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(test)]
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::Emitter;
use tokio::sync::oneshot;

/// Event name the frontend listens on for command approval requests.
pub const COMMAND_APPROVAL_EVENT: &str = "command-approval-requested";

/// How long the approval dialog may stay open before the request is denied.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// Hard runtime cap for an approved command.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// Per-stream capture cap; anything beyond is truncated and marked.
pub const MAX_STREAM_BYTES: usize = 8 * 1024;

// -----------------------------------------------------------------------
// Settings + policy
// -----------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandExecutionMode {
    /// Command execution is disabled; every command is denied without asking.
    Off,
    /// Ask the user per new command (default). Trusted program names run
    /// without prompting.
    #[default]
    Ask,
    /// Run every command without asking (explicit power-user opt-in).
    Always,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecutionSettings {
    pub mode: CommandExecutionMode,
    /// Program names (see [`trust_key`]) the user chose to "Always allow".
    #[serde(default)]
    pub trusted_commands: Vec<String>,
}

impl Default for CommandExecutionSettings {
    fn default() -> Self {
        Self {
            mode: CommandExecutionMode::Ask,
            trusted_commands: Vec::new(),
        }
    }
}

/// The per-command permission decision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

/// Trust key for a command: the lowercased base name of its program with the
/// usual launcher extensions stripped — `npm`, `git`, `gradlew`, …
/// Arguments are deliberately NOT part of the key: trusting `npm` trusts
/// `npm test` and `npm run build` alike, which is the granularity users
/// understand from "Always allow `npm`".
pub fn trust_key(command: &str) -> Option<String> {
    let command = command.trim();
    // First token, quote-aware: `"C:\Program Files\nodejs\npm.cmd" install`
    // must yield the whole quoted program path, not `"C:\Program`.
    let first = if let Some(rest) = command.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else if let Some(rest) = command.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or(rest)
    } else {
        command.split_whitespace().next().unwrap_or_default()
    };
    let trimmed = first.trim_matches(|c| c == '"' || c == '\'');
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .or_else(|| base.strip_suffix(".ps1"))
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(&base);
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_string())
    }
}

// -----------------------------------------------------------------------
// Restricted-pattern guard
// -----------------------------------------------------------------------

/// Subcommand-style tools and plain echoes whose trailing words are NOT a
/// shell delete: `git rm -rf src` and `echo rm -rf` must not trip the guard.
const SUBCOMMAND_SKIP: [&str; 9] = [
    "git", "npm", "pnpm", "yarn", "cargo", "docker", "podman", "echo", "printf",
];

/// Why a command matches a destructive pattern, if it does.
///
/// This is a best-effort PATTERN guard, not a sandbox. It catches the classic
/// destructive shapes — force-recursive deletes (`rm -rf`, `rd /s /q`,
/// `Remove-Item -Recurse -Force`), root-path deletes, filesystem/disk
/// formatting, raw device writes and fork bombs — including when they hide
/// behind `&&`/`;` chains, `sudo`, or `sh -c` / `cmd /c` /
/// `powershell -Command` wrappers. Encoded scripts and general-purpose
/// interpreters (`python -c …`) are deliberately out of scope.
///
/// A match denies the command in EVERY policy mode — including `always`
/// and program names on the trust list (see [`decide`]), with a second
/// chokepoint in [`execute`].
pub fn restricted_reason(command: &str) -> Option<String> {
    restricted_reason_at(command, 0)
}

fn restricted_reason_at(command: &str, depth: u8) -> Option<String> {
    // Bounded recursion: `sh -c "sh -c …"` nesting must not run away.
    if depth > 3 {
        return None;
    }
    for statement in split_statements(command) {
        // Fork bomb (`:(){ :|:& };:`). Shell separators split the statement
        // into pieces, so match on the whitespace-collapsed text.
        if statement
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .contains(":(){")
        {
            return Some("fork bomb".into());
        }
        let tokens = tokenize(&statement);
        // Wrapper scan: `sh -c "rm -rf /"` must not slip past the guard.
        if let Some(inner) = shell_inner(&tokens)
            && let Some(reason) = restricted_reason_at(&inner, depth + 1)
        {
            return Some(reason);
        }
        for idx in 0..tokens.len() {
            if idx > 0 {
                let previous = base_name(&tokens[idx - 1]);
                if SUBCOMMAND_SKIP.contains(&previous.as_str()) {
                    continue;
                }
            }
            if let Some(reason) = token_rule(&tokens, idx) {
                return Some(reason);
            }
        }
    }
    None
}

/// Split a shell command into statements at `&&`, `||`, `;`, `|`, `&` and
/// newlines, respecting quotes so `echo "rm -rf"` stays one statement.
fn split_statements(command: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in command.chars() {
        match quote {
            Some(q) => {
                current.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    current.push(c);
                }
                ';' | '|' | '&' | '\n' | '\r' => {
                    if !current.trim().is_empty() {
                        statements.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                }
                _ => current.push(c),
            },
        }
    }
    if !current.trim().is_empty() {
        statements.push(current);
    }
    statements
}

/// Whitespace tokenizer with quote grouping; quote characters are dropped,
/// so `sh -c "rm -rf /"` yields the token `rm -rf /` as one string.
fn tokenize(statement: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in statement.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                c => current.push(c),
            },
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Lowercased base name of a command token with launcher extensions stripped
/// (`"C:\\tools\\RM.EXE"` → `rm`), mirroring [`trust_key`]'s treatment.
fn base_name(token: &str) -> String {
    let trimmed = token.trim_matches(|c| c == '"' || c == '\'');
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(&base);
    stem.to_string()
}

/// Inner payload of a shell wrapper (`sh -c …`, `cmd /c …`,
/// `powershell -Command …`), so nested commands get the same scrutiny.
fn shell_inner(tokens: &[String]) -> Option<String> {
    let mut wrapper_seen = false;
    for (idx, token) in tokens.iter().enumerate() {
        if !wrapper_seen {
            if matches!(
                base_name(token).as_str(),
                "sh" | "bash" | "zsh" | "dash" | "ksh" | "cmd" | "powershell" | "pwsh"
            ) {
                wrapper_seen = true;
            }
            continue;
        }
        let body = token
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        let body = body.trim_start_matches(['-', '/']).to_string();
        let is_switch = body == "command"
            || body == "k"
            || (body.len() <= 4
                && body.contains('c')
                && body.bytes().all(|b| b.is_ascii_alphabetic()));
        if is_switch {
            return Some(tokens[idx + 1..].join(" "));
        }
    }
    None
}

fn is_delete_program(base: &str) -> bool {
    matches!(
        base,
        "rm" | "ri" | "remove-item" | "del" | "erase" | "rd" | "rmdir" | "deltree"
    )
}

/// Filesystem roots no delete tool should ever target.
fn is_root_target(arg: &str) -> bool {
    let arg = arg
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase();
    let trimmed = arg.trim_end_matches(['/', '\\']);
    let normalized = if trimmed.is_empty() { "/" } else { trimmed };
    matches!(
        normalized,
        "/" | "/*" | "*" | "~" | "~/*" | "." | ".." | "./*" | "../*" | "c:" | "c:/*" | "c:\\*"
    )
}

fn is_drive_arg(arg: &str) -> bool {
    let arg = arg.trim_matches(|c| c == '"' || c == '\'');
    let mut chars = arg.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic()
    )
}

#[derive(Default)]
struct DeleteFlags {
    recursive: bool,
    force: bool,
}

/// Delete-family flag scan: Unix short clusters (`-rf`), GNU long flags
/// (`--recursive`), PowerShell parameters (`-Recurse`) and — for the
/// cmd.exe tools only — slash switches (`rd /s /q`).
fn delete_flags(args: &[String], slash_switches: bool) -> DeleteFlags {
    let mut flags = DeleteFlags::default();
    for arg in args {
        let arg = arg
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if let Some(long) = arg.strip_prefix("--") {
            if long.starts_with("rec") {
                flags.recursive = true;
            }
            if long.starts_with("for") {
                flags.force = true;
            }
        } else if let Some(body) = arg.strip_prefix('-') {
            if body.is_empty() {
                continue;
            }
            if body.len() == 1 {
                match body.as_bytes()[0] {
                    b'r' => flags.recursive = true,
                    b'f' => flags.force = true,
                    _ => {}
                }
            } else if body.len() <= 4 && body.bytes().all(|b| b.is_ascii_alphabetic()) {
                // Combined short cluster: `-rf`, `-fr`, `-Rf`, …
                if body.contains('r') {
                    flags.recursive = true;
                }
                if body.contains('f') {
                    flags.force = true;
                }
            } else {
                // PowerShell-style parameter: `-Recurse`, `-Force`.
                if body.starts_with("rec") {
                    flags.recursive = true;
                }
                if body.starts_with("for") {
                    flags.force = true;
                }
            }
        } else if slash_switches && arg.len() == 2 && arg.starts_with('/') {
            match arg.as_bytes()[1] {
                b's' => flags.recursive = true,
                b'q' | b'f' => flags.force = true,
                _ => {}
            }
        }
    }
    flags
}

/// Destructive-pattern rules for one command token plus everything after it.
fn token_rule(tokens: &[String], idx: usize) -> Option<String> {
    let base = base_name(&tokens[idx]);
    let args = &tokens[idx + 1..];
    if is_delete_program(&base) {
        let slash = matches!(base.as_str(), "del" | "erase" | "rd" | "rmdir" | "deltree");
        let flags = delete_flags(args, slash);
        if flags.recursive && flags.force {
            return Some(format!("force-recursive delete (`{base}`)"));
        }
        if (flags.recursive || flags.force) && args.iter().any(|a| is_root_target(a)) {
            return Some(format!("delete of a filesystem root path (`{base}`)"));
        }
        return None;
    }
    if base.starts_with("mkfs") {
        return Some("filesystem format (`mkfs`)".into());
    }
    if base == "dd"
        && args.iter().any(|a| {
            let lower = a.to_ascii_lowercase();
            lower.starts_with("of=/dev/") && !lower.starts_with("of=/dev/null")
        })
    {
        return Some("raw device write (`dd`)".into());
    }
    if base == "diskpart" {
        return Some("disk partitioning (`diskpart`)".into());
    }
    if base == "format" && args.iter().any(|a| is_drive_arg(a)) {
        return Some("drive format (`format`)".into());
    }
    if base == "wipefs"
        && args
            .iter()
            .any(|a| matches!(a.to_ascii_lowercase().as_str(), "-a" | "--all"))
    {
        return Some("disk signature wipe (`wipefs -a`)".into());
    }
    None
}

/// Pure policy check. An empty command is always denied, whatever the mode —
/// and restricted destructive patterns are denied in every mode, including
/// `always` and commands on the trust list (see [`restricted_reason`]).
pub fn decide(settings: &CommandExecutionSettings, command: &str) -> Decision {
    if restricted_reason(command).is_some() {
        return Decision::Deny;
    }
    let Some(key) = trust_key(command) else {
        return Decision::Deny;
    };
    match settings.mode {
        CommandExecutionMode::Off => Decision::Deny,
        CommandExecutionMode::Always => Decision::Allow,
        CommandExecutionMode::Ask => {
            if settings.trusted_commands.iter().any(|t| t == &key) {
                Decision::Allow
            } else {
                Decision::Ask
            }
        }
    }
}

// -----------------------------------------------------------------------
// Approval round-trip
// -----------------------------------------------------------------------

/// What the frontend shows in the approval dialog.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    pub request_id: String,
    pub command: String,
    pub cwd: String,
    pub trust_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UserDecision {
    AllowOnce,
    AlwaysAllow,
    Deny,
}

impl UserDecision {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "once" => Ok(Self::AllowOnce),
            "always" => Ok(Self::AlwaysAllow),
            "deny" => Ok(Self::Deny),
            other => Err(format!("Unknown decision: {other}")),
        }
    }
}

struct PendingApproval {
    sender: oneshot::Sender<UserDecision>,
    trust_key: String,
}

static PENDING: Mutex<Option<HashMap<String, PendingApproval>>> = Mutex::new(None);

fn pending() -> MutexGuard<'static, Option<HashMap<String, PendingApproval>>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

fn register_pending(request_id: String, trust_key: String, sender: oneshot::Sender<UserDecision>) {
    let mut guard = pending();
    guard
        .get_or_insert_with(HashMap::new)
        .insert(request_id, PendingApproval { sender, trust_key });
}

/// Resolve a pending approval from the frontend. Returns the trust key of the
/// resolved request so the caller can persist "always" decisions.
pub fn resolve_pending(request_id: &str, decision: UserDecision) -> Result<String, String> {
    let entry = pending()
        .as_mut()
        .and_then(|map| map.remove(request_id))
        .ok_or("No pending command approval with that id.")?;
    let _ = entry.sender.send(decision);
    Ok(entry.trust_key)
}

/// Unblock every waiting approval with Deny — used when a run is cancelled so
/// the agent loop never hangs on a dialog nobody will answer.
pub fn deny_all_pending() {
    let mut guard = pending();
    if let Some(map) = guard.as_mut() {
        for (_, entry) in map.drain() {
            let _ = entry.sender.send(UserDecision::Deny);
        }
    }
}

#[cfg(test)]
fn pending_count() -> usize {
    pending().as_ref().map(|m| m.len()).unwrap_or(0)
}

/// How a command approval is obtained. Production wires the Tauri event
/// round-trip; tests script the user's answers.
pub enum ApprovalPrompt {
    Interactive(tauri::AppHandle),
    /// Test-only: replay scripted user answers (empty script ⇒ Deny).
    #[cfg(test)]
    Scripted(Mutex<VecDeque<UserDecision>>),
}

impl ApprovalPrompt {
    /// Ask (or fake-ask) the user. Anything that goes wrong — timeout, the run
    /// being cancelled, an exhausted script — resolves to Deny.
    pub async fn request(&self, request: &ApprovalRequest) -> UserDecision {
        match self {
            ApprovalPrompt::Interactive(app) => {
                let (sender, receiver) = oneshot::channel();
                register_pending(
                    request.request_id.clone(),
                    request.trust_key.clone(),
                    sender,
                );
                let _ = app.emit(COMMAND_APPROVAL_EVENT, request.clone());
                match tokio::time::timeout(APPROVAL_TIMEOUT, receiver).await {
                    Ok(Ok(decision)) => decision,
                    // Sender dropped (cancel/resolve raced) or timeout → deny.
                    _ => {
                        let _ = resolve_pending(&request.request_id, UserDecision::Deny);
                        UserDecision::Deny
                    }
                }
            }
            #[cfg(test)]
            ApprovalPrompt::Scripted(queue) => queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .unwrap_or(UserDecision::Deny),
        }
    }
}

// -----------------------------------------------------------------------
// Command runner
// -----------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutcome {
    pub command: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
    pub spawn_error: Option<String>,
    pub duration_ms: u64,
}

fn cap_stream(raw: &[u8], truncated: &mut bool) -> String {
    if raw.len() > MAX_STREAM_BYTES {
        *truncated = true;
    }
    let slice = &raw[..raw.len().min(MAX_STREAM_BYTES)];
    let mut text = String::from_utf8_lossy(slice).into_owned();
    while !text.is_char_boundary(text.len()) {
        text.pop();
    }
    text
}

/// Run one user-approved command in `cwd` through the platform shell
/// (`cmd /C` on Windows, `sh -c` elsewhere) with captured output, a hard
/// timeout and per-stream output caps.
///
/// Refuses destructive patterns outright (defense-in-depth for
/// [`restricted_reason`]): no caller can spawn them even by skipping the
/// policy check in [`decide`].
pub async fn execute(command: &str, cwd: &Path, timeout: Duration) -> CommandOutcome {
    if let Some(reason) = restricted_reason(command) {
        return CommandOutcome {
            command: command.to_string(),
            spawn_error: Some(format!("blocked by the restricted-pattern guard: {reason}")),
            ..CommandOutcome::default()
        };
    }
    let started = Instant::now();
    let mut shell;
    #[cfg(windows)]
    {
        shell = tokio::process::Command::new("cmd");
        shell.args(["/C", command]);
    }
    #[cfg(not(windows))]
    {
        shell = tokio::process::Command::new("sh");
        shell.args(["-c", command]);
    }
    shell
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let child = match shell.spawn() {
        Ok(child) => child,
        Err(error) => {
            return CommandOutcome {
                command: command.to_string(),
                spawn_error: Some(error.to_string()),
                duration_ms: started.elapsed().as_millis() as u64,
                ..CommandOutcome::default()
            };
        }
    };
    let pid = child.id();

    tokio::select! {
        result = child.wait_with_output() => match result {
            Ok(output) => {
                let mut truncated = false;
                let stdout = cap_stream(&output.stdout, &mut truncated);
                let stderr = cap_stream(&output.stderr, &mut truncated);
                CommandOutcome {
                    command: command.to_string(),
                    exit_code: output.status.code(),
                    stdout,
                    stderr,
                    truncated,
                    duration_ms: started.elapsed().as_millis() as u64,
                    ..CommandOutcome::default()
                }
            }
            Err(error) => CommandOutcome {
                command: command.to_string(),
                spawn_error: Some(error.to_string()),
                duration_ms: started.elapsed().as_millis() as u64,
                ..CommandOutcome::default()
            },
        },
        _ = tokio::time::sleep(timeout) => {
            // Kill the whole process tree where we can (cmd /C parents the
            // real command); on other platforms kill_on_drop stops the shell
            // when the pending wait future is dropped at the end of select!.
            #[cfg(windows)]
            if let Some(pid) = pid {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .output();
            }
            #[cfg(not(windows))]
            let _ = pid;
            CommandOutcome {
                command: command.to_string(),
                timed_out: true,
                duration_ms: started.elapsed().as_millis() as u64,
                ..CommandOutcome::default()
            }
        }
    }
}

/// Render a finished command for the agent transcript: the model sees the
/// command, the exit status and the (capped) output so it can react.
pub fn render_outcome(outcome: &CommandOutcome) -> String {
    let mut report = format!("Command `{}` ", outcome.command);
    if let Some(error) = &outcome.spawn_error {
        report.push_str(&format!("could not be started: {error}"));
        return report;
    }
    if outcome.timed_out {
        report.push_str(&format!(
            "timed out after {}s and was killed.",
            outcome.duration_ms / 1000
        ));
    } else {
        report.push_str(&format!(
            "finished with exit code {} in {}ms.",
            outcome
                .exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into()),
            outcome.duration_ms
        ));
    }
    if outcome.truncated {
        report.push_str(" (output truncated)");
    }
    if !outcome.stdout.trim().is_empty() {
        report.push_str(&format!("\n--- stdout ---\n{}", outcome.stdout));
    }
    if !outcome.stderr.trim().is_empty() {
        report.push_str(&format!("\n--- stderr ---\n{}", outcome.stderr));
    }
    report
}

// -----------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_key_takes_the_program_base_name_without_launcher_extensions() {
        assert_eq!(trust_key("npm test").as_deref(), Some("npm"));
        assert_eq!(trust_key("git status").as_deref(), Some("git"));
        assert_eq!(trust_key("./gradlew build").as_deref(), Some("gradlew"));
        assert_eq!(
            trust_key("\"C:\\Program Files\\nodejs\\npm.cmd\" install").as_deref(),
            Some("npm")
        );
        assert_eq!(trust_key("python -m pytest").as_deref(), Some("python"));
        assert_eq!(trust_key("npm").as_deref(), Some("npm"));
        assert_eq!(trust_key("   "), None);
    }

    #[test]
    fn decide_follows_the_mode_and_trust_list() {
        let mut settings = CommandExecutionSettings::default();
        assert_eq!(settings.mode, CommandExecutionMode::Ask);
        assert_eq!(decide(&settings, "npm test"), Decision::Ask);
        settings.trusted_commands.push("npm".into());
        assert_eq!(decide(&settings, "npm test"), Decision::Allow);
        // Trust is by program name: other tools still ask.
        assert_eq!(decide(&settings, "git push"), Decision::Ask);

        settings.mode = CommandExecutionMode::Off;
        assert_eq!(decide(&settings, "npm test"), Decision::Deny);

        settings.mode = CommandExecutionMode::Always;
        assert_eq!(decide(&settings, "git push"), Decision::Allow);
    }

    #[test]
    fn empty_commands_are_denied_in_every_mode() {
        for mode in [
            CommandExecutionMode::Off,
            CommandExecutionMode::Ask,
            CommandExecutionMode::Always,
        ] {
            let settings = CommandExecutionSettings {
                mode,
                trusted_commands: vec!["npm".into()],
            };
            assert_eq!(decide(&settings, "   "), Decision::Deny);
        }
    }

    #[test]
    fn resolving_a_pending_approval_delivers_the_decision_and_exposes_the_trust_key() {
        let (sender, receiver) = oneshot::channel();
        register_pending("req-1".into(), "npm".into(), sender);
        assert_eq!(pending_count(), 1);
        let key = resolve_pending("req-1", UserDecision::AlwaysAllow).unwrap();
        assert_eq!(key, "npm");
        assert_eq!(receiver.blocking_recv().unwrap(), UserDecision::AlwaysAllow);
        // A request can only be resolved once.
        assert!(resolve_pending("req-1", UserDecision::Deny).is_err());
        assert_eq!(pending_count(), 0);
    }

    #[test]
    fn deny_all_pending_unblocks_every_waiter_with_deny() {
        let (sender_a, receiver_a) = oneshot::channel();
        let (sender_b, receiver_b) = oneshot::channel();
        register_pending("req-a".into(), "npm".into(), sender_a);
        register_pending("req-b".into(), "git".into(), sender_b);
        deny_all_pending();
        assert_eq!(receiver_a.blocking_recv().unwrap(), UserDecision::Deny);
        assert_eq!(receiver_b.blocking_recv().unwrap(), UserDecision::Deny);
        assert_eq!(pending_count(), 0);
    }

    #[test]
    fn scripted_prompt_falls_back_to_deny_when_the_script_runs_out() {
        let prompt =
            ApprovalPrompt::Scripted(Mutex::new(VecDeque::from([UserDecision::AllowOnce])));
        let request = ApprovalRequest {
            request_id: "req".into(),
            command: "npm test".into(),
            cwd: ".".into(),
            trust_key: "npm".into(),
        };
        let first = tauri::async_runtime::block_on(prompt.request(&request));
        assert_eq!(first, UserDecision::AllowOnce);
        let second = tauri::async_runtime::block_on(prompt.request(&request));
        assert_eq!(second, UserDecision::Deny);
    }

    #[test]
    fn execute_captures_output_and_exit_code() {
        #[cfg(windows)]
        let (command, expected) = ("echo hello-from-nexora", "hello-from-nexora");
        #[cfg(not(windows))]
        let (command, expected) = ("echo hello-from-nexora", "hello-from-nexora");
        let outcome = tauri::async_runtime::block_on(execute(
            command,
            Path::new("."),
            Duration::from_secs(20),
        ));
        assert_eq!(outcome.spawn_error, None);
        assert_eq!(outcome.exit_code, Some(0));
        assert!(
            outcome.stdout.contains(expected),
            "stdout: {}",
            outcome.stdout
        );
        assert!(!outcome.timed_out);
    }

    #[test]
    fn execute_reports_a_nonzero_exit_code() {
        #[cfg(windows)]
        let command = "exit 7";
        #[cfg(not(windows))]
        let command = "exit 7";
        let outcome = tauri::async_runtime::block_on(execute(
            command,
            Path::new("."),
            Duration::from_secs(20),
        ));
        assert_eq!(outcome.exit_code, Some(7));
    }

    #[test]
    fn execute_kills_a_command_that_exceeds_the_timeout() {
        #[cfg(windows)]
        let command = "ping -n 6 127.0.0.1 > nul";
        #[cfg(not(windows))]
        let command = "sleep 5";
        let outcome = tauri::async_runtime::block_on(execute(
            command,
            Path::new("."),
            Duration::from_millis(300),
        ));
        assert!(outcome.timed_out, "outcome: {outcome:?}");
        assert!(outcome.duration_ms < 10_000);
    }

    #[test]
    fn render_outcome_marks_truncation_and_streams() {
        let outcome = CommandOutcome {
            command: "npm test".into(),
            exit_code: Some(1),
            stdout: "out".into(),
            stderr: "boom".into(),
            truncated: true,
            duration_ms: 12,
            ..CommandOutcome::default()
        };
        let rendered = render_outcome(&outcome);
        assert!(rendered.contains("exit code 1"));
        assert!(rendered.contains("(output truncated)"));
        assert!(rendered.contains("--- stdout ---"));
        assert!(rendered.contains("--- stderr ---"));
    }

    #[test]
    fn restricted_guard_blocks_destructive_patterns() {
        // The canonical example — every spelling of force-recursive delete.
        assert!(restricted_reason("rm -rf /").is_some());
        assert!(restricted_reason("rm -rf build").is_some());
        assert!(restricted_reason("rm -fr node_modules").is_some());
        assert!(restricted_reason("rm -r -f dist").is_some());
        assert!(restricted_reason("rm --recursive --force out").is_some());
        assert!(restricted_reason("RM -RF C:\\temp").is_some());
        // Root-targeted deletes, even without the full flag pair.
        assert!(restricted_reason("rm -r /").is_some());
        assert!(restricted_reason("rm -f ~").is_some());
        assert!(restricted_reason("rm --force *").is_some());
        // Chains, launchers and shell wrappers must not hide the pattern.
        assert!(restricted_reason("npm test && rm -rf /").is_some());
        assert!(restricted_reason("sudo rm -rf /").is_some());
        assert!(restricted_reason("sh -c \"rm -rf /\"").is_some());
        assert!(restricted_reason("cmd /c \"rd /s /q C:\\data\"").is_some());
        assert!(
            restricted_reason("powershell -Command \"Remove-Item -Recurse -Force C:\\data\"")
                .is_some()
        );
        assert!(restricted_reason("find . -exec rm -rf {} +").is_some());
        // Windows-native delete family.
        assert!(restricted_reason("rd /s /q C:\\data").is_some());
        assert!(restricted_reason("del /f /s /q C:\\data").is_some());
        // Disk destruction and fork bombs.
        assert!(restricted_reason("mkfs.ext4 /dev/sda1").is_some());
        assert!(restricted_reason("dd if=/dev/zero of=/dev/sda").is_some());
        assert!(restricted_reason("format C:").is_some());
        assert!(restricted_reason(":(){ :|:& };:").is_some());
    }

    #[test]
    fn restricted_guard_leaves_ordinary_commands_alone() {
        for command in [
            "npm test",
            "git status",
            "rm old.log",
            "rm -f old.log",
            "rm -r build",
            "git rm -r -f cached.bin",
            "del old.log",
            "npm run format",
            "dd if=/dev/zero of=backup.img bs=1M",
            "echo \"rm -rf is dangerous\"",
            "git commit -m \"rm -rf cleanup\"",
            "rm -f /tmp/build-cache",
        ] {
            assert_eq!(
                restricted_reason(command),
                None,
                "unexpected block: {command}"
            );
        }
    }

    #[test]
    fn restricted_patterns_are_denied_in_every_mode_even_when_trusted() {
        for mode in [
            CommandExecutionMode::Off,
            CommandExecutionMode::Ask,
            CommandExecutionMode::Always,
        ] {
            let settings = CommandExecutionSettings {
                mode,
                trusted_commands: vec!["rm".into(), "rd".into(), "cmd".into(), "del".into()],
            };
            for command in [
                "rm -rf /",
                "rm -rf build",
                "rd /s /q C:\\data",
                "cmd /c \"rd /s /q C:\\data\"",
                "sudo rm -rf ~",
            ] {
                assert_eq!(
                    decide(&settings, command),
                    Decision::Deny,
                    "must deny: {command}"
                );
            }
        }
        // Ordinary commands still follow the normal policy in `always` mode.
        let settings = CommandExecutionSettings {
            mode: CommandExecutionMode::Always,
            trusted_commands: vec![],
        };
        assert_eq!(decide(&settings, "rm old.log"), Decision::Allow);
    }

    #[test]
    fn execute_refuses_restricted_commands_without_spawning_them() {
        let outcome = tauri::async_runtime::block_on(execute(
            // If the guard ever regressed this would only touch a
            // non-existent relative path — never a real destructive target.
            "rm -rf nexora-guard-probe",
            Path::new("."),
            Duration::from_secs(20),
        ));
        let error = outcome.spawn_error.as_deref().unwrap_or_default();
        assert!(
            error.contains("restricted-pattern guard"),
            "spawn_error: {error}"
        );
        assert_eq!(outcome.exit_code, None);
        assert!(outcome.stdout.is_empty(), "stdout: {}", outcome.stdout);
        assert!(render_outcome(&outcome).contains("restricted-pattern guard"));
    }
}
