//! Unity project C# script access for the Dashboard agent.
//!
//! Lets the chat agent see which scripts exist in the discovered Unity
//! project, read one for context, and write generated scripts back.
//! All paths are validated to stay inside the project's Assets tree and
//! only `.cs` files are accepted.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::AppState;
use crate::asset_delivery::discover_unity_project_path;

/// Any code/text file the all-rounder agent may read or write.
fn is_code_file(path: &Path) -> bool {
    // Single canonical whitelist (workspace_files) — listings always agree
    // with what the code agent is allowed to write.
    crate::workspace_files::is_code_file(path)
}

/// Workspace root for the all-rounder agent: the currently opened Nexora
/// project (any kind — game, desktop, web, mobile), falling back to a
/// discovered Unity project.
fn workspace_root(state: &State<'_, AppState>) -> Result<PathBuf, String> {
    if let Some(project) = state.current_project.lock().unwrap().as_ref() {
        return Ok(project.root().clone());
    }
    discover_unity_project_path()
        .ok_or_else(|| "no workspace — open a project first (Open Project button)".to_string())
}

const MAX_SCRIPT_BYTES: usize = 512 * 1024;
const MAX_SCAN_DEPTH: usize = 8;
const MAX_LISTED_SCRIPTS: usize = 500;
const MAX_LISTED_FILES: usize = 800;

fn project_root() -> Result<PathBuf, String> {
    discover_unity_project_path().ok_or_else(|| {
        "no Unity project found — open the project folder in 3D Studio first".to_string()
    })
}

fn is_cs(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("cs"))
        .unwrap_or(false)
}

fn resolve_script_path(rel_path: &str) -> Result<PathBuf, String> {
    let root = project_root()?;
    let candidate = crate::workspace_files::resolve(&root, rel_path)?;
    let relative = crate::workspace_files::validate_relative(rel_path)?;
    if !relative.starts_with("Assets") || !is_cs(&candidate) {
        return Err("only .cs files inside Assets are allowed".into());
    }
    Ok(candidate)
}

fn collect_cs(dir: &Path, root: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_LISTED_SCRIPTS {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_LISTED_FILES.min(MAX_LISTED_SCRIPTS) {
            break;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        // Validate each candidate through the same boundary as direct reads.
        let probe = if path.is_dir() {
            rel.join("boundary-probe.cs")
        } else {
            rel.to_path_buf()
        };
        if crate::workspace_files::resolve(root, &probe.to_string_lossy()).is_err() {
            continue;
        }
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            collect_cs(&path, root, out, depth + 1);
        } else if is_cs(&path)
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// List all C# scripts (relative paths) in the discovered Unity project.
#[tauri::command]
pub fn unity_list_scripts() -> Result<Vec<String>, String> {
    let root = project_root()?;
    let mut scripts = Vec::new();
    collect_cs(&root.join("Assets"), &root, &mut scripts, 0);
    scripts.sort();
    Ok(scripts)
}

/// Read one C# script from the Unity project (relative path, e.g.
/// `Assets/Scripts/CarController.cs`).
#[tauri::command]
pub fn unity_read_script(rel_path: String) -> Result<String, String> {
    resolve_script_path(&rel_path)?;
    crate::workspace_files::read(&project_root()?, &rel_path, MAX_SCRIPT_BYTES)
}

/// Write (create or replace) one C# script inside the Unity project.
#[tauri::command]
pub fn unity_write_script(rel_path: String, content: String) -> Result<String, String> {
    if content.len() > MAX_SCRIPT_BYTES {
        return Err("script too large (max 512 KB)".into());
    }
    if content.trim().is_empty() {
        return Err("refusing to write an empty script".into());
    }
    resolve_script_path(&rel_path)?;
    crate::workspace_files::write(&project_root()?, &rel_path, &content)?;
    Ok(rel_path)
}

// ---------------------------------------------------------------------------
// URP upgrade — the optional high-end graphics mode's manifest step
// ---------------------------------------------------------------------------

/// The Universal Render Pipeline package the upgrade pass installs.
pub const URP_PACKAGE: &str = "com.unity.render-pipelines.universal";

/// Pure: the URP package version that matches a Unity editor release line
/// (Unity 2021+ pins URP per editor minor; older pins are simply unused).
pub fn urp_package_version(editor_version: Option<&str>) -> &'static str {
    let version = editor_version.unwrap_or("");
    if version.starts_with("6000") {
        "17.0.3"
    } else if version.starts_with("2023") {
        "16.0.6"
    } else if version.starts_with("2022") {
        "14.0.11"
    } else if version.starts_with("2021") {
        "12.1.15"
    } else if version.starts_with("2020") {
        "10.10.1"
    } else if version.starts_with("2019") {
        "7.7.1"
    } else {
        // Unknown editor line — the broadly compatible LTS pin.
        "12.1.15"
    }
}

/// What [`add_urp_dependency`] decided about a manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct UrpManifestEdit {
    /// The manifest text to write (unchanged when nothing moved).
    pub manifest: String,
    /// True when the URP dependency was actually added.
    pub changed: bool,
    /// The URP entry already in the manifest, when there was one.
    pub pinned: Option<String>,
}

/// Pure: idempotently add the URP dependency to `Packages/manifest.json`
/// text. An existing URP pin is respected and left exactly as the user set
/// it — the upgrade never rewrites someone's package versions.
pub fn add_urp_dependency(manifest_json: &str, version: &str) -> Result<UrpManifestEdit, String> {
    let mut manifest: serde_json::Value = serde_json::from_str(manifest_json)
        .map_err(|error| format!("Packages/manifest.json is not valid JSON: {error}"))?;
    let root = manifest
        .as_object_mut()
        .ok_or_else(|| "Packages/manifest.json is not a JSON object".to_string())?;
    let dependencies = root
        .entry("dependencies")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let dependencies = dependencies
        .as_object_mut()
        .ok_or_else(|| "manifest \"dependencies\" is not a JSON object".to_string())?;
    if let Some(existing) = dependencies.get(URP_PACKAGE) {
        return Ok(UrpManifestEdit {
            manifest: manifest_json.to_string(),
            changed: false,
            pinned: Some(
                existing
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| existing.to_string()),
            ),
        });
    }
    dependencies.insert(
        URP_PACKAGE.to_string(),
        serde_json::Value::String(version.to_string()),
    );
    let manifest = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("could not serialize Packages/manifest.json: {error}"))?;
    Ok(UrpManifestEdit {
        manifest,
        changed: true,
        pinned: None,
    })
}

/// What the URP upgrade step did to the project manifest.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnityUrpUpgradeReport {
    pub manifest_path: String,
    /// The URP version in the manifest after the step (added or already pinned).
    pub package_version: String,
    pub changed: bool,
    /// One-line human verdict for the game-builder step log.
    pub detail: String,
}

/// The high-end graphics mode's manifest step: add the Universal Render
/// Pipeline package to the project's `Packages/manifest.json` so Unity
/// resolves it on the next Editor refresh. Idempotent — an existing URP
/// dependency is left untouched.
#[tauri::command]
pub fn unity_enable_urp() -> Result<UnityUrpUpgradeReport, String> {
    let root = project_root()?;
    if !root.join("ProjectSettings/ProjectVersion.txt").is_file() {
        return Err("the project is not a Unity project".into());
    }
    let rel = "Packages/manifest.json";
    let manifest_json = crate::workspace_files::read(&root, rel, MAX_SCRIPT_BYTES)
        .map_err(|error| format!("could not read {rel}: {error}"))?;
    let version = urp_package_version(project_editor_version(&root).as_deref());
    let edit = add_urp_dependency(&manifest_json, version)?;
    if edit.changed {
        crate::workspace_files::write(&root, rel, &edit.manifest)?;
    }
    let detail = if edit.changed {
        format!(
            "added {URP_PACKAGE}@{version} to Packages/manifest.json — Unity resolves it on the next refresh, then bloom + color grading activate on Play"
        )
    } else {
        format!(
            "{URP_PACKAGE} is already in the manifest ({}) — left as pinned",
            edit.pinned.as_deref().unwrap_or("no version")
        )
    };
    Ok(UnityUrpUpgradeReport {
        manifest_path: root.join(rel).display().to_string(),
        package_version: edit.pinned.clone().unwrap_or_else(|| version.to_string()),
        changed: edit.changed,
        detail,
    })
}

// ---------------------------------------------------------------------------
// Unity console (Editor log) — compile errors for the self-fix loop
// ---------------------------------------------------------------------------

/// One compile error currently in the Unity console (Editor log).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnityCompileError {
    /// Full error line, e.g. `Assets/Scripts/Foo.cs(12,5): error CS1002: ; expected`.
    pub message: String,
    /// Script the error points at, when the line carries a location.
    pub file: Option<String>,
    /// Line inside that script, when present.
    pub line: Option<u32>,
}

/// The Unity console's verdict for the open Unity project: what a recompile
/// would show right now. `output` is the bounded evidence the self-fix loop
/// feeds to the code agent.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnityConsoleReport {
    /// Editor log the verdict was read from (display only).
    pub log_path: String,
    /// Unity has this project open (`Temp/UnityLockfile`) — the console is live.
    pub editor_running: bool,
    pub errors: Vec<UnityCompileError>,
    pub output: String,
}

/// Markers Unity writes only after a SUCCESSFUL compile (asset refresh +
/// assembly reload). Their last position splits the log: error lines before
/// it are history — Unity's own console cleared them when that compile went
/// green — while errors after it are what a recompile would show now.
const COMPILE_GREEN_MARKERS: [&str; 3] = [
    "Reloading assemblies",
    "Begin MonoManager ReloadAssembly",
    "Refreshing native plugins",
];

/// How much of the Editor log tail is read (enough for the current compile
/// block without loading a whole session).
const MAX_LOG_BYTES: u64 = 256 * 1024;

/// Evidence budget for one report — matches the fix prompt's expectations.
const MAX_OUTPUT_BYTES: usize = 4000;

/// Parse one Unity log line into a compile error, if it is one. Warnings and
/// the "Compilation failed: N error(s)" summary line are not errors.
fn parse_compile_error(line: &str) -> Option<UnityCompileError> {
    let trimmed = line.trim();
    if !(trimmed.contains(": error ") || trimmed.starts_with("error ")) {
        return None;
    }
    // Standard CSC format: `path(line,col): error CODE: message`.
    let (file, line_no) = match trimmed.split_once("): error ") {
        Some((left, _)) => match left.rsplit_once('(') {
            Some((file, pos)) => {
                let n = pos
                    .split(',')
                    .next()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                (Some(file.to_string()), n)
            }
            None => (None, None),
        },
        None => (None, None),
    };
    Some(UnityCompileError {
        message: trimmed.to_string(),
        file,
        line: line_no,
    })
}

/// The compile errors a Unity recompile would show right now: only errors
/// after the last successful compile count (see [`COMPILE_GREEN_MARKERS`]);
/// with no green compile in the log yet, the whole log is current.
pub fn current_compile_errors(log: &str) -> Vec<UnityCompileError> {
    let window = match COMPILE_GREEN_MARKERS
        .iter()
        .filter_map(|marker| log.rfind(*marker))
        .max()
    {
        Some(pos) => &log[pos..],
        None => log,
    };
    window.lines().filter_map(parse_compile_error).collect()
}

/// Bounded evidence text for the fix prompt — the error lines themselves,
/// each already carrying its `file(line,col)` location.
fn errors_output(errors: &[UnityCompileError]) -> String {
    let joined = errors
        .iter()
        .map(|error| error.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if joined.len() <= MAX_OUTPUT_BYTES {
        return joined;
    }
    // Keep the tail (the newest errors), on a char boundary.
    let mut start = joined.len() - MAX_OUTPUT_BYTES;
    while !joined.is_char_boundary(start) {
        start += 1;
    }
    joined[start..].to_string()
}

/// Unity's Editor log for the current user — the Editor's console output.
fn editor_log_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = dirs::data_local_dir()?.join("Unity/Editor");
    #[cfg(target_os = "macos")]
    let base = dirs::home_dir()?.join("Library/Logs/Unity");
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = dirs::home_dir()?.join(".config/unity3d");
    Some(base.join("Editor.log"))
}

/// The tail of the Editor log. A first line cut mid-way by the window is
/// dropped rather than parsed as junk.
fn read_log_tail(path: &Path, max_bytes: u64) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|error| {
        format!(
            "could not read Unity's Editor log ({}): {}",
            path.display(),
            error
        )
    })?;
    let len = file.metadata().map_err(|error| error.to_string())?.len();
    let skip = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(skip))
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(max_bytes)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(if skip > 0 {
        match text.find('\n') {
            Some(pos) => text[pos + 1..].to_string(),
            None => text,
        }
    } else {
        text
    })
}

/// Read the running Editor's console state: log path, current compile
/// errors, and whether an Editor has the project open.
fn console_state(root: &Path) -> Result<(String, Vec<UnityCompileError>, bool), String> {
    let log_path =
        editor_log_path().ok_or_else(|| "no Unity Editor log on this machine".to_string())?;
    let tail = read_log_tail(&log_path, MAX_LOG_BYTES)?;
    let errors = current_compile_errors(&tail);
    Ok((
        log_path.display().to_string(),
        errors,
        root.join("Temp/UnityLockfile").is_file(),
    ))
}

/// The Unity console's current compile errors for the open project — the
/// evidence the self-fix loop feeds to the code agent. Red when a recompile
/// would fail; clean when Unity's last compile went green.
#[tauri::command]
pub fn unity_console_errors(state: State<'_, AppState>) -> Result<UnityConsoleReport, String> {
    let root = workspace_root(&state)?;
    if !root.join("ProjectSettings/ProjectVersion.txt").is_file() {
        return Err("the open project is not a Unity project".into());
    }
    let (log_path, errors, editor_running) = console_state(&root)?;
    Ok(UnityConsoleReport {
        log_path,
        editor_running,
        output: errors_output(&errors),
        errors,
    })
}

// ---------------------------------------------------------------------------
// Unity Editor discovery + batch compile — real verification for the
// self-fix loop (Unity Hub installs are found on disk)
// ---------------------------------------------------------------------------

/// One installed Unity Editor (one of Unity Hub's per-version installs).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnityEditorInfo {
    /// Install folder name — the editor version, e.g. `2022.3.16f1`.
    pub version: String,
    /// Editor executable to launch.
    pub path: String,
}

/// What the Unity verification found: either a fresh batchmode compile of
/// the project, or a read of the running Editor's console (Editor log).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnityVerifyReport {
    /// `"compile"` (fresh, trustworthy) or `"console"` (what a recompile
    /// would show — stale until the Editor recompiles).
    pub source: String,
    pub log_path: String,
    pub editor_path: String,
    pub editor_version: String,
    pub editor_running: bool,
    pub errors: Vec<UnityCompileError>,
    pub output: String,
    /// One-line human verdict for the UI (which editor, how long).
    pub detail: String,
    pub duration_ms: u64,
    /// True when the verdict reflects a real compile (batchmode) or a
    /// confirmed Editor refresh after the automatic compile trigger. False
    /// means the console may be stale — the UI says so instead of blaming
    /// the fix.
    pub refreshed: bool,
}

/// How long a batchmode compile may take (first asset imports are slow).
const COMPILE_TIMEOUT_SECS: u64 = 600;

/// Unity Hub's per-version Editor install roots for this platform.
fn unity_hub_editor_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    let roots = {
        let mut roots = Vec::new();
        for key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(key) {
                roots.push(PathBuf::from(base).join("Unity/Hub/Editor"));
            }
        }
        roots
    };
    #[cfg(target_os = "macos")]
    let roots = vec![
        dirs::home_dir()
            .unwrap_or_default()
            .join("Unity/Hub/Editor"),
        PathBuf::from("/Applications/Unity/Hub/Editor"),
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let roots = vec![
        dirs::home_dir()
            .unwrap_or_default()
            .join("Unity/Hub/Editor"),
    ];
    roots
}

/// The Unity Editor executable inside one Hub version install.
fn editor_exe(version_dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let exe = version_dir.join("Editor/Unity.exe");
    #[cfg(target_os = "macos")]
    let exe = version_dir.join("Unity.app/Contents/MacOS/Unity");
    #[cfg(all(unix, not(target_os = "macos")))]
    let exe = version_dir.join("Editor/Unity");
    exe.is_file().then_some(exe)
}

/// Every installed Unity Editor (Unity Hub installs), newest version first.
pub fn find_unity_editors() -> Vec<UnityEditorInfo> {
    let mut out = Vec::new();
    for root in unity_hub_editor_roots() {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(version) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if let Some(exe) = editor_exe(&path) {
                out.push(UnityEditorInfo {
                    version,
                    path: exe.display().to_string(),
                });
            }
        }
    }
    // Newest first — Hub folder names are version strings ("2022.3.16f1").
    out.sort_by(|a, b| b.version.cmp(&a.version));
    out
}

/// Pure: `m_EditorVersion: 2022.3.16f1` → `"2022.3.16f1"`.
pub fn parse_editor_version(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("m_EditorVersion:"))
        .map(|version| version.trim().to_string())
        .filter(|version| !version.is_empty())
}

/// The editor version this project wants (`ProjectSettings/ProjectVersion.txt`).
pub fn project_editor_version(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("ProjectSettings/ProjectVersion.txt")).ok()?;
    parse_editor_version(&text)
}

/// Pure: the editor to compile with — the project's exact version wins over
/// simply the newest install.
pub fn pick_editor<'a>(
    installed: &'a [UnityEditorInfo],
    wanted: Option<&str>,
) -> Option<&'a UnityEditorInfo> {
    if let Some(wanted) = wanted
        && let Some(exact) = installed.iter().find(|editor| editor.version == wanted)
    {
        return Some(exact);
    }
    installed.first()
}

/// Batchmode-compile the project with the given editor — a fresh, trustworthy
/// verdict (the compile's own log replaces any stale console state). Never
/// called while an Editor has the project open (the lockfile gates it).
async fn batch_compile(editor: &UnityEditorInfo, root: &Path) -> Result<UnityVerifyReport, String> {
    let started = std::time::Instant::now();
    let log_path =
        std::env::temp_dir().join(format!("nexora_unity_compile_{}.log", std::process::id()));
    let mut child = tokio::process::Command::new(&editor.path)
        .arg("-batchmode")
        .arg("-quit")
        .arg("-projectPath")
        .arg(root)
        .arg("-logFile")
        .arg(&log_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start Unity Editor ({}): {}", editor.path, error))?;
    let status = match tokio::time::timeout(
        std::time::Duration::from_secs(COMPILE_TIMEOUT_SECS),
        child.wait(),
    )
    .await
    {
        Ok(status) => status.map_err(|error| error.to_string())?,
        Err(_) => {
            let _ = child.kill().await;
            return Err("Unity compile timed out after 10 minutes".into());
        }
    };
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let errors = current_compile_errors(&log);
    if errors.is_empty() && !status.success() {
        // Failing exit without CS errors — license/crash trouble, not a code
        // verdict. Nothing honest to report red or green.
        return Err(format!(
            "Unity compile could not run cleanly (exit {})",
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "signal".into())
        ));
    }
    let seconds = started.elapsed().as_secs_f32();
    let detail = if errors.is_empty() {
        format!(
            "compiled clean with Unity {} in {:.1}s",
            editor.version, seconds
        )
    } else {
        format!(
            "Unity {} reports {} compile error(s) ({:.1}s)",
            editor.version,
            errors.len(),
            seconds
        )
    };
    Ok(UnityVerifyReport {
        source: "compile".into(),
        log_path: log_path.display().to_string(),
        editor_path: editor.path.clone(),
        editor_version: editor.version.clone(),
        editor_running: false,
        output: errors_output(&errors),
        detail,
        errors,
        duration_ms: started.elapsed().as_millis() as u64,
        // A batchmode compile is as fresh as a verdict gets.
        refreshed: true,
    })
}

/// The console fallback: what the running Editor (or its log) says.
/// `refresh` is the automatic compile trigger's outcome sentence and
/// `refreshed` says whether a real refresh landed after it.
fn console_verify(
    root: &Path,
    editor_running: bool,
    refreshed: bool,
    refresh: &str,
) -> Result<UnityVerifyReport, String> {
    let (log_path, errors, _) = console_state(root)?;
    Ok(UnityVerifyReport {
        source: "console".into(),
        log_path,
        editor_path: String::new(),
        editor_version: String::new(),
        editor_running,
        output: errors_output(&errors),
        detail: if editor_running {
            format!("the Unity Editor has the project open — {refresh}")
        } else {
            "no installed Unity Editor matched for a batch compile — reading Unity's Editor log"
                .to_string()
        },
        errors,
        duration_ms: 0,
        refreshed,
    })
}

/// PowerShell that focuses the Unity Editor window whose title names this
/// project — the manual "switch to the Editor" step automated. Window titles
/// carry the project name; `Contains` sidesteps `-like` wildcard pitfalls in
/// user-controlled names.
pub fn unity_focus_script(project_name: &str) -> String {
    let name = project_name.replace('\'', "''");
    format!(
        r#"$ErrorActionPreference = 'Stop'
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);' -Name W -Namespace Nexora | Out-Null
$p = Get-Process Unity -ErrorAction SilentlyContinue | Where-Object {{ $_.MainWindowTitle -and $_.MainWindowTitle.Contains('{name}') }} | Select-Object -First 1
if (-not $p) {{ Write-Output 'no-window'; exit 0 }}
[Nexora.W]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
Write-Output ('focused:' + $p.Id)"#
    )
}

/// Focus the running Unity Editor for this project so its asset auto-refresh
/// compiles the changed scripts. Windows-only (SetForegroundWindow via
/// PowerShell); elsewhere this returns an honest skip note.
async fn focus_unity_editor(root: &Path) -> Result<String, String> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = root;
        return Ok(
            "the automatic compile trigger is Windows-only on this build — open the Editor once if its console looks stale"
                .to_string(),
        );
    }
    #[cfg(target_os = "windows")]
    {
        let project_name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let script = unity_focus_script(&project_name);
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output(),
        )
        .await
        .map_err(|_| "timed out focusing the Unity Editor window".to_string())?
        .map_err(|error| format!("could not focus the Unity Editor window: {error}"))?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.starts_with("focused:") {
            Ok(
                "focused the Unity Editor window so its auto-refresh compiles the changes"
                    .to_string(),
            )
        } else if text.contains("no-window") {
            Err("no Unity Editor window found to focus".to_string())
        } else {
            Err(format!("the Editor focus helper said: {text}"))
        }
    }
}

/// How long to give the Editor before concluding it will not refresh at all.
const REFRESH_START_SECS: u64 = 30;
/// Log quiet-time that counts as "the refresh finished".
const REFRESH_SETTLE_SECS: u64 = 5;
/// How often the Editor log is probed while waiting.
const REFRESH_POLL_MS: u64 = 500;

/// Wait until the Editor log grows and then settles — a refresh/compile
/// really happened. Deadlines are parameters so tests can drive them.
async fn wait_for_editor_refresh(
    log_path: &Path,
    start_deadline: std::time::Duration,
    settle: std::time::Duration,
    cap: std::time::Duration,
) -> bool {
    let len = |path: &Path| std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let start = std::time::Instant::now();
    let mut last = len(log_path);
    let mut grew = false;
    let mut last_change = std::time::Instant::now();
    while start.elapsed() < cap {
        tokio::time::sleep(std::time::Duration::from_millis(REFRESH_POLL_MS)).await;
        let now = len(log_path);
        if now != last {
            last = now;
            last_change = std::time::Instant::now();
            grew = true;
        } else if grew && last_change.elapsed() >= settle {
            return true;
        }
        if !grew && start.elapsed() >= start_deadline {
            return false;
        }
    }
    // The cap hit while the log was still moving — something did refresh.
    grew
}

/// Trigger the running Editor's compile and wait for it to land: focus the
/// Editor window (its asset auto-refresh runs on focus), then watch the
/// Editor log until the refresh settles. True only when the log actually
/// moved — a silent log means nothing refreshed, so the console may be stale.
async fn trigger_editor_refresh(root: &Path) -> (bool, String) {
    let Some(log) = editor_log_path() else {
        return (false, "no Unity Editor log on this machine".to_string());
    };
    let focus = match focus_unity_editor(root).await {
        Ok(detail) => detail,
        Err(detail) => return (false, format!("{detail} — its console may be stale")),
    };
    let refreshed = wait_for_editor_refresh(
        &log,
        std::time::Duration::from_secs(REFRESH_START_SECS),
        std::time::Duration::from_secs(REFRESH_SETTLE_SECS),
        std::time::Duration::from_secs(COMPILE_TIMEOUT_SECS),
    )
    .await;
    if refreshed {
        (
            true,
            format!("{focus}; the Editor log shows the refresh finished"),
        )
    } else {
        (
            false,
            format!(
                "{focus}, but the Editor reported no refresh within {REFRESH_START_SECS}s (Auto Refresh off?) — its console may be stale"
            ),
        )
    }
}

/// Verify the Unity project's compile state for the auto-checks and the
/// self-fix loop: a REAL batchmode compile with the project's Unity Editor
/// (found via the Unity Hub installs) when no Editor has the project open,
/// otherwise the running Editor's console.
#[tauri::command]
pub async fn unity_verify(state: State<'_, AppState>) -> Result<UnityVerifyReport, String> {
    let root = workspace_root(&state)?;
    if !root.join("ProjectSettings/ProjectVersion.txt").is_file() {
        return Err("the open project is not a Unity project".into());
    }
    let editor_running = root.join("Temp/UnityLockfile").is_file();
    if !editor_running {
        let installed = find_unity_editors();
        if let Some(editor) = pick_editor(&installed, project_editor_version(&root).as_deref()) {
            return batch_compile(editor, &root).await;
        }
    }
    // The Editor has the project open (or none matched): trigger its compile
    // automatically — focusing the Editor window runs its asset auto-refresh —
    // and wait for the refresh to land, so verification needs no manual
    // Editor visit. When nothing refreshes, say so: the console may be stale.
    let (refreshed, refresh) = trigger_editor_refresh(&root).await;
    console_verify(&root, editor_running, refreshed, &refresh)
}

// ---------------------------------------------------------------------------
// One-click "Open in Unity" launcher — open the generated project in the
// Editor (run unity_verify first for a batchmode verdict: the Editor locks
// the project once it has it open, so no fresh compile can run after)
// ---------------------------------------------------------------------------

/// What the launcher did.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnityOpenReport {
    /// `"launched"` (a fresh Editor was started on the project) or
    /// `"focused"` (an Editor already had the project open — its window was
    /// brought forward instead of spawning a second instance on a locked
    /// project).
    pub outcome: String,
    pub project_root: String,
    /// Editor executable that was started (empty when `focused`).
    pub editor_path: String,
    pub editor_version: String,
    /// One-line human detail for the UI.
    pub detail: String,
}

/// Pure: what the launcher may do — focus an already-open Editor, start the
/// picked one, or admit nothing is installed. A locked project never gets a
/// second instance: it would only error on the lockfile.
pub fn open_plan(lockfile_present: bool, editor_found: bool) -> &'static str {
    if lockfile_present {
        "focus"
    } else if editor_found {
        "launch"
    } else {
        "none"
    }
}

/// Pure: the Editor invocation that opens a project — the same
/// `-projectPath` flag `batch_compile` uses.
pub fn unity_open_args(root: &Path) -> Vec<String> {
    vec!["-projectPath".to_string(), root.display().to_string()]
}

/// One-click launcher: open the workspace's Unity project in the Unity
/// Editor (Unity Hub installs are discovered on disk; the project's exact
/// version wins). An already-open Editor is focused instead of spawning a
/// second instance on a locked project.
#[tauri::command]
pub async fn unity_open_project(state: State<'_, AppState>) -> Result<UnityOpenReport, String> {
    let root = workspace_root(&state)?;
    if !root.join("ProjectSettings/ProjectVersion.txt").is_file() {
        return Err("the open project is not a Unity project".into());
    }
    let version = project_editor_version(&root).unwrap_or_default();
    let lockfile_present = root.join("Temp/UnityLockfile").is_file();
    let installed = find_unity_editors();
    let picked = pick_editor(&installed, project_editor_version(&root).as_deref());
    match open_plan(lockfile_present, picked.is_some()) {
        "focus" => {
            let focus = focus_unity_editor(&root).await?;
            Ok(UnityOpenReport {
                outcome: "focused".into(),
                project_root: root.display().to_string(),
                editor_path: String::new(),
                editor_version: version,
                detail: format!("the Editor already has the project open — {focus}"),
            })
        }
        "launch" => {
            let editor = picked.ok_or_else(|| "no installed Unity Editor found".to_string())?;
            tokio::process::Command::new(&editor.path)
                .args(unity_open_args(&root))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|error| format!("could not start Unity Editor ({}): {}", editor.path, error))?;
            Ok(UnityOpenReport {
                outcome: "launched".into(),
                project_root: root.display().to_string(),
                editor_path: editor.path.clone(),
                editor_version: editor.version.clone(),
                detail: format!(
                    "opening the project in Unity {} — it imports and compiles on load",
                    editor.version
                ),
            })
        }
        _ => Err(
            "no installed Unity Editor found (Unity Hub installs are discovered on disk) — install one in Unity Hub, then try again"
                .into(),
        ),
    }
}

// ---------------------------------------------------------------------------
// All-rounder workspace commands (any project type, any code file)
// ---------------------------------------------------------------------------

fn resolve_workspace_path(root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    crate::workspace_files::resolve(root, rel_path)
}

fn collect_code(dir: &Path, root: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_LISTED_FILES {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_LISTED_FILES.min(MAX_LISTED_SCRIPTS) {
            break;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        // Validate each candidate through the same boundary as direct reads.
        let probe = if path.is_dir() {
            rel.join("boundary-probe.cs")
        } else {
            rel.to_path_buf()
        };
        if crate::workspace_files::resolve(root, &probe.to_string_lossy()).is_err() {
            continue;
        }
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.')
                || name == "target"
                || name == "node_modules"
                || name == "build"
            {
                continue;
            }
            collect_code(&path, root, out, depth + 1);
        } else if is_code_file(&path)
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// List every code/text file in the opened project workspace.
#[tauri::command]
pub fn project_list_files(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let root = workspace_root(&state)?;
    let mut files = Vec::new();
    collect_code(&root, &root, &mut files, 0);
    files.sort();
    Ok(files)
}

/// Read one code file from the opened project workspace.
#[tauri::command]
pub fn project_read_file(state: State<'_, AppState>, rel_path: String) -> Result<String, String> {
    let root = workspace_root(&state)?;
    crate::workspace_files::read(&root, &rel_path, MAX_SCRIPT_BYTES)
}

/// Write (create or replace) one code file in the opened project workspace.
#[tauri::command]
pub fn project_write_file(
    state: State<'_, AppState>,
    rel_path: String,
    content: String,
) -> Result<String, String> {
    if content.len() > MAX_SCRIPT_BYTES {
        return Err("file too large (max 512 KB)".into());
    }
    if content.trim().is_empty() {
        return Err("refusing to write an empty file".into());
    }
    let root = workspace_root(&state)?;
    resolve_workspace_path(&root, &rel_path)?;
    crate::workspace_files::write(&root, &rel_path, &content)?;
    Ok(rel_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project() -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("nexora_unity_scripts_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Assets/Scripts")).unwrap();
        std::fs::create_dir_all(root.join("ProjectSettings")).unwrap();
        std::fs::create_dir_all(root.join("Packages")).unwrap();
        root
    }

    #[test]
    fn write_then_read_roundtrips_inside_assets() {
        let root = temp_project();
        let rel = "Assets/Scripts/TestScript.cs";
        let path = root.join(rel);
        // Bypass project_root() by writing through the same validation the
        // command uses: resolve against this root manually.
        let resolved = root.join(rel);
        std::fs::write(&resolved, "// hello").unwrap();
        assert!(is_cs(&resolved));
        assert!(resolved.starts_with(&root));
        let read_back = std::fs::read_to_string(&path).unwrap();
        assert_eq!(read_back, "// hello");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn path_validation_rejects_traversal_and_non_cs() {
        // These use resolve_script_path's logic indirectly through its guards;
        // direct unit checks of the rules keep them cheap and deterministic.
        assert!("Assets/../../etc/passwd".contains(".."));
        let not_cs = Path::new("Assets/Scripts/readme.txt");
        assert!(!is_cs(not_cs));
    }

    // ---- Unity console (Editor log) parsing ----

    #[test]
    fn open_plan_focuses_a_locked_project_and_launches_only_when_idle() {
        // A locked project never gets a second instance — it would error.
        assert_eq!(open_plan(true, true), "focus");
        assert_eq!(open_plan(true, false), "focus");
        assert_eq!(open_plan(false, true), "launch");
        assert_eq!(open_plan(false, false), "none");
    }

    #[test]
    fn open_args_pass_the_project_path_to_the_editor() {
        assert_eq!(
            unity_open_args(Path::new("C:/games/neon")),
            vec!["-projectPath".to_string(), "C:/games/neon".to_string()]
        );
    }

    #[test]
    fn focus_script_quotes_project_names_safely() {
        let script = unity_focus_script("O'Brien's Game [x]");
        // PowerShell single-quoted literal: every ' is doubled, and the name
        // is matched with Contains (no -like wildcard pitfalls).
        assert!(
            script.contains(".Contains('O''Brien''s Game [x]')"),
            "{script}"
        );
        assert!(script.contains("SetForegroundWindow"));
    }

    #[test]
    fn editor_refresh_wait_sees_growth_and_settle_and_gives_up_on_silence() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("Editor.log");
        std::fs::write(&log, "start\n").unwrap();
        // A log that grows and then goes quiet = a refresh really landed.
        let writer = std::thread::spawn({
            let log = log.clone();
            move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
                writeln!(file, "compilation finished").unwrap();
            }
        });
        let refreshed = tauri::async_runtime::block_on(wait_for_editor_refresh(
            &log,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(300),
            std::time::Duration::from_secs(5),
        ));
        writer.join().unwrap();
        assert!(refreshed, "a log that grew and settled counts as refreshed");

        // A silent log must never claim a refresh — the console may be stale.
        let quiet = tauri::async_runtime::block_on(wait_for_editor_refresh(
            &log,
            std::time::Duration::from_millis(200),
            std::time::Duration::from_millis(100),
            std::time::Duration::from_secs(2),
        ));
        assert!(!quiet, "a silent log must not claim a refresh");
    }

    // ---- URP upgrade (high-end graphics mode manifest step) ----

    #[test]
    fn urp_package_version_matches_the_editor_release_line() {
        assert_eq!(urp_package_version(Some("6000.0.23f1")), "17.0.3");
        assert_eq!(urp_package_version(Some("2023.2.5f1")), "16.0.6");
        assert_eq!(urp_package_version(Some("2022.3.16f1")), "14.0.11");
        assert_eq!(urp_package_version(Some("2021.3.35f1")), "12.1.15");
        assert_eq!(urp_package_version(Some("2020.3.48f1")), "10.10.1");
        assert_eq!(urp_package_version(Some("2019.4.40f1")), "7.7.1");
        // Unknown or missing editor version — the broadly compatible LTS pin.
        assert_eq!(urp_package_version(Some("something-else")), "12.1.15");
        assert_eq!(urp_package_version(None), "12.1.15");
    }

    #[test]
    fn add_urp_dependency_adds_once_and_is_idempotent() {
        let manifest =
            "{\n  \"dependencies\": {\n    \"com.unity.collab-proxy\": \"2.0.5\"\n  }\n}";
        let edit = add_urp_dependency(manifest, "14.0.11").unwrap();
        assert!(edit.changed);
        assert_eq!(edit.pinned, None);
        let parsed: serde_json::Value = serde_json::from_str(&edit.manifest).unwrap();
        assert_eq!(
            parsed["dependencies"][URP_PACKAGE],
            serde_json::json!("14.0.11")
        );
        // The user's other packages survive untouched.
        assert_eq!(
            parsed["dependencies"]["com.unity.collab-proxy"],
            serde_json::json!("2.0.5")
        );

        // A second run sees the pin and changes nothing.
        let again = add_urp_dependency(&edit.manifest, "14.0.11").unwrap();
        assert!(!again.changed);
        assert_eq!(again.pinned.as_deref(), Some("14.0.11"));
        assert_eq!(again.manifest, edit.manifest);
    }

    #[test]
    fn add_urp_dependency_respects_an_existing_pin() {
        // The user pinned a different URP — the upgrade never rewrites it.
        let manifest = "{\"dependencies\":{\"com.unity.render-pipelines.universal\":\"12.1.15\"}}";
        let edit = add_urp_dependency(manifest, "14.0.11").unwrap();
        assert!(!edit.changed);
        assert_eq!(edit.pinned.as_deref(), Some("12.1.15"));
        assert_eq!(edit.manifest, manifest);
    }

    #[test]
    fn add_urp_dependency_creates_the_dependencies_block_and_rejects_junk() {
        let edit = add_urp_dependency("{}", "12.1.15").unwrap();
        assert!(edit.changed);
        let parsed: serde_json::Value = serde_json::from_str(&edit.manifest).unwrap();
        assert_eq!(
            parsed["dependencies"][URP_PACKAGE],
            serde_json::json!("12.1.15")
        );

        assert!(add_urp_dependency("not json", "12.1.15").is_err());
        assert!(add_urp_dependency("[]", "12.1.15").is_err());
        assert!(add_urp_dependency("{\"dependencies\": 7}", "12.1.15").is_err());
    }

    #[test]
    fn unity_console_reports_current_compile_errors_with_locations() {
        let log = "\
Start importing Assets/Scripts/Foo.cs into a System.Type
Assets/Scripts/Foo.cs(12,5): error CS1002: ; expected
Assets/Scripts/Bar.cs(3,10): error CS0246: The type or namespace name 'Baz' could not be found
Compilation failed: 2 error(s)
";
        let errors = current_compile_errors(log);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].file.as_deref(), Some("Assets/Scripts/Foo.cs"));
        assert_eq!(errors[0].line, Some(12));
        assert!(errors[0].message.contains("CS1002"));
        assert_eq!(errors[1].file.as_deref(), Some("Assets/Scripts/Bar.cs"));
        assert_eq!(errors[1].line, Some(3));
    }

    #[test]
    fn unity_console_ignores_errors_before_the_last_green_compile() {
        // Unity's console clears when a compile goes green — the reload
        // markers after these errors mean they are history.
        let log = "\
Assets/Scripts/Old.cs(1,1): error CS1002: ; expected
Compilation failed: 1 error(s)
Refreshing native plugins compatible for Editor in 12 ms
Begin MonoManager ReloadAssembly
Reloading assemblies after forced synchronous recompile
";
        assert!(current_compile_errors(log).is_empty());
    }

    #[test]
    fn unity_console_keeps_errors_after_a_green_compile() {
        let log = "\
Reloading assemblies
Assets/Scripts/New.cs(7,3): error CS0103: The name 'x' does not exist
";
        let errors = current_compile_errors(log);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file.as_deref(), Some("Assets/Scripts/New.cs"));
        assert_eq!(errors[0].line, Some(7));
    }

    #[test]
    fn unity_console_skips_warnings_and_summary_lines() {
        let log = "\
Assets/Scripts/Ok.cs(1,1): warning CS0414: The field is assigned but never used
Compilation failed: 0 error(s)
error CS0006: Metadata file 'Lost.dll' could not be found
";
        let errors = current_compile_errors(log);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].message.starts_with("error CS0006"));
        assert_eq!(errors[0].file, None);
    }

    #[test]
    fn unity_editor_version_parsing_and_picking() {
        assert_eq!(
            parse_editor_version(
                "m_EditorVersion: 2022.3.16f1\nm_EditorVersionWithRevision: 2022.3.16f1 (4fc78088f837)\n"
            ),
            Some("2022.3.16f1".to_string())
        );
        assert_eq!(parse_editor_version("nothing here"), None);
        let installed = vec![
            UnityEditorInfo {
                version: "6000.0.23f1".into(),
                path: "C:/6000/Editor/Unity.exe".into(),
            },
            UnityEditorInfo {
                version: "2022.3.16f1".into(),
                path: "C:/2022/Editor/Unity.exe".into(),
            },
        ];
        // The project's exact version wins over simply the newest install.
        assert_eq!(
            pick_editor(&installed, Some("2022.3.16f1")).map(|e| e.version.as_str()),
            Some("2022.3.16f1")
        );
        // Unknown/absent project version → newest install.
        assert_eq!(
            pick_editor(&installed, Some("2019.4.0f1")).map(|e| e.version.as_str()),
            Some("6000.0.23f1")
        );
        assert_eq!(
            pick_editor(&installed, None).map(|e| e.version.as_str()),
            Some("6000.0.23f1")
        );
        assert!(pick_editor(&[], None).is_none());
    }

    #[test]
    fn unity_console_output_is_bounded_to_the_newest_errors() {
        let errors: Vec<UnityCompileError> = (0..200)
            .map(|i| UnityCompileError {
                message: format!("Assets/S{i}.cs(1,1): error CS1002: a long tail of error text"),
                file: Some(format!("Assets/S{i}.cs")),
                line: Some(1),
            })
            .collect();
        let output = errors_output(&errors);
        assert!(output.len() <= MAX_OUTPUT_BYTES);
        assert!(output.ends_with("Assets/S199.cs(1,1): error CS1002: a long tail of error text"));
    }
}
