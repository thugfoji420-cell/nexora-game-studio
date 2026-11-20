//! Phase 2A.20 — offline replay of recorded routing decisions.
//!
//! Replay answers one narrow question, as honestly as the recorded data allows:
//! **does each stored conclusion follow from the evidence that was stored with
//! it?** It never re-runs the router, because the inputs the router used were
//! never persisted.
//!
//! ## What replay is, and what it is not
//!
//! A routing decision is computed by [`crate::routing::recommend`] from the task
//! classification, the task requirements and the routing facts. Only a bounded
//! summary of that computation is stored
//! ([`crate::routing_feedback::DecisionSummary`]): the candidate identities, the
//! blocked-candidate count, the reasons, the unknowns and four freshness flags.
//! The requirements, the provider facts (enabled, remote, eligibility,
//! availability, capability status), the model compatibility evidence, the
//! admission verdicts and the candidate scores are **not** stored.
//!
//! Therefore:
//!
//! * [`ReplayModeId::RouteRederivation`] is reported as **not performed**. Calling
//!   the record-level check below a "reproduction of the decision" would claim a
//!   re-derivation that never happened, so the two are kept apart by name.
//! * [`ReplayModeId::RecordedDecisionAudit`] is performed. It evaluates the
//!   invariants that [`crate::routing::recommend`] guarantees and that the stored
//!   fields can therefore still test: whether a claimed recommendation was
//!   recorded, whether an abstention carries a recommendation, whether the
//!   confidence matches the outcome, whether the selected candidate is one of the
//!   recorded candidates, and so on. Each check cites the rule it tests.
//! * The ranking itself is [`ReplayCheckVerdict::Unverifiable`] for every
//!   decision that claims a recommendation, because the scores behind the order
//!   were never stored. That is why a decision with a recommendation is
//!   [`ReplayIntegrity::PartiallyReplayable`] and never "fully replayed".
//!
//! ## Read-only by construction
//!
//! [`report`] is a pure function over records the caller already loaded. It
//! issues no query, mutates no evidence, performs no network, GPU, inference or
//! engine work, writes no replay artifact and is not read by any routing,
//! ranking, admission, retry, confidence or execution path. Its output cannot
//! become training data or operational feedback: nothing consumes it except the
//! quality report the UI reads.
//!
//! ## Missing evidence is not a failure
//!
//! A decision with no linked job, a deleted job, an unfinished job, an
//! unrecognised status or a cancellation reports its outcome as unavailable and
//! is counted separately from succeeded/failed. Missing evidence that a
//! conclusion depends on makes a decision [`ReplayIntegrity::NotReplayable`]; it
//! is never scored as a wrong decision. No reproduction rate is computed: every
//! decision whose evidence was sufficient reproduced its recorded conclusion, so
//! a percentage would describe the record set rather than the Brain.
//!
//! ## Determinism
//!
//! The digest is computed over the evaluations sorted by `(decided_at_ms,
//! decision_id)`, so identical evidence always produces an identical digest no
//! matter what order the rows arrive in. [`report`] evaluates the snapshot twice
//! from opposite orders and compares the digests, which is what
//! [`ReplayReport::deterministic`] reports. This proves the evaluation carries no
//! cross-record state and no map-iteration dependence; it does not claim that a
//! future version of this module would produce the same digest.

use crate::jobs::JobInfo;
use crate::routing_feedback::{
    DecisionRecord, JobOutcome, ROUTING_FEEDBACK_SCHEMA_VERSION, Selection,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const REPLAY_SCHEMA_VERSION: u32 = 1;

/// How many per-decision evaluations are returned in the payload. The counts in
/// [`ReplayCoverage`] always cover every decision; the cap only bounds the list.
pub const DETAIL_LIMIT: usize = 200;

/// Every outcome [`crate::routing::recommend`] can produce. Anything else is
/// invalid evidence and is never coerced into one of these.
pub const OUTCOMES: [&str; 8] = [
    "recommended",
    "multiple_suitable_candidates",
    "needs_user_choice",
    "needs_more_information",
    "needs_review",
    "no_compatible_provider",
    "resource_blocked",
    "unsupported_task",
];

/// Every confidence label [`crate::routing::Confidence`] can produce.
pub const CONFIDENCES: [&str; 4] = ["high", "medium", "low", "unknown"];

// ---------------------------------------------------------------------------
// Modes
// ---------------------------------------------------------------------------

/// The replay capabilities, each declared whether or not it is supported.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayModeId {
    /// Re-evaluate a recorded decision against the evidence stored with it.
    RecordedDecisionAudit,
    /// Match each decision to the final observed outcome of its linked job.
    OutcomeReconciliation,
    /// Prove the same evidence produces the same result.
    Determinism,
    /// Report which decisions have enough evidence to be evaluated at all.
    EvidenceCompleteness,
    /// Compare two stored replay runs.
    RunComparison,
    /// Re-run [`crate::routing::recommend`] from the original inputs.
    RouteRederivation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayMode {
    pub mode: ReplayModeId,
    pub performed: bool,
    /// Always populated: for a performed mode what it does, for a skipped mode
    /// exactly what would be needed for it to be honest.
    pub reason: String,
}

pub fn modes() -> Vec<ReplayMode> {
    vec![
        ReplayMode {
            mode: ReplayModeId::RecordedDecisionAudit,
            performed: true,
            reason: "Each stored decision is re-evaluated against the evidence stored with it: outcome, confidence, candidate identities, blocked count, reasons and selection attribution. This tests the record's internal consistency, not the ranking.".into(),
        },
        ReplayMode {
            mode: ReplayModeId::OutcomeReconciliation,
            performed: true,
            reason: "Each decision is matched to its linked job row and reported as succeeded, failed, cancelled, pending, unlinked, deleted or unknown. A missing outcome stays missing; it is never counted as a failure.".into(),
        },
        ReplayMode {
            mode: ReplayModeId::Determinism,
            performed: true,
            reason: "The snapshot is evaluated twice from opposite row orders and the two digests are compared, so a dependence on input order or on shared mutable state would be visible.".into(),
        },
        ReplayMode {
            mode: ReplayModeId::EvidenceCompleteness,
            performed: true,
            reason: "Each decision is classified replayable, partially replayable, not replayable or invalid evidence, and every classification lists the checks that produced it.".into(),
        },
        ReplayMode {
            mode: ReplayModeId::RunComparison,
            performed: false,
            reason: "Replay is a pure function of the snapshot read in this run and deliberately stores no artifact, so there is no earlier stored run to compare against. Comparing a replay with the live data it was computed from would compare identical inputs.".into(),
        },
        ReplayMode {
            mode: ReplayModeId::RouteRederivation,
            performed: false,
            reason: "routing::recommend needs the task requirements, provider facts (enabled, remote, eligibility, availability, capability status), model compatibility evidence, admission verdicts and candidate scores. Only candidate identities, the blocked count, reasons, unknowns and freshness flags were stored, so the ranking cannot be recomputed without inventing its inputs.".into(),
        },
    ]
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// One invariant of [`crate::routing::recommend`] that the stored fields can
/// still test.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCheckId {
    /// The record was written by a schema version this module defines.
    SchemaVersionSupported,
    /// The stored outcome is one of the eight declared outcomes.
    RecordedOutcomeRecognized,
    /// The stored confidence is one of the four declared labels.
    RecordedConfidenceRecognized,
    /// `task_category` is `unknown` exactly when the outcome is
    /// `needs_more_information`.
    TaskCategoryConsistency,
    /// A recommending outcome stored a recommended identity; an abstaining one
    /// stored none.
    RecommendationPresence,
    /// A recommending outcome stored a candidate snapshot; an abstaining one
    /// stored none.
    CandidateSnapshotPresence,
    /// The recommended identity equals the first stored candidate, because the
    /// summary always writes the recommendation first.
    RecommendedIdentityMatchesSnapshot,
    /// A recommending outcome never records `unknown` confidence; an abstaining
    /// one always does.
    ConfidenceMatchesOutcome,
    /// A tied ranking is stored as `needs_user_choice` with `low` confidence.
    UserChoiceConfidenceLow,
    /// `resource_blocked` recorded at least one blocked candidate.
    BlockedCandidateEvidence,
    /// Every outcome carries at least one reason.
    ReasonsRecorded,
    /// A recorded candidate choice names a candidate that was on the record.
    SelectionAttribution,
    /// The ranking order could be re-derived from the recorded evidence.
    RankingReproducible,
}

impl ReplayCheckId {
    pub fn as_str(self) -> &'static str {
        match self {
            ReplayCheckId::SchemaVersionSupported => "schema_version_supported",
            ReplayCheckId::RecordedOutcomeRecognized => "recorded_outcome_recognized",
            ReplayCheckId::RecordedConfidenceRecognized => "recorded_confidence_recognized",
            ReplayCheckId::TaskCategoryConsistency => "task_category_consistency",
            ReplayCheckId::RecommendationPresence => "recommendation_presence",
            ReplayCheckId::CandidateSnapshotPresence => "candidate_snapshot_presence",
            ReplayCheckId::RecommendedIdentityMatchesSnapshot => {
                "recommended_identity_matches_snapshot"
            }
            ReplayCheckId::ConfidenceMatchesOutcome => "confidence_matches_outcome",
            ReplayCheckId::UserChoiceConfidenceLow => "user_choice_confidence_low",
            ReplayCheckId::BlockedCandidateEvidence => "blocked_candidate_evidence",
            ReplayCheckId::ReasonsRecorded => "reasons_recorded",
            ReplayCheckId::SelectionAttribution => "selection_attribution",
            ReplayCheckId::RankingReproducible => "ranking_reproducible",
        }
    }

    /// Human wording for the finding lines, so a reader sees the rule and not a
    /// field path.
    pub fn label(self) -> &'static str {
        match self {
            ReplayCheckId::SchemaVersionSupported => "record schema",
            ReplayCheckId::RecordedOutcomeRecognized => "recorded outcome",
            ReplayCheckId::RecordedConfidenceRecognized => "recorded confidence",
            ReplayCheckId::TaskCategoryConsistency => "task category",
            ReplayCheckId::RecommendationPresence => "recommendation presence",
            ReplayCheckId::CandidateSnapshotPresence => "candidate snapshot",
            ReplayCheckId::RecommendedIdentityMatchesSnapshot => "recommended identity",
            ReplayCheckId::ConfidenceMatchesOutcome => "confidence vs outcome",
            ReplayCheckId::UserChoiceConfidenceLow => "tied ranking confidence",
            ReplayCheckId::BlockedCandidateEvidence => "blocked candidates",
            ReplayCheckId::ReasonsRecorded => "recorded reasons",
            ReplayCheckId::SelectionAttribution => "selection attribution",
            ReplayCheckId::RankingReproducible => "ranking",
        }
    }
}

/// The result of one check. The five non-passing verdicts are distinct on
/// purpose: missing evidence, a contradicted record and an unreadable value are
/// different facts and must not collapse into "failed".
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCheckVerdict {
    /// The recorded evidence satisfies the rule.
    Holds,
    /// The recorded evidence contradicts the recorded conclusion.
    Violated,
    /// The evidence the rule needs was not stored with the decision.
    Missing,
    /// A stored value is not one of the declared values.
    Invalid,
    /// The rule needs inputs that were never recorded, so it cannot be decided.
    Unverifiable,
    /// The rule does not apply to this outcome.
    NotApplicable,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCheck {
    pub check: ReplayCheckId,
    pub verdict: ReplayCheckVerdict,
    pub detail: String,
}

fn check(
    check: ReplayCheckId,
    verdict: ReplayCheckVerdict,
    detail: impl Into<String>,
) -> ReplayCheck {
    ReplayCheck {
        check,
        verdict,
        detail: detail.into(),
    }
}

// ---------------------------------------------------------------------------
// Per-decision result
// ---------------------------------------------------------------------------

/// How much of a recorded decision could actually be evaluated.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayIntegrity {
    /// Every check the conclusion depends on was decided from recorded evidence
    /// and holds. Only conclusions that claim no ranking can reach this.
    Replayable,
    /// The conclusion holds, but at least one supporting check needs inputs that
    /// were never recorded — for a recommendation, always the ranking.
    PartiallyReplayable,
    /// The conclusion cannot be checked: evidence it depends on is absent.
    NotReplayable,
    /// The record is unreadable or contradicts itself, so it is not usable
    /// evidence at all.
    InvalidEvidence,
}

/// The final observed state of the decision's linked job. A separate axis from
/// [`ReplayIntegrity`]: a decision can be fully evaluable and still have no
/// outcome, and that is not a replay failure.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayOutcomeState {
    Succeeded,
    Failed,
    Cancelled,
    /// Queued or running: no outcome exists yet.
    Pending,
    /// No job was ever linked to the decision.
    Unlinked,
    /// A job was linked but its row no longer exists.
    Deleted,
    /// The job exists but its stored status is not recognised.
    Unknown,
}

impl ReplayOutcomeState {
    pub fn available(self) -> bool {
        matches!(
            self,
            ReplayOutcomeState::Succeeded | ReplayOutcomeState::Failed
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayedDecision {
    pub decision_id: String,
    pub decided_at_ms: i64,
    pub task_category: String,
    pub recorded_outcome: String,
    pub recorded_confidence: String,
    pub integrity: ReplayIntegrity,
    pub outcome_state: ReplayOutcomeState,
    /// The linked job's recorded attempt count, exactly as stored. `None` when
    /// there is no job row. Shown for context only: one decision stays one
    /// observation no matter how many attempts the job used.
    pub attempt_count: Option<u32>,
    pub retried: bool,
    /// Every check, in a fixed order, whether it passed or not.
    pub checks: Vec<ReplayCheck>,
    /// One line per check that did not pass, so the classification always
    /// explains itself.
    pub findings: Vec<String>,
}

impl ReplayedDecision {
    fn findings_of(checks: &[ReplayCheck]) -> Vec<String> {
        checks
            .iter()
            .filter(|check| {
                !matches!(
                    check.verdict,
                    ReplayCheckVerdict::Holds | ReplayCheckVerdict::NotApplicable
                )
            })
            .map(|check| format!("{}: {}", check.check.label(), check.detail))
            .collect()
    }

    fn integrity_of(checks: &[ReplayCheck]) -> ReplayIntegrity {
        let any = |wanted: ReplayCheckVerdict| checks.iter().any(|check| check.verdict == wanted);
        if any(ReplayCheckVerdict::Invalid) || any(ReplayCheckVerdict::Violated) {
            // A record that contradicts itself is not merely incomplete: it is
            // not usable evidence.
            ReplayIntegrity::InvalidEvidence
        } else if any(ReplayCheckVerdict::Missing) {
            ReplayIntegrity::NotReplayable
        } else if any(ReplayCheckVerdict::Unverifiable) {
            ReplayIntegrity::PartiallyReplayable
        } else {
            ReplayIntegrity::Replayable
        }
    }
}

/// Which outcome the record claims, and therefore which evidence it must carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutcomeClass {
    /// `recommended` or `multiple_suitable_candidates`: a candidate was named.
    Recommends,
    /// `needs_user_choice`: a candidate was named but the top two tied.
    TiedChoice,
    /// `needs_review`: candidates were listed but none was recommended.
    AlternativesOnly,
    /// `needs_more_information`, `unsupported_task`, `no_compatible_provider`,
    /// `resource_blocked`: nothing was recommended and no alternative was named.
    Abstains,
}

fn classify_outcome(value: &str) -> Option<OutcomeClass> {
    match value {
        "recommended" | "multiple_suitable_candidates" => Some(OutcomeClass::Recommends),
        "needs_user_choice" => Some(OutcomeClass::TiedChoice),
        "needs_review" => Some(OutcomeClass::AlternativesOnly),
        "needs_more_information"
        | "unsupported_task"
        | "no_compatible_provider"
        | "resource_blocked" => Some(OutcomeClass::Abstains),
        _ => None,
    }
}

impl OutcomeClass {
    fn names_candidate(self) -> bool {
        matches!(self, OutcomeClass::Recommends | OutcomeClass::TiedChoice)
    }

    fn lists_candidates(self) -> bool {
        self.names_candidate() || matches!(self, OutcomeClass::AlternativesOnly)
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

fn outcome_state(job_id: Option<&str>, job: Option<&JobInfo>) -> ReplayOutcomeState {
    if job_id.is_none() {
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

/// Evaluate one stored decision. Pure: it reads the record and its job row and
/// nothing else.
fn evaluate(record: &DecisionRecord, job: Option<&JobInfo>) -> ReplayedDecision {
    let mut checks: Vec<ReplayCheck> = Vec::new();

    let schema_ok = record.schema_version == ROUTING_FEEDBACK_SCHEMA_VERSION;
    checks.push(if schema_ok {
        check(
            ReplayCheckId::SchemaVersionSupported,
            ReplayCheckVerdict::Holds,
            format!("record schema version {}", record.schema_version),
        )
    } else {
        check(
            ReplayCheckId::SchemaVersionSupported,
            ReplayCheckVerdict::Invalid,
            format!(
                "record schema version {} is not defined by this replay, so the stored fields cannot be read with confidence",
                record.schema_version
            ),
        )
    });

    let class = classify_outcome(&record.outcome);
    checks.push(match class {
        Some(_) => check(
            ReplayCheckId::RecordedOutcomeRecognized,
            ReplayCheckVerdict::Holds,
            format!("recorded outcome is `{}`", record.outcome),
        ),
        None => check(
            ReplayCheckId::RecordedOutcomeRecognized,
            ReplayCheckVerdict::Invalid,
            format!(
                "`{}` is not one of the {} outcomes the router produces",
                record.outcome,
                OUTCOMES.len()
            ),
        ),
    });

    let confidence_known = CONFIDENCES.contains(&record.confidence.as_str());
    checks.push(if confidence_known {
        check(
            ReplayCheckId::RecordedConfidenceRecognized,
            ReplayCheckVerdict::Holds,
            format!("recorded confidence is `{}`", record.confidence),
        )
    } else {
        check(
            ReplayCheckId::RecordedConfidenceRecognized,
            ReplayCheckVerdict::Invalid,
            format!(
                "`{}` is not one of the declared confidence labels",
                record.confidence
            ),
        )
    });

    // A decision with no classified category is written with `unknown` and the
    // outcome `needs_more_information`, and nothing else produces either.
    let category_unknown = record.task_category == "unknown";
    let needs_information = record.outcome == "needs_more_information";
    checks.push(if category_unknown == needs_information {
        check(
            ReplayCheckId::TaskCategoryConsistency,
            ReplayCheckVerdict::Holds,
            if category_unknown {
                "no category was classified, which matches `needs_more_information`".to_string()
            } else {
                format!(
                    "recorded category `{}` was classified",
                    record.task_category
                )
            },
        )
    } else {
        check(
            ReplayCheckId::TaskCategoryConsistency,
            ReplayCheckVerdict::Violated,
            if category_unknown {
                format!(
                    "the category was never classified, yet the outcome is `{}`",
                    record.outcome
                )
            } else {
                format!(
                    "a category `{}` was classified, yet the outcome is `needs_more_information`",
                    record.task_category
                )
            },
        )
    });

    let Some(class) = class else {
        // Without a recognised outcome no dependent rule can be evaluated; that
        // is stated per check instead of guessed.
        for check_id in [
            ReplayCheckId::RecommendationPresence,
            ReplayCheckId::CandidateSnapshotPresence,
            ReplayCheckId::RecommendedIdentityMatchesSnapshot,
            ReplayCheckId::ConfidenceMatchesOutcome,
            ReplayCheckId::UserChoiceConfidenceLow,
            ReplayCheckId::BlockedCandidateEvidence,
            ReplayCheckId::ReasonsRecorded,
            ReplayCheckId::SelectionAttribution,
            ReplayCheckId::RankingReproducible,
        ] {
            checks.push(check(
                check_id,
                ReplayCheckVerdict::NotApplicable,
                "the recorded outcome is not a declared value, so this rule has nothing to test",
            ));
        }
        let outcome_state = outcome_state(record.job_id.as_deref(), job);
        let attempt_count = job.map(|job| job.attempt_count);
        return ReplayedDecision {
            decision_id: record.decision_id.clone(),
            decided_at_ms: record.decided_at_ms,
            task_category: record.task_category.clone(),
            recorded_outcome: record.outcome.clone(),
            recorded_confidence: record.confidence.clone(),
            integrity: ReplayedDecision::integrity_of(&checks),
            outcome_state,
            attempt_count,
            retried: attempt_count.is_some_and(|count| count > 1),
            findings: ReplayedDecision::findings_of(&checks),
            checks,
        };
    };

    // A recommendation was claimed but no identity was stored.
    checks.push(match (class.names_candidate(), record.recommended.is_some()) {
        (true, true) => check(
            ReplayCheckId::RecommendationPresence,
            ReplayCheckVerdict::Holds,
            "a recommended candidate was recorded",
        ),
        (true, false) => check(
            ReplayCheckId::RecommendationPresence,
            ReplayCheckVerdict::Missing,
            "the outcome names a recommendation, but no recommended identity was stored with the decision",
        ),
        (false, true) => check(
            ReplayCheckId::RecommendationPresence,
            ReplayCheckVerdict::Violated,
            format!(
                "the outcome `{}` recommends nothing, yet a recommended identity was stored",
                record.outcome
            ),
        ),
        (false, false) => check(
            ReplayCheckId::RecommendationPresence,
            ReplayCheckVerdict::Holds,
            "the outcome recommends nothing and no recommendation was recorded",
        ),
    });

    let candidates = &record.summary.candidates;
    checks.push(match (class.lists_candidates(), candidates.is_empty()) {
        (true, false) => check(
            ReplayCheckId::CandidateSnapshotPresence,
            ReplayCheckVerdict::Holds,
            format!("{} candidate(s) recorded", candidates.len()),
        ),
        (true, true) => check(
            ReplayCheckId::CandidateSnapshotPresence,
            ReplayCheckVerdict::Missing,
            "the outcome lists candidates, but no candidate snapshot was stored with the decision",
        ),
        (false, false) => check(
            ReplayCheckId::CandidateSnapshotPresence,
            ReplayCheckVerdict::Violated,
            format!(
                "the outcome `{}` names no candidate, yet {} candidate(s) were stored",
                record.outcome,
                candidates.len()
            ),
        ),
        (false, true) => check(
            ReplayCheckId::CandidateSnapshotPresence,
            ReplayCheckVerdict::Holds,
            "the outcome names no candidate and none was recorded",
        ),
    });

    // The summary always writes the recommendation first, so a disagreement
    // means the columns and the record describe different decisions.
    checks.push(match (record.recommended.as_ref(), candidates.first()) {
        (Some(recommended), Some(first)) if recommended == first => check(
            ReplayCheckId::RecommendedIdentityMatchesSnapshot,
            ReplayCheckVerdict::Holds,
            format!(
                "the recommended identity {}{} is the first recorded candidate",
                first.provider_id,
                first
                    .model_id
                    .as_deref()
                    .map(|model| format!(" · {model}"))
                    .unwrap_or_else(|| " · model unknown".into())
            ),
        ),
        (Some(recommended), Some(first)) => check(
            ReplayCheckId::RecommendedIdentityMatchesSnapshot,
            ReplayCheckVerdict::Violated,
            format!(
                "the recommended identity {} does not match the first recorded candidate {}",
                recommended.provider_id, first.provider_id
            ),
        ),
        _ => check(
            ReplayCheckId::RecommendedIdentityMatchesSnapshot,
            ReplayCheckVerdict::NotApplicable,
            "there is no recommendation and candidate snapshot to compare",
        ),
    });

    checks.push(if class.names_candidate() {
        if record.confidence == "unknown" {
            check(
                ReplayCheckId::ConfidenceMatchesOutcome,
                ReplayCheckVerdict::Violated,
                format!(
                    "the outcome `{}` names a candidate, but the recorded confidence is `unknown`, which the router never stores for a recommendation",
                    record.outcome
                ),
            )
        } else {
            check(
                ReplayCheckId::ConfidenceMatchesOutcome,
                ReplayCheckVerdict::Holds,
                format!("a recommendation carries the confidence `{}`", record.confidence),
            )
        }
    } else if record.confidence == "unknown" {
        check(
            ReplayCheckId::ConfidenceMatchesOutcome,
            ReplayCheckVerdict::Holds,
            "an outcome that recommends nothing carries `unknown` confidence",
        )
    } else {
        check(
            ReplayCheckId::ConfidenceMatchesOutcome,
            ReplayCheckVerdict::Violated,
            format!(
                "the outcome `{}` recommends nothing, so the confidence should be `unknown`; it is `{}`",
                record.outcome, record.confidence
            ),
        )
    });

    checks.push(if class == OutcomeClass::TiedChoice {
        if record.confidence == "low" {
            check(
                ReplayCheckId::UserChoiceConfidenceLow,
                ReplayCheckVerdict::Holds,
                "a tied ranking is recorded with `low` confidence",
            )
        } else if confidence_known {
            check(
                ReplayCheckId::UserChoiceConfidenceLow,
                ReplayCheckVerdict::Violated,
                format!(
                    "a tied ranking is always recorded with `low` confidence; this record says `{}`",
                    record.confidence
                ),
            )
        } else {
            check(
                ReplayCheckId::UserChoiceConfidenceLow,
                ReplayCheckVerdict::NotApplicable,
                "the stored confidence text is not a declared label",
            )
        }
    } else {
        check(
            ReplayCheckId::UserChoiceConfidenceLow,
            ReplayCheckVerdict::NotApplicable,
            "only a tied ranking is recorded as `needs_user_choice`",
        )
    });

    checks.push(if record.outcome == "resource_blocked" {
        if record.summary.blocked_count > 0 {
            check(
                ReplayCheckId::BlockedCandidateEvidence,
                ReplayCheckVerdict::Holds,
                format!(
                    "{} blocked candidate(s) were recorded; that each was refused by the resource gate is not stored and is not claimed here",
                    record.summary.blocked_count
                ),
            )
        } else {
            check(
                ReplayCheckId::BlockedCandidateEvidence,
                ReplayCheckVerdict::Violated,
                "the outcome says every candidate was refused by the resource gate, but no blocked candidate was recorded",
            )
        }
    } else {
        check(
            ReplayCheckId::BlockedCandidateEvidence,
            ReplayCheckVerdict::NotApplicable,
            "only `resource_blocked` depends on the blocked-candidate count",
        )
    });

    checks.push(if record.summary.reasons.is_empty() {
        check(
            ReplayCheckId::ReasonsRecorded,
            ReplayCheckVerdict::Missing,
            "no reason was stored with the decision, so there is nothing explaining the conclusion",
        )
    } else {
        check(
            ReplayCheckId::ReasonsRecorded,
            ReplayCheckVerdict::Holds,
            format!("{} reason(s) recorded", record.summary.reasons.len()),
        )
    });

    checks.push(match record.selection {
        Selection::Recommended | Selection::Alternative => match record.selected.as_ref() {
            None => check(
                ReplayCheckId::SelectionAttribution,
                ReplayCheckVerdict::Violated,
                "the record says a candidate was chosen, but no selected identity was stored",
            ),
            Some(_) if candidates.is_empty() => check(
                ReplayCheckId::SelectionAttribution,
                ReplayCheckVerdict::NotApplicable,
                "no candidate snapshot was stored to check the chosen identity against",
            ),
            Some(selected) if candidates.contains(selected) => check(
                ReplayCheckId::SelectionAttribution,
                ReplayCheckVerdict::Holds,
                format!(
                    "the chosen identity {} was one of the recorded candidates",
                    selected.provider_id
                ),
            ),
            Some(selected) => check(
                ReplayCheckId::SelectionAttribution,
                ReplayCheckVerdict::Violated,
                format!(
                    "the chosen identity {} is not one of the recorded candidates",
                    selected.provider_id
                ),
            ),
        },
        Selection::None | Selection::Dismissed => check(
            ReplayCheckId::SelectionAttribution,
            ReplayCheckVerdict::Holds,
            "no candidate choice was recorded",
        ),
    });

    checks.push(if class.names_candidate() {
        check(
            ReplayCheckId::RankingReproducible,
            ReplayCheckVerdict::Unverifiable,
            "the candidate scores, admission verdicts and availability stages behind the ranking were not stored, so the order that produced this recommendation cannot be re-derived",
        )
    } else {
        check(
            ReplayCheckId::RankingReproducible,
            ReplayCheckVerdict::NotApplicable,
            "this outcome claims no ranked candidate",
        )
    });

    let state = outcome_state(record.job_id.as_deref(), job);
    let attempt_count = job.map(|job| job.attempt_count);
    let findings = ReplayedDecision::findings_of(&checks);
    let integrity = ReplayedDecision::integrity_of(&checks);
    ReplayedDecision {
        decision_id: record.decision_id.clone(),
        decided_at_ms: record.decided_at_ms,
        task_category: record.task_category.clone(),
        recorded_outcome: record.outcome.clone(),
        recorded_confidence: record.confidence.clone(),
        integrity,
        outcome_state: state,
        attempt_count,
        retried: attempt_count.is_some_and(|count| count > 1),
        checks,
        findings,
    }
}

// ---------------------------------------------------------------------------
// Coverage and report
// ---------------------------------------------------------------------------

/// Every decision lands in exactly one integrity bucket, so the four counts sum
/// to `decisions`. [`ReplayCoverage::reconciles`] asserts it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCoverage {
    pub decisions: i64,
    pub replayable: i64,
    pub partially_replayable: i64,
    pub not_replayable: i64,
    pub invalid_evidence: i64,
}

impl ReplayCoverage {
    pub fn reconciles(&self) -> bool {
        self.decisions
            == self.replayable
                + self.partially_replayable
                + self.not_replayable
                + self.invalid_evidence
    }
}

/// Every check of every decision, so a reader can see how much was actually
/// decided rather than only how many records passed.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCheckCounts {
    pub held: i64,
    pub violated: i64,
    pub missing: i64,
    pub invalid: i64,
    pub unverifiable: i64,
    pub not_applicable: i64,
}

impl ReplayCheckCounts {
    pub fn total(&self) -> i64 {
        self.held
            + self.violated
            + self.missing
            + self.invalid
            + self.unverifiable
            + self.not_applicable
    }
}

/// The observed outcomes of all linked jobs. Independent of the integrity
/// classification: a fully evaluable decision may still have no outcome.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayOutcomes {
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub pending: i64,
    pub unlinked: i64,
    pub deleted: i64,
    pub unknown: i64,
}

impl ReplayOutcomes {
    /// Outcomes that actually settled: succeeded + failed. Cancellations and
    /// missing outcomes are never part of this denominator.
    pub fn decided(&self) -> i64 {
        self.succeeded + self.failed
    }

    pub fn unavailable(&self) -> i64 {
        self.cancelled + self.pending + self.unlinked + self.deleted + self.unknown
    }

    pub fn total(&self) -> i64 {
        self.decided() + self.unavailable()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayReport {
    pub schema_version: u32,
    pub generated_at_ms: i64,
    /// Always true: replay reads records and writes nothing.
    pub read_only: bool,
    /// Always false: no routing, ranking, admission, retry or execution path
    /// reads this report, and no replay result is fed back into the Brain.
    pub live_influence: bool,
    /// Fixed order, one entry per capability, including the ones not performed.
    pub modes: Vec<ReplayMode>,
    pub coverage: ReplayCoverage,
    pub checks: ReplayCheckCounts,
    pub outcomes: ReplayOutcomes,
    /// Hex FNV-1a digest of the per-decision evaluations in canonical order.
    pub digest: String,
    /// True when evaluating the same snapshot from the opposite row order
    /// produced the same digest.
    pub deterministic: bool,
    pub detail_limit: i64,
    /// Evaluated decisions not included in `decisions` because of the cap.
    pub detail_omitted: i64,
    /// Per-decision detail, capped by [`DETAIL_LIMIT`]; the counts above always
    /// cover every decision.
    pub decisions: Vec<ReplayedDecision>,
    pub notes: Vec<String>,
}

fn evaluate_snapshot(
    decisions: &[&DecisionRecord],
    jobs: &HashMap<String, JobInfo>,
) -> Vec<ReplayedDecision> {
    decisions
        .iter()
        .map(|record| {
            let job = record.job_id.as_deref().and_then(|job_id| jobs.get(job_id));
            evaluate(record, job)
        })
        .collect()
}

fn fnv1a(hash: &mut u64, text: &str) {
    for byte in text.as_bytes() {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // A separator, so ("ab", "c") and ("a", "bc") cannot collide.
    *hash ^= 0x1f;
    *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
}

/// The canonical order: timestamp and id are enough for stored records, because
/// `decision_id` is a primary key. The remaining keys only make the order total
/// for a caller that hands over duplicate ids, so the digest can never depend on
/// the order those duplicates arrived in.
fn canonical_order(left: &ReplayedDecision, right: &ReplayedDecision) -> std::cmp::Ordering {
    left.decided_at_ms
        .cmp(&right.decided_at_ms)
        .then_with(|| left.decision_id.cmp(&right.decision_id))
        .then_with(|| left.recorded_outcome.cmp(&right.recorded_outcome))
        .then_with(|| left.recorded_confidence.cmp(&right.recorded_confidence))
        .then_with(|| {
            let sequence = |decision: &ReplayedDecision| {
                decision
                    .checks
                    .iter()
                    .map(|check| {
                        format!("{}={}", check.check.as_str(), verdict_word(check.verdict))
                    })
                    .collect::<Vec<String>>()
                    .join(";")
            };
            sequence(left).cmp(&sequence(right))
        })
}

/// Digest of the evaluations in canonical order. Sorting inside means the same
/// evidence always produces the same digest, whatever order the rows arrived in.
fn digest_of(decisions: &[ReplayedDecision]) -> String {
    let mut ordered: Vec<&ReplayedDecision> = decisions.iter().collect();
    ordered.sort_by(|left, right| canonical_order(left, right));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a(&mut hash, "offline-replay");
    fnv1a(&mut hash, &REPLAY_SCHEMA_VERSION.to_string());
    for decision in ordered {
        fnv1a(&mut hash, &decision.decision_id);
        fnv1a(&mut hash, &decision.decided_at_ms.to_string());
        fnv1a(&mut hash, &decision.task_category);
        fnv1a(&mut hash, &decision.recorded_outcome);
        fnv1a(&mut hash, &decision.recorded_confidence);
        fnv1a(&mut hash, integrity_word(decision.integrity));
        fnv1a(&mut hash, outcome_word(decision.outcome_state));
        for check in &decision.checks {
            fnv1a(&mut hash, check.check.as_str());
            fnv1a(&mut hash, verdict_word(check.verdict));
        }
    }
    format!("{hash:016x}")
}

fn integrity_word(value: ReplayIntegrity) -> &'static str {
    match value {
        ReplayIntegrity::Replayable => "replayable",
        ReplayIntegrity::PartiallyReplayable => "partially_replayable",
        ReplayIntegrity::NotReplayable => "not_replayable",
        ReplayIntegrity::InvalidEvidence => "invalid_evidence",
    }
}

fn outcome_word(value: ReplayOutcomeState) -> &'static str {
    match value {
        ReplayOutcomeState::Succeeded => "succeeded",
        ReplayOutcomeState::Failed => "failed",
        ReplayOutcomeState::Cancelled => "cancelled",
        ReplayOutcomeState::Pending => "pending",
        ReplayOutcomeState::Unlinked => "unlinked",
        ReplayOutcomeState::Deleted => "deleted",
        ReplayOutcomeState::Unknown => "unknown",
    }
}

fn verdict_word(value: ReplayCheckVerdict) -> &'static str {
    match value {
        ReplayCheckVerdict::Holds => "holds",
        ReplayCheckVerdict::Violated => "violated",
        ReplayCheckVerdict::Missing => "missing",
        ReplayCheckVerdict::Invalid => "invalid",
        ReplayCheckVerdict::Unverifiable => "unverifiable",
        ReplayCheckVerdict::NotApplicable => "not_applicable",
    }
}

/// Replay the recorded decisions in this snapshot. Pure and deterministic: the
/// same records and job rows always produce the same report, and nothing is
/// written anywhere.
pub fn report(
    decisions: &[DecisionRecord],
    jobs: &HashMap<String, JobInfo>,
    now_ms: i64,
) -> ReplayReport {
    let mut ordered: Vec<&DecisionRecord> = decisions.iter().collect();
    ordered.sort_by(|left, right| {
        left.decided_at_ms
            .cmp(&right.decided_at_ms)
            .then_with(|| left.decision_id.cmp(&right.decision_id))
    });

    let evaluated = evaluate_snapshot(&ordered, jobs);

    // Determinism: the same snapshot from the opposite order must digest the
    // same. `digest_of` sorts, so this passes only if `evaluate` carries no
    // cross-record state.
    let mut reversed = ordered.clone();
    reversed.reverse();
    let replayed_again = evaluate_snapshot(&reversed, jobs);
    let digest = digest_of(&evaluated);
    let deterministic = digest_of(&replayed_again) == digest;

    let mut coverage = ReplayCoverage::default();
    let mut checks = ReplayCheckCounts::default();
    let mut outcomes = ReplayOutcomes::default();
    for decision in &evaluated {
        coverage.decisions += 1;
        match decision.integrity {
            ReplayIntegrity::Replayable => coverage.replayable += 1,
            ReplayIntegrity::PartiallyReplayable => coverage.partially_replayable += 1,
            ReplayIntegrity::NotReplayable => coverage.not_replayable += 1,
            ReplayIntegrity::InvalidEvidence => coverage.invalid_evidence += 1,
        }
        for entry in &decision.checks {
            match entry.verdict {
                ReplayCheckVerdict::Holds => checks.held += 1,
                ReplayCheckVerdict::Violated => checks.violated += 1,
                ReplayCheckVerdict::Missing => checks.missing += 1,
                ReplayCheckVerdict::Invalid => checks.invalid += 1,
                ReplayCheckVerdict::Unverifiable => checks.unverifiable += 1,
                ReplayCheckVerdict::NotApplicable => checks.not_applicable += 1,
            }
        }
        match decision.outcome_state {
            ReplayOutcomeState::Succeeded => outcomes.succeeded += 1,
            ReplayOutcomeState::Failed => outcomes.failed += 1,
            ReplayOutcomeState::Cancelled => outcomes.cancelled += 1,
            ReplayOutcomeState::Pending => outcomes.pending += 1,
            ReplayOutcomeState::Unlinked => outcomes.unlinked += 1,
            ReplayOutcomeState::Deleted => outcomes.deleted += 1,
            ReplayOutcomeState::Unknown => outcomes.unknown += 1,
        }
    }

    let detail_omitted = evaluated.len().saturating_sub(DETAIL_LIMIT) as i64;
    let detail: Vec<ReplayedDecision> = evaluated.iter().take(DETAIL_LIMIT).cloned().collect();

    let mut notes = vec![
        "Offline replay is read-only: it reads the decision and job rows the quality report already loaded and writes nothing.".to_string(),
        "Full route re-derivation is unavailable. The requirements, provider facts, model evidence, admission verdicts and candidate scores behind each decision were never stored, so replay tests whether each recorded conclusion follows from its recorded evidence — it does not re-run the router.".to_string(),
        "A missing outcome is not a replay failure: unlinked, deleted, unfinished and cancelled jobs are counted apart from succeeded and failed.".to_string(),
        "No reproduction rate is computed. A decision whose evidence was sufficient reproduced its recorded conclusion by construction, so a percentage would describe this record set rather than routing quality; incomplete and invalid records are counted separately and never scored as failures.".to_string(),
        "One decision is one observation: a job that used several attempts is reported with its attempt count for context and is never counted twice.".to_string(),
        "Replay results are informational only. No ranking, admission, retry, confidence, scheduling or execution path reads them, and they never become training data.".to_string(),
    ];
    if evaluated.is_empty() {
        notes.push(
            "No routing decisions have been recorded yet, so there is nothing to replay.".into(),
        );
    }
    if coverage.invalid_evidence > 0 {
        notes.push(
            "A decision counted as invalid evidence contradicts itself or carries a value the router never writes; it is reported as unusable evidence, not as a bad decision.".into(),
        );
    }
    if detail_omitted > 0 {
        notes.push(format!(
            "Per-decision detail is capped at {DETAIL_LIMIT} decisions; {detail_omitted} further decision(s) are covered by the counts only."
        ));
    }
    if !deterministic {
        notes.push(
            "Re-evaluating the same snapshot produced a different digest, which means the replay is not deterministic over this evidence. Treat the per-decision detail as unconfirmed."
                .into(),
        );
    }

    ReplayReport {
        schema_version: REPLAY_SCHEMA_VERSION,
        generated_at_ms: now_ms,
        read_only: true,
        live_influence: false,
        modes: modes(),
        coverage,
        checks,
        outcomes,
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
