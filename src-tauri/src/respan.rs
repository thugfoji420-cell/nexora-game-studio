//! Respan span exporter — the Rust counterpart of `server/tracing.ts`.
//!
//! Nexora's model calls are raw HTTP made from Rust (`llm.rs`,
//! `openrouter.rs`), so each LLM invocation is wrapped in an
//! OpenInference-shaped span and exported as **OTLP/HTTP JSON** — the exact
//! wire format the JS SDK's `OTLPTraceExporter` produces — to
//! `{RESPAN_BASE_URL | https://api.respan.ai}/api/v2/traces` with
//! `Authorization: Bearer {RESPAN_API_KEY}`. Rust and Node spans therefore
//! land in the same Respan project.
//!
//! Contract (mirrors `initRespanTracing`): tracing is OFF unless
//! `RESPAN_API_KEY` is set — with no key no exporter exists and no network
//! traffic happens. Export is fire-and-forget on a detached thread with a
//! short timeout: a slow or dead collector can never fail or delay an LLM
//! call. LLM request configuration is never touched — tracing only.

use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use uuid::Uuid;

/// Collector default — same as the JS SDK's.
pub const DEFAULT_BASE_URL: &str = "https://api.respan.ai";
const SERVICE_NAME: &str = "nexora-game-studio";
const SCOPE_NAME: &str = "nexora-game-studio";
/// OTLP `SPAN_KIND_CLIENT`.
const SPAN_KIND_CLIENT: u32 = 3;
const EXPORT_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolve the collector endpoint exactly like the JS SDK's
/// `_resolveBaseURL`: strip a trailing `/`, then a trailing `/api`, then
/// append `/api/v2/traces`.
pub fn resolve_endpoint(base_url: &str) -> String {
    let mut base = base_url.trim();
    if let Some(stripped) = base.strip_suffix('/') {
        base = stripped;
    }
    if let Some(stripped) = base.strip_suffix("/api") {
        base = stripped;
    }
    format!("{base}/api/v2/traces")
}

/// Collector coordinates. No `Debug` on purpose — it holds the API key and
/// must never end up in a log line.
#[derive(Clone)]
pub struct RespanConfig {
    /// Fully resolved `POST` target, e.g. `https://api.respan.ai/api/v2/traces`.
    pub endpoint: String,
    api_key: String,
}

impl RespanConfig {
    /// `None` when the API key is empty/whitespace — the off switch,
    /// mirroring `initRespanTracing`'s `RESPAN_API_KEY` gate.
    pub fn new(api_key: &str, base_url: Option<&str>) -> Option<Self> {
        let api_key = api_key.trim();
        if api_key.is_empty() {
            return None;
        }
        let base = match base_url.map(str::trim) {
            Some(base) if !base.is_empty() => base.to_string(),
            _ => DEFAULT_BASE_URL.to_string(),
        };
        Some(Self {
            endpoint: resolve_endpoint(&base),
            api_key: api_key.to_string(),
        })
    }

    /// Environment configuration: `RESPAN_API_KEY` (required) plus the
    /// optional `RESPAN_BASE_URL` — the same variables the Node side reads.
    pub fn from_env() -> Option<Self> {
        Self::new(
            &std::env::var("RESPAN_API_KEY").unwrap_or_default(),
            std::env::var("RESPAN_BASE_URL").ok().as_deref(),
        )
    }
}

static GLOBAL: RwLock<Option<RespanConfig>> = RwLock::new(None);

/// Install (or with `None`, remove) the process-wide exporter. App setup
/// calls this once with [`RespanConfig::from_env()`]; tests inject their own
/// collector. Returns whether tracing is now on.
pub fn install(config: Option<RespanConfig>) -> bool {
    let enabled = config.is_some();
    *GLOBAL.write().unwrap() = config;
    enabled
}

/// Whether LLM spans are currently exported.
pub fn enabled() -> bool {
    GLOBAL.read().unwrap().is_some()
}

enum Status {
    Ok,
    Error(String),
}

/// One LLM invocation as a span. Inert (a few dropped fields) when tracing
/// is off.
pub struct LlmSpan {
    config: Option<RespanConfig>,
    name: String,
    started: SystemTime,
    attributes: Vec<(String, String)>,
}

impl LlmSpan {
    /// Start a span for one LLM invocation.
    pub fn start(name: &str) -> Self {
        Self {
            config: GLOBAL.read().unwrap().clone(),
            name: name.to_string(),
            started: SystemTime::now(),
            attributes: Vec::new(),
        }
    }

    /// Record a string attribute; a later call replaces an earlier value
    /// for the same key.
    pub fn attr(&mut self, key: &str, value: &str) {
        match self.attributes.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value.to_string(),
            None => self.attributes.push((key.to_string(), value.to_string())),
        }
    }

    /// End successfully: record output text (and token count when known)
    /// and export the span without blocking the caller.
    pub fn end_ok(mut self, output: &str, token_count: Option<u32>) {
        self.attr("output.value", output);
        if let Some(tokens) = token_count {
            self.attr("llm.token_count.total", &tokens.to_string());
        }
        self.finish(Status::Ok);
    }

    /// End as failed: the OTLP status carries the error message.
    pub fn end_err(self, message: &str) {
        self.finish(Status::Error(message.to_string()));
    }

    fn finish(self, status: Status) {
        let Some(config) = self.config.clone() else {
            return; // tracing off — nothing was requested
        };
        let payload = otlp_payload(&self.export_json(&status));
        std::thread::spawn(move || {
            if let Err(err) = export_blocking(&config, &payload) {
                tracing::debug!("respan span export failed: {err}");
            }
        });
    }

    /// OTLP span JSON for this invocation.
    fn export_json(&self, status: &Status) -> Value {
        let (trace_id, span_id) = fresh_ids();
        let mut attributes = vec![attr("openinference.span.kind", "LLM")];
        attributes.extend(self.attributes.iter().map(|(k, v)| attr(k, v)));
        json!({
            "traceId": trace_id,
            "spanId": span_id,
            "name": self.name,
            "kind": SPAN_KIND_CLIENT,
            "startTimeUnixNano": nanos(self.started),
            "endTimeUnixNano": nanos(SystemTime::now()),
            "attributes": attributes,
            "status": match status {
                Status::Ok => json!({"code": 1}),
                Status::Error(message) => json!({"code": 2, "message": message}),
            },
        })
    }
}

fn attr(key: &str, value: &str) -> Value {
    json!({ "key": key, "value": { "stringValue": value } })
}

fn nanos(time: SystemTime) -> String {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string()
}

/// Fresh 32-hex trace id and 16-hex span id (OTLP protojson uses hex
/// strings).
fn fresh_ids() -> (String, String) {
    let trace_id = Uuid::now_v7().simple().to_string();
    let span_id = trace_id[..16].to_string();
    (trace_id, span_id)
}

/// Wrap one span in an OTLP `ExportTraceServiceRequest` (protojson shape,
/// what `@opentelemetry/exporter-trace-otlp-http` sends).
fn otlp_payload(span: &Value) -> Value {
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [attr("service.name", SERVICE_NAME)]
            },
            "scopeSpans": [{
                "scope": { "name": SCOPE_NAME, "version": env!("CARGO_PKG_VERSION") },
                "spans": [span]
            }]
        }]
    })
}

/// POST one payload to the collector. Synchronous on purpose: `finish` runs
/// it on a detached thread, and tests can run it directly against a mock.
fn export_blocking(config: &RespanConfig, payload: &Value) -> Result<(), String> {
    let response = export_client()
        .post(&config.endpoint)
        .header("Authorization", format!("Bearer {}", config.api_key))
        .header("Content-Type", "application/json")
        .json(payload)
        .send()
        .map_err(|e| format!("request failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("collector responded {}", response.status()));
    }
    Ok(())
}

fn export_client() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(EXPORT_TIMEOUT)
            .build()
            .expect("reqwest blocking client")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_matches_the_js_sdk_normalization() {
        assert_eq!(
            resolve_endpoint("https://api.respan.ai"),
            "https://api.respan.ai/api/v2/traces"
        );
        assert_eq!(
            resolve_endpoint("https://api.respan.ai/"),
            "https://api.respan.ai/api/v2/traces"
        );
        assert_eq!(
            resolve_endpoint("https://api.respan.ai/api"),
            "https://api.respan.ai/api/v2/traces"
        );
        assert_eq!(
            resolve_endpoint("https://api.respan.ai/api/"),
            "https://api.respan.ai/api/v2/traces"
        );
        assert_eq!(
            resolve_endpoint("http://127.0.0.1:9999"),
            "http://127.0.0.1:9999/api/v2/traces"
        );
    }

    #[test]
    fn no_api_key_means_tracing_is_off() {
        assert!(RespanConfig::new("", None).is_none());
        assert!(RespanConfig::new("   ", None).is_none());
        assert!(RespanConfig::new("", Some("https://api.respan.ai")).is_none());

        let config = RespanConfig::new(" key ", None).expect("key set");
        assert_eq!(config.endpoint, "https://api.respan.ai/api/v2/traces");
        let loopback = RespanConfig::new("key", Some("http://127.0.0.1:9999/")).expect("key set");
        assert_eq!(loopback.endpoint, "http://127.0.0.1:9999/api/v2/traces");
    }

    #[test]
    fn span_payload_is_otlp_json_with_openinference_attributes() {
        let mut span = LlmSpan {
            config: None,
            name: "llm.chat".into(),
            started: SystemTime::now(),
            attributes: Vec::new(),
        };
        span.attr("llm.model_name", "test-model");
        span.attr("llm.model_name", "test-model-v2"); // replaces
        span.attr("input.value", "hello");
        let payload = otlp_payload(&span.export_json(&Status::Ok));
        let span = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0];

        assert_eq!(span["name"], "llm.chat");
        assert_eq!(span["kind"], SPAN_KIND_CLIENT);
        assert_eq!(span["status"]["code"], 1);
        assert!(span["traceId"].as_str().unwrap().len() == 32);
        assert!(span["spanId"].as_str().unwrap().len() == 16);
        assert!(span["startTimeUnixNano"].is_string());
        assert!(span["endTimeUnixNano"].is_string());
        // No duplicate key, and the OpenInference LLM marker is present.
        let model_attrs: Vec<_> = span["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["key"] == "llm.model_name")
            .collect();
        assert_eq!(model_attrs.len(), 1);
        assert_eq!(model_attrs[0]["value"]["stringValue"], "test-model-v2");
        assert_eq!(span["attributes"][0]["key"], "openinference.span.kind");
        assert_eq!(span["attributes"][0]["value"]["stringValue"], "LLM");
        assert_eq!(
            payload["resourceSpans"][0]["resource"]["attributes"][0]["value"]["stringValue"],
            SERVICE_NAME
        );
    }

    #[test]
    fn failed_spans_carry_the_error_in_the_otlp_status() {
        let span = LlmSpan {
            config: None,
            name: "llm.chat".into(),
            started: SystemTime::now(),
            attributes: Vec::new(),
        };
        let json = span.export_json(&Status::Error("api: boom".into()));
        assert_eq!(json["status"]["code"], 2);
        assert_eq!(json["status"]["message"], "api: boom");
    }

    #[test]
    fn export_posts_otlp_json_with_bearer_auth() {
        let server = test_support::MockHttpServer::serve_with(1, |_, _| {
            test_support::json_response(200, "OK", "{}")
        });
        let config = RespanConfig::new("test-key", Some(server.base_url())).expect("key set");
        let payload = otlp_payload(&json!({ "stub": true }));

        export_blocking(&config, &payload).expect("export succeeds");

        let requests = server.requests();
        let request = &requests[0];
        assert!(request.request_line().starts_with("POST /api/v2/traces"));
        assert!(
            request
                .head()
                .to_lowercase()
                .contains("authorization: bearer test-key")
        );
        let body: Value = serde_json::from_str(&request.body_string()).expect("valid JSON body");
        assert!(body["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["stub"].is_boolean());
    }

    #[test]
    fn export_failure_is_an_error_never_a_panic() {
        // Port 1 (privileged) refuses loopback connections immediately.
        let config = RespanConfig::new("test-key", Some("http://127.0.0.1:1")).expect("key set");
        assert!(export_blocking(&config, &json!({})).is_err());
    }
}
