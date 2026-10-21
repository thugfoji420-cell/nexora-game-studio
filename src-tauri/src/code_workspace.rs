//! User-facing code workspace backend: project-type detection and approved
//! command runs so any project — web, Android APK, Flutter, Unity, Rust, ... —
//! can be edited and built from the Code Studio page.
//!
//! File access reuses the shared [`crate::workspace_files`] boundary; command
//! execution reuses [`crate::command_exec`]'s policy + approval flow (the same
//! one the agent's `run_command` steps obey).

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::AppState;
use crate::command_exec::{self, ApprovalPrompt, CommandOutcome, UserDecision};

/// User-triggered builds can exceed the agent's 5-minute cap (first Gradle
/// builds especially), so this path gets its own, longer limit.
pub const USER_COMMAND_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAction {
    pub label: String,
    pub command: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTypeInfo {
    /// Detected project kinds, e.g. `web`, `android`, `flutter`, `rust`.
    pub kinds: Vec<String>,
    /// Suggested build/test commands for the detected kinds, in menu order.
    pub actions: Vec<ProjectAction>,
    /// Where outputs land and other practical hints.
    pub notes: Vec<String>,
}

fn action(label: &str, command: &str) -> ProjectAction {
    ProjectAction {
        label: label.to_string(),
        command: command.to_string(),
    }
}

/// Inspect a project root and describe what kind of project it is plus the
/// build/test commands that fit. Pure filesystem inspection — safe to call on
/// any folder, never mutates anything.
pub fn detect(root: &Path) -> ProjectTypeInfo {
    let mut info = ProjectTypeInfo::default();
    let file = |rel: &str| root.join(rel).is_file();

    // Web / Node — offer only the scripts the project actually declares.
    if file("package.json") {
        info.kinds.push("web".to_string());
        let scripts: Vec<String> = std::fs::read_to_string(root.join("package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|value| {
                value
                    .get("scripts")?
                    .as_object()
                    .map(|scripts| scripts.keys().cloned().collect())
            })
            .unwrap_or_default();
        info.actions
            .push(action("Install dependencies", "npm install"));
        for (script, label) in [
            ("build", "Build"),
            ("test", "Test"),
            ("lint", "Lint"),
            ("typecheck", "Typecheck"),
            ("package", "Package installer"),
        ] {
            if scripts.iter().any(|name| name == script) {
                info.actions
                    .push(action(label, &format!("npm run {script}")));
            }
        }
        info.notes.push(
            "Long-running dev servers are not started from here — use the Build/Test actions."
                .to_string(),
        );
    }

    // Android / Gradle — the APK build path the user asked for.
    let gradle_wrapper = if file("gradlew.bat") {
        Some("gradlew.bat")
    } else if file("gradlew") {
        Some(if cfg!(windows) {
            "gradlew"
        } else {
            "./gradlew"
        })
    } else {
        None
    };
    let has_gradle = gradle_wrapper.is_some()
        || file("build.gradle")
        || file("build.gradle.kts")
        || file("settings.gradle")
        || file("settings.gradle.kts");
    if has_gradle {
        info.kinds.push("android".to_string());
        let wrapper = gradle_wrapper.unwrap_or("gradle");
        info.actions.push(action(
            "Build debug APK",
            &format!("{wrapper} assembleDebug"),
        ));
        info.actions.push(action(
            "Build release APK",
            &format!("{wrapper} assembleRelease"),
        ));
        info.actions
            .push(action("Run unit tests", &format!("{wrapper} test")));
        info.actions
            .push(action("Clean build outputs", &format!("{wrapper} clean")));
        if root.join("app/src/main/AndroidManifest.xml").is_file() {
            info.notes
                .push("Debug APK output: app/build/outputs/apk/debug/".to_string());
        }
    }

    // Flutter / Dart
    if file("pubspec.yaml") {
        let text = std::fs::read_to_string(root.join("pubspec.yaml")).unwrap_or_default();
        if text.lines().any(|line| line.starts_with("flutter:")) {
            info.kinds.push("flutter".to_string());
            info.actions
                .push(action("Install dependencies", "flutter pub get"));
            info.actions
                .push(action("Build debug APK", "flutter build apk"));
            info.actions
                .push(action("Build release APK", "flutter build apk --release"));
            info.actions
                .push(action("Build web app", "flutter build web"));
            info.actions.push(action("Run tests", "flutter test"));
            info.notes
                .push("APK output: build/app/outputs/flutter-apk/".to_string());
        } else {
            info.kinds.push("dart".to_string());
            info.actions
                .push(action("Install dependencies", "dart pub get"));
            info.actions.push(action("Run tests", "dart test"));
        }
    }

    // Unity — editable here; builds run from the Unity Editor.
    if root.join("ProjectSettings/ProjectVersion.txt").is_file() {
        info.kinds.push("unity".to_string());
        info.notes.push(
            "Unity project — scripts are editable here; builds run from the Unity Editor."
                .to_string(),
        );
    }

    // Rust
    if file("Cargo.toml") {
        info.kinds.push("rust".to_string());
        info.actions.push(action("Build", "cargo build"));
        info.actions
            .push(action("Build release", "cargo build --release"));
        info.actions.push(action("Run tests", "cargo test"));
    }

    // Python
    if file("requirements.txt") || file("pyproject.toml") {
        info.kinds.push("python".to_string());
        if file("requirements.txt") {
            info.actions.push(action(
                "Install dependencies",
                "pip install -r requirements.txt",
            ));
        }
        info.actions.push(action("Run tests", "python -m pytest"));
    }

    // Java / Maven
    if file("pom.xml") {
        info.kinds.push("maven".to_string());
        info.actions
            .push(action("Package (JAR/WAR)", "mvn package"));
        info.actions.push(action("Run tests", "mvn test"));
    }

    // Go
    if file("go.mod") {
        info.kinds.push("go".to_string());
        info.actions.push(action("Build", "go build ./..."));
        info.actions.push(action("Run tests", "go test ./..."));
    }

    // .NET (also covers Unity-generated solution files at the root)
    let has_dotnet = std::fs::read_dir(root)
        .map(|entries| {
            entries.flatten().any(|entry| {
                matches!(
                    entry.path().extension().and_then(|ext| ext.to_str()),
                    Some("sln") | Some("csproj")
                )
            })
        })
        .unwrap_or(false);
    if has_dotnet {
        info.kinds.push("dotnet".to_string());
        info.actions.push(action("Build", "dotnet build"));
        info.actions.push(action("Run tests", "dotnet test"));
    }

    info
}

fn workspace_root(state: &tauri::State<'_, AppState>) -> Result<PathBuf, String> {
    state
        .current_project
        .lock()
        .unwrap()
        .as_ref()
        .map(|project| project.root().clone())
        .ok_or_else(|| "no project open — open a project first (Open Project button)".to_string())
}

/// Detect what kind of project is open and which build/test commands fit it.
#[tauri::command]
pub fn project_detect_type(state: tauri::State<'_, AppState>) -> Result<ProjectTypeInfo, String> {
    Ok(detect(&workspace_root(&state)?))
}

/// Run one user-triggered command in the opened project through the same
/// policy + approval flow as the agent's `run_command` step: restricted
/// patterns never run, Settings → Command execution decides allow/ask/off,
/// and "ask" waits for the approval dialog (any listener can resolve it via
/// `command_approval_resolve`).
#[tauri::command]
pub async fn run_project_command(
    command: String,
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<CommandOutcome, String> {
    let root = workspace_root(&state)?;
    let command = command.trim().to_string();
    if command.is_empty() {
        return Err("command is empty".to_string());
    }
    let policy = state.settings.lock().unwrap().command_execution.clone();
    let allowed = match command_exec::decide(&policy, &command) {
        command_exec::Decision::Deny => {
            return Err(match command_exec::restricted_reason(&command) {
                Some(reason) => format!(
                    "This command is blocked by the restricted-pattern guard ({reason}) and never runs."
                ),
                None => "Command execution is off in Settings → Command execution.".to_string(),
            });
        }
        command_exec::Decision::Allow => UserDecision::AllowOnce,
        command_exec::Decision::Ask => {
            let request = command_exec::ApprovalRequest {
                request_id: format!("user-cmd-{}", uuid::Uuid::now_v7()),
                command: command.clone(),
                cwd: root.display().to_string(),
                trust_key: command_exec::trust_key(&command).unwrap_or_default(),
            };
            ApprovalPrompt::Interactive(app).request(&request).await
        }
    };
    match allowed {
        UserDecision::Deny => Err("Command denied.".to_string()),
        UserDecision::AllowOnce | UserDecision::AlwaysAllow => {
            Ok(command_exec::execute(&command, &root, USER_COMMAND_TIMEOUT).await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn web_project_offers_npm_actions_only_for_declared_scripts() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "package.json",
            r#"{ "name": "demo", "scripts": { "build": "vite build", "test": "vitest" } }"#,
        );

        let info = detect(dir.path());
        assert_eq!(info.kinds, vec!["web"]);
        let commands: Vec<&str> = info.actions.iter().map(|a| a.command.as_str()).collect();
        assert!(commands.contains(&"npm install"));
        assert!(commands.contains(&"npm run build"));
        assert!(commands.contains(&"npm run test"));
        assert!(
            !commands.iter().any(|c| c.contains("lint")),
            "undeclared scripts must not be offered: {commands:?}"
        );
    }

    #[test]
    fn android_project_offers_apk_builds_and_the_debug_output_note() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "gradlew.bat", "@echo off");
        write_file(
            dir.path(),
            "build.gradle",
            "apply plugin: 'com.android.application'",
        );
        write_file(
            dir.path(),
            "app/src/main/AndroidManifest.xml",
            "<manifest/>",
        );

        let info = detect(dir.path());
        assert_eq!(info.kinds, vec!["android"]);
        let debug = info
            .actions
            .iter()
            .find(|a| a.label == "Build debug APK")
            .expect("debug APK action");
        assert_eq!(debug.command, "gradlew.bat assembleDebug");
        assert!(
            info.notes
                .iter()
                .any(|note| note.contains("app/build/outputs/apk/debug"))
        );
    }

    #[test]
    fn mixed_projects_merge_all_detected_kinds_and_actions() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "pubspec.yaml",
            "name: demo\nflutter:\n  uses-material-design: true\n",
        );
        write_file(dir.path(), "Cargo.toml", "[package]\nname = \"demo\"\n");
        write_file(
            dir.path(),
            "package.json",
            r#"{ "scripts": { "build": "tsc" } }"#,
        );

        let info = detect(dir.path());
        for kind in ["flutter", "rust", "web"] {
            assert!(info.kinds.contains(&kind.to_string()), "missing {kind}");
        }
        let commands: Vec<&str> = info.actions.iter().map(|a| a.command.as_str()).collect();
        assert!(commands.contains(&"flutter build apk"));
        assert!(commands.contains(&"cargo test"));
        assert!(commands.contains(&"npm run build"));
    }

    #[test]
    fn unknown_folder_gets_no_kinds_and_no_actions() {
        let dir = tempfile::tempdir().unwrap();
        let info = detect(dir.path());
        assert!(info.kinds.is_empty());
        assert!(info.actions.is_empty());
        assert!(info.notes.is_empty());
    }
}
