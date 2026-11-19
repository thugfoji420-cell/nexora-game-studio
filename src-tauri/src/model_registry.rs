//! Phase 2A.10 — model discovery & compatibility registry.
//!
//! NEXORA already talks to several model sources (A1111's `/sdapi/v1/sd-models`,
//! ComfyUI's `/object_info`, the persisted chat catalog, curated LLM lists,
//! Blender/Hunyuan integration facts). What it never had was one typed answer
//! to: *which models exist, where, how do we know, and what can each one do?*
//!
//! This module is that answer. It is deliberately a pure builder over gathered
//! facts ([`ModelFacts`]) so discovery I/O stays at the command layer and every
//! truth rule is unit-testable without a network:
//!
//! * identity is provider-scoped — the same filename on two providers is two
//!   models, never one merged record;
//! * "exists", "installed", "configured", "discovered", "available" and
//!   "supports this task" are separate fields, several of them tri-state;
//! * compatibility carries [`CompatibilityEvidence`], and nothing on this path
//!   ever upgrades evidence — a live listing does not become "verified
//!   execution", and a provider being ready does not make a model compatible;
//! * resource figures are only ever copied from a provider that reported them,
//!   otherwise they stay `None` with [`ResourceConfidence::Unknown`].
//!
//! Nothing here performs inference, loads a model, downloads anything or
//! changes provider settings. Discovery is bounded and cached in memory (see
//! [`ModelRegistryCache`]); no new persistent storage or migration is involved.

use crate::providers::Capability;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MODEL_REGISTRY_SCHEMA_VERSION: u32 = 1;
/// A discovery result is reused for this long before a manual scan is needed.
pub const CACHE_TTL_MS: u64 = 120_000;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    /// Image-generation checkpoint (A1111).
    Checkpoint,
    /// Video workflow model file (ComfyUI loaders).
    VideoModel,
    /// 3D generation model/pipeline (Hunyuan3D).
    ThreeDModel,
    /// Mesh processing tool (Blender integration).
    MeshTool,
    /// Chat / prompt model (LLM providers).
    ChatModel,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPlatform {
    Local,
    Cloud,
}

/// How strongly a model/task claim is supported. Ordered from strongest to
/// weakest; nothing in the registry moves a claim up this ladder on its own.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityEvidence {
    /// This exact model finished this task in recorded history.
    Verified,
    /// The provider's own API listed the model (it exists and is servable).
    ProviderVerified,
    /// NEXORA's configuration proves the integration is wired for it
    /// (executable + script present, engine installed, addon enabled).
    ConfigurationVerified,
    /// The shipped workflow pins this model for the task.
    WorkflowVerified,
    /// A discovery source listed it, but not through the provider's own
    /// model API (e.g. a cached catalog written by an earlier scan).
    Discovered,
    /// NEXORA's curated list names it; capability is inferred, not observed.
    Estimated,
    /// Installed or known to exist, but no task claim can be made.
    Unknown,
    /// NEXORA's integration cannot perform the task with this model.
    Unsupported,
}

impl CompatibilityEvidence {
    /// Can this evidence justify saying "this model can do the task"?
    pub fn supports_task(self) -> bool {
        matches!(
            self,
            CompatibilityEvidence::Verified
                | CompatibilityEvidence::ProviderVerified
                | CompatibilityEvidence::ConfigurationVerified
                | CompatibilityEvidence::WorkflowVerified
                | CompatibilityEvidence::Discovered
        )
    }

    fn rank(self) -> u8 {
        match self {
            CompatibilityEvidence::Verified => 0,
            CompatibilityEvidence::ProviderVerified => 1,
            CompatibilityEvidence::ConfigurationVerified => 2,
            CompatibilityEvidence::WorkflowVerified => 3,
            CompatibilityEvidence::Discovered => 4,
            CompatibilityEvidence::Estimated => 5,
            CompatibilityEvidence::Unknown => 6,
            CompatibilityEvidence::Unsupported => 7,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceConfidence {
    /// The provider reported the value (size, quantization, parameter count).
    Reported,
    /// Derived by NEXORA from a known rule, not measured.
    Estimated,
    /// Nothing is known; the UI must say so.
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelResourceProfile {
    /// On-disk size reported by the provider, in MiB.
    pub size_mib: Option<u64>,
    pub parameters: Option<String>,
    pub quantization: Option<String>,
    pub precision: Option<String>,
    /// Only set when the source states it; never guessed from file size.
    pub min_vram_mib: Option<u64>,
    pub recommended_vram_mib: Option<u64>,
    pub confidence: ResourceConfidence,
    /// Where the numbers came from (`ollama.api.tags` etc.), or empty.
    pub evidence: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCompatibility {
    pub capability: Capability,
    pub evidence: CompatibilityEvidence,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryState {
    /// No scan ran yet for this provider.
    NotDiscovered,
    /// A scan is running (another caller holds the single-flight guard).
    Discovering,
    /// The provider answered and the inventory is complete.
    Completed,
    /// The provider answered but the inventory is incomplete.
    Partial,
    /// The scan failed (bad response, timeout, error status).
    Failed,
    /// The provider is not reachable; nothing was scanned.
    Unavailable,
    /// Served from the in-memory cache.
    Cached,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDiscovery {
    /// Machine name of the source: `a1111.sd-models`, `comfyui.object_info`, …
    pub source: String,
    pub state: DiscoveryState,
    pub last_discovered_ms: Option<u64>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRecord {
    /// Stable registry id: `<provider-id>:<lowercased canonical id>`.
    pub id: String,
    pub provider_id: String,
    /// Provider-native identifier (checkpoint filename, loader entry, model id).
    pub canonical_id: String,
    pub display_name: String,
    pub family: Option<String>,
    pub kind: ModelKind,
    pub platform: ModelPlatform,
    /// `Some(true)` listed as installed, `Some(false)` known absent.
    pub installed: Option<bool>,
    pub configured: bool,
    /// The provider is able to list this model remotely.
    pub discoverable: bool,
    /// `Some(true)` the provider currently serves it.
    pub available: Option<bool>,
    pub compatibility: Vec<ModelCompatibility>,
    pub resource: ModelResourceProfile,
    /// Human-readable prerequisites (`ComfyUI must be running`, …).
    pub requirements: Vec<String>,
    pub discovery: ModelDiscovery,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelInventory {
    pub provider_id: String,
    pub display_name: String,
    pub platform: ModelPlatform,
    pub state: DiscoveryState,
    pub source: String,
    pub detail: Option<String>,
    pub last_discovered_ms: Option<u64>,
    /// Sanitized provider error; never contains credentials or URLs with keys.
    pub error: Option<String>,
    pub models: Vec<ModelRecord>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRegistryView {
    pub schema_version: u32,
    pub generated_at_ms: u64,
    /// True when the view was served from the in-memory cache.
    pub from_cache: bool,
    pub providers: Vec<ProviderModelInventory>,
}

// ---------------------------------------------------------------------------
// Gathered facts (no I/O in this module)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointFact {
    pub name: String,
    pub family: Option<String>,
    pub license: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct A1111Facts {
    pub online: bool,
    pub error: Option<String>,
    pub checkpoints: Vec<CheckpointFact>,
    /// Checkpoint pinned in NEXORA's image provider config, if any.
    pub configured: Option<String>,
    pub last_discovered_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComfyModelFact {
    pub node: String,
    pub field: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComfyFacts {
    pub online: bool,
    pub error: Option<String>,
    pub models: Vec<ComfyModelFact>,
    /// Model files the shipped Wan workflow pins (`UNETLoader` etc.).
    pub workflow_models: Vec<String>,
    pub last_discovered_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlenderFacts {
    pub executable_present: bool,
    pub script_present: bool,
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatFacts {
    pub provider_id: String,
    pub display_name: String,
    /// Curated model ids (static, shipped with the app).
    pub curated: Vec<String>,
    /// Ids from the persisted catalog written by an earlier live scan.
    pub discovered: Vec<String>,
    pub credential_configured: bool,
    pub catalog_updated_ms: Option<u64>,
    /// The persisted catalog lists models that are installed locally
    /// (Ollama) rather than served by a cloud endpoint.
    pub local_runtime: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ModelFacts {
    /// `None` = provider not inspected this pass (no scan requested).
    pub a1111: Option<A1111Facts>,
    pub comfyui: Option<ComfyFacts>,
    pub hunyuan_installed: bool,
    pub hunyuan_texture_addon: bool,
    pub blender: Option<BlenderFacts>,
    pub chat: Vec<ChatFacts>,
    pub now_ms: u64,
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// Trim, drop control characters, collapse whitespace and cap the length.
/// Model metadata is untrusted provider input, so this runs before anything is
/// stored, displayed or used to build an id.
pub fn clean_identifier(value: &str, max: usize) -> String {
    let cleaned: String = value
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    cleaned.chars().take(max).collect()
}

/// Stable registry id. Provider-scoped by construction: the same checkpoint
/// name on two providers yields two ids, never one merged model.
pub fn model_id(provider_id: &str, canonical_id: &str) -> String {
    let canonical = clean_identifier(canonical_id, 160).to_lowercase();
    format!("{provider_id}:{canonical}")
}

fn compatibility(
    capability: Capability,
    evidence: CompatibilityEvidence,
    detail: impl Into<String>,
) -> ModelCompatibility {
    ModelCompatibility {
        capability,
        evidence,
        detail: detail.into(),
    }
}

fn unknown_resource() -> ModelResourceProfile {
    ModelResourceProfile {
        confidence: ResourceConfidence::Unknown,
        ..Default::default()
    }
}

fn provider_state(
    facts_online: bool,
    error: Option<&String>,
    model_count: usize,
) -> (DiscoveryState, Option<String>, Option<String>) {
    match (facts_online, error) {
        (true, _) if model_count > 0 => (DiscoveryState::Completed, None, None),
        (true, _) => (
            DiscoveryState::Partial,
            Some("the provider answered but listed no models".to_string()),
            None,
        ),
        (false, Some(error)) => (
            DiscoveryState::Unavailable,
            Some("the provider is not reachable; nothing was scanned".to_string()),
            Some(clean_identifier(error, 200)),
        ),
        (false, None) => (
            DiscoveryState::Unavailable,
            Some("the provider is not reachable; nothing was scanned".to_string()),
            None,
        ),
    }
}

fn sort_models(models: &mut [ModelRecord]) {
    models.sort_by(|left, right| {
        left.display_name
            .to_lowercase()
            .cmp(&right.display_name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
}

// ---------------------------------------------------------------------------
// Provider inventories
// ---------------------------------------------------------------------------

pub fn a1111_inventory(facts: &A1111Facts, now_ms: u64) -> ProviderModelInventory {
    let mut models: Vec<ModelRecord> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for checkpoint in &facts.checkpoints {
        let name = clean_identifier(&checkpoint.name, 200);
        if name.is_empty() {
            continue;
        }
        let id = model_id("local.a1111", &name);
        if !seen.insert(id.clone()) {
            continue;
        }
        let configured = facts
            .configured
            .as_ref()
            .is_some_and(|pinned| pinned.eq_ignore_ascii_case(&name));
        models.push(ModelRecord {
            id,
            provider_id: "local.a1111".into(),
            canonical_id: name.clone(),
            display_name: name.clone(),
            family: checkpoint.family.clone(),
            kind: ModelKind::Checkpoint,
            platform: ModelPlatform::Local,
            installed: Some(true),
            configured,
            discoverable: true,
            available: Some(facts.online),
            compatibility: vec![compatibility(
                Capability::TextToImage,
                CompatibilityEvidence::ProviderVerified,
                "A1111 listed this checkpoint in its own model list (txt2img is the only NEXORA path).",
            )],
            resource: unknown_resource(),
            requirements: vec!["Automatic1111 must be running".to_string()],
            discovery: ModelDiscovery {
                source: "a1111.sd-models".into(),
                state: if facts.online {
                    DiscoveryState::Completed
                } else {
                    DiscoveryState::Unavailable
                },
                last_discovered_ms: facts
                    .last_discovered_ms
                    .or(if facts.online { Some(now_ms) } else { None }),
                detail: checkpoint
                    .license
                    .clone()
                    .filter(|license| !license.trim().is_empty()),
            },
        });
    }
    // A pinned checkpoint that the engine does not list (offline, or the model
    // was removed) is still real configuration: keep it, marked unverified.
    if let Some(configured) = facts
        .configured
        .as_ref()
        .map(|name| clean_identifier(name, 200))
        .filter(|name| !name.is_empty())
    {
        let id = model_id("local.a1111", &configured);
        if seen.insert(id.clone()) {
            models.push(ModelRecord {
                id,
                provider_id: "local.a1111".into(),
                canonical_id: configured.clone(),
                display_name: configured,
                family: None,
                kind: ModelKind::Checkpoint,
                platform: ModelPlatform::Local,
                installed: None,
                configured: true,
                discoverable: true,
                available: None,
                compatibility: vec![compatibility(
                    Capability::TextToImage,
                    CompatibilityEvidence::Estimated,
                    "Pinned in NEXORA's configuration; A1111 has not confirmed it.",
                )],
                resource: unknown_resource(),
                requirements: vec![
                    "Automatic1111 must be running".to_string(),
                    "A1111 must list this checkpoint".to_string(),
                ],
                discovery: ModelDiscovery {
                    source: "nexora.config".into(),
                    state: DiscoveryState::Partial,
                    last_discovered_ms: facts.last_discovered_ms.or(if facts.online {
                        Some(now_ms)
                    } else {
                        None
                    }),
                    detail: Some("pinned checkpoint is not in the engine's list".to_string()),
                },
            });
        }
    }
    sort_models(&mut models);
    let count = models.len();
    let (state, detail, error) = provider_state(facts.online, facts.error.as_ref(), count);
    ProviderModelInventory {
        provider_id: "local.a1111".into(),
        display_name: "Automatic1111".into(),
        platform: ModelPlatform::Local,
        state,
        source: "a1111.sd-models".into(),
        detail,
        last_discovered_ms: facts.last_discovered_ms.or(if facts.online {
            Some(now_ms)
        } else {
            None
        }),
        error,
        models,
    }
}

pub fn comfyui_inventory(facts: &ComfyFacts, now_ms: u64) -> ProviderModelInventory {
    let required: BTreeSet<&str> = facts.workflow_models.iter().map(String::as_str).collect();
    let mut models: Vec<ModelRecord> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for file in &facts.models {
        let name = clean_identifier(&file.name, 200);
        if name.is_empty() {
            continue;
        }
        let id = model_id("local.comfyui", &name);
        if !seen.insert(id.clone()) {
            continue;
        }
        let pinned = required.contains(name.as_str());
        let compatibility = if pinned {
            vec![
                compatibility(
                    Capability::TextToVideo,
                    CompatibilityEvidence::WorkflowVerified,
                    "The shipped Wan text-to-video workflow loads this file.",
                ),
                compatibility(
                    Capability::ImageToVideo,
                    CompatibilityEvidence::WorkflowVerified,
                    "The shipped Wan image-to-video run loads this file.",
                ),
            ]
        } else {
            vec![compatibility(
                Capability::TextToVideo,
                CompatibilityEvidence::Unknown,
                "Installed in ComfyUI, but the shipped NEXORA workflow does not reference it.",
            )]
        };
        models.push(ModelRecord {
            id,
            provider_id: "local.comfyui".into(),
            canonical_id: name.clone(),
            display_name: name.clone(),
            family: if name.to_lowercase().contains("wan") {
                Some("wan".into())
            } else {
                None
            },
            kind: ModelKind::VideoModel,
            platform: ModelPlatform::Local,
            installed: Some(true),
            configured: pinned,
            discoverable: true,
            available: Some(facts.online),
            compatibility,
            resource: unknown_resource(),
            requirements: vec![format!("ComfyUI {} must be running", file.node)],
            discovery: ModelDiscovery {
                source: "comfyui.object_info".into(),
                state: if facts.online {
                    DiscoveryState::Completed
                } else {
                    DiscoveryState::Unavailable
                },
                last_discovered_ms: facts.last_discovered_ms.or(if facts.online {
                    Some(now_ms)
                } else {
                    None
                }),
                detail: Some(format!("{} / {}", file.node, file.field)),
            },
        });
    }
    // The workflow's required files may be missing: record them as absent so
    // the gap is visible instead of silently absent from the list.
    for name in &facts.workflow_models {
        let id = model_id("local.comfyui", name);
        if seen.contains(&id) {
            continue;
        }
        let cleaned = clean_identifier(name, 200);
        models.push(ModelRecord {
            id,
            provider_id: "local.comfyui".into(),
            canonical_id: cleaned.clone(),
            display_name: cleaned,
            family: Some("wan".into()),
            kind: ModelKind::VideoModel,
            platform: ModelPlatform::Local,
            installed: Some(false),
            configured: true,
            discoverable: true,
            available: None,
            compatibility: vec![compatibility(
                Capability::TextToVideo,
                CompatibilityEvidence::WorkflowVerified,
                "The shipped Wan workflow requires this file; ComfyUI does not list it.",
            )],
            resource: unknown_resource(),
            requirements: vec![
                format!("Install {name} in ComfyUI's model folder"),
                "ComfyUI must report it in /object_info".to_string(),
            ],
            discovery: ModelDiscovery {
                source: "nexora.workflow".into(),
                state: DiscoveryState::Partial,
                last_discovered_ms: facts.last_discovered_ms.or(if facts.online {
                    Some(now_ms)
                } else {
                    None
                }),
                detail: Some("required by the shipped workflow, not installed".to_string()),
            },
        });
    }
    sort_models(&mut models);
    let count = models.len();
    let (state, detail, error) = provider_state(facts.online, facts.error.as_ref(), count);
    ProviderModelInventory {
        provider_id: "local.comfyui".into(),
        display_name: "ComfyUI".into(),
        platform: ModelPlatform::Local,
        state,
        source: "comfyui.object_info".into(),
        detail,
        last_discovered_ms: facts.last_discovered_ms.or(if facts.online {
            Some(now_ms)
        } else {
            None
        }),
        error,
        models,
    }
}

pub fn hunyuan_inventory(installed: bool, texture_addon: bool) -> ProviderModelInventory {
    let evidence = if installed {
        CompatibilityEvidence::ConfigurationVerified
    } else {
        CompatibilityEvidence::Unknown
    };
    let detail = if installed {
        "Hunyuan3D is installed; NEXORA submits its own text-to-3D and image-to-3D requests."
    } else {
        "Hunyuan3D was not found on this machine, so no model can be confirmed."
    };
    let mut claims = vec![
        compatibility(
            Capability::HunyuanTextTo3d,
            evidence,
            "NEXORA's Hunyuan3D client implements text-to-3D requests.",
        ),
        compatibility(
            Capability::HunyuanImageTo3d,
            evidence,
            "NEXORA's Hunyuan3D client implements image-to-3D requests.",
        ),
    ];
    claims.push(compatibility(
        Capability::TextureGeneration,
        if installed && texture_addon {
            CompatibilityEvidence::ConfigurationVerified
        } else {
            CompatibilityEvidence::Unsupported
        },
        if texture_addon {
            "The --enable_tex addon is on for engine starts."
        } else {
            "Textured output needs the --enable_tex start flag, which is off."
        },
    ));
    let model = ModelRecord {
        id: model_id("local.hunyuan", "hunyuan3d-pipeline"),
        provider_id: "local.hunyuan".into(),
        canonical_id: "hunyuan3d-pipeline".into(),
        display_name: "Hunyuan3D pipeline".into(),
        family: Some("hunyuan3d".into()),
        kind: ModelKind::ThreeDModel,
        platform: ModelPlatform::Local,
        installed: if installed { Some(true) } else { Some(false) },
        configured: installed,
        discoverable: false,
        available: None,
        compatibility: claims,
        resource: unknown_resource(),
        requirements: vec![
            "Hunyuan3D engine installed".to_string(),
            "The engine starts on demand with the first job".to_string(),
        ],
        discovery: ModelDiscovery {
            source: "nexora.integration".into(),
            state: if installed {
                DiscoveryState::NotDiscovered
            } else {
                DiscoveryState::Unavailable
            },
            last_discovered_ms: None,
            detail: Some(detail.to_string()),
        },
    };
    ProviderModelInventory {
        provider_id: "local.hunyuan".into(),
        display_name: "Hunyuan3D".into(),
        platform: ModelPlatform::Local,
        state: if installed {
            DiscoveryState::NotDiscovered
        } else {
            DiscoveryState::Unavailable
        },
        source: "nexora.integration".into(),
        detail: Some(detail.to_string()),
        last_discovered_ms: None,
        error: None,
        models: vec![model],
    }
}

pub fn blender_inventory(facts: &BlenderFacts) -> ProviderModelInventory {
    let ready = facts.executable_present && facts.script_present;
    let evidence = if ready {
        CompatibilityEvidence::ConfigurationVerified
    } else {
        CompatibilityEvidence::Unknown
    };
    let mut requirements = Vec::new();
    if !facts.executable_present {
        requirements.push("Configure a Blender executable".to_string());
    }
    if !facts.script_present {
        requirements.push("nexora_mesh_processor.py must ship with the app".to_string());
    }
    let display_name = facts
        .version
        .as_ref()
        .map(|version| format!("Blender {version}"))
        .unwrap_or_else(|| "Blender".to_string());
    let model = ModelRecord {
        id: model_id("local.blender", "blender-mesh-processor"),
        provider_id: "local.blender".into(),
        canonical_id: "blender-mesh-processor".into(),
        display_name,
        family: Some("blender".into()),
        kind: ModelKind::MeshTool,
        platform: ModelPlatform::Local,
        installed: Some(facts.executable_present),
        configured: ready,
        discoverable: false,
        available: None,
        compatibility: vec![compatibility(
            Capability::MeshProcessing,
            evidence,
            "NEXORA runs nexora_mesh_processor.py headless per task.",
        )],
        resource: ModelResourceProfile {
            confidence: ResourceConfidence::Unknown,
            ..Default::default()
        },
        requirements,
        discovery: ModelDiscovery {
            source: "nexora.config".into(),
            state: if ready {
                DiscoveryState::NotDiscovered
            } else {
                DiscoveryState::Partial
            },
            last_discovered_ms: None,
            detail: Some(if ready {
                "executable and mesh script resolved".to_string()
            } else {
                "integration is not fully configured".to_string()
            }),
        },
    };
    ProviderModelInventory {
        provider_id: "local.blender".into(),
        display_name: "Blender".into(),
        platform: ModelPlatform::Local,
        state: if ready {
            DiscoveryState::NotDiscovered
        } else {
            DiscoveryState::Partial
        },
        source: "nexora.config".into(),
        detail: Some(if ready {
            "configured for mesh processing".to_string()
        } else {
            "not ready: a required piece is missing".to_string()
        }),
        last_discovered_ms: None,
        error: None,
        models: vec![model],
    }
}

pub fn chat_inventory(facts: &ChatFacts, now_ms: u64) -> ProviderModelInventory {
    let mut models: Vec<ModelRecord> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let discovered_set: BTreeSet<&str> = facts.discovered.iter().map(String::as_str).collect();
    // Discovered ids first, then curated ids that were not discovered.
    for (name, from_catalog) in facts
        .discovered
        .iter()
        .map(|name| (name, true))
        .chain(facts.curated.iter().map(|name| (name, false)))
    {
        let cleaned = clean_identifier(name, 160);
        if cleaned.is_empty() {
            continue;
        }
        let id = model_id(&facts.provider_id, &cleaned);
        if !seen.insert(id.clone()) {
            continue;
        }
        let in_catalog = from_catalog && discovered_set.contains(name.as_str());
        let (evidence, detail) = if in_catalog {
            (
                CompatibilityEvidence::Discovered,
                "Listed by this provider's model list (recorded by a scan).",
            )
        } else if facts.local_runtime {
            (
                CompatibilityEvidence::Estimated,
                "Curated offline model name; it may not be installed in the local runtime.",
            )
        } else {
            (
                CompatibilityEvidence::Estimated,
                "Curated default; the provider has not listed it in a scan.",
            )
        };
        let platform = if facts.local_runtime {
            ModelPlatform::Local
        } else {
            ModelPlatform::Cloud
        };
        models.push(ModelRecord {
            id,
            provider_id: facts.provider_id.clone(),
            canonical_id: cleaned.clone(),
            display_name: cleaned,
            family: None,
            kind: ModelKind::ChatModel,
            platform,
            // "Installed" is a local-runtime fact. A cloud model is served
            // by the account, never installed on this machine.
            installed: if facts.local_runtime && in_catalog {
                Some(true)
            } else {
                None
            },
            configured: false,
            discoverable: true,
            available: if in_catalog && (facts.credential_configured || facts.local_runtime) {
                Some(true)
            } else {
                None
            },
            compatibility: vec![compatibility(
                Capability::PromptGeneration,
                evidence,
                detail,
            )],
            resource: unknown_resource(),
            requirements: if facts.local_runtime {
                vec!["The local runtime must serve this model".to_string()]
            } else {
                vec!["An API credential must be configured".to_string()]
            },
            discovery: ModelDiscovery {
                source: if in_catalog {
                    "llm.catalog".into()
                } else {
                    "llm.curated".into()
                },
                state: if in_catalog {
                    DiscoveryState::Cached
                } else {
                    DiscoveryState::NotDiscovered
                },
                last_discovered_ms: if in_catalog {
                    facts.catalog_updated_ms.or(Some(now_ms))
                } else {
                    None
                },
                detail: Some(detail.to_string()),
            },
        });
    }
    sort_models(&mut models);
    let state = if facts.discovered.is_empty() {
        DiscoveryState::NotDiscovered
    } else {
        DiscoveryState::Cached
    };
    ProviderModelInventory {
        provider_id: facts.provider_id.clone(),
        display_name: facts.display_name.clone(),
        platform: if facts.local_runtime {
            ModelPlatform::Local
        } else {
            ModelPlatform::Cloud
        },
        state,
        source: if facts.discovered.is_empty() {
            "llm.curated".into()
        } else {
            "llm.catalog".into()
        },
        detail: Some(if facts.discovered.is_empty() {
            "curated list only; run a catalog refresh for live models".to_string()
        } else {
            "from the last recorded model-list scan".to_string()
        }),
        last_discovered_ms: facts.catalog_updated_ms,
        error: None,
        models,
    }
}

/// Build the full registry view from gathered facts. Deterministic: provider
/// order is fixed (local engines first, then chat providers by id) and each
/// provider's models are sorted by display name.
pub fn build(facts: &ModelFacts) -> ModelRegistryView {
    let now = if facts.now_ms == 0 {
        now_ms()
    } else {
        facts.now_ms
    };
    let mut providers: Vec<ProviderModelInventory> = Vec::new();
    if let Some(a1111) = &facts.a1111 {
        providers.push(a1111_inventory(a1111, now));
    }
    providers.push(hunyuan_inventory(
        facts.hunyuan_installed,
        facts.hunyuan_texture_addon,
    ));
    if let Some(comfyui) = &facts.comfyui {
        providers.push(comfyui_inventory(comfyui, now));
    }
    if let Some(blender) = &facts.blender {
        providers.push(blender_inventory(blender));
    }
    let mut chat: Vec<&ChatFacts> = facts.chat.iter().collect();
    chat.sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
    for entry in chat {
        providers.push(chat_inventory(entry, now));
    }
    ModelRegistryView {
        schema_version: MODEL_REGISTRY_SCHEMA_VERSION,
        generated_at_ms: now,
        from_cache: false,
        providers,
    }
}

/// Models whose recorded compatibility supports `capability`, best evidence
/// first. This is the typed query later routing phases will build on; it does
/// not select, launch or reserve anything.
pub fn models_for_capability(
    view: &ModelRegistryView,
    capability: Capability,
) -> Vec<ModelTaskFit> {
    let mut fits: Vec<ModelTaskFit> = Vec::new();
    for provider in &view.providers {
        for model in &provider.models {
            let Some(claim) = model
                .compatibility
                .iter()
                .find(|claim| claim.capability == capability)
            else {
                continue;
            };
            if !claim.evidence.supports_task() {
                continue;
            }
            fits.push(ModelTaskFit {
                model_id: model.id.clone(),
                provider_id: model.provider_id.clone(),
                display_name: model.display_name.clone(),
                installed: model.installed,
                evidence: claim.evidence,
                detail: claim.detail.clone(),
            });
        }
    }
    fits.sort_by(|left, right| {
        (left.evidence.rank(), left.model_id.clone())
            .cmp(&(right.evidence.rank(), right.model_id.clone()))
    });
    fits
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTaskFit {
    pub model_id: String,
    pub provider_id: String,
    pub display_name: String,
    pub installed: Option<bool>,
    pub evidence: CompatibilityEvidence,
    pub detail: String,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// In-memory cache with single-flight discovery
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ModelRegistryCache {
    stored: Mutex<Option<(u64, ModelRegistryView)>>,
    discovery: Mutex<()>,
}

impl ModelRegistryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The last completed view, if any, marked as cached.
    pub fn cached(&self) -> Option<ModelRegistryView> {
        let guard = self.stored.lock().ok()?;
        guard.as_ref().map(|(_, view)| {
            let mut view = view.clone();
            view.from_cache = true;
            view
        })
    }

    pub fn is_fresh(&self, now: u64) -> bool {
        match self.stored.lock() {
            Ok(guard) => guard
                .as_ref()
                .is_some_and(|(stored_at, _)| now.saturating_sub(*stored_at) < CACHE_TTL_MS),
            Err(_) => false,
        }
    }

    pub fn store(&self, view: &ModelRegistryView) {
        if let Ok(mut guard) = self.stored.lock() {
            *guard = Some((view.generated_at_ms, view.clone()));
        }
    }

    /// Single-flight guard: `None` when another scan is already running, so a
    /// double-click or a poll cannot start two scans. A poisoned lock is
    /// treated as "not busy" rather than breaking discovery forever.
    pub fn try_begin_discovery(&self) -> Option<MutexGuard<'_, ()>> {
        match self.discovery.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(_)) => None,
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

/// A view that only says "not scanned yet" — used when the caller has no facts
/// (no scan requested) so the UI can render a truthful placeholder rather than
/// an empty list that looks like "no models exist".
pub fn not_discovered_view(now: u64) -> ModelRegistryView {
    ModelRegistryView {
        schema_version: MODEL_REGISTRY_SCHEMA_VERSION,
        generated_at_ms: now,
        from_cache: false,
        providers: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> u64 {
        1_800_000_000_000
    }

    fn facts() -> ModelFacts {
        ModelFacts {
            now_ms: now(),
            ..Default::default()
        }
    }

    fn checkpoint(name: &str) -> CheckpointFact {
        CheckpointFact {
            name: name.into(),
            family: Some("sdxl".into()),
            license: None,
        }
    }

    #[test]
    fn ids_are_provider_scoped_and_stable() {
        let a = model_id("local.a1111", "Juggernaut-XI.safetensors");
        let b = model_id("local.a1111", " juggernaut-xi.safetensors ");
        let c = model_id("local.comfyui", "Juggernaut-XI.safetensors");
        assert_eq!(a, b, "case and surrounding whitespace must not fork ids");
        assert_ne!(a, c, "the same name on another provider is another model");
        assert_eq!(a, "local.a1111:juggernaut-xi.safetensors");
    }

    #[test]
    fn identifiers_are_sanitized_and_bounded() {
        assert_eq!(clean_identifier("  a\u{0}b \n c  ", 40), "ab c");
        assert_eq!(clean_identifier(&"x".repeat(300), 160).len(), 160);
        assert_eq!(clean_identifier("   ", 10), "");
    }

    #[test]
    fn a1111_listing_is_provider_verified_text_to_image() {
        let inventory = a1111_inventory(
            &A1111Facts {
                online: true,
                checkpoints: vec![checkpoint("Juggernaut-XI.safetensors")],
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.state, DiscoveryState::Completed);
        assert_eq!(inventory.models.len(), 1);
        let model = &inventory.models[0];
        assert_eq!(model.installed, Some(true));
        assert_eq!(model.available, Some(true));
        assert_eq!(model.kind, ModelKind::Checkpoint);
        assert_eq!(model.compatibility[0].capability, Capability::TextToImage);
        assert_eq!(
            model.compatibility[0].evidence,
            CompatibilityEvidence::ProviderVerified
        );
        assert_eq!(model.resource.confidence, ResourceConfidence::Unknown);
        assert_eq!(model.resource.min_vram_mib, None);
    }

    #[test]
    fn offline_a1111_keeps_the_pinned_checkpoint_as_unverified_configuration() {
        let inventory = a1111_inventory(
            &A1111Facts {
                online: false,
                error: Some("connection refused".into()),
                configured: Some("pinned.safetensors".into()),
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.state, DiscoveryState::Unavailable);
        assert_eq!(inventory.models.len(), 1);
        let model = &inventory.models[0];
        assert!(model.configured);
        assert_eq!(model.installed, None);
        assert_eq!(model.available, None);
        assert_eq!(
            model.compatibility[0].evidence,
            CompatibilityEvidence::Estimated
        );
        assert!(inventory.error.unwrap().contains("connection refused"));
    }

    #[test]
    fn a1111_reports_partial_when_the_pinned_checkpoint_is_missing() {
        let inventory = a1111_inventory(
            &A1111Facts {
                online: true,
                checkpoints: vec![checkpoint("present.safetensors")],
                configured: Some("gone.safetensors".into()),
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.models.len(), 2);
        let gone = inventory
            .models
            .iter()
            .find(|model| model.canonical_id == "gone.safetensors")
            .unwrap();
        assert_eq!(gone.discovery.state, DiscoveryState::Partial);
        assert!(gone.requirements.iter().any(|value| value.contains("list")));
    }

    #[test]
    fn duplicates_collapse_onto_one_record() {
        let inventory = a1111_inventory(
            &A1111Facts {
                online: true,
                checkpoints: vec![
                    checkpoint("same.safetensors"),
                    checkpoint("SAME.safetensors"),
                ],
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.models.len(), 1);
    }

    #[test]
    fn comfyui_pinned_models_are_workflow_verified_and_others_unknown() {
        let inventory = comfyui_inventory(
            &ComfyFacts {
                online: true,
                models: vec![
                    ComfyModelFact {
                        node: "UNETLoader".into(),
                        field: "unet_name".into(),
                        name: "wan2.1_t2v_1.3B_fp16.safetensors".into(),
                    },
                    ComfyModelFact {
                        node: "UNETLoader".into(),
                        field: "unet_name".into(),
                        name: "some-other-unet.safetensors".into(),
                    },
                ],
                workflow_models: vec!["wan2.1_t2v_1.3B_fp16.safetensors".into()],
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.state, DiscoveryState::Completed);
        let pinned = inventory
            .models
            .iter()
            .find(|model| model.canonical_id.contains("wan2.1_t2v"))
            .unwrap();
        assert!(pinned.configured);
        assert_eq!(
            pinned.compatibility[0].evidence,
            CompatibilityEvidence::WorkflowVerified
        );
        let other = inventory
            .models
            .iter()
            .find(|model| model.canonical_id == "some-other-unet.safetensors")
            .unwrap();
        assert_eq!(
            other.compatibility[0].evidence,
            CompatibilityEvidence::Unknown
        );
        assert!(!other.compatibility[0].evidence.supports_task());
    }

    #[test]
    fn comfyui_missing_required_model_is_reported_as_absent() {
        let inventory = comfyui_inventory(
            &ComfyFacts {
                online: true,
                models: Vec::new(),
                workflow_models: vec!["wan_missing.safetensors".into()],
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.models.len(), 1);
        let missing = &inventory.models[0];
        assert_eq!(missing.installed, Some(false));
        assert!(missing.display_name.contains("wan_missing"));
        assert_eq!(inventory.state, DiscoveryState::Completed);
    }

    #[test]
    fn comfyui_offline_reports_unavailable_with_an_error() {
        let inventory = comfyui_inventory(
            &ComfyFacts {
                online: false,
                error: Some("HTTP 500".into()),
                ..Default::default()
            },
            now(),
        );
        assert_eq!(inventory.state, DiscoveryState::Unavailable);
        assert_eq!(inventory.models.len(), 0);
        assert_eq!(inventory.error.as_deref(), Some("HTTP 500"));
    }

    #[test]
    fn hunyuan_claims_are_configuration_verified_and_texture_follows_the_flag() {
        let on = hunyuan_inventory(true, true);
        let texture = on
            .models
            .iter()
            .flat_map(|model| model.compatibility.iter())
            .find(|claim| claim.capability == Capability::TextureGeneration)
            .unwrap();
        assert_eq!(
            texture.evidence,
            CompatibilityEvidence::ConfigurationVerified
        );
        let off = hunyuan_inventory(true, false);
        let texture = off
            .models
            .iter()
            .flat_map(|model| model.compatibility.iter())
            .find(|claim| claim.capability == Capability::TextureGeneration)
            .unwrap();
        assert_eq!(texture.evidence, CompatibilityEvidence::Unsupported);
        let absent = hunyuan_inventory(false, true);
        assert_eq!(absent.state, DiscoveryState::Unavailable);
        assert_eq!(absent.models[0].installed, Some(false));
    }

    #[test]
    fn blender_reports_missing_pieces_instead_of_claiming_support() {
        let ready = blender_inventory(&BlenderFacts {
            executable_present: true,
            script_present: true,
            version: Some("5.2".into()),
        });
        assert_eq!(
            ready.models[0].compatibility[0].evidence,
            CompatibilityEvidence::ConfigurationVerified
        );
        assert_eq!(ready.models[0].display_name, "Blender 5.2");
        let missing = blender_inventory(&BlenderFacts {
            executable_present: false,
            script_present: true,
            version: None,
        });
        assert_eq!(missing.models[0].installed, Some(false));
        assert!(
            missing.models[0]
                .requirements
                .iter()
                .any(|value| value.contains("executable"))
        );
        assert_eq!(
            missing.models[0].compatibility[0].evidence,
            CompatibilityEvidence::Unknown
        );
    }

    #[test]
    fn chat_models_are_discovered_only_when_a_scan_recorded_them() {
        let cached = chat_inventory(
            &ChatFacts {
                provider_id: "cloud.openai.chat".into(),
                display_name: "OpenAI".into(),
                curated: vec!["gpt-5".into()],
                discovered: vec!["gpt-5".into(), "gpt-6-astra".into()],
                credential_configured: true,
                catalog_updated_ms: Some(now()),
                local_runtime: false,
            },
            now(),
        );
        assert_eq!(cached.state, DiscoveryState::Cached);
        let astra = cached
            .models
            .iter()
            .find(|model| model.canonical_id == "gpt-6-astra")
            .unwrap();
        assert_eq!(
            astra.compatibility[0].evidence,
            CompatibilityEvidence::Discovered
        );
        assert_eq!(astra.available, Some(true));
        assert_eq!(astra.discovery.source, "llm.catalog");

        let curated_only = chat_inventory(
            &ChatFacts {
                provider_id: "cloud.anthropic.chat".into(),
                display_name: "Anthropic".into(),
                curated: vec!["claude-sonnet-4-6".into()],
                discovered: Vec::new(),
                credential_configured: true,
                catalog_updated_ms: None,
                local_runtime: false,
            },
            now(),
        );
        let model = &curated_only.models[0];
        assert_eq!(
            model.compatibility[0].evidence,
            CompatibilityEvidence::Estimated
        );
        assert_eq!(model.available, None);
        assert_eq!(model.discovery.state, DiscoveryState::NotDiscovered);
    }

    #[test]
    fn readiness_and_credentials_never_upgrade_evidence() {
        // Credential configured, provider ready — but no listing: still Estimated.
        let inventory = chat_inventory(
            &ChatFacts {
                provider_id: "cloud.gemini.chat".into(),
                display_name: "Gemini".into(),
                curated: vec!["gemini-3.8-flash".into()],
                discovered: Vec::new(),
                credential_configured: true,
                catalog_updated_ms: None,
                local_runtime: false,
            },
            now(),
        );
        assert_eq!(
            inventory.models[0].compatibility[0].evidence,
            CompatibilityEvidence::Estimated
        );
    }

    #[test]
    fn registry_orders_local_engines_first_and_is_deterministic() {
        let mut facts = facts();
        facts.a1111 = Some(A1111Facts {
            online: true,
            checkpoints: vec![checkpoint("b.safetensors"), checkpoint("a.safetensors")],
            ..Default::default()
        });
        facts.comfyui = Some(ComfyFacts::default());
        facts.blender = Some(BlenderFacts::default());
        facts.chat = vec![ChatFacts {
            provider_id: "cloud.openai.chat".into(),
            display_name: "OpenAI".into(),
            curated: vec!["gpt-5".into()],
            discovered: Vec::new(),
            credential_configured: false,
            catalog_updated_ms: None,
            local_runtime: false,
        }];
        let first = build(&facts);
        let second = build(&facts);
        assert_eq!(first, second);
        let ids: Vec<&str> = first
            .providers
            .iter()
            .map(|provider| provider.provider_id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec![
                "local.a1111",
                "local.hunyuan",
                "local.comfyui",
                "local.blender",
                "cloud.openai.chat"
            ]
        );
        let a1111 = &first.providers[0];
        assert_eq!(a1111.models[0].display_name, "a.safetensors");
        assert_eq!(a1111.models[1].display_name, "b.safetensors");
    }

    #[test]
    fn contract_serializes_camel_case_fields_and_snake_case_enums() {
        let mut facts = facts();
        facts.a1111 = Some(A1111Facts {
            online: true,
            checkpoints: vec![checkpoint("juggernaut.safetensors")],
            ..Default::default()
        });
        let json = serde_json::to_value(build(&facts)).unwrap();
        assert_eq!(json["schemaVersion"], 1);
        assert_eq!(json["providers"][0]["providerId"], "local.a1111");
        assert_eq!(json["providers"][0]["state"], "completed");
        assert_eq!(json["providers"][0]["models"][0]["kind"], "checkpoint");
        assert_eq!(
            json["providers"][0]["models"][0]["compatibility"][0]["capability"],
            "text_to_image"
        );
        assert_eq!(
            json["providers"][0]["models"][0]["compatibility"][0]["evidence"],
            "provider_verified"
        );
        assert_eq!(
            json["providers"][0]["models"][0]["resource"]["confidence"],
            "unknown"
        );
    }

    #[test]
    fn models_for_capability_filters_unknown_and_unsupported() {
        let mut facts = facts();
        facts.comfyui = Some(ComfyFacts {
            online: true,
            models: vec![ComfyModelFact {
                node: "UNETLoader".into(),
                field: "unet_name".into(),
                name: "other.safetensors".into(),
            }],
            workflow_models: Vec::new(),
            ..Default::default()
        });
        let view = build(&facts);
        assert!(models_for_capability(&view, Capability::TextToVideo).is_empty());
        assert!(models_for_capability(&view, Capability::Inpainting).is_empty());
    }

    #[test]
    fn models_for_capability_excludes_estimates_and_orders_by_evidence() {
        let mut facts = facts();
        facts.a1111 = Some(A1111Facts {
            online: true,
            checkpoints: vec![checkpoint("listed.safetensors")],
            configured: Some("pinned.safetensors".into()),
            ..Default::default()
        });
        facts.comfyui = Some(ComfyFacts {
            online: true,
            models: vec![ComfyModelFact {
                node: "UNETLoader".into(),
                field: "unet_name".into(),
                name: "wan2.1_t2v_1.3B_fp16.safetensors".into(),
            }],
            workflow_models: vec!["wan2.1_t2v_1.3B_fp16.safetensors".into()],
            ..Default::default()
        });
        let view = build(&facts);
        // A configured-only checkpoint is an estimate, so it is not offered as
        // a model that can do the task.
        let image = models_for_capability(&view, Capability::TextToImage);
        assert_eq!(image.len(), 1);
        assert_eq!(image[0].display_name, "listed.safetensors");
        assert_eq!(image[0].evidence, CompatibilityEvidence::ProviderVerified);
        // WorkflowVerified is weaker than ProviderVerified, so the Wan model
        // follows the checkpoint for a shared capability if both claimed it.
        let video = models_for_capability(&view, Capability::TextToVideo);
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].evidence, CompatibilityEvidence::WorkflowVerified);
        assert!(video.iter().all(|fit| fit.evidence.supports_task()));
    }

    #[test]
    fn cache_serves_marked_copies_and_expires() {
        let cache = ModelRegistryCache::new();
        assert!(cache.cached().is_none());
        assert!(!cache.is_fresh(now()));
        let view = build(&facts());
        cache.store(&view);
        assert!(cache.is_fresh(now() + 1));
        assert!(!cache.is_fresh(now() + CACHE_TTL_MS + 1));
        let cached = cache.cached().unwrap();
        assert!(cached.from_cache);
        assert_eq!(cached.providers, view.providers);
    }

    #[test]
    fn single_flight_guard_allows_only_one_discovery() {
        let cache = ModelRegistryCache::new();
        let first = cache.try_begin_discovery();
        assert!(first.is_some());
        assert!(cache.try_begin_discovery().is_none());
        drop(first);
        assert!(cache.try_begin_discovery().is_some());
    }

    #[test]
    fn empty_facts_produce_an_honest_empty_registry() {
        let view = build(&facts());
        // No scan requested and no configuration fact supplied: the only
        // provider that is always describable is the integration-only 3D one.
        let ids: Vec<&str> = view
            .providers
            .iter()
            .map(|provider| provider.provider_id.as_str())
            .collect();
        assert_eq!(ids, vec!["local.hunyuan"]);
        assert!(view.providers.iter().all(|provider| {
            provider
                .models
                .iter()
                .all(|model| model.resource.confidence == ResourceConfidence::Unknown)
        }));
    }

    #[test]
    fn resource_values_are_only_copied_never_invented() {
        let profile = ModelResourceProfile {
            size_mib: Some(4096),
            parameters: Some("7B".into()),
            quantization: Some("Q4_K_M".into()),
            confidence: ResourceConfidence::Reported,
            evidence: "ollama.api.tags".into(),
            ..Default::default()
        };
        assert_eq!(profile.min_vram_mib, None);
        assert_eq!(profile.recommended_vram_mib, None);
        assert!(profile.size_mib.unwrap() > 0);
    }
}
