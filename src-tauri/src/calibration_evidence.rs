//! Phase 2A.19 — confidence calibration evidence.
//!
//! Read-only measurement of one question: when the Brain said a given level of
//! confidence, how often did the linked job actually succeed? Nothing here
//! changes a confidence score, a ranking weight, a provider, a model, a route,
//! a retry policy or a job. No decision path reads this module.
//!
//! ## What the Brain's confidence actually is (audited)
//!
//! Confidence is [`crate::routing::Confidence`] — a four-value **ordinal**
//! label: `high`, `medium`, `low`, `unknown`. It is not a percentage, not a
//! probability and not a normalized score. [`crate::routing::confidence_of`]
//! derives it from three pieces of evidence: the compatibility score (how well
//! the model's capabilities are actually verified), whether admission had a
//! known verdict, and how far the provider's availability probe had progressed.
//! `unknown` is emitted deliberately when there is no compatibility evidence at
//! all, so it is a real level, not a missing value.
//!
//! Consequences, stated plainly because they decide the methodology:
//!
//! * Percentage bins (`50–60 %` …) have nothing to bin: no numeric score exists
//!   and none is computed here. Inventing one from the labels would fabricate
//!   data.
//! * Expected Calibration Error and the Brier score require probability
//!   semantics. Both are reported as **unavailable**, with the reason attached,
//!   rather than computed over an invented mapping.
//! * What *is* measurable is the empirical reliability of each ordinal level
//!   and, separately, whether the labels **discriminate**: does `high` actually
//!   succeed more often than `medium`, and `medium` more often than `low`?
//!   That ordering claim is the only prediction an ordinal label makes, so it
//!   is what this module tests.
//!
//! Because the labels are ordinal, the "overconfident / underconfident" wording
//! from a numeric calibration report has no percentage-point value here. The
//! honest equivalents are [`OrderingVerdict::Contradicted`] (a level with a
//! higher declared rank succeeded less often than one below it) and
//! [`OrderingVerdict::NotDiscriminating`] (the levels do not separate at all).
//!
//! ## Unit of analysis — one decision, one prediction
//!
//! A routing decision is the prediction; the job linked to it is the outcome.
//! The schema allows at most one job per decision (unique index), so a retried
//! job contributes exactly one observation no matter how many attempts it used:
//! retries are **not** counted as independent predictions. `attempt_count` is
//! never read here. Decisions with no job, a deleted job, an unfinished job, an
//! unrecognised status or a cancellation are excluded from the success ratio
//! and counted separately — a cancelled job was never given the chance to
//! confirm or refute the prediction, and a missing outcome is not a failure.
//!
//! ## Read-only by construction
//!
//! [`report`] is a pure function over records the caller already loaded. It
//! issues no query, mutates no evidence, performs no network or GPU work and
//! cannot alter confidence, selection, routing or job state.

use crate::jobs::JobInfo;
use crate::routing_feedback::{
    DecisionRecord, JobOutcome, MIN_SAMPLE, Ratio, USABLE_SAMPLE, ratio,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const CALIBRATION_SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Semantics audit
// ---------------------------------------------------------------------------

/// The kind of scale the Brain's confidence uses.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceScale {
    /// `high` / `medium` / `low` / `unknown`: ordered labels, no magnitude.
    Ordinal,
    /// No confidence value exists at all.
    Missing,
}

/// Whether a metric can be computed validly for this evidence, and why not.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricAvailability {
    pub available: bool,
    pub reason: String,
}

impl MetricAvailability {
    fn unavailable(reason: &str) -> Self {
        MetricAvailability {
            available: false,
            reason: reason.to_string(),
        }
    }
}

/// The documented meaning of the stored confidence, carried with every report
/// so a reader can never mistake an ordinal label for a probability.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticsAudit {
    pub scale: ConfidenceScale,
    /// True only for a score that is genuinely a probability. Always false here.
    pub probabilistic: bool,
    pub declared_labels: Vec<String>,
    pub stored_as: String,
    pub derived_from: String,
    /// A per-recommendation heuristic is not comparable across task categories.
    pub comparable_across_tasks: bool,
    pub comparable_across_providers: bool,
    pub numeric_bins: MetricAvailability,
    pub expected_calibration_error: MetricAvailability,
    pub brier_score: MetricAvailability,
    pub reason: String,
}

pub fn semantics() -> SemanticsAudit {
    SemanticsAudit {
        scale: ConfidenceScale::Ordinal,
        probabilistic: false,
        declared_labels: vec![
            "high".into(),
            "medium".into(),
            "low".into(),
            "unknown".into(),
        ],
        stored_as: "routing_decisions.confidence (TEXT NOT NULL)".into(),
        derived_from:
            "routing::confidence_of: compatibility score, admission verdict and availability stage"
                .into(),
        comparable_across_tasks: false,
        comparable_across_providers: false,
        numeric_bins: MetricAvailability::unavailable(
            "No numeric confidence score exists. The stored value is an ordinal label, so there is nothing to assign to a percentage bin without inventing a number.",
        ),
        expected_calibration_error: MetricAvailability::unavailable(
            "ECE is defined over predicted probabilities. An ordinal label carries no probability, so ECE cannot be computed validly.",
        ),
        brier_score: MetricAvailability::unavailable(
            "The Brier score needs a probability per observation. Deriving one from `high`/`medium`/`low` would fabricate the prediction being measured.",
        ),
        reason: "Brain confidence is an ordinal heuristic label derived from compatibility, admission and availability evidence. This report measures empirical reliability of those labels and their ordering; it does not treat them as probabilities."
            .into(),
    }
}

// ---------------------------------------------------------------------------
// Levels
// ---------------------------------------------------------------------------

/// One stored confidence label. `unknown` is a deliberate level, not a gap.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrdinalLevel {
    High,
    Medium,
    Low,
    Unknown,
}

/// Fixed display and iteration order: strongest claim first.
pub const LEVELS: [OrdinalLevel; 4] = [
    OrdinalLevel::High,
    OrdinalLevel::Medium,
    OrdinalLevel::Low,
    OrdinalLevel::Unknown,
];

impl OrdinalLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            OrdinalLevel::High => "high",
            OrdinalLevel::Medium => "medium",
            OrdinalLevel::Low => "low",
            OrdinalLevel::Unknown => "unknown",
        }
    }

    /// The ordering the label itself claims. `unknown` makes no claim, so its
    /// rank is 0 and it never participates in the ordering assessment.
    pub fn declared_rank(self) -> u8 {
        match self {
            OrdinalLevel::High => 3,
            OrdinalLevel::Medium => 2,
            OrdinalLevel::Low => 1,
            OrdinalLevel::Unknown => 0,
        }
    }

    pub fn ranked(self) -> bool {
        self.declared_rank() > 0
    }

    /// Exact, case-sensitive match. Anything else is invalid evidence and is
    /// never coerced into a level.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "high" => Some(OrdinalLevel::High),
            "medium" => Some(OrdinalLevel::Medium),
            "low" => Some(OrdinalLevel::Low),
            "unknown" => Some(OrdinalLevel::Unknown),
            _ => None,
        }
    }
}

/// How much evidence one level's success rate rests on. Never a verdict on its
/// own: a level with three observations is not "calibrated" or "uncalibrated".
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationStatus {
    /// No decided observation at all.
    #[default]
    Unavailable,
    /// Fewer than [`MIN_SAMPLE`] decided observations.
    InsufficientData,
    /// At least [`MIN_SAMPLE`] but fewer than [`USABLE_SAMPLE`].
    Tentative,
    /// At least [`USABLE_SAMPLE`] decided observations.
    Measured,
}

impl CalibrationStatus {
    fn of(decided: i64) -> Self {
        if decided <= 0 {
            CalibrationStatus::Unavailable
        } else if decided < MIN_SAMPLE {
            CalibrationStatus::InsufficientData
        } else if decided < USABLE_SAMPLE {
            CalibrationStatus::Tentative
        } else {
            CalibrationStatus::Measured
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelCalibration {
    pub level: OrdinalLevel,
    /// The rank the label claims (3 high, 2 medium, 1 low, 0 unknown).
    pub declared_rank: u8,
    /// Whether this level takes part in the ordering assessment.
    pub ranked: bool,
    pub decisions: i64,
    /// Decided observations: succeeded + failed. The success denominator.
    pub eligible: i64,
    pub succeeded: i64,
    pub failed: i64,
    /// Excluded from the ratio: the user stopped the job before it could
    /// confirm or refute the prediction.
    pub cancelled: i64,
    pub non_terminal: i64,
    pub deleted_job: i64,
    pub unlinked: i64,
    pub unknown_outcome: i64,
    pub success: Ratio,
    pub status: CalibrationStatus,
    /// Rank among ranked levels by observed success rate. `None` when the level
    /// has too little evidence to be placed, and `None` throughout strata.
    pub observed_rank: Option<u8>,
    /// `observed_rank - declared_rank`. Negative means the level did worse than
    /// the ordering it claims.
    pub rank_gap: Option<i8>,
}

// ---------------------------------------------------------------------------
// Ordering assessment
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairVerdict {
    /// The higher-ranked level succeeded more often.
    Supports,
    /// The higher-ranked level succeeded less often: the ordering is contradicted.
    Contradicts,
    /// Enough evidence, but the two rates are identical: no separation.
    NoSeparation,
    /// At least one side has fewer than [`MIN_SAMPLE`] decided observations.
    Inconclusive,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairComparison {
    pub higher: OrdinalLevel,
    pub lower: OrdinalLevel,
    pub higher_success: Ratio,
    pub lower_success: Ratio,
    pub verdict: PairVerdict,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderingVerdict {
    /// No ranked decisions were observed.
    Unavailable,
    /// Not enough evidence to compare any pair.
    InsufficientData,
    /// Every comparable pair separates in the claimed direction.
    Consistent,
    /// Some pairs separate in the claimed direction and others do not.
    PartiallyConsistent,
    /// Levels have enough evidence but do not separate.
    NotDiscriminating,
    /// A higher-ranked level succeeded less often than a lower one.
    Contradicted,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderingAssessment {
    pub verdict: OrderingVerdict,
    pub pairs: Vec<PairComparison>,
    pub reason: String,
}

/// Compare two rates exactly, without floating point: `a/b` vs `c/d` is a
/// cross product, widened to `i128` so very large counts cannot overflow.
fn compare_rates(higher: &Ratio, lower: &Ratio) -> std::cmp::Ordering {
    let left = higher.numerator as i128 * lower.denominator as i128;
    let right = lower.numerator as i128 * higher.denominator as i128;
    left.cmp(&right)
}

fn pair_verdict(higher: &Ratio, lower: &Ratio) -> PairVerdict {
    if higher.denominator < MIN_SAMPLE || lower.denominator < MIN_SAMPLE {
        return PairVerdict::Inconclusive;
    }
    match compare_rates(higher, lower) {
        std::cmp::Ordering::Greater => PairVerdict::Supports,
        std::cmp::Ordering::Less => PairVerdict::Contradicts,
        std::cmp::Ordering::Equal => PairVerdict::NoSeparation,
    }
}

fn assess_ordering(levels: &mut [LevelCalibration]) -> OrderingAssessment {
    // Observed ranks: rated levels with at least one decided observation. Ties
    // share a rank, and the fixed level order breaks ties deterministically.
    // A rank only means something when at least two levels have enough
    // evidence to be placed; a single measurable level is not "ranked first".
    let mut ranked: Vec<usize> = levels
        .iter()
        .enumerate()
        .filter(|(_, level)| level.ranked && level.success.denominator >= MIN_SAMPLE)
        .map(|(index, _)| index)
        .collect();
    if ranked.len() > 1 {
        ranked.sort_by(|left_index, right_index| {
            compare_rates(&levels[*right_index].success, &levels[*left_index].success)
                .then(left_index.cmp(right_index))
        });
        let mut current_rank = 0u8;
        let mut previous: Option<Ratio> = None;
        for index in ranked {
            let success = levels[index].success.clone();
            if previous.as_ref().is_none_or(|previous| {
                compare_rates(previous, &success) != std::cmp::Ordering::Equal
            }) {
                current_rank += 1;
            }
            levels[index].observed_rank = Some(current_rank);
            levels[index].rank_gap = Some(current_rank as i8 - levels[index].declared_rank as i8);
            previous = Some(success);
        }
    }

    let by_level: HashMap<OrdinalLevel, Ratio> = levels
        .iter()
        .map(|level| (level.level, level.success.clone()))
        .collect();
    let pairs: Vec<PairComparison> = [
        (OrdinalLevel::High, OrdinalLevel::Medium),
        (OrdinalLevel::Medium, OrdinalLevel::Low),
        (OrdinalLevel::High, OrdinalLevel::Low),
    ]
    .into_iter()
    .map(|(higher, lower)| {
        let higher_success = by_level.get(&higher).cloned().unwrap_or_default();
        let lower_success = by_level.get(&lower).cloned().unwrap_or_default();
        PairComparison {
            higher,
            lower,
            higher_success: higher_success.clone(),
            lower_success: lower_success.clone(),
            verdict: pair_verdict(&higher_success, &lower_success),
        }
    })
    .collect();

    let ranked_levels = levels
        .iter()
        .filter(|level| level.ranked && level.decisions > 0)
        .count();
    let comparable = pairs
        .iter()
        .filter(|pair| pair.verdict != PairVerdict::Inconclusive)
        .count();
    let supporting = pairs
        .iter()
        .filter(|pair| pair.verdict == PairVerdict::Supports)
        .count();
    let contradicting = pairs
        .iter()
        .filter(|pair| pair.verdict == PairVerdict::Contradicts)
        .count();
    let separating = pairs
        .iter()
        .filter(|pair| pair.verdict == PairVerdict::NoSeparation)
        .count();

    let (verdict, reason) = if ranked_levels == 0 {
        (
            OrderingVerdict::Unavailable,
            "No decision carrying a ranked confidence label was observed.".to_string(),
        )
    } else if comparable == 0 {
        (
            OrderingVerdict::InsufficientData,
            format!(
                "Every comparison needs at least {MIN_SAMPLE} decided observations on both sides; none had them."
            ),
        )
    } else if contradicting > 0 {
        (
            OrderingVerdict::Contradicted,
            format!(
                "{contradicting} of {comparable} comparable pair(s) show the lower-ranked level succeeding more often than the higher-ranked one."
            ),
        )
    } else if supporting == pairs.len() {
        (
            OrderingVerdict::Consistent,
            "Every level separated in the claimed direction: higher confidence labels succeeded more often.".to_string(),
        )
    } else if supporting > 0 {
        (
            OrderingVerdict::PartiallyConsistent,
            format!(
                "{supporting} of {} pair(s) separated in the claimed direction; the rest lack evidence or do not separate.",
                pairs.len()
            ),
        )
    } else {
        (
            OrderingVerdict::NotDiscriminating,
            format!(
                "{separating} comparable pair(s) have identical success rates: the labels do not separate outcomes."
            ),
        )
    };
    OrderingAssessment {
        verdict,
        pairs,
        reason,
    }
}

// ---------------------------------------------------------------------------
// Coverage
// ---------------------------------------------------------------------------

/// Every recorded decision lands in exactly one bucket, so
/// `decisions == invalid_confidence + unlinked + deleted_job + non_terminal +
/// unknown_outcome + cancelled + eligible`. [`CalibrationCoverage::reconciles`]
/// asserts it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationCoverage {
    pub decisions: i64,
    /// Decisions whose stored label is one of the four declared levels.
    pub recognized_confidence: i64,
    /// Stored text that is not a declared label. Never coerced into a level.
    pub invalid_confidence: i64,
    /// No job was ever linked to the decision.
    pub unlinked: i64,
    /// A job was linked but its row no longer exists.
    pub deleted_job: i64,
    /// Queued or running: no outcome exists yet.
    pub non_terminal: i64,
    /// The job exists but its stored status is not recognised.
    pub unknown_outcome: i64,
    /// Cancelled: excluded from the ratio, never counted as a failure.
    pub cancelled: i64,
    /// Decided observations: succeeded + failed.
    pub eligible: i64,
    pub succeeded: i64,
    pub failed: i64,
}

impl CalibrationCoverage {
    pub fn reconciles(&self) -> bool {
        self.decisions
            == self.invalid_confidence
                + self.unlinked
                + self.deleted_job
                + self.non_terminal
                + self.unknown_outcome
                + self.cancelled
                + self.eligible
            && self.eligible == self.succeeded + self.failed
            && self.recognized_confidence + self.invalid_confidence == self.decisions
    }
}

// ---------------------------------------------------------------------------
// Strata
// ---------------------------------------------------------------------------

/// One task category or provider slice. Different task categories are never
/// pooled: a `high` confidence for text-to-image and a `high` confidence for
/// mesh processing are different claims about different work.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StratumCalibration {
    pub label: String,
    pub decisions: i64,
    pub eligible: i64,
    pub success: Ratio,
    /// Always the four levels, so an empty level is visible as empty rather
    /// than absent. Ranks are computed for the overall level table only.
    pub levels: Vec<LevelCalibration>,
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationReport {
    pub schema_version: u32,
    pub generated_at_ms: i64,
    pub semantics: SemanticsAudit,
    pub coverage: CalibrationCoverage,
    /// Fixed order: high, medium, low, unknown. Empty levels are present.
    pub levels: Vec<LevelCalibration>,
    pub ordering: OrderingAssessment,
    pub by_task: Vec<StratumCalibration>,
    pub by_provider: Vec<StratumCalibration>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct LevelAgg {
    decisions: i64,
    succeeded: i64,
    failed: i64,
    cancelled: i64,
    non_terminal: i64,
    deleted_job: i64,
    unlinked: i64,
    unknown_outcome: i64,
}

impl LevelAgg {
    fn decided(&self) -> i64 {
        self.succeeded + self.failed
    }

    fn add(&mut self, bucket: Bucket) {
        match bucket {
            Bucket::Succeeded => self.succeeded += 1,
            Bucket::Failed => self.failed += 1,
            Bucket::Cancelled => self.cancelled += 1,
            Bucket::NonTerminal => self.non_terminal += 1,
            Bucket::DeletedJob => self.deleted_job += 1,
            Bucket::Unlinked => self.unlinked += 1,
            Bucket::UnknownOutcome => self.unknown_outcome += 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bucket {
    Succeeded,
    Failed,
    Cancelled,
    NonTerminal,
    DeletedJob,
    Unlinked,
    UnknownOutcome,
}

fn level_table(aggregates: &BTreeMap<OrdinalLevel, LevelAgg>) -> Vec<LevelCalibration> {
    LEVELS
        .iter()
        .map(|level| {
            let aggregate = aggregates.get(level).cloned().unwrap_or_default();
            let decided = aggregate.decided();
            LevelCalibration {
                level: *level,
                declared_rank: level.declared_rank(),
                ranked: level.ranked(),
                decisions: aggregate.decisions,
                eligible: decided,
                succeeded: aggregate.succeeded,
                failed: aggregate.failed,
                cancelled: aggregate.cancelled,
                non_terminal: aggregate.non_terminal,
                deleted_job: aggregate.deleted_job,
                unlinked: aggregate.unlinked,
                unknown_outcome: aggregate.unknown_outcome,
                success: ratio(aggregate.succeeded, decided),
                status: CalibrationStatus::of(decided),
                observed_rank: None,
                rank_gap: None,
            }
        })
        .collect()
}

fn stratum(label: String, aggregates: &BTreeMap<OrdinalLevel, LevelAgg>) -> StratumCalibration {
    let levels = level_table(aggregates);
    let decisions = levels.iter().map(|level| level.decisions).sum();
    let succeeded: i64 = levels.iter().map(|level| level.succeeded).sum();
    let eligible: i64 = levels.iter().map(|level| level.eligible).sum();
    StratumCalibration {
        label,
        decisions,
        eligible,
        success: ratio(succeeded, eligible),
        levels,
    }
}

/// Compute the calibration report from records that were already loaded and the
/// jobs they point at. Pure, deterministic and read-only: the same evidence
/// always produces byte-identical output, and nothing here can change a
/// confidence, a route or a job.
pub fn report(
    decisions: &[DecisionRecord],
    jobs: &HashMap<String, JobInfo>,
    now_ms: i64,
) -> CalibrationReport {
    let mut coverage = CalibrationCoverage {
        decisions: decisions.len() as i64,
        ..CalibrationCoverage::default()
    };
    let mut aggregates: BTreeMap<OrdinalLevel, LevelAgg> = BTreeMap::new();
    let mut by_task: BTreeMap<String, BTreeMap<OrdinalLevel, LevelAgg>> = BTreeMap::new();
    let mut by_provider: BTreeMap<String, BTreeMap<OrdinalLevel, LevelAgg>> = BTreeMap::new();

    for record in decisions {
        let Some(level) = OrdinalLevel::parse(&record.confidence) else {
            coverage.invalid_confidence += 1;
            continue;
        };
        coverage.recognized_confidence += 1;

        // The jobs table stays the only authority on whether the linked job
        // still exists and how it ended.
        let job = record.job_id.as_deref().and_then(|job_id| jobs.get(job_id));
        let bucket = match (&record.job_id, job) {
            (None, _) => Bucket::Unlinked,
            (Some(_), None) => Bucket::DeletedJob,
            (Some(_), Some(job)) => match JobOutcome::from_status(&job.status) {
                JobOutcome::Succeeded => Bucket::Succeeded,
                JobOutcome::Failed => Bucket::Failed,
                JobOutcome::Cancelled => Bucket::Cancelled,
                JobOutcome::Queued | JobOutcome::Running => Bucket::NonTerminal,
                JobOutcome::Unknown => Bucket::UnknownOutcome,
            },
        };
        match bucket {
            Bucket::Succeeded => {
                coverage.succeeded += 1;
                coverage.eligible += 1;
            }
            Bucket::Failed => {
                coverage.failed += 1;
                coverage.eligible += 1;
            }
            Bucket::Cancelled => coverage.cancelled += 1,
            Bucket::NonTerminal => coverage.non_terminal += 1,
            Bucket::DeletedJob => coverage.deleted_job += 1,
            Bucket::Unlinked => coverage.unlinked += 1,
            Bucket::UnknownOutcome => coverage.unknown_outcome += 1,
        }

        let aggregate = aggregates.entry(level).or_default();
        aggregate.decisions += 1;
        aggregate.add(bucket);
        let task = by_task
            .entry(record.task_category.clone())
            .or_default()
            .entry(level)
            .or_default();
        task.decisions += 1;
        task.add(bucket);
        if let Some(provider_id) = record
            .selected
            .as_ref()
            .map(|identity| identity.provider_id.clone())
        {
            let provider = by_provider
                .entry(provider_id)
                .or_default()
                .entry(level)
                .or_default();
            provider.decisions += 1;
            provider.add(bucket);
        }
    }

    let mut levels = level_table(&aggregates);
    let ordering = assess_ordering(&mut levels);
    let by_task = by_task
        .into_iter()
        .map(|(label, aggregates)| stratum(label, &aggregates))
        .collect();
    let by_provider = by_provider
        .into_iter()
        .map(|(label, aggregates)| stratum(label, &aggregates))
        .collect();

    let mut notes = vec![
        "Confidence is an ordinal label (high/medium/low/unknown), not a probability: percentage bins, ECE and the Brier score are unavailable by construction.".to_string(),
        "One decision is one prediction; a retried job counts once, so attempts are never double-counted.".to_string(),
        "Cancelled jobs are excluded from the success ratio and counted separately: a cancellation neither confirms nor refutes the prediction.".to_string(),
        "Missing and deleted jobs, unfinished jobs and unknown statuses are excluded and counted; none is treated as a failure.".to_string(),
        "`unknown` confidence is a deliberate level with no ordering claim; it is reported but not ranked.".to_string(),
        format!("Fewer than {MIN_SAMPLE} decided observations is INSUFFICIENT DATA; fewer than {USABLE_SAMPLE} is TENTATIVE."),
        "Task categories and providers are never pooled into one success rate.".to_string(),
        "Descriptive only: no routing, ranking, admission, retry or execution path reads this report.".to_string(),
    ];
    if decisions.is_empty() {
        notes.push("No routing decisions have been recorded yet.".into());
    }
    if coverage.invalid_confidence > 0 {
        notes.push(
            "Stored confidence text that is not a declared label is counted as invalid evidence and excluded."
                .into(),
        );
    }

    CalibrationReport {
        schema_version: CALIBRATION_SCHEMA_VERSION,
        generated_at_ms: now_ms,
        semantics: semantics(),
        coverage,
        levels,
        ordering,
        by_task,
        by_provider,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::JobRoutingLink;
    use crate::routing_feedback::{DecisionSummary, Identity, OutputEvaluation, Selection};

    fn job(job_id: &str, status: &str, attempt_count: u32) -> JobInfo {
        JobInfo {
            job_id: job_id.into(),
            job_type: "image.generate".into(),
            status: status.into(),
            created_at_ms: 1_000,
            updated_at_ms: 2_000,
            started_at_ms: Some(1_100),
            completed_at_ms: Some(1_900),
            progress: 100,
            attempt_count,
            max_attempts: 3,
            error_code: None,
            error_message: None,
            cancellation_requested: false,
            payload_version: 1,
            retryable: false,
            queue_position: None,
            not_before_ms: None,
            resource_admission: None,
            routing_decision: JobRoutingLink::none(),
        }
    }

    fn decision(
        index: usize,
        confidence: &str,
        category: &str,
        job_id: Option<&str>,
    ) -> DecisionRecord {
        DecisionRecord {
            decision_id: format!("0192f1c9-3a2b-7c8d-9e0f-{:012x}", index),
            schema_version: 1,
            decided_at_ms: 1_000 + index as i64,
            task_category: category.into(),
            outcome: "recommended".into(),
            confidence: confidence.into(),
            recommended: Some(Identity {
                provider_id: "local.a1111".into(),
                model_id: Some("sdxl".into()),
            }),
            selected: Some(Identity {
                provider_id: "local.a1111".into(),
                model_id: Some("sdxl".into()),
            }),
            selection: Selection::Recommended,
            job_id: job_id.map(str::to_string),
            job_status: None,
            job_outcome: JobOutcome::Unknown,
            output_evaluation: OutputEvaluation::Unreviewed,
            rating: None,
            feedback_note: None,
            updated_at_ms: 2_000,
            summary: DecisionSummary {
                candidates: vec![Identity {
                    provider_id: "local.a1111".into(),
                    model_id: Some("sdxl".into()),
                }],
                scored: vec![],
                blocked_count: 0,
                reasons: vec![],
                unknowns: vec![],
                snapshot_age_ms: 10,
                snapshot_stale: false,
                snapshot_available: true,
                models_discovered: true,
            },
        }
    }

    /// Build a synthetic dataset: for each level, `succeeded` successes,
    /// `failed` failures, all from text_to_image, each with its own job.
    /// Exactly `succeeded` completions and `failed` failures for one level.
    fn single(
        prefix: &str,
        level_label: &str,
        succeeded: usize,
        failed: usize,
    ) -> (Vec<DecisionRecord>, HashMap<String, JobInfo>) {
        let mut decisions = Vec::new();
        let mut jobs = HashMap::new();
        for index in 0..succeeded + failed {
            let job_id = format!("{prefix}-{index}");
            let status = if index < succeeded {
                "completed"
            } else {
                "failed"
            };
            jobs.insert(job_id.clone(), job(&job_id, status, 1));
            decisions.push(decision(index, level_label, "text_to_image", Some(&job_id)));
        }
        (decisions, jobs)
    }

    fn combine(
        parts: Vec<(Vec<DecisionRecord>, HashMap<String, JobInfo>)>,
    ) -> (Vec<DecisionRecord>, HashMap<String, JobInfo>) {
        let mut decisions = Vec::new();
        let mut jobs = HashMap::new();
        for (part_decisions, part_jobs) in parts {
            decisions.extend(part_decisions);
            jobs.extend(part_jobs);
        }
        (decisions, jobs)
    }

    fn dataset(rows: &[(&str, usize)]) -> (Vec<DecisionRecord>, HashMap<String, JobInfo>) {
        let mut decisions = Vec::new();
        let mut jobs = HashMap::new();
        let mut index = 0usize;
        for (level, succeeded) in rows {
            for position in 0..10 {
                let index_now = index;
                index += 1;
                let job_id = format!("job-{index_now}");
                let status = if position < *succeeded {
                    "completed"
                } else {
                    "failed"
                };
                jobs.insert(job_id.clone(), job(&job_id, status, 1));
                decisions.push(decision(index_now, level, "text_to_image", Some(&job_id)));
            }
        }
        (decisions, jobs)
    }

    fn level(report: &CalibrationReport, level: OrdinalLevel) -> &LevelCalibration {
        report
            .levels
            .iter()
            .find(|entry| entry.level == level)
            .unwrap()
    }

    #[test]
    fn only_the_four_declared_labels_are_recognised() {
        for label in ["high", "medium", "low", "unknown"] {
            assert!(OrdinalLevel::parse(label).is_some(), "{label}");
        }
        for label in ["High", "HIGH", "0.85", "85", "", "certain", " none"] {
            assert!(OrdinalLevel::parse(label).is_none(), "{label}");
        }
        assert_eq!(
            LEVELS.map(OrdinalLevel::as_str),
            ["high", "medium", "low", "unknown"]
        );
        assert_eq!(OrdinalLevel::High.declared_rank(), 3);
        assert_eq!(OrdinalLevel::Unknown.declared_rank(), 0);
        assert!(!OrdinalLevel::Unknown.ranked());
    }

    #[test]
    fn semantics_state_ordinal_and_refuse_probability_metrics() {
        let semantics = semantics();
        assert_eq!(semantics.scale, ConfidenceScale::Ordinal);
        assert!(!semantics.probabilistic);
        assert!(!semantics.comparable_across_tasks);
        assert!(!semantics.numeric_bins.available);
        assert!(!semantics.expected_calibration_error.available);
        assert!(!semantics.brier_score.available);
        assert!(semantics.numeric_bins.reason.contains("No numeric"));
        assert!(
            semantics
                .expected_calibration_error
                .reason
                .contains("probability")
        );
        assert!(semantics.brier_score.reason.contains("fabricate"));
    }

    #[test]
    fn empty_evidence_reports_every_level_as_empty_and_unavailable() {
        let report = super::report(&[], &HashMap::new(), 5_000);
        assert_eq!(report.coverage.decisions, 0);
        assert_eq!(report.levels.len(), 4);
        for level in &report.levels {
            assert_eq!(level.decisions, 0);
            assert_eq!(level.success.percent, None, "0 of 0 is not 0 %");
            assert_eq!(level.status, CalibrationStatus::Unavailable);
        }
        assert_eq!(report.ordering.verdict, OrderingVerdict::Unavailable);
        assert!(report.by_task.is_empty());
        assert!(report.by_provider.is_empty());
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("No routing decisions"))
        );
    }

    #[test]
    fn success_rate_uses_decided_jobs_only() {
        let (decisions, jobs) = dataset(&[("high", 8)]);
        let report = super::report(&decisions, &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.decisions, 10);
        assert_eq!(high.succeeded, 8);
        assert_eq!(high.failed, 2);
        assert_eq!(high.eligible, 10);
        assert_eq!(high.success.numerator, 8);
        assert_eq!(high.success.denominator, 10);
        assert_eq!(high.success.percent, Some(80));
        assert_eq!(high.status, CalibrationStatus::Tentative);
    }

    #[test]
    fn success_rate_is_not_a_relative_percentage() {
        // 8 successes in 10 and 4 in 5 are the same rate; the ratio must keep
        // its own numerator and denominator rather than a bare number.
        let (decisions, jobs) = dataset(&[("high", 8)]);
        let report = super::report(&decisions, &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.success.numerator, 8);
        assert_eq!(high.success.denominator, 10);
        assert_eq!(high.success.percent, Some(80));
        assert_eq!(high.rank_gap, None, "a single level has no rank gap");
    }

    #[test]
    fn sample_thresholds_are_centralised_and_escalate() {
        assert_eq!(CalibrationStatus::of(0), CalibrationStatus::Unavailable);
        assert_eq!(
            CalibrationStatus::of(MIN_SAMPLE - 1),
            CalibrationStatus::InsufficientData
        );
        assert_eq!(
            CalibrationStatus::of(MIN_SAMPLE),
            CalibrationStatus::Tentative
        );
        assert_eq!(
            CalibrationStatus::of(USABLE_SAMPLE - 1),
            CalibrationStatus::Tentative
        );
        assert_eq!(
            CalibrationStatus::of(USABLE_SAMPLE),
            CalibrationStatus::Measured
        );
    }

    #[test]
    fn tiny_samples_are_never_called_calibrated() {
        let (decisions, jobs) = single("tiny", "high", 1, 2);
        let report = super::report(&decisions, &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.success.percent, Some(33));
        assert_eq!(high.status, CalibrationStatus::InsufficientData);
        assert_eq!(high.observed_rank, None, "one small sample is not a rank");
        assert_eq!(report.ordering.verdict, OrderingVerdict::InsufficientData);
        assert!(
            report
                .ordering
                .pairs
                .iter()
                .all(|pair| pair.verdict == PairVerdict::Inconclusive)
        );
    }

    #[test]
    fn missing_outcomes_are_counted_not_failed() {
        let decisions = vec![
            decision(0, "high", "text_to_image", None),
            decision(1, "high", "text_to_image", None),
        ];
        let report = super::report(&decisions, &HashMap::new(), 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.unlinked, 2);
        assert_eq!(high.failed, 0);
        assert_eq!(high.success.denominator, 0);
        assert_eq!(report.coverage.unlinked, 2);
        assert!(report.coverage.reconciles());
    }

    #[test]
    fn deleted_jobs_and_unfinished_jobs_are_excluded_and_counted() {
        let mut jobs = HashMap::new();
        jobs.insert("job-2".to_string(), job("job-2", "running", 1));
        jobs.insert("job-3".to_string(), job("job-3", "queued", 1));
        let decisions = vec![
            decision(0, "medium", "text_to_image", Some("gone")),
            decision(1, "medium", "text_to_image", Some("job-2")),
            decision(2, "medium", "text_to_image", Some("job-3")),
        ];
        let report = super::report(&decisions, &jobs, 5_000);
        let medium = level(&report, OrdinalLevel::Medium);
        assert_eq!(medium.deleted_job, 1);
        assert_eq!(medium.non_terminal, 2);
        assert_eq!(medium.failed, 0, "a running job is not a failure");
        assert_eq!(report.coverage.deleted_job, 1);
        assert_eq!(report.coverage.non_terminal, 2);
        assert!(report.coverage.reconciles());
    }

    #[test]
    fn unknown_job_status_is_unknown_not_a_failure() {
        let mut jobs = HashMap::new();
        jobs.insert("job-0".to_string(), job("job-0", "mystery", 1));
        let decisions = vec![decision(0, "low", "text_to_image", Some("job-0"))];
        let report = super::report(&decisions, &jobs, 5_000);
        let low = level(&report, OrdinalLevel::Low);
        assert_eq!(low.unknown_outcome, 1);
        assert_eq!(low.failed, 0);
        assert_eq!(report.coverage.unknown_outcome, 1);
        assert!(report.coverage.reconciles());
    }

    #[test]
    fn cancellation_is_excluded_from_the_ratio() {
        let mut jobs = HashMap::new();
        jobs.insert("job-0".to_string(), job("job-0", "cancelled", 1));
        jobs.insert("job-1".to_string(), job("job-1", "completed", 1));
        let decisions = vec![
            decision(0, "high", "text_to_image", Some("job-0")),
            decision(1, "high", "text_to_image", Some("job-1")),
        ];
        let report = super::report(&decisions, &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.cancelled, 1);
        assert_eq!(high.success.numerator, 1);
        assert_eq!(
            high.success.denominator, 1,
            "the cancellation is not a failure"
        );
        assert_eq!(report.coverage.cancelled, 1);
        assert!(report.coverage.reconciles());
    }

    #[test]
    fn invalid_confidence_text_is_invalid_evidence() {
        let mut jobs = HashMap::new();
        jobs.insert("job-0".to_string(), job("job-0", "completed", 1));
        let decisions = vec![decision(0, "0.91", "text_to_image", Some("job-0"))];
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(report.coverage.invalid_confidence, 1);
        assert_eq!(report.coverage.eligible, 0);
        assert_eq!(report.coverage.recognized_confidence, 0);
        assert!(report.levels.iter().all(|level| level.decisions == 0));
        assert!(report.coverage.reconciles());
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("invalid evidence"))
        );
    }

    #[test]
    fn unknown_confidence_is_a_reported_level_without_an_ordering_claim() {
        let mut jobs = HashMap::new();
        jobs.insert("job-0".to_string(), job("job-0", "completed", 1));
        let decisions = vec![decision(0, "unknown", "text_to_image", Some("job-0"))];
        let report = super::report(&decisions, &jobs, 5_000);
        let unknown = level(&report, OrdinalLevel::Unknown);
        assert_eq!(unknown.decisions, 1);
        assert_eq!(unknown.succeeded, 1);
        assert!(!unknown.ranked);
        assert_eq!(unknown.observed_rank, None);
        assert_eq!(report.ordering.verdict, OrderingVerdict::Unavailable);
        assert!(report.coverage.reconciles());
    }

    #[test]
    fn coverage_reconciles_every_exclusion() {
        let mut jobs = HashMap::new();
        jobs.insert("job-1".to_string(), job("job-1", "completed", 1));
        jobs.insert("job-2".to_string(), job("job-2", "failed", 1));
        jobs.insert("job-3".to_string(), job("job-3", "running", 1));
        jobs.insert("job-4".to_string(), job("job-4", "cancelled", 1));
        jobs.insert("job-5".to_string(), job("job-5", "mystery", 1));
        let decisions = vec![
            decision(0, "high", "text_to_image", None),
            decision(1, "high", "text_to_image", Some("gone")),
            decision(2, "high", "text_to_image", Some("job-1")),
            decision(3, "medium", "text_to_image", Some("job-2")),
            decision(4, "medium", "text_to_image", Some("job-3")),
            decision(5, "low", "text_to_image", Some("job-4")),
            decision(6, "low", "text_to_image", Some("job-5")),
            decision(7, "certain", "text_to_image", Some("job-1")),
        ];
        let report = super::report(&decisions, &jobs, 5_000);
        let coverage = &report.coverage;
        assert_eq!(coverage.decisions, 8);
        assert_eq!(coverage.invalid_confidence, 1);
        assert_eq!(coverage.unlinked, 1);
        assert_eq!(coverage.deleted_job, 1);
        assert_eq!(coverage.non_terminal, 1);
        assert_eq!(coverage.cancelled, 1);
        assert_eq!(coverage.unknown_outcome, 1);
        assert_eq!(coverage.eligible, 2);
        assert_eq!(coverage.succeeded, 1);
        assert_eq!(coverage.failed, 1);
        assert!(coverage.reconciles());
        let per_level_decisions: i64 = report.levels.iter().map(|level| level.decisions).sum();
        assert_eq!(per_level_decisions, coverage.recognized_confidence);
    }

    #[test]
    fn retries_never_multiply_the_prediction() {
        let mut jobs = HashMap::new();
        jobs.insert("job-0".to_string(), job("job-0", "completed", 4));
        let decisions = vec![decision(0, "high", "text_to_image", Some("job-0"))];
        let report = super::report(&decisions, &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.decisions, 1);
        assert_eq!(high.eligible, 1);
        assert_eq!(report.coverage.eligible, 1);
        assert_eq!(report.coverage.decisions, 1);
    }

    #[test]
    fn the_final_job_status_is_the_selected_outcome() {
        let mut jobs = HashMap::new();
        jobs.insert("job-0".to_string(), job("job-0", "failed", 3));
        let mut record = decision(0, "high", "text_to_image", Some("job-0"));
        record.job_outcome = JobOutcome::Succeeded; // stale cache must not win
        let report = super::report(&[record], &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.failed, 1);
        assert_eq!(high.succeeded, 0);
    }

    #[test]
    fn an_ordering_that_separates_in_the_claimed_direction_is_consistent() {
        let (decisions, jobs) = dataset(&[("high", 9), ("medium", 6), ("low", 2)]);
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(report.ordering.verdict, OrderingVerdict::Consistent);
        assert!(
            report
                .ordering
                .pairs
                .iter()
                .all(|pair| pair.verdict == PairVerdict::Supports)
        );
        let high = level(&report, OrdinalLevel::High);
        let medium = level(&report, OrdinalLevel::Medium);
        let low = level(&report, OrdinalLevel::Low);
        assert_eq!(high.observed_rank, Some(1));
        assert_eq!(medium.observed_rank, Some(2));
        assert_eq!(low.observed_rank, Some(3));
        assert_eq!(high.rank_gap, Some(-2));
        assert_eq!(low.rank_gap, Some(2));
    }

    #[test]
    fn a_lower_level_beating_a_higher_one_contradicts_the_ordering() {
        let (decisions, jobs) = dataset(&[("high", 3), ("medium", 6), ("low", 8)]);
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(report.ordering.verdict, OrderingVerdict::Contradicted);
        assert!(report.ordering.reason.contains("lower-ranked"));
        let pair = report
            .ordering
            .pairs
            .iter()
            .find(|pair| pair.higher == OrdinalLevel::High && pair.lower == OrdinalLevel::Low)
            .unwrap();
        assert_eq!(pair.verdict, PairVerdict::Contradicts);
    }

    #[test]
    fn identical_rates_do_not_separate() {
        let (decisions, jobs) = dataset(&[("high", 5), ("medium", 5), ("low", 5)]);
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(report.ordering.verdict, OrderingVerdict::NotDiscriminating);
        assert!(
            report
                .ordering
                .pairs
                .iter()
                .all(|pair| pair.verdict == PairVerdict::NoSeparation)
        );
        assert!(report.ordering.reason.contains("do not separate outcomes"));
    }

    #[test]
    fn mixed_evidence_is_partially_consistent() {
        let (decisions, jobs) = dataset(&[("high", 9), ("medium", 3), ("low", 3)]);
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(
            report.ordering.verdict,
            OrderingVerdict::PartiallyConsistent
        );
    }

    #[test]
    fn ties_share_a_rank() {
        let (decisions, jobs) = combine(vec![
            single("h", "high", 7, 3),
            single("m", "medium", 7, 3),
            single("l", "low", 1, 9),
        ]);
        let report = super::report(&decisions, &jobs, 5_000);
        // high and medium tie at 70 % and share rank 1; low ranks second.
        assert_eq!(level(&report, OrdinalLevel::High).observed_rank, Some(1));
        assert_eq!(level(&report, OrdinalLevel::Medium).observed_rank, Some(1));
        assert_eq!(level(&report, OrdinalLevel::Low).observed_rank, Some(2));
        assert_eq!(level(&report, OrdinalLevel::High).rank_gap, Some(-2));
        assert_eq!(
            report.ordering.verdict,
            OrderingVerdict::PartiallyConsistent
        );
    }

    #[test]
    fn undersampled_levels_are_not_ranked() {
        let (decisions, jobs) = combine(vec![single("h", "high", 8, 2), single("l", "low", 1, 3)]);
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(level(&report, OrdinalLevel::High).observed_rank, None);
        assert_eq!(level(&report, OrdinalLevel::Low).observed_rank, None);
        assert_eq!(level(&report, OrdinalLevel::High).rank_gap, None);
        assert_eq!(report.ordering.verdict, OrderingVerdict::InsufficientData);
    }

    #[test]
    fn strata_are_never_pooled() {
        let mut jobs = HashMap::new();
        let mut decisions = Vec::new();
        for index in 0..8 {
            let job_id = format!("image-{index}");
            jobs.insert(job_id.clone(), job(&job_id, "completed", 1));
            decisions.push(decision(index, "high", "text_to_image", Some(&job_id)));
        }
        for index in 8..16 {
            let job_id = format!("mesh-{index}");
            jobs.insert(job_id.clone(), job(&job_id, "failed", 1));
            decisions.push(decision(index, "high", "mesh_processing", Some(&job_id)));
        }
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(report.by_task.len(), 2);
        let image = report
            .by_task
            .iter()
            .find(|stratum| stratum.label == "text_to_image")
            .unwrap();
        let mesh = report
            .by_task
            .iter()
            .find(|stratum| stratum.label == "mesh_processing")
            .unwrap();
        assert_eq!(image.success.percent, Some(100));
        assert_eq!(mesh.success.percent, Some(0));
        assert_eq!(level(&report, OrdinalLevel::High).success.percent, Some(50));
        assert_eq!(image.levels.len(), 4);
    }

    #[test]
    fn provider_strata_and_sufficiency_are_reported_separately() {
        let mut jobs = HashMap::new();
        let mut decisions = Vec::new();
        for index in 0..6 {
            let job_id = format!("a-{index}");
            jobs.insert(job_id.clone(), job(&job_id, "completed", 1));
            decisions.push(decision(index, "high", "text_to_image", Some(&job_id)));
        }
        for index in 6..8 {
            let job_id = format!("b-{index}");
            jobs.insert(job_id.clone(), job(&job_id, "failed", 1));
            let mut record = decision(index, "high", "text_to_image", Some(&job_id));
            record.selected = Some(Identity {
                provider_id: "remote.openrouter".into(),
                model_id: Some("flux".into()),
            });
            decisions.push(record);
        }
        let report = super::report(&decisions, &jobs, 5_000);
        assert_eq!(report.by_provider.len(), 2);
        let local = report
            .by_provider
            .iter()
            .find(|stratum| stratum.label == "local.a1111")
            .unwrap();
        assert_eq!(local.success.percent, Some(100));
        assert_eq!(local.levels[0].status, CalibrationStatus::Tentative);
        let remote = report
            .by_provider
            .iter()
            .find(|stratum| stratum.label == "remote.openrouter")
            .unwrap();
        assert_eq!(remote.success.percent, Some(0));
        assert_eq!(
            remote.levels[0].status,
            CalibrationStatus::InsufficientData,
            "two observations are not a provider verdict"
        );
    }

    #[test]
    fn aggregation_is_deterministic() {
        let (decisions, jobs) = dataset(&[("high", 7), ("medium", 5), ("low", 2), ("unknown", 3)]);
        let first = super::report(&decisions, &jobs, 9_000);
        let second = super::report(&decisions, &jobs, 9_000);
        assert_eq!(first, second);
        let serialized_a = serde_json::to_string(&first).unwrap();
        let serialized_b = serde_json::to_string(&second).unwrap();
        assert_eq!(serialized_a, serialized_b);
    }

    #[test]
    fn large_datasets_stay_exact() {
        let mut jobs = HashMap::new();
        let mut decisions = Vec::new();
        for index in 0..4_000 {
            let job_id = format!("bulk-{index}");
            let status = if index % 4 == 0 {
                "failed"
            } else {
                "completed"
            };
            jobs.insert(job_id.clone(), job(&job_id, status, 2));
            decisions.push(decision(index, "high", "text_to_image", Some(&job_id)));
        }
        let report = super::report(&decisions, &jobs, 5_000);
        let high = level(&report, OrdinalLevel::High);
        assert_eq!(high.eligible, 4_000);
        assert_eq!(high.succeeded, 3_000);
        assert_eq!(high.failed, 1_000);
        assert_eq!(high.success.percent, Some(75));
        assert_eq!(high.status, CalibrationStatus::Measured);
        assert!(report.coverage.reconciles());
    }

    #[test]
    fn rate_comparison_cannot_overflow() {
        let huge = Ratio {
            numerator: i64::MAX,
            denominator: i64::MAX,
            percent: Some(100),
            level: crate::routing_feedback::EvidenceLevel::Usable,
        };
        let tiny = Ratio {
            numerator: 1,
            denominator: i64::MAX,
            percent: Some(0),
            level: crate::routing_feedback::EvidenceLevel::Usable,
        };
        assert_eq!(compare_rates(&huge, &tiny), std::cmp::Ordering::Greater);
        assert_eq!(compare_rates(&tiny, &huge), std::cmp::Ordering::Less);
        assert_eq!(compare_rates(&huge, &huge), std::cmp::Ordering::Equal);
    }

    #[test]
    fn computing_the_report_changes_nothing() {
        let (decisions, jobs) = dataset(&[("high", 6), ("medium", 4), ("low", 1)]);
        let decisions_before = decisions.clone();
        let jobs_before = jobs.clone();
        let _ = super::report(&decisions, &jobs, 5_000);
        assert_eq!(decisions, decisions_before, "evidence must be untouched");
        assert_eq!(jobs, jobs_before, "job state must be untouched");
    }

    #[test]
    fn the_report_carries_no_prompt_or_identifier_payload() {
        let (decisions, jobs) = dataset(&[("high", 8)]);
        let report = super::report(&decisions, &jobs, 5_000);
        let json = serde_json::to_string(&report).unwrap();
        for forbidden in [
            "prompt", "apiKey", "api_key", "token", "secret", "password", "C:\\\\",
        ] {
            assert!(!json.contains(forbidden), "report leaked {forbidden}");
        }
        assert!(json.contains("\"scale\":\"ordinal\""));
        assert!(json.contains("\"probabilistic\":false"));
    }

    #[test]
    fn the_report_states_that_it_is_descriptive_only() {
        let (decisions, jobs) = dataset(&[("high", 8)]);
        let report = super::report(&decisions, &jobs, 5_000);
        assert!(
            report.notes.iter().any(
                |note| note.contains("no routing, ranking, admission, retry or execution path")
            )
        );
        assert_eq!(report.schema_version, CALIBRATION_SCHEMA_VERSION);
        assert_eq!(report.generated_at_ms, 5_000);
    }
}
