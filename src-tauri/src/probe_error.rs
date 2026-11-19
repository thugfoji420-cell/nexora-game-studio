//! Typed engine probe failures.
//!
//! Health probes used to return a free-form string, and the watchdog was once
//! tempted to interpret that string ("connection refused" vs "timeout"). Wording
//! is not a contract: reqwest renders a refused connection as
//! `error sending request for url (...)`, so text matching classified a healthy
//! demand-started engine as Failed.
//!
//! Every probe now fails with a [`ProbeFailure`] whose [`ProbeFailureKind`] is
//! derived from typed evidence only: `reqwest::Error` flags, the `io::ErrorKind`
//! found by walking the error source chain, the HTTP status code, or the exact
//! code path that produced it. The sanitized detail string is for humans; no
//! decision anywhere in the engine lifecycle reads it.

use serde::{Deserialize, Serialize};
use std::error::Error as StdError;

/// Why a probe failed. The order here is the order the UI lists them in.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeFailureKind {
    /// Nothing answered at the address (DNS, adapter, refused at the network
    /// layer without a more specific typed cause).
    Unreachable,
    /// The host answered, but nothing is listening on the port.
    ConnectionRefused,
    /// The probe exceeded its deadline (connect, read or our own budget).
    Timeout,
    /// The service answered with a non-success HTTP status.
    HttpStatus,
    /// The response did not look like the expected service (or the executable
    /// check returned an unexpected result).
    InvalidResponse,
    /// A body could not be decoded/parsed.
    Parse,
    /// The runtime is not configured, or the probe has no address to use.
    Configuration,
    /// The configured launcher/executable does not exist.
    MissingExecutable,
    /// The OS refused access to the executable or endpoint.
    Permission,
    /// Anything else; retained so a new transport error is still reportable.
    Unknown,
}

impl ProbeFailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::ConnectionRefused => "connection_refused",
            Self::Timeout => "timeout",
            Self::HttpStatus => "http_status",
            Self::InvalidResponse => "invalid_response",
            Self::Parse => "parse",
            Self::Configuration => "configuration",
            Self::MissingExecutable => "missing_executable",
            Self::Permission => "permission",
            Self::Unknown => "unknown",
        }
    }

    /// A probe failure that is the *expected* resting state of a demand-started
    /// engine that is not running. Used only to keep the wording honest; the
    /// lifecycle decision itself is made by `engine_state::classify`.
    pub fn is_expected_idle(self) -> bool {
        matches!(self, Self::Unreachable | Self::ConnectionRefused)
    }
}

/// A typed probe failure with a sanitized, human-readable detail string.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeFailure {
    pub kind: ProbeFailureKind,
    pub detail: String,
    /// Host/port or executable path. Query strings and credentials removed.
    pub endpoint: Option<String>,
    /// HTTP status code when the failure came from a response.
    pub status: Option<u16>,
}

impl ProbeFailure {
    pub fn new(kind: ProbeFailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: sanitize_detail(detail.into()),
            endpoint: None,
            status: None,
        }
    }

    pub fn at(mut self, endpoint: impl Into<String>) -> Self {
        let endpoint = sanitize_endpoint(&endpoint.into());
        if !endpoint.is_empty() {
            self.endpoint = Some(endpoint);
        }
        self
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self.kind = ProbeFailureKind::HttpStatus;
        self
    }

    pub fn timeout(detail: impl Into<String>) -> Self {
        Self::new(ProbeFailureKind::Timeout, detail)
    }

    pub fn configuration(detail: impl Into<String>) -> Self {
        Self::new(ProbeFailureKind::Configuration, detail)
    }

    pub fn missing_executable(detail: impl Into<String>) -> Self {
        Self::new(ProbeFailureKind::MissingExecutable, detail)
    }

    pub fn invalid_response(detail: impl Into<String>) -> Self {
        Self::new(ProbeFailureKind::InvalidResponse, detail)
    }

    /// Classify a transport error without reading its message.
    pub fn from_reqwest(error: &reqwest::Error) -> Self {
        let kind = if error.is_timeout() {
            ProbeFailureKind::Timeout
        } else if error.is_connect() {
            io_kind_of(error)
                .map(classify_io_kind)
                .unwrap_or(ProbeFailureKind::ConnectionRefused)
        } else if error.is_body() || error.is_decode() {
            ProbeFailureKind::InvalidResponse
        } else {
            io_kind_of(error)
                .map(classify_io_kind)
                .unwrap_or(ProbeFailureKind::Unknown)
        };
        let mut failure = Self::new(kind, error.to_string());
        if let Some(url) = error.url() {
            failure.endpoint = Some(sanitize_endpoint(url.as_str()));
        }
        failure
    }

    /// Classify a plain IO error (subprocess spawn, file access).
    pub fn from_io(error: &std::io::Error) -> Self {
        Self::new(classify_io_kind(error.kind()), error.to_string())
    }
}

impl std::fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "probe {}: {}", self.kind.as_str(), self.detail)
    }
}

impl StdError for ProbeFailure {}

/// The `io::ErrorKind` buried in an error's source chain, if any.
fn io_kind_of(error: &(dyn StdError + 'static)) -> Option<std::io::ErrorKind> {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    // The chain is short (reqwest → hyper → io); bound it anyway.
    for _ in 0..12 {
        let inner = current?;
        if let Some(io) = inner.downcast_ref::<std::io::Error>() {
            return Some(io.kind());
        }
        current = inner.source();
    }
    None
}

pub fn classify_io_kind(kind: std::io::ErrorKind) -> ProbeFailureKind {
    match kind {
        std::io::ErrorKind::ConnectionRefused => ProbeFailureKind::ConnectionRefused,
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => ProbeFailureKind::Timeout,
        std::io::ErrorKind::PermissionDenied => ProbeFailureKind::Permission,
        std::io::ErrorKind::NotFound => ProbeFailureKind::MissingExecutable,
        std::io::ErrorKind::AddrNotAvailable
        | std::io::ErrorKind::NotConnected
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::HostUnreachable
        | std::io::ErrorKind::NetworkUnreachable => ProbeFailureKind::Unreachable,
        std::io::ErrorKind::InvalidData => ProbeFailureKind::InvalidResponse,
        _ => ProbeFailureKind::Unknown,
    }
}

/// Strip credentials, query strings and fragments from a URL, and redact
/// anything that looks like a secret. Never returns a value longer than 300
/// characters so a pathological error cannot bloat an event row.
pub fn sanitize_endpoint(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_fragment = trimmed.split('#').next().unwrap_or("");
    let no_query = without_fragment.split('?').next().unwrap_or("");
    // scheme://user:pass@host/path → scheme://host/path
    if let Some((scheme, rest)) = no_query.split_once("://") {
        let authority_and_path = match rest.split_once('/') {
            Some((authority, path)) => (authority, format!("/{path}")),
            None => (rest, String::new()),
        };
        let host = authority_and_path
            .0
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(authority_and_path.0);
        return truncate(&format!("{scheme}://{host}{}", authority_and_path.1), 300);
    }
    truncate(no_query, 300)
}

/// Redact secret-shaped text and URL query strings from a detail string.
pub fn sanitize_detail(raw: String) -> String {
    let mut text = raw.replace(['\r', '\n'], " ");
    // Bearer/authorization headers, api keys and passwords in any casing.
    for marker in [
        "authorization:",
        "bearer ",
        "api_key=",
        "apikey=",
        "token=",
        "password=",
    ] {
        text = redact_after(&text, marker);
    }
    // Bare sk-… style keys.
    text = redact_openai_style_keys(&text);
    // Any URL in the text loses its query string and userinfo.
    text = rewrite_urls(&text);
    truncate(&text, 500)
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let kept: String = value.chars().take(max).collect();
    format!("{kept}…")
}

fn redact_after(text: &str, marker: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(found) = lower[cursor..].find(marker) {
        let start = cursor + found;
        out.push_str(&text[cursor..start + marker.len()]);
        let rest = &text[start + marker.len()..];
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '&' || c == '"' || c == '\'')
            .unwrap_or(rest.len());
        out.push_str("[redacted]");
        cursor = start + marker.len() + end;
    }
    out.push_str(&text[cursor.min(text.len())..]);
    out
}

fn redact_openai_style_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        let looks_secret = token.len() >= 20
            && (token.starts_with("sk-")
                || token.starts_with("sk_")
                || token.starts_with("hf_")
                || token.starts_with("ghp_"));
        if looks_secret {
            out.push_str("[redacted]");
        } else {
            out.push_str(token);
        }
        token.clear();
    };
    for ch in text.chars() {
        if ch.is_whitespace() || ch == '"' || ch == '\'' {
            flush(&mut token, &mut out);
            out.push(ch);
        } else {
            token.push(ch);
        }
    }
    flush(&mut token, &mut out);
    out
}

fn rewrite_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("://") {
        // Include the scheme: walk back to the previous separator.
        let scheme_start = rest[..start]
            .rfind(|c: char| c.is_whitespace() || c == '(' || c == '"' || c == '\'')
            .map(|index| index + 1)
            .unwrap_or(0);
        out.push_str(&rest[..scheme_start]);
        let candidate = &rest[scheme_start..];
        let end = candidate
            .find(|c: char| c.is_whitespace() || c == ')' || c == '"' || c == '\'')
            .unwrap_or(candidate.len());
        out.push_str(&sanitize_endpoint(&candidate[..end]));
        rest = &candidate[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_kinds_map_to_typed_probe_failures() {
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::ConnectionRefused),
            ProbeFailureKind::ConnectionRefused
        );
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::TimedOut),
            ProbeFailureKind::Timeout
        );
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::PermissionDenied),
            ProbeFailureKind::Permission
        );
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::NotFound),
            ProbeFailureKind::MissingExecutable
        );
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::NetworkUnreachable),
            ProbeFailureKind::Unreachable
        );
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::InvalidData),
            ProbeFailureKind::InvalidResponse
        );
        assert_eq!(
            classify_io_kind(std::io::ErrorKind::Other),
            ProbeFailureKind::Unknown
        );
    }

    #[test]
    fn a_refused_io_error_is_classified_without_reading_its_message() {
        // Wording deliberately does not say "connection refused": the io kind
        // is what decides.
        let error = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert_eq!(
            ProbeFailure::from_io(&error).kind,
            ProbeFailureKind::ConnectionRefused
        );
    }

    #[test]
    fn http_status_failure_keeps_the_code_and_is_not_a_timeout() {
        let failure = ProbeFailure::new(ProbeFailureKind::HttpStatus, "A1111 returned 500")
            .at("http://127.0.0.1:7860/sdapi/v1/options")
            .with_status(500);
        assert_eq!(failure.kind, ProbeFailureKind::HttpStatus);
        assert_eq!(failure.status, Some(500));
        assert_eq!(
            failure.endpoint.as_deref(),
            Some("http://127.0.0.1:7860/sdapi/v1/options")
        );
    }

    #[test]
    fn missing_executable_and_configuration_are_distinct() {
        assert_eq!(
            ProbeFailure::missing_executable("Launcher not found").kind,
            ProbeFailureKind::MissingExecutable
        );
        assert_eq!(
            ProbeFailure::configuration("Blender executable not configured").kind,
            ProbeFailureKind::Configuration
        );
        assert_eq!(
            ProbeFailure::invalid_response("unexpected --version output").kind,
            ProbeFailureKind::InvalidResponse
        );
        assert_eq!(
            ProbeFailure::new(ProbeFailureKind::Parse, "bad json").kind,
            ProbeFailureKind::Parse
        );
        assert_eq!(
            ProbeFailure::new(ProbeFailureKind::Unreachable, "no route").kind,
            ProbeFailureKind::Unreachable
        );
        assert_eq!(
            ProbeFailure::timeout("deadline").kind,
            ProbeFailureKind::Timeout
        );
    }

    #[test]
    fn endpoint_sanitizing_drops_credentials_and_query_strings() {
        assert_eq!(
            sanitize_endpoint("http://user:pass@127.0.0.1:7860/health?token=abc#x"),
            "http://127.0.0.1:7860/health"
        );
        assert_eq!(
            sanitize_endpoint("https://api.example.com/v1?key=sk-secret"),
            "https://api.example.com/v1"
        );
        assert_eq!(sanitize_endpoint("C:\\AI\\ComfyUI"), "C:\\AI\\ComfyUI");
    }

    #[test]
    fn detail_sanitizing_redacts_secrets_and_url_queries() {
        let detail = sanitize_detail(
            "request to http://127.0.0.1:7860/x?api_key=abc failed; Authorization: Bearer sk-live-1234567890abcdefghij".into(),
        );
        assert!(!detail.contains("api_key=abc"), "{detail}");
        assert!(!detail.contains("sk-live-1234567890abcdefghij"), "{detail}");
        assert!(!detail.contains("Authorization: Bearer"), "{detail}");
        assert!(detail.contains("127.0.0.1:7860/x"), "{detail}");
        assert!(detail.contains("[redacted]"), "{detail}");
    }

    #[test]
    fn long_details_are_bounded() {
        let detail = sanitize_detail("x".repeat(4000));
        assert!(detail.chars().count() <= 501);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn expected_idle_failures_are_only_the_not_running_cases() {
        assert!(ProbeFailureKind::ConnectionRefused.is_expected_idle());
        assert!(ProbeFailureKind::Unreachable.is_expected_idle());
        // A timeout against a service we are waiting for is not "normal idle".
        assert!(!ProbeFailureKind::Timeout.is_expected_idle());
        assert!(!ProbeFailureKind::HttpStatus.is_expected_idle());
        assert!(!ProbeFailureKind::Permission.is_expected_idle());
    }

    #[test]
    fn display_names_the_kind_so_logs_are_actionable() {
        let failure = ProbeFailure::timeout("read timed out");
        assert_eq!(failure.to_string(), "probe timeout: read timed out");
    }
}
