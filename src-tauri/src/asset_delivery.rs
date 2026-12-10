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
    /// The FBX twin's publication, when this deployment had a twin step.
    pub fbx_twin: Option<FbxTwin>,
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

/// Convert a GLB into an FBX with embedded textures using bundled Blender, so a
/// native FBX importer brings the model in with colors/graphics even without a glTF
/// importer package. Returns `None` whenever Blender or the conversion is unavailable.
///
/// This never returns a cached twin and never silently succeeds with one: a cached
/// `.fbx` may have been produced from a different master, and its size says nothing
/// about that. The old output is removed first, so a conversion that writes nothing
/// fails instead of looking like a fresh result. Refusing when no converter is
/// available is deliberate: Unreal delivery cannot proceed without a conversion it
/// derived itself.
///
/// It writes beside the master it is given, which in production is the delivery
/// gate's **staged** master — never the project's FBX twin. The twin beside an
/// approved master is only ever published by [`publish_fbx_twin_recording`], through
/// the shared conversion contract, so a stale derivation receipt can never outlive
/// the twin it described.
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
    let (blender_exe, script_path) = fbx_converter()?;
    derive_fbx(&blender_exe, &script_path, master_path, &output_path)?;
    Ok(output_path)
}

/// Convert `master_path` into **exactly** `output_path`, with no delete, no rename
/// and no derivation of any other path.
///
/// This is the lowest-level entry the shared converter contract uses: the caller
/// owns naming, backup and publication, so nothing here may remove or move an
/// existing file. It shares [`derive_fbx`] with [`convert_glb_to_fbx_fresh`], so
/// the Blender invocation, its script resolution and its error strings are one
/// implementation, not two.
pub(crate) fn convert_glb_to_fbx_at(master_path: &Path, output_path: &Path) -> Result<(), String> {
    let (blender_exe, script_path) = fbx_converter()?;
    derive_fbx(&blender_exe, &script_path, master_path, output_path)
}

/// The Blender executable and the FBX script it must run.
fn fbx_converter() -> Result<(PathBuf, PathBuf), String> {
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
    Ok((blender_exe, script_path))
}

/// The one Blender invocation: read `master_path`, write `output_path`, require a
/// successful exit and a non-empty file. Texture/material handling lives in the
/// script, which is unchanged.
fn derive_fbx(
    blender_exe: &Path,
    script_path: &Path,
    master_path: &Path,
    output_path: &Path,
) -> Result<(), String> {
    let output = Command::new(blender_exe)
        .arg("--background")
        .arg("--python")
        .arg(script_path)
        .arg("--")
        .arg("--input")
        .arg(master_path)
        .arg("--output")
        .arg(output_path)
        .output()
        .map_err(|error| format!("the FBX conversion could not be started: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "the FBX conversion failed (status {:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let produced = std::fs::metadata(output_path)
        .map_err(|error| format!("the FBX conversion produced no readable file: {error}"))?;
    if produced.len() == 0 {
        return Err("the FBX conversion produced an empty file; nothing was delivered".into());
    }
    Ok(())
}

/// The stable code for a twin the contract published but could not verify at its
/// destination afterwards (see [`crate::conversion_contract::PublishedConversion`]).
/// No receipt exists for such a twin and it is never delivered.
pub(crate) const FBX_TWIN_UNVERIFIED: &str = "publication_unverified";

/// What happened to a derived FBX twin.
///
/// [`Self::Published`] is the shared conversion contract's result for an artifact the
/// contract re-observed at its destination.
/// [`Self::NotPublished`] is a contract **refusal** (its stable code), or the twin was
/// published but could not be verified afterwards (code `publication_unverified`).
/// Either way no direct derivation is run instead, because a silent fallback would
/// publish bytes the contract declined to vouch for. [`Self::Legacy`] is retained for
/// compatibility and is never constructed: every production route publishes through
/// the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FbxTwin {
    Published(crate::conversion_contract::PublicationRecord),
    NotPublished(String),
    Legacy,
}

impl FbxTwin {
    /// The publication record, when the shared contract published this twin.
    pub fn record(&self) -> Option<crate::conversion_contract::PublicationRecord> {
        match self {
            Self::Published(record) => Some(*record),
            _ => None,
        }
    }

    /// Why there is no contract publication, for the delivery note.
    pub fn refusal(&self) -> Option<&str> {
        match self {
            Self::NotPublished(code) => Some(code.as_str()),
            _ => None,
        }
    }
}

/// The FBX twin's path.
///
/// Exactly what `engine_delivery::fbx_twin_for`, the delivery gate's staging and
/// every existing reader already use, so no reader of the twin moves.
pub(crate) fn fbx_twin_path(master: &Path) -> PathBuf {
    master.with_extension("fbx")
}

/// The stable identity of the one Blender invocation the twin derivation uses.
///
/// This template is hashed; the literal argv is not. The real argv carries the
/// staging path (which contains the process id and a per-process counter) and one of
/// two absolute script locations — installed layout or repo fallback — so hashing it
/// would produce a different value on every publication and no receipt would ever
/// match. `{source}` and `{output}` are placeholders and are never substituted.
const FBX_INVOCATION_TEMPLATE: &str =
    "blender|--background|--python|blender/nexora_fbx_convert.py|--|--input|{source}|--output|{output}";

/// The script the template names, bundle-relative and with forward slashes. Its bytes
/// are covered separately by `script_sha256`; its location never enters the identity.
const FBX_SCRIPT_RELATIVE: &str = "blender/nexora_fbx_convert.py";

/// A semantic id for the derivation. Bumping it declares that bytes produced by an
/// earlier version are no longer representative of this converter.
const FBX_CONVERTER_ID: &str = "blender-fbx/embedded-textures/1";

/// The side-record's own schema, carried in its first line. A receipt whose magic
/// is not exactly this is unreadable, never "close enough".
const FBX_RECEIPT_MAGIC: &str = "nexora-fbx-derivation/1";

/// Which writer produced the text, so a later schema change is diagnosable.
const FBX_RECEIPT_WRITER: &str = "nexora-fbx-publication/1";

/// The converter identities this build can read.
///
/// One entry, because there is one converter: [`FBX_CONVERTER_ID`]. This is the support
/// contract, not a history of what was written — a receipt naming a converter whose
/// bytes this build has no semantics for is not provenance, however well formed the rest
/// of it is. Adding an entry is therefore a deliberate act, never a default.
const FBX_SUPPORTED_CONVERTERS: [&str; 1] = [FBX_CONVERTER_ID];

/// The writers whose bodies this build can read: the one schema
/// [`FbxDerivationReceipt::parse`] understands. The first line's magic is required
/// separately (`FBX_RECEIPT_MAGIC`); this names the writer that produced the body.
const FBX_SUPPORTED_WRITERS: [&str; 1] = [FBX_RECEIPT_WRITER];

/// What the approval gate verified, handed to the publication so the derivation
/// receipt can record it.
///
/// `master_checksum` is the row's authoritative `assets.checksum`. Every producer writes
/// it as `{:x}` of a SHA-256 over exactly the bytes stored at `managed_master_path`, which
/// is the same algorithm and encoding as the conversion contract's `source_digest`; the
/// receipt is recorded only when the two agree.
///
/// Every field is a value the deploy gate already read, or a digest it already had
/// confirmed. Nothing here is reconstructed, and nothing here grants anything: the
/// receipt records *which* decision was current when the bytes were derived, while
/// `valid_asset_approvals` remains the only thing that decides whether a decision is
/// still valid.
#[derive(Clone, Debug)]
pub(crate) struct FbxEvidence {
    /// The managed master path exactly as the deploy gate's asset row records it.
    /// The receipt may only describe **this** file, proven by physical identity, so a
    /// caller cannot point the recording at a different source.
    pub master_path: PathBuf,
    /// The authoritative digest the same asset row records for that master
    /// (`assets.checksum`, sha256 hex). `None`, malformed or unsupported values refuse
    /// the receipt instead of skipping the comparison.
    pub master_checksum: Option<String>,
    pub asset_id: String,
    pub job_id: String,
    pub report_path: PathBuf,
    /// The manifest's declared report digest, which `run_manifest_problem` proved
    /// against the report bytes on disk. `None` when it could not be established.
    pub report_sha256: Option<String>,
    pub manifest_path: PathBuf,
    pub manifest_sha256: Option<String>,
    pub approval_stage: String,
    pub approval_actor: String,
    pub approval_consent: Option<String>,
    pub approval_decided_at_ms: Option<i64>,
}

/// The receipt that belongs to one published twin.
pub(crate) fn fbx_receipt_path(twin: &Path) -> PathBuf {
    let name = twin
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    twin.with_file_name(format!("{name}{FBX_RECEIPT_SUFFIX}"))
}

const FBX_RECEIPT_SUFFIX: &str = ".derivation";

/// `sha256` of the canonical invocation template. Deterministic for a build, and
/// independent of every path on the machine.
pub(crate) fn fbx_invocation_digest() -> String {
    format!("{:x}", sha2::Sha256::digest(FBX_INVOCATION_TEMPLATE.as_bytes()))
}

/// `sha256` of the FBX script's bytes, or `None` when it cannot be read.
///
/// Taken **before** the derivation, from the same resolution the derivation uses, so
/// the digest describes the script that actually ran.
pub(crate) fn fbx_script_digest() -> Option<String> {
    let path = resolve_fbx_script_path(Path::new(""))?;
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{:x}", sha2::Sha256::digest(&bytes)))
}

/// Turns a verified publication into receipt text.
///
/// Prove that the bytes this publication converted are the managed master the asset
/// record describes, and that the record's authoritative checksum is their sha256.
///
/// `assets.checksum` carries the same algorithm and encoding as the receipt's
/// `source_digest`: every writer stores `format!("{:x}", Sha256::digest(bytes))` over
/// exactly the bytes placed at `managed_master_path`, and the conversion contract stores
/// `sha256_of` of the source it converted (re-checked after the conversion). The two are
/// therefore like-for-like, and this comparison is what makes the receipt's
/// `source_digest` authoritative instead of merely self-consistent.
///
/// Every path here refuses rather than repairs: no rewrite of the record, no
/// substitution of another digest, no silent skip.
fn verify_master_binding(
    evidence: &FbxEvidence,
    project_root: &Path,
    published: &crate::conversion_contract::PublishedConversion,
) -> Result<(), String> {
    let expected =
        crate::conversion_contract::resolve_file_inside(&evidence.master_path, project_root)
            .ok_or_else(|| {
                format!(
                    "the asset record's managed master {} is not a readable file inside this project, \
                     so no derivation receipt may describe it",
                    evidence.master_path.display()
                )
            })?;
    // Identity, not spelling: the same file reached through another path is the same
    // master; a different file that happens to share the name is not.
    let (Some(expected_id), Some(source_id)) = (
        crate::publication_gate::file_identity(&expected),
        crate::publication_gate::file_identity(&published.source),
    ) else {
        return Err(format!(
            "the managed master {} or the converted source {} could not be identified, so no \
             receipt can bind them",
            expected.display(),
            published.source.display()
        ));
    };
    if expected_id != source_id {
        return Err(format!(
            "the converted source {} is not the managed master the asset record names ({}), so no \
             derivation receipt may describe it",
            published.source.display(),
            expected.display()
        ));
    }
    let Some(recorded) = evidence.master_checksum.as_deref().map(str::trim) else {
        return Err(format!(
            "the asset record carries no checksum for {}, so the master's bytes cannot be bound \
             to the receipt",
            expected.display()
        ));
    };
    if !is_sha256_hex(recorded) {
        return Err(format!(
            "the asset record's checksum {recorded:?} for {} is not a sha256 digest, so it cannot \
             be compared with the master's bytes",
            expected.display()
        ));
    }
    if recorded.to_ascii_lowercase() != published.source_digest.to_ascii_lowercase() {
        return Err(format!(
            "the master {} hashes to {} but the asset record's checksum is {}; no receipt is \
             recorded for bytes that do not match it",
            expected.display(),
            published.source_digest,
            recorded
        ));
    }
    Ok(())
}

/// A sha256 in hex: 64 digits, either case. The project writes lower case (`{:x}`);
/// upper case is the same digest and is normalised, never rejected for its spelling.
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A pure encoder: it is given the publication and the gate's evidence, and returns
/// content plus the path it belongs at. It cannot write, move, approve or recover.
struct FbxReceiptEncoder<'a> {
    project_root: &'a Path,
    evidence: &'a FbxEvidence,
    script_sha256: Option<String>,
}

impl crate::conversion_contract::PublicationEvidence for FbxReceiptEncoder<'_> {
    fn encode(
        &self,
        published: &crate::conversion_contract::PublishedConversion,
    ) -> Result<(PathBuf, String), String> {
        // No receipt for bytes the asset record does not bind. A refusal here is an
        // evidence outcome, never a publication failure.
        verify_master_binding(self.evidence, self.project_root, published)?;
        Ok((
            fbx_receipt_path(&published.destination),
            render_fbx_receipt(self.evidence, self.script_sha256.as_deref(), published),
        ))
    }
}

fn receipt_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

fn render_fbx_receipt(
    evidence: &FbxEvidence,
    script_sha256: Option<&str>,
    published: &crate::conversion_contract::PublishedConversion,
) -> String {
    let record = match published.record() {
        crate::conversion_contract::PublicationRecord::Finalised => "finalised",
        crate::conversion_contract::PublicationRecord::Unconfirmed => "unconfirmed",
    };
    // Written in one fixed order, one key per line. `record` mirrors the journal
    // outcome exactly: an unconfirmed publication can never be recorded as
    // finalised here, and nothing later may rewrite it in place.
    format!(
        "{FBX_RECEIPT_MAGIC}\n\
         source={}\n\
         source_digest={}\n\
         artifact={}\n\
         artifact_digest={}\n\
         artifact_bytes={}\n\
         converter={FBX_CONVERTER_ID}\n\
         script={FBX_SCRIPT_RELATIVE}\n\
         script_sha256={}\n\
         invocation={}\n\
         blender_version={}\n\
         asset={}\n\
         job={}\n\
         report={}\n\
         report_sha256={}\n\
         manifest={}\n\
         manifest_sha256={}\n\
         approval_stage={}\n\
         approval_actor={}\n\
         approval_consent={}\n\
         approval_decided_at_ms={}\n\
         published_at_ms={}\n\
         transaction={}\n\
         record={record}\n\
         writer={FBX_RECEIPT_WRITER}\n",
        published.source.display(),
        published.source_digest,
        published.destination.display(),
        published.digest,
        published.bytes,
        script_sha256.unwrap_or("absent"),
        fbx_invocation_digest(),
        // Audit only. Probing the version launches the engine, and the published
        // bytes are the approved bytes whatever binary produced them.
        "unknown",
        evidence.asset_id,
        evidence.job_id,
        evidence.report_path.display(),
        evidence.report_sha256.as_deref().unwrap_or("absent"),
        evidence.manifest_path.display(),
        evidence.manifest_sha256.as_deref().unwrap_or("absent"),
        evidence.approval_stage,
        evidence.approval_actor,
        evidence.approval_consent.as_deref().unwrap_or("none"),
        evidence.approval_decided_at_ms.map_or_else(|| "none".to_string(), |at| at.to_string()),
        receipt_now_ms(),
        if published.transaction.is_empty() { "none" } else { published.transaction.as_str() },
    )
}

/// How a publication's journal ended, as recorded in a receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiptRecord {
    Finalised,
    Unconfirmed,
}

/// The longest path the extended-length namespace can name, which is the form
/// `fs::canonicalize` returns and therefore the form a receipt records.
const MAX_RECEIPT_PATH_CHARS: usize = 32_767;

/// The most text a receipt this writer produces can hold: four path fields at the
/// platform maximum, plus the digests, keys and numbers. Anything larger is not a
/// receipt this writer made, and is not read into memory to find out.
const MAX_RECEIPT_TEXT_BYTES: u64 = 4 * (MAX_RECEIPT_PATH_CHARS as u64) + 4 * 1024;

/// Read at most [`MAX_RECEIPT_TEXT_BYTES`] of a receipt.
///
/// The receipt is untrusted input, so its size is bounded before it is read and again
/// while it is read: a file that grows between the two is refused rather than followed.
fn receipt_text(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_RECEIPT_TEXT_BYTES {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_RECEIPT_TEXT_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_RECEIPT_TEXT_BYTES {
        return None;
    }
    Some(text)
}

/// Resolve one path field from inside a receipt.
///
/// Checked as a *string* first — bounded, absolute, free of control characters — and
/// then resolved by the conversion contract, so the path rules are the ones the
/// publication already uses (`resolve_file_inside`: inside the trusted root, no
/// link or junction on the way, a regular file). One identity scheme, not a second.
fn resolve_receipt_path(raw: &str, project_root: &Path) -> Option<PathBuf> {
    if raw.is_empty() || raw.chars().count() > MAX_RECEIPT_PATH_CHARS {
        return None;
    }
    if raw.chars().any(char::is_control) {
        return None;
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return None;
    }
    crate::conversion_contract::resolve_file_inside(path, project_root)
}

/// A file inside the master size contract: non-empty, and no larger than import
/// itself allows for a model master (`model3d_validation::MAX_MODEL_BYTES`, 256 MiB),
/// so a file above that bound is not a master this project could have produced.
fn within_master_contract(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| {
            metadata.is_file()
                && metadata.len() > 0
                && metadata.len() <= crate::model3d_validation::MAX_MODEL_BYTES
        })
        .unwrap_or(false)
}

const RECEIPT_KEYS: [&str; 24] = [
    "source",
    "source_digest",
    "artifact",
    "artifact_digest",
    "artifact_bytes",
    "converter",
    "script",
    "script_sha256",
    "invocation",
    "blender_version",
    "asset",
    "job",
    "report",
    "report_sha256",
    "manifest",
    "manifest_sha256",
    "approval_stage",
    "approval_actor",
    "approval_consent",
    "approval_decided_at_ms",
    "published_at_ms",
    "transaction",
    "record",
    "writer",
];

/// A parsed derivation receipt.
///
/// There is deliberately **no** reuse consumer of this type yet: no predicate and no
/// fast path reads it. It exists so the format can be written and read strictly, and
/// so corrupt, contradictory or stale evidence is proven to fail closed before
/// anything is built on it. [`Self::read`] binds every byte-level claim to the files
/// on disk, so a receipt left over from an earlier publication can never be returned
/// as evidence for the current one — and it takes the project root and the expected
/// managed master from its caller, because the file itself is untrusted input and
/// must not be able to choose which file gets read.
///
/// Its identity fields are protocol text, not free form: [`Self::parse`] accepts only the
/// converter, script, invocation hash and writer this build itself writes, so a receipt
/// claiming another derivation is unreadable rather than "close enough".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FbxDerivationReceipt {
    pub source: String,
    pub source_digest: String,
    pub artifact: String,
    pub artifact_digest: String,
    pub artifact_bytes: u64,
    pub converter: String,
    pub script: String,
    pub script_sha256: Option<String>,
    pub invocation: String,
    pub blender_version: String,
    pub asset: String,
    pub job: String,
    pub report: String,
    pub report_sha256: Option<String>,
    pub manifest: String,
    pub manifest_sha256: Option<String>,
    pub approval_stage: String,
    pub approval_actor: String,
    pub approval_consent: Option<String>,
    pub approval_decided_at_ms: Option<i64>,
    pub published_at_ms: i64,
    pub transaction: String,
    pub record: ReceiptRecord,
    pub writer: String,
}

fn is_lower_hex(value: &str, width: usize) -> bool {
    value.len() == width && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// A sha256 digest in hex, normalised to the lower case this project writes (`{:x}`).
///
/// Exactly 64 hex digits, either case: upper case is the same digest spelled louder, so
/// it is normalised — never treated as different bytes, and never refused for its
/// spelling. Anything else is not a digest and is refused rather than repaired: a
/// `sha256:` prefix, padding, a truncated or extended value, non-hex digits.
fn normalise_sha256_hex(value: &str) -> Option<String> {
    is_sha256_hex(value).then(|| value.to_ascii_lowercase())
}

impl FbxDerivationReceipt {
    /// Strict parse: the exact magic, exactly the known keys once each, a value shape
    /// for every one of them, and the derivation identity exactly as this build writes
    /// it. Anything else is `None`, and unreadable evidence is never acted on.
    ///
    /// The identity rules (M5) are the ones the encoder's constants define, not whatever
    /// a file happens to contain:
    ///
    /// * `converter` must be one of [`FBX_SUPPORTED_CONVERTERS`];
    /// * `script` must be the bundle-relative script the template names;
    /// * `invocation` must equal [`fbx_invocation_digest`], so a caller-supplied sha256 is
    ///   never accepted as invocation provenance, however well formed it is;
    /// * `writer` must be one of [`FBX_SUPPORTED_WRITERS`];
    /// * every sha256 field is exactly 64 hex digits and is normalised to lower case.
    ///
    /// The first two and the writer are compared byte for byte — no trimming, no case
    /// folding — because they are identifiers rather than digests, so `.../1 ` is a
    /// different token from `.../1`, and neither an unknown nor an empty one is provenance.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != FBX_RECEIPT_MAGIC {
            return None;
        }
        let mut values: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            if !RECEIPT_KEYS.contains(&key) {
                return None;
            }
            if values.insert(key, value).is_some() {
                return None;
            }
        }
        let get = |key: &str| values.get(key).copied();
        let text_of = |key: &str| -> Option<String> {
            let value = get(key)?;
            if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            }
        };
        let digest_of = |key: &str| -> Option<Option<String>> {
            match get(key)? {
                "absent" => Some(None),
                value => Some(Some(normalise_sha256_hex(value)?)),
            }
        };
        let number_of = |key: &str| -> Option<i64> { get(key)?.parse::<i64>().ok() };

        let transaction = match get("transaction")? {
            "none" => None,
            value if is_lower_hex(value, 32) => Some(value.to_string()),
            _ => return None,
        };
        let record = match get("record")? {
            "finalised" => ReceiptRecord::Finalised,
            "unconfirmed" => ReceiptRecord::Unconfirmed,
            _ => return None,
        };
        let receipt = Self {
            source: text_of("source")?,
            source_digest: digest_of("source_digest")??,
            artifact: text_of("artifact")?,
            artifact_digest: digest_of("artifact_digest")??,
            artifact_bytes: get("artifact_bytes")?.parse::<u64>().ok()?,
            converter: text_of("converter")?,
            script: text_of("script")?,
            script_sha256: digest_of("script_sha256")?,
            invocation: digest_of("invocation")??,
            blender_version: text_of("blender_version")?,
            asset: text_of("asset")?,
            job: text_of("job")?,
            report: text_of("report")?,
            report_sha256: digest_of("report_sha256")?,
            manifest: text_of("manifest")?,
            manifest_sha256: digest_of("manifest_sha256")?,
            approval_stage: text_of("approval_stage")?,
            approval_actor: text_of("approval_actor")?,
            approval_consent: match get("approval_consent")? {
                "none" => None,
                value if !value.is_empty() => Some(value.to_string()),
                _ => return None,
            },
            // `none` is this format's existing "not recorded" token (as for
            // `approval_consent`): a decision that carries no instant is absent, not
            // zero and not another column's time. A numbered value still parses, so
            // receipts written before this field could be absent stay readable.
            approval_decided_at_ms: match get("approval_decided_at_ms")? {
                "none" => None,
                value => Some(value.parse::<i64>().ok()?),
            },
            published_at_ms: number_of("published_at_ms")?,
            transaction: transaction.unwrap_or_else(|| "none".to_string()),
            record,
            writer: text_of("writer")?,
        };
        // Identity is protocol text, not free form. A receipt is provenance for this
        // build only if every identity field is one this build's encoder writes, so a
        // converter, script, invocation or writer this build cannot interpret makes the
        // whole receipt unreadable instead of partially trusted.
        if !FBX_SUPPORTED_CONVERTERS.contains(&receipt.converter.as_str()) {
            return None;
        }
        if receipt.script != FBX_SCRIPT_RELATIVE {
            return None;
        }
        if receipt.invocation != fbx_invocation_digest() {
            return None;
        }
        if !FBX_SUPPORTED_WRITERS.contains(&receipt.writer.as_str()) {
            return None;
        }
        if receipt.source == receipt.artifact {
            return None;
        }
        Some(receipt)
    }

    /// Read a receipt and require that it still describes the artifact beside it **and**
    /// the managed master the caller says it was derived from.
    ///
    /// A receipt is untrusted input: it is a file in the project that anything can
    /// edit. Two of its fields are paths, and neither is followed on its own authority.
    ///
    /// *Trusted context* comes from the caller — the project root and the master the
    /// current asset is managed at (the row's `managed_master_path`), never from the
    /// receipt. The receipt's `source` must resolve to **that** file, by physical
    /// identity, so a receipt cannot choose which file gets hashed: another asset, a
    /// second copy with the same bytes, a folder outside the root, a device, a link —
    /// none of them become evidence for this twin by being named in a text file.
    ///
    /// *Bounds* are applied before anything is read: the receipt text itself, the path
    /// fields (bounded, absolute, no control characters), and both the expected master
    /// and the named source (regular files inside the trusted root, non-empty, within
    /// the master size contract `model3d_validation::MAX_MODEL_BYTES` — what import
    /// itself refuses above).
    ///
    /// Every byte-level claim is then re-checked against the filesystem, and anything
    /// that does not still hold is `None` — never returned as current evidence:
    ///
    /// * the artifact beside the receipt exists, is a regular file, and holds exactly
    ///   `artifact_bytes` and `artifact_digest`;
    /// * the receipt names **that** file, compared by physical identity rather than
    ///   spelling, so a moved receipt (which names its old folder) is unreadable while
    ///   the same file reached through another path is still readable;
    /// * the source resolves inside the project root to exactly the expected managed
    ///   master, and that master still holds exactly `source_digest`, so a twin derived
    ///   from an older master is not current evidence for the newer one.
    ///
    /// Nothing here writes, repairs or invalidates anything: unreadable evidence is
    /// reported as absent and nothing on disk is touched. The read is a sequence of
    /// point-in-time observations, so it cannot promise the files stay unchanged after
    /// it returns.
    pub(crate) fn read(path: &Path, project_root: &Path, expected_source: &Path) -> Option<Self> {
        // The trusted side first, so a caller's own mistake fails before an untrusted
        // byte is read.
        let expected =
            crate::conversion_contract::resolve_file_inside(expected_source, project_root)?;
        if !within_master_contract(&expected) {
            return None;
        }
        let text = receipt_text(path)?;
        let receipt = Self::parse(&text)?;
        let name = path.file_name()?.to_str()?;
        let artifact_name = name.strip_suffix(FBX_RECEIPT_SUFFIX)?;
        let beside = path.with_file_name(artifact_name);

        let metadata = std::fs::metadata(&beside).ok()?;
        if !metadata.is_file() || metadata.len() != receipt.artifact_bytes {
            return None;
        }
        if crate::engine_delivery::sha256_of(&beside)? != receipt.artifact_digest {
            return None;
        }
        // Spelling is not identity: the same file can be reached by more than one
        // path, and a receipt moved elsewhere still names the folder it was written in.
        let artifact = resolve_receipt_path(&receipt.artifact, project_root)?;
        if crate::publication_gate::file_identity(&beside)?
            != crate::publication_gate::file_identity(&artifact)?
        {
            return None;
        }
        // The source is bound to the master the caller named, never to whatever path
        // the receipt happens to carry.
        let source = resolve_receipt_path(&receipt.source, project_root)?;
        if !within_master_contract(&source) {
            return None;
        }
        if crate::publication_gate::file_identity(&expected)?
            != crate::publication_gate::file_identity(&source)?
        {
            return None;
        }
        if crate::engine_delivery::sha256_of(&source)? != receipt.source_digest {
            return None;
        }
        Some(receipt)
    }
}

/// The same recording publication, also reporting what happened to its side-record, so
/// the deploy path can name *why* a published twin has no receipt (a checksum that does
/// not bind the record, a receipt that could not be written) instead of inferring it
/// from a missing file.
pub(crate) fn publish_fbx_twin_recording_reporting(
    project_root: &Path,
    master: &Path,
    evidence: Option<&FbxEvidence>,
) -> (FbxTwin, crate::conversion_contract::EvidenceOutcome) {
    publish_fbx_twin_recording_with_outcome(
        project_root,
        master,
        &crate::conversion_contract::BlenderFbxConverter {
            derivation: crate::conversion_contract::BlenderFbxDerivation,
        },
        &crate::conversion_contract::RealFs,
        evidence,
    )
}

/// Publish the twin **and** record what produced it.
///
/// `evidence` is the gate's already-verified provenance. Recording it is a side
/// effect of a successful publication: if the receipt cannot be written the twin is
/// still published, and the delivery still reports a published twin.
pub(crate) fn publish_fbx_twin_recording(
    project_root: &Path,
    master: &Path,
    evidence: Option<&FbxEvidence>,
) -> FbxTwin {
    publish_fbx_twin_recording_with(
        project_root,
        master,
        &crate::conversion_contract::BlenderFbxConverter {
            derivation: crate::conversion_contract::BlenderFbxDerivation,
        },
        &crate::conversion_contract::RealFs,
        evidence,
    )
}

/// The same recording publication with injected collaborators, so both the evidence
/// path and every failure of it are provable without starting Blender.
pub(crate) fn publish_fbx_twin_recording_with(
    project_root: &Path,
    master: &Path,
    converter: &dyn crate::conversion_contract::Converter,
    fs_ops: &dyn crate::conversion_contract::FsOps,
    evidence: Option<&FbxEvidence>,
) -> FbxTwin {
    publish_fbx_twin_recording_with_outcome(project_root, master, converter, fs_ops, evidence).0
}

/// The injected-collaborator recording publication, carrying what happened to its
/// side-record so a caller can say *why* no receipt describes a published twin.
pub(crate) fn publish_fbx_twin_recording_with_outcome(
    project_root: &Path,
    master: &Path,
    converter: &dyn crate::conversion_contract::Converter,
    fs_ops: &dyn crate::conversion_contract::FsOps,
    evidence: Option<&FbxEvidence>,
) -> (FbxTwin, crate::conversion_contract::EvidenceOutcome) {
    let spec = crate::conversion_contract::ConversionSpec {
        root: project_root.to_path_buf(),
        source: master.to_path_buf(),
        destination: fbx_twin_path(master),
        replace: crate::conversion_contract::ReplacePolicy::ReplaceDerived,
    };
    // Resolved before the derivation runs, so the digest describes the script the
    // derivation actually used.
    let encoder = evidence.map(|evidence| FbxReceiptEncoder {
        evidence,
        project_root,
        script_sha256: fbx_script_digest(),
    });
    // Where a previous publication of this twin left its receipt. It is handed to the
    // contract rather than removed here: the contract disposes of it **inside the
    // destination claim**, after this publication is published, verified and
    // journalled, and after the receipt attempt — so a later publication cannot record
    // a fresh receipt in the window and then have it deleted by this one.
    let superseded = fbx_receipt_path(&spec.destination);
    let encoder = encoder
        .as_ref()
        .map(|encoder| encoder as &dyn crate::conversion_contract::PublicationEvidence);
    match crate::conversion_contract::convert_and_publish_recording_with(
        &spec,
        converter,
        fs_ops,
        encoder,
        Some(superseded.as_path()),
    ) {
        Ok(published) if published.verified => (
            FbxTwin::Published(published.record()),
            published.evidence,
        ),
        // Published, but what is at the destination is not the artifact that was
        // staged. The bytes stay where the contract published them — a verification
        // failure never rolls back — and no receipt was recorded for them, so nothing
        // here may vouch for the twin.
        Ok(published) => (
            FbxTwin::NotPublished(FBX_TWIN_UNVERIFIED.to_string()),
            published.evidence,
        ),
        // Nothing was published, so nothing was recorded: the refusal is the whole
        // outcome and no evidence was ever requested of the filesystem.
        Err(refusal) => (
            FbxTwin::NotPublished(refusal.code.to_string()),
            crate::conversion_contract::EvidenceOutcome::NotApplicable,
        ),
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

/// The one query the deploy gate resolves an asset through.
///
/// The approval columns come from `valid_asset_approvals` — the single definition of
/// an approval that may open a gate — so the derivation receipt records the decision
/// the schema considers live, never a second interpretation of it.
///
/// The decision instant is `asset_approvals.decision_at_ms`, the column every
/// approval transition writes with the moment of that decision. It is read by
/// joining the row this same view admitted to its own table (one row per asset),
/// so the stamp belongs to the decision that opened the gate; `updated_at_ms` is
/// only a generic row-update time and is never used as a decision time.
const DEPLOY_ASSET_QUERY: &str = "SELECT managed_master_path, checksum, original_filename, media_kind, processing_status, (SELECT status FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')), (SELECT approved_job_id FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')), (SELECT approval_stage FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')), (SELECT actor_type FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')), (SELECT consent_id FROM valid_asset_approvals WHERE asset_id=assets.asset_id AND approval_stage IN ('model3d_final','texture_output')), (SELECT ap.decision_at_ms FROM valid_asset_approvals v JOIN asset_approvals ap ON ap.asset_id=v.asset_id WHERE v.asset_id=assets.asset_id AND v.approval_stage IN ('model3d_final','texture_output')) FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'";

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
        approval_stage,
        approval_actor,
        approval_consent,
        approval_decided_at_ms,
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
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
        );
        let row: DeployAssetRow = db
            .query_row(
                DEPLOY_ASSET_QUERY,
                rusqlite::params![asset_id, project.manifest.project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?)),
            )
            .map_err(|e| format!("asset not found or not ready: {e}"))?;

        let master = row.0.map(PathBuf::from).unwrap_or_else(|| {
            let ext = if row.3 == "model3d" { "glb" } else { "png" };
            project
                .root
                .join("assets/masters")
                .join(format!("{asset_id}.{ext}"))
        });
        (
            master, row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8, row.9, row.10,
        )
    };

    if media_kind == "model3d"
        && (processing_status.as_deref() != Some("approved")
            || approval_status.as_deref() != Some("approved"))
    {
        return Err("3D asset must pass the final approval gate before engine deployment".into());
    }

    // What the gate verifies, so the twin's derivation receipt can record it. Filled
    // only after every gate has passed; `None` means no receipt is written, which is
    // the fail-closed outcome for an asset whose provenance is incomplete.
    let mut fbx_evidence: Option<FbxEvidence> = None;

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
            // The receipt records what this gate verified, not a re-derivation of
            // it. `run_manifest_problem` has just proved the report bytes hash to
            // the manifest's declared digest, so that declared value is recorded
            // rather than a second measurement that a rewrite could desynchronise.
            let manifest_path = dir.join("run_manifest.json");
            let manifest_bytes = std::fs::read(&manifest_path).ok();
            let manifest_sha256 = manifest_bytes
                .as_ref()
                .map(|bytes| format!("{:x}", sha2::Sha256::digest(bytes)));
            let report_sha256 = manifest_bytes
                .as_ref()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
                .and_then(|manifest| {
                    manifest["report"]["sha256"]
                        .as_str()
                        .map(str::to_string)
                });
            fbx_evidence = Some(FbxEvidence {
                asset_id: asset_id.to_string(),
                job_id: approved_job_id.clone().unwrap_or_default(),
                report_path: report_path.clone(),
                report_sha256,
                manifest_path,
                manifest_sha256,
                approval_stage: approval_stage
                    .clone()
                    .unwrap_or_else(|| "model3d_final".to_string()),
                approval_actor: approval_actor
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                approval_consent: approval_consent.clone(),
                approval_decided_at_ms,
                master_path: master_path.clone(),
                master_checksum: Some(checksum.clone()),
            });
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
    let mut fbx_twin: Option<FbxTwin> = None;
    if media_kind == "model3d" {
        // The twin is published through the shared contract at exactly the path the
        // legacy derivation used, so every reader of `<master>.fbx` is unaffected.
        // A refusal is reported, never replaced by a legacy conversion.
        let (twin, evidence_outcome) =
            publish_fbx_twin_recording_reporting(&project.root, &master_path, fbx_evidence.as_ref());
        if let Some(reason) = evidence_outcome.detail() {
            // The twin stands; only its receipt is missing, and this says why.
            eprintln!("[deploy] FBX derivation receipt not recorded: {reason}");
        }
        if let FbxTwin::Published(_) = &twin {
            {
                let fbx_source = fbx_twin_path(&master_path);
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
        } else if let FbxTwin::NotPublished(code) = &twin {
            eprintln!(
                "[deploy] FBX twin not published ({code}); continuing with GLB only"
            );
        }
        fbx_twin = Some(twin);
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
        fbx_twin,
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

    // --- derivation receipt tests -------------------------------------------

    use crate::conversion_contract::{EvidenceOutcome, PublishedConversion};

    const GOLDEN_INVOCATION: &str =
        "d45992f4f890a79a155710d1b156eed3382a946ce4433b4a93ef7dd8f9c16228";

    fn published(at: &Path, record_finalised: bool) -> PublishedConversion {
        PublishedConversion {
            destination: at.to_path_buf(),
            source: at.with_file_name("master.glb"),
            source_digest: "1".repeat(64),
            backup: None,
            bytes: 12,
            digest: "2".repeat(64),
            record_finalised,
            verified: true,
            transaction: "3".repeat(32),
            evidence: EvidenceOutcome::NotApplicable,
        }
    }

    /// The same provenance, bound to the master this test actually publishes: the
    /// record's checksum is the file's own sha256, so the receipt may be recorded.
    fn evidence_for(master: &Path) -> FbxEvidence {
        let mut evidence = evidence();
        evidence.master_path = master.to_path_buf();
        evidence.master_checksum = crate::engine_delivery::sha256_of(master);
        evidence
    }

    fn evidence() -> FbxEvidence {
        FbxEvidence {
            asset_id: "asset-1".into(),
            job_id: "job-7".into(),
            report_path: PathBuf::from(
                "C:/p/.nexora/jobs/job-7/model3d_processing/processing_report.json",
            ),
            report_sha256: Some("4".repeat(64)),
            manifest_path: PathBuf::from(
                "C:/p/.nexora/jobs/job-7/model3d_processing/run_manifest.json",
            ),
            manifest_sha256: Some("5".repeat(64)),
            approval_stage: "model3d_final".into(),
            approval_actor: "user".into(),
            approval_consent: Some("consent-9".into()),
            approval_decided_at_ms: Some(1_700_000_000_000),
            // Rendering only: these are the binding fields M4 verifies, and this
            // fixture is never used to record a receipt.
            master_path: PathBuf::from("C:/p/assets/masters/asset-1.glb"),
            master_checksum: Some("1".repeat(64)),
        }
    }

    #[test]
    fn the_derivation_identity_is_pinned() {
        assert_eq!(fbx_invocation_digest(), GOLDEN_INVOCATION);
        assert_eq!(
            fbx_invocation_digest(),
            format!("{:x}", sha2::Sha256::digest(FBX_INVOCATION_TEMPLATE.as_bytes()))
        );
    }

    #[test]
    fn the_invocation_template_keeps_placeholders_and_no_machine_paths() {
        assert!(FBX_INVOCATION_TEMPLATE.contains("{source}"));
        assert!(FBX_INVOCATION_TEMPLATE.contains("{output}"));
        assert!(FBX_INVOCATION_TEMPLATE.contains(FBX_SCRIPT_RELATIVE));
        assert!(!FBX_INVOCATION_TEMPLATE.contains(":/"));
        assert!(!FBX_INVOCATION_TEMPLATE.contains('\\'));
        assert!(!FBX_INVOCATION_TEMPLATE.contains("conversion-"));
    }

    #[test]
    fn the_receipt_records_the_gate_provenance_and_pins_the_invocation() {
        let at = PathBuf::from("C:/p/assets/masters/asset-1.fbx");
        let script = "6".repeat(64);
        let text = render_fbx_receipt(&evidence(), Some(script.as_str()), &published(&at, true));
        let receipt = FbxDerivationReceipt::parse(&text).expect("a written receipt parses");

        assert_eq!(receipt.source_digest, "1".repeat(64));
        assert_eq!(receipt.artifact_digest, "2".repeat(64));
        assert_eq!(receipt.converter, FBX_CONVERTER_ID);
        assert_eq!(receipt.script, FBX_SCRIPT_RELATIVE);
        assert_eq!(receipt.script_sha256.as_deref(), Some(script.as_str()));
        assert_eq!(receipt.invocation, GOLDEN_INVOCATION);
        assert_eq!(receipt.asset, "asset-1");
        assert_eq!(receipt.job, "job-7");
        assert_eq!(receipt.report_sha256, Some("4".repeat(64)));
        assert_eq!(receipt.manifest_sha256, Some("5".repeat(64)));
        assert_eq!(receipt.approval_stage, "model3d_final");
        assert_eq!(receipt.approval_actor, "user");
        assert_eq!(receipt.approval_consent.as_deref(), Some("consent-9"));
        assert_eq!(receipt.approval_decided_at_ms, Some(1_700_000_000_000));
        assert_eq!(receipt.transaction, "3".repeat(32));
        assert_eq!(receipt.record, ReceiptRecord::Finalised);
        assert_eq!(receipt.writer, FBX_RECEIPT_WRITER);
        assert_eq!(receipt.blender_version, "unknown");
    }

    #[test]
    fn the_invocation_digest_does_not_depend_on_the_source_or_output_path() {
        let first = render_fbx_receipt(&evidence(), None, &published(Path::new("C:/a/one.fbx"), true));
        let second = render_fbx_receipt(&evidence(), None, &published(Path::new("D:/b/two.fbx"), true));
        let a = FbxDerivationReceipt::parse(&first).unwrap();
        let b = FbxDerivationReceipt::parse(&second).unwrap();
        assert_eq!(a.invocation, b.invocation);
        assert_ne!(a.artifact, b.artifact);
    }

    #[test]
    fn an_unconfirmed_publication_is_recorded_as_unconfirmed() {
        let text = render_fbx_receipt(
            &evidence(),
            None,
            &published(Path::new("C:/a/one.fbx"), false),
        );
        let receipt = FbxDerivationReceipt::parse(&text).unwrap();
        assert_eq!(receipt.record, ReceiptRecord::Unconfirmed);
    }

    #[test]
    fn absent_evidence_is_recorded_as_absent_and_never_invented() {
        let mut evidence = evidence();
        evidence.report_sha256 = None;
        evidence.manifest_sha256 = None;
        evidence.approval_consent = None;
        let text = render_fbx_receipt(&evidence, None, &published(Path::new("C:/a/one.fbx"), true));

        assert!(text.contains("report_sha256=absent"));
        assert!(text.contains("manifest_sha256=absent"));
        assert!(text.contains("script_sha256=absent"));
        assert!(text.contains("approval_consent=none"));

        let receipt = FbxDerivationReceipt::parse(&text).unwrap();
        assert_eq!(receipt.report_sha256, None);
        assert_eq!(receipt.manifest_sha256, None);
        assert_eq!(receipt.script_sha256, None);
        assert_eq!(receipt.approval_consent, None);
    }

    #[test]
    fn corrupt_or_contradictory_receipts_are_unreadable() {
        let at = PathBuf::from("C:/p/assets/masters/asset-1.fbx");
        let good = render_fbx_receipt(&evidence(), None, &published(&at, true));
        assert!(FbxDerivationReceipt::parse(&good).is_some());

        let cases = [
            good.replace(FBX_RECEIPT_MAGIC, "nexora-fbx-derivation/2"),
            format!("{good}record=finalised\n"),
            format!("{good}unexpected=1\n"),
            good.replace(&"2".repeat(64), &"Z".repeat(64)),
            good.replace("record=finalised", "record=maybe"),
        ];
        for (index, case) in cases.iter().enumerate() {
            assert!(
                FbxDerivationReceipt::parse(case).is_none(),
                "case {index} must not parse"
            );
        }

        let mut missing_record = String::new();
        for line in good.lines() {
            if !line.starts_with("record=") {
                missing_record.push_str(line);
                missing_record.push('\n');
            }
        }
        assert!(
            FbxDerivationReceipt::parse(&missing_record).is_none(),
            "a receipt without its record is unreadable, never finalised by default"
        );
    }

    #[test]
    fn a_receipt_is_only_readable_beside_the_artifact_it_names() {
        let (directory, master) = receipt_sandbox();
        let twin_path = publish_recorded(directory.path(), &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        let text = std::fs::read_to_string(&own).expect("a receipt");

        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_some());
        // The same file reached through the un-canonicalised spelling of its folder.
        assert!(
            FbxDerivationReceipt::read(
                &fbx_receipt_path(&fbx_twin_path(&master)),
                directory.path(),
                &master
            )
            .is_some(),
            "identity, not the spelling of the path, decides which file a receipt describes"
        );

        // Copied beside another artifact that holds exactly the same bytes: the
        // receipt still names the file it was written for, so it is not evidence for
        // this one even though every byte claim happens to hold here as well.
        let other = twin_path.with_file_name("other.fbx");
        std::fs::copy(&twin_path, &other).unwrap();
        let transplanted = fbx_receipt_path(&other);
        std::fs::write(&transplanted, &text).unwrap();
        assert!(
            FbxDerivationReceipt::read(&transplanted, directory.path(), &master).is_none(),
            "a receipt moved beside another artifact is never believed"
        );

        std::fs::write(&own, text.replace(FBX_RECEIPT_MAGIC, "nope")).unwrap();
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_none());
    }

    // --- L4: the receipt's source is untrusted input ------------------------

    /// Rewrite the `source` field of a receipt on disk, exactly as anything with write
    /// access to the project could. Every other field, and the artifact beside it, is
    /// left as published.
    fn retarget_receipt_source(receipt_path: &Path, source: &Path) {
        let text = std::fs::read_to_string(receipt_path).expect("a receipt");
        let mut out = String::new();
        let mut replaced = false;
        for line in text.lines() {
            if line.starts_with("source=") {
                out.push_str(&format!("source={}\n", source.display()));
                replaced = true;
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        assert!(replaced, "the receipt has a source field");
        std::fs::write(receipt_path, out).expect("rewrite the receipt");
    }

    /// The master's exact bytes, in a directory the project root does not contain.
    fn outside_master(master: &Path) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let copy = directory.path().join("master.glb");
        std::fs::copy(master, &copy).unwrap();
        (directory, copy)
    }

    /// A valid receipt for `assets/masters/asset-1.glb` plus its path, ready to be
    /// retargeted.
    fn retargetable_receipt(label: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let (directory, master) = receipt_sandbox();
        let root = directory.path().to_path_buf();
        let twin_path = publish_recorded(&root, &master, &ReceiptConverter);
        let receipt_path = fbx_receipt_path(&twin_path);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_some(),
            "{label}: the fixture must start from a receipt that reads"
        );
        (directory, root, master, receipt_path)
    }

    #[test]
    fn a_source_outside_the_trusted_root_is_refused_even_with_the_right_bytes() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("outside-root");
        let (outside, copy) = outside_master(&master);
        assert_eq!(
            std::fs::read(&copy).unwrap(),
            std::fs::read(&master).unwrap(),
            "the copy is byte-identical, so only the boundary can refuse it"
        );

        retarget_receipt_source(&receipt_path, &copy);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a readable file with the right digest outside the root is not this project's master"
        );
        // The root is the caller's too: the same receipt read against a root that does
        // not contain the expected master is refused before anything is hashed.
        assert!(
            FbxDerivationReceipt::read(&receipt_path, outside.path(), &master).is_none(),
            "the expected master must be inside the root the caller named"
        );
    }

    #[test]
    fn a_source_that_traverses_out_of_the_root_is_refused() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("traversal");
        // A real file outside the project, reachable by `..` from the master's folder,
        // holding exactly the bytes the receipt names.
        let outside = root
            .parent()
            .unwrap()
            .join(format!("{}-outside", root.file_name().unwrap().to_string_lossy()));
        std::fs::create_dir_all(&outside).unwrap();
        let copy = outside.join("master.glb");
        std::fs::copy(&master, &copy).unwrap();
        let traversed = master
            .parent()
            .unwrap()
            .join("..") // assets
            .join("..") // the project root
            .join("..") // its parent
            .join(outside.file_name().unwrap())
            .join("master.glb");
        assert_eq!(std::fs::canonicalize(&traversed).unwrap(), std::fs::canonicalize(&copy).unwrap());

        retarget_receipt_source(&receipt_path, &traversed);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "`..` cannot walk the receipt's source out of the project"
        );

        // The same escape written with the other separator resolves to the same path.
        let forward = PathBuf::from(traversed.to_string_lossy().replace('\\', "/"));
        retarget_receipt_source(&receipt_path, &forward);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "alternate separators do not change where the path resolves"
        );
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_device_or_unc_source_is_refused() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("device-unc");

        retarget_receipt_source(&receipt_path, Path::new(r"\\.\C:\assets\masters\asset-1.glb"));
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a `\\\\.\\` device path is not a file this project manages, and is never opened"
        );

        retarget_receipt_source(
            &receipt_path,
            Path::new(r"\\nexora-l4-unc-does-not-exist\share\master.glb"),
        );
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a UNC path outside the project (or one whose identity cannot be established) is refused"
        );
    }

    #[test]
    fn a_source_reached_through_a_link_is_refused() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("link");
        let (_outside, copy) = outside_master(&master);
        let link = root.join("assets/masters/link.glb");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&copy, &link).is_ok();
        #[cfg(not(windows))]
        let created = std::os::unix::fs::symlink(&copy, &link).is_ok();
        if !created {
            // Creating a link needs a privilege this account may not have (Windows
            // Developer Mode or SeCreateSymbolicLinkPrivilege). The refusal itself is
            // the contract's own reparse rule, exercised by its own tests; report the
            // skip instead of pretending the case was covered here.
            eprintln!("skipped: this account cannot create a symbolic link");
            return;
        }

        retarget_receipt_source(&receipt_path, &link);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a link is not a managed master, even when it resolves to the right bytes"
        );
    }

    #[test]
    fn a_different_readable_master_inside_the_project_is_not_this_masters_evidence() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("wrong-master");
        let other = root.join("assets/masters/asset-2.glb");
        std::fs::copy(&master, &other).unwrap();

        retarget_receipt_source(&receipt_path, &other);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "identical bytes for another asset are still not the master this twin came from"
        );
    }

    #[test]
    fn a_non_regular_or_missing_source_is_refused() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("not-a-file");

        let folder = root.join("assets/masters/folder.glb");
        std::fs::create_dir_all(&folder).unwrap();
        retarget_receipt_source(&receipt_path, &folder);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a folder is not a source file"
        );

        retarget_receipt_source(&receipt_path, &root.join("assets/masters/absent.glb"));
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a source that is gone is not evidence"
        );
    }

    #[test]
    fn a_source_outside_the_master_size_contract_is_refused_before_it_is_hashed() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("oversized");
        let oversized = root.join("assets/masters/huge.glb");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(crate::model3d_validation::MAX_MODEL_BYTES + 1).unwrap();
        drop(file);

        retarget_receipt_source(&receipt_path, &oversized);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_none(),
            "a file import itself would refuse is not a managed master"
        );

        // The trusted context is held to the same contract, so a caller naming an
        // oversized master cannot talk the read into hashing it either.
        retarget_receipt_source(&receipt_path, &master);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &oversized).is_none(),
            "the expected master is bounded before any read"
        );
    }

    #[test]
    fn a_legitimate_alias_of_the_managed_master_still_reads() {
        let (_directory, root, master, receipt_path) = retargetable_receipt("alias");
        // A redundant `..` that stays inside the project: the same file, one identity.
        let alias = master
            .parent()
            .unwrap()
            .join("..")
            .join("masters")
            .join("asset-1.glb");
        retarget_receipt_source(&receipt_path, &alias);
        assert!(
            FbxDerivationReceipt::read(&receipt_path, &root, &master).is_some(),
            "a harmless alias of the managed master must keep reading"
        );

        #[cfg(windows)]
        {
            // Windows names this file case-insensitively, and accepts the other
            // separator: both spellings are the same managed master, not an escape.
            let upper = master.with_file_name("ASSET-1.GLB");
            retarget_receipt_source(&receipt_path, &upper);
            assert!(FbxDerivationReceipt::read(&receipt_path, &root, &master).is_some());

            let forward = PathBuf::from(master.to_string_lossy().replace('\\', "/"));
            retarget_receipt_source(&receipt_path, &forward);
            assert!(FbxDerivationReceipt::read(&receipt_path, &root, &master).is_some());
        }
    }

    struct ReceiptConverter;

    impl crate::conversion_contract::Converter for ReceiptConverter {
        fn convert(
            &self,
            input: &crate::conversion_contract::ConversionInput<'_>,
        ) -> Result<(), String> {
            std::fs::write(input.staging, b"fbx-bytes").map_err(|error| error.to_string())
        }
    }

    /// The production entry point, end to end, without Blender: the twin is
    /// published **and** a receipt that reads back names the same bytes.
    #[test]
    fn publishing_a_twin_records_its_derivation_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("assets/masters")).unwrap();
        let master = root.join("assets/masters/asset-1.glb");
        std::fs::write(&master, b"glb-bytes").unwrap();

        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &ReceiptConverter,
            &crate::conversion_contract::RealFs,
            Some(&evidence_for(&master)),
        );
        assert!(matches!(
            twin,
            FbxTwin::Published(crate::conversion_contract::PublicationRecord::Finalised)
        ));

        // The contract publishes at the canonical destination, so the receipt sits
        // beside that exact path — a temp directory can be reached by a short name.
        let twin_path = std::fs::canonicalize(fbx_twin_path(&master)).expect("published twin");
        let receipt_path = fbx_receipt_path(&twin_path);
        let receipt =
            FbxDerivationReceipt::read(&receipt_path, root, &master).expect("a readable receipt");

        assert_eq!(receipt.asset, "asset-1");
        assert_eq!(receipt.job, "job-7");
        assert_eq!(receipt.invocation, GOLDEN_INVOCATION);
        assert_eq!(receipt.record, ReceiptRecord::Finalised);
        assert_eq!(receipt.blender_version, "unknown");
        assert_eq!(
            receipt.artifact_digest,
            format!(
                "{:x}",
                sha2::Sha256::digest(std::fs::read(&twin_path).unwrap())
            ),
            "the receipt names the bytes that were actually published"
        );
        assert_eq!(
            receipt.source_digest,
            format!("{:x}", sha2::Sha256::digest(std::fs::read(&master).unwrap()))
        );
        assert_eq!(
            receipt.script_sha256.as_deref().map(str::len),
            Some(64),
            "the bundled script's bytes are hashed when it is present"
        );
    }

    // --- stale receipt protection (M2) --------------------------------------

    fn receipt_sandbox() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        std::fs::create_dir_all(root.join("assets/masters")).unwrap();
        let master = root.join("assets/masters/asset-1.glb");
        std::fs::write(&master, b"glb-bytes").unwrap();
        (directory, master)
    }

    /// Publish through the production entry point and return the canonical twin path.
    fn publish_recorded(
        root: &Path,
        master: &Path,
        converter: &dyn crate::conversion_contract::Converter,
    ) -> PathBuf {
        let twin = publish_fbx_twin_recording_with(
            root,
            master,
            converter,
            &crate::conversion_contract::RealFs,
            Some(&evidence_for(&master)),
        );
        assert!(
            matches!(twin, FbxTwin::Published(_)),
            "the twin publishes"
        );
        std::fs::canonicalize(fbx_twin_path(master)).expect("published twin")
    }

    struct BytesConverter(&'static [u8]);

    impl crate::conversion_contract::Converter for BytesConverter {
        fn convert(
            &self,
            input: &crate::conversion_contract::ConversionInput<'_>,
        ) -> Result<(), String> {
            std::fs::write(input.staging, self.0).map_err(|error| error.to_string())
        }
    }

    struct FailingConverter;

    impl crate::conversion_contract::Converter for FailingConverter {
        fn convert(
            &self,
            _input: &crate::conversion_contract::ConversionInput<'_>,
        ) -> Result<(), String> {
            Err("scripted derivation failure".into())
        }
    }

    /// Brings `FsOps`' methods into scope so the wrapper below can delegate to
    /// `RealFs` without repeating the trait path on every call.
    use crate::conversion_contract::FsOps as _;

    /// Real filesystem with only the receipt write refused, so a publication can
    /// succeed while its evidence cannot be recorded.
    struct EvidenceWriteFails;

    impl crate::conversion_contract::FsOps for EvidenceWriteFails {
        fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.reserve(candidate)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.rename(from, to)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.remove(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.is_dir(path)
        }
        fn exists(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.exists(path)
        }
        fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
            crate::conversion_contract::RealFs.read_state(path)
        }
        fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.write_state(path, value)
        }
        fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.publish_exclusive(source, link)
        }
        fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.relocate(from, to)
        }
        fn publish_evidence(&self, _final_path: &Path, _text: &str) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "scripted receipt write failure",
            ))
        }
    }

    #[test]
    fn a_receipt_names_the_bytes_that_are_published_now() {
        let (directory, master) = receipt_sandbox();
        let twin_path = publish_recorded(directory.path(), &master, &ReceiptConverter);
        let receipt = FbxDerivationReceipt::read(&fbx_receipt_path(&twin_path), directory.path(), &master)
            .expect("a receipt");

        assert_eq!(receipt.artifact_bytes, 9);
        assert_eq!(
            receipt.artifact_digest,
            format!("{:x}", sha2::Sha256::digest(b"fbx-bytes"))
        );
        assert_eq!(
            receipt.source_digest,
            format!("{:x}", sha2::Sha256::digest(b"glb-bytes"))
        );
    }

    #[test]
    fn a_receipt_is_stale_once_the_published_bytes_change() {
        let (directory, master) = receipt_sandbox();
        let twin_path = publish_recorded(directory.path(), &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_some());

        // Different length: the size check alone settles it.
        std::fs::write(&twin_path, b"different-fbx-bytes").unwrap();
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_none());

        // Exactly the recorded length, so only the digest can refuse it — a receipt
        // is never current just because the file is the size it remembers.
        std::fs::write(&twin_path, vec![b'x'; 9]).unwrap();
        assert!(
            FbxDerivationReceipt::read(&own, directory.path(), &master).is_none(),
            "the same size with different bytes is still stale evidence"
        );
    }

    #[test]
    fn a_receipt_is_stale_once_the_master_it_names_changes() {
        let (directory, master) = receipt_sandbox();
        let twin_path = publish_recorded(directory.path(), &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_some());

        std::fs::write(&master, b"changed-glb-bytes").unwrap();
        assert!(
            FbxDerivationReceipt::read(&own, directory.path(), &master).is_none(),
            "a twin derived from a master that has since changed is not current"
        );
    }

    #[test]
    fn missing_evidence_is_absent_never_current() {
        let (directory, master) = receipt_sandbox();
        // No receipt at all.
        let twin_path = publish_recorded(directory.path(), &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        std::fs::remove_file(&own).unwrap();
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_none());

        // A receipt whose artifact has gone.
        let twin_path = publish_recorded(directory.path(), &master, &BytesConverter(b"fbx-bytes-2"));
        let own = fbx_receipt_path(&twin_path);
        let text = std::fs::read_to_string(&own).unwrap();
        std::fs::remove_file(&twin_path).unwrap();
        std::fs::write(&own, text).unwrap();
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_none());
    }

    #[test]
    fn a_new_publication_replaces_the_receipt_with_one_about_the_new_bytes() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        let first = FbxDerivationReceipt::read(&own, directory.path(), &master).expect("the first receipt");

        let again = publish_recorded(root, &master, &BytesConverter(b"fbx-bytes-v2"));
        assert_eq!(again, twin_path, "the same twin is republished");
        let second = FbxDerivationReceipt::read(&own, directory.path(), &master).expect("the replacement receipt");
        assert_ne!(first.artifact_digest, second.artifact_digest);
        assert_eq!(
            second.artifact_digest,
            format!("{:x}", sha2::Sha256::digest(b"fbx-bytes-v2"))
        );
        assert_eq!(second.artifact_bytes, b"fbx-bytes-v2".len() as u64);
    }

    #[test]
    fn a_failed_receipt_write_does_not_leave_the_older_receipt_as_evidence() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        assert!(own.exists(), "the first publication recorded its evidence");

        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &BytesConverter(b"fbx-bytes-v2"),
            &EvidenceWriteFails,
            Some(&evidence_for(&master)),
        );
        assert!(
            matches!(twin, FbxTwin::Published(_)),
            "a receipt failure is never a publication failure"
        );
        assert_eq!(std::fs::read(&twin_path).unwrap(), b"fbx-bytes-v2");
        assert!(
            !own.exists(),
            "the receipt that described the previous bytes is gone, not left to be read as current"
        );
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_none());
    }

    #[test]
    fn a_publication_with_identical_bytes_still_drops_the_older_receipt() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        let before = std::fs::read_to_string(&own).unwrap();

        // The same converter produces the same bytes, so the old receipt would still
        // verify against the artifact — it was written for a different publication
        // (different transaction, job and time) and must not survive as its evidence.
        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &ReceiptConverter,
            &EvidenceWriteFails,
            Some(&evidence_for(&master)),
        );
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(std::fs::read(&twin_path).unwrap(), b"fbx-bytes");
        assert!(
            !own.exists(),
            "an older receipt is never kept beside a newer publication: {before:?}"
        );
    }

    #[test]
    fn a_skipped_receipt_does_not_leave_the_previous_one_behind() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        assert!(own.exists());

        // No approval evidence was available, so no receipt is written at all.
        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &BytesConverter(b"fbx-bytes-v2"),
            &crate::conversion_contract::RealFs,
            None,
        );
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert!(
            !own.exists(),
            "a skipped receipt must not expose the previous publication's evidence"
        );
    }

    #[test]
    fn a_failed_conversion_leaves_the_older_receipt_exactly_as_it_was() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let own = fbx_receipt_path(&twin_path);
        let before = std::fs::read(&own).unwrap();

        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &FailingConverter,
            &crate::conversion_contract::RealFs,
            Some(&evidence_for(&master)),
        );
        assert!(matches!(twin, FbxTwin::NotPublished(_)));
        assert_eq!(
            std::fs::read(&own).unwrap(),
            before,
            "a conversion that never published has nothing to invalidate"
        );
        assert_eq!(std::fs::read(&twin_path).unwrap(), b"fbx-bytes");
        assert!(FbxDerivationReceipt::read(&own, directory.path(), &master).is_some());
    }

    // --- in-claim invalidation: a later publication is out of reach (L1) ------

    use std::cell::RefCell;

    /// Real filesystem whose receipt write fails, and which probes the destination claim
    /// at the moment the superseded receipt is disposed of: a second publication of the
    /// same twin is attempted right there and must be refused, because the claim that
    /// authorises the publication also authorises the disposal.
    struct ProbeDuringDisposal {
        root: PathBuf,
        master: PathBuf,
        receipt_name: std::ffi::OsString,
        probe: RefCell<Option<FbxTwin>>,
        disposed: RefCell<Vec<PathBuf>>,
    }

    impl crate::conversion_contract::FsOps for ProbeDuringDisposal {
        fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.reserve(candidate)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.rename(from, to)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            if path.file_name() == Some(self.receipt_name.as_os_str()) {
                self.disposed.borrow_mut().push(path.to_path_buf());
                if self.probe.borrow().is_none() {
                    let twin = publish_fbx_twin_recording_with(
                        &self.root,
                        &self.master,
                        &BytesConverter(b"probe-bytes"),
                        &crate::conversion_contract::RealFs,
                        Some(&evidence_for(&self.master)),
                    );
                    *self.probe.borrow_mut() = Some(twin);
                }
            }
            crate::conversion_contract::RealFs.remove(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.is_dir(path)
        }
        fn exists(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.exists(path)
        }
        fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
            crate::conversion_contract::RealFs.read_state(path)
        }
        fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.write_state(path, value)
        }
        fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.publish_exclusive(source, link)
        }
        fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.relocate(from, to)
        }
        fn publish_evidence(&self, _final_path: &Path, _text: &str) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "scripted receipt write failure",
            ))
        }
    }

    #[test]
    fn a_later_publication_cannot_have_its_receipt_deleted_by_an_earlier_one() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();

        // B: a complete publication that records its receipt.
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let receipt_path = fbx_receipt_path(&twin_path);
        let b_record = std::fs::read_to_string(&receipt_path).expect("B's receipt");

        // A: republishes the same twin; its own receipt cannot be written, so it must
        // dispose of B's. At that exact moment it tries to publish again.
        let probe = ProbeDuringDisposal {
            root: root.to_path_buf(),
            master: master.clone(),
            receipt_name: receipt_path.file_name().unwrap().to_os_string(),
            probe: RefCell::new(None),
            disposed: RefCell::new(Vec::new()),
        };
        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &BytesConverter(b"fbx-bytes-v2"),
            &probe,
            Some(&evidence_for(&master)),
        );
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(std::fs::read(&twin_path).unwrap(), b"fbx-bytes-v2");

        match probe.probe.borrow().as_ref().expect("the probe ran") {
            FbxTwin::NotPublished(code) => assert_eq!(
                code, "conversion_in_progress",
                "the claim held by A excludes every other publication"
            ),
            _ => panic!("the probe publication must be refused while the claim is held"),
        }
        assert_eq!(
            std::fs::read(&twin_path).unwrap(),
            b"fbx-bytes-v2",
            "the refused probe published nothing"
        );

        // Exactly one disposal, of B's receipt, resolved through the same canonical
        // destination identity A published to.
        let disposed = probe.disposed.borrow();
        assert_eq!(disposed.len(), 1, "one disposal, of the superseded receipt");
        assert_eq!(
            disposed[0].file_name(),
            receipt_path.file_name(),
            "the disposed name is the receipt of this destination"
        );
        assert_eq!(
            std::fs::canonicalize(disposed[0].parent().unwrap()).unwrap(),
            twin_path.parent().unwrap()
        );
        drop(disposed);
        assert!(!receipt_path.exists(), "B's superseded receipt is gone");

        // C: publishes after everything has settled. Its receipt is fresh, and nothing
        // later deletes it — the disposal A performed happened inside A's claim.
        let c = publish_recorded(root, &master, &BytesConverter(b"fbx-bytes-v3"));
        assert_eq!(std::fs::read(&c).unwrap(), b"fbx-bytes-v3");
        let c_record = std::fs::read_to_string(&receipt_path).expect("C's receipt");
        assert_ne!(c_record, b_record, "C recorded its own publication");
        assert_eq!(
            probe.disposed.borrow().len(),
            1,
            "no disposal ran after any publication returned"
        );
        let receipt = FbxDerivationReceipt::read(&receipt_path, root, &master)
            .expect("C's receipt is current");
        assert_eq!(
            receipt.artifact_digest,
            format!("{:x}", sha2::Sha256::digest(b"fbx-bytes-v3"))
        );
    }

    // --- every production route publishes through one contract (L3) ----------

    /// Fails the receipt write **and** the receipt removal, so a publication can
    /// succeed while its disposal of a superseded receipt cannot.
    struct EvidenceAndRemovalRefused;

    impl crate::conversion_contract::FsOps for EvidenceAndRemovalRefused {
        fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.reserve(candidate)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.rename(from, to)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            let receipt = path
                .extension()
                .map(|extension| extension == "derivation")
                .unwrap_or(false);
            if receipt {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "scripted receipt removal failure",
                ));
            }
            crate::conversion_contract::RealFs.remove(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.is_dir(path)
        }
        fn exists(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.exists(path)
        }
        fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
            crate::conversion_contract::RealFs.read_state(path)
        }
        fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.write_state(path, value)
        }
        fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.publish_exclusive(source, link)
        }
        fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.relocate(from, to)
        }
        fn publish_evidence(&self, _final_path: &Path, _text: &str) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "scripted receipt write failure",
            ))
        }
    }

    /// Real filesystem that corrupts the published artifact inside the publish
    /// rename: after the rename succeeded, before the contract observes the
    /// destination — the exact window the post-rename verification closes.
    struct TamperedPublish;

    impl crate::conversion_contract::FsOps for TamperedPublish {
        fn reserve(&self, candidate: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.reserve(candidate)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.rename(from, to)?;
            let staging = from
                .file_name()
                .map(|name| name.to_string_lossy().contains(".conversion-"))
                .unwrap_or(false);
            if staging {
                std::fs::write(to, b"tampered-after-the-rename")?;
            }
            Ok(())
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.remove(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.is_dir(path)
        }
        fn exists(&self, path: &Path) -> bool {
            crate::conversion_contract::RealFs.exists(path)
        }
        fn read_state(&self, path: &Path) -> std::io::Result<Option<String>> {
            crate::conversion_contract::RealFs.read_state(path)
        }
        fn write_state(&self, path: &Path, value: &str) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.write_state(path, value)
        }
        fn publish_exclusive(&self, source: &Path, link: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.publish_exclusive(source, link)
        }
        fn relocate(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.relocate(from, to)
        }
        fn publish_evidence(&self, final_path: &Path, text: &str) -> std::io::Result<()> {
            crate::conversion_contract::RealFs.publish_evidence(final_path, text)
        }
    }

    #[test]
    fn an_unverified_publication_is_refused_rather_than_reported_as_published() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = fbx_twin_path(&master);

        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &ReceiptConverter,
            &TamperedPublish,
            Some(&evidence_for(&master)),
        );

        assert_eq!(
            twin,
            FbxTwin::NotPublished(FBX_TWIN_UNVERIFIED.to_string()),
            "a twin whose bytes are not the ones that were staged is never vouched for"
        );
        assert_eq!(twin.record(), None, "an unverified publication is not a record");
        assert_eq!(twin.refusal(), Some("publication_unverified"));
        assert!(
            !fbx_receipt_path(&twin_path).exists(),
            "no derivation receipt may describe an unverified artifact"
        );
        assert!(
            twin_path.is_file(),
            "the published bytes stay where the contract put them; nothing is rolled back"
        );
    }

    #[test]
    fn the_evidence_free_route_invalidates_a_stale_receipt_like_every_other() {
        // The Unreal delivery route asks the contract for a twin with no approval
        // evidence (`evidence = None`), which used to be the un-invalidated case.
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let receipt_path = fbx_receipt_path(&twin_path);
        assert!(receipt_path.exists(), "the first publication recorded evidence");

        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &BytesConverter(b"fbx-bytes-unreal"),
            &crate::conversion_contract::RealFs,
            None,
        );
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(std::fs::read(&twin_path).unwrap(), b"fbx-bytes-unreal");
                assert!(!receipt_path.exists(),
            "a publication that records no evidence supersedes the old receipt"
        );
        assert!(FbxDerivationReceipt::read(&receipt_path, root, &master).is_none());
    }

    #[test]
    fn a_refused_evidence_free_route_never_falls_back_to_a_direct_write() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let receipt_path = fbx_receipt_path(&twin_path);
        let twin_before = std::fs::read(&twin_path).unwrap();

        let refused =
            publish_fbx_twin_recording_with(root, &master, &FailingConverter, &crate::conversion_contract::RealFs, None);
        match refused {
            FbxTwin::NotPublished(code) => {
                assert_eq!(code, "converter_failed", "the contract's own refusal code")
            }
            _ => panic!("a refused derivation must not be reported as a publication"),
        }
        assert_eq!(
            std::fs::read(&twin_path).unwrap(),
            twin_before,
            "a refusal leaves the published twin byte-identical"
        );
        assert!(
            receipt_path.exists(),
            "a refusal before publication preserves the receipt that matches the twin"
        );
        assert!(FbxDerivationReceipt::read(&receipt_path, root, &master).is_some());
    }

    #[test]
    fn an_aliased_master_spelling_resolves_to_the_same_twin_and_receipt() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let receipt_path = fbx_receipt_path(&twin_path);
        assert!(receipt_path.exists());

        // The same master, spelled through a redundant component: one canonical
        // destination, one claim, one receipt identity.
        let alias = root
            .join("assets")
            .join("masters")
            .join("..")
            .join("masters")
            .join("asset-1.glb");
        let twin = publish_fbx_twin_recording_with(
            root,
            &alias,
            &BytesConverter(b"fbx-bytes-alias"),
            &crate::conversion_contract::RealFs,
            None,
        );
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(
            std::fs::canonicalize(fbx_twin_path(&alias)).unwrap(),
            twin_path,
            "the alias resolves to the published twin"
        );
        assert_eq!(std::fs::read(&twin_path).unwrap(), b"fbx-bytes-alias");
        assert!(
            !receipt_path.exists(),
            "the alias invalidated the one receipt of this twin, not a second one"
        );
        let leftovers: Vec<String> = std::fs::read_dir(twin_path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(FBX_RECEIPT_SUFFIX))
            .collect();
        assert!(leftovers.is_empty(), "a second receipt identity exists: {leftovers:?}");
    }

    #[test]
    fn a_failed_invalidation_never_rolls_back_the_published_twin() {
        let (directory, master) = receipt_sandbox();
        let root = directory.path();
        let twin_path = publish_recorded(root, &master, &ReceiptConverter);
        let receipt_path = fbx_receipt_path(&twin_path);

        let twin = publish_fbx_twin_recording_with(
            root,
            &master,
            &BytesConverter(b"fbx-bytes-v2"),
            &EvidenceAndRemovalRefused,
            Some(&evidence_for(&master)),
        );
        assert!(
            matches!(twin, FbxTwin::Published(_)),
            "an evidence problem is never a publication failure"
        );
        assert_eq!(
            std::fs::read(&twin_path).unwrap(),
            b"fbx-bytes-v2",
            "the published twin is never rolled back"
        );
        assert!(
            receipt_path.exists(),
            "a receipt that could not be removed stays where it is"
        );
        assert!(
            FbxDerivationReceipt::read(&receipt_path, root, &master).is_none(),
            "the stale receipt is refused by the read binding, not believed"
        );
    }

    #[test]
    fn the_deploy_query_reads_approval_provenance_from_the_validated_view() {
        for column in ["approval_stage", "actor_type", "consent_id", "decision_at_ms"] {
            assert!(DEPLOY_ASSET_QUERY.contains(column), "{column} is not selected");
        }
        assert!(DEPLOY_ASSET_QUERY.contains("valid_asset_approvals"));
        // The decision stamp comes from the row the gate admitted, never from a
        // second query and never from a generic row-update time.
        assert!(
            DEPLOY_ASSET_QUERY.contains(
                "FROM valid_asset_approvals v JOIN asset_approvals ap ON ap.asset_id=v.asset_id"
            ),
            "the decision time is read from the approval row the gate admitted"
        );
        assert!(
            !DEPLOY_ASSET_QUERY.contains("updated_at_ms"),
            "a row-update time is never selected as the decision time"
        );
    }
}
// ------------------------------------------------------ M3 (approval decision time) ----

/// The receipt's approval decision field, observed through the deploy gate's own
/// query rather than a copy of its predicate: `None` when no asset row resolves,
/// `Some(None)` when nothing the gate admits carries a decision instant.
#[cfg(test)]
mod fbx_approval_timestamp_tests {
    use super::*;
    use crate::conversion_contract::{EvidenceOutcome, PublishedConversion};
    use crate::project::ProjectState;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let directory = tempfile::tempdir().unwrap();
        let state = ProjectState::create(&directory.path().join("project"), "M3").unwrap();
        (directory, state)
    }

    /// A `ready` 3D asset the deploy query resolves. Only the approval columns are
    /// under test here; no master is read.
    fn deploy_asset(project: &ProjectState) -> String {
        let id = "asset-m3".to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path,
                            file_size, checksum, imported_at_ms, status, media_kind, source_type, processing_status)
                     VALUES (?1, ?2, 'model.glb', ?3, 5, ?4, 1, 'ready', 'model3d', 'generated', 'approved')",
                    rusqlite::params![
                        id,
                        project.manifest.project_id,
                        format!("C:/p/assets/masters/{id}.glb"),
                        "a".repeat(64)
                    ],
                )
                .map(|_| ())
            })
            .unwrap();
        id
    }

    /// One approval row with every timestamp under explicit control, so the three
    /// meanings — decision, recorded approval, generic row update — can be set apart
    /// instead of sharing one value by luck.
    #[allow(clippy::too_many_arguments)]
    fn approval(
        project: &ProjectState,
        asset_id: &str,
        status: &str,
        actor_type: &str,
        decision_source: &str,
        consent_id: Option<&str>,
        approved_at_ms: Option<i64>,
        decision_at_ms: Option<i64>,
        updated_at_ms: i64,
        revoked_at_ms: Option<i64>,
    ) {
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms,
                            approved_job_id, created_at_ms, updated_at_ms, decision_source, actor_type,
                            actor_id, approval_stage, consent_id, decision_at_ms, revoked_at_ms)
                     VALUES (?1, ?2, 'fixture', ?3, 'job-7', 1, ?4, ?5, ?6, 'local-user',
                             'model3d_final', ?7, ?8, ?9)",
                    rusqlite::params![
                        asset_id,
                        status,
                        approved_at_ms,
                        updated_at_ms,
                        decision_source,
                        actor_type,
                        consent_id,
                        decision_at_ms,
                        revoked_at_ms
                    ],
                )
                .map(|_| ())
            })
            .unwrap();
    }

    fn without_approval(project: &ProjectState, asset_id: &str) {
        project
            .with_db(|db| {
                db.execute("DELETE FROM asset_approvals WHERE asset_id=?1", [asset_id])
                    .map(|_| ())
            })
            .unwrap();
    }

    /// What the deploy query hands the receipt for the decision instant.
    fn recorded_decision_time(project: &ProjectState, asset_id: &str) -> Option<Option<i64>> {
        let db = project.db.lock().unwrap();
        db.query_row(
            DEPLOY_ASSET_QUERY,
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| row.get::<_, Option<i64>>(10),
        )
        .ok()
    }

    fn decided_line(text: &str) -> Option<&str> {
        text.lines()
            .find(|line| line.starts_with("approval_decided_at_ms="))
    }

    fn published() -> PublishedConversion {
        PublishedConversion {
            destination: PathBuf::from("C:/p/assets/masters/asset-m3.fbx"),
            source: PathBuf::from("C:/p/assets/masters/asset-m3.glb"),
            source_digest: "1".repeat(64),
            backup: None,
            bytes: 12,
            digest: "2".repeat(64),
            record_finalised: true,
            verified: true,
            transaction: "3".repeat(32),
            evidence: EvidenceOutcome::NotApplicable,
        }
    }

    fn evidence_with(approval_decided_at_ms: Option<i64>) -> FbxEvidence {
        FbxEvidence {
            asset_id: "asset-m3".into(),
            job_id: "job-7".into(),
            report_path: PathBuf::from(
                "C:/p/.nexora/jobs/job-7/model3d_processing/processing_report.json",
            ),
            report_sha256: Some("4".repeat(64)),
            manifest_path: PathBuf::from(
                "C:/p/.nexora/jobs/job-7/model3d_processing/run_manifest.json",
            ),
            manifest_sha256: Some("5".repeat(64)),
            approval_stage: "model3d_final".into(),
            approval_actor: "user".into(),
            approval_consent: None,
            master_path: PathBuf::from("C:/p/assets/masters/asset-m3.glb"),
            master_checksum: Some("1".repeat(64)),
            approval_decided_at_ms,
        }
    }

    #[test]
    fn the_recorded_decision_time_is_the_decision_not_the_row_update_time() {
        let (_directory, project) = project();
        let asset = deploy_asset(&project);
        // Three distinct instants: recorded approval, decision, row update.
        approval(
            &project,
            &asset,
            "approved",
            "user",
            "user",
            None,
            Some(1_000),
            Some(2_000),
            9_000,
            None,
        );

        assert_eq!(recorded_decision_time(&project, &asset), Some(Some(2_000)));

        let text = render_fbx_receipt(&evidence_with(Some(2_000)), None, &published());
        assert_eq!(decided_line(&text), Some("approval_decided_at_ms=2000"));
        assert!(
            !text.contains("approval_decided_at_ms=9000"),
            "the row-update time is never recorded as the decision"
        );
        assert!(
            !text.contains("approval_decided_at_ms=1000"),
            "the recorded approval time is not substituted for the decision"
        );
    }

    #[test]
    fn a_later_unrelated_row_update_never_moves_the_recorded_decision_time() {
        let (_directory, project) = project();
        let asset = deploy_asset(&project);
        approval(
            &project,
            &asset,
            "approved",
            "user",
            "user",
            None,
            Some(1_000),
            Some(2_000),
            3_000,
            None,
        );
        let before = render_fbx_receipt(&evidence_with(Some(2_000)), None, &published());

        // Any later bookkeeping write moves the generic update stamp only. A
        // decision time that followed it would drift forward with every touch.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE asset_approvals SET updated_at_ms=?1 WHERE asset_id=?2",
                    rusqlite::params![99_999, &asset],
                )
                .map(|_| ())
            })
            .unwrap();

        assert_eq!(recorded_decision_time(&project, &asset), Some(Some(2_000)));
        let after = render_fbx_receipt(&evidence_with(Some(2_000)), None, &published());
        assert_eq!(decided_line(&before), decided_line(&after));
        assert_eq!(
            decided_line(&after),
            Some("approval_decided_at_ms=2000"),
            "the recorded decision is the one that opened the gate"
        );
    }

    #[test]
    fn an_approval_without_a_decision_timestamp_is_recorded_as_absent() {
        let (_directory, project) = project();
        let asset = deploy_asset(&project);
        // A gate-valid row with no decision stamp: nothing else may stand in for it.
        approval(
            &project,
            &asset,
            "approved",
            "user",
            "user",
            None,
            Some(1_000),
            None,
            9_000,
            None,
        );

        assert_eq!(recorded_decision_time(&project, &asset), Some(None));

        let text = render_fbx_receipt(&evidence_with(None), None, &published());
        assert_eq!(
            decided_line(&text),
            Some("approval_decided_at_ms=none"),
            "an absent decision is stated, not invented"
        );
        assert!(!text.contains("approval_decided_at_ms=0"));
        assert!(!text.contains("approval_decided_at_ms=1000"));
        assert!(!text.contains("approval_decided_at_ms=9000"));

        let receipt = FbxDerivationReceipt::parse(&text).expect("a receipt without a decision parses");
        assert_eq!(receipt.approval_decided_at_ms, None);
    }

    #[test]
    fn only_a_live_approval_state_exposes_a_decision_time() {
        let (_directory, project) = project();
        let asset = deploy_asset(&project);

        // No approval row at all.
        assert_eq!(recorded_decision_time(&project, &asset), Some(None));

        // Every state below carries `decision_at_ms = 2000`, and none of them is an
        // approval that may open the gate: the stamp must not leak out anyway.
        for (status, actor_type, decision_source, revoked_at_ms) in [
            ("pending", "user", "user", None),
            ("rejected", "user", "user", None),
            ("approved", "legacy", "legacy", None),
            ("approved", "user", "user", Some(5_000)),
        ] {
            without_approval(&project, &asset);
            approval(
                &project,
                &asset,
                status,
                actor_type,
                decision_source,
                None,
                Some(1_000),
                Some(2_000),
                3_000,
                revoked_at_ms,
            );
            assert_eq!(
                recorded_decision_time(&project, &asset),
                Some(None),
                "{status}/{actor_type} revoked={revoked_at_ms:?} is not an approval"
            );
        }

        // A system row that names no grant, and one whose grant has lapsed.
        without_approval(&project, &asset);
        approval(
            &project,
            &asset,
            "approved",
            "system",
            "autonomy_consent",
            None,
            Some(1_000),
            Some(2_000),
            3_000,
            None,
        );
        assert_eq!(recorded_decision_time(&project, &asset), Some(None));

        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO autonomy_consents (consent_id, scope, plan_ref, surface,
                            granted_at_ms, expires_at_ms, revoked_at_ms, project_id, actor)
                     VALUES ('consent-lapsed', ?1, NULL, 'm3-test', 1, 1, NULL, ?2, 'local-user')",
                    rusqlite::params![
                        crate::approval::AUTONOMY_SCOPE_ASSET_PIPELINE,
                        project.manifest.project_id
                    ],
                )
                .map(|_| ())
            })
            .unwrap();
        without_approval(&project, &asset);
        approval(
            &project,
            &asset,
            "approved",
            "system",
            "autonomy_consent",
            Some("consent-lapsed"),
            Some(1_000),
            Some(2_000),
            3_000,
            None,
        );
        assert_eq!(
            recorded_decision_time(&project, &asset),
            Some(None),
            "a lapsed grant authorizes nothing, so it records no decision"
        );
    }

    #[test]
    fn a_live_consent_approval_still_records_its_decision_time() {
        let (_directory, project) = project();
        let asset = deploy_asset(&project);
        let consent = crate::approval::grant_consent(
            &project,
            crate::approval::AUTONOMY_SCOPE_ASSET_PIPELINE,
            None,
            "m3-test",
        )
        .unwrap();
        approval(
            &project,
            &asset,
            "approved",
            "system",
            "autonomy_consent",
            Some(&consent.consent_id),
            Some(4_000),
            Some(5_000),
            6_000,
            None,
        );
        assert_eq!(
            recorded_decision_time(&project, &asset),
            Some(Some(5_000)),
            "the consent gate is unchanged and still exposes the decision it authorized"
        );

        // Retiring the grant withholds the decision from the receipt, without
        // touching the approval row's own stamps.
        crate::approval::revoke_consent(&project, &consent.consent_id).unwrap();
        assert_eq!(recorded_decision_time(&project, &asset), Some(None));
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT decision_at_ms FROM asset_approvals WHERE asset_id=?1",
                    [&asset],
                    |row| row.get::<_, Option<i64>>(0),
                ))
                .unwrap(),
            Some(5_000),
            "the row keeps its history; only the gate stops exposing it"
        );
    }

    #[test]
    fn the_decision_field_encodes_deterministically() {
        let evidence = evidence_with(Some(2_000));
        let first = render_fbx_receipt(&evidence, None, &published());
        let second = render_fbx_receipt(&evidence, None, &published());

        let differing: Vec<&str> = first
            .lines()
            .zip(second.lines())
            .filter(|(left, right)| left != right)
            .map(|(left, _)| left.split('=').next().unwrap_or_default())
            .collect();
        assert!(
            differing.is_empty() || differing == ["published_at_ms"],
            "only the publication stamp may vary between two encodings of one decision, got {differing:?}"
        );
        assert_eq!(
            FbxDerivationReceipt::parse(&first).unwrap().approval_decided_at_ms,
            Some(2_000)
        );
        assert_eq!(
            FbxDerivationReceipt::parse(&second).unwrap().approval_decided_at_ms,
            Some(2_000)
        );

        // Absence has exactly one spelling, and never reads back as a number.
        let absent = render_fbx_receipt(&evidence_with(None), None, &published());
        assert_eq!(decided_line(&absent), Some("approval_decided_at_ms=none"));
        assert_eq!(
            FbxDerivationReceipt::parse(&absent).unwrap().approval_decided_at_ms,
            None
        );
    }
}
// ------------------------------------------------ M4 (master checksum binding) ------

/// The receipt's `source_digest` is only authoritative if the asset record's
/// `assets.checksum` is compared with the bytes that were actually converted. These
/// tests drive the real recording path with a fake converter, so the comparison, the
/// publication outcome and the evidence outcome are observed together.
#[cfg(test)]
mod fbx_master_checksum_tests {
    use super::*;
    use crate::conversion_contract::{ConversionInput, Converter, EvidenceOutcome, RealFs};

    /// A converter that writes fixed bytes, so the twin needs no Blender.
    struct FbxBytes(&'static [u8]);

    impl Converter for FbxBytes {
        fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String> {
            std::fs::write(input.staging, self.0).map_err(|error| error.to_string())
        }
    }

    /// A project root with one managed master, the shape the deploy gate resolves.
    fn sandbox(master_bytes: &[u8]) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        std::fs::create_dir_all(root.join("assets/masters")).unwrap();
        let master = root.join("assets/masters/asset-m4.glb");
        std::fs::write(&master, master_bytes).unwrap();
        (directory, root, master)
    }

    fn checksum_of(path: &Path) -> Option<String> {
        crate::engine_delivery::sha256_of(path)
    }

    fn evidence_bound_to(master: &Path, checksum: Option<String>) -> FbxEvidence {
        FbxEvidence {
            asset_id: "asset-m4".into(),
            job_id: "job-7".into(),
            report_path: PathBuf::from("C:/p/.nexora/jobs/job-7/model3d_processing/processing_report.json"),
            report_sha256: None,
            manifest_path: PathBuf::from("C:/p/.nexora/jobs/job-7/model3d_processing/run_manifest.json"),
            manifest_sha256: None,
            approval_stage: "model3d_final".into(),
            approval_actor: "user".into(),
            approval_consent: None,
            approval_decided_at_ms: Some(7),
            master_path: master.to_path_buf(),
            master_checksum: checksum,
        }
    }

    fn evidence_for(master: &Path) -> FbxEvidence {
        evidence_bound_to(master, checksum_of(master))
    }

    fn publish(
        root: &Path,
        master: &Path,
        evidence: Option<&FbxEvidence>,
    ) -> (FbxTwin, EvidenceOutcome) {
        publish_fbx_twin_recording_with_outcome(
            root,
            master,
            &FbxBytes(b"fbx-bytes"),
            &RealFs,
            evidence,
        )
    }

    fn receipt_path_for(master: &Path) -> PathBuf {
        let twin = std::fs::canonicalize(fbx_twin_path(master)).expect("a published twin");
        fbx_receipt_path(&twin)
    }

    fn refusal(outcome: &EvidenceOutcome) -> String {
        match outcome {
            EvidenceOutcome::NotRecorded(reason) => reason.clone(),
            other => panic!("expected an evidence refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_master_matching_its_recorded_checksum_records_a_receipt() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        let checksum = checksum_of(&master).expect("the master hashes");
        let evidence = evidence_bound_to(&master, Some(checksum.clone()));

        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(matches!(twin, FbxTwin::Published(_)), "the twin publishes");
        assert_eq!(outcome, EvidenceOutcome::Recorded);

        let receipt = FbxDerivationReceipt::read(&receipt_path_for(&master), &root, &master)
            .expect("a bound master records a readable receipt");
        assert_eq!(
            receipt.source_digest, checksum,
            "the recorded digest is the one the asset record authoritatively binds"
        );
        assert_eq!(receipt.approval_decided_at_ms, Some(7));
    }

    #[test]
    fn master_bytes_changed_after_the_checksum_was_recorded_record_no_receipt() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        let recorded = checksum_of(&master).expect("the master hashes");
        // The file changes; the asset record still carries the old digest.
        std::fs::write(&master, b"glb-bytes-changed").unwrap();

        let evidence = evidence_bound_to(&master, Some(recorded));
        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(
            matches!(twin, FbxTwin::Published(_)),
            "the publication is never undone by a checksum problem"
        );
        assert!(
            !receipt_path_for(&master).exists(),
            "no receipt may describe bytes the record does not bind"
        );
        assert!(refusal(&outcome).contains("hashes to"), "got {}", refusal(&outcome));
    }

    #[test]
    fn a_changed_database_checksum_records_no_receipt() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        let evidence = evidence_bound_to(&master, Some("0".repeat(64)));

        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert!(!receipt_path_for(&master).exists());
        assert!(refusal(&outcome).contains("checksum"), "got {}", refusal(&outcome));
    }

    #[test]
    fn a_missing_or_malformed_checksum_records_no_receipt() {
        let cases = [
            ("null", None),
            ("empty", Some(String::new())),
            ("short", Some("abcd".to_string())),
            ("prefixed", Some(format!("sha256:{}", "a".repeat(64)))),
            ("non-hex", Some(format!("{}z", "a".repeat(63)))),
            ("overlong", Some("a".repeat(65))),
        ];
        for (label, value) in cases {
            let (_directory, root, master) = sandbox(b"glb-bytes");
            let evidence = evidence_bound_to(&master, value);
            let (twin, outcome) = publish(&root, &master, Some(&evidence));
            assert!(
                matches!(twin, FbxTwin::Published(_)),
                "{label}: publication is independent of the evidence"
            );
            assert!(
                !receipt_path_for(&master).exists(),
                "{label}: no receipt may be recorded without a comparable checksum"
            );
            assert!(
                !refusal(&outcome).is_empty(),
                "{label}: the refusal states why"
            );
        }
    }

    #[test]
    fn a_readable_master_with_the_same_filename_is_not_this_masters_evidence() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        // Same file name, readable, inside the project — but a different file.
        let impostor_dir = root.join("assets/staging");
        std::fs::create_dir_all(&impostor_dir).unwrap();
        let impostor = impostor_dir.join("asset-m4.glb");
        std::fs::write(&impostor, b"glb-other-bytes").unwrap();

        let evidence = evidence_bound_to(&impostor, checksum_of(&impostor));
        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert!(!receipt_path_for(&master).exists());
        assert!(
            refusal(&outcome).contains("not the managed master the asset record names"),
            "got {}",
            refusal(&outcome)
        );
    }

    #[test]
    fn an_asset_record_naming_another_asset_master_records_no_receipt() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        // A second managed asset, with its own checksum that matches its own bytes.
        let other = root.join("assets/masters/asset-other.glb");
        std::fs::write(&other, b"glb-other-bytes").unwrap();
        let mut evidence = evidence_bound_to(&other, checksum_of(&other));
        evidence.asset_id = "asset-m4".into();

        // Publishing asset-m4's master while the record names asset-other's must not
        // produce a receipt that would claim one asset's derivation from another's file.
        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert!(!receipt_path_for(&master).exists());
        assert!(
            refusal(&outcome).contains("not the managed master the asset record names"),
            "got {}",
            refusal(&outcome)
        );
    }

    #[test]
    fn a_path_alias_for_the_same_master_records_its_receipt() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        let checksum = checksum_of(&master).expect("the master hashes");
        let alias = root.join("assets/masters/../masters/asset-m4.glb");
        let evidence = evidence_bound_to(&alias, Some(checksum.clone()));

        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(outcome, EvidenceOutcome::Recorded);
        let receipt = FbxDerivationReceipt::read(&receipt_path_for(&master), &root, &master)
            .expect("an alias of the same file is the same master");
        assert_eq!(receipt.source_digest, checksum);
    }

    #[test]
    fn an_upper_case_checksum_is_the_same_digest() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        let checksum = checksum_of(&master).expect("the master hashes");
        let evidence = evidence_bound_to(&master, Some(checksum.to_uppercase()));

        let (twin, outcome) = publish(&root, &master, Some(&evidence));
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(
            outcome,
            EvidenceOutcome::Recorded,
            "hex case is spelling, not a different digest"
        );
    }

    #[test]
    fn a_checksum_mismatch_never_undoes_the_published_twin() {
        let (_directory, root, master) = sandbox(b"glb-bytes");
        let recorded = checksum_of(&master).expect("the master hashes");
        let first = evidence_bound_to(&master, Some(recorded.clone()));
        let (twin, outcome) = publish(&root, &master, Some(&first));
        assert!(matches!(twin, FbxTwin::Published(_)));
        assert_eq!(outcome, EvidenceOutcome::Recorded);
        let receipt_path = receipt_path_for(&master);
        assert!(receipt_path.exists(), "the first publication recorded its receipt");

        // The master changes while the record keeps the digest it was approved with.
        std::fs::write(&master, b"glb-bytes-v2").unwrap();
        let stale = evidence_bound_to(&master, Some(recorded));
        let (twin, outcome) = publish_fbx_twin_recording_with_outcome(
            &root,
            &master,
            &FbxBytes(b"fbx-bytes-v2"),
            &RealFs,
            Some(&stale),
        );
        assert!(
            matches!(twin, FbxTwin::Published(_)),
            "a mismatch never rolls the twin back"
        );
        assert_eq!(
            std::fs::read(fbx_twin_path(&master)).unwrap(),
            b"fbx-bytes-v2",
            "the new twin really is at the destination"
        );
        assert!(
            !receipt_path.exists(),
            "the superseded receipt is gone: nothing valid describes these bytes"
        );
        assert!(refusal(&outcome).contains("hashes to"));
    }

    #[test]
    fn a_receipt_written_before_this_check_still_parses() {
        // The format is unchanged: a receipt recorded by the previous build carries the
        // same keys, and its numeric decision stamp still reads back unchanged.
        let text = format!(
            "{FBX_RECEIPT_MAGIC}\n\
             source=C:/p/assets/masters/asset-1.glb\n\
             source_digest={}\n\
             artifact=C:/p/assets/masters/asset-1.fbx\n\
             artifact_digest={}\n\
             artifact_bytes=9\n\
             converter={FBX_CONVERTER_ID}\n\
             script={FBX_SCRIPT_RELATIVE}\n\
             script_sha256=absent\n\
             invocation={}\n\
             blender_version=unknown\n\
             asset=asset-1\n\
             job=job-7\n\
             report=absent\n\
             report_sha256=absent\n\
             manifest=absent\n\
             manifest_sha256=absent\n\
             approval_stage=model3d_final\n\
             approval_actor=user\n\
             approval_consent=none\n\
             approval_decided_at_ms=1700000000000\n\
             published_at_ms=1700000000001\n\
             transaction=none\n\
             record=finalised\n\
             writer={FBX_RECEIPT_WRITER}\n",
            "a".repeat(64),
            "b".repeat(64),
            fbx_invocation_digest()
        );
        let receipt =
            FbxDerivationReceipt::parse(&text).expect("a pre-existing receipt still parses");
        assert_eq!(receipt.source_digest, "a".repeat(64));
        assert_eq!(receipt.approval_decided_at_ms, Some(1_700_000_000_000));
        assert_eq!(receipt.record, ReceiptRecord::Finalised);
        assert_eq!(receipt.writer, FBX_RECEIPT_WRITER);
    }
}

/// M5: the receipt's derivation identity is validated against what this build writes.
///
/// Every fixture records a **real** receipt through the shared conversion contract with a
/// byte-writing converter, so the text under test is one this build produced; tampering
/// then models a receipt edited by anything with write access to the project.
#[cfg(test)]
mod fbx_identity_validation_tests {
    use super::*;
    use crate::conversion_contract::{ConversionInput, Converter, RealFs};

    /// A converter that writes fixed bytes, so the twin needs no Blender.
    struct FbxBytes(&'static [u8]);

    impl Converter for FbxBytes {
        fn convert(&self, input: &ConversionInput<'_>) -> Result<(), String> {
            std::fs::write(input.staging, self.0).map_err(|error| error.to_string())
        }
    }

    /// A project root with one managed master, the shape the deploy gate resolves.
    fn sandbox() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        std::fs::create_dir_all(root.join("assets/masters")).unwrap();
        let master = root.join("assets/masters/asset-m5.glb");
        std::fs::write(&master, b"glb-bytes").unwrap();
        (directory, root, master)
    }

    fn evidence_for(master: &Path) -> FbxEvidence {
        FbxEvidence {
            asset_id: "asset-m5".into(),
            job_id: "job-7".into(),
            report_path: PathBuf::from(
                "C:/p/.nexora/jobs/job-7/model3d_processing/processing_report.json",
            ),
            report_sha256: None,
            manifest_path: PathBuf::from(
                "C:/p/.nexora/jobs/job-7/model3d_processing/run_manifest.json",
            ),
            manifest_sha256: None,
            approval_stage: "model3d_final".into(),
            approval_actor: "user".into(),
            approval_consent: None,
            approval_decided_at_ms: Some(7),
            master_path: master.to_path_buf(),
            master_checksum: crate::engine_delivery::sha256_of(master),
        }
    }

    /// Publish the twin through the contract and return its receipt path and text.
    fn recorded(root: &Path, master: &Path) -> (PathBuf, String) {
        let evidence = evidence_for(master);
        let (twin, _outcome) = publish_fbx_twin_recording_with_outcome(
            root,
            master,
            &FbxBytes(b"fbx-bytes"),
            &RealFs,
            Some(&evidence),
        );
        assert!(matches!(twin, FbxTwin::Published(_)), "the twin publishes");
        let path = fbx_receipt_path(
            &std::fs::canonicalize(fbx_twin_path(master)).expect("a published twin"),
        );
        let text = std::fs::read_to_string(&path).expect("a recorded receipt");
        (path, text)
    }

    /// Replace one field's value, leaving every other line as recorded.
    fn with_field(text: &str, key: &str, value: &str) -> String {
        let mut out = String::new();
        let mut replaced = false;
        for line in text.lines() {
            if line.starts_with(&format!("{key}=")) {
                out.push_str(&format!("{key}={value}\n"));
                replaced = true;
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        assert!(replaced, "the receipt has a {key} field");
        out
    }

    fn value_of<'a>(text: &'a str, key: &str) -> &'a str {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap_or_else(|| panic!("the receipt has a {key} field"))
    }

    #[test]
    fn the_identity_this_build_writes_is_the_one_that_parses() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let receipt = FbxDerivationReceipt::parse(&text).expect("a recorded receipt parses");

        assert_eq!(receipt.converter, FBX_CONVERTER_ID);
        assert_eq!(receipt.converter, "blender-fbx/embedded-textures/1");
        assert_eq!(receipt.script, FBX_SCRIPT_RELATIVE);
        assert_eq!(receipt.invocation, fbx_invocation_digest());
        assert_eq!(receipt.writer, FBX_RECEIPT_WRITER);
        assert_eq!(receipt.writer, "nexora-fbx-publication/1");
        // A real sha256 or the format's `absent`; never free text.
        if let Some(digest) = receipt.script_sha256.as_deref() {
            assert_eq!(digest.len(), 64);
            assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert_eq!(digest, digest.to_ascii_lowercase());
        }
    }

    #[test]
    fn an_unknown_converter_identity_is_never_provenance() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let cases = [
            "blender-fbx/embedded-textures/2".to_string(),
            "blender-fbx/embedded-textures".to_string(),
            "blender-fbx/1".to_string(),
            "unity-fbx/embedded-textures/1".to_string(),
            // Spelling variants are different tokens, not the same converter.
            format!("{} ", FBX_CONVERTER_ID),
            format!(" {FBX_CONVERTER_ID}"),
            FBX_CONVERTER_ID.to_ascii_uppercase(),
            format!("{}{}", FBX_CONVERTER_ID, char::from(7)),
            String::new(),
            // Overlong: nothing this build ever wrote.
            FBX_CONVERTER_ID.repeat(512),
            // Injection: an extra line that tries to be a key of its own.
            format!("{FBX_CONVERTER_ID}\nrecord=finalised"),
        ];
        for case in cases {
            assert!(
                FbxDerivationReceipt::parse(&with_field(&text, "converter", &case)).is_none(),
                "converter {case:?} must not parse"
            );
        }
    }

    #[test]
    fn an_unsupported_writer_identity_is_refused() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let cases = [
            "nexora-fbx-publication/2".to_string(),
            "nexora-fbx-publication".to_string(),
            "legacy".to_string(),
            format!("{} ", FBX_RECEIPT_WRITER),
            format!("{FBX_RECEIPT_WRITER}\ttail"),
            FBX_RECEIPT_WRITER.to_ascii_uppercase(),
            String::new(),
            FBX_RECEIPT_WRITER.repeat(512),
        ];
        for case in cases {
            assert!(
                FbxDerivationReceipt::parse(&with_field(&text, "writer", &case)).is_none(),
                "writer {case:?} must not parse"
            );
        }
    }

    #[test]
    fn the_script_identity_must_be_the_bundle_relative_name() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let cases = [
            "fbx.py".to_string(),
            "C:/p/blender/nexora_fbx_convert.py".to_string(),
            "blender\\nexora_fbx_convert.py".to_string(),
            format!("/{FBX_SCRIPT_RELATIVE}"),
            format!("{FBX_SCRIPT_RELATIVE} "),
            format!("{}.bak", FBX_SCRIPT_RELATIVE),
            FBX_SCRIPT_RELATIVE.to_ascii_uppercase(),
            String::new(),
        ];
        for case in cases {
            assert!(
                FbxDerivationReceipt::parse(&with_field(&text, "script", &case)).is_none(),
                "script {case:?} must not parse"
            );
        }
    }

    #[test]
    fn only_a_sha256_shaped_script_digest_parses() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let digest = "a".repeat(64);

        assert_eq!(
            FbxDerivationReceipt::parse(&with_field(&text, "script_sha256", &digest))
                .expect("a 64 digit digest parses")
                .script_sha256,
            Some(digest.clone())
        );
        // `absent` is the format's existing "not established" token, as for the report.
        assert_eq!(
            FbxDerivationReceipt::parse(&with_field(&text, "script_sha256", "absent"))
                .expect("an absent digest parses")
                .script_sha256,
            None
        );
        let cases = [
            String::new(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(63),
            format!("sha256:{}x", "a".repeat(63)),
            format!("{}g", "a".repeat(63)),
            format!(" {}", "a".repeat(64)),
            "Absent".to_string(),
            "not-a-digest".to_string(),
        ];
        for case in cases {
            assert!(
                FbxDerivationReceipt::parse(&with_field(&text, "script_sha256", &case)).is_none(),
                "script_sha256 {case:?} must not parse"
            );
        }
    }

    #[test]
    fn only_the_canonical_invocation_hash_is_accepted() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let canonical = fbx_invocation_digest();
        assert_eq!(value_of(&text, "invocation"), canonical);

        // A caller-supplied hash of the same shape is not provenance, even when it is a
        // real sha256 of something: the template, not the file, decides.
        let cases = [
            "b".repeat(64),
            format!("{:x}", sha2::Sha256::digest(b"a different invocation")),
            canonical[..63].to_string(),
            format!("{canonical}0"),
            String::new(),
        ];
        for case in cases {
            assert!(
                FbxDerivationReceipt::parse(&with_field(&text, "invocation", &case)).is_none(),
                "invocation {case:?} must not parse"
            );
        }
    }

    #[test]
    fn hex_case_is_normalised_and_identifiers_are_not() {
        let (_directory, root, master) = sandbox();
        let (_path, text) = recorded(&root, &master);
        let canonical = fbx_invocation_digest();
        let upper = canonical.to_ascii_uppercase();
        assert_ne!(upper, canonical);
        assert_eq!(
            FbxDerivationReceipt::parse(&with_field(&text, "invocation", &upper))
                .expect("upper case hex is the same digest")
                .invocation,
            canonical,
            "a digest is not made different by its case"
        );
        assert_eq!(
            FbxDerivationReceipt::parse(&with_field(&text, "script_sha256", &"C".repeat(64)))
                .expect("upper case hex is the same digest")
                .script_sha256,
            Some("c".repeat(64))
        );
        // Byte claims use one scheme too, so a comparison never depends on spelling.
        let artifact = value_of(&text, "artifact_digest").to_ascii_uppercase();
        assert_eq!(
            FbxDerivationReceipt::parse(&with_field(&text, "artifact_digest", &artifact))
                .expect("upper case hex is the same digest")
                .artifact_digest,
            artifact.to_ascii_lowercase()
        );
        // Identifiers are names, not digests: case is part of the name.
        assert!(FbxDerivationReceipt::parse(&with_field(
            &text,
            "converter",
            &FBX_CONVERTER_ID.to_ascii_uppercase()
        ))
        .is_none());
        assert!(FbxDerivationReceipt::parse(&with_field(
            &text,
            "writer",
            &FBX_RECEIPT_WRITER.to_ascii_uppercase()
        ))
        .is_none());
    }

    #[test]
    fn a_pre_m5_receipt_with_production_identity_still_parses() {
        // Written by the previous build: same magic, same 24 keys in the encoder's order,
        // and the identity values that build wrote. Only the decision stamp differs from
        // what this build would choose to write (a number, as before M3 could emit `none`).
        let text = format!(
            "{FBX_RECEIPT_MAGIC}\n\
             source=C:/p/assets/masters/asset-1.glb\n\
             source_digest={}\n\
             artifact=C:/p/assets/masters/asset-1.fbx\n\
             artifact_digest={}\n\
             artifact_bytes=9\n\
             converter={FBX_CONVERTER_ID}\n\
             script={FBX_SCRIPT_RELATIVE}\n\
             script_sha256={}\n\
             invocation={}\n\
             blender_version=unknown\n\
             asset=asset-1\n\
             job=job-7\n\
             report=C:/p/.nexora/jobs/job-7/model3d_processing/processing_report.json\n\
             report_sha256={}\n\
             manifest=C:/p/.nexora/jobs/job-7/model3d_processing/run_manifest.json\n\
             manifest_sha256={}\n\
             approval_stage=model3d_final\n\
             approval_actor=user\n\
             approval_consent=consent-9\n\
             approval_decided_at_ms=1700000000000\n\
             published_at_ms=1700000000001\n\
             transaction={}\n\
             record=finalised\n\
             writer={FBX_RECEIPT_WRITER}\n",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64),
            fbx_invocation_digest(),
            "d".repeat(64),
            "e".repeat(64),
            "f".repeat(32)
        );
        let receipt =
            FbxDerivationReceipt::parse(&text).expect("a pre-M5 receipt still parses");
        assert_eq!(receipt.converter, FBX_CONVERTER_ID);
        assert_eq!(receipt.invocation, fbx_invocation_digest());
        assert_eq!(receipt.writer, FBX_RECEIPT_WRITER);
        assert_eq!(receipt.record, ReceiptRecord::Finalised);

        // A legacy identity that was never production text is refused outright rather
        // than normalised into trusted provenance.
        assert!(FbxDerivationReceipt::parse(&with_field(&text, "converter", "blender-fbx/1"))
            .is_none());
        assert!(FbxDerivationReceipt::parse(&with_field(&text, "writer", "legacy")).is_none());
        assert!(
            FbxDerivationReceipt::parse(&with_field(&text, "script", "fbx.py")).is_none()
        );
    }

    #[test]
    fn the_encoding_and_key_order_are_unchanged_and_deterministic() {
        let (_directory, root, master) = sandbox();
        let evidence = evidence_for(&master);
        let published = published_for(&master);
        let first = render_fbx_receipt(&evidence, None, &published);
        let second = render_fbx_receipt(&evidence, None, &published);

        // Only the recording instant may differ: every value the encoder derives, the 24
        // keys and their order included, is byte-identical across renders.
        let without_now = |text: &str| -> String {
            text.lines()
                .filter(|line| !line.starts_with("published_at_ms="))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(without_now(&first), without_now(&second));
        assert_eq!(
            first.lines().map(|line| line.split_once('=').map_or(line, |(key, _)| key)).collect::<Vec<_>>(),
            std::iter::once(FBX_RECEIPT_MAGIC)
                .chain(RECEIPT_KEYS.iter().copied())
                .collect::<Vec<_>>(),
            "the magic and exactly the known keys, in the encoder's order"
        );
        assert_eq!(first.lines().skip(1).count(), RECEIPT_KEYS.len());
        // The text this build writes is the text this build reads.
        assert!(FbxDerivationReceipt::parse(&first).is_some());
    }

    fn published_for(master: &Path) -> crate::conversion_contract::PublishedConversion {
        let destination = fbx_twin_path(master);
        std::fs::write(&destination, b"fbx-bytes").unwrap();
        crate::conversion_contract::PublishedConversion {
            destination: destination.clone(),
            source: master.to_path_buf(),
            source_digest: crate::engine_delivery::sha256_of(master).expect("the master hashes"),
            backup: None,
            bytes: 9,
            digest: crate::engine_delivery::sha256_of(&destination).expect("the twin hashes"),
            record_finalised: true,
            verified: true,
            transaction: "3".repeat(32),
            evidence: crate::conversion_contract::EvidenceOutcome::NotApplicable,
        }
    }

    #[test]
    fn a_rejected_identity_leaves_the_receipt_and_the_twin_untouched() {
        let (_directory, root, master) = sandbox();
        let (path, text) = recorded(&root, &master);
        let twin = fbx_twin_path(&master);
        let twin_before = std::fs::read(&twin).expect("a published twin");
        assert!(
            FbxDerivationReceipt::read(&path, &root, &master).is_some(),
            "the recorded identity is readable"
        );

        let cases = [
            ("converter", "blender-fbx/embedded-textures/9".to_string()),
            ("writer", "nexora-fbx-publication/2".to_string()),
            ("script", "C:/p/blender/nexora_fbx_convert.py".to_string()),
            ("invocation", "0".repeat(64)),
            ("script_sha256", "not-a-digest".to_string()),
        ];
        for (key, value) in cases {
            let tampered = with_field(&text, key, &value);
            std::fs::write(&path, &tampered).unwrap();
            assert!(
                FbxDerivationReceipt::read(&path, &root, &master).is_none(),
                "a receipt with an unsupported {key} is not evidence"
            );
            assert_eq!(
                std::fs::read_to_string(&path).expect("the receipt is still there"),
                tampered,
                "a refused receipt is never rewritten, repaired or deleted"
            );
            assert_eq!(
                std::fs::read(&twin).expect("the twin is still there"),
                twin_before,
                "reading a refused receipt never touches the twin"
            );
        }
    }
}
