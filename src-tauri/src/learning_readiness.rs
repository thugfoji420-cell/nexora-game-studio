//! Phase 2A.26 — operational learning readiness.
//!
//! One deterministic answer to "where is the learning cycle right now, what is
//! blocking it, and what is the next honest action?". It is a presentation over
//! contracts that already exist: [`crate::routing_feedback::EvidenceHealth`] for
//! completeness, [`crate::weight_proposals::gate`] for the 20-decision analysis
//! bar, and [`crate::weight_proposals::approval_eligibility`] for approval.
//!
//! Nothing here invents progress. A state is selected only from counts that were
//! read from stored decisions and jobs, and every guide step is marked done only
//! when the corresponding fact is present. The feature map describes what each
//! existing capability can and cannot do; no capability it lists changes a
//! production weight.

use crate::routing_feedback::{EvidenceHealth, MIN_SAMPLE, USABLE_SAMPLE};
use crate::weight_proposals::{
    EvidenceGate, ProposalStatus, REQUIRED_EVALUABLE_DECISIONS, REQUIRED_VALIDATION_DECISIONS,
    ValidationStatus,
};
use serde::{Deserialize, Serialize};

pub const READINESS_SCHEMA_VERSION: u32 = 1;

/// How far the operational learning cycle has provably reached.
///
/// Order is meaningful only for documentation; the state is selected by the
/// precedence documented on [`assess`]. Every variant is derived from stored
/// data, never from an assumed or desired stage.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessState {
    /// Routing evidence lives inside a project and none is open.
    NoProject,
    /// A project is open but it has recorded no routing decision.
    NoDecisions,
    /// Decisions exist, but none carries the facts a learning observation needs.
    EvidenceIncomplete,
    /// At least one complete record exists, below the analysis gate.
    CollectingEvidence,
    /// The evidence gate passed: bounded analysis can run.
    AnalysisReady,
    /// A frozen proposal is waiting for enough post-boundary evidence.
    ValidationCollecting,
    /// A validation ran and did not pass, so approval stays blocked.
    ValidationBlocked,
    /// New prospective evidence arrived after the recorded validation.
    ValidationStale,
    /// Prospective validation passed; the user's decision is the only step left.
    ApprovalPending,
    /// The latest proposal was approved as a record. Nothing was activated.
    Approved,
    /// The latest proposal was rejected.
    Rejected,
}

/// A step is marked done only from a stored fact, never from elapsed effort.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideStatus {
    Done,
    /// The first unfinished step when nothing before it is missing.
    Next,
    Pending,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuideStep {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub status: GuideStatus,
}

/// What one existing capability consumes, requires and can never do. These are
/// documentation strings bound to the implementation, returned by the backend so
/// the UI cannot describe a capability as more than it is.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningFeature {
    pub id: String,
    pub name: String,
    pub purpose: String,
    pub consumes: String,
    pub requirement: String,
    pub produces: String,
    pub cannot: String,
    pub read_only: bool,
    /// Always `"none"`. No listed capability changes production routing.
    pub affects_production: String,
}

/// The one proposal that currently determines the review state, plus the bounded
/// history counts. `approval_eligible` is the backend's own verdict; the UI does
/// not recompute it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalSummary {
    pub status: ProposalStatus,
    pub validation_status: Option<ValidationStatus>,
    pub approval_eligible: bool,
    pub pending: i64,
    pub approved: i64,
    pub rejected: i64,
    pub stale: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceProgress {
    pub decisions: i64,
    pub complete: i64,
    pub incomplete: i64,
    pub learning_eligible: i64,
    pub required: i64,
    pub gate_available: i64,
    pub gate_passed: bool,
}

/// Everything the Smart Routing panel needs to state its position honestly.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningReadiness {
    pub schema_version: u32,
    pub generated_at_ms: i64,
    /// Always true: this report reads and never records a decision.
    pub read_only: bool,
    /// Always false.
    pub live_influence: bool,
    /// Always false.
    pub production_weights_changed: bool,
    pub project_open: bool,
    pub state: ReadinessState,
    pub headline: String,
    pub detail: String,
    /// The gate that blocks the next stage, in plain words. `None` when the
    /// backend has nothing left to block.
    pub blocking_gate: Option<String>,
    pub next_action: String,
    pub evidence: EvidenceProgress,
    pub steps: Vec<GuideStep>,
    pub features: Vec<LearningFeature>,
    pub proposal: Option<ProposalSummary>,
    pub validation_minimum: i64,
    pub notices: Vec<String>,
}

/// One stored proposal as readiness may see it. No free text, no weights: only
/// what determines the operational state.
#[derive(Clone, Debug)]
pub struct ProposalSnapshot {
    pub created_at_ms: i64,
    pub status: ProposalStatus,
    pub validation_status: Option<ValidationStatus>,
    pub approval_eligible: bool,
}

/// The facts readiness is allowed to use. Assembled by the command from one
/// bounded evidence read and the stored proposal report.
pub struct ReadinessInput<'a> {
    pub project_open: bool,
    pub health: &'a EvidenceHealth,
    pub gate: Option<&'a EvidenceGate>,
    pub chosen: i64,
    pub linked_jobs: i64,
    /// Jobs whose stored status is succeeded or failed. A cancelled or unknown
    /// outcome is never counted as a decided observation here.
    pub decided_outcomes: i64,
    pub proposals: &'a [ProposalSnapshot],
    /// Usable post-boundary decisions for the newest pending proposal.
    pub prospective_eligible: Option<i64>,
}

fn newest(proposals: &[ProposalSnapshot], status: ProposalStatus) -> Option<&ProposalSnapshot> {
    proposals
        .iter()
        .filter(|proposal| proposal.status == status)
        .max_by_key(|proposal| proposal.created_at_ms)
}

fn counts(proposals: &[ProposalSnapshot], status: ProposalStatus) -> i64 {
    proposals
        .iter()
        .filter(|proposal| proposal.status == status)
        .count() as i64
}

fn summary(proposals: &[ProposalSnapshot]) -> Option<ProposalSummary> {
    let active = newest(proposals, ProposalStatus::PendingApproval)
        .or_else(|| newest(proposals, ProposalStatus::Approved))
        .or_else(|| newest(proposals, ProposalStatus::Rejected))
        .or_else(|| newest(proposals, ProposalStatus::Stale))?;
    Some(ProposalSummary {
        status: active.status,
        validation_status: active.validation_status,
        approval_eligible: active.approval_eligible,
        pending: counts(proposals, ProposalStatus::PendingApproval),
        approved: counts(proposals, ProposalStatus::Approved),
        rejected: counts(proposals, ProposalStatus::Rejected),
        stale: counts(proposals, ProposalStatus::Stale),
    })
}

/// The strongest real exclusion, in the same order the completeness classifier
/// applies its buckets. Used for the one-line next action, not for counting.
fn first_exclusion(health: &EvidenceHealth) -> Option<(&'static str, i64)> {
    [
        ("missing candidate scores", health.missing_scores),
        ("no candidate chosen", health.no_choice),
        ("choice not among the candidates", health.unattributable),
        ("no linked job", health.not_linked),
        ("linked job deleted", health.job_deleted),
        ("job still unfinished", health.unfinished),
        ("unrecognised job outcome", health.outcome_unknown),
        ("unverified provider identity", health.unverifiable_identity),
    ]
    .into_iter()
    .find(|(_, count)| *count > 0)
}

fn action_for_exclusion(label: &str) -> &'static str {
    match label {
        "missing candidate scores" => {
            "Record a new decision: current recommendations store the score components older records lack."
        }
        "no candidate chosen" => {
            "Choose one of the offered candidates, or dismiss the recommendation; an unacted recommendation is not evidence."
        }
        "choice not among the candidates" => {
            "Record a new decision and choose only from the candidates it offered."
        }
        "no linked job" => "Link the completed job to its routing decision.",
        "linked job deleted" => {
            "No action can recover this record: the linked job no longer exists, so its outcome cannot be verified."
        }
        "job still unfinished" => "Wait for the linked job to reach a terminal state.",
        "unrecognised job outcome" => {
            "Check the job's stored status in Jobs; an unrecognised status cannot be read as success or failure."
        }
        _ => "Record a new decision and verify the job ran on the chosen provider.",
    }
}

/// Deterministic precedence. Nothing is derived from wall-clock time or from an
/// expected next stage:
///
/// 1. No project, then no decision: there is no evidence to classify.
/// 2. A pending proposal dominates, because its review state is actionable.
/// 3. A passed analysis gate means bounded analysis can run.
/// 4. Otherwise the newest terminal proposal is reported (approved/rejected/stale).
/// 5. Complete records without the gate mean collection is under way; anything
///    else is incomplete evidence.
pub fn assess(input: ReadinessInput<'_>, now_ms: i64) -> LearningReadiness {
    let proposals = summary(input.proposals);
    let pending = newest(input.proposals, ProposalStatus::PendingApproval);
    let gate = input.gate;
    let gate_passed = gate.is_some_and(|gate| gate.passed);
    let gate_available = gate.map(|gate| gate.available).unwrap_or(0);
    let required = gate
        .map(|gate| gate.required)
        .unwrap_or(REQUIRED_EVALUABLE_DECISIONS);

    let state = if !input.project_open {
        ReadinessState::NoProject
    } else if input.health.decisions == 0 {
        ReadinessState::NoDecisions
    } else if let Some(pending) = pending {
        match pending.validation_status {
            Some(ValidationStatus::Passed) if pending.approval_eligible => {
                ReadinessState::ApprovalPending
            }
            Some(ValidationStatus::Stale) => ReadinessState::ValidationStale,
            Some(ValidationStatus::Failed)
            | Some(ValidationStatus::Inconclusive)
            | Some(ValidationStatus::InvalidEvidence) => ReadinessState::ValidationBlocked,
            _ => ReadinessState::ValidationCollecting,
        }
    } else if gate_passed {
        ReadinessState::AnalysisReady
    } else if newest(input.proposals, ProposalStatus::Approved).is_some() {
        ReadinessState::Approved
    } else if newest(input.proposals, ProposalStatus::Rejected).is_some() {
        ReadinessState::Rejected
    } else if newest(input.proposals, ProposalStatus::Stale).is_some() {
        ReadinessState::ValidationStale
    } else if input.health.complete > 0 {
        ReadinessState::CollectingEvidence
    } else {
        ReadinessState::EvidenceIncomplete
    };

    let prospective = input.prospective_eligible.unwrap_or(0);
    let validation_required = REQUIRED_VALIDATION_DECISIONS;
    let evidence = EvidenceProgress {
        decisions: input.health.decisions,
        complete: input.health.complete,
        incomplete: input.health.incomplete,
        learning_eligible: input.health.learning_eligible,
        required,
        gate_available,
        gate_passed,
    };

    let (headline, detail, blocking_gate, next_action) = match state {
        ReadinessState::NoProject => (
            "EVIDENCE CANNOT BE READ WITHOUT A PROJECT".to_string(),
            "Smart Brain evidence is stored with a project. With none open there is nothing honest to count.".to_string(),
            Some("an open project".to_string()),
            "Open or select a real NEXORA project, then return to Providers → Smart Routing.".to_string(),
        ),
        ReadinessState::NoDecisions => (
            "START WITH A REAL RECOMMENDATION".to_string(),
            "The project is open, but it has recorded no routing decision, so no evidence exists to attribute or learn from."
                .to_string(),
            Some("a recorded routing decision".to_string()),
            "In Smart Routing, choose the task you actually need and press Recommend. Recording a decision starts nothing."
                .to_string(),
        ),
        ReadinessState::EvidenceIncomplete => {
            let exclusion = first_exclusion(input.health);
            let named = exclusion
                .map(|(label, count)| format!("{count} exclusion{} of type “{label}”", if count == 1 { "" } else { "s" }))
                .unwrap_or_else(|| "no exclusion could be classified".to_string());
            (
                "EVIDENCE EXISTS, BUT NONE IS COMPLETE".to_string(),
                format!(
                    "{} recorded decision{}; 0 carry every fact a learning observation needs ({named}).",
                    input.health.decisions,
                    if input.health.decisions == 1 { "" } else { "s" }
                ),
                Some("decision completeness".to_string()),
                exclusion
                    .map(|(label, _)| action_for_exclusion(label).to_string())
                    .unwrap_or_else(|| "Record a new routing decision and follow it through to a linked, finished job.".to_string()),
            )
        }
        ReadinessState::CollectingEvidence => (
            "COLLECTING REAL EVIDENCE".to_string(),
            format!(
                "{} complete record{} · {} learning-eligible · the analysis gate needs {required} evaluable decisions.",
                input.health.complete,
                if input.health.complete == 1 { "" } else { "s" },
                input.health.learning_eligible
            ),
            Some(format!(
                "learning evidence: {} of {required} evaluable decisions",
                gate_available
            )),
            "Continue normal work: run real jobs, let them finish, and link each terminal job to its decision.".to_string(),
        ),
        ReadinessState::AnalysisReady => (
            "ANALYSIS IS AVAILABLE".to_string(),
            format!(
                "The evidence gate is satisfied: {gate_available} evaluable decisions (threshold {required}). Replay, calibration and shadow ranking are read-only; a learned-weight proposal is a suggestion that is never applied automatically."
            ),
            None,
            "Inspect replay, calibration and shadow ranking, or generate a learned-weight proposal. No weight changes at this stage."
                .to_string(),
        ),
        ReadinessState::ValidationCollecting => (
            "A PROPOSAL IS WAITING FOR NEW EVIDENCE".to_string(),
            format!(
                "The proposal is frozen against its generation evidence. Prospective validation has {prospective} usable decision{} after its boundary and needs {validation_required}; generation evidence is never reused.",
                if prospective == 1 { "" } else { "s" }
            ),
            Some(format!(
                "prospective evidence: {prospective} of {validation_required} usable decisions"
            )),
            format!(
                "Keep recording real decisions after the proposal's boundary. Its validation becomes possible at {validation_required} usable post-boundary decisions."
            ),
        ),
        ReadinessState::ValidationBlocked => (
            "PROSPECTIVE VALIDATION DID NOT PASS".to_string(),
            "The recorded comparison on new evidence did not favour the proposal, or was inconclusive. Approval is blocked by the backend; nothing was applied."
                .to_string(),
            Some("prospective validation result".to_string()),
            "Review the validation reasons. Approval stays blocked until a validation actually passes on new evidence."
                .to_string(),
        ),
        ReadinessState::ValidationStale => (
            "PROSPECTIVE VALIDATION IS STALE".to_string(),
            "New prospective evidence arrived after the recorded validation, so that result can no longer support approval. Nothing was applied."
                .to_string(),
            Some("a current prospective validation".to_string()),
            "Re-run validation on the current post-boundary evidence.".to_string(),
        ),
        ReadinessState::ApprovalPending => (
            "PROSPECTIVE VALIDATION PASSED — AWAITING YOUR DECISION".to_string(),
            "The backend's approval gate is satisfied. Approval records a review decision only; it does not activate a weight."
                .to_string(),
            Some("explicit user approval".to_string()),
            "Approve or reject the proposal in Learned Weight Proposals. Either choice leaves production routing unchanged."
                .to_string(),
        ),
        ReadinessState::Approved => (
            "A PROPOSAL WAS APPROVED — NOT ACTIVATED".to_string(),
            "The latest proposal was approved as a record. Production routing weights are unchanged and no promotion capability exists."
                .to_string(),
            None,
            "Continue collecting evidence. A new proposal can be evaluated whenever the analysis gate is satisfied."
                .to_string(),
        ),
        ReadinessState::Rejected => (
            "A PROPOSAL WAS REJECTED".to_string(),
            "The latest proposal was rejected. Production routing weights are unchanged."
                .to_string(),
            None,
            "Continue collecting evidence; a future proposal may be evaluated from the current gate."
                .to_string(),
        ),
    };

    LearningReadiness {
        schema_version: READINESS_SCHEMA_VERSION,
        generated_at_ms: now_ms,
        read_only: true,
        live_influence: false,
        production_weights_changed: false,
        project_open: input.project_open,
        state,
        headline,
        detail,
        blocking_gate,
        next_action,
        evidence,
        steps: guide(
            input.project_open,
            input.health,
            input.chosen,
            input.linked_jobs,
            input.decided_outcomes,
            gate_passed,
            proposals.as_ref(),
        ),
        features: features(),
        proposal: proposals,
        validation_minimum: validation_required,
        notices: vec![
            format!(
                "The analysis gate is an engineering sample boundary ({required} evaluable decisions, usable-sample bar {USABLE_SAMPLE}); it is not statistical proof."
            ),
            format!("A ratio below {MIN_SAMPLE} observations is reported as insufficient evidence, never as a rate."),
            "Approval records a review decision only. No command in this build applies, promotes or activates a learned weight.".to_string(),
        ],
    }
}

/// Ten steps in the order a real evidence record is produced. Every `Done` comes
/// from a count that is already visible in Evidence Health; a missing fact leaves
/// the step `Next` or `Pending` and never becomes a checkmark.
fn guide(
    project_open: bool,
    health: &EvidenceHealth,
    chosen: i64,
    linked: i64,
    decided: i64,
    gate_passed: bool,
    proposal: Option<&ProposalSummary>,
) -> Vec<GuideStep> {
    let step = |id: &str, title: &str, detail: String, done: bool, can_start: bool| GuideStep {
        id: id.to_string(),
        title: title.to_string(),
        detail,
        status: if done {
            GuideStatus::Done
        } else if can_start {
            GuideStatus::Next
        } else {
            GuideStatus::Pending
        },
    };
    let proposals = proposal
        .map(|proposal| {
            format!(
                "Latest proposal: {} · validation {}",
                proposal.status.as_str(),
                proposal
                    .validation_status
                    .map(|status| status.as_str())
                    .unwrap_or("not run")
            )
        })
        .unwrap_or_else(|| "No proposal has been generated.".to_string());
    vec![
        step(
            "open_project",
            "Open a real NEXORA project",
            "Routing evidence is stored per project; nothing is readable without one.".to_string(),
            project_open,
            true,
        ),
        step(
            "record_decision",
            "Record a Smart Routing decision",
            format!(
                "{} decision{} recorded. Recommend records what NEXORA would pick; it starts no job.",
                health.decisions,
                if health.decisions == 1 { "" } else { "s" }
            ),
            health.decisions > 0,
            project_open && health.decisions == 0,
        ),
        step(
            "choose_candidate",
            "Choose a recommended or alternative candidate",
            format!("{chosen} decision{} carry a chosen candidate.", if chosen == 1 { "" } else { "s" }),
            chosen > 0,
            health.decisions > 0 && chosen == 0,
        ),
        step(
            "execute_job",
            "Run that candidate as a real job",
            "Use the normal Studio workflow. This guide never starts a provider call.".to_string(),
            linked > 0,
            chosen > 0 && linked == 0,
        ),
        step(
            "terminal_outcome",
            "Wait for a genuine terminal result",
            format!(
                "{decided} linked job{} reached succeeded or failed.",
                if decided == 1 { "" } else { "s" }
            ),
            decided > 0,
            linked > 0 && decided == 0,
        ),
        step(
            "link_job",
            "Link the real job to its decision",
            format!("{linked} decision{} linked to a real job.", if linked == 1 { "" } else { "s" }),
            linked > 0,
            chosen > 0 && linked == 0,
        ),
        step(
            "complete_record",
            "Confirm Evidence Health marks it complete",
            if health.decisions == 0 {
                "No decision exists yet.".to_string()
            } else {
                format!(
                    "{} of {} record{} complete.",
                    health.complete,
                    health.decisions,
                    if health.decisions == 1 { "" } else { "s" }
                )
            },
            health.complete > 0,
            linked > 0 && health.complete == 0,
        ),
        step(
            "collect_enough",
            "Continue normal work until the gate is satisfied",
            format!(
                "{} of {} required evaluable decisions.",
                health.learning_eligible, REQUIRED_EVALUABLE_DECISIONS
            ),
            gate_passed,
            health.complete > 0 && !gate_passed,
        ),
        step(
            "run_analysis",
            "Use the analysis the state allows",
            "Replay, calibration and shadow ranking are read-only; a proposal is a bounded suggestion.".to_string(),
            proposal.is_some(),
            gate_passed,
        ),
        step(
            "review_proposal",
            "Review a proposal only after prospective validation",
            format!("{proposals} Approval changes no production weight."),
            proposal.is_some_and(|proposal| proposal.status == ProposalStatus::Approved),
            proposal.is_some_and(|proposal| {
                proposal.status == ProposalStatus::PendingApproval && proposal.approval_eligible
            }),
        ),
    ]
}

/// The feature map. It is a constant so the UI, tests and documentation describe
/// the same capabilities in the same order.
pub fn features() -> Vec<LearningFeature> {
    let feature = |id: &str,
                   name: &str,
                   purpose: &str,
                   consumes: &str,
                   requirement: &str,
                   produces: &str,
                   cannot: &str,
                   read_only: bool| LearningFeature {
        id: id.to_string(),
        name: name.to_string(),
        purpose: purpose.to_string(),
        consumes: consumes.to_string(),
        requirement: requirement.to_string(),
        produces: produces.to_string(),
        cannot: cannot.to_string(),
        read_only,
        affects_production: "none".to_string(),
    };
    vec![
        feature(
            "routing_decisions",
            "Routing decisions",
            "Record what NEXORA recommended and what you chose.",
            "A live recommendation and your explicit choice.",
            "An open project and a recommendation you act on.",
            "A stored decision with its candidate score snapshot and selection.",
            "Start a job, prove execution, or infer success from a selection.",
            false,
        ),
        feature(
            "evidence_health",
            "Evidence health",
            "Classify every decision as complete or excluded, with the reason.",
            "Stored decisions, linked jobs and stored provider identities.",
            "At least one recorded decision.",
            "Reconciled complete/incomplete counts and every exclusion reason.",
            "Repair, upgrade or reconstruct an incomplete record.",
            true,
        ),
        feature(
            "offline_replay",
            "Offline replay",
            "Re-check each stored decision against the evidence stored with it.",
            "Recorded decisions and their linked job rows.",
            "At least one recorded decision.",
            "A read-only consistency and determinism audit.",
            "Execute anything, re-run a provider, or change a decision.",
            true,
        ),
        feature(
            "confidence_calibration",
            "Confidence calibration",
            "Compare stored ordinal confidence labels with decided outcomes.",
            "Stored confidence labels and attributed outcomes.",
            "Decided outcomes; strata below 5 observations stay insufficient.",
            "Ordinal level reliability, kept separate from routing.",
            "Predict an outcome, prove probability, or change a confidence.",
            true,
        ),
        feature(
            "shadow_ranking",
            "Shadow ranking",
            "Re-order each decision's recorded candidates with alternative strategies.",
            "Recorded candidate snapshots and strictly earlier outcomes.",
            "At least two candidates per decision; 5 observations per identity for outcome strategies.",
            "Alternative orders compared with the recorded order.",
            "Select a candidate, route a job, or affect production ranking.",
            true,
        ),
        feature(
            "learned_weight_proposal",
            "Learned-weight proposal",
            "Suggest a bounded change to the three evidence weights.",
            "Evaluable decisions with stored score components and a decided outcome.",
            &format!(
                "{REQUIRED_EVALUABLE_DECISIONS} evaluable decisions; a proposal must strictly beat the production weights."
            ),
            "A stored proposal artifact with its frozen generation boundary.",
            "Apply, promote or activate a weight.",
            false,
        ),
        feature(
            "prospective_validation",
            "Prospective validation",
            "Compare the proposal with production weights on decisions recorded after its boundary.",
            "Strictly post-boundary decisions; generation evidence is excluded.",
            &format!(
                "{REQUIRED_VALIDATION_DECISIONS} usable prospective decisions and a non-identical ordering."
            ),
            "A bound validation result: passed, failed, inconclusive or insufficient.",
            "Reuse generation evidence, prove significance, or apply the proposal.",
            false,
        ),
        feature(
            "approval",
            "Explicit approval",
            "Record the user's decision about a validated proposal.",
            "A pending proposal whose backend approval gate is satisfied.",
            "A current, bound prospective validation that actually passed.",
            "An approval or rejection note on the artifact.",
            "Activate weights, change routing, or promote the proposal.",
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test fixtures only. None of these values is operational evidence.

    fn health(decisions: i64, complete: i64) -> EvidenceHealth {
        EvidenceHealth {
            decisions,
            complete,
            incomplete: decisions - complete,
            ..EvidenceHealth::default()
        }
    }

    fn gate(available: i64, required: i64, passed: bool) -> EvidenceGate {
        EvidenceGate {
            status: if passed {
                crate::weight_proposals::EvidenceStatus::Ready
            } else {
                crate::weight_proposals::EvidenceStatus::InsufficientEvidence
            },
            passed,
            available,
            required,
            reasons: Vec::new(),
            rationale: "fixture".into(),
        }
    }

    fn input<'a>(
        project_open: bool,
        health: &'a EvidenceHealth,
        gate: Option<&'a EvidenceGate>,
        proposals: &'a [ProposalSnapshot],
    ) -> ReadinessInput<'a> {
        ReadinessInput {
            project_open,
            health,
            gate,
            chosen: 0,
            linked_jobs: 0,
            decided_outcomes: 0,
            proposals,
            prospective_eligible: None,
        }
    }

    fn proposal(
        status: ProposalStatus,
        validation: Option<ValidationStatus>,
        eligible: bool,
    ) -> ProposalSnapshot {
        ProposalSnapshot {
            created_at_ms: 1_700_000_000_000,
            status,
            validation_status: validation,
            approval_eligible: eligible,
        }
    }

    #[test]
    fn no_project_is_reported_without_inventing_evidence() {
        let health = health(0, 0);
        let report = assess(input(false, &health, None, &[]), 7);
        assert_eq!(report.state, ReadinessState::NoProject);
        assert!(report.read_only);
        assert!(!report.live_influence);
        assert!(!report.production_weights_changed);
        assert_eq!(report.steps[0].status, GuideStatus::Next);
        assert_eq!(report.steps[1].status, GuideStatus::Pending);
    }

    #[test]
    fn an_open_project_without_decisions_reports_no_decisions() {
        let health = health(0, 0);
        let report = assess(input(true, &health, None, &[]), 7);
        assert_eq!(report.state, ReadinessState::NoDecisions);
        assert_eq!(report.evidence.decisions, 0);
        assert!(report.next_action.contains("Recommend"));
    }

    #[test]
    fn decisions_without_a_complete_record_are_incomplete_and_name_the_reason() {
        let mut health = health(2, 0);
        health.not_linked = 2;
        let report = assess(input(true, &health, None, &[]), 7);
        assert_eq!(report.state, ReadinessState::EvidenceIncomplete);
        assert!(report.detail.contains("2 exclusions"));
        assert!(report.detail.contains("no linked job"));
        assert!(report.next_action.contains("Link"));
        assert_eq!(report.evidence.incomplete, 2);
    }

    #[test]
    fn complete_records_below_the_gate_are_collecting() {
        let health = health(4, 2);
        let gate = gate(2, 20, false);
        let report = assess(input(true, &health, Some(&gate), &[]), 7);
        assert_eq!(report.state, ReadinessState::CollectingEvidence);
        assert_eq!(report.evidence.gate_available, 2);
        assert_eq!(report.steps[7].status, GuideStatus::Next);
    }

    fn evaluable_scan(evaluable: i64) -> crate::weight_proposals::EvidenceScan {
        crate::weight_proposals::EvidenceScan {
            decisions_scanned: evaluable,
            evaluable,
            with_success: evaluable,
            ..crate::weight_proposals::EvidenceScan::default()
        }
    }

    #[test]
    fn nineteen_evaluable_decisions_do_not_pass_the_real_gate() {
        let gate_value = crate::weight_proposals::gate(&evaluable_scan(19));
        assert!(!gate_value.passed);
        let health = health(19, 19);
        let report = assess(input(true, &health, Some(&gate_value), &[]), 7);
        assert_eq!(report.state, ReadinessState::CollectingEvidence);
        assert!(!report.evidence.gate_passed);
        assert_ne!(report.steps[7].status, GuideStatus::Done);
    }

    #[test]
    fn twenty_evaluable_decisions_pass_the_real_gate() {
        let gate_value = crate::weight_proposals::gate(&evaluable_scan(20));
        assert!(gate_value.passed);
        let health = health(20, 20);
        let report = assess(input(true, &health, Some(&gate_value), &[]), 7);
        assert_eq!(report.state, ReadinessState::AnalysisReady);
        assert!(report.evidence.gate_passed);
    }

    #[test]
    fn state_names_match_the_frontend_contract() {
        let expected = [
            (ReadinessState::NoProject, "no_project"),
            (ReadinessState::NoDecisions, "no_decisions"),
            (ReadinessState::EvidenceIncomplete, "evidence_incomplete"),
            (ReadinessState::CollectingEvidence, "collecting_evidence"),
            (ReadinessState::AnalysisReady, "analysis_ready"),
            (
                ReadinessState::ValidationCollecting,
                "validation_collecting",
            ),
            (ReadinessState::ValidationBlocked, "validation_blocked"),
            (ReadinessState::ValidationStale, "validation_stale"),
            (ReadinessState::ApprovalPending, "approval_pending"),
            (ReadinessState::Approved, "approved"),
            (ReadinessState::Rejected, "rejected"),
        ];
        for (state, name) in expected {
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::json!(name)
            );
        }
    }

    #[test]
    fn exactly_twenty_evaluable_decisions_pass_the_gate() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let report = assess(input(true, &health, Some(&gate), &[]), 7);
        assert_eq!(report.state, ReadinessState::AnalysisReady);
        assert!(report.evidence.gate_passed);
        assert_eq!(report.steps[7].status, GuideStatus::Done);
    }

    #[test]
    fn a_pending_proposal_without_prospective_evidence_is_collecting() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let proposals = [proposal(ProposalStatus::PendingApproval, None, false)];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::ValidationCollecting);
        assert!(report.detail.contains("never reused"));
    }

    #[test]
    fn a_failed_validation_blocks_approval() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let proposals = [proposal(
            ProposalStatus::PendingApproval,
            Some(ValidationStatus::Failed),
            false,
        )];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::ValidationBlocked);
        assert!(report.detail.contains("blocked"));
    }

    #[test]
    fn a_stale_validation_is_never_presented_as_passed() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let proposals = [proposal(
            ProposalStatus::PendingApproval,
            Some(ValidationStatus::Stale),
            false,
        )];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::ValidationStale);
        assert!(!report.proposal.unwrap().approval_eligible);
    }

    #[test]
    fn a_passed_validation_makes_approval_pending_but_not_active() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let proposals = [proposal(
            ProposalStatus::PendingApproval,
            Some(ValidationStatus::Passed),
            true,
        )];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::ApprovalPending);
        assert!(!report.production_weights_changed);
        assert!(!report.live_influence);
        assert!(report.detail.contains("does not activate"));
    }

    #[test]
    fn a_passed_validation_without_backend_eligibility_does_not_become_approval() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let proposals = [proposal(
            ProposalStatus::PendingApproval,
            Some(ValidationStatus::Passed),
            false,
        )];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::ValidationCollecting);
    }

    #[test]
    fn approval_is_never_reported_as_activation() {
        let health = health(20, 20);
        let gate = gate(20, 20, false);
        let proposals = [proposal(ProposalStatus::Approved, None, false)];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::Approved);
        assert!(report.headline.contains("NOT ACTIVATED"));
        assert!(!report.production_weights_changed);
    }

    #[test]
    fn a_rejected_proposal_stays_rejected() {
        let health = health(20, 20);
        let gate = gate(20, 20, false);
        let proposals = [proposal(ProposalStatus::Rejected, None, false)];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        assert_eq!(report.state, ReadinessState::Rejected);
    }

    #[test]
    fn readiness_is_deterministic_for_the_same_evidence() {
        let health = health(4, 2);
        let gate = gate(2, 20, false);
        let first = assess(input(true, &health, Some(&gate), &[]), 7);
        let second = assess(input(true, &health, Some(&gate), &[]), 7);
        assert_eq!(first, second);
    }

    #[test]
    fn guide_marks_done_only_from_present_facts() {
        let health = health(1, 1);
        let gate = gate(1, 20, false);
        let input = ReadinessInput {
            project_open: true,
            health: &health,
            gate: Some(&gate),
            chosen: 1,
            linked_jobs: 1,
            decided_outcomes: 1,
            proposals: &[],
            prospective_eligible: None,
        };
        let report = assess(input, 7);
        assert_eq!(report.state, ReadinessState::CollectingEvidence);
        for step in &report.steps[..7] {
            assert_eq!(step.status, GuideStatus::Done, "{} should be done", step.id);
        }
        assert_eq!(report.steps[7].status, GuideStatus::Next);
        assert_ne!(report.steps[8].status, GuideStatus::Done);
        assert_ne!(report.steps[9].status, GuideStatus::Done);
    }

    #[test]
    fn the_feature_map_never_claims_production_influence() {
        let features = features();
        assert_eq!(features.len(), 8);
        for feature in &features {
            assert_eq!(feature.affects_production, "none");
            assert!(!feature.name.is_empty());
            assert!(!feature.cannot.is_empty());
        }
        let analysis: Vec<&LearningFeature> = features
            .iter()
            .filter(|feature| {
                matches!(
                    feature.id.as_str(),
                    "evidence_health"
                        | "offline_replay"
                        | "confidence_calibration"
                        | "shadow_ranking"
                )
            })
            .collect();
        assert_eq!(analysis.len(), 4);
        assert!(analysis.iter().all(|feature| feature.read_only));
    }

    #[test]
    fn proposal_counts_are_real_and_separate() {
        let health = health(20, 20);
        let gate = gate(20, 20, true);
        let proposals = [
            proposal(ProposalStatus::Approved, None, false),
            proposal(ProposalStatus::Rejected, None, false),
            proposal(ProposalStatus::Stale, None, false),
        ];
        let report = assess(input(true, &health, Some(&gate), &proposals), 7);
        let summary = report.proposal.unwrap();
        assert_eq!(summary.approved, 1);
        assert_eq!(summary.rejected, 1);
        assert_eq!(summary.stale, 1);
        assert_eq!(summary.pending, 0);
        assert_eq!(report.state, ReadinessState::AnalysisReady);
    }
}
