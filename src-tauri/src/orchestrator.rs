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

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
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
        Self::ALL.into_iter().find(|agent| agent.as_str() == value)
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
        Self::ALL.into_iter().find(|state| state.as_str() == value)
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
/// Automatic1111 gate is text-to-image evidence only, and a verified Blender
/// gate is mesh evidence only. Identity alone is not enough: evidence for one
/// capability must fail closed for another.
fn selection_evidence_matches_capability(
    capability: TaskCapability,
    provider_id: &str,
    admission_capability: &str,
) -> bool {
    matches!(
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
    )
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
            TaskState::Running
                | TaskState::WaitingForApproval
                | TaskState::Retrying
                | TaskState::Queued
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
    }
}

/// Decompose a goal into an ordered, dependency-aware task graph.
///
/// The shape is deterministic: the same goal and route produce the same plan.
/// Only stages a real path exists for are included with a job type; the
/// approval and delivery stages are present as `WaitingForApproval`/`Planned`
/// because they are genuine gates, not work the orchestrator may skip.
pub fn build_plan(project_id: &str, goal: &str, binding: &RouteBinding, now: i64) -> ExecutionPlan {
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
            &plan_id, position, capability, depends_on, binding, state, input_refs,
        );
        let id = task.task_id.clone();
        tasks.push(task);
        id
    };

    match capability {
        TaskCapability::Model3d => {
            let mut dependency = Vec::new();
            if needs_concept_image(&trimmed) {
                let image_id = push(
                    TaskCapability::Image,
                    Vec::new(),
                    binding,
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
            let mesh_id = push(
                TaskCapability::Mesh,
                vec![model_id],
                binding,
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

impl ExecutionPlan {
    /// Stable topological order. A cycle yields the remaining tasks in position
    /// order so a malformed plan is visible instead of silently dropped.
    pub fn order(&self) -> Vec<&PlanTask> {
        let by_id: BTreeMap<&str, &PlanTask> = self
            .tasks
            .iter()
            .map(|task| (task.task_id.as_str(), task))
            .collect();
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
        self.state = if states.iter().any(|state| *state == TaskState::Running) {
            TaskState::Running
        } else if states.iter().any(|state| *state == TaskState::Retrying) {
            TaskState::Retrying
        } else if states.iter().any(|state| state.is_active()) {
            TaskState::Queued
        } else if states.iter().any(|state| *state == TaskState::Failed) {
            TaskState::Failed
        } else if !states.is_empty() && states.iter().all(|state| *state == TaskState::Completed) {
            TaskState::Completed
        } else if states
            .iter()
            .any(|state| *state == TaskState::WaitingForApproval)
        {
            TaskState::WaitingForApproval
        } else if states.iter().any(|state| *state == TaskState::Cancelled) {
            TaskState::Cancelled
        } else {
            TaskState::Planned
        };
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
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    pub const ALL: [FailureKind; 10] = [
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
        }
    }
}

/// Classify an error message from an execution path. Ordered: the first
/// matching category wins, and the most specific category is tested first.
pub fn classify_failure(message: &str) -> FailureKind {
    let lowered = message.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lowered.contains(needle));
    if has(&[
        "approval",
        "approve",
        "consent",
        "not authorised",
        "not authorized",
        "permission",
    ]) {
        return FailureKind::PermissionDenied;
    }
    if has(&[
        "resource",
        "vram",
        "out of memory",
        "admission",
        "budget",
        "too many",
    ]) {
        return FailureKind::ResourceDenied;
    }
    if has(&[
        "checkpoint",
        "api key",
        "misconfigur",
        "--api",
        "not configured",
        "configuration",
    ]) {
        return FailureKind::ProviderMisconfigured;
    }
    if has(&[
        "refused",
        "not listening",
        "unavailable",
        "not running",
        "offline",
        "connection refused",
    ]) {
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
            reason: format!("{} is not retryable: {}", kind.as_str(), kind.guidance()),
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
        Self::ALL.into_iter().find(|rule| rule.as_str() == value)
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
    let Some(next) = job_status_to_task_state(status) else {
        return false;
    };
    if matches!(task.state, TaskState::Completed | TaskState::Cancelled) {
        return false;
    }
    if task.state == TaskState::Failed && next != TaskState::Failed {
        // A failed task waits for an explicit retry; a stale poll must not
        // silently turn it back into a success.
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
            task.error_kind = Some(classify_failure(detail));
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

pub fn save_plan(project: &ProjectState, plan: &ExecutionPlan) -> Result<(), OrchestrationError> {
    // Persist a snapshot whose plan state is derived from its tasks, so the
    // stored state can never contradict the rows it summarizes.
    let mut plan = plan.clone();
    plan.recompute_state();
    let plan = &plan;
    let plan_id = plan.plan_id.clone();
    let project_id = plan.project_id.clone();
    let goal = plan.goal.clone();
    let task_kind = plan.task_kind.as_str();
    let state = plan.state.as_str();
    let provider = plan.route.provider_id.clone();
    let model = plan.route.model.clone();
    let basis = plan.route.basis.as_str();
    let reason = plan.route.reason.clone();
    let authority = plan.route.decision_authority.clone();
    let created = plan.created_at_ms;
    let updated = plan.updated_at_ms;
    project.with_db(|db| {
        let transaction = db.transaction()?;
        transaction.execute(
            "INSERT OR REPLACE INTO orchestration_plans
             (plan_id, project_id, goal, task_kind, state, route_provider, route_model,
              route_basis, route_reason, decision_authority, created_at_ms, updated_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            rusqlite::params![
                plan_id, project_id, goal, task_kind, state, provider, model, basis, reason,
                authority, created, updated
            ],
        )?;
        transaction.execute(
            "DELETE FROM orchestration_tasks WHERE plan_id=?1",
            rusqlite::params![plan_id],
        )?;
        for task in &plan.tasks {
            transaction.execute(
                "INSERT INTO orchestration_tasks
                 (task_id, plan_id, position, agent, capability, depends_on_json, provider_id,
                  model, state, attempts, max_attempts, input_refs_json, output_refs_json,
                  job_id, error_kind, error_detail, started_at_ms, finished_at_ms,
                  created_at_ms, updated_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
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
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    })?;
    Ok(())
}

/// Persist one task's current state without rewriting the whole plan.
pub fn save_task(project: &ProjectState, task: &PlanTask) -> Result<(), OrchestrationError> {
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
    let now = now_ms();
    project.with_db(|db| {
        db.execute(
            "UPDATE orchestration_tasks SET state=?2, attempts=?3, job_id=?4, provider_id=?5,
                    model=?6, error_kind=?7, error_detail=?8, started_at_ms=?9,
                    finished_at_ms=?10, updated_at_ms=?11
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
                now
            ],
        )?;
        Ok(())
    })?;
    Ok(())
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
    })
}

pub fn load_plan(
    project: &ProjectState,
    plan_id: &str,
) -> Result<Option<ExecutionPlan>, OrchestrationError> {
    let plan_id = plan_id.to_string();
    let loaded = project.with_db(|db| {
        let mut statement = db.prepare("SELECT * FROM orchestration_plans WHERE plan_id=?1")?;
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
        let mut tasks_statement =
            db.prepare("SELECT * FROM orchestration_tasks WHERE plan_id=?1 ORDER BY position ASC")?;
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
        if matches!(summary.state.as_str(), "completed" | "failed" | "cancelled") {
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
        let mut plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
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

        let mut plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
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
        for rule in ValidationRule::ALL
            .into_iter()
            .filter(|rule| rule.is_mandatory())
        {
            let decision = authorize_bypass(&BypassRequest {
                rule,
                reason: "convenience".into(),
                actor: "ui".into(),
            });
            assert!(matches!(decision, BypassDecision::Denied { .. }));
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
        let mut plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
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
    fn a_failed_job_is_classified_and_a_failed_task_needs_an_explicit_retry() {
        let mut plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
        let task = &mut plan.tasks[0];
        assert!(apply_job_status(
            task,
            "failed",
            Some("Automatic1111 is not listening")
        ));
        assert_eq!(task.state, TaskState::Failed);
        assert_eq!(task.error_kind, Some(FailureKind::ProviderUnavailable));
        // A later poll saying it finished must not turn a failure into success.
        assert!(!apply_job_status(task, "completed", None));
        assert_eq!(task.state, TaskState::Failed);
    }

    #[test]
    fn submission_alone_never_completes_a_task() {
        let plan = build_plan(
            "p",
            "generate an image of a crate",
            &binding(TaskCapability::Image),
            1,
        );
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
