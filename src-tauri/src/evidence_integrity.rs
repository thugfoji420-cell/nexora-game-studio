//! Phase 2A.28 — evidence integrity audit.
//!
//! One bounded, read-only pass over the stored routing evidence. It looks for
//! facts that contradict each other (a choice outside its candidate list, a job
//! whose provider or model disagrees with the choice, a link timestamp that
//! predates its job, scores whose total does not reproduce the production
//! weights) and for facts that simply cannot be verified.
//!
//! Nothing is repaired, relinked or rewritten. A contradiction stays in the
//! record and is reported. The audit uses the same stored decisions and jobs the
//! evidence-health report reads; it does not reclassify a bucket and it does not
//! change learning eligibility.

use crate::jobs::JobInfo;
use crate::routing_feedback::{
    DecisionRecord, JobOutcome, MAX_EVIDENCE_CANDIDATES, Selection, job_type_supports_category,
};
use crate::weight_proposals::RankingWeights;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

pub const MAX_INTEGRITY_FINDINGS: usize = 12;
pub const MAX_DUPLICATE_LINK_ROWS: usize = 12;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityCheckStatus {
    /// The check ran over at least one record and found neither contradiction
    /// nor an unverified fact.
    Clean,
    /// At least one stored fact contradicts another.
    Issues,
    /// No contradiction, but at least one required identity could not be
    /// verified.
    Unverified,
    /// There was nothing in scope for this check. Never presented as clean.
    NotChecked,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    /// Two stored facts cannot both be true.
    Contradiction,
    /// The fact is absent, so it cannot support a verification claim.
    Unverified,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityCheck {
    pub id: String,
    pub label: String,
    pub status: IntegrityCheckStatus,
    /// Records this check actually looked at.
    pub examined: i64,
    /// Records with at least one contradictory fact.
    pub contradictions: i64,
    /// Records whose fact is absent rather than wrong.
    pub unverified: i64,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityFinding {
    /// `None` only for a project-wide finding that names no single decision.
    pub decision_id: Option<String>,
    pub kind: String,
    pub severity: FindingSeverity,
    pub detail: String,
    pub action: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceIntegrityReport {
    pub read_only: bool,
    pub generated_at_ms: i64,
    pub decisions_scanned: i64,
    pub scan_limit: i64,
    /// Older decisions exist beyond the scan bound and were not audited.
    pub scan_truncated: bool,
    /// Checks that actually examined at least one record.
    pub checks_performed: i64,
    /// Unique decisions with at least one contradiction.
    pub contradictory_records: i64,
    /// Unique decisions with at least one unverified fact.
    pub unverified_records: i64,
    pub checks: Vec<IntegrityCheck>,
    /// Contradictions only, bounded. Unverified counts stay on their check.
    pub findings: Vec<IntegrityFinding>,
    pub findings_truncated: bool,
    pub notes: Vec<String>,
}

#[derive(Default)]
struct Acc {
    examined: i64,
    contradictions: i64,
    unverified: i64,
    contradicted: BTreeSet<String>,
    unverified_ids: BTreeSet<String>,
}

impl Acc {
    fn examine(&mut self) {
        self.examined += 1;
    }
    fn contradict(&mut self, decision_id: &str) {
        self.contradictions += 1;
        self.contradicted.insert(decision_id.to_string());
    }
    fn unverify(&mut self, decision_id: &str) {
        self.unverified += 1;
        self.unverified_ids.insert(decision_id.to_string());
    }
}

fn check(id: &str, label: &str, acc: &Acc, detail: &str) -> IntegrityCheck {
    let status = if acc.contradictions > 0 {
        IntegrityCheckStatus::Issues
    } else if acc.unverified > 0 {
        IntegrityCheckStatus::Unverified
    } else if acc.examined > 0 {
        IntegrityCheckStatus::Clean
    } else {
        IntegrityCheckStatus::NotChecked
    };
    IntegrityCheck {
        id: id.to_string(),
        label: label.to_string(),
        status,
        examined: acc.examined,
        contradictions: acc.contradictions,
        unverified: acc.unverified,
        detail: detail.to_string(),
    }
}

/// Audit the supplied records. Pure and deterministic for the same input.
/// `duplicate_links` is read separately because a job linked to more than one
/// decision cannot be seen from a single record.
pub fn audit(
    decisions: &[DecisionRecord],
    jobs: &HashMap<String, JobInfo>,
    job_providers: &HashMap<String, String>,
    duplicate_links: &[(String, i64)],
    generated_at_ms: i64,
    scan_limit: i64,
    scan_truncated: bool,
) -> EvidenceIntegrityReport {
    let mut choice = Acc::default();
    let mut label = Acc::default();
    let mut task = Acc::default();
    let mut provider = Acc::default();
    let mut model = Acc::default();
    let mut timestamp = Acc::default();
    let mut status = Acc::default();
    let mut target = Acc::default();
    let mut scores = Acc::default();
    let mut findings: Vec<IntegrityFinding> = Vec::new();

    let mut push = |decision_id: &str, kind: &str, detail: String, action: &str| {
        findings.push(IntegrityFinding {
            decision_id: Some(decision_id.to_string()),
            kind: kind.to_string(),
            severity: FindingSeverity::Contradiction,
            detail,
            action: action.to_string(),
        });
    };

    for record in decisions {
        let id = record.decision_id.as_str();
        let chosen = matches!(
            record.selection,
            Selection::Recommended | Selection::Alternative
        );
        let selected = record.selected.as_ref();

        if chosen {
            choice.examine();
            match selected {
                None => {
                    choice.contradict(id);
                    push(
                        id,
                        "choice_missing_identity",
                        "a candidate was chosen but no selected provider is stored".into(),
                        "Leave the record excluded. The choice cannot be reconstructed from a job.",
                    );
                }
                Some(identity) if !record.summary.candidates.contains(identity) => {
                    choice.contradict(id);
                    push(
                        id,
                        "choice_outside_candidates",
                        format!(
                            "chosen provider {} is not in this decision's candidate list",
                            identity.provider_id
                        ),
                        "Do not link a job. The record stays excluded; no candidate is invented.",
                    );
                }
                Some(_) => {}
            }

            if let Some(identity) = selected {
                if record.selection == Selection::Recommended {
                    match record.recommended.as_ref() {
                        Some(recommended) if recommended != identity => {
                            label.examine();
                            label.contradict(id);
                            push(
                                id,
                                "recommendation_label_mismatch",
                                format!(
                                    "selection is recorded as recommended, but the chosen provider is {}, not the stored recommendation {}",
                                    identity.provider_id, recommended.provider_id
                                ),
                                "Leave both facts as stored. The chosen identity remains authoritative; no label is rewritten.",
                            );
                        }
                        Some(_) => label.examine(),
                        None => {
                            label.examine();
                            label.unverify(id);
                        }
                    }
                } else {
                    label.examine();
                }
            }
        }

        if let Some(job_id) = record.job_id.as_deref() {
            target.examine();
            if let Some(job) = jobs.get(job_id) {
                let stored_provider = job_providers.get(job_id);

                task.examine();
                if !job_type_supports_category(&job.job_type, &record.task_category) {
                    task.contradict(id);
                    push(
                        id,
                        "job_task_mismatch",
                        format!(
                            "linked job type {} cannot belong to a {} decision",
                            job.job_type, record.task_category
                        ),
                        "Do not relink automatically. Inspect the job and treat the record as excluded.",
                    );
                }

                provider.examine();
                match (selected, stored_provider) {
                    (Some(identity), Some(provider_id)) if identity.provider_id != *provider_id => {
                        provider.contradict(id);
                        push(
                            id,
                            "job_provider_mismatch",
                            format!(
                                "selected provider {} but the linked job names {}",
                                identity.provider_id, provider_id
                            ),
                            "Do not change attribution. The record cannot verify the choice and stays excluded.",
                        );
                    }
                    (_, None) => provider.unverify(id),
                    (None, _) => provider.unverify(id),
                    _ => {}
                }

                model.examine();
                let selected_model = selected.and_then(|identity| identity.model_id.as_deref());
                let job_model = job
                    .resource_admission
                    .as_ref()
                    .and_then(|admission| admission.model_id.as_deref());
                match (selected_model, job_model) {
                    (Some(chosen_model), Some(ran_model)) if chosen_model != ran_model => {
                        model.contradict(id);
                        push(
                            id,
                            "job_model_mismatch",
                            format!(
                                "selected model {chosen_model} but the job's admission record names {ran_model}"
                            ),
                            "Do not rewrite either identity. Model identity is not proven for this record.",
                        );
                    }
                    (Some(_), None) | (None, _) => model.unverify(id),
                    _ => {}
                }

                timestamp.examine();
                if job.created_at_ms > record.updated_at_ms {
                    timestamp.contradict(id);
                    push(
                        id,
                        "link_before_job",
                        format!(
                            "the link timestamp {} predates the job's creation {}",
                            record.updated_at_ms, job.created_at_ms
                        ),
                        "Check clock and storage order. No timestamp is adjusted automatically.",
                    );
                } else if record.updated_at_ms < record.decided_at_ms {
                    timestamp.contradict(id);
                    push(
                        id,
                        "update_before_decision",
                        format!(
                            "the record was updated at {} before it was decided at {}",
                            record.updated_at_ms, record.decided_at_ms
                        ),
                        "Check the clock. No timestamp is adjusted automatically.",
                    );
                }

                status.examine();
                if JobOutcome::from_status(&job.status) == JobOutcome::Unknown {
                    status.contradict(id);
                    push(
                        id,
                        "unknown_job_status",
                        format!(
                            "linked job status {:?} is not a recognised lifecycle state",
                            job.status
                        ),
                        "Inspect the job row. An unrecognised status is never treated as success or failure.",
                    );
                }
            } else {
                target.unverify(id);
            }
        }

        if !record.summary.scored.is_empty() {
            scores.examine();
            let weights = RankingWeights::production();
            let mut seen = BTreeSet::new();
            let mut issue: Option<String> = None;
            for candidate in &record.summary.scored {
                let key = (candidate.provider_id.clone(), candidate.model_id.clone());
                if !seen.insert(key) {
                    issue = Some(format!(
                        "score for provider {} appears more than once",
                        candidate.provider_id
                    ));
                    break;
                }
                if !record.summary.candidates.iter().any(|identity| {
                    identity.provider_id == candidate.provider_id
                        && identity.model_id == candidate.model_id
                }) {
                    issue = Some(format!(
                        "scored provider {} is not in the candidate list",
                        candidate.provider_id
                    ));
                    break;
                }
                let expected = weights.score(candidate);
                if candidate.total != expected {
                    issue = Some(format!(
                        "provider {} total is {}, but the production weights reproduce {}",
                        candidate.provider_id, candidate.total, expected
                    ));
                    break;
                }
            }
            if record.summary.scored.len() > MAX_EVIDENCE_CANDIDATES {
                issue = Some(format!(
                    "{} score rows exceed the {MAX_EVIDENCE_CANDIDATES}-candidate bound",
                    record.summary.scored.len()
                ));
            }
            if let Some(detail) = issue {
                scores.contradict(id);
                push(
                    id,
                    "score_mismatch",
                    detail,
                    "Leave the record excluded from ranking consumers. Scores are never synthesized or normalised in place.",
                );
            }
        }
    }

    let mut duplicate = Acc {
        examined: decisions.len() as i64,
        ..Acc::default()
    };
    for (job_id, count) in duplicate_links.iter().take(MAX_DUPLICATE_LINK_ROWS) {
        duplicate.contradict("");
        findings.push(IntegrityFinding {
            decision_id: None,
            kind: "duplicate_job_attribution".into(),
            severity: FindingSeverity::Contradiction,
            detail: format!("job {job_id} is referenced by {count} routing decisions"),
            action: "Inspect the database directly. Nothing is unlinked automatically.".into(),
        });
    }

    let checks = vec![
        check(
            "candidate_membership",
            "Chosen identity is one of the candidates",
            &choice,
            "A recorded choice must be one of the identities this decision actually offered. Membership is checked against the stored candidate snapshot.",
        ),
        check(
            "selection_label",
            "Selection label agrees with the stored recommendation",
            &label,
            "A recommended selection is compared with the recommendation stored at decision time. A record with no stored recommendation is unverified, not assumed correct.",
        ),
        check(
            "job_task",
            "Linked job belongs to the decision's task",
            &task,
            "The shared job-type mapping used by linking is applied to the stored job. Nothing is relinked.",
        ),
        check(
            "job_provider",
            "Linked job names the selected provider",
            &provider,
            "Provider identity is read from the job's persisted payload. A missing provider is unverified, never inferred from a label.",
        ),
        check(
            "execution_model",
            "Execution model identity is verifiable",
            &model,
            "The job's admission record stores the model configured when the job was created. The job payload does not pin it, so a match is evidence of admission, not proof of what executed.",
        ),
        check(
            "link_timestamp",
            "Decision and job timestamps are consistent",
            &timestamp,
            "A link cannot predate the job it names, and a record cannot be updated before it was decided.",
        ),
        check(
            "job_status",
            "Linked job status is a recognised lifecycle state",
            &status,
            "Only queued, running, completed, failed and cancelled are recognised. An unknown status is never promoted to an outcome.",
        ),
        check(
            "link_target",
            "Linked job still exists",
            &target,
            "Job retention may delete a job; the decision then stays honestly linked to a missing row. No replacement is inferred.",
        ),
        check(
            "score_integrity",
            "Stored score components reproduce the production weights",
            &scores,
            "Each stored total is recomputed from its components with the unchanged production weights (compatibility 3, availability 2, admission 2, preference 1).",
        ),
        check(
            "duplicate_attribution",
            "No job is attributed to more than one decision",
            &duplicate,
            "The routing table has a unique partial index on job_id, so this is a whole-table check rather than a per-record one.",
        ),
    ];

    let mut findings_truncated = false;
    if findings.len() > MAX_INTEGRITY_FINDINGS {
        findings.truncate(MAX_INTEGRITY_FINDINGS);
        findings_truncated = true;
    }

    let contradicted: BTreeSet<String> = choice
        .contradicted
        .iter()
        .chain(label.contradicted.iter())
        .chain(task.contradicted.iter())
        .chain(provider.contradicted.iter())
        .chain(model.contradicted.iter())
        .chain(timestamp.contradicted.iter())
        .chain(status.contradicted.iter())
        .chain(scores.contradicted.iter())
        .cloned()
        .collect();
    let unverified: BTreeSet<String> = choice
        .unverified_ids
        .iter()
        .chain(label.unverified_ids.iter())
        .chain(provider.unverified_ids.iter())
        .chain(model.unverified_ids.iter())
        .chain(target.unverified_ids.iter())
        .cloned()
        .collect();

    EvidenceIntegrityReport {
        read_only: true,
        generated_at_ms,
        decisions_scanned: decisions.len() as i64,
        scan_limit,
        scan_truncated,
        checks_performed: checks
            .iter()
            .filter(|check| check.status != IntegrityCheckStatus::NotChecked)
            .count() as i64,
        contradictory_records: contradicted.len() as i64,
        unverified_records: unverified.len() as i64,
        checks,
        findings,
        findings_truncated,
        notes: vec![
            "This audit is read-only. It never links, repairs, reclassifies or rewrites a record.".into(),
            if scan_truncated {
                "Older decisions exist beyond the scan bound and were not audited; the counts describe the scanned population only.".into()
            } else {
                "The scan covers the whole stored decision history.".into()
            },
            "Execution model identity is recorded at job admission, not pinned in the job payload. A matching model is admission evidence; it is not proof of the model that actually produced the output.".into(),
            "Provider identity comes from the job's persisted payload and a retry reuses that payload, so NEXORA records one provider per job. NEXORA does not automatically fall back to another provider for these jobs.".into(),
            "No percentage, score or green state is derived here. A check with nothing in scope stays not_checked.".into(),
        ],
    }
}

/// Whole-table duplicate link check. Bounded; the unique index should make it
/// empty.
pub fn duplicate_job_links(
    project: &crate::project::ProjectState,
) -> Result<Vec<(String, i64)>, String> {
    let db = project.db.lock().unwrap();
    let mut statement = db
        .prepare(
            "SELECT job_id, COUNT(*) FROM routing_decisions
             WHERE job_id IS NOT NULL
             GROUP BY job_id HAVING COUNT(*) > 1
             ORDER BY job_id LIMIT ?1",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([MAX_DUPLICATE_LINK_ROWS as i64], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(|error| error.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing_feedback::{CandidateScore, DecisionSummary, Identity, Selection};

    fn identity(provider: &str, model: Option<&str>) -> Identity {
        Identity {
            provider_id: provider.into(),
            model_id: model.map(str::to_string),
        }
    }

    fn score(provider: &str, compatibility: u8) -> CandidateScore {
        let mut score = CandidateScore {
            provider_id: provider.into(),
            model_id: None,
            compatibility,
            availability: 1,
            admission: 1,
            preference: 1,
            total: 0,
        };
        score.total = RankingWeights::production().score(&score);
        score
    }

    fn summary(candidates: Vec<Identity>, scored: Vec<CandidateScore>) -> DecisionSummary {
        DecisionSummary {
            candidates,
            scored,
            blocked_count: 0,
            reasons: Vec::new(),
            unknowns: Vec::new(),
            snapshot_age_ms: 0,
            snapshot_stale: false,
            snapshot_available: true,
            models_discovered: true,
        }
    }

    fn record(
        id: &str,
        selected: Option<Identity>,
        candidates: Vec<Identity>,
        scored: Vec<CandidateScore>,
        job_id: Option<&str>,
    ) -> DecisionRecord {
        DecisionRecord {
            decision_id: id.into(),
            schema_version: 1,
            decided_at_ms: 1_000,
            task_category: "text_to_image".into(),
            outcome: "recommended".into(),
            confidence: "high".into(),
            recommended: candidates.first().cloned(),
            selected,
            selection: Selection::Recommended,
            job_id: job_id.map(str::to_string),
            job_status: job_id.map(|_| "completed".into()),
            job_outcome: JobOutcome::Succeeded,
            output_evaluation: crate::routing_feedback::OutputEvaluation::Unreviewed,
            rating: None,
            feedback_note: None,
            updated_at_ms: 2_000,
            summary: summary(candidates, scored),
        }
    }

    fn job(id: &str, created_at_ms: i64) -> JobInfo {
        JobInfo {
            job_id: id.into(),
            job_type: "image.generate".into(),
            status: "completed".into(),
            created_at_ms,
            updated_at_ms: created_at_ms,
            started_at_ms: Some(created_at_ms),
            completed_at_ms: Some(created_at_ms + 1),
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
            routing_decision: crate::jobs::JobRoutingLink::recorded(
                "x".into(),
                "recommended".into(),
            ),
        }
    }

    fn audit_one(record: DecisionRecord) -> EvidenceIntegrityReport {
        let mut jobs = HashMap::new();
        let mut providers = HashMap::new();
        if let Some(job_id) = record.job_id.clone() {
            jobs.insert(job_id.clone(), job(&job_id, 1_500));
            providers.insert(job_id, "local.a1111".into());
        }
        audit(&[record], &jobs, &providers, &[], 3_000, 2_000, false)
    }

    #[test]
    fn an_empty_scan_reports_not_checked_rather_than_clean() {
        let report = audit(
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &[],
            3_000,
            2_000,
            false,
        );
        assert!(report.read_only);
        assert_eq!(report.checks_performed, 0);
        assert!(
            report
                .checks
                .iter()
                .all(|check| check.status == IntegrityCheckStatus::NotChecked)
        );
        assert!(report.findings.is_empty());
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("covers the whole"))
        );
    }

    #[test]
    fn a_consistent_record_has_no_contradiction_and_missing_model_is_unverified() {
        let selected = identity("local.a1111", None);
        let report = audit_one(record(
            "00000000-0000-0000-0000-000000000001",
            Some(selected.clone()),
            vec![selected.clone(), identity("cloud.gemini", None)],
            vec![score("local.a1111", 3), score("cloud.gemini", 2)],
            Some("job-1"),
        ));
        assert_eq!(report.contradictory_records, 0);
        assert!(report.findings.is_empty());
        let model = report
            .checks
            .iter()
            .find(|check| check.id == "execution_model")
            .unwrap();
        assert_eq!(model.status, IntegrityCheckStatus::Unverified);
        assert_eq!(model.unverified, 1);
    }

    #[test]
    fn a_choice_outside_the_candidate_list_is_a_contradiction() {
        let report = audit_one(record(
            "00000000-0000-0000-0000-000000000002",
            Some(identity("local.ghost", None)),
            vec![
                identity("local.a1111", None),
                identity("cloud.gemini", None),
            ],
            vec![score("local.a1111", 3), score("cloud.gemini", 2)],
            None,
        ));
        assert_eq!(report.contradictory_records, 1);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.kind == "choice_outside_candidates")
        );
        let choice = report
            .checks
            .iter()
            .find(|check| check.id == "candidate_membership")
            .unwrap();
        assert_eq!(choice.status, IntegrityCheckStatus::Issues);
    }

    #[test]
    fn a_score_total_that_does_not_reproduce_the_weights_is_a_contradiction() {
        let selected = identity("local.a1111", None);
        let mut wrong = score("local.a1111", 3);
        wrong.total += 1;
        let report = audit_one(record(
            "00000000-0000-0000-0000-000000000003",
            Some(selected.clone()),
            vec![selected.clone(), identity("cloud.gemini", None)],
            vec![wrong, score("cloud.gemini", 2)],
            None,
        ));
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.kind == "score_mismatch")
        );
    }

    #[test]
    fn duplicate_attribution_is_reported_without_unlinking() {
        let report = audit(
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &[("job-1".into(), 2)],
            3_000,
            2_000,
            false,
        );
        assert_eq!(
            report.duplicate_attribution_status(),
            IntegrityCheckStatus::Issues
        );
        assert_eq!(report.findings[0].kind, "duplicate_job_attribution");
        assert_eq!(report.findings[0].severity, FindingSeverity::Contradiction);
    }

    #[test]
    fn findings_are_bounded_and_truncation_is_explicit() {
        let candidates = vec![
            identity("local.a1111", None),
            identity("cloud.gemini", None),
        ];
        let records: Vec<DecisionRecord> = (0..13)
            .map(|index| {
                record(
                    &format!("00000000-0000-0000-0000-{index:012}"),
                    Some(identity("local.ghost", None)),
                    candidates.clone(),
                    vec![score("local.a1111", 3), score("cloud.gemini", 2)],
                    None,
                )
            })
            .collect();
        let report = audit(
            &records,
            &HashMap::new(),
            &HashMap::new(),
            &[],
            3_000,
            2_000,
            false,
        );
        assert_eq!(report.contradictory_records, 13);
        assert_eq!(report.findings.len(), MAX_INTEGRITY_FINDINGS);
        assert!(report.findings_truncated);
    }

    impl EvidenceIntegrityReport {
        fn duplicate_attribution_status(&self) -> IntegrityCheckStatus {
            self.checks
                .iter()
                .find(|check| check.id == "duplicate_attribution")
                .unwrap()
                .status
        }
    }
}
