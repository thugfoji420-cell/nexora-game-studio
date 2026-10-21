//! Zero-setup offline AI: bundled llama-server sidecar + managed GGUF model.
//!
//! Two pieces make offline AI work with no user configuration beyond one
//! click:
//!
//! 1. **Engine** — `llama-server.exe` ships as a Tauri sidecar
//!    (`bundle.externalBin: ["binaries/llama-server"]`), spawned from Rust via
//!    `tauri_plugin_shell` on 127.0.0.1. If it is not present (e.g. running in
//!    dev), we fall back to a system Ollama.
//! 2. **Model** — Qwen2.5-Coder-7B Q4_K_M downloaded once into the app data
//!    dir (never the install dir — updates replace that), verified by
//!    SHA-256, then served with `-m <path> --host 127.0.0.1 --port 8080
//!    -ngl 0 --no-webui`. Progress streams to the frontend as
//!    `llama-model-download` events; nothing is downloaded without the user
//!    pressing the button.
//!
//! Everything stays loopback-only. No telemetry, no keys, no DNS for
//! inference; the only outbound request is the one-time model file fetch.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;
use tauri::Emitter;

/// Known loopback OpenAI-compatible endpoints, probed in order.
pub const LOCAL_ENDPOINTS: [&str; 5] = [
    "http://localhost:11434/v1", // Ollama
    "http://localhost:8080/v1",  // llama.cpp llama-server (sidecar)
    "http://localhost:1234/v1",  // LM Studio
    "http://localhost:8000/v1",  // vLLM
    "http://localhost:1337/v1",  // llama-server alt
];

/// The one model the zero-setup flow installs. Apache-2.0; SHA-256 is pinned
/// from the Hugging Face file page so a corrupted/partial download can never
/// be served to the chat pipeline.
pub const MANAGED_MODEL_NAME: &str = "qwen2.5-coder:7b";
pub const MANAGED_MODEL_URL: &str = "https://huggingface.co/bartowski/Qwen2.5-Coder-7B-Instruct-GGUF/resolve/main/Qwen2.5-Coder-7B-Instruct-Q4_K_M.gguf";
pub const MANAGED_MODEL_SHA256: &str =
    "1664fccab734674a50763490a8c6931b70e3f2f8ec10031b54806d30e5f956b6";
pub const MANAGED_MODEL_BYTES: u64 = 4_682_290_816; // ~4.68 GiB (HF page)

/// App data dir layout: <data>/localai/models/<name>.gguf
fn model_store_dir() -> Result<PathBuf, String> {
    let base = dirs::data_local_dir()
        .ok_or("cannot resolve app data dir")?
        .join("NexoraGameStudio")
        .join("localai")
        .join("models");
    Ok(base)
}

pub fn managed_model_path() -> Result<PathBuf, String> {
    Ok(model_store_dir()?.join("qwen2.5-coder-7b-instruct-q4_k_m.gguf"))
}

/// Where the sidecar binary lands at runtime. In packaged builds Tauri puts
/// externalBin binaries next to the main executable; in dev this path won't
/// exist, and we fall back to system runtimes instead.
fn bundled_llama_server() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let path = exe_dir.join("llama-server.exe");
    path.is_file().then_some(path)
}

/// Does the app have any embedded llama-server next to its exe?
pub fn has_bundled_engine() -> bool {
    bundled_llama_server().is_some()
}

fn find_ollama_exe() -> Option<PathBuf> {
    if let Some(path) = which_cmd("ollama") {
        return Some(path);
    }
    let home = dirs::home_dir()?;
    let candidates = [
        home.join("AppData")
            .join("Local")
            .join("Programs")
            .join("Ollama")
            .join("ollama.exe"),
        home.join("AppData")
            .join("Local")
            .join("Ollama")
            .join("ollama.exe"),
        PathBuf::from(r"C:\Program Files\Ollama\ollama.exe"),
        home.join(".local").join("bin").join("ollama"),
        PathBuf::from("/usr/local/bin/ollama"),
    ];
    candidates.into_iter().find(|c| c.is_file())
}

fn which_cmd(name: &str) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        for ext in ["", ".exe"] {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAiStatus {
    pub reachable: bool,
    pub endpoint: Option<String>,
    /// running (live server) | bundled (engine present, not started) |
    /// installed (system Ollama found, not running) | none
    pub runtime_found: String,
    /// Sidecar engine shippable with this build.
    pub engine_bundled: bool,
    /// Managed GGUF downloaded + SHA-verified.
    pub model_ready: bool,
    /// Download in progress right now.
    pub model_downloading: bool,
    pub installed_models: Vec<String>,
    pub hint: String,
}

async fn probe(base_url: &str) -> bool {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .connect_timeout(Duration::from_secs(2))
        .build()
    {
        Ok(client) => client,
        Err(_) => return false,
    };
    client
        .get(&url)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// Endpoint resolver for chat: try the saved/configured endpoint first, then
/// sweep the known loopback ports. Exposed to llm.rs so sending chat to the
/// Local provider works even when the provider config still carries the
/// Ollama default (11434) while the bundled engine serves on 8080.
pub async fn resolve_local_endpoint(saved_base_url: Option<&str>) -> Option<String> {
    if let Some(saved) = saved_base_url.map(str::trim).filter(|s| !s.is_empty()) {
        let saved = saved.trim_end_matches('/').to_string();
        // Config files have carried both `/v1`-suffixed and bare roots; the
        // probe normalizes by trying the OpenAI path either way.
        let candidates: Vec<String> = if saved.ends_with("/v1") {
            vec![saved.clone()]
        } else {
            vec![format!("{saved}/v1"), saved.clone()]
        };
        for c in &candidates {
            if probe(c).await {
                return Some(c.clone());
            }
        }
    }
    find_running().await.map(str::to_string)
}

async fn find_running() -> Option<&'static str> {
    for endpoint in LOCAL_ENDPOINTS {
        if probe(endpoint).await {
            return Some(endpoint);
        }
    }
    None
}

async fn ollama_models() -> Vec<String> {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return Vec::new();
    };
    #[derive(serde::Deserialize)]
    struct Models {
        models: Vec<Name>,
    }
    #[derive(serde::Deserialize)]
    struct Name {
        name: String,
    }
    match client.get("http://localhost:11434/api/tags").send().await {
        Ok(resp) => resp
            .json::<Models>()
            .await
            .map(|m| m.models.into_iter().map(|n| n.name).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn model_ready_now() -> bool {
    managed_model_path().is_ok_and(|p| p.is_file())
}

#[tauri::command]
pub async fn local_ai_status(base_url: Option<String>) -> LocalAiStatus {
    let saved = base_url.filter(|s| !s.trim().is_empty());
    let mut hint = String::new();

    let endpoint = if let Some(saved) = saved.as_deref() {
        if probe(saved).await {
            Some(saved.to_string())
        } else {
            find_running().await.map(str::to_string)
        }
    } else {
        find_running().await.map(str::to_string)
    };

    let reachable = endpoint.is_some();
    let mut runtime_found = "none".to_string();
    let mut installed_models = Vec::new();
    if reachable {
        runtime_found = "running".into();
        installed_models = ollama_models().await;
    } else if has_bundled_engine() && model_ready_now() {
        runtime_found = "bundled".into();
        hint = "Zero-setup ready — click Start offline engine.".into();
    } else if has_bundled_engine() {
        runtime_found = "bundled".into();
        hint = "Engine bundled — download the model once (~4.7 GB), then offline forever.".into();
    } else if find_ollama_exe().is_some() {
        runtime_found = "installed".into();
        hint = "Ollama installed but not running — enable and start, or use the bundled engine."
            .into();
    } else {
        hint = "Click Download to fetch the offline model (~4.7 GB, one time). The engine itself ships with the app.".into();
    }

    LocalAiStatus {
        reachable,
        endpoint,
        runtime_found,
        engine_bundled: has_bundled_engine(),
        model_ready: model_ready_now(),
        model_downloading: super::MODEL_DOWNLOAD_ACTIVE.load(std::sync::atomic::Ordering::SeqCst),
        installed_models,
        hint,
    }
}

/// Stream the managed GGUF to app-data with progress events + SHA-256 check.
/// Writes to `<final>.part` and renames only after digest verification, so a
/// failed/interrupted download never leaves a loadable corrupt model.
#[tauri::command]
pub async fn local_ai_download_model(app: tauri::AppHandle) -> Result<String, String> {
    if model_ready_now() {
        return Ok("already downloaded".into());
    }
    if super::MODEL_DOWNLOAD_ACTIVE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err("download already running".into());
    }
    let result = download_managed_model(&app).await;
    super::MODEL_DOWNLOAD_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
    result
}

/// Shared download core (HTTP fetch of the pinned GGUF + verify + rename).
async fn download_managed_model(app: &tauri::AppHandle) -> Result<String, String> {
    use futures_util::StreamExt;
    (async {
        let dir = model_store_dir()?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("model dir: {e}"))?;
        let final_path = managed_model_path()?;
        let part_path = dir.join("qwen2.5-coder-7b-instruct-q4_k_m.gguf.part");

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(3600))
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        // Resume: a 4.68 GB fetch must not restart from zero after an
        // interruption — reuse the partial file with an HTTP Range request.
        let existing = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let mut request = client.get(MANAGED_MODEL_URL);
        if existing > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={existing}-"));
        }
        let resp = request
            .send()
            .await
            .map_err(|e| format!("model download request failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("model download failed: {e}"))?;

        let resumed = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let start = resume_offset(existing, resumed);
        // Prefer the reported size over the pinned estimate when available.
        let total = start
            + resp
                .content_length()
                .unwrap_or(MANAGED_MODEL_BYTES.saturating_sub(start));
        let mut hasher = Sha256::new();
        if start > 0 {
            // The digest must cover the whole file — hash the resumed prefix.
            let mut prefix = std::io::BufReader::new(
                std::fs::File::open(&part_path).map_err(|e| format!("temp file: {e}"))?,
            );
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read =
                    std::io::Read::read(&mut prefix, &mut buffer).map_err(|e| format!("{e}"))?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true);
        if start > 0 {
            options.append(true);
        } else {
            options.write(true).truncate(true);
        }
        let mut file =
            std::io::BufWriter::new(options.open(&part_path).map_err(|e| format!("temp file: {e}"))?);
        let mut stream = resp.bytes_stream();
        let mut done: u64 = start;
        let mut last_emit = std::time::Instant::now();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("download interrupted: {e}"))?;
            hasher.update(&chunk);
            std::io::Write::write_all(&mut file, &chunk)
                .map_err(|e| format!("write failed: {e}"))?;
            done += chunk.len() as u64;
            if last_emit.elapsed() >= Duration::from_millis(500) {
                let _ = app.emit(
                    "llama-model-download",
                    serde_json::json!({
                        "received": done, "total": total,
                        "percent": if total == 0 { 0.0 } else { done as f64 / total as f64 * 100.0 },
                        "done": false,
                    }),
                );
                last_emit = std::time::Instant::now();
            }
        }
        std::io::Write::flush(&mut file).map_err(|e| format!("flush: {e}"))?;
        drop(file);

        let digest = format!("{:x}", hasher.finalize());
        let _ = app.emit(
            "llama-model-download",
            serde_json::json!({ "received": done, "total": total, "percent": 100.0, "done": false, "verifying": true }),
        );
        if !digest.eq_ignore_ascii_case(MANAGED_MODEL_SHA256) {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!(
                "model checksum mismatch — got {digest}, refusing to use it"
            ));
        }
        std::fs::rename(&part_path, &final_path)
            .map_err(|e| format!("finalize failed: {e}"))?;
        let _ = app.emit(
            "llama-model-download",
            serde_json::json!({ "received": done, "total": total, "percent": 100.0, "done": true }),
        );
        Ok(final_path.to_string_lossy().into_owned())
    })
    .await
}

/// Start the offline engine: bundled sidecar with the managed model, else
/// system Ollama. Resolves when an endpoint answers /models. `model` is the
/// user's configured model — the one that must actually be installed.
#[tauri::command]
pub async fn local_ai_start(
    app: tauri::AppHandle,
    model: Option<String>,
) -> Result<String, String> {
    let _ = &app; // kept for command signature symmetry with local_ai_setup
    let model = normalize_model_name(model.as_deref());
    // Live server already? Make sure the configured model is on it.
    if let Some(endpoint) = find_running().await {
        ensure_model_pulled(endpoint, &model).await;
        return Ok(endpoint.to_string());
    }

    // 1) Bundled sidecar — the zero-setup path (model must already be there).
    if let Some(engine_path) = bundled_llama_server() {
        if model_ready_now() {
            return start_bundled_llama_server(&engine_path).await;
        }
        if find_ollama_exe().is_none() {
            return Err("Engine is bundled but the model isn't downloaded yet — use the guided setup (Download model).".into());
        }
        // no sidecar model + Ollama exists → fall through to Ollama below
    }

    // 2) System Ollama fallback.
    if let Some(ollama) = find_ollama_exe() {
        let mut cmd = std::process::Command::new(&ollama);
        cmd.arg("serve");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // A spawn failure is not fatal: `ollama serve` fails to bind when the
        // desktop app is already starting. What matters is a ready runtime.
        let spawn_error = cmd.spawn().err().map(|e| e.to_string());
        if wait_ready(LOCAL_ENDPOINTS[0], Duration::from_secs(60)).await {
            ensure_model_pulled(LOCAL_ENDPOINTS[0], &model).await;
            return Ok(LOCAL_ENDPOINTS[0].to_string());
        }
        return Err(match spawn_error {
            Some(e) => format!(
                "could not start Ollama ({e}) and nothing answered on port 11434 — start Ollama from the Start menu (or run `ollama serve`) and try again"
            ),
            None => "Ollama started but did not become ready within 60s — run `ollama serve` in a terminal to see why".into(),
        });
    }

    Err("No offline engine available — the bundled engine requires the packaged app; install Ollama as a fallback.".into())
}

/// Launch the bundled llama-server on the managed model and wait for ready.
async fn start_bundled_llama_server(engine_path: &std::path::Path) -> Result<String, String> {
    let model = managed_model_path()?;
    let mut cmd = std::process::Command::new(engine_path);
    cmd.arg("-m")
        .arg(&model)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg("8080")
        .arg("-c")
        .arg("8192")
        .arg("-ngl")
        .arg("0")
        .arg("--no-webui");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map_err(|e| format!("failed to start llama-server: {e}"))?;
    if wait_ready("http://localhost:8080/v1", Duration::from_secs(180)).await {
        return Ok("http://localhost:8080/v1".into());
    }
    Err("llama-server started but did not become ready — check the app log".into())
}

/// One-stage progress event for `local_ai_setup`.
fn emit_stage(app: &tauri::AppHandle, stage: &str, status: &str, detail: &str) {
    let _ = app.emit(
        "local-ai-setup",
        serde_json::json!({ "stage": stage, "status": status, "detail": detail }),
    );
}

/// Guided zero-setup flow — one call that does everything:
///
/// 1. probe for a live runtime (nothing to do → done)
/// 2. ensure a model exists: bundled path = HTTP GGUF download + SHA verify;
///    Ollama path = streamed `api/pull` with progress events
/// 3. start the engine and wait until it answers on loopback
///
/// Every transition emits a `local-ai-setup` event so the UI can narrate the
/// steps. Failures abort with a specific, actionable message.
#[tauri::command]
pub async fn local_ai_setup(
    app: tauri::AppHandle,
    model: Option<String>,
) -> Result<String, String> {
    let model = normalize_model_name(model.as_deref());
    emit_stage(&app, "probe", "running", "Looking for an offline engine…");

    // Already serving? The engine is fine — the thing that kept failing was
    // the CONFIGURED model missing while setup only checked the engine.
    if let Some(endpoint) = find_running().await {
        let installed = crate::llm::installed_local_models(endpoint).await;
        if is_model_installed(&model, &installed) {
            let detail = format!("{endpoint} — {model} ready");
            emit_stage(&app, "ready", "done", &detail);
            return Ok(endpoint.to_string());
        }
        if endpoint.starts_with("http://localhost:11434") {
            emit_stage(
                &app,
                "model",
                "running",
                &format!("{model} is not installed — pulling it through Ollama…"),
            );
            if let Err(e) = ollama_pull_streamed(&app, &model).await {
                let msg = format!("model pull failed: {e}");
                emit_stage(&app, "model", "error", &msg);
                return Err(msg);
            }
            emit_stage(&app, "model", "done", &format!("{model} installed."));
            emit_stage(&app, "ready", "done", endpoint);
            return Ok(endpoint.to_string());
        }
        // llama.cpp / LM Studio cannot pull by themselves — accept the
        // automatic substitute when there is one, else say exactly what to do.
        if let Some(substitute) = crate::llm::substitute_local_model(&model, &installed) {
            let detail = format!(
                "{endpoint} — {model} not installed; the app will use {substitute} instead (change it in the Model dropdown if you prefer)"
            );
            emit_stage(&app, "ready", "done", &detail);
            return Ok(endpoint.to_string());
        }
        let msg = model_missing_error(&model, &installed);
        emit_stage(&app, "model", "error", &msg);
        return Err(msg);
    }

    let engine_bundled = has_bundled_engine();
    let ollama = find_ollama_exe();
    if !engine_bundled && ollama.is_none() {
        emit_stage(
            &app,
            "engine",
            "error",
            "No offline engine on this machine.",
        );
        return Err("No offline engine is bundled with this build and Ollama was not found — install Ollama (ollama.com/download) or repackage the app with the engine sidecar.".into());
    }

    // ---- Model acquisition -------------------------------------------------
    if engine_bundled && !model_ready_now() {
        emit_stage(
            &app,
            "model",
            "running",
            "Downloading Qwen2.5-Coder 7B (~4.7 GB, one time)…",
        );
        if super::MODEL_DOWNLOAD_ACTIVE.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err("a model download is already running".into());
        }
        let model_result = download_managed_model(&app).await;
        super::MODEL_DOWNLOAD_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
        match model_result {
            Ok(_path) => {
                emit_stage(&app, "model", "done", "Model verified and ready.");
            }
            Err(e) => {
                let msg = format!("Model download failed: {e}");
                emit_stage(&app, "model", "error", &msg);
                return Err(msg);
            }
        }
    }

    // ---- Start the engine --------------------------------------------------
    emit_stage(&app, "engine", "running", "Starting the offline engine…");
    let endpoint = if engine_bundled && model_ready_now() {
        let engine_path = bundled_llama_server().expect("checked above");
        emit_stage(
            &app,
            "engine",
            "running",
            "Starting bundled llama-server with the downloaded model (first start loads ~4.7 GB into memory, be patient)…",
        );
        match start_bundled_llama_server(&engine_path).await {
            Ok(endpoint) => endpoint,
            Err(e) => {
                let msg = format!("Bundled engine failed: {e}");
                emit_stage(&app, "engine", "error", &msg);
                return Err(msg);
            }
        }
    } else if let Some(ollama) = ollama {
        emit_stage(&app, "engine", "running", "Starting Ollama…");
        let mut cmd = std::process::Command::new(&ollama);
        cmd.arg("serve");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // Spawn failure is not fatal — the desktop app may already be
        // starting the server; only a dead endpoint is a real failure.
        let spawn_error = cmd.spawn().err().map(|e| e.to_string());
        if !wait_ready(LOCAL_ENDPOINTS[0], Duration::from_secs(60)).await {
            let msg = match spawn_error {
                Some(e) => format!(
                    "could not start Ollama ({e}) and nothing answered on port 11434 — start Ollama from the Start menu and try again"
                ),
                None => "Ollama started but did not become ready within 60s — run `ollama serve` in a terminal to see why".to_string(),
            };
            emit_stage(&app, "engine", "error", &msg);
            return Err(msg);
        }
        // Stream the model pull (Ollama registry) with progress events —
        // the CONFIGURED model, not just the managed default.
        if !model_ready_via_ollama(&model).await {
            emit_stage(
                &app,
                "model",
                "running",
                &format!("Pulling {model} through Ollama…"),
            );
            if let Err(e) = ollama_pull_streamed(&app, &model).await {
                let msg = format!("Ollama model pull failed: {e}");
                emit_stage(&app, "model", "error", &msg);
                return Err(msg);
            }
            emit_stage(&app, "model", "done", &format!("{model} pulled."));
        } else {
            emit_stage(
                &app,
                "model",
                "done",
                &format!("{model} already present in Ollama."),
            );
        }
        LOCAL_ENDPOINTS[0].to_string()
    } else {
        unreachable!("engine or ollama checked above");
    };

    emit_stage(&app, "ready", "done", &endpoint);
    Ok(endpoint)
}

/// Ollama registry pull of the managed model. Streams the JSONL progress the
/// Ollama API emits and optionally forwards each update through `on_progress`
/// (None = passive, errors/progress only logged).
async fn ollama_pull_impl<F>(model: &str, on_progress: Option<F>) -> Result<(), String>
where
    F: Fn(&serde_json::Value),
{
    use futures_util::StreamExt;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3600))
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .post("http://localhost:11434/api/pull")
        .json(&serde_json::json!({ "name": model, "stream": true }))
        .send()
        .await
        .map_err(|e| format!("pull request failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Ollama rejected the pull: {e}"))?;

    let mut stream = resp.bytes_stream();
    let mut buffer = Vec::new();
    let mut last_emit = std::time::Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("pull stream interrupted: {e}"))?;
        buffer.extend_from_slice(&chunk);
        while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=pos).collect();
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
                continue;
            };
            if let Some(err) = value.get("error").and_then(|v| v.as_str()) {
                return Err(format!("Ollama pull error: {err}"));
            }
            if last_emit.elapsed() >= Duration::from_millis(700) {
                if let Some(callback) = &on_progress {
                    callback(&value);
                }
                last_emit = std::time::Instant::now();
            }
        }
    }
    tracing::info!(model, "model pulled through Ollama");
    Ok(())
}

/// Guided-setup variant: forwards Ollama pull progress into
/// `llama-model-download` events so the same progress bar shows either path.
async fn ollama_pull_streamed(app: &tauri::AppHandle, model: &str) -> Result<(), String> {
    ollama_pull_impl(
        model,
        Some(move |value: &serde_json::Value| {
            let total = value.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
            let completed = value.get("completed").and_then(|v| v.as_u64()).unwrap_or(0);
            let percent = if total == 0 {
                0.0
            } else {
                completed as f64 / total as f64 * 100.0
            };
            let status = value.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let _ = app.emit(
                "llama-model-download",
                serde_json::json!({
                    "received": completed, "total": total, "percent": percent,
                    "done": false,
                    "status": status,
                }),
            );
        }),
    )
    .await?;
    let _ = app.emit(
        "llama-model-download",
        serde_json::json!({ "percent": 100.0, "done": true }),
    );
    Ok(())
}

/// If the endpoint is Ollama, make sure `model` exists, auto-pulling it when
/// missing (one-time, uses Ollama's own model registry).
async fn ensure_model_pulled(endpoint: &str, model: &str) {
    if !endpoint.starts_with("http://localhost:11434") {
        return;
    }
    if model_ready_via_ollama(model).await {
        return;
    }
    // Passive auto-pull (no UI events): one attempt, errors only logged.
    if let Err(e) = ollama_pull_impl::<fn(&serde_json::Value)>(model, None).await {
        tracing::warn!(error = %e, "passive ollama pull failed");
    }
}

/// Model-installation help for runtimes that cannot pull by themselves.
fn model_missing_error(model: &str, installed: &[String]) -> String {
    crate::llm::model_not_found_hint(model, installed)
}

/// The model setup must install: the configured one when given, else the
/// managed default. Setup used to ignore the configured model entirely —
/// it "succeeded" while chat kept404ing on `qwen2.5-coder:14b`, which is
/// exactly the "setup bar bar fail hota hai" loop.
pub fn normalize_model_name(model: Option<&str>) -> String {
    model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(MANAGED_MODEL_NAME)
        .to_string()
}

/// Is the configured model usable on this runtime? Exact tag or a tag
/// variant (`qwen2.5-coder:14b` ← `qwen2.5-coder:14b-instruct`); a different
/// SIZE of the same family (`:7b` vs `:14b`) is NOT a match.
pub fn is_model_installed(configured: &str, installed: &[String]) -> bool {
    let configured = configured.trim().to_ascii_lowercase();
    installed.iter().any(|m| {
        let name = m.trim().to_ascii_lowercase();
        name == configured || name.starts_with(&configured) || configured.starts_with(&name)
    })
}

/// Is `model` already present in the local Ollama?
async fn model_ready_via_ollama(model: &str) -> bool {
    is_model_installed(model, &ollama_models().await)
}

async fn wait_ready(base_url: &str, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if probe(base_url).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// Bytes to skip on a resumed download — only when the server honored the
/// Range request (206). A 200 answer means start over from zero.
pub fn resume_offset(existing_bytes: u64, server_partial: bool) -> u64 {
    if server_partial && existing_bytes > 0 {
        existing_bytes
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_targets_the_configured_model_not_just_the_managed_default() {
        assert_eq!(
            normalize_model_name(Some("qwen2.5-coder:14b")),
            "qwen2.5-coder:14b"
        );
        assert_eq!(normalize_model_name(Some("  ")), MANAGED_MODEL_NAME);
        assert_eq!(normalize_model_name(None), MANAGED_MODEL_NAME);
    }

    #[test]
    fn installed_check_matches_tag_variants_but_not_other_sizes() {
        let installed = vec![
            "qwen2.5-coder:14b-instruct".to_string(),
            "phi3.5:3.8b".to_string(),
        ];
        // The screenshot's case: :14b configured, :14b-instruct installed.
        assert!(is_model_installed("qwen2.5-coder:14b", &installed));
        assert!(is_model_installed("qwen2.5-coder:14b-instruct", &installed));
        // A different SIZE is missing — setup must pull it, not pretend.
        assert!(!is_model_installed("qwen2.5-coder:7b", &installed));
        assert!(!is_model_installed("mistral:7b", &installed));
        assert!(!is_model_installed("qwen2.5-coder:14b", &[]));
    }

    #[test]
    fn resume_skips_the_downloaded_prefix_only_on_a_partial_response() {
        assert_eq!(resume_offset(1_000, true), 1_000);
        assert_eq!(resume_offset(1_000, false), 0);
        assert_eq!(resume_offset(0, true), 0);
    }
}
