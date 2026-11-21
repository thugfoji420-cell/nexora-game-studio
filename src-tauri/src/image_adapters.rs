//! Shared image-adapter contract and the cloud text-to-image adapters that are
//! implemented against their providers' official HTTP APIs.
//!
//! Why this sits beside `image_generation` instead of replacing it: the local
//! Automatic1111 engine and the Gemini (Nano Banana) provider already run
//! through a real job pipeline (admission, GPU guard, staging, best-of-N,
//! promotion, approval). This module gives the *cloud* side a provider-neutral
//! contract — request serialization, queue/status handling, result parsing,
//! error classification and an explicit capability/status record — so a new
//! image provider is added by describing its HTTP shape, not by editing the
//! pipeline.
//!
//! Honesty rules encoded here:
//! - An adapter never claims a capability its HTTP shape cannot express. The
//!   booleans in [`AdapterCapabilities`] are the only capabilities the UI is
//!   allowed to advertise, and `negative_prompt`, `progress` (true
//!   percentage), `inpainting`, `upscaling`, `image_to_image` are spelled out
//!   so a missing one is visible rather than implied.
//! - Adapters are pure planning/parsing: [`ImageAdapter::build_request`] and
//!   the `parse_*` methods do no I/O, so every shape below is unit-tested
//!   against the documented JSON without a network call. Result URLs are
//!   fetched only through the injected closure in [`resolve_output`], which is
//!   also tested with a fake fetcher.
//! - Nothing in this module reports a provider as callable. Registry status
//!   comes from the capability registry; these adapters stay at
//!   `http_transport_tested` until a credentialed live generation proves
//!   otherwise.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::image_generation::{ImageError, ImageGenerationRequest};

pub const OPENAI_PROVIDER_ID: &str = "cloud.openai";
pub const FAL_PROVIDER_ID: &str = "cloud.fal";
pub const REPLICATE_PROVIDER_ID: &str = "cloud.replicate";

/// Credential environment variables. Both fal (`FAL_KEY`) and Replicate
/// (`REPLICATE_API_TOKEN`) document these names; OpenAI uses the standard
/// `OPENAI_API_KEY`. Values are only ever read by the caller and sent in a
/// header — never logged, stored or serialized into a job payload.
pub const OPENAI_API_KEY_ENV: &str = "OPENAI_API_KEY";
pub const FAL_API_KEY_ENV: &str = "FAL_KEY";
pub const REPLICATE_API_TOKEN_ENV: &str = "REPLICATE_API_TOKEN";

const MAX_INLINE_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REMOTE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Which generation paths an adapter actually implements. Only text-to-image
/// exists today, and the enum says so instead of a free-form string list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageModality {
    TextToImage,
}

/// Billing shape, when it is known. `Unknown` is deliberately distinct from
/// free: Smart Auto must never treat unknown pricing as free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CostClass {
    Unknown,
    PaidPerImage,
}

/// The capabilities an adapter genuinely implements. Every field is checked by
/// `capability_is_implemented` in tests, so a documented-but-unsupported
/// feature cannot leak into the picker.
#[derive(Clone, Debug, PartialEq)]
pub struct AdapterCapabilities {
    pub modalities: Vec<ImageModality>,
    pub negative_prompt: bool,
    pub output_count: bool,
    pub seed: bool,
    pub steps: bool,
    pub guidance: bool,
    pub quality: bool,
    /// Real percentage progress. Queue position is not progress, so the queue
    /// adapters report `false` here and expose `queue_status` instead.
    pub progress: bool,
    pub queue_status: bool,
    pub cancellation: bool,
    pub cost: CostClass,
}

impl AdapterCapabilities {
    /// Text-to-image only, with the options that are expressed in the request
    /// body. Providers keep their own truthful row of booleans.
    fn text_to_image(cost: CostClass) -> Self {
        Self {
            modalities: vec![ImageModality::TextToImage],
            negative_prompt: false,
            output_count: false,
            seed: false,
            steps: false,
            guidance: false,
            quality: false,
            progress: false,
            queue_status: false,
            cancellation: false,
            cost,
        }
    }
}

/// Where an adapter stands. `TransportTested` is the honest ceiling for an
/// adapter that has never produced a real, billed image in this app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterStatus {
    /// Implemented against the official schema and covered by mocked tests,
    /// but never exercised live (no credential, or paid calls not authorized).
    TransportTested,
    /// A credential is present, but no live generation has been recorded yet.
    ConfiguredNotLiveVerified,
}

impl AdapterStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::TransportTested => {
                "implemented / HTTP transport + mock execution tested — live generation not verified"
            }
            Self::ConfiguredNotLiveVerified => {
                "credential configured — live generation not verified"
            }
        }
    }
}

/// A provider-neutral HTTP request. Adapters produce these; the transport stays
/// in the caller so planning and parsing are testable without a socket.
#[derive(Clone, Debug, PartialEq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
}

/// One decoded or pending image in a provider response.
#[derive(Clone, Debug, PartialEq)]
pub enum AdapterImage {
    Inline { bytes: Vec<u8> },
    Remote { url: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdapterOutput {
    pub images: Vec<AdapterImage>,
    pub model: Option<String>,
    pub seed: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Queue lifecycle shared by fal and Replicate. `Failed` carries the provider's
/// own message so the job trail does not paraphrase it.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueState {
    Queued { position: Option<u64> },
    Running,
    Succeeded,
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Submission {
    pub request_id: String,
    pub state: QueueState,
    /// Request that reads current status (queue providers only).
    pub poll: Option<HttpRequest>,
    /// Request that reads the finished result (queue providers only).
    pub result: Option<HttpRequest>,
    pub cancel: Option<HttpRequest>,
}

/// The three cloud image adapters implemented in this build. Each `model()` is
/// a documented model identifier, not an invented one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageAdapter {
    OpenAi,
    Fal,
    Replicate,
}

impl ImageAdapter {
    pub fn all() -> [Self; 3] {
        [Self::OpenAi, Self::Fal, Self::Replicate]
    }

    pub fn provider_id(self) -> &'static str {
        match self {
            Self::OpenAi => OPENAI_PROVIDER_ID,
            Self::Fal => FAL_PROVIDER_ID,
            Self::Replicate => REPLICATE_PROVIDER_ID,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI Images",
            Self::Fal => "fal.ai",
            Self::Replicate => "Replicate",
        }
    }

    /// The model this adapter submits. `gpt-image-1` was retired on
    /// 2026-10-23, so the OpenAI row uses the current documented model.
    pub fn model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-image-2.5-sunburst",
            Self::Fal => "fal-ai/flux/schnell",
            Self::Replicate => "black-forest-labs/flux-schnell",
        }
    }

    /// Environment variable holding the credential. The name is public; the
    /// value never is.
    pub fn credential_env(self) -> &'static str {
        match self {
            Self::OpenAi => OPENAI_API_KEY_ENV,
            Self::Fal => FAL_API_KEY_ENV,
            Self::Replicate => REPLICATE_API_TOKEN_ENV,
        }
    }

    pub fn capabilities(self) -> AdapterCapabilities {
        let mut capabilities = AdapterCapabilities::text_to_image(CostClass::PaidPerImage);
        capabilities.seed = true;
        match self {
            // GPT Image returns one image per request, has no negative-prompt
            // field, and has no queue: one blocking call, no cancellation.
            Self::OpenAi => {
                capabilities.quality = true;
            }
            // fal queue: multiple images, real status endpoint, cancellable.
            Self::Fal => {
                capabilities.output_count = true;
                capabilities.steps = true;
                capabilities.queue_status = true;
                capabilities.cancellation = true;
            }
            // Replicate predictions: same queue shape, cancellable, no steps
            // knob for flux-schnell beyond its fixed schedule.
            Self::Replicate => {
                capabilities.output_count = true;
                capabilities.queue_status = true;
                capabilities.cancellation = true;
            }
        }
        capabilities
    }

    /// `true` when the request asks for something this adapter does not
    /// implement. The caller turns this into a refusal instead of silently
    /// dropping the option.
    pub fn unsupported_options(self, request: &ImageGenerationRequest) -> Vec<&'static str> {
        let capabilities = self.capabilities();
        let mut unsupported = Vec::new();
        if !capabilities.negative_prompt
            && request
                .negative_prompt
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        {
            unsupported.push("negative prompt");
        }
        if !capabilities.output_count && request.output_count > 1 {
            unsupported.push("multiple images");
        }
        // `steps` is a mandatory request field, so it is never a refusal: an
        // adapter without a step knob maps it (see `effective_steps`) and the
        // caller records the effective value, not the requested one.
        unsupported
    }

    /// The step count this adapter will actually run. Adapters that expose a
    /// real step parameter return the request unchanged; the others map it to
    /// their own fidelity knob, and provenance must record this value so a
    /// render is never described as more steps than it ran.
    pub fn effective_steps(self, requested: u32) -> u32 {
        match self {
            // flux-schnell documents a 1..=4 step schedule.
            Self::Fal => requested.clamp(1, 4),
            // GPT Image and flux-schnell on Replicate expose no step count;
            // they run their own fixed schedule.
            Self::OpenAi | Self::Replicate => 0,
        }
    }

    /// Full request plan for one generation. Queue adapters return their
    /// submission request; [`Self::parse_submission`] yields the poll/result
    /// requests from the provider's own URLs.
    pub fn build_request(
        self,
        request: &ImageGenerationRequest,
        credential: &str,
    ) -> Result<HttpRequest, ImageError> {
        if credential.trim().is_empty() {
            return Err(ImageError::InvalidConfig(format!(
                "{} needs {} in the environment",
                self.display_name(),
                self.credential_env()
            )));
        }
        let unsupported = self.unsupported_options(request);
        if !unsupported.is_empty() {
            return Err(ImageError::InvalidRequest(format!(
                "{} does not implement {}",
                self.display_name(),
                unsupported.join(", ")
            )));
        }
        match self {
            Self::OpenAi => Ok(self.openai_request(request, credential)),
            Self::Fal => Ok(self.fal_request(request, credential)),
            Self::Replicate => Ok(self.replicate_request(request, credential)),
        }
    }

    fn openai_request(self, request: &ImageGenerationRequest, credential: &str) -> HttpRequest {
        let mut body = json!({
            "model": self.model(),
            "prompt": request.prompt,
            "size": openai_size(request.width, request.height),
            "n": 1,
            "output_format": "png",
        });
        // Quality is a first-class GPT Image knob; map the request's fidelity
        // signal onto it instead of pretending a step count exists.
        body["quality"] = json!(openai_quality(request.steps));
        let mut headers = BTreeMap::new();
        headers.insert(
            "authorization".to_string(),
            format!("Bearer {}", credential.trim()),
        );
        headers.insert("content-type".to_string(), "application/json".into());
        HttpRequest {
            method: "POST",
            url: "https://api.openai.com/v1/images/generations".into(),
            headers,
            body: Some(body),
        }
    }

    fn fal_request(self, request: &ImageGenerationRequest, credential: &str) -> HttpRequest {
        let body = json!({
            "prompt": request.prompt,
            "image_size": { "width": request.width, "height": request.height },
            "num_images": request.output_count,
            "seed": request.seed,
            "num_inference_steps": self.effective_steps(request.steps),
            "enable_safety_checker": true,
        });
        let mut headers = BTreeMap::new();
        headers.insert(
            "authorization".to_string(),
            format!("Key {}", credential.trim()),
        );
        headers.insert("content-type".to_string(), "application/json".into());
        HttpRequest {
            method: "POST",
            url: format!("https://queue.fal.run/{}", self.model()),
            headers,
            body: Some(body),
        }
    }

    fn replicate_request(self, request: &ImageGenerationRequest, credential: &str) -> HttpRequest {
        let mut input = json!({
            "prompt": request.prompt,
            "num_outputs": request.output_count,
            "aspect_ratio": replicate_aspect_ratio(request.width, request.height),
            "output_format": "png",
            "go_fast": true,
        });
        if let Some(seed) = request.seed {
            input["seed"] = json!(seed);
        }
        let body = json!({ "input": input });
        let mut headers = BTreeMap::new();
        headers.insert(
            "authorization".to_string(),
            format!("Bearer {}", credential.trim()),
        );
        headers.insert("content-type".to_string(), "application/json".into());
        HttpRequest {
            method: "POST",
            url: format!(
                "https://api.replicate.com/v1/models/{}/predictions",
                self.model()
            ),
            headers,
            body: Some(body),
        }
    }

    /// Parse a submission response into its queue state plus the follow-up
    /// requests the provider itself handed back. URLs are taken from the
    /// response rather than rebuilt, so a changed route cannot 404 silently.
    pub fn parse_submission(self, credential: &str, body: &[u8]) -> Result<Submission, ImageError> {
        let value: Value = serde_json::from_slice(body).map_err(|_| {
            ImageError::Malformed(format!("invalid {} submission JSON", self.display_name()))
        })?;
        match self {
            Self::OpenAi => Err(ImageError::Malformed(
                "OpenAI Images has no submission step".into(),
            )),
            Self::Fal => {
                let request_id = value
                    .get("request_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ImageError::Malformed("fal submission has no request_id".into())
                    })?
                    .to_string();
                let auth = self.authorization(credential);
                Ok(Submission {
                    request_id,
                    state: QueueState::Queued {
                        position: value.get("queue_position").and_then(Value::as_u64),
                    },
                    poll: value
                        .get("status_url")
                        .and_then(Value::as_str)
                        .map(|url| get_request(url, &auth)),
                    result: value
                        .get("response_url")
                        .and_then(Value::as_str)
                        .map(|url| get_request(url, &auth)),
                    cancel: value.get("cancel_url").and_then(Value::as_str).map(|url| {
                        HttpRequest {
                            method: "PUT",
                            url: url.to_string(),
                            headers: auth.clone(),
                            body: None,
                        }
                    }),
                })
            }
            Self::Replicate => {
                let request_id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ImageError::Malformed("Replicate prediction has no id".into()))?
                    .to_string();
                let urls = value.get("urls").cloned().unwrap_or(Value::Null);
                let auth = self.authorization(credential);
                let get = |key: &str| urls.get(key).and_then(Value::as_str).map(str::to_string);
                Ok(Submission {
                    request_id,
                    state: replicate_state(&value)?,
                    poll: get("get").map(|url| get_request(&url, &auth)),
                    // A prediction's own URL becomes the result once it
                    // succeeds, so poll and result share it.
                    result: get("get").map(|url| get_request(&url, &auth)),
                    cancel: get("cancel").map(|url| HttpRequest {
                        method: "POST",
                        url,
                        headers: auth.clone(),
                        body: None,
                    }),
                })
            }
        }
    }

    /// Parse a status/result poll. The body is the same shape for both queue
    /// providers, so one method covers both.
    pub fn parse_poll(self, body: &[u8]) -> Result<QueueState, ImageError> {
        let value: Value = serde_json::from_slice(body).map_err(|_| {
            ImageError::Malformed(format!("invalid {} status JSON", self.display_name()))
        })?;
        match self {
            Self::OpenAi => Err(ImageError::Malformed(
                "OpenAI Images has no poll step".into(),
            )),
            Self::Fal => Ok(fal_state(&value)),
            Self::Replicate => replicate_state(&value),
        }
    }

    /// Parse the finished result into images. OpenAI returns inline base64;
    /// the queue providers return URLs that [`resolve_output`] fetches.
    pub fn parse_response(self, body: &[u8]) -> Result<AdapterOutput, ImageError> {
        let value: Value = serde_json::from_slice(body).map_err(|_| {
            ImageError::Malformed(format!("invalid {} result JSON", self.display_name()))
        })?;
        match self {
            Self::OpenAi => parse_openai_result(&value),
            Self::Fal => parse_fal_result(&value),
            Self::Replicate => parse_replicate_result(&value),
        }
    }

    fn authorization(self, credential: &str) -> BTreeMap<String, String> {
        let mut headers = BTreeMap::new();
        let value = match self {
            Self::Fal => format!("Key {}", credential.trim()),
            _ => format!("Bearer {}", credential.trim()),
        };
        headers.insert("authorization".to_string(), value);
        headers
    }
}

fn get_request(url: &str, headers: &BTreeMap<String, String>) -> HttpRequest {
    HttpRequest {
        method: "GET",
        url: url.to_string(),
        headers: headers.clone(),
        body: None,
    }
}

/// GPT Image sizes are fixed; map the request's aspect onto one of them rather
/// than sending an arbitrary pixel count the API would reject.
fn openai_size(width: u32, height: u32) -> &'static str {
    match width.cmp(&height) {
        std::cmp::Ordering::Equal => "1024x1024",
        std::cmp::Ordering::Greater => "1536x1024",
        std::cmp::Ordering::Less => "1024x1536",
    }
}

/// `quality` is the closest honest analogue of a step budget: GPT Image has no
/// step count, so a low step request asks for a cheaper render.
fn openai_quality(steps: u32) -> &'static str {
    if steps <= 12 {
        "low"
    } else if steps >= 40 {
        "high"
    } else {
        "medium"
    }
}

/// flux-schnell documents a small ratio set; pick the closest one.
fn replicate_aspect_ratio(width: u32, height: u32) -> &'static str {
    const RATIOS: [(&str, f32); 7] = [
        ("1:1", 1.0),
        ("16:9", 1.777),
        ("3:2", 1.5),
        ("4:3", 1.333),
        ("2:3", 0.666),
        ("3:4", 0.75),
        ("9:16", 0.5625),
    ];
    let target = if height == 0 {
        1.0
    } else {
        width as f32 / height as f32
    };
    RATIOS
        .iter()
        .min_by(|left, right| {
            (left.1 - target)
                .abs()
                .partial_cmp(&(right.1 - target).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(label, _)| *label)
        .unwrap_or("1:1")
}

fn parse_openai_result(value: &Value) -> Result<AdapterOutput, ImageError> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ImageError::Malformed("OpenAI result has no data array".into()))?;
    let mut decoded = Vec::new();
    for entry in data {
        let encoded = entry
            .get("b64_json")
            .and_then(Value::as_str)
            .ok_or_else(|| ImageError::Malformed("OpenAI result is missing b64_json".into()))?;
        decoded.push(decode_inline(encoded)?);
    }
    if decoded.is_empty() {
        return Err(ImageError::Malformed("OpenAI returned no images".into()));
    }
    Ok(AdapterOutput {
        images: decoded,
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string),
        seed: None,
        width: None,
        height: None,
    })
}

fn parse_fal_result(value: &Value) -> Result<AdapterOutput, ImageError> {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(ImageError::Malformed(format!(
            "fal generation failed: {error}"
        )));
    }
    let images = value
        .get("images")
        .and_then(Value::as_array)
        .ok_or_else(|| ImageError::Malformed("fal result has no images array".into()))?;
    let mut decoded = Vec::new();
    for image in images {
        let url = image
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| ImageError::Malformed("fal image has no url".into()))?;
        decoded.push(AdapterImage::Remote {
            url: url.to_string(),
        });
    }
    if decoded.is_empty() {
        return Err(ImageError::Malformed("fal returned no images".into()));
    }
    let first = images.first();
    Ok(AdapterOutput {
        images: decoded,
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string),
        seed: value.get("seed").and_then(Value::as_i64),
        width: first
            .and_then(|image| image.get("width"))
            .and_then(Value::as_u64)
            .map(|value| value as u32),
        height: first
            .and_then(|image| image.get("height"))
            .and_then(Value::as_u64)
            .map(|value| value as u32),
    })
}

fn parse_replicate_result(value: &Value) -> Result<AdapterOutput, ImageError> {
    let output = value
        .get("output")
        .ok_or_else(|| ImageError::Malformed("Replicate result has no output".into()))?;
    // flux returns `["url", ...]`; some models return a single string.
    let urls: Vec<String> = match output {
        Value::Array(entries) => entries
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::String(url) => vec![url.clone()],
        _ => Vec::new(),
    };
    if urls.is_empty() {
        return Err(ImageError::Malformed(
            "Replicate returned no image URLs".into(),
        ));
    }
    Ok(AdapterOutput {
        images: urls
            .into_iter()
            .map(|url| AdapterImage::Remote { url })
            .collect(),
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string),
        seed: value
            .get("input")
            .and_then(|input| input.get("seed"))
            .and_then(Value::as_i64),
        width: None,
        height: None,
    })
}

fn fal_state(value: &Value) -> QueueState {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return QueueState::Failed(error.to_string());
    }
    match value.get("status").and_then(Value::as_str) {
        Some("IN_QUEUE") => QueueState::Queued {
            position: value.get("queue_position").and_then(Value::as_u64),
        },
        Some("IN_PROGRESS") => QueueState::Running,
        Some("COMPLETED") => QueueState::Succeeded,
        Some(other) => QueueState::Failed(format!("unexpected fal status {other}")),
        None => QueueState::Failed("fal status response has no status".into()),
    }
}

fn replicate_state(value: &Value) -> Result<QueueState, ImageError> {
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| ImageError::Malformed("Replicate response has no status".into()))?;
    Ok(match status {
        "starting" => QueueState::Queued { position: None },
        "processing" => QueueState::Running,
        "succeeded" => QueueState::Succeeded,
        "failed" => QueueState::Failed(
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Replicate prediction failed")
                .to_string(),
        ),
        "canceled" => QueueState::Cancelled,
        other => QueueState::Failed(format!("unexpected Replicate status {other}")),
    })
}

fn decode_inline(encoded: &str) -> Result<AdapterImage, ImageError> {
    let bytes = base64_decode(encoded)?;
    if bytes.is_empty() {
        return Err(ImageError::Malformed(
            "provider returned an empty image".into(),
        ));
    }
    if bytes.len() > MAX_INLINE_IMAGE_BYTES {
        return Err(ImageError::Malformed(
            "provider image exceeds 16 MiB".into(),
        ));
    }
    Ok(AdapterImage::Inline { bytes })
}

/// Minimal standard-alphabet base64 decoder (padding tolerated). Kept local so
/// the adapter layer adds no dependency to the crate.
fn base64_decode(encoded: &str) -> Result<Vec<u8>, ImageError> {
    let mut decoded = Vec::with_capacity(encoded.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for byte in encoded.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\n' | b'\r' | b' ' => continue,
            _ => return Err(ImageError::Malformed("invalid base64 image data".into())),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Ok(decoded)
}

/// Turn a parsed result into inline bytes. `fetch` is injected so remote URL
/// handling is testable without a network call; the real caller passes an HTTP
/// GET. Any fetch failure fails the whole output — a partial result must never
/// be promoted as a successful generation.
pub fn resolve_output(
    output: AdapterOutput,
    fetch: impl Fn(&str) -> Result<Vec<u8>, ImageError>,
) -> Result<Vec<Vec<u8>>, ImageError> {
    let mut resolved = Vec::with_capacity(output.images.len());
    for image in output.images {
        let bytes = match image {
            AdapterImage::Inline { bytes } => bytes,
            AdapterImage::Remote { url } => {
                let bytes = fetch(&url)?;
                if bytes.is_empty() {
                    return Err(ImageError::Malformed(
                        "provider image URL returned no bytes".into(),
                    ));
                }
                if bytes.len() > MAX_REMOTE_IMAGE_BYTES {
                    return Err(ImageError::Malformed(
                        "provider image exceeds 16 MiB".into(),
                    ));
                }
                bytes
            }
        };
        resolved.push(bytes);
    }
    if resolved.is_empty() {
        return Err(ImageError::Malformed("provider returned no images".into()));
    }
    Ok(resolved)
}

/// Classify an HTTP failure using the same `ImageError` vocabulary the existing
/// pipeline already renders, so provider errors reach the job trail unchanged.
/// `retry_after` is the provider's own hint when it sent one.
pub fn classify_api_error(
    provider: &str,
    status: u16,
    body: &[u8],
    retry_after: Option<&str>,
) -> ImageError {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| {
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| error.as_str())
                })
                .or_else(|| value.get("detail").and_then(Value::as_str))
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{provider} returned HTTP {status}"));
    match status {
        401 | 403 => ImageError::InvalidConfig(format!(
            "{provider} rejected the credential (HTTP {status}): {message}"
        )),
        429 => ImageError::QuotaExhausted {
            retry_after_seconds: retry_after.and_then(|value| value.trim().parse().ok()),
            message: format!("{provider} quota or rate limit reached: {message}"),
        },
        500..=599 => ImageError::Server(status),
        _ => ImageError::CloudRejected { status, message },
    }
}

// ── Execution ───────────────────────────────────────────────────────────────

/// Connect timeout for every adapter call. A stalled TCP handshake must not
/// hold a job thread for the full generation window.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// One HTTP request's timeout (submit, poll, result, download).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Whole queue wait budget for one generation.
const QUEUE_DEADLINE: Duration = Duration::from_secs(300);
const MAX_HTTP_BYTES: u64 = 40 * 1024 * 1024;

/// True for the provider ids this module can execute.
pub fn is_adapter_provider(provider_id: &str) -> bool {
    from_provider_id(provider_id).is_some()
}

pub fn from_provider_id(provider_id: &str) -> Option<ImageAdapter> {
    ImageAdapter::all()
        .into_iter()
        .find(|adapter| adapter.provider_id() == provider_id)
}

impl ImageAdapter {
    /// The credential for this adapter, read from its documented environment
    /// variable. Never persisted, logged or returned to the UI as a value.
    pub fn credential(self) -> Option<String> {
        std::env::var(self.credential_env())
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    /// The registry manifest for this adapter. `enabled` is true only when a
    /// credential exists, so an unconfigured provider can never be validated
    /// into a job while still being visible to status surfaces.
    pub fn manifest(self) -> crate::providers::ProviderManifest {
        use crate::providers::{
            Capability, Classification, ExecutionMode, HardwareRequirements, HealthCheckType,
            LicenseMetadata, LicenseStatus, Permission, ProviderManifest, ProviderNature,
            ProviderType, ResourceClass,
        };
        ProviderManifest {
            schema_version: crate::providers::PROVIDER_MANIFEST_SCHEMA_VERSION,
            provider_id: self.provider_id().to_string(),
            display_name: self.display_name().to_string(),
            // Adapter semantics (endpoints, payloads, queue states) are
            // versioned here so provenance pins the shape that produced an
            // image, not just the vendor name.
            version: "1.0.0".to_string(),
            provider_type: ProviderType::ImageGeneration,
            execution_mode: ExecutionMode::RemoteApi,
            nature: ProviderNature::Real,
            classification: Classification::Remote,
            enabled: self.credential().is_some(),
            capabilities: vec![Capability::TextToImage],
            health_check: HealthCheckType::Manual,
            requirements: HardwareRequirements {
                min_ram_mib: Some(512),
                recommended_ram_mib: Some(1024),
                min_vram_mib: None,
                recommended_vram_mib: None,
                gpu_required: false,
                supported_gpu_vendors: Vec::new(),
                cpu_fallback: true,
                min_disk_mib: Some(64),
                exclusive: false,
                resource_class: ResourceClass::Minimal,
            },
            license: LicenseMetadata {
                status: LicenseStatus::Known,
                name: Some(format!("{} API terms", self.display_name())),
                model_license: Some(self.model().to_string()),
                commercial_use_allowed: None,
                source_reference: Some(self.model().to_string()),
            },
            permissions: vec![
                Permission::Network,
                Permission::InputAssetsRead,
                Permission::OutputStagingWrite,
            ],
        }
    }
}

fn transport_client() -> Result<reqwest::blocking::Client, ImageError> {
    reqwest::blocking::Client::builder()
        // Local proxies must not intercept provider API traffic for image
        // jobs; the same choice the Gemini path makes.
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| ImageError::Http(error.to_string()))
}

/// Execute one generation against the adapter's real API.
///
/// Retry policy is deliberately conservative: a submit is **never** retried,
/// because a paid image may already have been generated and billed even when
/// its response was lost. Only status polls repeat, and they are idempotent
/// reads. The queue loop is bounded by [`QUEUE_DEADLINE`].
pub fn execute(
    adapter: ImageAdapter,
    request: &ImageGenerationRequest,
    credential: &str,
) -> Result<Vec<u8>, ImageError> {
    execute_at(adapter, request, credential, None)
}

/// Same as [`execute`], with an origin override used by transport tests so a
/// local mock server can stand in for the provider. Production callers pass
/// `None`.
pub fn execute_at(
    adapter: ImageAdapter,
    request: &ImageGenerationRequest,
    credential: &str,
    base: Option<&str>,
) -> Result<Vec<u8>, ImageError> {
    let client = transport_client()?;
    let plan = rebase(adapter.build_request(request, credential)?, base);
    match adapter {
        ImageAdapter::OpenAi => {
            let body = send(&client, &plan)?;
            let output = adapter.parse_response(&body)?;
            bundle(adapter, request, output, |url| download(&client, url))
        }
        _ => {
            let submitted = send(&client, &plan)?;
            let submission = adapter.parse_submission(credential, &submitted)?;
            // Publish the remote identity before polling so a cancel arriving
            // mid-run can reach the provider instead of only stopping locally.
            crate::image_generation::observe_remote_submission(adapter, &submission);
            let poll = submission.poll.ok_or_else(|| {
                ImageError::Malformed(format!(
                    "{} did not return an status URL",
                    adapter.display_name()
                ))
            })?;
            let result = submission.result.ok_or_else(|| {
                ImageError::Malformed(format!(
                    "{} did not return a result URL",
                    adapter.display_name()
                ))
            })?;
            let deadline = Instant::now() + QUEUE_DEADLINE;
            let mut delay = Duration::from_millis(400);
            loop {
                if Instant::now() >= deadline {
                    return Err(ImageError::Timeout);
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_secs(4));
                match adapter.parse_poll(&send(&client, &poll)?)? {
                    QueueState::Succeeded => {
                        let output = adapter.parse_response(&send(&client, &result)?)?;
                        return bundle(adapter, request, output, |url| download(&client, url));
                    }
                    QueueState::Failed(message) => return Err(ImageError::Malformed(message)),
                    QueueState::Cancelled => {
                        return Err(ImageError::Unavailable(format!(
                            "{} cancelled the prediction",
                            adapter.display_name()
                        )));
                    }
                    QueueState::Queued { .. } | QueueState::Running => {}
                }
            }
        }
    }
}

/// For tests and future alternate origins. Only the origin is rewritten; the
/// provider's own returned URLs are used verbatim afterwards.
fn rebase(mut plan: HttpRequest, base: Option<&str>) -> HttpRequest {
    let Some(base) = base else { return plan };
    let trimmed = base.trim_end_matches('/');
    for origin in [
        "https://api.openai.com",
        "https://queue.fal.run",
        "https://api.replicate.com",
    ] {
        if let Some(rest) = plan.url.strip_prefix(origin) {
            plan.url = format!("{trimmed}{rest}");
            break;
        }
    }
    plan
}

fn send(client: &reqwest::blocking::Client, plan: &HttpRequest) -> Result<Vec<u8>, ImageError> {
    let method = reqwest::Method::from_bytes(plan.method.as_bytes())
        .map_err(|_| ImageError::Http("unsupported adapter method".into()))?;
    let mut builder = client.request(method, &plan.url);
    for (name, value) in &plan.headers {
        builder = builder.header(name, value);
    }
    if let Some(body) = &plan.body {
        builder = builder.json(body);
    }
    let mut response = builder
        .send()
        .map_err(|error| classify_transport_error(error, &plan.url))?;
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let status = response.status();
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_HTTP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ImageError::Http(error.to_string()))?;
    if !status.is_success() {
        // Providers sometimes quote the rejected credential back in their error
        // text (OpenAI does). Redact it here so a job trail can never carry it.
        let secret = plan
            .headers
            .get("authorization")
            .and_then(|value| value.split_whitespace().last())
            .map(str::to_string);
        return Err(redact_error(
            classify_api_error(
                "image provider",
                status.as_u16(),
                &bytes,
                retry_after.as_deref(),
            ),
            secret.as_deref(),
        ));
    }
    if bytes.len() as u64 > MAX_HTTP_BYTES {
        return Err(ImageError::Malformed(
            "provider response exceeds 40 MiB".into(),
        ));
    }
    Ok(bytes)
}

/// Remove a credential from any provider-supplied text before it becomes part
/// of an error, a job record or a log line.
fn redact_error(error: ImageError, secret: Option<&str>) -> ImageError {
    let Some(secret) = secret.filter(|value| !value.is_empty()) else {
        return error;
    };
    let scrub = |message: String| message.replace(secret, "[redacted]");
    match error {
        ImageError::InvalidConfig(message) => ImageError::InvalidConfig(scrub(message)),
        ImageError::CloudRejected { status, message } => ImageError::CloudRejected {
            status,
            message: scrub(message),
        },
        ImageError::QuotaExhausted {
            retry_after_seconds,
            message,
        } => ImageError::QuotaExhausted {
            retry_after_seconds,
            message: scrub(message),
        },
        ImageError::Malformed(message) => ImageError::Malformed(scrub(message)),
        ImageError::Unavailable(message) => ImageError::Unavailable(scrub(message)),
        ImageError::InvalidRequest(message) => ImageError::InvalidRequest(scrub(message)),
        ImageError::FailoverExhausted {
            failures,
            retry_after_seconds,
        } => ImageError::FailoverExhausted {
            failures: failures
                .into_iter()
                .map(|mut failure| {
                    failure.detail = scrub(failure.detail);
                    failure
                })
                .collect(),
            retry_after_seconds,
        },
        other => other,
    }
}

fn download(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<u8>, ImageError> {
    let mut response = client
        .get(url)
        .send()
        .map_err(|error| classify_transport_error(error, url))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ImageError::Malformed(format!(
            "provider image download failed with HTTP {status}"
        )));
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_REMOTE_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ImageError::Http(error.to_string()))?;
    if bytes.len() > MAX_REMOTE_IMAGE_BYTES {
        return Err(ImageError::Malformed(
            "provider image exceeds 16 MiB".into(),
        ));
    }
    Ok(bytes)
}

/// Connection-level failures never include the URL's query (some providers
/// put a token there) or any header value.
fn classify_transport_error(error: reqwest::Error, _url: &str) -> ImageError {
    if error.is_timeout() {
        ImageError::Timeout
    } else if error.is_connect() {
        ImageError::Unavailable("image provider is unreachable".into())
    } else {
        ImageError::Http("image provider transport error".into())
    }
}

/// Normalise provider output into the shape the existing pipeline validates:
/// one base64 PNG per requested image, at the requested dimensions.
///
/// A cloud model renders at its own native size, so a mismatch is resampled to
/// the size the job promised and the native size is recorded in `info`, rather
/// than quietly shipping an image whose dimensions differ from its provenance.
fn bundle(
    adapter: ImageAdapter,
    request: &ImageGenerationRequest,
    output: AdapterOutput,
    fetch: impl Fn(&str) -> Result<Vec<u8>, ImageError>,
) -> Result<Vec<u8>, ImageError> {
    let images = resolve_output(output, fetch)?;
    if images.len() != request.output_count as usize {
        return Err(ImageError::Malformed(format!(
            "{} returned {} images for a {} image request",
            adapter.display_name(),
            images.len(),
            request.output_count
        )));
    }
    let mut encoded = Vec::with_capacity(images.len());
    let mut native = None;
    for bytes in images {
        let (bytes, source) = resample(bytes, request.width, request.height)?;
        if let Some(source) = source {
            native = Some(source);
        }
        encoded.push(base64_encode(&bytes));
    }
    let mut info = serde_json::json!({
        "model": adapter.model(),
        "provider": adapter.display_name(),
        "seed": request.seed,
        // Queue providers ignore a step count; recording the effective value
        // keeps provenance from claiming steps the model never ran.
        "effective_steps": adapter.effective_steps(request.steps),
    });
    if let Some((width, height)) = native {
        info["resampled_from"] = serde_json::json!({ "width": width, "height": height });
    }
    Ok(serde_json::json!({ "images": encoded, "info": info })
        .to_string()
        .into_bytes())
}

/// Staged bytes plus the provider's native size when it had to be resampled.
type Resampled = (Vec<u8>, Option<(u32, u32)>);

fn resample(bytes: Vec<u8>, width: u32, height: u32) -> Result<Resampled, ImageError> {
    use std::io::Cursor;
    let format = image::guess_format(&bytes)
        .map_err(|_| ImageError::Malformed("provider output is not an image".into()))?;
    let decoded = image::load_from_memory_with_format(&bytes, format)
        .map_err(|_| ImageError::Malformed("provider output is a corrupt image".into()))?;
    let (native_width, native_height) = (decoded.width(), decoded.height());
    if (native_width, native_height) == (width, height) {
        return Ok((bytes, None));
    }
    let resized = decoded.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
    let mut buffer = Cursor::new(Vec::new());
    resized
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(|_| ImageError::Malformed("could not encode provider image".into()))?;
    Ok((buffer.into_inner(), Some((native_width, native_height))))
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 0x3f] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

// ── Remote job identity and cancellation ────────────────────────────────────

/// One remote generation's identity, as persisted with the job.
///
/// Deliberately credential-free: authentication is re-read from the
/// environment when a cancellation or reconciliation call is made, so this
/// record can live in the project database without carrying a secret.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteJob {
    pub provider_id: String,
    pub remote_id: String,
    pub status_url: Option<String>,
    pub result_url: Option<String>,
    pub cancel_url: Option<String>,
    pub submitted_at_ms: i64,
    pub cancellable: bool,
}

/// What a cancellation attempt actually achieved. Only `Confirmed` means the
/// provider acknowledged that the work stopped; `Requested` means it accepted
/// a signal we cannot yet prove took effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    Requested,
    Confirmed,
    Unsupported,
    AlreadyCompleted,
    Failed,
    Unknown,
}

impl CancelOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Requested => "cancellation requested by the provider — not yet confirmed",
            Self::Confirmed => "cancelled remotely (provider confirmed)",
            Self::Unsupported => "this provider has no cancellation endpoint for image jobs",
            Self::AlreadyCompleted => "the remote job finished before cancellation arrived",
            Self::Failed => "remote cancellation was refused",
            Self::Unknown => "remote status unknown — reconcile before retrying",
        }
    }

    /// The provider reached a state we can record as final for cancellation.
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Confirmed | Self::Unsupported | Self::AlreadyCompleted
        )
    }
}

impl RemoteJob {
    /// Build the persisted record from a submission, keeping only URLs that
    /// belong to the adapter's own provider (never an arbitrary provider URL).
    pub fn from_submission(adapter: ImageAdapter, submission: &Submission) -> Self {
        let keep = |url: &String| allowed_remote_url(adapter, url, false).then(|| url.clone());
        let cancel_url = submission.cancel.as_ref().and_then(|plan| keep(&plan.url));
        Self {
            provider_id: adapter.provider_id().to_string(),
            remote_id: submission.request_id.clone(),
            status_url: submission.poll.as_ref().and_then(|plan| keep(&plan.url)),
            result_url: submission.result.as_ref().and_then(|plan| keep(&plan.url)),
            cancellable: cancel_url.is_some(),
            cancel_url,
            submitted_at_ms: remote_now_ms(),
        }
    }
}

fn remote_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// SSRF guard for provider-supplied URLs: only the provider's own host, over
/// HTTPS, with no embedded credentials. `allow_http` exists solely so the
/// transport tests can point at a loopback server.
pub fn allowed_remote_url(adapter: ImageAdapter, url: &str, allow_http: bool) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let scheme_ok = parsed.scheme() == "https" || (allow_http && parsed.scheme() == "http");
    if !scheme_ok || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    // Transport tests point at a loopback server; production never does.
    if allow_http {
        return true;
    }
    let host = parsed.host_str().unwrap_or_default();
    match adapter {
        ImageAdapter::Fal => host == "queue.fal.run",
        ImageAdapter::Replicate => host == "api.replicate.com" && parsed.path().starts_with("/v1/"),
        // OpenAI's image endpoint has no cancellation route to call.
        ImageAdapter::OpenAi => false,
    }
}

const CANCEL_TIMEOUT: Duration = Duration::from_secs(20);

/// The result of a read-only remote status query. `state` is a stable machine
/// value; `detail` is the provider's own message where it gave one.
pub struct RemoteStatus {
    pub state: &'static str,
    pub detail: String,
}

/// Ask the provider what happened to an existing job. Read-only by
/// construction: it issues a status GET and never creates a prediction, so a
/// reconciliation can never produce a second paid image.
/// Fetch the provider's status document for an existing job. Read-only.
pub fn fetch_status_body(
    adapter: ImageAdapter,
    remote: &RemoteJob,
    credential: &str,
) -> Result<Vec<u8>, String> {
    fetch_status_body_at(adapter, remote, credential, false)
}

pub fn fetch_status_body_at(
    adapter: ImageAdapter,
    remote: &RemoteJob,
    credential: &str,
    allow_http: bool,
) -> Result<Vec<u8>, String> {
    let Some(url) = remote
        .status_url
        .as_deref()
        .filter(|url| allowed_remote_url(adapter, url, allow_http))
    else {
        return Err("no valid provider status URL was recorded for this job".into());
    };
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(CANCEL_TIMEOUT)
        .build()
        .map_err(|_| "could not create an HTTP client".to_string())?;
    let auth = match adapter {
        ImageAdapter::Fal => format!("Key {}", credential.trim()),
        _ => format!("Bearer {}", credential.trim()),
    };
    let response = client
        .get(url)
        .header("authorization", auth)
        .send()
        .map_err(|_| "the provider is unreachable".to_string())?;
    let status = response.status();
    if status.is_redirection() {
        return Err("the provider answered with a redirect instead of a status".into());
    }
    if !(status.is_success() || status.as_u16() == 202) {
        return Err(format!("provider status query returned HTTP {status}"));
    }
    let mut body = Vec::new();
    response
        .take(MAX_STATUS_BYTES)
        .read_to_end(&mut body)
        .map_err(|_| "the provider response could not be read".to_string())?;
    Ok(body)
}

/// Upper bound on a status document; large enough for fal/Replicate metadata,
/// small enough that a hostile response cannot exhaust memory.
const MAX_STATUS_BYTES: u64 = 2 * 1024 * 1024;

pub fn query_remote_status(
    adapter: ImageAdapter,
    remote: &RemoteJob,
    credential: &str,
) -> RemoteStatus {
    query_remote_status_at(adapter, remote, credential, false)
}

pub fn query_remote_status_at(
    adapter: ImageAdapter,
    remote: &RemoteJob,
    credential: &str,
    allow_http: bool,
) -> RemoteStatus {
    let unknown = |detail: &str| RemoteStatus {
        state: "remote_status_unknown",
        detail: detail.to_string(),
    };
    if adapter == ImageAdapter::OpenAi {
        return RemoteStatus {
            state: "unsupported",
            detail: "this provider exposes no status endpoint for an image job".into(),
        };
    }
    let Some(url) = remote
        .status_url
        .as_deref()
        .filter(|url| allowed_remote_url(adapter, url, allow_http))
    else {
        return RemoteStatus {
            state: "unsupported",
            detail: "no valid provider status URL was recorded for this job".into(),
        };
    };
    let Ok(client) = reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(CANCEL_TIMEOUT)
        .build()
    else {
        return unknown("could not create an HTTP client");
    };
    let auth = match adapter {
        ImageAdapter::Fal => format!("Key {}", credential.trim()),
        _ => format!("Bearer {}", credential.trim()),
    };
    let mut response = match client.get(url).header("authorization", auth).send() {
        Ok(response) => response,
        // A provider we cannot reach proves nothing about the job.
        Err(error) if error.is_timeout() => return unknown("the provider did not answer in time"),
        Err(_) => return unknown("the provider is unreachable"),
    };
    let status = response.status();
    let mut bytes = Vec::new();
    if response
        .by_ref()
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return unknown("the provider response could not be read");
    }
    // fal answers 202 while a request is still queued or running.
    if !(status.is_success() || status.as_u16() == 202) {
        return unknown(&format!("provider status query returned HTTP {status}"));
    }
    match adapter.parse_poll(&bytes) {
        Ok(QueueState::Queued { .. }) | Ok(QueueState::Running) => RemoteStatus {
            state: "remote_running",
            detail: "the provider still has this job".into(),
        },
        Ok(QueueState::Succeeded) => RemoteStatus {
            state: "remote_completed",
            detail: "the provider reports the generation finished".into(),
        },
        Ok(QueueState::Failed(message)) => RemoteStatus {
            state: "remote_failed",
            detail: message,
        },
        Ok(QueueState::Cancelled) => RemoteStatus {
            state: "remote_cancelled",
            detail: "the provider reports the job cancelled".into(),
        },
        Err(_) => unknown("the provider returned an unreadable status"),
    }
}

/// Ask the provider to stop a generation. No credential is ever sent to a URL
/// that failed [`allowed_remote_url`].
pub fn cancel(
    adapter: ImageAdapter,
    remote: &RemoteJob,
    credential: &str,
) -> Result<CancelOutcome, ImageError> {
    cancel_at(adapter, remote, credential, false)
}

pub fn cancel_at(
    adapter: ImageAdapter,
    remote: &RemoteJob,
    credential: &str,
    allow_http: bool,
) -> Result<CancelOutcome, ImageError> {
    // OpenAI Images exposes no cancellation endpoint; saying so is the truthful
    // answer, and the request may still complete and be billed.
    if adapter == ImageAdapter::OpenAi {
        return Ok(CancelOutcome::Unsupported);
    }
    let Some(url) = remote
        .cancel_url
        .as_deref()
        .filter(|url| allowed_remote_url(adapter, url, allow_http))
    else {
        return Ok(CancelOutcome::Unsupported);
    };
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(CANCEL_TIMEOUT)
        .build()
        .map_err(|error| ImageError::Http(error.to_string()))?;
    let method = match adapter {
        ImageAdapter::Fal => reqwest::Method::PUT,
        _ => reqwest::Method::POST,
    };
    let auth = match adapter {
        ImageAdapter::Fal => format!("Key {}", credential.trim()),
        _ => format!("Bearer {}", credential.trim()),
    };
    let mut response = client
        .request(method, url)
        .header("authorization", &auth)
        .send()
        .map_err(|error| {
            // A lost cancellation response is not a failure to record as
            // success; the caller records Unknown and asks for reconciliation.
            if error.is_timeout() {
                ImageError::Timeout
            } else {
                ImageError::Unavailable("cancellation request could not be delivered".into())
            }
        })?;
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let status = response.status();
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|error| ImageError::Http(error.to_string()))?;
    if status.as_u16() == 404 {
        // Unknown request id or another account's job: cancellation did not
        // happen, and it must not be reported as if it had.
        return Ok(CancelOutcome::Failed);
    }
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let stated = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    // fal documents ALREADY_COMPLETED as a 400 with a status body, so the body
    // is consulted before the generic error classification below.
    if stated == "ALREADY_COMPLETED" {
        return Ok(CancelOutcome::AlreadyCompleted);
    }
    if stated == "NOT_FOUND" {
        return Ok(CancelOutcome::Failed);
    }
    if !status.is_success() {
        return Err(redact_error(
            classify_api_error(
                "image provider",
                status.as_u16(),
                &bytes,
                retry_after.as_deref(),
            ),
            Some(credential.trim()),
        ));
    }
    Ok(match stated.as_str() {
        // fal: 200 means it was in the queue and was removed.
        // Replicate: the prediction comes back with status "canceled".
        "OK" | "CANCELED" | "CANCELLED" => CancelOutcome::Confirmed,
        "CANCELLATION_REQUESTED" => CancelOutcome::Requested,
        "ALREADY_COMPLETED" => CancelOutcome::AlreadyCompleted,
        "NOT_FOUND" => CancelOutcome::Failed,
        _ => CancelOutcome::Requested,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ImageGenerationRequest {
        ImageGenerationRequest {
            schema_version: 1,
            prompt: "a stone arch in a mossy forest".into(),
            negative_prompt: None,
            width: 768,
            height: 512,
            seed: Some(42),
            steps: 20,
            guidance: 6.5,
            output_count: 1,
            checkpoint: None,
            intent: crate::image_generation::ImageIntent::ConceptArt,
        }
    }

    #[test]
    fn every_adapter_is_text_to_image_with_paid_per_image_cost() {
        for adapter in ImageAdapter::all() {
            let capabilities = adapter.capabilities();
            assert_eq!(capabilities.modalities, vec![ImageModality::TextToImage]);
            assert_eq!(capabilities.cost, CostClass::PaidPerImage);
            // No adapter claims a path it does not implement.
            assert!(!capabilities.negative_prompt);
            assert!(!capabilities.progress);
        }
    }

    #[test]
    fn openai_request_uses_the_documented_endpoint_and_shape() {
        let plan = ImageAdapter::OpenAi
            .build_request(&request(), "sk-test")
            .expect("request plans");
        assert_eq!(plan.method, "POST");
        assert_eq!(plan.url, "https://api.openai.com/v1/images/generations");
        assert_eq!(
            plan.headers.get("authorization").map(String::as_str),
            Some("Bearer sk-test")
        );
        let body = plan.body.expect("body");
        assert_eq!(body["model"], "gpt-image-2.5-sunburst");
        assert_eq!(body["size"], "1536x1024");
        assert_eq!(body["output_format"], "png");
        assert_eq!(body["n"], 1);
        assert_eq!(body["quality"], "medium");
        // The credential is never placed in the body or URL.
        assert!(!body.to_string().contains("sk-test"));
        assert!(!plan.url.contains("sk-test"));
    }

    #[test]
    fn openai_result_parses_inline_base64_and_rejects_garbage() {
        let body =
            json!({ "model": "gpt-image-2.5-sunburst", "data": [{ "b64_json": "iVBORw0KGgo=" }] });
        let output = ImageAdapter::OpenAi
            .parse_response(body.to_string().as_bytes())
            .expect("parses");
        assert_eq!(
            output.images,
            vec![AdapterImage::Inline {
                bytes: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
            }]
        );
        assert_eq!(output.model.as_deref(), Some("gpt-image-2.5-sunburst"));

        let empty = json!({ "data": [] });
        assert!(
            ImageAdapter::OpenAi
                .parse_response(empty.to_string().as_bytes())
                .is_err()
        );
        let not_json = b"<html>oops</html>";
        assert!(ImageAdapter::OpenAi.parse_response(not_json).is_err());
        let invalid_base64 = json!({ "data": [{ "b64_json": "not*base64" }] });
        assert!(
            ImageAdapter::OpenAi
                .parse_response(invalid_base64.to_string().as_bytes())
                .is_err()
        );
    }

    #[test]
    fn fal_submission_and_queue_states_follow_the_documented_schema() {
        let plan = ImageAdapter::Fal
            .build_request(&request(), "fal-key")
            .expect("plans");
        assert_eq!(plan.url, "https://queue.fal.run/fal-ai/flux/schnell");
        assert_eq!(
            plan.headers.get("authorization").map(String::as_str),
            Some("Key fal-key")
        );
        let body = plan.body.expect("body");
        assert_eq!(body["image_size"]["width"], 768);
        assert_eq!(body["num_images"], 1);
        // schnell's documented step range is tiny; a 20-step request is capped.
        assert_eq!(body["num_inference_steps"], 4);

        let submitted = json!({
            "request_id": "764cabcf-b745-4b3e-ae38-1200304cf45b",
            "response_url": "https://queue.fal.run/fal-ai/flux/requests/764",
            "status_url": "https://queue.fal.run/fal-ai/flux/requests/764/status",
            "cancel_url": "https://queue.fal.run/fal-ai/flux/requests/764/cancel",
            "queue_position": 0
        });
        let submission = ImageAdapter::Fal
            .parse_submission("fal-key", submitted.to_string().as_bytes())
            .expect("submission parses");
        assert_eq!(submission.state, QueueState::Queued { position: Some(0) });
        assert_eq!(
            submission.poll.as_ref().map(|plan| plan.url.as_str()),
            Some("https://queue.fal.run/fal-ai/flux/requests/764/status")
        );
        assert_eq!(
            submission.cancel.as_ref().map(|plan| plan.method),
            Some("PUT")
        );

        let running = json!({ "status": "IN_PROGRESS", "request_id": "764" });
        assert_eq!(
            ImageAdapter::Fal
                .parse_poll(running.to_string().as_bytes())
                .expect("poll parses"),
            QueueState::Running
        );
        let failed = json!({ "status": "COMPLETED", "error": "NSFW content detected" });
        assert_eq!(
            ImageAdapter::Fal
                .parse_poll(failed.to_string().as_bytes())
                .expect("poll parses"),
            QueueState::Failed("NSFW content detected".into())
        );
    }

    #[test]
    fn fal_result_yields_remote_images_and_metadata() {
        let body = json!({
            "images": [{ "url": "https://v3.fal.media/files/rabbit/abc.png", "width": 768, "height": 512 }],
            "seed": 42,
            "has_nsfw_concepts": [false]
        });
        let output = ImageAdapter::Fal
            .parse_response(body.to_string().as_bytes())
            .expect("parses");
        assert_eq!(
            output.images,
            vec![AdapterImage::Remote {
                url: "https://v3.fal.media/files/rabbit/abc.png".into()
            }]
        );
        assert_eq!(output.seed, Some(42));
        assert_eq!((output.width, output.height), (Some(768), Some(512)));

        let empty = json!({ "images": [] });
        assert!(
            ImageAdapter::Fal
                .parse_response(empty.to_string().as_bytes())
                .is_err()
        );
    }

    #[test]
    fn replicate_prediction_lifecycle_and_output_parse() {
        let plan = ImageAdapter::Replicate
            .build_request(&request(), "r8-token")
            .expect("plans");
        assert_eq!(
            plan.url,
            "https://api.replicate.com/v1/models/black-forest-labs/flux-schnell/predictions"
        );
        let body = plan.body.expect("body");
        assert_eq!(body["input"]["seed"], 42);
        assert_eq!(body["input"]["aspect_ratio"], "3:2");
        assert_eq!(body["input"]["num_outputs"], 1);

        let created = json!({
            "id": "gm3qorzdhgbfurvjtvhg6dckhu",
            "status": "starting",
            "output": null,
            "urls": {
                "get": "https://api.replicate.com/v1/predictions/gm3",
                "cancel": "https://api.replicate.com/v1/predictions/gm3/cancel"
            }
        });
        let submission = ImageAdapter::Replicate
            .parse_submission("r8-token", created.to_string().as_bytes())
            .expect("parses");
        assert_eq!(submission.state, QueueState::Queued { position: None });
        assert_eq!(
            submission.cancel.as_ref().map(|plan| plan.method),
            Some("POST")
        );

        let processing = json!({ "id": "gm3", "status": "processing" });
        assert_eq!(
            ImageAdapter::Replicate
                .parse_poll(processing.to_string().as_bytes())
                .expect("poll parses"),
            QueueState::Running
        );
        let canceled = json!({ "id": "gm3", "status": "canceled" });
        assert_eq!(
            ImageAdapter::Replicate
                .parse_poll(canceled.to_string().as_bytes())
                .expect("poll parses"),
            QueueState::Cancelled
        );
        let failed = json!({ "id": "gm3", "status": "failed", "error": "CUDA out of memory" });
        assert_eq!(
            ImageAdapter::Replicate
                .parse_poll(failed.to_string().as_bytes())
                .expect("poll parses"),
            QueueState::Failed("CUDA out of memory".into())
        );

        let succeeded =
            json!({ "status": "succeeded", "output": ["https://replicate.delivery/a.png"] });
        let output = ImageAdapter::Replicate
            .parse_response(succeeded.to_string().as_bytes())
            .expect("parses");
        assert_eq!(
            output.images,
            vec![AdapterImage::Remote {
                url: "https://replicate.delivery/a.png".into()
            }]
        );
        let single = json!({ "status": "succeeded", "output": "https://replicate.delivery/b.png" });
        assert!(
            ImageAdapter::Replicate
                .parse_response(single.to_string().as_bytes())
                .expect("parses")
                .images
                .len()
                == 1
        );
    }

    #[test]
    fn unsupported_options_are_refused_instead_of_silently_dropped() {
        let mut asking = request();
        asking.negative_prompt = Some("blurry".into());
        asking.output_count = 2;
        let refused = ImageAdapter::OpenAi.build_request(&asking, "sk-test");
        assert!(matches!(refused, Err(ImageError::InvalidRequest(_))));
        let refused = ImageAdapter::Fal.build_request(&asking, "fal-key");
        assert!(matches!(refused, Err(ImageError::InvalidRequest(_))));
        // fal implements multiple images but still not negative prompts.
        let mut only_negative = request();
        only_negative.negative_prompt = Some("blurry".into());
        assert!(matches!(
            ImageAdapter::Fal.build_request(&only_negative, "fal-key"),
            Err(ImageError::InvalidRequest(_))
        ));
        // Accepting client-supplied negative-prompt wording would be a lie.
        assert_eq!(
            ImageAdapter::Fal.unsupported_options(&only_negative),
            vec!["negative prompt"]
        );
    }

    #[test]
    fn a_missing_credential_fails_before_any_request_is_built() {
        for adapter in ImageAdapter::all() {
            assert!(matches!(
                adapter.build_request(&request(), "  "),
                Err(ImageError::InvalidConfig(_))
            ));
        }
        assert_eq!(ImageAdapter::OpenAi.credential_env(), "OPENAI_API_KEY");
        assert_eq!(ImageAdapter::Fal.credential_env(), "FAL_KEY");
        assert_eq!(
            ImageAdapter::Replicate.credential_env(),
            "REPLICATE_API_TOKEN"
        );
    }

    #[test]
    fn api_errors_map_onto_the_existing_error_vocabulary() {
        let unauthorized = json!({ "error": { "message": "Incorrect API key provided" } });
        let error = classify_api_error(
            "OpenAI Images",
            401,
            unauthorized.to_string().as_bytes(),
            None,
        );
        match error {
            ImageError::InvalidConfig(message) => {
                assert!(message.contains("rejected the credential"));
                assert!(!message.contains("sk-"));
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
        let limited = classify_api_error("fal.ai", 429, b"", Some("17"));
        assert_eq!(limited.retry_after_seconds(), Some(17));
        assert!(limited.rate_limited());
        assert!(matches!(
            classify_api_error("Replicate", 503, b"", None),
            ImageError::Server(503)
        ));
        match classify_api_error("fal.ai", 422, b"{\"detail\":\"bad size\"}", None) {
            ImageError::CloudRejected { status, message } => {
                assert_eq!(status, 422);
                assert_eq!(message, "bad size");
            }
            other => panic!("expected CloudRejected, got {other:?}"),
        }
    }

    #[test]
    fn resolve_output_fetches_remote_images_and_rejects_an_empty_one() {
        let remote = AdapterOutput {
            images: vec![AdapterImage::Remote {
                url: "https://example.test/a.png".into(),
            }],
            model: None,
            seed: None,
            width: None,
            height: None,
        };
        let fetched = resolve_output(remote, |url| {
            assert_eq!(url, "https://example.test/a.png");
            Ok(vec![1, 2, 3])
        })
        .expect("resolves");
        assert_eq!(fetched, vec![vec![1, 2, 3]]);

        let empty = AdapterOutput {
            images: vec![AdapterImage::Remote {
                url: "https://example.test/empty.png".into(),
            }],
            model: None,
            seed: None,
            width: None,
            height: None,
        };
        assert!(resolve_output(empty, |_| Ok(Vec::new())).is_err());

        let nothing = AdapterOutput {
            images: Vec::new(),
            model: None,
            seed: None,
            width: None,
            height: None,
        };
        assert!(resolve_output(nothing, |_| Ok(vec![1])).is_err());
    }

    #[test]
    fn quality_and_size_mapping_stay_inside_documented_gpt_image_values() {
        assert_eq!(openai_size(512, 512), "1024x1024");
        assert_eq!(openai_size(1024, 512), "1536x1024");
        assert_eq!(openai_size(512, 1024), "1024x1536");
        assert_eq!(openai_quality(8), "low");
        assert_eq!(openai_quality(20), "medium");
        assert_eq!(openai_quality(40), "high");
        // Effective steps are never silently inflated: a fixed-schedule
        // provider reports 0 rather than echoing the request.
        assert_eq!(ImageAdapter::Fal.effective_steps(20), 4);
        assert_eq!(ImageAdapter::OpenAi.effective_steps(20), 0);
        assert_eq!(ImageAdapter::Replicate.effective_steps(20), 0);
        assert_eq!(replicate_aspect_ratio(1024, 1024), "1:1");
        assert_eq!(replicate_aspect_ratio(768, 512), "3:2");
        assert_eq!(replicate_aspect_ratio(512, 768), "2:3");
    }
}

/// Transport tests: a real TCP server on loopback stands in for the provider,
/// so request framing, auth headers, status handling, queue polling and output
/// download are exercised over HTTP — not just as JSON fixtures.
#[cfg(test)]
mod transport_tests {
    use std::io::{BufRead, BufReader, Cursor, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;

    struct MockResponse {
        status: u16,
        headers: &'static str,
        body: Vec<u8>,
    }

    fn response(status: u16, body: impl Into<Vec<u8>>) -> MockResponse {
        MockResponse {
            status,
            headers: "Content-Type: application/json\r\n",
            body: body.into(),
        }
    }

    fn spawn_mock(
        build: impl FnOnce(&str) -> Vec<MockResponse>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let responses = build(&base);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut request_headers = String::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if line.to_ascii_lowercase().starts_with("content-length:") {
                        content_length = line
                            .split(':')
                            .nth(1)
                            .unwrap_or("0")
                            .trim()
                            .parse()
                            .unwrap_or(0);
                    }
                    request_headers.push_str(&line);
                }
                let mut request_body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut request_body);
                recorded.lock().unwrap().push(request_headers);
                let mut stream = stream;
                let head = format!(
                    "HTTP/1.1 {} X\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    response.status,
                    response.headers,
                    response.body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&response.body);
                let _ = stream.flush();
            }
        });
        (base, requests)
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(width, height));
        let mut buffer = Cursor::new(Vec::new());
        image
            .write_to(&mut buffer, image::ImageFormat::Png)
            .expect("encode png");
        buffer.into_inner()
    }

    fn stub_request() -> ImageGenerationRequest {
        ImageGenerationRequest {
            schema_version: 1,
            prompt: "a stone arch".into(),
            negative_prompt: None,
            width: 768,
            height: 512,
            seed: Some(7),
            steps: 20,
            guidance: 6.5,
            output_count: 1,
            checkpoint: None,
            intent: crate::image_generation::ImageIntent::ConceptArt,
        }
    }

    #[test]
    fn openai_transport_sends_auth_posts_json_and_resamples_native_output() {
        let encoded = base64_encode(&png(1024, 1024));
        let body = json!({ "model": "gpt-image-2.5-sunburst", "data": [{ "b64_json": encoded }] })
            .to_string();
        let (base, seen) = spawn_mock(|_| vec![response(200, body)]);

        let bytes = execute_at(
            ImageAdapter::OpenAi,
            &stub_request(),
            "sk-test-key",
            Some(&base),
        )
        .expect("openai transport runs");
        let result: Value = serde_json::from_slice(&bytes).expect("wrapper json");
        let inline = result["images"][0].as_str().expect("inline image");
        let decoded = base64_decode(inline).expect("decode inline image");
        let image = image::load_from_memory(&decoded).expect("valid png");
        // The provider rendered 1024 square; the job promised 768x512, so the
        // output is resampled and the native size is recorded.
        assert_eq!((image.width(), image.height()), (768, 512));
        assert_eq!(result["info"]["model"], "gpt-image-2.5-sunburst");
        assert_eq!(result["info"]["resampled_from"]["width"], 1024);
        assert_eq!(result["info"]["effective_steps"], 0);

        let headers = seen.lock().unwrap().join("\n").to_ascii_lowercase();
        assert!(headers.contains("authorization: bearer sk-test-key"));
        assert!(headers.contains("content-type: application/json"));
    }

    #[test]
    fn transport_maps_auth_and_rate_limit_failures_without_leaking_the_key() {
        let (base, _) = spawn_mock(|_| {
            vec![response(
                401,
                json!({ "error": { "message": "Incorrect API key provided: sk-test-key" } })
                    .to_string(),
            )]
        });
        let error = execute_at(
            ImageAdapter::OpenAi,
            &stub_request(),
            "sk-test-key",
            Some(&base),
        )
        .expect_err("401 must fail");
        let message = error.to_string();
        assert!(matches!(error, ImageError::InvalidConfig(_)));
        assert!(!message.contains("sk-test-key"));

        let (base, _) = spawn_mock(|_| {
            vec![MockResponse {
                status: 429,
                headers: "Retry-After: 9\r\nContent-Type: application/json\r\n",
                body: json!({ "error": { "message": "rate limited" } })
                    .to_string()
                    .into_bytes(),
            }]
        });
        let error = execute_at(
            ImageAdapter::OpenAi,
            &stub_request(),
            "sk-test-key",
            Some(&base),
        )
        .expect_err("429 must fail");
        assert_eq!(error.retry_after_seconds(), Some(9));
        assert!(error.rate_limited());
    }

    #[test]
    fn fal_transport_submits_polls_completes_and_downloads_the_image() {
        let file = png(512, 512);
        let (base, seen) = spawn_mock(move |base| {
            let submitted = json!({
                "request_id": "req-1",
                "status_url": format!("{base}/status"),
                "response_url": format!("{base}/result"),
                "cancel_url": format!("{base}/cancel"),
                "queue_position": 0
            })
            .to_string();
            vec![
                response(200, submitted),
                response(202, json!({ "status": "IN_QUEUE", "queue_position": 0 }).to_string()),
                response(200, json!({ "status": "IN_PROGRESS" }).to_string()),
                response(200, json!({ "status": "COMPLETED" }).to_string()),
                response(
                    200,
                    json!({ "images": [{ "url": format!("{base}/image.png"), "width": 512, "height": 512 }], "seed": 7 })
                        .to_string(),
                ),
                MockResponse {
                    status: 200,
                    headers: "Content-Type: image/png\r\n",
                    body: file,
                },
            ]
        });

        let bytes = execute_at(ImageAdapter::Fal, &stub_request(), "fal-key", Some(&base))
            .expect("fal transport runs");
        let result: Value = serde_json::from_slice(&bytes).expect("wrapper json");
        let decoded = base64_decode(result["images"][0].as_str().unwrap()).unwrap();
        let image = image::load_from_memory(&decoded).unwrap();
        assert_eq!((image.width(), image.height()), (768, 512));
        assert_eq!(result["info"]["seed"], 7);
        assert_eq!(result["info"]["effective_steps"], 4);

        let headers = seen.lock().unwrap().join("\n").to_ascii_lowercase();
        assert!(headers.contains("authorization: key fal-key"));
    }

    #[test]
    fn a_queue_failure_surfaces_the_provider_message_instead_of_a_fake_image() {
        let (base, _) = spawn_mock(|base| {
            vec![
                response(
                    200,
                    json!({
                        "request_id": "req-2",
                        "status_url": format!("{base}/status"),
                        "response_url": format!("{base}/result")
                    })
                    .to_string(),
                ),
                response(
                    200,
                    json!({ "status": "COMPLETED", "error": "NSFW content detected" }).to_string(),
                ),
            ]
        });
        let error = execute_at(ImageAdapter::Fal, &stub_request(), "fal-key", Some(&base))
            .expect_err("failed prediction must not produce an image");
        assert!(error.to_string().contains("NSFW content detected"));
    }

    #[test]
    fn an_unreachable_provider_reports_unavailable_rather_than_a_fake_success() {
        // Nothing listens on this port: bind then drop to get a free one.
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let base = format!("http://127.0.0.1:{port}");
        let error = execute_at(
            ImageAdapter::Replicate,
            &stub_request(),
            "r8-token",
            Some(&base),
        )
        .expect_err("unreachable provider must fail");
        assert!(
            matches!(
                error,
                ImageError::Unavailable(_) | ImageError::Http(_) | ImageError::Timeout
            ),
            "unexpected error: {error}"
        );
    }

    fn remote_job(cancel_url: String) -> RemoteJob {
        RemoteJob {
            provider_id: FAL_PROVIDER_ID.into(),
            remote_id: "req-1".into(),
            status_url: None,
            result_url: None,
            cancel_url: Some(cancel_url),
            submitted_at_ms: 0,
            cancellable: true,
        }
    }

    #[test]
    fn cancellation_maps_each_documented_provider_answer() {
        let (base, _) = spawn_mock(|_base| {
            vec![
                response(200, json!({ "status": "OK" }).to_string()),
                response(
                    202,
                    json!({ "status": "CANCELLATION_REQUESTED" }).to_string(),
                ),
                response(400, json!({ "status": "ALREADY_COMPLETED" }).to_string()),
                response(404, json!({ "status": "NOT_FOUND" }).to_string()),
            ]
        });
        let job = remote_job(format!("{base}/cancel"));
        assert_eq!(
            cancel_at(ImageAdapter::Fal, &job, "fal-key", true).unwrap(),
            CancelOutcome::Confirmed
        );
        assert_eq!(
            cancel_at(ImageAdapter::Fal, &job, "fal-key", true).unwrap(),
            CancelOutcome::Requested
        );
        assert_eq!(
            cancel_at(ImageAdapter::Fal, &job, "fal-key", true).unwrap(),
            CancelOutcome::AlreadyCompleted
        );
        assert_eq!(
            cancel_at(ImageAdapter::Fal, &job, "fal-key", true).unwrap(),
            CancelOutcome::Failed
        );
    }

    #[test]
    fn cancellation_never_trusts_a_foreign_url_and_openai_reports_unsupported() {
        // No server is started: a call would fail, so a returned Unsupported
        // proves the guard refused before any network use.
        let hostile = remote_job("https://attacker.test/steal".into());
        assert_eq!(
            cancel(ImageAdapter::Fal, &hostile, "fal-key").unwrap(),
            CancelOutcome::Unsupported
        );
        assert!(!allowed_remote_url(
            ImageAdapter::Fal,
            "http://queue.fal.run/x",
            false
        ));
        assert!(allowed_remote_url(
            ImageAdapter::Fal,
            "https://queue.fal.run/fal-ai/flux/requests/1/cancel",
            false
        ));
        assert!(!allowed_remote_url(
            ImageAdapter::Replicate,
            "https://api.replicate.com/attacker",
            false
        ));
        assert!(allowed_remote_url(
            ImageAdapter::Replicate,
            "https://api.replicate.com/v1/predictions/abc/cancel",
            false
        ));
        assert!(!allowed_remote_url(
            ImageAdapter::Fal,
            "https://user:pass@queue.fal.run/x",
            false
        ));

        let openai = RemoteJob {
            provider_id: OPENAI_PROVIDER_ID.into(),
            ..remote_job("https://api.openai.com/v1/images/x".into())
        };
        assert_eq!(
            cancel(ImageAdapter::OpenAi, &openai, "sk-test").unwrap(),
            CancelOutcome::Unsupported
        );
    }

    #[test]
    fn a_submission_record_keeps_only_provider_owned_urls_and_no_credential() {
        let submitted = json!({
            "request_id": "req-9",
            "status_url": "https://queue.fal.run/fal-ai/flux/requests/req-9/status",
            "response_url": "https://queue.fal.run/fal-ai/flux/requests/req-9",
            "cancel_url": "https://queue.fal.run/fal-ai/flux/requests/req-9/cancel"
        });
        let submission = ImageAdapter::Fal
            .parse_submission("fal-secret-key", submitted.to_string().as_bytes())
            .expect("parses");
        let record = RemoteJob::from_submission(ImageAdapter::Fal, &submission);
        assert_eq!(record.remote_id, "req-9");
        assert!(record.cancellable);
        let persisted = serde_json::to_string(&record).unwrap();
        assert!(!persisted.contains("fal-secret-key"));
        assert!(persisted.contains("cancelUrl"));

        // A provider that returns a foreign cancel URL gets it dropped.
        let hostile = json!({
            "request_id": "req-10",
            "status_url": "https://evil.test/status",
            "response_url": "https://evil.test/result",
            "cancel_url": "https://evil.test/cancel"
        });
        let submission = ImageAdapter::Fal
            .parse_submission("k", hostile.to_string().as_bytes())
            .expect("parses");
        let record = RemoteJob::from_submission(ImageAdapter::Fal, &submission);
        assert!(record.status_url.is_none());
        assert!(record.cancel_url.is_none());
        assert!(!record.cancellable);
    }

    #[test]
    fn reconciliation_reads_status_and_never_submits() {
        let (base, seen) = spawn_mock(|_base| {
            vec![
                response(200, json!({ "status": "IN_PROGRESS" }).to_string()),
                response(200, json!({ "status": "COMPLETED" }).to_string()),
                response(
                    200,
                    json!({ "status": "COMPLETED", "error": "NSFW content detected" }).to_string(),
                ),
            ]
        });
        let job = RemoteJob {
            provider_id: FAL_PROVIDER_ID.into(),
            remote_id: "req-1".into(),
            status_url: Some(format!("{base}/status")),
            result_url: None,
            cancel_url: None,
            submitted_at_ms: 0,
            cancellable: false,
        };
        assert_eq!(
            query_remote_status_at(ImageAdapter::Fal, &job, "fal-key", true).state,
            "remote_running"
        );
        assert_eq!(
            query_remote_status_at(ImageAdapter::Fal, &job, "fal-key", true).state,
            "remote_completed"
        );
        assert_eq!(
            query_remote_status_at(ImageAdapter::Fal, &job, "fal-key", true).state,
            "remote_failed"
        );

        let requests = seen.lock().unwrap().join("\n").to_ascii_lowercase();
        // Only status GETs: nothing here can create a new paid generation.
        assert_eq!(requests.matches("get /status").count(), 3);
        assert!(!requests.contains("post "));
    }

    #[test]
    fn reconciliation_reports_unknown_when_the_provider_cannot_be_reached() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let job = RemoteJob {
            provider_id: FAL_PROVIDER_ID.into(),
            remote_id: "req-2".into(),
            status_url: Some(format!("http://127.0.0.1:{port}/status")),
            result_url: None,
            cancel_url: None,
            submitted_at_ms: 0,
            cancellable: false,
        };
        let status = query_remote_status_at(ImageAdapter::Fal, &job, "fal-key", true);
        // Unreachable is never "completed" and never "failed".
        assert_eq!(status.state, "remote_status_unknown");
    }

    #[test]
    fn adapter_manifests_are_enabled_only_with_a_credential() {
        let manifest = ImageAdapter::OpenAi.manifest();
        assert_eq!(manifest.provider_id, OPENAI_PROVIDER_ID);
        assert_eq!(
            manifest.execution_mode,
            crate::providers::ExecutionMode::RemoteApi
        );
        assert_eq!(
            manifest.classification,
            crate::providers::Classification::Remote
        );
        assert!(
            manifest
                .capabilities
                .contains(&crate::providers::Capability::TextToImage)
        );
        assert!(
            !manifest
                .capabilities
                .contains(&crate::providers::Capability::ImageToImage)
        );
        // Enabled state tracks the credential, so an unconfigured adapter can
        // never be validated into a job.
        assert_eq!(
            manifest.enabled,
            ImageAdapter::OpenAi.credential().is_some()
        );
        assert!(is_adapter_provider("cloud.fal"));
        assert!(!is_adapter_provider("cloud.gemini"));
        assert!(!is_adapter_provider("local.a1111"));
    }
}
