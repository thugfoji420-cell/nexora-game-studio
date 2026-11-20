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

/// Phase 2A.24 — proposals now freeze their generation evidence boundary. A
/// schema 1 record is a Phase 2A.23 proposal: still readable, never approvable.
pub const WEIGHT_PROPOSAL_SCHEMA_VERSION: u32 = 2;
/// Stored proposals kept on disk. Older ones are dropped, newest kept.
pub const MAX_PROPOSALS: usize = 16;
/// The store is refused rather than truncated above this size.
pub const MAX_STORE_BYTES: u64 = 1_048_576;
/// A rejection reason is the only free text a user contributes.
pub const MAX_REASON_CHARS: usize = 280;
/// A candidate list longer than this is excluded rather than truncated. The
/// bound is shared with the evidence-health classifier, so the two can never
/// disagree about which snapshots are rankable.
pub const MAX_EVALUABLE_CANDIDATES: usize = crate::routing_feedback::MAX_EVIDENCE_CANDIDATES;

/// Evaluable decisions required before a proposal may be produced. It is the
/// existing `routing_feedback::USABLE_SAMPLE` value, so a weight proposal is held
/// to the same evidence bar as every other Smart Brain ratio instead of a new,
/// invented one.
pub const REQUIRED_EVALUABLE_DECISIONS: i64 = 20;

/// Phase 2A.24 — the version of the frozen proposal/validation contract. A
/// validation produced by a different version is stale, never silently reused.
pub const PROSPECTIVE_EVALUATOR_VERSION: u32 = 2;
/// The fingerprint contract itself is unchanged since Phase 2A.23, so a stored
/// proposal keeps the identity it was created with.
const FINGERPRINT_VERSION: u32 = 1;
/// Prospective decisions required before a validation may be evaluated. It is
/// deliberately the same 20 the generation gate uses: an engineering threshold
/// for "enough evidence to look at", not a statistical claim and not a second,
/// invented bar.
pub const REQUIRED_VALIDATION_DECISIONS: i64 = REQUIRED_EVALUABLE_DECISIONS;
/// Frozen generation identities kept with a proposal. The evidence read is
/// capped at 200 decisions, so this can hold every generation identity.
pub const MAX_FROZEN_DECISIONS: usize = 200;
/// Distinct task categories a proposal is scoped to.
pub const MAX_SCOPE_ENTRIES: usize = 8;
pub const VALIDATION_NOTICE: &str =
    "Validation uses new evidence collected after the proposal was frozen.";
pub const APPROVAL_NOTICE: &str = "Approval records a review decision only. Prospective validation uses new routing decisions recorded after the proposal was frozen, and no approval changes a production weight.";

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
// Prospective validation (Phase 2A.24)
// ---------------------------------------------------------------------------

/// The newest decision timestamp inside the generation set. Every prospective
/// decision must be strictly newer than this, so "after the proposal was
/// frozen" is a property of the data, not of a label.
///
/// It fails closed: if any decision that a proposal would be evaluated on has no
/// usable timestamp, the boundary cannot be established and no proposal is made.
pub fn generation_cutoff(decisions: &[EvidenceDecision]) -> Result<i64, String> {
    if decisions.is_empty() {
        return Err("the generation evidence is empty".into());
    }
    let mut cutoff = 0i64;
    for decision in decisions {
        if decision.decided_at_ms <= 0 {
            return Err(format!(
                "decision {} carries no usable timestamp",
                decision.decision_id
            ));
        }
        cutoff = cutoff.max(decision.decided_at_ms);
    }
    Ok(cutoff)
}

fn frozen_ids(decisions: &[EvidenceDecision]) -> Vec<String> {
    let mut ids: Vec<String> = decisions
        .iter()
        .map(|decision| decision.decision_id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids.truncate(MAX_FROZEN_DECISIONS);
    ids
}

fn scope_of(decisions: &[EvidenceDecision]) -> Vec<String> {
    let mut scope: Vec<String> = decisions
        .iter()
        .map(|decision| decision.task_category.clone())
        .collect();
    scope.sort();
    scope.dedup();
    scope.truncate(MAX_SCOPE_ENTRIES);
    scope
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    /// Nothing strictly newer than the frozen boundary exists yet.
    NoEvidence,
    /// Some prospective decisions exist but fewer than the threshold is usable.
    InsufficientEvidence,
    /// Prospective decisions exist but every one of them was rejected.
    InvalidEvidence,
    /// Enough evidence, but it does not distinguish the two weight sets.
    Inconclusive,
    /// The proposal ranked the recorded successful candidate first more often,
    /// without recording more failures of the candidate that ran.
    Passed,
    /// The proposal did worse on the same prospective decisions.
    Failed,
    /// New prospective evidence arrived after this result was recorded.
    Stale,
}

impl ValidationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ValidationStatus::NoEvidence => "no_validation_evidence",
            ValidationStatus::InsufficientEvidence => "insufficient_validation_evidence",
            ValidationStatus::InvalidEvidence => "invalid_validation_evidence",
            ValidationStatus::Inconclusive => "validation_inconclusive",
            ValidationStatus::Passed => "validation_passed",
            ValidationStatus::Failed => "validation_failed",
            ValidationStatus::Stale => "validation_stale",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ValidationStatus::NoEvidence => "No prospective validation evidence",
            ValidationStatus::InsufficientEvidence => "Insufficient prospective evidence",
            ValidationStatus::InvalidEvidence => "Prospective evidence rejected",
            ValidationStatus::Inconclusive => "Validation inconclusive",
            ValidationStatus::Passed => "Validation passed",
            ValidationStatus::Failed => "Validation failed",
            ValidationStatus::Stale => "Validation stale",
        }
    }
}

/// Every recorded decision lands in exactly one bucket, so the counts reconcile.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationScan {
    pub cutoff_ms: i64,
    pub decisions_scanned: i64,
    /// Recorded at or before the frozen boundary: never prospective.
    pub at_or_before_cutoff: i64,
    /// Already used to generate this proposal: never reused for validation.
    pub generation_overlap: i64,
    /// No usable timestamp, so the chronology cannot be trusted.
    pub invalid_timestamp: i64,
    /// A task category outside the proposal's frozen scope.
    pub out_of_scope: i64,
    /// The same decision id appears more than once.
    pub duplicate_decision: i64,
    pub without_scores: i64,
    pub single_candidate: i64,
    pub oversized: i64,
    pub duplicate_identity: i64,
    pub without_execution: i64,
    pub unattributable: i64,
    pub eligible: i64,
    pub with_success: i64,
    pub with_failure: i64,
    pub digest: String,
}

impl ValidationScan {
    pub fn reconciles(&self) -> bool {
        self.decisions_scanned
            == self.at_or_before_cutoff
                + self.generation_overlap
                + self.invalid_timestamp
                + self.out_of_scope
                + self.duplicate_decision
                + self.without_scores
                + self.single_candidate
                + self.oversized
                + self.duplicate_identity
                + self.without_execution
                + self.unattributable
                + self.eligible
    }

    /// Decisions recorded after the boundary at all, whatever their quality.
    pub fn after_cutoff(&self) -> i64 {
        self.decisions_scanned
            - self.invalid_timestamp
            - self.generation_overlap
            - self.at_or_before_cutoff
    }

    /// Decisions recorded after the boundary that the gate refused.
    pub fn rejected(&self) -> i64 {
        self.after_cutoff() - self.eligible
    }
}

/// A stable digest of exactly the prospective evidence a result was computed
/// from, bound to the proposal it belongs to and to the evaluator that made it.
fn validation_digest(
    proposal_fingerprint: &str,
    cutoff_ms: i64,
    decisions: &[EvidenceDecision],
) -> String {
    digest(&format!(
        "prospective|{PROSPECTIVE_EVALUATOR_VERSION}|{proposal_fingerprint}|{cutoff_ms}|{}",
        evidence_digest(decisions)
    ))
}

/// Classify the decisions that arrived after the frozen boundary and return the
/// ones that qualify. A decision used to generate the proposal can never be
/// prospective evidence for it, and neither can a pre-cutoff or undated record.
pub fn scan_prospective(
    proposal: &WeightProposal,
    decisions: &[EvidenceDecision],
) -> (ValidationScan, Vec<EvidenceDecision>) {
    let mut occurrences: std::collections::BTreeMap<&str, usize> = Default::default();
    for decision in decisions {
        *occurrences
            .entry(decision.decision_id.as_str())
            .or_insert(0) += 1;
    }
    let mut scan = ValidationScan {
        cutoff_ms: proposal.generation_cutoff_ms,
        decisions_scanned: decisions.len() as i64,
        ..ValidationScan::default()
    };
    let mut eligible = Vec::new();
    for decision in decisions {
        if decision.decided_at_ms <= 0 {
            scan.invalid_timestamp += 1;
        } else if proposal
            .generation_decisions
            .iter()
            .any(|id| id == &decision.decision_id)
        {
            scan.generation_overlap += 1;
        } else if decision.decided_at_ms <= proposal.generation_cutoff_ms {
            scan.at_or_before_cutoff += 1;
        } else if occurrences
            .get(decision.decision_id.as_str())
            .copied()
            .unwrap_or(0)
            > 1
        {
            scan.duplicate_decision += 1;
        } else if !proposal
            .scope
            .iter()
            .any(|category| category == &decision.task_category)
        {
            scan.out_of_scope += 1;
        } else if decision.candidates.is_empty() {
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
            scan.eligible += 1;
            match decision
                .executed
                .as_ref()
                .map(|executed| executed.succeeded)
            {
                Some(true) => scan.with_success += 1,
                Some(false) => scan.with_failure += 1,
                None => {}
            }
            eligible.push(decision.clone());
        }
    }
    scan.digest = validation_digest(
        &proposal.fingerprint,
        proposal.generation_cutoff_ms,
        &eligible,
    );
    (scan, eligible)
}

/// The recorded prospective evaluation of a frozen proposal. Every input it
/// depends on is bound here, so a modified proposal or a different baseline can
/// never reuse it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProspectiveValidation {
    pub schema_version: u32,
    pub status: ValidationStatus,
    pub evaluated_at_ms: i64,
    pub evaluator_version: u32,
    pub proposal_fingerprint: String,
    pub generation_digest: String,
    pub validation_digest: String,
    pub cutoff_ms: i64,
    pub baseline_digest: String,
    pub proposed_digest: String,
    pub samples: i64,
    pub required: i64,
    pub baseline: SideMetrics,
    pub proposed: SideMetrics,
    pub top1_changed: i64,
    pub identical_orders: i64,
    pub agreement_with_recorded_percent: Option<i64>,
    pub top1_succeeded_delta: i64,
    pub top1_failed_delta: i64,
    pub scan: ValidationScan,
    pub reasons: Vec<String>,
    pub metric_notes: Vec<String>,
    pub unavailable_metrics: Vec<String>,
}

impl ProspectiveValidation {
    /// True only when this result belongs to exactly this proposal.
    pub fn bound(&self, proposal: &WeightProposal) -> Result<(), ProposalError> {
        if self.schema_version != 1 {
            return Err(ProposalError::Invalid(format!(
                "validation schema {} is not 1",
                self.schema_version
            )));
        }
        if self.evaluator_version != PROSPECTIVE_EVALUATOR_VERSION {
            return Err(ProposalError::Conflict(
                "the validation was produced by a different evaluator version".into(),
            ));
        }
        if self.proposal_fingerprint != proposal.fingerprint {
            return Err(ProposalError::Conflict(
                "the validation belongs to a different proposal".into(),
            ));
        }
        if self.generation_digest != proposal.evidence.digest {
            return Err(ProposalError::Conflict(
                "the validation is bound to different generation evidence".into(),
            ));
        }
        if self.cutoff_ms != proposal.generation_cutoff_ms {
            return Err(ProposalError::Conflict(
                "the validation is bound to a different evidence cutoff".into(),
            ));
        }
        if self.baseline_digest != proposal.baseline.digest()
            || self.proposed_digest != proposal.proposed.digest()
        {
            return Err(ProposalError::Conflict(
                "the validation is bound to different weights".into(),
            ));
        }
        Ok(())
    }
}

/// The approval view of one proposal, computed from stored state only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalValidationView {
    pub proposal_id: String,
    /// `None` means validation has never been run for this proposal.
    pub validation_status: Option<ValidationStatus>,
    pub approval_eligible: bool,
    pub blocked_reason: Option<String>,
}

/// Whether this proposal may be approved right now, and if not, exactly why.
/// Approval is a review decision: nothing here applies a weight.
pub fn approval_eligibility(proposal: &WeightProposal) -> Result<(), ProposalError> {
    proposal.verify()?;
    if proposal.status != ProposalStatus::PendingApproval {
        return Err(ProposalError::Conflict(format!(
            "a {} proposal is not awaiting approval",
            proposal.status.as_str()
        )));
    }
    let Some(validation) = proposal.validation.as_ref() else {
        return Err(ProposalError::Conflict(
            "prospective validation has not been run for this proposal".into(),
        ));
    };
    validation.bound(proposal)?;
    match validation.status {
        ValidationStatus::Passed => Ok(()),
        ValidationStatus::Failed => Err(ProposalError::Conflict(
            "prospective validation failed: on the new evidence the proposal did not rank the recorded successful candidate first more often than the production weights".into(),
        )),
        ValidationStatus::Inconclusive => Err(ProposalError::Conflict(
            "prospective validation is inconclusive: the new evidence does not distinguish the two weight sets".into(),
        )),
        ValidationStatus::InsufficientEvidence => Err(ProposalError::Conflict(format!(
            "insufficient prospective validation evidence: {} of {} decisions are usable",
            validation.samples, validation.required
        ))),
        ValidationStatus::InvalidEvidence => Err(ProposalError::Conflict(
            "prospective validation evidence was rejected: no decision recorded after the boundary qualifies".into(),
        )),
        ValidationStatus::NoEvidence => Err(ProposalError::Conflict(
            "no prospective validation evidence is available yet".into(),
        )),
        ValidationStatus::Stale => Err(ProposalError::Conflict(
            "the validation result is stale; run it again on the current evidence".into(),
        )),
    }
}

pub fn validation_view(proposal: &WeightProposal) -> ProposalValidationView {
    ProposalValidationView {
        proposal_id: proposal.proposal_id.clone(),
        validation_status: proposal.validation.as_ref().map(|value| value.status),
        approval_eligible: approval_eligibility(proposal).is_ok(),
        blocked_reason: approval_eligibility(proposal)
            .err()
            .map(|error| error.to_string()),
    }
}

/// Evaluate a frozen proposal against genuinely newer evidence. The baseline and
/// the proposed weights are scored on exactly the same decisions and candidate
/// sets; the result is stored on the proposal and returned.
pub fn validate(
    proposal: &mut WeightProposal,
    decisions: &[EvidenceDecision],
    now_ms: i64,
) -> Result<ProspectiveValidation, ProposalError> {
    proposal.verify()?;
    if proposal.status != ProposalStatus::PendingApproval {
        return Err(ProposalError::Conflict(format!(
            "a {} proposal cannot be validated",
            proposal.status.as_str()
        )));
    }
    let (scan, eligible) = scan_prospective(proposal, decisions);
    let evaluation = if scan.eligible >= REQUIRED_VALIDATION_DECISIONS {
        evaluate(&eligible, &proposal.baseline, &proposal.proposed)
    } else {
        evaluate(&[], &proposal.baseline, &proposal.proposed)
    };

    let mut reasons = Vec::new();
    if scan.at_or_before_cutoff > 0 {
        reasons.push(format!(
            "{} decision{} were recorded at or before the frozen boundary",
            scan.at_or_before_cutoff,
            if scan.at_or_before_cutoff == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if scan.generation_overlap > 0 {
        reasons.push(format!(
            "{} decision{} already belong to the generation evidence and were not reused",
            scan.generation_overlap,
            if scan.generation_overlap == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if scan.invalid_timestamp > 0 {
        reasons.push(format!(
            "{} decision{} carry no usable timestamp and cannot be placed after the boundary",
            scan.invalid_timestamp,
            if scan.invalid_timestamp == 1 { "" } else { "s" }
        ));
    }
    if scan.out_of_scope > 0 {
        reasons.push(format!(
            "{} decision{} are outside this proposal's frozen task scope",
            scan.out_of_scope,
            if scan.out_of_scope == 1 { "" } else { "s" }
        ));
    }
    if scan.duplicate_decision > 0 {
        reasons.push(format!(
            "{} decision id{} appear more than once and were excluded",
            scan.duplicate_decision,
            if scan.duplicate_decision == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if scan.without_scores > 0 {
        reasons.push(format!(
            "{} decision{} carry no stored score components",
            scan.without_scores,
            if scan.without_scores == 1 { "" } else { "s" }
        ));
    }
    if scan.without_execution > 0 {
        reasons.push(format!(
            "{} decision{} never ran a candidate",
            scan.without_execution,
            if scan.without_execution == 1 { "" } else { "s" }
        ));
    }
    if scan.single_candidate > 0 {
        reasons.push(format!(
            "{} decision{} offered a single candidate",
            scan.single_candidate,
            if scan.single_candidate == 1 { "" } else { "s" }
        ));
    }
    if scan.unattributable > 0 {
        reasons.push(format!(
            "{} decision{} ran an identity that was not among the offered candidates",
            scan.unattributable,
            if scan.unattributable == 1 { "" } else { "s" }
        ));
    }

    let status = if scan.after_cutoff() == 0 {
        reasons.insert(
            0,
            "no routing decision has been recorded after this proposal's frozen boundary".into(),
        );
        ValidationStatus::NoEvidence
    } else if scan.eligible == 0 {
        reasons.insert(
            0,
            "every decision recorded after the frozen boundary was rejected".into(),
        );
        ValidationStatus::InvalidEvidence
    } else if scan.eligible < REQUIRED_VALIDATION_DECISIONS {
        reasons.insert(
            0,
            format!(
                "{} of {REQUIRED_VALIDATION_DECISIONS} prospective validation decisions are usable",
                scan.eligible
            ),
        );
        ValidationStatus::InsufficientEvidence
    } else if evaluation.top1_changed == 0 {
        reasons.insert(
            0,
            "the two weight sets rank every prospective decision identically, so this evidence cannot distinguish them".into(),
        );
        ValidationStatus::Inconclusive
    } else if evaluation.proposed.top1_succeeded > evaluation.baseline.top1_succeeded
        && evaluation.proposed.top1_failed <= evaluation.baseline.top1_failed
    {
        reasons.insert(
            0,
            format!(
                "on new evidence the proposal ranked the candidate that ran and succeeded first {} times against {} for the production weights",
                evaluation.proposed.top1_succeeded, evaluation.baseline.top1_succeeded
            ),
        );
        ValidationStatus::Passed
    } else if evaluation.proposed.top1_succeeded < evaluation.baseline.top1_succeeded
        || evaluation.proposed.top1_failed > evaluation.baseline.top1_failed
    {
        reasons.insert(
            0,
            format!(
                "on new evidence the proposal ranked the candidate that ran and succeeded first {} times against {} for the production weights, with {} against {} recorded failures",
                evaluation.proposed.top1_succeeded,
                evaluation.baseline.top1_succeeded,
                evaluation.proposed.top1_failed,
                evaluation.baseline.top1_failed
            ),
        );
        ValidationStatus::Failed
    } else {
        reasons.insert(
            0,
            "the prospective evidence produces no difference in the recorded outcome counts".into(),
        );
        ValidationStatus::Inconclusive
    };

    let validation = ProspectiveValidation {
        schema_version: 1,
        status,
        evaluated_at_ms: now_ms,
        evaluator_version: PROSPECTIVE_EVALUATOR_VERSION,
        proposal_fingerprint: proposal.fingerprint.clone(),
        generation_digest: proposal.evidence.digest.clone(),
        validation_digest: scan.digest.clone(),
        cutoff_ms: proposal.generation_cutoff_ms,
        baseline_digest: proposal.baseline.digest(),
        proposed_digest: proposal.proposed.digest(),
        samples: evaluation.samples,
        required: REQUIRED_VALIDATION_DECISIONS,
        baseline: evaluation.baseline,
        proposed: evaluation.proposed,
        top1_changed: evaluation.top1_changed,
        identical_orders: evaluation.identical_orders,
        agreement_with_recorded_percent: evaluation.agreement_with_recorded_percent,
        top1_succeeded_delta: evaluation.top1_succeeded_delta,
        top1_failed_delta: evaluation.top1_failed_delta,
        scan,
        reasons,
        metric_notes: vec![
            VALIDATION_NOTICE.into(),
            "The baseline and the proposal are scored on exactly the same prospective decisions and the same candidate sets; no candidate is re-filtered for either side.".into(),
            "Only the candidate that actually ran has a known outcome. A candidate that never ran is counted as unknown, never as a success or a failure.".into(),
            "Ranking agreement is not proof that a candidate was the best available option.".into(),
        ],
        unavailable_metrics: vec![
            "Quality, latency and cost are not compared: no per-candidate quality, latency or cost measurement is recorded, and none is invented.".into(),
            "Statistical significance is not computed: these are descriptive counts over a small observational sample.".into(),
        ],
    };
    proposal.validation = Some(validation.clone());
    Ok(validation)
}

/// Mark a recorded result stale when the prospective evidence it digested is no
/// longer the prospective evidence on disk. Returns whether anything changed.
pub fn refresh_validation(proposal: &mut WeightProposal, decisions: &[EvidenceDecision]) -> bool {
    if proposal.status != ProposalStatus::PendingApproval {
        return false;
    }
    let Some(recorded) = proposal
        .validation
        .as_ref()
        .map(|validation| (validation.status, validation.validation_digest.clone()))
    else {
        return false;
    };
    if recorded.0 == ValidationStatus::Stale {
        return false;
    }
    let (scan, _) = scan_prospective(proposal, decisions);
    if scan.digest == recorded.1 {
        return false;
    }
    if let Some(validation) = proposal.validation.as_mut() {
        validation.status = ValidationStatus::Stale;
    }
    true
}

/// A frozen proposal goes stale when its baseline is no longer the production
/// vector, or when the generation records it froze are still readable but no
/// longer hash to the digest it stored. New decisions arriving after the
/// boundary are not staleness: that is exactly the evidence validation needs.
pub fn is_stale_against(proposal: &WeightProposal, decisions: &[EvidenceDecision]) -> bool {
    if proposal.baseline != RankingWeights::production() {
        return true;
    }
    if proposal.generation_decisions.is_empty() {
        return false;
    }
    let frozen: Vec<EvidenceDecision> = decisions
        .iter()
        .filter(|decision| {
            proposal
                .generation_decisions
                .iter()
                .any(|id| id == &decision.decision_id)
        })
        .cloned()
        .collect();
    if frozen.len() != proposal.generation_decisions.len() {
        // Part of the generation window has aged out of the bounded read. That is
        // not a contradiction, and it is not treated as one.
        return false;
    }
    evidence_digest(&frozen) != proposal.evidence.digest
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
    /// The newest decision timestamp used to generate the proposal. Prospective
    /// validation evidence must be strictly newer than this.
    #[serde(default)]
    pub generation_cutoff_ms: i64,
    /// The exact decision identities the proposal was generated from, frozen.
    #[serde(default)]
    pub generation_decisions: Vec<String>,
    /// The distinct task categories the generation evidence covered.
    #[serde(default)]
    pub scope: Vec<String>,
    /// The version of the proposal/validation contract this was frozen under.
    #[serde(default)]
    pub evaluator_version: u32,
    /// The prospective validation result, once one has been run.
    #[serde(default)]
    pub validation: Option<ProspectiveValidation>,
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
        "proposal|{FINGERPRINT_VERSION}|{}|{}|{}|{}|{}|{}|{}",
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
    /// True for a proposal frozen before prospective validation existed. It stays
    /// readable and is never approvable.
    pub fn is_legacy(&self) -> bool {
        self.schema_version != WEIGHT_PROPOSAL_SCHEMA_VERSION
            || self.evaluator_version != PROSPECTIVE_EVALUATOR_VERSION
    }

    /// Revalidate everything an approval depends on: the frozen boundary, the
    /// evidence identities and any stored validation binding.
    pub fn verify(&self) -> Result<(), ProposalError> {
        self.verify_structure()?;
        if self.schema_version != WEIGHT_PROPOSAL_SCHEMA_VERSION {
            return Err(ProposalError::Invalid(format!(
                "proposal schema {} predates prospective validation; generate a proposal from the current evidence",
                self.schema_version
            )));
        }
        if self.evaluator_version != PROSPECTIVE_EVALUATOR_VERSION {
            return Err(ProposalError::Invalid(
                "the proposal was frozen by a different proposal evaluator version".into(),
            ));
        }
        if self.generation_cutoff_ms <= 0 {
            return Err(ProposalError::Invalid(
                "the proposal has no frozen evidence cutoff".into(),
            ));
        }
        if self.generation_decisions.is_empty() || self.scope.is_empty() {
            return Err(ProposalError::Invalid(
                "the proposal does not carry its frozen generation evidence".into(),
            ));
        }
        if self.generation_decisions.len() > MAX_FROZEN_DECISIONS {
            return Err(ProposalError::Invalid(
                "the frozen generation evidence exceeds its bound".into(),
            ));
        }
        if let Some(validation) = self.validation.as_ref() {
            validation.bound(self)?;
        }
        Ok(())
    }

    /// The part of verification that does not depend on the phase contract. A
    /// legacy record passes this, so it is retained rather than silently lost.
    fn verify_structure(&self) -> Result<(), ProposalError> {
        if !matches!(self.schema_version, 1 | 2) {
            return Err(ProposalError::Invalid(format!(
                "proposal schema {} is not readable",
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

    /// Only the baseline is compared here. Comparing the whole live evidence
    /// digest would mark a proposal stale the moment the prospective evidence it
    /// needs is recorded; `is_stale_against` checks the frozen generation set.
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

    // The boundary must be freezable before a proposal exists: without it no
    // later decision can be shown to be genuinely newer than the evidence.
    let cutoff_ms = match generation_cutoff(&usable) {
        Ok(value) => value,
        Err(detail) => {
            return GenerationOutcome::NotProposed {
                status: EvidenceStatus::Ready,
                gate,
                reasons: vec![format!(
                    "no proposal was produced: the prospective evidence boundary cannot be frozen ({detail})"
                )],
            };
        }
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
            method: "Bounded grid search over the three evidence weights, scored by recomputing the router's own linear total per candidate from the stored score components, then comparing which candidate each weight set ranks first against the candidate that actually ran. The generation boundary is frozen so a later validation can use only strictly newer decisions.".into(),
            gate_rationale: gate.rationale.clone(),
        },
        generation_cutoff_ms: cutoff_ms,
        generation_decisions: frozen_ids(&usable),
        scope: scope_of(&usable),
        evaluator_version: PROSPECTIVE_EVALUATOR_VERSION,
        validation: None,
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
            "The generation evaluation above is fit on the records it is measured on. It is not independent, and it is not an approval basis: approval requires prospective validation on strictly newer decisions.".into(),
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
    if action == ProposalAction::Approve {
        // Approval is held to the strongest bar: a valid frozen proposal and a
        // prospective validation that passed on evidence recorded after the
        // boundary. A generation-only evaluation is never enough.
        approval_eligibility(proposal)?;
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
    /// dropped. A malformed validation record is isolated: the proposal and its
    /// frozen generation evidence survive, the unusable result does not. A legacy
    /// proposal is retained but retired, because it can never be validated.
    pub fn normalize(&mut self) {
        self.schema_version = WEIGHT_PROPOSAL_SCHEMA_VERSION;
        let mut seen = std::collections::BTreeSet::new();
        self.proposals.retain_mut(|proposal| {
            if proposal.verify().is_err() && proposal.verify_structure().is_ok() {
                proposal.validation = None;
            }
            if proposal.status == ProposalStatus::PendingApproval && proposal.verify().is_err() {
                proposal.status = ProposalStatus::Stale;
            }
            proposal.verify_structure().is_ok() && seen.insert(proposal.fingerprint.clone())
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
    /// Prospective decisions required before a validation may be evaluated.
    pub validation_minimum: i64,
    /// The prospective scan for the newest proposal awaiting a decision, so the
    /// UI can show the empty state without running a validation.
    pub validation: Option<ValidationScan>,
    /// Per-proposal approval eligibility, computed from stored state only.
    pub validation_states: Vec<ProposalValidationView>,
    pub validation_notice: String,
    pub approval_notice: String,
    pub notice: String,
}

pub fn report(
    scan: Option<&EvidenceScan>,
    store: &ProposalStore,
    decisions: Option<&[EvidenceDecision]>,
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
        validation_minimum: REQUIRED_VALIDATION_DECISIONS,
        validation: decisions.and_then(|records| {
            store
                .proposals
                .iter()
                .find(|proposal| proposal.status == ProposalStatus::PendingApproval)
                .map(|proposal| scan_prospective(proposal, records).0)
        }),
        validation_states: store.proposals.iter().map(validation_view).collect(),
        validation_notice: VALIDATION_NOTICE.to_string(),
        approval_notice: APPROVAL_NOTICE.to_string(),
        notice: ISOLATION_NOTICE.to_string(),
    }
}

/// Move every pending proposal whose frozen generation evidence no longer
/// matches to `Stale`, and mark a recorded validation stale when new prospective
/// evidence arrived after it was computed. Returns whether anything changed, so
/// the caller only rewrites when it must.
pub fn mark_stale_proposals(store: &mut ProposalStore, decisions: &[EvidenceDecision]) -> bool {
    let mut changed = false;
    for proposal in store.proposals.iter_mut() {
        if proposal.status == ProposalStatus::PendingApproval
            && is_stale_against(proposal, decisions)
        {
            proposal.status = ProposalStatus::Stale;
            changed = true;
            continue;
        }
        if refresh_validation(proposal, decisions) {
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
            decided_at_ms: 1_000 + index as i64,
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

    /// Independent prospective evidence: strictly newer than the generation
    /// boundary of `ready_evidence()`, which ends at 1_019.
    fn prospective_evidence() -> Vec<EvidenceDecision> {
        (0..REQUIRED_VALIDATION_DECISIONS as usize)
            .map(|index| flipped_decision(2_000 + index))
            .collect()
    }

    fn validated_proposal() -> WeightProposal {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        validate(&mut proposal, &prospective_evidence(), 5).unwrap();
        proposal
    }

    /// A structurally valid proposal with a different weight vector, used to test
    /// store capacity without inventing evidence.
    fn variant(index: usize) -> WeightProposal {
        let base = proposed_of(generate(&ready_evidence(), 1));
        let combos: Vec<RankingWeights> = (3..=6u8)
            .flat_map(|compatibility| {
                (1..=4u8).flat_map(move |availability| {
                    (1..=2u8).map(move |admission| RankingWeights {
                        compatibility,
                        availability,
                        admission,
                        preference: 1,
                    })
                })
            })
            .filter(|weights| {
                weights.validate().is_ok() && *weights != RankingWeights::production()
            })
            .collect();
        let mut proposal = base.clone();
        proposal.proposed = combos[index % combos.len()];
        proposal.changes = changes(&proposal.baseline, &proposal.proposed);
        proposal.fingerprint = fingerprint(
            &proposal.baseline,
            &proposal.proposed,
            &proposal.evidence.digest,
            &proposal.evaluation,
        );
        proposal.proposal_id = proposal.fingerprint[..16].to_string();
        proposal.created_at_ms = index as i64;
        proposal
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
        let mut approved = validated_proposal();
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
        let mut proposal = validated_proposal();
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
        let mut proposal = validated_proposal();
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

    // -----------------------------------------------------------------------
    // Phase 2A.24 — temporal separation
    // -----------------------------------------------------------------------

    #[test]
    fn a_proposal_freezes_its_generation_boundary() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        assert_eq!(proposal.generation_cutoff_ms, 1_019);
        assert_eq!(proposal.generation_decisions.len(), 20);
        assert_eq!(proposal.scope, vec!["text_to_image".to_string()]);
        assert_eq!(proposal.evaluator_version, PROSPECTIVE_EVALUATOR_VERSION);
        assert!(proposal.validation.is_none());
        assert!(proposal.verify().is_ok());
    }

    #[test]
    fn generation_fails_closed_without_a_usable_boundary() {
        let mut evidence = ready_evidence();
        evidence[3].decided_at_ms = 0;
        match generate(&evidence, 1) {
            GenerationOutcome::NotProposed { reasons, .. } => {
                assert!(reasons[0].contains("boundary"));
            }
            GenerationOutcome::Proposed(_) => panic!("an unbounded proposal must not exist"),
        }
    }

    #[test]
    fn decisions_at_or_before_the_boundary_are_not_prospective() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let records: Vec<_> = (0..REQUIRED_VALIDATION_DECISIONS as usize)
            .map(|index| {
                let mut decision = flipped_decision(5_000 + index);
                decision.decided_at_ms = 1_000;
                decision
            })
            .collect();
        let (scan, eligible) = scan_prospective(&proposal, &records);
        assert!(eligible.is_empty());
        assert_eq!(scan.at_or_before_cutoff, records.len() as i64);
        assert_eq!(scan.after_cutoff(), 0);
        assert!(scan.reconciles());
        let mut proposal = proposal;
        let result = validate(&mut proposal, &records, 2).unwrap();
        assert_eq!(result.status, ValidationStatus::NoEvidence);
        assert_eq!(result.samples, 0);
    }

    #[test]
    fn generation_identities_are_never_reused_for_validation() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut reused = ready_evidence()[0].clone();
        reused.decided_at_ms = 9_999;
        let (scan, eligible) = scan_prospective(&proposal, &[reused]);
        assert_eq!(scan.generation_overlap, 1);
        assert!(eligible.is_empty());
        assert!(scan.reconciles());
    }

    #[test]
    fn a_duplicate_decision_id_cannot_inflate_the_sample() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut records = prospective_evidence();
        records.extend(prospective_evidence());
        let (scan, eligible) = scan_prospective(&proposal, &records);
        assert_eq!(scan.duplicate_decision, 40);
        assert!(eligible.is_empty());
        assert!(scan.reconciles());
    }

    #[test]
    fn an_undated_decision_never_qualifies_as_prospective() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut records = prospective_evidence();
        records[0].decided_at_ms = 0;
        let (scan, eligible) = scan_prospective(&proposal, &records);
        assert_eq!(scan.invalid_timestamp, 1);
        assert_eq!(eligible.len(), records.len() - 1);
        assert!(scan.reconciles());
    }

    #[test]
    fn a_decision_at_the_exact_boundary_is_not_prospective() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut records = prospective_evidence();
        records[0].decided_at_ms = proposal.generation_cutoff_ms;
        let (scan, eligible) = scan_prospective(&proposal, &records);
        assert_eq!(scan.at_or_before_cutoff, 1);
        assert_eq!(eligible.len(), records.len() - 1);
    }

    #[test]
    fn prospective_evidence_outside_the_frozen_task_scope_is_excluded() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut records = prospective_evidence();
        records[0].task_category = "video_generation".into();
        let (scan, eligible) = scan_prospective(&proposal, &records);
        assert_eq!(scan.out_of_scope, 1);
        assert_eq!(eligible.len(), records.len() - 1);
        assert!(scan.reconciles());
    }

    // -----------------------------------------------------------------------
    // Phase 2A.24 — evidence integrity
    // -----------------------------------------------------------------------

    #[test]
    fn no_prospective_evidence_is_an_honest_empty_state() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let result = validate(&mut proposal, &[], 2).unwrap();
        assert_eq!(result.status, ValidationStatus::NoEvidence);
        assert_eq!(result.samples, 0);
        assert_eq!(result.required, REQUIRED_VALIDATION_DECISIONS);
        assert!(result.reasons[0].contains("after this proposal's frozen boundary"));
        assert!(approval_eligibility(&proposal).is_err());
    }

    #[test]
    fn insufficient_prospective_evidence_blocks_validation() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let records = prospective_evidence()[..5].to_vec();
        let result = validate(&mut proposal, &records, 2).unwrap();
        assert_eq!(result.status, ValidationStatus::InsufficientEvidence);
        assert_eq!(result.samples, 0);
        assert!(result.reasons[0].contains("5 of 20"));
        assert!(approval_eligibility(&proposal).is_err());
    }

    #[test]
    fn post_boundary_decisions_without_an_outcome_are_rejected() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let records: Vec<_> = prospective_evidence()
            .into_iter()
            .map(|mut decision| {
                decision.executed = None;
                decision
            })
            .collect();
        let result = validate(&mut proposal, &records, 2).unwrap();
        assert_eq!(result.status, ValidationStatus::InvalidEvidence);
        assert_eq!(result.scan.without_execution, 20);
        assert_eq!(result.scan.eligible, 0);
    }

    #[test]
    fn an_unattributable_execution_is_rejected_in_validation() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut records = prospective_evidence();
        records[0].executed = Some(Executed {
            provider_id: "cloud.elsewhere".into(),
            model_id: None,
            succeeded: true,
        });
        let (scan, _) = scan_prospective(&proposal, &records);
        assert_eq!(scan.unattributable, 1);
        let result = validate(&mut proposal, &records, 2).unwrap();
        assert_eq!(result.scan.eligible, 19);
        assert_eq!(result.status, ValidationStatus::InsufficientEvidence);
    }

    // -----------------------------------------------------------------------
    // Phase 2A.24 — evaluator
    // -----------------------------------------------------------------------

    #[test]
    fn validation_passes_only_on_independent_evidence_that_favours_the_proposal() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let result = validate(&mut proposal, &prospective_evidence(), 5).unwrap();
        assert_eq!(result.status, ValidationStatus::Passed);
        assert_eq!(result.samples, 20);
        assert_eq!(result.baseline.top1_succeeded, 0);
        assert_eq!(result.proposed.top1_succeeded, 20);
        assert!(result.proposed.top1_succeeded > result.baseline.top1_succeeded);
        assert_eq!(result.proposed.top1_failed, 0);
        assert_eq!(
            proposal.validation.as_ref().unwrap().status,
            ValidationStatus::Passed
        );
        assert!(approval_eligibility(&proposal).is_ok());
    }

    #[test]
    fn validation_is_deterministic_and_reproducible_from_its_inputs() {
        let mut first = proposed_of(generate(&ready_evidence(), 1));
        let mut second = first.clone();
        let one = validate(&mut first, &prospective_evidence(), 5).unwrap();
        let two = validate(&mut second, &prospective_evidence(), 5).unwrap();
        assert_eq!(one.validation_digest, two.validation_digest);
        assert_eq!(one.baseline, two.baseline);
        assert_eq!(one.proposed, two.proposed);
        assert_eq!(one.status, two.status);
        assert_eq!(one.scan.digest, two.scan.digest);
        assert_eq!(first.validation, second.validation);
    }

    #[test]
    fn validation_fails_when_new_evidence_favours_the_production_weights() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let records: Vec<_> = (0..REQUIRED_VALIDATION_DECISIONS as usize)
            .map(|index| {
                let mut decision = flipped_decision(6_000 + index);
                decision.candidates =
                    vec![candidate("p.basic", 4, 1, 3), candidate("p.gpu", 3, 3, 2)];
                decision.executed = Some(Executed {
                    provider_id: "p.basic".into(),
                    model_id: None,
                    succeeded: true,
                });
                decision
            })
            .collect();
        let result = validate(&mut proposal, &records, 5).unwrap();
        assert_eq!(result.baseline.top1_succeeded, 20);
        assert_ne!(result.status, ValidationStatus::Passed);
        assert!(matches!(
            result.status,
            ValidationStatus::Failed | ValidationStatus::Inconclusive
        ));
        assert!(approval_eligibility(&proposal).is_err());
    }

    #[test]
    fn identical_rankings_are_inconclusive_rather_than_a_pass() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let records: Vec<_> = (0..REQUIRED_VALIDATION_DECISIONS as usize)
            .map(|index| {
                let mut decision = flipped_decision(7_000 + index);
                decision.candidates =
                    vec![candidate("p.alpha", 3, 2, 2), candidate("p.beta", 3, 2, 2)];
                decision.executed = Some(Executed {
                    provider_id: "p.alpha".into(),
                    model_id: None,
                    succeeded: true,
                });
                decision
            })
            .collect();
        let result = validate(&mut proposal, &records, 5).unwrap();
        assert_eq!(result.top1_changed, 0);
        assert_eq!(result.status, ValidationStatus::Inconclusive);
        assert!(result.reasons[0].contains("cannot distinguish"));
    }

    #[test]
    fn a_candidate_that_never_ran_is_never_a_success() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let mut records = prospective_evidence();
        records[0].executed = Some(Executed {
            provider_id: "mock.image.basic".into(),
            model_id: None,
            succeeded: true,
        });
        let result = validate(&mut proposal, &records, 5).unwrap();
        assert_eq!(
            result.baseline.top1_succeeded
                + result.baseline.top1_failed
                + result.baseline.top1_never_ran,
            result.samples
        );
        assert_eq!(
            result.proposed.top1_succeeded
                + result.proposed.top1_failed
                + result.proposed.top1_never_ran,
            result.samples
        );
        assert!(result.proposed.top1_never_ran >= 0);
    }

    #[test]
    fn a_validation_never_claims_statistical_significance() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let result = validate(&mut proposal, &prospective_evidence(), 5).unwrap();
        assert!(
            result
                .unavailable_metrics
                .iter()
                .any(|line| line.contains("Statistical significance"))
        );
        assert!(
            result
                .metric_notes
                .iter()
                .any(|line| line == VALIDATION_NOTICE)
        );
    }

    // -----------------------------------------------------------------------
    // Phase 2A.24 — lifecycle and approval policy
    // -----------------------------------------------------------------------

    #[test]
    fn approval_is_blocked_without_prospective_validation() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let error = transition(&mut proposal, ProposalAction::Approve, 2, None, None, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("prospective validation has not been run"));
        assert_eq!(proposal.status, ProposalStatus::PendingApproval);
        assert!(proposal.approved_at_ms.is_none());
    }

    #[test]
    fn approval_is_blocked_when_validation_evidence_is_insufficient() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        validate(&mut proposal, &prospective_evidence()[..4], 5).unwrap();
        assert!(approval_eligibility(&proposal).is_err());
        assert!(transition(&mut proposal, ProposalAction::Approve, 6, None, None, None).is_err());
        assert_eq!(proposal.status, ProposalStatus::PendingApproval);
    }

    #[test]
    fn approval_is_blocked_after_a_failed_validation() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        let records: Vec<_> = (0..REQUIRED_VALIDATION_DECISIONS as usize)
            .map(|index| {
                let mut decision = flipped_decision(8_000 + index);
                decision.candidates =
                    vec![candidate("p.basic", 4, 1, 3), candidate("p.gpu", 3, 3, 2)];
                decision.executed = Some(Executed {
                    provider_id: "p.basic".into(),
                    model_id: None,
                    succeeded: true,
                });
                decision
            })
            .collect();
        let result = validate(&mut proposal, &records, 5).unwrap();
        if result.status == ValidationStatus::Passed {
            panic!("this fixture must not pass");
        }
        let error = approval_eligibility(&proposal).unwrap_err().to_string();
        assert!(
            error.contains("validation") || error.contains("prospective"),
            "unexpected reason: {error}"
        );
        assert!(transition(&mut proposal, ProposalAction::Approve, 6, None, None, None).is_err());
    }

    #[test]
    fn approval_is_allowed_only_after_a_passed_validation_and_only_once() {
        let mut proposal = validated_proposal();
        assert_eq!(
            proposal.validation.as_ref().unwrap().status,
            ValidationStatus::Passed
        );
        transition(&mut proposal, ProposalAction::Approve, 7, None, None, None).unwrap();
        assert_eq!(proposal.status, ProposalStatus::Approved);
        assert_eq!(proposal.approved_at_ms, Some(7));
        // A second approval is an invalid transition, never an activation.
        assert!(transition(&mut proposal, ProposalAction::Approve, 8, None, None, None).is_err());
        assert!(!proposal.applies_to_production);
        assert!(!proposal.production_weights_changed);
    }

    #[test]
    fn rejection_needs_no_validation_and_is_terminal() {
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        transition(
            &mut proposal,
            ProposalAction::Reject,
            3,
            Some("no"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(proposal.status, ProposalStatus::Rejected);
        assert!(approval_eligibility(&proposal).is_err());
        assert!(transition(&mut proposal, ProposalAction::Approve, 4, None, None, None).is_err());
    }

    #[test]
    fn a_validation_bound_to_another_proposal_is_refused() {
        let mut proposal = validated_proposal();
        proposal.validation.as_mut().unwrap().proposal_fingerprint = "other".into();
        assert!(proposal.verify().is_err());
        assert!(approval_eligibility(&proposal).is_err());
    }

    #[test]
    fn a_tampered_proposed_weight_invalidates_the_validation() {
        let mut proposal = validated_proposal();
        proposal.proposed.availability = 1;
        assert!(proposal.verify().is_err());
        assert!(transition(&mut proposal, ProposalAction::Approve, 9, None, None, None).is_err());
        assert_eq!(proposal.status, ProposalStatus::PendingApproval);
    }

    #[test]
    fn a_different_evaluator_version_invalidates_the_result() {
        let mut proposal = validated_proposal();
        proposal.validation.as_mut().unwrap().evaluator_version = 99;
        assert!(proposal.verify().is_err());
        let error = approval_eligibility(&proposal).unwrap_err().to_string();
        assert!(error.contains("evaluator version"));
    }

    #[test]
    fn new_prospective_evidence_makes_a_recorded_validation_stale() {
        let mut proposal = validated_proposal();
        assert!(!refresh_validation(&mut proposal, &prospective_evidence()));
        let mut more = prospective_evidence();
        more.push(flipped_decision(9_500));
        assert!(refresh_validation(&mut proposal, &more));
        assert_eq!(
            proposal.validation.as_ref().unwrap().status,
            ValidationStatus::Stale
        );
        assert!(approval_eligibility(&proposal).is_err());
        assert!(transition(&mut proposal, ProposalAction::Approve, 9, None, None, None).is_err());
    }

    #[test]
    fn a_legacy_proposal_is_retired_and_cannot_be_approved() {
        let mut store = ProposalStore::empty();
        let mut legacy = proposed_of(generate(&ready_evidence(), 1));
        legacy.schema_version = 1;
        legacy.evaluator_version = 0;
        legacy.generation_cutoff_ms = 0;
        legacy.generation_decisions.clear();
        legacy.scope.clear();
        store.proposals.push(legacy);
        store.normalize();
        assert_eq!(store.proposals.len(), 1);
        let proposal = &mut store.proposals[0];
        assert!(proposal.verify_structure().is_ok());
        assert!(proposal.verify().is_err());
        assert_eq!(proposal.status, ProposalStatus::Stale);
        assert!(transition(proposal, ProposalAction::Approve, 1, None, None, None).is_err());
    }

    // -----------------------------------------------------------------------
    // Phase 2A.24 — persistence
    // -----------------------------------------------------------------------

    fn temporary_store(name: &str) -> std::path::PathBuf {
        std::env::temp_dir()
            .join(format!("nexora-proposals-{}-{}", name, std::process::id()))
            .join("weight_proposals.json")
    }

    #[test]
    fn a_validation_round_trips_through_the_store() {
        let path = temporary_store("validation");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let proposal = validated_proposal();
        let mut store = ProposalStore::empty();
        upsert(&mut store, proposal.clone());
        save_store(&path, &mut store).unwrap();
        let loaded = load_store(&path);
        assert_eq!(loaded.proposals.len(), 1);
        let restored = &loaded.proposals[0];
        assert_eq!(restored.fingerprint, proposal.fingerprint);
        assert_eq!(
            restored.validation.as_ref().unwrap().status,
            ValidationStatus::Passed
        );
        assert_eq!(
            restored.validation.as_ref().unwrap().validation_digest,
            proposal.validation.as_ref().unwrap().validation_digest
        );
        assert_eq!(restored.generation_cutoff_ms, proposal.generation_cutoff_ms);
        assert!(approval_eligibility(restored).is_ok());
        // Reloading must not disturb the stored record.
        assert_eq!(loaded.proposals.len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_malformed_validation_record_is_isolated_and_the_proposal_survives() {
        let mut store = ProposalStore::empty();
        let mut proposal = validated_proposal();
        proposal.validation.as_mut().unwrap().proposal_fingerprint = "tampered".into();
        store.proposals.push(proposal.clone());
        store.normalize();
        assert_eq!(store.proposals.len(), 1);
        assert!(store.proposals[0].validation.is_none());
        assert_eq!(store.proposals[0].status, ProposalStatus::PendingApproval);
        assert!(store.proposals[0].verify().is_ok());
    }

    #[test]
    fn new_prospective_decisions_do_not_retire_a_pending_proposal() {
        let mut store = ProposalStore::empty();
        upsert(&mut store, proposed_of(generate(&ready_evidence(), 1)));
        let mut decisions = ready_evidence();
        decisions.extend(prospective_evidence());
        assert!(!mark_stale_proposals(&mut store, &decisions));
        assert_eq!(store.proposals[0].status, ProposalStatus::PendingApproval);
    }

    #[test]
    fn a_changed_generation_record_retires_a_pending_proposal() {
        let mut store = ProposalStore::empty();
        upsert(&mut store, proposed_of(generate(&ready_evidence(), 1)));
        let mut decisions = ready_evidence();
        decisions[0].candidates[0].availability = 4;
        assert!(mark_stale_proposals(&mut store, &decisions));
        assert_eq!(store.proposals[0].status, ProposalStatus::Stale);
    }

    #[test]
    fn a_tampered_validation_digest_is_marked_stale_on_the_next_read() {
        let mut proposal = validated_proposal();
        proposal.validation.as_mut().unwrap().validation_digest = "tampered".into();
        // The digest cannot be recomputed without the evidence, so a mismatch is
        // caught when the evidence is read again rather than silently trusted.
        assert!(refresh_validation(&mut proposal, &prospective_evidence()));
        assert_eq!(
            proposal.validation.as_ref().unwrap().status,
            ValidationStatus::Stale
        );
        assert!(approval_eligibility(&proposal).is_err());
    }

    #[test]
    fn store_capacity_keeps_the_newest_proposals() {
        let mut store = ProposalStore::empty();
        for index in 0..MAX_PROPOSALS + 6 {
            store.proposals.push(variant(index));
        }
        store.normalize();
        assert_eq!(store.proposals.len(), MAX_PROPOSALS);
        assert_eq!(store.proposals[0].created_at_ms, (MAX_PROPOSALS + 5) as i64);
    }

    #[test]
    fn a_duplicate_validation_record_is_deduplicated_by_fingerprint() {
        let mut store = ProposalStore::empty();
        let proposal = validated_proposal();
        upsert(&mut store, proposal.clone());
        upsert(&mut store, proposal.clone());
        assert_eq!(store.proposals.len(), 1);
    }

    // -----------------------------------------------------------------------
    // Phase 2A.24 — production safety and the complete lifecycle
    // -----------------------------------------------------------------------

    #[test]
    fn no_validation_action_changes_a_production_weight() {
        let before = RankingWeights::production();
        let mut proposal = proposed_of(generate(&ready_evidence(), 1));
        validate(&mut proposal, &prospective_evidence(), 5).unwrap();
        refresh_validation(&mut proposal, &prospective_evidence());
        let mut approved = proposal.clone();
        transition(&mut approved, ProposalAction::Approve, 6, None, None, None).unwrap();
        let mut rejected = proposal.clone();
        transition(&mut rejected, ProposalAction::Reject, 7, None, None, None).unwrap();
        assert_eq!(RankingWeights::production(), before);
        assert!(!approved.production_weights_changed);
        assert!(!approved.live_influence);
        assert!(!approved.applies_to_production);
        assert_eq!(
            approved.proposed.compatibility,
            proposal.proposed.compatibility
        );
    }

    #[test]
    fn the_complete_lifecycle_from_evidence_to_reload() {
        let path = temporary_store("lifecycle");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let generation = ready_evidence();
        let scan = scan(&generation);
        assert!(gate(&scan).passed);
        let mut proposal = proposed_of(generate(&generation, 1));
        assert_eq!(proposal.status, ProposalStatus::PendingApproval);
        assert!(approval_eligibility(&proposal).is_err());

        let prospective = prospective_evidence();
        let result = validate(&mut proposal, &prospective, 2).unwrap();
        assert_eq!(result.status, ValidationStatus::Passed);
        assert_eq!(result.samples, REQUIRED_VALIDATION_DECISIONS);

        let mut store = ProposalStore::empty();
        upsert(&mut store, proposal.clone());
        transition(
            &mut store.proposals[0],
            ProposalAction::Approve,
            3,
            None,
            None,
            None,
        )
        .unwrap();
        save_store(&path, &mut store).unwrap();

        let reloaded = load_store(&path);
        assert_eq!(reloaded.proposals.len(), 1);
        let restored = &reloaded.proposals[0];
        assert_eq!(restored.status, ProposalStatus::Approved);
        assert_eq!(
            restored.validation.as_ref().unwrap().status,
            ValidationStatus::Passed
        );
        assert_eq!(restored.evidence.digest, proposal.evidence.digest);
        assert!(restored.verify().is_ok());
        assert_eq!(RankingWeights::production().compatibility, 3);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn generation_identities_do_not_leak_into_the_prospective_digest() {
        let proposal = proposed_of(generate(&ready_evidence(), 1));
        let (scan_without, _) = scan_prospective(&proposal, &prospective_evidence());
        let mut mixed = ready_evidence();
        mixed.extend(prospective_evidence());
        let (scan_with, eligible) = scan_prospective(&proposal, &mixed);
        assert_eq!(scan_with.generation_overlap, 20);
        assert_eq!(eligible.len(), 20);
        assert_eq!(scan_with.digest, scan_without.digest);
    }
}
