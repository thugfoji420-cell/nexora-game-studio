//! Phase 2 — capability-aware provider readiness.
//!
//! Before this module the asset factory decided Automatic1111 was ready when
//! TCP port 7860 accepted a connection. A port answers before the API is
//! usable (a cold server, `--api` missing, no checkpoint loaded), so the router
//! advertised a method that the image job then rejected — honest, but late.
//!
//! This module answers one question per provider/capability pair: *can this
//! capability run here, right now?* It distinguishes:
//!
//! * `Offline` — nothing is listening; the server is not running.
//! * `Starting` — the port accepts connections but the API has not answered
//!   yet (a server that is still booting, or a proxy in front of it).
//! * `Ready` — the API answered and named a usable capability.
//! * `Degraded` — the API answered but could not enumerate everything; the
//!   capability is usable, the evidence is incomplete.
//! * `Unavailable` — the API answered with a server-side failure.
//! * `Misconfigured` — the API is reachable but the capability cannot run
//!   (`--api` not enabled, authentication required, no checkpoint selected).
//!
//! The classifier is a pure function over `A1111Options`, so every state is
//! testable without a server. The live probe is a short, cached HTTP call and
//! never starts an engine.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const READINESS_SCHEMA_VERSION: u32 = 1;

/// The A1111 capability this module proves. Kept as the serde name of
/// `providers::Capability::TextToImage` so a reader can join the two.
pub const TEXT_TO_IMAGE: &str = "text_to_image";

/// The default local API address (`ImageProviderConfig::default().base_url`).
const A1111_BASE_URL: &str = "http://127.0.0.1:7860";
const A1111_HOST: &str = "127.0.0.1";
const A1111_PORT: u16 = 7860;

/// How long a probe result is reused. The router is called from UI actions, so
/// a few seconds keeps it fresh without probing once per keystroke.
const CACHE_TTL: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(350);
const READ_TIMEOUT: Duration = Duration::from_millis(1200);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessState {
    Offline,
    Starting,
    Ready,
    Degraded,
    Unavailable,
    Misconfigured,
    /// The provider is healthy but the machine cannot admit this work now
    /// (GPU/RAM budget). Distinct from a provider fault.
    ResourceBlocked,
    /// No canonical evidence exists yet for this provider/capability. It is
    /// not a fault and not health: the probe that would prove the capability
    /// has not been built. Unknown never admits execution.
    Unknown,
}

impl ReadinessState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReadinessState::Offline => "offline",
            ReadinessState::Starting => "starting",
            ReadinessState::Ready => "ready",
            ReadinessState::Degraded => "degraded",
            ReadinessState::Unavailable => "unavailable",
            ReadinessState::Misconfigured => "misconfigured",
            ReadinessState::ResourceBlocked => "resource_blocked",
            ReadinessState::Unknown => "unknown",
        }
    }

    /// The canonical mapping from the legacy provider health vocabulary, so a
    /// caller never has to invent its own translation.
    pub fn from_health(state: crate::providers::HealthState) -> Self {
        use crate::providers::HealthState;
        match state {
            HealthState::Healthy => ReadinessState::Ready,
            HealthState::Degraded => ReadinessState::Degraded,
            HealthState::Misconfigured => ReadinessState::Misconfigured,
            HealthState::Unavailable => ReadinessState::Unavailable,
            // Unknown never counts as readiness.
            HealthState::Unknown => ReadinessState::Unavailable,
        }
    }

    /// Whether this state may proceed to provider submission.
    ///
    /// Only Ready and Degraded do: Degraded is an explicit policy that says the
    /// probe could not enumerate everything but the capability answered. Every
    /// other state — including `Unknown`-derived `Unavailable` — fails closed.
    pub fn admits_execution(self) -> bool {
        matches!(self, ReadinessState::Ready | ReadinessState::Degraded)
    }

    /// Stable machine-readable code for an execution refusal. Callers keep
    /// their human message; this code is what tests and the UI can branch on.
    pub fn refusal_code(self) -> &'static str {
        match self {
            ReadinessState::Ready | ReadinessState::Degraded => "provider_admitted",
            ReadinessState::Offline | ReadinessState::Unavailable => "provider_unavailable",
            ReadinessState::Starting => "provider_starting",
            ReadinessState::Misconfigured => "provider_misconfigured",
            ReadinessState::ResourceBlocked => "resource_blocked",
            ReadinessState::Unknown => "provider_readiness_unknown",
        }
    }

    /// The legacy health value a provider registry should record for this
    /// readiness. `ResourceBlocked` is a machine condition, not a provider
    /// fault, so the provider itself still reports healthy.
    pub fn to_health(self) -> crate::providers::HealthState {
        use crate::providers::HealthState;
        match self {
            ReadinessState::Ready | ReadinessState::ResourceBlocked => HealthState::Healthy,
            ReadinessState::Degraded => HealthState::Degraded,
            ReadinessState::Misconfigured => HealthState::Misconfigured,
            ReadinessState::Offline
            | ReadinessState::Starting
            | ReadinessState::Unavailable
            | ReadinessState::Unknown => HealthState::Unavailable,
        }
    }

    /// Whether this state may satisfy a routing decision. Only `Ready` and
    /// `Degraded` can: `Degraded` still named a usable checkpoint.
    pub fn is_selectable(self) -> bool {
        matches!(self, ReadinessState::Ready | ReadinessState::Degraded)
    }

    /// The method state this readiness maps to. `Misconfigured` needs user
    /// configuration, everything else is simply not available right now.
    pub fn method_state(self) -> crate::creation_factory::MethodState {
        use crate::creation_factory::MethodState;
        match self {
            ReadinessState::Ready | ReadinessState::Degraded => MethodState::Ready,
            ReadinessState::Misconfigured => MethodState::RequiresConfiguration,
            ReadinessState::ResourceBlocked => MethodState::ResourceBlocked,
            ReadinessState::Offline
            | ReadinessState::Starting
            | ReadinessState::Unavailable
            | ReadinessState::Unknown => MethodState::Unavailable,
        }
    }
}

/// Which probe produced the evidence. A readiness claim always names its probe
/// so a TCP-only observation can never pass for an API check.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    Tcp,
    ApiOptions,
    Credential,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderReadiness {
    pub provider_id: String,
    pub capability: String,
    pub state: ReadinessState,
    /// One sentence safe to show a user. Never claims a generation ran.
    pub detail: String,
    pub probe: ProbeKind,
    pub checked_at_ms: u64,
}

impl ProviderReadiness {
    fn new(
        provider_id: &str,
        capability: &str,
        state: ReadinessState,
        detail: impl Into<String>,
        probe: ProbeKind,
    ) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            capability: capability.to_string(),
            state,
            detail: detail.into(),
            probe,
            checked_at_ms: now_ms(),
        }
    }

    pub fn is_selectable(&self) -> bool {
        self.state.is_selectable()
    }
}

/// The Blender capability the adapter can prove from a version answer: the
/// headless model-processing pipeline NEXORA already drives. No other Blender
/// capability has evidence yet.
pub const BLENDER_MODEL_PROCESSING: &str = "model_processing";
pub const BLENDER_PROVIDER_ID: &str = "local.blender";

/// Convert verified Blender evidence into canonical readiness.
///
/// Discovery stays in `blender::discover`; this adapter only classifies its
/// result together with the version answer. A configured path alone is not
/// readiness, and a capability without evidence stays Unknown.
pub fn blender_readiness(
    executable: Option<&std::path::Path>,
    capability: &str,
    validate: impl FnOnce(&std::path::Path) -> Result<String, String>,
) -> ProviderReadiness {
    let Some(executable) = executable else {
        return ProviderReadiness::new(
            BLENDER_PROVIDER_ID,
            capability,
            ReadinessState::Unavailable,
            "no Blender executable was found; install Blender or configure its path",
            ProbeKind::Credential,
        );
    };
    if capability != BLENDER_MODEL_PROCESSING {
        return ProviderReadiness::unknown(
            BLENDER_PROVIDER_ID,
            capability,
            "Blender evidence only covers headless model processing; this capability has no probe",
        );
    }
    match validate(executable) {
        Ok(version) if !version.trim().is_empty() => ProviderReadiness::new(
            BLENDER_PROVIDER_ID,
            capability,
            ReadinessState::Ready,
            format!(
                "Blender {version} answered its version query; headless processing is available"
            ),
            ProbeKind::Credential,
        ),
        Ok(_) => ProviderReadiness::unknown(
            BLENDER_PROVIDER_ID,
            capability,
            "the Blender version query returned no version, so headless processing is unproven",
        ),
        Err(error) => ProviderReadiness::new(
            BLENDER_PROVIDER_ID,
            capability,
            ReadinessState::Misconfigured,
            format!(
                "{} is not a usable Blender executable: {error}",
                executable.display()
            ),
            ProbeKind::Credential,
        ),
    }
}

/// Run production Blender discovery/version validation and return the one
/// canonical verdict for mesh dispatch. Commands and the job worker share
/// this helper so queue admission and claim-time revalidation cannot drift.
pub fn blender_mesh_readiness(
    manual_executable: Option<&Path>,
    capability: &str,
) -> ProviderReadiness {
    let info = crate::blender::find_and_validate_blender(manual_executable);
    blender_readiness_from_info(&info, capability)
}

/// Classify the already discovered Blender result with the canonical probe.
/// This keeps version evidence and path configuration separate: only a valid
/// version answer can make the verified processing capability Ready.
pub fn blender_readiness_from_info(
    info: &crate::blender::BlenderInfo,
    capability: &str,
) -> ProviderReadiness {
    if info.valid && info.version.as_deref().is_none_or(|version| version.trim().is_empty()) {
        return ProviderReadiness::unknown(
            BLENDER_PROVIDER_ID,
            capability,
            "the Blender version query returned no version, so headless processing is unproven",
        );
    }
    let path = info.executable_path.as_deref().map(std::path::Path::new);
    let evidence = if let Some(version) = info.version.clone() {
        Ok(version)
    } else if info.valid {
        Err(info
            .error
            .clone()
            .unwrap_or_else(|| "Blender reported no version".to_string()))
    } else {
        Err(info
            .error
            .clone()
            .unwrap_or_else(|| "Blender executable is not usable".to_string()))
    };
    blender_readiness(path, capability, move |_| evidence)
}

impl ProviderReadiness {
    /// A capability no probe can prove yet. The detail names the missing
    /// evidence so a later probe replaces this record instead of guessing.
    pub fn unknown(provider_id: &str, capability: &str, missing_evidence: &str) -> Self {
        Self::new(
            provider_id,
            capability,
            ReadinessState::Unknown,
            missing_evidence,
            ProbeKind::Credential,
        )
    }
}

/// A refusal to let a provider execute, with a code a caller can branch on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionRefusal {
    pub code: &'static str,
    pub provider_id: String,
    pub capability: String,
    pub detail: String,
}

impl ExecutionRefusal {
    pub fn message(&self) -> String {
        format!(
            "{} cannot execute {}: {}",
            self.provider_id, self.capability, self.detail
        )
    }
}

/// The one admission decision every execution path should use.
pub fn admit_execution(readiness: &ProviderReadiness) -> Result<(), ExecutionRefusal> {
    if readiness.state.admits_execution() {
        return Ok(());
    }
    Err(ExecutionRefusal {
        code: readiness.state.refusal_code(),
        provider_id: readiness.provider_id.clone(),
        capability: readiness.capability.clone(),
        detail: readiness.detail.clone(),
    })
}

/// Facts observed from Automatic1111's own options endpoint.
///
/// Every field is separately observable, so the classifier can name exactly
/// what is missing instead of collapsing to a boolean.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct A1111Options {
    /// Nothing is listening on the API port.
    pub port_closed: bool,
    /// The port accepted a connection.
    pub port_open: bool,
    /// The HTTP request failed after the port opened (timeout, reset, TLS...).
    pub transport_error: bool,
    /// HTTP status, when a response arrived.
    pub status: Option<u16>,
    /// `sd_model_checkpoint` from the options payload, trimmed. Empty means the
    /// server reported no selected checkpoint.
    pub checkpoint: Option<String>,
    /// Whether the payload also carried a usable model/options structure.
    pub api_available: bool,
    /// The server requires credentials the app does not have.
    pub auth_required: bool,
}

/// Classify Automatic1111 text-to-image readiness from observed facts.
///
/// The order of the rules is the point: a port that is open is *not* readiness,
/// and a reachable API with no checkpoint is misconfiguration, not unavailability.
pub fn classify_a1111(facts: &A1111Options) -> ReadinessState {
    if facts.port_closed {
        return ReadinessState::Offline;
    }
    if facts.transport_error {
        // The port answered but the API did not: a booting server or a proxy.
        return if facts.port_open {
            ReadinessState::Starting
        } else {
            ReadinessState::Offline
        };
    }
    if facts.auth_required {
        return ReadinessState::Misconfigured;
    }
    match facts.status {
        // `--api` missing: the web UI serves but the API route does not exist.
        Some(404) | Some(405) => ReadinessState::Misconfigured,
        Some(401) | Some(403) => ReadinessState::Misconfigured,
        Some(status) if status >= 500 => ReadinessState::Unavailable,
        Some(200) => {
            let has_checkpoint = facts
                .checkpoint
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty());
            if !has_checkpoint {
                return ReadinessState::Misconfigured;
            }
            if facts.api_available {
                ReadinessState::Ready
            } else {
                // The checkpoint is known but the rest of the capability
                // evidence could not be read: usable, not fully proven.
                ReadinessState::Degraded
            }
        }
        Some(_) => ReadinessState::Unavailable,
        None => ReadinessState::Starting,
    }
}

/// The canonical answer for "can this provider run this capability now?".
///
/// It refuses to collapse the questions the old code mixed: capability support,
/// provider health and machine admission are separate facts, and the weakest
/// one decides. `Unknown`/unsupported never becomes Ready.
pub fn capability_readiness(
    provider_id: &str,
    capability: &str,
    supported: bool,
    health: crate::providers::HealthState,
    admission_blocked: bool,
    detail: &str,
) -> ProviderReadiness {
    let state = if !supported {
        ReadinessState::Unavailable
    } else if admission_blocked {
        ReadinessState::ResourceBlocked
    } else {
        ReadinessState::from_health(health)
    };
    let detail = if !supported {
        format!("{provider_id} does not implement {capability}")
    } else if admission_blocked {
        a1111_detail(ReadinessState::ResourceBlocked).to_string()
    } else if detail.trim().is_empty() {
        a1111_detail(state).to_string()
    } else {
        detail.to_string()
    };
    ProviderReadiness::new(
        provider_id,
        capability,
        state,
        detail,
        ProbeKind::Credential,
    )
}

pub fn a1111_detail(state: ReadinessState) -> &'static str {
    match state {
        ReadinessState::Ready => {
            "Automatic1111 answered its API and named a checkpoint; images render locally at no cost"
        }
        ReadinessState::Degraded => {
            "Automatic1111 answered its API with a checkpoint, but could not list everything it offers"
        }
        ReadinessState::Offline => {
            "no Automatic1111 API is listening; start the local server to generate images"
        }
        ReadinessState::Unknown => {
            "no Automatic1111 readiness evidence has been collected yet"
        }
        ReadinessState::Starting => {
            "Automatic1111's port is open but its API has not answered yet; it is probably still starting"
        }
        ReadinessState::Unavailable => {
            "Automatic1111 answered with a server error, so it cannot render right now"
        }
        ReadinessState::Misconfigured => {
            "Automatic1111 is reachable but cannot generate: start it with --api and select a checkpoint"
        }
        ReadinessState::ResourceBlocked => {
            "the provider is healthy, but the machine cannot admit this work right now"
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn cache() -> &'static Mutex<Option<(Instant, ProviderReadiness)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, ProviderReadiness)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Drop the cached probe. Called when provider configuration changes, so a
/// Ready result from before the change cannot authorize the next submission.
pub fn invalidate_cache() {
    if let Ok(mut guard) = cache().lock() {
        *guard = None;
    }
}

/// The current Automatic1111 text-to-image readiness, cached briefly.
///
/// The probe connects to the local API and asks its options endpoint. It never
/// starts the server, loads a checkpoint or downloads anything.
pub fn a1111_cached() -> ProviderReadiness {
    if let Ok(guard) = cache().lock()
        && let Some((at, readiness)) = guard.as_ref()
        && at.elapsed() < CACHE_TTL
    {
        return readiness.clone();
    }
    // `reqwest::blocking` owns a runtime that panics when dropped inside an
    // async runtime, so the probe runs on its own OS thread (the same reason
    // `image_generation::health_for` does).
    let readiness = std::thread::spawn(probe_a1111)
        .join()
        .unwrap_or_else(|_| {
            ProviderReadiness::new(
                crate::image_generation::PROVIDER_ID,
                TEXT_TO_IMAGE,
                ReadinessState::Unavailable,
                "the Automatic1111 readiness probe failed unexpectedly",
                ProbeKind::ApiOptions,
            )
        });
    if let Ok(mut guard) = cache().lock() {
        *guard = Some((Instant::now(), readiness.clone()));
    }
    readiness
}

/// Test hook: forget the cached probe so the next call observes again.
#[cfg(test)]
pub fn clear_cache() {
    if let Ok(mut guard) = cache().lock() {
        *guard = None;
    }
}

fn probe_a1111() -> ProviderReadiness {
    let facts = a1111_facts(A1111_BASE_URL);
    let state = classify_a1111(&facts);
    ProviderReadiness::new(
        crate::image_generation::PROVIDER_ID,
        TEXT_TO_IMAGE,
        state,
        a1111_detail(state),
        ProbeKind::ApiOptions,
    )
}

fn a1111_facts(base_url: &str) -> A1111Options {
    use std::net::{TcpStream, ToSocketAddrs};
    let address = format!("{A1111_HOST}:{A1111_PORT}");
    let mut facts = A1111Options::default();
    let connected = address
        .to_socket_addrs()
        .ok()
        .and_then(|mut iter| iter.next())
        .is_some_and(|socket| TcpStream::connect_timeout(&socket, CONNECT_TIMEOUT).is_ok());
    if !connected {
        facts.port_closed = true;
        return facts;
    }
    facts.port_open = true;
    let url = format!("{base_url}/sdapi/v1/options");
    let result = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(READ_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
        .and_then(|client| {
            client
                .get(&url)
                .send()
                .map_err(|error| error.to_string())
        });
    match result {
        Ok(response) => {
            facts.status = Some(response.status().as_u16());
            if response.status().as_u16() == 200 {
                match response.json::<serde_json::Value>() {
                    Ok(value) => {
                        let checkpoint = value
                            .get("sd_model_checkpoint")
                            .and_then(|entry| entry.as_str())
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(str::to_string);
                        facts.api_available = value
                            .get("sd_models")
                            .is_some_and(|entry| entry.is_array())
                            || checkpoint.is_some();
                        facts.checkpoint = checkpoint;
                    }
                    Err(_) => {
                        // A 200 that is not JSON is not a usable API answer.
                        facts.api_available = false;
                        facts.checkpoint = None;
                    }
                }
            } else if matches!(response.status().as_u16(), 401 | 403) {
                facts.auth_required = true;
            }
        }
        Err(_) => facts.transport_error = true,
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> A1111Options {
        A1111Options {
            port_open: true,
            ..A1111Options::default()
        }
    }

    #[test]
    fn a_closed_port_is_offline_and_is_not_readiness() {
        let state = classify_a1111(&A1111Options {
            port_closed: true,
            ..A1111Options::default()
        });
        assert_eq!(state, ReadinessState::Offline);
        assert!(!state.is_selectable());
        assert_eq!(state.method_state(), crate::creation_factory::MethodState::Unavailable);
    }

    #[test]
    fn an_open_port_without_an_api_answer_is_starting_not_ready() {
        let state = classify_a1111(&A1111Options {
            transport_error: true,
            ..facts()
        });
        assert_eq!(state, ReadinessState::Starting);
        assert!(!state.is_selectable());
    }

    #[test]
    fn a_missing_api_route_is_misconfigured() {
        assert_eq!(
            classify_a1111(&A1111Options {
                status: Some(404),
                ..facts()
            }),
            ReadinessState::Misconfigured
        );
        assert_eq!(
            classify_a1111(&A1111Options {
                status: Some(401),
                ..facts()
            }),
            ReadinessState::Misconfigured
        );
    }

    #[test]
    fn an_api_without_a_checkpoint_is_misconfigured() {
        let state = classify_a1111(&A1111Options {
            status: Some(200),
            api_available: true,
            checkpoint: Some("   ".into()),
            ..facts()
        });
        assert_eq!(state, ReadinessState::Misconfigured);
        assert!(!state.is_selectable());
    }

    #[test]
    fn a_checkpoint_from_the_api_is_ready() {
        let state = classify_a1111(&A1111Options {
            status: Some(200),
            api_available: true,
            checkpoint: Some("sd_xl_base_1.0.safetensors".into()),
            ..facts()
        });
        assert_eq!(state, ReadinessState::Ready);
        assert!(state.is_selectable());
        assert_eq!(state.method_state(), crate::creation_factory::MethodState::Ready);
    }

    #[test]
    fn a_checkpoint_without_full_evidence_is_degraded_but_usable() {
        let state = classify_a1111(&A1111Options {
            status: Some(200),
            api_available: false,
            checkpoint: Some("sd_xl_base_1.0.safetensors".into()),
            ..facts()
        });
        assert_eq!(state, ReadinessState::Degraded);
        assert!(state.is_selectable());
    }

    #[test]
    fn a_server_error_is_unavailable_not_a_user_configuration_problem() {
        let state = classify_a1111(&A1111Options {
            status: Some(503),
            ..facts()
        });
        assert_eq!(state, ReadinessState::Unavailable);
        assert!(!state.is_selectable());
    }

    #[test]
    fn blender_readiness_is_evidence_based_and_capability_specific() {
        use std::path::Path;
        let path = Path::new("C:/Blender/blender.exe");

        let missing = blender_readiness(None, BLENDER_MODEL_PROCESSING, |_| unreachable!());
        assert_eq!(missing.state, ReadinessState::Unavailable);

        let ready = blender_readiness(Some(path), BLENDER_MODEL_PROCESSING, |_| {
            Ok("4.2.1".into())
        });
        assert_eq!(ready.state, ReadinessState::Ready);
        assert!(ready.detail.contains("4.2.1"));
        assert!(admit_execution(&ready).is_ok());

        let empty = blender_readiness(Some(path), BLENDER_MODEL_PROCESSING, |_| Ok("  ".into()));
        assert_eq!(empty.state, ReadinessState::Unknown);
        assert!(!empty.state.admits_execution());

        let broken = blender_readiness(Some(path), BLENDER_MODEL_PROCESSING, |_| {
            Err("exit code 3221225781".into())
        });
        assert_eq!(broken.state, ReadinessState::Misconfigured);
        assert!(broken.detail.contains("not a usable Blender executable"));

        let unproven = blender_readiness(Some(path), "cleanup_optimization", |_| {
            Ok("4.2.1".into())
        });
        assert_eq!(unproven.state, ReadinessState::Unknown);
        assert!(
            admit_execution(&unproven).is_err(),
            "an unproven Blender capability must not be admitted"
        );
        assert_eq!(unproven.provider_id, BLENDER_PROVIDER_ID);
    }

    #[test]
    fn every_blender_mesh_entry_point_sees_the_same_canonical_verdict() {
        use crate::blender::BlenderInfo;
        fn blender_info(version: Option<&str>, valid: bool, error: Option<&str>) -> BlenderInfo {
            BlenderInfo {
                installed: valid,
                executable_path: Some("C:/Blender/blender.exe".to_string()),
                version: version.map(str::to_string),
                valid,
                error: error.map(str::to_string),
            }
        }
        let cases = [
            ("valid Blender", Some("4.2.1"), true, None, BLENDER_MODEL_PROCESSING, true, "provider_admitted"),
            ("invalid Blender", None, false, Some("Configured Blender executable not found"), BLENDER_MODEL_PROCESSING, false, "provider_misconfigured"),
            ("versionless Blender", None, true, None, BLENDER_MODEL_PROCESSING, false, "provider_readiness_unknown"),
            ("unproven capability", Some("4.2.1"), true, None, "cleanup_optimization", false, "provider_readiness_unknown"),
        ];
        for (name, version, valid, error, capability, admitted, code) in cases {
            let info = blender_info(version, valid, error);
            let readiness = blender_readiness_from_info(&info, capability);
            assert_eq!(readiness.provider_id, BLENDER_PROVIDER_ID, "{name}");
            match admit_execution(&readiness) {
                Ok(()) => assert!(admitted, "{name} must be refused"),
                Err(refusal) => {
                    assert!(!admitted, "{name} was unexpectedly refused");
                    assert_eq!(refusal.code, code, "{name}");
                    assert!(refusal.message().contains(BLENDER_PROVIDER_ID), "{name}");
                }
            }
        }
    }

    #[test]
    fn an_unprobed_capability_is_explicitly_unknown_and_denied() {
        let readiness = ProviderReadiness::unknown(
            "local.hunyuan3d",
            "text_to_3d",
            "no canonical capability probe exists for Hunyuan3D yet",
        );
        assert_eq!(readiness.state, ReadinessState::Unknown);
        assert!(!readiness.state.admits_execution());
        assert!(!readiness.is_selectable());
        assert_eq!(readiness.state.refusal_code(), "provider_readiness_unknown");
        let refusal = admit_execution(&readiness).expect_err("unknown is never admitted");
        assert_eq!(refusal.code, "provider_readiness_unknown");
        assert!(refusal.detail.contains("no canonical capability probe"));
    }

    #[test]
    fn only_ready_and_degraded_admit_execution() {
        use crate::providers::HealthState;
        let states = [
            (HealthState::Healthy, ReadinessState::Ready, true, "provider_admitted"),
            (HealthState::Degraded, ReadinessState::Degraded, true, "provider_admitted"),
            (HealthState::Unavailable, ReadinessState::Unavailable, false, "provider_unavailable"),
            (HealthState::Misconfigured, ReadinessState::Misconfigured, false, "provider_misconfigured"),
            (HealthState::Unknown, ReadinessState::Unavailable, false, "provider_unavailable"),
        ];
        for (health, expected, admitted, code) in states {
            let readiness = capability_readiness("local.a1111", "text_to_image", true, health, false, "");
            assert_eq!(readiness.state, expected);
            assert_eq!(readiness.state.admits_execution(), admitted);
            assert_eq!(readiness.state.refusal_code(), code);
            let decision = admit_execution(&readiness);
            if admitted {
                assert!(decision.is_ok());
            } else {
                let refusal = decision.expect_err("non-selectable readiness must refuse");
                assert_eq!(refusal.code, code);
                assert!(refusal.message().contains("cannot execute"));
            }
        }

        let blocked = ProviderReadiness::new(
            "local.a1111",
            "text_to_image",
            ReadinessState::ResourceBlocked,
            "16 GB VRAM required",
            ProbeKind::ApiOptions,
        );
        let refusal = admit_execution(&blocked).expect_err("blocked is a denial");
        assert_eq!(refusal.code, "resource_blocked");
        assert!(refusal.message().contains("16 GB VRAM required"));
    }

    #[test]
    fn invalidating_the_cache_drops_a_previous_decision() {
        if let Ok(mut guard) = cache().lock() {
            *guard = Some((Instant::now(), a1111_unreachable_fixture()));
        }
        assert!(cache().lock().unwrap().is_some());
        invalidate_cache();
        assert!(cache().lock().unwrap().is_none());
    }

    fn a1111_unreachable_fixture() -> ProviderReadiness {
        ProviderReadiness::new(
            crate::image_generation::PROVIDER_ID,
            TEXT_TO_IMAGE,
            ReadinessState::Offline,
            "nothing is listening",
            ProbeKind::ApiOptions,
        )
    }

    #[test]
    fn an_unsupported_capability_is_never_ready() {
        use crate::providers::HealthState;
        let readiness = capability_readiness(
            "local.a1111",
            "text_to_3d",
            false,
            HealthState::Healthy,
            false,
            "",
        );
        assert_eq!(readiness.state, ReadinessState::Unavailable);
        assert!(!readiness.is_selectable());
        assert!(readiness.detail.contains("does not implement"));
    }

    #[test]
    fn machine_admission_outranks_provider_health() {
        use crate::providers::HealthState;
        let readiness = capability_readiness(
            "local.a1111",
            "text_to_image",
            true,
            HealthState::Healthy,
            true,
            "",
        );
        assert_eq!(readiness.state, ReadinessState::ResourceBlocked);
        assert!(!readiness.is_selectable(), "admission blocked is not ready");
    }

    #[test]
    fn unknown_health_never_becomes_ready() {
        use crate::providers::HealthState;
        let readiness = capability_readiness(
            "cloud.gemini",
            "text_to_image",
            true,
            HealthState::Unknown,
            false,
            "",
        );
        assert_eq!(readiness.state, ReadinessState::Unavailable);
        assert!(!readiness.is_selectable());
    }

    #[test]
    fn the_legacy_health_vocabulary_maps_into_the_canonical_model() {
        use crate::providers::HealthState;
        assert_eq!(ReadinessState::from_health(HealthState::Healthy), ReadinessState::Ready);
        assert_eq!(ReadinessState::from_health(HealthState::Degraded), ReadinessState::Degraded);
        assert_eq!(
            ReadinessState::from_health(HealthState::Misconfigured),
            ReadinessState::Misconfigured
        );
        // Unknown is never readiness.
        assert_eq!(
            ReadinessState::from_health(HealthState::Unknown),
            ReadinessState::Unavailable
        );
        assert_eq!(ReadinessState::Ready.to_health(), HealthState::Healthy);
        assert_eq!(ReadinessState::Offline.to_health(), HealthState::Unavailable);
        // A resource block is a machine condition, not a provider fault.
        assert_eq!(ReadinessState::ResourceBlocked.to_health(), HealthState::Healthy);
        assert_eq!(
            ReadinessState::ResourceBlocked.method_state(),
            crate::creation_factory::MethodState::ResourceBlocked
        );
        assert!(!ReadinessState::ResourceBlocked.is_selectable());
    }

    #[test]
    fn readiness_always_names_its_probe() {
        let readiness = ProviderReadiness::new(
            "local.a1111",
            TEXT_TO_IMAGE,
            ReadinessState::Ready,
            a1111_detail(ReadinessState::Ready),
            ProbeKind::ApiOptions,
        );
        assert_eq!(readiness.probe, ProbeKind::ApiOptions);
        assert_eq!(readiness.capability, "text_to_image");
        assert!(readiness.is_selectable());
    }
}
