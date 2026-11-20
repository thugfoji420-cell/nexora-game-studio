//! Phase 2A.21 — isolated shadow ranking.
//!
//! Shadow ranking re-ranks the candidate set a routing decision actually
//! recorded, using alternative strategies, and describes how far those
//! alternative orders differ from the recorded baseline order. It never runs a
//! job, never picks a provider, never writes a decision and is not read by any
//! routing, ranking, admission, retry, confidence or execution path.
//!
//! ## What the baseline ranking actually is (audited)
//!
//! [`crate::routing::recommend`] orders eligible candidates with a
//! [`crate::routing::ScoreBreakdown`] (`3 × compatibility + 2 × availability +
//! 2 × admission + preference`). **That score is never persisted.** What *is*
//! persisted is the resulting order: [`crate::routing_feedback::DecisionSummary`]
//! writes the recommended candidate first and then the alternatives in rank
//! order. Shadow ranking therefore has two facts about the baseline and no more:
//! the candidate identities that were on the record, and their order.
//!
//! Consequences, stated plainly because they decide the methodology:
//!
//! * A baseline **score** cannot be reconstructed, so no comparison here ever
//!   claims a score, a margin or a percentage-point difference. Baseline and
//!   shadow orders are compared as **orders** (rank positions and pairwise
//!   ordering), which the record genuinely supports.
//! * A shadow strategy cannot use compatibility, admission or availability
//!   evidence either, for exactly the same reason. The two strategies that can be
//!   computed use evidence that *is* recorded per identity over time: observed
//!   outcomes (2A.14/2A.17) and job durations (2A.16).
//!
//! ## Strategies
//!
//! | Strategy | Ranks by | Needs |
//! |---|---|---|
//! | `recorded_baseline` | the order the router recorded | ≥ 2 candidates |
//! | `historical_outcome` | that identity's own earlier success rate | `MIN_SAMPLE` decided observations **per candidate** |
//! | `latency_aware` | that identity's own earlier median job duration | `MIN_SAMPLE` duration samples **per candidate** |
//!
//! The alternative strategies reuse no production weights: they are not
//! parameters of the live ranker and cannot be promoted into it.
//!
//! ## Missing evidence never becomes a value
//!
//! A candidate with too little history has no rate. The strategy then **declines
//! to rank that decision** and says so, instead of scoring the unknown candidate
//! as zero, as neutral, or as last. This is the difference between "this
//! alternative order is different" and "this alternative order is better", and
//! the module only ever claims the first.
//!
//! ## Leakage
//!
//! Evidence is accumulated in canonical `(decided_at_ms, decision_id)` order and
//! snapshotted **before** the decision being ranked contributes its own outcome,
//! so a decision can never be ranked with knowledge of how it turned out. Only
//! the candidate that was actually executed produces outcome evidence (a job is
//! linked to one selected identity); candidates that never ran contribute no
//! outcome at all, which is why an alternative order can never be "proven"
//! better here.
//!
//! ## Read-only by construction
//!
//! [`report`] is a pure function over the records and job rows the quality
//! report already loaded: no query, no network, no engine, no GPU, no inference,
//! no background work, no persistence, no migration and no command. It returns a
//! value and nothing else.

use crate::jobs::JobInfo;
use crate::offline_replay::ReplayOutcomeState;
use crate::routing_feedback::{
    DecisionRecord, Identity, JobOutcome, MIN_SAMPLE, Ratio, Selection, USABLE_SAMPLE, ratio,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const SHADOW_SCHEMA_VERSION: u32 = 1;

/// Per-decision detail returned in the payload. Counts always cover everything.
pub const DETAIL_LIMIT: usize = 100;

/// A record whose candidate list exceeds this is treated as ineligible rather
/// than silently truncated, because truncating would change the ranking.
pub const MAX_CANDIDATES: usize = 32;

// ---------------------------------------------------------------------------
// Strategies
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyId {
    /// The order the router actually recorded. The reference, never a contender.
    RecordedBaseline,
    /// Order by the identity's own observed success rate before the decision.
    HistoricalOutcome,
    /// Order by the identity's own observed median duration before the decision.
    LatencyAware,
}

impl StrategyId {
    pub fn as_str(self) -> &'static str {
        match self {
            StrategyId::RecordedBaseline => "recorded_baseline",
            StrategyId::HistoricalOutcome => "historical_outcome",
            StrategyId::LatencyAware => "latency_aware",
        }
    }
}

/// A strategy and exactly what it may and may not use. Carried in the report so
/// the UI can never present a strategy as using evidence it does not have.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyDoc {
    pub strategy: StrategyId,
    pub label: String,
    /// True for the recorded order; a baseline is not a contender.
    pub baseline: bool,
    pub uses: Vec<String>,
    pub ignores: Vec<String>,
    pub limitation: String,
    pub min_sample_per_candidate: i64,
}

pub fn strategies() -> Vec<StrategyDoc> {
    vec![
        StrategyDoc {
            strategy: StrategyId::RecordedBaseline,
            label: "Recorded baseline order".into(),
            baseline: true,
            uses: vec![
                "the candidate identities stored with the decision".into(),
                "the order the router recorded (recommended first, then alternatives in rank order)".into(),
            ],
            ignores: vec![
                "the candidate scores, which were never stored".into(),
                "outcomes, latency and every other later fact".into(),
            ],
            limitation: "The order is recorded but its scores are not, so the baseline is compared as an order only; no margin or score can be reported for it.".into(),
            min_sample_per_candidate: 0,
        },
        StrategyDoc {
            strategy: StrategyId::HistoricalOutcome,
            label: "Historical outcome (success rate)".into(),
            baseline: false,
            uses: vec![
                "each candidate identity's own finished jobs from decisions recorded before this one".into(),
                "succeeded / (succeeded + failed) for that identity".into(),
            ],
            ignores: vec![
                "cancelled, unfinished and deleted outcomes, which are not evidence of success or failure".into(),
                "compatibility, admission and availability evidence, which was never stored".into(),
                "cost and latency".into(),
            ],
            limitation: "Only the candidate that actually ran produces outcome evidence, so an unexecuted alternative has no rate and this strategy declines to rank a decision where any candidate lacks history.".into(),
            min_sample_per_candidate: MIN_SAMPLE,
        },
        StrategyDoc {
            strategy: StrategyId::LatencyAware,
            label: "Latency aware (median duration)".into(),
            baseline: false,
            uses: vec![
                "median started→completed duration of that identity's earlier jobs, from stored timestamps".into(),
            ],
            ignores: vec![
                "queue wait, which is not a property of the candidate".into(),
                "outcomes, cost and compatibility evidence".into(),
            ],
            limitation: "A median duration is only evidence about jobs that ran; short samples and machine load make it unstable, so it is reported as an order and never as a speed guarantee.".into(),
            min_sample_per_candidate: MIN_SAMPLE,
        },
    ]
}

// ---------------------------------------------------------------------------
// Statuses
// ---------------------------------------------------------------------------

/// The overall state of the shadow evaluation. There is deliberately no
/// "winner" state: this phase never declares a strategy better.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowStatus {
    /// No routing decision has ever been recorded.
    NoEvidence,
    /// Decisions exist, but none recorded two or more candidates to rank.
    NoRankableDecision,
    /// Rankable decisions exist, but no strategy could rank any of them.
    InsufficientEvidence,
    /// Some decisions were ranked, but fewer than `USABLE_SAMPLE` per strategy.
    PartialEvidence,
    /// A strategy ranked at least `USABLE_SAMPLE` decisions.
    Evaluated,
}

/// Per-strategy availability.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyStatus {
    /// The strategy could not rank a single decision.
    Unavailable,
    /// It ranked some, below `USABLE_SAMPLE`.
    Preliminary,
    /// It ranked at least `USABLE_SAMPLE` decisions.
    Evaluated,
}

/// Whether one candidate carried enough history for a strategy to use it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateEvidence {
    /// Enough prior observations to order this candidate.
    Sufficient,
    /// Some prior observations, but below `MIN_SAMPLE`.
    Insufficient,
    /// No prior observation at all.
    None,
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateShadow {
    pub provider_id: String,
    pub model_id: Option<String>,
    /// 1-based position in the recorded order.
    pub baseline_rank: i64,
    pub prior_decided: i64,
    pub prior_success: Option<Ratio>,
    pub prior_median_duration_ms: Option<i64>,
    pub evidence: CandidateEvidence,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyComparison {
    pub strategy: StrategyId,
    /// True when this strategy produced a complete order for this decision.
    pub ranked: bool,
    /// Indices into the decision's `candidates`, best first. Empty when the
    /// strategy declined.
    pub order: Vec<usize>,
    pub top1_changed: bool,
    pub identical_order: bool,
    /// Sum of absolute position changes across candidates; 0 when identical.
    pub rank_displacement: i64,
    pub pairs_agreed: i64,
    pub pairs_disagreed: i64,
    /// Adjacent candidate pairs this strategy could not separate on evidence and
    /// ordered by identity instead. Disclosed rather than hidden.
    pub evidence_ties: i64,
    /// Why the strategy declined, or what it did, in one line.
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowDecision {
    pub decision_id: String,
    pub decided_at_ms: i64,
    pub task_category: String,
    pub recorded_outcome: String,
    /// Candidates in recorded order; `baselineRank` is their position.
    pub candidates: Vec<CandidateShadow>,
    pub comparisons: Vec<StrategyComparison>,
    pub selected_provider_id: Option<String>,
    pub selected_model_id: Option<String>,
    /// What happened to the candidate that actually ran. `Unlinked` and friends
    /// mean no outcome exists; they are never treated as failure.
    pub executed_outcome: ReplayOutcomeState,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyResult {
    pub strategy: StrategyId,
    pub status: StrategyStatus,
    /// Decisions this strategy produced a full alternative order for.
    pub comparisons: i64,
    /// Rankable decisions where at least one candidate lacked history.
    pub declined: i64,
    pub top1_changed: i64,
    pub identical_order: i64,
    pub rank_displacement: i64,
    pub pairs_agreed: i64,
    pub pairs_disagreed: i64,
    pub evidence_ties: i64,
    /// `pairs_agreed / (pairs_agreed + pairs_disagreed)`; insufficient below
    /// `MIN_SAMPLE` pairs.
    pub agreement: Ratio,
    /// The shadow's first candidate was the one that ran and succeeded.
    /// Descriptive only: it is not evidence that the order was better.
    pub shadow_top1_succeeded: i64,
    /// The shadow's first candidate was the one that ran and failed.
    pub shadow_top1_failed: i64,
    /// The shadow's first candidate never ran, so nothing is known about it.
    pub shadow_top1_never_ran: i64,
    /// The baseline's first candidate ran and succeeded.
    pub baseline_top1_succeeded: i64,
    /// The baseline's first candidate ran and failed.
    pub baseline_top1_failed: i64,
    pub reason: String,
}

/// Every decision lands in exactly one bucket here, so the counts sum to
/// `decisions`. [`ShadowCoverage::reconciles`] asserts it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowCoverage {
    pub decisions: i64,
    /// Two or more distinct candidate identities: comparable.
    pub rankable: i64,
    /// Exactly one candidate: nothing to order.
    pub single_candidate: i64,
    /// No candidate recorded (abstentions): nothing to order.
    pub without_candidates: i64,
    /// The same identity appeared twice, so the order is not usable evidence.
    pub duplicate_identity: i64,
    /// More than [`MAX_CANDIDATES`] entries: not truncated, excluded.
    pub oversized: i64,
}

impl ShadowCoverage {
    pub fn reconciles(&self) -> bool {
        self.decisions
            == self.rankable
                + self.single_candidate
                + self.without_candidates
                + self.duplicate_identity
                + self.oversized
    }
}

/// What the snapshot actually contains, so an empty comparison can be read as an
/// absence of evidence rather than as a result.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowEvidence {
    pub identities: i64,
    pub identities_with_decided_outcomes: i64,
    pub identities_with_enough_outcomes: i64,
    pub identities_with_durations: i64,
    pub identities_with_enough_durations: i64,
    /// Succeeded + failed observations attributed to an executed candidate.
    pub decided_observations: i64,
    /// Outcomes not used as evidence: cancelled, unfinished, deleted, unknown.
    pub excluded_observations: i64,
    /// Rankable decisions whose candidate was never acted on: no outcome exists.
    pub without_execution: i64,
    /// A chosen identity that was not among the offered candidates. Counted
    /// apart and never used as that identity's history.
    pub unattributable: i64,
    pub duration_samples: i64,
    pub min_sample: i64,
    pub usable_sample: i64,
    pub threshold_rationale: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowReport {
    pub schema_version: u32,
    pub generated_at_ms: i64,
    /// Always true: shadow ranking reads evidence and writes nothing.
    pub read_only: bool,
    /// Always false: production routing is unaffected by construction.
    pub live_influence: bool,
    /// Always false: no code path can promote a shadow order into the ranker.
    pub production_ranking_changed: bool,
    pub strategies: Vec<StrategyDoc>,
    pub status: ShadowStatus,
    pub status_reason: String,
    pub coverage: ShadowCoverage,
    pub evidence: ShadowEvidence,
    /// One row per non-baseline strategy, in fixed order.
    pub results: Vec<StrategyResult>,
    /// True only when a strategy reached `USABLE_SAMPLE` comparisons.
    pub sufficient_for_investigation: bool,
    pub digest: String,
    pub deterministic: bool,
    pub detail_limit: i64,
    pub detail_omitted: i64,
    pub decisions: Vec<ShadowDecision>,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

/// One identity's accumulated, strictly-earlier evidence.
#[derive(Clone, Debug, Default)]
struct History {
    succeeded: i64,
    failed: i64,
    durations: Vec<i64>,
}

impl History {
    fn decided(&self) -> i64 {
        self.succeeded + self.failed
    }

    fn success_ratio(&self) -> Option<Ratio> {
        (self.decided() > 0).then(|| ratio(self.succeeded, self.decided()))
    }

    fn median_duration(&self) -> Option<i64> {
        if self.durations.is_empty() {
            return None;
        }
        let mut sorted = self.durations.clone();
        sorted.sort_unstable();
        let middle = sorted.len() / 2;
        Some(if sorted.len().is_multiple_of(2) {
            // Integer mean of the two middle values: deterministic, and no
            // fractional millisecond is invented.
            (sorted[middle - 1] + sorted[middle]) / 2
        } else {
            sorted[middle]
        })
    }
}

fn identity_key(identity: &Identity) -> String {
    format!(
        "{}|{}",
        identity.provider_id,
        identity.model_id.as_deref().unwrap_or("")
    )
}

fn identity_label(identity: &Identity) -> String {
    match identity.model_id.as_deref() {
        Some(model) => format!("{} · {}", identity.provider_id, model),
        None => format!("{} · model unknown", identity.provider_id),
    }
}

/// Success-rate ordering: higher first, compared exactly with integers so no
/// floating-point rounding can decide an order.
fn compare_success(left: &History, right: &History) -> std::cmp::Ordering {
    let left_rate = (left.succeeded as i128) * (right.decided().max(1) as i128);
    let right_rate = (right.succeeded as i128) * (left.decided().max(1) as i128);
    right_rate
        .cmp(&left_rate)
        .then_with(|| right.decided().cmp(&left.decided()))
}

// ---------------------------------------------------------------------------
// Ordering
// ---------------------------------------------------------------------------

/// Build one alternative order from the evidence snapshot. Returns `Err` with
/// the reason when at least one candidate cannot be ordered on evidence: a
/// missing rate is never substituted by zero or by "last place".
fn shadow_order(
    strategy: StrategyId,
    candidates: &[Identity],
    history: &[Option<&History>],
) -> Result<(Vec<usize>, i64), String> {
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    match strategy {
        StrategyId::RecordedBaseline => return Ok((order, 0)),
        StrategyId::HistoricalOutcome => {
            let missing: Vec<String> = candidates
                .iter()
                .zip(history)
                .filter(|(_, entry)| {
                    entry
                        .map(|entry| entry.decided() < MIN_SAMPLE)
                        .unwrap_or(true)
                })
                .map(|(identity, _)| identity_label(identity))
                .collect();
            if !missing.is_empty() {
                return Err(format!(
                    "declined: {} has no {} decided observations yet, so it cannot be placed by outcome evidence",
                    missing.join(", "),
                    MIN_SAMPLE
                ));
            }
            order.sort_by(|&left, &right| {
                let a = history[left].expect("checked above");
                let b = history[right].expect("checked above");
                compare_success(a, b).then_with(|| {
                    identity_key(&candidates[left]).cmp(&identity_key(&candidates[right]))
                })
            });
        }
        StrategyId::LatencyAware => {
            let missing: Vec<String> = candidates
                .iter()
                .zip(history)
                .filter(|(_, entry)| {
                    entry
                        .map(|entry| entry.durations.len() < MIN_SAMPLE as usize)
                        .unwrap_or(true)
                })
                .map(|(identity, _)| identity_label(identity))
                .collect();
            if !missing.is_empty() {
                return Err(format!(
                    "declined: {} has no {} duration samples yet, so it cannot be placed by latency evidence",
                    missing.join(", "),
                    MIN_SAMPLE
                ));
            }
            order.sort_by(|&left, &right| {
                let a = history[left].expect("checked above").median_duration();
                let b = history[right].expect("checked above").median_duration();
                a.cmp(&b).then_with(|| {
                    identity_key(&candidates[left]).cmp(&identity_key(&candidates[right]))
                })
            });
        }
    }
    // Ties are resolved by identity, so the order is total and deterministic. A
    // pair with exactly equal evidence is disclosed as a tie instead of being
    // presented as a strategic preference.
    let ties = order
        .windows(2)
        .filter(|pair| {
            let left = history[pair[0]].expect("checked above");
            let right = history[pair[1]].expect("checked above");
            match strategy {
                StrategyId::HistoricalOutcome => compare_success(left, right).is_eq(),
                StrategyId::LatencyAware => left.median_duration() == right.median_duration(),
                StrategyId::RecordedBaseline => false,
            }
        })
        .count() as i64;
    Ok((order, ties))
}

/// Compare a shadow order with the recorded order (which is always `0,1,2,…`).
fn compare_orders(shadow: &[usize]) -> (i64, i64, i64, bool) {
    let mut position = vec![0usize; shadow.len()];
    for (rank, &candidate) in shadow.iter().enumerate() {
        position[candidate] = rank;
    }
    let displacement: i64 = (0..shadow.len())
        .map(|candidate| (position[candidate] as i64 - candidate as i64).abs())
        .sum();
    let mut agreed = 0i64;
    let mut disagreed = 0i64;
    for left in 0..shadow.len() {
        for right in (left + 1)..shadow.len() {
            if position[left] < position[right] {
                agreed += 1;
            } else {
                disagreed += 1;
            }
        }
    }
    let top1_changed = !shadow.is_empty() && shadow[0] != 0;
    (displacement, agreed, disagreed, top1_changed)
}

fn executed_outcome(record: &DecisionRecord, job: Option<&JobInfo>) -> ReplayOutcomeState {
    if record.job_id.is_none() {
        return ReplayOutcomeState::Unlinked;
    }
    let Some(job) = job else {
        return ReplayOutcomeState::Deleted;
    };
    match JobOutcome::from_status(&job.status) {
        JobOutcome::Succeeded => ReplayOutcomeState::Succeeded,
        JobOutcome::Failed => ReplayOutcomeState::Failed,
        JobOutcome::Cancelled => ReplayOutcomeState::Cancelled,
        JobOutcome::Queued | JobOutcome::Running => ReplayOutcomeState::Pending,
        JobOutcome::Unknown => ReplayOutcomeState::Unknown,
    }
}

fn duration_of(job: &JobInfo) -> Option<i64> {
    match (job.started_at_ms, job.completed_at_ms) {
        (Some(started), Some(completed)) if completed >= started => Some(completed - started),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bucket {
    SingleCandidate,
    WithoutCandidates,
    DuplicateIdentity,
    Oversized,
}

/// The candidates that can be ordered, or the bucket explaining why not.
fn rankable(record: &DecisionRecord) -> Result<Vec<Identity>, Bucket> {
    let candidates = &record.summary.candidates;
    if candidates.len() > MAX_CANDIDATES {
        return Err(Bucket::Oversized);
    }
    match candidates.len() {
        0 => return Err(Bucket::WithoutCandidates),
        1 => return Err(Bucket::SingleCandidate),
        _ => {}
    }
    let mut seen: BTreeMap<String, ()> = BTreeMap::new();
    for candidate in candidates {
        if seen.insert(identity_key(candidate), ()).is_some() {
            return Err(Bucket::DuplicateIdentity);
        }
    }
    Ok(candidates.clone())
}

fn canonical(decisions: &[DecisionRecord]) -> Vec<&DecisionRecord> {
    let mut ordered: Vec<&DecisionRecord> = decisions.iter().collect();
    ordered.sort_by(|left, right| {
        left.decided_at_ms
            .cmp(&right.decided_at_ms)
            .then_with(|| left.decision_id.cmp(&right.decision_id))
    });
    ordered
}

struct Pass {
    decisions: Vec<ShadowDecision>,
    coverage: ShadowCoverage,
    evidence: ShadowEvidence,
    results: Vec<StrategyResult>,
}

/// One streaming pass in canonical order: rank each decision from the evidence
/// recorded before it, then let it contribute its own outcome. Single pass by
/// construction, so a decision can never see its own outcome.
fn pass(records: &[&DecisionRecord], jobs: &HashMap<String, JobInfo>) -> Pass {
    // The pass orders its own input: evidence is accumulated in canonical
    // `(decided_at_ms, decision_id)` order, so the result cannot depend on the
    // order rows happen to arrive in.
    let mut ordered: Vec<&DecisionRecord> = records.to_vec();
    ordered.sort_by(|left, right| {
        left.decided_at_ms
            .cmp(&right.decided_at_ms)
            .then_with(|| left.decision_id.cmp(&right.decision_id))
    });
    let mut history: BTreeMap<String, History> = BTreeMap::new();
    let mut decisions: Vec<ShadowDecision> = Vec::with_capacity(ordered.len());
    let mut coverage = ShadowCoverage::default();
    let mut evidence = ShadowEvidence {
        min_sample: MIN_SAMPLE,
        usable_sample: USABLE_SAMPLE,
        threshold_rationale: format!(
            "{MIN_SAMPLE} is an engineering floor chosen so one lucky or unlucky job cannot decide an order; {USABLE_SAMPLE} is where a comparison is reported as usable. Neither is a statistical confidence level, and neither certifies that an alternative ranking is better."
        ),
        ..ShadowEvidence::default()
    };
    let mut totals: BTreeMap<StrategyId, StrategyResult> = BTreeMap::new();
    for strategy in [StrategyId::HistoricalOutcome, StrategyId::LatencyAware] {
        totals.insert(strategy, empty_result(strategy));
    }

    for record in &ordered {
        let job = record.job_id.as_deref().and_then(|job_id| jobs.get(job_id));
        let executed = executed_outcome(record, job);
        let selected = match record.selection {
            Selection::Recommended | Selection::Alternative => record.selected.clone(),
            Selection::None | Selection::Dismissed => None,
        };

        coverage.decisions += 1;
        let candidates = match rankable(record) {
            Ok(candidates) => {
                coverage.rankable += 1;
                candidates
            }
            Err(bucket) => {
                match bucket {
                    Bucket::SingleCandidate => coverage.single_candidate += 1,
                    Bucket::WithoutCandidates => coverage.without_candidates += 1,
                    Bucket::DuplicateIdentity => coverage.duplicate_identity += 1,
                    Bucket::Oversized => coverage.oversized += 1,
                }
                continue;
            }
        };

        let snapshot: Vec<Option<&History>> = candidates
            .iter()
            .map(|candidate| history.get(&identity_key(candidate)))
            .collect();

        let mut comparisons: Vec<StrategyComparison> = Vec::new();
        for strategy in [
            StrategyId::RecordedBaseline,
            StrategyId::HistoricalOutcome,
            StrategyId::LatencyAware,
        ] {
            match shadow_order(strategy, &candidates, &snapshot) {
                Ok((order, ties)) => {
                    let (displacement, agreed, disagreed, top1_changed) = compare_orders(&order);
                    if strategy != StrategyId::RecordedBaseline
                        && let Some(total) = totals.get_mut(&strategy)
                    {
                        total.comparisons += 1;
                        total.identical_order += i64::from(displacement == 0);
                        total.rank_displacement += displacement;
                        total.pairs_agreed += agreed;
                        total.pairs_disagreed += disagreed;
                        total.evidence_ties += ties;
                        total.top1_changed += i64::from(top1_changed);
                        match (top1_changed, executed) {
                            (true, ReplayOutcomeState::Succeeded) => {
                                total.shadow_top1_succeeded += 1
                            }
                            (true, ReplayOutcomeState::Failed) => total.shadow_top1_failed += 1,
                            (true, _) => total.shadow_top1_never_ran += 1,
                            (false, ReplayOutcomeState::Succeeded) => {
                                total.baseline_top1_succeeded += 1;
                            }
                            (false, ReplayOutcomeState::Failed) => total.baseline_top1_failed += 1,
                            (false, _) => {}
                        }
                    }
                    comparisons.push(StrategyComparison {
                        strategy,
                        ranked: true,
                        order,
                        top1_changed,
                        identical_order: displacement == 0,
                        rank_displacement: displacement,
                        pairs_agreed: agreed,
                        pairs_disagreed: disagreed,
                        evidence_ties: ties,
                        detail: match strategy {
                            StrategyId::RecordedBaseline => {
                                "the order the router recorded".to_string()
                            }
                            StrategyId::HistoricalOutcome => format!(
                                "ordered by each candidate's earlier success rate; {ties} adjacent pair(s) had identical evidence and were ordered by identity"
                            ),
                            StrategyId::LatencyAware => format!(
                                "ordered by each candidate's earlier median duration; {ties} adjacent pair(s) had identical evidence and were ordered by identity"
                            ),
                        },
                    });
                }
                Err(detail) => {
                    if let Some(total) = totals.get_mut(&strategy) {
                        total.declined += 1;
                    }
                    comparisons.push(StrategyComparison {
                        strategy,
                        ranked: false,
                        order: Vec::new(),
                        top1_changed: false,
                        identical_order: false,
                        rank_displacement: 0,
                        pairs_agreed: 0,
                        pairs_disagreed: 0,
                        evidence_ties: 0,
                        detail,
                    });
                }
            }
        }

        let public_candidates: Vec<CandidateShadow> = candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let entry = snapshot[index];
                CandidateShadow {
                    provider_id: candidate.provider_id.clone(),
                    model_id: candidate.model_id.clone(),
                    baseline_rank: index as i64 + 1,
                    prior_decided: entry.map(|entry| entry.decided()).unwrap_or(0),
                    prior_success: entry.and_then(|entry| entry.success_ratio()),
                    prior_median_duration_ms: entry.and_then(|entry| entry.median_duration()),
                    evidence: match entry {
                        Some(entry) if entry.decided() >= MIN_SAMPLE => {
                            CandidateEvidence::Sufficient
                        }
                        Some(entry) if entry.decided() > 0 => CandidateEvidence::Insufficient,
                        _ => CandidateEvidence::None,
                    },
                }
            })
            .collect();

        decisions.push(ShadowDecision {
            decision_id: record.decision_id.clone(),
            decided_at_ms: record.decided_at_ms,
            task_category: record.task_category.clone(),
            recorded_outcome: record.outcome.clone(),
            candidates: public_candidates,
            comparisons,
            selected_provider_id: selected
                .as_ref()
                .map(|identity| identity.provider_id.clone()),
            selected_model_id: selected
                .as_ref()
                .and_then(|identity| identity.model_id.clone()),
            executed_outcome: executed,
        });

        // Only now does this decision contribute evidence.
        let Some(selected) = selected else {
            evidence.without_execution += 1;
            continue;
        };
        let key = identity_key(&selected);
        if !candidates
            .iter()
            .any(|candidate| identity_key(candidate) == key)
        {
            evidence.unattributable += 1;
            continue;
        }
        let entry = history.entry(key).or_default();
        match executed {
            ReplayOutcomeState::Succeeded => {
                entry.succeeded += 1;
                evidence.decided_observations += 1;
            }
            ReplayOutcomeState::Failed => {
                entry.failed += 1;
                evidence.decided_observations += 1;
            }
            _ => {
                evidence.excluded_observations += 1;
                continue;
            }
        }
        if let Some(duration) = job.and_then(duration_of) {
            entry.durations.push(duration);
        }
    }

    evidence.identities = history.len() as i64;
    evidence.identities_with_decided_outcomes =
        history.values().filter(|entry| entry.decided() > 0).count() as i64;
    evidence.identities_with_enough_outcomes = history
        .values()
        .filter(|entry| entry.decided() >= MIN_SAMPLE)
        .count() as i64;
    evidence.identities_with_durations = history
        .values()
        .filter(|entry| !entry.durations.is_empty())
        .count() as i64;
    evidence.identities_with_enough_durations = history
        .values()
        .filter(|entry| entry.durations.len() >= MIN_SAMPLE as usize)
        .count() as i64;
    evidence.duration_samples = history
        .values()
        .map(|entry| entry.durations.len() as i64)
        .sum();

    let results: Vec<StrategyResult> = totals
        .into_values()
        .map(|mut total| {
            total.agreement = ratio(
                total.pairs_agreed,
                total.pairs_agreed + total.pairs_disagreed,
            );
            total.status = if total.comparisons >= USABLE_SAMPLE {
                StrategyStatus::Evaluated
            } else if total.comparisons > 0 {
                StrategyStatus::Preliminary
            } else {
                StrategyStatus::Unavailable
            };
            total.reason = match total.status {
                StrategyStatus::Unavailable => {
                    if total.declined > 0 {
                        format!(
                            "Could not rank any of {} rankable decision(s): at least one candidate lacked the {} observations this strategy needs, so it declined instead of guessing an order.",
                            total.declined, MIN_SAMPLE
                        )
                    } else {
                        "No rankable decision was available to this strategy.".to_string()
                    }
                }
                StrategyStatus::Preliminary => format!(
                    "Ranked {} of {} rankable decision(s); below {} comparisons, so this is preliminary and anecdotal.",
                    total.comparisons,
                    total.comparisons + total.declined,
                    USABLE_SAMPLE
                ),
                StrategyStatus::Evaluated => format!(
                    "Ranked {} of {} rankable decision(s). The comparison is descriptive: no significance test is implemented, so it cannot show one strategy is better.",
                    total.comparisons,
                    total.comparisons + total.declined
                ),
            };
            total
        })
        .collect();

    Pass {
        decisions,
        coverage,
        evidence,
        results,
    }
}

fn empty_result(strategy: StrategyId) -> StrategyResult {
    StrategyResult {
        strategy,
        status: StrategyStatus::Unavailable,
        comparisons: 0,
        declined: 0,
        top1_changed: 0,
        identical_order: 0,
        rank_displacement: 0,
        pairs_agreed: 0,
        pairs_disagreed: 0,
        evidence_ties: 0,
        agreement: ratio(0, 0),
        shadow_top1_succeeded: 0,
        shadow_top1_failed: 0,
        shadow_top1_never_ran: 0,
        baseline_top1_succeeded: 0,
        baseline_top1_failed: 0,
        reason: String::new(),
    }
}

fn status_of(coverage: &ShadowCoverage, best: i64) -> (ShadowStatus, String) {
    if coverage.decisions == 0 {
        return (
            ShadowStatus::NoEvidence,
            "No routing decisions have been recorded, so shadow ranking has no evidence to evaluate.".into(),
        );
    }
    if coverage.rankable == 0 {
        return (
            ShadowStatus::NoRankableDecision,
            format!(
                "{} recorded decision(s) exist, but none recorded two or more distinct candidates, so there is no ranking to compare.",
                coverage.decisions
            ),
        );
    }
    if best == 0 {
        return (
            ShadowStatus::InsufficientEvidence,
            format!(
                "{} rankable decision(s) exist, but no candidate carried enough earlier evidence for any shadow strategy to order them.",
                coverage.rankable
            ),
        );
    }
    if best < USABLE_SAMPLE {
        return (
            ShadowStatus::PartialEvidence,
            format!(
                "At most {best} comparison(s) could be calculated, below the {USABLE_SAMPLE} needed to call a comparison usable. Any rank difference is anecdotal."
            ),
        );
    }
    (
        ShadowStatus::Evaluated,
        format!(
            "At least {best} comparisons were calculated. The result describes how the orders differ on recorded evidence; it does not show that any strategy is better."
        ),
    )
}

fn fnv1a(hash: &mut u64, text: &str) {
    for byte in text.as_bytes() {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    *hash ^= 0x1f;
    *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
}

/// Digest of the per-decision results in canonical order, so the same evidence
/// always produces the same digest whatever order it arrived in.
fn digest_of(decisions: &[ShadowDecision]) -> String {
    let mut ordered: Vec<&ShadowDecision> = decisions.iter().collect();
    ordered.sort_by(|left, right| {
        left.decided_at_ms
            .cmp(&right.decided_at_ms)
            .then_with(|| left.decision_id.cmp(&right.decision_id))
    });
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a(&mut hash, "shadow-ranking");
    fnv1a(&mut hash, &SHADOW_SCHEMA_VERSION.to_string());
    for decision in ordered {
        fnv1a(&mut hash, &decision.decision_id);
        fnv1a(&mut hash, &decision.decided_at_ms.to_string());
        fnv1a(&mut hash, &decision.recorded_outcome);
        for comparison in &decision.comparisons {
            fnv1a(&mut hash, comparison.strategy.as_str());
            fnv1a(
                &mut hash,
                if comparison.ranked {
                    "ranked"
                } else {
                    "declined"
                },
            );
            for index in &comparison.order {
                fnv1a(&mut hash, &index.to_string());
            }
            fnv1a(&mut hash, &comparison.rank_displacement.to_string());
        }
    }
    format!("{hash:016x}")
}

/// Evaluate the shadow strategies over this snapshot. Pure: it reads the records
/// and job rows and returns a value; nothing is written and nothing is promoted.
pub fn report(
    decisions: &[DecisionRecord],
    jobs: &HashMap<String, JobInfo>,
    now_ms: i64,
) -> ShadowReport {
    let ordered = canonical(decisions);
    let first = pass(&ordered, jobs);

    // Determinism: the same snapshot offered in the opposite order must digest
    // the same. `pass` receives canonically ordered records in both cases, so a
    // dependence on arrival order would show up here.
    let mut reversed = ordered.clone();
    reversed.reverse();
    let again = pass(&reversed, jobs);
    let digest = digest_of(&first.decisions);
    let deterministic = digest_of(&again.decisions) == digest;

    let best = first
        .results
        .iter()
        .map(|result| result.comparisons)
        .max()
        .unwrap_or(0);
    let (status, status_reason) = status_of(&first.coverage, best);
    let sufficient_for_investigation = status == ShadowStatus::Evaluated;

    let detail_omitted = first.decisions.len().saturating_sub(DETAIL_LIMIT) as i64;
    let detail: Vec<ShadowDecision> = first.decisions.iter().take(DETAIL_LIMIT).cloned().collect();

    let mut notes = vec![
        "Shadow ranking is read-only and diagnostic: no production ranking, model selection, provider selection, admission, retry, confidence, cost or execution path reads it, and nothing here can promote a shadow strategy into the live ranker.".to_string(),
        "The baseline is the candidate order the router recorded. Candidate scores were never stored, so ranks are compared as orders and no score, margin or percentage-point advantage is reported.".to_string(),
        "Every shadow strategy reads only evidence recorded strictly before the decision it ranks, so a decision is never ranked with knowledge of its own outcome.".to_string(),
        "Missing history is never treated as zero, as neutral or as failure: a strategy that needs a candidate's history declines to rank that decision and names the candidate it lacked.".to_string(),
        "Only the candidate that actually ran produced outcome evidence, so an alternative order can be described as different but never as better; rank differences are not proof of model quality.".to_string(),
        "The comparison is descriptive. No significance test is implemented and none is claimed, so no strategy is declared the winner.".to_string(),
    ];
    if first.coverage.decisions == 0 {
        notes.push(
            "No routing decisions have been recorded yet, so shadow ranking has no evidence to evaluate."
                .into(),
        );
    }
    if first.coverage.decisions > 0 && first.coverage.rankable == 0 {
        notes.push(
            "Recorded decisions exist, but none stored two or more distinct candidates, so there is no ranking to compare.".into(),
        );
    }
    if first.coverage.duplicate_identity > 0 {
        notes.push(
            "A decision whose candidate list repeats an identity is excluded: the same candidate twice is not a ranking.".into(),
        );
    }
    if first.coverage.oversized > 0 {
        notes.push(format!(
            "A decision with more than {MAX_CANDIDATES} candidates is excluded rather than truncated, because truncating would change the order."
        ));
    }
    if first.coverage.rankable > 0 && best == 0 {
        notes.push(
            "Rankable decisions exist, but no candidate had enough earlier evidence for any shadow strategy to order them.".into(),
        );
    }
    if first.evidence.unattributable > 0 {
        notes.push(
            "A chosen candidate that was not on its own decision's candidate list is not used as that identity's history: the outcome cannot be attributed to an offer that was never made.".into(),
        );
    }
    if detail_omitted > 0 {
        notes.push(format!(
            "Per-decision detail is capped at {DETAIL_LIMIT} rankable decisions; {detail_omitted} further decision(s) are covered by the counts only."
        ));
    }
    if !deterministic {
        notes.push(
            "Re-evaluating the same evidence produced a different digest, which means the shadow evaluation is not deterministic over this snapshot. Treat the detail as unconfirmed."
                .into(),
        );
    }

    ShadowReport {
        schema_version: SHADOW_SCHEMA_VERSION,
        generated_at_ms: now_ms,
        read_only: true,
        live_influence: false,
        production_ranking_changed: false,
        strategies: strategies(),
        status,
        status_reason,
        coverage: first.coverage,
        evidence: first.evidence,
        results: first.results,
        sufficient_for_investigation,
        digest,
        deterministic,
        detail_limit: DETAIL_LIMIT as i64,
        detail_omitted,
        decisions: detail,
        notes,
    }
}

#[cfg(test)]
mod tests;
