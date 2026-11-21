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
fn download_image(adapter: ImageAdapter, url: &str, allow_http: bool) -> Result<Vec<u8>, String> {
    if !allowed_remote_url(adapter, url, allow_http) {
        return Err("the provider image URL is not an approved provider address".into());
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(DOWNLOAD_TIMEOUT)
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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body =
            format!(r#"{{"status":"succeeded","output":["http://127.0.0.1:{port}/out.png"]}}"#);
        let status = response("200 OK", "application/json", body.as_bytes(), "");
        let image = response("200 OK", "image/png", png, "");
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
        let path = report.path.expect("a staged file");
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
