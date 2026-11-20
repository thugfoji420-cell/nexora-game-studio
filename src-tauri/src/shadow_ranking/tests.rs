//! Phase 2A.21 tests: the shadow policy, not just its execution.
//!
//! The fixtures are whole [`DecisionRecord`]s plus real [`JobInfo`] rows, because
//! the whole point of shadow ranking is that it consumes exactly what the
//! database stores — never a convenience model that could drift from it, and
//! never a fabricated score.

use super::*;
use crate::jobs::JobRoutingLink;
use crate::routing_feedback::{DecisionSummary, OutputEvaluation};

const A: &str = "local.a1111";
const B: &str = "remote.gemini";

fn identity(provider: &str, model: Option<&str>) -> Identity {
    Identity {
        provider_id: provider.into(),
        model_id: model.map(str::to_string),
    }
}

fn other_identity(provider: &str) -> Identity {
    identity(provider, Some("model-1"))
}

fn summary(candidates: Vec<Identity>) -> DecisionSummary {
    DecisionSummary {
        candidates,
        scored: Vec::new(),
        blocked_count: 0,
        reasons: vec!["a recorded reason".into()],
        unknowns: Vec::new(),
        snapshot_age_ms: 400,
        snapshot_stale: false,
        snapshot_available: true,
        models_discovered: true,
    }
}

#[allow(clippy::too_many_arguments)]
fn decision(
    id: &str,
    at: i64,
    candidates: Vec<Identity>,
    selected: Option<Identity>,
    selection: Selection,
    job_id: Option<&str>,
) -> DecisionRecord {
    DecisionRecord {
        decision_id: id.into(),
        schema_version: crate::routing_feedback::ROUTING_FEEDBACK_SCHEMA_VERSION,
        decided_at_ms: at,
        task_category: "text_to_image".into(),
        outcome: "recommended".into(),
        confidence: "high".into(),
        recommended: candidates.first().cloned(),
        selected: selected.clone(),
        selection,
        job_id: job_id.map(str::to_string),
        job_status: None,
        job_outcome: JobOutcome::Unknown,
        output_evaluation: OutputEvaluation::Unreviewed,
        rating: None,
        feedback_note: None,
        updated_at_ms: at,
        summary: summary(candidates),
    }
}

fn job(id: &str, status: &str, duration_ms: Option<i64>) -> JobInfo {
    JobInfo {
        job_id: id.into(),
        job_type: "image_generation".into(),
        status: status.into(),
        created_at_ms: 1_000,
        updated_at_ms: 2_000,
        started_at_ms: duration_ms.map(|_| 1_000),
        completed_at_ms: duration_ms.map(|duration| 1_000 + duration),
        progress: 100,
        attempt_count: 1,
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

/// One decision that executed `subject` and settled. Both identities are always
/// on the candidate list, so the outcome is attributable.
fn observation(
    index: i64,
    subject: &Identity,
    succeeded: bool,
    duration_ms: Option<i64>,
) -> (DecisionRecord, JobInfo) {
    let id = format!("0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e{index:02}");
    let job_id = format!("job-{index}");
    // The executed candidate is recorded first, as the router would have named
    // the recommendation it was actually taken up on.
    let partner = if subject.provider_id == A {
        other_identity(B)
    } else {
        other_identity(A)
    };
    let record = decision(
        &id,
        1_700_000_000_000 + index,
        vec![subject.clone(), partner],
        Some(subject.clone()),
        Selection::Recommended,
        Some(&job_id),
    );
    let job = job(
        &job_id,
        if succeeded { "completed" } else { "failed" },
        duration_ms,
    );
    (record, job)
}

/// Enough earlier observations for one identity to clear `MIN_SAMPLE`.
fn observations(
    start: i64,
    subject: &Identity,
    succeeded: bool,
    duration_ms: Option<i64>,
) -> Vec<(DecisionRecord, JobInfo)> {
    (0..MIN_SAMPLE)
        .map(|offset| observation(start + offset, subject, succeeded, duration_ms))
        .collect()
}

fn shadow(decisions: &[DecisionRecord], jobs: &[JobInfo]) -> ShadowReport {
    let map: HashMap<String, JobInfo> = jobs
        .iter()
        .map(|job| (job.job_id.clone(), job.clone()))
        .collect();
    report(decisions, &map, 3_000)
}

fn split(pairs: Vec<(DecisionRecord, JobInfo)>) -> (Vec<DecisionRecord>, Vec<JobInfo>) {
    let mut decisions = Vec::new();
    let mut jobs = Vec::new();
    for (record, job) in pairs {
        decisions.push(record);
        jobs.push(job);
    }
    (decisions, jobs)
}

/// `MIN_SAMPLE` successes for A and `MIN_SAMPLE` failures for B, then one target
/// decision that recorded B first — the baseline the shadow must disagree with.
fn contrasting_history() -> (Vec<DecisionRecord>, Vec<JobInfo>) {
    let mut pairs = observations(0, &other_identity(A), true, Some(100));
    pairs.extend(observations(10, &other_identity(B), false, Some(900)));
    let target = decision(
        "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e99",
        1_700_000_001_000,
        vec![other_identity(B), other_identity(A)],
        None,
        Selection::None,
        None,
    );
    let (mut decisions, mut jobs) = split(pairs);
    decisions.push(target);
    jobs.push(job("unused", "completed", None));
    (decisions, jobs)
}

fn target(report: &ShadowReport) -> &ShadowDecision {
    report
        .decisions
        .last()
        .expect("the target decision is last")
}

// ---------------------------------------------------------------------------
// Empty, missing and ineligible evidence
// ---------------------------------------------------------------------------

#[test]
fn an_empty_snapshot_reports_no_evidence_and_no_winner() {
    let report = shadow(&[], &[]);
    assert_eq!(report.status, ShadowStatus::NoEvidence);
    assert_eq!(report.coverage.decisions, 0);
    assert!(report.coverage.reconciles());
    assert_eq!(report.results.len(), 2);
    assert!(report.results.iter().all(|result| result.comparisons == 0));
    assert!(!report.sufficient_for_investigation);
    assert!(report.read_only);
    assert!(!report.live_influence);
    assert!(!report.production_ranking_changed);
    assert!(report.deterministic);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("no evidence to evaluate"))
    );
}

#[test]
fn decisions_without_candidates_cannot_be_ranked() {
    let record = decision("d-1", 1_000, Vec::new(), None, Selection::None, None);
    let report = shadow(&[record], &[]);
    assert_eq!(report.status, ShadowStatus::NoRankableDecision);
    assert_eq!(report.coverage.without_candidates, 1);
    assert_eq!(report.coverage.rankable, 0);
    assert!(report.coverage.reconciles());
}

#[test]
fn a_single_candidate_is_not_a_ranking() {
    let record = decision(
        "d-1",
        1_000,
        vec![other_identity(A)],
        None,
        Selection::None,
        None,
    );
    let report = shadow(&[record], &[]);
    assert_eq!(report.status, ShadowStatus::NoRankableDecision);
    assert_eq!(report.coverage.single_candidate, 1);
    assert!(report.decisions.is_empty());
}

#[test]
fn a_repeated_candidate_identity_is_excluded_not_counted_twice() {
    let repeated = other_identity(A);
    let record = decision(
        "d-1",
        1_000,
        vec![repeated.clone(), repeated, other_identity(B)],
        None,
        Selection::None,
        None,
    );
    let report = shadow(&[record], &[]);
    assert_eq!(report.coverage.duplicate_identity, 1);
    assert_eq!(report.coverage.rankable, 0);
    assert!(report.coverage.reconciles());
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("repeats an identity"))
    );
}

#[test]
fn an_oversized_candidate_list_is_excluded_rather_than_truncated() {
    let candidates: Vec<Identity> = (0..=MAX_CANDIDATES)
        .map(|index| identity("local.a1111", Some(&format!("model-{index}"))))
        .collect();
    let record = decision("d-1", 1_000, candidates, None, Selection::None, None);
    let report = shadow(&[record], &[]);
    assert_eq!(report.coverage.oversized, 1);
    assert!(report.decisions.is_empty());
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("excluded rather than truncated"))
    );
}

#[test]
fn a_rankable_decision_without_history_is_insufficient_not_zero() {
    let record = decision(
        "d-1",
        1_000,
        vec![other_identity(A), other_identity(B)],
        None,
        Selection::None,
        None,
    );
    let report = shadow(&[record], &[]);
    assert_eq!(report.status, ShadowStatus::InsufficientEvidence);
    for result in &report.results {
        assert_eq!(result.status, StrategyStatus::Unavailable);
        assert_eq!(result.comparisons, 0);
        assert_eq!(result.declined, 1);
        assert!(result.reason.contains("declined") || result.reason.contains("Could not rank"));
    }
    // Missing history is reported as absent, never as a zero rate.
    let candidates = &target(&report).candidates;
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.prior_success.is_none())
    );
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.evidence == CandidateEvidence::None)
    );
    assert!(!report.sufficient_for_investigation);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("no candidate had enough earlier evidence"))
    );
}

// ---------------------------------------------------------------------------
// Valid evidence and real comparisons
// ---------------------------------------------------------------------------

#[test]
fn the_baseline_is_the_recorded_order_and_never_a_contender() {
    let (decisions, jobs) = contrasting_history();
    let report = shadow(&decisions, &jobs);
    let comparison = &target(&report).comparisons[0];
    assert_eq!(comparison.strategy, StrategyId::RecordedBaseline);
    assert!(comparison.ranked);
    assert_eq!(comparison.order, vec![0, 1]);
    assert!(comparison.identical_order);
    assert_eq!(comparison.rank_displacement, 0);
    assert!(!comparison.top1_changed);
    // The baseline is documented as a reference, and it has no result row.
    let baseline_doc = report
        .strategies
        .iter()
        .find(|doc| doc.strategy == StrategyId::RecordedBaseline)
        .unwrap();
    assert!(baseline_doc.baseline);
    assert!(
        report
            .results
            .iter()
            .all(|result| result.strategy != StrategyId::RecordedBaseline)
    );
}

#[test]
fn historical_outcome_reorders_when_success_evidence_disagrees_with_the_baseline() {
    let (decisions, jobs) = contrasting_history();
    let report = shadow(&decisions, &jobs);
    let comparison = target(&report)
        .comparisons
        .iter()
        .find(|comparison| comparison.strategy == StrategyId::HistoricalOutcome)
        .unwrap();
    assert!(comparison.ranked, "{}", comparison.detail);
    // A succeeded five times, B failed five times, so the shadow puts A first
    // while the recorded baseline put B first.
    assert_eq!(comparison.order, vec![1, 0]);
    assert!(comparison.top1_changed);
    assert!(!comparison.identical_order);
    assert_eq!(comparison.rank_displacement, 2);
    assert_eq!(comparison.pairs_agreed, 0);
    assert_eq!(comparison.pairs_disagreed, 1);
}

#[test]
fn the_rank_difference_is_described_and_never_declared_better() {
    let (decisions, jobs) = contrasting_history();
    let report = shadow(&decisions, &jobs);
    let result = report
        .results
        .iter()
        .find(|result| result.strategy == StrategyId::HistoricalOutcome)
        .unwrap();
    assert_eq!(result.top1_changed, 1);
    assert!(result.agreement.denominator > 0);
    assert!(result.agreement.percent.is_some());
    assert_eq!(result.status, StrategyStatus::Preliminary);
    assert!(result.reason.contains("preliminary"), "{}", result.reason);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("never as better"))
    );
    // Nothing in the payload has a winner field to misread.
    let serialized = serde_json::to_string(&report).unwrap();
    assert!(!serialized.contains("\"winner\""));
    assert!(!serialized.contains("\"bestStrategy\""));
    assert!(!serialized.contains("\"improvement\""));
}

#[test]
fn per_candidate_evidence_is_the_earlier_history_not_this_decision() {
    let (decisions, jobs) = contrasting_history();
    let report = shadow(&decisions, &jobs);
    let candidates = &target(&report).candidates;
    // A is second in the recorded order but has five successes behind it.
    assert_eq!(candidates[1].provider_id, A);
    assert_eq!(candidates[1].prior_decided, MIN_SAMPLE);
    assert_eq!(
        candidates[1].prior_success.as_ref().unwrap().percent,
        Some(100)
    );
    assert_eq!(candidates[1].evidence, CandidateEvidence::Sufficient);
    assert_eq!(candidates[0].provider_id, B);
    assert_eq!(
        candidates[0].prior_success.as_ref().unwrap().percent,
        Some(0)
    );
}

#[test]
fn a_decision_never_sees_its_own_outcome() {
    // The first decision with two candidates has no earlier evidence at all, no
    // matter how it ended.
    let (record, job) = observation(0, &other_identity(A), true, Some(100));
    let report = shadow(&[record], &[job]);
    let decided = &report.decisions[0];
    assert!(
        decided
            .comparisons
            .iter()
            .filter(|comparison| comparison.strategy != StrategyId::RecordedBaseline)
            .all(|comparison| !comparison.ranked)
    );
    assert_eq!(decided.candidates[0].prior_decided, 0);
    assert!(report.evidence.decided_observations >= 1);
}

// ---------------------------------------------------------------------------
// Latency strategy
// ---------------------------------------------------------------------------

#[test]
fn latency_aware_ranks_by_median_duration_when_samples_exist() {
    let mut pairs = observations(0, &other_identity(A), true, Some(100));
    pairs.extend(observations(10, &other_identity(B), true, Some(900)));
    let target = decision(
        "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e99",
        1_700_000_001_000,
        vec![other_identity(B), other_identity(A)],
        None,
        Selection::None,
        None,
    );
    let (mut decisions, jobs) = split(pairs);
    decisions.push(target);
    let report = shadow(&decisions, &jobs);
    let comparison = report
        .decisions
        .last()
        .unwrap()
        .comparisons
        .iter()
        .find(|comparison| comparison.strategy == StrategyId::LatencyAware)
        .unwrap();
    assert!(comparison.ranked, "{}", comparison.detail);
    assert_eq!(comparison.order, vec![1, 0]);
    assert!(comparison.top1_changed);
}

#[test]
fn latency_aware_declines_without_duration_samples() {
    let (decisions, jobs) = contrast_without_durations();
    let report = shadow(&decisions, &jobs);
    let comparison = report
        .decisions
        .last()
        .unwrap()
        .comparisons
        .iter()
        .find(|comparison| comparison.strategy == StrategyId::LatencyAware)
        .unwrap();
    assert!(!comparison.ranked);
    assert!(comparison.detail.contains("duration"));
    let result = report
        .results
        .iter()
        .find(|result| result.strategy == StrategyId::LatencyAware)
        .unwrap();
    assert_eq!(result.comparisons, 0);
    assert!(result.declined >= 1);
}

/// Success evidence without timestamps: enough for the outcome strategy, none
/// for the latency strategy.
fn contrast_without_durations() -> (Vec<DecisionRecord>, Vec<JobInfo>) {
    let mut pairs = observations(0, &other_identity(A), true, None);
    pairs.extend(observations(10, &other_identity(B), false, None));
    let target = decision(
        "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e99",
        1_700_000_001_000,
        vec![other_identity(B), other_identity(A)],
        None,
        Selection::None,
        None,
    );
    let (mut decisions, jobs) = split(pairs);
    decisions.push(target);
    (decisions, jobs)
}

// ---------------------------------------------------------------------------
// Evidence gates and outcome attribution
// ---------------------------------------------------------------------------

#[test]
fn four_observations_are_below_the_floor_and_decline() {
    let mut pairs: Vec<(DecisionRecord, JobInfo)> = (0..MIN_SAMPLE - 1)
        .map(|offset| observation(offset, &other_identity(A), true, Some(100)))
        .collect();
    pairs.extend(
        (0..MIN_SAMPLE - 1)
            .map(|offset| observation(offset + 10, &other_identity(B), false, Some(200))),
    );
    let target = decision(
        "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e99",
        1_700_000_001_000,
        vec![other_identity(B), other_identity(A)],
        None,
        Selection::None,
        None,
    );
    let (mut decisions, jobs) = split(pairs);
    decisions.push(target);
    let report = shadow(&decisions, &jobs);
    let comparison = report
        .decisions
        .last()
        .unwrap()
        .comparisons
        .iter()
        .find(|comparison| comparison.strategy == StrategyId::HistoricalOutcome)
        .unwrap();
    assert!(!comparison.ranked);
    assert!(comparison.detail.contains("declined"));
    // The near-miss is visible as insufficient evidence, not as a zero rate.
    let candidate = report
        .decisions
        .last()
        .unwrap()
        .candidates
        .iter()
        .find(|candidate| candidate.provider_id == A)
        .unwrap();
    assert_eq!(candidate.evidence, CandidateEvidence::Insufficient);
    assert_eq!(candidate.prior_decided, MIN_SAMPLE - 1);
}

#[test]
fn cancelled_and_unlinked_outcomes_are_not_success_or_failure() {
    let (mut record, _settled) = observation(0, &other_identity(A), true, Some(100));
    let cancelled = job("job-cancelled", "cancelled", Some(100));
    record.job_id = Some("job-cancelled".into());
    let report = shadow(&[record], &[cancelled]);
    assert_eq!(report.evidence.decided_observations, 0);
    assert_eq!(report.evidence.excluded_observations, 1);
    assert_eq!(report.evidence.identities_with_decided_outcomes, 0);
    assert_eq!(
        report.decisions[0].executed_outcome,
        ReplayOutcomeState::Cancelled
    );
}

#[test]
fn an_unacted_selection_contributes_no_outcome() {
    let record = decision(
        "d-1",
        1_000,
        vec![other_identity(A), other_identity(B)],
        None,
        Selection::None,
        None,
    );
    let report = shadow(&[record], &[]);
    assert_eq!(report.evidence.without_execution, 1);
    assert_eq!(report.evidence.decided_observations, 0);
}

#[test]
fn a_chosen_identity_that_was_never_offered_is_not_history() {
    let outsider = identity("remote.openrouter", Some("unlisted"));
    let record = decision(
        "d-1",
        1_000,
        vec![other_identity(A), other_identity(B)],
        Some(outsider),
        Selection::Alternative,
        Some("job-x"),
    );
    let report = shadow(&[record], &[job("job-x", "completed", Some(100))]);
    assert_eq!(report.evidence.unattributable, 1);
    assert_eq!(report.evidence.decided_observations, 0);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("cannot be attributed"))
    );
}

#[test]
fn identical_evidence_is_disclosed_as_a_tie_and_ordered_deterministically() {
    let mut pairs = observations(0, &other_identity(A), true, Some(100));
    pairs.extend(observations(10, &other_identity(B), true, Some(100)));
    let target = decision(
        "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e99",
        1_700_000_001_000,
        vec![other_identity(B), other_identity(A)],
        None,
        Selection::None,
        None,
    );
    let (mut decisions, jobs) = split(pairs);
    decisions.push(target);
    let report = shadow(&decisions, &jobs);
    let comparison = report
        .decisions
        .last()
        .unwrap()
        .comparisons
        .iter()
        .find(|comparison| comparison.strategy == StrategyId::HistoricalOutcome)
        .unwrap();
    assert!(comparison.ranked);
    assert_eq!(comparison.evidence_ties, 1);
    assert!(comparison.detail.contains("identical evidence"));
    // Ordered by identity, not by the baseline position, so the tie does not
    // flatter the baseline.
    assert_eq!(comparison.order, vec![1, 0]);
}

// ---------------------------------------------------------------------------
// Determinism, coverage and detail
// ---------------------------------------------------------------------------

#[test]
fn the_digest_does_not_depend_on_the_order_the_rows_arrive_in() {
    let (mut decisions, jobs) = contrasting_history();
    let first = shadow(&decisions, &jobs).digest;
    decisions.reverse();
    let second = shadow(&decisions, &jobs).digest;
    assert_eq!(first, second);
    assert!(shadow(&decisions, &jobs).deterministic);
}

#[test]
fn the_digest_changes_when_the_evidence_changes() {
    let (decisions, jobs) = contrasting_history();
    let base = shadow(&decisions, &jobs).digest;
    // Change a recorded conclusion: the digest must cover what was recorded,
    // not just the shape of the list.
    let mut changed = decisions.clone();
    changed[0].outcome = "needs_user_choice".into();
    let other = shadow(&changed, &jobs).digest;
    assert_ne!(base, other);
    assert_eq!(base.len(), 16);
}

#[test]
fn every_decision_lands_in_exactly_one_bucket() {
    let decisions = vec![
        decision("d-0", 1_000, Vec::new(), None, Selection::None, None),
        decision(
            "d-1",
            1_100,
            vec![other_identity(A)],
            None,
            Selection::None,
            None,
        ),
        decision(
            "d-2",
            1_200,
            vec![other_identity(A), other_identity(A)],
            None,
            Selection::None,
            None,
        ),
        decision(
            "d-3",
            1_300,
            vec![other_identity(A), other_identity(B)],
            None,
            Selection::None,
            None,
        ),
    ];
    let report = shadow(&decisions, &[]);
    assert_eq!(report.coverage.decisions, 4);
    assert!(report.coverage.reconciles(), "{:?}", report.coverage);
    assert_eq!(report.coverage.rankable, 1);
    assert_eq!(report.coverage.without_candidates, 1);
    assert_eq!(report.coverage.single_candidate, 1);
    assert_eq!(report.coverage.duplicate_identity, 1);
}

#[test]
fn the_detail_list_is_capped_without_losing_the_counts() {
    let mut pairs = observations(0, &other_identity(A), true, Some(100));
    pairs.extend(observations(10, &other_identity(B), false, Some(200)));
    let (mut decisions, jobs) = split(pairs);
    for offset in 0..(DETAIL_LIMIT + 5) {
        decisions.push(decision(
            &format!("target-{offset:04}"),
            1_700_000_001_000 + offset as i64,
            vec![other_identity(B), other_identity(A)],
            None,
            Selection::None,
            None,
        ));
    }
    let rankable_total = (2 * MIN_SAMPLE + DETAIL_LIMIT as i64 + 5) as usize;
    let report = shadow(&decisions, &jobs);
    assert_eq!(report.coverage.decisions as usize, rankable_total);
    assert_eq!(report.detail_limit, DETAIL_LIMIT as i64);
    assert_eq!(report.decisions.len(), DETAIL_LIMIT);
    assert_eq!(
        report.detail_omitted,
        (rankable_total - DETAIL_LIMIT) as i64
    );
    assert!(report.notes.iter().any(|note| note.contains("capped")));
}

#[test]
fn enough_comparisons_reach_evaluated_without_claiming_a_winner() {
    let mut pairs = observations(0, &other_identity(A), true, Some(100));
    pairs.extend(observations(10, &other_identity(B), false, Some(200)));
    let (mut decisions, jobs) = split(pairs);
    for offset in 0..USABLE_SAMPLE {
        decisions.push(decision(
            &format!("target-{offset:04}"),
            1_700_000_001_000 + offset,
            vec![other_identity(B), other_identity(A)],
            None,
            Selection::None,
            None,
        ));
    }
    let report = shadow(&decisions, &jobs);
    assert_eq!(report.status, ShadowStatus::Evaluated);
    assert!(report.sufficient_for_investigation);
    let result = report
        .results
        .iter()
        .find(|result| result.strategy == StrategyId::HistoricalOutcome)
        .unwrap();
    assert_eq!(result.status, StrategyStatus::Evaluated);
    assert!(result.comparisons >= USABLE_SAMPLE);
    assert!(result.reason.contains("cannot show one strategy is better"));
    assert!(report.status_reason.contains("does not show"));
}

#[test]
fn a_preliminary_comparison_stays_partial_and_says_so() {
    let mut pairs = observations(0, &other_identity(A), true, Some(100));
    pairs.extend(observations(10, &other_identity(B), false, Some(200)));
    let (mut decisions, jobs) = split(pairs);
    decisions.push(decision(
        "target-only",
        1_700_000_001_000,
        vec![other_identity(B), other_identity(A)],
        None,
        Selection::None,
        None,
    ));
    let report = shadow(&decisions, &jobs);
    assert_eq!(report.status, ShadowStatus::PartialEvidence);
    assert!(!report.sufficient_for_investigation);
    assert!(report.status_reason.contains("anecdotal"));
}

// ---------------------------------------------------------------------------
// Isolation
// ---------------------------------------------------------------------------

#[test]
fn every_strategy_documents_what_it_uses_and_what_it_cannot() {
    let docs = strategies();
    assert_eq!(docs.len(), 3);
    assert_eq!(
        docs.iter().filter(|doc| doc.baseline).count(),
        1,
        "exactly one strategy is the baseline"
    );
    for doc in &docs {
        assert!(
            !doc.uses.is_empty(),
            "{:?} must say what it uses",
            doc.strategy
        );
        assert!(
            !doc.ignores.is_empty(),
            "{:?} must say what it ignores",
            doc.strategy
        );
        assert!(!doc.limitation.is_empty());
    }
    let outcome = docs
        .iter()
        .find(|doc| doc.strategy == StrategyId::HistoricalOutcome)
        .unwrap();
    assert_eq!(outcome.min_sample_per_candidate, MIN_SAMPLE);
    assert!(
        outcome
            .ignores
            .iter()
            .any(|entry| entry.contains("never stored")),
        "the outcome strategy must admit what it cannot use"
    );
}

#[test]
fn the_report_declares_itself_read_only_and_unable_to_change_production() {
    let (decisions, jobs) = contrasting_history();
    let report = shadow(&decisions, &jobs);
    assert!(report.read_only);
    assert!(!report.live_influence);
    assert!(!report.production_ranking_changed);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("promote a shadow strategy"))
    );
    assert!(
        report
            .evidence
            .threshold_rationale
            .contains("engineering floor")
    );
    assert_eq!(report.evidence.min_sample, MIN_SAMPLE);
    assert_eq!(report.evidence.usable_sample, USABLE_SAMPLE);
}

#[test]
fn shadow_ranking_does_not_mutate_its_inputs() {
    let (decisions, jobs) = contrasting_history();
    let before = decisions.clone();
    let jobs_before = jobs.clone();
    let first = shadow(&decisions, &jobs);
    let second = shadow(&decisions, &jobs);
    assert_eq!(decisions, before, "the decision list must be untouched");
    assert_eq!(jobs, jobs_before, "the job list must be untouched");
    assert_eq!(first.digest, second.digest);
    assert_eq!(first.coverage, second.coverage);
    assert_eq!(first.results, second.results);
}

#[test]
fn no_path_reads_shadow_results_into_the_live_ranker() {
    // The only integration point is the read-only quality report; this test
    // pins the module surface so an accidental import in a routing path is
    // visible in review.
    let source = include_str!("../shadow_ranking.rs");
    for forbidden in [
        "crate::jobs::create",
        "crate::jobs::transition",
        "ProviderRegistry",
        "reqwest",
        "std::process::Command",
        "tokio::spawn",
    ] {
        assert!(
            !source.contains(forbidden),
            "shadow ranking must not reference `{forbidden}`"
        );
    }
}
