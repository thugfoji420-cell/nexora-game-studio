//! Phase 2A.9 — provider capability registry.
//!
//! The manifest `Capability` list answers "what does this integration declare
//! it can do". It cannot answer "can it do it *here, now, with this
//! configuration*". This module adds the missing layer:
//!
//! * every capability carries an [`CapabilityStatus`] plus the
//!   [`EvidenceSource`] that produced it, so a claim is never a bare boolean;
//! * the requirements behind a claim are evaluated against cheap, already
//!   known facts ([`CapabilityContext`]) — installed engine, pinned
//!   checkpoint, bundled mesh script, texture addon flag, API credential —
//!   never a network probe, model load or engine start;
//! * [`CapabilityEligibility`] separates the six questions the old
//!   `capabilities.contains(..)` check collapsed into one: supported,
//!   implemented, configured, present, available, resourced.
//!
//! Readiness never implies verification: a provider that answers its health
//! endpoint is `Discovered` at best. `Verified` needs a finished job that ran
//! under the exact configuration in use, which only the caller can supply via
//! [`CapabilityContext::tested`].
//!
//! The registry is a pure function of its inputs (registered manifests, live
//! provider views, static claim table, context facts), so it is deterministic
//! and cheap to rebuild on demand. Nothing is persisted.

use crate::providers::{
    Capability, Classification, CompatibilityStatus, ExecutionMode, HealthState, ProviderNature,
    ProviderView, ResourceClass,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const CAPABILITY_REGISTRY_SCHEMA_VERSION: u32 = 1;

/// How much is actually known about one provider/capability pair.
///
/// The ordering is meaningful: `Verified` is the only status backed by a
/// finished task, and `Unsupported` is a deliberate statement about NEXORA's
/// integration — not about the underlying engine's theoretical abilities.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    /// A finished job proved this capability under the current configuration.
    Verified,
    /// The integration implements it and every required fact we can inspect
    /// is satisfied (or unverifiable until the engine reports itself).
    Discovered,
    /// The integration implements it, but a required fact is unknown:
    /// a model set, checkpoint, workflow or executable still has to be
    /// confirmed before anyone can claim it will run.
    ConfigurationDependent,
    /// The integration implements it and a required fact is known to be
    /// missing (engine absent, addon off, no credential, models not installed).
    Unavailable,
    /// NEXORA's integration does not implement this capability at all.
    Unsupported,
    /// Nothing about this provider/capability can be inspected on this machine.
    Unknown,
}

/// What backs a capability claim. Every entry names exactly one source; there
/// is no "provider is ready therefore everything works" source.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// A succeeded job under the current configuration fingerprint.
    SuccessfulJob,
    /// The engine was discovered as installed on this machine.
    InstalledEngine,
    /// A configured executable / bundled script exists.
    Executable,
    /// A bundled NEXORA worker script (Blender mesh processor).
    BundledScript,
    /// A configuration value the user owns (checkpoint, addon flag, endpoint).
    Configuration,
    /// A workflow NEXORA builds itself for this engine.
    WorkflowDefinition,
    /// The integration's implemented code path.
    IntegrationImplementation,
    /// Only the manifest declares it; nothing else was inspected.
    ProviderMetadata,
    /// Nothing was inspectable.
    None,
}

/// A fact that must hold for a capability to be usable. `satisfied: None`
/// means "not inspectable right now" and is deliberately distinct from
/// `false` ("known to be missing").
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityRequirement {
    /// The engine behind the provider is installed on this machine.
    EngineInstalled,
    /// A specific checkpoint is pinned for local image generation.
    CheckpointPinned,
    /// ComfyUI reports the model set the shipped Wan workflow loads.
    VideoWorkflowModels,
    /// A Blender executable was configured (or discovered) and exists.
    BlenderExecutable,
    /// NEXORA's mesh processing script is present next to the app.
    MeshScript,
    /// Hunyuan3D was started with the `--enable_tex` addon.
    TextureAddon,
    /// An API credential for a cloud provider is configured.
    ApiCredential,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequirementCheck {
    pub requirement: CapabilityRequirement,
    /// `Some(true)` satisfied, `Some(false)` known missing, `None` unknown.
    pub satisfied: Option<bool>,
    /// `true` when the capability cannot run without it.
    pub required: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEntry {
    pub capability: Capability,
    pub status: CapabilityStatus,
    pub evidence: EvidenceSource,
    /// Why this status, in one sentence a user can act on.
    pub detail: String,
    /// True when the claim only holds for a specific workflow/model set.
    pub configuration_dependent: bool,
    pub requirements: Vec<RequirementCheck>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapabilities {
    pub provider_id: String,
    pub display_name: String,
    pub classification: Classification,
    pub execution_mode: ExecutionMode,
    pub enabled: bool,
    pub health: HealthState,
    pub compatibility: CompatibilityStatus,
    pub resource_class: ResourceClass,
    /// The engine is installed but idle: the next job that needs it starts it.
    pub demand_start: bool,
    pub capabilities: Vec<CapabilityEntry>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityRegistryView {
    pub schema_version: u32,
    pub providers: Vec<ProviderCapabilities>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EligibilityState {
    /// Can run right now.
    Eligible,
    /// Capability and configuration are fine; the engine has to start (or
    /// finish its current job) first.
    EligibleWhenIdle,
    /// A capability, requirement, resource or configuration fact rules it out.
    Blocked,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EligibilityBlockerKind {
    NotRegistered,
    Disabled,
    Unsupported,
    Unavailable,
    Unverified,
    Requirement,
    Resource,
    RuntimeOffline,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibilityBlocker {
    pub kind: EligibilityBlockerKind,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEligibility {
    pub provider_id: String,
    pub display_name: String,
    pub capability: Capability,
    pub capability_status: CapabilityStatus,
    pub state: EligibilityState,
    pub blockers: Vec<EligibilityBlocker>,
}

/// Facts gathered from state NEXORA already holds. Every field is a cheap
/// lookup — no probes, no process spawns, no model loads, no filesystem walk
/// beyond fixed candidate paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapabilityContext {
    /// Runtime-manager ids discovered as installed (automatic1111, hunyuan3d, comfyui).
    pub installed_engines: BTreeSet<String>,
    /// `Some(true/false)` only when a Blender executable is configured or
    /// discovered; `None` means "not inspected".
    pub blender_executable: Option<bool>,
    pub mesh_script_present: bool,
    pub hunyuan_texture_addon: bool,
    /// A checkpoint is pinned for A1111 (optional requirement).
    pub checkpoint_pinned: bool,
    pub backup_endpoint_configured: bool,
    /// provider id → credential configured (the value itself is never read).
    pub credentials: BTreeMap<String, bool>,
    /// provider id → successful-job evidence summary for the current config.
    pub tested: BTreeMap<String, String>,
}

impl CapabilityContext {
    fn credential(&self, provider_id: &str) -> Option<bool> {
        self.credentials.get(provider_id).copied()
    }

    fn tested_evidence(&self, provider_id: &str) -> Option<&str> {
        self.tested.get(provider_id).map(String::as_str)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaimMode {
    /// A code path NEXORA itself calls on this engine.
    Native,
    /// A workflow NEXORA builds and submits (ComfyUI graph).
    Workflow,
    /// The engine can do this, but NEXORA's integration does not implement it.
    Unsupported,
}

#[derive(Clone, Copy)]
struct Claim {
    capability: Capability,
    mode: ClaimMode,
    /// The one capability a finished job can prove for this provider (when
    /// every claim shares one executed code path). Secondary capabilities stay
    /// `Discovered` until per-capability job evidence exists.
    primary: bool,
    requirements: &'static [(CapabilityRequirement, bool)],
    detail: &'static str,
}

const A1111_CLAIMS: &[Claim] = &[
    Claim {
        capability: Capability::TextToImage,
        mode: ClaimMode::Native,
        primary: true,
        requirements: &[
            (CapabilityRequirement::EngineInstalled, true),
            (CapabilityRequirement::CheckpointPinned, false),
        ],
        detail: "NEXORA calls A1111's /sdapi/v1/txt2img endpoint with the configured checkpoint.",
    },
    Claim {
        capability: Capability::ImageToImage,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "The A1111 integration only submits txt2img requests; img2img is not implemented.",
    },
    Claim {
        capability: Capability::Inpainting,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "Inpainting masks and the inpaint endpoint are not part of the integration.",
    },
    Claim {
        capability: Capability::Upscaling,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "No upscale pass is submitted; A1111's upscale endpoints are unused.",
    },
];

const COMFYUI_CLAIMS: &[Claim] = &[
    Claim {
        capability: Capability::TextToVideo,
        mode: ClaimMode::Workflow,
        primary: true,
        requirements: &[
            (CapabilityRequirement::EngineInstalled, true),
            (CapabilityRequirement::VideoWorkflowModels, true),
        ],
        detail: "NEXORA submits its own Wan text-to-video graph and waits for the history entry.",
    },
    Claim {
        capability: Capability::ImageToVideo,
        mode: ClaimMode::Workflow,
        primary: false,
        requirements: &[
            (CapabilityRequirement::EngineInstalled, true),
            (CapabilityRequirement::VideoWorkflowModels, true),
        ],
        detail: "The same Wan graph is submitted with a staged first frame as conditioning.",
    },
    Claim {
        capability: Capability::TextToImage,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "The shipped ComfyUI workflow is the Wan video graph; no image graph is implemented.",
    },
];

const HUNYUAN_CLAIMS: &[Claim] = &[
    Claim {
        capability: Capability::HunyuanTextTo3d,
        mode: ClaimMode::Native,
        primary: false,
        requirements: &[(CapabilityRequirement::EngineInstalled, true)],
        detail: "NEXORA submits a text-to-3D request to the local Hunyuan3D API server.",
    },
    Claim {
        capability: Capability::HunyuanImageTo3d,
        mode: ClaimMode::Native,
        primary: false,
        requirements: &[(CapabilityRequirement::EngineInstalled, true)],
        detail: "NEXORA stages the source image and submits an image-to-3D request.",
    },
    Claim {
        capability: Capability::Model3dTextTo3d,
        mode: ClaimMode::Native,
        primary: false,
        requirements: &[(CapabilityRequirement::EngineInstalled, true)],
        detail: "Pipeline-level text-to-3D entry point backed by the same Hunyuan3D request.",
    },
    Claim {
        capability: Capability::Model3dImageTo3d,
        mode: ClaimMode::Native,
        primary: false,
        requirements: &[(CapabilityRequirement::EngineInstalled, true)],
        detail: "Pipeline-level image-to-3D entry point backed by the same Hunyuan3D request.",
    },
    Claim {
        capability: Capability::TextureGeneration,
        mode: ClaimMode::Native,
        primary: false,
        requirements: &[
            (CapabilityRequirement::EngineInstalled, true),
            (CapabilityRequirement::TextureAddon, true),
        ],
        detail: "Textured output needs the engine's --enable_tex addon, which is a start flag.",
    },
    Claim {
        capability: Capability::MeshProcessing,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "Hunyuan3D produces meshes; cleanup and optimisation run in Blender.",
    },
];

const BLENDER_CLAIMS: &[Claim] = &[
    Claim {
        capability: Capability::MeshProcessing,
        mode: ClaimMode::Native,
        primary: true,
        requirements: &[
            (CapabilityRequirement::BlenderExecutable, true),
            (CapabilityRequirement::MeshScript, true),
        ],
        detail: "NEXORA runs its bundled nexora_mesh_processor.py against the staged GLB.",
    },
    Claim {
        capability: Capability::MaterialGeneration,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "The mesh script cleans existing materials; it does not synthesise new ones.",
    },
    Claim {
        capability: Capability::TextureGeneration,
        mode: ClaimMode::Unsupported,
        primary: false,
        requirements: &[],
        detail: "No texture synthesis step exists in the Blender integration.",
    },
];

const GEMINI_IMAGE_CLAIMS: &[Claim] = &[Claim {
    capability: Capability::TextToImage,
    mode: ClaimMode::Native,
    primary: true,
    requirements: &[(CapabilityRequirement::ApiCredential, true)],
    detail: "NEXORA calls the Gemini image API (Nano Banana) with the configured key.",
}];

const CHAT_CLAIMS: &[Claim] = &[Claim {
    capability: Capability::PromptGeneration,
    mode: ClaimMode::Native,
    primary: false,
    requirements: &[(CapabilityRequirement::ApiCredential, true)],
    detail: "NEXORA calls the provider's chat completion endpoint for prompts and agent work.",
}];

/// Meshy's Retexture API is the one texture provider this build integrates: it
/// paints an existing mesh and returns base colour plus PBR maps, so the claim
/// is Native and gated on a credential rather than on a local engine.
const MESHY_TEXTURE_CLAIMS: &[Claim] = &[Claim {
    capability: Capability::TextureGeneration,
    mode: ClaimMode::Native,
    primary: true,
    requirements: &[(CapabilityRequirement::ApiCredential, true)],
    detail: "NEXORA uploads the staged GLB to Meshy's Retexture API, verifies the returned geometry \
             against the source, and wires the returned PBR maps in Blender.",
}];

fn claims_for(provider_id: &str) -> &'static [Claim] {
    match provider_id {
        "local.a1111" => A1111_CLAIMS,
        "cloud.meshy" => MESHY_TEXTURE_CLAIMS,
        "local.comfyui" | "local.comfyui.backup" => COMFYUI_CLAIMS,
        "local.hunyuan" => HUNYUAN_CLAIMS,
        "local.blender" => BLENDER_CLAIMS,
        "cloud.gemini" => GEMINI_IMAGE_CLAIMS,
        id if id.starts_with("cloud.") && id.ends_with(".chat") => CHAT_CLAIMS,
        _ => &[],
    }
}

fn requirement_check(
    requirement: CapabilityRequirement,
    required: bool,
    view: &ProviderView,
    context: &CapabilityContext,
) -> RequirementCheck {
    let provider_id = view.manifest.provider_id.as_str();
    let (satisfied, detail) = match requirement {
        CapabilityRequirement::EngineInstalled => {
            match crate::providers::engine_runtime_id(provider_id) {
                Some(engine) => {
                    let installed = context.installed_engines.contains(&engine);
                    (
                        Some(installed),
                        if installed {
                            format!("{engine} is installed on this machine")
                        } else {
                            format!("{engine} was not found on this machine")
                        },
                    )
                }
                None => (
                    None,
                    "this provider has no discoverable local engine".to_string(),
                ),
            }
        }
        CapabilityRequirement::CheckpointPinned => {
            let pinned = context.checkpoint_pinned;
            (
                Some(pinned),
                if pinned {
                    "a checkpoint is pinned for local generation".to_string()
                } else {
                    "no checkpoint pinned — the engine's loaded model is used".to_string()
                },
            )
        }
        CapabilityRequirement::VideoWorkflowModels => {
            let detail = "the Wan model set is confirmed by ComfyUI's node list".to_string();
            match view.health.state {
                HealthState::Healthy => (Some(true), detail),
                HealthState::Misconfigured => (
                    Some(false),
                    "ComfyUI is running without the Wan model set this workflow loads".to_string(),
                ),
                _ => (
                    None,
                    "the Wan model set is checked when ComfyUI next answers".to_string(),
                ),
            }
        }
        CapabilityRequirement::BlenderExecutable => match context.blender_executable {
            Some(true) => (Some(true), "a Blender executable is configured".to_string()),
            Some(false) => (
                Some(false),
                "the configured Blender executable does not exist".to_string(),
            ),
            None => (
                None,
                "no Blender executable has been configured or discovered yet".to_string(),
            ),
        },
        CapabilityRequirement::MeshScript => {
            let present = context.mesh_script_present;
            (
                Some(present),
                if present {
                    "nexora_mesh_processor.py is bundled with the app".to_string()
                } else {
                    "nexora_mesh_processor.py was not found next to the app".to_string()
                },
            )
        }
        CapabilityRequirement::TextureAddon => {
            let enabled = context.hunyuan_texture_addon;
            (
                Some(enabled),
                if enabled {
                    "Hunyuan3D is started with --enable_tex".to_string()
                } else {
                    "Hunyuan3D's texture addon is switched off in its configuration".to_string()
                },
            )
        }
        CapabilityRequirement::ApiCredential => match context.credential(provider_id) {
            Some(true) => (Some(true), "an API credential is configured".to_string()),
            Some(false) => (Some(false), "no API credential is configured".to_string()),
            None => (None, "credential state was not inspected".to_string()),
        },
    };
    RequirementCheck {
        requirement,
        satisfied,
        required,
        detail,
    }
}

/// Status from evaluated requirements. Kept separate so the truth rules are
/// testable without constructing a whole provider view.
fn derive_status(
    mode: ClaimMode,
    primary: bool,
    tested: Option<&str>,
    checks: &[RequirementCheck],
) -> CapabilityStatus {
    if mode == ClaimMode::Unsupported {
        return CapabilityStatus::Unsupported;
    }
    let required: Vec<&RequirementCheck> = checks.iter().filter(|check| check.required).collect();
    if required.iter().any(|check| check.satisfied == Some(false)) {
        return CapabilityStatus::Unavailable;
    }
    if primary && tested.is_some() && required.iter().all(|check| check.satisfied == Some(true)) {
        return CapabilityStatus::Verified;
    }
    let unknown = required
        .iter()
        .filter(|check| check.satisfied.is_none())
        .count();
    if unknown == 0 {
        return CapabilityStatus::Discovered;
    }
    if unknown == required.len() && mode == ClaimMode::Native {
        // Nothing at all could be inspected for a native integration: say so
        // instead of guessing either way.
        return CapabilityStatus::Unknown;
    }
    if mode == ClaimMode::Workflow {
        // The workflow itself is shipped with NEXORA; its model set is proven
        // by the engine's own node list at run time. The unknown requirement
        // stays visible on the entry (and in the configuration-dependent
        // flag) instead of demoting the whole claim to "needs setup".
        return CapabilityStatus::Discovered;
    }
    CapabilityStatus::ConfigurationDependent
}

fn evidence_for(status: CapabilityStatus, mode: ClaimMode) -> EvidenceSource {
    match status {
        CapabilityStatus::Verified => EvidenceSource::SuccessfulJob,
        CapabilityStatus::Unsupported => EvidenceSource::IntegrationImplementation,
        CapabilityStatus::Unknown => EvidenceSource::None,
        _ => match mode {
            ClaimMode::Native => EvidenceSource::IntegrationImplementation,
            ClaimMode::Workflow => EvidenceSource::WorkflowDefinition,
            ClaimMode::Unsupported => EvidenceSource::IntegrationImplementation,
        },
    }
}

fn evaluate_claim(
    view: &ProviderView,
    claim: &Claim,
    context: &CapabilityContext,
) -> CapabilityEntry {
    let checks: Vec<RequirementCheck> = claim
        .requirements
        .iter()
        .map(|(requirement, required)| requirement_check(*requirement, *required, view, context))
        .collect();
    let tested = context.tested_evidence(&view.manifest.provider_id);
    let status = derive_status(claim.mode, claim.primary, tested, &checks);
    let detail = match status {
        CapabilityStatus::Verified => match tested {
            Some(evidence) => format!("{} Verified by {evidence}.", claim.detail),
            None => claim.detail.to_string(),
        },
        CapabilityStatus::Unavailable | CapabilityStatus::ConfigurationDependent => {
            let reason = checks
                .iter()
                .filter(|check| check.required && check.satisfied != Some(true))
                .map(|check| check.detail.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            if reason.is_empty() {
                claim.detail.to_string()
            } else {
                format!("{} {}", claim.detail, capitalize(&reason))
            }
        }
        _ => claim.detail.to_string(),
    };
    CapabilityEntry {
        capability: claim.capability,
        status,
        evidence: evidence_for(status, claim.mode),
        detail,
        configuration_dependent: claim.mode == ClaimMode::Workflow
            || checks.iter().any(|check| !check.required),
        requirements: checks,
    }
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn provider_capabilities(view: &ProviderView, context: &CapabilityContext) -> ProviderCapabilities {
    ProviderCapabilities {
        provider_id: view.manifest.provider_id.clone(),
        display_name: view.manifest.display_name.clone(),
        classification: view.manifest.classification,
        execution_mode: view.manifest.execution_mode,
        enabled: view.manifest.enabled,
        health: view.health.state,
        compatibility: view.fit.status,
        resource_class: view.manifest.requirements.resource_class,
        demand_start: view.demand_start,
        capabilities: claims_for(&view.manifest.provider_id)
            .iter()
            .map(|claim| evaluate_claim(view, claim, context))
            .collect(),
    }
}

/// Build the registry from the live provider views.
///
/// Mock providers are test doubles, not user-facing capabilities, so they are
/// excluded rather than advertised. Ordering follows the input, which the
/// command layer takes from the registry's `BTreeMap` (provider id), so the
/// result is deterministic.
pub fn build(views: &[ProviderView], context: &CapabilityContext) -> CapabilityRegistryView {
    let mut providers: Vec<ProviderCapabilities> = views
        .iter()
        .filter(|view| view.manifest.nature == ProviderNature::Real)
        .map(|view| provider_capabilities(view, context))
        .collect();
    // Local engines first (they are what this machine runs), then cloud
    // providers; provider id keeps the order deterministic inside each group.
    providers.sort_by(|left, right| {
        (
            classification_rank(left.classification),
            left.provider_id.clone(),
        )
            .cmp(&(
                classification_rank(right.classification),
                right.provider_id.clone(),
            ))
    });
    CapabilityRegistryView {
        schema_version: CAPABILITY_REGISTRY_SCHEMA_VERSION,
        providers,
    }
}

fn classification_rank(classification: Classification) -> u8 {
    match classification {
        Classification::Local => 0,
        Classification::Remote => 1,
    }
}

#[cfg(test)]
pub fn capabilities_for<'a>(
    registry: &'a CapabilityRegistryView,
    provider_id: &str,
) -> Option<&'a ProviderCapabilities> {
    registry
        .providers
        .iter()
        .find(|provider| provider.provider_id == provider_id)
}

/// Every registered provider's view of `capability`, with the reasons a
/// provider is not usable right now. Providers that do not register the
/// capability at all are omitted — the answer is "nobody implements this",
/// which the caller can tell from an empty list.
pub fn eligibility_for(
    registry: &CapabilityRegistryView,
    capability: Capability,
) -> Vec<CapabilityEligibility> {
    let mut rows: Vec<CapabilityEligibility> = registry
        .providers
        .iter()
        .filter_map(|provider| {
            let entry = provider
                .capabilities
                .iter()
                .find(|entry| entry.capability == capability)?;
            Some(evaluate_eligibility(provider, entry))
        })
        .collect();
    rows.sort_by_key(|row| (row.state, row.provider_id.clone()));
    rows
}

fn evaluate_eligibility(
    provider: &ProviderCapabilities,
    entry: &CapabilityEntry,
) -> CapabilityEligibility {
    let mut blockers: Vec<EligibilityBlocker> = Vec::new();
    if !provider.enabled {
        blockers.push(EligibilityBlocker {
            kind: EligibilityBlockerKind::Disabled,
            detail: "the provider is switched off in its configuration".to_string(),
        });
    }
    match entry.status {
        CapabilityStatus::Unsupported => blockers.push(EligibilityBlocker {
            kind: EligibilityBlockerKind::Unsupported,
            detail: entry.detail.clone(),
        }),
        CapabilityStatus::Unavailable => blockers.push(EligibilityBlocker {
            kind: EligibilityBlockerKind::Unavailable,
            detail: entry.detail.clone(),
        }),
        CapabilityStatus::ConfigurationDependent | CapabilityStatus::Unknown => {
            blockers.push(EligibilityBlocker {
                kind: EligibilityBlockerKind::Unverified,
                detail: entry.detail.clone(),
            })
        }
        CapabilityStatus::Verified | CapabilityStatus::Discovered => {}
    }
    if provider.compatibility == CompatibilityStatus::Incompatible {
        blockers.push(EligibilityBlocker {
            kind: EligibilityBlockerKind::Resource,
            detail: "this machine does not meet the provider's hardware requirements".to_string(),
        });
    }
    let runtime_ready = matches!(
        provider.health,
        HealthState::Healthy | HealthState::Degraded
    );
    if !runtime_ready {
        blockers.push(EligibilityBlocker {
            kind: EligibilityBlockerKind::RuntimeOffline,
            detail: if provider.demand_start {
                "the engine is idle; the next job that needs it starts it on demand".to_string()
            } else if provider.classification == Classification::Remote {
                "the cloud provider is not configured or not answering".to_string()
            } else {
                "the engine is not running".to_string()
            },
        });
    }
    // Being offline is only a "when idle" condition when a job can start the
    // engine. A stopped service nobody may start is a hard blocker.
    let state = if blockers
        .iter()
        .any(|blocker| blocker.kind != EligibilityBlockerKind::RuntimeOffline)
    {
        EligibilityState::Blocked
    } else if blockers.is_empty() {
        EligibilityState::Eligible
    } else if provider.demand_start {
        EligibilityState::EligibleWhenIdle
    } else {
        EligibilityState::Blocked
    };
    CapabilityEligibility {
        provider_id: provider.provider_id.clone(),
        display_name: provider.display_name.clone(),
        capability: entry.capability,
        capability_status: entry.status,
        state,
        blockers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{
        Availability, Compatibility, HardwareRequirements, LicenseMetadata, LicenseStatus,
        PROVIDER_MANIFEST_SCHEMA_VERSION, ProviderHealth, ProviderManifest,
    };
    use chrono::Utc;

    fn requirements(class: ResourceClass) -> HardwareRequirements {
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
            resource_class: class,
        }
    }

    fn manifest(provider_id: &str, capabilities: Vec<Capability>) -> ProviderManifest {
        ProviderManifest {
            schema_version: PROVIDER_MANIFEST_SCHEMA_VERSION,
            provider_id: provider_id.into(),
            display_name: provider_id.into(),
            version: "1.0.0".into(),
            provider_type: crate::providers::ProviderType::Utility,
            execution_mode: ExecutionMode::LocalHttp,
            nature: ProviderNature::Real,
            classification: Classification::Local,
            enabled: true,
            capabilities,
            health_check: crate::providers::HealthCheckType::LocalHttp,
            requirements: requirements(ResourceClass::Standard),
            license: LicenseMetadata {
                status: LicenseStatus::Unknown,
                name: None,
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            permissions: Vec::new(),
        }
    }

    fn view(
        provider_id: &str,
        capabilities: Vec<Capability>,
        health: HealthState,
        demand_start: bool,
    ) -> ProviderView {
        ProviderView {
            manifest: manifest(provider_id, capabilities),
            health: ProviderHealth {
                provider_id: provider_id.into(),
                state: health,
                checked_at: Utc::now(),
                detail: None,
            },
            license: LicenseMetadata {
                status: LicenseStatus::Unknown,
                name: None,
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            fit: Compatibility {
                status: CompatibilityStatus::Compatible,
                reason_codes: Vec::new(),
            },
            availability: Some(Availability {
                stage: crate::providers::AvailabilityStage::Configured,
                detail: None,
                checked_at_ms: 0,
                configuration_fingerprint: None,
            }),
            demand_start,
        }
    }

    fn context() -> CapabilityContext {
        let mut installed = BTreeSet::new();
        installed.insert("automatic1111".to_string());
        installed.insert("hunyuan3d".to_string());
        installed.insert("comfyui".to_string());
        CapabilityContext {
            installed_engines: installed,
            blender_executable: Some(true),
            mesh_script_present: true,
            hunyuan_texture_addon: false,
            checkpoint_pinned: true,
            backup_endpoint_configured: false,
            credentials: BTreeMap::new(),
            tested: BTreeMap::new(),
        }
    }

    fn entry<'a>(
        registry: &'a CapabilityRegistryView,
        provider: &str,
        capability: Capability,
    ) -> &'a CapabilityEntry {
        capabilities_for(registry, provider)
            .unwrap()
            .capabilities
            .iter()
            .find(|entry| entry.capability == capability)
            .unwrap()
    }

    #[test]
    fn contract_uses_stable_snake_case_ids() {
        assert_eq!(
            serde_json::to_string(&CapabilityStatus::ConfigurationDependent).unwrap(),
            "\"configuration_dependent\""
        );
        assert_eq!(
            serde_json::to_string(&CapabilityStatus::Verified).unwrap(),
            "\"verified\""
        );
        assert_eq!(
            serde_json::to_string(&CapabilityRequirement::EngineInstalled).unwrap(),
            "\"engine_installed\""
        );
        assert_eq!(
            serde_json::to_string(&EvidenceSource::SuccessfulJob).unwrap(),
            "\"successful_job\""
        );
        assert_eq!(
            serde_json::to_string(&EligibilityState::EligibleWhenIdle).unwrap(),
            "\"eligible_when_idle\""
        );
        assert_eq!(
            serde_json::to_string(&EligibilityBlockerKind::RuntimeOffline).unwrap(),
            "\"runtime_offline\""
        );
    }

    #[test]
    fn manifest_capability_lists_are_not_trusted_when_readiness_is_all_we_have() {
        // A realistic manifest with four capabilities. Nothing in the registry
        // may turn "health is healthy" into "verified".
        let registry = build(
            &[view(
                "local.hunyuan",
                vec![Capability::HunyuanTextTo3d],
                HealthState::Healthy,
                false,
            )],
            &CapabilityContext {
                hunyuan_texture_addon: false,
                ..context()
            },
        );
        let text = entry(&registry, "local.hunyuan", Capability::HunyuanTextTo3d);
        assert_eq!(text.status, CapabilityStatus::Discovered);
        assert_eq!(text.evidence, EvidenceSource::IntegrationImplementation);
    }

    #[test]
    fn successful_job_verifies_only_the_primary_capability() {
        let mut ctx = context();
        ctx.tested.insert(
            "local.hunyuan".to_string(),
            "model3d generation completed".to_string(),
        );
        let registry = build(
            &[view(
                "local.hunyuan",
                vec![Capability::HunyuanTextTo3d, Capability::HunyuanImageTo3d],
                HealthState::Healthy,
                false,
            )],
            &ctx,
        );
        // Hunyuan3D's two modes are separate code paths, so one finished job
        // never proves both; no capability is primary for it.
        assert_eq!(
            entry(&registry, "local.hunyuan", Capability::HunyuanTextTo3d).status,
            CapabilityStatus::Discovered
        );
        assert_eq!(
            entry(&registry, "local.hunyuan", Capability::HunyuanImageTo3d).status,
            CapabilityStatus::Discovered
        );
    }

    #[test]
    fn job_evidence_verifies_a1111_text_to_image() {
        let mut ctx = context();
        ctx.tested.insert(
            "local.a1111".to_string(),
            "image generation completed".to_string(),
        );
        let registry = build(
            &[view(
                "local.a1111",
                vec![Capability::TextToImage],
                HealthState::Healthy,
                false,
            )],
            &ctx,
        );
        let text = entry(&registry, "local.a1111", Capability::TextToImage);
        assert_eq!(text.status, CapabilityStatus::Verified);
        assert_eq!(text.evidence, EvidenceSource::SuccessfulJob);
        assert!(text.detail.contains("image generation completed"));
    }

    #[test]
    fn missing_engine_makes_a_capability_unavailable_not_unknown() {
        let mut ctx = context();
        ctx.installed_engines.remove("automatic1111");
        let registry = build(
            &[view(
                "local.a1111",
                vec![Capability::TextToImage],
                HealthState::Unavailable,
                false,
            )],
            &ctx,
        );
        let text = entry(&registry, "local.a1111", Capability::TextToImage);
        assert_eq!(text.status, CapabilityStatus::Unavailable);
        assert!(text.detail.contains("was not found"));
    }

    #[test]
    fn unsupported_capabilities_never_become_eligible() {
        let registry = build(
            &[view(
                "local.a1111",
                vec![Capability::TextToImage, Capability::Inpainting],
                HealthState::Healthy,
                false,
            )],
            &context(),
        );
        let rows = eligibility_for(&registry, Capability::Inpainting);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, EligibilityState::Blocked);
        assert_eq!(rows[0].capability_status, CapabilityStatus::Unsupported);
        assert!(
            rows[0]
                .blockers
                .iter()
                .any(|blocker| blocker.kind == EligibilityBlockerKind::Unsupported)
        );
    }

    #[test]
    fn verified_capability_on_a_ready_engine_is_eligible() {
        let mut ctx = context();
        ctx.tested.insert(
            "local.blender".to_string(),
            "mesh processing completed".to_string(),
        );
        let registry = build(
            &[view(
                "local.blender",
                vec![Capability::MeshProcessing],
                HealthState::Healthy,
                false,
            )],
            &ctx,
        );
        let rows = eligibility_for(&registry, Capability::MeshProcessing);
        assert_eq!(rows[0].state, EligibilityState::Eligible);
        assert_eq!(rows[0].capability_status, CapabilityStatus::Verified);
        assert!(rows[0].blockers.is_empty());
    }

    #[test]
    fn idle_demand_start_engine_is_eligible_when_idle_not_eligible() {
        let registry = build(
            &[view(
                "local.a1111",
                vec![Capability::TextToImage],
                HealthState::Unavailable,
                true,
            )],
            &context(),
        );
        let rows = eligibility_for(&registry, Capability::TextToImage);
        assert_eq!(rows[0].state, EligibilityState::EligibleWhenIdle);
        assert_eq!(
            rows[0].blockers[0].kind,
            EligibilityBlockerKind::RuntimeOffline
        );
        assert!(rows[0].blockers[0].detail.contains("starts it on demand"));
    }

    #[test]
    fn offline_engine_without_demand_start_is_blocked_but_keeps_capability_knowledge() {
        let registry = build(
            &[view(
                "local.a1111",
                vec![Capability::TextToImage],
                HealthState::Unavailable,
                false,
            )],
            &context(),
        );
        let rows = eligibility_for(&registry, Capability::TextToImage);
        assert_eq!(rows[0].state, EligibilityState::Blocked);
        // The capability itself is still known: offline never erases support.
        assert_eq!(rows[0].capability_status, CapabilityStatus::Discovered);
    }

    #[test]
    fn disabled_provider_is_blocked_even_when_everything_else_is_ready() {
        let mut view = view(
            "local.a1111",
            vec![Capability::TextToImage],
            HealthState::Healthy,
            false,
        );
        view.manifest.enabled = false;
        let registry = build(&[view], &context());
        let rows = eligibility_for(&registry, Capability::TextToImage);
        assert_eq!(rows[0].state, EligibilityState::Blocked);
        assert!(
            rows[0]
                .blockers
                .iter()
                .any(|blocker| blocker.kind == EligibilityBlockerKind::Disabled)
        );
    }

    #[test]
    fn resource_incompatibility_blocks_eligibility() {
        let mut view = view(
            "local.hunyuan",
            vec![Capability::HunyuanTextTo3d],
            HealthState::Healthy,
            false,
        );
        view.fit.status = CompatibilityStatus::Incompatible;
        let registry = build(&[view], &context());
        let rows = eligibility_for(&registry, Capability::HunyuanTextTo3d);
        assert_eq!(rows[0].state, EligibilityState::Blocked);
        assert!(
            rows[0]
                .blockers
                .iter()
                .any(|blocker| blocker.kind == EligibilityBlockerKind::Resource)
        );
    }

    #[test]
    fn comfyui_video_is_workflow_dependent_and_needs_models() {
        let registry = build(
            &[view(
                "local.comfyui",
                vec![Capability::TextToVideo],
                HealthState::Misconfigured,
                false,
            )],
            &context(),
        );
        let video = entry(&registry, "local.comfyui", Capability::TextToVideo);
        assert_eq!(video.status, CapabilityStatus::Unavailable);
        assert!(video.configuration_dependent);
        assert_eq!(video.evidence, EvidenceSource::WorkflowDefinition);
        assert!(video.detail.contains("Wan model set"));
        // An idle ComfyUI cannot confirm the model set yet.
        let idle = build(
            &[view(
                "local.comfyui",
                vec![Capability::TextToVideo],
                HealthState::Unavailable,
                true,
            )],
            &context(),
        );
        assert_eq!(
            entry(&idle, "local.comfyui", Capability::TextToVideo).status,
            CapabilityStatus::Discovered
        );
    }

    #[test]
    fn workflow_provider_does_not_claim_generic_image_generation() {
        let registry = build(
            &[view(
                "local.comfyui",
                vec![Capability::TextToImage],
                HealthState::Healthy,
                false,
            )],
            &context(),
        );
        assert_eq!(
            entry(&registry, "local.comfyui", Capability::TextToImage).status,
            CapabilityStatus::Unsupported
        );
    }

    #[test]
    fn hunyuan_texture_generation_follows_the_addon_flag() {
        let off = build(
            &[view(
                "local.hunyuan",
                vec![Capability::HunyuanTextTo3d],
                HealthState::Healthy,
                false,
            )],
            &context(),
        );
        assert_eq!(
            entry(&off, "local.hunyuan", Capability::TextureGeneration).status,
            CapabilityStatus::Unavailable
        );
        let on = build(
            &[view(
                "local.hunyuan",
                vec![Capability::HunyuanTextTo3d],
                HealthState::Healthy,
                false,
            )],
            &CapabilityContext {
                hunyuan_texture_addon: true,
                ..context()
            },
        );
        assert_eq!(
            entry(&on, "local.hunyuan", Capability::TextureGeneration).status,
            CapabilityStatus::Discovered
        );
    }

    #[test]
    fn blender_without_a_known_executable_is_configuration_dependent() {
        let registry = build(
            &[view(
                "local.blender",
                vec![Capability::MeshProcessing],
                HealthState::Healthy,
                false,
            )],
            &CapabilityContext {
                blender_executable: None,
                ..context()
            },
        );
        let mesh = entry(&registry, "local.blender", Capability::MeshProcessing);
        assert_eq!(mesh.status, CapabilityStatus::ConfigurationDependent);
        assert!(mesh.detail.contains("Blender executable"));
    }

    #[test]
    fn blender_with_a_missing_script_is_unavailable() {
        let registry = build(
            &[view(
                "local.blender",
                vec![Capability::MeshProcessing],
                HealthState::Healthy,
                false,
            )],
            &CapabilityContext {
                mesh_script_present: false,
                ..context()
            },
        );
        assert_eq!(
            entry(&registry, "local.blender", Capability::MeshProcessing).status,
            CapabilityStatus::Unavailable
        );
    }

    #[test]
    fn cloud_credential_state_drives_prompt_generation() {
        let id = "cloud.openai.chat";
        let mut ctx = context();
        ctx.credentials.insert(id.to_string(), false);
        let registry = build(
            &[view(
                id,
                vec![Capability::PromptGeneration],
                HealthState::Unavailable,
                false,
            )],
            &ctx,
        );
        assert_eq!(
            entry(&registry, id, Capability::PromptGeneration).status,
            CapabilityStatus::Unavailable
        );
        ctx.credentials.insert(id.to_string(), true);
        let registry = build(
            &[view(
                id,
                vec![Capability::PromptGeneration],
                HealthState::Healthy,
                false,
            )],
            &ctx,
        );
        assert_eq!(
            entry(&registry, id, Capability::PromptGeneration).status,
            CapabilityStatus::Discovered
        );
    }

    #[test]
    fn status_derivation_keeps_unknown_distinct_from_missing() {
        let unknown = RequirementCheck {
            requirement: CapabilityRequirement::EngineInstalled,
            satisfied: None,
            required: true,
            detail: String::new(),
        };
        assert_eq!(
            derive_status(
                ClaimMode::Native,
                true,
                None,
                std::slice::from_ref(&unknown)
            ),
            CapabilityStatus::Unknown
        );
        assert_eq!(
            derive_status(
                ClaimMode::Native,
                true,
                Some("job completed"),
                std::slice::from_ref(&unknown)
            ),
            CapabilityStatus::Unknown,
            "a finished job cannot verify a capability whose engine is unknown"
        );
        let missing = RequirementCheck {
            satisfied: Some(false),
            ..unknown.clone()
        };
        assert_eq!(
            derive_status(ClaimMode::Native, true, Some("job completed"), &[missing]),
            CapabilityStatus::Unavailable
        );
    }

    #[test]
    fn registry_excludes_mock_providers() {
        let mut mock = view(
            "mock.image.basic",
            vec![Capability::TextToImage],
            HealthState::Healthy,
            false,
        );
        mock.manifest.nature = ProviderNature::Mock;
        let registry = build(&[mock], &context());
        assert!(registry.providers.is_empty());
    }

    #[test]
    fn registry_lists_local_engines_before_cloud_providers() {
        let mut cloud = view(
            "cloud.gemini.chat",
            vec![Capability::PromptGeneration],
            HealthState::Unknown,
            false,
        );
        cloud.manifest.classification = Classification::Remote;
        cloud.manifest.execution_mode = ExecutionMode::RemoteApi;
        let registry = build(
            &[
                cloud,
                view(
                    "local.blender",
                    vec![Capability::MeshProcessing],
                    HealthState::Healthy,
                    false,
                ),
            ],
            &context(),
        );
        assert_eq!(registry.providers[0].provider_id, "local.blender");
        assert_eq!(registry.providers[1].provider_id, "cloud.gemini.chat");
    }

    #[test]
    fn registry_is_deterministic_and_serializable() {
        let views = vec![
            view(
                "local.a1111",
                vec![Capability::TextToImage],
                HealthState::Healthy,
                false,
            ),
            view(
                "local.blender",
                vec![Capability::MeshProcessing],
                HealthState::Healthy,
                false,
            ),
        ];
        let first = build(&views, &context());
        let second = build(&views, &context());
        assert_eq!(first, second);
        let json = serde_json::to_value(&first).unwrap();
        assert_eq!(json["schemaVersion"], 1);
        assert_eq!(json["providers"][0]["providerId"], "local.a1111");
        assert_eq!(
            json["providers"][0]["capabilities"][0]["status"],
            "discovered"
        );
        assert_eq!(
            json["providers"][0]["capabilities"][0]["requirements"][0]["requirement"],
            "engine_installed"
        );
    }

    #[test]
    fn eligibility_order_is_stable() {
        let mut ctx = context();
        ctx.credentials.insert("cloud.gemini".to_string(), true);
        let registry = build(
            &[
                view(
                    "local.a1111",
                    vec![Capability::TextToImage],
                    HealthState::Healthy,
                    false,
                ),
                view(
                    "cloud.gemini",
                    vec![Capability::TextToImage],
                    HealthState::Healthy,
                    false,
                ),
            ],
            &ctx,
        );
        let rows = eligibility_for(&registry, Capability::TextToImage);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].state, EligibilityState::Eligible);
        assert_eq!(rows[1].state, EligibilityState::Eligible);
        assert!(rows[0].provider_id < rows[1].provider_id);
    }

    #[test]
    fn unregistered_capability_yields_no_rows() {
        let registry = build(
            &[view(
                "local.a1111",
                vec![Capability::TextToImage],
                HealthState::Healthy,
                false,
            )],
            &context(),
        );
        assert!(eligibility_for(&registry, Capability::MeshProcessing).is_empty());
    }
}
