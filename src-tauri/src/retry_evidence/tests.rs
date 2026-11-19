//! Phase 2A.17 tests: the reconciliation policy, not just execution.

use super::*;

fn job(id: &str, status: &str, attempts: u32, max_attempts: u32) -> RetryJob {
    RetryJob {
        job_id: id.into(),
        task: "text_to_image".into(),
        status: status.into(),
        attempt_count: attempts,
        max_attempts,
        retryable: false,
        quota_parks: 0,
        error_code: None,
        provider_id: Some("local.a1111".into()),
        model_id: Some("sdxl.safetensors".into()),
    }
}

fn event(
    job_id: &str,
    event_id: i64,
    event_type: &str,
    to_status: Option<&str>,
    attempt_count: u32,
    created_at_ms: i64,
) -> RetryEvent {
    RetryEvent {
        job_id: job_id.into(),
        event_id,
        event_type: event_type.into(),
        to_status: to_status.map(str::to_string),
        attempt_count,
        created_at_ms,
    }
}

fn claim(id: &str, event_id: i64, attempt: u32, at: i64) -> RetryEvent {
    event(id, event_id, "claimed", Some("running"), attempt, at)
}

fn requeue(id: &str, event_id: i64, kind: &str, attempt: u32, at: i64) -> RetryEvent {
    event(id, event_id, kind, Some("queued"), attempt, at)
}

fn terminal(id: &str, event_id: i64, to: &str, attempt: u32, at: i64) -> RetryEvent {
    event(id, event_id, to, Some(to), attempt, at)
}

fn created(id: &str, at: i64) -> RetryEvent {
    event(id, 1, "created", Some("queued"), 0, at)
}

#[test]
fn an_empty_project_reports_no_measurement_not_zero_percent() {
    let report = build(&[], &[]);
    assert_eq!(report.jobs, 0);
    assert_eq!(report.eligible, 0);
    assert_eq!(report.retry_rate.percent, None);
    assert_eq!(report.retry_rate.level, EvidenceLevel::Insufficient);
    assert_eq!(report.first_attempt_completion.percent, None);
    assert_eq!(report.retry_wait.samples, 0);
    assert!(report.retry_wait.distribution.is_none());
    assert!(report.by_task.is_empty());
    assert!(report.notes.iter().any(|note| note.contains("No jobs")));
}

#[test]
fn a_single_first_attempt_completion_is_counted_once() {
    let jobs = vec![job("a", "completed", 1, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_500),
        terminal("a", 3, "completed", 1, 4_000),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.eligible, 1);
    assert_eq!(report.first_attempt.completed, 1);
    assert_eq!(report.first_attempt.failed, 0);
    assert_eq!(report.retries.jobs_with_retries, 0);
    assert_eq!(report.retries.retries, 0);
    assert_eq!(report.retry_rate.numerator, 0);
    assert_eq!(report.retry_rate.denominator, 1);
    assert_eq!(report.retry_rate.percent, Some(0));
    assert_eq!(report.attempts.observed, 1);
    assert_eq!(report.attempts.missing_terminal_evidence, 0);
    assert_eq!(report.integrity.duplicate_events, 0);
}

#[test]
fn a_failed_first_attempt_is_not_a_retry() {
    let jobs = vec![job("a", "failed", 1, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_500),
        terminal("a", 3, "failed", 1, 4_000),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.first_attempt.failed, 1);
    assert_eq!(report.retries.jobs_with_retries, 0);
    assert_eq!(report.retry_rate.percent, Some(0));
    assert_eq!(report.failures.failed_jobs, 1);
}

#[test]
fn a_first_attempt_cancellation_stays_cancelled() {
    let jobs = vec![job("a", "cancelled", 1, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_500),
        terminal("a", 3, "cancelled", 1, 4_000),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.first_attempt.cancelled, 1);
    assert_eq!(report.retries.jobs_with_retries, 0);
    assert_eq!(report.failures.failed_jobs, 0);
}

#[test]
fn a_completion_after_one_retry_counts_the_first_attempt_as_failed() {
    let jobs = vec![job("a", "completed", 2, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 2_000),
        requeue("a", 3, "auto_retry", 1, 5_000),
        claim("a", 4, 2, 9_000),
        terminal("a", 5, "completed", 2, 12_000),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.first_attempt.failed, 1);
    assert_eq!(report.first_attempt.completed, 0);
    assert_eq!(report.retries.jobs_with_retries, 1);
    assert_eq!(report.retries.retries, 1);
    assert_eq!(report.retries.completed_after_retry, 1);
    assert_eq!(report.retry_rate.percent, Some(100));
    assert_eq!(report.retry_wait.samples, 1);
    assert_eq!(
        report.retry_wait.distribution, None,
        "one wait is not a distribution"
    );
    assert_eq!(report.integrity.missing_history_jobs, 0);
}

#[test]
fn multiple_retries_are_counted_and_measured_as_waits() {
    let jobs = vec![job("a", "completed", 3, 4)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 2_000),
        requeue("a", 3, "auto_retry", 1, 5_000),
        claim("a", 4, 2, 8_000),
        requeue("a", 5, "manual_retry", 2, 9_000),
        claim("a", 6, 3, 9_500),
        terminal("a", 7, "completed", 3, 20_000),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.retries.jobs_with_retries, 1);
    assert_eq!(report.retries.jobs_with_multiple_retries, 1);
    assert_eq!(report.retries.retries, 2);
    assert_eq!(report.retry_wait.samples, 2);
    assert_eq!(report.retry_wait.invalid, 0);
    assert_eq!(report.attempts.observed, 3);
    assert_eq!(report.attempts.claim_events, 3);
    assert!(!report.integrity.contradictory_jobs.gt(&0));
}

#[test]
fn exhaustion_requires_a_failed_job_that_spent_its_budget() {
    let exhausted = job("a", "failed", 2, 2);
    let mut finished = job("b", "completed", 2, 2);
    finished.retryable = true;
    let jobs = vec![exhausted, finished];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        requeue("a", 3, "auto_retry", 1, 1_200),
        claim("a", 4, 2, 1_300),
        terminal("a", 5, "failed", 2, 1_400),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.failures.exhausted, 1);
    assert_eq!(report.failures.failed_jobs, 1);
    assert_eq!(report.failures.exhausted_share.percent, Some(100));
    // A completed job that used its whole budget is not "exhausted".
    assert_eq!(report.retries.completed_after_retry, 1);
}

#[test]
fn a_retryable_failure_without_a_retry_is_eligibility_not_a_retry() {
    let mut job = job("a", "failed", 1, 3);
    job.retryable = true;
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        terminal("a", 3, "failed", 1, 1_200),
    ];
    let report = build(&[job], &events);
    assert_eq!(report.retries.retries, 0);
    assert_eq!(report.retries.jobs_with_retries, 0);
    assert_eq!(report.failures.retryable, 1);
    assert_eq!(report.failures.retry_available, 1);
    assert_eq!(report.failures.exhausted, 0);
}

#[test]
fn a_non_retryable_failure_and_an_unclassified_failure_are_separate() {
    let mut plain = job("a", "failed", 1, 3);
    plain.error_code = Some("IMAGE_RETRY_EXHAUSTED".into());
    let mut unclassified = job("b", "failed", 1, 3);
    unclassified.error_code = None;
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        terminal("a", 3, "failed", 1, 1_200),
    ];
    let report = build(&[plain, unclassified], &events);
    assert_eq!(report.failures.failed_jobs, 2);
    assert_eq!(report.failures.non_retryable, 1);
    assert_eq!(report.failures.unclassified, 1);
    assert_eq!(report.failures.retryable, 0);
}

#[test]
fn quota_parking_is_never_a_retry_or_a_failed_attempt() {
    let mut parked = job("a", "queued", 1, 3);
    parked.quota_parks = 1;
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        requeue("a", 3, "auto_retry", 1, 1_200),
        // The park handed the attempt back: the next claim reuses number 1.
        claim("a", 4, 1, 60_000),
    ];
    let report = build(&[parked], &events);
    assert_eq!(report.retries.retries, 0);
    assert_eq!(report.retries.jobs_with_retries, 0);
    assert_eq!(report.retries.park_requeues, 1);
    assert_eq!(report.retries.requeue_events, 1);
    assert_eq!(report.first_attempt.waiting_for_quota, 1);
    assert_eq!(report.first_attempt.failed, 0);
    assert_eq!(report.quota.parks, 1);
    assert_eq!(report.quota.parked_jobs, 1);
    assert_eq!(report.retry_wait.samples, 0, "a park is not a retry wait");
    assert_eq!(
        report.integrity.duplicate_events, 0,
        "a park reuses its number by design"
    );
    assert_eq!(report.integrity.contradictory_jobs, 0);
}

#[test]
fn a_park_between_two_real_attempts_is_kept_apart() {
    let mut parked = job("a", "completed", 2, 4);
    parked.quota_parks = 1;
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        requeue("a", 3, "auto_retry", 1, 1_200),
        claim("a", 4, 1, 30_000),
        requeue("a", 5, "auto_retry", 1, 31_000),
        claim("a", 6, 2, 40_000),
        terminal("a", 7, "completed", 2, 50_000),
    ];
    let report = build(&[parked], &events);
    assert_eq!(report.retries.retries, 1);
    assert_eq!(report.retries.park_requeues, 1);
    assert_eq!(report.retry_wait.samples, 1);
    assert_eq!(report.retry_wait.distribution, None);
    assert_eq!(report.integrity.contradictory_jobs, 0);
    assert_eq!(report.retry_rate.percent, Some(100));
}

#[test]
fn a_queued_job_that_never_ran_is_excluded_from_the_rate() {
    let jobs = vec![job("a", "queued", 0, 3)];
    let events = vec![created("a", 1_000)];
    let report = build(&jobs, &events);
    assert_eq!(report.jobs, 1);
    assert_eq!(report.never_started, 1);
    assert_eq!(report.eligible, 0);
    assert_eq!(report.retry_rate.denominator, 0);
    assert_eq!(report.retry_rate.percent, None);
    assert_eq!(report.first_attempt.completed, 0);
}

#[test]
fn a_running_job_has_one_open_attempt() {
    let jobs = vec![job("a", "running", 1, 3)];
    let events = vec![created("a", 1_000), claim("a", 2, 1, 1_100)];
    let report = build(&jobs, &events);
    assert_eq!(report.first_attempt.running, 1);
    assert_eq!(report.attempts.open, 1);
    assert_eq!(report.attempts.closed, 0);
    assert_eq!(report.attempts.missing_terminal_evidence, 0);
    assert_eq!(report.retry_rate.denominator, 1);
}

#[test]
fn a_legacy_retried_job_is_unverified_not_failed() {
    let jobs = vec![job("a", "failed", 2, 3)];
    let report = build(&jobs, &[]);
    assert_eq!(report.first_attempt.unverified, 1);
    assert_eq!(report.first_attempt.failed, 0);
    assert_eq!(report.retries.retries, 1);
    assert_eq!(report.integrity.legacy_jobs, 1);
    assert_eq!(report.integrity.missing_history_jobs, 1);
    assert_eq!(report.integrity.contradictory_jobs, 0);
    assert_eq!(report.attempts.missing_terminal_evidence, 2);
}

#[test]
fn duplicate_terminal_events_never_double_count() {
    let jobs = vec![job("a", "failed", 1, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        terminal("a", 3, "failed", 1, 1_200),
        terminal("a", 4, "failed", 1, 1_300),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.integrity.duplicate_events, 1);
    assert_eq!(report.first_attempt.failed, 1);
    assert_eq!(report.attempts.missing_terminal_evidence, 0);
}

#[test]
fn out_of_order_timestamps_are_reported_not_reordered() {
    let jobs = vec![job("a", "completed", 1, 3)];
    let events = vec![
        created("a", 5_000),
        claim("a", 2, 1, 1_000),
        terminal("a", 3, "completed", 1, 4_000),
    ];
    let report = build(&jobs, &events);
    assert!(report.integrity.out_of_order_events >= 1);
    assert_eq!(report.first_attempt.completed, 1);
}

#[test]
fn a_retry_requeue_without_an_advanced_attempt_is_contradictory() {
    let jobs = vec![job("a", "completed", 1, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        requeue("a", 3, "auto_retry", 1, 1_200),
        claim("a", 4, 2, 1_300),
        terminal("a", 5, "completed", 2, 1_400),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.integrity.contradictory_jobs, 1);
    assert_eq!(report.first_attempt.contradictory, 1);
}

#[test]
fn a_missing_claim_event_leaves_the_attempt_unexplained() {
    let jobs = vec![job("a", "failed", 1, 3)];
    let events = vec![created("a", 1_000), terminal("a", 2, "failed", 1, 1_400)];
    let report = build(&jobs, &events);
    assert_eq!(report.attempts.claim_events, 0);
    assert_eq!(report.attempts.closed, 1);
    assert_eq!(report.attempts.missing_terminal_evidence, 0);
    assert_eq!(report.first_attempt.failed, 1);
}

#[test]
fn a_single_attempt_completion_without_events_keeps_its_outcome_but_flags_history() {
    let jobs = vec![job("a", "completed", 1, 3)];
    let report = build(&jobs, &[]);
    assert_eq!(report.first_attempt.completed, 1);
    assert_eq!(report.attempts.missing_terminal_evidence, 1);
    assert_eq!(report.integrity.jobs_without_events, 1);
}

#[test]
fn an_attempt_count_that_disagrees_with_the_events_is_flagged() {
    let jobs = vec![job("a", "completed", 3, 4)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        requeue("a", 3, "auto_retry", 1, 1_200),
        claim("a", 4, 2, 1_300),
        terminal("a", 5, "completed", 2, 1_400),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.attempts.observed, 3);
    assert_eq!(report.attempts.claim_events, 2);
    assert_eq!(report.integrity.missing_history_jobs, 1);
    assert_eq!(report.retries.retries, 2);
    assert_eq!(report.retries.jobs_with_retries, 1);
}

#[test]
fn unknown_provider_and_model_stay_out_of_named_strata() {
    let mut unknown = job("a", "completed", 1, 3);
    unknown.provider_id = None;
    unknown.model_id = None;
    let mut model_unknown = job("b", "completed", 1, 3);
    model_unknown.model_id = None;
    let another_task = RetryJob {
        task: "text_to_video".into(),
        provider_id: None,
        ..job("c", "failed", 2, 2)
    };
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        terminal("a", 3, "completed", 1, 1_200),
        created("b", 1_000),
        claim("b", 2, 1, 1_100),
        terminal("b", 3, "completed", 1, 1_200),
    ];
    let report = build(&[unknown, model_unknown, another_task], &events);
    assert_eq!(report.by_task.len(), 2, "tasks are never pooled");
    assert_eq!(
        report.by_provider.len(),
        1,
        "a job with no provider is not attributed"
    );
    let model_bucket = report
        .by_model
        .iter()
        .find(|stratum| stratum.model.is_none())
        .unwrap();
    assert_eq!(
        model_bucket.jobs, 1,
        "only the job with a known provider reaches the unknown-model bucket"
    );
    assert_eq!(
        report
            .by_model
            .iter()
            .filter(|stratum| stratum.model.is_some())
            .count(),
        0
    );
}

#[test]
fn events_for_an_unknown_job_are_ignored() {
    let jobs = vec![job("a", "completed", 1, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        terminal("a", 3, "completed", 1, 1_200),
        claim("ghost", 9, 1, 1_000),
        terminal("ghost", 10, "failed", 1, 1_100),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.jobs, 1);
    assert_eq!(report.attempts.claim_events, 1);
    assert_eq!(report.failures.failed_jobs, 0);
    assert_eq!(report.retries.jobs_with_retries, 0);
}

#[test]
fn a_large_history_does_not_inflate_attempts_or_retries() {
    let jobs = vec![job("a", "completed", 5, 6)];
    let mut events = vec![created("a", 0)];
    let mut id = 1;
    for attempt in 1..=5u32 {
        events.push(claim("a", id, attempt, 1_000 * i64::from(attempt)));
        id += 1;
        if attempt < 5 {
            events.push(requeue(
                "a",
                id,
                "auto_retry",
                attempt,
                1_000 * i64::from(attempt) + 10,
            ));
            id += 1;
        }
    }
    for extra in 0..400 {
        events.push(event("a", id, "progress", None, 5, 9_000 + extra));
        id += 1;
    }
    events.push(terminal("a", id, "completed", 5, 50_000));
    let report = build(&jobs, &events);
    assert_eq!(report.attempts.observed, 5);
    assert_eq!(report.retries.retries, 4);
    assert_eq!(report.retries.jobs_with_multiple_retries, 1);
    assert_eq!(report.integrity.duplicate_events, 0);
    assert_eq!(report.retry_wait.samples, 4);
}

#[test]
fn the_same_evidence_always_produces_the_same_report_in_the_same_order() {
    let jobs = vec![
        RetryJob {
            task: "text_to_video".into(),
            ..job("b", "failed", 2, 2)
        },
        job("a", "completed", 1, 3),
    ];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        terminal("a", 3, "completed", 1, 1_200),
    ];
    let first = build(&jobs, &events);
    let second = build(&jobs, &events);
    assert_eq!(first, second);
    assert_eq!(first.by_task[0].task, "text_to_image");
    assert_eq!(first.by_task[1].task, "text_to_video");
}

#[test]
fn an_invalid_retry_wait_is_counted_and_kept_out_of_the_distribution() {
    let jobs = vec![job("a", "completed", 2, 3)];
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 5_000),
        requeue("a", 3, "auto_retry", 1, 9_000),
        claim("a", 4, 2, 4_000),
        terminal("a", 5, "completed", 2, 6_000),
    ];
    let report = build(&jobs, &events);
    assert_eq!(report.retry_wait.samples, 0);
    assert_eq!(report.retry_wait.invalid, 1);
    assert!(report.retry_wait.distribution.is_none());
}

#[test]
fn the_report_never_carries_identifiers_prompts_or_payloads() {
    let mut failed = job("a", "failed", 2, 2);
    failed.error_code = Some("DIAGNOSTIC_RETRY_EXHAUSTED".into());
    let events = vec![
        created("a", 1_000),
        claim("a", 2, 1, 1_100),
        requeue("a", 3, "auto_retry", 1, 1_200),
        claim("a", 4, 2, 1_300),
        terminal("a", 5, "failed", 2, 1_400),
    ];
    let report = build(&[failed], &events);
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"retryRate\""));
    assert!(json.contains("\"firstAttempt\""));
    assert!(!json.contains("jobId"));
    assert!(!json.contains("prompt"));
    assert!(!json.contains("payload"));
    assert!(!json.contains("DIAGNOSTIC_RETRY_EXHAUSTED"));
}
