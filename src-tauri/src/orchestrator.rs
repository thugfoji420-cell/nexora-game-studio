//! Phase 2 — canonical orchestration authority.
//!
//! Before this module NEXORA had several planners that could each name a
//! provider: `routing::recommend` (evidence scoring), `model_strategy::plan`
//! (model candidates), `creation_factory::route` (asset methods) and
//! `smart_brain::decide` (the Dashboard card). Each was reasonable; together
//! they let two surfaces disagree about what would run, and nothing persisted
//! the decision or its task graph.
//!
//! This module is the **single orchestration authority**. It does not replace
//! the producers: `routing::recommend` stays the evidence scorer,
//! `model_strategy::plan` the model-candidate producer and
//! `creation_factory::route` the asset-method producer. What changes is who
//! decides: [`bind`] is the only place those answers are combined into one
//! [`RouteBinding`], and every entry point that used to decide for itself now
//! calls [`bind`] or [`build_plan`].
//!
//! ## Responsibility boundary
//!
//! * **Orchestrator (here)** — request classification, plan shape, task
//!   dependencies, agent ownership, provider binding, retry policy, bypass
//!   policy, refusal. The only authority allowed to name what runs.
//! * **Task planner** — [`build_plan`]: a pure function from a goal and a
//!   binding to an ordered task graph.
//! * **Provider/model selector** — `creation_factory::route` and
//!   `model_strategy::plan` produce candidates; the orchestrator picks between
//!   them per capability and records the basis (`factory_method`/`model_plan`).
//! * **Specialized agents** — logical owners recorded per task
//!   ([`AgentRole`]); they hand work over through the task graph, not by
//!   claiming another role's output.
//! * **Generation/processing services** — execute one job each. They never
//!   route.
//! * **Durable job system** — owns execution state. A task stores the job id
//!   and mirrors only the state it can observe; it never fabricates progress.
//!
//! ## Truthfulness
//!
//! A plan is persisted when it is *planned*. Submission sets a task `Queued`
//! with the real job id; nothing is `Completed` until the job record says so
//! and the caller records the evidence. `run` returning a job id is not
//! success.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::creation_factory::{self, FactoryRoute};
use crate::model_strategy::{self, Choice};
use crate::project::ProjectState;
use crate::provider_readiness::{ProviderReadiness, SelectionGate};

pub const ORCHESTRATION_SCHEMA_VERSION: u32 = 1;

/// Written into every persisted plan. A reader can tell which component chose
/// the provider without inferring it from the reason text.
pub const DECISION_AUTHORITY: &str = "orchestrator";

pub const DEFAULT_MAX_ATTEMPTS: u32 = 2;

// ── Vocabulary ──────────────────────────────────────────────────────────────

/// What a task needs to be done, in NEXORA's own terms. This is the single
/// vocabulary the plan, the binding and the agents share.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskCapability {
    Planning,
    Image,
    Model3d,
    Mesh,
    Material,
    Video,
    Code,
    Quality,
    Delivery,
}

impl TaskCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskCapability::Planning => "planning",
            TaskCapability::Image => "image",
            TaskCapability::Model3d => "model3d",
            TaskCapability::Mesh => "mesh",
            TaskCapability::Material => "material",
            TaskCapability::Video => "video",
            TaskCapability::Code => "code",
            TaskCapability::Quality => "quality",
            TaskCapability::Delivery => "delivery",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.as_str() == value)
    }

    pub const ALL: [TaskCapability; 9] = [
        TaskCapability::Planning,
        TaskCapability::Image,
        TaskCapability::Model3d,
        TaskCapability::Mesh,
        TaskCapability::Material,
        TaskCapability::Video,
        TaskCapability::Code,
        TaskCapability::Quality,
        TaskCapability::Delivery,
    ];

    /// The logical owner. One capability, one responsible agent.
    pub fn agent(self) -> AgentRole {
        match self {
            TaskCapability::Planning => AgentRole::Planning,
            TaskCapability::Image => AgentRole::Image,
            TaskCapability::Model3d => AgentRole::Model3d,
            TaskCapability::Mesh => AgentRole::Mesh,
            TaskCapability::Material => AgentRole::Material,
            TaskCapability::Video => AgentRole::Video,
            TaskCapability::Code => AgentRole::Code,
            TaskCapability::Quality => AgentRole::Quality,
            TaskCapability::Delivery => AgentRole::EngineDelivery,
        }
    }

    /// The durable job type that really executes this capability, when one
    /// exists. `None` means the step is a gate or a user action, not a job:
    /// the orchestrator must never queue a placeholder for it.
    pub fn job_type(self) -> Option<&'static str> {
        match self {
            TaskCapability::Image => Some(crate::image_generation::IMAGE_JOB_TYPE),
            TaskCapability::Model3d => Some(crate::model3d_generation::MODEL3D_JOB_TYPE),
            TaskCapability::Mesh => Some(crate::jobs::MODEL3D_PROCESSING_JOB_TYPE),
            TaskCapability::Material => Some(crate::material_texture::MATERIAL_TEXTURE_JOB_TYPE),
            TaskCapability::Video => Some(crate::video_generation::VIDEO_JOB_TYPE),
            TaskCapability::Planning
            | TaskCapability::Code
            | TaskCapability::Quality
            | TaskCapability::Delivery => None,
        }
    }

    /// The asset-factory capability this task needs, when the factory can serve
    /// it. `Code`/`Quality`/`Delivery` are not factory work.
    pub fn factory_capability(self) -> Option<creation_factory::Capability> {
        match self {
            TaskCapability::Image => Some(creation_factory::Capability::ImageGeneration),
            TaskCapability::Model3d => Some(creation_factory::Capability::TextTo3d),
            TaskCapability::Mesh => Some(creation_factory::Capability::MeshProcessing),
            TaskCapability::Material => Some(creation_factory::Capability::Texturing),
            TaskCapability::Video => Some(creation_factory::Capability::VideoGeneration),
            TaskCapability::Planning
            | TaskCapability::Code
            | TaskCapability::Quality
            | TaskCapability::Delivery => None,
        }
    }

    pub fn from_smart_brain(kind: model_strategy::TaskKind) -> Self {
        match kind {
            model_strategy::TaskKind::Coding => TaskCapability::Code,
            model_strategy::TaskKind::Image => TaskCapability::Image,
            model_strategy::TaskKind::Video => TaskCapability::Video,
            model_strategy::TaskKind::Model3d => TaskCapability::Model3d,
        }
    }

    pub fn smart_brain_kind(self) -> Option<model_strategy::TaskKind> {
        match self {
            TaskCapability::Image => Some(model_strategy::TaskKind::Image),
            TaskCapability::Model3d => Some(model_strategy::TaskKind::Model3d),
            TaskCapability::Video => Some(model_strategy::TaskKind::Video),
            TaskCapability::Code => Some(model_strategy::TaskKind::Coding),
            _ => None,
        }
    }
}

/// Logical ownership. These are responsibilities, not processes: no agent here
/// starts a second service or a second queue.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Planning,
    Research,
    Image,
    Model3d,
    Mesh,
    Material,
    Video,
    Code,
    Quality,
    EngineDelivery,
}

impl AgentRole {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentRole::Planning => "planning",
            AgentRole::Research => "research",
            AgentRole::Image => "image",
            AgentRole::Model3d => "model3d",
            AgentRole::Mesh => "mesh",
            AgentRole::Material => "material",
            AgentRole::Video => "video",
            AgentRole::Code => "code",
            AgentRole::Quality => "quality",
            AgentRole::EngineDelivery => "engine_delivery",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|agent| agent.as_str() == value)
    }

    pub const ALL: [AgentRole; 10] = [
        AgentRole::Planning,
        AgentRole::Research,
        AgentRole::Image,
        AgentRole::Model3d,
        AgentRole::Mesh,
        AgentRole::Material,
        AgentRole::Video,
        AgentRole::Code,
        AgentRole::Quality,
        AgentRole::EngineDelivery,
    ];

    /// Whether this role is the recorded owner of a capability. Only the owner
    /// may complete a task: a handoff means the next task starts, not that the
    /// previous agent claims the result.
    pub fn owns(self, capability: TaskCapability) -> bool {
        capability.agent() == self
    }
}

/// The lifecycle states the implementation actually supports. There is no
/// "almost done": a submitted job is `Queued`, never `Completed`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Planned,
    Queued,
    Running,
    WaitingForProvider,
    WaitingForApproval,
    Retrying,
    Completed,
    Failed,
    Cancelled,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Planned => "planned",
            TaskState::Queued => "queued",
            TaskState::Running => "running",
            TaskState::WaitingForProvider => "waiting_for_provider",
            TaskState::WaitingForApproval => "waiting_for_approval",
            TaskState::Retrying => "retrying",
            TaskState::Completed => "completed",
            TaskState::Failed => "failed",
            TaskState::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|state| state.as_str() == value)
    }

    pub const ALL: [TaskState; 9] = [
        TaskState::Planned,
        TaskState::Queued,
        TaskState::Running,
        TaskState::WaitingForProvider,
        TaskState::WaitingForApproval,
        TaskState::Retrying,
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Cancelled,
    ];

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled
        )
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            TaskState::Queued | TaskState::Running | TaskState::Retrying
        )
    }
}

// ── Request classification ─────────────────────────────────────────────────

fn words(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_ascii_lowercase())
        .collect()
}

/// Classify a goal into the capability the plan must satisfy.
///
/// Delegates the four families `smart_brain::classify` already owns, and adds
/// the two capabilities it cannot name (material and mesh) *before* delegating,
/// so "texture this model" is texturing, not another 3D generation.
pub fn classify_goal(goal: &str) -> TaskCapability {
    let tokens = words(goal);
    let has = |needles: &[&str]| tokens.iter().any(|token| needles.contains(&token.as_str()));

    // Mesh work is named by its operations, not by the noun "model".
    if has(&[
        "retopology",
        "retopologize",
        "retopo",
        "decimate",
        "decimation",
        "unwrap",
        "lod",
        "cleanup",
        "optimize",
        "optimise",
    ]) && has(&["mesh", "model", "geometry", "asset"])
    {
        return TaskCapability::Mesh;
    }
    // Texturing: the user asks for a surface, not a new shape.
    if has(&[
        "texture",
        "textures",
        "texturing",
        "retexture",
        "material",
        "materials",
        "pbr",
    ]) {
        return TaskCapability::Material;
    }
    TaskCapability::from_smart_brain(crate::smart_brain::classify(goal))
}

/// Whether a 3D request needs an image first (a concept/reference image).
pub fn needs_concept_image(goal: &str) -> bool {
    let tokens = words(goal);
    let has = |needles: &[&str]| tokens.iter().any(|token| needles.contains(&token.as_str()));
    let mentions_3d = has(&["3d", "model", "mesh", "character", "prop", "asset"]);
    let mentions_image = has(&["image", "concept", "reference", "picture", "art"]);
    let from_image = has(&["from", "based", "using", "this", "the"]);
    mentions_3d && mentions_image && from_image
}

// ── Routing binding ────────────────────────────────────────────────────────

/// Whether sealed selection evidence covers exactly this task. A verified
/// Automatic1111 gate is text-to-image evidence only, a verified Blender gate
/// is mesh evidence only, and a verified Hunyuan3D gate is 3D evidence only.
/// Identity alone is not enough: evidence for one capability must fail closed
/// for another.
fn selection_evidence_matches_capability(
    capability: TaskCapability,
    provider_id: &str,
    admission_capability: &str,
) -> bool {
    if matches!(
        (capability, provider_id, admission_capability),
        (
            TaskCapability::Image,
            crate::image_generation::PROVIDER_ID,
            crate::provider_readiness::TEXT_TO_IMAGE,
        ) | (
            TaskCapability::Mesh,
            crate::provider_readiness::BLENDER_PROVIDER_ID,
            crate::provider_readiness::BLENDER_MODEL_PROCESSING,
        )
    ) {
        return true;
    }
    // Hunyuan3D 3D evidence covers the Model3d task for any of the server
    // type's own capabilities. Cross-provider or cross-capability reuse (e.g.
    // Hunyuan evidence offered for Image) still fails closed below.
    if capability == TaskCapability::Model3d
        && provider_id == crate::provider_readiness::HUNYUAN_PROVIDER_ID
        && matches!(
            admission_capability,
            "hunyuan.text_to_3d"
                | "hunyuan.image_to_3d"
                | "model3d.text_to_3d"
                | "model3d.image_to_3d"
        )
    {
        return true;
    }
    false
}

/// Map a factory selector to the actual provider it would submit to. Most
/// selectors already use registry identifiers; the Blender mesh builder is
/// the alias that must resolve to `local.blender` instead of its factory id.
fn factory_method_provider_id(method_id: &str) -> &str {
    if method_id == "nexora.blender.mesh" {
        crate::provider_readiness::BLENDER_PROVIDER_ID
    } else {
        method_id
    }
}

/// The exact registry capability a Smart Brain model choice would need. These
/// names are the production job-mode defaults, not a substitute for probe
/// evidence: every such pair still fails closed as canonical Unknown.
fn registry_capability_name(capability: TaskCapability) -> Option<&'static str> {
    match capability {
        TaskCapability::Image => Some("text_to_image"),
        TaskCapability::Video => Some("text_to_video"),
        TaskCapability::Model3d => Some("hunyuan.text_to_3d"),
        TaskCapability::Mesh => Some("model_processing"),
        TaskCapability::Material => Some("texture_generation"),
        TaskCapability::Code => Some("prompt_generation"),
        TaskCapability::Planning | TaskCapability::Quality | TaskCapability::Delivery => None,
    }
}

/// Map a Smart Brain model provider to the registry chat provider that would
/// actually have to execute a coding task. Non-registry runtimes keep their
/// offered identifier so the refusal still names the attempted path.
fn code_provider_id(provider_id: &str) -> &str {
    match provider_id {
        "cloud.gemini" => crate::llm::GEMINI_CHAT_PROVIDER_ID,
        "cloud.openai" => crate::llm::OPENAI_CHAT_PROVIDER_ID,
        "cloud.anthropic" => crate::llm::ANTHROPIC_CHAT_PROVIDER_ID,
        other => other,
    }
}

/// Build the mandatory selection gate for a Smart Brain model choice. Only the
/// exact verified Automatic1111 route probes the backend; every other choice
/// is represented by its exact registry provider/capability and fails closed.
pub fn model_selection_gate(
    capability: TaskCapability,
    choice: Option<&Choice>,
    image_config: &crate::image_generation::ImageProviderConfig,
    checkpoint: Option<&str>,
) -> SelectionGate {
    let Some(choice) = choice else {
        return match capability {
            TaskCapability::Image => SelectionGate::image(image_config, checkpoint),
            _ => match registry_capability_name(capability) {
                Some(name) => SelectionGate::unproven_none(name),
                None => SelectionGate::NoProvider,
            },
        };
    };
    match (capability, choice.provider_id.as_str()) {
        (TaskCapability::Image, crate::image_generation::PROVIDER_ID) => {
            SelectionGate::image(image_config, checkpoint)
        }
        (TaskCapability::Image, provider_id) => {
            SelectionGate::unproven_provider(provider_id, "text_to_image")
        }
        (TaskCapability::Video, provider_id) => {
            SelectionGate::unproven_provider(provider_id, "text_to_video")
        }
        (TaskCapability::Model3d, provider_id)
            if provider_id == crate::provider_readiness::HUNYUAN_PROVIDER_ID =>
        {
            SelectionGate::hunyuan(
                provider_id,
                "hunyuan.text_to_3d",
                crate::provider_readiness::HUNYUAN_BASE_URL,
                crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
                crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
            )
        }
        (TaskCapability::Model3d, provider_id) => {
            SelectionGate::unproven_provider(provider_id, "hunyuan.text_to_3d")
        }
        (TaskCapability::Code, provider_id) => {
            SelectionGate::unproven_provider(code_provider_id(provider_id), "prompt_generation")
        }
        _ => match registry_capability_name(capability) {
            Some(name) => SelectionGate::unproven_none(name),
            None => SelectionGate::NoProvider,
        },
    }
}

/// Build the mandatory selection gate for a creation-factory route. The two
/// factory selectors with real verified probes run them; every other selector
/// is named exactly and fails closed, including non-registry procedural and
/// engine-native selectors.
pub fn factory_selection_gate(
    capability: TaskCapability,
    route: Option<&FactoryRoute>,
    image_config: &crate::image_generation::ImageProviderConfig,
    checkpoint: Option<&str>,
    manual_executable: Option<&std::path::Path>,
) -> SelectionGate {
    let Some(route) = route else {
        return match capability {
            TaskCapability::Image => SelectionGate::image(image_config, checkpoint),
            TaskCapability::Mesh => SelectionGate::mesh(manual_executable),
            _ => match registry_capability_name(capability) {
                Some(name) => SelectionGate::unproven_none(name),
                None => SelectionGate::NoProvider,
            },
        };
    };
    let Some(selected) = route.selected.as_ref() else {
        return match capability {
            TaskCapability::Image => SelectionGate::image(image_config, checkpoint),
            TaskCapability::Mesh => SelectionGate::mesh(manual_executable),
            _ => match registry_capability_name(capability) {
                Some(name) => SelectionGate::unproven_none(name),
                None => SelectionGate::NoProvider,
            },
        };
    };
    let factory_capability = route
        .capability
        .map(|route_capability| {
            serde_json::to_value(route_capability)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| capability.as_str().to_string())
        })
        .unwrap_or_else(|| capability.as_str().to_string());
    match (capability, selected.id.as_str()) {
        (TaskCapability::Image, crate::image_generation::PROVIDER_ID) => {
            SelectionGate::image(image_config, checkpoint)
        }
        (TaskCapability::Mesh, "nexora.blender.mesh") => SelectionGate::mesh(manual_executable),
        _ => SelectionGate::unproven_provider(&selected.id, &factory_capability),
    }
}

/// Where a binding's answer came from. `none` means no producer had a
/// candidate, which is a refusal, not a default.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingBasis {
    FactoryMethod,
    ModelPlan,
    None,
}

impl BindingBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            BindingBasis::FactoryMethod => "factory_method",
            BindingBasis::ModelPlan => "model_plan",
            BindingBasis::None => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "factory_method" => Some(BindingBasis::FactoryMethod),
            "model_plan" => Some(BindingBasis::ModelPlan),
            "none" => Some(BindingBasis::None),
            _ => None,
        }
    }
}

/// The one routing answer a plan carries.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteBinding {
    pub capability: TaskCapability,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub basis: BindingBasis,
    /// The producer's own sentence. Never rewritten into a stronger claim.
    pub reason: String,
    /// Other providers the same producer offered, best first.
    pub alternatives: Vec<String>,
    /// Always [`DECISION_AUTHORITY`] for a binding this module produced.
    pub decision_authority: String,
    /// Capability-aware readiness, when the chosen provider has a probe.
    pub readiness: Option<ProviderReadiness>,
}

impl RouteBinding {
    pub fn is_routable(&self) -> bool {
        self.provider_id.is_some()
    }
}

/// Combine the producers' answers into one binding.
///
/// Exactly one producer governs a capability: the asset factory for the
/// method-bearing media capabilities, the model plan for coding. This function
/// is the only place the two are compared, so no later caller can silently
/// override the choice.
pub fn bind(
    capability: TaskCapability,
    factory: Option<&FactoryRoute>,
    model: Option<&Choice>,
    gate: SelectionGate,
) -> RouteBinding {
    // Eligibility is decided here, once: only a consumed canonical selection
    // gate may bind a provider. Ranking is a preference; this is the gate.
    // A refused gate cannot bind, substitute or fall back, and a verified gate
    // cannot bind a producer choice that names a different provider.
    let (admitted_provider, admitted_capability, readiness) = match gate.validate() {
        Ok(validated) => validated,
        Err((record, refusal)) => {
            return RouteBinding {
                capability,
                provider_id: None,
                model: None,
                basis: BindingBasis::None,
                reason: format!("{}: {}", refusal.code, refusal.message()),
                alternatives: Vec::new(),
                decision_authority: DECISION_AUTHORITY.into(),
                readiness: Some(record),
            };
        }
    };
    if !selection_evidence_matches_capability(capability, &admitted_provider, &admitted_capability)
    {
        // Sealed evidence cannot cross providers or capabilities. This is the
        // binding's second gate: even a genuine A1111 or Blender probe must
        // fail closed when it is offered for the wrong execution.
        return RouteBinding {
            capability,
            provider_id: None,
            model: None,
            basis: BindingBasis::None,
            reason: format!(
                "{}: sealed selection admission for {admitted_provider} {admitted_capability} does not cover {}; refusing rather than reusing evidence",
                crate::provider_readiness::ReadinessState::Unknown.refusal_code(),
                capability.as_str()
            ),
            alternatives: Vec::new(),
            decision_authority: DECISION_AUTHORITY.into(),
            readiness: Some(readiness),
        };
    }
    let factory_governs = capability.factory_capability().is_some();
    if factory_governs && let Some(route) = factory {
        if let Some(selected) = route.selected.as_ref() {
            let selected_provider = factory_method_provider_id(&selected.id);
            if selected_provider == admitted_provider {
                return RouteBinding {
                    capability,
                    provider_id: Some(admitted_provider),
                    model: None,
                    basis: BindingBasis::FactoryMethod,
                    reason: route.reason.clone(),
                    alternatives: route
                        .alternatives
                        .iter()
                        .map(|method| method.id.clone())
                        .collect(),
                    decision_authority: DECISION_AUTHORITY.into(),
                    readiness: Some(readiness),
                };
            }
            // An admitted gate cannot be rebound to a different producer
            // choice. Refuse rather than substitute or fall back.
            return RouteBinding {
                capability,
                provider_id: None,
                model: None,
                basis: BindingBasis::None,
                reason: format!(
                    "{}: {selected_provider} does not match sealed selection admission for {admitted_provider} {admitted_capability}; refusing rather than substituting",
                    crate::provider_readiness::ReadinessState::Unknown.refusal_code()
                ),
                alternatives: Vec::new(),
                decision_authority: DECISION_AUTHORITY.into(),
                readiness: Some(readiness),
            };
        }
        // A verified gate with no selection stays unbound, but it preserves
        // its probe evidence for the UI instead of discarding it.
        return RouteBinding {
            capability,
            provider_id: None,
            model: None,
            basis: BindingBasis::None,
            reason: route.reason.clone(),
            alternatives: route
                .alternatives
                .iter()
                .map(|method| method.id.clone())
                .collect(),
            decision_authority: DECISION_AUTHORITY.into(),
            readiness: Some(readiness),
        };
    }
    if let Some(choice) = model {
        if choice.provider_id == admitted_provider {
            return RouteBinding {
                capability,
                provider_id: Some(admitted_provider),
                model: Some(choice.model.clone()),
                basis: BindingBasis::ModelPlan,
                reason: choice.reason.clone(),
                alternatives: Vec::new(),
                decision_authority: DECISION_AUTHORITY.into(),
                readiness: Some(readiness),
            };
        }
        return RouteBinding {
            capability,
            provider_id: None,
            model: None,
            basis: BindingBasis::None,
            reason: format!(
                "{}: {} does not match sealed selection admission for {admitted_provider} {admitted_capability}; refusing rather than substituting",
                crate::provider_readiness::ReadinessState::Unknown.refusal_code(),
                choice.provider_id
            ),
            alternatives: Vec::new(),
            decision_authority: DECISION_AUTHORITY.into(),
            readiness: Some(readiness),
        };
    }
    RouteBinding {
        capability,
        provider_id: None,
        model: None,
        basis: BindingBasis::None,
        reason: "no producer offered a provider for this capability right now".into(),
        alternatives: Vec::new(),
        decision_authority: DECISION_AUTHORITY.into(),
        readiness: Some(readiness),
    }
}

/// Bind two independently constructed selection gates in producer order.
///
/// The first binding that names a verified provider wins. A refused primary
/// never silently becomes a fallback: the fallback wins only when its own
/// gate independently verifies its provider and capability. When neither
/// gate verifies, the primary refusal is the execution authority.
pub fn bind_with_verified_fallback(
    capability: TaskCapability,
    factory: Option<&FactoryRoute>,
    model: Option<&Choice>,
    primary: SelectionGate,
    fallback: SelectionGate,
) -> RouteBinding {
    let primary_binding = bind(capability, factory, model, primary);
    if primary_binding.provider_id.is_some() {
        return primary_binding;
    }
    let fallback_binding = bind(capability, factory, model, fallback);
    if fallback_binding.provider_id.is_some() {
        return fallback_binding;
    }
    primary_binding
}

// ── Plan ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanTask {
    pub task_id: String,
    pub plan_id: String,
    pub position: i64,
    pub agent: AgentRole,
    pub capability: TaskCapability,
    pub depends_on: Vec<String>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub state: TaskState,
    pub attempts: u32,
    pub max_attempts: u32,
    pub input_refs: Vec<String>,
    pub output_refs: Vec<String>,
    pub job_id: Option<String>,
    pub job_type: Option<String>,
    pub error_kind: Option<FailureKind>,
    pub error_detail: Option<String>,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    /// Who released this task from `WaitingForApproval`, if it ever waited.
    /// Pure audit: approval never fabricates completion and never bypasses
    /// mandatory validation — it only records the human (or authorized
    /// policy) decision that unblocked the gate.
    pub approved_by: Option<String>,
    pub approved_at_ms: Option<i64>,
}

impl PlanTask {
    pub fn has_job_path(&self) -> bool {
        self.job_type.is_some()
    }

    /// A task may complete only under its owner and only with evidence of a
    /// finished job or an explicit gate decision.
    pub fn can_complete(&self) -> bool {
        matches!(
            self.state,
            TaskState::Running | TaskState::WaitingForApproval | TaskState::Retrying | TaskState::Queued
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionPlan {
    pub plan_id: String,
    pub project_id: String,
    pub goal: String,
    pub task_kind: TaskCapability,
    pub state: TaskState,
    pub route: RouteBinding,
    pub tasks: Vec<PlanTask>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn make_task(
    plan_id: &str,
    position: i64,
    capability: TaskCapability,
    depends_on: Vec<String>,
    binding: &RouteBinding,
    state: TaskState,
    input_refs: Vec<String>,
) -> PlanTask {
    let task_id = format!("{plan_id}:{position}");
    let provider_id = if capability.job_type().is_some() {
        binding.provider_id.clone()
    } else {
        None
    };
    let model = if capability.job_type().is_some() {
        binding.model.clone()
    } else {
        None
    };
    PlanTask {
        task_id,
        plan_id: plan_id.to_string(),
        position,
        agent: capability.agent(),
        capability,
        depends_on,
        provider_id,
        model,
        state,
        attempts: 0,
        max_attempts: DEFAULT_MAX_ATTEMPTS,
        input_refs,
        output_refs: Vec::new(),
        job_id: None,
        job_type: capability.job_type().map(str::to_string),
        error_kind: None,
        error_detail: None,
        started_at_ms: None,
        finished_at_ms: None,
        approved_by: None,
        approved_at_ms: None,
    }
}

/// Decompose a goal into an ordered, dependency-aware task graph.
///
/// The shape is deterministic: the same goal and route produce the same plan.
/// Only stages a real path exists for are included with a job type; the
/// approval and delivery stages are present as `WaitingForApproval`/`Planned`
/// because they are genuine gates, not work the orchestrator may skip.
pub fn build_plan(
    project_id: &str,
    goal: &str,
    binding: &RouteBinding,
    now: i64,
) -> ExecutionPlan {
    let plan_id = uuid::Uuid::now_v7().to_string();
    let trimmed = goal.trim().to_string();
    let capability = binding.capability;
    let mut tasks: Vec<PlanTask> = Vec::new();
    let mut push = |capability: TaskCapability,
                    depends_on: Vec<String>,
                    binding: &RouteBinding,
                    state: TaskState,
                    input_refs: Vec<String>| {
        let position = tasks.len() as i64;
        let task = make_task(
            &plan_id,
            position,
            capability,
            depends_on,
            binding,
            state,
            input_refs,
        );
        let id = task.task_id.clone();
        tasks.push(task);
        id
    };

    match capability {
        TaskCapability::Model3d => {
            let mut dependency = Vec::new();
            if needs_concept_image(&trimmed) {
                // R10-G1 correction: the concept leg is local image work even
                // when the goal routes to Hunyuan. The single decision binding
                // names the 3D provider, which the autonomous image path must
                // never silently substitute — so the leg carries the image
                // default explicitly instead of inheriting it.
                let mut image_binding = binding.clone();
                image_binding.capability = TaskCapability::Image;
                image_binding.provider_id =
                    Some(crate::image_generation::PROVIDER_ID.to_string());
                image_binding.model = None;
                let image_id = push(
                    TaskCapability::Image,
                    Vec::new(),
                    &image_binding,
                    TaskState::Planned,
                    vec!["goal".into()],
                );
                dependency = vec![image_id];
            }
            let model_id = push(
                TaskCapability::Model3d,
                dependency,
                binding,
                TaskState::Planned,
                vec!["goal".into()],
            );
            // R10-G1 correction: same single-binding artifact on the mesh
            // leg. The driver resolves the default Blender provider when the
            // leg names none, so the leg stores none rather than the 3D
            // provider it could never execute with.
            let mut mesh_binding = binding.clone();
            mesh_binding.capability = TaskCapability::Mesh;
            mesh_binding.provider_id = None;
            mesh_binding.model = None;
            let mesh_id = push(
                TaskCapability::Mesh,
                vec![model_id],
                &mesh_binding,
                TaskState::Planned,
                vec!["model3d.generate".into()],
            );
            let quality_id = push(
                TaskCapability::Quality,
                vec![mesh_id],
                binding,
                TaskState::WaitingForApproval,
                vec!["approval:model3d_final".into()],
            );
            push(
                TaskCapability::Delivery,
                vec![quality_id],
                binding,
                TaskState::Planned,
                vec!["approval:model3d_final".into()],
            );
        }
        TaskCapability::Image
        | TaskCapability::Video
        | TaskCapability::Material
        | TaskCapability::Mesh
        | TaskCapability::Code
        | TaskCapability::Planning => {
            push(
                capability,
                Vec::new(),
                binding,
                TaskState::Planned,
                vec!["goal".into()],
            );
        }
        // Quality and delivery are never the root of a user goal; asking for
        // them directly is planned as their own single gate task.
        TaskCapability::Quality => {
            push(
                TaskCapability::Quality,
                Vec::new(),
                binding,
                TaskState::WaitingForApproval,
                vec!["approval:model3d_final".into()],
            );
        }
        TaskCapability::Delivery => {
            push(
                TaskCapability::Delivery,
                Vec::new(),
                binding,
                TaskState::Planned,
                vec!["approval:model3d_final".into()],
            );
        }
    }
    drop(push);

    let mut plan = ExecutionPlan {
        plan_id,
        project_id: project_id.to_string(),
        goal: trimmed,
        task_kind: capability,
        state: TaskState::Planned,
        route: binding.clone(),
        tasks,
        created_at_ms: now,
        updated_at_ms: now,
    };
    plan.recompute_state();
    plan
}

/// The one state-precedence table: running work dominates, a live retry
/// outranks queued work, and completion requires every task to be completed.
/// Shared by the in-memory recompute and the persisted merge so the plan row
/// and the rows it summarizes can never disagree.
fn plan_state_from_task_states(states: &[TaskState]) -> TaskState {
    if states.iter().any(|state| *state == TaskState::Running) {
        TaskState::Running
    } else if states.iter().any(|state| *state == TaskState::Retrying) {
        TaskState::Retrying
    } else if states.iter().any(|state| state.is_active()) {
        TaskState::Queued
    } else if states.iter().any(|state| *state == TaskState::Failed) {
        TaskState::Failed
    } else if !states.is_empty() && states.iter().all(|state| *state == TaskState::Completed) {
        TaskState::Completed
    } else if states.iter().any(|state| *state == TaskState::WaitingForApproval) {
        TaskState::WaitingForApproval
    } else if states.iter().any(|state| *state == TaskState::Cancelled) {
        TaskState::Cancelled
    } else {
        TaskState::Planned
    }
}

impl ExecutionPlan {
    /// Stable topological order. A cycle yields the remaining tasks in position
    /// order so a malformed plan is visible instead of silently dropped.
    pub fn order(&self) -> Vec<&PlanTask> {
        let by_id: BTreeMap<&str, &PlanTask> =
            self.tasks.iter().map(|task| (task.task_id.as_str(), task)).collect();
        let mut visited: BTreeSet<&str> = BTreeSet::new();
        let mut ordered: Vec<&PlanTask> = Vec::new();
        fn visit<'a>(
            id: &'a str,
            by_id: &BTreeMap<&'a str, &'a PlanTask>,
            visited: &mut BTreeSet<&'a str>,
            ordered: &mut Vec<&'a PlanTask>,
            stack: &mut BTreeSet<&'a str>,
        ) {
            if visited.contains(id) || stack.contains(id) {
                return;
            }
            let Some(task) = by_id.get(id) else {
                return;
            };
            stack.insert(id);
            for dependency in &task.depends_on {
                visit(dependency, by_id, visited, ordered, stack);
            }
            stack.remove(id);
            visited.insert(id);
            ordered.push(task);
        }
        let mut sorted: Vec<&PlanTask> = self.tasks.iter().collect();
        sorted.sort_by_key(|task| task.position);
        for task in &sorted {
            visit(
                &task.task_id,
                &by_id,
                &mut visited,
                &mut ordered,
                &mut BTreeSet::new(),
            );
        }
        // Any task skipped by a cycle is still returned, in position order.
        for task in sorted {
            if !ordered.iter().any(|seen| seen.task_id == task.task_id) {
                ordered.push(task);
            }
        }
        ordered
    }

    pub fn has_dependency_cycle(&self) -> bool {
        self.order().len() != self.tasks.len()
            || self.tasks.iter().any(|task| {
                task.depends_on
                    .iter()
                    .any(|dependency| !self.tasks.iter().any(|other| &other.task_id == dependency))
            })
    }

    /// Tasks whose dependencies are all `Completed` and that have not started.
    pub fn next_ready(&self) -> Vec<&PlanTask> {
        self.order()
            .into_iter()
            .filter(|task| task.state == TaskState::Planned)
            .filter(|task| {
                task.depends_on.iter().all(|dependency| {
                    self.tasks.iter().any(|other| {
                        &other.task_id == dependency && other.state == TaskState::Completed
                    })
                })
            })
            .collect()
    }

    pub fn task(&self, task_id: &str) -> Option<&PlanTask> {
        self.tasks.iter().find(|task| task.task_id == task_id)
    }

    pub fn task_mut(&mut self, task_id: &str) -> Option<&mut PlanTask> {
        self.tasks.iter_mut().find(|task| task.task_id == task_id)
    }

    /// Mark a task failed and cancel everything that depended on it. Returns
    /// the cancelled task ids, so the caller can report what did not run.
    pub fn record_failure(
        &mut self,
        task_id: &str,
        kind: FailureKind,
        detail: &str,
    ) -> Vec<String> {
        if let Some(task) = self.task_mut(task_id) {
            task.state = TaskState::Failed;
            task.error_kind = Some(kind);
            task.error_detail = Some(detail.to_string());
            task.finished_at_ms = Some(now_ms());
        }
        let mut cancelled = Vec::new();
        let mut changed = true;
        while changed {
            changed = false;
            // Snapshot the failed ids before mutating: a dependent of a
            // dependent must also be cancelled, which is why this repeats.
            let failed: Vec<String> = self
                .tasks
                .iter()
                .filter(|task| matches!(task.state, TaskState::Failed | TaskState::Cancelled))
                .map(|task| task.task_id.clone())
                .collect();
            let blocked: Vec<usize> = self
                .tasks
                .iter()
                .enumerate()
                .filter(|(_, task)| {
                    !task.state.is_terminal()
                        && task.state != TaskState::WaitingForApproval
                        && task
                            .depends_on
                            .iter()
                            .any(|dependency| failed.contains(dependency))
                })
                .map(|(index, _)| index)
                .collect();
            for index in blocked {
                let task = &mut self.tasks[index];
                task.state = TaskState::Cancelled;
                task.error_kind = Some(FailureKind::UpstreamFailed);
                task.error_detail =
                    Some("an upstream task did not complete, so this one was not started".into());
                task.finished_at_ms = Some(now_ms());
                cancelled.push(task.task_id.clone());
                changed = true;
            }
        }
        self.updated_at_ms = now_ms();
        self.recompute_state();
        cancelled
    }

    /// Retry a failed task when its policy allows it. Refuses when the failure
    /// is permanent or the attempt budget is spent, and never undoes completed
    /// upstream work.
    pub fn retry(&mut self, task_id: &str) -> Result<(), String> {
        let Some(task) = self.task_mut(task_id) else {
            return Err(format!("{task_id} is not part of this plan"));
        };
        if task.state != TaskState::Failed {
            return Err(format!("{task_id} is {}, not failed", task.state.as_str()));
        }
        let retryable = task
            .error_kind
            .map(FailureKind::is_retryable)
            .unwrap_or(false);
        if !retryable {
            return Err(format!(
                "{task_id} failed for a reason a retry cannot fix ({})",
                task.error_kind
                    .map(FailureKind::as_str)
                    .unwrap_or("unclassified")
            ));
        }
        if task.attempts >= task.max_attempts {
            return Err(format!(
                "{task_id} has used {}/{} attempts",
                task.attempts, task.max_attempts
            ));
        }
        task.attempts += 1;
        task.state = TaskState::Retrying;
        task.error_kind = None;
        task.error_detail = None;
        task.finished_at_ms = None;
        self.updated_at_ms = now_ms();
        self.recompute_state();
        Ok(())
    }

    /// Derive the plan state from its tasks. A plan is never `Completed` while
    /// a task is unstarted or waiting: completion is an observation.
    pub fn recompute_state(&mut self) {
        let states: Vec<TaskState> = self.tasks.iter().map(|task| task.state).collect();
        self.state = plan_state_from_task_states(&states);
    }
}

// ── Failure classification and recovery ────────────────────────────────────

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    ProviderUnavailable,
    ProviderMisconfigured,
    ResourceDenied,
    InvalidInput,
    ValidationFailed,
    PermissionDenied,
    Timeout,
    Recoverable,
    Permanent,
    UpstreamFailed,
    /// Structured evidence named a failure the table does not recognize, or
    /// no evidence exists at all. Never retried automatically: an unknown
    /// failure needs a person before a new attempt may spend budget.
    Unknown,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::ProviderUnavailable => "provider_unavailable",
            FailureKind::ProviderMisconfigured => "provider_misconfigured",
            FailureKind::ResourceDenied => "resource_denied",
            FailureKind::InvalidInput => "invalid_input",
            FailureKind::ValidationFailed => "validation_failed",
            FailureKind::PermissionDenied => "permission_denied",
            FailureKind::Timeout => "timeout",
            FailureKind::Recoverable => "recoverable",
            FailureKind::Permanent => "permanent",
            FailureKind::UpstreamFailed => "upstream_failed",
            FailureKind::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }

    pub const ALL: [FailureKind; 11] = [
        FailureKind::ProviderUnavailable,
        FailureKind::ProviderMisconfigured,
        FailureKind::ResourceDenied,
        FailureKind::InvalidInput,
        FailureKind::ValidationFailed,
        FailureKind::PermissionDenied,
        FailureKind::Timeout,
        FailureKind::Recoverable,
        FailureKind::Permanent,
        FailureKind::UpstreamFailed,
        FailureKind::Unknown,
    ];

    /// Only these may be retried automatically. A permission or validation
    /// failure is a refusal, not a transient error.
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            FailureKind::ProviderUnavailable | FailureKind::Timeout | FailureKind::Recoverable
        )
    }

    /// What the user can do next, in the app's voice. Honest about refusals.
    pub fn guidance(self) -> &'static str {
        match self {
            FailureKind::ProviderUnavailable => {
                "start the provider (or choose another method), then retry"
            }
            FailureKind::ProviderMisconfigured => {
                "configure the provider (API enabled, checkpoint selected, key set), then retry"
            }
            FailureKind::ResourceDenied => {
                "wait for the GPU/RAM budget to free up; the task stays queued rather than overcommitting"
            }
            FailureKind::InvalidInput => "correct the request, then create a new plan",
            FailureKind::ValidationFailed => {
                "fix the reported field; this check cannot be bypassed"
            }
            FailureKind::PermissionDenied => {
                "grant the required approval or paid consent explicitly, then retry"
            }
            FailureKind::Timeout => "retry; if it repeats, the provider is too slow right now",
            FailureKind::Recoverable => "retry the task; completed upstream work is preserved",
            FailureKind::Permanent => "this cannot succeed as planned; change the request",
            FailureKind::UpstreamFailed => "fix the upstream task first; this task was not started",
            FailureKind::Unknown => {
                "this failure was not classified; needs a person to look before retrying"
            }
        }
    }
}

/// Classify an error message from an execution path. Ordered: the first
/// matching category wins, and the most specific category is tested first.
pub fn classify_failure(message: &str) -> FailureKind {
    let lowered = message.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lowered.contains(needle));
    if has(&["approval", "approve", "consent", "not authorised", "not authorized", "permission"]) {
        return FailureKind::PermissionDenied;
    }
    if has(&["resource", "vram", "out of memory", "admission", "budget", "too many"]) {
        return FailureKind::ResourceDenied;
    }
    if has(&["checkpoint", "api key", "misconfigur", "--api", "not configured", "configuration"]) {
        return FailureKind::ProviderMisconfigured;
    }
    if has(&["refused", "not listening", "unavailable", "not running", "offline", "connection refused"]) {
        return FailureKind::ProviderUnavailable;
    }
    if has(&["timed out", "timeout", "deadline"]) {
        return FailureKind::Timeout;
    }
    if has(&["invalid", "missing", "empty", "malformed", "required"]) {
        return FailureKind::InvalidInput;
    }
    if has(&["validation", "unsupported", "not supported"]) {
        return FailureKind::ValidationFailed;
    }
    if has(&["retry", "temporar", "busy", "try again"]) {
        return FailureKind::Recoverable;
    }
    FailureKind::Permanent
}

// ── Canonical failure classification (R10-G2) ──────────────────────────────
//
// One authoritative path: structured `error_code` evidence from the linked
// job row first, the message heuristic second, an honest `Unknown` when
// neither proves anything. The retry gate additionally requires the worker's
// own per-row `retryable` flag (ambiguous executions such as
// `IMAGE_SUBMISSION_UNKNOWN` stay parked even when their kind looks
// transient), so this mapping only decides the *kind*, never permission.

/// Map a structured job `error_code` to a [`FailureKind`]. Returns `None`
/// when the code is unrecognized — the caller records `Unknown` rather than
/// guessing from an unrelated message.
pub fn classify_error_code(code: &str) -> Option<FailureKind> {
    match code {
        "IMAGE_PROVIDER_UNREACHABLE" | "HUNYUAN_UNAVAILABLE" | "IMAGE_PROVIDER_TRANSIENT" => {
            Some(FailureKind::ProviderUnavailable)
        }
        "VIDEO_PROVIDER_TIMEOUT" => Some(FailureKind::Timeout),
        // A quota park means the provider cannot serve right now; a retry
        // re-enters the normal admission queue rather than failing outright.
        "IMAGE_QUOTA_EXPIRED"
        | "VIDEO_QUOTA_EXPIRED"
        | "IMAGE_QUOTA_WAITING"
        | "VIDEO_QUOTA_WAITING" => Some(FailureKind::ProviderUnavailable),
        // The worker died mid-flight; nothing about the request itself failed.
        "JOB_INTERRUPTED" => Some(FailureKind::Recoverable),
        "HUNYUAN_ADAPTER_ERROR" | "IMAGE_OUTPUT_GATE_REJECTED" => {
            Some(FailureKind::Recoverable)
        }
        "INVALID_JOB_PAYLOAD" | "INVALID_JOB_ID" | "IMAGE_PROMPT_INVALID" => {
            Some(FailureKind::InvalidInput)
        }
        // Ambiguous or refused executions a retry must not repeat blindly:
        // the provider may already have acted, or a person must intervene.
        "IMAGE_SUBMISSION_UNKNOWN" | "REMOTE_STATUS_UNKNOWN" | "IMAGE_CANCELLATION_FAILED" => {
            Some(FailureKind::Unknown)
        }
        "VIDEO_OUTPUT_MALFORMED" | "IMAGE_REGISTRATION_FAILED" => {
            Some(FailureKind::ValidationFailed)
        }
        _ => {
            let upper = code.to_ascii_uppercase();
            if upper.contains("TIMEOUT") {
                Some(FailureKind::Timeout)
            } else if ["UNAVAILAB", "UNREACHABLE", "OFFLINE", "TRANSIENT"]
                .iter()
                .any(|needle| upper.contains(needle))
            {
                Some(FailureKind::ProviderUnavailable)
            } else if upper.contains("INVALID") {
                Some(FailureKind::InvalidInput)
            } else {
                None
            }
        }
    }
}

/// Canonical classification for one linked job failure: structured
/// `error_code` first, message heuristic when no code exists, `Unknown`
/// when the evidence proves nothing. Cancellation never reaches this path —
/// a cancelled job maps the task to `Cancelled`, which no retry may revive.
pub fn classify_job_failure(
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> FailureKind {
    if let Some(code) = error_code.map(str::trim).filter(|code| !code.is_empty()) {
        if let Some(kind) = classify_error_code(code) {
            return kind;
        }
        return FailureKind::Unknown;
    }
    match error_message {
        Some(message) => classify_failure(message),
        None => FailureKind::Unknown,
    }
}

/// One retry decision, with the reason kept for the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryDecision {
    pub allowed: bool,
    pub reason: String,
}

pub fn retry_decision(kind: FailureKind, attempts: u32, max_attempts: u32) -> RetryDecision {
    if !kind.is_retryable() {
        return RetryDecision {
            allowed: false,
            reason: format!(
                "{} is not retryable: {}",
                kind.as_str(),
                kind.guidance()
            ),
        };
    }
    if attempts >= max_attempts {
        return RetryDecision {
            allowed: false,
            reason: format!("attempt budget spent ({attempts}/{max_attempts})"),
        };
    }
    RetryDecision {
        allowed: true,
        reason: format!(
            "retry {}/{}: {}",
            attempts + 1,
            max_attempts,
            kind.guidance()
        ),
    }
}

// ── Retry authorization (R10-G2) ───────────────────────────────────────────
//
// Authorization and claiming are separate on purpose. Authorizing moves a
// task `Failed` → `Retrying` without touching `attempts`: the attempt number
// is minted exactly once, later, by the atomic dispatch claim (TX1), so a
// crash or refusal between authorization and creation can never burn budget
// on work that never started (G2-F2). The dispatch claim re-verifies every
// condition below, so a stale authorization fails closed instead of
// duplicating work.
//
// No new state, no scheduler, no new command: `Retrying` already exists,
// retries dispatch immediately inside the normal bounded pass (no background
// threads, no sleeps, no lock held across I/O), and the driver — not a
// parallel pipeline — is the only producer.

/// Authorize retries for failed tasks whose failure is retryable, whose
/// budget remains, and whose previous attempt ended in a terminal,
/// non-completed job the worker itself marked retryable.
///
/// Every condition is enforced again by the dispatch claim, so this
/// function may run concurrently or repeatedly without duplicating work:
/// one conditional `UPDATE` wins per task and the losers authorize nothing.
/// Returns the authorized task ids. Never increments `attempts`.
pub fn authorize_retries(
    project: &ProjectState,
    plan_id: &str,
) -> Result<Vec<String>, OrchestrationError> {
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    if project.manifest.project_id != plan.project_id {
        return Err(OrchestrationError(format!(
            "plan {plan_id} does not belong to this project"
        )));
    }
    if plan.state == TaskState::Cancelled {
        return Ok(Vec::new());
    }
    let mut authorized = Vec::new();
    for task in &plan.tasks {
        if task.state != TaskState::Failed {
            continue;
        }
        if !task.error_kind.map(FailureKind::is_retryable).unwrap_or(false) {
            continue;
        }
        if task.attempts >= task.max_attempts {
            continue;
        }
        // A retry without a verifiable previous attempt cannot prove the
        // old work is terminal — leave it for explicit reconciliation.
        let Some(old_id) = task.job_id.as_deref() else {
            continue;
        };
        let row: Option<(String, bool)> = project.with_db(|db| {
            db.query_row(
                "SELECT status, retryable FROM jobs WHERE job_id=?1",
                rusqlite::params![old_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        let Some((old_status, worker_retryable)) = row else {
            continue;
        };
        // Completed work stands: a task that disagrees with its completed
        // job needs a person, not a duplicate execution.
        // A live previous attempt is never overwritten (the claim refuses
        // it again); only settled, non-completed work may be superseded.
        if old_status == "completed" || worker_retryable != true {
            continue;
        }
        if !matches!(old_status.as_str(), "failed" | "cancelled") {
            continue;
        }
        // One atomic authorization per task: still failed, budget still
        // open, kind still in the retryable set. Concurrent callers race
        // here; exactly one wins and the losers authorize nothing.
        let changed: usize = project.with_db(|db| {
            db.execute(
                "UPDATE orchestration_tasks SET state='retrying', updated_at_ms=?1 WHERE task_id=?2 AND plan_id=?3 AND state='failed' AND attempts<?4 AND error_kind IN ('provider_unavailable','timeout','recoverable')",
                rusqlite::params![now_ms(), task.task_id, plan_id, task.max_attempts],
            )
        })?;
        if changed == 1 {
            authorized.push(task.task_id.clone());
        }
    }
    if !authorized.is_empty() {
        let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        plan.recompute_state();
        plan.updated_at_ms = now_ms();
        save_plan(project, &plan)?;
    }
    Ok(authorized)
}

// ── Validation and bypass policy (B-04) ────────────────────────────────────

/// Every check an execution path may perform. `Mandatory` rules protect a
/// user decision, a credential, the machine or data: no caller may skip them.
/// `Optional` rules are preferences whose loss is recorded, not hidden.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationRule {
    ApprovalCheckpoint,
    Permission,
    ResourceAdmission,
    InputIntegrity,
    PreferredModel,
    StylePreference,
    RetryBudget,
}

impl ValidationRule {
    pub fn is_mandatory(self) -> bool {
        matches!(
            self,
            ValidationRule::ApprovalCheckpoint
                | ValidationRule::Permission
                | ValidationRule::ResourceAdmission
                | ValidationRule::InputIntegrity
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ValidationRule::ApprovalCheckpoint => "approval_checkpoint",
            ValidationRule::Permission => "permission",
            ValidationRule::ResourceAdmission => "resource_admission",
            ValidationRule::InputIntegrity => "input_integrity",
            ValidationRule::PreferredModel => "preferred_model",
            ValidationRule::StylePreference => "style_preference",
            ValidationRule::RetryBudget => "retry_budget",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|rule| rule.as_str() == value)
    }

    pub const ALL: [ValidationRule; 7] = [
        ValidationRule::ApprovalCheckpoint,
        ValidationRule::Permission,
        ValidationRule::ResourceAdmission,
        ValidationRule::InputIntegrity,
        ValidationRule::PreferredModel,
        ValidationRule::StylePreference,
        ValidationRule::RetryBudget,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BypassRequest {
    pub rule: ValidationRule,
    pub reason: String,
    pub actor: String,
}

/// Proof that a bypass happened. Persisted with the plan so a reader can see
/// who skipped an optional check and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BypassRecord {
    pub rule: String,
    pub reason: String,
    pub actor: String,
    pub authorized_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "decision")]
pub enum BypassDecision {
    Allowed(BypassRecord),
    Denied { code: String, detail: String },
}

/// Decide a bypass request.
///
/// This is the whole policy, and both the frontend and the Rust commands read
/// it: mandatory checks are refused with a stable code, optional checks need a
/// named actor and a non-empty reason, and the decision is recorded.
pub fn authorize_bypass(request: &BypassRequest) -> BypassDecision {
    if request.rule.is_mandatory() {
        return BypassDecision::Denied {
            code: "mandatory_check_cannot_be_bypassed".into(),
            detail: format!(
                "{} protects a user decision, a credential, the machine or data and cannot be skipped",
                request.rule.as_str()
            ),
        };
    }
    if request.reason.trim().is_empty() {
        return BypassDecision::Denied {
            code: "bypass_requires_reason".into(),
            detail: "a bypass must name why the optional check is being skipped".into(),
        };
    }
    if request.actor.trim().is_empty() {
        return BypassDecision::Denied {
            code: "bypass_requires_actor".into(),
            detail: "a bypass must name who authorized it".into(),
        };
    }
    BypassDecision::Allowed(BypassRecord {
        rule: request.rule.as_str().into(),
        reason: request.reason.trim().to_string(),
        actor: request.actor.trim().to_string(),
        authorized_at_ms: now_ms(),
    })
}

/// Observe a durable job's real status on a task.
///
/// This is the only way a task becomes `completed`: the job record says so.
/// Submission alone leaves it `queued`. A terminal task is never resurrected
/// or downgraded, so a late poll cannot undo a cancellation or rewrite a
/// completed result.
pub fn job_status_to_task_state(status: &str) -> Option<TaskState> {
    match status {
        "queued" | "pending" => Some(TaskState::Queued),
        "running" | "leased" => Some(TaskState::Running),
        "completed" | "succeeded" => Some(TaskState::Completed),
        "failed" => Some(TaskState::Failed),
        "cancelled" | "canceled" => Some(TaskState::Cancelled),
        _ => None,
    }
}

/// Apply an observed job status to one task. Returns whether it changed.
pub fn apply_job_status(task: &mut PlanTask, status: &str, error: Option<&str>) -> bool {
    apply_job_status_with_code(task, status, None, error)
}

/// [`apply_job_status`] with the linked job's structured `error_code`.
/// Canonical G2 classification: the code decides when one exists, the message
/// heuristic otherwise. A `Retrying` task never re-observes failure — the
/// old job row still reports `failed` while the new attempt is pending, and
/// re-recording it would undo the retry authorization (G2-F3).
pub fn apply_job_status_with_code(
    task: &mut PlanTask,
    status: &str,
    error_code: Option<&str>,
    error: Option<&str>,
) -> bool {
    let Some(next) = job_status_to_task_state(status) else {
        return false;
    };
    // An approval gate is released only by `approve_plan_task`, which records
    // who decided and never fabricates completion. A gate task owns no job, so
    // an observed job status on one is stale evidence; honouring it would let
    // a task complete without an approver.
    if matches!(
        task.state,
        TaskState::Completed | TaskState::Cancelled | TaskState::WaitingForApproval
    ) {
        return false;
    }
    if task.state == TaskState::Failed && next != TaskState::Failed {
        // A failed task waits for an explicit retry; a stale poll must not
        // silently turn it back into a success.
        return false;
    }
    if task.state == TaskState::Retrying && next == TaskState::Failed {
        // The failure was already recorded when this retry was authorized;
        // the still-`failed` old job row must not drag the task back.
        return false;
    }
    if task.state == next {
        return false;
    }
    let now = now_ms();
    task.state = next;
    match next {
        TaskState::Failed => {
            let detail = error.unwrap_or("the job reported failure");
            task.error_kind = Some(classify_job_failure(error_code, error));
            task.error_detail = Some(detail.to_string());
            task.finished_at_ms = Some(now);
        }
        TaskState::Completed => {
            task.error_kind = None;
            task.error_detail = None;
            task.finished_at_ms = Some(now);
            if task.started_at_ms.is_none() {
                task.started_at_ms = Some(now);
            }
        }
        TaskState::Running => {
            if task.started_at_ms.is_none() {
                task.started_at_ms = Some(now);
            }
        }
        _ => {}
    }
    true
}

// ── Persistence ────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct OrchestrationError(pub String);

impl fmt::Display for OrchestrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for OrchestrationError {}

impl From<ProjectError> for OrchestrationError {
    fn from(error: ProjectError) -> Self {
        OrchestrationError(error.to_string())
    }
}

impl From<rusqlite::Error> for OrchestrationError {
    fn from(error: rusqlite::Error) -> Self {
        OrchestrationError(error.to_string())
    }
}

use crate::project::ProjectError;

fn json_list(values: &[String]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".into())
}

fn parse_list(value: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(value).unwrap_or_default()
}

/// Persist a plan and the **structure** of its task graph.
///
/// Field ownership is explicit, because a plan object can be older than the
/// rows it describes:
///
/// * This function owns the plan row and each task's structure — identity,
///   position, agent, capability, dependencies, attempt budget, input refs,
///   and the provider/model a *new* row starts with.
/// * Each task row owns its runtime columns — state, attempts, job linkage,
///   output refs, error evidence, timestamps and approval. Those are written
///   by [`save_task`], the claim/approval/cancellation SQL and the job
///   observer, never by a plan snapshot. A stale snapshot therefore repairs
///   structure without reverting work that happened after it was read.
/// * The plan's own `state` is derived from the merged task rows inside the
///   same transaction, so it can never contradict them.
///
/// Ownership is checked against the open project before anything is written.
/// An empty or foreign `project_id` is refused, and a row already owned by
/// another project is never rewritten.
pub fn save_plan(
    project: &ProjectState,
    plan: &ExecutionPlan,
) -> Result<(), OrchestrationError> {
    if plan.project_id.trim().is_empty() {
        return Err(OrchestrationError(format!(
            "plan {} has no project owner; refusing to persist it",
            plan.plan_id
        )));
    }
    if plan.project_id != project.manifest.project_id {
        return Err(OrchestrationError(format!(
            "plan {} does not belong to this project",
            plan.plan_id
        )));
    }
    let plan_id = plan.plan_id.clone();
    let project_id = plan.project_id.clone();
    let goal = plan.goal.clone();
    let task_kind = plan.task_kind.as_str();
    // Placeholder for the INSERT; the authoritative value is derived from the
    // merged task rows below and written in the same transaction.
    let state = plan.state.as_str();
    let provider = plan.route.provider_id.clone();
    let model = plan.route.model.clone();
    let basis = plan.route.basis.as_str();
    let reason = plan.route.reason.clone();
    let authority = plan.route.decision_authority.clone();
    let created = plan.created_at_ms;
    let updated = plan.updated_at_ms;
    let outcome: Result<(), String> = project.with_db(|db| {
        let transaction =
            db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing_owner: Option<String> = transaction
            .query_row(
                "SELECT project_id FROM orchestration_plans WHERE plan_id=?1",
                rusqlite::params![plan_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing_owner) = existing_owner {
            if existing_owner != project_id {
                transaction.commit()?;
                return Ok(Err(format!(
                    "plan {plan_id} does not belong to this project"
                )));
            }
        }
        transaction.execute(
            "INSERT INTO orchestration_plans
             (plan_id, project_id, goal, task_kind, state, route_provider, route_model,
              route_basis, route_reason, decision_authority, created_at_ms, updated_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(plan_id) DO UPDATE SET
                project_id=excluded.project_id,
                goal=excluded.goal,
                task_kind=excluded.task_kind,
                route_provider=excluded.route_provider,
                route_model=excluded.route_model,
                route_basis=excluded.route_basis,
                route_reason=excluded.route_reason,
                decision_authority=excluded.decision_authority,
                created_at_ms=excluded.created_at_ms,
                updated_at_ms=excluded.updated_at_ms",
            rusqlite::params![
                plan_id, project_id, goal, task_kind, state, provider, model, basis, reason,
                authority, created, updated
            ],
        )?;
        for task in &plan.tasks {
            // A new row starts from the snapshot, including its initial state
            // and binding. An existing row keeps every runtime column: only
            // the definition is refreshed.
            transaction.execute(
                "INSERT INTO orchestration_tasks
                 (task_id, plan_id, position, agent, capability, depends_on_json, provider_id,
                  model, state, attempts, max_attempts, input_refs_json, output_refs_json,
                  job_id, error_kind, error_detail, started_at_ms, finished_at_ms,
                  created_at_ms, updated_at_ms, approved_by, approved_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)
                 ON CONFLICT(task_id) DO UPDATE SET
                    plan_id=excluded.plan_id,
                    position=excluded.position,
                    agent=excluded.agent,
                    capability=excluded.capability,
                    depends_on_json=excluded.depends_on_json,
                    max_attempts=excluded.max_attempts,
                    input_refs_json=excluded.input_refs_json",
                rusqlite::params![
                    task.task_id,
                    task.plan_id,
                    task.position,
                    task.agent.as_str(),
                    task.capability.as_str(),
                    json_list(&task.depends_on),
                    task.provider_id,
                    task.model,
                    task.state.as_str(),
                    task.attempts,
                    task.max_attempts,
                    json_list(&task.input_refs),
                    json_list(&task.output_refs),
                    task.job_id,
                    task.error_kind.map(FailureKind::as_str),
                    task.error_detail,
                    task.started_at_ms,
                    task.finished_at_ms,
                    created,
                    updated,
                    task.approved_by,
                    task.approved_at_ms,
                ],
            )?;
        }
        // Structural removal: a task the definition no longer names is gone.
        // Existing rows keep their runtime columns, so this never resurrects
        // or rewrites one that is still described.
        if plan.tasks.is_empty() {
            transaction.execute(
                "DELETE FROM orchestration_tasks WHERE plan_id=?1",
                rusqlite::params![plan_id],
            )?;
        } else {
            let placeholders = (0..plan.tasks.len())
                .map(|index| format!("?{}", index + 2))
                .collect::<Vec<_>>()
                .join(",");
            let mut values: Vec<String> = Vec::with_capacity(plan.tasks.len() + 1);
            values.push(plan_id.clone());
            values.extend(plan.tasks.iter().map(|task| task.task_id.clone()));
            transaction.execute(
                &format!(
                    "DELETE FROM orchestration_tasks WHERE plan_id=?1 AND task_id NOT IN ({placeholders})"
                ),
                rusqlite::params_from_iter(values),
            )?;
        }
        // The plan state summarizes the rows that actually exist after the
        // merge, not the possibly stale in-memory copy.
        let states = {
            let mut statement =
                transaction.prepare("SELECT state FROM orchestration_tasks WHERE plan_id=?1")?;
            let mut rows = statement.query(rusqlite::params![plan_id])?;
            let mut states = Vec::new();
            while let Some(row) = rows.next()? {
                let state: String = row.get(0)?;
                states.push(TaskState::parse(&state).unwrap_or(TaskState::Planned));
            }
            states
        };
        transaction.execute(
            "UPDATE orchestration_plans SET state=?2 WHERE plan_id=?1",
            rusqlite::params![plan_id, plan_state_from_task_states(&states).as_str()],
        )?;
        transaction.commit()?;
        Ok(Ok(()))
    })?;
    outcome.map_err(OrchestrationError)
}

/// The runtime fields a concurrent writer can move while another caller holds a
/// task snapshot. Every production runtime transition — dispatch claim, job
/// link, linkage reset, cancellation, approval release, recorded failure,
/// recovery, retry — changes at least one of them, so a row that still matches
/// is still the row the snapshot observed. The approval fields are covered
/// through `state`: they move only in the release transaction that also moves
/// the task to `completed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskVersion {
    pub state: TaskState,
    pub job_id: Option<String>,
    pub attempts: i64,
    pub provider_id: Option<String>,
    pub model: Option<String>,
}

impl TaskVersion {
    pub fn of(task: &PlanTask) -> Self {
        Self {
            state: task.state,
            job_id: task.job_id.clone(),
            attempts: task.attempts as i64,
            provider_id: task.provider_id.clone(),
            model: task.model.clone(),
        }
    }
}

/// Persist the tasks a snapshot changed, refusing any row whose runtime version
/// moved since the snapshot was read. Returns `false` at the first refusal:
/// writes before it are truthful partial progress, and the caller must reload
/// instead of treating the snapshot as applied.
fn persist_tasks_versioned(
    project: &ProjectState,
    plan: &ExecutionPlan,
    task_ids: &[String],
    versions: &HashMap<String, TaskVersion>,
) -> Result<bool, OrchestrationError> {
    let mut written: HashSet<&str> = HashSet::new();
    for task_id in task_ids {
        // A task can appear twice (observed transition + recovery cascade);
        // the second write would compare against the first write's own result.
        if !written.insert(task_id.as_str()) {
            continue;
        }
        let (Some(task), Some(version)) = (plan.task(task_id), versions.get(task_id)) else {
            continue;
        };
        if !save_task_versioned(project, task, version)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The runtime version of every task in `plan`, as observed at one point in
/// time.
fn task_versions(plan: &ExecutionPlan) -> HashMap<String, TaskVersion> {
    plan.tasks
        .iter()
        .map(|task| (task.task_id.clone(), TaskVersion::of(task)))
        .collect()
}

/// Record a failure (and the cascade it triggers) only while every row the
/// cascade touches still matches `versions`.
///
/// The reconciliation writers below — the exhausted-budget refusal, the two
/// compensation paths, and both triage refusals — each decide from a plan they
/// read a moment earlier, with no transaction covering the decision. This is
/// that decision's write: the cascade is built in memory, persisted through the
/// same per-row version fence `synchronize_plan` uses, and the structural plan
/// save is skipped when a row moved. Rows written before a refusal are truthful
/// partial progress (settled dependants), exactly like
/// [`persist_tasks_versioned`].
///
/// Returns `false` when a concurrent transition owns one of the rows: nothing
/// stale is written, and the caller must reconcile instead of reporting the
/// failure as recorded.
pub(crate) fn record_failure_fenced(
    project: &ProjectState,
    plan: &mut ExecutionPlan,
    task_id: &str,
    kind: FailureKind,
    detail: &str,
    versions: &HashMap<String, TaskVersion>,
) -> Result<bool, OrchestrationError> {
    let cancelled = plan.record_failure(task_id, kind, detail);
    // The causing task is written first: when its fence refuses, no dependant is
    // cancelled for a failure that was never recorded.
    let mut changed = vec![task_id.to_string()];
    changed.extend(cancelled);
    if !persist_tasks_versioned(project, plan, &changed, versions)? {
        return Ok(false);
    }
    plan.recompute_state();
    plan.updated_at_ms = now_ms();
    save_plan(project, &*plan)?;
    Ok(true)
}

/// Persist one task's current state without rewriting the whole plan.
///
/// Only fixtures write through this now. Every production transition is either
/// the per-row version fence ([`save_task_versioned`] /
/// [`record_failure_fenced`]) or a guarded single-row writer, so the
/// unconditional write is no longer reachable from the app.
#[cfg(test)]
pub fn save_task(project: &ProjectState, task: &PlanTask) -> Result<(), OrchestrationError> {
    save_task_guarded(project, task, None).map(|_| ())
}

/// Persist one task's current state, optionally only when it still holds an
/// expected state. Returns `true` when exactly one row moved: `false` means
/// a concurrent claim won first or the task left the eligible state, and the
/// caller must reload and reconcile instead of proceeding. Never silently
/// reports success — the affected-row count is the election result.
pub fn save_task_expected(
    project: &ProjectState,
    task: &PlanTask,
    expected: TaskState,
) -> Result<bool, OrchestrationError> {
    save_task_guarded(project, task, Some(TaskGuard::ExpectedState(expected)))
}

/// Persist one task only while its runtime fields still match `version`.
///
/// A state-only fence would let a snapshot overwrite a newer job link or
/// attempt count that moved without changing the state. Returns `true` when
/// exactly one row moved; `false` means a concurrent runtime transition won,
/// and the caller must reconcile instead of writing its snapshot.
pub fn save_task_versioned(
    project: &ProjectState,
    task: &PlanTask,
    version: &TaskVersion,
) -> Result<bool, OrchestrationError> {
    save_task_guarded(project, task, Some(TaskGuard::Version(version)))
}

enum TaskGuard<'a> {
    // Reached through `save_task_expected`, whose callers are the crate's test
    // suites; the lib build still compiles the guard for them.
    #[allow(dead_code)]
    ExpectedState(TaskState),
    Version(&'a TaskVersion),
}

fn save_task_guarded(
    project: &ProjectState,
    task: &PlanTask,
    guard: Option<TaskGuard<'_>>,
) -> Result<bool, OrchestrationError> {
    let task_id = task.task_id.clone();
    let state = task.state.as_str();
    let attempts = task.attempts;
    let job_id = task.job_id.clone();
    let provider = task.provider_id.clone();
    let model = task.model.clone();
    let error_kind = task.error_kind.map(FailureKind::as_str);
    let error_detail = task.error_detail.clone();
    let started = task.started_at_ms;
    let finished = task.finished_at_ms;
    let approved_by = task.approved_by.clone();
    let approved_at = task.approved_at_ms;
    let now = now_ms();
    let changed = project.with_db(|db| {
        let changed = match guard {
            Some(TaskGuard::ExpectedState(expected)) => db.execute(
                "UPDATE orchestration_tasks SET state=?2, attempts=?3, job_id=?4, provider_id=?5,
                        model=?6, error_kind=?7, error_detail=?8, started_at_ms=?9,
                        finished_at_ms=?10, updated_at_ms=?11, approved_by=?12, approved_at_ms=?13
                 WHERE task_id=?1 AND state=?14",
                rusqlite::params![
                    task_id,
                    state,
                    attempts,
                    job_id,
                    provider,
                    model,
                    error_kind,
                    error_detail,
                    started,
                    finished,
                    now,
                    approved_by,
                    approved_at,
                    expected.as_str()
                ],
            )?,
            Some(TaskGuard::Version(version)) => db.execute(
                "UPDATE orchestration_tasks SET state=?2, attempts=?3, job_id=?4, provider_id=?5,
                        model=?6, error_kind=?7, error_detail=?8, started_at_ms=?9,
                        finished_at_ms=?10, updated_at_ms=?11, approved_by=?12, approved_at_ms=?13
                 WHERE task_id=?1 AND state=?14 AND attempts=?15 AND job_id IS ?16
                   AND provider_id IS ?17 AND model IS ?18",
                rusqlite::params![
                    task_id,
                    state,
                    attempts,
                    job_id,
                    provider,
                    model,
                    error_kind,
                    error_detail,
                    started,
                    finished,
                    now,
                    approved_by,
                    approved_at,
                    version.state.as_str(),
                    version.attempts,
                    version.job_id.as_deref(),
                    version.provider_id.as_deref(),
                    version.model.as_deref()
                ],
            )?,
            None => db.execute(
                "UPDATE orchestration_tasks SET state=?2, attempts=?3, job_id=?4, provider_id=?5,
                        model=?6, error_kind=?7, error_detail=?8, started_at_ms=?9,
                        finished_at_ms=?10, updated_at_ms=?11, approved_by=?12, approved_at_ms=?13
                 WHERE task_id=?1",
                rusqlite::params![
                    task_id,
                    state,
                    attempts,
                    job_id,
                    provider,
                    model,
                    error_kind,
                    error_detail,
                    started,
                    finished,
                    now,
                    approved_by,
                    approved_at
                ],
            )?,
        };
        Ok(changed)
    })?;
    Ok(changed == 1)
}

fn task_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlanTask> {
    let agent: String = row.get("agent")?;
    let capability: String = row.get("capability")?;
    let state: String = row.get("state")?;
    let depends_on: String = row.get("depends_on_json")?;
    let inputs: String = row.get("input_refs_json")?;
    let outputs: String = row.get("output_refs_json")?;
    let error_kind: Option<String> = row.get("error_kind")?;
    Ok(PlanTask {
        task_id: row.get("task_id")?,
        plan_id: row.get("plan_id")?,
        position: row.get("position")?,
        agent: AgentRole::parse(&agent).unwrap_or(AgentRole::Planning),
        capability: TaskCapability::parse(&capability).unwrap_or(TaskCapability::Planning),
        depends_on: parse_list(&depends_on),
        provider_id: row.get("provider_id")?,
        model: row.get("model")?,
        state: TaskState::parse(&state).unwrap_or(TaskState::Planned),
        attempts: row.get::<_, i64>("attempts")?.max(0) as u32,
        max_attempts: row.get::<_, i64>("max_attempts")?.max(1) as u32,
        input_refs: parse_list(&inputs),
        output_refs: parse_list(&outputs),
        job_id: row.get("job_id")?,
        job_type: TaskCapability::parse(&capability)
            .and_then(TaskCapability::job_type)
            .map(str::to_string),
        error_kind: error_kind.as_deref().and_then(FailureKind::parse),
        error_detail: row.get("error_detail")?,
        started_at_ms: row.get("started_at_ms")?,
        finished_at_ms: row.get("finished_at_ms")?,
        // Pre-migration databases lack these columns; fall back to NULL
        // (never approved) instead of failing the project open.
        approved_by: row.get::<_, Option<String>>("approved_by").unwrap_or(None),
        approved_at_ms: row.get::<_, Option<i64>>("approved_at_ms").unwrap_or(None),
    })
}

pub fn load_plan(
    project: &ProjectState,
    plan_id: &str,
) -> Result<Option<ExecutionPlan>, OrchestrationError> {
    let plan_id = plan_id.to_string();
    let loaded = project.with_db(|db| {
        let mut statement = db.prepare(
            "SELECT * FROM orchestration_plans WHERE plan_id=?1",
        )?;
        let mut rows = statement.query(rusqlite::params![plan_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let task_kind: String = row.get("task_kind")?;
        let state: String = row.get("state")?;
        let basis: String = row.get("route_basis")?;
        let capability = TaskCapability::parse(&task_kind).unwrap_or(TaskCapability::Planning);
        let route = RouteBinding {
            capability,
            provider_id: row.get("route_provider")?,
            model: row.get("route_model")?,
            basis: BindingBasis::parse(&basis).unwrap_or(BindingBasis::None),
            reason: row.get("route_reason")?,
            alternatives: Vec::new(),
            decision_authority: row.get("decision_authority")?,
            readiness: None,
        };
        let plan = ExecutionPlan {
            plan_id: row.get("plan_id")?,
            project_id: row.get("project_id")?,
            goal: row.get("goal")?,
            task_kind: capability,
            state: TaskState::parse(&state).unwrap_or(TaskState::Planned),
            route,
            tasks: Vec::new(),
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
        };
        let mut tasks_statement = db.prepare(
            "SELECT * FROM orchestration_tasks WHERE plan_id=?1 ORDER BY position ASC",
        )?;
        let mut task_rows = tasks_statement.query(rusqlite::params![plan.plan_id])?;
        let mut tasks = Vec::new();
        while let Some(task_row) = task_rows.next()? {
            tasks.push(task_from_row(task_row)?);
        }
        let mut plan = plan;
        plan.tasks = tasks;
        Ok(Some(plan))
    })?;
    Ok(loaded)
}

/// Recent plans, newest first, without their task rows. Used by the Dashboard
/// to show what the Smart Brain actually planned.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanSummary {
    pub plan_id: String,
    pub goal: String,
    pub task_kind: String,
    pub state: String,
    pub provider_id: Option<String>,
    pub basis: String,
    pub created_at_ms: i64,
}

pub fn list_plans(
    project: &ProjectState,
    limit: usize,
) -> Result<Vec<PlanSummary>, OrchestrationError> {
    let limit = limit.clamp(1, 100) as i64;
    let plans = project.with_db(|db| {
        let mut statement = db.prepare(
            "SELECT plan_id, goal, task_kind, state, route_provider, route_basis, created_at_ms
             FROM orchestration_plans ORDER BY created_at_ms DESC LIMIT ?1",
        )?;
        let mut rows = statement.query(rusqlite::params![limit])?;
        let mut plans = Vec::new();
        while let Some(row) = rows.next()? {
            plans.push(PlanSummary {
                plan_id: row.get(0)?,
                goal: row.get(1)?,
                task_kind: row.get(2)?,
                state: row.get(3)?,
                provider_id: row.get(4)?,
                basis: row.get(5)?,
                created_at_ms: row.get(6)?,
            });
        }
        Ok(plans)
    })?;
    Ok(plans)
}

/// Find a live plan for the same goal and capability, so a repeated request
/// (a double click, a retry after restart) reuses the plan instead of creating
/// a second one. Terminal plans are never reused.
pub fn reusable_plan(
    project: &ProjectState,
    goal: &str,
    capability: TaskCapability,
) -> Result<Option<ExecutionPlan>, OrchestrationError> {
    let goal = goal.trim();
    for summary in list_plans(project, 25)? {
        if summary.goal.trim() != goal || summary.task_kind != capability.as_str() {
            continue;
        }
        if matches!(
            summary.state.as_str(),
            "completed" | "failed" | "cancelled"
        ) {
            continue;
        }
        if let Some(plan) = load_plan(project, &summary.plan_id)? {
            return Ok(Some(plan));
        }
    }
    Ok(None)
}

/// The first task in this plan that a real job can execute.
pub fn first_job_task(plan: &ExecutionPlan) -> Option<&PlanTask> {
    plan.order()
        .into_iter()
        .find(|task| task.has_job_path() && task.state == TaskState::Planned)
}

// ── R10-G1: durable plan execution ─────────────────────────────────────────
//
// The driver (`advance_plan`) is explicitly invoked — by the
// `advance_execution_plan` command, by approval/cancellation commands after
// they mutate, and by tests simulating restart. There is no background
// thread: the single in-process driver plus database-enforced elections
// (conditional task claim, job PK, claim CAS) is the whole concurrency
// story. Every dispatch flows through the canonical job-creation paths, so
// provider admission, resource gates and validation are never bypassed.

/// Deterministic job identity for one task attempt.
///
/// SHA-256 over a namespaced coordinate, truncated to 16 bytes with RFC 4122
/// version and variant bits set. Same (namespace, plan, task, attempt) always
/// yields the same UUID; different attempts differ; different tasks differ.
/// 122 effective bits make accidental collision infeasible (~2^61 dispatches
/// for a 50% chance). The output is canonical lowercase hyphenated, so it
/// passes `validate_job_id` and is safe for job staging paths. No new
/// dependency: `sha2` is already used for asset checksums.
pub fn task_attempt_job_id(plan_id: &str, task_id: &str, attempt: u32) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"nexora-orchestrated-task-attempt/v1\0");
    hasher.update(plan_id.as_bytes());
    hasher.update([0]);
    hasher.update(task_id.as_bytes());
    hasher.update([0]);
    hasher.update(attempt.to_be_bytes());
    let digest = hasher.finalize();
    let mut bytes: [u8; 16] = digest[..16].try_into().unwrap_or([0u8; 16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// What a dispatch-claim election decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskClaim {
    /// This caller won: the task now names `job_id` for `attempt`, and only
    /// this caller may create that job.
    Won { job_id: String, attempt: u32 },
    /// Another dispatcher already linked this attempt: adopt, do not create.
    AlreadyLinked { job_id: String },
    /// The task cannot be dispatched from its current state.
    Ineligible { state: String },
}

/// The attempt budget inside the claim transaction: reading it in the same
/// Immediate transaction as the conditional UPDATE keeps budget enforcement
/// atomic with the claim itself.
fn max_attempts_of(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
) -> Result<i64, rusqlite::Error> {
    tx.query_row(
        "SELECT max_attempts FROM orchestration_tasks WHERE task_id=?1",
        rusqlite::params![task_id],
        |row| row.get::<_, i64>(0),
    )
}

/// Claim a task for dispatch, exactly once per attempt.
///
/// Corrected design (Challenge A): the condition never accepts an arbitrary
/// existing `job_id`. Two strict cases, each in one Immediate transaction:
///
/// - Fresh dispatch: `state='planned' AND job_id IS NULL`. Only a pristine
///   task can be claimed; any existing linkage — related or not — refuses.
/// - Retry dispatch: `state='retrying' AND (job_id IS NULL OR
///   job_id=<verified-old>)`, where `<verified-old>` is the previously linked
///   job, read and proven terminal in the SAME transaction. An unrelated or
///   live job_id never matches, so it can never be overwritten.
///
/// The attempt counter increments only inside the winning UPDATE, so crash
/// recovery of the same attempt re-derives the same identity without
/// incrementing again, and two dispatchers cannot mint two attempt numbers
/// for one task state.
pub fn claim_task_for_dispatch(
    project: &ProjectState,
    task_id: &str,
    plan_id: &str,
    expected_old_job_id: Option<&str>,
) -> Result<TaskClaim, OrchestrationError> {
    let now = now_ms();
    let claim = project
        .with_db(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<String>, i64)> = tx
            .query_row(
                "SELECT state, job_id, attempts FROM orchestration_tasks WHERE task_id=?1 AND plan_id=?2",
                rusqlite::params![task_id, plan_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((state, linked_job_id, attempts)) = row else {
            return Ok(TaskClaim::Ineligible {
                state: "missing".to_string(),
            });
        };
        if state == TaskState::Planned.as_str() && linked_job_id.is_none() {
            // The budget bounds dispatch tries: without it, a compensated
            // refusal would re-dispatch forever on a task that can never be
            // admitted. Exhaustion is reported distinctly so the driver
            // fails the task instead of deferring forever.
            let max_attempts = max_attempts_of(&tx, task_id)?;
            if attempts >= max_attempts {
                tx.commit()?;
                return Ok(TaskClaim::Ineligible {
                    state: "budget-exhausted".to_string(),
                });
            }
            let attempt = attempts.max(0) + 1;
            let job_id = task_attempt_job_id(plan_id, task_id, attempt as u32);
            let changed = tx.execute(
                "UPDATE orchestration_tasks SET state='queued', job_id=?1, attempts=?2, started_at_ms=?3, updated_at_ms=?3, error_kind=NULL, error_detail=NULL WHERE task_id=?4 AND state='planned' AND job_id IS NULL AND attempts < max_attempts",
                rusqlite::params![job_id, attempt, now, task_id],
            )?;
            tx.commit()?;
            if changed == 1 {
                return Ok(TaskClaim::Won {
                    job_id,
                    attempt: attempt as u32,
                });
            }
            // Lost the race between read and write: reload and reconcile.
            return Ok(TaskClaim::Ineligible {
                state: "contended".to_string(),
            });
        }
        if state == TaskState::Retrying.as_str() {
            // A retry claim without the previously linked job id cannot be
            // verified: fail closed and let the caller reconcile from rows.
            let Some(expected_old) = expected_old_job_id else {
                return Ok(TaskClaim::Ineligible {
                    state: "unverified-retry".to_string(),
                });
            };
            // The old linkage must name this exact job (or nothing); anything
            // else is a conflicting linkage and fails closed.
            let old_matches =
                linked_job_id.as_deref().map_or(true, |linked| linked == expected_old);
            if !old_matches {
                return Ok(TaskClaim::Ineligible {
                    state: "conflicting-linkage".to_string(),
                });
            }
            // The old job must be terminal (or absent) before a new attempt
            // may take its place; a live job is never overwritten.
            if let Some(old_id) = linked_job_id.as_deref() {
                let old_status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        rusqlite::params![old_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match old_status.as_deref() {
                    Some("completed") | Some("failed") | Some("cancelled") | None => {}
                    Some(other) => {
                        return Ok(TaskClaim::Ineligible {
                            state: format!("old-job-{other}"),
                        });
                    }
                }
            }
            let attempt = attempts.max(0) + 1;
            let job_id = task_attempt_job_id(plan_id, task_id, attempt as u32);
            // A new attempt starts with a clean slate: the previous failure
            // evidence stays in the job row and event log, never on the
            // live task (G2-F6).
            let changed = tx.execute(
                "UPDATE orchestration_tasks SET state='queued', job_id=?1, attempts=?2, error_kind=NULL, error_detail=NULL, updated_at_ms=?3 WHERE task_id=?4 AND state='retrying' AND (job_id IS NULL OR job_id=?5)",
                rusqlite::params![job_id, attempt, now, task_id, expected_old],
            )?;
            tx.commit()?;
            if changed == 1 {
                return Ok(TaskClaim::Won {
                    job_id,
                    attempt: attempt as u32,
                });
            }
            return Ok(TaskClaim::Ineligible {
                state: "contended".to_string(),
            });
        }
        // A task that already names a job for its current attempt was claimed
        // before (crash between claim and creation, or a racing winner that
        // committed first): adopt, do not create.
        if let Some(linked) = linked_job_id {
            if matches!(state.as_str(), "queued" | "running" | "retrying") {
                return Ok(TaskClaim::AlreadyLinked { job_id: linked });
            }
        }
        Ok(TaskClaim::Ineligible { state })
        })?;
    Ok(claim)
}

/// What one approval attempt did, decided inside the approval transaction.
enum ApprovalOutcome {
    /// The task moved `waiting_for_approval` → `completed`.
    Released,
    /// An earlier approval already released it: idempotent success.
    AlreadyReleased,
    /// The task exists in this plan but is not awaiting approval.
    NotWaiting { state: String },
    /// No such task in this plan.
    NotInPlan,
    /// No such plan in this project's database.
    MissingPlan,
    /// The plan exists but belongs to another project.
    ForeignPlan,
}

/// Release a task from `WaitingForApproval` with a recorded approver.
///
/// The approval is a reviewed gate decision, not fabricated completion: the
/// outputs it gates were validated at registration time by the canonical
/// validators, and asset approval still happens through the asset-approval
/// commands. This only records that the gate was reviewed and marks the
/// task done so dependents may proceed. Idempotent: re-approving an already
/// released task succeeds without changing state.
pub fn approve_plan_task(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    approver: &str,
) -> Result<ExecutionPlan, OrchestrationError> {
    let approver = approver.trim();
    if approver.is_empty() {
        return Err(OrchestrationError("approver is required".into()));
    }
    // Ownership is decided first, in the same write transaction as the
    // mutation: a plan row that belongs to another project must be refused
    // before any approval state can move, and no writer can interleave
    // between the check and the update.
    let outcome = project.with_db(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let owner: Option<String> = tx
            .query_row(
                "SELECT project_id FROM orchestration_plans WHERE plan_id=?1",
                rusqlite::params![plan_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(owner) = owner else {
            tx.commit()?;
            return Ok(ApprovalOutcome::MissingPlan);
        };
        if owner != project.manifest.project_id {
            tx.commit()?;
            return Ok(ApprovalOutcome::ForeignPlan);
        }
        let changed = tx.execute(
            "UPDATE orchestration_tasks SET state='completed', approved_by=?1, approved_at_ms=?2, finished_at_ms=?2, error_kind=NULL, error_detail=NULL WHERE task_id=?3 AND plan_id=?4 AND state='waiting_for_approval'",
            rusqlite::params![approver, now_ms(), task_id, plan_id],
        )?;
        let outcome = if changed == 1 {
            ApprovalOutcome::Released
        } else {
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT state, approved_by FROM orchestration_tasks WHERE task_id=?1 AND plan_id=?2",
                    rusqlite::params![task_id, plan_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            match row {
                None => ApprovalOutcome::NotInPlan,
                Some((state, approved_by))
                    if state == TaskState::Completed.as_str() && approved_by.is_some() =>
                {
                    ApprovalOutcome::AlreadyReleased
                }
                Some((state, _)) => ApprovalOutcome::NotWaiting { state },
            }
        };
        tx.commit()?;
        Ok(outcome)
    })?;
    let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    match outcome {
        ApprovalOutcome::ForeignPlan => Err(OrchestrationError(format!(
            "plan {plan_id} does not belong to this project"
        ))),
        ApprovalOutcome::MissingPlan => Err(OrchestrationError(format!(
            "no execution plan {plan_id}"
        ))),
        ApprovalOutcome::NotInPlan => Err(OrchestrationError(format!(
            "{task_id} is not part of plan {plan_id}"
        ))),
        // No row moved: either already released (idempotent success) or the
        // task is not awaiting approval (explicit error, never a silent skip).
        ApprovalOutcome::NotWaiting { state } => Err(OrchestrationError(format!(
            "{task_id} is {state}, not waiting for approval"
        ))),
        ApprovalOutcome::AlreadyReleased => Ok(plan),
        ApprovalOutcome::Released => {
            plan.recompute_state();
            plan.updated_at_ms = now_ms();
            save_plan(project, &plan)?;
            load_plan(project, plan_id)?.ok_or_else(|| {
                OrchestrationError(format!("no execution plan {plan_id}"))
            })
        }
    }
}

/// Cancel a plan and every non-terminal task in it.
///
/// Persists the cancellation first, then reports the linked live jobs so the
/// caller can issue cancellation requests. Terminal tasks are never touched;
/// terminal jobs are never resurrected. Completed assets are preserved —
/// cancellation stops future work, it does not roll anything back.
/// Idempotent: cancelling a terminal plan succeeds with no live jobs.
pub fn cancel_plan(
    project: &ProjectState,
    plan_id: &str,
) -> Result<(ExecutionPlan, Vec<String>), OrchestrationError> {
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    if project.manifest.project_id != plan.project_id {
        return Err(OrchestrationError(format!(
            "plan {plan_id} does not belong to this project"
        )));
    }
    if matches!(
        plan.state,
        TaskState::Completed | TaskState::Failed | TaskState::Cancelled
    ) {
        // The plan is already retired, so it has no work of its own left to
        // stop — but a dispatch that died between inserting a job and reaping
        // it, or a cancellation that failed transiently, can still leave a
        // runnable job linked to one of its cancelled tasks. A repeated
        // cancel is the user asking for exactly that state to be resolved,
        // so stop the work here. Nothing remains for the caller to cancel.
        reap_cancelled_plan_jobs(project, plan_id)?;
        return Ok((plan, Vec::new()));
    }
    let now = now_ms();
    let live_jobs: Vec<String> = project.with_db(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Snapshot the linked jobs that are still live BEFORE retiring the
        // tasks, so the caller cancels exactly the work that was in flight.
        let mut live = Vec::new();
        {
            let mut statement = tx.prepare(
                "SELECT t.job_id FROM orchestration_tasks t JOIN jobs j ON j.job_id = t.job_id WHERE t.plan_id=?1 AND t.state IN ('queued','running','retrying') AND j.status IN ('queued','running')",
            )?;
            let mut rows = statement.query(rusqlite::params![plan_id])?;
            while let Some(row) = rows.next()? {
                live.push(row.get::<_, String>(0)?);
            }
        }
        tx.execute(
            "UPDATE orchestration_tasks SET state='cancelled', finished_at_ms=?1, error_kind=NULL, error_detail='cancelled with the plan', updated_at_ms=?1 WHERE plan_id=?2 AND state NOT IN ('completed','failed','cancelled')",
            rusqlite::params![now, plan_id],
        )?;
        tx.commit()?;
        Ok(live)
    })?;
    let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    plan.recompute_state();
    plan.updated_at_ms = now;
    save_plan(project, &plan)?;
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    Ok((plan, live_jobs))
}

/// Observe linked job rows into task states (no dispatch).
///
/// Shared by the `sync_execution_plan` command and the execution driver so
/// both read the same truth: persisted job rows in, `apply_job_status` per
/// task, recompute, persist. Never fabricates: unknown job states leave the
/// task untouched (`apply_job_status` returns false), terminal tasks are
/// never resurrected, and a failed task waits for explicit retry.
pub fn synchronize_plan(
    project: &ProjectState,
    plan_id: &str,
) -> Result<ExecutionPlan, OrchestrationError> {
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    synchronize_snapshot(project, plan)
}

/// Synchronize one snapshot, remembering the runtime version of every task it
/// was read from.
///
/// The snapshot is a parameter so the version fence is explicit: a snapshot
/// read before a concurrent cancellation, approval release, claim or relink
/// cannot overwrite that newer runtime state. When a fence refuses, this skips
/// the plan write derived from the stale snapshot and returns the persisted
/// plan, so the caller reconciles against truth instead of a lost update.
/// Writes that already succeeded before the refusal are truthful partial
/// progress; the next pass converges.
pub(crate) fn synchronize_snapshot(
    project: &ProjectState,
    mut plan: ExecutionPlan,
) -> Result<ExecutionPlan, OrchestrationError> {
    let plan_id = plan.plan_id.clone();
    let versions = task_versions(&plan);
    if project.manifest.project_id != plan.project_id {
        return Err(OrchestrationError(format!(
            "plan {plan_id} does not belong to this project"
        )));
    }
    // Recovery for the dispatch/cancellation crash window: a job inserted
    // after the cancellation snapshot (or one whose cancellation failed) is
    // linked only to a cancelled task, and nothing else would look at it
    // again — sync refuses cancelled tasks, triage skips them and the driver
    // stops on a cancelled plan. Sync runs on every plan read and on every
    // driver pass, so this is where that state converges after a restart.
    reap_cancelled_plan_jobs(project, &plan_id)?;
    let observed: Vec<(String, String, Option<String>, Option<String>)> = project.with_db(|db| {
        let mut observed = Vec::new();
        for task in &plan.tasks {
            let Some(job_id) = task.job_id.as_deref() else {
                continue;
            };
            let row: Option<(String, Option<String>, Option<String>)> = db
                .query_row(
                    "SELECT status, error_code, error_message FROM jobs WHERE job_id=?1",
                    rusqlite::params![job_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((status, code, error)) = row {
                observed.push((task.task_id.clone(), status, code, error));
            }
            // A linked job row that no longer exists is missing evidence, not
            // proof of anything: leave the task for explicit reconciliation.
        }
        Ok(observed)
    })?;
    let mut changed = false;
    let mut changed_tasks: Vec<String> = Vec::new();
    let mut newly_failed: Vec<(String, FailureKind, String)> = Vec::new();
    for (task_id, status, code, error) in observed {
        if let Some(task) = plan.task_mut(&task_id) {
            let before = task.state;
            if apply_job_status_with_code(task, &status, code.as_deref(), error.as_deref()) {
                changed = true;
                changed_tasks.push(task_id.clone());
                if task.state == TaskState::Failed && before != TaskState::Failed {
                    newly_failed.push((
                        task_id.clone(),
                        task.error_kind.unwrap_or(FailureKind::Unknown),
                        task.error_detail.clone().unwrap_or_default(),
                    ));
                }
            }
        }
    }
    // G2 failure propagation (G2-F4): a retryable failure with budget left
    // keeps dependants pending — the driver will authorize a retry on a
    // later pass. Only a terminal failure (non-retryable kind, or budget
    // spent) cancels dependants honestly, through the idempotent
    // `record_failure` cascade. Repeated syncs converge: the gate reads the
    // same persisted state every time.
    for (task_id, kind, detail) in &newly_failed {
        let terminal = match plan.task(task_id) {
            Some(task) => !kind.is_retryable() || task.attempts >= task.max_attempts,
            None => continue,
        };
        if terminal {
            let cancelled = plan.record_failure(task_id, *kind, detail);
            changed_tasks.push(task_id.clone());
            changed_tasks.extend(cancelled);
        }
    }
    // Parent recovery: a task cancelled only because an upstream task had
    // not completed (`UpstreamFailed`) becomes pending again once every
    // dependency it waits on is genuinely completed. Tasks cancelled any
    // other way, and every task on a cancelled plan, stay cancelled. The
    // scan runs on every sync — not just when a completion is observed —
    // so rows settled out of band (or before the cancellation) still
    // converge; it is idempotent and cannot oscillate with the cascade
    // above (a dependency is either completed or failed/cancelled, and
    // terminal states never regress).
    if plan.state != TaskState::Cancelled {
        for index in 0..plan.tasks.len() {
            if plan.tasks[index].state != TaskState::Cancelled
                || plan.tasks[index].error_kind != Some(FailureKind::UpstreamFailed)
            {
                continue;
            }
            let ready = plan.tasks[index].depends_on.iter().all(|dependency| {
                plan.tasks.iter().any(|other| {
                    &other.task_id == dependency && other.state == TaskState::Completed
                })
            });
            if ready {
                plan.tasks[index].state = TaskState::Planned;
                plan.tasks[index].error_kind = None;
                plan.tasks[index].error_detail = None;
                plan.tasks[index].finished_at_ms = None;
                changed_tasks.push(plan.tasks[index].task_id.clone());
                changed = true;
            }
        }
    }
    if changed {
        plan.recompute_state();
        plan.updated_at_ms = now_ms();
        if persist_tasks_versioned(project, &plan, &changed_tasks, &versions)? {
            save_plan(project, &plan)?;
        } else {
            // A newer runtime transition landed after this snapshot was read.
            // Keep it: do not write the stale plan structure either, and let
            // the caller see the persisted plan rather than report a success
            // the database does not hold.
            tracing::warn!(
                event = "orchestration_sync_snapshot_stale",
                plan_id = %plan_id,
                "a task changed after this synchronization snapshot; newer runtime state kept"
            );
        }
        plan = load_plan(project, &plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
    }
    Ok(plan)
}

// ── R10-G1 driver ──────────────────────────────────────────────────────────
//
// Explicitly invoked (command, approval/cancellation kick, tests): no
// background thread. Each pass reloads the plan, so every decision reads
// persisted state; the loop is bounded by task count + 1. The driver holds
// no locks across provider calls — each creation function manages its own
// short transactions, and the claim/linkage steps are separate short
// transactions around (never inside) network I/O.

/// What the driver may use to build canonical job inputs. Assembled by the
/// caller (Tauri command from `State`, tests from fixtures): the driver
/// never reaches into global state itself.
pub struct DispatchContext<'a> {
    pub registry: &'a crate::providers::ProviderRegistry,
    pub snapshot: &'a crate::hardware::HardwareSnapshot,
    pub image_config: &'a crate::image_generation::ImageProviderConfig,
    pub blender_manual_executable: Option<std::path::PathBuf>,
}

/// One driver pass, for UI progress and audit.
#[derive(Clone, Debug, Default, Serialize)]
pub struct AdvanceOutcome {
    pub plan_id: String,
    pub dispatched: Vec<String>,
    pub deferred: Vec<(String, String)>,
    pub synced: usize,
    /// Tasks whose retry was authorized during this pass (`Failed` →
    /// `Retrying`). The attempt number itself is minted later, atomically,
    /// by the dispatch claim — authorization never consumes budget.
    pub retried: Vec<String>,
    pub plan_state: String,
}

/// Advance one plan: synchronize linked jobs, then dispatch eligible tasks.
///
/// Idempotent: calling it on a settled plan dispatches nothing. Dispatch
/// refusal (provider, resource, unresolvable input) never fails the task —
/// the task stays in its state with the reason recorded in the outcome, so
/// a transient shortage retries on the next pass instead of burning the
/// attempt budget on work that never started. Only an exhausted budget (or
/// an unresolvable input) fails the task, through `record_failure`, so
/// dependants cancel honestly.
///
/// No durable retry backoff (R10-G2 §5): invocation is explicit (command,
/// approval/cancellation kick) — there is no background thread or timer to
/// back off from, each pass dispatches at most once per task, refusals
/// rewind without burning budget or creating jobs, and genuinely queued
/// waits already park on the job row's `not_before_ms`. Immediate in-pass
/// retry is therefore bounded and resource-safe without a scheduler, a new
/// table, or a migration.
///
/// A recovery failure fails the whole pass: nothing is synchronized or
/// dispatched from a snapshot that may still hold rows a dead worker owns, and
/// the failure is reported with its original cause instead of being discarded.
pub fn advance_plan(
    project: &ProjectState,
    plan_id: &str,
    ctx: &DispatchContext<'_>,
) -> Result<AdvanceOutcome, OrchestrationError> {
    let mut outcome = AdvanceOutcome {
        plan_id: plan_id.to_string(),
        ..AdvanceOutcome::default()
    };
    // R9 recovery first: retire what a dead worker left `running` past its
    // lease, so the sync below observes settled rows. Safe while working —
    // live heartbeats renew leases, and this only retires expired ones.
    //
    // A failed recovery is fatal to this invocation, never a discarded
    // `let _ =`: it is also the only ownership proof this pass has
    // (`synchronize_plan` writes plan rows without asking who owns the
    // project), so continuing would let a session whose lock was taken over
    // rewrite the plan and dispatch from rows another session owns. The
    // original `JobError` (lock, database, io) travels in the message so the
    // command reports why the pass did not run. Recovery commits row by row,
    // so a failure part way through leaves the rows it already settled
    // settled; the next pass selects only rows still `running` and resumes.
    crate::jobs::recover_expired(project).map_err(|error| {
        OrchestrationError(format!(
            "job recovery failed before advancing plan {plan_id}: {error}"
        ))
    })?;
    // Tasks deferred earlier in this pass are skipped on later iterations:
    // a deferral blocks only its own task, and tasks behind a
    // transiently-blocked head must still get their chance in the same pass.
    let mut skipped: Vec<String> = Vec::new();
    for _ in 0..=load_plan(project, plan_id)?.map_or(0, |plan| plan.tasks.len()) {
        let plan = synchronize_plan(project, plan_id)?;
        // Triage linked tasks that sync cannot move: a `Queued` task whose
        // job row never materialized goes back to `Planned` so the same
        // attempt re-dispatches onto its deterministic identity; anything
        // ambiguous (work may have started) fails closed instead. Triage
        // writes, so the plan is reloaded before any dispatch decision —
        // deciding from the pre-triage snapshot would strand reset tasks.
        triage_linked_tasks(project, plan_id)?;
        // G2: authorize retries before the terminal-state check, so a
        // retryable failure revives the plan (`Failed` → `Retrying`) instead
        // of halting the driver. Authorization consumes no budget — the
        // dispatch claim mints the attempt number atomically.
        let retried = authorize_retries(project, plan_id)?;
        outcome.retried.extend(retried);
        let plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        if project.manifest.project_id != plan.project_id {
            return Err(OrchestrationError(format!(
                "plan {plan_id} does not belong to this project"
            )));
        }
        outcome.plan_state = plan.state.as_str().to_string();
        // A cancelled or completed plan never dispatches again. A failed
        // plan still dispatches tasks no failure touches (G2-6.H: an
        // independent branch stays schedulable while the failed branch
        // reports honestly); with nothing dispatchable the selection below
        // returns anyway. Authorization above already revived every
        // retryable failure, so a still-`Failed` plan holds only terminal
        // failures.
        if plan.state.is_terminal() && plan.state != TaskState::Failed {
            return Ok(outcome);
        }
        let Some(next) = plan
            .order()
            .into_iter()
            .filter(|task| task.state == TaskState::Planned || task.state == TaskState::Retrying)
            .filter(|task| !skipped.iter().any(|skipped_id| skipped_id == &task.task_id))
            .filter(|task| {
                task.depends_on.iter().all(|dependency| {
                    plan.tasks.iter().any(|other| {
                        &other.task_id == dependency && other.state == TaskState::Completed
                    })
                })
            })
            .find(|task| task.has_job_path())
            .map(|task| task.task_id.clone())
        else {
            return Ok(outcome);
        };
        match dispatch_task(project, plan_id, &next, ctx)? {
            DispatchResult::Dispatched { .. } => {
                outcome.dispatched.push(next);
            }
            DispatchResult::Deferred { reason } => {
                outcome.deferred.push((next.clone(), reason));
                // A deferral blocks only this task: record it and keep the
                // pass going so eligible tasks behind it still dispatch.
                // The skip-set keeps the pass bounded — a task deferred
                // once is not reconsidered until the next invocation.
                skipped.push(next);
            }
            DispatchResult::Failed { .. } => {
                // Terminal for this branch; reload on the next pass.
                return Ok(outcome);
            }
        }
    }
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    outcome.plan_state = plan.state.as_str().to_string();
    Ok(outcome)
}

#[derive(Clone, Debug)]
enum DispatchResult {
    Dispatched { job_id: String },
    Deferred { reason: String },
    Failed { reason: String },
}

/// Dispatch one eligible task: claim (TX1) → canonical creation with the
/// deterministic job id → verify linkage (read-only TX2).
fn dispatch_task(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    ctx: &DispatchContext<'_>,
) -> Result<DispatchResult, OrchestrationError> {
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    let task = plan.task(task_id).ok_or_else(|| {
        OrchestrationError(format!("{task_id} is not part of plan {plan_id}"))
    })?;
    // Eligibility mirrors `next_ready` plus driver-constructability. Anything
    // the driver cannot build an input for is deferred, never failed: the
    // plan may still become dispatchable later (e.g. a capability G-later
    // wires up), and a deferral consumes no attempt budget.
    let input = match build_task_input(project, &plan, task, ctx)? {
        TaskInput::Ready(input) => input,
        TaskInput::Deferred(reason) => return Ok(DispatchResult::Deferred { reason }),
    };
    // G2 retry path: a `Retrying` task carries its superseded attempt as
    // linkage, which the claim verifies (terminal, matching id) before
    // minting the new attempt number. Fresh tasks pass nothing.
    let expected_old = if task.state == TaskState::Retrying {
        task.job_id.as_deref()
    } else {
        None
    };
    let claim = claim_task_for_dispatch(project, task_id, plan_id, expected_old)?;
    let job_id = match claim {
        TaskClaim::Won { job_id, .. } => job_id,
        TaskClaim::AlreadyLinked { job_id } => {
            return reconcile_linked_job(project, plan_id, task_id, &job_id);
        }
        TaskClaim::Ineligible { state } => {
            return ineligible_task(project, plan_id, task_id, &state);
        }
    };
    // Test-only: the composition point a cancellation can land on after the
    // claim and before the row exists — the window the cancellation snapshot
    // cannot see, and the one the ownership re-check below exists to close.
    #[cfg(test)]
    run_dispatch_hook(project, plan_id);
    // Everything below may fail; the compensation resets the claim so the
    // same attempt can be retried (same deterministic id) or, on an
    // exhausted budget, the task fails honestly instead of stranding.
    let outcome = (|| -> Result<DispatchResult, OrchestrationError> {
        let created = create_task_job(project, &input, &job_id, ctx)?;
        if created.job_id != job_id {
            // Canonical creation must honor the predetermined identity; any
            // other id means the linkage is not the one the claim authorized.
            return Err(OrchestrationError(format!(
                "creation returned unexpected job {}; expected the claimed identity",
                created.job_id
            )));
        }
        verify_linkage(project, plan_id, task_id, &job_id)?;
        Ok(DispatchResult::Dispatched { job_id: job_id.clone() })
    })();
    match outcome {
        Ok(done) => {
            // A cancellation can commit after the claim but before this row
            // existed: its snapshot joins `jobs`, so it has nothing to
            // cancel, and the row created here would run under a plan that
            // no longer owns it. Re-read ownership now that the row exists.
            if let Some(reason) = release_cancelled_dispatch(project, plan_id, task_id, &job_id)? {
                return Ok(DispatchResult::Deferred { reason });
            }
            Ok(done)
        }
        Err(error) => compensate_claim(project, plan_id, task_id, &job_id, &error, &input),
    }
}

/// A claim that did not win: distinguish a lost race (defer; the winner's
/// linkage reconciles on the next pass) from a spent budget (fail the task
/// with its last recorded reason so dependants cancel honestly).
fn ineligible_task(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    state: &str,
) -> Result<DispatchResult, OrchestrationError> {
    if state == "budget-exhausted" {
        let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        let versions = task_versions(&plan);
        let detail = plan
            .task(task_id)
            .and_then(|task| task.error_detail.clone())
            .unwrap_or_else(|| "dispatch budget exhausted".to_string());
        // A concurrent transition may own the row now: the failure is recorded
        // only over the state this decision was made from.
        if !record_failure_fenced(
            project,
            &mut plan,
            task_id,
            classify_failure(&detail),
            &detail,
            &versions,
        )? {
            return Ok(DispatchResult::Deferred {
                reason: format!(
                    "task {task_id} changed concurrently before its exhausted budget was recorded; the next pass re-evaluates it"
                ),
            });
        }
        return Ok(DispatchResult::Failed {
            reason: detail,
        });
    }
    Ok(DispatchResult::Deferred {
        reason: format!("task not dispatchable from state {state}"),
    })
}

/// Canonical job input for one task, or a deferral reason.
#[derive(Clone, Debug)]
enum TaskInput {
    Ready(BuiltInput),
    Deferred(String),
}

#[derive(Clone, Debug)]
struct BuiltInput {
    capability: TaskCapability,
    provider_id: String,
    prompt: String,
    checkpoint: Option<String>,
    source_asset_id: Option<String>,
    mode_is_image_to_3d: bool,
}

/// Resolve what a task needs before its claim: provider binding, prompt or
/// source asset, checkpoint. Pure reads — no state changes, no budget spent.
fn build_task_input(
    project: &ProjectState,
    plan: &ExecutionPlan,
    task: &PlanTask,
    ctx: &DispatchContext<'_>,
) -> Result<TaskInput, OrchestrationError> {
    let _ = ctx;
    match task.capability {
        TaskCapability::Image => {
            let provider = task.provider_id.clone().unwrap_or_else(|| {
                crate::image_generation::PROVIDER_ID.to_string()
            });
            // Autonomous dispatch only covers the local engine: cloud
            // adapters need interactive credential/consent flows owned by the
            // dashboard command path. Anything else fails closed here.
            if provider != crate::image_generation::PROVIDER_ID {
                return Ok(TaskInput::Deferred(format!(
                    "image dispatch supports the local provider only, not {provider}"
                )));
            }
            Ok(TaskInput::Ready(BuiltInput {
                capability: task.capability,
                provider_id: provider,
                prompt: plan.goal.clone(),
                checkpoint: task.model.clone(),
                source_asset_id: None,
                mode_is_image_to_3d: false,
            }))
        }
        TaskCapability::Model3d => {
            let provider = task.provider_id.clone().unwrap_or_else(|| {
                crate::hunyuan_generation::HUNYUAN_PROVIDER_ID.to_string()
            });
            if provider != crate::hunyuan_generation::HUNYUAN_PROVIDER_ID {
                return Ok(TaskInput::Deferred(format!(
                    "3D dispatch supports the Hunyuan provider only, not {provider}"
                )));
            }
            // A concept-image dependency means image-to-3D from that task's
            // validated output; otherwise text-to-3D from the plan goal.
            let mut source_asset_id = None;
            let mut mode_is_image_to_3d = false;
            for dependency in &task.depends_on {
                let Some(upstream) = plan.task(dependency) else {
                    continue;
                };
                if upstream.capability != TaskCapability::Image
                    || upstream.state != TaskState::Completed
                {
                    continue;
                }
                let Some(upstream_job) = upstream.job_id.as_deref() else {
                    continue;
                };
                match task_output_asset(project, upstream_job)? {
                    Some(asset_id) => {
                        source_asset_id = Some(asset_id);
                        mode_is_image_to_3d = true;
                    }
                    None => {}
                }
            }
            if !task.depends_on.is_empty() && !mode_is_image_to_3d {
                return Ok(TaskInput::Deferred(format!(
                    "3D task depends on upstream output that has no validated asset yet"
                )));
            }
            Ok(TaskInput::Ready(BuiltInput {
                capability: task.capability,
                provider_id: provider,
                prompt: plan.goal.clone(),
                checkpoint: None,
                source_asset_id,
                mode_is_image_to_3d,
            }))
        }
        TaskCapability::Mesh => {
            // Mesh processing consumes the completed 3D task's validated
            // master. Profile/quality are canonical G1 defaults (the plan
            // carries no processing parameters yet; parameterized packs are
            // G3 scope) — documented, not inferred per task.
            let mut source_asset_id = None;
            for dependency in &task.depends_on {
                let Some(upstream) = plan.task(dependency) else {
                    continue;
                };
                if upstream.state != TaskState::Completed {
                    continue;
                }
                if let Some(upstream_job) = upstream.job_id.as_deref() {
                    if let Some(asset_id) = task_output_asset(project, upstream_job)? {
                        source_asset_id = Some(asset_id);
                        break;
                    }
                }
            }
            let Some(source_asset_id) = source_asset_id else {
                return Ok(TaskInput::Deferred(format!(
                    "mesh task has no completed upstream validated output yet"
                )));
            };
            Ok(TaskInput::Ready(BuiltInput {
                capability: task.capability,
                provider_id: task
                    .provider_id
                    .clone()
                    .unwrap_or_else(|| crate::provider_readiness::BLENDER_PROVIDER_ID.to_string()),
                prompt: plan.goal.clone(),
                checkpoint: None,
                source_asset_id: Some(source_asset_id),
                mode_is_image_to_3d: false,
            }))
        }
        _ => Ok(TaskInput::Deferred(format!(
            "capability {} has no G1 autonomous dispatch path",
            task.capability.as_str()
        ))),
    }
}

/// The validated output asset of a completed job, if the job registered one.
/// Reads the canonical provenance (generating job id) and confirms the
/// asset row still exists: a dangling reference resolves to nothing rather
/// than to an unrelated file.
fn task_output_asset(
    project: &ProjectState,
    job_id: &str,
) -> Result<Option<String>, OrchestrationError> {
    let found: Option<(String, String)> = project.with_db(|db| {
        let asset_id: Option<String> = db
            .query_row(
                "SELECT asset_id FROM asset_provenance WHERE generating_job_id=?1 LIMIT 1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(asset_id) = asset_id else {
            return Ok(None);
        };
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT asset_id, project_id FROM assets WHERE asset_id=?1",
                rusqlite::params![asset_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row)
    })?;
    let Some((asset_id, owner)) = found else {
        return Ok(None);
    };
    if owner != project.manifest.project_id {
        return Ok(None);
    }
    Ok(Some(asset_id))
}

/// Create the job through its canonical creation path with the claimed
/// deterministic identity. Every gate (evidence, admission, VRAM,
/// single-flight, validation) runs exactly as in dashboard creation — the
/// only difference is the predetermined id, which turns the crash window
/// into a reconcilable state instead of an orphan.
fn create_task_job(
    project: &ProjectState,
    input: &BuiltInput,
    job_id: &str,
    ctx: &DispatchContext<'_>,
) -> Result<crate::jobs::JobInfo, OrchestrationError> {
    let job_uuid = uuid::Uuid::parse_str(job_id).map_err(|_| {
        OrchestrationError(format!("claimed job id {job_id} is not a valid identity"))
    })?;
    let result = match input.capability {
        TaskCapability::Image => {
            let evidence = crate::provider_readiness::verify_a1111(
                ctx.image_config,
                input.checkpoint.as_deref(),
            );
            let request = crate::image_generation::ImageGenerationRequest {
                schema_version: 1,
                prompt: input.prompt.clone(),
                negative_prompt: None,
                width: 512,
                height: 512,
                seed: None,
                steps: 20,
                guidance: 7.0,
                output_count: 1,
                checkpoint: input.checkpoint.clone(),
                intent: crate::image_generation::ImageIntent::ConceptArt,
            };
            crate::jobs::create_image_generation_with_id(
                project,
                ctx.registry,
                ctx.snapshot,
                crate::jobs::CreateImageGenerationJobInput {
                    provider_id: Some(input.provider_id.clone()),
                    request,
                },
                &evidence,
                ctx.image_config,
                job_uuid,
                None,
            )
            .map(|result| result.job)
            .map_err(|error| OrchestrationError(error.to_string()))?
        }
        TaskCapability::Model3d => {
            let (mode, source_asset_id) = if input.mode_is_image_to_3d {
                let Some(source) = input.source_asset_id.clone() else {
                    return Err(OrchestrationError(
                        "image-to-3D dispatch without a resolved source asset".into(),
                    ));
                };
                (
                    crate::hunyuan_generation::HunyuanMode::ImageTo3d,
                    Some(source),
                )
            } else {
                (crate::hunyuan_generation::HunyuanMode::TextTo3d, None)
            };
            let request = crate::hunyuan_generation::HunyuanGenerationRequest {
                schema_version: 1,
                mode,
                prompt: input.prompt.clone(),
                negative_prompt: None,
                source_asset_id,
                profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.to_string(),
                quality: "standard".into(),
                seed: None,
                output_format: "glb".into(),
                generate_texture: Some(true),
            };
            crate::jobs::create_hunyuan_generation_with_id(
                project,
                ctx.registry,
                ctx.snapshot,
                crate::jobs::CreateHunyuanGenerationJobInput {
                    provider_id: Some(input.provider_id.clone()),
                    request,
                },
                job_uuid,
                None,
            )
            .map(|result| result.job)
            .map_err(|error| OrchestrationError(error.to_string()))?
        }
        TaskCapability::Mesh => {
            let Some(source_asset_id) = input.source_asset_id.clone() else {
                return Err(OrchestrationError(
                    "mesh dispatch without a resolved source asset".into(),
                ));
            };
            crate::jobs::create_model3d_processing_with_id(
                project,
                ctx.registry,
                ctx.snapshot,
                crate::jobs::CreateModel3dProcessingJobInput {
                    schema_version: 1,
                    source_asset_id,
                    profile: "generic".into(),
                    quality: "master".into(),
                    provider_id: Some(input.provider_id.clone()),
                },
                ctx.blender_manual_executable.as_deref(),
                job_uuid,
                None,
            )
            .map(|result| result.job)
            .map_err(|error| OrchestrationError(error.to_string()))?
        }
        _ => {
            return Err(OrchestrationError(format!(
                "capability {} has no G1 autonomous dispatch path",
                input.capability.as_str()
            )));
        }
    };
    Ok(result)
}

/// Compare an optional expected string against a JSON value that may be a
/// string, null, or absent. Anything else (numbers, objects, arrays)
/// mismatches: a twin builds the identical payload shape, so a shape
/// difference is foreign evidence.
fn opt_str_eq(expected: &Option<String>, actual: Option<&serde_json::Value>) -> bool {
    match (expected, actual) {
        (None, None) => true,
        (None, Some(serde_json::Value::Null)) => true,
        (Some(want), Some(serde_json::Value::String(got))) => want == got,
        _ => false,
    }
}

/// The row's `job_type` must be work this task could have created: an exact
/// capability match, or the documented Model3d→Hunyuan equivalence. Reads
/// the persisted plan, never caller memory. Any load failure refuses.
fn row_type_compatible(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    row_type: &str,
) -> bool {
    let plan = match load_plan(project, plan_id) {
        Ok(Some(plan)) => plan,
        _ => return false,
    };
    let Some(task) = plan.task(task_id) else {
        return false;
    };
    task.capability.job_type().map(str::to_string).as_deref() == Some(row_type)
        || compatible_job_type(task.capability, row_type)
}

/// Semantic payload match: the surviving row must carry this dispatch's
/// own inputs (provider, prompt/checkpoint/source asset, mode). Version
/// and license drift are ignored — they describe the provider build, not
/// the requested work — but every work-defining field must agree, and any
/// unparseable or misshapen payload refuses. A concurrent twin builds the
/// identical payload from the identical inputs, so it always passes; a
/// planted row cannot pass without the full input preimage.
fn payload_matches_input(
    input: &BuiltInput,
    job_type: &str,
    payload_json: &str,
) -> bool {
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return false;
    };
    let Some(request) = payload.get("request") else {
        return false;
    };
    if payload.get("providerId").and_then(serde_json::Value::as_str) != Some(input.provider_id.as_str())
    {
        return false;
    }
    match input.capability {
        TaskCapability::Image => {
            if job_type != crate::image_generation::IMAGE_JOB_TYPE {
                return false;
            }
            request.get("prompt").and_then(serde_json::Value::as_str) == Some(input.prompt.as_str())
                && opt_str_eq(&input.checkpoint, request.get("checkpoint"))
        }
        TaskCapability::Model3d => {
            if job_type != crate::hunyuan_generation::HUNYUAN_JOB_TYPE {
                return false;
            }
            let mode_ok = request.get("mode").and_then(serde_json::Value::as_str)
                == Some(if input.mode_is_image_to_3d {
                    "image_to_3d"
                } else {
                    "text_to_3d"
                });
            mode_ok
                && request.get("prompt").and_then(serde_json::Value::as_str)
                    == Some(input.prompt.as_str())
                && opt_str_eq(&input.source_asset_id, request.get("sourceAssetId"))
        }
        TaskCapability::Mesh => {
            if job_type != crate::jobs::MODEL3D_PROCESSING_JOB_TYPE {
                return false;
            }
            opt_str_eq(&input.source_asset_id, request.get("sourceAssetId"))
        }
        _ => false,
    }
}

/// Undo a claim whose creation was refused: return the task to `Planned`
/// with the linkage cleared AND the claim's attempt rewound. A refused
/// creation never reached a provider, so it must not consume execution
/// budget: `attempts` counts jobs actually created, and recovery of a
/// refused (or crashed-before-creation) claim reuses the same identity.
/// A persistently refused task therefore stays `Deferred` with its reason
/// visible on every pass instead of failing spuriously — failure comes
/// from classified execution results or an explicitly spent budget, never
/// from a busy provider. The pre-existing attempts>=max rail below only
/// fires when the budget was spent out of band (e.g. lowered limits).
///
/// CollisionGate (post-G2 audit): a row already owns the claimed id. A
/// deterministic id alone proves nothing about the row — the id is a
/// one-way hash, and the jobs table persists no plan/task identity — so
/// adoption requires every check below, not merely a primary-key
/// conflict:
///
/// 1. The task still names this exact job (its claim is intact).
/// 2. The id re-derives from this task's *persisted* attempt number
///    (`task_attempt_job_id(plan, task, attempts)`), binding row to attempt.
/// 3. The row's `job_type` is compatible with the task capability.
/// 4. The row's payload semantically matches this dispatch's input
///    (provider, prompt/checkpoint/source asset) — a twin builds the
///    identical payload from the identical inputs; a planted row cannot
///    match without full preimage knowledge, and a mismatch fails closed.
///
/// A verified twin row adopts in any lifecycle state (a fast worker may
/// already have run it; sync then observes the truthful outcome — never a
/// duplicate execution). A row the task names but cannot verify fails
/// closed as `Permanent`, exactly as before. A row that materialized after
/// a foreign reset cleared the linkage defers with no state change, so the
/// next pass reclaims and converges.
fn compensate_claim(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    job_id: &str,
    error: &OrchestrationError,
    input: &BuiltInput,
) -> Result<DispatchResult, OrchestrationError> {
    let reason = error.0.clone();
    let row: Option<(String, String, String)> = project.with_db(|db| {
        db.query_row(
            "SELECT job_type, status, payload_json FROM jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
    })?;
    if let Some((row_type, row_status, row_payload)) = row {
        let task_row: Option<(Option<String>, i64)> = project.with_db(|db| {
            db.query_row(
                "SELECT job_id, attempts FROM orchestration_tasks WHERE task_id=?1",
                rusqlite::params![task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        let names_it = task_row
            .as_ref()
            .and_then(|(linked, _)| linked.as_deref())
            == Some(job_id);
        if !names_it {
            return Ok(DispatchResult::Deferred {
                reason: format!(
                    "job {job_id} materialized while the claim was reset; re-dispatch converges"
                ),
            });
        }
        let identity_binds = task_row
            .map(|(_, attempts)| {
                task_attempt_job_id(plan_id, task_id, attempts.max(0) as u32) == job_id
            })
            .unwrap_or(false);
        let verified = identity_binds
            && row_type_compatible(project, plan_id, task_id, &row_type)
            && payload_matches_input(input, &row_type, &row_payload);
        if verified {
            let _ = row_status;
            return reconcile_linked_job(project, plan_id, task_id, job_id);
        }
        // The task names a row that is not verifiably its own attempt: a
        // planted or foreign identity. Fail closed — never adopt, never
        // overwrite, never mutate the row.
        let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        let versions = task_versions(&plan);
        let detail = format!(
            "job identity {job_id} is already owned by an unverifiable row (type {row_type}, status {row_status}): {reason}"
        );
        if !record_failure_fenced(
            project,
            &mut plan,
            task_id,
            FailureKind::Permanent,
            &detail,
            &versions,
        )? {
            return Ok(DispatchResult::Deferred {
                reason: format!(
                    "task {task_id} changed concurrently while a foreign job identity was being recorded; the next pass re-evaluates it"
                ),
            });
        }
        return Ok(DispatchResult::Failed { reason: detail });
    }
    let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    project.with_db(|db| {
        db.execute(
            "UPDATE orchestration_tasks SET state='planned', job_id=NULL, attempts=CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END, error_detail=?1, updated_at_ms=?2 WHERE task_id=?3 AND state='queued' AND job_id=?4",
            rusqlite::params![reason, now_ms(), task_id, job_id],
        )
    })?;
    let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    // The budget rail reads the RELOADED task, not a pre-reset snapshot:
    // the reset above rewound the claim this call consumed, so judging a
    // stale count could fail a task whose persisted budget is intact.
    // (Unreachable through the driver today — a second reset cannot
    // interleave single-threaded — but the rail must still judge rows,
    // not memory, if the budget was changed out of band.)
    if let Some((attempts, max_attempts)) = plan
        .task(task_id)
        .map(|task| (task.attempts, task.max_attempts))
    {
        if attempts >= max_attempts {
            let versions = task_versions(&plan);
            if !record_failure_fenced(
                project,
                &mut plan,
                task_id,
                classify_failure(&reason),
                &reason,
                &versions,
            )? {
                return Ok(DispatchResult::Deferred {
                    reason: format!(
                        "task {task_id} changed concurrently before its exhausted budget was recorded; the next pass re-evaluates it"
                    ),
                });
            }
            return Ok(DispatchResult::Failed { reason });
        }
    }
    plan.recompute_state();
    plan.updated_at_ms = now_ms();
    save_plan(project, &plan)?;
    Ok(DispatchResult::Deferred { reason })
}

/// What triage decided about one linked task.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Triage {
    /// The linkage names a compatible existing row: adopt, do not create.
    Adopted,
    /// A `Queued` task whose row never materialized: linkage cleared, the
    /// same attempt may re-dispatch onto its deterministic identity.
    Reset,
    /// Ambiguous or incompatible linkage: the task was failed closed.
    Failed,
    /// The failure could not be recorded because a concurrent transition owns
    /// the row now: nothing was written, and the next pass re-derives the
    /// outcome from persisted state.
    Concurrent,
}

/// Inspect one task/job linkage against the rows. Shared by the claim-race
/// path and the per-pass triage so both enforce the same rule: compatible
/// rows are adopted, `Queued` tasks with no row reset, anything else fails
/// closed. Never creates a job, never silently adopts.
fn triage_linkage(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    job_id: &str,
    task_state: &str,
    expected_type: Option<&str>,
    capability: TaskCapability,
) -> Result<Triage, OrchestrationError> {
    let row: Option<(String, String)> = project.with_db(|db| {
        db.query_row(
            "SELECT job_id, job_type FROM jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    })?;
    let Some((_, job_type)) = row else {
        if task_state == TaskState::Queued.as_str() {
            // The crash happened after the claim with no job row: nothing
            // ever reached a provider. Reset the linkage AND rewind the
            // attempt the claim consumed, so recovery re-runs THE SAME
            // attempt (same deterministic identity, no double count) and
            // converges on one row; never invent a job here. This is the
            // Challenge-D guarantee: recovery of an attempt never mints a
            // second attempt number for it. (A creation refusal is
            // different: compensation there keeps the consumed attempt, so
            // a persistently unadmittable task burns its budget instead of
            // looping forever.)
            project.with_db(|db| {
                db.execute(
                    "UPDATE orchestration_tasks SET state='planned', job_id=NULL, attempts=CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END, error_detail=?1, updated_at_ms=?2 WHERE task_id=?3 AND state='queued' AND job_id=?4",
                    rusqlite::params![
                        format!("linked job {job_id} has no row; linkage reset for re-dispatch"),
                        now_ms(),
                        task_id,
                        job_id
                    ],
                )
            })?;
            return Ok(Triage::Reset);
        }
        // Work may have started (or the row was removed out of band):
        // re-dispatching could duplicate side effects, abandoning could
        // orphan them. Fail closed as non-retryable with the evidence
        // preserved; explicit retry (G2) may revisit it deliberately.
        let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        let versions = task_versions(&plan);
        let detail =
            format!("task links job {job_id} which has no row; manual reconciliation required");
        if !record_failure_fenced(
            project,
            &mut plan,
            task_id,
            FailureKind::Permanent,
            &detail,
            &versions,
        )? {
            return Ok(Triage::Concurrent);
        }
        return Ok(Triage::Failed);
    };
    // The linked row must name work this task could have created. A strict
    // type match is too narrow (Model3d tasks dispatch Hunyuan jobs by
    // design); the check is capability-compatibility instead.
    if Some(job_type.as_str()) != expected_type && !compatible_job_type(capability, &job_type)
    {
        let mut plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        let versions = task_versions(&plan);
        let detail = format!("task links job {job_id} of incompatible type {job_type}");
        if !record_failure_fenced(
            project,
            &mut plan,
            task_id,
            FailureKind::InvalidInput,
            &detail,
            &versions,
        )? {
            return Ok(Triage::Concurrent);
        }
        return Ok(Triage::Failed);
    }
    Ok(Triage::Adopted)
}

/// Per-pass recovery for tasks sync cannot move: tasks that already name a
/// job (claimed in this or a previous process) have their linkage verified.
/// Resets re-enter the dispatchable set on the next reload; failures are
/// already persisted. Never dispatches from here.
fn triage_linked_tasks(project: &ProjectState, plan_id: &str) -> Result<(), OrchestrationError> {
    let linked: Vec<(String, String, String, Option<String>, TaskCapability)> = {
        let plan = load_plan(project, plan_id)?.ok_or_else(|| {
            OrchestrationError(format!("no execution plan {plan_id}"))
        })?;
        plan.tasks
            .iter()
            .filter(|task| {
                task.job_id.is_some()
                    && matches!(
                        task.state,
                        TaskState::Queued | TaskState::Running | TaskState::Retrying
                    )
            })
            .map(|task| {
                (
                    task.task_id.clone(),
                    task.job_id.clone().unwrap_or_default(),
                    task.state.as_str().to_string(),
                    task.capability.job_type().map(str::to_string),
                    task.capability,
                )
            })
            .collect()
    };
    for (task_id, job_id, state, expected_type, capability) in linked {
        triage_linkage(
            project,
            plan_id,
            &task_id,
            &job_id,
            &state,
            expected_type.as_deref(),
            capability,
        )?;
    }
    Ok(())
}

/// Adopt a task whose linkage already names a live job: verify the row
/// exists, belongs to this project, names a compatible job type, and is in
/// a state the task can observe — then sync it in. Anything else fails the
/// task closed (never silently adopts, never creates a second job).
fn reconcile_linked_job(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    job_id: &str,
) -> Result<DispatchResult, OrchestrationError> {
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    let task = plan.task(task_id).ok_or_else(|| {
        OrchestrationError(format!("{task_id} is not part of plan {plan_id}"))
    })?;
    let expected_type = task.capability.job_type().map(str::to_string);
    let capability = task.capability;
    let state = task.state.as_str().to_string();
    match triage_linkage(
        project,
        plan_id,
        task_id,
        job_id,
        &state,
        expected_type.as_deref(),
        capability,
    )? {
        Triage::Adopted => Ok(DispatchResult::Dispatched {
            job_id: job_id.to_string(),
        }),
        Triage::Reset => Ok(DispatchResult::Deferred {
            reason: format!(
                "task {task_id} linked missing job {job_id}; linkage reset, re-dispatch converges"
            ),
        }),
        Triage::Failed => Ok(DispatchResult::Failed {
            reason: format!("task {task_id} linkage to {job_id} failed closed"),
        }),
        Triage::Concurrent => Ok(DispatchResult::Deferred {
            reason: format!(
                "task {task_id} changed concurrently while its linkage was being reconciled; the next pass re-evaluates it"
            ),
        }),
    }
}

/// Capability-to-job-type compatibility for adoption checks. `Model3d` tasks
/// dispatch Hunyuan jobs by design (the `model3d.generate` type has no
/// production creation path); every other capability must match exactly.
fn compatible_job_type(capability: TaskCapability, job_type: &str) -> bool {
    matches!(capability, TaskCapability::Model3d)
        && job_type == crate::hunyuan_generation::HUNYUAN_JOB_TYPE
}

/// Confirm the claimed linkage names the created row, read-only. Any
/// mismatch fails closed: the task keeps its claim (recovery reconciles),
/// but this dispatch reports failure instead of pretending success.
fn verify_linkage(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    job_id: &str,
) -> Result<(), OrchestrationError> {
    let plan = load_plan(project, plan_id)?.ok_or_else(|| {
        OrchestrationError(format!("no execution plan {plan_id}"))
    })?;
    let task = plan.task(task_id).ok_or_else(|| {
        OrchestrationError(format!("{task_id} is not part of plan {plan_id}"))
    })?;
    if task.job_id.as_deref() != Some(job_id) {
        return Err(OrchestrationError(format!(
            "task {task_id} no longer links the claimed job {job_id}"
        )));
    }
    let exists: bool = project.with_db(|db| {
        db.query_row(
            "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count == 1)
    })?;
    if !exists {
        return Err(OrchestrationError(format!(
            "claimed job {job_id} has no row; recovery re-dispatches it"
        )));
    }
    Ok(())
}

/// Reap a job whose plan released the task while the row was being created.
///
/// `cancel_plan` retires exactly the tasks that still link a live job, so a
/// task claimed before its row exists is invisible to that pass: the task is
/// cancelled, the caller has no job id to cancel, and the row this dispatch
/// is about to insert would be owned by no live plan — yet perfectly
/// runnable. That is the whole race, and it has exactly two orderings:
///
/// - The insert commits **before** the cancellation does: the cancellation's
///   own snapshot sees the row and cancels it through the normal live-job
///   path, so nothing is left to do here.
/// - The insert commits **after** the cancellation does: the task (or its
///   plan) is already `cancelled` in this read, and the freshly created row
///   is cancelled here.
///
/// The read happens after the insert committed, so whichever side committed
/// first, one of the two paths observes it. This writes no task state, so a
/// cancelled task can never be resurrected by a dispatch that lost the race;
/// a runnable job can never outlive the cancellation. A refused cancellation
/// is returned as an error rather than swallowed: the row is still live, so
/// the failure must reach the operator.
pub(crate) fn release_cancelled_dispatch(
    project: &ProjectState,
    plan_id: &str,
    task_id: &str,
    job_id: &str,
) -> Result<Option<String>, OrchestrationError> {
    let states: Option<(String, String)> = project.with_db(|db| {
        db.query_row(
            "SELECT t.state, p.state FROM orchestration_tasks t
             JOIN orchestration_plans p ON p.plan_id = t.plan_id
             WHERE t.plan_id=?1 AND t.task_id=?2",
            rusqlite::params![plan_id, task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    })?;
    // Missing rows mean no plan can confirm ownership of the work either.
    let released = match states {
        Some((task_state, plan_state)) => {
            task_state == TaskState::Cancelled.as_str()
                || plan_state == TaskState::Cancelled.as_str()
        }
        None => true,
    };
    if !released {
        return Ok(None);
    }
    crate::jobs::request_cancellation(project, job_id).map_err(|error| {
        OrchestrationError(format!(
            "created job {job_id} had to be cancelled because plan {plan_id} released task {task_id} during dispatch, but cancellation failed: {error}"
        ))
    })?;
    Ok(Some(format!(
        "plan {plan_id} released task {task_id} during dispatch; created job {job_id} was cancelled"
    )))
}

/// Stop every live job a cancelled task of `plan_id` still links.
///
/// A dispatch reaps the row it created when the plan released the task while
/// it ran, but that re-check is a single in-process moment: a crash between
/// the insert and the re-check, or a cancellation that failed transiently,
/// leaves a `queued` (or just-started `running`) row linked to a `cancelled`
/// task, and nothing in the plan lifecycle looked at it again.
///
/// This is the single recovery point for that state, derived only from rows
/// that already exist — no new table, no tombstone, no parallel cancel flag:
/// a task that is `cancelled` and a linked job that can still run. Terminal
/// jobs are never selected, so a completed or failed attempt is preserved;
/// a running job is only flagged once, so repeated passes stay quiet. Both are
/// idempotent: a queued row becomes `cancelled` on the first pass and simply
/// stops matching afterwards.
///
/// Returns the jobs it stopped. A refusal is not swallowed: every row is
/// attempted, and the failures are reported together so the caller can retry
/// (the next sync, cancel or recovery pass will) instead of seeing a success
/// it did not get.
pub fn reap_cancelled_plan_jobs(
    project: &ProjectState,
    plan_id: &str,
) -> Result<Vec<String>, OrchestrationError> {
    let linked: Vec<String> = project.with_db(|db| {
        let mut statement = db.prepare(
            "SELECT t.job_id FROM orchestration_tasks t JOIN jobs j ON j.job_id = t.job_id
             WHERE t.plan_id=?1 AND t.state='cancelled'
               AND (j.status='queued' OR (j.status='running' AND j.cancellation_requested=0))",
        )?;
        let mut rows = statement.query(rusqlite::params![plan_id])?;
        let mut linked = Vec::new();
        while let Some(row) = rows.next()? {
            linked.push(row.get::<_, String>(0)?);
        }
        Ok(linked)
    })?;
    let mut stopped = Vec::new();
    let mut failures = Vec::new();
    for job_id in linked {
        #[cfg(test)]
        if let Some(injected) = take_injected_reap_failure(&job_id) {
            failures.push(injected);
            continue;
        }
        match crate::jobs::request_cancellation(project, &job_id) {
            Ok(_) => stopped.push(job_id),
            Err(error) => failures.push(format!("{job_id}: {error}")),
        }
    }
    if !failures.is_empty() {
        return Err(OrchestrationError(format!(
            "cancelled tasks of plan {plan_id} still link live jobs that could not be stopped: {}",
            failures.join("; ")
        )));
    }
    Ok(stopped)
}

/// [`reap_cancelled_plan_jobs`] for every plan of the open project.
///
/// The recovery scan (and the plan driver) work per project, not per plan, so
/// this finds the plans that actually hold such a job and sweeps only those.
/// The join on `orchestration_plans.project_id` keeps it inside the project:
/// a row that names another project is never touched.
pub fn recover_cancelled_plan_jobs(project: &ProjectState) -> Result<usize, OrchestrationError> {
    let project_id = project.manifest.project_id.clone();
    let plans: Vec<String> = project.with_db(|db| {
        let mut statement = db.prepare(
            "SELECT DISTINCT t.plan_id FROM orchestration_tasks t
             JOIN jobs j ON j.job_id = t.job_id
             JOIN orchestration_plans p ON p.plan_id = t.plan_id
             WHERE t.state='cancelled' AND p.project_id=?1
               AND (j.status='queued' OR (j.status='running' AND j.cancellation_requested=0))",
        )?;
        let mut rows = statement.query(rusqlite::params![project_id])?;
        let mut plans = Vec::new();
        while let Some(row) = rows.next()? {
            plans.push(row.get::<_, String>(0)?);
        }
        Ok(plans)
    })?;
    let mut stopped = 0;
    let mut failures = Vec::new();
    for plan_id in plans {
        match reap_cancelled_plan_jobs(project, &plan_id) {
            Ok(job_ids) => stopped += job_ids.len(),
            Err(error) => failures.push(error.0),
        }
    }
    if !failures.is_empty() {
        return Err(OrchestrationError(failures.join("; ")));
    }
    Ok(stopped)
}

#[cfg(test)]
thread_local! {
    /// Job id whose cancellation the next sweep must refuse, so the recovery
    /// path's error propagation and retry are testable without a seam in the
    /// production path.
    static REAP_FAILURE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Test-only: make the next sweep fail to cancel `job_id`.
#[cfg(test)]
pub(crate) fn inject_reap_failure(job_id: &str) {
    REAP_FAILURE.with(|slot| *slot.borrow_mut() = Some(job_id.to_string()));
}

#[cfg(test)]
thread_local! {
    /// One-shot hook run inside `dispatch_task`, after the canonical insert
    /// and before the cancellation re-check.
    static DISPATCH_HOOK: std::cell::Cell<Option<fn(&ProjectState, &str)>> =
        const { std::cell::Cell::new(None) };
}

/// Test-only: run `hook` once, at the dispatch composition point a plan
/// cancellation can land on (the job row exists; the plan has not been
/// re-read yet). This is the only deterministic way to interleave the two —
/// the alternative is a timing race — and a production build does not compile
/// it at all.
#[cfg(test)]
pub(crate) fn inject_dispatch_hook(hook: fn(&ProjectState, &str)) {
    DISPATCH_HOOK.with(|slot| slot.set(Some(hook)));
}

/// Test-only: drop any armed hook, so a test that aborted before its dispatch
/// cannot leave one armed for the next test on the same thread.
#[cfg(test)]
pub(crate) fn clear_dispatch_hook() {
    DISPATCH_HOOK.with(|slot| slot.set(None));
}

#[cfg(test)]
fn run_dispatch_hook(project: &ProjectState, plan_id: &str) {
    let hook = DISPATCH_HOOK.with(|slot| slot.take());
    if let Some(hook) = hook {
        hook(project, plan_id);
    }
}

#[cfg(test)]
fn take_injected_reap_failure(job_id: &str) -> Option<String> {
    REAP_FAILURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_deref() != Some(job_id) {
            return None;
        }
        slot.take();
        Some(format!("{job_id}: injected cancellation failure"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(capability: TaskCapability) -> RouteBinding {
        RouteBinding {
            capability,
            provider_id: Some("local.a1111".into()),
            model: None,
            basis: BindingBasis::FactoryMethod,
            reason: "Automatic1111 image generator: local AI".into(),
            alternatives: vec!["cloud.gemini".into()],
            decision_authority: DECISION_AUTHORITY.into(),
            readiness: None,
        }
    }

    #[test]
    fn material_and_mesh_requests_are_not_misclassified_as_generation() {
        assert_eq!(
            classify_goal("texture this model with a rusty metal material"),
            TaskCapability::Material
        );
        assert_eq!(
            classify_goal("retopologize the mesh and decimate it for LOD"),
            TaskCapability::Mesh
        );
        assert_eq!(
            classify_goal("generate an image of a neon street"),
            TaskCapability::Image
        );
    }

    #[test]
    fn a_3d_request_that_needs_a_concept_image_is_decomposed_with_a_dependency() {
        let plan = build_plan(
            "project-1",
            "create a 3d model from this concept image",
            &binding(TaskCapability::Model3d),
            1,
        );
        assert_eq!(plan.tasks.len(), 5);
        assert_eq!(plan.tasks[0].capability, TaskCapability::Image);
        assert_eq!(plan.tasks[1].capability, TaskCapability::Model3d);
        assert_eq!(
            plan.tasks[1].depends_on,
            vec![plan.tasks[0].task_id.clone()]
        );
        // The approval gate is present and waiting; it is never auto-completed.
        let quality = plan
            .tasks
            .iter()
            .find(|task| task.capability == TaskCapability::Quality)
            .expect("quality gate");
        assert_eq!(quality.state, TaskState::WaitingForApproval);
        assert_eq!(plan.state, TaskState::WaitingForApproval);
    }

    #[test]
    fn only_the_first_dependency_free_job_task_is_ready() {
        let plan = build_plan(
            "project-1",
            "create a 3d model from this concept image",
            &binding(TaskCapability::Model3d),
            1,
        );
        let ready = plan.next_ready();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].capability, TaskCapability::Image);
        assert!(first_job_task(&plan).is_some_and(|task| task.has_job_path()));
    }

    #[test]
    fn a_failed_upstream_task_cancels_dependents_and_preserves_completed_work() {
        let mut plan = build_plan(
            "project-1",
            "create a 3d model from this concept image",
            &binding(TaskCapability::Model3d),
            1,
        );
        plan.tasks[0].state = TaskState::Completed;
        let dependant = plan.tasks[1].task_id.clone();
        let mesh = plan.tasks[2].task_id.clone();
        let cancelled = plan.record_failure(
            &dependant,
            FailureKind::ProviderUnavailable,
            "Hunyuan3D is not installed",
        );
        assert!(cancelled.contains(&mesh));
        assert_eq!(plan.tasks[0].state, TaskState::Completed);
        assert_eq!(plan.state, TaskState::Failed);
    }

    #[test]
    fn a_retryable_failure_is_retried_within_its_budget_and_a_permanent_one_is_not() {
        let mut plan = build_plan("p", "generate an image of a crate", &binding(TaskCapability::Image), 1);
        let task_id = plan.tasks[0].task_id.clone();
        plan.record_failure(&task_id, FailureKind::Timeout, "generation timed out");
        assert!(plan.retry(&task_id).is_ok());
        assert_eq!(plan.task(&task_id).unwrap().attempts, 1);
        // Second retry uses the last attempt, the third is refused.
        plan.task_mut(&task_id).unwrap().state = TaskState::Failed;
        plan.task_mut(&task_id).unwrap().error_kind = Some(FailureKind::Timeout);
        assert!(plan.retry(&task_id).is_ok());
        plan.task_mut(&task_id).unwrap().state = TaskState::Failed;
        plan.task_mut(&task_id).unwrap().error_kind = Some(FailureKind::Timeout);
        assert!(plan.retry(&task_id).is_err());

        let mut plan = build_plan("p", "generate an image of a crate", &binding(TaskCapability::Image), 1);
        let task_id = plan.tasks[0].task_id.clone();
        plan.record_failure(&task_id, FailureKind::PermissionDenied, "approval required");
        assert!(plan.retry(&task_id).is_err());
    }

    #[test]
    fn failures_are_classified_by_their_real_cause() {
        assert_eq!(
            classify_failure("Automatic1111 is not listening on its API port"),
            FailureKind::ProviderUnavailable
        );
        assert_eq!(
            classify_failure("no checkpoint selected; start A1111 with --api"),
            FailureKind::ProviderMisconfigured
        );
        assert_eq!(
            classify_failure("image approval is required before the 3D handoff"),
            FailureKind::PermissionDenied
        );
        assert_eq!(
            classify_failure("GPU admission denied: VRAM budget exceeded"),
            FailureKind::ResourceDenied
        );
        assert_eq!(
            classify_failure("generation timed out after 300s"),
            FailureKind::Timeout
        );
        assert_eq!(
            classify_failure("prompt is empty"),
            FailureKind::InvalidInput
        );
    }

    #[test]
    fn mandatory_checks_can_never_be_bypassed() {
        for rule in ValidationRule::ALL.into_iter().filter(|rule| rule.is_mandatory()) {
            let decision = authorize_bypass(&BypassRequest {
                rule,
                reason: "convenience".into(),
                actor: "ui".into(),
            });
            assert!(matches!(
                decision,
                BypassDecision::Denied { .. }
            ));
        }
    }

    #[test]
    fn an_optional_bypass_needs_a_reason_and_an_actor_and_is_recorded() {
        let denied = authorize_bypass(&BypassRequest {
            rule: ValidationRule::PreferredModel,
            reason: "  ".into(),
            actor: "user".into(),
        });
        assert!(matches!(denied, BypassDecision::Denied { .. }));

        let allowed = authorize_bypass(&BypassRequest {
            rule: ValidationRule::PreferredModel,
            reason: "the preferred checkpoint is not installed".into(),
            actor: "local-user".into(),
        });
        match allowed {
            BypassDecision::Allowed(record) => {
                assert_eq!(record.rule, "preferred_model");
                assert_eq!(record.actor, "local-user");
            }
            BypassDecision::Denied { .. } => {
                panic!("an optional bypass with a reason must be allowed")
            }
        }
    }

    #[test]
    fn selection_gates_refuse_factory_and_model_candidates_without_evidence() {
        let factory = crate::creation_factory::route(
            "generate an image of a crate",
            crate::creation_factory::FactoryPolicy::default(),
            &[],
        );
        let image_config = crate::image_generation::ImageProviderConfig::default();
        let binding = bind(
            TaskCapability::Image,
            Some(&factory),
            None,
            factory_selection_gate(
                TaskCapability::Image,
                Some(&factory),
                &image_config,
                None,
                None,
            ),
        );
        // A disabled Automatic1111 endpoint has diagnostic status, not sealed
        // evidence, so the factory selection cannot bind.
        assert_eq!(binding.basis, BindingBasis::None);
        assert!(binding.provider_id.is_none());
        assert_eq!(binding.decision_authority, DECISION_AUTHORITY);
        assert!(binding.reason.contains("provider_misconfigured"));

        let choice = Choice {
            source: model_strategy::Source::Local,
            provider_id: "local.ollama".into(),
            model: "qwen2.5-coder:7b".into(),
            label: "Local Ollama coder".into(),
            reason: "offline fallback".into(),
        };
        let binding = bind(
            TaskCapability::Code,
            None,
            Some(&choice),
            model_selection_gate(TaskCapability::Code, Some(&choice), &image_config, None),
        );
        // Prompt generation has no probe, so even an offered model plan is an
        // explicit canonical refusal rather than a fallback assignment.
        assert_eq!(binding.basis, BindingBasis::None);
        assert!(binding.provider_id.is_none());
        assert!(binding.reason.contains("provider_readiness_unknown"));
    }

    #[test]
    fn every_capability_has_exactly_one_owning_agent() {
        for capability in TaskCapability::ALL {
            let owner = capability.agent();
            assert!(owner.owns(capability));
            let others = AgentRole::ALL
                .into_iter()
                .filter(|agent| *agent != owner && agent.owns(capability))
                .count();
            assert_eq!(others, 0, "{} has a second owner", capability.as_str());
        }
    }

    #[test]
    fn only_a_real_job_status_advances_a_task() {
        let mut plan = build_plan("p", "generate an image of a crate", &binding(TaskCapability::Image), 1);
        let task = &mut plan.tasks[0];
        assert!(!apply_job_status(task, "mystery", None));
        assert_eq!(task.state, TaskState::Planned);

        assert!(apply_job_status(task, "running", None));
        assert_eq!(task.state, TaskState::Running);
        assert!(task.started_at_ms.is_some());

        assert!(apply_job_status(task, "completed", None));
        assert_eq!(task.state, TaskState::Completed);
        assert!(task.finished_at_ms.is_some());

        // A late poll cannot rewrite completed work or resurrect it.
        assert!(!apply_job_status(task, "failed", Some("late failure")));
        assert_eq!(task.state, TaskState::Completed);
    }

    #[test]
    fn a_task_waiting_for_approval_is_never_advanced_by_a_job_status() {
        let mut plan = build_plan(
            "p",
            "review the exported model",
            &binding(TaskCapability::Quality),
            1,
        );
        let task = &mut plan.tasks[0];
        assert_eq!(task.state, TaskState::WaitingForApproval);
        for status in [
            "queued",
            "running",
            "completed",
            "succeeded",
            "failed",
            "cancelled",
        ] {
            assert!(
                !apply_job_status(task, status, Some("a late status")),
                "{status} must not move a task waiting for approval"
            );
            assert_eq!(task.state, TaskState::WaitingForApproval);
        }
        assert!(task.approved_by.is_none());
        assert!(task.approved_at_ms.is_none());
        assert!(task.finished_at_ms.is_none());
        assert!(task.error_kind.is_none());
        // `error_detail` is written only by the `Failed` arm; a refused
        // observation must leave the build-time `None` exactly in place.
        assert_eq!(task.error_detail, None);
    }

    #[test]
    fn a_non_approval_task_still_follows_its_job() {
        let mut plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
        let task = &mut plan.tasks[0];
        assert!(apply_job_status(task, "queued", None));
        assert_eq!(task.state, TaskState::Queued);
        assert!(apply_job_status(task, "running", None));
        assert_eq!(task.state, TaskState::Running);
        assert!(task.started_at_ms.is_some());
        assert!(apply_job_status(task, "completed", None));
        assert_eq!(task.state, TaskState::Completed);
        assert!(task.finished_at_ms.is_some());
    }

    #[test]
    fn a_failed_job_is_classified_and_a_failed_task_needs_an_explicit_retry() {
        let mut plan = build_plan("p", "generate an image of a crate", &binding(TaskCapability::Image), 1);
        let task = &mut plan.tasks[0];
        assert!(apply_job_status(task, "failed", Some("Automatic1111 is not listening")));
        assert_eq!(task.state, TaskState::Failed);
        assert_eq!(task.error_kind, Some(FailureKind::ProviderUnavailable));
        // A later poll saying it finished must not turn a failure into success.
        assert!(!apply_job_status(task, "completed", None));
        assert_eq!(task.state, TaskState::Failed);
    }

    #[test]
    fn submission_alone_never_completes_a_task() {
        let plan = build_plan("p", "generate an image of a crate", &binding(TaskCapability::Image), 1);
        assert_eq!(plan.tasks[0].state, TaskState::Planned);
        assert_ne!(plan.tasks[0].state, TaskState::Completed);
    }

    #[test]
    fn a_plan_with_a_missing_dependency_is_reported_instead_of_silently_ordered() {
        let mut plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
        plan.tasks[0].depends_on.push("missing-task".into());
        assert!(plan.has_dependency_cycle());
    }
}
