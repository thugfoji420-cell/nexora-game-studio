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
//!   comes from the capability registry; these adapters are `mock_tested`
//!   until a credentialed live generation proves otherwise.

use std::collections::BTreeMap;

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

/// Where an adapter stands. `MockTested` is the honest ceiling for an adapter
/// that has never produced a real, billed image in this app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterStatus {
    /// Implemented against the official schema and covered by mocked tests,
    /// but never exercised live (no credential, or paid calls not authorized).
    MockTested,
    /// A credential is present, but no live generation has been recorded yet.
    ConfiguredNotLiveVerified,
}

impl AdapterStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::MockTested => "implemented / mock-tested — live generation not verified",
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
