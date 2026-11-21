use crate::hardware::HardwareSnapshot;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

pub const PROVIDER_MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    TextToImage,
    ImageToImage,
    Inpainting,
    BackgroundRemoval,
    Upscaling,
    TextureGeneration,
    TextToVideo,
    ImageToVideo,
    VideoToVideo,
    ThreeDGeneration,
    #[serde(rename = "model3d.text_to_3d")]
    Model3dTextTo3d,
    #[serde(rename = "model3d.image_to_3d")]
    Model3dImageTo3d,
    #[serde(rename = "hunyuan.text_to_3d")]
    HunyuanTextTo3d,
    #[serde(rename = "hunyuan.image_to_3d")]
    HunyuanImageTo3d,
    MeshProcessing,
    MaterialGeneration,
    PromptGeneration,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderType {
    ImageGeneration,
    VideoGeneration,
    ThreeDProcessing,
    MaterialProcessing,
    Utility,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecutionMode {
    InternalMock,
    LocalHttp,
    ControlledCli,
    PythonWorker,
    ExternalApplication,
    RemoteApi,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderNature {
    Mock,
    Real,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    Local,
    Remote,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HealthCheckType {
    Internal,
    LocalHttp,
    Process,
    Manual,
}

#[derive(Clone, Copy, Debug, Deserialize, Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Permission {
    JobWorkingDirectoryRead,
    JobWorkingDirectoryWrite,
    InputAssetsRead,
    OutputStagingWrite,
    Network,
    Gpu,
    ExternalApplication,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceClass {
    Minimal,
    Standard,
    Heavy,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HardwareRequirements {
    pub min_ram_mib: Option<u64>,
    pub recommended_ram_mib: Option<u64>,
    pub min_vram_mib: Option<u64>,
    pub recommended_vram_mib: Option<u64>,
    pub gpu_required: bool,
    pub supported_gpu_vendors: Vec<String>,
    pub cpu_fallback: bool,
    pub min_disk_mib: Option<u64>,
    pub exclusive: bool,
    pub resource_class: ResourceClass,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LicenseStatus {
    Known,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LicenseMetadata {
    pub status: LicenseStatus,
    pub name: Option<String>,
    pub model_license: Option<String>,
    pub commercial_use_allowed: Option<bool>,
    pub source_reference: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderManifest {
    pub schema_version: u32,
    pub provider_id: String,
    pub display_name: String,
    pub version: String,
    pub provider_type: ProviderType,
    pub execution_mode: ExecutionMode,
    pub nature: ProviderNature,
    pub classification: Classification,
    pub enabled: bool,
    pub capabilities: Vec<Capability>,
    pub health_check: HealthCheckType,
    pub requirements: HardwareRequirements,
    pub license: LicenseMetadata,
    pub permissions: Vec<Permission>,
}

impl ProviderManifest {
    pub fn from_json(json: &str) -> Result<Self, ProviderError> {
        let manifest: Self = serde_json::from_str(json)
            .map_err(|error| ProviderError::MalformedManifest(error.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), ProviderError> {
        if self.schema_version != PROVIDER_MANIFEST_SCHEMA_VERSION {
            return Err(ProviderError::UnknownSchema(self.schema_version));
        }
        if !valid_provider_id(&self.provider_id) {
            return Err(ProviderError::InvalidProviderId(self.provider_id.clone()));
        }
        if self.display_name.trim().is_empty() || !valid_version(&self.version) {
            return Err(ProviderError::InvalidMetadata);
        }
        if self.capabilities.is_empty() || has_duplicates(&self.capabilities) {
            return Err(ProviderError::InvalidCapabilities);
        }
        if has_duplicates(&self.permissions) {
            return Err(ProviderError::InvalidPermissions);
        }
        if self.enabled && self.execution_mode != ExecutionMode::InternalMock {
            return Err(ProviderError::UnsupportedEnabledExecutionMode);
        }
        if self.execution_mode == ExecutionMode::InternalMock
            && (self.nature != ProviderNature::Mock
                || self.classification != Classification::Local
                || self.health_check != HealthCheckType::Internal)
        {
            return Err(ProviderError::InvalidMockConfiguration);
        }
        if self.classification == Classification::Remote
            && self.execution_mode != ExecutionMode::RemoteApi
        {
            return Err(ProviderError::InvalidClassification);
        }
        if self.execution_mode == ExecutionMode::RemoteApi
            && self.classification != Classification::Remote
        {
            return Err(ProviderError::InvalidClassification);
        }
        validate_requirements(&self.requirements)?;
        validate_permissions(self)?;
        validate_license(&self.license)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Healthy,
    Degraded,
    Unavailable,
    Misconfigured,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderHealth {
    pub provider_id: String,
    pub state: HealthState,
    pub checked_at: DateTime<Utc>,
    pub detail: Option<String>,
}

/// Evidence ladder for a provider/capability.
///
/// Each rung needs its own proof: a configuration file proves `Configured`,
/// an HTTP answer proves `Reachable`, an accepted credential (model list)
/// proves `Authenticated`, and only a finished, successful task proves
/// `Tested`. A 200 from a health endpoint never implies the higher rungs.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityStage {
    Configured,
    Reachable,
    Authenticated,
    Tested,
}

impl AvailabilityStage {
    pub fn rank(self) -> u8 {
        match self {
            AvailabilityStage::Configured => 0,
            AvailabilityStage::Reachable => 1,
            AvailabilityStage::Authenticated => 2,
            AvailabilityStage::Tested => 3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AvailabilityStage::Configured => "configured",
            AvailabilityStage::Reachable => "reachable",
            AvailabilityStage::Authenticated => "authenticated",
            AvailabilityStage::Tested => "tested",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Availability {
    pub stage: AvailabilityStage,
    pub detail: Option<String>,
    pub checked_at_ms: u64,
    /// The exact provider/model/endpoint configuration this rung was proven
    /// under. Evidence is only valid for that configuration: changing the
    /// model or endpoint starts the ladder again instead of leaving a stale
    /// `Tested` badge behind. Not serialized — the wire payload is unchanged.
    #[serde(default, skip_serializing)]
    pub configuration_fingerprint: Option<String>,
}

/// A probe may only move the stage forward, with one deliberate exception:
/// losing reachability pulls everything back to `Configured`, because every
/// higher rung depends on the provider answering at all. Evidence that is
/// weaker than the recorded stage (e.g. a plain reachability check against a
/// provider already authenticated) never demotes it.
pub fn advance_stage(current: AvailabilityStage, evidence: AvailabilityStage) -> AvailabilityStage {
    if evidence.rank() >= current.rank() {
        evidence
    } else if evidence == AvailabilityStage::Configured {
        AvailabilityStage::Configured
    } else {
        current
    }
}

/// The exact provider/model/endpoint configuration a task would execute.
///
/// `Tested` is a claim about *this* configuration, not about the provider in
/// general, so the identity travels with the evidence. Every part is trimmed;
/// an absent part is recorded as `-` so "no checkpoint pinned" and "checkpoint
/// X" can never hash to the same value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestConfiguration {
    pub provider_id: String,
    pub provider_version: Option<String>,
    pub model: Option<String>,
    pub endpoint: Option<String>,
}

fn normalized(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

impl TestConfiguration {
    pub fn new(
        provider_id: &str,
        provider_version: Option<&str>,
        model: Option<&str>,
        endpoint: Option<&str>,
    ) -> Self {
        Self {
            provider_id: provider_id.trim().to_owned(),
            provider_version: normalized(provider_version),
            model: normalized(model),
            endpoint: normalized(endpoint),
        }
    }

    /// Stable hex SHA-256 over labelled parts. The same configuration always
    /// produces the same fingerprint, and any change to provider id, provider
    /// version, model or endpoint produces a different one.
    pub fn fingerprint(&self) -> String {
        let mut canonical = String::new();
        for (label, value) in [
            ("provider", Some(self.provider_id.as_str())),
            ("version", self.provider_version.as_deref()),
            ("model", self.model.as_deref()),
            ("endpoint", self.endpoint.as_deref()),
        ] {
            canonical.push_str(label);
            canonical.push('=');
            // A presence marker keeps absent distinct from a part whose value
            // is literally the old absent placeholder.
            match value {
                Some(value) => {
                    canonical.push('S');
                    canonical.push_str(value);
                }
                None => canonical.push('N'),
            }
            canonical.push('\n');
        }
        format!("{:x}", Sha256::digest(canonical.as_bytes()))
    }
}

/// One succeeded job joined with the configuration it was created under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobTestEvidence {
    pub job_id: String,
    pub job_type: String,
    pub provider_id: String,
    pub completed_at_ms: i64,
    /// `None` for jobs recorded before configuration evidence existed. Such a
    /// job can never prove `Tested` — it does not say what actually ran.
    pub configuration_fingerprint: Option<String>,
}

/// The newest succeeded job that ran *exactly* `current`.
///
/// Only that job proves `Tested` for this provider. A job from another
/// provider (including a failover leg), another model, another endpoint, or
/// from before the configuration was recorded is unrelated history and never
/// counts. Ties on the timestamp fall back to the job id for determinism.
pub fn tested_evidence(current: &TestConfiguration, jobs: &[JobTestEvidence]) -> Option<String> {
    let fingerprint = current.fingerprint();
    jobs.iter()
        .filter(|job| job.provider_id == current.provider_id)
        .filter(|job| job.configuration_fingerprint.as_deref() == Some(fingerprint.as_str()))
        .max_by(|left, right| {
            (left.completed_at_ms, &left.job_id).cmp(&(right.completed_at_ms, &right.job_id))
        })
        .map(|job| format!("{} completed ({})", job.job_type, job.job_id))
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityStatus {
    Compatible,
    CompatibleWithWarning,
    Incompatible,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityReasonCode {
    RamBelowMinimum,
    RamBelowRecommended,
    RamUnknown,
    VramBelowMinimum,
    VramBelowRecommended,
    VramUnknown,
    GpuRequired,
    GpuUnknown,
    GpuVendorUnsupported,
    GpuVendorUnknown,
    DiskBelowMinimum,
    DiskUnknown,
    CpuFallback,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Compatibility {
    pub status: CompatibilityStatus,
    pub reason_codes: Vec<CompatibilityReasonCode>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub manifest: ProviderManifest,
    pub health: ProviderHealth,
    pub license: LicenseMetadata,
    pub fit: Compatibility,
    /// Smart Brain Phase 2 ladder; `None` until the feature flag is on, so
    /// clients that predate it see exactly the old payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<Availability>,
    /// The engine behind this provider is installed but idle: the next job
    /// that asks for it starts it on demand. `health` stays truthful (the
    /// service is not answering), so this is the flag that keeps an idle local
    /// engine selectable instead of pretending it is healthy.
    #[serde(default)]
    pub demand_start: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolDescriptor {
    pub protocol: &'static str,
    pub transport: &'static str,
    pub protocol_version: u32,
    pub direction: &'static str,
}

/// Describes the future worker contract. Phase 5 does not spawn provider processes.
pub fn protocol_descriptor() -> ProtocolDescriptor {
    ProtocolDescriptor {
        protocol: "JSON-RPC 2.0",
        transport: "stdio",
        protocol_version: 1,
        direction: "future",
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProviderError {
    #[error("malformed provider manifest: {0}")]
    MalformedManifest(String),
    #[error("unsupported provider manifest schema: {0}")]
    UnknownSchema(u32),
    #[error("invalid provider id: {0}")]
    InvalidProviderId(String),
    #[error("invalid provider display name or version")]
    InvalidMetadata,
    #[error("capabilities must be non-empty and unique")]
    InvalidCapabilities,
    #[error("permissions must be unique and recognized")]
    InvalidPermissions,
    #[error("only internalMock providers may be enabled in Phase 5")]
    UnsupportedEnabledExecutionMode,
    #[error("invalid internal mock configuration")]
    InvalidMockConfiguration,
    #[error("execution mode and classification do not match")]
    InvalidClassification,
    #[error("invalid hardware requirements: {0}")]
    InvalidRequirements(String),
    #[error("permissions exceed the execution mode's least-privilege boundary")]
    ExcessivePermissions,
    #[error("invalid license metadata")]
    InvalidLicense,
    #[error("provider id is already registered: {0}")]
    DuplicateProvider(String),
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("no suitable local provider for capability")]
    NoSuitableProvider,
}

#[derive(Clone, Debug)]
struct RegisteredProvider {
    manifest: ProviderManifest,
    health: ProviderHealth,
    availability: Availability,
}

#[derive(Clone, Debug, Default)]
pub struct ProviderRegistry {
    providers: BTreeMap<String, RegisteredProvider>,
}

impl ProviderRegistry {
    pub fn phase5() -> Result<Self, ProviderError> {
        let mut registry = Self::default();
        registry.register(mock_basic(), HealthState::Healthy)?;
        registry.register(mock_gpu_heavy(), HealthState::Healthy)?;
        registry.register(mock_unavailable(), HealthState::Unavailable)?;
        Ok(registry)
    }

    pub fn phase6(local_enabled: bool) -> Result<Self, ProviderError> {
        let mut registry = Self::phase5()?;
        registry.register_core_local_http(local_a1111(local_enabled), HealthState::Unavailable)?;
        Ok(registry)
    }

    pub fn phase7(image_enabled: bool, video_enabled: bool) -> Result<Self, ProviderError> {
        let mut registry = Self::phase6(image_enabled)?;
        registry
            .register_core_local_http(local_comfyui(video_enabled), HealthState::Unavailable)?;
        registry.register_core_local_http(local_comfyui_backup(), HealthState::Unavailable)?;
        Ok(registry)
    }
    pub fn phase8(image_enabled: bool, video_enabled: bool) -> Result<Self, ProviderError> {
        let mut registry = Self::phase7(image_enabled, video_enabled)?;
        registry.register_core_local_http(local_hunyuan(true), HealthState::Healthy)?;
        registry.register_core_local_cli(local_blender(), HealthState::Healthy)?;
        registry.register_remote_api(cloud_gemini_image(), HealthState::Unknown)?;
        registry.register_remote_api(cloud_gemini_chat(), HealthState::Unknown)?;
        registry.register_remote_api(cloud_openai_chat(), HealthState::Unknown)?;
        registry.register_remote_api(cloud_anthropic_chat(), HealthState::Unknown)?;
        Ok(registry)
    }

    pub fn register(
        &mut self,
        manifest: ProviderManifest,
        health: HealthState,
    ) -> Result<(), ProviderError> {
        manifest.validate()?;
        if manifest.execution_mode == ExecutionMode::LocalHttp {
            return Err(ProviderError::UnsupportedEnabledExecutionMode);
        }
        self.insert(manifest, health)
    }

    /// Registers a remote-API provider (cloud hosted models, e.g. Gemini
    /// Nano Banana). Validation happens up front; enabled state and health
    /// are managed by the caller.
    pub fn register_remote_api(
        &mut self,
        manifest: ProviderManifest,
        health: HealthState,
    ) -> Result<(), ProviderError> {
        let mut validated = manifest.clone();
        validated.enabled = false;
        validated.validate()?;
        self.insert(manifest, health)
    }

    fn register_core_local_http(
        &mut self,
        manifest: ProviderManifest,
        health: HealthState,
    ) -> Result<(), ProviderError> {
        if !matches!(
            manifest.provider_id.as_str(),
            "local.a1111" | "local.comfyui" | "local.comfyui.backup" | "local.hunyuan"
        ) || manifest.execution_mode != ExecutionMode::LocalHttp
            || manifest.nature != ProviderNature::Real
        {
            return Err(ProviderError::InvalidMetadata);
        }
        let mut validated = manifest.clone();
        validated.enabled = false;
        validated.validate()?;
        self.insert(manifest, health)
    }

    /// Core local CLI providers (Blender) follow the same pattern as core
    /// local HTTP providers: validate a disabled copy, then insert the
    /// enabled manifest. The worker resolves the executable at job time, so
    /// registration is static and the health refresher never probes it.
    fn register_core_local_cli(
        &mut self,
        manifest: ProviderManifest,
        health: HealthState,
    ) -> Result<(), ProviderError> {
        if manifest.provider_id != "local.blender"
            || manifest.execution_mode != ExecutionMode::ControlledCli
            || manifest.nature != ProviderNature::Real
        {
            return Err(ProviderError::InvalidMetadata);
        }
        let mut validated = manifest.clone();
        validated.enabled = false;
        validated.validate()?;
        self.insert(manifest, health)
    }

    fn insert(
        &mut self,
        manifest: ProviderManifest,
        health: HealthState,
    ) -> Result<(), ProviderError> {
        let id = manifest.provider_id.clone();
        if self.providers.contains_key(&id) {
            return Err(ProviderError::DuplicateProvider(id));
        }
        self.providers.insert(
            id.clone(),
            RegisteredProvider {
                manifest,
                health: ProviderHealth {
                    provider_id: id.clone(),
                    state: health,
                    checked_at: Utc::now(),
                    detail: None,
                },
                availability: Availability {
                    stage: AvailabilityStage::Configured,
                    detail: None,
                    checked_at_ms: 0,
                    configuration_fingerprint: None,
                },
            },
        );
        Ok(())
    }

    /// Cloud Gemini (Nano Banana) health/enabled state; mirrors the local
    /// a1111 setter so job creation keeps a single code path.
    pub fn set_cloud_gemini_state(
        &mut self,
        enabled: bool,
        state: HealthState,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        let provider = self
            .providers
            .get_mut("cloud.gemini")
            .ok_or_else(|| ProviderError::UnknownProvider("cloud.gemini".into()))?;
        provider.manifest.enabled = enabled;
        provider.health.state = state;
        provider.health.checked_at = Utc::now();
        provider.health.detail = detail;
        Ok(provider.health.clone())
    }

    /// Chat (LLM) health/enabled state for any cloud chat provider
    /// (`cloud.gemini.chat`, `cloud.openai.chat`, `cloud.anthropic.chat`);
    /// mirrors the Nano Banana setter so `refresh_provider_health` keeps one
    /// code path per remote provider.
    pub fn set_cloud_chat_state(
        &mut self,
        provider_id: &str,
        enabled: bool,
        state: HealthState,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        let provider = self
            .providers
            .get_mut(provider_id)
            .ok_or_else(|| ProviderError::UnknownProvider(provider_id.into()))?;
        provider.manifest.enabled = enabled;
        provider.health.state = state;
        provider.health.checked_at = Utc::now();
        provider.health.detail = detail;
        Ok(provider.health.clone())
    }

    /// Gemini chat (LLM) health/enabled state; thin alias for the shared
    /// chat-provider setter.
    pub fn set_cloud_gemini_chat_state(
        &mut self,
        enabled: bool,
        state: HealthState,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        self.set_cloud_chat_state(crate::llm::GEMINI_CHAT_PROVIDER_ID, enabled, state, detail)
    }

    pub fn set_local_a1111_state(
        &mut self,
        enabled: bool,
        state: HealthState,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        let provider = self
            .providers
            .get_mut("local.a1111")
            .ok_or_else(|| ProviderError::UnknownProvider("local.a1111".into()))?;
        provider.manifest.enabled = enabled;
        provider.health.state = state;
        provider.health.checked_at = Utc::now();
        provider.health.detail = detail;
        Ok(provider.health.clone())
    }

    pub fn set_local_comfyui_state(
        &mut self,
        enabled: bool,
        reachable: bool,
        compatible: bool,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        let provider = self
            .providers
            .get_mut("local.comfyui")
            .ok_or_else(|| ProviderError::UnknownProvider("local.comfyui".into()))?;
        provider.manifest.enabled = enabled;
        provider.health.state = if !enabled || !reachable {
            HealthState::Unavailable
        } else if !compatible {
            HealthState::Misconfigured
        } else {
            HealthState::Healthy
        };
        provider.health.checked_at = Utc::now();
        provider.health.detail = detail;
        Ok(provider.health.clone())
    }

    pub fn set_local_hunyuan_state(
        &mut self,
        enabled: bool,
        reachable: bool,
        compatible: bool,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        let provider = self
            .providers
            .get_mut("local.hunyuan")
            .ok_or_else(|| ProviderError::UnknownProvider("local.hunyuan".into()))?;
        provider.manifest.enabled = enabled;
        provider.health.state = if !enabled || !reachable {
            HealthState::Unavailable
        } else if !compatible {
            HealthState::Misconfigured
        } else {
            HealthState::Healthy
        };
        provider.health.checked_at = Utc::now();
        provider.health.detail = detail;
        Ok(provider.health.clone())
    }

    pub fn validate_video_generation(
        &self,
        provider_id: &str,
        capability: Capability,
        snapshot: &HardwareSnapshot,
    ) -> Result<ProviderView, ProviderError> {
        let provider = self
            .providers
            .get(provider_id)
            .ok_or_else(|| ProviderError::UnknownProvider(provider_id.into()))?;
        let view = provider_view(provider, snapshot);
        if view.manifest.provider_id != "local.comfyui"
            || view.manifest.nature != ProviderNature::Real
            || view.manifest.execution_mode != ExecutionMode::LocalHttp
            || !view.manifest.enabled
            || !view.manifest.capabilities.contains(&capability)
            || view.health.state != HealthState::Healthy
            || !matches!(
                view.fit.status,
                CompatibilityStatus::Compatible | CompatibilityStatus::CompatibleWithWarning
            )
        {
            return Err(ProviderError::NoSuitableProvider);
        }
        Ok(view)
    }

    pub fn validate_image_generation(
        &self,
        provider_id: &str,
        snapshot: &HardwareSnapshot,
    ) -> Result<ProviderView, ProviderError> {
        let provider = self
            .providers
            .get(provider_id)
            .ok_or_else(|| ProviderError::UnknownProvider(provider_id.to_string()))?;
        let view = provider_view(provider, snapshot);
        let is_local = view.manifest.provider_id == "local.a1111"
            && view.manifest.execution_mode == ExecutionMode::LocalHttp;
        let is_cloud = view.manifest.provider_id == "cloud.gemini"
            && view.manifest.execution_mode == ExecutionMode::RemoteApi;
        if !(is_local || is_cloud)
            || view.manifest.nature != ProviderNature::Real
            || !view.manifest.enabled
            || !view
                .manifest
                .capabilities
                .contains(&Capability::TextToImage)
            || view.health.state != HealthState::Healthy
            || !matches!(
                view.fit.status,
                CompatibilityStatus::Compatible | CompatibilityStatus::CompatibleWithWarning
            )
        {
            return Err(ProviderError::NoSuitableProvider);
        }
        Ok(view)
    }

    pub fn list(
        &self,
        capability: Option<Capability>,
        snapshot: &HardwareSnapshot,
    ) -> Vec<ProviderView> {
        self.providers
            .values()
            .filter(|provider| {
                capability.is_none_or(|value| provider.manifest.capabilities.contains(&value))
            })
            .map(|provider| provider_view(provider, snapshot))
            .collect()
    }

    /// Health/enabled state for the backup ComfyUI video leg (`local.comfyui.backup`):
    /// mirrors the primary setter so chain eligibility tracks configuration.
    pub fn set_local_comfyui_backup_state(
        &mut self,
        enabled: bool,
        reachable: bool,
        compatible: bool,
        detail: Option<String>,
    ) -> Result<ProviderHealth, ProviderError> {
        let provider = self
            .providers
            .get_mut("local.comfyui.backup")
            .ok_or_else(|| ProviderError::UnknownProvider("local.comfyui.backup".into()))?;
        provider.manifest.enabled = enabled;
        provider.health.state = if !enabled || !reachable {
            HealthState::Unavailable
        } else if !compatible {
            HealthState::Misconfigured
        } else {
            HealthState::Healthy
        };
        provider.health.checked_at = Utc::now();
        provider.health.detail = detail;
        Ok(provider.health.clone())
    }

    /// Failover candidates for `capability`, already in chain order: every
    /// enabled, real provider that can serve the capability (local or
    /// remote API), offline providers first, then by provider id.
    ///
    /// Offline-first is deliberate: a 429 is a quota phenomenon, so after a
    /// rate limit prefer providers that cannot run out of quota before
    /// other remote pools. The ordering is deterministic so the failover
    /// trail is reproducible. The job's own provider is not special here —
    /// the chain builder hoists the primary to the front and de-duplicates.
    ///
    /// Eligibility is manifest-driven and deliberately ignores health and
    /// hardware fit: the in-attempt fallback must still be attempted when
    /// health data is stale, and the primary provider was already validated
    /// at job creation.
    pub fn failover_candidates(&self, capability: Capability) -> Vec<ProviderManifest> {
        let mut candidates: Vec<ProviderManifest> = self
            .providers
            .values()
            .map(|provider| &provider.manifest)
            .filter(|manifest| {
                manifest.enabled
                    && manifest.nature == ProviderNature::Real
                    // Paid, user-selected cloud image adapters are never a
                    // silent failover destination: a provider failure must not
                    // move a job onto a different billed account.
                    && !crate::image_adapters::is_adapter_provider(&manifest.provider_id)
                    && manifest.capabilities.contains(&capability)
                    && (manifest.classification == Classification::Local
                        || (manifest.classification == Classification::Remote
                            && manifest.execution_mode == ExecutionMode::RemoteApi))
            })
            .cloned()
            .collect();
        candidates.sort_by_key(|manifest| {
            (
                classification_rank(manifest.classification),
                manifest.provider_id.clone(),
            )
        });
        candidates
    }

    pub fn refresh_health(
        &mut self,
        provider_id: Option<&str>,
    ) -> Result<Vec<ProviderHealth>, ProviderError> {
        if let Some(id) = provider_id {
            let provider = self
                .providers
                .get_mut(id)
                .ok_or_else(|| ProviderError::UnknownProvider(id.to_string()))?;
            refresh_mock_health(provider);
            return Ok(vec![provider.health.clone()]);
        }
        for provider in self.providers.values_mut() {
            refresh_mock_health(provider);
        }
        Ok(self
            .providers
            .values()
            .map(|provider| provider.health.clone())
            .collect())
    }

    /// Record new availability evidence for a provider. Never overwrites a
    /// higher rung with weaker evidence (see [`advance_stage`]) — except when
    /// the configuration fingerprint changed, because then the recorded rung
    /// describes something that would not run now.
    pub fn set_availability(
        &mut self,
        provider_id: &str,
        evidence: AvailabilityStage,
        detail: Option<String>,
        configuration_fingerprint: Option<&str>,
    ) -> Result<Availability, ProviderError> {
        let provider = self
            .providers
            .get_mut(provider_id)
            .ok_or_else(|| ProviderError::UnknownProvider(provider_id.into()))?;
        let recorded = provider.availability.configuration_fingerprint.as_deref();
        let stage = match (recorded, configuration_fingerprint) {
            // Model/endpoint/provider version changed: the old proof is about
            // a different configuration, so the ladder restarts at whatever
            // this probe can show.
            (Some(recorded), Some(current)) if recorded != current => evidence,
            _ => advance_stage(provider.availability.stage, evidence),
        };
        let detail = if stage == provider.availability.stage {
            // A weaker probe must not erase the reason of the stronger rung.
            provider.availability.detail.clone().or(detail)
        } else {
            detail
        };
        let configuration_fingerprint = configuration_fingerprint
            .map(str::to_owned)
            .or_else(|| provider.availability.configuration_fingerprint.clone());
        provider.availability = Availability {
            stage,
            detail,
            checked_at_ms: Utc::now().timestamp_millis().max(0) as u64,
            configuration_fingerprint,
        };
        Ok(provider.availability.clone())
    }

    /// The registered manifest for a provider, without probing it.
    pub fn manifest(&self, provider_id: &str) -> Option<&ProviderManifest> {
        self.providers
            .get(provider_id)
            .map(|provider| &provider.manifest)
    }

    /// Read a provider's current rung without probing.
    pub fn availability(&self, provider_id: &str) -> Option<Availability> {
        self.providers
            .get(provider_id)
            .map(|provider| provider.availability.clone())
    }

    pub fn select(
        &self,
        capability: Capability,
        snapshot: &HardwareSnapshot,
    ) -> Result<ProviderView, ProviderError> {
        self.providers
            .values()
            .filter(|provider| {
                provider.manifest.enabled
                    && (provider.manifest.classification == Classification::Local
                        || (provider.manifest.classification == Classification::Remote
                            && provider.manifest.execution_mode == ExecutionMode::RemoteApi))
                    && provider.manifest.capabilities.contains(&capability)
                    && matches!(
                        provider.health.state,
                        HealthState::Healthy | HealthState::Degraded
                    )
            })
            .map(|provider| provider_view(provider, snapshot))
            .filter(|view| view.fit.status != CompatibilityStatus::Incompatible)
            .min_by_key(|view| {
                (
                    fit_rank(view.fit.status),
                    health_rank(view.health.state),
                    resource_rank(view.manifest.requirements.resource_class),
                    view.manifest.provider_id.clone(),
                )
            })
            .ok_or(ProviderError::NoSuitableProvider)
    }

    pub fn validate_selection(
        &self,
        provider_id: &str,
        capability: Capability,
        snapshot: &HardwareSnapshot,
    ) -> Result<ProviderView, ProviderError> {
        let provider = self
            .providers
            .get(provider_id)
            .ok_or_else(|| ProviderError::UnknownProvider(provider_id.into()))?;
        let view = provider_view(provider, snapshot);
        if !view.manifest.enabled
            || (view.manifest.classification != Classification::Local
                && !(view.manifest.classification == Classification::Remote
                    && view.manifest.execution_mode == ExecutionMode::RemoteApi))
            || !view.manifest.capabilities.contains(&capability)
            || !matches!(
                view.health.state,
                HealthState::Healthy | HealthState::Degraded
            )
            || view.fit.status == CompatibilityStatus::Incompatible
        {
            return Err(ProviderError::NoSuitableProvider);
        }
        Ok(view)
    }

    pub fn validate_diagnostic_execution(
        &self,
        provider_id: &str,
        capability: Capability,
        snapshot: &HardwareSnapshot,
    ) -> Result<ProviderView, ProviderError> {
        let provider = self
            .providers
            .get(provider_id)
            .ok_or_else(|| ProviderError::UnknownProvider(provider_id.to_string()))?;
        let view = provider_view(provider, snapshot);
        // Diagnostics run on the bounded local mock providers and on the cloud
        // chat providers, whose diagnostics perform the real per-model probe.
        let is_local_mock = view.manifest.execution_mode == ExecutionMode::InternalMock
            && view.manifest.classification == Classification::Local;
        let is_chat = crate::llm::is_chat_provider(&view.manifest.provider_id)
            && view.manifest.execution_mode == ExecutionMode::RemoteApi
            && view.manifest.classification == Classification::Remote;
        if !view.manifest.enabled
            || !(is_local_mock || is_chat)
            || !view.manifest.capabilities.contains(&capability)
            || !matches!(
                view.health.state,
                HealthState::Healthy | HealthState::Degraded
            )
            || view.fit.status == CompatibilityStatus::Incompatible
        {
            return Err(ProviderError::NoSuitableProvider);
        }
        Ok(view)
    }
}

pub fn compatibility(
    requirements: &HardwareRequirements,
    snapshot: &HardwareSnapshot,
) -> Compatibility {
    let mut reasons = BTreeSet::new();
    let mut incompatible = false;
    let mut unknown = false;
    let mut warning = false;

    compare_capacity(
        snapshot.ram_total_mib,
        requirements.min_ram_mib,
        requirements.recommended_ram_mib,
        CompatibilityReasonCode::RamBelowMinimum,
        CompatibilityReasonCode::RamBelowRecommended,
        CompatibilityReasonCode::RamUnknown,
        &mut reasons,
        &mut incompatible,
        &mut unknown,
        &mut warning,
    );
    compare_capacity(
        snapshot.active_project_disk_free_mib,
        requirements.min_disk_mib,
        None,
        CompatibilityReasonCode::DiskBelowMinimum,
        CompatibilityReasonCode::DiskBelowMinimum,
        CompatibilityReasonCode::DiskUnknown,
        &mut reasons,
        &mut incompatible,
        &mut unknown,
        &mut warning,
    );

    let gpu_needed = requirements.gpu_required
        || requirements.min_vram_mib.is_some()
        || requirements.recommended_vram_mib.is_some()
        || !requirements.supported_gpu_vendors.is_empty();
    if gpu_needed && snapshot.gpus.is_empty() {
        if requirements.cpu_fallback {
            reasons.insert(CompatibilityReasonCode::CpuFallback);
            warning = true;
        } else if requirements.gpu_required {
            reasons.insert(CompatibilityReasonCode::GpuRequired);
            incompatible = true;
        } else {
            reasons.insert(CompatibilityReasonCode::GpuUnknown);
            unknown = true;
        }
    } else if gpu_needed {
        let allowed: BTreeSet<String> = requirements
            .supported_gpu_vendors
            .iter()
            .map(|vendor| vendor.to_ascii_lowercase())
            .collect();
        let candidates: Vec<_> = snapshot
            .gpus
            .iter()
            .filter(|gpu| allowed.is_empty() || allowed.contains(&gpu.vendor.to_ascii_lowercase()))
            .collect();
        if candidates.is_empty() {
            if snapshot.gpus.iter().all(|gpu| gpu.vendor == "unknown") {
                reasons.insert(CompatibilityReasonCode::GpuVendorUnknown);
                unknown = true;
            } else if requirements.cpu_fallback {
                reasons.insert(CompatibilityReasonCode::CpuFallback);
                warning = true;
            } else {
                reasons.insert(CompatibilityReasonCode::GpuVendorUnsupported);
                incompatible = true;
            }
        } else {
            let available_vram = candidates.iter().filter_map(|gpu| gpu.vram_total_mib).max();
            compare_capacity(
                available_vram,
                requirements.min_vram_mib,
                requirements.recommended_vram_mib,
                CompatibilityReasonCode::VramBelowMinimum,
                CompatibilityReasonCode::VramBelowRecommended,
                CompatibilityReasonCode::VramUnknown,
                &mut reasons,
                &mut incompatible,
                &mut unknown,
                &mut warning,
            );
        }
    }

    Compatibility {
        status: if incompatible {
            CompatibilityStatus::Incompatible
        } else if unknown {
            CompatibilityStatus::Unknown
        } else if warning {
            CompatibilityStatus::CompatibleWithWarning
        } else {
            CompatibilityStatus::Compatible
        },
        reason_codes: reasons.into_iter().collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn compare_capacity(
    actual: Option<u64>,
    minimum: Option<u64>,
    recommended: Option<u64>,
    below_minimum: CompatibilityReasonCode,
    below_recommended: CompatibilityReasonCode,
    unknown_code: CompatibilityReasonCode,
    reasons: &mut BTreeSet<CompatibilityReasonCode>,
    incompatible: &mut bool,
    unknown: &mut bool,
    warning: &mut bool,
) {
    if minimum.is_none() && recommended.is_none() {
        return;
    }
    let Some(actual) = actual else {
        reasons.insert(unknown_code);
        *unknown = true;
        return;
    };
    if minimum.is_some_and(|value| actual < value) {
        reasons.insert(below_minimum);
        *incompatible = true;
    } else if recommended.is_some_and(|value| actual < value) {
        reasons.insert(below_recommended);
        *warning = true;
    }
}

fn provider_view(provider: &RegisteredProvider, snapshot: &HardwareSnapshot) -> ProviderView {
    ProviderView {
        manifest: provider.manifest.clone(),
        health: provider.health.clone(),
        license: provider.manifest.license.clone(),
        fit: compatibility(&provider.manifest.requirements, snapshot),
        availability: Some(provider.availability.clone()),
        // Set by the command layer, which is the only place that knows whether
        // the engine is installed on this machine.
        demand_start: false,
    }
}

fn refresh_mock_health(provider: &mut RegisteredProvider) {
    if provider.manifest.nature != ProviderNature::Mock {
        return;
    }
    provider.health.checked_at = Utc::now();
    provider.health.state = if provider.manifest.provider_id == "mock.unavailable" {
        HealthState::Unavailable
    } else {
        HealthState::Healthy
    };
    provider.health.detail = None;
}

fn validate_requirements(requirements: &HardwareRequirements) -> Result<(), ProviderError> {
    for (minimum, recommended, name) in [
        (
            requirements.min_ram_mib,
            requirements.recommended_ram_mib,
            "RAM",
        ),
        (
            requirements.min_vram_mib,
            requirements.recommended_vram_mib,
            "VRAM",
        ),
    ] {
        if minimum == Some(0) || recommended == Some(0) {
            return Err(ProviderError::InvalidRequirements(format!(
                "{name} values must be positive"
            )));
        }
        if let (Some(minimum), Some(recommended)) = (minimum, recommended)
            && recommended < minimum
        {
            return Err(ProviderError::InvalidRequirements(format!(
                "recommended {name} is below minimum"
            )));
        }
    }
    if requirements.min_disk_mib == Some(0) {
        return Err(ProviderError::InvalidRequirements(
            "disk value must be positive".to_string(),
        ));
    }
    let mut vendors = BTreeSet::new();
    for vendor in &requirements.supported_gpu_vendors {
        if !matches!(vendor.as_str(), "nvidia" | "amd" | "intel") || !vendors.insert(vendor) {
            return Err(ProviderError::InvalidRequirements(
                "GPU vendors must be known, lowercase, and unique".to_string(),
            ));
        }
    }
    if requirements.gpu_required && requirements.cpu_fallback {
        return Err(ProviderError::InvalidRequirements(
            "gpuRequired conflicts with cpuFallback".to_string(),
        ));
    }
    Ok(())
}

fn validate_permissions(manifest: &ProviderManifest) -> Result<(), ProviderError> {
    if manifest.execution_mode == ExecutionMode::InternalMock && !manifest.permissions.is_empty() {
        return Err(ProviderError::ExcessivePermissions);
    }
    if manifest.classification == Classification::Remote
        && !manifest.permissions.contains(&Permission::Network)
    {
        return Err(ProviderError::InvalidPermissions);
    }
    if manifest.classification == Classification::Local
        && manifest.execution_mode != ExecutionMode::LocalHttp
        && manifest.permissions.contains(&Permission::Network)
    {
        return Err(ProviderError::ExcessivePermissions);
    }
    if manifest.execution_mode != ExecutionMode::ExternalApplication
        && manifest
            .permissions
            .contains(&Permission::ExternalApplication)
    {
        return Err(ProviderError::ExcessivePermissions);
    }
    Ok(())
}

fn validate_license(license: &LicenseMetadata) -> Result<(), ProviderError> {
    match license.status {
        LicenseStatus::Unknown
            if license.name.is_some()
                || license.model_license.is_some()
                || license.commercial_use_allowed.is_some()
                || license.source_reference.is_some() =>
        {
            Err(ProviderError::InvalidLicense)
        }
        LicenseStatus::Known
            if license
                .name
                .as_ref()
                .is_none_or(|name| name.trim().is_empty()) =>
        {
            Err(ProviderError::InvalidLicense)
        }
        LicenseStatus::Known
            if license
                .source_reference
                .as_ref()
                .is_none_or(|reference| reference.trim().is_empty()) =>
        {
            Err(ProviderError::InvalidLicense)
        }
        _ => Ok(()),
    }
}

fn valid_provider_id(value: &str) -> bool {
    value.len() <= 128
        && value.split('.').count() >= 2
        && value.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                && !part.starts_with('-')
                && !part.ends_with('-')
        })
}

/// Why a chain leg was abandoned. `RateLimited` legs failed over after a
/// 429; `Availability` legs failed over after an availability failure (the
/// widened video trigger); `Terminal` legs ended the chain (only the final
/// command can carry this).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderFailureKind {
    RateLimited,
    Availability,
    Terminal,
}

/// Structured record of one provider's failure inside a failover chain —
/// the machine-readable trail, shared by the image and video executors.
/// This is the source of truth: the display string is derived from these
/// records via `render_trail`, and per-provider failure metrics consume the
/// records instead of parsing prose.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFailure {
    /// The provider that ran the leg (its manifest-declared id).
    pub provider_id: String,
    /// Display label of the leg, e.g. "local.a1111 (offline fallback)".
    pub label: String,
    pub kind: ProviderFailureKind,
    /// Human-readable reason exactly as shown in the trail, e.g. "429 rate
    /// limited" or the terminal error text.
    pub detail: String,
}

/// Self-healing hook the failover chains call when a local engine is
/// unreachable: bring it back (the caller owns the runtime manager) and
/// report whether it is answering again. Receives the runtime-manager id
/// from [`engine_runtime_id`].
pub type EngineHealer = dyn Fn(&str) -> bool + Send + Sync;

/// Map a local provider id to its runtime-manager id: "local.a1111" ->
/// "automatic1111", "local.comfyui.backup" -> "comfyui", "local.hunyuan" ->
/// "hunyuan3d". Remote providers have no engine to heal and yield None.
pub fn engine_runtime_id(provider_id: &str) -> Option<String> {
    let name = provider_id.strip_prefix("local.")?;
    let base = name.split('.').next().unwrap_or(name);
    Some(
        match base {
            "a1111" => "automatic1111",
            // The provider is named for the service; the runtime for the
            // installed engine. Without this arm a Hunyuan3D job would name a
            // runtime that does not exist and could never authorize recovery.
            "hunyuan" => "hunyuan3d",
            other => other,
        }
        .to_string(),
    )
}

/// The display trail derived from structured records: one `label (detail)`
/// per failure, joined by `→`. Never store this string separately — it is a
/// rendering of the records and must stay derivable from them.
pub fn render_trail(failures: &[ProviderFailure]) -> String {
    failures
        .iter()
        .map(|failure| format!("{} ({})", failure.label, failure.detail))
        .collect::<Vec<_>>()
        .join(" → ")
}

/// Actionable recovery guidance derived from the same structured records as
/// the trail — the trail says WHAT failed, this says what to DO next. The
/// caller appends it to the display message so every surface (chat, jobs,
/// logs) shows the same next step: wait out a rate limit, start the offline
/// engine when a local leg is down, or re-enable a disabled provider.
/// Returned as a ready-to-append suffix (empty records → empty string).
pub fn recovery_hint(failures: &[ProviderFailure]) -> String {
    if failures.is_empty() {
        return String::new();
    }
    let rate_limited = failures
        .iter()
        .any(|failure| failure.kind == ProviderFailureKind::RateLimited);
    // A local/offline leg that ended in availability failure: its engine is
    // not running (crashed, not installed, or port not listening).
    let offline_down = failures.iter().any(|failure| {
        matches!(
            failure.kind,
            ProviderFailureKind::Availability | ProviderFailureKind::Terminal
        ) && (failure.provider_id.starts_with("local.")
            || failure.label.contains("offline")
            || failure.detail.contains("offline")
            || failure.detail.contains("local "))
    });
    let disabled = failures
        .iter()
        .any(|failure| failure.detail.contains("disabled"));
    let mut hints: Vec<&str> = Vec::new();
    if rate_limited {
        hints.push(
            "a provider is rate limited — wait a few minutes for its quota to reset, then retry",
        );
    }
    if offline_down {
        hints.push("the offline engine is not reachable — start it from the Providers page");
    }
    if disabled {
        hints.push("a provider is disabled — enable it in AI Settings → Providers");
    }
    if hints.is_empty() {
        hints.push("check AI Settings → Providers, then retry");
    }
    format!(" Recovery: {}.", hints.join("; "))
}

pub(crate) fn valid_version(value: &str) -> bool {
    let parts: Vec<_> = value.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn has_duplicates<T: Ord + Copy>(values: &[T]) -> bool {
    let set: BTreeSet<T> = values.iter().copied().collect();
    set.len() != values.len()
}

fn classification_rank(classification: Classification) -> u8 {
    match classification {
        Classification::Local => 0,
        Classification::Remote => 1,
    }
}

fn fit_rank(status: CompatibilityStatus) -> u8 {
    match status {
        CompatibilityStatus::Compatible => 0,
        CompatibilityStatus::CompatibleWithWarning => 1,
        CompatibilityStatus::Unknown => 2,
        CompatibilityStatus::Incompatible => 3,
    }
}

fn health_rank(state: HealthState) -> u8 {
    match state {
        HealthState::Healthy => 0,
        HealthState::Degraded => 1,
        HealthState::Unknown => 2,
        HealthState::Misconfigured => 3,
        HealthState::Unavailable => 4,
    }
}

fn resource_rank(class: ResourceClass) -> u8 {
    match class {
        ResourceClass::Minimal => 0,
        ResourceClass::Standard => 1,
        ResourceClass::Heavy => 2,
    }
}

pub(crate) fn unknown_license() -> LicenseMetadata {
    LicenseMetadata {
        status: LicenseStatus::Unknown,
        name: None,
        model_license: None,
        commercial_use_allowed: None,
        source_reference: None,
    }
}

fn requirements(resource_class: ResourceClass) -> HardwareRequirements {
    HardwareRequirements {
        min_ram_mib: None,
        recommended_ram_mib: None,
        min_vram_mib: None,
        recommended_vram_mib: None,
        gpu_required: false,
        supported_gpu_vendors: Vec::new(),
        cpu_fallback: false,
        min_disk_mib: None,
        exclusive: false,
        resource_class,
    }
}

fn mock_manifest(id: &str, display_name: &str, capabilities: Vec<Capability>) -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: id.to_string(),
        display_name: display_name.to_string(),
        version: "1.0.0".to_string(),
        provider_type: ProviderType::ImageGeneration,
        execution_mode: ExecutionMode::InternalMock,
        nature: ProviderNature::Mock,
        classification: Classification::Local,
        enabled: true,
        capabilities,
        health_check: HealthCheckType::Internal,
        requirements: requirements(ResourceClass::Minimal),
        license: unknown_license(),
        permissions: Vec::new(),
    }
}

fn local_a1111(enabled: bool) -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: "local.a1111".into(),
        display_name: "Local Automatic1111".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::ImageGeneration,
        execution_mode: ExecutionMode::LocalHttp,
        nature: ProviderNature::Real,
        classification: Classification::Local,
        enabled,
        capabilities: vec![Capability::TextToImage],
        health_check: HealthCheckType::LocalHttp,
        requirements: requirements(ResourceClass::Standard),
        license: unknown_license(),
        permissions: vec![
            Permission::JobWorkingDirectoryWrite,
            Permission::OutputStagingWrite,
            Permission::Network,
        ],
    }
}

fn local_comfyui(enabled: bool) -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: "local.comfyui".into(),
        display_name: "Local ComfyUI Video".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::VideoGeneration,
        execution_mode: ExecutionMode::LocalHttp,
        nature: ProviderNature::Real,
        classification: Classification::Local,
        enabled,
        capabilities: vec![Capability::TextToVideo],
        health_check: HealthCheckType::LocalHttp,
        requirements: requirements(ResourceClass::Heavy),
        license: unknown_license(),
        permissions: vec![
            Permission::InputAssetsRead,
            Permission::JobWorkingDirectoryWrite,
            Permission::OutputStagingWrite,
            Permission::Network,
        ],
    }
}

/// The backup ComfyUI video leg: the same stock Wan wire protocol against
/// its own endpoint (`local.comfyui.backup`). Registered disabled — chain
/// eligibility follows the configured endpoint (see
/// `set_local_comfyui_backup_state`), mirroring `local.comfyui`.
fn local_comfyui_backup() -> ProviderManifest {
    let mut manifest = local_comfyui(false);
    manifest.provider_id = "local.comfyui.backup".into();
    manifest.display_name = "Local ComfyUI Video (backup)".into();
    manifest
}

fn local_hunyuan(enabled: bool) -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: "local.hunyuan".into(),
        display_name: "Local Hunyuan3D".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::ThreeDProcessing,
        execution_mode: ExecutionMode::LocalHttp,
        nature: ProviderNature::Real,
        classification: Classification::Local,
        enabled,
        capabilities: vec![
            Capability::Model3dTextTo3d,
            Capability::Model3dImageTo3d,
            Capability::HunyuanTextTo3d,
            Capability::HunyuanImageTo3d,
        ],
        health_check: HealthCheckType::LocalHttp,
        requirements: requirements(ResourceClass::Heavy),
        license: unknown_license(),
        permissions: vec![
            Permission::InputAssetsRead,
            Permission::JobWorkingDirectoryWrite,
            Permission::OutputStagingWrite,
            Permission::Network,
        ],
    }
}

fn local_blender() -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: "local.blender".into(),
        display_name: "Local Blender".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::ThreeDProcessing,
        execution_mode: ExecutionMode::ControlledCli,
        nature: ProviderNature::Real,
        classification: Classification::Local,
        enabled: true,
        capabilities: vec![Capability::MeshProcessing],
        health_check: HealthCheckType::Process,
        requirements: requirements(ResourceClass::Standard),
        license: unknown_license(),
        permissions: vec![
            Permission::InputAssetsRead,
            Permission::JobWorkingDirectoryRead,
            Permission::JobWorkingDirectoryWrite,
            Permission::OutputStagingWrite,
        ],
    }
}

fn cloud_gemini_image() -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: "cloud.gemini".into(),
        display_name: "Gemini Nano Banana (Cloud)".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::ImageGeneration,
        execution_mode: ExecutionMode::RemoteApi,
        nature: ProviderNature::Real,
        classification: Classification::Remote,
        enabled: false,
        capabilities: vec![Capability::TextToImage],
        health_check: HealthCheckType::Manual,
        requirements: requirements(ResourceClass::Standard),
        license: unknown_license(),
        permissions: vec![
            Permission::JobWorkingDirectoryWrite,
            Permission::OutputStagingWrite,
            Permission::Network,
        ],
    }
}

/// Gemini *chat* (LLM) provider. Mirrors the Nano Banana image entry:
/// remote API, key-based, registered disabled and enabled at runtime from the
/// Gemini LLM config. Health refresh probes the live model list so the curated
/// chat models surface as health detail (see `llm::gemini_chat_model_report`).
fn cloud_gemini_chat() -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: crate::llm::GEMINI_CHAT_PROVIDER_ID.into(),
        display_name: "Gemini Chat (Cloud)".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::Utility,
        execution_mode: ExecutionMode::RemoteApi,
        nature: ProviderNature::Real,
        classification: Classification::Remote,
        enabled: false,
        capabilities: vec![Capability::PromptGeneration],
        health_check: HealthCheckType::Manual,
        requirements: requirements(ResourceClass::Minimal),
        license: unknown_license(),
        permissions: vec![Permission::Network],
    }
}

/// OpenAI *chat* (LLM) provider. Same treatment as the Gemini chat entry:
/// remote API, key-based, registered disabled and enabled at runtime from the
/// OpenAI LLM config. Health refresh probes the live model list so the curated
/// chat models surface as health detail (see `llm::chat_model_report`).
fn cloud_openai_chat() -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: crate::llm::OPENAI_CHAT_PROVIDER_ID.into(),
        display_name: "OpenAI Chat (Cloud)".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::Utility,
        execution_mode: ExecutionMode::RemoteApi,
        nature: ProviderNature::Real,
        classification: Classification::Remote,
        enabled: false,
        capabilities: vec![Capability::PromptGeneration],
        health_check: HealthCheckType::Manual,
        requirements: requirements(ResourceClass::Minimal),
        license: unknown_license(),
        permissions: vec![Permission::Network],
    }
}

/// Anthropic *chat* (LLM) provider; identical shape to `cloud_openai_chat`.
fn cloud_anthropic_chat() -> ProviderManifest {
    ProviderManifest {
        schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
        provider_id: crate::llm::ANTHROPIC_CHAT_PROVIDER_ID.into(),
        display_name: "Anthropic Chat (Cloud)".into(),
        version: "1.0.0".into(),
        provider_type: ProviderType::Utility,
        execution_mode: ExecutionMode::RemoteApi,
        nature: ProviderNature::Real,
        classification: Classification::Remote,
        enabled: false,
        capabilities: vec![Capability::PromptGeneration],
        health_check: HealthCheckType::Manual,
        requirements: requirements(ResourceClass::Minimal),
        license: unknown_license(),
        permissions: vec![Permission::Network],
    }
}

fn mock_basic() -> ProviderManifest {
    mock_manifest(
        "mock.image.basic",
        "Basic Image Mock",
        vec![Capability::TextToImage],
    )
}

fn mock_gpu_heavy() -> ProviderManifest {
    let mut manifest = mock_manifest(
        "mock.image.gpu-heavy",
        "GPU-heavy Image Mock",
        vec![Capability::TextToImage, Capability::ImageToImage],
    );
    manifest.requirements = HardwareRequirements {
        min_ram_mib: Some(16_384),
        recommended_ram_mib: Some(32_768),
        min_vram_mib: Some(24_576),
        recommended_vram_mib: Some(49_152),
        gpu_required: true,
        supported_gpu_vendors: vec!["nvidia".to_string(), "amd".to_string()],
        cpu_fallback: false,
        min_disk_mib: Some(20_480),
        exclusive: true,
        resource_class: ResourceClass::Heavy,
    };
    manifest
}

fn mock_unavailable() -> ProviderManifest {
    mock_manifest(
        "mock.unavailable",
        "Unavailable Mock",
        vec![Capability::TextToImage],
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hardware::{Confidence, GpuSnapshot, HARDWARE_SCHEMA_VERSION, HardwareSource};

    pub(crate) fn snapshot(
        ram: Option<u64>,
        disk: Option<u64>,
        gpu: Option<(&str, Option<u64>)>,
    ) -> HardwareSnapshot {
        HardwareSnapshot {
            schema_version: HARDWARE_SCHEMA_VERSION,
            os: "windows".into(),
            arch: "x86_64".into(),
            cpu_model: "fixture".into(),
            cpu_logical_count: 8,
            cpu_physical_count: Some(4),
            ram_total_mib: ram,
            gpus: gpu
                .map(|(vendor, vram)| GpuSnapshot {
                    name: "fixture gpu".into(),
                    vendor: vendor.into(),
                    vram_total_mib: vram,
                    vram_used_mib: None,
                    vram_free_mib: vram,
                    driver: None,
                    source: "fixture".into(),
                    confidence: Confidence::High,
                })
                .into_iter()
                .collect(),
            gpu_probe_confirmed: true,
            active_project_disk_free_mib: disk,
            captured_at: Utc::now(),
            sources: vec![HardwareSource {
                name: "fixture".into(),
                confidence: Confidence::High,
            }],
            confidence: Confidence::High,
            probe_errors: Vec::new(),
        }
    }

    fn valid_json() -> String {
        serde_json::to_string(&mock_basic()).unwrap()
    }

    #[test]
    fn local_providers_map_to_their_runtime_engine() {
        assert_eq!(
            engine_runtime_id("local.a1111").as_deref(),
            Some("automatic1111")
        );
        assert_eq!(
            engine_runtime_id("local.comfyui").as_deref(),
            Some("comfyui")
        );
        assert_eq!(
            engine_runtime_id("local.comfyui.backup").as_deref(),
            Some("comfyui")
        );
        assert_eq!(
            engine_runtime_id("local.hunyuan").as_deref(),
            Some("hunyuan3d")
        );
        assert_eq!(
            engine_runtime_id("local.blender").as_deref(),
            Some("blender")
        );
        // A provider with no local engine authorizes nothing.
        assert_eq!(engine_runtime_id("cloud.openai"), None);
        assert_eq!(engine_runtime_id("a1111"), None);
        assert_eq!(engine_runtime_id(""), None);
    }

    #[test]
    fn valid_manifest_and_provider_id() {
        assert_eq!(
            ProviderManifest::from_json(&valid_json()).unwrap(),
            mock_basic()
        );
        assert!(!valid_provider_id("UPPER.bad"));
        assert!(!valid_provider_id("onepart"));
        assert!(!valid_provider_id("bad..id"));
    }

    fn remote_image_manifest(id: &str, enabled: bool) -> ProviderManifest {
        ProviderManifest {
            schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
            provider_id: id.into(),
            display_name: id.into(),
            version: "1.0.0".into(),
            provider_type: ProviderType::ImageGeneration,
            execution_mode: ExecutionMode::RemoteApi,
            nature: ProviderNature::Real,
            classification: Classification::Remote,
            enabled,
            capabilities: vec![Capability::TextToImage],
            health_check: HealthCheckType::Manual,
            requirements: requirements(ResourceClass::Minimal),
            license: unknown_license(),
            permissions: vec![Permission::Network],
        }
    }

    #[test]
    fn failover_candidates_are_manifest_driven_offline_first_and_deterministic() {
        // N-provider chains: the candidate list grows with the registry, not
        // with code. Order is offline first (a 429 is a quota phenomenon),
        // then remote providers by id — deterministic so trails reproduce.
        let mut registry = ProviderRegistry::phase8(true, true).unwrap();
        registry
            .set_cloud_gemini_state(true, HealthState::Healthy, None)
            .unwrap();
        for (id, enabled) in [
            ("cloud.omega", true),
            ("cloud.alpha", true),
            ("cloud.muted", false),
        ] {
            registry
                .register_remote_api(remote_image_manifest(id, enabled), HealthState::Healthy)
                .unwrap();
        }
        let ids: Vec<String> = registry
            .failover_candidates(Capability::TextToImage)
            .iter()
            .map(|manifest| manifest.provider_id.clone())
            .collect();
        assert_eq!(
            ids,
            vec![
                "local.a1111".to_string(),
                "cloud.alpha".to_string(),
                "cloud.gemini".to_string(),
                "cloud.omega".to_string(),
            ]
        );

        // Capability filtering is manifest-driven too: the video provider
        // chains only for video, mocks (nature=mock) never chain, and
        // enabled=false removes a provider from the chain.
        let video: Vec<String> = registry
            .failover_candidates(Capability::TextToVideo)
            .iter()
            .map(|manifest| manifest.provider_id.clone())
            .collect();
        assert_eq!(video, vec!["local.comfyui".to_string()]);
        assert!(
            registry
                .failover_candidates(Capability::PromptGeneration)
                .is_empty()
        );
        registry
            .set_local_a1111_state(false, HealthState::Unavailable, None)
            .unwrap();
        let without_local: Vec<String> = registry
            .failover_candidates(Capability::TextToImage)
            .iter()
            .map(|manifest| manifest.provider_id.clone())
            .collect();
        assert!(!without_local.iter().any(|id| id == "local.a1111"));
    }

    #[test]
    fn all_phase5_capabilities_have_stable_identifiers() {
        let capabilities = [
            Capability::TextToImage,
            Capability::ImageToImage,
            Capability::Inpainting,
            Capability::BackgroundRemoval,
            Capability::Upscaling,
            Capability::TextureGeneration,
            Capability::TextToVideo,
            Capability::ImageToVideo,
            Capability::VideoToVideo,
            Capability::ThreeDGeneration,
            Capability::MeshProcessing,
            Capability::MaterialGeneration,
            Capability::PromptGeneration,
        ];
        assert_eq!(
            serde_json::to_value(capabilities).unwrap(),
            serde_json::json!([
                "text_to_image",
                "image_to_image",
                "inpainting",
                "background_removal",
                "upscaling",
                "texture_generation",
                "text_to_video",
                "image_to_video",
                "video_to_video",
                "three_d_generation",
                "mesh_processing",
                "material_generation",
                "prompt_generation"
            ])
        );
    }

    #[test]
    fn malformed_unknown_schema_and_unknown_field_rejected() {
        assert!(matches!(
            ProviderManifest::from_json("{"),
            Err(ProviderError::MalformedManifest(_))
        ));
        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["schemaVersion"] = 2.into();
        assert_eq!(
            ProviderManifest::from_json(&value.to_string()).unwrap_err(),
            ProviderError::UnknownSchema(2)
        );
        value["schemaVersion"] = 1.into();
        value["command"] = "evil.exe".into();
        assert!(matches!(
            ProviderManifest::from_json(&value.to_string()),
            Err(ProviderError::MalformedManifest(_))
        ));
    }

    #[test]
    fn invalid_capability_permission_and_requirements_rejected() {
        let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
        value["capabilities"] = serde_json::json!(["arbitrary_capability"]);
        assert!(ProviderManifest::from_json(&value.to_string()).is_err());
        value = serde_json::from_str(&valid_json()).unwrap();
        value["permissions"] = serde_json::json!(["filesystemAll"]);
        assert!(ProviderManifest::from_json(&value.to_string()).is_err());
        let mut manifest = mock_basic();
        manifest.requirements.min_ram_mib = Some(10);
        manifest.requirements.recommended_ram_mib = Some(5);
        assert!(matches!(
            manifest.validate(),
            Err(ProviderError::InvalidRequirements(_))
        ));
    }

    #[test]
    fn unknown_execution_classification_and_health_check_rejected() {
        for (field, unknown) in [
            ("executionMode", "arbitraryProcess"),
            ("classification", "hybrid"),
            ("healthCheck", "customCommand"),
        ] {
            let mut value: serde_json::Value = serde_json::from_str(&valid_json()).unwrap();
            value[field] = unknown.into();
            assert!(matches!(
                ProviderManifest::from_json(&value.to_string()),
                Err(ProviderError::MalformedManifest(_))
            ));
        }
    }

    #[test]
    fn duplicate_capabilities_and_permissions_rejected() {
        let mut manifest = mock_basic();
        manifest.capabilities.push(Capability::TextToImage);
        assert_eq!(manifest.validate(), Err(ProviderError::InvalidCapabilities));
        manifest = mock_basic();
        manifest.permissions = vec![Permission::Gpu, Permission::Gpu];
        assert_eq!(manifest.validate(), Err(ProviderError::InvalidPermissions));
    }

    #[test]
    fn only_internal_mock_can_be_enabled() {
        let mut manifest = mock_basic();
        manifest.execution_mode = ExecutionMode::RemoteApi;
        manifest.classification = Classification::Remote;
        manifest.health_check = HealthCheckType::LocalHttp;
        manifest.permissions = vec![Permission::Network];
        assert_eq!(
            manifest.validate(),
            Err(ProviderError::UnsupportedEnabledExecutionMode)
        );
        manifest.enabled = false;
        assert!(manifest.validate().is_ok());
    }

    #[test]
    fn registry_register_list_filter_and_duplicate() {
        let mut registry = ProviderRegistry::phase5().unwrap();
        let hardware = snapshot(Some(64_000), Some(64_000), Some(("nvidia", Some(64_000))));
        assert_eq!(registry.list(None, &hardware).len(), 3);
        assert_eq!(
            registry
                .list(Some(Capability::ImageToImage), &hardware)
                .len(),
            1
        );
        assert!(matches!(
            registry.register(mock_basic(), HealthState::Healthy),
            Err(ProviderError::DuplicateProvider(_))
        ));
    }

    #[test]
    fn health_refresh_preserves_mock_states() {
        let mut registry = ProviderRegistry::phase5().unwrap();
        registry.refresh_health(None).unwrap();
        let hardware = snapshot(None, None, None);
        let views = registry.list(None, &hardware);
        assert_eq!(
            views
                .iter()
                .find(|v| v.manifest.provider_id == "mock.unavailable")
                .unwrap()
                .health
                .state,
            HealthState::Unavailable
        );
        assert_eq!(
            views
                .iter()
                .find(|v| v.manifest.provider_id == "mock.image.basic")
                .unwrap()
                .health
                .state,
            HealthState::Healthy
        );
        assert!(matches!(
            registry.refresh_health(Some("missing")),
            Err(ProviderError::UnknownProvider(_))
        ));
    }

    #[test]
    fn compatibility_covers_ram_vram_gpu_vendor_disk_and_unknown() {
        let requirements = mock_gpu_heavy().requirements;
        let fit = compatibility(&requirements, &snapshot(Some(8_000), Some(10_000), None));
        assert_eq!(fit.status, CompatibilityStatus::Incompatible);
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::RamBelowMinimum)
        );
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::DiskBelowMinimum)
        );
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::GpuRequired)
        );

        let fit = compatibility(
            &requirements,
            &snapshot(Some(64_000), Some(64_000), Some(("intel", Some(64_000)))),
        );
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::GpuVendorUnsupported)
        );
        let fit = compatibility(&requirements, &snapshot(None, None, Some(("nvidia", None))));
        assert_eq!(fit.status, CompatibilityStatus::Unknown);
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::RamUnknown)
        );
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::VramUnknown)
        );
        assert!(
            fit.reason_codes
                .contains(&CompatibilityReasonCode::DiskUnknown)
        );
    }

    #[test]
    fn compatibility_warning_and_compatible_cases() {
        let requirements = mock_gpu_heavy().requirements;
        let warning = compatibility(
            &requirements,
            &snapshot(Some(20_000), Some(30_000), Some(("nvidia", Some(30_000)))),
        );
        assert_eq!(warning.status, CompatibilityStatus::CompatibleWithWarning);
        assert!(
            warning
                .reason_codes
                .contains(&CompatibilityReasonCode::RamBelowRecommended)
        );
        assert!(
            warning
                .reason_codes
                .contains(&CompatibilityReasonCode::VramBelowRecommended)
        );
        let compatible = compatibility(
            &requirements,
            &snapshot(Some(64_000), Some(64_000), Some(("nvidia", Some(64_000)))),
        );
        assert_eq!(compatible.status, CompatibilityStatus::Compatible);
    }

    #[test]
    fn security_shape_has_no_command_path_or_secret_and_known_permissions_only() {
        let value = serde_json::to_value(mock_basic()).unwrap();
        let text = value.to_string().to_ascii_lowercase();
        assert!(!text.contains("command"));
        assert!(!text.contains("executable"));
        assert!(!text.contains("secret"));
        assert!(!text.contains("path"));
        assert!(value["permissions"].as_array().unwrap().is_empty());
    }

    #[test]
    fn deterministic_selection_excludes_unhealthy_incompatible_and_remote() {
        let mut registry = ProviderRegistry::phase5().unwrap();
        let mut remote = mock_basic();
        remote.provider_id = "remote.image.api".into();
        remote.execution_mode = ExecutionMode::RemoteApi;
        remote.classification = Classification::Remote;
        remote.health_check = HealthCheckType::LocalHttp;
        remote.enabled = false;
        remote.permissions = vec![Permission::Network];
        registry.register(remote, HealthState::Healthy).unwrap();
        let low = snapshot(Some(8_000), Some(1_000), None);
        assert_eq!(
            registry
                .select(Capability::TextToImage, &low)
                .unwrap()
                .manifest
                .provider_id,
            "mock.image.basic"
        );
        assert!(matches!(
            registry.select(Capability::ImageToImage, &low),
            Err(ProviderError::NoSuitableProvider)
        ));
    }

    #[test]
    fn phase8_registers_selectable_blender_mesh_processing() {
        // Regression: the Blender stage's creation gate resolves its provider
        // through the registry. phase8 (the production constructor) must
        // expose local.blender as a selectable MeshProcessing provider or
        // every Blender optimization fails with "no compatible 3D processing
        // provider is configured".
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let selected = registry
            .select(
                Capability::MeshProcessing,
                &snapshot(Some(16_000), Some(50_000), None),
            )
            .expect("local.blender must be selectable for MeshProcessing");
        assert_eq!(selected.manifest.provider_id, "local.blender");
        assert_eq!(selected.fit.status, CompatibilityStatus::Compatible);
    }

    #[test]
    fn phase8_registers_chat_providers_and_gates_their_diagnostics() {
        let mut registry = ProviderRegistry::phase8(true, true).unwrap();
        let hardware = snapshot(Some(64_000), Some(64_000), None);
        for chat_id in [
            crate::llm::GEMINI_CHAT_PROVIDER_ID,
            crate::llm::OPENAI_CHAT_PROVIDER_ID,
            crate::llm::ANTHROPIC_CHAT_PROVIDER_ID,
        ] {
            let view = registry
                .list(Some(Capability::PromptGeneration), &hardware)
                .into_iter()
                .find(|view| view.manifest.provider_id == chat_id)
                .unwrap_or_else(|| panic!("{chat_id} must be registered"));
            assert_eq!(view.manifest.execution_mode, ExecutionMode::RemoteApi);
            assert_eq!(view.manifest.classification, Classification::Remote);
            assert_eq!(
                view.manifest.capabilities,
                vec![Capability::PromptGeneration]
            );
            // Disabled + unknown health: diagnostics are gated until configured.
            assert!(matches!(
                registry.validate_diagnostic_execution(
                    chat_id,
                    Capability::PromptGeneration,
                    &hardware
                ),
                Err(ProviderError::NoSuitableProvider)
            ));
            registry
                .set_cloud_chat_state(chat_id, true, HealthState::Healthy, None)
                .unwrap();
            let allowed = registry
                .validate_diagnostic_execution(chat_id, Capability::PromptGeneration, &hardware)
                .unwrap_or_else(|error| {
                    panic!("enabled, healthy {chat_id} must accept diagnostics: {error}")
                });
            assert_eq!(allowed.manifest.provider_id, chat_id);
            // The capability gate still applies: chat cannot run image diagnostics.
            assert!(
                registry
                    .validate_diagnostic_execution(chat_id, Capability::TextToImage, &hardware)
                    .is_err()
            );
        }
    }

    #[test]
    fn protocol_is_future_descriptor_only() {
        let descriptor = protocol_descriptor();
        assert_eq!(descriptor.protocol, "JSON-RPC 2.0");
        assert_eq!(descriptor.transport, "stdio");
        assert_eq!(descriptor.protocol_version, 1);
    }
}

#[cfg(test)]
mod availability_tests {
    use super::*;

    #[test]
    fn ladder_advances_only_with_matching_evidence() {
        assert_eq!(
            advance_stage(AvailabilityStage::Configured, AvailabilityStage::Reachable),
            AvailabilityStage::Reachable
        );
        assert_eq!(
            advance_stage(
                AvailabilityStage::Reachable,
                AvailabilityStage::Authenticated
            ),
            AvailabilityStage::Authenticated
        );
        assert_eq!(
            advance_stage(AvailabilityStage::Authenticated, AvailabilityStage::Tested),
            AvailabilityStage::Tested
        );
    }

    #[test]
    fn weaker_evidence_never_demotes_a_higher_rung() {
        assert_eq!(
            advance_stage(
                AvailabilityStage::Authenticated,
                AvailabilityStage::Reachable
            ),
            AvailabilityStage::Authenticated
        );
        assert_eq!(
            advance_stage(AvailabilityStage::Tested, AvailabilityStage::Reachable),
            AvailabilityStage::Tested
        );
    }

    #[test]
    fn losing_reachability_pulls_the_ladder_back_to_configured() {
        assert_eq!(
            advance_stage(AvailabilityStage::Tested, AvailabilityStage::Configured),
            AvailabilityStage::Configured
        );
    }

    #[test]
    fn registry_starts_configured_and_keeps_test_evidence() {
        let mut registry = ProviderRegistry::phase8(true, true).unwrap();
        assert_eq!(
            registry.availability("local.a1111").unwrap().stage,
            AvailabilityStage::Configured
        );
        let reachable = registry
            .set_availability("local.a1111", AvailabilityStage::Reachable, None, None)
            .unwrap();
        assert_eq!(reachable.stage, AvailabilityStage::Reachable);
        assert!(reachable.checked_at_ms > 0);
        let tested = registry
            .set_availability(
                "local.a1111",
                AvailabilityStage::Tested,
                Some("image_generation completed".into()),
                Some("fingerprint-a"),
            )
            .unwrap();
        assert_eq!(tested.stage, AvailabilityStage::Tested);
        // A later reachability probe must not erase the task evidence.
        let after = registry
            .set_availability(
                "local.a1111",
                AvailabilityStage::Reachable,
                Some("later probe".into()),
                Some("fingerprint-a"),
            )
            .unwrap();
        assert_eq!(after.stage, AvailabilityStage::Tested);
        assert_eq!(after.detail.as_deref(), Some("image_generation completed"));
        // A different configuration is not the thing that was tested: the
        // stale rung drops to what this probe can actually show.
        let changed = registry
            .set_availability(
                "local.a1111",
                AvailabilityStage::Reachable,
                Some("new checkpoint".into()),
                Some("fingerprint-b"),
            )
            .unwrap();
        assert_eq!(changed.stage, AvailabilityStage::Reachable);
        assert_eq!(changed.detail.as_deref(), Some("new checkpoint"));
        assert!(
            registry
                .set_availability("local.missing", AvailabilityStage::Reachable, None, None)
                .is_err()
        );
    }

    #[test]
    fn stage_names_are_stable_for_the_wire() {
        assert_eq!(AvailabilityStage::Configured.as_str(), "configured");
        assert_eq!(AvailabilityStage::Reachable.as_str(), "reachable");
        assert_eq!(AvailabilityStage::Authenticated.as_str(), "authenticated");
        assert_eq!(AvailabilityStage::Tested.as_str(), "tested");
        assert_eq!(
            serde_json::to_string(&AvailabilityStage::Authenticated).unwrap(),
            "\"authenticated\""
        );
    }

    fn evidence(
        job_id: &str,
        provider_id: &str,
        completed_at_ms: i64,
        configuration: Option<&TestConfiguration>,
    ) -> JobTestEvidence {
        JobTestEvidence {
            job_id: job_id.into(),
            job_type: "image.generate".into(),
            provider_id: provider_id.into(),
            completed_at_ms,
            configuration_fingerprint: configuration.map(TestConfiguration::fingerprint),
        }
    }

    fn a1111(model: &str, endpoint: &str) -> TestConfiguration {
        TestConfiguration::new("local.a1111", Some("1.0.0"), Some(model), Some(endpoint))
    }

    #[test]
    fn fingerprint_is_stable_and_changes_with_the_configuration() {
        let base = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        let same = TestConfiguration::new(
            " local.a1111 ",
            Some("1.0.0 "),
            Some(" Juggernaut-XI "),
            Some("http://127.0.0.1:7860"),
        );
        assert_eq!(base.fingerprint(), same.fingerprint());
        assert_eq!(base.fingerprint().len(), 64);
        assert_ne!(
            base.fingerprint(),
            a1111("sd_xl_base_1.0", "http://127.0.0.1:7860").fingerprint()
        );
        assert_ne!(
            base.fingerprint(),
            a1111("Juggernaut-XI", "http://127.0.0.1:7861").fingerprint()
        );
        // Absent model and a model named "-" must not collide.
        assert_ne!(
            TestConfiguration::new("local.a1111", None, None, None).fingerprint(),
            TestConfiguration::new("local.a1111", None, Some("-"), None).fingerprint()
        );
    }

    #[test]
    fn a_successful_job_proves_tested_for_its_exact_configuration() {
        let current = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        let jobs = vec![evidence("job-1", "local.a1111", 10, Some(&current))];
        assert_eq!(
            tested_evidence(&current, &jobs).as_deref(),
            Some("image.generate completed (job-1)")
        );
    }

    #[test]
    fn a_model_change_invalidates_the_previous_proof() {
        let recorded = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        let current = a1111("sd_xl_base_1.0", "http://127.0.0.1:7860");
        let jobs = vec![evidence("job-1", "local.a1111", 10, Some(&recorded))];
        assert_eq!(tested_evidence(&current, &jobs), None);
    }

    #[test]
    fn an_endpoint_change_invalidates_the_previous_proof() {
        let recorded = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        let current = a1111("Juggernaut-XI", "http://127.0.0.1:7861");
        let jobs = vec![evidence("job-1", "local.a1111", 10, Some(&recorded))];
        assert_eq!(tested_evidence(&current, &jobs), None);
    }

    #[test]
    fn a_job_from_another_provider_proves_nothing() {
        let current = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        // Same fingerprint shape, different provider: the failover leg's
        // success must not mark the primary (or vice versa).
        let other = TestConfiguration::new(
            "local.comfyui.backup",
            Some("1.0.0"),
            Some("Juggernaut-XI"),
            Some("http://127.0.0.1:7860"),
        );
        let jobs = vec![evidence("job-1", "local.comfyui.backup", 10, Some(&other))];
        assert_eq!(tested_evidence(&current, &jobs), None);
    }

    #[test]
    fn stale_and_unscoped_successes_do_not_prove_tested() {
        let current = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        let jobs = vec![
            // A job recorded before the configuration was captured.
            evidence("legacy", "local.a1111", 1, None),
            // A job that finished under an older model.
            evidence(
                "old-model",
                "local.a1111",
                2,
                Some(&a1111("v1-5-pruned", "http://127.0.0.1:7860")),
            ),
        ];
        assert_eq!(tested_evidence(&current, &jobs), None);
    }

    #[test]
    fn the_newest_matching_job_is_the_evidence() {
        let current = a1111("Juggernaut-XI", "http://127.0.0.1:7860");
        let jobs = vec![
            evidence("older", "local.a1111", 10, Some(&current)),
            evidence("newer", "local.a1111", 20, Some(&current)),
            evidence("unrelated", "local.a1111", 30, None),
        ];
        assert_eq!(
            tested_evidence(&current, &jobs).as_deref(),
            Some("image.generate completed (newer)")
        );
    }
}
