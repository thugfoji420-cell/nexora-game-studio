//! Recovery of a completed cloud image into a local, validated file.
//!
//! A cloud job can finish while the app is closed, so the only thing left is the
//! provider's own result: the persisted remote identity plus the provider status
//! document. This module turns that into a real local image.
//!
//! It is a download path, never a generation path: the only requests it can make
//! are a status GET on the recorded provider URL and a GET on an image URL that
//! the provider returned. No submission endpoint is reachable from here, and a
//! failure never turns a completed remote job into a new paid request.
//!
//! Output is written to the project's `recovered` directory under a name derived
//! from the job id (so repeating recovery overwrites rather than accumulates)
//! and reported with its checksum, format and dimensions. Approval is untouched:
//! a recovered image is awaiting review and is never handed to 3D automatically.

use std::io::Read;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::image_adapters::{
    ImageAdapter, QueueState, allowed_remote_url, fetch_status_body, resolve_output,
};
use crate::image_generation::ImageError;
use crate::project::ProjectState;

/// Largest image a provider may hand back. Generous for a 2048px concept sheet,
/// far below anything that could exhaust memory.
const MAX_IMAGE_BYTES: u64 = 24 * 1024 * 1024;
const MAX_DIMENSION: u32 = 8192;
const MAX_PIXELS: u64 = 40_000_000;
const DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryProvenance {
    pub job_id: String,
    pub provider_id: String,
    pub remote_id: String,
    /// The provider output URL, kept as evidence (never a credential).
    pub source_url: Option<String>,
    pub recovered_at_ms: i64,
    pub local_path: Option<String>,
    pub format: Option<String>,
    pub width: u32,
    pub height: u32,
    pub byte_size: usize,
    pub checksum: Option<String>,
    pub status: String,
}

#[derive(Debug)]
pub struct RecoveryReport {
    pub state: &'static str,
    pub detail: String,
    pub path: Option<PathBuf>,
    pub checksum: Option<String>,
    pub width: u32,
    pub height: u32,
    pub source_url: Option<String>,
}

impl RecoveryReport {
    fn refused(state: &'static str, detail: impl Into<String>) -> Self {
        Self {
            state,
            detail: detail.into(),
            path: None,
            checksum: None,
            width: 0,
            height: 0,
            source_url: None,
        }
    }
}

/// Recover the output of an already-completed cloud job.
///
/// Read-only with respect to the provider: one status GET, and one image GET for
/// the URL that status named. Any problem leaves the completed remote evidence
/// intact and reports why.
pub fn recover_remote_output(
    project: &ProjectState,
    adapter: ImageAdapter,
    credential: &str,
    job_id: &str,
    remote: &crate::image_adapters::RemoteJob,
    allow_http: bool,
) -> Result<RecoveryReport, ImageError> {
    if adapter == ImageAdapter::OpenAi {
        return Ok(RecoveryReport::refused(
            "unsupported",
            "OpenAI Images returns inline data during generation and has no status endpoint to recover from",
        ));
    }
    if remote.status_url.is_none() {
        return Ok(RecoveryReport::refused(
            "unsupported",
            "no provider status URL was recorded, so the result cannot be fetched",
        ));
    }

    let body =
        fetch_status_body_at(adapter, remote, credential, allow_http).map_err(ImageError::Http)?;
    match adapter.parse_poll(&body)? {
        QueueState::Queued { .. } | QueueState::Running => {
            return Ok(RecoveryReport::refused(
                "remote_running",
                "the provider still has this job, so there is no output yet",
            ));
        }
        QueueState::Failed(message) => {
            return Ok(RecoveryReport::refused("remote_failed", message));
        }
        QueueState::Cancelled => {
            return Ok(RecoveryReport::refused(
                "remote_cancelled",
                "the provider reports this job cancelled",
            ));
        }
        QueueState::Succeeded => {}
    }

    let output = match adapter.parse_response(&body) {
        Ok(output) => output,
        // Both adapters reject an empty output list; for recovery that is a real
        // answer ("completed, but nothing to fetch"), not a broken response.
        Err(ImageError::Malformed(message))
            if message.contains("no image") || message.contains("no output") =>
        {
            return Ok(RecoveryReport::refused("no_output", message));
        }
        Err(error) => return Err(error),
    };
    if output.images.is_empty() {
        return Ok(RecoveryReport::refused(
            "no_output",
            "the provider reports completion but returned no image",
        ));
    }

    // Only the first image is recovered: the product treats variant 1 as the
    // concept, and downloading a whole batch would multiply provider traffic.
    let mut images = output.images;
    let first = images.remove(0);
    let source_url = match &first {
        crate::image_adapters::AdapterImage::Remote { url } => Some(url.clone()),
        crate::image_adapters::AdapterImage::Inline { .. } => None,
    };
    let bytes = resolve_output(
        crate::image_adapters::AdapterOutput {
            images: vec![first],
            model: None,
            seed: None,
            width: None,
            height: None,
        },
        |url| download_image(adapter, url, allow_http).map_err(ImageError::Http),
    )?
    .into_iter()
    .next()
    .ok_or_else(|| ImageError::Malformed("the provider returned no image bytes".into()))?;

    let decoded = image::load_from_memory(&bytes)
        .map_err(|_| ImageError::Malformed("the provider image could not be decoded".into()))?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return Err(ImageError::Malformed("the provider image is empty".into()));
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(ImageError::Malformed(format!(
            "the provider image is {width}x{height}, larger than the {MAX_DIMENSION}px limit"
        )));
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ImageError::Malformed(
            "the provider image exceeds the pixel limit".into(),
        ));
    }
    let format = image::guess_format(&bytes)
        .map_err(|_| ImageError::Malformed("the provider image format is not recognised".into()))?;
    let extension = extension(format)?;
    let checksum = format!("{:x}", Sha256::digest(&bytes));

    // Last check before anything is written: a cancellation that arrived while
    // the bytes were downloading must not leave a recovered file or an asset.
    if job_cancelled(project, job_id) {
        return Ok(RecoveryReport::refused(
            "cancelled",
            "this job was cancelled while its output was being recovered, so nothing was kept",
        ));
    }

    let directory = project.root.join("recovered");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{job_id}.{extension}"));
    std::fs::write(&path, &bytes)?;
    let canonical = dunce::canonicalize(&path)?;

    Ok(RecoveryReport {
        state: "recovered",
        detail: format!(
            "recovered a {width}x{height} {extension} image ({} bytes) from the provider",
            bytes.len()
        ),
        path: Some(canonical),
        checksum: Some(checksum),
        width,
        height,
        source_url,
    })
}

/// Register a recovered file as a real image asset, awaiting approval.
///
/// Uses the same `assets`/`asset_approvals` tables the rest of NEXORA uses.
/// Registration is idempotent: the asset id is derived from the job, so a
/// repeated recovery updates the one row instead of adding another. The row is
/// written only after the file exists and has been validated, and `source_type`
/// stays `generated` so the existing Hunyuan handoff still requires an approved
/// approval record — a recovered image can never reach 3D unreviewed.
pub fn register_recovered_asset(
    project: &ProjectState,
    job_id: &str,
    report: &mut RecoveryReport,
) -> Result<String, ImageError> {
    let (Some(path), Some(checksum)) = (report.path.clone(), report.checksum.clone()) else {
        return Err(ImageError::Malformed(
            "only a validated file can be registered as an asset".into(),
        ));
    };
    if !path.exists() {
        return Err(ImageError::Malformed(
            "the recovered file is missing, so no asset was registered".into(),
        ));
    }
    if job_cancelled(project, job_id) {
        // The staged file is removed too: a cancelled job keeps no output.
        let _ = std::fs::remove_file(&path);
        return Err(ImageError::Malformed(
            "this job was cancelled, so its image was not registered".into(),
        ));
    }
    let extension = path
        .extension()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "png".into());
    // A recovered job id is a canonical UUID, and the 3D handoff only accepts
    // canonical ids in `sourceAssetId`. Reusing it as the asset id keeps the
    // recovered image eligible for handoff without inventing a second identity;
    // a non-UUID job id keeps the prefixed form and simply stays ineligible.
    let asset_id = if uuid::Uuid::parse_str(job_id).is_ok() {
        job_id.to_string()
    } else {
        format!("recovered-{job_id}")
    };
    let filename = format!("recovered-{job_id}.{extension}");
    // The 3D handoff only accepts a master inside `assets/masters`, so the
    // validated file is moved there instead of staying in `recovered/`. Moving
    // (not copying) keeps exactly one file per asset.
    let masters = project.root.join("assets").join("masters");
    std::fs::create_dir_all(&masters).map_err(ImageError::Io)?;
    let master_path = masters.join(&filename);
    let moved_new_file = path != master_path;
    if moved_new_file {
        std::fs::rename(&path, &master_path)
            .or_else(|_| std::fs::copy(&path, &master_path).map(|_| ()))
            .map_err(ImageError::Io)?;
        if path.exists() && path != master_path {
            let _ = std::fs::remove_file(path);
        }
    }
    // The asset now lives in the masters directory; report the real location so
    // the provenance record and the command's answer cannot point at a moved file.
    report.path = Some(master_path.clone());
    let file_size = std::fs::metadata(&master_path)?.len() as i64;
    let project_id = project.manifest.project_id.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);

    // If the database refuses the row, the file that was just promoted must go
    // with it: an asset-less master is an orphan, not a recovery. A repeat
    // registration updates an existing row, so its master is left alone.
    let rollback_master = |error: String| {
        if moved_new_file {
            let _ = std::fs::remove_file(&master_path);
        }
        ImageError::Malformed(format!("asset registration failed: {error}"))
    };

    let mut db = project.db.lock().unwrap();
    let tx = db
        .transaction()
        .map_err(|error| rollback_master(error.to_string()))?;
    tx.execute(
        "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, image_width, image_height, image_format, has_alpha, processing_status) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,'ready','generated','image',?8,?9,?10,?11,'needs_review') \
         ON CONFLICT(asset_id) DO UPDATE SET managed_master_path=excluded.managed_master_path, file_size=excluded.file_size, checksum=excluded.checksum, image_width=excluded.image_width, image_height=excluded.image_height, image_format=excluded.image_format, imported_at_ms=excluded.imported_at_ms",
        rusqlite::params![
            asset_id,
            project_id,
            filename,
            master_path.to_string_lossy(),
            file_size,
            checksum,
            now,
            report.width as i64,
            report.height as i64,
            extension,
            0_i64,
        ],
    )
    .map_err(|error| rollback_master(error.to_string()))?;
    // Approval stays pending: recovery never approves an image, and the row is
    // only inserted once (an existing decision, e.g. approved, is preserved).
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, created_at_ms, updated_at_ms) \
         VALUES (?1,'pending',?2,?2) ON CONFLICT(asset_id) DO NOTHING",
        rusqlite::params![asset_id, now],
    )
    .map_err(|error| rollback_master(error.to_string()))?;
    tx.commit()
        .map_err(|error| rollback_master(error.to_string()))?;
    Ok(asset_id)
}

/// True only for addresses that are publicly routable. Rejects loopback,
/// private, link-local, multicast, unspecified, reserved and IPv4-mapped IPv6
/// forms, so a redirect or DNS answer cannot aim the download at the machine.
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.octets()[0] == 0
                || v4.octets()[0] >= 240)
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(std::net::IpAddr::V4(mapped));
            }
            let segments = v6.segments();
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // unique-local fc00::/7
                || (segments[0] & 0xfe00) == 0xfc00
                // link-local fe80::/10
                || (segments[0] & 0xffc0) == 0xfe80
                // documentation 2001:db8::/32
                || (segments[0] == 0x2001 && segments[1] == 0x0db8))
        }
    }
}

fn extension(format: image::ImageFormat) -> Result<&'static str, ImageError> {
    match format {
        image::ImageFormat::Png => Ok("png"),
        image::ImageFormat::Jpeg => Ok("jpg"),
        image::ImageFormat::WebP => Ok("webp"),
        _ => Err(ImageError::Malformed(
            "the provider image format is not one NEXORA stores".into(),
        )),
    }
}

fn fetch_status_body_at(
    adapter: ImageAdapter,
    remote: &crate::image_adapters::RemoteJob,
    credential: &str,
    allow_http: bool,
) -> Result<Vec<u8>, String> {
    if allow_http {
        crate::image_adapters::fetch_status_body_at(adapter, remote, credential, true)
    } else {
        fetch_status_body(adapter, remote, credential)
    }
}

/// Fetch one provider image with the same URL policy the rest of the app uses.
///
/// Redirects are refused outright rather than followed: a redirect is the
/// cheapest way to move a download to an address the allowlist never approved.
/// Whether the job was asked to stop. A cancelled job must not have its remote
/// output promoted into the library: the user already withdrew that work.
fn job_cancelled(project: &ProjectState, job_id: &str) -> bool {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
        [job_id],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(false)
}

fn download_image(adapter: ImageAdapter, url: &str, allow_http: bool) -> Result<Vec<u8>, String> {
    download_image_with(adapter, url, allow_http, DOWNLOAD_TIMEOUT)
}

fn download_image_with(
    adapter: ImageAdapter,
    url: &str,
    allow_http: bool,
    timeout: std::time::Duration,
) -> Result<Vec<u8>, String> {
    if !allowed_remote_url(adapter, url, allow_http) {
        return Err("the provider image URL is not an approved provider address".into());
    }
    // A hostname allowlist alone is not enough: an allowlisted name can resolve
    // to loopback or a private range. Every resolved address must be publicly
    // routable before a single byte is requested. `allow_http` is the loopback
    // transport used by tests, so the check is skipped only there.
    // The validated address is also the address the connection uses: reqwest's
    // per-host resolver override pins the socket target, so a second DNS answer
    // cannot swap in a private address between the check and the connect. The URL
    // still carries the original hostname, which keeps the Host header and TLS
    // certificate/SNI validation unchanged.
    let mut pinned: Option<(String, std::net::SocketAddr)> = None;
    if !allow_http {
        let parsed = reqwest::Url::parse(url)
            .map_err(|_| "the provider image URL is not a valid URL".to_string())?;
        let host = parsed
            .host_str()
            .map(str::to_string)
            .ok_or_else(|| "the provider image URL has no host".to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addresses: Vec<std::net::IpAddr> =
            std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port))
                .map_err(|_| "the provider host could not be resolved".to_string())?
                .map(|address| address.ip())
                .collect();
        if addresses.is_empty() {
            return Err("the provider host resolved to no address".into());
        }
        if let Some(unsafe_address) = addresses.iter().find(|ip| !is_public_ip(**ip)) {
            return Err(format!(
                "the provider image host resolves to a non-public address ({unsafe_address})"
            ));
        }
        pinned = Some((host, std::net::SocketAddr::new(addresses[0], port)));
    }
    let mut builder = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(timeout);
    if let Some((host, address)) = pinned {
        builder = builder.resolve(&host, address);
    }
    let client = builder
        .build()
        .map_err(|_| "could not create an HTTP client".to_string())?;
    let response = client
        .get(url)
        .send()
        .map_err(|_| "the provider image could not be downloaded".to_string())?;
    let status = response.status();
    if status.is_redirection() {
        return Err("the provider image URL redirected; redirects are not followed".into());
    }
    if !status.is_success() {
        return Err(format!("the provider image returned HTTP {status}"));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_IMAGE_BYTES)
    {
        return Err("the provider image is larger than the allowed size".into());
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "the provider image could not be read".to_string())?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err("the provider image is larger than the allowed size".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn response(status: &str, content_type: &str, body: &[u8], extra: &str) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Serve one response per connection; returns the port.
    fn serve(responses: Vec<Vec<u8>>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for payload in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(&payload);
            }
        });
        port
    }

    fn png_bytes() -> Vec<u8> {
        let mut image = image::RgbaImage::new(8, 6);
        for pixel in image.pixels_mut() {
            *pixel = image::Rgba([12, 200, 90, 255]);
        }
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    fn remote(status_url: String) -> crate::image_adapters::RemoteJob {
        crate::image_adapters::RemoteJob {
            provider_id: crate::image_adapters::REPLICATE_PROVIDER_ID.into(),
            remote_id: "pred-1".into(),
            status_url: Some(status_url),
            result_url: None,
            cancel_url: None,
            submitted_at_ms: 0,
            cancellable: false,
        }
    }

    /// Start a server that answers the status query with a completed Replicate
    /// payload naming its own image endpoint, then answers that download.
    fn completed_with_image(png: &[u8]) -> u16 {
        completed_with_body(png, "image/png")
    }

    /// Same completed status document, but the image endpoint answers with the
    /// given body and content type so a bad response can be exercised.
    fn completed_with_body(body: &[u8], content_type: &str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status_body =
            format!(r#"{{"status":"succeeded","output":["http://127.0.0.1:{port}/out.png"]}}"#);
        let status = response("200 OK", "application/json", status_body.as_bytes(), "");
        let image = response("200 OK", content_type, body, "");
        std::thread::spawn(move || {
            for payload in [status, image] {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(&payload);
            }
        });
        port
    }

    #[test]
    fn a_completed_job_downloads_decodes_and_checksums_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Test").unwrap();
        let png = png_bytes();
        let port = completed_with_image(&png);

        let report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            "11111111-1111-4111-8111-111111111111",
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .expect("recovery should succeed");

        assert_eq!(report.state, "recovered", "{}", report.detail);
        assert_eq!((report.width, report.height), (8, 6));
        let expected = format!("{:x}", Sha256::digest(&png));
        assert_eq!(report.checksum.as_deref(), Some(expected.as_str()));
        assert_eq!(
            report.source_url.as_deref(),
            Some(format!("http://127.0.0.1:{port}/out.png").as_str())
        );
        let path = report.path.clone().expect("a staged file");
        assert!(path.exists());
        // Idempotency: recovering the same job reuses the same file name.
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("11111111-1111-4111-8111-111111111111")
        );
        let decoded = image::open(&path).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 6));

        // The validated file must become a real asset awaiting approval, through
        // the same tables ordinary assets use.
        let mut report = report;
        let asset_id = register_recovered_asset(
            &project,
            "11111111-1111-4111-8111-111111111111",
            &mut report,
        )
        .expect("registration should succeed");
        // The asset now lives in the masters directory the 3D handoff reads.
        assert!(
            report
                .path
                .as_ref()
                .is_some_and(|path| path.starts_with(project.root.join("assets").join("masters")))
        );
        // Repeating recovery must update that one asset, not add another.
        let again = register_recovered_asset(
            &project,
            "11111111-1111-4111-8111-111111111111",
            &mut report,
        )
        .expect("repeat registration should succeed");
        assert_eq!(asset_id, again);

        let db = project.db.lock().unwrap();
        let (rows, status, kind, checksum, width, height, approval): (
            i64,
            String,
            String,
            String,
            i64,
            i64,
            String,
        ) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets WHERE asset_id=?1), a.status, a.media_kind, a.checksum, a.image_width, a.image_height, (SELECT status FROM asset_approvals WHERE asset_id=a.asset_id) FROM assets a WHERE a.asset_id=?1",
                [&asset_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(rows, 1, "a repeat recovery must not duplicate the asset");
        assert_eq!(status, "ready");
        assert_eq!(kind, "image");
        assert_eq!(checksum, expected);
        assert_eq!((width, height), (8, 6));
        assert_eq!(approval, "pending", "recovery must never auto-approve");
        drop(db);

        // Review gate: the recovered image is pending, so the real handoff gate
        // refuses it, and approval is what unlocks it.
        let request = crate::hunyuan_generation::HunyuanGenerationRequest {
            schema_version: 1,
            mode: crate::hunyuan_generation::HunyuanMode::ImageTo3d,
            prompt: "recovered concept".into(),
            negative_prompt: None,
            source_asset_id: Some(asset_id.clone()),
            profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
            quality: "draft".into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: None,
        };
        let request = request.normalize().unwrap();
        assert!(
            crate::hunyuan_generation::resolve_source(&project, &request).is_err(),
            "a pending recovered image must not reach 3D"
        );
        crate::jobs::approve_image_asset(&project, &asset_id, None).unwrap();
        assert!(
            crate::hunyuan_generation::resolve_source(&project, &request).is_ok(),
            "an approved recovered image must be eligible for the handoff"
        );
        let decision: String = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT status FROM asset_approvals WHERE asset_id=?1",
                [&asset_id],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(decision, "approved");
    }

    /// Insert the job row the cancellation guard reads.
    fn seed_job(project: &ProjectState, job_id: &str, cancelled: bool) {
        let db = project.db.lock().unwrap();
        db.execute(
            "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,cancellation_requested) VALUES (?1,'image.generate','completed','{}',1,1,1,3,?2)",
            rusqlite::params![job_id, cancelled as i64],
        )
        .unwrap();
    }

    fn recovered_dir(project: &ProjectState) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(project.root.join("recovered"))
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_timed_out_download_is_refused() {
        // Accept the connection, then answer nothing at all.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_secs(3));
                drop(stream);
            }
        });
        let error = download_image_with(
            ImageAdapter::Replicate,
            &format!("http://127.0.0.1:{port}/out.png"),
            true,
            std::time::Duration::from_millis(250),
        )
        .unwrap_err();
        assert!(
            error.contains("could not be downloaded"),
            "timeout should be reported as a download failure: {error}"
        );
    }

    #[test]
    fn empty_invalid_and_oversized_images_never_reach_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Failures").unwrap();
        let job = "33333333-3333-4333-8333-333333333333";
        seed_job(&project, job, false);

        for (label, body, content_type) in [
            ("empty", Vec::new(), "image/png"),
            ("html", b"<html>not an image</html>".to_vec(), "text/html"),
            ("garbage", b"not a png at all".to_vec(), "image/png"),
        ] {
            let port = completed_with_body(&body, content_type);
            let result = recover_remote_output(
                &project,
                ImageAdapter::Replicate,
                "test-key",
                job,
                &remote(format!("http://127.0.0.1:{port}/status")),
                true,
            );
            assert!(result.is_err(), "{label} must be refused");
            assert!(
                recovered_dir(&project).is_empty(),
                "{label} must not leave a staged file"
            );
        }

        // A declared size above the cap is refused before the body is buffered.
        let oversized = vec![0u8; (MAX_IMAGE_BYTES + 1024) as usize];
        let port = completed_with_body(&oversized, "image/png");
        let result = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        );
        assert!(result.is_err(), "an oversized image must be refused");
        assert!(recovered_dir(&project).is_empty());

        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((assets, approvals), (0, 0), "no asset or review may appear");
    }

    #[test]
    fn a_cancelled_job_never_keeps_its_recovered_output() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Cancel").unwrap();
        let job = "44444444-4444-4444-8444-444444444444";
        seed_job(&project, job, true);
        let png = png_bytes();
        let port = completed_with_image(&png);

        let mut report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "cancelled", "{}", report.detail);
        assert!(report.path.is_none());
        assert!(
            recovered_dir(&project).is_empty(),
            "a cancelled recovery keeps no file"
        );
        assert!(register_recovered_asset(&project, job, &mut report).is_err());
        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (assets, approvals),
            (0, 0),
            "cancellation must block promotion"
        );
    }

    #[test]
    fn cancellation_arriving_before_promotion_blocks_the_asset() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Promote Cancel").unwrap();
        let job = "55555555-5555-4555-8555-555555555555";
        seed_job(&project, job, false);
        let png = png_bytes();
        let port = completed_with_image(&png);
        let mut report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "recovered");
        // Cancel after the download but before the promotion.
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET cancellation_requested=1 WHERE job_id=?1",
                [job],
            )
            .unwrap();
        assert!(register_recovered_asset(&project, job, &mut report).is_err());
        assert!(
            recovered_dir(&project).is_empty(),
            "the staged file must be removed with the refused promotion"
        );
        let master = project
            .root
            .join("assets/masters")
            .join(format!("recovered-{job}.png"));
        assert!(!master.exists(), "no master may be left behind");
        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((assets, approvals), (0, 0), "no asset or review row");
    }

    #[test]
    fn a_failed_registration_leaves_no_orphan_master() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery DB Failure").unwrap();
        let job = "66666666-6666-4666-8666-666666666666";
        seed_job(&project, job, false);
        let png = png_bytes();
        let port = completed_with_image(&png);
        let mut report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "recovered");

        // Make the assets insert fail exactly as a database error would.
        project
            .db
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_asset_insert BEFORE INSERT ON assets BEGIN SELECT RAISE(ABORT,'simulated failure'); END;",
            )
            .unwrap();
        let error = register_recovered_asset(&project, job, &mut report).unwrap_err();
        assert!(
            error.to_string().contains("asset registration failed"),
            "{error}"
        );
        let master = project
            .root
            .join("assets/masters")
            .join(format!("recovered-{job}.png"));
        assert!(
            !master.exists(),
            "a failed registration must not leave a master file"
        );
        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((assets, approvals), (0, 0), "no half-written asset");
    }

    /// Recovery downloaded the image, the user cancelled through the real
    /// command, and only then did promotion run. Cancelling a completed job must
    /// therefore be recorded and must stop the asset from appearing.
    #[test]
    fn a_cancel_after_download_blocks_promotion() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recover Cancel Race").unwrap();
        let job = "77777777-7777-4777-8777-777777777777";
        seed_job(&project, job, false);
        // The provider really finished this job.
        project
            .db
            .lock()
            .unwrap()
            .execute("UPDATE jobs SET status='completed' WHERE job_id=?1", [job])
            .unwrap();
        let png = png_bytes();
        let port = completed_with_image(&png);

        let mut report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "recovered");
        assert!(report.path.as_ref().is_some_and(|path| path.exists()));

        // Real cancellation path, exactly as the Dashboard calls it.
        crate::jobs::request_cancellation(&project, job).unwrap();
        let cancelled: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
                [job],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cancelled, 1, "cancellation must be persisted");
        let events: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type='cancellation_requested'",
                [job],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(events, 1, "cancellation is recorded as its own event");

        // Promotion runs after the cancel and must refuse.
        assert!(register_recovered_asset(&project, job, &mut report).is_err());
        assert!(
            recovered_dir(&project).is_empty(),
            "no staged file may survive the refused promotion"
        );
        let master = project
            .root
            .join("assets/masters")
            .join(format!("recovered-{job}.png"));
        assert!(
            !master.exists(),
            "no master may survive the refused promotion"
        );
        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((assets, approvals), (0, 0), "no asset or review row");
        let after: String = db
            .query_row("SELECT status FROM jobs WHERE job_id=?1", [job], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(after, "completed", "cancelling does not rewrite history");
    }

    /// Two registration attempts racing after a cancel: both are refused, so a
    /// duplicate recovery cannot sneak an asset in behind the first refusal.
    #[test]
    fn a_duplicate_promotion_after_cancel_is_also_refused() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recover Cancel Twice").unwrap();
        let job = "88888888-8888-4888-8888-888888888888";
        seed_job(&project, job, false);
        project
            .db
            .lock()
            .unwrap()
            .execute("UPDATE jobs SET status='completed' WHERE job_id=?1", [job])
            .unwrap();
        let png = png_bytes();
        let port = completed_with_image(&png);
        let mut report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        crate::jobs::request_cancellation(&project, job).unwrap();
        assert!(register_recovered_asset(&project, job, &mut report).is_err());
        assert!(register_recovered_asset(&project, job, &mut report).is_err());
        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((assets, approvals), (0, 0));
    }

    fn completed_job(project: &ProjectState, job: &str) {
        seed_job(project, job, false);
        project
            .db
            .lock()
            .unwrap()
            .execute("UPDATE jobs SET status='completed' WHERE job_id=?1", [job])
            .unwrap();
    }

    fn counts(project: &ProjectState) -> (i64, i64) {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT (SELECT COUNT(*) FROM assets), (SELECT COUNT(*) FROM asset_approvals)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    fn cancel_flag(project: &ProjectState, job: &str) -> i64 {
        project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
                [job],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// Both operations run on real threads and meet at the promotion decision.
    ///
    /// The winner is not fixed — whichever transaction commits first decides —
    /// but the outcome must be one coherent state: either the cancel landed
    /// before promotion and nothing exists, or promotion landed first and a
    /// pending asset exists. In both cases the cancellation is persisted exactly
    /// once and the job's completed history is untouched.
    #[test]
    fn recovery_and_cancellation_contend_on_two_threads() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recover Cancel Threads").unwrap();
        let job = "99999999-9999-4999-8999-999999999999";
        completed_job(&project, job);
        let png = png_bytes();
        let port = completed_with_image(&png);

        let start = std::sync::Barrier::new(2);
        let (recovered_ok, cancelled_ok) = std::thread::scope(|scope| {
            let recovering = scope.spawn(|| {
                let mut report = recover_remote_output(
                    &project,
                    ImageAdapter::Replicate,
                    "test-key",
                    job,
                    &remote(format!("http://127.0.0.1:{port}/status")),
                    true,
                )
                .unwrap();
                start.wait();
                register_recovered_asset(&project, job, &mut report).is_ok()
            });
            let cancelling = scope.spawn(|| {
                start.wait();
                crate::jobs::request_cancellation(&project, job).is_ok()
            });
            (recovering.join().unwrap(), cancelling.join().unwrap())
        });
        assert!(cancelled_ok, "the real cancellation path must not fail");
        assert_eq!(cancel_flag(&project, job), 1, "cancellation must persist");

        let (assets, approvals) = counts(&project);
        let master = project
            .root
            .join("assets/masters")
            .join(format!("recovered-{job}.png"));
        if recovered_ok {
            // Promotion committed first: the asset is real and pending review.
            assert_eq!(
                (assets, approvals),
                (1, 1),
                "a promoted image has one review row"
            );
            assert!(master.exists(), "the promoted master must exist");
            assert!(
                recovered_dir(&project).is_empty(),
                "a promoted image leaves no staged copy"
            );
            let decision: String = project
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT status FROM asset_approvals WHERE asset_id=?1",
                    [job],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(decision, "pending", "recovery never auto-approves");
        } else {
            // Cancellation won: nothing was staged or promoted.
            assert_eq!((assets, approvals), (0, 0), "no asset or review row");
            assert!(!master.exists(), "no master may exist");
            assert!(
                recovered_dir(&project).is_empty(),
                "no staged file may exist"
            );
        }

        let events: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type='cancellation_requested'",
                [job],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(events, 1, "the cancellation event is recorded exactly once");
        let status: String = project
            .db
            .lock()
            .unwrap()
            .query_row("SELECT status FROM jobs WHERE job_id=?1", [job], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(status, "completed", "cancelling does not rewrite history");
    }

    /// Deterministic ordering on two threads: the cancel thread commits and
    /// signals; the promotion thread only starts afterwards and must refuse.
    #[test]
    fn a_promotion_thread_started_after_the_cancel_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recover Cancel Ordered").unwrap();
        let job = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        completed_job(&project, job);
        let png = png_bytes();
        let port = completed_with_image(&png);

        let mut report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "recovered");

        let (signal_cancel, wait_for_cancel) = std::sync::mpsc::channel::<()>();
        let project_ref = &project;
        let promoted = std::thread::scope(|scope| {
            let promotion = scope.spawn(move || {
                wait_for_cancel.recv().unwrap();
                let mut report = report;
                register_recovered_asset(project_ref, job, &mut report).is_ok()
            });
            crate::jobs::request_cancellation(&project, job).unwrap();
            signal_cancel.send(()).unwrap();
            promotion.join().unwrap()
        });
        assert!(
            !promoted,
            "promotion after a committed cancel must be refused"
        );
        assert_eq!(counts(&project), (0, 0));
        let master = project
            .root
            .join("assets/masters")
            .join(format!("recovered-{job}.png"));
        assert!(!master.exists(), "no orphan master");
        assert!(recovered_dir(&project).is_empty(), "no orphan staged file");
        assert_eq!(cancel_flag(&project, job), 1);
    }

    /// Two registrations of the same recovered job at the same time must still
    /// leave exactly one asset and one approval.
    #[test]
    fn concurrent_registration_keeps_one_asset() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Race").unwrap();
        let png = png_bytes();
        let port = completed_with_image(&png);
        let job = "22222222-2222-4222-8222-222222222222";
        let report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            job,
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "recovered");
        let shared = std::sync::Arc::new(std::sync::Mutex::new(report));
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let shared = std::sync::Arc::clone(&shared);
                let project = &project;
                scope.spawn(move || {
                    let mut report = shared.lock().unwrap();
                    register_recovered_asset(project, job, &mut report)
                        .expect("registration should not fail under a race");
                });
            }
        });
        let db = project.db.lock().unwrap();
        let (assets, approvals): (i64, i64) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM assets WHERE asset_id=?1), (SELECT COUNT(*) FROM asset_approvals WHERE asset_id=?1)",
                [job.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            assets, 1,
            "a concurrent recovery must not duplicate the asset"
        );
        assert_eq!(
            approvals, 1,
            "a concurrent recovery must not duplicate review"
        );
    }

    #[test]
    fn a_completed_job_without_an_image_reports_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Test").unwrap();
        let port = serve(vec![response(
            "200 OK",
            "application/json",
            br#"{"status":"succeeded","output":[]}"#,
            "",
        )]);
        let report = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            "22222222-2222-4222-8222-222222222222",
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap();
        assert_eq!(report.state, "no_output");
        assert!(report.path.is_none());
    }

    #[test]
    fn a_redirecting_image_url_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Test").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body =
            format!(r#"{{"status":"succeeded","output":["http://127.0.0.1:{port}/out.png"]}}"#);
        let status = response("200 OK", "application/json", body.as_bytes(), "");
        let redirect = response(
            "302 Found",
            "text/plain",
            b"",
            "Location: https://evil.example/out.png\r\n",
        );
        std::thread::spawn(move || {
            for payload in [status, redirect] {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(&payload);
            }
        });
        let error = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            "33333333-3333-4333-8333-333333333333",
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("redirect"),
            "unexpected: {error}"
        );
    }

    #[test]
    fn a_corrupt_image_is_rejected_and_nothing_is_staged() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Test").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body =
            format!(r#"{{"status":"succeeded","output":["http://127.0.0.1:{port}/out.png"]}}"#);
        let status = response("200 OK", "application/json", body.as_bytes(), "");
        let corrupt = response("200 OK", "image/png", b"this is not an image", "");
        std::thread::spawn(move || {
            for payload in [status, corrupt] {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(&payload);
            }
        });
        let error = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            "44444444-4444-4444-8444-444444444444",
            &remote(format!("http://127.0.0.1:{port}/status")),
            true,
        )
        .unwrap_err();
        assert!(error.to_string().contains("decode"), "unexpected: {error}");
        let staged = dir.path().join("recovered");
        let count = std::fs::read_dir(&staged)
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(count, 0, "a rejected image must not be staged");
    }

    #[test]
    fn only_public_destinations_are_accepted() {
        use std::net::IpAddr;
        for blocked in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.4.2",
            "192.168.1.10",
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                !is_public_ip(blocked.parse::<IpAddr>().unwrap()),
                "{blocked} must not be treated as public"
            );
        }
        for allowed in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
            assert!(
                is_public_ip(allowed.parse::<IpAddr>().unwrap()),
                "{allowed} should be allowed"
            );
        }
    }

    #[test]
    fn an_unapproved_status_host_is_never_contacted() {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Recovery Test").unwrap();
        let error = recover_remote_output(
            &project,
            ImageAdapter::Replicate,
            "test-key",
            "55555555-5555-4555-8555-555555555555",
            &remote("http://127.0.0.1:9/status".into()),
            false,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("status URL"),
            "unexpected: {error}"
        );
    }
}
