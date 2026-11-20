//! Phase 2A.20 tests: the replay policy, not just its execution.
//!
//! The fixtures are whole [`DecisionRecord`]s, because the point of replay is
//! that it consumes exactly what the database stores — not a convenience model
//! that could drift from it.

use super::*;
use crate::jobs::JobRoutingLink;
use crate::routing_feedback::{DecisionSummary, Identity, OutputEvaluation};

const DECISION: &str = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60";

fn identity(provider: &str, model: Option<&str>) -> Identity {
    Identity {
        provider_id: provider.into(),
        model_id: model.map(str::to_string),
    }
}

fn summary(candidates: Vec<Identity>, blocked: u32) -> DecisionSummary {
    DecisionSummary {
        candidates,
        scored: Vec::new(),
        blocked_count: blocked,
        reasons: vec!["a recorded reason".into()],
        unknowns: Vec::new(),
        snapshot_age_ms: 400,
        snapshot_stale: false,
        snapshot_available: true,
        models_discovered: true,
    }
}

fn record(
    id: &str,
    outcome: &str,
    confidence: &str,
    category: &str,
    recommended: Option<Identity>,
    summary: DecisionSummary,
) -> DecisionRecord {
    DecisionRecord {
        decision_id: id.into(),
        schema_version: ROUTING_FEEDBACK_SCHEMA_VERSION,
        decided_at_ms: 1_700_000_000_000,
        task_category: category.into(),
        outcome: outcome.into(),
        confidence: confidence.into(),
        recommended,
        selected: None,
        selection: Selection::None,
        job_id: None,
        job_status: None,
        job_outcome: JobOutcome::Unknown,
        output_evaluation: OutputEvaluation::Unreviewed,
        rating: None,
        feedback_note: None,
        updated_at_ms: 1_700_000_000_000,
        summary,
    }
}

/// A decision that successfully produced a recommendation, as the router writes
/// it: the recommendation is the first candidate.
fn recommending() -> DecisionRecord {
    let best = identity("local.a1111", Some("juggernaut-xl"));
    record(
        DECISION,
        "recommended",
        "high",
        "text_to_image",
        Some(best.clone()),
        summary(
            vec![best, identity("remote.gemini", Some("nano-banana"))],
            0,
        ),
    )
}

/// A decision that recommended nothing and named no candidate.
fn abstaining(outcome: &str) -> DecisionRecord {
    let category = if outcome == "needs_more_information" {
        "unknown"
    } else {
        "text_to_image"
    };
    record(
        DECISION,
        outcome,
        "unknown",
        category,
        None,
        summary(Vec::new(), 0),
    )
}

fn job(id: &str, status: &str, attempts: u32) -> JobInfo {
    JobInfo {
        job_id: id.into(),
        job_type: "image_generation".into(),
        status: status.into(),
        created_at_ms: 1_000,
        updated_at_ms: 2_000,
        started_at_ms: Some(1_100),
        completed_at_ms: Some(2_000),
        progress: 100,
        attempt_count: attempts,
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

fn replay(decisions: &[DecisionRecord], jobs: &[JobInfo]) -> ReplayReport {
    let map: HashMap<String, JobInfo> = jobs
        .iter()
        .map(|job| (job.job_id.clone(), job.clone()))
        .collect();
    report(decisions, &map, 3_000)
}

fn only(report: &ReplayReport) -> &ReplayedDecision {
    assert_eq!(report.decisions.len(), 1, "{:?}", report.coverage);
    &report.decisions[0]
}

/// One evaluation always carries exactly this many checks, whether they pass or
/// not, so a missing check can never look like a passing one.
const CHECKS_PER_DECISION: i64 = 13;

fn verdict(decision: &ReplayedDecision, check: ReplayCheckId) -> ReplayCheckVerdict {
    decision
        .checks
        .iter()
        .find(|entry| entry.check == check)
        .unwrap_or_else(|| panic!("{} was not evaluated", check.as_str()))
        .verdict
}

// ---------------------------------------------------------------------------
// Empty and complete evidence
// ---------------------------------------------------------------------------

#[test]
fn an_empty_snapshot_reports_nothing_rather_than_zero_success() {
    let report = replay(&[], &[]);
    assert_eq!(report.coverage.decisions, 0);
    assert!(report.coverage.reconciles());
    assert_eq!(report.outcomes.decided(), 0);
    assert_eq!(report.outcomes.unavailable(), 0);
    assert!(report.decisions.is_empty());
    assert!(report.deterministic);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("nothing to replay"))
    );
}

#[test]
fn a_clean_recommendation_is_partially_replayable_because_the_ranking_is_not_stored() {
    let report = replay(&[recommending()], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::PartiallyReplayable);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendationPresence),
        ReplayCheckVerdict::Holds
    );
    assert_eq!(
        verdict(decision, ReplayCheckId::CandidateSnapshotPresence),
        ReplayCheckVerdict::Holds
    );
    assert_eq!(
        verdict(decision, ReplayCheckId::RankingReproducible),
        ReplayCheckVerdict::Unverifiable
    );
    // The one thing that stopped it being fully replayable is stated.
    assert_eq!(decision.findings.len(), 1);
    assert!(decision.findings[0].contains("scores"));
    assert_eq!(report.coverage.partially_replayable, 1);
    assert_eq!(report.coverage.replayable, 0);
}

#[test]
fn an_abstention_without_candidates_is_fully_replayable() {
    let report = replay(&[abstaining("no_compatible_provider")], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::Replayable);
    assert!(decision.findings.is_empty(), "{:?}", decision.findings);
    assert_eq!(
        verdict(decision, ReplayCheckId::RankingReproducible),
        ReplayCheckVerdict::NotApplicable
    );
    assert_eq!(report.coverage.replayable, 1);
}

#[test]
fn a_review_outcome_with_alternatives_is_replayable() {
    let record = record(
        DECISION,
        "needs_review",
        "unknown",
        "text_to_image",
        None,
        summary(vec![identity("local.a1111", None)], 0),
    );
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::Replayable);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendationPresence),
        ReplayCheckVerdict::Holds
    );
    assert_eq!(
        verdict(decision, ReplayCheckId::CandidateSnapshotPresence),
        ReplayCheckVerdict::Holds
    );
}

// ---------------------------------------------------------------------------
// Missing evidence is not a failure
// ---------------------------------------------------------------------------

#[test]
fn a_claimed_recommendation_without_a_stored_identity_is_not_replayable() {
    let record = record(
        DECISION,
        "recommended",
        "high",
        "text_to_image",
        None,
        summary(Vec::new(), 0),
    );
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::NotReplayable);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendationPresence),
        ReplayCheckVerdict::Missing
    );
    assert_eq!(
        verdict(decision, ReplayCheckId::CandidateSnapshotPresence),
        ReplayCheckVerdict::Missing
    );
    assert_eq!(report.coverage.not_replayable, 1);
    // The record is incomplete, so it is never counted as invalid evidence.
    assert_eq!(report.coverage.invalid_evidence, 0);
    assert!(!decision.findings.is_empty());
}

#[test]
fn a_missing_candidate_snapshot_is_reported_apart_from_a_contradiction() {
    let best = identity("local.a1111", Some("juggernaut-xl"));
    let record = record(
        DECISION,
        "recommended",
        "high",
        "text_to_image",
        Some(best),
        summary(Vec::new(), 0),
    );
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::NotReplayable);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendedIdentityMatchesSnapshot),
        ReplayCheckVerdict::NotApplicable
    );
    assert_eq!(
        verdict(decision, ReplayCheckId::SelectionAttribution),
        ReplayCheckVerdict::Holds
    );
}

#[test]
fn a_decision_with_no_reasons_cannot_be_replayed() {
    let mut record = abstaining("no_compatible_provider");
    record.summary.reasons.clear();
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::NotReplayable);
    assert_eq!(
        verdict(decision, ReplayCheckId::ReasonsRecorded),
        ReplayCheckVerdict::Missing
    );
}

#[test]
fn a_missing_outcome_is_reported_as_unavailable_not_as_failure() {
    let report = replay(&[recommending()], &[]);
    let decision = only(&report);
    assert_eq!(decision.outcome_state, ReplayOutcomeState::Unlinked);
    assert!(!decision.outcome_state.available());
    assert_eq!(report.outcomes.unlinked, 1);
    assert_eq!(report.outcomes.decided(), 0);
    assert_eq!(report.outcomes.unavailable(), 1);
    // The absent outcome did not change how the record itself was classified.
    assert_eq!(decision.integrity, ReplayIntegrity::PartiallyReplayable);
}

#[test]
fn a_deleted_job_is_reported_as_deleted_rather_than_unknown() {
    let mut record = recommending();
    record.job_id = Some("missing-job".into());
    let report = replay(&[record], &[]);
    assert_eq!(only(&report).outcome_state, ReplayOutcomeState::Deleted);
    assert_eq!(report.outcomes.deleted, 1);
    assert_eq!(report.outcomes.unknown, 0);
}

// ---------------------------------------------------------------------------
// Contradictory and invalid evidence
// ---------------------------------------------------------------------------

#[test]
fn an_unrecognised_outcome_makes_the_record_unusable() {
    let mut record = abstaining("no_compatible_provider");
    record.outcome = "probably_fine".into();
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecordedOutcomeRecognized),
        ReplayCheckVerdict::Invalid
    );
    // Nothing is guessed about an unrecognised outcome.
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendationPresence),
        ReplayCheckVerdict::NotApplicable
    );
    assert_eq!(report.checks.invalid, 1);
}

#[test]
fn an_unrecognised_confidence_label_is_invalid_evidence() {
    let mut record = recommending();
    record.confidence = "99%".into();
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecordedConfidenceRecognized),
        ReplayCheckVerdict::Invalid
    );
}

#[test]
fn a_record_from_an_undefined_schema_version_is_invalid_evidence() {
    let mut record = abstaining("unsupported_task");
    record.schema_version = ROUTING_FEEDBACK_SCHEMA_VERSION + 1;
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);
    assert_eq!(
        verdict(decision, ReplayCheckId::SchemaVersionSupported),
        ReplayCheckVerdict::Invalid
    );
    assert!(decision.findings[0].contains("schema"));
}

#[test]
fn an_abstention_that_stored_a_recommendation_contradicts_itself() {
    let record = record(
        DECISION,
        "no_compatible_provider",
        "unknown",
        "text_to_image",
        Some(identity("local.a1111", None)),
        summary(Vec::new(), 0),
    );
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendationPresence),
        ReplayCheckVerdict::Violated
    );
}

#[test]
fn a_recommendation_recorded_with_unknown_confidence_is_contradictory() {
    let mut record = recommending();
    record.confidence = "unknown".into();
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);
    assert_eq!(
        verdict(decision, ReplayCheckId::ConfidenceMatchesOutcome),
        ReplayCheckVerdict::Violated
    );
}

#[test]
fn an_abstention_with_a_confident_label_contradicts_itself() {
    let mut record = abstaining("unsupported_task");
    record.confidence = "medium".into();
    let report = replay(&[record], &[]);
    assert_eq!(
        only(&report).integrity,
        ReplayIntegrity::InvalidEvidence,
        "{:?}",
        only(&report).findings
    );
}

#[test]
fn a_recommendation_that_does_not_match_the_recorded_candidates_is_invalid() {
    let best = identity("local.a1111", Some("juggernaut-xl"));
    let record = record(
        DECISION,
        "recommended",
        "high",
        "text_to_image",
        Some(best),
        summary(vec![identity("remote.gemini", Some("nano-banana"))], 0),
    );
    let report = replay(&[record], &[]);
    let decision = only(&report);
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);
    assert_eq!(
        verdict(decision, ReplayCheckId::RecommendedIdentityMatchesSnapshot),
        ReplayCheckVerdict::Violated
    );
}

#[test]
fn a_tied_ranking_must_be_recorded_with_low_confidence() {
    let best = identity("local.a1111", Some("juggernaut-xl"));
    let tied = record(
        DECISION,
        "needs_user_choice",
        "medium",
        "text_to_image",
        Some(best.clone()),
        summary(vec![best, identity("remote.gemini", None)], 0),
    );
    let report = replay(&[tied], &[]);
    let decision = only(&report);
    assert_eq!(
        verdict(decision, ReplayCheckId::UserChoiceConfidenceLow),
        ReplayCheckVerdict::Violated
    );
    assert_eq!(decision.integrity, ReplayIntegrity::InvalidEvidence);

    let best = identity("local.a1111", Some("juggernaut-xl"));
    let low = record(
        DECISION,
        "needs_user_choice",
        "low",
        "text_to_image",
        Some(best.clone()),
        summary(vec![best, identity("remote.gemini", None)], 0),
    );
    let report = replay(&[low], &[]);
    assert_eq!(
        verdict(only(&report), ReplayCheckId::UserChoiceConfidenceLow),
        ReplayCheckVerdict::Holds
    );
    assert_eq!(
        only(&report).integrity,
        ReplayIntegrity::PartiallyReplayable
    );
}

#[test]
fn a_resource_blocked_outcome_must_carry_blocked_candidates() {
    let without = replay(&[abstaining("resource_blocked")], &[]);
    assert_eq!(
        verdict(
            &without.decisions[0],
            ReplayCheckId::BlockedCandidateEvidence
        ),
        ReplayCheckVerdict::Violated
    );
    assert_eq!(
        without.decisions[0].integrity,
        ReplayIntegrity::InvalidEvidence
    );

    let mut record = abstaining("resource_blocked");
    record.summary.blocked_count = 2;
    let with = replay(&[record], &[]);
    assert_eq!(with.decisions[0].integrity, ReplayIntegrity::Replayable);
    assert!(
        with.decisions[0]
            .checks
            .iter()
            .any(|check| check.detail.contains("not stored and is not claimed"))
    );
}

#[test]
fn the_category_and_the_outcome_must_agree() {
    let mut record = abstaining("no_compatible_provider");
    record.task_category = "unknown".into();
    let report = replay(&[record], &[]);
    assert_eq!(
        verdict(only(&report), ReplayCheckId::TaskCategoryConsistency),
        ReplayCheckVerdict::Violated
    );

    let mut record = abstaining("needs_more_information");
    record.task_category = "text_to_image".into();
    let report = replay(&[record], &[]);
    assert_eq!(only(&report).integrity, ReplayIntegrity::InvalidEvidence);
}

// ---------------------------------------------------------------------------
// Selection attribution
// ---------------------------------------------------------------------------

#[test]
fn a_chosen_candidate_must_be_one_of_the_recorded_candidates() {
    let mut record = recommending();
    record.selection = Selection::Recommended;
    record.selected = Some(identity("local.a1111", Some("juggernaut-xl")));
    let report = replay(&[record], &[]);
    assert_eq!(
        verdict(&report.decisions[0], ReplayCheckId::SelectionAttribution),
        ReplayCheckVerdict::Holds
    );

    let mut outside = recommending();
    outside.selection = Selection::Alternative;
    outside.selected = Some(identity("remote.openrouter", Some("unlisted-model")));
    let report = replay(&[outside], &[]);
    assert_eq!(
        verdict(&report.decisions[0], ReplayCheckId::SelectionAttribution),
        ReplayCheckVerdict::Violated
    );
    assert_eq!(
        report.decisions[0].integrity,
        ReplayIntegrity::InvalidEvidence
    );
}

#[test]
fn a_choice_without_a_selected_identity_is_contradictory() {
    let mut record = recommending();
    record.selection = Selection::Recommended;
    let report = replay(&[record], &[]);
    assert_eq!(
        verdict(&report.decisions[0], ReplayCheckId::SelectionAttribution),
        ReplayCheckVerdict::Violated
    );
}

#[test]
fn a_dismissed_decision_records_no_choice() {
    let mut record = recommending();
    record.selection = Selection::Dismissed;
    let report = replay(&[record], &[]);
    assert_eq!(
        verdict(&report.decisions[0], ReplayCheckId::SelectionAttribution),
        ReplayCheckVerdict::Holds
    );
}

// ---------------------------------------------------------------------------
// Outcome reconciliation
// ---------------------------------------------------------------------------

#[test]
fn every_job_state_reconciles_to_its_own_bucket() {
    for (status, expected) in [
        ("completed", ReplayOutcomeState::Succeeded),
        ("failed", ReplayOutcomeState::Failed),
        ("cancelled", ReplayOutcomeState::Cancelled),
        ("queued", ReplayOutcomeState::Pending),
        ("running", ReplayOutcomeState::Pending),
    ] {
        let mut record = recommending();
        record.job_id = Some("job-1".into());
        let report = replay(&[record], &[job("job-1", status, 1)]);
        assert_eq!(
            only(&report).outcome_state,
            expected,
            "status {status} must reconcile to {expected:?}"
        );
    }
}

#[test]
fn an_unrecognised_job_status_stays_unknown() {
    let mut record = recommending();
    record.job_id = Some("job-1".into());
    let report = replay(&[record], &[job("job-1", "reticulating", 1)]);
    assert_eq!(only(&report).outcome_state, ReplayOutcomeState::Unknown);
    assert_eq!(report.outcomes.unknown, 1);
    assert_eq!(report.outcomes.decided(), 0);
}

#[test]
fn a_cancelled_job_is_unavailable_and_never_a_failure() {
    let mut record = recommending();
    record.job_id = Some("job-1".into());
    let report = replay(&[record], &[job("job-1", "cancelled", 1)]);
    assert_eq!(report.outcomes.cancelled, 1);
    assert_eq!(report.outcomes.failed, 0);
    assert_eq!(report.outcomes.decided(), 0);
    assert_eq!(report.outcomes.unavailable(), 1);
}

#[test]
fn a_retried_job_is_one_observation_with_its_attempts_reported() {
    let mut record = recommending();
    record.job_id = Some("job-1".into());
    let report = replay(&[record], &[job("job-1", "completed", 3)]);
    let decision = only(&report);
    assert_eq!(decision.attempt_count, Some(3));
    assert!(decision.retried);
    assert_eq!(report.coverage.decisions, 1);
    assert_eq!(report.outcomes.succeeded, 1);
    assert_eq!(report.outcomes.total(), 1);
}

#[test]
fn a_single_attempt_is_not_reported_as_retried() {
    let mut record = recommending();
    record.job_id = Some("job-1".into());
    let report = replay(&[record], &[job("job-1", "completed", 1)]);
    assert_eq!(only(&report).attempt_count, Some(1));
    assert!(!only(&report).retried);
}

// ---------------------------------------------------------------------------
// Determinism and coverage reconciliation
// ---------------------------------------------------------------------------

fn mixed_snapshot() -> Vec<DecisionRecord> {
    let mut deleted = recommending();
    deleted.decision_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e61".into();
    deleted.decided_at_ms = 1_700_000_000_100;
    deleted.job_id = Some("gone".into());

    let mut unknown = abstaining("unsupported_task");
    unknown.decision_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e62".into();
    unknown.decided_at_ms = 1_700_000_000_200;
    unknown.confidence = "certain".into();

    // Ids and timestamps are unique, as they are in the table: `decision_id` is
    // a primary key, so duplicate keys cannot occur in recorded evidence.
    let mut empty_category = abstaining("needs_more_information");
    empty_category.decision_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e63".into();
    empty_category.decided_at_ms = 1_700_000_000_300;

    vec![recommending(), deleted, unknown, empty_category]
}

#[test]
fn the_digest_does_not_depend_on_the_order_the_rows_arrive_in() {
    let mut decisions = mixed_snapshot();
    let first = replay(&decisions, &[]).digest;
    decisions.reverse();
    let second = replay(&decisions, &[]).digest;
    assert_eq!(first, second);
    assert!(replay(&decisions, &[]).deterministic);
}

#[test]
fn the_digest_changes_when_the_evidence_changes() {
    let base = replay(&[recommending()], &[]).digest;
    let mut changed = recommending();
    changed.confidence = "medium".into();
    let other = replay(&[changed], &[]).digest;
    assert_ne!(base, other);
    assert_eq!(base.len(), 16);
}

#[test]
fn every_decision_lands_in_exactly_one_integrity_bucket() {
    let report = replay(&mixed_snapshot(), &[]);
    assert_eq!(report.coverage.decisions, 4);
    assert!(report.coverage.reconciles(), "{:?}", report.coverage);
    assert_eq!(report.coverage.replayable, 1);
    assert_eq!(report.coverage.partially_replayable, 2);
    assert_eq!(report.coverage.invalid_evidence, 1);
    assert_eq!(report.checks.total(), 4 * CHECKS_PER_DECISION);
    assert!(report.deterministic);
}

#[test]
fn the_check_counts_reconcile_with_the_per_decision_detail() {
    let report = replay(&mixed_snapshot(), &[]);
    assert_eq!(report.checks.total(), 4 * CHECKS_PER_DECISION);
    assert!(report.checks.held > 0);
    assert!(report.checks.unverifiable > 0);
    assert!(report.checks.invalid > 0);
}

#[test]
fn the_detail_list_is_capped_without_losing_the_counts() {
    let mut decisions = Vec::new();
    for index in 0..(DETAIL_LIMIT + 5) {
        let mut record = abstaining("no_compatible_provider");
        record.decision_id = format!("decision-{index:04}");
        record.decided_at_ms = 1_700_000_000_000 + index as i64;
        decisions.push(record);
    }
    let report = replay(&decisions, &[]);
    assert_eq!(report.coverage.decisions, (DETAIL_LIMIT + 5) as i64);
    assert_eq!(report.detail_limit, DETAIL_LIMIT as i64);
    assert_eq!(report.decisions.len(), DETAIL_LIMIT);
    assert_eq!(report.detail_omitted, 5);
    assert!(report.notes.iter().any(|note| note.contains("capped")));
}

// ---------------------------------------------------------------------------
// Isolation from the live Brain
// ---------------------------------------------------------------------------

#[test]
fn every_mode_is_declared_and_the_unsupported_ones_say_why() {
    let report = replay(&[recommending()], &[]);
    assert_eq!(report.modes.len(), 6);
    let performed: Vec<ReplayModeId> = report
        .modes
        .iter()
        .filter(|mode| mode.performed)
        .map(|mode| mode.mode)
        .collect();
    assert_eq!(
        performed,
        vec![
            ReplayModeId::RecordedDecisionAudit,
            ReplayModeId::OutcomeReconciliation,
            ReplayModeId::Determinism,
            ReplayModeId::EvidenceCompleteness,
        ]
    );
    for mode in report.modes.iter().filter(|mode| !mode.performed) {
        assert!(!mode.reason.is_empty());
    }
    let rederivation = report
        .modes
        .iter()
        .find(|mode| mode.mode == ReplayModeId::RouteRederivation)
        .unwrap();
    assert!(!rederivation.performed);
    for missing in [
        "requirements",
        "provider facts",
        "model compatibility",
        "admission",
        "scores",
    ] {
        assert!(
            rederivation.reason.contains(missing),
            "the reason must name the missing input `{missing}`"
        );
    }
}

#[test]
fn the_report_declares_itself_read_only_and_unable_to_reach_live_routing() {
    let report = replay(&mixed_snapshot(), &[]);
    assert!(report.read_only);
    assert!(!report.live_influence);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("never become training data"))
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("does not re-run the router"))
    );
}

#[test]
fn replay_does_not_modify_the_records_it_reads() {
    let decisions = mixed_snapshot();
    let before = decisions.clone();
    let first = replay(&decisions, &[]);
    let second = replay(&decisions, &[]);
    assert_eq!(decisions, before, "replay must not touch its input");
    assert_eq!(first.digest, second.digest);
    assert_eq!(first.coverage, second.coverage);
}

#[test]
fn the_findings_always_explain_a_non_replayable_classification() {
    for decisions in [
        mixed_snapshot(),
        vec![abstaining("resource_blocked")],
        vec![recommending()],
    ] {
        let report = replay(&decisions, &[]);
        for decision in &report.decisions {
            if decision.integrity != ReplayIntegrity::Replayable {
                assert!(
                    !decision.findings.is_empty(),
                    "{} is {:?} without a finding",
                    decision.decision_id,
                    decision.integrity
                );
            }
        }
    }
}
