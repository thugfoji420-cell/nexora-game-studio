//! Smart Brain Phase 2A.23 — learned weight proposals.
//!
//! This module is a pure, offline evaluator plus a small JSON store. It reads
//! routing decisions that were already recorded, recomputes the router's own
//! linear score under the current production weights and under a small, bounded
//! alternative weight set, and *describes* the difference against the outcomes
//! that were actually recorded.
//!
//! It changes no weight, ranks nothing live, starts no background loop, opens no
//! network connection and evaluates no provider. [`generate`] is a pure
//! function: it returns a value and nothing else. Persistence is separate and
//! explicit ([`load_store`] / [`save_store`]), and no code path in this module
//! can write a production weight — there is no setter for one anywhere.
//!
//! ## What is proposed, and what is not
//!
//! The production score is a fixed linear combination (see `routing::score`):
//!
//! ```text
//! total = 3 * compatibility + 2 * availability + 2 * admission + preference
//! ```
//!
//! Only the three *evidence* channels are proposable. `preference` is the user's
//! own explicit statement (Phase 2A.22) and is deliberately excluded: a learned
//! proposal must never be able to dilute or amplify what the user configured.
//!
//! Every proposed weight is an integer inside a hard bound, and every generated
//! configuration must keep the policy invariant the router already relies on:
//! compatibility (the capability/compatibility channel) must weigh at least as
//! much as availability and admission, so no weight set can let resource state
//! outrank capability evidence.
//!
//! ## What the evidence can and cannot support
//!
//! A proposal is only produced from decisions that carry the per-candidate score
//! components the router actually used. Those components were not persisted
//! before Phase 2A.23, so an older record is reported as `without_scores` rather
//! than being reconstructed or guessed. A decision also needs a candidate that
//! really ran and reached a decided outcome; an unexecuted alternative is never
//! treated as a failure.
//!
//! The resulting comparison is descriptive and observational. It says "under
//! these weights, the candidate that actually ran and succeeded would have been
//! ranked first in N more decisions". It does not say any other candidate would
//! have succeeded, it is not causal, and no significance is claimed.

use crate::routing_feedback::{CandidateScore, DecisionRecord, JobOutcome};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const WEIGHT_PROPOSAL_SCHEMA_VERSION: u32 = 1;
/// Stored proposals kept on disk. Older ones are dropped, newest kept.
pub const MAX_PROPOSALS: usize = 16;
/// The store is refused rather than truncated above this size.
pub const MAX_STORE_BYTES: u64 = 1_048_576;
/// A rejection reason is the only free text a user contributes.
pub const MAX_REASON_CHARS: usize = 280;
/// A candidate list longer than this is excluded rather than truncated.
pub const MAX_EVALUABLE_CANDIDATES: usize = 8;

/// Evaluable decisions required before a proposal may be produced. It is the
/// existing `routing_feedback::USABLE_SAMPLE` value, so a weight proposal is held
/// to the same evidence bar as every other Smart Brain ratio instead of a new,
/// invented one.
pub const REQUIRED_EVALUABLE_DECISIONS: i64 = 20;

// Bounds are deliberately narrow: a proposal may nudge the balance between
// evidence channels, never redefine it.
pub const COMPATIBILITY_BOUNDS: (u8, u8) = (2, 6);
pub const AVAILABILITY_BOUNDS: (u8, u8) = (1, 4);
pub const ADMISSION_BOUNDS: (u8, u8) = (1, 4);

/// The notice every proposal carries. It is a constant so the UI cannot invent
/// friendlier wording.
pub const ISOLATION_NOTICE: &str = "Approved proposals do not modify production routing weights. Applying or promoting learned weights is not part of this phase.";

// ---------------------------------------------------------------------------
// Weights
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RankingWeights {
    pub compatibility: u8,
    pub availability: u8,
    pub admission: u8,
    /// Carried so a proposal can be compared with the *complete* production
    /// vector. It is never proposed and never changed.
    pub preference: u8,
}

impl Default for RankingWeights {
    fn default() -> Self {
        Self::production()
    }
}

impl RankingWeights {
    /// Exactly the constants `routing::score` uses today.
    pub const fn production() -> Self {
        Self {
            compatibility: 3,
            availability: 2,
            admission: 2,
            preference: 1,
        }
    }

    /// Reproduce the router's total for one candidate.
    pub fn score(&self, candidate: &CandidateScore) -> u16 {
        self.compatibility as u16 * candidate.compatibility as u16
            + self.availability as u16 * candidate.availability as u16
            + self.admission as u16 * candidate.admission as u16
            + self.preference as u16 * candidate.preference as u16
    }

    /// Bounded, integer and policy-preserving. Anything else is refused.
    pub fn validate(&self) -> Result<(), ProposalError> {
        if self.compatibility < COMPATIBILITY_BOUNDS.0
            || self.compatibility > COMPATIBILITY_BOUNDS.1
        {
            return Err(ProposalError::Invalid(format!(
                "compatibility weight {} is outside {}..={}",
                self.compatibility, COMPATIBILITY_BOUNDS.0, COMPATIBILITY_BOUNDS.1
            )));
        }
        if self.availability < AVAILABILITY_BOUNDS.0 || self.availability > AVAILABILITY_BOUNDS.1 {
            return Err(ProposalError::Invalid(format!(
                "availability weight {} is outside {}..={}",
                self.availability, AVAILABILITY_BOUNDS.0, AVAILABILITY_BOUNDS.1
            )));
        }
        if self.admission < ADMISSION_BOUNDS.0 || self.admission > ADMISSION_BOUNDS.1 {
            return Err(ProposalError::Invalid(format!(
                "admission weight {} is outside {}..={}",
                self.admission, ADMISSION_BOUNDS.0, ADMISSION_BOUNDS.1
            )));
        }
        if self.preference > 2 {
            return Err(ProposalError::Invalid(
                "the preference term may not exceed the 2 the router caps it at".into(),
            ));
        }
        if self.compatibility < self.availability || self.compatibility < self.admission {
            return Err(ProposalError::Invalid(
                "compatibility must weigh at least as much as availability and admission".into(),
            ));
        }
        Ok(())
    }

    pub fn digest(&self) -> String {
        digest(&format!(
            "weights|{},{},{},{}",
            self.compatibility, self.availability, self.admission, self.preference
        ))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WeightDimension {
    Compatibility,
    Availability,
    Admission,
}

impl WeightDimension {
    pub fn as_str(self) -> &'static str {
        match self {
            WeightDimension::Compatibility => "compatibility",
            WeightDimension::Availability => "availability",
            WeightDimension::Admission => "admission",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            WeightDimension::Compatibility => "Compatibility",
            WeightDimension::Availability => "Availability",
            WeightDimension::Admission => "Admission",
        }
    }

    pub fn get(self, weights: &RankingWeights) -> u8 {
        match self {
            WeightDimension::Compatibility => weights.compatibility,
            WeightDimension::Availability => weights.availability,
            WeightDimension::Admission => weights.admission,
        }
    }
}

pub const PROPOSABLE_DIMENSIONS: [WeightDimension; 3] = [
    WeightDimension::Compatibility,
    WeightDimension::Availability,
    WeightDimension::Admission,
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightChange {
    pub dimension: WeightDimension,
    pub from: u8,
    pub to: u8,
    pub delta: i8,
}

fn changes(baseline: &RankingWeights, proposed: &RankingWeights) -> Vec<WeightChange> {
    PROPOSABLE_DIMENSIONS
        .iter()
        .filter_map(|dimension| {
            let from = dimension.get(baseline);
            let to = dimension.get(proposed);
            (from != to).then_some(WeightChange {
                dimension: *dimension,
                from,
                to,
                delta: to as i8 - from as i8,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Evidence
// ---------------------------------------------------------------------------

/// What happened to the candidate that actually ran.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Executed {
    pub provider_id: String,
    pub model_id: Option<String>,
    /// Only a finished, decided outcome counts: success or failure.
    pub succeeded: bool,
}

/// One recorded decision, reduced to the evidence a proposal may read.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceDecision {
    pub decision_id: String,
    pub decided_at_ms: i64,
    pub task_category: String,
    /// Candidates in the order the router recorded them, with the exact score
    /// components it used. Empty for a record made before components were kept.
    pub candidates: Vec<CandidateScore>,
    pub executed: Option<Executed>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceScan {
    pub decisions_scanned: i64,
    /// Records with no stored score components: not reconstructable, not used.
    pub without_scores: i64,
    pub single_candidate: i64,
    /// No candidate was ever selected or linked to a job.
    pub without_execution: i64,
    /// The executed identity is not one of the offered candidates.
    pub unattributable: i64,
    pub duplicate_identity: i64,
    pub oversized: i64,
    pub evaluable: i64,
    /// Evaluable decisions whose executed candidate succeeded.
    pub with_success: i64,
    /// Evaluable decisions whose executed candidate failed.
    pub with_failure: i64,
    pub digest: String,
}

impl EvidenceScan {
    /// Every scanned decision lands in exactly one bucket.
    pub fn reconciles(&self) -> bool {
        self.decisions_scanned
            == self.without_scores
                + self.single_candidate
                + self.without_execution
                + self.unattributable
                + self.duplicate_identity
                + self.oversized
                + self.evaluable
    }
}

fn identity_key(provider_id: &str, model_id: Option<&str>) -> String {
    format!("{}|{}", provider_id, model_id.unwrap_or(""))
}

/// Index of the executed identity inside the candidate list.
fn executed_index(decision: &EvidenceDecision) -> Option<usize> {
    let executed = decision.executed.as_ref()?;
    let key = identity_key(&executed.provider_id, executed.model_id.as_deref());
    decision.candidates.iter().position(|candidate| {
        identity_key(&candidate.provider_id, candidate.model_id.as_deref()) == key
    })
}

fn duplicate_identity(candidates: &[CandidateScore]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    candidates.iter().any(|candidate| {
        !seen.insert(identity_key(
            &candidate.provider_id,
            candidate.model_id.as_deref(),
        ))
    })
}

/// Classify every decision and count what the evidence actually contains.
pub fn scan(decisions: &[EvidenceDecision]) -> EvidenceScan {
    let mut scan = EvidenceScan {
        decisions_scanned: decisions.len() as i64,
        ..EvidenceScan::default()
    };
    for decision in decisions {
        if decision.candidates.is_empty() {
            scan.without_scores += 1;
        } else if decision.candidates.len() == 1 {
            scan.single_candidate += 1;
        } else if decision.candidates.len() > MAX_EVALUABLE_CANDIDATES {
            scan.oversized += 1;
        } else if duplicate_identity(&decision.candidates) {
            scan.duplicate_identity += 1;
        } else if decision.executed.is_none() {
            scan.without_execution += 1;
        } else if executed_index(decision).is_none() {
            scan.unattributable += 1;
        } else {
            scan.evaluable += 1;
            match decision
                .executed
                .as_ref()
                .map(|executed| executed.succeeded)
            {
                Some(true) => scan.with_success += 1,
                Some(false) => scan.with_failure += 1,
                None => {}
            }
        }
    }
    scan.digest = evidence_digest(&filtered(decisions));
    scan
}

/// Exactly the decisions a proposal may be evaluated on.
fn filtered(decisions: &[EvidenceDecision]) -> Vec<EvidenceDecision> {
    decisions
        .iter()
        .filter(|decision| {
            candidates_usable(&decision.candidates) && executed_index(decision).is_some()
        })
        .cloned()
        .collect()
}

fn candidates_usable(candidates: &[CandidateScore]) -> bool {
    candidates.len() >= 2
        && candidates.len() <= MAX_EVALUABLE_CANDIDATES
        && !duplicate_identity(candidates)
}

/// A stable digest of exactly the evidence a proposal was evaluated on.
fn evidence_digest(decisions: &[EvidenceDecision]) -> String {
    let mut canonical = String::from("evidence|");
    for decision in decisions {
        canonical.push_str(&decision.decision_id);
        canonical.push(':');
        canonical.push_str(&decision.task_category);
        for candidate in &decision.candidates {
            canonical.push('|');
            canonical.push_str(&candidate.provider_id);
            canonical.push(',');
            canonical.push_str(candidate.model_id.as_deref().unwrap_or(""));
            canonical.push(',');
            canonical.push_str(&format!(
                "{}/{}/{}/{}",
                candidate.compatibility,
                candidate.availability,
                candidate.admission,
                candidate.preference
            ));
        }
        if let Some(executed) = &decision.executed {
            canonical.push_str(&format!(
                "|@{}{}",
                identity_key(&executed.provider_id, executed.model_id.as_deref()),
                if executed.succeeded { "+" } else { "-" }
            ));
        }
        canonical.push(';');
    }
    digest(&canonical)
}

/// FNV-1a over canonical text: stable, cheap, and enough to detect a change.
pub fn digest(value: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{hash:016x}")
}

// ---------------------------------------------------------------------------
// Gate
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    /// No routing decision has ever been recorded.
    NoEvidence,
    /// Decisions exist but too few carry usable components and an outcome.
    InsufficientEvidence,
    /// Enough evidence to evaluate a bounded weight change.
    Ready,
}

impl EvidenceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            EvidenceStatus::NoEvidence => "no_evidence",
            EvidenceStatus::InsufficientEvidence => "insufficient_evidence",
            EvidenceStatus::Ready => "ready",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceGate {
    pub status: EvidenceStatus,
    pub passed: bool,
    pub available: i64,
    pub required: i64,
    pub reasons: Vec<String>,
    pub rationale: String,
}

/// The gate fails closed: anything short of enough evaluable decisions rejects.
pub fn gate(scan: &EvidenceScan) -> EvidenceGate {
    let rationale = format!(
        "A proposal needs {REQUIRED_EVALUABLE_DECISIONS} evaluable decisions: the same usable-sample bar the rest of the Smart Brain uses for a ratio. A decision is evaluable only when it carries the per-candidate score components the router used and an executed candidate with a decided outcome."
    );
    let mut reasons = Vec::new();
    if scan.decisions_scanned == 0 {
        reasons.push("no routing decision has been recorded yet".to_string());
    } else {
        if scan.without_scores > 0 {
            reasons.push(format!(
                "{} recorded decision{} predate score capture, so their ranking cannot be recomputed",
                scan.without_scores,
                if scan.without_scores == 1 { "" } else { "s" }
            ));
        }
        if scan.without_execution > 0 {
            reasons.push(format!(
                "{} decision{} never ran a candidate, so nothing is known about the outcome",
                scan.without_execution,
                if scan.without_execution == 1 { "" } else { "s" }
            ));
        }
        if scan.single_candidate > 0 {
            reasons.push(format!(
                "{} decision{} offered a single candidate: there is no ranking to compare",
                scan.single_candidate,
                if scan.single_candidate == 1 { "" } else { "s" }
            ));
        }
        if scan.duplicate_identity > 0 {
            reasons.push(format!(
                "{} decision{} listed the same identity twice and cannot be ranked",
                scan.duplicate_identity,
                if scan.duplicate_identity == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        if scan.oversized > 0 {
            reasons.push(format!(
                "{} decision{} offered more than {MAX_EVALUABLE_CANDIDATES} candidates and were excluded rather than truncated",
                scan.oversized,
                if scan.oversized == 1 { "" } else { "s" }
            ));
        }
        if scan.unattributable > 0 {
            reasons.push(format!(
                "{} decision{} ran an identity that was not among the offered candidates",
                scan.unattributable,
                if scan.unattributable == 1 { "" } else { "s" }
            ));
        }
    }
    let status = if scan.decisions_scanned == 0 {
        EvidenceStatus::NoEvidence
    } else if scan.evaluable < REQUIRED_EVALUABLE_DECISIONS {
        EvidenceStatus::InsufficientEvidence
    } else {
        EvidenceStatus::Ready
    };
    if status == EvidenceStatus::InsufficientEvidence {
        reasons.insert(
            0,
            format!(
                "{} of {REQUIRED_EVALUABLE_DECISIONS} evaluable decisions carry score components and a decided outcome",
                scan.evaluable
            ),
        );
    }
    EvidenceGate {
        status,
        passed: status == EvidenceStatus::Ready,
        available: scan.evaluable,
        required: REQUIRED_EVALUABLE_DECISIONS,
        reasons,
        rationale,
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SideMetrics {
    /// The candidate this side ranks first ran and succeeded.
    pub top1_succeeded: i64,
    /// It ran and failed.
    pub top1_failed: i64,
    /// It never ran, so nothing is known about it.
    pub top1_never_ran: i64,
    /// Sum of absolute position changes against the recorded order.
    pub rank_displacement: i64,
    pub pairs_agreed_with_recorded: i64,
    pub pairs_disagreed_with_recorded: i64,
}

impl SideMetrics {
    fn add(&mut self, other: &SideMetrics) {
        self.top1_succeeded += other.top1_succeeded;
        self.top1_failed += other.top1_failed;
        self.top1_never_ran += other.top1_never_ran;
        self.rank_displacement += other.rank_displacement;
        self.pairs_agreed_with_recorded += other.pairs_agreed_with_recorded;
        self.pairs_disagreed_with_recorded += other.pairs_disagreed_with_recorded;
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Evaluation {
    pub samples: i64,
    pub baseline: SideMetrics,
    pub proposed: SideMetrics,
    /// Decisions whose first choice differs between the two weight sets.
    pub top1_changed: i64,
    pub identical_orders: i64,
    /// Proposed order against the baseline order.
    pub rank_displacement: i64,
    pub top1_succeeded_delta: i64,
    pub top1_failed_delta: i64,
    pub top1_never_ran_delta: i64,
    /// Share of candidate pairs the proposal keeps in the recorded order.
    pub agreement_with_recorded_percent: Option<i64>,
    pub metric_notes: Vec<String>,
    pub unavailable_metrics: Vec<String>,
}

/// Mirror of the router's ordering: total first, then availability, then
/// admission, then identity. Remote/local and model-known tie-breaks are not
/// recorded, so identity settles those ties the same way on both sides.
fn order(weights: &RankingWeights, candidates: &[CandidateScore]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..candidates.len()).collect();
    indices.sort_by(|left, right| {
        let left_candidate = &candidates[*left];
        let right_candidate = &candidates[*right];
        weights
            .score(right_candidate)
            .cmp(&weights.score(left_candidate))
            .then_with(|| {
                right_candidate
                    .availability
                    .cmp(&left_candidate.availability)
            })
            .then_with(|| right_candidate.admission.cmp(&left_candidate.admission))
            .then_with(|| left_candidate.provider_id.cmp(&right_candidate.provider_id))
            .then_with(|| left_candidate.model_id.cmp(&right_candidate.model_id))
    });
    indices
}

fn side_metrics(
    weights: &RankingWeights,
    decision: &EvidenceDecision,
    executed: usize,
    recorded: &[usize],
) -> SideMetrics {
    let ordering = order(weights, &decision.candidates);
    let position = |index: usize| {
        ordering
            .iter()
            .position(|value| *value == index)
            .unwrap_or(0)
    };
    let recorded_position = |index: usize| {
        recorded
            .iter()
            .position(|value| *value == index)
            .unwrap_or(0)
    };
    let succeeded = decision
        .executed
        .as_ref()
        .map(|executed| executed.succeeded)
        .unwrap_or(false);

    let mut metrics = SideMetrics::default();
    if ordering[0] == executed {
        if succeeded {
            metrics.top1_succeeded = 1;
        } else {
            metrics.top1_failed = 1;
        }
    } else {
        metrics.top1_never_ran = 1;
    }
    for index in 0..decision.candidates.len() {
        metrics.rank_displacement +=
            (position(index) as i64 - recorded_position(index) as i64).abs();
    }
    for left in 0..decision.candidates.len() {
        for right in (left + 1)..decision.candidates.len() {
            let (first, second) = (left.min(right), left.max(right));
            let now = position(first) < position(second);
            let before = recorded_position(first) < recorded_position(second);
            if now == before {
                metrics.pairs_agreed_with_recorded += 1;
            } else {
                metrics.pairs_disagreed_with_recorded += 1;
            }
        }
    }
    metrics
}

/// Evaluate a proposed weight set against the baseline on exactly the same
/// decisions and the same candidate sets.
pub fn evaluate(
    decisions: &[EvidenceDecision],
    baseline: &RankingWeights,
    proposed: &RankingWeights,
) -> Evaluation {
    let mut evaluation = Evaluation {
        samples: 0,
        baseline: SideMetrics::default(),
        proposed: SideMetrics::default(),
        top1_changed: 0,
        identical_orders: 0,
        rank_displacement: 0,
        top1_succeeded_delta: 0,
        top1_failed_delta: 0,
        top1_never_ran_delta: 0,
        agreement_with_recorded_percent: None,
        metric_notes: vec![
            "Both weight sets are scored on the same decisions and the same candidate sets; the candidate list is never re-filtered for the proposal.".into(),
            "Only the candidate that actually ran has a known outcome. Every other candidate's outcome is unknown and is never counted as a failure or a success.".into(),
            "A ranking change is not an improvement by itself: the counts describe agreement with recorded outcomes, they do not establish one.".into(),
        ],
        unavailable_metrics: vec![
            "Quality, latency and cost are not compared: the decision record carries no per-candidate quality, latency or cost measurement, and none is invented.".into(),
            "Statistical significance is not computed: these are descriptive counts over a small observational sample.".into(),
        ],
    };

    let mut pairs_agreed = 0i64;
    let mut pairs_disagreed = 0i64;
    for decision in decisions {
        let Some(executed) = executed_index(decision) else {
            continue;
        };
        if !candidates_usable(&decision.candidates) {
            continue;
        }
        evaluation.samples += 1;
        let recorded = order(baseline, &decision.candidates);
        let baseline_metrics = side_metrics(baseline, decision, executed, &recorded);
        let proposed_metrics = side_metrics(proposed, decision, executed, &recorded);
        let proposed_order = order(proposed, &decision.candidates);

        if proposed_order == recorded {
            evaluation.identical_orders += 1;
        }
        if proposed_order.first() != recorded.first() {
            evaluation.top1_changed += 1;
        }
        evaluation.rank_displacement += proposed_metrics.rank_displacement;
        pairs_agreed += proposed_metrics.pairs_agreed_with_recorded;
        pairs_disagreed += proposed_metrics.pairs_disagreed_with_recorded;
        evaluation.baseline.add(&baseline_metrics);
        evaluation.proposed.add(&proposed_metrics);
    }
    evaluation.top1_succeeded_delta =
        evaluation.proposed.top1_succeeded - evaluation.baseline.top1_succeeded;
    evaluation.top1_failed_delta =
        evaluation.proposed.top1_failed - evaluation.baseline.top1_failed;
    evaluation.top1_never_ran_delta =
        evaluation.proposed.top1_never_ran - evaluation.baseline.top1_never_ran;
    let total_pairs = pairs_agreed + pairs_disagreed;
    evaluation.agreement_with_recorded_percent = (total_pairs > 0)
        .then(|| (pairs_agreed.saturating_mul(100) + total_pairs / 2) / total_pairs);
    evaluation
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    /// Evaluated and waiting for the user's decision.
    PendingApproval,
    /// The user approved the artifact. Nothing else happens.
    Approved,
    Rejected,
    /// The baseline weights or the evidence changed after evaluation.
    Stale,
}

impl ProposalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProposalStatus::PendingApproval => "pending_approval",
            ProposalStatus::Approved => "approved",
            ProposalStatus::Rejected => "rejected",
            ProposalStatus::Stale => "stale",
        }
    }

    /// Approved and rejected are terminal: a proposal never moves again.
    pub fn can_transition_to(self, next: ProposalStatus) -> bool {
        matches!(
            (self, next),
            (ProposalStatus::PendingApproval, ProposalStatus::Approved)
                | (ProposalStatus::PendingApproval, ProposalStatus::Rejected)
                | (ProposalStatus::PendingApproval, ProposalStatus::Stale)
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProposalAction {
    Approve,
    Reject,
    MarkStale,
}

impl ProposalAction {
    pub fn target(self) -> ProposalStatus {
        match self {
            ProposalAction::Approve => ProposalStatus::Approved,
            ProposalAction::Reject => ProposalStatus::Rejected,
            ProposalAction::MarkStale => ProposalStatus::Stale,
        }
    }
}

#[derive(Debug)]
pub enum ProposalError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Storage(String),
}

impl std::fmt::Display for ProposalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProposalError::Invalid(detail) => write!(formatter, "invalid input: {detail}"),
            ProposalError::NotFound(detail) => write!(formatter, "not found: {detail}"),
            ProposalError::Conflict(detail) => write!(formatter, "conflict: {detail}"),
            ProposalError::Storage(detail) => write!(formatter, "storage: {detail}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Proposal
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalEvidence {
    pub digest: String,
    pub samples: i64,
    pub with_success: i64,
    pub with_failure: i64,
    pub required: i64,
    pub method: String,
    pub gate_rationale: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeightProposal {
    pub schema_version: u32,
    /// Stable, derived from the fingerprint: the same evidence and the same
    /// weights can never produce two different ids.
    pub proposal_id: String,
    pub created_at_ms: i64,
    pub status: ProposalStatus,
    pub baseline: RankingWeights,
    pub proposed: RankingWeights,
    pub changes: Vec<WeightChange>,
    pub evidence: ProposalEvidence,
    pub evaluation: Evaluation,
    pub rationale: Vec<String>,
    pub limitations: Vec<String>,
    /// Always false: an approval is a note on an artifact, not an activation.
    pub applies_to_production: bool,
    /// Always false, carried explicitly so the UI cannot imply otherwise.
    pub production_weights_changed: bool,
    pub live_influence: bool,
    pub notice: String,
    pub fingerprint: String,
    pub approved_at_ms: Option<i64>,
    pub rejected_at_ms: Option<i64>,
    pub rejection_reason: Option<String>,
}

fn fingerprint(
    baseline: &RankingWeights,
    proposed: &RankingWeights,
    evidence_digest: &str,
    evaluation: &Evaluation,
) -> String {
    digest(&format!(
        "proposal|{WEIGHT_PROPOSAL_SCHEMA_VERSION}|{}|{}|{}|{}|{}|{}|{}",
        baseline.digest(),
        proposed.digest(),
        evidence_digest,
        evaluation.samples,
        evaluation.baseline.top1_succeeded,
        evaluation.proposed.top1_succeeded,
        evaluation.rank_displacement
    ))
}

impl WeightProposal {
    /// Revalidate everything an approval depends on.
    pub fn verify(&self) -> Result<(), ProposalError> {
        if self.schema_version != WEIGHT_PROPOSAL_SCHEMA_VERSION {
            return Err(ProposalError::Invalid(format!(
                "proposal schema {} is not {WEIGHT_PROPOSAL_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        self.baseline.validate()?;
        self.proposed.validate()?;
        if self.baseline != RankingWeights::production() {
            return Err(ProposalError::Invalid(
                "the recorded baseline is not the production weight set".into(),
            ));
        }
        if self.changes.is_empty() {
            return Err(ProposalError::Invalid(
                "a proposal that changes no weight is not a proposal".into(),
            ));
        }
        let expected = fingerprint(
            &self.baseline,
            &self.proposed,
            &self.evidence.digest,
            &self.evaluation,
        );
        if expected != self.fingerprint {
            return Err(ProposalError::Conflict(format!(
                "proposal fingerprint {} does not match its contents ({expected})",
                self.fingerprint
            )));
        }
        if self.proposal_id != self.fingerprint[..16] {
            return Err(ProposalError::Conflict(
                "proposal id does not match its fingerprint".into(),
            ));
        }
        if self.evidence.samples < self.evidence.required {
            return Err(ProposalError::Invalid(
                "the evidence gate did not pass for this proposal".into(),
            ));
        }
        if self.applies_to_production || self.production_weights_changed || self.live_influence {
            return Err(ProposalError::Invalid(
                "a proposal may never claim influence over production routing".into(),
            ));
        }
        Ok(())
    }

    pub fn is_stale(&self, evidence_digest: &str) -> bool {
        self.evidence.digest != evidence_digest || self.baseline != RankingWeights::production()
    }
}

// ---------------------------------------------------------------------------
// Generation
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum GenerationOutcome {
    Proposed(Box<WeightProposal>),
    NotProposed {
        status: EvidenceStatus,
        gate: EvidenceGate,
        reasons: Vec<String>,
    },
}

fn deviation(baseline: &RankingWeights, other: &RankingWeights) -> u16 {
    PROPOSABLE_DIMENSIONS
        .iter()
        .map(|dimension| {
            (dimension.get(baseline) as i16 - dimension.get(other) as i16).unsigned_abs()
        })
        .sum()
}

/// Search the bounded grid and keep the best configuration, if any strictly
/// improves the descriptive outcome counts. Pure and deterministic: the same
/// evidence always yields the same proposal id.
pub fn generate(decisions: &[EvidenceDecision], now_ms: i64) -> GenerationOutcome {
    let scan = scan(decisions);
    let gate = gate(&scan);
    if !gate.passed {
        return GenerationOutcome::NotProposed {
            status: gate.status,
            gate,
            reasons: vec!["no weight proposal was produced: the evidence gate did not pass".into()],
        };
    }
    let baseline = RankingWeights::production();
    let usable = filtered(decisions);
    let mut best: Option<(RankingWeights, Evaluation)> = None;
    for compatibility in COMPATIBILITY_BOUNDS.0..=COMPATIBILITY_BOUNDS.1 {
        for availability in AVAILABILITY_BOUNDS.0..=AVAILABILITY_BOUNDS.1 {
            for admission in ADMISSION_BOUNDS.0..=ADMISSION_BOUNDS.1 {
                let candidate = RankingWeights {
                    compatibility,
                    availability,
                    admission,
                    preference: baseline.preference,
                };
                if candidate == baseline || candidate.validate().is_err() {
                    continue;
                }
                let evaluation = evaluate(&usable, &baseline, &candidate);
                let better = match &best {
                    None => true,
                    Some((current, current_evaluation)) => {
                        // Lexicographic and strict, so ties keep the earliest
                        // configuration in iteration order: deterministic.
                        (
                            evaluation.proposed.top1_succeeded,
                            -evaluation.proposed.top1_failed,
                            std::cmp::Reverse(deviation(&baseline, &candidate)),
                        ) > (
                            current_evaluation.proposed.top1_succeeded,
                            -current_evaluation.proposed.top1_failed,
                            std::cmp::Reverse(deviation(&baseline, current)),
                        )
                    }
                };
                if better {
                    best = Some((candidate, evaluation));
                }
            }
        }
    }

    let Some((proposed, evaluation)) = best else {
        return GenerationOutcome::NotProposed {
            status: EvidenceStatus::Ready,
            gate,
            reasons: vec!["no valid weight set exists inside the bounds".into()],
        };
    };

    // A proposal must strictly beat the production weights on at least one of
    // the two honest counts. A different ranking is not an improvement.
    if evaluation.proposed.top1_succeeded <= evaluation.baseline.top1_succeeded
        && evaluation.proposed.top1_failed >= evaluation.baseline.top1_failed
    {
        return GenerationOutcome::NotProposed {
            status: EvidenceStatus::Ready,
            gate,
            reasons: vec![format!(
                "the recorded evidence does not favour any bounded weight change: the best set ranked the successful candidate first {} times against {} for the production weights",
                evaluation.proposed.top1_succeeded, evaluation.baseline.top1_succeeded
            )],
        };
    }

    let changes = changes(&baseline, &proposed);
    let evidence_digest = evidence_digest(&usable);
    let fingerprint = fingerprint(&baseline, &proposed, &evidence_digest, &evaluation);
    let proposal = WeightProposal {
        schema_version: WEIGHT_PROPOSAL_SCHEMA_VERSION,
        proposal_id: fingerprint[..16].to_string(),
        created_at_ms: now_ms,
        status: ProposalStatus::PendingApproval,
        baseline,
        proposed,
        changes: changes.clone(),
        evidence: ProposalEvidence {
            digest: evidence_digest,
            samples: evaluation.samples,
            with_success: scan.with_success,
            with_failure: scan.with_failure,
            required: REQUIRED_EVALUABLE_DECISIONS,
            method: "Bounded grid search over the three evidence weights, scored by recomputing the router's own linear total per candidate from the stored score components, then comparing which candidate each weight set ranks first against the candidate that actually ran.".into(),
            gate_rationale: gate.rationale.clone(),
        },
        rationale: {
            let mut lines = vec![format!(
                "Evaluated {} decisions that carry score components and a decided outcome, out of {} recorded.",
                evaluation.samples, scan.decisions_scanned
            )];
            for change in &changes {
                lines.push(format!(
                    "{} weight {} → {}: places the candidate that actually ran and succeeded first in more of the evaluated decisions than the production weights did",
                    change.dimension.label(),
                    change.from,
                    change.to
                ));
            }
            lines
        },
        evaluation,
        limitations: vec![
            "This is observational evidence, not a controlled experiment: only the candidate that ran has an outcome.".into(),
            "The other candidates in each decision were never executed, so their outcome is unknown and is not counted as a failure.".into(),
            "Quality, latency and cost are not part of this comparison and are not claimed to improve.".into(),
            "The proposal was chosen from the same records it is measured on; it is not an independent validation set.".into(),
            "The preference term is excluded: user-configured preferences are not learnable weights.".into(),
        ],
        applies_to_production: false,
        production_weights_changed: false,
        live_influence: false,
        notice: ISOLATION_NOTICE.to_string(),
        fingerprint,
        approved_at_ms: None,
        rejected_at_ms: None,
        rejection_reason: None,
    };
    GenerationOutcome::Proposed(Box::new(proposal))
}

// ---------------------------------------------------------------------------
// Transitions
// ---------------------------------------------------------------------------

/// Apply one lifecycle action. Approval is refused unless the proposal is
/// pending, unmodified, gate-passed and still matches the current evidence.
pub fn transition(
    proposal: &mut WeightProposal,
    action: ProposalAction,
    now_ms: i64,
    reason: Option<&str>,
    expected_fingerprint: Option<&str>,
    current_evidence_digest: Option<&str>,
) -> Result<(), ProposalError> {
    let target = action.target();
    if !proposal.status.can_transition_to(target) {
        return Err(ProposalError::Conflict(format!(
            "a {} proposal cannot become {}",
            proposal.status.as_str(),
            target.as_str()
        )));
    }
    if action != ProposalAction::MarkStale {
        proposal.verify()?;
        if let Some(expected) = expected_fingerprint
            && expected != proposal.fingerprint
        {
            return Err(ProposalError::Conflict(
                "the proposal changed since it was opened; reopen it before deciding".into(),
            ));
        }
        if let Some(digest) = current_evidence_digest
            && proposal.is_stale(digest)
        {
            return Err(ProposalError::Conflict(
                "the evidence changed after this proposal was evaluated".into(),
            ));
        }
    }
    match action {
        ProposalAction::Approve => {
            proposal.approved_at_ms = Some(now_ms);
            proposal.status = ProposalStatus::Approved;
        }
        ProposalAction::Reject => {
            proposal.rejected_at_ms = Some(now_ms);
            proposal.rejection_reason = reason
                .map(|value| {
                    value
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(MAX_REASON_CHARS)
                        .collect::<String>()
                        .trim()
                        .to_string()
                })
                .filter(|value| !value.is_empty());
            proposal.status = ProposalStatus::Rejected;
        }
        ProposalAction::MarkStale => {
            proposal.status = ProposalStatus::Stale;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalStore {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub proposals: Vec<WeightProposal>,
}

impl ProposalStore {
    pub fn empty() -> Self {
        Self {
            schema_version: WEIGHT_PROPOSAL_SCHEMA_VERSION,
            proposals: Vec::new(),
        }
    }

    /// Newest first, deduplicated by fingerprint, bounded, invalid entries
    /// dropped.
    pub fn normalize(&mut self) {
        self.schema_version = WEIGHT_PROPOSAL_SCHEMA_VERSION;
        let mut seen = std::collections::BTreeSet::new();
        self.proposals.retain(|proposal| {
            proposal.verify().is_ok() && seen.insert(proposal.fingerprint.clone())
        });
        self.proposals
            .sort_by_key(|proposal| std::cmp::Reverse(proposal.created_at_ms));
        self.proposals.truncate(MAX_PROPOSALS);
    }
}

/// Load the store. A malformed file is reported as empty rather than crashing or
/// being rewritten; individual invalid proposals are dropped by `normalize`.
pub fn load_store(path: &Path) -> ProposalStore {
    let Ok(metadata) = fs::metadata(path) else {
        return ProposalStore::empty();
    };
    if metadata.len() > MAX_STORE_BYTES {
        return ProposalStore::empty();
    }
    let Ok(text) = fs::read_to_string(path) else {
        return ProposalStore::empty();
    };
    let mut store: ProposalStore =
        serde_json::from_str(&text).unwrap_or_else(|_| ProposalStore::empty());
    store.normalize();
    store
}

pub fn save_store(path: &Path, store: &mut ProposalStore) -> Result<(), ProposalError> {
    store.normalize();
    let text = serde_json::to_string_pretty(store)
        .map_err(|error| ProposalError::Storage(error.to_string()))?;
    if text.len() as u64 > MAX_STORE_BYTES {
        return Err(ProposalError::Storage(
            "the proposal store would exceed its size limit".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| ProposalError::Storage(error.to_string()))?;
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, text.as_bytes())
        .map_err(|error| ProposalError::Storage(error.to_string()))?;
    fs::rename(&temporary, path).map_err(|error| ProposalError::Storage(error.to_string()))?;
    Ok(())
}

/// Insert or replace by fingerprint, keeping the newest first.
pub fn upsert(store: &mut ProposalStore, proposal: WeightProposal) {
    store
        .proposals
        .retain(|existing| existing.fingerprint != proposal.fingerprint);
    store.proposals.push(proposal);
    store.normalize();
}

// ---------------------------------------------------------------------------
// Report and record adapter
// ---------------------------------------------------------------------------

/// Everything the UI needs in one read: the production baseline, what the stored
/// evidence actually contains, and the proposal history.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalReport {
    pub schema_version: u32,
    pub generated_at_ms: i64,
    /// Always true: reading the report changes nothing.
    pub read_only: bool,
    /// Always false: nothing here reaches production routing.
    pub live_influence: bool,
    /// Always false.
    pub production_weights_changed: bool,
    pub baseline: RankingWeights,
    pub proposable_dimensions: Vec<String>,
    pub required: i64,
    pub project_open: bool,
    pub evidence_status: EvidenceStatus,
    pub evidence_reasons: Vec<String>,
    pub evidence: Option<EvidenceScan>,
    pub gate: Option<EvidenceGate>,
    pub proposals: Vec<WeightProposal>,
    pub store_capacity: i64,
    pub notice: String,
}

pub fn report(
    scan: Option<&EvidenceScan>,
    store: &ProposalStore,
    project_open: bool,
    now_ms: i64,
) -> ProposalReport {
    let gate_value = scan.map(gate);
    let evidence_status = gate_value
        .as_ref()
        .map(|gate| gate.status)
        .unwrap_or(EvidenceStatus::NoEvidence);
    let evidence_reasons = if project_open {
        gate_value
            .as_ref()
            .map(|gate| gate.reasons.clone())
            .unwrap_or_default()
    } else {
        vec!["open a project to read its recorded routing evidence".to_string()]
    };
    ProposalReport {
        schema_version: WEIGHT_PROPOSAL_SCHEMA_VERSION,
        generated_at_ms: now_ms,
        read_only: true,
        live_influence: false,
        production_weights_changed: false,
        baseline: RankingWeights::production(),
        proposable_dimensions: PROPOSABLE_DIMENSIONS
            .iter()
            .map(|dimension| dimension.as_str().to_string())
            .collect(),
        required: REQUIRED_EVALUABLE_DECISIONS,
        project_open,
        evidence_status,
        evidence_reasons,
        evidence: scan.cloned(),
        gate: gate_value,
        proposals: store.proposals.clone(),
        store_capacity: MAX_PROPOSALS as i64,
        notice: ISOLATION_NOTICE.to_string(),
    }
}

/// Move every pending proposal whose evidence no longer matches to `Stale`.
/// Returns whether anything changed, so the caller only rewrites when it must.
pub fn mark_stale_proposals(store: &mut ProposalStore, evidence_digest: &str) -> bool {
    let mut changed = false;
    for proposal in store.proposals.iter_mut() {
        if proposal.status == ProposalStatus::PendingApproval && proposal.is_stale(evidence_digest)
        {
            proposal.status = ProposalStatus::Stale;
            changed = true;
        }
    }
    changed
}

/// Reduce a stored decision to the evidence a proposal may read. Only a decided
/// job outcome becomes an observation; queued, running, cancelled and unknown
/// stay `None` rather than being read as a failure.
pub fn evidence_from_record(record: &DecisionRecord) -> EvidenceDecision {
    let executed = match (record.selected.as_ref(), record.job_outcome) {
        (Some(selected), JobOutcome::Succeeded) => Some(Executed {
            provider_id: selected.provider_id.clone(),
            model_id: selected.model_id.clone(),
            succeeded: true,
        }),
        (Some(selected), JobOutcome::Failed) => Some(Executed {
            provider_id: selected.provider_id.clone(),
            model_id: selected.model_id.clone(),
            succeeded: false,
        }),
        _ => None,
    };
    EvidenceDecision {
        decision_id: record.decision_id.clone(),
        decided_at_ms: record.decided_at_ms,
        task_category: record.task_category.clone(),
        candidates: record.summary.scored.clone(),
        executed,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        provider: &str,
        compatibility: u8,
        availability: u8,
        admission: u8,
    ) -> CandidateScore {
        let mut score = CandidateScore {
            provider_id: provider.into(),
            model_id: None,
            compatibility,
            availability,
            admission,
            preference: 0,
            total: 0,
        };
        score.total = RankingWeights::production().score(&score);
        score
    }

    /// A decision where the production weights put an unexecuted candidate first
    /// while the candidate that actually ran and succeeded sits second.
    fn flipped_decision(index: usize) -> EvidenceDecision {
        EvidenceDecision {
            decision_id: format!("00000000-0000-0000-0000-{index:012}"),
            decided_at_ms: index as i64,
            task_category: "text_to_image".into(),
            candidates: vec![
                candidate("mock.image.basic", 4, 1, 3),
                candidate("mock.image.gpu-heavy", 3, 3, 2),
            ],
            executed: Some(Executed {
                provider_id: "mock.image.gpu-heavy".into(),
                model_id: None,
                succeeded: true,
            }),
        }
    }

    fn ready_evidence() -> Vec<EvidenceDecision> {
        (0..REQUIRED_EVALUABLE_DECISIONS as usize)
            .map(flipped_decision)
            .collect()
    }

    fn proposed_of(outcome: GenerationOutcome) -> WeightProposal {
        match outcome {
            GenerationOutcome::Proposed(proposal) => *proposal,
            GenerationOutcome::NotProposed { reasons, .. } => {
                panic!("expected a proposal, got {reasons:?}")
            }
        }
    }

    #[test]
    fn production_weights_are_the_router_constants() {
        let weights = RankingWeights::production();
        assert_eq!(
            (
                weights.compatibility,
                weights.availability,
                weights.admission,
                weights.preference
            ),
            (3, 2, 2, 1)
        );
        assert!(weights.validate().is_ok());
    }

    #[test]
    fn weights_reject_invalid_ranges() {
        let mut weights = RankingWeights::production();
        weights.compatibility = 9;
        assert!(weights.validate().is_err());
        let mut weights = RankingWeights::production();
        weights.availability = 0;
        assert!(weights.validate().is_err());
        let mut weights = RankingWeights::production();
        weights.admission = 5;
        assert!(weights.validate().is_err());
        let mut weights = RankingWeights::production();
        weights.preference = 3;
        assert!(weights.validate().is_err());
    }

    #[test]
    fn weights_preserve_the_capability_invariant() {
        let weights = RankingWeights {
            compatibility: 2,
            availability: 4,
            admission: 2,
            preference: 1,
        };
        assert!(weights.validate().is_err());
    }

    #[test]
    fn digest_is_stable_and_sensitive() {
        let weights = RankingWeights::production();
        assert_eq!(weights.digest(), weights.digest());
        let other = RankingWeights {
            compatibility: 2,
            ..weights
        };
        assert_ne!(weights.digest(), other.digest());
    }

    #[test]
    fn empty_evidence_is_no_evidence() {
        let scan = scan(&[]);
        assert_eq!(scan.decisions_scanned, 0);
        assert!(scan.reconciles());
        let gate = gate(&scan);
        assert_eq!(gate.status, EvidenceStatus::NoEvidence);
        assert!(!gate.passed);
    }

    #[test]
    fn records_without_components_are_counted_and_excluded() {
        let mut decision = flipped_decision(1);
        decision.candidates.clear();
        let scan = scan(&[decision]);
        assert_eq!(scan.without_scores, 1);
        assert_eq!(scan.evaluable, 0);
        assert!(scan.reconciles());
        assert_eq!(gate(&scan).status, EvidenceStatus::InsufficientEvidence);
    }

    #[test]
    fn single_candidate_decisions_are_not_evaluable() {
        let mut decision = flipped_decision(1);
        decision.candidates.truncate(1);
        let scan = scan(&[decision]);
        assert_eq!(scan.single_candidate, 1);
        assert_eq!(scan.evaluable, 0);
    }

    #[test]
    fn unexecuted_decisions_are_not_evaluable() {
        let mut decision = flipped_decision(1);
        decision.executed = None;
        let scan = scan(&[decision]);
        assert_eq!(scan.without_execution, 1);
        assert_eq!(scan.evaluable, 0);
    }

    #[test]
    fn an_unattributable_execution_is_counted_separately() {
        let mut decision = flipped_decision(1);
        decision.executed = Some(Executed {
            provider_id: "cloud.other".into(),
            model_id: None,
            succeeded: true,
        });
        let scan = scan(&[decision]);
        assert_eq!(scan.unattributable, 1);
        assert_eq!(scan.evaluable, 0);
    }

    #[test]
    fn duplicate_and_oversized_decisions_are_excluded() {
        let mut duplicate = flipped_decision(1);
        duplicate.candidates = vec![
            candidate("mock.image.basic", 4, 1, 3),
            candidate("mock.image.basic", 4, 1, 3),
        ];
        duplicate.executed = Some(Executed {
            provider_id: "mock.image.basic".into(),
            model_id: None,
            succeeded: true,
        });
        let first_scan = scan(&[duplicate]);
        assert_eq!(first_scan.duplicate_identity, 1);

        let mut oversized = flipped_decision(2);
        oversized.candidates = (0..9)
            .map(|index| candidate(&format!("provider.{index}"), 3, 2, 2))
            .collect();
        let second_scan = scan(&[oversized]);
        assert_eq!(second_scan.oversized, 1);
    }

    #[test]
    fn gate_fails_closed_below_the_usable_sample() {
        let evidence: Vec<_> = (0..(REQUIRED_EVALUABLE_DECISIONS as usize - 1))
            .map(flipped_decision)
            .collect();
        let scan = scan(&evidence);
        assert_eq!(scan.evaluable, REQUIRED_EVALUABLE_DECISIONS - 1);
        let gate = gate(&scan);
        assert_eq!(gate.status, EvidenceStatus::InsufficientEvidence);
        assert!(!gate.passed);
        assert!(gate.reasons[0].contains("evaluable decisions"));
    }

    #[test]
    fn gate_passes_at_the_usable_sample() {
        let scan = scan(&ready_evidence());
        let gate = gate(&scan);
        assert_eq!(gate.status, EvidenceStatus::Ready);
        assert!(gate.passed);
        assert_eq!(gate.available, REQUIRED_EVALUABLE_DECISIONS);
    }

    #[test]
    fn evaluation_of_the_baseline_against_itself_is_neutral() {
        let evidence = ready_evidence();
        let weights = RankingWeights::production();
        let evaluation = evaluate(&evidence, &weights, &weights);
        assert_eq!(evaluation.samples, REQUIRED_EVALUABLE_DECISIONS);
        assert_eq!(evaluation.top1_changed, 0);
        assert_eq!(evaluation.identical_orders, evaluation.samples);
        assert_eq!(evaluation.top1_succeeded_delta, 0);
        assert_eq!(evaluation.rank_displacement, 0);
        assert_eq!(evaluation.agreement_with_recorded_percent, Some(100));
    }

    #[test]
    fn evaluation_is_deterministic() {
        let evidence = ready_evidence();
        let baseline = RankingWeights::production();
        let proposed = RankingWeights {
            compatibility: 5,
            availability: 4,
            admission: 2,
            preference: 1,
        };
        assert_eq!(
            evaluate(&evidence, &baseline, &proposed),
            evaluate(&evidence, &baseline, &proposed)
        );
    }

    #[test]
    fn a_heavier_availability_weight_can_rank_the_successful_candidate_first() {
        let evidence = ready_evidence();
        let baseline = RankingWeights::production();
        let heavier = RankingWeights {
            compatibility: 5,
            availability: 4,
            admission: 2,
            preference: 1,
        };
        let evaluation = evaluate(&evidence, &baseline, &heavier);
        assert_eq!(evaluation.baseline.top1_succeeded, 0);
        assert_eq!(
            evaluation.baseline.top1_never_ran,
            REQUIRED_EVALUABLE_DECISIONS
        );
        assert_eq!(
            evaluation.proposed.top1_succeeded,
            REQUIRED_EVALUABLE_DECISIONS
        );
        assert_eq!(evaluation.top1_changed, REQUIRED_EVALUABLE_DECISIONS);
        assert!(evaluation.rank_displacement > 0);
    }

    #[test]
    fn evaluation_never_invents_an_outcome_for_an_unexecuted_candidate() {
        let mut decision = flipped_decision(1);
        decision.executed = Some(Executed {
            provider_id: "mock.image.basic".into(),
            model_id: None,
            succeeded: false,
        });
        let weights = RankingWeights::production();
        let evaluation = evaluate(&[decision], &weights, &weights);
        assert_eq!(evaluation.baseline.top1_failed, 1);
        assert_eq!(evaluation.proposed.top1_never_ran, 0);
        // The candidate that never ran is not counted as a success.
        assert_eq!(evaluation.baseline.top1_succeeded, 0);
    }

    #[test]
    fn improvement_is_refused_when_the_evidence_favours_no_change() {
        // Every decision already ranks the executed, successful candidate first.
        let evidence: Vec<_> = (0..REQUIRED_EVALUABLE_DECISIONS as usize)
            .map(|index| {
                let mut decision = flipped_decision(index);
                decision.candidates = vec![
                    candidate("mock.image.gpu-heavy", 4, 3, 3),
                    candidate("mock.image.basic", 3, 1, 1),
                ];
                decision
            })
            .collect();
        match generate(&evidence, 1) {
            GenerationOutcome::NotProposed {
                status, reasons, ..
            } => {
                assert_eq!(status, EvidenceStatus::Ready);
                assert!(reasons[0].contains("does not favour"));
            }
            GenerationOutcome::Proposed(_) => panic!("no change should be proposed"),
        }
    }

    #[test]
    fn a_ready_dataset_produces_a_bounded_deterministic_proposal() {
        let evidence = ready_evidence();
        let first = proposed_of(generate(&evidence, 1_000));
        let second = proposed_of(generate(&evidence, 2_000));
        assert_eq!(first.proposal_id, second.proposal_id);
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(first.status, ProposalStatus::PendingApproval);
        assert_eq!(first.baseline, RankingWeights::production());
        assert_eq!(first.proposed.preference, first.baseline.preference);
        assert!(first.proposed.validate().is_ok());
        assert!(!first.changes.is_empty());
        assert!(
            first.evaluation.proposed.top1_succeeded > first.evaluation.baseline.top1_succeeded
        );
        assert_eq!(first.evidence.required, REQUIRED_EVALUABLE_DECISIONS);
        assert!(first.verify().is_ok());
    }

    #[test]
    fn a_proposal_never_claims_production_influence() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        assert!(!proposal.applies_to_production);
        assert!(!proposal.production_weights_changed);
        assert!(!proposal.live_influence);
        assert_eq!(proposal.notice, ISOLATION_NOTICE);
    }

    #[test]
    fn generating_does_not_change_the_production_weights() {
        let before = RankingWeights::production();
        let _ = generate(&ready_evidence(), 1);
        assert_eq!(RankingWeights::production(), before);
    }

    #[test]
    fn approving_and_rejecting_never_change_the_production_weights() {
        let before = RankingWeights::production();
        let mut approved = proposed_of(generate(&ready_evidence(), 1));
        let digest = approved.evidence.digest.clone();
        transition(
            &mut approved,
            ProposalAction::Approve,
            2,
            None,
            None,
            Some(&digest),
        )
        .unwrap();
        let mut rejected = proposed_of(generate(&ready_evidence(), 1));
        transition(&mut rejected, ProposalAction::Reject, 3, None, None, None).unwrap();
        assert_eq!(RankingWeights::production(), before);
        assert!(!approved.production_weights_changed);
        assert!(approved.approved_at_ms.is_some());
    }

    #[test]
    fn a_record_maps_only_a_decided_selection_to_an_observation() {
        use crate::routing_feedback::{DecisionRecord, Identity, JobOutcome, Selection};

        let record = |outcome: JobOutcome| DecisionRecord {
            decision_id: "00000000-0000-0000-0000-000000000001".into(),
            schema_version: 1,
            decided_at_ms: 10,
            task_category: "text_to_image".into(),
            outcome: "recommended".into(),
            confidence: "high".into(),
            recommended: None,
            selected: Some(Identity {
                provider_id: "local.a1111".into(),
                model_id: Some("sdxl".into()),
            }),
            selection: Selection::Recommended,
            job_id: Some("job-1".into()),
            job_status: Some("completed".into()),
            job_outcome: outcome,
            output_evaluation: crate::routing_feedback::OutputEvaluation::Unreviewed,
            rating: None,
            feedback_note: None,
            updated_at_ms: 10,
            summary: crate::routing_feedback::DecisionSummary {
                candidates: vec![Identity {
                    provider_id: "local.a1111".into(),
                    model_id: Some("sdxl".into()),
                }],
                scored: vec![candidate("local.a1111", 4, 3, 3)],
                blocked_count: 0,
                reasons: Vec::new(),
                unknowns: Vec::new(),
                snapshot_age_ms: 1,
                snapshot_stale: false,
                snapshot_available: true,
                models_discovered: true,
            },
        };

        let success = evidence_from_record(&record(JobOutcome::Succeeded));
        assert_eq!(success.candidates.len(), 1);
        assert!(success.executed.as_ref().unwrap().succeeded);

        let cancelled = evidence_from_record(&record(JobOutcome::Cancelled));
        assert!(cancelled.executed.is_none());
        let running = evidence_from_record(&record(JobOutcome::Running));
        assert!(running.executed.is_none());
    }

    #[test]
    fn approval_requires_pending_state_and_matching_fingerprint() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let digest = proposal.evidence.digest.clone();
        let fingerprint = proposal.fingerprint.clone();
        assert!(
            transition(
                &mut proposal,
                ProposalAction::Approve,
                5,
                None,
                Some("mismatch"),
                Some(&digest)
            )
            .is_err()
        );
        assert_eq!(proposal.status, ProposalStatus::PendingApproval);
        assert!(
            transition(
                &mut proposal,
                ProposalAction::Approve,
                5,
                None,
                Some(&fingerprint),
                Some(&digest)
            )
            .is_ok()
        );
        assert_eq!(proposal.status, ProposalStatus::Approved);
        assert_eq!(proposal.approved_at_ms, Some(5));
        // Approving again is an invalid transition, never a second activation.
        assert!(transition(&mut proposal, ProposalAction::Approve, 6, None, None, None).is_err());
    }

    #[test]
    fn approval_is_refused_when_the_evidence_moved() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        assert!(
            transition(
                &mut proposal,
                ProposalAction::Approve,
                2,
                None,
                None,
                Some("other")
            )
            .is_err()
        );
        assert_eq!(proposal.status, ProposalStatus::PendingApproval);
    }

    #[test]
    fn approval_is_refused_for_a_tampered_proposal() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        proposal.proposed.availability = 3;
        assert!(proposal.verify().is_err());
        assert!(transition(&mut proposal, ProposalAction::Approve, 2, None, None, None).is_err());
    }

    #[test]
    fn approval_is_refused_when_the_gate_no_longer_passes() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        proposal.evidence.samples = 1;
        proposal.evidence.required = REQUIRED_EVALUABLE_DECISIONS;
        proposal.fingerprint = fingerprint(
            &proposal.baseline,
            &proposal.proposed,
            &proposal.evidence.digest,
            &proposal.evaluation,
        );
        proposal.proposal_id = proposal.fingerprint[..16].to_string();
        assert!(proposal.verify().is_err());
        assert!(transition(&mut proposal, ProposalAction::Approve, 2, None, None, None).is_err());
    }

    #[test]
    fn rejection_records_a_bounded_reason_and_ends_the_lifecycle() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        transition(
            &mut proposal,
            ProposalAction::Reject,
            7,
            Some("  not convinced  "),
            None,
            None,
        )
        .unwrap();
        assert_eq!(proposal.status, ProposalStatus::Rejected);
        assert_eq!(proposal.rejected_at_ms, Some(7));
        assert_eq!(proposal.rejection_reason.as_deref(), Some("not convinced"));
        assert!(transition(&mut proposal, ProposalAction::Approve, 8, None, None, None).is_err());
    }

    #[test]
    fn stale_is_a_pending_only_transition() {
        assert!(ProposalStatus::PendingApproval.can_transition_to(ProposalStatus::Stale));
        assert!(!ProposalStatus::Approved.can_transition_to(ProposalStatus::Stale));
        assert!(!ProposalStatus::Rejected.can_transition_to(ProposalStatus::Approved));
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        transition(
            &mut proposal,
            ProposalAction::MarkStale,
            1,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(proposal.status, ProposalStatus::Stale);
    }

    #[test]
    fn staleness_detects_a_changed_evidence_digest() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        assert!(!proposal.is_stale(&proposal.evidence.digest));
        assert!(proposal.is_stale("different"));
    }

    #[test]
    fn the_store_deduplicates_and_bounds_history() {
        let mut store = ProposalStore::empty();
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        upsert(&mut store, proposal.clone());
        upsert(&mut store, proposal.clone());
        assert_eq!(store.proposals.len(), 1);
        assert_eq!(store.proposals[0].fingerprint, proposal.fingerprint);
    }

    #[test]
    fn the_store_drops_invalid_records_on_load() {
        let mut store = ProposalStore::empty();
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        store.proposals.push(proposal.clone());
        proposal.live_influence = true;
        store.proposals.push(proposal);
        store.normalize();
        assert_eq!(store.proposals.len(), 1);
    }

    #[test]
    fn the_store_round_trips_and_tolerates_a_malformed_file() {
        let directory = std::env::temp_dir().join(format!("nexora-proposals-{}", digest("test")));
        let path = directory.join("weight_proposals.json");
        let _ = fs::remove_dir_all(&directory);
        let mut store = ProposalStore::empty();
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        upsert(&mut store, proposal.clone());
        save_store(&path, &mut store).unwrap();
        let loaded = load_store(&path);
        assert_eq!(loaded.proposals.len(), 1);
        assert_eq!(loaded.proposals[0].fingerprint, proposal.fingerprint);

        fs::write(&path, b"{not json").unwrap();
        assert_eq!(load_store(&path).proposals.len(), 0);
        let _ = fs::remove_dir_all(&directory);
    }
}
