//! Phase 2A.13 — Smart Brain routing foundation.
//!
//! One pure decision layer answers: *for this task and these requirements,
//! which provider/model does NEXORA recommend, and why?* It is deliberately a
//! function over already-gathered evidence — the capability registry's
//! eligibility, the model registry's compatibility claims, the 2A.11 resource
//! admission and the provider's own availability rung — so every rule is
//! testable without a network, an engine or an inference run.
//!
//! Nothing here creates a job, starts an engine, loads or downloads a model,
//! switches a provider, spends credit or executes the recommendation. A
//! recommendation is text plus evidence; the user still decides.
//!
//! ## Evidence ladder (never collapsed)
//!
//! `configured` → provider is registered and enabled. `discovered` → the
//! provider listed the model. `compatible` → a compatibility claim supports
//! this capability. `installed`/`available` → the registry's own tri-state
//! facts. `reachable`/`authenticated`/`tested` → the provider's availability
//! rung. `admissible` → the 2A.11 admission decision. `recommended` → this
//! module's ordering. Each stage is a separate field; a lower rung never
//! stands in for a higher one.
//!
//! ## Score semantics
//!
//! `total = 3 × compatibility + 2 × availability + 2 × admission + preference`
//!
//! * compatibility ∈ 0..4 — `Verified` 4 · `ProviderVerified` 3 ·
//!   `ConfigurationVerified`/`WorkflowVerified` 3 · `Discovered` 2 ·
//!   `Estimated` 1 · `Unknown`/absent 0.
//! * availability ∈ 0..3 — `Tested` 3 · `Authenticated` 2 · `Reachable` 1 ·
//!   `Configured` 0 · absent 0.
//! * admission ∈ 0..3 — `Safe` 3 · `SafeWithWarning` 2 · `Unknown` /
//!   `WaitForResources` / `AlreadyRunning` 1 · `Blocked`/`Unsupported` is a
//!   hard filter and never scores.
//! * preference ∈ 0..2 — +1 explicit provider match, +1 explicit model match.
//!   Quality/speed/cost preferences add nothing without evidence; they only
//!   break ties among candidates whose evidence exists.
//!
//! Missing evidence contributes zero and is listed in `missing_evidence`, so
//! an unmeasured candidate can never overtake a measured one. Hard blockers
//! (unsupported task, disabled provider, user-forbidden region, refused gate,
//! missing required feature) remove a candidate from ranking entirely.
//!
//! Ties break deterministically: total, availability, admission, known model,
//! local-before-cloud when the user expressed no cloud preference, then
//! provider id and registry id.

use crate::capability_registry::{CapabilityStatus, EligibilityState};
use crate::model_registry::CompatibilityEvidence;
use crate::providers::{AvailabilityStage, Capability};
use crate::resource_pressure::AdmissionState;
use crate::routing_preferences::{RoutingPreferences, exclusion_detail, preference_detail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ROUTING_SCHEMA_VERSION: u32 = 1;

pub const ROUTING_ADVISORY: &str = "Recommendation only. NEXORA has not started an engine, loaded a model, spent credit or created a job.";

/// Task categories NEXORA can actually name. `Chat`/`Coding` are recognised so
/// the answer is honest, but their routing belongs to the existing LLM planner
/// and is not decided here. `ImageToImage` is recognised and reported as
/// unsupported: the A1111 integration only submits txt2img.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskCategory {
    Chat,
    Coding,
    TextToImage,
    ImageToImage,
    TextToVideo,
    ImageToVideo,
    TextTo3d,
    ImageTo3d,
    MeshProcessing,
    PromptGeneration,
}

impl TaskCategory {
    /// Every category the router knows, in a stable order. The explicit
    /// preference UI reads this so it can never offer an invented task.
    pub const ALL: [TaskCategory; 10] = [
        TaskCategory::Chat,
        TaskCategory::Coding,
        TaskCategory::TextToImage,
        TaskCategory::ImageToImage,
        TaskCategory::TextToVideo,
        TaskCategory::ImageToVideo,
        TaskCategory::TextTo3d,
        TaskCategory::ImageTo3d,
        TaskCategory::MeshProcessing,
        TaskCategory::PromptGeneration,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TaskCategory::Chat => "chat / reasoning",
            TaskCategory::Coding => "coding",
            TaskCategory::TextToImage => "text to image",
            TaskCategory::ImageToImage => "image to image",
            TaskCategory::TextToVideo => "text to video",
            TaskCategory::ImageToVideo => "image to video",
            TaskCategory::TextTo3d => "text to 3D",
            TaskCategory::ImageTo3d => "image to 3D",
            TaskCategory::MeshProcessing => "mesh processing",
            TaskCategory::PromptGeneration => "prompt generation",
        }
    }

    /// The capability this category needs from a provider. `None` means the
    /// category is recognised but not routed by this foundation.
    pub fn capability(self) -> Option<Capability> {
        match self {
            TaskCategory::TextToImage => Some(Capability::TextToImage),
            TaskCategory::ImageToImage => Some(Capability::ImageToImage),
            TaskCategory::TextToVideo => Some(Capability::TextToVideo),
            TaskCategory::ImageToVideo => Some(Capability::ImageToVideo),
            TaskCategory::TextTo3d => Some(Capability::HunyuanTextTo3d),
            TaskCategory::ImageTo3d => Some(Capability::HunyuanImageTo3d),
            TaskCategory::MeshProcessing => Some(Capability::MeshProcessing),
            TaskCategory::PromptGeneration => Some(Capability::PromptGeneration),
            TaskCategory::Chat | TaskCategory::Coding => None,
        }
    }

    /// Whether NEXORA has a job-creation command for the category today.
    /// Image-to-image does not; saying otherwise would be a lie in the UI.
    pub fn implemented(self) -> bool {
        !matches!(
            self,
            TaskCategory::ImageToImage | TaskCategory::Chat | TaskCategory::Coding
        )
    }

    fn not_implemented_reason(self) -> &'static str {
        match self {
            TaskCategory::ImageToImage => {
                "the A1111 integration only submits txt2img requests, so image-to-image cannot be routed yet"
            }
            TaskCategory::Chat | TaskCategory::Coding => {
                "chat and coding are routed by the existing LLM planner, not by this task router"
            }
            _ => "no job creation path exists for this task",
        }
    }
}

/// What the user asked for, before classification. Only this input may carry
/// free text; the decision itself keeps no prompt (just its length).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteIntent {
    /// An explicit category skips keyword inference entirely.
    pub category: Option<TaskCategory>,
    pub description: Option<String>,
    #[serde(default)]
    pub input_has_image: bool,
    #[serde(default)]
    pub input_has_video: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassificationConfidence {
    /// The caller named the category.
    Explicit,
    /// One keyword family matched the description.
    Inferred,
    /// Several families matched equally; the caller must choose.
    Ambiguous,
    /// Nothing could be determined.
    Missing,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Classification {
    pub category: Option<TaskCategory>,
    pub supported: bool,
    pub confidence: ClassificationConfidence,
    pub evidence: Vec<String>,
    pub alternatives: Vec<TaskCategory>,
    pub missing_information: Vec<String>,
    pub needs_clarification: bool,
}

const LEXICON: &[(TaskCategory, &[&str])] = &[
    (
        TaskCategory::ImageToImage,
        &["image to image", "img2img", "image-to-image", "inpaint"],
    ),
    (
        TaskCategory::ImageTo3d,
        &["image to 3d", "image-to-3d", "photo to 3d", "picture to 3d"],
    ),
    (
        TaskCategory::TextTo3d,
        &[
            "text to 3d",
            "text-to-3d",
            "generate a 3d",
            "3d model",
            "mesh",
        ],
    ),
    (
        TaskCategory::MeshProcessing,
        &[
            "clean up", "cleanup", "optimise", "optimize", "lod", "decimate",
        ],
    ),
    (
        TaskCategory::ImageToVideo,
        &["image to video", "image-to-video", "animate this"],
    ),
    (TaskCategory::TextToVideo, &["video", "animation", "clip"]),
    (
        TaskCategory::TextToImage,
        &["image", "picture", "art", "illustration", "render"],
    ),
    (
        TaskCategory::Coding,
        &["code", "refactor", "bug", "compile"],
    ),
    (
        TaskCategory::Chat,
        &["explain", "chat", "reason", "summarise", "summarize"],
    ),
];

/// Deterministic classification from an explicit category or from documented
/// keyword families. An equal top score is reported as ambiguous with the tied
/// categories rather than being resolved by guessing.
pub fn classify(intent: &RouteIntent) -> Classification {
    if let Some(category) = intent.category {
        return Classification {
            category: Some(category),
            supported: category.implemented(),
            confidence: ClassificationConfidence::Explicit,
            evidence: vec![format!("the caller named {}", category.label())],
            alternatives: Vec::new(),
            missing_information: Vec::new(),
            needs_clarification: false,
        };
    }
    let description = intent
        .description
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_lowercase();
    let mut matches: Vec<(TaskCategory, &str)> = Vec::new();
    for (category, phrases) in LEXICON {
        if let Some(phrase) = phrases.iter().find(|phrase| description.contains(**phrase)) {
            matches.push((*category, phrase));
        }
    }
    // Input modality is evidence too: it can only distinguish video/3D
    // variants that already appeared in the text.
    if intent.input_has_image {
        for (category, phrase) in matches.iter_mut() {
            if *category == TaskCategory::TextToVideo {
                *category = TaskCategory::ImageToVideo;
                *phrase = "the request carries an image";
            }
        }
    }
    {
        let mut seen: Vec<TaskCategory> = Vec::new();
        matches.retain(|(category, _)| {
            if seen.contains(category) {
                false
            } else {
                seen.push(*category);
                true
            }
        });
    }
    if intent.input_has_video && matches.is_empty() {
        return Classification {
            category: None,
            supported: false,
            confidence: ClassificationConfidence::Missing,
            evidence: vec!["video input is not a task NEXORA routes".into()],
            alternatives: Vec::new(),
            missing_information: vec!["describe the desired output".into()],
            needs_clarification: true,
        };
    }
    match matches.len() {
        0 => Classification {
            category: None,
            supported: false,
            confidence: ClassificationConfidence::Missing,
            evidence: vec!["the description matched no known task".into()],
            alternatives: Vec::new(),
            missing_information: vec![
                "say what should be produced (image, video, 3D, mesh cleanup)".into(),
            ],
            needs_clarification: true,
        },
        1 => {
            let (category, phrase) = matches[0];
            Classification {
                category: Some(category),
                supported: category.implemented(),
                confidence: ClassificationConfidence::Inferred,
                evidence: vec![format!("the description contains \"{phrase}\"")],
                alternatives: Vec::new(),
                missing_information: Vec::new(),
                needs_clarification: false,
            }
        }
        _ => {
            let mut categories: Vec<TaskCategory> =
                matches.iter().map(|(category, _)| *category).collect();
            categories.sort();
            categories.dedup();
            Classification {
                category: None,
                supported: false,
                confidence: ClassificationConfidence::Ambiguous,
                evidence: matches
                    .iter()
                    .map(|(category, phrase)| format!("{} via \"{phrase}\"", category.label()))
                    .collect(),
                alternatives: categories,
                missing_information: vec!["choose which of the matched tasks is meant".into()],
                needs_clarification: true,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preference {
    Higher,
    Balanced,
    Lower,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Privacy {
    LocalOnly,
    CloudAllowed,
}

/// Typed requirements. Every preference is `Option` so "not stated" never
/// silently becomes a hard preference.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskRequirements {
    pub quality: Option<Preference>,
    pub speed: Option<Preference>,
    pub cost: Option<Preference>,
    pub privacy: Option<Privacy>,
    pub allow_cloud: Option<bool>,
    #[serde(default)]
    pub required_model_features: Vec<String>,
    pub preferred_provider: Option<String>,
    pub preferred_model: Option<String>,
}

impl TaskRequirements {
    /// Trim, bound and reject impossible combinations. A conflict is an error
    /// the caller must resolve; it is never quietly resolved here.
    pub fn normalize(mut self) -> Result<Self, String> {
        self.preferred_provider = trimmed(self.preferred_provider);
        self.preferred_model = trimmed(self.preferred_model);
        if self.allow_cloud == Some(false) && self.privacy == Some(Privacy::CloudAllowed) {
            return Err("allowCloud=false conflicts with privacy=cloudAllowed".into());
        }
        if self.allow_cloud == Some(true) && self.privacy == Some(Privacy::LocalOnly) {
            return Err("allowCloud=true conflicts with privacy=localOnly".into());
        }
        self.required_model_features = self
            .required_model_features
            .into_iter()
            .map(|feature| feature.trim().to_lowercase())
            .filter(|feature| !feature.is_empty())
            .collect();
        self.required_model_features.sort();
        self.required_model_features.dedup();
        if self.required_model_features.len() > 8 {
            return Err("at most 8 required model features are supported".into());
        }
        Ok(self)
    }

    fn local_only(&self) -> bool {
        self.privacy == Some(Privacy::LocalOnly) || self.allow_cloud == Some(false)
    }
}

fn trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// One provider as the capability registry reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFacts {
    pub provider_id: String,
    pub label: String,
    pub enabled: bool,
    pub remote: bool,
    pub demand_start: bool,
    pub availability: Option<AvailabilityStage>,
    pub capability_status: CapabilityStatus,
    pub eligibility: EligibilityState,
    pub eligibility_blockers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOption {
    pub registry_id: String,
    /// The provider-native identifier; `None` stays unknown, never invented.
    pub model_id: Option<String>,
    pub display_name: String,
    pub evidence: CompatibilityEvidence,
    pub installed: Option<bool>,
}

/// The admission decision for one provider, already computed by the caller
/// with the 2A.11 machinery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmissionEvidence {
    pub state: AdmissionState,
    pub explanation: String,
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
}

/// Everything the decision may look at. All of it is gathered by the command
/// layer from existing read-only registries and measurements.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoutingFacts {
    /// True when at least one provider registered the capability at all.
    pub capability_known: bool,
    pub providers: Vec<ProviderFacts>,
    pub models: Vec<(String, ModelOption)>,
    pub admission: BTreeMap<String, AdmissionEvidence>,
    pub snapshot_available: bool,
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
    pub models_discovered: bool,
    pub decided_at_ms: u64,
    /// Phase 2A.22: the user's own explicit preferences. Empty by default, and
    /// empty means "apply nothing", which keeps the ranking identical to the
    /// behaviour that existed before this phase.
    pub preferences: RoutingPreferences,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingOutcome {
    Recommended,
    MultipleSuitableCandidates,
    NeedsUserChoice,
    NeedsMoreInformation,
    NeedsReview,
    NoCompatibleProvider,
    ResourceBlocked,
    UnsupportedTask,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateEligibility {
    Eligible,
    Blocked,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub kind: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreBreakdown {
    pub compatibility: u8,
    pub availability: u8,
    pub admission: u8,
    pub preference: u8,
    pub total: u16,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub provider_id: String,
    pub provider_label: String,
    pub model_id: Option<String>,
    pub registry_id: Option<String>,
    pub capability: Option<Capability>,
    pub capability_status: Option<CapabilityStatus>,
    pub eligibility: CandidateEligibility,
    pub admission: Option<AdmissionState>,
    pub availability: Option<AvailabilityStage>,
    pub remote: bool,
    pub score: Option<ScoreBreakdown>,
    pub confidence: Confidence,
    pub rank: Option<usize>,
    pub advantages: Vec<String>,
    pub limitations: Vec<String>,
    pub missing_evidence: Vec<String>,
    pub blockers: Vec<Blocker>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceFreshness {
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
    pub snapshot_available: bool,
    pub models_discovered: bool,
    pub decided_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    pub schema_version: u32,
    /// Set by the command layer once the decision is recorded (2A.14). The
    /// pure decision never invents an id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    pub classification: Classification,
    pub requirements: TaskRequirements,
    pub outcome: RoutingOutcome,
    pub recommended: Option<Candidate>,
    pub alternatives: Vec<Candidate>,
    pub blocked: Vec<Candidate>,
    pub reasons: Vec<String>,
    pub trade_offs: Vec<String>,
    pub unknowns: Vec<String>,
    pub confidence: Confidence,
    pub evidence: EvidenceFreshness,
    pub advisory: String,
}

fn compatibility_score(evidence: CompatibilityEvidence) -> u8 {
    match evidence {
        CompatibilityEvidence::Verified => 4,
        CompatibilityEvidence::ProviderVerified
        | CompatibilityEvidence::ConfigurationVerified
        | CompatibilityEvidence::WorkflowVerified => 3,
        CompatibilityEvidence::Discovered => 2,
        CompatibilityEvidence::Estimated => 1,
        CompatibilityEvidence::Unknown | CompatibilityEvidence::Unsupported => 0,
    }
}

fn availability_score(stage: Option<AvailabilityStage>) -> u8 {
    match stage {
        Some(AvailabilityStage::Tested) => 3,
        Some(AvailabilityStage::Authenticated) => 2,
        Some(AvailabilityStage::Reachable) => 1,
        Some(AvailabilityStage::Configured) | None => 0,
    }
}

fn admission_score(state: AdmissionState) -> u8 {
    match state {
        AdmissionState::Safe => 3,
        AdmissionState::SafeWithWarning => 2,
        AdmissionState::Unknown
        | AdmissionState::WaitForResources
        | AdmissionState::AlreadyRunning => 1,
        AdmissionState::Blocked | AdmissionState::Unsupported => 0,
    }
}

fn confidence_of(
    compatibility: u8,
    admission: Option<AdmissionState>,
    availability: Option<AvailabilityStage>,
) -> Confidence {
    if compatibility == 0 {
        return Confidence::Unknown;
    }
    let admission_known = matches!(
        admission,
        Some(AdmissionState::Safe) | Some(AdmissionState::SafeWithWarning)
    );
    if compatibility >= 3
        && admission_known
        && matches!(
            availability,
            Some(AvailabilityStage::Tested) | Some(AvailabilityStage::Authenticated)
        )
    {
        Confidence::High
    } else if compatibility >= 2 && admission_known {
        Confidence::Medium
    } else {
        Confidence::Low
    }
}

fn evidence_word(evidence: CompatibilityEvidence) -> &'static str {
    match evidence {
        CompatibilityEvidence::Verified => "a finished job under this configuration",
        CompatibilityEvidence::ProviderVerified => "the provider's own model listing",
        CompatibilityEvidence::ConfigurationVerified => "the shipped configuration",
        CompatibilityEvidence::WorkflowVerified => "the pinned workflow",
        CompatibilityEvidence::Discovered => "a discovery scan",
        CompatibilityEvidence::Estimated => "a curated estimate",
        CompatibilityEvidence::Unknown => "no task claim",
        CompatibilityEvidence::Unsupported => "an explicit unsupported claim",
    }
}

struct Draft {
    candidate: Candidate,
    model_evidence: u8,
    model_known: bool,
}

/// The decision. Pure: no I/O, no engine, no job.
pub fn recommend(
    classification: &Classification,
    requirements: &TaskRequirements,
    facts: &RoutingFacts,
) -> Recommendation {
    let freshness = EvidenceFreshness {
        snapshot_age_ms: facts.snapshot_age_ms,
        snapshot_stale: facts.snapshot_stale,
        snapshot_available: facts.snapshot_available,
        models_discovered: facts.models_discovered,
        decided_at_ms: facts.decided_at_ms,
    };
    let mut unknowns: Vec<String> = Vec::new();
    if !facts.snapshot_available {
        unknowns.push("no machine measurement was available for this decision".into());
    } else if facts.snapshot_stale {
        unknowns.push("the machine measurement was already stale".into());
    }
    if !facts.models_discovered {
        unknowns.push("no model inventory has been discovered for this task".into());
    }

    let unknown_list = unknowns.clone();
    let base =
        |reasons: Vec<String>, outcome: RoutingOutcome, confidence: Confidence| Recommendation {
            schema_version: ROUTING_SCHEMA_VERSION,
            decision_id: None,
            classification: classification.clone(),
            requirements: requirements.clone(),
            outcome,
            recommended: None,
            alternatives: Vec::new(),
            blocked: Vec::new(),
            reasons,
            trade_offs: Vec::new(),
            unknowns: unknown_list.clone(),
            confidence,
            evidence: freshness.clone(),
            advisory: ROUTING_ADVISORY.to_string(),
        };

    let Some(category) = classification.category else {
        let mut recommendation = base(
            vec!["the task could not be classified".into()],
            RoutingOutcome::NeedsMoreInformation,
            Confidence::Unknown,
        );
        recommendation
            .reasons
            .extend(classification.missing_information.clone());
        return recommendation;
    };
    if !category.implemented() {
        return base(
            vec![format!(
                "{} cannot be routed yet: {}",
                category.label(),
                category.not_implemented_reason()
            )],
            RoutingOutcome::UnsupportedTask,
            Confidence::Unknown,
        );
    }
    let Some(capability) = category.capability() else {
        return base(
            vec![format!("{} has no routed capability", category.label())],
            RoutingOutcome::UnsupportedTask,
            Confidence::Unknown,
        );
    };
    if !facts.capability_known {
        return base(
            vec![format!(
                "no registered provider implements {}",
                category.label()
            )],
            RoutingOutcome::NoCompatibleProvider,
            Confidence::Unknown,
        );
    }

    let mut eligible: Vec<Draft> = Vec::new();
    let mut blocked: Vec<Candidate> = Vec::new();
    let mut provider_saw_models = false;
    let preferences = &facts.preferences;
    let mut preferences_applied = false;

    for provider in &facts.providers {
        let mut blockers: Vec<Blocker> = Vec::new();
        if !provider.enabled {
            blockers.push(Blocker {
                kind: "disabled".into(),
                detail: "the provider is switched off in its configuration".into(),
            });
        }
        if provider.eligibility == EligibilityState::Blocked {
            for detail in &provider.eligibility_blockers {
                blockers.push(Blocker {
                    kind: "capability".into(),
                    detail: detail.clone(),
                });
            }
            if provider.eligibility_blockers.is_empty() {
                blockers.push(Blocker {
                    kind: "capability".into(),
                    detail: "the capability registry marks this provider blocked".into(),
                });
            }
        }
        if requirements.local_only() && provider.remote {
            blockers.push(Blocker {
                kind: "privacy".into(),
                detail: "the request is local-only and this provider is a cloud service".into(),
            });
        }
        let admission = facts.admission.get(&provider.provider_id);
        if let Some(admission) = admission
            && matches!(
                admission.state,
                AdmissionState::Blocked | AdmissionState::Unsupported
            )
        {
            blockers.push(Blocker {
                kind: "resource".into(),
                detail: admission.explanation.clone(),
            });
        }

        // Phase 2A.22: a hard user exclusion is added after every system
        // blocker above, so it can only remove this provider from ranking. It
        // never re-enables a disabled or blocked provider and never invents
        // availability.
        let provider_verdict = preferences.provider_verdict(&provider.provider_id, category);
        if provider_verdict.excluded {
            blockers.push(Blocker {
                kind: "user_exclusion".into(),
                detail: exclusion_detail(
                    "provider",
                    &provider.provider_id,
                    provider_verdict.excluded_scope,
                    category,
                ),
            });
        }

        let provider_models: Vec<&ModelOption> = facts
            .models
            .iter()
            .filter(|(provider_id, model)| {
                provider_id == &provider.provider_id
                    && model.evidence.supports_task()
                    && (requirements.required_model_features.is_empty()
                        || requirements.required_model_features.iter().all(|feature| {
                            model
                                .model_id
                                .as_deref()
                                .unwrap_or_default()
                                .to_lowercase()
                                .contains(feature)
                                || model.display_name.to_lowercase().contains(feature)
                        }))
            })
            .map(|(_, model)| model)
            .collect();
        // A required feature with no discovered model cannot be verified.
        if !requirements.required_model_features.is_empty() && provider_models.is_empty() {
            blockers.push(Blocker {
                kind: "requirement".into(),
                detail: format!(
                    "no discovered model evidences the required feature(s): {}",
                    requirements.required_model_features.join(", ")
                ),
            });
        }
        if !provider_models.is_empty() {
            provider_saw_models = true;
        }

        let mut push_candidate = |model: Option<&ModelOption>, blockers: Vec<Blocker>| {
            let mut blockers = blockers;
            let model_verdict = model
                .and_then(|model| model.model_id.as_deref())
                .map(|model_id| preferences.model_verdict(model_id, category));
            if let (Some(verdict), Some(model_id)) = (
                model_verdict.as_ref(),
                model.and_then(|model| model.model_id.as_deref()),
            ) && verdict.excluded
            {
                blockers.push(Blocker {
                    kind: "user_exclusion".into(),
                    detail: exclusion_detail("model", model_id, verdict.excluded_scope, category),
                });
            }
            let mut missing: Vec<String> = Vec::new();
            let mut advantages: Vec<String> = Vec::new();
            let mut limitations: Vec<String> = Vec::new();
            let model_evidence = model
                .map(|model| model.evidence)
                .unwrap_or(CompatibilityEvidence::Unknown);
            let compatibility = model
                .map(|model| compatibility_score(model.evidence))
                .unwrap_or(0);
            if model.is_none() {
                missing.push("no model was discovered for this provider".into());
            } else if compatibility == 0 {
                missing.push("no compatibility evidence supports this task".into());
            } else {
                advantages.push(format!(
                    "task compatibility is backed by {}",
                    evidence_word(model_evidence)
                ));
            }
            if let Some(model) = model {
                if model.installed == Some(true) {
                    advantages.push("the model is reported installed".into());
                } else if model.installed.is_none() {
                    missing.push("installed state is unknown".into());
                } else {
                    limitations.push("the provider reports the model not installed".into());
                }
            }
            let availability = provider.availability;
            match availability {
                Some(stage) => {
                    advantages.push(format!("provider availability: {}", stage.as_str()))
                }
                None => missing.push("provider availability is not proven".into()),
            }
            if provider.demand_start {
                advantages.push("the engine is installed and starts on demand".into());
            }
            let admission_state = admission.map(|admission| admission.state);
            match admission {
                Some(admission) => match admission.state {
                    AdmissionState::Safe | AdmissionState::SafeWithWarning => advantages.push(
                        format!("resource admission: {}", admission.state.state_label()),
                    ),
                    AdmissionState::Unknown => missing.push("resource admission is unknown".into()),
                    AdmissionState::WaitForResources | AdmissionState::AlreadyRunning => {
                        limitations.push(format!(
                            "resource admission: {}",
                            admission.state.state_label()
                        ))
                    }
                    AdmissionState::Blocked | AdmissionState::Unsupported => {}
                },
                None => missing.push("no resource admission was computed".into()),
            }
            if provider.eligibility == EligibilityState::EligibleWhenIdle {
                limitations.push("the engine has to finish starting or idling first".into());
            }
            let mut preference = 0u8;
            if requirements
                .preferred_provider
                .as_deref()
                .is_some_and(|preferred| preferred.eq_ignore_ascii_case(&provider.provider_id))
            {
                preference += 1;
                advantages.push("matches the preferred provider".into());
            }
            if let (Some(preferred), Some(model)) = (
                requirements.preferred_model.as_deref(),
                model.and_then(|model| model.model_id.as_deref()),
            ) && preferred.eq_ignore_ascii_case(model)
            {
                preference += 1;
                advantages.push("matches the preferred model".into());
            }
            // Phase 2A.22: saved user preferences are soft. They share the same
            // capped term as the per-request ones, so they can break a tie but
            // can never outweigh compatibility (3), availability (2) or
            // admission (2) evidence.
            if provider_verdict.preferred && !provider_verdict.excluded {
                preference += 1;
                preferences_applied = true;
                advantages.push(preference_detail(
                    "provider",
                    provider_verdict.preferred_scope,
                    category,
                ));
            }
            if let Some(verdict) = &model_verdict
                && verdict.preferred
                && !verdict.excluded
            {
                preference += 1;
                preferences_applied = true;
                advantages.push(preference_detail(
                    "model",
                    verdict.preferred_scope,
                    category,
                ));
            }
            if provider_verdict.excluded || model_verdict.as_ref().is_some_and(|v| v.excluded) {
                preferences_applied = true;
            }
            let preference = preference.min(2);
            let availability_value = availability_score(availability);
            let admission_value = admission_state.map(admission_score).unwrap_or(0);
            let is_blocked = !blockers.is_empty();
            let rankable = compatibility > 0 && !is_blocked;
            let score = rankable.then(|| ScoreBreakdown {
                compatibility,
                availability: availability_value,
                admission: admission_value,
                preference,
                total: 3 * compatibility as u16
                    + 2 * availability_value as u16
                    + 2 * admission_value as u16
                    + preference as u16,
            });
            let confidence = confidence_of(compatibility, admission_state, availability);
            let candidate = Candidate {
                provider_id: provider.provider_id.clone(),
                provider_label: provider.label.clone(),
                model_id: model.and_then(|model| model.model_id.clone()),
                registry_id: model.map(|model| model.registry_id.clone()),
                capability: Some(capability),
                capability_status: Some(provider.capability_status),
                eligibility: if is_blocked {
                    CandidateEligibility::Blocked
                } else {
                    CandidateEligibility::Eligible
                },
                admission: admission_state,
                availability,
                remote: provider.remote,
                score: score.clone(),
                confidence,
                rank: None,
                advantages,
                limitations,
                missing_evidence: missing,
                blockers,
            };
            if is_blocked {
                blocked.push(candidate);
            } else if score.is_some() {
                eligible.push(Draft {
                    candidate,
                    model_evidence: compatibility,
                    model_known: model.is_some()
                        && model.and_then(|model| model.model_id.as_ref()).is_some(),
                });
            } else {
                // No model and no evidence: honest, unscored alternative.
                blocked.push(candidate);
            }
        };

        if provider_models.is_empty() {
            push_candidate(None, blockers);
        } else {
            for model in provider_models {
                push_candidate(Some(model), blockers.clone());
            }
        }
    }

    if !provider_saw_models {
        unknowns.push(
            "no discovered model evidence exists; recommendations are provider-level only".into(),
        );
    }

    eligible.sort_by(|left, right| {
        let score = |draft: &Draft| draft.candidate.score.as_ref().map(|s| s.total).unwrap_or(0);
        score(right)
            .cmp(&score(left))
            .then_with(|| {
                availability_score(right.candidate.availability)
                    .cmp(&availability_score(left.candidate.availability))
            })
            .then_with(|| {
                right
                    .candidate
                    .admission
                    .map(admission_score)
                    .unwrap_or(0)
                    .cmp(&left.candidate.admission.map(admission_score).unwrap_or(0))
            })
            .then_with(|| right.model_known.cmp(&left.model_known))
            .then_with(|| {
                if requirements.local_only() {
                    right.candidate.remote.cmp(&left.candidate.remote)
                } else {
                    left.candidate.remote.cmp(&right.candidate.remote)
                }
            })
            .then_with(|| left.candidate.provider_id.cmp(&right.candidate.provider_id))
            .then_with(|| {
                left.candidate
                    .registry_id
                    .as_deref()
                    .unwrap_or_default()
                    .cmp(right.candidate.registry_id.as_deref().unwrap_or_default())
            })
            .then_with(|| left.model_evidence.cmp(&right.model_evidence))
    });

    if eligible.is_empty() {
        let all_resource = !blocked.is_empty()
            && blocked.iter().all(|candidate| {
                candidate
                    .blockers
                    .iter()
                    .any(|blocker| blocker.kind == "resource")
            });
        // A system constraint outranks a user exclusion in the explanation, so
        // "excluded" is only claimed when nothing else stands in the way.
        let all_user_excluded = !all_resource
            && !blocked.is_empty()
            && blocked.iter().all(|candidate| {
                candidate
                    .blockers
                    .iter()
                    .any(|blocker| blocker.kind == "user_exclusion")
            });
        let mut recommendation = base(
            vec![if all_resource {
                "every candidate was refused by the resource gate".into()
            } else if all_user_excluded {
                "every candidate was removed by your saved routing preferences; nothing was run against them".into()
            } else {
                "no candidate holds enough evidence to be recommended".into()
            }],
            if all_resource {
                RoutingOutcome::ResourceBlocked
            } else {
                RoutingOutcome::NoCompatibleProvider
            },
            Confidence::Unknown,
        );
        for candidate in &blocked {
            recommendation.unknowns.push(format!(
                "{} is not usable: {}",
                candidate.provider_label,
                blocker_summary(candidate)
            ));
        }
        recommendation.blocked = blocked;
        return recommendation;
    }

    for (index, draft) in eligible.iter_mut().enumerate() {
        draft.candidate.rank = Some(index + 1);
    }

    let best_index = if eligible[0].candidate.confidence == Confidence::Unknown {
        None
    } else {
        Some(0)
    };
    let Some(best_index) = best_index else {
        let mut recommendation = base(
            vec![
                "the best candidate has no compatibility evidence, so no recommendation is claimed"
                    .into(),
            ],
            RoutingOutcome::NeedsReview,
            Confidence::Unknown,
        );
        recommendation.alternatives = take_candidates(&mut eligible, None);
        recommendation.blocked = blocked;
        return recommendation;
    };

    // Phase 2A.22: the tie margin — and therefore the outcome and confidence
    // below — is computed from evidence alone. A user preference decides *which*
    // candidate is offered first, but it must never make a decision look better
    // evidenced than it is: an exact tie stays `NeedsUserChoice` even when a
    // preference breaks it.
    let evidence_total = |draft: &Draft| {
        draft
            .candidate
            .score
            .as_ref()
            .map(|score| score.total.saturating_sub(u16::from(score.preference)))
            .unwrap_or(0)
    };
    let second_total = eligible.get(1).map(evidence_total);
    let best_total = evidence_total(&eligible[best_index]);
    let margin = second_total.map(|second| best_total.saturating_sub(second));

    let outcome = match margin {
        None => RoutingOutcome::Recommended,
        Some(0) => RoutingOutcome::NeedsUserChoice,
        Some(1..=2) => RoutingOutcome::MultipleSuitableCandidates,
        Some(_) => RoutingOutcome::Recommended,
    };
    let mut confidence = if outcome == RoutingOutcome::NeedsUserChoice {
        Confidence::Low
    } else {
        eligible[best_index].candidate.confidence
    };
    if matches!(
        outcome,
        RoutingOutcome::Recommended | RoutingOutcome::MultipleSuitableCandidates
    ) && confidence == Confidence::Unknown
    {
        confidence = Confidence::Low;
    }

    let best = eligible[best_index].candidate.clone();
    let mut reasons = vec![format!(
        "{} matches {} through {}",
        best.model_id
            .clone()
            .unwrap_or_else(|| best.provider_label.clone()),
        category.label(),
        best.advantages
            .first()
            .cloned()
            .unwrap_or_else(|| "the provider's declared capability".into())
    )];
    reasons.extend(best.advantages.iter().skip(1).cloned());
    if let Some(score) = &best.score {
        reasons.push(format!(
            "ranked first with score {} (compatibility {}, availability {}, admission {}, preference {})",
            score.total, score.compatibility, score.availability, score.admission, score.preference
        ));
    }

    let alternatives = take_candidates(&mut eligible, Some(best_index));
    let mut trade_offs: Vec<String> = Vec::new();
    for candidate in &alternatives {
        let total = candidate
            .score
            .as_ref()
            .map(|score| score.total)
            .unwrap_or(0);
        let mut line = format!(
            "{} — score {}",
            candidate
                .model_id
                .clone()
                .unwrap_or_else(|| candidate.provider_label.clone()),
            total
        );
        if let Some(limitation) = candidate.limitations.first() {
            line.push_str(&format!(", {limitation}"));
        }
        if candidate.remote {
            line.push_str(", cloud-based");
        }
        trade_offs.push(line);
    }
    if let Some(requirement) = requirements.quality
        && requirement != Preference::Balanced
    {
        {
            trade_offs.push(format!(
                "quality preference ({}): quality is only compared when evidence exists, and no quality metric is recorded for these candidates",
                match requirement {
                    Preference::Higher => "higher",
                    Preference::Lower => "lower",
                    Preference::Balanced => "balanced",
                }
            ));
        }
    }
    if requirements.cost.is_some() {
        trade_offs
            .push("cost preference: no verified price is available for these candidates".into());
    }
    if requirements.speed.is_some() {
        trade_offs
            .push("speed preference: no measured latency is recorded for these candidates".into());
    }
    if preferences_applied {
        trade_offs.push(
            "your explicit routing preferences were applied after capability, availability and admission checks: they can reorder eligible candidates or remove excluded ones, but they cannot make an unavailable or incompatible candidate eligible".into(),
        );
    }

    let mut recommendation = base(reasons, outcome, confidence);
    recommendation.recommended = Some(best);
    recommendation.alternatives = alternatives;
    recommendation.blocked = blocked;
    recommendation.trade_offs = trade_offs;
    recommendation
}

impl AdmissionState {
    fn state_label(self) -> &'static str {
        match self {
            AdmissionState::Safe => "safe",
            AdmissionState::SafeWithWarning => "safe with warning",
            AdmissionState::WaitForResources => "wait for resources",
            AdmissionState::Blocked => "blocked",
            AdmissionState::Unknown => "unknown",
            AdmissionState::AlreadyRunning => "already running",
            AdmissionState::Unsupported => "unsupported",
        }
    }
}

fn blocker_summary(candidate: &Candidate) -> String {
    if candidate.blockers.is_empty() {
        return "no blockers recorded".into();
    }
    candidate
        .blockers
        .iter()
        .map(|blocker| blocker.detail.clone())
        .collect::<Vec<_>>()
        .join("; ")
}

fn take_candidates(eligible: &mut [Draft], skip: Option<usize>) -> Vec<Candidate> {
    let mut out = Vec::new();
    for (index, draft) in eligible.iter_mut().enumerate() {
        if Some(index) == skip {
            continue;
        }
        out.push(std::mem::replace(
            &mut draft.candidate,
            Candidate {
                provider_id: String::new(),
                provider_label: String::new(),
                model_id: None,
                registry_id: None,
                capability: None,
                capability_status: None,
                eligibility: CandidateEligibility::Blocked,
                admission: None,
                availability: None,
                remote: false,
                score: None,
                confidence: Confidence::Unknown,
                rank: None,
                advantages: Vec::new(),
                limitations: Vec::new(),
                missing_evidence: Vec::new(),
                blockers: Vec::new(),
            },
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability_registry::CapabilityStatus;
    use crate::routing_preferences::{PreferenceEntry, PreferenceKind};

    fn provider(id: &str, remote: bool) -> ProviderFacts {
        ProviderFacts {
            provider_id: id.into(),
            label: id.replace('.', " ").to_uppercase(),
            enabled: true,
            remote,
            demand_start: false,
            availability: Some(AvailabilityStage::Configured),
            capability_status: CapabilityStatus::Discovered,
            eligibility: EligibilityState::Eligible,
            eligibility_blockers: Vec::new(),
        }
    }

    fn model(
        provider_id: &str,
        model_id: Option<&str>,
        evidence: CompatibilityEvidence,
    ) -> (String, ModelOption) {
        let canonical = model_id.unwrap_or("");
        (
            provider_id.into(),
            ModelOption {
                registry_id: format!("{provider_id}:{canonical}"),
                model_id: model_id.map(str::to_string),
                display_name: if canonical.is_empty() {
                    "unknown".into()
                } else {
                    canonical.into()
                },
                evidence,
                installed: Some(true),
            },
        )
    }

    fn admission(state: AdmissionState) -> AdmissionEvidence {
        AdmissionEvidence {
            state,
            explanation: format!("{state:?} on the fixture snapshot"),
            snapshot_age_ms: 400,
            snapshot_stale: false,
        }
    }

    fn facts(
        providers: Vec<ProviderFacts>,
        models: Vec<(String, ModelOption)>,
        admissions: &[(&str, AdmissionState)],
    ) -> RoutingFacts {
        let mut admission_map = BTreeMap::new();
        for (provider_id, state) in admissions {
            admission_map.insert(provider_id.to_string(), admission(*state));
        }
        let models_discovered = !models.is_empty();
        RoutingFacts {
            capability_known: !providers.is_empty(),
            providers,
            models,
            admission: admission_map,
            snapshot_available: true,
            snapshot_age_ms: 400,
            snapshot_stale: false,
            models_discovered,
            decided_at_ms: 1_700_000_000_000,
            preferences: RoutingPreferences::default(),
        }
    }

    /// Same facts, with the user's explicit preferences attached.
    fn with_preferences(mut facts: RoutingFacts, entries: Vec<PreferenceEntry>) -> RoutingFacts {
        facts.preferences = RoutingPreferences { entries };
        facts
    }

    fn preference_entry(
        kind: PreferenceKind,
        target: &str,
        task: Option<TaskCategory>,
    ) -> PreferenceEntry {
        PreferenceEntry {
            kind,
            target: target.into(),
            task,
        }
    }

    // -----------------------------------------------------------------------
    // Phase 2A.22 — explicit user preferences through the real ranker
    // -----------------------------------------------------------------------

    fn two_clouds() -> RoutingFacts {
        facts(
            vec![
                provider("cloud.gemini", true),
                provider("cloud.other", true),
            ],
            vec![
                model(
                    "cloud.gemini",
                    Some("imagen"),
                    CompatibilityEvidence::Verified,
                ),
                model(
                    "cloud.other",
                    Some("flux-cloud"),
                    CompatibilityEvidence::Verified,
                ),
            ],
            &[
                ("cloud.gemini", AdmissionState::Safe),
                ("cloud.other", AdmissionState::Safe),
            ],
        )
    }

    #[test]
    fn no_saved_preferences_leave_the_ranking_identical() {
        let plain = facts(
            vec![
                provider("local.a1111", false),
                provider("cloud.gemini", true),
            ],
            vec![
                model("local.a1111", Some("sdxl"), CompatibilityEvidence::Verified),
                model(
                    "cloud.gemini",
                    Some("imagen"),
                    CompatibilityEvidence::Verified,
                ),
            ],
            &[
                ("local.a1111", AdmissionState::Safe),
                ("cloud.gemini", AdmissionState::Safe),
            ],
        );
        let category = classification(TaskCategory::TextToImage);
        let baseline = recommend(&category, &TaskRequirements::default(), &plain);
        let with_empty = recommend(
            &category,
            &TaskRequirements::default(),
            &with_preferences(plain, Vec::new()),
        );
        assert_eq!(
            baseline, with_empty,
            "an empty preference list must not change a single field"
        );
        assert!(
            !baseline
                .trade_offs
                .iter()
                .any(|line| line.contains("routing preferences"))
        );
    }

    #[test]
    fn a_preferred_provider_breaks_a_tie_between_equal_candidates() {
        let category = classification(TaskCategory::TextToImage);
        let baseline = recommend(&category, &TaskRequirements::default(), &two_clouds());
        assert_eq!(baseline.recommended.unwrap().provider_id, "cloud.gemini");

        let preferred = recommend(
            &category,
            &TaskRequirements::default(),
            &with_preferences(
                two_clouds(),
                vec![preference_entry(
                    PreferenceKind::PreferProvider,
                    "cloud.other",
                    None,
                )],
            ),
        );
        let best = preferred.recommended.expect("a candidate is still chosen");
        assert_eq!(best.provider_id, "cloud.other", "the tie follows the user");
        assert!(
            best.advantages
                .iter()
                .any(|line| line.contains("matches a provider you prefer")),
            "the preference is explained: {:?}",
            best.advantages
        );
        assert!(
            preferred
                .trade_offs
                .iter()
                .any(|line| line.contains("cannot make an unavailable")),
            "the effect is bounded in the trade-offs"
        );
    }

    #[test]
    fn a_preferred_provider_cannot_outrank_better_compatibility_evidence() {
        let mut weak = provider("local.weak", false);
        weak.availability = Some(AvailabilityStage::Tested);
        let mut strong = provider("local.strong", false);
        strong.availability = Some(AvailabilityStage::Tested);
        let facts = with_preferences(
            facts(
                vec![weak, strong],
                vec![
                    model(
                        "local.weak",
                        Some("estimated"),
                        CompatibilityEvidence::Estimated,
                    ),
                    model(
                        "local.strong",
                        Some("verified"),
                        CompatibilityEvidence::Verified,
                    ),
                ],
                &[
                    ("local.weak", AdmissionState::Safe),
                    ("local.strong", AdmissionState::Safe),
                ],
            ),
            vec![preference_entry(
                PreferenceKind::PreferProvider,
                "local.weak",
                None,
            )],
        );
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &facts,
        );
        let best = decision.recommended.unwrap();
        assert_eq!(
            best.provider_id, "local.strong",
            "a preference may not outweigh a better compatibility tier"
        );
        assert_eq!(best.score.as_ref().unwrap().preference, 0);
    }

    #[test]
    fn a_preferred_model_that_is_not_discovered_never_becomes_a_candidate() {
        let category = classification(TaskCategory::TextToImage);
        let baseline = recommend(&category, &TaskRequirements::default(), &two_clouds());
        let decision = recommend(
            &category,
            &TaskRequirements::default(),
            &with_preferences(
                two_clouds(),
                vec![preference_entry(
                    PreferenceKind::PreferModel,
                    "model-that-does-not-exist",
                    None,
                )],
            ),
        );
        let best = decision.recommended.unwrap();
        assert_ne!(best.model_id.as_deref(), Some("model-that-does-not-exist"));
        assert_eq!(
            best.provider_id,
            baseline.recommended.unwrap().provider_id,
            "an unavailable preferred model changes nothing"
        );
        assert!(
            decision
                .alternatives
                .iter()
                .chain(std::iter::once(&best))
                .all(|candidate| candidate.model_id.as_deref() != Some("model-that-does-not-exist"))
        );
    }

    #[test]
    fn an_excluded_provider_is_removed_and_reported_as_an_exclusion() {
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &with_preferences(
                two_clouds(),
                vec![preference_entry(
                    PreferenceKind::AvoidProvider,
                    "cloud.gemini",
                    None,
                )],
            ),
        );
        let best = decision
            .recommended
            .expect("the remaining provider is used");
        assert_eq!(best.provider_id, "cloud.other");
        assert!(
            decision
                .alternatives
                .iter()
                .all(|candidate| candidate.provider_id != "cloud.gemini"),
            "an excluded provider is not offered as an alternative"
        );
        let excluded = decision
            .blocked
            .iter()
            .find(|candidate| candidate.provider_id == "cloud.gemini")
            .expect("the excluded provider is still reported");
        assert!(
            excluded
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "user_exclusion"
                    && blocker.detail.contains("cloud.gemini")),
            "the exclusion names itself: {:?}",
            excluded.blockers
        );
    }

    #[test]
    fn an_excluded_model_removes_only_that_model() {
        let facts = with_preferences(
            facts(
                vec![provider("local.a1111", false)],
                vec![
                    model("local.a1111", Some("sdxl"), CompatibilityEvidence::Verified),
                    model("local.a1111", Some("flux"), CompatibilityEvidence::Verified),
                ],
                &[("local.a1111", AdmissionState::Safe)],
            ),
            vec![preference_entry(PreferenceKind::AvoidModel, "flux", None)],
        );
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &facts,
        );
        let best = decision
            .recommended
            .expect("the other model is still usable");
        assert_eq!(best.model_id.as_deref(), Some("sdxl"));
        assert!(
            decision
                .blocked
                .iter()
                .any(|candidate| candidate.model_id.as_deref() == Some("flux")),
            "the excluded model is reported, not silently dropped"
        );
    }

    #[test]
    fn an_exclusion_never_overrides_a_system_blocker() {
        let mut disabled = provider("cloud.gemini", true);
        disabled.enabled = false;
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &with_preferences(
                facts(
                    vec![disabled],
                    vec![model(
                        "cloud.gemini",
                        Some("imagen"),
                        CompatibilityEvidence::Verified,
                    )],
                    &[("cloud.gemini", AdmissionState::Safe)],
                ),
                vec![preference_entry(
                    PreferenceKind::PreferProvider,
                    "cloud.gemini",
                    None,
                )],
            ),
        );
        assert!(
            decision.recommended.is_none(),
            "a preference cannot re-enable it"
        );
        let blocked = &decision.blocked[0];
        assert!(
            blocked
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "disabled"),
            "the system reason is kept: {:?}",
            blocked.blockers
        );
        assert!(
            decision
                .reasons
                .iter()
                .all(|reason| !reason.contains("saved routing preferences")),
            "the decision does not blame the user's preferences: {:?}",
            decision.reasons
        );
    }

    #[test]
    fn a_preference_never_bypasses_the_resource_gate() {
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &with_preferences(
                facts(
                    vec![provider("local.a1111", false)],
                    vec![model(
                        "local.a1111",
                        Some("sdxl"),
                        CompatibilityEvidence::Verified,
                    )],
                    &[("local.a1111", AdmissionState::Blocked)],
                ),
                vec![preference_entry(
                    PreferenceKind::PreferProvider,
                    "local.a1111",
                    None,
                )],
            ),
        );
        assert!(decision.recommended.is_none());
        assert_eq!(decision.outcome, RoutingOutcome::ResourceBlocked);
        assert!(
            decision.blocked[0]
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "resource")
        );
    }

    #[test]
    fn exhausting_every_candidate_with_exclusions_is_reported_honestly() {
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &with_preferences(
                facts(
                    vec![provider("local.a1111", false)],
                    vec![model(
                        "local.a1111",
                        Some("sdxl"),
                        CompatibilityEvidence::Verified,
                    )],
                    &[("local.a1111", AdmissionState::Safe)],
                ),
                vec![preference_entry(
                    PreferenceKind::AvoidProvider,
                    "local.a1111",
                    None,
                )],
            ),
        );
        assert!(
            decision.recommended.is_none(),
            "nothing is run against the user"
        );
        assert!(decision.alternatives.is_empty());
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
        assert!(
            decision
                .reasons
                .iter()
                .any(|reason| reason.contains("saved routing preferences")),
            "the real reason is stated: {:?}",
            decision.reasons
        );
        assert!(decision.blocked.iter().all(|candidate| {
            candidate
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "user_exclusion")
        }));
    }

    #[test]
    fn a_task_scoped_exclusion_only_applies_to_its_own_task() {
        let scoped = vec![preference_entry(
            PreferenceKind::AvoidProvider,
            "local.a1111",
            Some(TaskCategory::TextTo3d),
        )];
        let image = recommend(
            &classification(TaskCategory::TextToImage),
            &TaskRequirements::default(),
            &with_preferences(
                facts(
                    vec![provider("local.a1111", false)],
                    vec![model(
                        "local.a1111",
                        Some("sdxl"),
                        CompatibilityEvidence::Verified,
                    )],
                    &[("local.a1111", AdmissionState::Safe)],
                ),
                scoped.clone(),
            ),
        );
        assert_eq!(
            image
                .recommended
                .expect("other tasks are untouched")
                .provider_id,
            "local.a1111"
        );

        let three_d = recommend(
            &classification(TaskCategory::TextTo3d),
            &TaskRequirements::default(),
            &with_preferences(
                facts(
                    vec![provider("local.a1111", false)],
                    vec![model(
                        "local.a1111",
                        Some("hunyuan"),
                        CompatibilityEvidence::Verified,
                    )],
                    &[("local.a1111", AdmissionState::Safe)],
                ),
                scoped,
            ),
        );
        assert!(three_d.recommended.is_none());
        assert!(
            three_d.blocked[0]
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "user_exclusion"
                    && blocker.detail.contains("text to 3D")),
            "the scope is named: {:?}",
            three_d.blocked[0].blockers
        );
    }

    #[test]
    fn a_soft_preference_changes_no_evidence_only_the_preference_term() {
        let category = classification(TaskCategory::TextToImage);
        let baseline = recommend(&category, &TaskRequirements::default(), &two_clouds());
        let preferred = recommend(
            &category,
            &TaskRequirements::default(),
            &with_preferences(
                two_clouds(),
                vec![preference_entry(
                    PreferenceKind::PreferProvider,
                    "cloud.other",
                    None,
                )],
            ),
        );
        let baseline_best = baseline.recommended.unwrap();
        let preferred_best = preferred.recommended.unwrap();
        assert_eq!(preferred_best.confidence, baseline_best.confidence);
        assert_eq!(preferred_best.availability, baseline_best.availability);
        assert_eq!(preferred_best.admission, baseline_best.admission);
        let before = baseline_best.score.unwrap();
        let after = preferred_best.score.unwrap();
        assert_eq!(after.compatibility, before.compatibility);
        assert_eq!(after.availability, before.availability);
        assert_eq!(after.admission, before.admission);
        // The other provider gained exactly the preference point and nothing else.
        assert!(after.preference <= 2, "the preference term stays capped");
        assert_eq!(
            preferred.confidence, baseline.confidence,
            "a preference must not change the decision's confidence"
        );
        assert_eq!(
            preferred.outcome, baseline.outcome,
            "nor how ambiguous the evidence is"
        );
    }

    #[test]
    fn the_preference_term_is_capped_when_several_preferences_match() {
        let requirements = TaskRequirements {
            preferred_provider: Some("local.a1111".into()),
            ..TaskRequirements::default()
        };
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &requirements,
            &with_preferences(
                facts(
                    vec![provider("local.a1111", false)],
                    vec![model(
                        "local.a1111",
                        Some("sdxl"),
                        CompatibilityEvidence::Verified,
                    )],
                    &[("local.a1111", AdmissionState::Safe)],
                ),
                vec![
                    preference_entry(PreferenceKind::PreferProvider, "local.a1111", None),
                    preference_entry(PreferenceKind::PreferModel, "sdxl", None),
                ],
            ),
        );
        let best = decision.recommended.unwrap();
        assert_eq!(
            best.score.unwrap().preference,
            2,
            "three matches still contribute at most two points"
        );
    }

    #[test]
    fn preferences_are_deterministic_across_repeated_runs() {
        let facts = with_preferences(
            two_clouds(),
            vec![
                preference_entry(PreferenceKind::PreferProvider, "cloud.other", None),
                preference_entry(PreferenceKind::AvoidModel, "imagen", None),
            ],
        );
        let category = classification(TaskCategory::TextToImage);
        let first = recommend(&category, &TaskRequirements::default(), &facts);
        let second = recommend(&category, &TaskRequirements::default(), &facts);
        assert_eq!(first, second);
    }

    fn classification(category: TaskCategory) -> Classification {
        Classification {
            category: Some(category),
            supported: category.implemented(),
            confidence: ClassificationConfidence::Explicit,
            evidence: vec!["test".into()],
            alternatives: Vec::new(),
            missing_information: Vec::new(),
            needs_clarification: false,
        }
    }

    fn requirements() -> TaskRequirements {
        TaskRequirements::default()
    }

    fn decide(category: TaskCategory, facts: &RoutingFacts) -> Recommendation {
        require_ok(&recommend(
            &classification(category),
            &requirements(),
            facts,
        ))
    }

    fn require_ok<T>(value: &T) -> T
    where
        T: Clone,
    {
        value.clone()
    }

    // --- classification ---------------------------------------------------

    #[test]
    fn an_explicit_category_is_never_reinterpreted() {
        let result = classify(&RouteIntent {
            category: Some(TaskCategory::TextTo3d),
            description: Some("make me a video of a cat".into()),
            ..Default::default()
        });
        assert_eq!(result.category, Some(TaskCategory::TextTo3d));
        assert_eq!(result.confidence, ClassificationConfidence::Explicit);
        assert!(result.supported);
        assert!(result.evidence[0].contains("text to 3D"));
    }

    #[test]
    fn image_to_image_is_classified_but_reported_unsupported() {
        let result = classify(&RouteIntent {
            category: Some(TaskCategory::ImageToImage),
            ..Default::default()
        });
        assert_eq!(result.category, Some(TaskCategory::ImageToImage));
        assert!(!result.supported);
        assert!(!TaskCategory::ImageToImage.implemented());
        let decision = decide(
            TaskCategory::ImageToImage,
            &facts(Vec::new(), Vec::new(), &[]),
        );
        assert_eq!(decision.outcome, RoutingOutcome::UnsupportedTask);
        assert!(decision.reasons[0].contains("txt2img"));
        assert!(decision.recommended.is_none());
    }

    #[test]
    fn chat_and_coding_are_recognised_but_not_routed_here() {
        for (description, expected) in [
            ("explain this shader to me", TaskCategory::Chat),
            ("fix the bug in my inventory system", TaskCategory::Coding),
        ] {
            let result = classify(&RouteIntent {
                description: Some(description.into()),
                ..Default::default()
            });
            assert_eq!(result.category, Some(expected));
            assert!(!result.supported);
        }
        let decision = decide(TaskCategory::Chat, &facts(Vec::new(), Vec::new(), &[]));
        assert_eq!(decision.outcome, RoutingOutcome::UnsupportedTask);
        assert!(decision.reasons[0].contains("LLM planner"));
    }

    #[test]
    fn a_single_keyword_family_is_an_inference_with_its_evidence() {
        let result = classify(&RouteIntent {
            description: Some("render an image of a lighthouse".into()),
            ..Default::default()
        });
        assert_eq!(result.category, Some(TaskCategory::TextToImage));
        assert_eq!(result.confidence, ClassificationConfidence::Inferred);
        assert!(result.evidence[0].contains("image"));
    }

    #[test]
    fn an_image_input_upgrades_video_intent_to_image_to_video() {
        let result = classify(&RouteIntent {
            description: Some("animate this shot into a video".into()),
            input_has_image: true,
            ..Default::default()
        });
        assert_eq!(result.category, Some(TaskCategory::ImageToVideo));
    }

    #[test]
    fn an_ambiguous_description_returns_the_tied_categories() {
        let result = classify(&RouteIntent {
            description: Some("make an image and a video from the same prompt".into()),
            ..Default::default()
        });
        assert_eq!(result.confidence, ClassificationConfidence::Ambiguous);
        assert!(result.needs_clarification);
        assert!(result.alternatives.contains(&TaskCategory::TextToImage));
        assert!(result.alternatives.contains(&TaskCategory::TextToVideo));
        let decision = decide(
            TaskCategory::TextToImage,
            &facts(Vec::new(), Vec::new(), &[]),
        );
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
    }

    #[test]
    fn an_unclassifiable_request_asks_for_information() {
        let result = classify(&RouteIntent {
            description: Some("do the thing".into()),
            ..Default::default()
        });
        assert_eq!(result.confidence, ClassificationConfidence::Missing);
        assert!(result.needs_clarification);
        assert!(!result.missing_information.is_empty());
        let decision = recommend(
            &result,
            &requirements(),
            &facts(Vec::new(), Vec::new(), &[]),
        );
        assert_eq!(decision.outcome, RoutingOutcome::NeedsMoreInformation);
        assert!(decision.recommended.is_none());
    }

    #[test]
    fn video_input_without_a_known_task_does_not_invent_one() {
        let result = classify(&RouteIntent {
            input_has_video: true,
            ..Default::default()
        });
        assert!(result.category.is_none());
        assert!(result.needs_clarification);
    }

    // --- requirements -----------------------------------------------------

    #[test]
    fn requirements_keep_unstated_preferences_unstated() {
        let normalized = requirements().normalize().unwrap();
        assert_eq!(normalized.quality, None);
        assert_eq!(normalized.cost, None);
        assert!(!normalized.local_only());
    }

    #[test]
    fn contradictory_privacy_requirements_are_rejected() {
        let error = TaskRequirements {
            allow_cloud: Some(false),
            privacy: Some(Privacy::CloudAllowed),
            ..Default::default()
        }
        .normalize()
        .unwrap_err();
        assert!(error.contains("conflicts"));
    }

    #[test]
    fn required_features_are_trimmed_deduplicated_and_bounded() {
        let normalized = TaskRequirements {
            required_model_features: vec!["  SDXL ".into(), "sdxl".into(), "".into()],
            preferred_provider: Some("   ".into()),
            ..Default::default()
        }
        .normalize()
        .unwrap();
        assert_eq!(normalized.required_model_features, vec!["sdxl".to_string()]);
        assert_eq!(normalized.preferred_provider, None);
        let too_many = TaskRequirements {
            required_model_features: (0..9).map(|index| format!("f{index}")).collect(),
            ..Default::default()
        }
        .normalize()
        .unwrap_err();
        assert!(too_many.contains("at most 8"));
    }

    // --- discovery and hard eligibility -----------------------------------

    #[test]
    fn no_registered_provider_means_no_compatible_provider() {
        let mut facts = facts(Vec::new(), Vec::new(), &[]);
        facts.capability_known = false;
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
        assert!(decision.reasons[0].contains("no registered provider"));
    }

    #[test]
    fn a_disabled_provider_is_blocked_not_ranked() {
        let mut disabled = provider("local.a1111", false);
        disabled.enabled = false;
        let facts = facts(
            vec![disabled],
            vec![model(
                "local.a1111",
                Some("sdxl.safetensors"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Safe)],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert!(decision.recommended.is_none());
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
        assert_eq!(decision.blocked.len(), 1);
        assert_eq!(decision.blocked[0].blockers[0].kind, "disabled");
        assert!(decision.blocked[0].score.is_none());
    }

    #[test]
    fn a_capability_blocker_keeps_the_reason() {
        let mut blocked = provider("local.comfyui", false);
        blocked.eligibility = EligibilityState::Blocked;
        blocked.eligibility_blockers = vec!["the video model set is not installed".into()];
        let facts = facts(vec![blocked], Vec::new(), &[]);
        let decision = decide(TaskCategory::TextToVideo, &facts);
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
        assert_eq!(decision.blocked[0].blockers[0].kind, "capability");
        assert!(
            decision.blocked[0].blockers[0]
                .detail
                .contains("not installed")
        );
    }

    #[test]
    fn local_only_excludes_cloud_even_when_cloud_scores_better() {
        let mut local = provider("local.a1111", false);
        local.availability = Some(AvailabilityStage::Reachable);
        let facts = facts(
            vec![local, provider("cloud.gemini", true)],
            vec![
                model(
                    "local.a1111",
                    Some("sdxl.safetensors"),
                    CompatibilityEvidence::Discovered,
                ),
                model(
                    "cloud.gemini",
                    Some("gemini-nano-banana-2.1"),
                    CompatibilityEvidence::Verified,
                ),
            ],
            &[
                ("local.a1111", AdmissionState::Safe),
                ("cloud.gemini", AdmissionState::Safe),
            ],
        );
        let local_only = TaskRequirements {
            privacy: Some(Privacy::LocalOnly),
            ..Default::default()
        }
        .normalize()
        .unwrap();
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &local_only,
            &facts,
        );
        assert_eq!(decision.outcome, RoutingOutcome::Recommended);
        assert_eq!(
            decision.recommended.as_ref().unwrap().provider_id,
            "local.a1111"
        );
        assert!(
            decision
                .blocked
                .iter()
                .any(|candidate| candidate.provider_id == "cloud.gemini"
                    && candidate.blockers[0].kind == "privacy")
        );
    }

    #[test]
    fn a_refused_gate_blocks_every_candidate() {
        let facts = facts(
            vec![
                provider("local.a1111", false),
                provider("cloud.gemini", true),
            ],
            vec![
                model(
                    "local.a1111",
                    Some("sdxl"),
                    CompatibilityEvidence::ProviderVerified,
                ),
                model(
                    "cloud.gemini",
                    Some("gemini"),
                    CompatibilityEvidence::ProviderVerified,
                ),
            ],
            &[
                ("local.a1111", AdmissionState::Blocked),
                ("cloud.gemini", AdmissionState::Blocked),
            ],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert_eq!(decision.outcome, RoutingOutcome::ResourceBlocked);
        assert!(decision.recommended.is_none());
        assert_eq!(decision.blocked.len(), 2);
        assert!(decision.blocked.iter().all(|candidate| {
            candidate
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "resource")
        }));
    }

    #[test]
    fn an_unknown_model_identity_stays_null() {
        let facts = facts(
            vec![provider("local.hunyuan", false)],
            Vec::new(),
            &[("local.hunyuan", AdmissionState::Safe)],
        );
        let decision = decide(TaskCategory::TextTo3d, &facts);
        // No model evidence: the candidate is not claimed as compatible.
        assert!(decision.recommended.is_none());
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
    }

    #[test]
    fn a_provider_level_candidate_can_be_unknown_about_the_model() {
        let mut local = provider("local.hunyuan", false);
        local.availability = Some(AvailabilityStage::Reachable);
        let mut unknown_installed = model(
            "local.hunyuan",
            None,
            CompatibilityEvidence::ConfigurationVerified,
        );
        unknown_installed.1.installed = None;
        let facts = facts(
            vec![local],
            vec![unknown_installed],
            &[("local.hunyuan", AdmissionState::Safe)],
        );
        let decision = decide(TaskCategory::TextTo3d, &facts);
        let best = decision
            .recommended
            .expect("configuration-backed candidate");
        assert_eq!(best.model_id, None, "no identifier was invented");
        assert!(
            best.missing_evidence
                .iter()
                .any(|entry| entry.contains("installed"))
        );
    }

    #[test]
    fn a_required_feature_without_model_evidence_blocks_the_candidate() {
        let facts = facts(
            vec![provider("local.a1111", false)],
            vec![model(
                "local.a1111",
                Some("sd15.ckpt"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Safe)],
        );
        let with_feature = TaskRequirements {
            required_model_features: vec!["sdxl".into()],
            ..Default::default()
        }
        .normalize()
        .unwrap();
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &with_feature,
            &facts,
        );
        assert!(decision.recommended.is_none());
        assert!(
            decision.blocked[0]
                .blockers
                .iter()
                .any(|blocker| blocker.kind == "requirement")
        );
    }

    // --- resource evidence ------------------------------------------------

    #[test]
    fn missing_admission_is_listed_and_lowers_confidence() {
        let facts = facts(
            vec![provider("local.a1111", false)],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        let best = decision
            .recommended
            .expect("compatibility-backed candidate");
        assert!(
            best.missing_evidence
                .iter()
                .any(|entry| entry.contains("no resource admission"))
        );
        assert!(!matches!(best.confidence, Confidence::High));
    }

    #[test]
    fn an_unknown_admission_never_reads_as_safe() {
        let facts = facts(
            vec![provider("local.a1111", false)],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Unknown)],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        let best = decision.recommended.unwrap();
        assert_eq!(best.admission, Some(AdmissionState::Unknown));
        assert_ne!(best.admission, Some(AdmissionState::Safe));
        assert!(
            best.missing_evidence
                .iter()
                .any(|entry| entry.contains("admission is unknown"))
        );
    }

    #[test]
    fn a_stale_snapshot_is_reported_not_hidden() {
        let mut stale = facts(
            vec![provider("local.a1111", false)],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Safe)],
        );
        stale.snapshot_stale = true;
        stale.snapshot_age_ms = 90_000;
        let decision = decide(TaskCategory::TextToImage, &stale);
        assert!(decision.evidence.snapshot_stale);
        assert_eq!(decision.evidence.snapshot_age_ms, 90_000);
        assert!(
            decision
                .unknowns
                .iter()
                .any(|entry| entry.contains("stale"))
        );
    }

    #[test]
    fn an_unavailable_snapshot_is_unknown_not_zero() {
        let mut blind = facts(
            vec![provider("local.blender", false)],
            vec![model(
                "local.blender",
                None,
                CompatibilityEvidence::ConfigurationVerified,
            )],
            &[],
        );
        blind.snapshot_available = false;
        let decision = decide(TaskCategory::MeshProcessing, &blind);
        assert!(!decision.evidence.snapshot_available);
        assert!(
            decision
                .unknowns
                .iter()
                .any(|entry| entry.contains("no machine measurement"))
        );
    }

    // --- ranking ----------------------------------------------------------

    #[test]
    fn stronger_compatibility_outranks_weaker_evidence() {
        let facts = facts(
            vec![
                provider("local.a1111", false),
                provider("cloud.gemini", true),
            ],
            vec![
                model("local.a1111", Some("sdxl"), CompatibilityEvidence::Verified),
                model(
                    "cloud.gemini",
                    Some("gemini"),
                    CompatibilityEvidence::Discovered,
                ),
            ],
            &[
                ("local.a1111", AdmissionState::Safe),
                ("cloud.gemini", AdmissionState::Safe),
            ],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        let best = decision.recommended.unwrap();
        assert_eq!(best.provider_id, "local.a1111");
        assert_eq!(best.rank, Some(1));
        assert_eq!(decision.alternatives[0].provider_id, "cloud.gemini");
        assert_eq!(decision.alternatives[0].rank, Some(2));
    }

    #[test]
    fn availability_breaks_a_compatibility_tie() {
        let mut reachable = provider("local.a1111", false);
        reachable.availability = Some(AvailabilityStage::Reachable);
        let mut tested = provider("cloud.gemini", true);
        tested.availability = Some(AvailabilityStage::Authenticated);
        let facts = facts(
            vec![reachable, tested],
            vec![
                model(
                    "local.a1111",
                    Some("sdxl"),
                    CompatibilityEvidence::ProviderVerified,
                ),
                model(
                    "cloud.gemini",
                    Some("gemini"),
                    CompatibilityEvidence::ProviderVerified,
                ),
            ],
            &[
                ("local.a1111", AdmissionState::Safe),
                ("cloud.gemini", AdmissionState::Safe),
            ],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert_eq!(decision.recommended.unwrap().provider_id, "cloud.gemini");
    }

    #[test]
    fn an_explicit_provider_preference_breaks_the_tie_honestly() {
        let mut first = provider("cloud.gemini", true);
        first.availability = Some(AvailabilityStage::Reachable);
        let mut second = provider("local.a1111", false);
        second.availability = Some(AvailabilityStage::Reachable);
        let facts = facts(
            vec![second, first],
            vec![
                model(
                    "local.a1111",
                    Some("sdxl"),
                    CompatibilityEvidence::ProviderVerified,
                ),
                model(
                    "cloud.gemini",
                    Some("gemini"),
                    CompatibilityEvidence::ProviderVerified,
                ),
            ],
            &[
                ("local.a1111", AdmissionState::Safe),
                ("cloud.gemini", AdmissionState::Safe),
            ],
        );
        let preferred = TaskRequirements {
            preferred_provider: Some("CLOUD.GEMINI".into()),
            ..Default::default()
        }
        .normalize()
        .unwrap();
        let decision = recommend(
            &classification(TaskCategory::TextToImage),
            &preferred,
            &facts,
        );
        let best = decision.recommended.unwrap();
        assert_eq!(best.provider_id, "cloud.gemini");
        assert!(
            best.advantages
                .iter()
                .any(|entry| entry.contains("preferred provider"))
        );
    }

    #[test]
    fn equal_candidates_need_a_user_choice() {
        let facts = facts(
            vec![provider("cloud.alpha", true), provider("cloud.beta", true)],
            vec![
                model(
                    "cloud.alpha",
                    Some("m-a"),
                    CompatibilityEvidence::ProviderVerified,
                ),
                model(
                    "cloud.beta",
                    Some("m-b"),
                    CompatibilityEvidence::ProviderVerified,
                ),
            ],
            &[
                ("cloud.alpha", AdmissionState::Safe),
                ("cloud.beta", AdmissionState::Safe),
            ],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert_eq!(decision.outcome, RoutingOutcome::NeedsUserChoice);
        assert_eq!(decision.confidence, Confidence::Low);
        let best = decision.recommended.unwrap();
        assert_eq!(
            best.provider_id, "cloud.alpha",
            "deterministic id tie-break"
        );
    }

    #[test]
    fn a_near_tie_is_a_shortlist_not_a_winner() {
        let mut beta = provider("cloud.beta", true);
        beta.availability = Some(AvailabilityStage::Reachable);
        let facts = facts(
            vec![provider("cloud.alpha", true), beta],
            vec![
                model(
                    "cloud.alpha",
                    Some("m-a"),
                    CompatibilityEvidence::ProviderVerified,
                ),
                model(
                    "cloud.beta",
                    Some("m-b"),
                    CompatibilityEvidence::ProviderVerified,
                ),
            ],
            &[
                ("cloud.alpha", AdmissionState::Safe),
                ("cloud.beta", AdmissionState::Safe),
            ],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert_eq!(decision.outcome, RoutingOutcome::MultipleSuitableCandidates);
        assert!(decision.recommended.is_some());
        assert_eq!(decision.alternatives.len(), 1);
    }

    #[test]
    fn ranking_is_deterministic_regardless_of_input_order() {
        let build = |reversed: bool| {
            let mut providers = vec![provider("cloud.alpha", true), provider("cloud.beta", true)];
            if reversed {
                providers.reverse();
            }
            let facts = facts(
                providers,
                vec![
                    model(
                        "cloud.alpha",
                        Some("m-a"),
                        CompatibilityEvidence::ProviderVerified,
                    ),
                    model(
                        "cloud.beta",
                        Some("m-b"),
                        CompatibilityEvidence::ProviderVerified,
                    ),
                ],
                &[
                    ("cloud.alpha", AdmissionState::Safe),
                    ("cloud.beta", AdmissionState::Safe),
                ],
            );
            let decision = decide(TaskCategory::TextToImage, &facts);
            decision.recommended.unwrap().provider_id
        };
        assert_eq!(build(false), build(true));
    }

    #[test]
    fn a_blocked_candidate_never_outranks_an_eligible_one() {
        let mut blocked = provider("cloud.gemini", true);
        blocked.availability = Some(AvailabilityStage::Tested);
        let facts = facts(
            vec![blocked, provider("local.a1111", false)],
            vec![
                model(
                    "cloud.gemini",
                    Some("gemini"),
                    CompatibilityEvidence::Verified,
                ),
                model(
                    "local.a1111",
                    Some("sdxl"),
                    CompatibilityEvidence::Discovered,
                ),
            ],
            &[
                ("cloud.gemini", AdmissionState::Blocked),
                ("local.a1111", AdmissionState::Safe),
            ],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        let best = decision.recommended.unwrap();
        assert_eq!(best.provider_id, "local.a1111");
        assert!(
            decision
                .blocked
                .iter()
                .any(|candidate| candidate.provider_id == "cloud.gemini")
        );
    }

    // --- scores, confidence and explanation --------------------------------

    #[test]
    fn score_components_follow_the_documented_scale() {
        let mut local = provider("local.a1111", false);
        local.availability = Some(AvailabilityStage::Tested);
        let facts = facts(
            vec![local],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Safe)],
        );
        let best = decide(TaskCategory::TextToImage, &facts)
            .recommended
            .unwrap();
        let score = best.score.unwrap();
        assert_eq!(score.compatibility, 3);
        assert_eq!(score.availability, 3);
        assert_eq!(score.admission, 3);
        assert_eq!(score.preference, 0);
        assert_eq!(score.total, 3 * 3 + 2 * 3 + 2 * 3);
        assert_eq!(best.confidence, Confidence::High);
    }

    #[test]
    fn an_unmeasured_candidate_is_never_dressed_as_confident() {
        let mut mute = provider("local.a1111", false);
        mute.availability = None;
        let facts = facts(
            vec![mute],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::Discovered,
            )],
            &[],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        let best = decision
            .recommended
            .expect("discovered evidence still ranks");
        assert_eq!(best.confidence, Confidence::Low);
        assert!(best.score.unwrap().total < 3 * 3);
    }

    #[test]
    fn no_compatibility_evidence_returns_review_instead_of_a_guess() {
        let facts = facts(
            vec![provider("local.a1111", false)],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::Discovered,
            )],
            &[],
        );
        let mut facts = facts;
        facts.models.clear();
        let decision = decide(TaskCategory::TextToImage, &facts);
        assert!(decision.recommended.is_none());
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
    }

    #[test]
    fn reasons_only_state_recorded_facts() {
        let mut local = provider("local.a1111", false);
        local.availability = Some(AvailabilityStage::Authenticated);
        local.demand_start = true;
        let facts = facts(
            vec![local],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Safe)],
        );
        let decision = decide(TaskCategory::TextToImage, &facts);
        let text = decision.reasons.join(" | ");
        assert!(text.contains("provider's own model listing"));
        assert!(text.contains("authenticated"));
        assert!(text.contains("starts on demand"));
        assert!(text.contains("resource admission: safe"));
        assert!(text.contains("score"));
        assert_eq!(decision.advisory, ROUTING_ADVISORY);
    }

    #[test]
    fn quality_speed_and_cost_preferences_claim_no_metric() {
        let facts = facts(
            vec![provider("local.a1111", false)],
            vec![model(
                "local.a1111",
                Some("sdxl"),
                CompatibilityEvidence::ProviderVerified,
            )],
            &[("local.a1111", AdmissionState::Safe)],
        );
        let picky = TaskRequirements {
            quality: Some(Preference::Higher),
            speed: Some(Preference::Lower),
            cost: Some(Preference::Lower),
            ..Default::default()
        }
        .normalize()
        .unwrap();
        let decision = recommend(&classification(TaskCategory::TextToImage), &picky, &facts);
        let best = decision.recommended.unwrap();
        assert_eq!(best.score.unwrap().preference, 0, "no unearned score");
        assert!(
            decision
                .trade_offs
                .iter()
                .any(|entry| entry.contains("no quality metric"))
        );
        assert!(
            decision
                .trade_offs
                .iter()
                .any(|entry| entry.contains("no verified price"))
        );
    }

    #[test]
    fn no_provider_registered_for_the_capability_is_not_a_recommendation() {
        let facts = facts(Vec::new(), Vec::new(), &[]);
        let decision = decide(TaskCategory::MeshProcessing, &facts);
        assert!(decision.recommended.is_none());
        assert_eq!(decision.outcome, RoutingOutcome::NoCompatibleProvider);
        assert!(decision.blocked.is_empty());
    }
}
