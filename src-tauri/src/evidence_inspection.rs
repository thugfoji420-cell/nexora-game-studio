//! Phase 2A.27 — record-level evidence traceability.
//!
//! A bounded, read-only view over the same stored decisions the evidence-health
//! report counts. Classification comes from
//! [`crate::routing_feedback::classify_decision`]; no eligibility rule is
//! reimplemented here. The module only adds the facts a person needs to
//! understand one record: its bucket, why it is there, what could honestly be
//! done next, and which read-only analyses the record can feed.
//!
//! Nothing is repaired, linked, created or rewritten. A missing job stays
//! missing; an unrecognised outcome stays unrecognised.

use crate::jobs::JobInfo;
use crate::routing_feedback::{
    CandidateScore, DecisionRecord, EvidenceBucket, Identity, JobOutcome, Selection,
    classify_decision,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const DEFAULT_INSPECTION_PAGE: i64 = 10;
pub const MAX_INSPECTION_PAGE: i64 = 20;
/// Candidates shown per record. The same bound the classifier and proposal gate
/// use, so the inspector never displays a snapshot they would refuse.
pub const MAX_INSPECTED_CANDIDATES: usize = crate::routing_feedback::MAX_EVIDENCE_CANDIDATES;

/// Bucket totals over exactly the scanned population. `decisions` is the number
/// classified, so the counts reconcile with it by construction.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionCounts {
    pub decisions: i64,
    pub complete: i64,
    pub missing_scores: i64,
    pub no_choice: i64,
    pub unattributable: i64,
    pub not_linked: i64,
    pub job_deleted: i64,
    pub unfinished: i64,
    pub outcome_unknown: i64,
    pub unverifiable_identity: i64,
}

impl InspectionCounts {
    fn add(&mut self, bucket: EvidenceBucket) {
        match bucket {
            EvidenceBucket::Complete => self.complete += 1,
            EvidenceBucket::MissingScores => self.missing_scores += 1,
            EvidenceBucket::NoChoice => self.no_choice += 1,
            EvidenceBucket::Unattributable => self.unattributable += 1,
            EvidenceBucket::NotLinked => self.not_linked += 1,
            EvidenceBucket::JobDeleted => self.job_deleted += 1,
            EvidenceBucket::Unfinished => self.unfinished += 1,
            EvidenceBucket::OutcomeUnknown => self.outcome_unknown += 1,
            EvidenceBucket::UnverifiableIdentity => self.unverifiable_identity += 1,
        }
    }

    /// Every classified decision lands in exactly one bucket.
    pub fn reconciles(&self) -> bool {
        self.decisions
            == self.complete
                + self.missing_scores
                + self.no_choice
                + self.unattributable
                + self.not_linked
                + self.job_deleted
                + self.unfinished
                + self.outcome_unknown
                + self.unverifiable_identity
    }
}

/// Why this record is excluded and the only honest next step. `action` is
/// guidance, not a hidden automated correction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionExclusion {
    pub code: String,
    pub label: String,
    pub detail: String,
    pub action: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionJob {
    pub job_id: String,
    pub status: Option<String>,
    pub outcome: JobOutcome,
    /// False when the decision references a job that no longer exists.
    pub exists: bool,
}

/// One real routing decision, reduced to safe evidence metadata. No prompt,
/// response, note, credential or project content is carried.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceRecordView {
    pub decision_id: String,
    pub decided_at_ms: i64,
    pub task_category: String,
    pub selection: Selection,
    pub recommended: Option<Identity>,
    /// The identity recorded as chosen, whether or not it was offered.
    pub selected: Option<Identity>,
    pub choice_valid: bool,
    pub candidates: Vec<CandidateScore>,
    pub job: Option<InspectionJob>,
    pub bucket: EvidenceBucket,
    pub complete: bool,
    pub learning_eligible: bool,
    pub outcome_attributable: bool,
    pub exclusion: Option<InspectionExclusion>,
    /// Read-only analyses this record can feed. Never a claim that they ran.
    pub analyses: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceInspectionReport {
    pub read_only: bool,
    pub generated_at_ms: i64,
    /// `None` inspects every bucket.
    pub bucket: Option<EvidenceBucket>,
    pub bucket_label: Option<String>,
    pub decisions_scanned: i64,
    pub scan_limit: i64,
    /// Older decisions exist beyond the scan bound and are not counted here.
    pub scan_truncated: bool,
    /// True only when the counts cover the whole history, so they can be
    /// compared one-for-one with the all-history health report.
    pub health_reconciled: bool,
    pub bucket_total: i64,
    pub returned: i64,
    pub offset: i64,
    pub limit: i64,
    /// More records exist in this bucket after the returned page.
    pub page_truncated: bool,
    pub counts: InspectionCounts,
    pub records: Vec<EvidenceRecordView>,
    pub notes: Vec<String>,
}

fn exclusion_for(
    decision: &DecisionRecord,
    bucket: EvidenceBucket,
    job_status: Option<&str>,
) -> Option<InspectionExclusion> {
    let (detail, action) = match bucket {
        EvidenceBucket::Complete => return None,
        EvidenceBucket::MissingScores => (
            format!(
                "Only {} stored score component{}; the ranking cannot be recomputed.",
                decision.summary.scored.len(),
                if decision.summary.scored.len() == 1 {
                    ""
                } else {
                    "s"
                }
            ),
            "No correction exists for this record. Record a new decision; current recommendations keep their score components.".to_string(),
        ),
        EvidenceBucket::NoChoice => {
            if decision.selection == Selection::Dismissed {
                (
                    "The recommendation was dismissed, so no candidate was chosen.".to_string(),
                    "No action is possible for a dismissed recommendation. Record a new decision when you need one.".to_string(),
                )
            } else {
                (
                    "No candidate was chosen from the offered list.".to_string(),
                    "This record cannot be completed now. Record a new decision and choose one of its offered candidates.".to_string(),
                )
            }
        }
        EvidenceBucket::Unattributable => (
            "The recorded choice is not among the candidates this decision offered.".to_string(),
            "No correction exists; record a new decision and choose only an offered candidate."
                .to_string(),
        ),
        EvidenceBucket::NotLinked => (
            "No job is attributed, so execution cannot be verified.".to_string(),
            "If a real job ran for the chosen candidate, link it from the decision's recording step in Smart Routing. Otherwise no action is possible for this record.".to_string(),
        ),
        EvidenceBucket::JobDeleted => (
            format!(
                "The decision references job {}, but that job row no longer exists.",
                decision.job_id.as_deref().unwrap_or("unknown")
            ),
            "No action can recover the outcome; the record stays excluded.".to_string(),
        ),
        EvidenceBucket::Unfinished => (
            format!(
                "The linked job is {}, so no terminal outcome exists yet.",
                job_status.unwrap_or("without a known status")
            ),
            "Wait for the job to reach a terminal state; the record reads the job row and updates without an edit."
                .to_string(),
        ),
        EvidenceBucket::OutcomeUnknown => (
            format!(
                "The linked job's stored status{} is not recognised.",
                job_status.map(|status| format!(" “{status}”")).unwrap_or_default()
            ),
            "Check the job in Jobs. No outcome is inferred from an unrecognised status.".to_string(),
        ),
        EvidenceBucket::UnverifiableIdentity => (
            "The linked job's stored provider does not verify the chosen provider/model."
                .to_string(),
            "No correction exists; record a new decision and run it on the chosen provider."
                .to_string(),
        ),
    };
    Some(InspectionExclusion {
        code: bucket.as_str().to_string(),
        label: bucket.label().to_string(),
        detail,
        action,
    })
}

fn analyses_for(decision: &DecisionRecord, learning_eligible: bool) -> Vec<String> {
    let mut analyses = vec!["Offline replay".to_string()];
    let mut identities = std::collections::BTreeSet::new();
    for candidate in &decision.summary.candidates {
        identities.insert((candidate.provider_id.clone(), candidate.model_id.clone()));
    }
    if identities.len() >= 2 {
        analyses.push("Shadow ranking".to_string());
    }
    if learning_eligible {
        analyses.push("Learning observation".to_string());
    }
    analyses
}

fn record_view(
    decision: &DecisionRecord,
    bucket: EvidenceBucket,
    complete: bool,
    learning_eligible: bool,
    outcome_attributable: bool,
    choice_valid: bool,
    jobs: &HashMap<String, JobInfo>,
) -> EvidenceRecordView {
    let job = decision.job_id.as_ref().map(|job_id| {
        let row = jobs.get(job_id);
        InspectionJob {
            job_id: job_id.clone(),
            status: row
                .map(|job| job.status.clone())
                .or_else(|| decision.job_status.clone()),
            outcome: decision.job_outcome,
            exists: row.is_some(),
        }
    });
    let exclusion = exclusion_for(
        decision,
        bucket,
        job.as_ref().and_then(|job| job.status.as_deref()),
    );
    EvidenceRecordView {
        decision_id: decision.decision_id.clone(),
        decided_at_ms: decision.decided_at_ms,
        task_category: decision.task_category.clone(),
        selection: decision.selection,
        recommended: decision.recommended.clone(),
        selected: decision.selected.clone(),
        choice_valid,
        candidates: decision
            .summary
            .scored
            .iter()
            .take(MAX_INSPECTED_CANDIDATES)
            .cloned()
            .collect(),
        job,
        bucket,
        complete,
        learning_eligible,
        outcome_attributable,
        exclusion,
        analyses: analyses_for(decision, learning_eligible),
    }
}

/// Build one bounded page from the classified population. Pure and deterministic:
/// the caller supplies records in a fixed newest-first order.
#[allow(clippy::too_many_arguments)]
pub fn build(
    records: &[DecisionRecord],
    jobs: &HashMap<String, JobInfo>,
    job_providers: &HashMap<String, String>,
    bucket: Option<EvidenceBucket>,
    offset: i64,
    limit: i64,
    scan_limit: i64,
    scan_truncated: bool,
    now_ms: i64,
) -> EvidenceInspectionReport {
    let limit = if limit <= 0 {
        DEFAULT_INSPECTION_PAGE
    } else {
        limit.min(MAX_INSPECTION_PAGE)
    };
    let offset = offset.max(0) as usize;
    let classifications: Vec<_> = records
        .iter()
        .map(|record| classify_decision(record, jobs, job_providers))
        .collect();
    let mut counts = InspectionCounts {
        decisions: records.len() as i64,
        ..InspectionCounts::default()
    };
    for classification in &classifications {
        counts.add(classification.bucket);
    }
    debug_assert!(
        counts.reconciles(),
        "inspection buckets must reconcile with the scanned decision count"
    );

    let matching: Vec<usize> = classifications
        .iter()
        .enumerate()
        .filter(|(_, classification)| bucket.is_none_or(|value| classification.bucket == value))
        .map(|(index, _)| index)
        .collect();
    let bucket_total = matching.len();
    let page: Vec<usize> = matching
        .iter()
        .skip(offset)
        .take(limit as usize)
        .copied()
        .collect();
    let views: Vec<EvidenceRecordView> = page
        .iter()
        .map(|&index| {
            let classification = classifications[index];
            record_view(
                &records[index],
                classification.bucket,
                classification.complete,
                classification.learning_eligible,
                classification.outcome_attributable,
                classification.choice_valid,
                jobs,
            )
        })
        .collect();

    let mut notes = vec![
        "Each decision appears in exactly one completeness bucket; the buckets are mutually exclusive by contract.".to_string(),
        "Inspection is read-only: nothing here links a job, repairs a record, runs an analysis or writes evidence.".to_string(),
        "An unexecuted candidate is never counted as a failure, and a missing outcome stays missing.".to_string(),
    ];
    if scan_truncated {
        notes.insert(
            0,
            format!(
                "Only the newest {scan_limit} stored decisions were scanned; older decisions are not in these counts, so they do not reconcile with the all-history health report."
            ),
        );
    }

    EvidenceInspectionReport {
        read_only: true,
        generated_at_ms: now_ms,
        bucket,
        bucket_label: bucket.map(|value| value.label().to_string()),
        decisions_scanned: records.len() as i64,
        scan_limit,
        scan_truncated,
        health_reconciled: !scan_truncated,
        bucket_total: bucket_total as i64,
        returned: views.len() as i64,
        offset: offset as i64,
        limit,
        page_truncated: offset + views.len() < bucket_total,
        counts,
        records: views,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing_feedback::{
        DecisionSummary, JobOutcome, OutputEvaluation, Selection, evidence_health,
    };

    // Test fixtures only. None of these values is operational evidence.

    fn candidate(provider: &str, compatibility: u8) -> CandidateScore {
        CandidateScore {
            provider_id: provider.into(),
            model_id: Some(format!("{provider}-model")),
            compatibility,
            availability: 2,
            admission: 2,
            preference: 0,
            total: compatibility as u16 * 3 + 8,
        }
    }

    fn identity(provider: &str) -> Identity {
        Identity {
            provider_id: provider.into(),
            model_id: Some(format!("{provider}-model")),
        }
    }

    fn summary(scored: Vec<CandidateScore>) -> DecisionSummary {
        DecisionSummary {
            candidates: scored.iter().map(|c| identity(&c.provider_id)).collect(),
            scored,
            blocked_count: 0,
            reasons: Vec::new(),
            unknowns: Vec::new(),
            snapshot_age_ms: 10,
            snapshot_stale: false,
            snapshot_available: true,
            models_discovered: true,
        }
    }

    fn record(
        index: usize,
        scored: Vec<CandidateScore>,
        selection: Selection,
        selected: Option<Identity>,
        job_id: Option<&str>,
    ) -> DecisionRecord {
        let candidates = summary(scored);
        DecisionRecord {
            decision_id: format!("0192f1c9-3a2b-7c8d-9e0f-{index:012}"),
            schema_version: 1,
            decided_at_ms: 1_700_000_000_000 + index as i64,
            task_category: "text_to_image".into(),
            outcome: "recommended".into(),
            confidence: "high".into(),
            recommended: candidates.candidates.first().cloned(),
            selected,
            selection,
            job_id: job_id.map(str::to_string),
            job_status: None,
            job_outcome: JobOutcome::Unknown,
            output_evaluation: OutputEvaluation::Unreviewed,
            rating: None,
            feedback_note: None,
            updated_at_ms: 1_700_000_000_000 + index as i64,
            summary: candidates,
        }
    }

    fn job(id: &str, status: &str) -> JobInfo {
        JobInfo {
            job_id: id.into(),
            job_type: "text_to_image".into(),
            status: status.into(),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_001_000,
            started_at_ms: Some(1_700_000_000_100),
            completed_at_ms: Some(1_700_000_001_000),
            progress: 100,
            attempt_count: 1,
            max_attempts: 1,
            error_code: None,
            error_message: None,
            cancellation_requested: false,
            payload_version: 1,
            retryable: false,
            queue_position: None,
            not_before_ms: None,
            resource_admission: None,
            routing_decision: crate::jobs::JobRoutingLink::none(),
        }
    }

    fn maps(
        jobs: Vec<JobInfo>,
        providers: &[(&str, &str)],
    ) -> (HashMap<String, JobInfo>, HashMap<String, String>) {
        (
            jobs.into_iter()
                .map(|job| (job.job_id.clone(), job))
                .collect(),
            providers
                .iter()
                .map(|(job, provider)| (job.to_string(), provider.to_string()))
                .collect(),
        )
    }

    fn complete_pair(index: usize) -> DecisionRecord {
        let scored = vec![candidate("local.a", 4), candidate("cloud.b", 3)];
        record(
            index,
            scored,
            Selection::Recommended,
            Some(identity("local.a")),
            Some("job-c"),
        )
    }

    #[test]
    fn every_bucket_is_classified_and_counted_once() {
        let records = vec![
            complete_pair(1),
            record(
                2,
                vec![candidate("local.a", 4)],
                Selection::Recommended,
                Some(identity("local.a")),
                None,
            ),
            record(
                3,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::None,
                None,
                None,
            ),
            record(
                4,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Alternative,
                Some(identity("missing")),
                None,
            ),
            record(
                5,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Recommended,
                Some(identity("local.a")),
                None,
            ),
            record(
                6,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Recommended,
                Some(identity("local.a")),
                Some("job-deleted"),
            ),
            record(
                7,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Recommended,
                Some(identity("local.a")),
                Some("job-running"),
            ),
            record(
                8,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Recommended,
                Some(identity("local.a")),
                Some("job-weird"),
            ),
            record(
                9,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Recommended,
                Some(identity("local.a")),
                Some("job-other"),
            ),
        ];
        let (jobs, providers) = maps(
            vec![
                job("job-c", "completed"),
                job("job-running", "running"),
                job("job-weird", "mystery"),
                job("job-other", "completed"),
            ],
            &[
                ("job-c", "local.a"),
                ("job-running", "local.a"),
                ("job-weird", "local.a"),
                ("job-other", "cloud.b"),
            ],
        );
        let report = build(&records, &jobs, &providers, None, 0, 20, 2000, false, 7);
        assert_eq!(report.counts.decisions, 9);
        assert!(report.counts.reconciles());
        assert_eq!(report.counts.complete, 1);
        assert_eq!(report.counts.missing_scores, 1);
        assert_eq!(report.counts.no_choice, 1);
        assert_eq!(report.counts.unattributable, 1);
        assert_eq!(report.counts.not_linked, 1);
        assert_eq!(report.counts.job_deleted, 1);
        assert_eq!(report.counts.unfinished, 1);
        assert_eq!(report.counts.outcome_unknown, 1);
        assert_eq!(report.counts.unverifiable_identity, 1);
    }

    #[test]
    fn aggregate_counts_match_the_authoritative_health_report() {
        let records = vec![
            complete_pair(1),
            complete_pair(2),
            record(
                3,
                vec![candidate("local.a", 4)],
                Selection::Recommended,
                Some(identity("local.a")),
                None,
            ),
            record(
                4,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::None,
                None,
                None,
            ),
        ];
        let (jobs, providers) = maps(vec![job("job-c", "completed")], &[("job-c", "local.a")]);
        let health = evidence_health(&records, &jobs, &providers);
        let report = build(&records, &jobs, &providers, None, 0, 20, 2000, false, 7);
        assert_eq!(report.counts.decisions, health.decisions);
        assert_eq!(report.counts.complete, health.complete);
        assert_eq!(report.counts.missing_scores, health.missing_scores);
        assert_eq!(report.counts.no_choice, health.no_choice);
        assert_eq!(report.counts.unattributable, health.unattributable);
        assert_eq!(report.counts.not_linked, health.not_linked);
        assert_eq!(report.counts.job_deleted, health.job_deleted);
        assert_eq!(report.counts.unfinished, health.unfinished);
        assert_eq!(report.counts.outcome_unknown, health.outcome_unknown);
        assert_eq!(
            report.counts.unverifiable_identity,
            health.unverifiable_identity
        );
        assert!(report.health_reconciled);
    }

    #[test]
    fn a_bucket_filter_returns_only_that_bucket() {
        let records = vec![
            complete_pair(1),
            record(
                2,
                vec![candidate("local.a", 4)],
                Selection::Recommended,
                Some(identity("local.a")),
                None,
            ),
        ];
        let (jobs, providers) = maps(vec![job("job-c", "completed")], &[("job-c", "local.a")]);
        let report = build(
            &records,
            &jobs,
            &providers,
            Some(EvidenceBucket::MissingScores),
            0,
            20,
            2000,
            false,
            7,
        );
        assert_eq!(report.bucket_total, 1);
        assert_eq!(report.records.len(), 1);
        assert_eq!(report.records[0].bucket, EvidenceBucket::MissingScores);
        assert_eq!(
            report.records[0].exclusion.as_ref().unwrap().code,
            "missing_scores"
        );
    }

    #[test]
    fn paging_is_bounded_and_reports_truncation() {
        let records: Vec<DecisionRecord> = (0..25)
            .map(|index| {
                record(
                    index,
                    vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                    Selection::Recommended,
                    Some(identity("local.a")),
                    None,
                )
            })
            .collect();
        let (jobs, providers) = maps(Vec::new(), &[]);
        let first = build(
            &records,
            &jobs,
            &providers,
            Some(EvidenceBucket::NotLinked),
            0,
            10,
            2000,
            false,
            7,
        );
        assert_eq!(first.bucket_total, 25);
        assert_eq!(first.returned, 10);
        assert!(first.page_truncated);
        let last = build(
            &records,
            &jobs,
            &providers,
            Some(EvidenceBucket::NotLinked),
            20,
            100,
            2000,
            false,
            7,
        );
        assert_eq!(last.returned, 5);
        assert_eq!(last.limit, MAX_INSPECTION_PAGE);
        assert!(!last.page_truncated);
    }

    #[test]
    fn an_empty_bucket_is_explicit() {
        let (jobs, providers) = maps(Vec::new(), &[]);
        let report = build(
            &[],
            &jobs,
            &providers,
            Some(EvidenceBucket::Complete),
            0,
            10,
            2000,
            false,
            7,
        );
        assert_eq!(report.decisions_scanned, 0);
        assert_eq!(report.bucket_total, 0);
        assert_eq!(report.returned, 0);
        assert!(report.records.is_empty());
        assert!(!report.page_truncated);
    }

    #[test]
    fn ordering_is_deterministic_for_the_same_input() {
        let records: Vec<DecisionRecord> = (0..5)
            .map(|index| {
                record(
                    index,
                    vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                    Selection::None,
                    None,
                    None,
                )
            })
            .collect();
        let (jobs, providers) = maps(Vec::new(), &[]);
        let first = build(&records, &jobs, &providers, None, 0, 10, 2000, false, 7);
        let second = build(&records, &jobs, &providers, None, 0, 10, 2000, false, 7);
        assert_eq!(first, second);
        assert_eq!(
            first
                .records
                .iter()
                .map(|record| record.decision_id.clone())
                .collect::<Vec<_>>(),
            records
                .iter()
                .map(|record| record.decision_id.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_truncated_scan_never_claims_reconciliation() {
        let (jobs, providers) = maps(Vec::new(), &[]);
        let report = build(&[], &jobs, &providers, None, 0, 10, 2000, true, 7);
        assert!(report.scan_truncated);
        assert!(!report.health_reconciled);
        assert!(report.notes[0].contains("newest 2000"));
    }

    #[test]
    fn exclusions_never_offer_an_automatic_correction() {
        let records = vec![
            record(
                1,
                vec![candidate("local.a", 4)],
                Selection::Recommended,
                Some(identity("local.a")),
                None,
            ),
            record(
                2,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Dismissed,
                None,
                None,
            ),
            record(
                3,
                vec![candidate("local.a", 4), candidate("cloud.b", 3)],
                Selection::Recommended,
                Some(identity("local.a")),
                Some("gone"),
            ),
        ];
        let (jobs, providers) = maps(Vec::new(), &[]);
        let report = build(&records, &jobs, &providers, None, 0, 10, 2000, false, 7);
        for record in &report.records {
            let exclusion = record.exclusion.as_ref().expect("excluded record");
            assert!(!exclusion.detail.is_empty());
            assert!(!exclusion.action.is_empty());
            assert!(!exclusion.action.to_lowercase().contains("automatically"));
        }
        let deleted = report
            .records
            .iter()
            .find(|record| record.bucket == EvidenceBucket::JobDeleted)
            .unwrap();
        assert!(
            deleted
                .exclusion
                .as_ref()
                .unwrap()
                .action
                .contains("No action")
        );
        assert_eq!(deleted.job.as_ref().unwrap().job_id, "gone");
        assert!(!deleted.job.as_ref().unwrap().exists);
    }

    #[test]
    fn a_learning_eligible_record_reports_only_read_only_analysis_feeds() {
        let records = vec![complete_pair(1)];
        let (jobs, providers) = maps(vec![job("job-c", "completed")], &[("job-c", "local.a")]);
        let report = build(&records, &jobs, &providers, None, 0, 10, 2000, false, 7);
        let record = &report.records[0];
        assert!(record.complete);
        assert!(record.learning_eligible);
        assert!(record.exclusion.is_none());
        assert!(record.analyses.iter().any(|line| line == "Offline replay"));
        assert!(
            record
                .analyses
                .iter()
                .any(|line| line == "Learning observation")
        );
    }

    #[test]
    fn the_payload_carries_no_prompt_note_or_credential_field() {
        let records = vec![complete_pair(1)];
        let (jobs, providers) = maps(vec![job("job-c", "completed")], &[("job-c", "local.a")]);
        let report = build(&records, &jobs, &providers, None, 0, 10, 2000, false, 7);
        let json = serde_json::to_string(&report).unwrap();
        for forbidden in [
            "prompt",
            "recordJson",
            "feedbackNote",
            "apiKey",
            "credential",
            "payloadJson",
        ] {
            assert!(
                !json.contains(forbidden),
                "payload must not contain {forbidden}"
            );
        }
    }
}
