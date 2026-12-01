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
use std::net::SocketAddr;
use std::path::Path;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const READINESS_SCHEMA_VERSION: u32 = 1;

/// The A1111 capability this module proves. Kept as the serde name of
/// `providers::Capability::TextToImage` so a reader can join the two.
pub(crate) const TEXT_TO_IMAGE: &str = "text_to_image";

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

    /// There is deliberately no mapping from legacy provider health into
    /// readiness. A caller-supplied health enum is diagnostic status, not
    /// probe evidence, so ordinary callers cannot turn it into admission.
    /// Verified providers expose sealed evidence objects instead.

    /// Whether this state may proceed to provider submission.
    ///
    /// Only Ready and Degraded do: Degraded is an explicit policy that says the
    /// probe could not enumerate everything but the capability answered. Every
    /// other state — including `Unknown`-derived `Unavailable` — fails closed.
    ///
    /// Degraded admission is currently inert in production: the live facts
    /// collector marks `api_available` whenever the options payload names a
    /// checkpoint, so `classify_a1111` can only return Degraded for hand-built
    /// facts, and no production path can mint Degraded evidence (see the
    /// collector-coupling test). The policy stays explicit so a future probe
    /// that can genuinely produce it inherits fail-closed binding for free.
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
    /// No probe ran. This is the only honest probe marker for an Unknown
    /// record: it must never claim TCP, API or credential evidence.
    Unprobed,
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
    /// A capability no probe has proven yet. The detail names the missing
    /// evidence so a later probe replaces this record instead of guessing.
    pub fn unknown(provider_id: &str, capability: &str, missing_evidence: &str) -> Self {
        Self::new(
            provider_id,
            capability,
            ReadinessState::Unknown,
            missing_evidence,
            ProbeKind::Unprobed,
        )
    }
}

/// A supported provider/capability pair with no canonical execution probe.
/// The `missing_evidence` text is the production refusal detail: it must name
/// the capability-specific execution evidence that is absent, not merely say
/// that a provider is configured, reachable or available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnprobedCapability {
    pub provider_id: &'static str,
    pub capability: &'static str,
    pub missing_evidence: &'static str,
}

/// Every inventoried supported pair without a canonical readiness probe.
/// Capability names use the serialized `providers::Capability` vocabulary so
/// the table cannot drift from the registry's identifiers.
pub const UNPROBED_CAPABILITIES: &[UnprobedCapability] = &[
    UnprobedCapability {
        provider_id: "local.comfyui",
        capability: "text_to_video",
        missing_evidence: "no completed text-to-video execution under the configured ComfyUI endpoint and model set; reachability, hardware compatibility and model files are not generation evidence",
    },
    UnprobedCapability {
        provider_id: "local.comfyui.backup",
        capability: "text_to_video",
        missing_evidence: "no completed text-to-video execution through the backup ComfyUI endpoint and model set; backup configuration and reachability are not generation evidence",
    },
    UnprobedCapability {
        provider_id: "local.comfyui",
        capability: "image_to_video",
        missing_evidence: "no completed image-to-video execution through the ComfyUI workflow; the active manifest registers only text_to_video, and reachability is not generation evidence",
    },
    UnprobedCapability {
        provider_id: "local.comfyui.backup",
        capability: "image_to_video",
        missing_evidence: "no completed image-to-video execution through the backup ComfyUI workflow; the active manifest registers only text_to_video, and reachability is not generation evidence",
    },
    UnprobedCapability {
        provider_id: "local.hunyuan",
        capability: "hunyuan.text_to_3d",
        missing_evidence: "no completed Hunyuan text-to-3D execution under the active provider version, model and endpoint; server reachability is not model execution",
    },
    UnprobedCapability {
        provider_id: "local.hunyuan",
        capability: "hunyuan.image_to_3d",
        missing_evidence: "no completed Hunyuan image-to-3D execution under the active provider version, model and endpoint; server reachability is not model execution",
    },
    UnprobedCapability {
        provider_id: "local.hunyuan",
        capability: "model3d.text_to_3d",
        missing_evidence: "no completed pipeline-level text-to-3D execution backed by Hunyuan3D; server reachability is not model execution",
    },
    UnprobedCapability {
        provider_id: "local.hunyuan",
        capability: "model3d.image_to_3d",
        missing_evidence: "no completed pipeline-level image-to-3D execution backed by Hunyuan3D; server reachability is not model execution",
    },
    UnprobedCapability {
        provider_id: "local.hunyuan",
        capability: "texture_generation",
        missing_evidence: "no completed Hunyuan textured generation with the texture addon enabled; the addon flag and server reachability are not texture-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.gemini",
        capability: "text_to_image",
        missing_evidence: "no completed Gemini text-to-image execution under the configured credential and model; a configured key or model-list answer is not image-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.openai",
        capability: "text_to_image",
        missing_evidence: "no completed OpenAI text-to-image execution through this adapter; a configured credential and adapter contract are not image-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.fal",
        capability: "text_to_image",
        missing_evidence: "no completed fal text-to-image execution through this adapter; a configured credential and adapter contract are not image-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.replicate",
        capability: "text_to_image",
        missing_evidence: "no completed Replicate text-to-image execution through this adapter; a configured credential and adapter contract are not image-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.meshy",
        capability: "texture_generation",
        missing_evidence: "no completed Meshy retexture execution under the configured credential; a configured key or status report is not texture-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.gemini.chat",
        capability: "prompt_generation",
        missing_evidence: "no completed Gemini prompt execution; a configured key or model-list answer is not prompt-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.openai.chat",
        capability: "prompt_generation",
        missing_evidence: "no completed OpenAI prompt execution; a configured key or model-list answer is not prompt-generation evidence",
    },
    UnprobedCapability {
        provider_id: "cloud.anthropic.chat",
        capability: "prompt_generation",
        missing_evidence: "no completed Anthropic prompt execution; a configured key or model-list answer is not prompt-generation evidence",
    },
];

/// A provider/capability pair the integration does not implement. These are
/// Unknown rather than Ready, and they stay Unknown even when the provider is
/// otherwise verified for another capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedCapability {
    pub provider_id: &'static str,
    pub capability: &'static str,
    pub reason: &'static str,
}

pub const UNSUPPORTED_CAPABILITIES: &[UnsupportedCapability] = &[
    UnsupportedCapability {
        provider_id: "local.a1111",
        capability: "image_to_image",
        reason: "the A1111 integration submits only text-to-image requests; image-to-image is not implemented",
    },
    UnsupportedCapability {
        provider_id: "local.a1111",
        capability: "inpainting",
        reason: "the A1111 integration does not implement inpainting masks or the inpaint endpoint",
    },
    UnsupportedCapability {
        provider_id: "local.a1111",
        capability: "upscaling",
        reason: "the A1111 integration submits no upscale pass and does not use its upscale endpoints",
    },
    UnsupportedCapability {
        provider_id: "local.comfyui",
        capability: "text_to_image",
        reason: "the shipped ComfyUI workflow is the Wan video graph; no image graph is implemented",
    },
    UnsupportedCapability {
        provider_id: "local.hunyuan",
        capability: "mesh_processing",
        reason: "Hunyuan3D produces meshes; cleanup and optimisation run in Blender",
    },
    UnsupportedCapability {
        provider_id: "local.blender",
        capability: "material_generation",
        reason: "the Blender integration cleans existing materials; it does not synthesise new ones",
    },
    UnsupportedCapability {
        provider_id: "local.blender",
        capability: "texture_generation",
        reason: "the Blender integration contains no texture-synthesis step",
    },
];

/// Look up the missing execution evidence for a supported but unprobed pair.
/// `None` means either the pair has a dedicated verified probe or it is not
/// an inventoried supported capability.
pub fn unprobed_missing_evidence(provider_id: &str, capability: &str) -> Option<&'static str> {
    UNPROBED_CAPABILITIES
        .iter()
        .find(|entry| entry.provider_id == provider_id && entry.capability == capability)
        .map(|entry| entry.missing_evidence)
}

/// Look up the reason a provider/capability pair is not implemented.
pub fn unsupported_reason(provider_id: &str, capability: &str) -> Option<&'static str> {
    UNSUPPORTED_CAPABILITIES
        .iter()
        .find(|entry| entry.provider_id == provider_id && entry.capability == capability)
        .map(|entry| entry.reason)
}

/// Sealed Automatic1111 evidence plus the exact configuration it was
/// collected under. The gate is consumed by selection: it cannot be cloned
/// and held across a configuration change, and binding revalidates the
/// embedded fingerprint before it names a provider.
pub struct ImageSelectionGate {
    evidence: VerifiedA1111,
    config: crate::image_generation::ImageProviderConfig,
    checkpoint: Option<String>,
}

impl ImageSelectionGate {
    fn verify(
        config: &crate::image_generation::ImageProviderConfig,
        checkpoint: Option<&str>,
    ) -> Self {
        Self {
            evidence: verify_a1111(config, checkpoint),
            config: config.clone(),
            checkpoint: checkpoint
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
        }
    }

    fn admit(self) -> Result<(String, String, ProviderReadiness), ExecutionRefusal> {
        let readiness = self
            .evidence
            .admit(&self.config, self.checkpoint.as_deref())?;
        Ok((
            crate::image_generation::PROVIDER_ID.to_string(),
            TEXT_TO_IMAGE.to_string(),
            readiness,
        ))
    }
}

/// Sealed Blender mesh evidence plus the manual executable path it was
/// collected under. Binding revalidates that path before it names Blender.
pub struct MeshSelectionGate {
    manual_executable: Option<std::path::PathBuf>,
}

impl MeshSelectionGate {
    fn verify(manual_executable: Option<&Path>) -> Self {
        Self {
            manual_executable: manual_executable.map(std::path::Path::to_path_buf),
        }
    }

    fn admit(self) -> Result<(String, String, ProviderReadiness), ExecutionRefusal> {
        let readiness =
            blender_mesh_readiness(self.manual_executable.as_deref(), BLENDER_MODEL_PROCESSING);
        admit_execution(&readiness)?;
        Ok((
            BLENDER_PROVIDER_ID.to_string(),
            BLENDER_MODEL_PROCESSING.to_string(),
            readiness,
        ))
    }
}

/// Sealed Hunyuan3D selection evidence plus the exact identity it was
/// collected under. Binding revalidates endpoint, timeout, provider,
/// capability and model before it names Hunyuan3D.
pub struct HunyuanSelectionGate {
    evidence: VerifiedHunyuan,
    provider_id: String,
    capability: String,
    base_url: String,
    timeout_seconds: u64,
    model_identifier: String,
}

impl HunyuanSelectionGate {
    fn verify(
        provider_id: &str,
        capability: &str,
        base_url: &str,
        timeout_seconds: u64,
        model_identifier: &str,
    ) -> Self {
        Self {
            evidence: verify_hunyuan(
                provider_id,
                capability,
                base_url,
                timeout_seconds,
                model_identifier,
            ),
            provider_id: provider_id.to_string(),
            capability: capability.to_string(),
            base_url: base_url.trim().to_string(),
            timeout_seconds,
            model_identifier: model_identifier.to_string(),
        }
    }

    fn admit(self) -> Result<(String, String, ProviderReadiness), ExecutionRefusal> {
        let readiness = self.evidence.admit(
            &self.provider_id,
            &self.capability,
            &self.base_url,
            self.timeout_seconds,
            &self.model_identifier,
        )?;
        Ok((self.provider_id, self.capability, readiness))
    }
}

/// The only selection input the orchestrator accepts. Ordinary callers cannot
/// construct an admitted variant: image, mesh and hunyuan gates run their real
/// probes from the supplied configuration, while every other provider/capability
/// is represented by an explicit canonical Unknown record. The gate is consumed
/// when validated, so one probe cannot be held and rebound after a change.
pub enum SelectionGate {
    Image(ImageSelectionGate),
    Mesh(MeshSelectionGate),
    Hunyuan(HunyuanSelectionGate),
    Refused {
        record: ProviderReadiness,
    },
    /// A capability with no provider execution path (planning, quality and
    /// delivery gates). It can never bind a provider.
    NoProvider,
}

impl SelectionGate {
    /// Verified Automatic1111 text-to-image selection for the exact endpoint,
    /// configuration and pinned checkpoint supplied. Binding admits this gate
    /// only when that fingerprint still matches.
    pub fn image(
        config: &crate::image_generation::ImageProviderConfig,
        checkpoint: Option<&str>,
    ) -> Self {
        Self::Image(ImageSelectionGate::verify(config, checkpoint))
    }

    /// Verified Blender mesh selection for the supplied manual executable
    /// path. Binding admits this gate only after revalidating that evidence.
    pub fn mesh(manual_executable: Option<&Path>) -> Self {
        Self::Mesh(MeshSelectionGate::verify(manual_executable))
    }

    /// Verified Hunyuan3D selection for the exact provider, capability,
    /// endpoint, timeout and model supplied. Binding admits this gate only
    /// when that fingerprint still matches and the lightweight probe found
    /// the Hunyuan3D HTTP stack alive. Never claims generation verified.
    pub fn hunyuan(
        provider_id: &str,
        capability: &str,
        base_url: &str,
        timeout_seconds: u64,
        model_identifier: &str,
    ) -> Self {
        Self::Hunyuan(HunyuanSelectionGate::verify(
            provider_id,
            capability,
            base_url,
            timeout_seconds,
            model_identifier,
        ))
    }

    /// An explicitly refused provider/capability selection. The record names
    /// the missing canonical evidence and always fails closed.
    pub fn unproven_provider(provider_id: &str, capability: &str) -> Self {
        Self::Refused {
            record: ProviderReadiness::unknown(
                provider_id,
                capability,
                &diagnostic_detail(
                    &format!("{provider_id} has no canonical readiness probe for {capability}"),
                    "none",
                    "execution admission requires canonical probe evidence",
                ),
            ),
        }
    }

    /// An explicitly refused selection with no provider or credential.
    pub fn unproven_none(capability: &str) -> Self {
        Self::unproven_provider("none", capability)
    }

    pub(crate) fn validate(
        self,
    ) -> Result<(String, String, ProviderReadiness), (ProviderReadiness, ExecutionRefusal)> {
        match self {
            Self::Image(gate) => gate.admit().map_err(|refusal| {
                let record = ProviderReadiness::unknown(
                    crate::image_generation::PROVIDER_ID,
                    TEXT_TO_IMAGE,
                    &refusal.detail,
                );
                (record, refusal)
            }),
            Self::Mesh(gate) => gate.admit().map_err(|refusal| {
                let record = ProviderReadiness::unknown(
                    BLENDER_PROVIDER_ID,
                    BLENDER_MODEL_PROCESSING,
                    &refusal.detail,
                );
                (record, refusal)
            }),
            Self::Hunyuan(gate) => {
                let provider_id = gate.provider_id.clone();
                let capability = gate.capability.clone();
                gate.admit().map_err(|refusal| {
                    let record = ProviderReadiness::unknown(
                        &provider_id,
                        &capability,
                        &refusal.detail,
                    );
                    (record, refusal)
                })
            }
            Self::Refused { record } => {
                let refusal = admit_execution(&record)
                    .err()
                    .expect("refused selection must fail closed");
                Err((record, refusal))
            }
            Self::NoProvider => Err((
                ProviderReadiness::unknown(
                    "none",
                    "no_provider_capability",
                    "this capability has no provider execution path",
                ),
                ExecutionRefusal {
                    code: ReadinessState::Unknown.refusal_code(),
                    provider_id: "none".to_string(),
                    capability: "no_provider_capability".to_string(),
                    detail: "this capability has no provider execution path".to_string(),
                },
            )),
        }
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

/// The canonical refusal for an execution path with no sealed probe evidence.
/// Configuration, health, reachability, compatibility, installed models and
/// `AvailabilityStage` are ignored here because the generic resolver already
/// treats them as diagnostic-only context. Supported, unsupported and
/// unrecognized pairs all fail closed with Unknown.
/// Canonical refusal for an inventoried registry capability with no sealed
/// execution evidence. Serializing `Capability` here keeps the refusal bound
/// to the registry's actual capability vocabulary.
pub fn unverified_capability_refusal(
    provider_id: &str,
    capability: crate::providers::Capability,
) -> ExecutionRefusal {
    let capability = serde_json::to_value(capability)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown_capability".to_string());
    unverified_execution_refusal(provider_id, &capability)
}

pub fn unverified_execution_refusal(provider_id: &str, capability: &str) -> ExecutionRefusal {
    let readiness = capability_readiness(
        provider_id,
        capability,
        crate::providers::HealthState::Unknown,
        false,
        None,
        "execution admission requires canonical probe evidence",
    );
    admit_execution(&readiness)
        .err()
        .expect("an unproven provider/capability must refuse")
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
                // Unreachable through the live collector below, which sets
                // `api_available` whenever a checkpoint is present; only
                // hand-built facts can take this arm, so no stale, partial or
                // forged observation can arrive here as Degraded evidence.
                ReadinessState::Degraded
            }
        }
        Some(_) => ReadinessState::Unavailable,
        None => ReadinessState::Starting,
    }
}

/// The canonical answer for "can this provider run this capability now?".
///
/// Only two pairs have dedicated verified probes: Automatic1111
/// text-to-image, resolved here from probe-derived health, and Blender model
/// processing, resolved through `blender_mesh_readiness`. The A1111 `health`
/// argument must already be the outcome of that API probe; it is not a place
/// to pass configuration, reachability, compatibility, model inventory or an
/// `AvailabilityStage`. Every inventoried supported-but-unprobed pair resolves
/// to an explicit Unknown record, as does every unsupported or unrecognized
/// pair. Configuration, installation, reachability, compatibility, model files
/// and `AvailabilityStage` are diagnostic context only and can never promote
/// Unknown to Ready.
pub fn capability_readiness(
    provider_id: &str,
    capability: &str,
    _health: crate::providers::HealthState,
    admission_blocked: bool,
    availability: Option<crate::providers::AvailabilityStage>,
    detail: &str,
) -> ProviderReadiness {
    if admission_blocked {
        return ProviderReadiness::new(
            provider_id,
            capability,
            ReadinessState::ResourceBlocked,
            a1111_detail(ReadinessState::ResourceBlocked),
            ProbeKind::Credential,
        );
    }
    let availability = availability.map(|stage| stage.as_str()).unwrap_or("none");
    if let Some(missing_evidence) = unprobed_missing_evidence(provider_id, capability) {
        return ProviderReadiness::unknown(
            provider_id,
            capability,
            &diagnostic_detail(missing_evidence, availability, detail),
        );
    }
    if let Some(reason) = unsupported_reason(provider_id, capability) {
        return ProviderReadiness::unknown(
            provider_id,
            capability,
            &diagnostic_detail(reason, availability, detail),
        );
    }
    if provider_id == crate::image_generation::PROVIDER_ID && capability == TEXT_TO_IMAGE {
        return ProviderReadiness::unknown(
            provider_id,
            capability,
            &diagnostic_detail(
                "Automatic1111 text-to-image admission requires sealed evidence from verify_a1111 under the current endpoint, configuration and checkpoint; caller-supplied health is diagnostic status, not probe evidence",
                availability,
                detail,
            ),
        );
    }
    if provider_id == BLENDER_PROVIDER_ID && capability == BLENDER_MODEL_PROCESSING {
        return ProviderReadiness::unknown(
            provider_id,
            capability,
            &diagnostic_detail(
                "Blender model processing must be classified by blender_mesh_readiness with version evidence; this generic resolver has none",
                availability,
                detail,
            ),
        );
    }
    ProviderReadiness::unknown(
        provider_id,
        capability,
        &diagnostic_detail(
            &format!("{provider_id} has no canonical readiness probe for {capability}"),
            availability,
            detail,
        ),
    )
}

/// Keep caller-supplied diagnostic context on an Unknown record without
/// letting it become readiness evidence. The availability stage is named
/// explicitly so a Tested/Reachable/Configured rung cannot be mistaken for a
/// capability proof.
fn diagnostic_detail(missing_evidence: &str, availability: &str, detail: &str) -> String {
    if detail.trim().is_empty() {
        format!("{missing_evidence}; availability stage {availability} is diagnostic, not capability evidence")
    } else {
        format!(
            "{missing_evidence}; availability stage {availability} is diagnostic, not capability evidence; reported context: {}",
            detail.trim()
        )
    }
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
        ReadinessState::Unknown => "no Automatic1111 readiness evidence has been collected yet",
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

/// The probe identity A1111 admission is bound to. Endpoint, enablement,
/// timeout, provider identity and pinned checkpoint are all part of the
/// evidence: changing any of them makes prior evidence stale rather than
/// reusable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct A1111ProbeIdentity {
    enabled: bool,
    provider_id: String,
    base_url: String,
    timeout_seconds: u64,
    checkpoint: Option<String>,
}

impl A1111ProbeIdentity {
    fn for_evidence(
        config: &crate::image_generation::ImageProviderConfig,
        checkpoint: Option<&str>,
    ) -> Self {
        Self {
            enabled: config.enabled,
            provider_id: config.provider_id.clone(),
            base_url: config.base_url.trim().to_string(),
            timeout_seconds: config.timeout_seconds,
            checkpoint: checkpoint
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
        }
    }
}

/// Sealed Automatic1111 text-to-image evidence.
///
/// There is intentionally no public constructor and no `Clone` implementation.
/// Ordinary callers cannot invent this value from a health enum, Ready state,
/// configuration flag, port answer, compatibility report or availability rung.
/// The only way to obtain it is [`verify_a1111`], which runs the real
/// `/sdapi/v1/options` probe under the supplied configuration.
///
/// The evidence is also bound to the provider, capability, endpoint,
/// enablement, timeout and pinned checkpoint used for that probe. Admission
/// must go through [`VerifiedA1111::admit`], which rejects evidence supplied
/// with a different provider/capability or a changed configuration.
#[derive(Debug)]
pub struct VerifiedA1111 {
    readiness: ProviderReadiness,
    identity: A1111ProbeIdentity,
}

impl VerifiedA1111 {
    /// Admit text-to-image execution only when this evidence was collected
    /// under the configuration now being used. A stale endpoint, timeout,
    /// provider identity or checkpoint fails closed with Unknown.
    pub fn admit(
        &self,
        config: &crate::image_generation::ImageProviderConfig,
        checkpoint: Option<&str>,
    ) -> Result<ProviderReadiness, ExecutionRefusal> {
        let expected = A1111ProbeIdentity::for_evidence(config, checkpoint);
        if self.identity != expected {
            return Err(ExecutionRefusal {
                code: ReadinessState::Unknown.refusal_code(),
                provider_id: crate::image_generation::PROVIDER_ID.to_string(),
                capability: TEXT_TO_IMAGE.to_string(),
                detail: format!(
                    "sealed Automatic1111 evidence no longer matches the current endpoint, configuration or checkpoint; collected under {} with checkpoint {:?}, now {} with checkpoint {:?}",
                    self.identity.base_url,
                    self.identity.checkpoint,
                    expected.base_url,
                    expected.checkpoint
                ),
            });
        }
        admit_execution(&self.readiness).map(|()| self.readiness.clone())
    }

    /// The diagnostic snapshot for planning, method lists and status views.
    /// It is intentionally returned separately from admission: keeping or
    /// copying this record does not preserve validity after the underlying
    /// configuration changes. Only `admit` can authorize execution.
    pub fn diagnostic(&self) -> ProviderReadiness {
        self.readiness.clone()
    }
}

/// Probe evidence keyed by the complete probe identity: endpoint,
/// enablement, timeout, provider identity and pinned checkpoint are all part
/// of the key, so evidence can never be reused across different
/// endpoint/config/checkpoint identities. Parallel probes for different
/// identities never evict each other; each identity observes exactly once
/// per TTL window and re-probes on expiry.
fn cache() -> &'static Mutex<HashMap<A1111ProbeIdentity, (Instant, ProviderReadiness)>> {
    static CACHE: OnceLock<Mutex<HashMap<A1111ProbeIdentity, (Instant, ProviderReadiness)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop the cached probe. Called when provider configuration changes, so a
/// Ready result from before the change cannot authorize the next submission.
/// The whole map is dropped rather than one entry: after a configuration
/// change no prior identity can be assumed current.
pub fn invalidate_cache() {
    // Test builds serialize every cache touch on the shared test lock so
    // parallel tests cannot interleave wipes, probes and exact-count
    // assertions (see `probe_cache_test_lock`). Compiled out in production.
    #[cfg(test)]
    let _test_serial = probe_cache_test_lock();
    if let Ok(mut guard) = cache().lock() {
        guard.clear();
    }
}

/// Run the real Automatic1111 readiness probe and seal its result.
///
/// The probe connects to the configured local API and asks its options
/// endpoint. It never starts the server, loads a checkpoint or downloads
/// anything.
pub fn verify_a1111(
    config: &crate::image_generation::ImageProviderConfig,
    checkpoint: Option<&str>,
) -> VerifiedA1111 {
    // NOTE: no test-lock acquisition here. This function is called from
    // threads a test has spawned and joined (see the parallel cache test),
    // so blocking on the shared test lock inside it can deadlock the
    // joining test. Test-side serialization is enforced one level up:
    // worker ticks (`jobs::tick_with_configs`), the test probe helper
    // (`verified_local_probe_for_tests`), and explicit holding in tests
    // that assert exact cache state. Compiled out in production either
    // way; production behavior is unchanged.
    let identity = A1111ProbeIdentity::for_evidence(config, checkpoint);
    if let Ok(guard) = cache().lock()
        && let Some((at, cached)) = guard.get(&identity)
        && at.elapsed() < CACHE_TTL
    {
        return VerifiedA1111 {
            readiness: cached.clone(),
            identity: identity.clone(),
        };
    }

    let readiness = match config.validate() {
        Err(error) => ProviderReadiness::new(
            crate::image_generation::PROVIDER_ID,
            TEXT_TO_IMAGE,
            ReadinessState::Misconfigured,
            format!("Automatic1111 provider configuration is invalid: {error}"),
            ProbeKind::ApiOptions,
        ),
        Ok(url) if !config.enabled => ProviderReadiness::new(
            crate::image_generation::PROVIDER_ID,
            TEXT_TO_IMAGE,
            ReadinessState::Misconfigured,
            "Automatic1111 image generation is disabled in provider configuration",
            ProbeKind::ApiOptions,
        ),
        Ok(url) => match a1111_socket_address(&url) {
            Ok(socket) => probe_a1111_for(&identity.base_url, socket),
            Err(detail) => ProviderReadiness::new(
                crate::image_generation::PROVIDER_ID,
                TEXT_TO_IMAGE,
                ReadinessState::Misconfigured,
                detail,
                ProbeKind::ApiOptions,
            ),
        },
    };
    let evidence = VerifiedA1111 {
        readiness,
        identity: identity.clone(),
    };
    if let Ok(mut guard) = cache().lock() {
        guard.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        guard.insert(identity, (Instant::now(), evidence.readiness.clone()));
    }
    evidence
}

/// Canonical Hunyuan3D identity, endpoint, and model identifier. Defined once
/// in `crate::hunyuan_generation` and re-exported here so the sealed gate and
/// the job payload cannot drift apart; the values are asserted by a test in
/// `c1_hunyuan_probes`, and the sealed identity check below reads these names.
/// Default endpoint semantics: identity-bound — a different base_url is a
/// different deployment and prior evidence never authorizes it. The probe
/// never treats the model string as evidence; it is part of the identity key
/// so a model change invalidates prior evidence.
pub use crate::hunyuan_generation::{
    HUNYUAN_BASE_URL, HUNYUAN_MODEL_IDENTIFIER, HUNYUAN_PROVIDER_ID,
};

/// Capabilities the Hunyuan3D server type implements. An HTTP answer from a
/// Hunyuan3D endpoint implies one of these 3D capabilities is served; any
/// other capability for this provider is unsupported and stays Unknown even
/// when the server is otherwise reachable.
const HUNYUAN_SUPPORTED_CAPABILITIES: &[&str] = &[
    "hunyuan.text_to_3d",
    "hunyuan.image_to_3d",
    "model3d.text_to_3d",
    "model3d.image_to_3d",
];

/// Identity key for Hunyuan3D probe evidence. Every field is part of the key:
/// changing provider, capability, endpoint, timeout or model invalidates prior
/// evidence and forces re-probing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HunyuanProbeIdentity {
    provider_id: String,
    capability: String,
    base_url: String,
    timeout_seconds: u64,
    model_identifier: String,
}

impl HunyuanProbeIdentity {
    fn for_evidence(
        provider_id: &str,
        capability: &str,
        base_url: &str,
        timeout_seconds: u64,
        model_identifier: &str,
    ) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            capability: capability.to_string(),
            base_url: base_url.trim().to_string(),
            timeout_seconds,
            model_identifier: model_identifier.to_string(),
        }
    }
}

/// Sealed Hunyuan3D capability evidence.
///
/// There is intentionally no public constructor and no `Clone`. Ordinary
/// callers cannot invent this value from health, reachability, configuration
/// or an availability rung. The only way to obtain it is [`verify_hunyuan`],
/// which runs the real lightweight probe under the supplied identity. It
/// never triggers `/send`, never downloads weights, never loads models.
///
/// Admission must go through [`VerifiedHunyuan::admit`], which rejects
/// evidence supplied with a different provider/capability or a changed
/// endpoint, timeout, or model identifier.
#[derive(Debug)]
pub struct VerifiedHunyuan {
    readiness: ProviderReadiness,
    identity: HunyuanProbeIdentity,
}

impl VerifiedHunyuan {
    /// Admit Hunyuan3D execution only when this evidence was collected under
    /// the configuration now being used. A stale endpoint, timeout, provider
    /// identity, capability or model fails closed with Unknown.
    pub fn admit(
        &self,
        provider_id: &str,
        capability: &str,
        base_url: &str,
        timeout_seconds: u64,
        model_identifier: &str,
    ) -> Result<ProviderReadiness, ExecutionRefusal> {
        let expected = HunyuanProbeIdentity::for_evidence(
            provider_id,
            capability,
            base_url,
            timeout_seconds,
            model_identifier,
        );
        if self.identity != expected {
            return Err(ExecutionRefusal {
                code: ReadinessState::Unknown.refusal_code(),
                provider_id: provider_id.to_string(),
                capability: capability.to_string(),
                detail: format!(
                    "sealed Hunyuan3D evidence no longer matches the current endpoint, timeout, provider, capability or model; collected under {} {} {} with model {}, now {} {} {} with model {}",
                    self.identity.base_url,
                    self.identity.provider_id,
                    self.identity.capability,
                    self.identity.model_identifier,
                    expected.base_url,
                    expected.provider_id,
                    expected.capability,
                    expected.model_identifier
                ),
            });
        }
        admit_execution(&self.readiness).map(|()| self.readiness.clone())
    }

    /// Diagnostic snapshot for planning and status views. Keeping or copying
    /// this record never authorizes execution; only `admit` can.
    pub fn diagnostic(&self) -> ProviderReadiness {
        self.readiness.clone()
    }
}

fn hunyuan_cache() -> &'static Mutex<HashMap<HunyuanProbeIdentity, (Instant, ProviderReadiness)>> {
    static CACHE: OnceLock<Mutex<HashMap<HunyuanProbeIdentity, (Instant, ProviderReadiness)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop cached Hunyuan probe evidence. Called when provider configuration
/// changes so a prior result cannot authorize the next submission.
pub fn invalidate_hunyuan_cache() {
    // Test-build serialization, mirroring `invalidate_cache`.
    #[cfg(test)]
    let _test_serial = probe_cache_test_lock();
    if let Ok(mut guard) = hunyuan_cache().lock() {
        guard.clear();
    }
}

/// Default Hunyuan probe timeout in seconds. Part of the identity key.
pub const HUNYUAN_PROBE_TIMEOUT_SECS: u64 = 15;

/// Run the real Hunyuan3D readiness probe and seal its result.
///
/// Lightweight only: TCP connect plus one HTTP GET with bounded timeouts.
/// Never calls `/send`, never downloads weights, never loads models, never
/// triggers GPU inference. An HTTP answer proves the Hunyuan3D HTTP stack is
/// alive for one of the supported 3D capabilities; it cannot enumerate the
/// loaded checkpoint, so the admissible outcome is `Degraded` (usable but
/// evidence incomplete), never `Ready`. All other shapes fail closed.
pub fn verify_hunyuan(
    provider_id: &str,
    capability: &str,
    base_url: &str,
    timeout_seconds: u64,
    model_identifier: &str,
) -> VerifiedHunyuan {
    // NOTE: no test-lock acquisition here, mirroring `verify_a1111`:
    // probes run on spawned worker threads that a test may join.
    let identity = HunyuanProbeIdentity::for_evidence(
        provider_id,
        capability,
        base_url,
        timeout_seconds,
        model_identifier,
    );
    if let Ok(guard) = hunyuan_cache().lock()
        && let Some((at, cached)) = guard.get(&identity)
        && at.elapsed() < CACHE_TTL
    {
        return VerifiedHunyuan {
            readiness: cached.clone(),
            identity: identity.clone(),
        };
    }
    let readiness = probe_hunyuan_for(&identity);
    let evidence = VerifiedHunyuan {
        readiness,
        identity: identity.clone(),
    };
    if let Ok(mut guard) = hunyuan_cache().lock() {
        guard.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        guard.insert(identity, (Instant::now(), evidence.readiness.clone()));
    }
    evidence
}

fn probe_hunyuan_for(identity: &HunyuanProbeIdentity) -> ProviderReadiness {
    if identity.provider_id != HUNYUAN_PROVIDER_ID {
        return ProviderReadiness::unknown(
            &identity.provider_id,
            &identity.capability,
            "Hunyuan3D sealed evidence covers only local.hunyuan; this provider identity is unproven",
        );
    }
    if !HUNYUAN_SUPPORTED_CAPABILITIES.contains(&identity.capability.as_str()) {
        if let Some(reason) = unsupported_reason(&identity.provider_id, &identity.capability) {
            return ProviderReadiness::unknown(&identity.provider_id, &identity.capability, reason);
        }
        return ProviderReadiness::unknown(
            &identity.provider_id,
            &identity.capability,
            &format!(
                "Hunyuan3D does not implement {}; supported capabilities are hunyuan.text_to_3d, hunyuan.image_to_3d, model3d.text_to_3d, model3d.image_to_3d",
                identity.capability
            ),
        );
    }
    let socket = match hunyuan_socket_address(&identity.base_url) {
        Ok(socket) => socket,
        Err(detail) => {
            return ProviderReadiness::new(
                &identity.provider_id,
                &identity.capability,
                ReadinessState::Misconfigured,
                detail,
                ProbeKind::ApiOptions,
            )
        }
    };
    // TCP first: a closed port is Offline, never Unknown-guessing.
    if std::net::TcpStream::connect_timeout(&socket, CONNECT_TIMEOUT).is_err() {
        return ProviderReadiness::new(
            &identity.provider_id,
            &identity.capability,
            ReadinessState::Offline,
            "no Hunyuan3D API is listening; start the local server to generate 3D",
            ProbeKind::ApiOptions,
        );
    }
    // HTTP liveness without generation: one GET with a short timeout.
    let url = format!("{}/", identity.base_url.trim_end_matches('/'));
    let client = match reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(READ_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return ProviderReadiness::new(
                &identity.provider_id,
                &identity.capability,
                ReadinessState::Starting,
                format!("Hunyuan3D HTTP client failed: {error}"),
                ProbeKind::ApiOptions,
            )
        }
    };
    match client.get(&url).send() {
        Ok(response) => {
            let status = response.status().as_u16();
            if status >= 500 {
                return ProviderReadiness::new(
                    &identity.provider_id,
                    &identity.capability,
                    ReadinessState::Unavailable,
                    "Hunyuan3D answered with a server error, so it cannot generate right now",
                    ProbeKind::ApiOptions,
                );
            }
            // Any HTTP answer (200 from the server root, 404/405 from a
            // minimal stack) proves the Hunyuan3D HTTP listener is alive for
            // this endpoint identity. It cannot prove which checkpoint is
            // loaded, so the honest state is Degraded: usable but incomplete.
            // Output GLB validation and provenance record the post-execution
            // verification; this probe never claims generation is verified.
            ProviderReadiness::new(
                &identity.provider_id,
                &identity.capability,
                ReadinessState::Degraded,
                "Hunyuan3D HTTP stack answered; 3D capability usable but loaded-checkpoint evidence is incomplete — output validation applies on completion",
                ProbeKind::ApiOptions,
            )
        }
        Err(_) => ProviderReadiness::new(
            &identity.provider_id,
            &identity.capability,
            ReadinessState::Starting,
            "Hunyuan3D port is open but its API has not answered yet; it is probably still starting",
            ProbeKind::ApiOptions,
        ),
    }
}

fn hunyuan_socket_address(base_url: &str) -> Result<SocketAddr, String> {
    let url = reqwest::Url::parse(base_url.trim()).map_err(|_| {
        "Hunyuan3D provider configuration must be a valid URL with an explicit loopback port".to_string()
    })?;
    let port = url.port().ok_or_else(|| {
        "Hunyuan3D provider configuration must name an explicit loopback port".to_string()
    })?;
    match url.host_str() {
        Some("127.0.0.1") => Ok(SocketAddr::from(([127, 0, 0, 1], port))),
        Some("::1") => Ok(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))),
        Some("localhost") => Ok(SocketAddr::from(([127, 0, 0, 1], port))),
        _ => Err(
            "Hunyuan3D provider configuration must use a loopback host with an explicit port"
                .to_string(),
        ),
    }
}

/// Test hook: forget cached Hunyuan probe evidence.
#[cfg(test)]
pub fn clear_hunyuan_cache() {
    // Serialized like every other cache touch (reentrant, so callers that
    // already hold the lock are safe).
    let _test_serial = probe_cache_test_lock();
    if let Ok(mut guard) = hunyuan_cache().lock() {
        guard.clear();
    }
}

/// Test hook: forget the cached probe so the next call observes again.
#[cfg(test)]
pub fn clear_cache() {
    // Serialized like every other cache touch (reentrant, so callers that
    // already hold the lock are safe).
    let _test_serial = probe_cache_test_lock();
    if let Ok(mut guard) = cache().lock() {
        guard.clear();
    }
}

/// Per-thread reentrancy bookkeeping for [`probe_cache_test_lock`].
/// Module-level so the lock function and the guard's `Drop` share them
/// (each `thread_local!` block would otherwise get its own storage).
#[cfg(test)]
thread_local! {
    static TEST_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_LOCK_OUTER: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Test-only serialization for probe-cache-sensitive tests. The caches are
/// process-wide, so every cache touch in test builds serializes on this
/// lock: the invalidate/clear helpers acquire it internally, worker ticks
/// (`jobs::tick_with_configs`) and the test probe helper
/// (`verified_local_probe_for_tests`) hold it across their whole body, and
/// tests that assert exact probe counts or map contents hold it explicitly
/// across theirs. The raw `verify_*` probes deliberately do NOT acquire it
/// internally — they run on threads a test may have spawned and joined,
/// where blocking would deadlock the joiner. The lock ordering is always
/// test-lock-then-cache-lock;
/// production invalidation takes only the cache lock, so it can never
/// deadlock against this.
///
/// The guard is reentrant per thread: a test holding it that calls a probe
/// (directly or through a worker tick) re-enters instead of deadlocking on
/// the non-reentrant mutex underneath. It is `!Send` by construction, so a
/// guard can never migrate threads and corrupt the per-thread depth count.
/// Only one mutex exists and holders never block on anything else while
/// holding it, so no lock cycle is possible.
///
/// This shared lock is the simplest safe design, kept deliberately. The
/// alternatives were all worse: per-test cache instances would need a
/// production-code test hook on the admission hot path; keying alone (without
/// the lock) cannot stop a concurrent wipe from forcing an extra probe past
/// a mock's exact canned responses; and serializing the whole suite would
/// slow every unrelated test. Keying gives structural cross-identity
/// isolation, the TTL gives expiry, and this lock only serializes cache
/// touches — production requests are never serialized by it.
#[cfg(test)]
pub(crate) fn probe_cache_test_lock() -> ProbeCacheTestGuard {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    // Poison-resistant: a panic in one cache-sensitive test (e.g. an
    // assertion while holding this guard) must not cascade into every other
    // test that serializes on it. The cache maps themselves are cleared by
    // each test, so recovering the guard is safe and keeps failures local.
    TEST_LOCK_DEPTH.with(|depth| {
        if depth.get() == 0 {
            let guard = TEST_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            TEST_LOCK_OUTER.with(|outer| *outer.borrow_mut() = Some(guard));
        }
        depth.set(depth.get() + 1);
    });
    ProbeCacheTestGuard {
        _no_send: std::marker::PhantomData,
    }
}

/// Reentrant guard returned by [`probe_cache_test_lock`]. Dropping the
/// outermost guard releases the underlying mutex; inner (reentrant) drops
/// only decrement the per-thread depth.
#[cfg(test)]
pub(crate) struct ProbeCacheTestGuard {
    _no_send: std::marker::PhantomData<*const ()>,
}

#[cfg(test)]
impl Drop for ProbeCacheTestGuard {
    fn drop(&mut self) {
        TEST_LOCK_DEPTH.with(|depth| {
            let inner = depth.get();
            debug_assert!(inner > 0, "probe-cache test guard dropped too many times");
            let outer = inner.saturating_sub(1);
            depth.set(outer);
            if outer == 0 {
                // Release the mutex by dropping the stored guard.
                TEST_LOCK_OUTER.with(|held| held.borrow_mut().take());
            }
        });
    }
}

fn a1111_socket_address(url: &reqwest::Url) -> Result<SocketAddr, String> {
    let port = url.port().ok_or_else(|| {
        "Automatic1111 provider configuration must name an explicit loopback port".to_string()
    })?;
    match url.host_str() {
        Some("127.0.0.1") => Ok(SocketAddr::from(([127, 0, 0, 1], port))),
        Some("::1") => Ok(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))),
        _ => Err(
            "Automatic1111 provider configuration must use a loopback host with an explicit port"
                .to_string(),
        ),
    }
}

fn probe_a1111_for(base_url: &str, address: SocketAddr) -> ProviderReadiness {
    let facts = a1111_facts(base_url, address);
    let state = classify_a1111(&facts);
    ProviderReadiness::new(
        crate::image_generation::PROVIDER_ID,
        TEXT_TO_IMAGE,
        state,
        a1111_detail(state),
        ProbeKind::ApiOptions,
    )
}

fn a1111_facts(base_url: &str, address: SocketAddr) -> A1111Options {
    use std::net::TcpStream;
    let mut facts = A1111Options::default();
    if TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).is_err() {
        facts.port_closed = true;
        return facts;
    }
    facts.port_open = true;
    let url = format!("{}/{}", base_url.trim_end_matches('/'), "sdapi/v1/options");
    let result = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(READ_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
        .and_then(|client| client.get(&url).send().map_err(|error| error.to_string()));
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
                        // A named checkpoint counts as capability evidence: the
                        // options payload proved a model is selected even when
                        // the model list itself could not be read. This coupling
                        // is what keeps the Degraded arm above unreachable
                        // through live observations — see `admits_execution`.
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

    /// Every failed-probe shape must stay non-admissible: only an HTTP 200
    /// that names a checkpoint can ever be Ready or Degraded. This is the
    /// negative half of the Degraded policy — a timeout, a closed port, a
    /// missing route, an auth wall, a server error or a checkpoint-less 200
    /// must never become usable evidence.
    #[test]
    fn failed_probe_shapes_are_never_admissible() {
        let inadmissible = vec![
            ("closed port", A1111Options { port_closed: true, ..A1111Options::default() }),
            ("open port, no API answer", A1111Options { transport_error: true, ..facts() }),
            ("transport error, port shut", A1111Options { transport_error: true, ..A1111Options::default() }),
            ("missing API route", A1111Options { status: Some(404), ..facts() }),
            ("auth wall", A1111Options { status: Some(401), ..facts() }),
            ("server error", A1111Options { status: Some(500), ..facts() }),
            ("unexpected status", A1111Options { status: Some(302), ..facts() }),
            ("no status", A1111Options { ..facts() }),
            ("checkpoint-less 200", A1111Options { status: Some(200), api_available: true, ..facts() }),
            ("blank checkpoint", A1111Options { status: Some(200), api_available: true, checkpoint: Some("   ".into()), ..facts() }),
            ("non-JSON 200", A1111Options { status: Some(200), ..facts() }),
        ];
        for (shape, options) in inadmissible {
            let state = classify_a1111(&options);
            assert!(
                !state.admits_execution() && !state.is_selectable(),
                "{shape} must stay non-admissible, got {state:?}"
            );
            assert_ne!(state, ReadinessState::Ready, "{shape} must not be Ready");
            assert_ne!(state, ReadinessState::Degraded, "{shape} must not be Degraded");
        }
        // The only admissible shapes: a 200 with a named checkpoint, with or
        // without the full model list.
        for api_available in [true, false] {
            let state = classify_a1111(&A1111Options {
                status: Some(200),
                api_available,
                checkpoint: Some("sd_xl_base_1.0.safetensors".into()),
                ..facts()
            });
            assert!(state.admits_execution(), "checkpoint 200 must admit");
        }
    }

    /// The live collector can never emit Degraded: it marks `api_available`
    /// whenever the options payload names a checkpoint, so the classifier's
    /// Degraded arm is unreachable through real observations. A checkpoint
    /// without a model list still classifies Ready — that coupling is the
    /// policy, and these mocks prove the collector implements it.
    #[test]
    fn live_collector_coupling_never_yields_degraded() {
        let options = |body: serde_json::Value| {
            test_support::ok_response(&serde_json::to_vec(&body).unwrap())
        };
        let observe = |body: serde_json::Value| {
            let server = test_support::MockHttpServer::serve(vec![options(body)]);
            let address = server.base_url()["http://".len()..]
                .parse::<std::net::SocketAddr>()
                .expect("mock binds a loopback socket address");
            let facts = a1111_facts(server.base_url(), address);
            let state = classify_a1111(&facts);
            server.join();
            (facts, state)
        };
        let (checkpoint_only, state) = observe(serde_json::json!({
            "sd_model_checkpoint": "coupled.safetensors",
        }));
        assert_eq!(state, ReadinessState::Ready);
        assert!(checkpoint_only.api_available, "a named checkpoint is capability evidence");
        let (_, state) = observe(serde_json::json!({
            "sd_models": [],
        }));
        assert_eq!(state, ReadinessState::Misconfigured);
        let (_, state) = observe(serde_json::json!({
            "sd_model_checkpoint": "   ",
            "sd_models": [],
        }));
        assert_eq!(state, ReadinessState::Misconfigured);
        let server = test_support::MockHttpServer::serve(vec![test_support::ok_response(b"not json")]);
        let address = server.base_url()["http://".len()..]
            .parse::<std::net::SocketAddr>()
            .expect("mock binds a loopback socket address");
        let facts = a1111_facts(server.base_url(), address);
        server.join();
        assert_eq!(classify_a1111(&facts), ReadinessState::Misconfigured);
        assert!(!facts.api_available);
        assert!(facts.checkpoint.is_none());
    }

    /// The Degraded policy is explicit: a hand-built Degraded record admits
    /// execution, so nothing about this state is secretly fail-closed. The
    /// policy is safe because the test above proves no live observation can
    /// mint such a record — only a future probe that genuinely produces it
    /// could, and it would inherit the same binding checks as Ready.
    #[test]
    fn degraded_policy_is_explicit_and_not_a_silent_refusal() {
        let degraded = ProviderReadiness::new(
            crate::image_generation::PROVIDER_ID,
            TEXT_TO_IMAGE,
            ReadinessState::Degraded,
            "hand-built degraded record",
            ProbeKind::ApiOptions,
        );
        assert!(degraded.state.admits_execution());
        assert!(degraded.is_selectable());
        assert!(admit_execution(&degraded).is_ok());
        let unknown = ProviderReadiness::unknown("local.a1111", "text_to_image", "no evidence");
        assert!(!unknown.state.admits_execution());
        assert_eq!(
            admit_execution(&unknown).expect_err("unknown stays refused").code,
            "provider_readiness_unknown"
        );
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

        let ready = blender_readiness(Some(path), BLENDER_MODEL_PROCESSING, |_| Ok("4.2.1".into()));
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

        let unproven =
            blender_readiness(Some(path), "cleanup_optimization", |_| Ok("4.2.1".into()));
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
    fn production_capability_resolution_records_every_unprobed_pair_as_unknown() {
        use crate::providers::{AvailabilityStage, Capability, HealthState};
        use std::collections::BTreeSet;

        fn serialized_capability(capability: Capability) -> String {
            serde_json::to_value(capability)
                .expect("capability must serialize")
                .as_str()
                .expect("capability must serialize as a string")
                .to_string()
        }

        let cases = [
            (crate::video_generation::PROVIDER_ID, Capability::TextToVideo),
            (
                crate::video_generation::BACKUP_PROVIDER_ID,
                Capability::TextToVideo,
            ),
            (
                crate::video_generation::PROVIDER_ID,
                Capability::ImageToVideo,
            ),
            (
                crate::video_generation::BACKUP_PROVIDER_ID,
                Capability::ImageToVideo,
            ),
            (
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
                Capability::HunyuanTextTo3d,
            ),
            (
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
                Capability::HunyuanImageTo3d,
            ),
            (
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
                Capability::Model3dTextTo3d,
            ),
            (
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
                Capability::Model3dImageTo3d,
            ),
            (
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
                Capability::TextureGeneration,
            ),
            (
                crate::image_generation::CLOUD_PROVIDER_ID,
                Capability::TextToImage,
            ),
            (
                crate::image_adapters::OPENAI_PROVIDER_ID,
                Capability::TextToImage,
            ),
            (
                crate::image_adapters::FAL_PROVIDER_ID,
                Capability::TextToImage,
            ),
            (
                crate::image_adapters::REPLICATE_PROVIDER_ID,
                Capability::TextToImage,
            ),
            (
                crate::texture_providers::MESHY_PROVIDER_ID,
                Capability::TextureGeneration,
            ),
            (
                crate::llm::GEMINI_CHAT_PROVIDER_ID,
                Capability::PromptGeneration,
            ),
            (
                crate::llm::OPENAI_CHAT_PROVIDER_ID,
                Capability::PromptGeneration,
            ),
            (
                crate::llm::ANTHROPIC_CHAT_PROVIDER_ID,
                Capability::PromptGeneration,
            ),
        ];
        assert_eq!(
            UNPROBED_CAPABILITIES.len(),
            cases.len(),
            "the inventory test and resolver table must cover the same pairs"
        );

        let mut inventoried = BTreeSet::new();
        for entry in UNPROBED_CAPABILITIES {
            assert!(
                inventoried.insert((entry.provider_id, entry.capability)),
                "unprobed inventory must not repeat {}/{}",
                entry.provider_id,
                entry.capability
            );
            assert!(!entry.missing_evidence.is_empty());
        }

        for (provider_id, capability) in cases {
            let capability = serialized_capability(capability);
            let missing_evidence = unprobed_missing_evidence(provider_id, &capability)
                .unwrap_or_else(|| panic!("R9-A2 must inventory {provider_id}/{capability}"));
            assert!(
                inventoried.contains(&(provider_id, capability.as_str())),
                "resolver table must use the actual {provider_id}/{capability} pair"
            );
            // A healthy provider with the strongest diagnostic availability rung is
            // still only configured/reachable: it must not become Ready.
            let readiness =
                capability_readiness(
                    provider_id,
                    &capability,
                    HealthState::Healthy,
                    false,
                    Some(AvailabilityStage::Tested),
                    "provider is configured, reachable and compatible",
                );
            assert_eq!(
                readiness.state,
                ReadinessState::Unknown,
                "{provider_id}/{capability}"
            );
            assert_eq!(readiness.provider_id, provider_id, "{capability}");
            assert_eq!(readiness.capability, capability, "{provider_id}");
            assert_eq!(
                readiness.probe,
                ProbeKind::Unprobed,
                "{provider_id}/{capability}"
            );
            assert!(!readiness.is_selectable(), "{provider_id}/{capability}");
            assert!(
                readiness.detail.contains(missing_evidence),
                "{provider_id}/{capability}"
            );
            assert!(
                readiness
                    .detail
                    .contains("availability stage tested is diagnostic"),
                "{provider_id}/{capability}"
            );
            let refusal = admit_execution(&readiness).expect_err("unknown is never admitted");
            assert_eq!(
                refusal.code, "provider_readiness_unknown",
                "{provider_id}/{capability}"
            );
            assert_eq!(refusal.provider_id, provider_id, "{capability}");
            assert_eq!(refusal.capability, capability, "{provider_id}");
            assert!(
                refusal.detail.contains(missing_evidence),
                "{provider_id}/{capability}"
            );
        }
    }

    #[test]
    fn unsupported_pairs_are_unknown_even_when_the_provider_is_otherwise_ready() {
        use crate::providers::{AvailabilityStage, Capability, HealthState};

        let cases = [
            (crate::image_generation::PROVIDER_ID, Capability::ImageToImage),
            (crate::image_generation::PROVIDER_ID, Capability::Inpainting),
            (crate::image_generation::PROVIDER_ID, Capability::Upscaling),
            (crate::video_generation::PROVIDER_ID, Capability::TextToImage),
            (
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
                Capability::MeshProcessing,
            ),
            (BLENDER_PROVIDER_ID, Capability::MaterialGeneration),
            (BLENDER_PROVIDER_ID, Capability::TextureGeneration),
        ];
        assert_eq!(UNSUPPORTED_CAPABILITIES.len(), cases.len());

        for (provider_id, capability) in cases {
            let capability = serde_json::to_value(capability)
                .expect("capability must serialize")
                .as_str()
                .expect("capability must serialize as a string")
                .to_string();
            let reason = unsupported_reason(provider_id, &capability)
                .unwrap_or_else(|| panic!("R9-A2 must inventory {provider_id}/{capability}"));
            let readiness =
                capability_readiness(
                    provider_id,
                    &capability,
                    HealthState::Healthy,
                    false,
                    Some(AvailabilityStage::Tested),
                    "provider is healthy and available",
                );
            assert_eq!(
                readiness.state,
                ReadinessState::Unknown,
                "{provider_id}/{capability}"
            );
            assert_eq!(
                readiness.probe,
                ProbeKind::Unprobed,
                "{provider_id}/{capability}"
            );
            assert!(
                readiness.detail.contains(reason),
                "{provider_id}/{capability}"
            );
            let refusal = admit_execution(&readiness).expect_err("unsupported is never admitted");
            assert_eq!(
                refusal.code, "provider_readiness_unknown",
                "{provider_id}/{capability}"
            );
        }
    }

    #[test]
    fn only_ready_and_degraded_admit_execution() {
        let states = [
            (ReadinessState::Ready, true, "provider_admitted"),
            (ReadinessState::Degraded, true, "provider_admitted"),
            (ReadinessState::Offline, false, "provider_unavailable"),
            (ReadinessState::Starting, false, "provider_starting"),
            (ReadinessState::Unavailable, false, "provider_unavailable"),
            (
                ReadinessState::Misconfigured,
                false,
                "provider_misconfigured",
            ),
            (ReadinessState::ResourceBlocked, false, "resource_blocked"),
            (ReadinessState::Unknown, false, "provider_readiness_unknown"),
        ];
        for (expected, admitted, code) in states {
            let readiness = ProviderReadiness::new(
                "local.a1111",
                "text_to_image",
                expected,
                "candidate record",
                ProbeKind::ApiOptions,
            );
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
    fn caller_supplied_a1111_health_is_not_promoted_by_availability() {
        use crate::providers::{AvailabilityStage, HealthState};
        let stages = [
            None,
            Some(AvailabilityStage::Configured),
            Some(AvailabilityStage::Reachable),
            Some(AvailabilityStage::Authenticated),
            Some(AvailabilityStage::Tested),
        ];
        for availability in stages {
            for health in [HealthState::Healthy, HealthState::Degraded] {
                let readiness = capability_readiness(
                    "local.a1111",
                    "text_to_image",
                    health,
                    false,
                    availability,
                    "",
                );
                assert_eq!(readiness.state, ReadinessState::Unknown);
                let refusal =
                    admit_execution(&readiness).expect_err("caller health is never executable");
                assert_eq!(refusal.code, "provider_readiness_unknown");
            }
        }
    }

    #[test]
    fn invalidating_the_cache_drops_a_previous_decision() {
        let _cache = probe_cache_test_lock();
        // A disabled configuration cannot authorize execution, but sealing it
        // still populates the probe cache with evidence to invalidate.
        let config = crate::image_generation::ImageProviderConfig::default();
        verify_a1111(&config, None);
        assert!(!cache().lock().unwrap().is_empty());
        invalidate_cache();
        assert!(cache().lock().unwrap().is_empty());
        clear_cache();
    }

    fn ttl_test_config(server: &test_support::MockHttpServer) -> crate::image_generation::ImageProviderConfig {
        crate::image_generation::ImageProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 5,
            ..crate::image_generation::ImageProviderConfig::default()
        }
    }

    fn ttl_test_probe_body(checkpoint: &str) -> Vec<u8> {
        test_support::ok_response(
            &serde_json::to_vec(&serde_json::json!({
                "sd_model_checkpoint": checkpoint,
                "sd_models": [],
            }))
            .unwrap(),
        )
    }

    /// TTL expiry is observed, not slept through: a planted entry older than
    /// the TTL must force a fresh probe (exactly one new exchange) instead
    /// of being reused, and the fresh evidence must admit.
    #[test]
    fn expired_cache_entries_are_reobserved_not_reused() {
        let _cache = probe_cache_test_lock();
        // Order independence: a previous cache-touching test may have left
        // entries for other identities in this process-wide map. Reset first
        // (reentrant under the guard) so only this test's entries exist.
        clear_cache();
        let checkpoint = "ttl-expiry.safetensors";
        let server = test_support::MockHttpServer::serve(vec![ttl_test_probe_body(checkpoint)]);
        let config = ttl_test_config(&server);
        let stale = ProviderReadiness::new(
            crate::image_generation::PROVIDER_ID,
            TEXT_TO_IMAGE,
            ReadinessState::Misconfigured,
            "planted stale entry",
            ProbeKind::ApiOptions,
        );
        cache().lock().unwrap().insert(
            A1111ProbeIdentity::for_evidence(&config, Some(checkpoint)),
            (Instant::now() - CACHE_TTL - Duration::from_secs(1), stale),
        );
        let evidence = verify_a1111(&config, Some(checkpoint));
        assert!(
            evidence.diagnostic().is_selectable(),
            "the expired entry must be re-observed, not reused"
        );
        evidence
            .admit(&config, Some(checkpoint))
            .expect("fresh evidence admits");
        // Exactly one exchange: the stale entry caused a re-probe, and the
        // fresh result was cached instead of probing again.
        verify_a1111(&config, Some(checkpoint));
        server.join();
    }

    /// Stale entries for other identities are pruned when a fresh identity is
    /// sealed, so the map cannot accumulate dead entries across reconfigures.
    #[test]
    fn sealing_a_fresh_identity_prunes_stale_entries() {
        let _cache = probe_cache_test_lock();
        // Order independence: this test asserts exact map contents, so it
        // must not observe entries left behind by an earlier test that ran
        // first (e.g. the TTL-expiry test plants a fresh entry it never
        // removes). Reset first under the guard; concurrent wipes are
        // already serialized by the same lock.
        clear_cache();
        let checkpoint = "ttl-prune.safetensors";
        let server = test_support::MockHttpServer::serve(vec![ttl_test_probe_body(checkpoint)]);
        let config = ttl_test_config(&server);
        let stale = || {
            (
                A1111ProbeIdentity {
                    enabled: true,
                    provider_id: crate::image_generation::PROVIDER_ID.to_string(),
                    base_url: "http://127.0.0.1:9".to_string(),
                    timeout_seconds: 5,
                    checkpoint: None,
                },
                (
                    Instant::now() - CACHE_TTL - Duration::from_secs(1),
                    ProviderReadiness::new(
                        crate::image_generation::PROVIDER_ID,
                        TEXT_TO_IMAGE,
                        ReadinessState::Misconfigured,
                        "planted stale entry",
                        ProbeKind::ApiOptions,
                    ),
                ),
            )
        };
        let (first_id, first_entry) = stale();
        let mut second = stale();
        second.0.base_url = "http://127.0.0.1:10".to_string();
        {
            let mut guard = cache().lock().unwrap();
            guard.insert(first_id, first_entry);
            guard.insert(second.0, second.1);
            assert_eq!(guard.len(), 2);
        }
        let evidence = verify_a1111(&config, Some(checkpoint));
        assert!(evidence.diagnostic().is_selectable());
        let guard = cache().lock().unwrap();
        assert_eq!(
            guard.len(),
            1,
            "only the fresh identity survives sealing"
        );
        assert!(guard.contains_key(&A1111ProbeIdentity::for_evidence(&config, Some(checkpoint))));
        server.join();
    }

    #[test]
    fn generic_blender_resolution_needs_version_evidence() {
        use crate::providers::{AvailabilityStage, HealthState};
        let readiness =
            capability_readiness(
                BLENDER_PROVIDER_ID,
                BLENDER_MODEL_PROCESSING,
                HealthState::Healthy,
                false,
                Some(AvailabilityStage::Tested),
                "a Blender executable is configured",
            );
        assert_eq!(readiness.state, ReadinessState::Unknown);
        assert_eq!(readiness.probe, ProbeKind::Unprobed);
        assert!(readiness.detail.contains("blender_mesh_readiness"));
        let refusal =
            admit_execution(&readiness).expect_err("generic Blender state is never admitted");
        assert_eq!(refusal.code, "provider_readiness_unknown");
    }

    #[test]
    fn machine_admission_outranks_provider_health() {
        use crate::providers::{AvailabilityStage, HealthState};
        let readiness = capability_readiness(
            "local.a1111",
            "text_to_image",
            HealthState::Healthy,
            true,
            Some(AvailabilityStage::Tested),
            "",
        );
        assert_eq!(readiness.state, ReadinessState::ResourceBlocked);
        assert!(!readiness.is_selectable(), "admission blocked is not ready");
    }

    #[test]
    fn unknown_health_never_becomes_ready() {
        use crate::providers::{AvailabilityStage, HealthState};
        let readiness = capability_readiness(
            "cloud.alpha",
            "text_to_image",
            HealthState::Unknown,
            false,
            Some(AvailabilityStage::Tested),
            "provider is configured",
        );
        assert_eq!(readiness.state, ReadinessState::Unknown);
        assert_eq!(readiness.probe, ProbeKind::Unprobed);
        assert!(!readiness.is_selectable());
        assert!(readiness.detail.contains("availability stage tested is diagnostic"));
    }

    #[test]
    fn caller_supplied_health_is_diagnostic_not_admission() {
        use crate::providers::HealthState;
        // The generic resolver cannot turn any caller-supplied health value
        // into executable readiness, including Healthy or Degraded. Only the
        // sealed Automatic1111 probe produces admission evidence.
        for health in [
            HealthState::Healthy,
            HealthState::Degraded,
            HealthState::Unavailable,
            HealthState::Misconfigured,
            HealthState::Unknown,
        ] {
            let readiness = capability_readiness(
                crate::image_generation::PROVIDER_ID,
                TEXT_TO_IMAGE,
                health,
                false,
                None,
                "caller-supplied health",
            );
            assert_eq!(readiness.state, ReadinessState::Unknown, "{health:?}");
            assert!(!readiness.is_selectable());
            let refusal =
                admit_execution(&readiness).expect_err("generic health is never admitted");
            assert_eq!(refusal.code, "provider_readiness_unknown");
        }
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
