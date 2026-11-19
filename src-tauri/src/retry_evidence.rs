//! Phase 2A.17 — retry and attempt evidence, reconciled from stored job rows
//! and the attempt-level events the lifecycle already writes.
//!
//! Read-only analytics. Nothing here creates a job, retries anything, changes a
//! retry policy or is read by ranking, admission or execution.
//!
//! ## What the stored evidence actually says
//!
//! * `jobs.attempt_count` counts **attempts that started** (the first one
//!   included): `claim` increments it, and it starts at 0.
//! * `jobs.max_attempts` is the **total** attempt budget, not a retry budget.
//!   `claim` refuses a running job once `attempt_count >= max_attempts`.
//! * A failure is always terminal: the row becomes `failed`. A retry is a
//!   transition **back to `queued`**, written as `auto_retry`, `manual_retry`
//!   or `recovered_requeued`.
//! * A **quota park is not a retry and not a failure**: it writes an
//!   `auto_retry` event *and then gives the attempt back*
//!   (`attempt_count = MAX(attempt_count-1, 0)`), so the next claim reuses the
//!   same attempt number. This module detects that signature
//!   (`next_claim.attempt_count == requeue.attempt_count`) instead of trusting
//!   the event's name.
//! * `jobs.retryable` is the classification attached to the **last** terminal
//!   transition — an offer, never proof that a retry happened.
//! * `jobs.quota_parks` / `quota_park_since_ms` record quota waiting, which is
//!   kept apart from failed attempts.
//! * `progress` events carry free text and no boundary; they are excluded at
//!   the SQL layer so a long job cannot dominate memory.
//!
//! ## Reconciliation policy (conservative by construction)
//!
//! 1. Attempts and retries come from `attempt_count`, never from summing
//!    events: `retries = attempt_count - 1`.
//! 2. Requeue events are classified by what happened next, not by their name:
//!    same attempt number → park, higher → real retry, no next claim → unknown.
//! 3. A first-attempt outcome is only stated when the evidence establishes it.
//!    A job with two attempts and no surviving requeue event is `unverified`,
//!    never "failed".
//! 4. Duplicate events never inflate a count; contradictions are reported, not
//!    resolved silently.
//! 5. Rates carry their denominator and the sample level; a zero denominator
//!    yields `null`, never 0%.

use crate::latency_evidence::{Distribution, distribution};
use crate::project::ProjectState;
use crate::routing_feedback::{EvidenceLevel, MIN_SAMPLE, Ratio, USABLE_SAMPLE};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const RETRY_SCHEMA_VERSION: u32 = 1;

/// One job, reduced to the fields attempt reconciliation needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryJob {
    pub job_id: String,
    pub task: String,
    pub status: String,
    pub attempt_count: u32,
    pub max_attempts: u32,
    pub retryable: bool,
    pub quota_parks: u32,
    pub error_code: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
}

/// One attempt-level event. `progress` events are excluded by the loader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryEvent {
    pub job_id: String,
    pub event_id: i64,
    pub event_type: String,
    pub to_status: Option<String>,
    pub attempt_count: u32,
    pub created_at_ms: i64,
}

/// The outcome of the first attempt, as far as the evidence proves it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FirstAttemptOutcome {
    /// Never claimed.
    #[default]
    NotStarted,
    Completed,
    Failed,
    Cancelled,
    /// First attempt still running.
    Running,
    /// Parked behind a provider window; the attempt was handed back.
    WaitingForQuota,
    /// A retry is known to have happened, but no evidence survives of how the
    /// first attempt ended (legacy or pruned history).
    Unverified,
    /// The columns and the event log disagree.
    Contradictory,
}

fn is_requeue(event_type: &str) -> bool {
    matches!(
        event_type,
        "auto_retry" | "manual_retry" | "recovered_requeued"
    )
}

fn is_terminal(to_status: Option<&str>) -> bool {
    matches!(to_status, Some("completed" | "failed" | "cancelled"))
}

/// Per-job reconciliation result. Every field is either measured or an explicit
/// count of what could not be measured.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobFacts {
    pub attempts: u32,
    pub retries: u32,
    pub retry_requeues: u32,
    pub park_requeues: u32,
    pub unverified_requeues: u32,
    pub claim_events: u32,
    pub terminal_events: u32,
    pub duplicate_events: u32,
    pub out_of_order_events: u32,
    pub legacy: bool,
    pub missing_history: bool,
    pub contradictory: bool,
    pub retry_waits: Vec<i64>,
    pub invalid_waits: u32,
    pub first: FirstAttemptOutcome,
}

/// Reconcile one job against its own attempt events. Pure and deterministic:
/// events are consumed in `event_id` order and nothing is inferred from names
/// alone.
pub fn reconcile(job: &RetryJob, events: &[RetryEvent]) -> JobFacts {
    let attempts = job.attempt_count;
    let retries = attempts.saturating_sub(1);
    let mut facts = JobFacts {
        attempts,
        retries,
        ..JobFacts::default()
    };

    let mut ordered: Vec<&RetryEvent> = events.iter().collect();
    ordered.sort_by_key(|event| event.event_id);

    let mut terminal_keys: BTreeSet<(Option<String>, u32)> = BTreeSet::new();
    let mut terminal_raw = 0i64;
    let mut claim_numbers: Vec<u32> = Vec::new();

    for (index, event) in ordered.iter().enumerate() {
        match event.event_type.as_str() {
            "claimed" => {
                facts.claim_events += 1;
                claim_numbers.push(event.attempt_count);
            }
            _ if is_terminal(event.to_status.as_deref()) => {
                terminal_raw += 1;
                terminal_keys.insert((event.to_status.clone(), event.attempt_count));
            }
            _ => {}
        }
        if is_requeue(&event.event_type) {
            // What happened next decides what this requeue was: a park hands the
            // attempt back, a retry advances it, and no next claim establishes
            // nothing at all.
            let next_claim = ordered[index + 1..]
                .iter()
                .find(|candidate| candidate.event_type == "claimed");
            match next_claim {
                Some(claim) if claim.attempt_count == event.attempt_count => {
                    facts.park_requeues += 1;
                }
                Some(claim) if claim.attempt_count > event.attempt_count => {
                    facts.retry_requeues += 1;
                    match claim.created_at_ms.checked_sub(event.created_at_ms) {
                        Some(wait) if wait >= 0 => facts.retry_waits.push(wait),
                        _ => facts.invalid_waits += 1,
                    }
                }
                _ => facts.unverified_requeues += 1,
            }
        }
        if index > 0 && event.created_at_ms < ordered[index - 1].created_at_ms {
            facts.out_of_order_events += 1;
        }
    }

    facts.terminal_events = terminal_keys.len() as u32;
    let terminal_duplicates = terminal_raw.saturating_sub(terminal_keys.len() as i64);
    let distinct_claims: BTreeSet<u32> = claim_numbers.iter().copied().collect();
    let repeated_claims = (claim_numbers.len() as i64 - distinct_claims.len() as i64)
        .saturating_sub(facts.park_requeues as i64);
    facts.duplicate_events = (terminal_duplicates + repeated_claims).max(0) as u32;

    facts.legacy = attempts >= 1 && ordered.is_empty();
    facts.missing_history = facts.retry_requeues < retries;
    facts.contradictory = facts.retry_requeues > retries
        || (attempts <= 1 && facts.retry_requeues > 0)
        || (job.status == "queued" && attempts == 0 && facts.retry_requeues > 0);

    facts.first = first_attempt(job, &facts);
    facts
}

fn first_attempt(job: &RetryJob, facts: &JobFacts) -> FirstAttemptOutcome {
    if facts.contradictory {
        return FirstAttemptOutcome::Contradictory;
    }
    if facts.attempts == 0 {
        return FirstAttemptOutcome::NotStarted;
    }
    if facts.attempts >= 2 {
        // A second attempt can only begin after the first ended, and only a
        // failure sends a job back to the queue. Without the requeue event we
        // know it was retried but not how the first attempt ended.
        return if facts.retry_requeues >= 1 {
            FirstAttemptOutcome::Failed
        } else {
            FirstAttemptOutcome::Unverified
        };
    }
    match job.status.as_str() {
        "completed" => FirstAttemptOutcome::Completed,
        "failed" => FirstAttemptOutcome::Failed,
        "cancelled" => FirstAttemptOutcome::Cancelled,
        "running" => FirstAttemptOutcome::Running,
        // Queued after one attempt: either a retry is waiting or the attempt was
        // parked and handed back. A park is not a failed attempt.
        _ if facts.retry_requeues > 0 => FirstAttemptOutcome::Failed,
        _ => FirstAttemptOutcome::WaitingForQuota,
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstAttemptCounts {
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub running: i64,
    pub waiting_for_quota: i64,
    pub unverified: i64,
    pub contradictory: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryCounts {
    /// Jobs whose attempt count is 2 or more.
    pub jobs_with_retries: i64,
    /// Verified re-attempts (`attempt_count - 1`, summed).
    pub retries: i64,
    pub jobs_with_multiple_retries: i64,
    pub requeue_events: i64,
    pub park_requeues: i64,
    pub unverified_requeues: i64,
    pub completed_after_retry: i64,
    pub failed_after_retry: i64,
    pub cancelled_after_retry: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptCounts {
    pub observed: i64,
    pub open: i64,
    pub closed: i64,
    pub claim_events: i64,
    pub failed_events: i64,
    pub completed_events: i64,
    pub cancelled_events: i64,
    pub missing_terminal_evidence: i64,
    pub duplicate_events: i64,
    pub out_of_order_events: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureCounts {
    pub failed_jobs: i64,
    pub retryable: i64,
    pub non_retryable: i64,
    pub unclassified: i64,
    /// Still eligible for a manual retry when this was read.
    pub retry_available: i64,
    pub exhausted: i64,
    pub exhausted_share: Ratio,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCounts {
    pub parks: i64,
    pub parked_jobs: i64,
    pub parked_then_completed: i64,
    pub parked_then_failed: i64,
    pub parked_still_waiting: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryWait {
    pub samples: i64,
    pub invalid: i64,
    pub unverified: i64,
    pub distribution: Option<Distribution>,
    pub status: EvidenceLevel,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityCounts {
    pub jobs_without_events: i64,
    pub legacy_jobs: i64,
    pub missing_history_jobs: i64,
    pub contradictory_jobs: i64,
    pub duplicate_events: i64,
    pub out_of_order_events: i64,
    pub unverified_requeues: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryStratum {
    pub task: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub jobs: i64,
    pub eligible: i64,
    pub retried: i64,
    pub retry_rate: Ratio,
    pub first_attempt_completed: i64,
    pub exhausted: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryReport {
    pub schema_version: u32,
    pub jobs: i64,
    /// Jobs that ran at least one attempt.
    pub eligible: i64,
    pub never_started: i64,
    pub first_attempt: FirstAttemptCounts,
    pub retries: RetryCounts,
    pub retry_rate: Ratio,
    pub first_attempt_completion: Ratio,
    pub attempts: AttemptCounts,
    pub failures: FailureCounts,
    pub quota: QuotaCounts,
    pub retry_wait: RetryWait,
    pub integrity: IntegrityCounts,
    pub by_task: Vec<RetryStratum>,
    pub by_provider: Vec<RetryStratum>,
    pub by_model: Vec<RetryStratum>,
    pub notes: Vec<String>,
}

/// The shared ratio shape: integer percent, `None` on a zero denominator, and
/// the same sample policy the rest of the report uses.
fn share(numerator: i64, denominator: i64) -> Ratio {
    let level = if denominator < MIN_SAMPLE {
        EvidenceLevel::Insufficient
    } else if denominator < USABLE_SAMPLE {
        EvidenceLevel::Preliminary
    } else {
        EvidenceLevel::Usable
    };
    Ratio {
        numerator,
        denominator,
        percent: (denominator > 0)
            .then(|| ((numerator as f64 / denominator as f64) * 100.0).round() as u32),
        level,
    }
}

#[derive(Default)]
struct StratumAccumulator {
    jobs: i64,
    eligible: i64,
    retried: i64,
    first_completed: i64,
    exhausted: i64,
}

impl StratumAccumulator {
    fn finish(self, task: String, provider: Option<String>, model: Option<String>) -> RetryStratum {
        RetryStratum {
            task,
            provider,
            model,
            jobs: self.jobs,
            eligible: self.eligible,
            retried: self.retried,
            retry_rate: share(self.retried, self.eligible),
            first_attempt_completed: self.first_completed,
            exhausted: self.exhausted,
        }
    }
}

/// Build the whole report from job rows and their attempt events. Pure: the
/// same input always yields exactly the same report, in the same order.
pub fn build(jobs: &[RetryJob], events: &[RetryEvent]) -> RetryReport {
    let mut by_job: BTreeMap<&str, Vec<&RetryEvent>> = BTreeMap::new();
    for event in events {
        by_job.entry(event.job_id.as_str()).or_default().push(event);
    }

    let mut first = FirstAttemptCounts::default();
    let mut retries = RetryCounts::default();
    let mut attempts = AttemptCounts::default();
    let mut failures = FailureCounts::default();
    let mut quota = QuotaCounts::default();
    let mut integrity = IntegrityCounts::default();
    let mut waits: Vec<i64> = Vec::new();
    let mut invalid_waits = 0i64;
    let mut eligible = 0i64;
    let mut never_started = 0i64;
    let mut by_task: BTreeMap<String, StratumAccumulator> = BTreeMap::new();
    let mut by_provider: BTreeMap<(String, String), StratumAccumulator> = BTreeMap::new();
    let mut by_model: BTreeMap<(String, Option<String>, Option<String>), StratumAccumulator> =
        BTreeMap::new();

    for job in jobs {
        let empty: Vec<&RetryEvent> = Vec::new();
        let job_events = by_job.get(job.job_id.as_str()).unwrap_or(&empty);
        let owned: Vec<RetryEvent> = job_events.iter().map(|event| (*event).clone()).collect();
        let facts = reconcile(job, &owned);

        match facts.first {
            FirstAttemptOutcome::Completed => first.completed += 1,
            FirstAttemptOutcome::Failed => first.failed += 1,
            FirstAttemptOutcome::Cancelled => first.cancelled += 1,
            FirstAttemptOutcome::Running => first.running += 1,
            FirstAttemptOutcome::WaitingForQuota => first.waiting_for_quota += 1,
            FirstAttemptOutcome::Unverified => first.unverified += 1,
            FirstAttemptOutcome::Contradictory => first.contradictory += 1,
            FirstAttemptOutcome::NotStarted => {}
        }

        if facts.attempts == 0 {
            never_started += 1;
        } else {
            eligible += 1;
        }

        retries.retries += facts.retries as i64;
        retries.requeue_events += (facts.retry_requeues + facts.park_requeues) as i64;
        retries.park_requeues += facts.park_requeues as i64;
        retries.unverified_requeues += facts.unverified_requeues as i64;
        if facts.retries >= 1 {
            retries.jobs_with_retries += 1;
            match job.status.as_str() {
                "completed" => retries.completed_after_retry += 1,
                "failed" => retries.failed_after_retry += 1,
                "cancelled" => retries.cancelled_after_retry += 1,
                _ => {}
            }
        }
        if facts.retries >= 2 {
            retries.jobs_with_multiple_retries += 1;
        }

        attempts.observed += facts.attempts as i64;
        if job.status == "running" && facts.attempts >= 1 {
            attempts.open += 1;
        }
        attempts.closed +=
            facts.attempts as i64 - i64::from(job.status == "running" && facts.attempts >= 1);
        attempts.claim_events += facts.claim_events as i64;
        attempts.duplicate_events += facts.duplicate_events as i64;
        attempts.out_of_order_events += facts.out_of_order_events as i64;
        for event in job_events.iter() {
            match event.to_status.as_deref() {
                Some("completed") => attempts.completed_events += 1,
                Some("failed") => attempts.failed_events += 1,
                Some("cancelled") => attempts.cancelled_events += 1,
                _ => {}
            }
        }
        let evidenced = facts.terminal_events as i64;
        let closed_here =
            facts.attempts as i64 - i64::from(job.status == "running" && facts.attempts >= 1);
        attempts.missing_terminal_evidence += (closed_here - evidenced).max(0);

        if job.status == "failed" {
            failures.failed_jobs += 1;
            // The stored retry offer is the classification; a failure with
            // neither an offer nor an error code is genuinely unclassified.
            if job.retryable {
                failures.retryable += 1;
            } else if job.error_code.is_none() {
                failures.unclassified += 1;
            } else {
                failures.non_retryable += 1;
            }
            if job.retryable && facts.attempts < job.max_attempts {
                failures.retry_available += 1;
            }
            if facts.attempts >= job.max_attempts {
                failures.exhausted += 1;
            }
        }

        if job.quota_parks > 0 {
            quota.parks += job.quota_parks as i64;
            quota.parked_jobs += 1;
            match job.status.as_str() {
                "completed" => quota.parked_then_completed += 1,
                "failed" => quota.parked_then_failed += 1,
                _ => quota.parked_still_waiting += 1,
            }
        }

        if job_events.is_empty() {
            integrity.jobs_without_events += 1;
        }
        if facts.legacy {
            integrity.legacy_jobs += 1;
        }
        if facts.missing_history {
            integrity.missing_history_jobs += 1;
        }
        if facts.contradictory {
            integrity.contradictory_jobs += 1;
        }
        integrity.duplicate_events += facts.duplicate_events as i64;
        integrity.out_of_order_events += facts.out_of_order_events as i64;
        integrity.unverified_requeues += facts.unverified_requeues as i64;

        waits.extend(facts.retry_waits.iter().copied());
        invalid_waits += facts.invalid_waits as i64;

        let task = job.task.clone();
        let entry = by_task.entry(task.clone()).or_default();
        let eligible_here = eligible_job(&facts);
        accumulate(entry, &facts, job, eligible_here);
        if let Some(provider) = &job.provider_id {
            let entry = by_provider
                .entry((task.clone(), provider.clone()))
                .or_default();
            accumulate(entry, &facts, job, eligible_here);
            let entry = by_model
                .entry((task, Some(provider.clone()), job.model_id.clone()))
                .or_default();
            accumulate(entry, &facts, job, eligible_here);
        }
    }

    failures.exhausted_share = share(failures.exhausted, failures.failed_jobs);

    waits.sort_unstable();
    let wait_samples = waits.len() as i64;
    let retry_wait = RetryWait {
        samples: wait_samples,
        invalid: invalid_waits,
        unverified: integrity.unverified_requeues,
        distribution: distribution(&waits),
        status: if wait_samples < MIN_SAMPLE {
            EvidenceLevel::Insufficient
        } else if wait_samples < USABLE_SAMPLE {
            EvidenceLevel::Preliminary
        } else {
            EvidenceLevel::Usable
        },
    };

    let mut notes = vec![
        "Attempts and retries come from the stored attempt count, never from summing events: retries = attempts − 1."
            .to_string(),
        "A quota park writes an auto-retry event and then hands the attempt back, so it is counted as quota waiting, never as a retry or a failure."
            .to_string(),
        "A requeue event is classified by what happened next: the same attempt number means a park, a higher one a real retry."
            .to_string(),
        "The retry rate denominator is every job that ran at least one attempt; jobs that never started are excluded."
            .to_string(),
        "A first-attempt outcome is only stated when the evidence establishes it; a retried job whose requeue event is gone is reported as unverified."
            .to_string(),
        format!(
            "Rates are shown at {MIN_SAMPLE} observations or more; percentiles of retry waits use nearest rank."
        ),
    ];
    if jobs.is_empty() {
        notes.push("No jobs have been recorded yet.".into());
    }

    RetryReport {
        schema_version: RETRY_SCHEMA_VERSION,
        jobs: jobs.len() as i64,
        eligible,
        never_started,
        first_attempt_completion: share(
            first.completed,
            first.completed + first.failed + first.cancelled,
        ),
        first_attempt: first,
        retry_rate: share(retries.jobs_with_retries, eligible),
        retries,
        attempts,
        failures,
        quota,
        retry_wait,
        integrity,
        by_task: by_task
            .into_iter()
            .map(|(task, entry)| entry.finish(task, None, None))
            .collect(),
        by_provider: by_provider
            .into_iter()
            .map(|((task, provider), entry)| entry.finish(task, Some(provider), None))
            .collect(),
        by_model: by_model
            .into_iter()
            .map(|((task, provider, model), entry)| entry.finish(task, provider, model))
            .collect(),
        notes,
    }
}

fn eligible_job(facts: &JobFacts) -> bool {
    facts.attempts >= 1
}

fn accumulate(entry: &mut StratumAccumulator, facts: &JobFacts, job: &RetryJob, eligible: bool) {
    entry.jobs += 1;
    if eligible {
        entry.eligible += 1;
    }
    if facts.retries >= 1 {
        entry.retried += 1;
    }
    if facts.first == FirstAttemptOutcome::Completed {
        entry.first_completed += 1;
    }
    if job.status == "failed" && facts.attempts >= job.max_attempts {
        entry.exhausted += 1;
    }
}

/// Two bounded reads: one for jobs, one for attempt-level events. `progress`
/// events are filtered in SQL so a long generation cannot fill memory with
/// display strings, and no payload is loaded — provider and model are extracted
/// by SQLite.
pub fn report(project: &ProjectState) -> Result<RetryReport, rusqlite::Error> {
    let (jobs, events) = {
        let db = project.db.lock().unwrap();
        let jobs = {
            let mut statement = db.prepare(
                "SELECT j.job_id, j.status, j.attempt_count, j.max_attempts, j.retryable,
                        j.quota_parks, j.error_code, j.job_type,
                        json_extract(j.payload_json, '$.providerId'),
                        json_extract(a.record_json, '$.modelId'),
                        d.task_category
                   FROM jobs j
                   LEFT JOIN job_resource_admissions a ON a.job_id = j.job_id
                   LEFT JOIN routing_decisions d ON d.job_id = j.job_id
                  ORDER BY j.created_at_ms ASC, j.job_id ASC",
            )?;
            let rows = statement.query_map([], |row| {
                let job_type: String = row.get(7)?;
                let task: Option<String> = row.get(10)?;
                Ok(RetryJob {
                    job_id: row.get(0)?,
                    task: task.unwrap_or(job_type),
                    status: row.get(1)?,
                    attempt_count: row.get(2)?,
                    max_attempts: row.get(3)?,
                    retryable: row.get(4)?,
                    quota_parks: row.get(5)?,
                    error_code: row.get(6)?,
                    provider_id: row.get(8)?,
                    model_id: row.get(9)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let events = {
            let mut statement = db.prepare(
                "SELECT job_id, event_id, event_type, to_status, attempt_count, created_at_ms
                   FROM job_events
                  WHERE event_type <> 'progress'
                  ORDER BY job_id ASC, event_id ASC",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(RetryEvent {
                    job_id: row.get(0)?,
                    event_id: row.get(1)?,
                    event_type: row.get(2)?,
                    to_status: row.get(3)?,
                    attempt_count: row.get(4)?,
                    created_at_ms: row.get(5)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        (jobs, events)
    };
    Ok(build(&jobs, &events))
}

#[cfg(test)]
mod tests;
