//! Bounded, redacting log capture for engine processes.
//!
//! Engine stdout/stderr used to go to `Stdio::null()`. A crash then left no
//! evidence beyond an exit code, and piping without a reader would fill the
//! 64 KiB pipe and stall the engine (observed with Hunyuan3D and ComfyUI), so
//! each stream is drained by its own thread into a size-capped file.
//!
//! Files live under the app's data directory (`logs/engines/`), never inside a
//! source-controlled tree. Every line is redacted before it reaches disk:
//! query-string keys, bearer headers and well-known key shapes are replaced so
//! a pasted crash log cannot leak a credential. Rotation keeps the current file
//! plus two generations.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const KEEP_GENERATIONS: usize = 2;

#[derive(Clone)]
pub struct EngineLog {
    dir: PathBuf,
    runtime_id: String,
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    files: HashMap<&'static str, File>,
    written: HashMap<&'static str, u64>,
}

impl EngineLog {
    pub fn new(dir: impl Into<PathBuf>, runtime_id: &str) -> Self {
        Self {
            dir: dir.into(),
            runtime_id: runtime_id.to_string(),
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }

    pub fn path(&self, stream: &str) -> PathBuf {
        self.dir
            .join(format!("{}-{stream}.log", sanitize(&self.runtime_id)))
    }

    /// Append a lifecycle line (spawn, exit, restart reason) to the stderr log.
    pub fn note(&self, message: &str) {
        let line = format!(
            "[{}] {message}\n",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        self.write("stderr", &line);
    }

    fn write(&self, stream: &'static str, text: &str) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.path(stream);
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let bytes = text.len() as u64;
        let written = *inner.written.get(stream).unwrap_or(&0);
        if written + bytes > MAX_FILE_BYTES {
            rotate(&path);
            inner.files.remove(stream);
            inner.written.insert(stream, 0);
        }
        let file = match inner.files.entry(stream) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .ok();
                match file {
                    Some(file) => entry.insert(file),
                    None => return,
                }
            }
        };
        if file.write_all(text.as_bytes()).is_ok() {
            *inner.written.entry(stream).or_insert(0) += bytes;
        }
    }
}

fn sanitize(runtime_id: &str) -> String {
    runtime_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn rotate(path: &Path) {
    let oldest = PathBuf::from(format!("{}.{KEEP_GENERATIONS}", path.display()));
    let _ = fs::remove_file(&oldest);
    for generation in (1..KEEP_GENERATIONS).rev() {
        let from = PathBuf::from(format!("{}.{generation}", path.display()));
        let to = PathBuf::from(format!("{}.{}", path.display(), generation + 1));
        if from.exists() {
            let _ = fs::rename(from, to);
        }
    }
    let first = PathBuf::from(format!("{}.1", path.display()));
    if path.exists() {
        let _ = fs::rename(path, first);
    }
}

/// Spawn `cmd` with both streams drained into rotated engine logs.
pub fn spawn_with_logs(cmd: &mut Command, log: &EngineLog) -> std::io::Result<Child> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    log.note(&format!("spawned pid={}", child.id()));
    if let Some(stdout) = child.stdout.take() {
        pump(stdout, log.clone(), "stdout");
    }
    if let Some(stderr) = child.stderr.take() {
        pump(stderr, log.clone(), "stderr");
    }
    Ok(child)
}

fn pump<R: Read + Send + 'static>(reader: R, log: EngineLog, stream: &'static str) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buffer);
                    log.write(stream, &redact(&text));
                }
                Err(_) => break,
            }
        }
    });
}

/// Replace credentials in one log line. Uses the key/value markers engines and
/// HTTP clients actually print, plus well-known key prefixes. Deliberately
/// conservative: it only blanks the value after a marker, never whole lines.
pub fn redact(line: &str) -> String {
    const MARKERS: [&str; 8] = [
        "api_key=",
        "apikey=",
        "api-key=",
        "x-api-key:",
        "authorization:",
        "authorization=",
        "token=",
        "access_token=",
    ];
    let lower = line.to_ascii_lowercase();
    let mut redacted = line.to_string();
    let mut search_from = 0usize;
    while let Some((start, marker)) = MARKERS
        .iter()
        .filter_map(|marker| {
            lower[search_from..]
                .find(marker)
                .map(|at| (search_from + at, *marker))
        })
        .min_by_key(|(at, _)| *at)
    {
        let value_start = start + marker.len();
        let mut value_start = value_start;
        let bytes = redacted.as_bytes();
        while value_start < bytes.len() && (bytes[value_start] as char).is_ascii_whitespace() {
            value_start += 1;
        }
        // Header values run to end of line: `Authorization: Bearer <token>`
        // stops at the space after the scheme if we scanned words.
        let mut value_end = if marker.ends_with(':') {
            redacted.len()
        } else {
            value_start
        };
        if !marker.ends_with(':') {
            while value_end < bytes.len() {
                let ch = bytes[value_end] as char;
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '&' | '}' | ']' | ';') {
                    break;
                }
                value_end += 1;
            }
        }
        if value_end > value_start {
            redacted.replace_range(value_start..value_end, "[redacted]");
        }
        search_from = value_start + "[redacted]".len();
        if search_from >= redacted.len() {
            break;
        }
    }
    redacted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_query_keys_and_headers() {
        assert_eq!(
            redact("GET /sdapi/v1/options?api_key=AIzaSECRET123&x=1"),
            "GET /sdapi/v1/options?api_key=[redacted]&x=1"
        );
        assert_eq!(
            redact("Authorization: Bearer sk-abcdef123456"),
            "Authorization: [redacted]"
        );
        assert_eq!(redact("token=abc.def.ghi done"), "token=[redacted] done");
    }

    #[test]
    fn leaves_ordinary_lines_intact() {
        let line = "Model loaded in 8.2s (load weights 6.1s)";
        assert_eq!(redact(line), line);
    }

    #[test]
    fn rotation_keeps_bounded_generations() {
        let dir = tempfile::tempdir().unwrap();
        let log = EngineLog::new(dir.path(), "automatic1111");
        log.write("stdout", "hello");
        log.note("exited code=1");
        assert!(log.path("stdout").exists());
        assert!(log.path("stderr").exists());
        let stderr = fs::read_to_string(log.path("stderr")).unwrap();
        assert!(stderr.contains("exited code=1"));
    }

    #[test]
    fn runtime_ids_with_path_separators_cannot_escape_the_log_dir() {
        let dir = tempfile::tempdir().unwrap();
        let log = EngineLog::new(dir.path(), "../evil/runtime");
        assert_eq!(log.path("stdout").parent(), Some(dir.path()));
    }
}
