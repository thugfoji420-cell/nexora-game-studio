//! Chat attachments: validated, app-owned copies of user files.
//!
//! The Dashboard sends only an absolute path (chosen with the native file
//! picker or dropped onto the composer). This module validates the type and
//! size, copies the file into Nexora's own attachment directory, extracts
//! bounded UTF-8 text, and returns an inline preview for images. The original
//! file is never modified or exposed to the renderer.

use base64::Engine;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// One file may be at most 10 MiB. The UI enforces the same ceiling.
pub const MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;
/// Text handed to the model is bounded so a large source file cannot consume
/// the whole context window.
pub const MAX_TEXT_BYTES: usize = 240 * 1024;
/// Images larger than this are stored but not inlined as a preview/data URL.
pub const MAX_INLINE_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// Attachments unused by a conversation are removed after this long.
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];
/// Stored as documents. PDF text extraction is not available in this build;
/// the attachment is kept and the caller is told that plainly.
pub const DOCUMENT_EXTENSIONS: &[&str] = &["pdf"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAttachment {
    pub id: String,
    pub original_name: String,
    pub file_size: u64,
    /// `image`, `text` or `document`.
    pub kind: String,
    pub mime_type: String,
    /// Extracted UTF-8 text, bounded to `MAX_TEXT_BYTES`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `data:<mime>;base64,...` for images small enough to preview.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    /// An honest limitation the UI shows instead of pretending the file was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "markdown" | "rst" | "log" | "csv" | "tsv" | "json" | "jsonl"
    ) || crate::workspace_files::CODE_EXTENSIONS.contains(&ext)
}

fn mime_for(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "csv" => "text/csv",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        _ => "text/plain",
    }
}

fn safe_copy_name(id: &str, ext: &str) -> String {
    if ext.is_empty() {
        id.to_string()
    } else {
        format!("{id}.{ext}")
    }
}

/// The app-owned directory. Never a user project folder.
pub fn attachments_dir() -> PathBuf {
    crate::config_dir().join("chat_attachments")
}

/// Attachment ids still referenced by persisted chat history. A copy that a
/// conversation still shows must survive retention cleanup; only files that no
/// message references are temporary. If the history database is unreadable the
/// cleanup keeps everything rather than guessing.
fn referenced_attachment_ids() -> HashSet<String> {
    let path = crate::config_dir().join("chat_history.db");
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return HashSet::new();
    };
    let Ok(mut statement) =
        conn.prepare("select attachments from chat_history where attachments is not null")
    else {
        return HashSet::new();
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0)) else {
        return HashSet::new();
    };
    let mut ids = HashSet::new();
    for raw in rows.flatten() {
        let Ok(serde_json::Value::Array(items)) = serde_json::from_str(&raw) else {
            continue;
        };
        for item in items {
            if let Some(id) = item.get("id").and_then(|value| value.as_str()) {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

/// Remove stored copies that were never referenced again. Only files whose
/// whole name is a UUID (optionally with an extension) are candidates, so a
/// stray file the user placed here is never deleted, and a UUID still cited by
/// chat history is kept.
pub fn cleanup_expired(root: &Path, now: SystemTime, referenced: &HashSet<String>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let stem = name.split('.').next().unwrap_or("");
        if uuid::Uuid::parse_str(stem).is_err() {
            continue;
        }
        if referenced.contains(stem) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() > RETENTION {
            let _ = fs::remove_file(path);
        }
    }
}

/// Validate and copy one user-selected file. `root` is supplied explicitly so
/// tests never touch the real app data.
pub fn ingest(root: &Path, source: &Path) -> Result<ChatAttachment, String> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("could not read the selected file: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("symbolic links cannot be attached".into());
    }
    if !metadata.is_file() {
        return Err("only regular files can be attached".into());
    }
    if metadata.len() > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "{} is larger than the {} MB attachment limit",
            source
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file"),
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }
    let original_name = source
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or("the selected file has no usable name")?
        .to_string();
    let ext = extension(source);
    let is_image = IMAGE_EXTENSIONS.contains(&ext.as_str());
    let is_document = DOCUMENT_EXTENSIONS.contains(&ext.as_str());
    if !is_image && !is_document && !is_text_extension(&ext) {
        return Err(format!(
            "unsupported attachment type{}: use an image, PDF, code, text, JSON/CSV or Markdown file",
            if ext.is_empty() {
                String::new()
            } else {
                format!(" .{ext}")
            }
        ));
    }

    fs::create_dir_all(root)
        .map_err(|error| format!("could not create attachment storage: {error}"))?;
    cleanup_expired(root, SystemTime::now(), &referenced_attachment_ids());
    let id = uuid::Uuid::now_v7().to_string();
    let stored = root.join(safe_copy_name(&id, &ext));
    fs::copy(source, &stored)
        .map_err(|error| format!("could not store the attachment: {error}"))?;

    let kind = if is_image {
        "image"
    } else if is_document {
        "document"
    } else {
        "text"
    };
    let mime_type = mime_for(&ext).to_string();
    let mut text = None;
    let mut truncated = false;
    let mut warning = None;
    let mut data_url = None;

    if is_image {
        if metadata.len() <= MAX_INLINE_IMAGE_BYTES {
            let bytes = fs::read(&stored)
                .map_err(|error| format!("could not read the stored attachment: {error}"))?;
            data_url = Some(format!(
                "data:{mime_type};base64,{}",
                base64::prelude::BASE64_STANDARD.encode(bytes)
            ));
        } else {
            warning = Some(
                "Image is too large for an inline preview; it was stored, not displayed.".into(),
            );
        }
    } else if is_document {
        warning = Some(
            "PDF text extraction is not available in this build. The PDF is stored, but its pages were not read."
                .into(),
        );
    } else {
        let mut bytes = Vec::new();
        fs::File::open(&stored)
            .and_then(|file| file.take(MAX_TEXT_BYTES as u64 + 1).read_to_end(&mut bytes))
            .map_err(|error| format!("could not read the attachment text: {error}"))?;
        if bytes.len() > MAX_TEXT_BYTES {
            bytes.truncate(MAX_TEXT_BYTES);
            truncated = true;
        }
        match String::from_utf8(bytes) {
            Ok(value) => text = Some(value),
            Err(_) => {
                let _ = fs::remove_file(&stored);
                return Err(
                    "this file is not UTF-8 text; attach it as an image or PDF instead".into(),
                );
            }
        }
    }

    Ok(ChatAttachment {
        id,
        original_name,
        file_size: metadata.len(),
        kind: kind.into(),
        mime_type,
        text,
        data_url,
        truncated,
        warning,
    })
}

/// Delete one app-owned copy. The UUID check keeps arbitrary path deletion
/// impossible even if a renderer sends a crafted id.
pub fn discard(root: &Path, id: &str) -> Result<bool, String> {
    uuid::Uuid::parse_str(id).map_err(|_| "invalid attachment id".to_string())?;
    let entries = fs::read_dir(root).map_err(|error| error.to_string())?;
    let mut removed = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if name.split('.').next() == Some(id) && path.is_file() {
            fs::remove_file(path)
                .map_err(|error| format!("could not remove attachment: {error}"))?;
            removed = true;
        }
    }
    Ok(removed)
}

#[tauri::command]
pub fn chat_attachment_ingest(path: String) -> Result<ChatAttachment, String> {
    let root = attachments_dir();
    ingest(&root, Path::new(&path))
}

#[tauri::command]
pub fn chat_attachment_discard(id: String) -> Result<bool, String> {
    discard(&attachments_dir(), &id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexora_chat_attachment_{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_text_file_is_copied_and_read() {
        let dir = temp("text");
        let source = dir.join("notes.md");
        fs::write(&source, "# Hello\nattachment text").unwrap();
        let stored = dir.join("store");
        let item = ingest(&stored, &source).unwrap();
        assert_eq!(item.kind, "text");
        assert_eq!(item.original_name, "notes.md");
        assert_eq!(item.text.as_deref(), Some("# Hello\nattachment text"));
        assert!(item.data_url.is_none());
        assert!(stored.join(format!("{}.md", item.id)).exists());
    }

    #[test]
    fn an_image_is_returned_as_a_preview_data_url() {
        let dir = temp("image");
        let source = dir.join("concept.png");
        fs::write(&source, [0x89, b'P', b'N', b'G']).unwrap();
        let item = ingest(&dir.join("store"), &source).unwrap();
        assert_eq!(item.kind, "image");
        assert_eq!(item.mime_type, "image/png");
        assert!(item.data_url.unwrap().starts_with("data:image/png;base64,"));
    }

    #[test]
    fn unsupported_binaries_are_rejected_before_copying() {
        let dir = temp("binary");
        let source = dir.join("tool.exe");
        fs::write(&source, [0x4d, 0x5a]).unwrap();
        let err = ingest(&dir.join("store"), &source).unwrap_err();
        assert!(err.contains("unsupported attachment type"));
        assert!(!dir.join("store").exists());
    }

    #[test]
    fn a_pdf_is_stored_with_an_honest_extraction_warning() {
        let dir = temp("pdf");
        let source = dir.join("brief.pdf");
        fs::write(&source, b"%PDF-1.7\n").unwrap();
        let item = ingest(&dir.join("store"), &source).unwrap();
        assert_eq!(item.kind, "document");
        assert!(item.text.is_none());
        assert!(item.warning.unwrap().contains("not available"));
    }

    #[test]
    fn discard_rejects_a_traversal_id_and_removes_its_own_file() {
        let dir = temp("discard");
        let source = dir.join("a.txt");
        fs::write(&source, "x").unwrap();
        let stored = dir.join("store");
        let item = ingest(&stored, &source).unwrap();
        assert!(discard(&stored, "../../secrets").is_err());
        assert!(discard(&stored, &item.id).unwrap());
        assert!(!stored.join(format!("{}.txt", item.id)).exists());
    }

    #[test]
    fn expired_uuid_files_are_cleaned_but_user_files_are_kept() {
        let dir = temp("cleanup");
        let old = dir.join(uuid::Uuid::now_v7().to_string());
        let keep = dir.join("my-notes.txt");
        fs::write(&old, "old").unwrap();
        fs::write(&keep, "keep").unwrap();
        cleanup_expired(
            &dir,
            SystemTime::now() + RETENTION + Duration::from_secs(1),
            &HashSet::new(),
        );
        assert!(!old.exists());
        assert!(keep.exists());
    }

    #[test]
    fn referenced_attachment_survives_retention_cleanup() {
        let dir = temp("cleanup_referenced");
        let id = uuid::Uuid::now_v7().to_string();
        let kept = dir.join(format!("{id}.png"));
        fs::write(&kept, "still shown in chat").unwrap();
        let referenced = HashSet::from([id]);
        cleanup_expired(
            &dir,
            SystemTime::now() + RETENTION + Duration::from_secs(1),
            &referenced,
        );
        assert!(kept.exists());
    }
}
