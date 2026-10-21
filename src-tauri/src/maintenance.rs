//! Git checkpoints for the self-coding maintenance loop.
//!
//! Before the code agent tries to fix its own failing tests or lint errors,
//! the loop records a checkpoint commit in the project's own git repository;
//! the result card then offers a one-click rollback that restores exactly the
//! pre-fix state. Rollback only ever targets commits carrying the checkpoint
//! marker, so the button can never hard-reset the project to an arbitrary ref.
//!
//! The git invocations here are fixed argv vectors spawned directly — no
//! shell is involved anywhere, so the sanitized user label can never become a
//! second command (and Windows' argv quirks cannot bite). They are
//! deliberately NOT routed through the Settings → Command execution policy:
//! taking a safety checkpoint must work even when command execution is set to
//! "ask"/"off". Everything happens through git itself: the checkpoint
//! commit, `git reset --hard` and a scoped `git clean -fd` (never `-x`, so
//! ignored build outputs and dependencies survive a rollback).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::AppState;

/// Subject prefix every checkpoint commit carries. Rollback refuses any
/// commit without it.
pub const CHECKPOINT_MARKER: &str = "nexora-maintenance:";

/// Git is local disk work — generous but bounded.
const MAINTENANCE_TIMEOUT: Duration = Duration::from_secs(120);

/// How many checkpoint rows `maintenance_list_checkpoints` may return.
const MAX_CHECKPOINTS: u32 = 100;

// -----------------------------------------------------------------------
// Public types
// -----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceCheckpoint {
    /// Full commit sha of the checkpoint commit.
    pub sha: String,
    /// HEAD before the checkpoint, when the repo already had commits.
    pub parent_sha: Option<String>,
    /// Sanitized user label stored in the commit subject.
    pub label: String,
    /// Commit time in Unix milliseconds.
    pub created_at_ms: i64,
    /// Project root the checkpoint was taken in (display only).
    pub root: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceRollback {
    /// Checkpoint sha the project was reset to.
    pub sha: String,
    /// That checkpoint's label.
    pub label: String,
    /// Whether `git reset --hard` completed successfully.
    pub restored: bool,
    /// Human-readable outcome for the chat card.
    pub detail: String,
}

// -----------------------------------------------------------------------
// Pure helpers (unit-tested without git)
// -----------------------------------------------------------------------

/// Reduce a free-text label to something safe inside a quoted shell argument
/// on both `cmd /C` and `sh -c`: ASCII letters/digits plus a small punctuation
/// set, single-line, bounded. Anything else — quotes, `%`, `$`, backticks,
/// newlines, shell operators — is dropped.
pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for c in raw.chars() {
        let kept = if c.is_ascii_alphanumeric()
            || matches!(c, ' ' | '.' | '_' | '-' | ':' | '/' | '(' | ')')
        {
            c
        } else {
            ' '
        };
        if kept == ' ' && (out.is_empty() || last_space) {
            continue;
        }
        out.push(kept);
        last_space = kept == ' ';
        if out.len() >= 100 {
            break;
        }
    }
    let trimmed = out
        .trim()
        .trim_end_matches(['.', ':', '-'])
        .trim()
        .to_string();
    if trimmed.is_empty() {
        "self-fix".to_string()
    } else {
        trimmed
    }
}

/// A rollback target must look like a git sha (7-40 hex chars) — the value is
/// still quoted into the shell, this is defense-in-depth.
pub fn is_checkpoint_sha(raw: &str) -> bool {
    let raw = raw.trim();
    (7..=40).contains(&raw.len()) && raw.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse one `git log --format=%H%x1f%P%x1f%ct%x1f%s` row into
/// (sha, parent, created_at_ms, subject). Returns `None` for rows that do not
/// carry the unit-separator layout.
pub fn parse_log_line(line: &str) -> Option<(String, Option<String>, i64, String)> {
    let mut parts = line.split('\x1f');
    let sha = parts.next()?.trim();
    let parent = parts.next()?.trim();
    let seconds: i64 = parts.next()?.trim().parse().ok()?;
    let subject = parts.next().unwrap_or_default().trim();
    if sha.is_empty() || !is_checkpoint_sha(sha) {
        return None;
    }
    let parent = parent.split_whitespace().next().map(|p| p.to_string());
    Some((sha.to_string(), parent, seconds * 1000, subject.to_string()))
}

/// The checkpoint label stored in a commit subject, if this is one.
pub fn checkpoint_label(subject: &str) -> Option<&str> {
    subject.strip_prefix(CHECKPOINT_MARKER).map(str::trim)
}

// -----------------------------------------------------------------------
// Git plumbing
// -----------------------------------------------------------------------/// Run one fixed git argv in `root` — no shell, so argument boundaries are
/// the OS's, not a parser's. Returns trimmed stdout on success.
async fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let rendered = format!("git {}", args.join(" "));
    match tokio::time::timeout(MAINTENANCE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        }
        Ok(Ok(output)) => Err(format!(
            "`{rendered}` failed (exit code {}): {}",
            output
                .status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into()),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Ok(Err(error)) => Err(format!("`{rendered}` could not be started: {error}")),
        Err(_) => Err(format!(
            "`{rendered}` timed out after {}s",
            MAINTENANCE_TIMEOUT.as_secs()
        )),
    }
}

/// True when `root` sits inside a git work tree.
async fn is_git_repo(root: &Path) -> Result<bool, String> {
    match git(root, &["rev-parse", "--is-inside-work-tree"]).await {
        Ok(stdout) => Ok(stdout.eq_ignore_ascii_case("true")),
        // "not a git repository" is a plain no, not an infrastructure error.
        Err(_) => Ok(false),
    }
}

async fn head_sha(root: &Path) -> Result<Option<String>, String> {
    match git(root, &["rev-parse", "HEAD"]).await {
        Ok(stdout) => Ok(Some(stdout)),
        Err(_) => Ok(None),
    }
}

// -----------------------------------------------------------------------
// Checkpoint / list / rollback
// -----------------------------------------------------------------------

/// Record the current state of the project (tracked, modified and untracked
/// files alike) as a checkpoint commit, so [`rollback_to`] can restore it.
pub async fn create_checkpoint(root: &Path, label: &str) -> Result<MaintenanceCheckpoint, String> {
    if !is_git_repo(root).await? {
        return Err(
            "this project is not a git repository — checkpoints need git (run `git init` in the project folder once)"
                .to_string(),
        );
    }
    let label = sanitize_label(label);
    let parent_sha = head_sha(root).await?;
    git(root, &["add", "-A"]).await?;
    // Fixed identity + no signing on purpose: a checkpoint must never fail
    // because the machine has no git user configured or enforces GPG.
    let message = format!("{CHECKPOINT_MARKER} {label}");
    git(
        root,
        &[
            "-c",
            "user.name=Nexora Maintenance",
            "-c",
            "user.email=maintenance@nexora.local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            &message,
        ],
    )
    .await?;
    let sha = head_sha(root)
        .await?
        .ok_or_else(|| "checkpoint commit did not produce a HEAD".to_string())?;
    Ok(MaintenanceCheckpoint {
        sha,
        parent_sha,
        label,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
        root: root.display().to_string(),
    })
}

/// Recent checkpoint commits, newest first.
pub async fn list_checkpoints(
    root: &Path,
    limit: Option<u32>,
) -> Result<Vec<MaintenanceCheckpoint>, String> {
    if !is_git_repo(root).await? {
        return Ok(Vec::new());
    }
    let limit = limit.unwrap_or(20).clamp(1, MAX_CHECKPOINTS).to_string();
    let stdout = git(
        root,
        &["log", "--format=%H%x1f%P%x1f%ct%x1f%s", "-n", &limit],
    )
    .await?;
    let mut out = Vec::new();
    for line in stdout.lines() {
        if let Some((sha, parent_sha, created_at_ms, subject)) = parse_log_line(line)
            && let Some(label) = checkpoint_label(&subject)
        {
            out.push(MaintenanceCheckpoint {
                sha,
                parent_sha,
                label: label.to_string(),
                created_at_ms,
                root: root.display().to_string(),
            });
        }
    }
    Ok(out)
}

/// One-click rollback: hard-reset the project to the given checkpoint.
/// Only commits whose subject carries [`CHECKPOINT_MARKER`] are accepted.
pub async fn rollback_to(root: &Path, sha: &str) -> Result<MaintenanceRollback, String> {
    if !is_checkpoint_sha(sha) {
        return Err("that is not a valid checkpoint id.".to_string());
    }
    if !is_git_repo(root).await? {
        return Err("this project is not a git repository.".to_string());
    }
    let subject = git(root, &["log", "-1", "--format=%s", sha]).await?;
    let label = checkpoint_label(&subject)
        .ok_or_else(|| {
            "only Nexora maintenance checkpoints can be rolled back to — refusing to reset to an arbitrary commit."
                .to_string()
        })?
        .to_string();
    git(root, &["reset", "--hard", sha]).await?;
    // Files the fix ADDED are untracked after the reset — clean them too, so
    // the project really is back at the checkpoint. Ignored files (node_modules,
    // build outputs) are deliberately left alone: `-x` is never used.
    let short = &sha[..7.min(sha.len())];
    let detail = match git(root, &["clean", "-fd"]).await {
        Ok(_) => format!("restored checkpoint {short}"),
        Err(error) => format!(
            "restored checkpoint {short}, but some added files could not be removed: {error}"
        ),
    };
    Ok(MaintenanceRollback {
        sha: sha.to_string(),
        label,
        restored: true,
        detail,
    })
}

// -----------------------------------------------------------------------
// Auto-check persistence + the Autopilot self-fix watch
// -----------------------------------------------------------------------

/// One post-run auto-check result (Build / Test / Lint …) recorded for a
/// code-agent run — the data the Autopilot self-fix watch reads.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRecord {
    pub label: String,
    pub command: String,
    pub ok: bool,
    pub failure: Option<String>,
}

/// The most recent code-agent run plus its recorded auto-checks.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastRunChecks {
    pub run_id: String,
    pub task: String,
    pub checks: Vec<CheckRecord>,
}

/// A pending automatic fix run: the last run's FULL check list (green +
/// red), ready for the loop. Every check is re-run after each fix attempt,
/// so a fix that breaks a previously-green check is caught immediately.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingSelfFix {
    pub run_id: String,
    pub checks: Vec<CheckRecord>,
    /// Which automatic pass to run next: 1 = the first pass, 2 = the single
    /// backoff retry after a failed first pass. Carried into the fix run's
    /// task text so the watch can tell the two apart later.
    pub pass: u8,
}

/// Task-text marker for runs that ARE maintenance fix runs. The frontend's
/// fix prompt (`selfFixTask`) starts with it, so the watch can tell a fix run
/// from a user run and never auto-fixes its own output twice.
pub const FIX_TASK_PREFIX: &str = "Maintenance self-fix";

/// Task-text marker for the SECOND automatic pass — the one backoff retry a
/// failed first pass earns. Also matches [`FIX_TASK_PREFIX`], so the watch
/// must check this prefix first. A red retry run ends the automatic budget.
pub const FIX_RETRY_TASK_PREFIX: &str = "Maintenance self-fix retry";

/// True when the task is a self-fix run (first pass or backoff retry — the
/// retry prefix extends the base one). These are the only code-agent runs
/// that can start without an explicit user click, so the per-project
/// self-edit opt-out is enforced for exactly these.
pub fn is_fix_run_task(task: &str) -> bool {
    task.trim_start().starts_with(FIX_TASK_PREFIX)
}

/// What the self-fix watch should do about the last code-agent run.
#[derive(Clone, Debug, PartialEq)]
pub enum SelfFixWatch {
    /// The switch is off — nothing to do.
    Disabled,
    /// No code-agent run (or no recorded checks) to watch yet.
    Idle,
    /// The last run's checks are all green.
    Green,
    /// The last run left red checks and has not been auto-fixed yet.
    Pending(PendingSelfFix),
    /// The last run IS a first-pass fix run and is still red — one backoff
    /// retry is still budgeted. It starts on the NEXT scan, never inline:
    /// that scan gap is the backoff.
    Retry(PendingSelfFix),
    /// The last run IS the backoff retry (or a later manual pass) and is
    /// still red — the automatic budget is spent; further attempts are the
    /// user's call (chat card button).
    NeedsAttention,
}

/// The watch decision, pure: last run in → what Autopilot should do out.
pub fn self_fix_watch(enabled: bool, last: Option<&LastRunChecks>) -> SelfFixWatch {
    if !enabled {
        return SelfFixWatch::Disabled;
    }
    let Some(last) = last else {
        return SelfFixWatch::Idle;
    };
    if last.checks.is_empty() {
        return SelfFixWatch::Idle;
    }
    let failing: Vec<CheckRecord> = last
        .checks
        .iter()
        .filter(|check| !check.ok)
        .cloned()
        .collect();
    if failing.is_empty() {
        return SelfFixWatch::Green;
    }
    // Fix runs carry their pass in the task text (`selfFixTask` keeps the
    // prefixes in sync): a red first pass still has the single backoff
    // retry in its budget; a red retry run ends the automatic budget. The
    // retry prefix also matches the fix prefix — check it first.
    if last.task.starts_with(FIX_RETRY_TASK_PREFIX) {
        return SelfFixWatch::NeedsAttention;
    }
    // Green checks come along too: the loop re-verifies every check of the
    // run, so a fix that breaks a green one is caught immediately.
    let pending = |pass: u8| PendingSelfFix {
        run_id: last.run_id.clone(),
        checks: last.checks.clone(),
        pass,
    };
    if last.task.starts_with(FIX_TASK_PREFIX) {
        return SelfFixWatch::Retry(pending(2));
    }
    SelfFixWatch::Pending(pending(1))
}

/// Record (or re-record) one run's post-run auto-check results. Idempotent:
/// a re-check replaces the run's earlier rows so the watch always sees the
/// latest verdict per run.
pub fn record_checks(
    db: &rusqlite::Connection,
    run_id: &str,
    checks: &[CheckRecord],
    created_at_ms: i64,
) -> Result<(), String> {
    db.execute("DELETE FROM code_agent_checks WHERE run_id=?1", [run_id])
        .map_err(|error| error.to_string())?;
    let mut statement = db
        .prepare(
            "INSERT INTO code_agent_checks (run_id, label, command, ok, failure, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(|error| error.to_string())?;
    for check in checks {
        statement
            .execute(rusqlite::params![
                run_id,
                check.label,
                check.command,
                check.ok as i64,
                check.failure,
                created_at_ms
            ])
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The most recent code-agent run with its recorded auto-checks, if any run
/// exists. A run without recorded checks comes back with empty `checks`.
pub fn latest_run_checks(db: &rusqlite::Connection) -> Result<Option<LastRunChecks>, String> {
    let (run_id, task) = {
        let mut statement = db
            .prepare(
                "SELECT run_id, task FROM code_agent_runs
                  ORDER BY started_at_ms DESC, rowid DESC LIMIT 1",
            )
            .map_err(|error| error.to_string())?;
        let mut rows = statement.query([]).map_err(|error| error.to_string())?;
        let Some(row) = rows.next().map_err(|error| error.to_string())? else {
            return Ok(None);
        };
        (
            row.get::<_, String>(0).map_err(|error| error.to_string())?,
            row.get::<_, String>(1).map_err(|error| error.to_string())?,
        )
    };
    let mut statement = db
        .prepare(
            "SELECT label, command, ok, failure FROM code_agent_checks
             WHERE run_id=?1 ORDER BY created_at_ms ASC, check_id ASC",
        )
        .map_err(|error| error.to_string())?;
    let checks = statement
        .query_map([run_id.as_str()], |row| {
            Ok(CheckRecord {
                label: row.get(0)?,
                command: row.get(1)?,
                ok: row.get::<_, i64>(2)? != 0,
                failure: row.get(3)?,
            })
        })
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    Ok(Some(LastRunChecks {
        run_id,
        task,
        checks,
    }))
}

// -----------------------------------------------------------------------
// Tauri commands
// -----------------------------------------------------------------------

fn workspace_root(state: &tauri::State<'_, AppState>) -> Result<PathBuf, String> {
    state
        .current_project
        .lock()
        .unwrap()
        .as_ref()
        .map(|project| project.root().clone())
        .ok_or_else(|| "no project open — open a project first (Open Project button)".to_string())
}

/// Take a git checkpoint of the open project (self-fix loop, step 1).
#[tauri::command]
pub async fn maintenance_checkpoint(
    label: String,
    state: tauri::State<'_, AppState>,
) -> Result<MaintenanceCheckpoint, String> {
    create_checkpoint(&workspace_root(&state)?, &label).await
}

/// Recent checkpoints of the open project, newest first.
#[tauri::command]
pub async fn maintenance_list_checkpoints(
    limit: Option<u32>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<MaintenanceCheckpoint>, String> {
    list_checkpoints(&workspace_root(&state)?, limit).await
}

/// One-click rollback to a previous checkpoint (self-fix loop, last step).
#[tauri::command]
pub async fn maintenance_rollback(
    sha: String,
    state: tauri::State<'_, AppState>,
) -> Result<MaintenanceRollback, String> {
    rollback_to(&workspace_root(&state)?, &sha).await
}

/// The open project (kept alive by the caller so the db guard outlives it).
fn open_project(
    state: &tauri::State<'_, AppState>,
) -> Result<std::sync::Arc<crate::project::ProjectState>, String> {
    state
        .current_project
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "no project open — open a project first (Open Project button)".to_string())
}

/// Persist one code-agent run's post-run auto-check results — the data the
/// Autopilot self-fix watch reads.
#[tauri::command]
pub fn record_code_agent_checks(
    run_id: String,
    checks: Vec<CheckRecord>,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let project = open_project(&state)?;
    let db = project.db.lock().map_err(|error| error.to_string())?;
    record_checks(&db, &run_id, &checks, crate::settings::now_ms() as i64)
}

/// The fix run the Autopilot self-fix watch wants started right now, if any:
/// the last code-agent run's red auto-checks — the first automatic pass, or
/// the one backoff retry a failed first pass still has coming.
#[tauri::command]
pub fn self_fix_pending(
    state: tauri::State<'_, AppState>,
) -> Result<Option<PendingSelfFix>, String> {
    let project = open_project(&state)?;
    // Per-project opt-out: this repo never self-edits, so no fix run is ever
    // pending here (self_fix_watch(false) = Disabled).
    if !project.self_edit_allowed() {
        return Ok(None);
    }
    let db = project.db.lock().map_err(|error| error.to_string())?;
    let last = latest_run_checks(&db)?;
    Ok(match self_fix_watch(true, last.as_ref()) {
        SelfFixWatch::Pending(pending) | SelfFixWatch::Retry(pending) => Some(pending),
        _ => None,
    })
}

// -----------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ---- pure helpers -------------------------------------------------

    #[test]
    fn sanitize_label_drops_shell_metacharacters() {
        assert_eq!(sanitize_label("fix Test \"suite\""), "fix Test suite");
        assert_eq!(
            sanitize_label("rm -rf /; echo $HOME `whoami` %PATH%"),
            "rm -rf / echo HOME whoami PATH"
        );
        assert_eq!(sanitize_label("multi\nline\tlabel"), "multi line label");
        assert_eq!(sanitize_label("!!!"), "self-fix");
        assert_eq!(sanitize_label("   "), "self-fix");
        let long = sanitize_label(&"a".repeat(500));
        assert!(long.len() <= 100, "len {}", long.len());
    }

    #[test]
    fn checkpoint_shas_must_be_hex_of_git_length() {
        assert!(is_checkpoint_sha("abc1234"));
        assert!(is_checkpoint_sha(&"0123abcd".repeat(5)));
        assert!(!is_checkpoint_sha("HEAD"));
        assert!(!is_checkpoint_sha("abc; rm -rf /"));
        assert!(!is_checkpoint_sha("123456")); // too short
        assert!(!is_checkpoint_sha(""));
    }

    #[test]
    fn parse_log_line_reads_the_unit_separator_layout() {
        let line = "abc1234def5678abc1234def5678abc1234def5\x1f9999999999999999999999999999999999999999\x1f1700000000\x1fnexora-maintenance: self-fix";
        let (sha, parent, ms, subject) = parse_log_line(line).unwrap();
        assert_eq!(sha, "abc1234def5678abc1234def5678abc1234def5");
        assert_eq!(
            parent.as_deref(),
            Some("9999999999999999999999999999999999999999")
        );
        assert_eq!(ms, 1_700_000_000_000);
        assert_eq!(subject, "nexora-maintenance: self-fix");
        assert_eq!(checkpoint_label(&subject), Some("self-fix"));
        // Root commit (no parent) and junk rows.
        let root_commit =
            "abc1234def5678abc1234def5678abc1234def5\x1f\x1f1700000000\x1fnexora-maintenance: init";
        assert_eq!(parse_log_line(root_commit).unwrap().1, None);
        assert!(parse_log_line("not a log row").is_none());
        assert!(checkpoint_label("chore: unrelated").is_none());
    }

    // ---- self-fix watch ------------------------------------------------

    fn check(label: &str, ok: bool) -> CheckRecord {
        CheckRecord {
            label: label.to_string(),
            command: format!("npm run {}", label.to_lowercase()),
            ok,
            failure: (!ok).then(|| "exit 1 in 3s".to_string()),
        }
    }

    fn last_run(task: &str, checks: Vec<CheckRecord>) -> LastRunChecks {
        LastRunChecks {
            run_id: "run-1".to_string(),
            task: task.to_string(),
            checks,
        }
    }

    #[test]
    fn fix_run_task_detection_covers_both_passes_and_rejects_user_tasks() {
        assert!(is_fix_run_task(
            "Maintenance self-fix (attempt 1): fix Build"
        ));
        assert!(is_fix_run_task(
            "Maintenance self-fix retry (attempt 2): fix Build"
        ));
        assert!(!is_fix_run_task(
            "Add a brake-light toggle to CarController"
        ));
        // A user task that merely mentions the words is not a fix run.
        assert!(!is_fix_run_task(
            "Maintenance of the fleet: self-fix the paint job"
        ));
    }

    #[test]
    fn self_fix_watch_retries_a_failed_fix_once_then_never_loops() {
        let red = || {
            vec![
                check("Build", true),
                check("Test", false),
                check("Lint", false),
            ]
        };
        // Off switch.
        assert_eq!(
            self_fix_watch(false, Some(&last_run("add a button", red()))),
            SelfFixWatch::Disabled
        );
        // Nothing to watch yet.
        assert_eq!(self_fix_watch(true, None), SelfFixWatch::Idle);
        assert_eq!(
            self_fix_watch(true, Some(&last_run("add a button", vec![]))),
            SelfFixWatch::Idle
        );
        // Green last run → nothing to do.
        assert_eq!(
            self_fix_watch(
                true,
                Some(&last_run("add a button", vec![check("Test", true)]))
            ),
            SelfFixWatch::Green
        );
        // Red checks on a user run → the first automatic fix pass (pass 1),
        // carrying EVERY check of the run (green + red), so the loop re-runs
        // all of them and a fix that breaks the green Build is caught
        // immediately.
        let SelfFixWatch::Pending(pending) =
            self_fix_watch(true, Some(&last_run("add a button", red())))
        else {
            panic!("expected a pending fix run");
        };
        assert_eq!(pending.run_id, "run-1");
        assert_eq!(pending.pass, 1);
        assert_eq!(pending.checks.len(), 3);
        assert_eq!(pending.checks[0].label, "Build");
        assert!(pending.checks[0].ok);
        assert_eq!(pending.checks[1].label, "Test");
        assert!(!pending.checks[1].ok);
        assert_eq!(pending.checks[2].label, "Lint");
        assert!(!pending.checks[2].ok);
        // A red FIRST-PASS fix run still has the one backoff retry in its
        // budget — it starts on the next scan, with the fix run's own checks.
        let SelfFixWatch::Retry(retry) = self_fix_watch(
            true,
            Some(&last_run(
                "Maintenance self-fix (attempt 1): tests are red",
                vec![check("Test", false)],
            )),
        ) else {
            panic!("expected the backoff retry");
        };
        assert_eq!(retry.run_id, "run-1");
        assert_eq!(retry.pass, 2);
        assert_eq!(retry.checks.len(), 1);
        // A red RETRY run ends the automatic budget — needs attention, no loop.
        assert_eq!(
            self_fix_watch(
                true,
                Some(&last_run(
                    "Maintenance self-fix retry (attempt 1): tests are red",
                    vec![check("Test", false)]
                ))
            ),
            SelfFixWatch::NeedsAttention
        );
        // A green fix run is simply green.
        assert_eq!(
            self_fix_watch(
                true,
                Some(&last_run(
                    "Maintenance self-fix (attempt 1): tests are red",
                    vec![check("Test", true)]
                ))
            ),
            SelfFixWatch::Green
        );
    }

    #[test]
    fn check_records_round_trip_through_the_project_database() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/014_code_agent_runs.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/017_code_agent_checks.sql"))
            .unwrap();
        db.execute(
            "INSERT INTO code_agent_runs
               (run_id, task, project_root, status, provider_id, model, started_at_ms, summary)
             VALUES ('run-1', 'add a button', '/tmp/p', 'succeeded', 'local', 'm', 1000, '')",
            [],
        )
        .unwrap();

        record_checks(
            &db,
            "run-1",
            &[check("Build", true), check("Test", false)],
            1500,
        )
        .unwrap();
        // Idempotent: re-recording replaces the run's earlier rows.
        record_checks(&db, "run-1", &[check("Test", false)], 1600).unwrap();

        let last = latest_run_checks(&db).unwrap().unwrap();
        assert_eq!(last.run_id, "run-1");
        assert_eq!(last.task, "add a button");
        assert_eq!(last.checks, vec![check("Test", false)]);

        // No runs at all → nothing to watch.
        let empty = rusqlite::Connection::open_in_memory().unwrap();
        empty
            .execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        empty
            .execute_batch(include_str!("../migrations/014_code_agent_runs.sql"))
            .unwrap();
        assert!(latest_run_checks(&empty).unwrap().is_none());
    }

    // ---- git round-trips (skipped when git is unavailable) -------------

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn init_repo(dir: &Path) {
        for args in [
            vec!["init"],
            vec!["config", "user.name", "Nexora Test"],
            vec!["config", "user.email", "test@nexora.local"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            let ok = std::process::Command::new("git")
                .args(&args)
                .current_dir(dir)
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false);
            if !ok {
                panic!("git {args:?} failed in test repo");
            }
        }
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn checkpoint_then_rollback_restores_the_pre_fix_state() {
        if !git_available() {
            eprintln!("skipping: git not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        write_file(dir.path(), "src/lib.rs", "fn original() {}");
        write_file(dir.path(), ".gitignore", "keep.log\n");

        let checkpoint =
            tauri::async_runtime::block_on(create_checkpoint(dir.path(), "self-fix: tests"))
                .unwrap();
        assert!(is_checkpoint_sha(&checkpoint.sha));
        assert_eq!(checkpoint.label, "self-fix: tests");
        // Fresh repo → the checkpoint is a root commit.
        assert_eq!(checkpoint.parent_sha, None);

        // The "fix" the agent wants to undo.
        write_file(dir.path(), "src/lib.rs", "fn BROKEN() {}");
        write_file(dir.path(), "extra.txt", "junk");
        write_file(dir.path(), "keep.log", "ignored build output");

        let rollback =
            tauri::async_runtime::block_on(rollback_to(dir.path(), &checkpoint.sha)).unwrap();
        assert!(rollback.restored);
        assert_eq!(rollback.sha, checkpoint.sha);
        assert_eq!(rollback.label, "self-fix: tests");

        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap(),
            "fn original() {}"
        );
        assert!(
            !dir.path().join("extra.txt").exists(),
            "rollback must remove files the fix added"
        );
        assert!(
            dir.path().join("keep.log").exists(),
            "rollback must leave git-ignored files alone"
        );

        // The checkpoint shows up in the listing, newest first.
        let listed =
            tauri::async_runtime::block_on(list_checkpoints(dir.path(), Some(10))).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].sha, checkpoint.sha);
    }

    #[test]
    fn rollback_refuses_non_checkpoint_commits_and_bad_ids() {
        if !git_available() {
            eprintln!("skipping: git not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        write_file(dir.path(), "a.txt", "one");
        // An ordinary user commit — must never be a rollback target.
        for args in [vec!["add", "-A"], vec!["commit", "-m", "my own work"]] {
            std::process::Command::new("git")
                .args(&args)
                .current_dir(dir.path())
                .output()
                .unwrap();
        }
        let head = tauri::async_runtime::block_on(git(dir.path(), &["rev-parse", "HEAD"])).unwrap();

        let error = tauri::async_runtime::block_on(rollback_to(dir.path(), &head)).unwrap_err();
        assert!(error.contains("refusing"), "error: {error}");

        for bad in ["HEAD", "main", "abc; rm -rf /", ""] {
            assert!(
                tauri::async_runtime::block_on(rollback_to(dir.path(), bad)).is_err(),
                "must reject: {bad}"
            );
        }
    }

    #[test]
    fn checkpoints_need_a_git_repository() {
        if !git_available() {
            eprintln!("skipping: git not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let error =
            tauri::async_runtime::block_on(create_checkpoint(dir.path(), "self-fix")).unwrap_err();
        assert!(error.contains("git repository"), "error: {error}");
        // Listing an un-versioned folder is simply empty; rollback is refused.
        assert!(
            tauri::async_runtime::block_on(list_checkpoints(dir.path(), None))
                .unwrap()
                .is_empty()
        );
    }
}
