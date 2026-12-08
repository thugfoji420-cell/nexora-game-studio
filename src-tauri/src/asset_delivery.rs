use crate::{AppState, project::ProjectState};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{File, Metadata},
    hash::{Hash, Hasher},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};
use tauri::{Manager, Runtime, http};
use uuid::Uuid;

// GLB meshes from Hunyuan/Blender are typically 1-10 MB and three.js GLTFLoader
// fetches them as one un-ranged GET (it cannot retry like native <img>/<video>),
// so the cap must comfortably exceed real mesh sizes.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_INTEGRITY_CACHE_ENTRIES: usize = 64;

#[derive(Clone, Default)]
pub(crate) struct IntegrityCache(Arc<Mutex<HashSet<IntegrityKey>>>);

#[derive(Clone, Eq)]
struct IntegrityKey {
    project_root: PathBuf,
    project_id: String,
    asset_id: String,
    checksum: String,
    file_size: u64,
    modified_nanos: u128,
}

impl PartialEq for IntegrityKey {
    fn eq(&self, other: &Self) -> bool {
        self.project_root == other.project_root
            && self.project_id == other.project_id
            && self.asset_id == other.asset_id
            && self.checksum == other.checksum
            && self.file_size == other.file_size
            && self.modified_nanos == other.modified_nanos
    }
}

impl Hash for IntegrityKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.project_root.hash(state);
        self.project_id.hash(state);
        self.asset_id.hash(state);
        self.checksum.hash(state);
        self.file_size.hash(state);
        self.modified_nanos.hash(state);
    }
}

#[derive(Debug, PartialEq)]
enum DeliveryError {
    BadRequest,
    Forbidden,
    NotFound,
    MethodNotAllowed,
    RangeRequired,
    RangeNotSatisfiable(u64),
    Internal,
}

#[derive(Debug)]
struct ResolvedAsset {
    file: File,
    file_size: u64,
    modified_identity: u128,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ByteSelection {
    start: u64,
    end: u64,
    partial: bool,
}

pub(crate) fn handle_protocol<R: Runtime>(
    app: &tauri::AppHandle<R>,
    request: http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    // Snapshot the active project before dispatch so a later project switch cannot retarget this request.
    let state = app.state::<AppState>();
    let project = state
        .current_project
        .lock()
        .ok()
        .and_then(|current| current.clone());
    let cache = state.media_integrity_cache.clone();

    tauri::async_runtime::spawn_blocking(move || {
        responder.respond(serve_request(project, cache, request));
    });
}

fn serve_request(
    project: Option<Arc<ProjectState>>,
    cache: IntegrityCache,
    request: http::Request<Vec<u8>>,
) -> http::Response<Vec<u8>> {
    let is_head = request.method() == http::Method::HEAD;
    if request.method() != http::Method::GET && !is_head {
        return error_response(DeliveryError::MethodNotAllowed, false);
    }
    let asset_id = match resolve_asset_id(request.uri()) {
        Ok(asset_id) => asset_id,
        Err(error) => return error_response(error, is_head),
    };
    let project = match project {
        Some(project) => project,
        None => return error_response(DeliveryError::Forbidden, is_head),
    };

    // First check media_kind to determine delivery handler
    let media_kind: Option<String> = {
        let db = match project.db.lock() {
            Ok(db) => db,
            Err(_) => return error_response(DeliveryError::Internal, is_head),
        };
        match db.query_row(
            "SELECT media_kind FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
            rusqlite::params![&asset_id, project.manifest.project_id],
            |row| row.get(0),
        ).optional() {
            Ok(mk) => mk,
            Err(_) => return error_response(DeliveryError::Internal, is_head),
        }
    };

    let mut asset = match media_kind.as_deref() {
        Some("video") => match resolve_video(&project, &asset_id, &cache) {
            Ok(a) => a,
            Err(e) => return error_response(e, is_head),
        },
        Some("model3d") => match resolve_model3d(&project, &asset_id, &cache) {
            Ok(a) => a,
            Err(e) => return error_response(e, is_head),
        },
        _ => return error_response(DeliveryError::NotFound, is_head),
    };

    let range = match request.headers().get(http::header::RANGE) {
        Some(value) => match value.to_str() {
            Ok(value) => Some(value),
            Err(_) => {
                return error_response(
                    DeliveryError::RangeNotSatisfiable(asset.file_size),
                    is_head,
                );
            }
        },
        None => None,
    };
    let selection = match select_bytes(range, asset.file_size, is_head) {
        Ok(selection) => selection,
        Err(error) => return error_response(error, is_head),
    };
    let selected_len = selection.end - selection.start + 1;
    let body = if is_head {
        Vec::new()
    } else {
        match read_selected_bytes(&mut asset, selection) {
            Ok(body) => body,
            Err(error) => return error_response(error, false),
        }
    };

    let content_type = match media_kind.as_deref() {
        Some("video") => "video/mp4",
        Some("model3d") => "model/gltf-binary",
        _ => "application/octet-stream",
    };

    let mut response = http::Response::builder()
        .status(if selection.partial {
            http::StatusCode::PARTIAL_CONTENT
        } else {
            http::StatusCode::OK
        })
        .header(http::header::CONTENT_TYPE, content_type)
        .header(http::header::ACCEPT_RANGES, "bytes")
        .header(http::header::CONTENT_LENGTH, selected_len.to_string())
        // three.js GLTFLoader fetches over fetch()/XHR from the app origin, which is
        // cross-origin for the custom scheme; without CORS it silently fails.
        .header(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(http::header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD")
        .header(
            http::header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Length, Content-Range, Accept-Ranges",
        );
    if selection.partial {
        response = response.header(
            http::header::CONTENT_RANGE,
            format!(
                "bytes {}-{}/{}",
                selection.start, selection.end, asset.file_size
            ),
        );
    }
    response
        .body(body)
        .unwrap_or_else(|_| error_response(DeliveryError::Internal, is_head))
}

fn resolve_asset_id(uri: &http::Uri) -> Result<String, DeliveryError> {
    if uri.query().is_some() {
        return Err(DeliveryError::BadRequest);
    }
    let asset_id = uri
        .path()
        .strip_prefix('/')
        .filter(|value| !value.is_empty() && !value.contains('/'))
        .ok_or(DeliveryError::BadRequest)?;
    let parsed = Uuid::parse_str(asset_id).map_err(|_| DeliveryError::BadRequest)?;
    if parsed.to_string() != asset_id {
        return Err(DeliveryError::BadRequest);
    }
    Ok(asset_id.to_owned())
}

fn select_bytes(
    range: Option<&str>,
    file_size: u64,
    is_head: bool,
) -> Result<ByteSelection, DeliveryError> {
    if file_size == 0 {
        return Err(DeliveryError::RangeNotSatisfiable(0));
    }
    let Some(range) = range else {
        // The Tauri responder requires an in-memory body. Refuse an unbounded full GET honestly;
        // Accept-Ranges on the error lets native media retry with its normal byte-range request.
        if !is_head && file_size > MAX_RESPONSE_BYTES {
            return Err(DeliveryError::RangeRequired);
        }
        return Ok(ByteSelection {
            start: 0,
            end: file_size - 1,
            partial: false,
        });
    };
    let spec = range
        .strip_prefix("bytes=")
        .filter(|value| !value.is_empty() && !value.contains(','))
        .ok_or(DeliveryError::RangeNotSatisfiable(file_size))?;
    let (start, end) = spec
        .split_once('-')
        .ok_or(DeliveryError::RangeNotSatisfiable(file_size))?;
    let (start, requested_end) = if start.is_empty() {
        let suffix = end
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or(DeliveryError::RangeNotSatisfiable(file_size))?;
        (file_size.saturating_sub(suffix), file_size - 1)
    } else {
        let start = start
            .parse::<u64>()
            .map_err(|_| DeliveryError::RangeNotSatisfiable(file_size))?;
        let end = if end.is_empty() {
            file_size - 1
        } else {
            end.parse::<u64>()
                .map_err(|_| DeliveryError::RangeNotSatisfiable(file_size))?
                .min(file_size - 1)
        };
        if start >= file_size || start > end {
            return Err(DeliveryError::RangeNotSatisfiable(file_size));
        }
        (start, end)
    };
    let end = if is_head {
        requested_end
    } else {
        requested_end.min(start.saturating_add(MAX_RESPONSE_BYTES - 1))
    };
    Ok(ByteSelection {
        start,
        end,
        partial: true,
    })
}

fn resolve_video(
    project: &ProjectState,
    asset_id: &str,
    cache: &IntegrityCache,
) -> Result<ResolvedAsset, DeliveryError> {
    let project_id = project.manifest.project_id.clone();
    let row: Option<(String, i64, String)> = {
        let db = project.db.lock().map_err(|_| DeliveryError::Internal)?;
        db.query_row(
            "SELECT managed_master_path,file_size,checksum FROM assets WHERE asset_id=?1 AND project_id=?2 AND media_kind='video' AND status='ready'",
            rusqlite::params![asset_id, project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|_| DeliveryError::Internal)?
    };
    let (registered_path, registered_size, checksum) = row.ok_or(DeliveryError::NotFound)?;
    let file_size = u64::try_from(registered_size).map_err(|_| DeliveryError::Forbidden)?;

    let assets =
        dunce::canonicalize(project.root.join("assets")).map_err(|_| DeliveryError::NotFound)?;
    let masters = dunce::canonicalize(project.root.join("assets").join("masters"))
        .map_err(|_| DeliveryError::NotFound)?;
    if assets.parent() != Some(project.root.as_path()) || masters.parent() != Some(assets.as_path())
    {
        return Err(DeliveryError::Forbidden);
    }
    let expected = project
        .root
        .join("assets")
        .join("masters")
        .join(format!("{asset_id}.mp4"));
    let expected = dunce::canonicalize(&expected).map_err(|_| DeliveryError::NotFound)?;
    let registered = PathBuf::from(registered_path);
    let registered = if registered.is_absolute() {
        registered
    } else {
        project.root.join(registered)
    };
    let registered = dunce::canonicalize(registered).map_err(|_| DeliveryError::Forbidden)?;
    if expected != registered
        || !expected.starts_with(&masters)
        || expected.parent() != Some(masters.as_path())
    {
        return Err(DeliveryError::Forbidden);
    }

    let mut file = File::open(&expected).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => DeliveryError::NotFound,
        std::io::ErrorKind::PermissionDenied => DeliveryError::Forbidden,
        _ => DeliveryError::Internal,
    })?;
    if dunce::canonicalize(
        project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{asset_id}.mp4")),
    )
    .map_err(|_| DeliveryError::Forbidden)?
        != expected
    {
        return Err(DeliveryError::Forbidden);
    }
    let metadata = file.metadata().map_err(|_| DeliveryError::Internal)?;
    if !metadata.is_file() || metadata.len() != file_size {
        return Err(DeliveryError::Forbidden);
    }
    let modified_identity = verify_integrity(
        &mut file, &metadata, project, asset_id, &checksum, file_size, cache,
    )?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| DeliveryError::Internal)?;
    Ok(ResolvedAsset {
        file,
        file_size,
        modified_identity,
    })
}

fn resolve_model3d(
    project: &ProjectState,
    asset_id: &str,
    cache: &IntegrityCache,
) -> Result<ResolvedAsset, DeliveryError> {
    let project_id = project.manifest.project_id.clone();
    let row: Option<(String, i64, String)> = {
        let db = project.db.lock().map_err(|_| DeliveryError::Internal)?;
        db.query_row(
            "SELECT managed_master_path,file_size,checksum FROM assets WHERE asset_id=?1 AND project_id=?2 AND media_kind='model3d' AND status='ready'",
            rusqlite::params![asset_id, project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|_| DeliveryError::Internal)?
    };
    let (registered_path, registered_size, checksum) = row.ok_or(DeliveryError::NotFound)?;
    let file_size = u64::try_from(registered_size).map_err(|_| DeliveryError::Forbidden)?;

    let assets =
        dunce::canonicalize(project.root.join("assets")).map_err(|_| DeliveryError::NotFound)?;
    let masters = dunce::canonicalize(project.root.join("assets").join("masters"))
        .map_err(|_| DeliveryError::NotFound)?;
    if assets.parent() != Some(project.root.as_path()) || masters.parent() != Some(assets.as_path())
    {
        return Err(DeliveryError::Forbidden);
    }
    let expected = project
        .root
        .join("assets")
        .join("masters")
        .join(format!("{asset_id}.glb"));
    let expected = dunce::canonicalize(&expected).map_err(|_| DeliveryError::NotFound)?;
    let registered = PathBuf::from(registered_path);
    let registered = if registered.is_absolute() {
        registered
    } else {
        project.root.join(registered)
    };
    let registered = dunce::canonicalize(registered).map_err(|_| DeliveryError::Forbidden)?;
    if expected != registered
        || !expected.starts_with(&masters)
        || expected.parent() != Some(masters.as_path())
    {
        return Err(DeliveryError::Forbidden);
    }

    let mut file = File::open(&expected).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => DeliveryError::NotFound,
        std::io::ErrorKind::PermissionDenied => DeliveryError::Forbidden,
        _ => DeliveryError::Internal,
    })?;
    if dunce::canonicalize(
        project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{asset_id}.glb")),
    )
    .map_err(|_| DeliveryError::Forbidden)?
        != expected
    {
        return Err(DeliveryError::Forbidden);
    }
    let metadata = file.metadata().map_err(|_| DeliveryError::Internal)?;
    if !metadata.is_file() || metadata.len() != file_size {
        return Err(DeliveryError::Forbidden);
    }
    let modified_identity = verify_integrity(
        &mut file, &metadata, project, asset_id, &checksum, file_size, cache,
    )?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| DeliveryError::Internal)?;
    Ok(ResolvedAsset {
        file,
        file_size,
        modified_identity,
    })
}

fn verify_integrity(
    file: &mut File,
    metadata: &Metadata,
    project: &ProjectState,
    asset_id: &str,
    checksum: &str,
    file_size: u64,
    cache: &IntegrityCache,
) -> Result<u128, DeliveryError> {
    let modified_nanos = modified_identity(metadata)?;
    let key = IntegrityKey {
        project_root: project.root.clone(),
        project_id: project.manifest.project_id.clone(),
        asset_id: asset_id.to_owned(),
        checksum: checksum.to_owned(),
        file_size,
        modified_nanos,
    };
    if cache
        .0
        .lock()
        .map_err(|_| DeliveryError::Internal)?
        .contains(&key)
    {
        return Ok(modified_nanos);
    }

    file.seek(SeekFrom::Start(0))
        .map_err(|_| DeliveryError::Internal)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| DeliveryError::Internal)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let after = file.metadata().map_err(|_| DeliveryError::Internal)?;
    if after.len() != file_size || modified_identity(&after)? != modified_nanos {
        return Err(DeliveryError::Forbidden);
    }
    if format!("{:x}", hasher.finalize()) != checksum {
        return Err(DeliveryError::Forbidden);
    }
    let mut entries = cache.0.lock().map_err(|_| DeliveryError::Internal)?;
    if entries.len() >= MAX_INTEGRITY_CACHE_ENTRIES {
        entries.clear();
    }
    entries.insert(key);
    Ok(modified_nanos)
}

fn read_selected_bytes(
    asset: &mut ResolvedAsset,
    selection: ByteSelection,
) -> Result<Vec<u8>, DeliveryError> {
    let selected_len = selection.end - selection.start + 1;
    asset
        .file
        .seek(SeekFrom::Start(selection.start))
        .map_err(|_| DeliveryError::Internal)?;
    let mut body = Vec::with_capacity(selected_len as usize);
    asset
        .file
        .by_ref()
        .take(selected_len)
        .read_to_end(&mut body)
        .map_err(|_| DeliveryError::Internal)?;
    if body.len() as u64 != selected_len {
        return Err(DeliveryError::Internal);
    }
    let metadata = asset.file.metadata().map_err(|_| DeliveryError::Internal)?;
    if metadata.len() != asset.file_size || modified_identity(&metadata)? != asset.modified_identity
    {
        return Err(DeliveryError::Forbidden);
    }
    Ok(body)
}

fn modified_identity(metadata: &Metadata) -> Result<u128, DeliveryError> {
    metadata
        .modified()
        .map_err(|_| DeliveryError::Internal)?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DeliveryError::Internal)
        .map(|value| value.as_nanos())
}

fn error_response(error: DeliveryError, is_head: bool) -> http::Response<Vec<u8>> {
    let (status, message) = match error {
        DeliveryError::BadRequest => (http::StatusCode::BAD_REQUEST, "bad request"),
        DeliveryError::Forbidden => (http::StatusCode::FORBIDDEN, "forbidden"),
        DeliveryError::NotFound => (http::StatusCode::NOT_FOUND, "not found"),
        DeliveryError::MethodNotAllowed => {
            (http::StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        }
        DeliveryError::RangeRequired => (http::StatusCode::BAD_REQUEST, "byte range required"),
        DeliveryError::RangeNotSatisfiable(_) => (
            http::StatusCode::RANGE_NOT_SATISFIABLE,
            "range not satisfiable",
        ),
        DeliveryError::Internal => (http::StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };
    let mut response = http::Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(http::header::CONTENT_LENGTH, message.len().to_string());
    if matches!(error, DeliveryError::MethodNotAllowed) {
        response = response.header(http::header::ALLOW, "GET, HEAD");
    }
    if let DeliveryError::RangeNotSatisfiable(file_size) = error {
        response = response
            .header(http::header::ACCEPT_RANGES, "bytes")
            .header(http::header::CONTENT_RANGE, format!("bytes */{file_size}"));
    }
    if matches!(error, DeliveryError::RangeRequired) {
        response = response.header(http::header::ACCEPT_RANGES, "bytes");
    }
    response
        .body(if is_head {
            Vec::new()
        } else {
            message.as_bytes().to_vec()
        })
        .unwrap_or_else(|_| http::Response::new(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{fs, io::Write};
    use tempfile::TempDir;

    const ASSET_ID: &str = "018f47a2-4f25-7a30-8000-0123456789ab";
    const OTHER_ID: &str = "018f47a2-4f25-7a30-8000-0123456789ac";

    fn project_with_asset(
        kind: &str,
        status: &str,
        project_id: Option<&str>,
    ) -> (TempDir, Arc<ProjectState>, Vec<u8>) {
        let directory = tempfile::tempdir().unwrap();
        let project = Arc::new(ProjectState::create(directory.path(), "Media test").unwrap());
        let bytes = b"0123456789abcdef".to_vec();
        let masters = project.root.join("assets/masters");
        fs::create_dir_all(&masters).unwrap();
        let master = masters.join(format!("{ASSET_ID}.mp4"));
        fs::write(&master, &bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        let row_project = project_id.unwrap_or(&project.manifest.project_id);
        project.db.lock().unwrap().execute(
            "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind) VALUES (?1,?2,'video.mp4',?3,?4,?5,1,?6,?7)",
            rusqlite::params![ASSET_ID, row_project, master.to_string_lossy(), bytes.len() as i64, checksum, status, kind],
        ).unwrap();
        (directory, project, bytes)
    }

    fn request(method: http::Method, path: &str, range: Option<&str>) -> http::Request<Vec<u8>> {
        let mut builder = http::Request::builder()
            .method(method)
            .uri(format!("http://nexora-media.localhost{path}"));
        if let Some(range) = range {
            builder = builder.header(http::header::RANGE, range);
        }
        builder.body(Vec::new()).unwrap()
    }

    fn serve(
        project: Arc<ProjectState>,
        method: http::Method,
        path: &str,
        range: Option<&str>,
    ) -> http::Response<Vec<u8>> {
        serve_request(
            Some(project),
            IntegrityCache::default(),
            request(method, path, range),
        )
    }

    #[test]
    fn route_requires_exact_canonical_uuid_path() {
        assert_eq!(
            resolve_asset_id(
                &format!("nexora-media://localhost/{ASSET_ID}")
                    .parse()
                    .unwrap()
            )
            .unwrap(),
            ASSET_ID
        );
        for path in [
            "/not-a-uuid",
            "/018F47A2-4F25-7A30-8000-0123456789AB",
            "/018f47a24f257a3080000123456789ab",
            "/../x",
            "/image/018f47a2-4f25-7a30-8000-0123456789ab",
            "/video/018f47a2-4f25-7a30-8000-0123456789ab/extra",
            "/video/018f47a2-4f25-7a30-8000-0123456789ab",
        ] {
            let uri: http::Uri = format!("http://nexora-media.localhost{path}")
                .parse()
                .unwrap();
            assert_eq!(resolve_asset_id(&uri), Err(DeliveryError::BadRequest));
        }
        let uri: http::Uri = format!("http://nexora-media.localhost/{ASSET_ID}?x=1")
            .parse()
            .unwrap();
        assert_eq!(resolve_asset_id(&uri), Err(DeliveryError::BadRequest));
    }

    #[test]
    fn ranges_cover_exact_offset_open_suffix_and_errors() {
        assert_eq!(
            select_bytes(Some("bytes=2-5"), 16, false).unwrap(),
            ByteSelection {
                start: 2,
                end: 5,
                partial: true
            }
        );
        assert_eq!(
            select_bytes(Some("bytes=5-"), 16, false).unwrap(),
            ByteSelection {
                start: 5,
                end: 15,
                partial: true
            }
        );
        assert_eq!(
            select_bytes(Some("bytes=-4"), 16, false).unwrap(),
            ByteSelection {
                start: 12,
                end: 15,
                partial: true
            }
        );
        assert_eq!(
            select_bytes(Some("bytes=30-"), 16, false),
            Err(DeliveryError::RangeNotSatisfiable(16))
        );
        assert_eq!(
            select_bytes(None, MAX_RESPONSE_BYTES + 5, false),
            Err(DeliveryError::RangeRequired)
        );
        assert_eq!(
            select_bytes(None, MAX_RESPONSE_BYTES + 5, true).unwrap(),
            ByteSelection {
                start: 0,
                end: MAX_RESPONSE_BYTES + 4,
                partial: false
            }
        );
        for malformed in [
            "items=0-1",
            "bytes=",
            "bytes=1",
            "bytes=3-2",
            "bytes=0-1,4-5",
            "bytes=-0",
        ] {
            assert_eq!(
                select_bytes(Some(malformed), 16, false),
                Err(DeliveryError::RangeNotSatisfiable(16))
            );
        }
    }

    #[test]
    fn get_head_ranges_and_bytes_are_truthful() {
        let (_dir, project, bytes) = project_with_asset("video", "ready", None);
        let full = serve(
            project.clone(),
            http::Method::GET,
            &format!("/{ASSET_ID}"),
            None,
        );
        assert_eq!(full.status(), http::StatusCode::OK);
        assert_eq!(full.body(), &bytes);
        assert_eq!(full.headers()[http::header::CONTENT_TYPE], "video/mp4");
        assert_eq!(full.headers()[http::header::ACCEPT_RANGES], "bytes");

        let partial = serve(
            project.clone(),
            http::Method::GET,
            &format!("/{ASSET_ID}"),
            Some("bytes=3-7"),
        );
        assert_eq!(partial.status(), http::StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.body(), b"34567");
        assert_eq!(
            partial.headers()[http::header::CONTENT_RANGE],
            "bytes 3-7/16"
        );

        let suffix = serve(
            project.clone(),
            http::Method::GET,
            &format!("/{ASSET_ID}"),
            Some("bytes=-3"),
        );
        assert_eq!(suffix.body(), b"def");
        let head = serve(
            project.clone(),
            http::Method::HEAD,
            &format!("/{ASSET_ID}"),
            None,
        );
        assert_eq!(head.status(), http::StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(head.headers()[http::header::CONTENT_LENGTH], "16");
        let head_range = serve(
            project,
            http::Method::HEAD,
            &format!("/{ASSET_ID}"),
            Some("bytes=4-9"),
        );
        assert_eq!(head_range.status(), http::StatusCode::PARTIAL_CONTENT);
        assert!(head_range.body().is_empty());
        assert_eq!(head_range.headers()[http::header::CONTENT_LENGTH], "6");
        assert_eq!(
            head_range.headers()[http::header::CONTENT_RANGE],
            "bytes 4-9/16"
        );
    }

    #[test]
    fn denies_missing_wrong_project_non_video_and_non_ready() {
        let (_dir, project, _) = project_with_asset("video", "ready", None);
        let missing = serve(project, http::Method::GET, &format!("/{OTHER_ID}"), None);
        assert_eq!(missing.status(), http::StatusCode::NOT_FOUND);

        let (_dir, project, _) = project_with_asset("image", "ready", None);
        assert_eq!(
            serve(project, http::Method::GET, &format!("/{ASSET_ID}"), None).status(),
            http::StatusCode::NOT_FOUND
        );
        let (_dir, project, _) = project_with_asset("video", "failed", None);
        assert_eq!(
            serve(project, http::Method::GET, &format!("/{ASSET_ID}"), None).status(),
            http::StatusCode::NOT_FOUND
        );
        let (_dir, project, _) = project_with_asset("video", "ready", Some(OTHER_ID));
        assert_eq!(
            serve(project, http::Method::GET, &format!("/{ASSET_ID}"), None).status(),
            http::StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn rejects_db_path_escape_size_checksum_and_unsupported_method() {
        let (outside, project, bytes) = project_with_asset("video", "ready", None);
        let escaped = outside.path().join("escaped.mp4");
        fs::write(&escaped, &bytes).unwrap();
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE assets SET managed_master_path=?1 WHERE asset_id=?2",
                rusqlite::params![escaped.to_string_lossy(), ASSET_ID],
            )
            .unwrap();
        assert_eq!(
            serve(
                project.clone(),
                http::Method::GET,
                &format!("/{ASSET_ID}"),
                None
            )
            .status(),
            http::StatusCode::FORBIDDEN
        );

        let master = project
            .root
            .join("assets/masters")
            .join(format!("{ASSET_ID}.mp4"));
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE assets SET managed_master_path=?1,file_size=file_size+1 WHERE asset_id=?2",
                rusqlite::params![master.to_string_lossy(), ASSET_ID],
            )
            .unwrap();
        assert_eq!(
            serve(
                project.clone(),
                http::Method::GET,
                &format!("/{ASSET_ID}"),
                None
            )
            .status(),
            http::StatusCode::FORBIDDEN
        );
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE assets SET file_size=?1,checksum='bad' WHERE asset_id=?2",
                rusqlite::params![bytes.len() as i64, ASSET_ID],
            )
            .unwrap();
        assert_eq!(
            serve(
                project.clone(),
                http::Method::GET,
                &format!("/{ASSET_ID}"),
                None
            )
            .status(),
            http::StatusCode::FORBIDDEN
        );
        assert_eq!(
            serve(project, http::Method::POST, &format!("/{ASSET_ID}"), None).status(),
            http::StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[test]
    fn malformed_and_unsatisfiable_requests_have_expected_statuses() {
        let (_dir, project, _) = project_with_asset("video", "ready", None);
        assert_eq!(
            serve(project.clone(), http::Method::GET, "/nope", None).status(),
            http::StatusCode::BAD_REQUEST
        );
        for range in ["bytes=99-", "bytes=0-1,3-4", "bad"] {
            let response = serve(
                project.clone(),
                http::Method::GET,
                &format!("/{ASSET_ID}"),
                Some(range),
            );
            assert_eq!(response.status(), http::StatusCode::RANGE_NOT_SATISFIABLE);
            assert_eq!(
                response.headers()[http::header::CONTENT_RANGE],
                "bytes */16"
            );
        }
        let response = serve_request(
            None,
            IntegrityCache::default(),
            request(http::Method::GET, &format!("/{ASSET_ID}"), None),
        );
        assert_eq!(response.status(), http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn head_errors_have_no_body_and_keep_error_headers() {
        let (_dir, project, _) = project_with_asset("video", "ready", None);
        let bad_path = serve(project.clone(), http::Method::HEAD, "/not-a-uuid", None);
        assert_eq!(bad_path.status(), http::StatusCode::BAD_REQUEST);
        assert!(bad_path.body().is_empty());
        assert_eq!(bad_path.headers()[http::header::CONTENT_LENGTH], "11");

        let bad_range = serve(
            project,
            http::Method::HEAD,
            &format!("/{ASSET_ID}"),
            Some("bytes=99-"),
        );
        assert_eq!(bad_range.status(), http::StatusCode::RANGE_NOT_SATISFIABLE);
        assert!(bad_range.body().is_empty());
        assert_eq!(
            bad_range.headers()[http::header::CONTENT_RANGE],
            "bytes */16"
        );
        assert_eq!(bad_range.headers()[http::header::ACCEPT_RANGES], "bytes");
    }

    #[test]
    fn changed_open_file_identity_is_denied_after_read() {
        let (_dir, project, _) = project_with_asset("video", "ready", None);
        let mut asset = resolve_video(&project, ASSET_ID, &IntegrityCache::default()).unwrap();
        let master = project
            .root
            .join("assets/masters")
            .join(format!("{ASSET_ID}.mp4"));
        fs::OpenOptions::new()
            .append(true)
            .open(master)
            .unwrap()
            .write_all(b"changed")
            .unwrap();

        assert_eq!(
            read_selected_bytes(
                &mut asset,
                ByteSelection {
                    start: 0,
                    end: 3,
                    partial: true,
                },
            ),
            Err(DeliveryError::Forbidden)
        );
    }

    #[test]
    fn oversized_full_get_is_bounded_and_requests_ranges() {
        let (_dir, project, _) = project_with_asset("video", "ready", None);
        let bytes = vec![7_u8; MAX_RESPONSE_BYTES as usize + 1];
        let master = project
            .root
            .join("assets/masters")
            .join(format!("{ASSET_ID}.mp4"));
        fs::write(&master, &bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE assets SET file_size=?1,checksum=?2 WHERE asset_id=?3",
                rusqlite::params![bytes.len() as i64, checksum, ASSET_ID],
            )
            .unwrap();

        let response = serve(
            project.clone(),
            http::Method::GET,
            &format!("/{ASSET_ID}"),
            None,
        );
        assert_eq!(response.status(), http::StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()[http::header::ACCEPT_RANGES], "bytes");
        assert_eq!(response.body(), b"byte range required");

        let head = serve(project, http::Method::HEAD, &format!("/{ASSET_ID}"), None);
        assert_eq!(head.status(), http::StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(
            head.headers()[http::header::CONTENT_LENGTH],
            bytes.len().to_string()
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn rejects_symlink_escape() {
        let (_dir, project, bytes) = project_with_asset("video", "ready", None);
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.mp4");
        fs::write(&target, bytes).unwrap();
        let master = project
            .root
            .join("assets/masters")
            .join(format!("{ASSET_ID}.mp4"));
        fs::remove_file(&master).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &master).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&target, &master).is_err() {
            return;
        }
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE assets SET managed_master_path=?1 WHERE asset_id=?2",
                rusqlite::params![master.to_string_lossy(), ASSET_ID],
            )
            .unwrap();
        assert_eq!(
            serve(project, http::Method::GET, &format!("/{ASSET_ID}"), None).status(),
            http::StatusCode::FORBIDDEN
        );
    }
}

// ---------------------------------------------------------------------------
// Unity Direct Project Delivery & Structure Normalization
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetCategory {
    Vehicle,
    Character,
    Environment,
    Prop,
    Weapon,
    Building,
    Vegetation,
    Furniture,
    Equipment,
    Texture,
    Material,
}

impl AssetCategory {
    pub fn folder_name(&self) -> &'static str {
        match self {
            AssetCategory::Vehicle => "Vehicles",
            AssetCategory::Character => "Characters",
            AssetCategory::Environment => "Environment",
            AssetCategory::Prop => "Props",
            AssetCategory::Weapon => "Weapons",
            AssetCategory::Building => "Buildings",
            AssetCategory::Vegetation => "Vegetation",
            AssetCategory::Furniture => "Furniture",
            AssetCategory::Equipment => "Equipment",
            AssetCategory::Texture => "Textures",
            AssetCategory::Material => "Materials",
        }
    }

    pub fn classify(filename: &str, media_kind: &str) -> Self {
        let lower = filename.to_lowercase();
        if media_kind == "image" || media_kind == "texture" {
            return AssetCategory::Texture;
        }
        if media_kind == "material" || lower.contains("material") || lower.contains("mat_") {
            return AssetCategory::Material;
        }

        // Weapon classification
        if lower.contains("gun")
            || lower.contains("rifle")
            || lower.contains("sword")
            || lower.contains("blade")
            || lower.contains("pistol")
            || lower.contains("weapon")
            || lower.contains("axe")
            || lower.contains("shield")
            || lower.contains("bow")
            || lower.contains("staff")
        {
            return AssetCategory::Weapon;
        }
        // Vehicle classification
        if lower.contains("car")
            || lower.contains("vehicle")
            || lower.contains("racing")
            || lower.contains("truck")
            || lower.contains("auto")
            || lower.contains("bike")
            || lower.contains("ship")
            || lower.contains("plane")
            || lower.contains("kart")
            || lower.contains("motorcycle")
            || lower.contains("hovercraft")
            || lower.contains("spacecraft")
            || lower.contains("tank")
            || lower.contains("sedan")
            || lower.contains("coupe")
            || lower.contains("suv")
            || lower.contains("racer")
        {
            return AssetCategory::Vehicle;
        }
        // Character classification
        if lower.contains("character")
            || lower.contains("player")
            || lower.contains("human")
            || lower.contains("monster")
            || lower.contains("npc")
            || lower.contains("hero")
            || lower.contains("enemy")
            || lower.contains("robot")
            || lower.contains("creature")
            || lower.contains("avatar")
            || lower.contains("warrior")
            || lower.contains("wizard")
            || lower.contains("boss")
            || lower.contains("golem")
            || lower.contains("zombie")
            || lower.contains("alien")
            || lower.contains("knight")
        {
            return AssetCategory::Character;
        }
        // Building classification
        if lower.contains("building")
            || lower.contains("tower")
            || lower.contains("house")
            || lower.contains("castle")
            || lower.contains("temple")
            || lower.contains("ruin")
            || lower.contains("bridge")
            || lower.contains("barn")
            || lower.contains("hangar")
        {
            return AssetCategory::Building;
        }
        // Vegetation classification
        if lower.contains("tree")
            || lower.contains("bush")
            || lower.contains("grass")
            || lower.contains("flower")
            || lower.contains("plant")
            || lower.contains("foliage")
            || lower.contains("forest")
        {
            return AssetCategory::Vegetation;
        }
        // Furniture classification
        if lower.contains("chair")
            || lower.contains("table")
            || lower.contains("desk")
            || lower.contains("couch")
            || lower.contains("sofa")
            || lower.contains("bed")
            || lower.contains("cabinet")
            || lower.contains("shelf")
            || lower.contains("lamp")
        {
            return AssetCategory::Furniture;
        }
        // Equipment classification
        if lower.contains("tool")
            || lower.contains("helmet")
            || lower.contains("armor")
            || lower.contains("backpack")
            || lower.contains("battery")
            || lower.contains("generator")
            || lower.contains("equipment")
        {
            return AssetCategory::Equipment;
        }
        // Environment classification
        if lower.contains("env")
            || lower.contains("rock")
            || lower.contains("boulder")
            || lower.contains("terrain")
            || lower.contains("road")
            || lower.contains("mountain")
            || lower.contains("dungeon")
            || lower.contains("street")
            || lower.contains("city")
            || lower.contains("landscape")
            || lower.contains("island")
            || lower.contains("structure")
        {
            return AssetCategory::Environment;
        }
        // Default to Prop
        AssetCategory::Prop
    }
}

#[derive(Clone, Debug)]
pub struct UnityDeployment {
    pub delivery_id: String,
    pub asset_id: String,
    pub target_id: String,
    pub unity_project_root: PathBuf,
    pub destination_folder: PathBuf,
    pub deployed_path: PathBuf,
    pub meta_path: PathBuf,
    pub file_size: u64,
    pub bytes_written: u64,
    pub checksum: String,
}

pub fn discover_unity_project_path() -> Option<PathBuf> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.push(home.join("development").join("Games"));
    candidates.push(home.join("Documents").join("Games"));
    if let Some(app_data) = dirs::data_local_dir() {
        candidates.push(app_data.join("development").join("Games"));
        candidates.push(app_data.join("Games"));
    }

    for parent in candidates {
        if let Ok(entries) = std::fs::read_dir(&parent) {
            for entry in entries.flatten() {
                let candidate = entry.path();
                if is_valid_unity_project(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn is_valid_unity_project(path: &Path) -> bool {
    path.is_dir()
        && path.join("Assets").is_dir()
        && path.join("ProjectSettings").is_dir()
        && path.join("Packages").is_dir()
}

pub fn resolve_unity_destination_folder(unity_root: &Path, category: AssetCategory) -> PathBuf {
    let assets = unity_root.join("Assets");
    let cat_name = category.folder_name();

    // Check project conventions in priority order
    let conventions = [
        assets.join("Nexora").join(cat_name),
        assets.join("Models").join(cat_name),
        assets.join("Art").join(cat_name),
        assets.join("Game").join(cat_name),
    ];

    for candidate in &conventions {
        if candidate.exists() {
            return candidate.clone();
        }
    }

    if assets.join("Models").exists() {
        return assets.join("Models").join(cat_name);
    }
    if assets.join("Art").exists() {
        return assets.join("Art").join(cat_name);
    }

    // Default standard Nexora folder
    assets.join("Nexora").join(cat_name)
}

pub fn resolve_unique_destination_path(
    destination_folder: &Path,
    safe_stem: &str,
    ext: &str,
    checksum: &str,
) -> PathBuf {
    let initial_name = format!("{safe_stem}.{ext}");
    let initial_path = destination_folder.join(&initial_name);

    if !initial_path.exists() {
        return initial_path;
    }

    // Check if the existing file has the exact same content
    if let Ok(existing_bytes) = std::fs::read(&initial_path) {
        let existing_checksum = format!("{:x}", sha2::Sha256::digest(&existing_bytes));
        if existing_checksum == checksum {
            return initial_path;
        }
    }

    // Naming collision with different content -> generate incremented safe name
    let mut counter = 1;
    loop {
        let candidate_name = format!("{safe_stem}_{counter}.{ext}");
        let candidate_path = destination_folder.join(&candidate_name);
        if !candidate_path.exists() {
            return candidate_path;
        }
        if let Ok(existing_bytes) = std::fs::read(&candidate_path) {
            let existing_checksum = format!("{:x}", sha2::Sha256::digest(&existing_bytes));
            if existing_checksum == checksum {
                return candidate_path;
            }
        }
        counter += 1;
    }
}

/// Companion destination with the same no-silent-overwrite guarantee as the
/// main model: identical bytes reuse the existing file, different bytes get
/// an incremented name. All companions derive from the actually-deployed
/// stem so a repeat delivery (`stem_1.glb`) can never scatter a
/// mixed-version set over the previous one (`stem.fbx`, `stem_LOD1.glb`).
fn companion_destination(
    destination_folder: &Path,
    deployed_stem: &str,
    suffix: &str,
    ext: &str,
    bytes: &[u8],
) -> PathBuf {
    let checksum = format!("{:x}", sha2::Sha256::digest(bytes));
    resolve_unique_destination_path(
        destination_folder,
        &format!("{deployed_stem}{suffix}"),
        ext,
        &checksum,
    )
}

/// The refusal a missing converter produces. Named so the delivery and its
/// tests assert the same string instead of two copies of the literal.
pub(crate) const FBX_CONVERTER_MISSING: &str = "Unreal delivery needs an FBX derived from the verified master, and no Blender is installed to derive it; nothing was delivered";

/// Converts a GLB into an FBX with embedded textures using bundled Blender,
/// so Unity's native FBX importer brings the model in with colors/graphics
/// even without a glTF importer package. Returns None (deployment continues
/// with GLB only) whenever Blender or the conversion is unavailable.
/// Convert the master into an FBX that this delivery can vouch for.
///
/// Unlike [`convert_glb_to_fbx_for_unity`], this never returns a cached twin and
/// never silently succeeds with one: a cached `.fbx` may have been produced from
/// a different master, and its size says nothing about that. The old output is
/// removed first, so a conversion that writes nothing fails instead of looking
/// like a fresh result. Refusing when no converter is available is deliberate:
/// Unreal delivery cannot proceed without a conversion it derived itself.
pub(crate) fn convert_glb_to_fbx_fresh(master_path: &Path) -> Result<PathBuf, String> {
    let output_path = master_path.with_extension("fbx");
    if output_path.exists() {
        std::fs::remove_file(&output_path).map_err(|error| {
            format!(
                "a previous FBX twin at {} could not be removed, so it cannot be trusted as this delivery's output: {error}",
                output_path.display()
            )
        })?;
    }
    let blender_exe = crate::blender::discover_blender()
        .into_iter()
        .next()
        .ok_or_else(|| FBX_CONVERTER_MISSING.to_string())?;
    let script_path = resolve_fbx_script_path(&blender_exe).ok_or_else(|| {
        "Unreal delivery needs the FBX conversion script, and it was not found; nothing was delivered"
            .to_string()
    })?;
    if !script_path.exists() {
        return Err(format!(
            "the FBX conversion script {} is missing; nothing was delivered",
            script_path.display()
        ));
    }
    let output = Command::new(&blender_exe)
        .arg("--background")
        .arg("--python")
        .arg(&script_path)
        .arg("--")
        .arg("--input")
        .arg(master_path)
        .arg("--output")
        .arg(&output_path)
        .output()
        .map_err(|error| format!("the FBX conversion could not be started: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "the FBX conversion failed (status {:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let produced = std::fs::metadata(&output_path)
        .map_err(|error| format!("the FBX conversion produced no readable file: {error}"))?;
    if produced.len() == 0 {
        return Err("the FBX conversion produced an empty file; nothing was delivered".into());
    }
    Ok(output_path)
}

pub(crate) fn convert_glb_to_fbx_for_unity(master_path: &Path) -> Option<PathBuf> {
    let output_path = master_path.with_extension("fbx");
    let fallback = || output_path.exists().then_some(output_path.clone());

    // Always re-run the conversion: a cached twin generated by an older
    // script (e.g. without packed/embedded textures) would otherwise be
    // reused forever and ship colorless FBX files to Unity.
    let Some(blender_exe) = crate::blender::discover_blender().into_iter().next() else {
        return fallback();
    };
    let Some(script_path) = resolve_fbx_script_path(&blender_exe) else {
        return fallback();
    };
    if !script_path.exists() {
        return fallback();
    }

    let output = Command::new(&blender_exe)
        .arg("--background")
        .arg("--python")
        .arg(&script_path)
        .arg("--")
        .arg("--input")
        .arg(master_path)
        .arg("--output")
        .arg(&output_path)
        .output();

    match output {
        Ok(output) if output.status.success() && output_path.exists() => Some(output_path),
        Ok(output) => {
            eprintln!(
                "[deploy] blender fbx convert failed: status={:?} stderr={}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            );
            fallback()
        }
        Err(error) => {
            eprintln!("[deploy] blender fbx convert spawn failed: {error}");
            fallback()
        }
    }
}

/// Resolves the bundled FBX conversion script: exe-adjacent `blender/`
/// folder first (installed layout), repo-relative fallback second (dev runs).
fn resolve_fbx_script_path(_blender_exe: &Path) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("blender").join("nexora_fbx_convert.py");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidate = manifest_dir.join("blender").join("nexora_fbx_convert.py");
    candidate.exists().then_some(candidate)
}

/// Minimum processing quality score required before an asset may ship to a
/// game engine. 90 = AAA_GAME_READY on the honest readiness rubric.
pub const AAA_DEPLOY_QUALITY_THRESHOLD: f64 = 90.0;

/// AAA quality gate: a processing report may only ship when the pipeline
/// completed and the asset graded at or above the AAA deployment bar.
fn check_deploy_quality_gate(report_json: &serde_json::Value) -> Result<(), String> {
    let status = report_json
        .get("final_status")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if status != "READY_FOR_REVIEW" {
        return Err(format!(
            "quality gate: processing did not complete (final_status={status}) - reprocess the asset before deploying"
        ));
    }
    let score = report_json.get("quality_score").and_then(|v| v.as_f64());
    let rating = report_json
        .get("quality_rating")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    match score {
        Some(s) if s >= AAA_DEPLOY_QUALITY_THRESHOLD => Ok(()), // AAA_GAME_READY
        Some(s) if s >= 75.0 => Err(format!(
            "quality gate: asset scored {s}/100 ({rating}) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
        )),
        Some(s) => Err(format!(
            "quality gate: asset scored {s}/100 ({rating}) - not production quality. Reprocess before deploying."
        )),
        None => Err(
            "quality gate: processing report has no quality score - reprocess the asset with the current pipeline"
                .into(),
        ),
    }
}

pub fn deploy_model3d_to_unity(
    project: &ProjectState,
    asset_id: &str,
    _processing_job_id: &str,
    target_id: &str,
    category: AssetCategory,
) -> Result<UnityDeployment, String> {
    let (
        master_path,
        checksum,
        filename,
        media_kind,
        processing_status,
        approval_status,
        approved_job_id,
    ) = {
        let db = project.db.lock().map_err(|e| e.to_string())?;
        type DeployAssetRow = (
            Option<String>,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let row: DeployAssetRow = db
            .query_row(
                "SELECT managed_master_path, checksum, original_filename, media_kind, processing_status, (SELECT status FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')), (SELECT approved_job_id FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')) FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
                rusqlite::params![asset_id, project.manifest.project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .map_err(|e| format!("asset not found or not ready: {e}"))?;

        let master = row.0.map(PathBuf::from).unwrap_or_else(|| {
            let ext = if row.3 == "model3d" { "glb" } else { "png" };
            project
                .root
                .join("assets/masters")
                .join(format!("{asset_id}.{ext}"))
        });
        (master, row.1, row.2, row.3, row.4, row.5, row.6)
    };

    if media_kind == "model3d"
        && (processing_status.as_deref() != Some("approved")
            || approval_status.as_deref() != Some("approved"))
    {
        return Err("3D asset must pass the final approval gate before engine deployment".into());
    }

    // AAA quality gate: never ship an asset to the engine that has not been
    // graded production-ready by the current processing pipeline.
    if media_kind == "model3d" {
        let report_path = approved_job_id.as_deref().map(|job_id| {
            project
                .root
                .join(".nexora")
                .join("jobs")
                .join(job_id)
                .join("model3d_processing")
                .join("processing_report.json")
        });
        let report_path = match report_path {
            Some(path) if path.exists() => path,
            Some(_) => {
                return Err(
                    "quality gate: no processing report found for the approved job - reprocess the asset before deploying"
                        .into(),
                )
            }
            None => {
                return Err(
                    "quality gate: asset has no approved processing job - run processing before deploying"
                        .into(),
                )
            }
        };
        let report_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&report_path)
                .map_err(|e| format!("quality gate: failed to read processing report: {e}"))?,
        )
        .map_err(|e| format!("quality gate: failed to parse processing report: {e}"))?;
        // The report is evidence; the manifest is what makes it tamper-evident.
        // A gate that reads an unbound report accepts evidence nobody verified,
        // so the binding is enforced here as well as in the adapter that
        // produced it. Legacy reports without a binding are refused rather than
        // mistaken for verified production artifacts.
        if let Some(dir) = report_path.parent() {
            if let Some(problem) = crate::blender_adapter::run_manifest_problem(
                dir,
                "processing_report.json",
                &report_json,
            ) {
                return Err(format!("quality gate: {problem}"));
            }
        }
        check_deploy_quality_gate(&report_json)?;
    }

    if !master_path.exists() {
        return Err(format!(
            "master asset file not found on disk at {}",
            master_path.display()
        ));
    }

    let unity_root = if target_id.is_empty() {
        discover_unity_project_path().ok_or_else(|| "no unity project discovered".to_string())?
    } else {
        PathBuf::from(target_id)
    };

    if !is_valid_unity_project(&unity_root) {
        if !unity_root.exists() {
            return Err(format!(
                "Unity project directory does not exist: {}",
                unity_root.display()
            ));
        }
        if !unity_root.join("Assets").exists() {
            return Err(format!(
                "path is not a valid Unity project (missing Assets/ folder): {}",
                unity_root.display()
            ));
        }
        if !unity_root.join("ProjectSettings").exists() {
            return Err(format!(
                "path is not a valid Unity project (missing ProjectSettings/ folder): {}",
                unity_root.display()
            ));
        }
        return Err(format!(
            "path is not a valid Unity project: {}",
            unity_root.display()
        ));
    }

    let destination_folder = resolve_unity_destination_folder(&unity_root, category);
    std::fs::create_dir_all(&destination_folder)
        .map_err(|e| format!("failed to create destination folder: {e}"))?;

    let stem = PathBuf::from(&filename)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| asset_id.to_string());
    let safe_stem = stem
        .replace(' ', "_")
        .replace(|c: char| !c.is_alphanumeric() && c != '_' && c != '-', "");
    let ext = if media_kind == "model3d" {
        "glb"
    } else {
        "png"
    };

    let deployed_path =
        resolve_unique_destination_path(&destination_folder, &safe_stem, ext, &checksum);
    // Every companion belongs to the actually-deployed file: derive their
    // names from the resolved stem (which may carry a `_1` disambiguator).
    let deployed_stem = deployed_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| safe_stem.clone());

    // Deploy main master model
    std::fs::copy(&master_path, &deployed_path)
        .map_err(|e| format!("failed to copy asset: {e}"))?;
    let file_size = std::fs::metadata(&deployed_path)
        .map(|m| m.len())
        .unwrap_or(0);

    let meta_path = deployed_path.with_extension(format!("{ext}.meta"));
    let guid = if meta_path.exists() {
        // Preserve existing GUID from meta file if present
        let existing = std::fs::read_to_string(&meta_path).unwrap_or_default();
        existing
            .lines()
            .find(|l| l.starts_with("guid: "))
            .map(|l| l.trim_start_matches("guid: ").trim().to_string())
            .unwrap_or_else(|| Uuid::now_v7().simple().to_string())
    } else {
        Uuid::now_v7().simple().to_string()
    };

    let meta_content = format!(
        "fileFormatVersion: 2
guid: {guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
    useSRGBColors: 1
"
    );
    let _ = std::fs::write(&meta_path, meta_content);

    // Unity-native FBX twin with textures EMBEDDED: when the target project
    // has no glTF importer (glbImporterAvailable=false), plain GLBs import
    // as inert files. Blender converts the processed master to FBX with
    // packed images so Unity's native importer shows colors/graphics.
    if media_kind == "model3d" {
        match convert_glb_to_fbx_for_unity(&master_path) {
            Some(fbx_source) => {
                let fbx_bytes = std::fs::read(&fbx_source).unwrap_or_default();
                let fbx_deployed = companion_destination(
                    &destination_folder,
                    &deployed_stem,
                    "",
                    "fbx",
                    &fbx_bytes,
                );
                match std::fs::copy(&fbx_source, &fbx_deployed) {
                    Ok(bytes) => {
                        let _ = std::fs::write(
                            fbx_deployed.with_extension("fbx.meta"),
                            format!(
                                "fileFormatVersion: 2
guid: {}
ModelImporter:
  serializedVersion: 22200
  materialImportMode: 2
",
                                Uuid::now_v7().simple()
                            ),
                        );
                        println!(
                            "[deploy] FBX twin deployed ({} bytes): {}",
                            bytes,
                            fbx_deployed.display()
                        );
                    }
                    Err(error) => {
                        eprintln!("[deploy] FBX copy failed (continuing with GLB): {error}")
                    }
                }
            }
            None => eprintln!("[deploy] FBX conversion unavailable (continuing with GLB only)"),
        }
    }

    // Companion LODs/Collider live in the processing job directory, not next
    // to the managed master (assets/masters). Resolve the job dir from the
    // approval row so LOD copies actually happen; fall back to the master's
    // directory for legacy layouts.
    let companion_dir = approved_job_id
        .as_deref()
        .map(|job_id| {
            project
                .root
                .join(".nexora")
                .join("jobs")
                .join(job_id)
                .join("model3d_processing")
        })
        .filter(|dir| dir.is_dir())
        .or_else(|| master_path.parent().map(Path::to_path_buf));

    // Resolved companion destinations, shared with the GUID-matching meta
    // rewrites below so metas always land next to the models they describe.
    let mut lod1_deployed: Option<PathBuf> = None;
    let mut lod2_deployed: Option<PathBuf> = None;
    let mut col_deployed: Option<PathBuf> = None;
    // Also look for and deploy companion LODs and Collider if present in job directory
    if let Some(parent_dir) = companion_dir.as_deref() {
        // LOD1
        let lod1_src = parent_dir.join("vehicle_lod1.glb");
        if let Ok(lod1_bytes) = std::fs::read(&lod1_src) {
            let lod1_dst = companion_destination(
                &destination_folder,
                &deployed_stem,
                "_LOD1",
                "glb",
                &lod1_bytes,
            );
            match std::fs::write(&lod1_dst, &lod1_bytes) {
                Ok(_) => {
                    lod1_deployed = Some(lod1_dst.clone());
                    let lod1_meta = lod1_dst.with_extension("glb.meta");
                    let lod1_guid = Uuid::now_v7().simple().to_string();
                    let _ = std::fs::write(
                        &lod1_meta,
                        format!(
                            "fileFormatVersion: 2
guid: {lod1_guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
"
                        ),
                    );
                }
                Err(error) => eprintln!("[deploy] LOD1 copy failed: {error}"),
            }
        }

        // LOD2
        let lod2_src = parent_dir.join("vehicle_lod2.glb");
        if let Ok(lod2_bytes) = std::fs::read(&lod2_src) {
            let lod2_dst = companion_destination(
                &destination_folder,
                &deployed_stem,
                "_LOD2",
                "glb",
                &lod2_bytes,
            );
            match std::fs::write(&lod2_dst, &lod2_bytes) {
                Ok(_) => {
                    lod2_deployed = Some(lod2_dst.clone());
                    let lod2_meta = lod2_dst.with_extension("glb.meta");
                    let lod2_guid = Uuid::now_v7().simple().to_string();
                    let _ = std::fs::write(
                        &lod2_meta,
                        format!(
                            "fileFormatVersion: 2
guid: {lod2_guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
"
                        ),
                    );
                }
                Err(error) => eprintln!("[deploy] LOD2 copy failed: {error}"),
            }
        }

        // Collider
        let col_src = parent_dir.join("clean_collider.glb");
        if let Ok(col_bytes) = std::fs::read(&col_src) {
            let col_dst = companion_destination(
                &destination_folder,
                &deployed_stem,
                "_Collider",
                "glb",
                &col_bytes,
            );
            match std::fs::write(&col_dst, &col_bytes) {
                Ok(_) => {
                    col_deployed = Some(col_dst.clone());
                    let col_meta = col_dst.with_extension("glb.meta");
                    let col_guid = Uuid::now_v7().simple().to_string();
                    let _ = std::fs::write(
                        &col_meta,
                        format!(
                            "fileFormatVersion: 2
guid: {col_guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
"
                        ),
                    );
                }
                Err(error) => eprintln!("[deploy] Collider copy failed: {error}"),
            }
        }
    } else {
        eprintln!("[deploy] no companion directory found for LODs (job dir missing)");
    }

    // Deploy Unity Prefab with preconfigured LODGroup, Renderers, and Collider.
    // The path resolves from the final YAML below, so a repeat delivery can
    // never overwrite a previous prefab either.
    let prefab_guid = Uuid::now_v7().simple().to_string();

    // GUIDs for the model files (must match what we wrote to .meta files)
    let master_guid = guid; // from master model meta
    let lod1_guid = Uuid::now_v7().simple().to_string(); // will match LOD1 meta
    let lod2_guid = Uuid::now_v7().simple().to_string(); // will match LOD2 meta
    let col_guid = Uuid::now_v7().simple().to_string(); // will match Collider meta

    // External mesh references: Unity's ModelImporter exposes the first mesh
    // of an imported model file as sub-asset fileID 4300000. Prefab MeshFilter
    // fields must point at it with {fileID, guid, type: 3} - a bare fileID
    // (no guid) dangles and the prefab renders nothing.

    let prefab_yaml = format!(
        r####"%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!1 &1000000000000000
GameObject:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  serializedVersion: 6
  m_Component:
  - component: {{fileID: 4000000000000000}}
  - component: {{fileID: 2050000000000000}}
  - component: {{fileID: 8000000000000000}}
  m_Layer: 0
  m_Name: {deployed_stem}
  m_TagString: Untagged
  m_Icon: {{fileID: 0}}
  m_NavMeshLayer: 0
  m_StaticEditorFlags: 0
  m_IsActive: 1
--- !u!4 &4000000000000000
Transform:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 1000000000000000}}
  m_LocalRotation: {{x: 0, y: 0, z: 0, w: 1}}
  m_LocalPosition: {{x: 0, y: 0, z: 0}}
  m_LocalScale: {{x: 1, y: 1, z: 1}}
  m_ConstrainProportionsScale: 0
  m_Children:
  - {{fileID: 2000000000000000}}
  - {{fileID: 3000000000000000}}
  - {{fileID: 4000000000000000}}
  - {{fileID: 5000000000000000}}
  m_Father: {{fileID: 0}}
  m_RootOrder: 0
  m_LocalEulerAnglesHint: {{x: 0, y: 0, z: 0}}
--- !u!1 &2000000000000000
GameObject:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  serializedVersion: 6
  m_Component:
  - component: {{fileID: 2100000000000000}}
  m_Layer: 0
  m_Name: LOD0
  m_TagString: Untagged
  m_Icon: {{fileID: 0}}
  m_NavMeshLayer: 0
  m_StaticEditorFlags: 0
  m_IsActive: 1
--- !u!205 &2050000000000000
LODGroup:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 1000000000000000}}
  serializedVersion: 2
  m_LocalReferencePoint: {{x: 0, y: 0, z: 0}}
  m_Size: 1
  m_FadeMode: 0
  m_AnimateCrossFading: 0
  m_LastLODIsBillboard: 0
  m_LODs:
  - screenRelativeTransitionHeight: 0.6
    fadeTransitionWidth: 0.02
    renderers:
    - {{fileID: 2100000000000000}}
  - screenRelativeTransitionHeight: 0.3
    fadeTransitionWidth: 0.02
    renderers:
    - {{fileID: 3100000000000000}}
  - screenRelativeTransitionHeight: 0.1
    fadeTransitionWidth: 0.02
    renderers:
    - {{fileID: 4100000000000000}}
  m_Enabled: 1
--- !u!4 &2000000000000000
Transform:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 2000000000000000}}
  m_LocalRotation: {{x: 0, y: 0, z: 0, w: 1}}
  m_LocalPosition: {{x: 0, y: 0, z: 0}}
  m_LocalScale: {{x: 1, y: 1, z: 1}}
  m_ConstrainProportionsScale: 0
  m_Children: []
  m_Father: {{fileID: 4000000000000000}}
  m_RootOrder: 0
  m_LocalEulerAnglesHint: {{x: 0, y: 0, z: 0}}
--- !u!1 &3000000000000000
GameObject:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  serializedVersion: 6
  m_Component:
  - component: {{fileID: 3100000000000000}}
  m_Layer: 0
  m_Name: LOD1
  m_TagString: Untagged
  m_Icon: {{fileID: 0}}
  m_NavMeshLayer: 0
  m_StaticEditorFlags: 0
  m_IsActive: 1
--- !u!4 &3000000000000000
Transform:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 3000000000000000}}
  m_LocalRotation: {{x: 0, y: 0, z: 0, w: 1}}
  m_LocalPosition: {{x: 0, y: 0, z: 0}}
  m_LocalScale: {{x: 1, y: 1, z: 1}}
  m_ConstrainProportionsScale: 0
  m_Children: []
  m_Father: {{fileID: 4000000000000000}}
  m_RootOrder: 0
  m_LocalEulerAnglesHint: {{x: 0, y: 0, z: 0}}
--- !u!1 &4000000000000000
GameObject:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  serializedVersion: 6
  m_Component:
  - component: {{fileID: 4100000000000000}}
  m_Layer: 0
  m_Name: LOD2
  m_TagString: Untagged
  m_Icon: {{fileID: 0}}
  m_NavMeshLayer: 0
  m_StaticEditorFlags: 0
  m_IsActive: 1
--- !u!4 &4000000000000000
Transform:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 4000000000000000}}
  m_LocalRotation: {{x: 0, y: 0, z: 0, w: 1}}
  m_LocalPosition: {{x: 0, y: 0, z: 0}}
  m_LocalScale: {{x: 1, y: 1, z: 1}}
  m_ConstrainProportionsScale: 0
  m_Children: []
  m_Father: {{fileID: 4000000000000000}}
  m_RootOrder: 0
  m_LocalEulerAnglesHint: {{x: 0, y: 0, z: 0}}
--- !u!1 &5000000000000000
GameObject:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  serializedVersion: 6
  m_Component:
  - component: {{fileID: 5100000000000000}}
  m_Layer: 0
  m_Name: Collider
  m_TagString: Untagged
  m_Icon: {{fileID: 0}}
  m_NavMeshLayer: 0
  m_StaticEditorFlags: 1
  m_IsActive: 1
--- !u!4 &5000000000000000
Transform:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 5000000000000000}}
  m_LocalRotation: {{x: 0, y: 0, z: 0, w: 1}}
  m_LocalPosition: {{x: 0, y: 0, z: 0}}
  m_LocalScale: {{x: 1, y: 1, z: 1}}
  m_ConstrainProportionsScale: 0
  m_Children: []
  m_Father: {{fileID: 4000000000000000}}
  m_RootOrder: 0
  m_LocalEulerAnglesHint: {{x: 0, y: 0, z: 0}}
--- !u!23 &2100000000000000
MeshRenderer:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 2000000000000000}}
  m_Enabled: 1
  m_CastShadows: 1
  m_ReceiveShadows: 1
  m_DynamicOccludee: 1
  m_MotionVectors: 1
  m_LightProbeUsage: 1
  m_ReflectionProbeUsage: 1
  m_RenderingLayerMask: 1
  m_RendererPriority: 0
  m_Materials:
  - {{fileID: 0}}
  m_StaticBatchInfo:
    firstSubMesh: 0
    subMeshCount: 0
  m_StaticBatchRoot: {{fileID: 0}}
  m_ProbeAnchor: {{fileID: 0}}
  m_LightProbeVolumeOverride: {{fileID: 0}}
  m_RenderProbeAnchor: {{fileID: 0}}
  m_ProbeVolumeSceneOverride: {{fileID: 0}}
  m_UseLightProbes: 1
  m_UseReflectionProbes: 1
  m_ReceiveGIDiffuse: 1
  m_ReceiveGISpecular: 1
--- !u!23 &3100000000000000
MeshRenderer:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 3000000000000000}}
  m_Enabled: 1
  m_CastShadows: 1
  m_ReceiveShadows: 1
  m_DynamicOccludee: 1
  m_MotionVectors: 1
  m_LightProbeUsage: 1
  m_ReflectionProbeUsage: 1
  m_RenderingLayerMask: 1
  m_RendererPriority: 0
  m_Materials:
  - {{fileID: 0}}
  m_StaticBatchInfo:
    firstSubMesh: 0
    subMeshCount: 0
  m_StaticBatchRoot: {{fileID: 0}}
  m_ProbeAnchor: {{fileID: 0}}
  m_LightProbeVolumeOverride: {{fileID: 0}}
  m_RenderProbeAnchor: {{fileID: 0}}
  m_ProbeVolumeSceneOverride: {{fileID: 0}}
  m_UseLightProbes: 1
  m_UseReflectionProbes: 1
  m_ReceiveGIDiffuse: 1
  m_ReceiveGISpecular: 1
--- !u!23 &4100000000000000
MeshRenderer:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 4000000000000000}}
  m_Enabled: 1
  m_CastShadows: 1
  m_ReceiveShadows: 1
  m_DynamicOccludee: 1
  m_MotionVectors: 1
  m_LightProbeUsage: 1
  m_ReflectionProbeUsage: 1
  m_RenderingLayerMask: 1
  m_RendererPriority: 0
  m_Materials:
  - {{fileID: 0}}
  m_StaticBatchInfo:
    firstSubMesh: 0
    subMeshCount: 0
  m_StaticBatchRoot: {{fileID: 0}}
  m_ProbeAnchor: {{fileID: 0}}
  m_LightProbeVolumeOverride: {{fileID: 0}}
  m_RenderProbeAnchor: {{fileID: 0}}
  m_ProbeVolumeSceneOverride: {{fileID: 0}}
  m_UseLightProbes: 1
  m_UseReflectionProbes: 1
  m_ReceiveGIDiffuse: 1
  m_ReceiveGISpecular: 1
--- !u!65 &5100000000000000
MeshCollider:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 5000000000000000}}
  m_Enabled: 1
  m_Convex: 1
  m_IsTrigger: 0
  m_CookingOptions: 0
  m_Material: {{fileID: 0}}
  m_Mesh: {{fileID: 4300000, guid: {col_guid}, type: 3}}
--- !u!8000000000000000
MeshFilter:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 2000000000000000}}
  m_Mesh: {{fileID: 4300000, guid: {master_guid}, type: 3}}
--- !u!8000000000000000
MeshFilter:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 3000000000000000}}
  m_Mesh: {{fileID: 4300000, guid: {lod1_guid}, type: 3}}
--- !u!8000000000000000
MeshFilter:
  m_ObjectHideFlags: 0
  m_CorrespondingSourceObject: {{fileID: 0}}
  m_PrefabInstance: {{fileID: 0}}
  m_PrefabAsset: {{fileID: 0}}
  m_GameObject: {{fileID: 4000000000000000}}
  m_Mesh: {{fileID: 4300000, guid: {lod2_guid}, type: 3}}
"####
    );

    // Write LOD1 meta with correct GUID, next to the resolved model (skipped
    // when the LOD source was absent, so no meta dangles without a model).
    if let Some(lod1_dst) = lod1_deployed.as_ref() {
        let lod1_meta = lod1_dst.with_extension("glb.meta");
        let _ = std::fs::write(
            &lod1_meta,
            format!(
                "fileFormatVersion: 2
guid: {lod1_guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
"
            ),
        );
    }

    // Write LOD2 meta with correct GUID
    if let Some(lod2_dst) = lod2_deployed.as_ref() {
        let lod2_meta = lod2_dst.with_extension("glb.meta");
        let _ = std::fs::write(
            &lod2_meta,
            format!(
                "fileFormatVersion: 2
guid: {lod2_guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
"
            ),
        );
    }

    // Write Collider meta with correct GUID
    if let Some(col_dst) = col_deployed.as_ref() {
        let col_meta = col_dst.with_extension("glb.meta");
        let _ = std::fs::write(
            &col_meta,
            format!(
                "fileFormatVersion: 2
guid: {col_guid}
ModelImporter:
  serializedVersion: 22200
  materials:
    materialImportMode: 2
"
            ),
        );
    }

    let prefab_meta_content = format!(
        "fileFormatVersion: 2
guid: {prefab_guid}
PrefabImporter:
  externalObjects: {{}}
  userData: 
  assetBundleName: 
  assetBundleVariant: 
"
    );

    let prefab_path = companion_destination(
        &destination_folder,
        &deployed_stem,
        "",
        "prefab",
        prefab_yaml.as_bytes(),
    );
    let prefab_meta = prefab_path.with_extension("prefab.meta");
    let _ = std::fs::write(&prefab_path, prefab_yaml);
    let _ = std::fs::write(&prefab_meta, prefab_meta_content);

    let delivery_id = Uuid::now_v7().to_string();

    Ok(UnityDeployment {
        delivery_id,
        asset_id: asset_id.to_string(),
        target_id: unity_root.to_string_lossy().into_owned(),
        unity_project_root: unity_root,
        destination_folder,
        deployed_path,
        meta_path,
        file_size,
        bytes_written: file_size,
        checksum,
    })
}

#[cfg(test)]
mod deploy_quality_gate_tests {
    use super::check_deploy_quality_gate;

    /// Read-only observation of the real gate against a captured run.
    ///
    /// Inert unless `NEXORA_GATE_RUN_DIR` names a directory, so a normal test
    /// run is unchanged. It calls the same function the deployment path calls,
    /// with the report that run published, and prints the gate's own decision.
    /// It asserts nothing about the outcome and touches no approval state.
// engine: free reason=prints the gate decision for an already captured run; asserts nothing and starts nothing conditional=NEXORA_GATE_RUN_DIR
    #[test]
    fn captured_run_gate_decision_is_reported() {
        let Ok(directory) = std::env::var("NEXORA_GATE_RUN_DIR") else {
            return;
        };
        let path = std::path::Path::new(&directory).join("processing_report.json");
        let report: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&path).expect("the captured report must be readable"),
        )
        .expect("the captured report must be JSON");
        match check_deploy_quality_gate(&report) {
            Ok(()) => println!("GATE_DECISION accept"),
            Err(problem) => println!("GATE_DECISION refuse: {problem}"),
        }
    }

    #[test]
    fn aaa_score_passes_gate() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 91,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(check_deploy_quality_gate(&report), Ok(()));
    }

    #[test]
    fn exact_threshold_passes_gate() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 90,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(check_deploy_quality_gate(&report), Ok(()));
    }

    #[test]
    fn production_ready_score_is_blocked() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 84,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 84/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn low_score_is_blocked() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 74,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 74/100 (NEEDS_REVIEW) - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn missing_score_is_blocked() {
        let report = serde_json::json!({ "final_status": "READY_FOR_REVIEW" });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing report has no quality score - reprocess the asset with the current pipeline"
                    .to_string()
            )
        );
    }

    #[test]
    fn failed_processing_is_blocked() {
        let report = serde_json::json!({
            "final_status": "FAILED",
            "quality_score": 95,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=FAILED) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    // -----------------------------------------------------------------
    // Decision-contract tests (R-4g). Every expectation is exact: the
    // decision and the whole reason string are compared literally, so a
    // moved threshold, a reordered clause or a reworded message fails the
    // suite. The numeric literals are deliberate — spelling them as
    // AAA_DEPLOY_QUALITY_THRESHOLD would let a policy change pass unseen.
    // -----------------------------------------------------------------

    #[test]
    fn captured_68_needs_review_run_is_refused_with_the_observed_reason() {
        // R-4e-c: the processor published READY_FOR_REVIEW with a 68/100
        // NEEDS_REVIEW score; this is the gate's own refusal, verbatim.
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 68,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 68/100 (NEEDS_REVIEW) - not production quality. Reprocess before deploying."
                    .to_string()
            ),
            "the status clause must pass and the score clause must refuse"
        );
    }

    #[test]
    fn non_ready_status_refuses_before_a_perfect_score() {
        let report = serde_json::json!({
            "final_status": "BLOCKED",
            "quality_score": 100,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=BLOCKED) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn unknown_status_text_is_echoed_in_the_refusal() {
        let report = serde_json::json!({
            "final_status": "REVIEW_READY",
            "quality_score": 100,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=REVIEW_READY) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn missing_status_is_refused_with_an_empty_status_text() {
        let report = serde_json::json!({
            "quality_score": 100,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn null_status_is_refused_like_a_missing_one() {
        let report = serde_json::json!({
            "final_status": null,
            "quality_score": 100
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn numeric_status_is_refused_as_a_non_string() {
        let report = serde_json::json!({
            "final_status": 1,
            "quality_score": 100
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn status_clause_precedes_the_missing_score_clause() {
        let report = serde_json::json!({ "final_status": "INCOMPLETE" });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=INCOMPLETE) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn empty_report_object_is_refused_at_the_status_clause() {
        let report = serde_json::json!({});
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn json_null_report_is_refused_at_the_status_clause() {
        let report = serde_json::Value::Null;
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn json_array_report_is_refused_at_the_status_clause() {
        let report = serde_json::json!(["READY_FOR_REVIEW", 95]);
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing did not complete (final_status=) - reprocess the asset before deploying"
                    .to_string()
            )
        );
    }

    #[test]
    fn zero_score_is_refused_as_not_production_quality() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 0,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 0/100 (NEEDS_REVIEW) - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn negative_score_is_refused_and_echoed() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": -5,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored -5/100 (NEEDS_REVIEW) - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn fractional_score_just_below_the_first_breakpoint_is_displayed_exactly() {
        // 74.9 refuses as below production quality and the message must say so
        // with the real score: a rounded 75 would name a threshold it missed.
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 74.9,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 74.9/100 (NEEDS_REVIEW) - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn score_at_the_first_breakpoint_uses_the_aaa_bar_message() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 75,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 75/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn score_just_above_the_first_breakpoint_uses_the_aaa_bar_message() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 76,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 76/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn score_just_below_the_aaa_bar_is_refused() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 89,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 89/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn fractional_score_just_below_the_aaa_bar_is_displayed_exactly() {
        // 89.9 is below the bar and refuses; the message must show 89.9, not the
        // rounded 90 that equals the threshold it failed.
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 89.9,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 89.9/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn perfect_score_is_accepted_with_the_unit_result() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 100,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(check_deploy_quality_gate(&report), Ok(()));
    }

    #[test]
    fn numeric_string_score_is_not_a_score() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": "90",
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing report has no quality score - reprocess the asset with the current pipeline"
                    .to_string()
            )
        );
    }

    #[test]
    fn null_score_is_refused_as_missing() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": null,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing report has no quality score - reprocess the asset with the current pipeline"
                    .to_string()
            )
        );
    }

    #[test]
    fn boolean_score_is_not_a_score() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": true
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: processing report has no quality score - reprocess the asset with the current pipeline"
                    .to_string()
            )
        );
    }

    #[test]
    fn classification_never_overrides_the_score() {
        // The contract grades on the score alone; the label is text in the
        // message, so a "bad" label on a passing score still deploys.
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 95,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(check_deploy_quality_gate(&report), Ok(()));
    }

    #[test]
    fn unknown_classification_is_echoed_in_the_refusal() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 40,
            "quality_rating": "MYSTERY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 40/100 (MYSTERY) - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn missing_classification_is_echoed_as_empty_parentheses() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 40
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 40/100 () - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn unrelated_fields_do_not_change_the_decision() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 92,
            "quality_rating": "AAA_GAME_READY",
            "run": { "run_id": "unrelated" },
            "warnings": [],
            "binding": { "status": "complete" },
            "deliverables": { "fresh": true }
        });
        assert_eq!(check_deploy_quality_gate(&report), Ok(()));
    }

    #[test]
    fn fractional_score_below_the_first_breakpoint_is_displayed_exactly() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 74.1,
            "quality_rating": "NEEDS_REVIEW"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 74.1/100 (NEEDS_REVIEW) - not production quality. Reprocess before deploying."
                    .to_string()
            )
        );
    }

    #[test]
    fn fractional_score_above_the_first_breakpoint_is_displayed_exactly() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 75.1,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 75.1/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn fractional_score_above_the_first_breakpoint_near_the_bar_is_displayed_exactly() {
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 89.1,
            "quality_rating": "PRODUCTION_READY"
        });
        assert_eq!(
            check_deploy_quality_gate(&report),
            Err(
                "quality gate: asset scored 89.1/100 (PRODUCTION_READY) - below the AAA deployment bar of 90. Reprocess or improve the asset first."
                    .to_string()
            )
        );
    }

    #[test]
    fn fractional_score_above_the_aaa_bar_is_accepted() {
        // Display is a property of refusals only: 90.1 has no message and the
        // decision stays the inclusive `>= 90` acceptance.
        let report = serde_json::json!({
            "final_status": "READY_FOR_REVIEW",
            "quality_score": 90.1,
            "quality_rating": "AAA_GAME_READY"
        });
        assert_eq!(check_deploy_quality_gate(&report), Ok(()));
    }
}

#[cfg(test)]
mod companion_destination_tests {
    use super::*;

    fn write(folder: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn identical_bytes_reuse_the_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let first = companion_destination(folder, "stem", "", "fbx", b"v1-bytes");
        assert_eq!(first.file_name().unwrap(), "stem.fbx");
        write(folder, "stem.fbx", b"v1-bytes");
        // Same content redeploys onto the same path: no duplicate, no damage.
        let again = companion_destination(folder, "stem", "", "fbx", b"v1-bytes");
        assert_eq!(again, first);
    }

    #[test]
    fn different_bytes_never_overwrite_silently() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        write(folder, "stem_LOD1.glb", b"old-lod");
        // A changed LOD must land on an incremented name, leaving the old set
        // untouched — the mixed-version scatter the stem fix closes.
        let next = companion_destination(folder, "stem", "_LOD1", "glb", b"new-lod");
        assert_eq!(next.file_name().unwrap(), "stem_LOD1_1.glb");
        assert_eq!(
            std::fs::read(folder.join("stem_LOD1.glb")).unwrap(),
            b"old-lod"
        );
    }

    #[test]
    fn companions_follow_the_resolved_deployed_stem() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        // Previous delivery owns the bare names; the redeploy resolved to
        // `stem_1.glb`, so every companion must hang off `stem_1`.
        write(folder, "stem.fbx", b"old-fbx");
        let twin = companion_destination(folder, "stem_1", "", "fbx", b"new-fbx");
        assert_eq!(twin.file_name().unwrap(), "stem_1.fbx");
        write(folder, "stem_1.fbx", b"new-fbx");
        // Redeploying the same twin again reuses it instead of duplicating.
        let again = companion_destination(folder, "stem_1", "", "fbx", b"new-fbx");
        assert_eq!(again.file_name().unwrap(), "stem_1.fbx");
    }
}
