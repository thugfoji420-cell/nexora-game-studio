use super::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn job(id: &str, status: &str) -> CostJob {
    CostJob {
        job_id: id.to_string(),
        task: "text_to_image".into(),
        status: status.into(),
        provider_id: Some("provider-a".into()),
        model_id: Some("model-a".into()),
    }
}

fn verified(job_id: &str, amount: &str, currency: &str) -> CostRecord {
    CostRecord {
        record_id: None,
        job_id: Some(job_id.to_string()),
        provider_id: None,
        model_id: None,
        amount: amount.into(),
        currency: Some(currency.into()),
        source: CostSource::ProviderReported,
        pending: false,
    }
}

fn total_for(report: &CostReport, currency: &str) -> Option<String> {
    report
        .actual
        .iter()
        .find(|total| total.currency == currency)
        .and_then(|total| total.total.clone())
}

// ---------------------------------------------------------------------------
// Empty and unavailable states
// ---------------------------------------------------------------------------

#[test]
fn an_empty_store_reports_no_source_and_no_fabricated_total() {
    let report = build(&[], &[]);
    assert!(!report.source_available);
    assert_eq!(report.coverage.state, CostCoverageState::NoSource);
    assert_eq!(report.coverage.ratio.percent, None);
    assert_eq!(report.queries, COST_QUERY_COUNT);
    assert!(report.actual.is_empty());
    assert!(report.estimated.is_empty());
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("Actual cost data unavailable"))
    );
    assert!(
        report
            .future_requirements
            .iter()
            .any(|item| item.contains("provider-reported amount"))
    );
}

#[test]
fn jobs_without_a_cost_record_are_missing_not_free() {
    let jobs = vec![job("j1", "completed"), job("j2", "failed")];
    let report = build(&jobs, &[]);
    assert_eq!(report.population.missing, 2);
    assert_eq!(report.population.with_verified_cost, 0);
    assert!(report.actual.is_empty());
    assert_eq!(report.coverage.denominator, 2);
    assert_eq!(report.coverage.ratio.percent, Some(0));
    assert_eq!(report.coverage.ratio.level, EvidenceLevel::Insufficient);
    // No source exists, so the ratio is labelled as a missing capability rather
    // than as a spending result.
    assert_eq!(report.coverage.state, CostCoverageState::NoSource);
}

#[test]
fn a_zero_denominator_never_becomes_zero_percent() {
    let mut record = verified("gone", "1.00", "USD");
    record.job_id = Some("gone".into());
    let report = build(&[], &[record]);
    assert_eq!(report.coverage.denominator, 0);
    assert_eq!(report.coverage.ratio.percent, None);
    assert_eq!(report.coverage.state, CostCoverageState::NoJobs);
    assert_eq!(report.integrity.missing_job_attribution, 0);
    assert_eq!(report.integrity.deleted_job, 1);
}

#[test]
fn the_loader_is_one_bounded_query() {
    let report = build(&[job("j1", "completed")], &[]);
    assert_eq!(report.queries, 1);
    assert_eq!(report.schema_version, COST_SCHEMA_VERSION);
}

// ---------------------------------------------------------------------------
// Verified actual cost
// ---------------------------------------------------------------------------

#[test]
fn a_provider_reported_amount_becomes_an_exact_total() {
    let report = build(
        &[job("j1", "completed")],
        &[verified("j1", "0.0123", "USD")],
    );
    assert_eq!(report.population.with_verified_cost, 1);
    assert_eq!(report.actual.len(), 1);
    assert_eq!(report.actual[0].currency, "USD");
    assert_eq!(report.actual[0].total.as_deref(), Some("0.0123"));
    assert_eq!(report.actual[0].scale, 4);
    assert_eq!(report.actual[0].records, 1);
    assert_eq!(report.actual[0].jobs, 1);
    assert_eq!(report.actual[0].sources, vec!["provider_reported"]);
}

#[test]
fn decimal_addition_never_uses_binary_floating_point() {
    let jobs = vec![job("j1", "completed"), job("j2", "completed")];
    let report = build(
        &jobs,
        &[verified("j1", "0.10", "USD"), verified("j2", "0.20", "USD")],
    );
    assert_eq!(total_for(&report, "USD").as_deref(), Some("0.30"));
}

#[test]
fn a_currency_is_recorded_as_written_and_upper_cased() {
    let report = build(&[job("j1", "completed")], &[verified("j1", "1.00", "usd")]);
    assert_eq!(report.actual[0].currency, "USD");
}

#[test]
fn a_recorded_zero_is_zero_and_not_a_missing_cost() {
    let report = build(&[job("j1", "completed")], &[verified("j1", "0.00", "USD")]);
    assert_eq!(total_for(&report, "USD").as_deref(), Some("0.00"));
    assert_eq!(report.integrity.zero_amount_records, 1);
    assert_eq!(report.population.with_verified_cost, 1);
    assert_eq!(report.population.missing, 0);
}

// ---------------------------------------------------------------------------
// Currency handling
// ---------------------------------------------------------------------------

#[test]
fn currencies_are_never_combined_into_one_total() {
    let jobs = vec![job("j1", "completed"), job("j2", "completed")];
    let report = build(
        &jobs,
        &[verified("j1", "5.00", "USD"), verified("j2", "7.50", "EUR")],
    );
    assert_eq!(report.actual.len(), 2);
    assert_eq!(total_for(&report, "USD").as_deref(), Some("5.00"));
    assert_eq!(total_for(&report, "EUR").as_deref(), Some("7.50"));
    // No conversion and no assumed exchange rate.
    assert!(
        !report
            .notes
            .iter()
            .any(|note| note.to_lowercase().contains("exchange rate of"))
    );
}

#[test]
fn a_record_without_a_currency_is_never_totalled() {
    let mut record = verified("j1", "3.00", "USD");
    record.currency = None;
    let report = build(&[job("j1", "completed")], &[record]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.missing_currency, 1);
    assert_eq!(report.population.invalid, 1);
    assert_eq!(report.coverage.covered, 0);
}

#[test]
fn an_unrecognised_or_absent_currency_stays_unknown() {
    for label in ["credits", "XXX", "US"] {
        let mut record = verified("j1", "3.00", "USD");
        record.currency = Some(label.into());
        let report = build(&[job("j1", "completed")], &[record]);
        assert!(report.actual.is_empty(), "{label} was totalled");
        assert_eq!(report.integrity.unknown_currency, 1, "{label}");
    }
}

// ---------------------------------------------------------------------------
// Invalid amounts
// ---------------------------------------------------------------------------

#[test]
fn invalid_amounts_are_rejected_rather_than_guessed() {
    let report = build(
        &[job("j1", "completed")],
        &[
            verified("j1", "12.3.4", "USD"),
            verified("j1", "abc", "USD"),
            verified("j1", "1e3", "USD"),
        ],
    );
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.invalid_amounts, 3);
    assert_eq!(report.population.invalid, 1);
}

#[test]
fn a_negative_amount_is_invalid_and_never_clamped_or_absolutised() {
    let report = build(&[job("j1", "completed")], &[verified("j1", "-2.50", "USD")]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.negative_amounts, 1);
    assert_eq!(report.integrity.invalid_amounts, 1);
}

#[test]
fn source_precision_is_preserved_exactly() {
    assert_eq!(Amount::parse("1.0050").unwrap().to_text(), "1.0050");
    assert_eq!(Amount::parse("1.0050").unwrap().scale(), 4);
    assert_eq!(Amount::parse("+2.5").unwrap().to_text(), "2.5");
    assert_eq!(Amount::parse("0").unwrap().to_text(), "0");
    assert_eq!(Amount::parse(" 2.50 ").unwrap().to_text(), "2.50");
    assert!(Amount::parse("1.123456789").is_err());
    assert!(Amount::parse("1234567890123456789012345678901").is_err());
}

#[test]
fn overflow_is_detected_and_never_wrapped() {
    let maximum = Amount {
        units: i128::MAX,
        scale: 0,
    };
    assert!(maximum.checked_add(Amount { units: 1, scale: 0 }).is_none());
}

#[test]
fn amounts_compare_across_scales() {
    assert_eq!(
        Amount::parse("1.5")
            .unwrap()
            .checked_cmp(Amount::parse("1.50").unwrap()),
        Some(Ordering::Equal)
    );
    assert_eq!(
        Amount::parse("1.005")
            .unwrap()
            .checked_cmp(Amount::parse("1.0050").unwrap()),
        Some(Ordering::Equal)
    );
}

#[test]
fn division_rounds_half_away_from_zero() {
    assert_eq!(
        Amount::parse("0.05")
            .unwrap()
            .div_round(2, 1)
            .unwrap()
            .to_text(),
        "0.025"
    );
    assert_eq!(
        Amount::parse("1.00")
            .unwrap()
            .div_round(3, 2)
            .unwrap()
            .to_text(),
        "0.3333"
    );
}

// ---------------------------------------------------------------------------
// Duplicates and conflicts
// ---------------------------------------------------------------------------

#[test]
fn a_repeated_record_is_a_duplicate_not_a_second_charge() {
    let mut record = verified("j1", "1.50", "USD");
    record.record_id = Some("charge-1".into());
    let report = build(&[job("j1", "completed")], &[record.clone(), record]);
    assert_eq!(total_for(&report, "USD").as_deref(), Some("1.50"));
    assert_eq!(report.actual[0].records, 1);
    assert_eq!(report.integrity.duplicates, 1);
    assert_eq!(report.integrity.conflicting_records, 0);
}

#[test]
fn natural_duplicates_are_recognised_without_a_record_id() {
    let report = build(
        &[job("j1", "completed")],
        &[verified("j1", "1.50", "USD"), verified("j1", "1.50", "USD")],
    );
    assert_eq!(total_for(&report, "USD").as_deref(), Some("1.50"));
    assert_eq!(report.integrity.duplicates, 1);
}

#[test]
fn a_repeated_identity_with_a_different_amount_is_a_conflict() {
    let mut first = verified("j1", "1.50", "USD");
    first.record_id = Some("charge-1".into());
    let mut second = verified("j1", "2.50", "USD");
    second.record_id = Some("charge-1".into());
    let report = build(&[job("j1", "completed")], &[first, second]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.conflicting_records, 2);
    assert_eq!(report.integrity.conflicting_jobs, 1);
    assert_eq!(report.population.conflicting, 1);
}

#[test]
fn disagreeing_records_for_one_job_are_excluded_from_verified_totals() {
    let report = build(
        &[job("j1", "completed")],
        &[verified("j1", "1.00", "USD"), verified("j1", "1.05", "USD")],
    );
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.conflicting_records, 2);
    assert_eq!(report.population.conflicting, 1);
}

#[test]
fn two_currencies_for_one_job_are_not_a_conflict() {
    let report = build(
        &[job("j1", "completed")],
        &[verified("j1", "1.00", "USD"), verified("j1", "2.00", "EUR")],
    );
    assert_eq!(report.integrity.conflicting_records, 0);
    assert_eq!(report.actual.len(), 2);
}

// ---------------------------------------------------------------------------
// Attribution
// ---------------------------------------------------------------------------

#[test]
fn a_record_for_a_deleted_job_is_unattributable() {
    let report = build(
        &[job("j1", "completed")],
        &[verified("gone", "3.00", "USD")],
    );
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.deleted_job, 1);
    // There is no job row left to mark, and the surviving job stays missing.
    assert_eq!(report.population.unattributable, 0);
    assert_eq!(report.population.missing, 1);
}

#[test]
fn a_record_without_a_job_is_unattributable() {
    let mut record = verified("j1", "3.00", "USD");
    record.job_id = None;
    let report = build(&[job("j1", "completed")], &[record]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.missing_job_attribution, 1);
}

#[test]
fn contradicted_provider_attribution_is_never_totalled() {
    let mut record = verified("j1", "3.00", "USD");
    record.provider_id = Some("provider-b".into());
    let report = build(&[job("j1", "completed")], &[record]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.provider_attribution_uncertain, 1);
    assert_eq!(report.population.unattributable, 1);
}

#[test]
fn a_provider_claim_the_job_cannot_confirm_is_unverifiable() {
    let mut unnamed = job("j1", "completed");
    unnamed.provider_id = None;
    let mut record = verified("j1", "3.00", "USD");
    record.provider_id = Some("provider-a".into());
    let report = build(&[unnamed], &[record]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.provider_attribution_uncertain, 1);
}

#[test]
fn contradicted_model_attribution_is_never_totalled() {
    let mut record = verified("j1", "3.00", "USD");
    record.model_id = Some("model-b".into());
    let report = build(&[job("j1", "completed")], &[record]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.model_attribution_uncertain, 1);
}

#[test]
fn a_matching_claim_is_verified_against_the_job_record() {
    let mut record = verified("j1", "3.00", "USD");
    record.provider_id = Some("provider-a".into());
    record.model_id = Some("model-a".into());
    let report = build(&[job("j1", "completed")], &[record]);
    assert_eq!(total_for(&report, "USD").as_deref(), Some("3.00"));
    assert_eq!(report.integrity.provider_attribution_uncertain, 0);
}

// ---------------------------------------------------------------------------
// Strata
// ---------------------------------------------------------------------------

#[test]
fn task_strata_keep_their_own_totals() {
    let mut video = job("j2", "completed");
    video.task = "text_to_video".into();
    let report = build(
        &[job("j1", "completed"), video],
        &[verified("j1", "1.00", "USD"), verified("j2", "2.00", "USD")],
    );
    assert_eq!(report.by_task.len(), 2);
    assert_eq!(report.by_task[0].task, "text_to_image");
    assert_eq!(report.by_task[0].totals[0].total.as_deref(), Some("1.00"));
    assert_eq!(report.by_task[1].task, "text_to_video");
    assert_eq!(report.by_task[1].totals[0].total.as_deref(), Some("2.00"));
}

#[test]
fn strata_are_ordered_deterministically() {
    let mut zeta = job("j1", "completed");
    zeta.task = "zeta".into();
    let mut alpha = job("j2", "completed");
    alpha.task = "alpha".into();
    let report = build(&[zeta, alpha], &[]);
    assert_eq!(report.by_task[0].task, "alpha");
    assert_eq!(report.by_task[1].task, "zeta");
}

#[test]
fn an_unknown_model_keeps_its_own_bucket() {
    let mut unnamed = job("j2", "completed");
    unnamed.model_id = None;
    let report = build(
        &[job("j1", "completed"), unnamed],
        &[verified("j1", "1.00", "USD"), verified("j2", "2.00", "USD")],
    );
    assert!(
        report
            .by_model
            .iter()
            .any(|stratum| stratum.model.is_none())
    );
    assert!(
        report
            .by_model
            .iter()
            .any(|stratum| stratum.model.as_deref() == Some("model-a"))
    );
    assert_eq!(report.by_provider.len(), 1);
}

#[test]
fn jobs_without_a_provider_stay_out_of_provider_strata() {
    let mut unnamed = job("j2", "completed");
    unnamed.provider_id = None;
    let report = build(&[job("j1", "completed"), unnamed], &[]);
    assert_eq!(report.by_provider.len(), 1);
    assert_eq!(report.by_provider[0].jobs, 1);
    assert_eq!(report.by_task[0].jobs, 2);
}

#[test]
fn outcome_strata_do_not_assume_failed_or_cancelled_jobs_are_free() {
    let jobs = vec![
        job("j1", "completed"),
        job("j2", "failed"),
        job("j3", "cancelled"),
        job("j4", "queued"),
    ];
    let report = build(
        &jobs,
        &[
            verified("j1", "1.00", "USD"),
            verified("j2", "2.00", "USD"),
            verified("j3", "3.00", "USD"),
        ],
    );
    let outcome = |outcome: CostOutcome| {
        report
            .by_outcome
            .iter()
            .find(|entry| entry.outcome == outcome)
            .unwrap()
    };
    assert_eq!(
        outcome(CostOutcome::Completed).totals[0].total.as_deref(),
        Some("1.00")
    );
    assert_eq!(
        outcome(CostOutcome::Failed).totals[0].total.as_deref(),
        Some("2.00")
    );
    assert_eq!(
        outcome(CostOutcome::Cancelled).totals[0].total.as_deref(),
        Some("3.00")
    );
    let open = outcome(CostOutcome::Open);
    assert!(open.totals.is_empty());
    assert_eq!(open.coverage.percent, Some(0));
    assert_eq!(open.coverage.numerator, 0);
    assert_eq!(open.coverage.denominator, 1);
}

// ---------------------------------------------------------------------------
// Statistics
// ---------------------------------------------------------------------------

#[test]
fn cost_per_completed_job_waits_for_the_sample_policy() {
    let jobs: Vec<CostJob> = (0..4)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let records: Vec<CostRecord> = (0..4)
        .map(|index| verified(&format!("j{index}"), "1.00", "USD"))
        .collect();
    let report = build(&jobs, &records);
    assert_eq!(report.per_completed_job.len(), 1);
    assert_eq!(report.per_completed_job[0].covered_completed_jobs, 4);
    assert_eq!(report.per_completed_job[0].per_completed_job, None);
    assert_eq!(
        report.per_completed_job[0].status,
        EvidenceLevel::Insufficient
    );
    assert!(report.per_completed_job.iter().all(|entry| {
        entry
            .denominator_definition
            .contains("Completed jobs with a verified actual cost record")
    }));
}

#[test]
fn cost_per_completed_job_is_published_at_five_verified_samples() {
    let jobs: Vec<CostJob> = (0..5)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let records: Vec<CostRecord> = (0..5)
        .map(|index| verified(&format!("j{index}"), "1.00", "USD"))
        .collect();
    let report = build(&jobs, &records);
    assert_eq!(
        report.per_completed_job[0].per_completed_job.as_deref(),
        Some("1")
    );
    assert_eq!(
        report.per_completed_job[0].status,
        EvidenceLevel::Preliminary
    );
    assert_eq!(report.per_completed_job[0].completed_jobs, 5);
}

#[test]
fn a_distribution_is_published_only_at_five_samples() {
    let four: Vec<CostJob> = (0..4)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let four_records: Vec<CostRecord> = (0..4)
        .map(|index| verified(&format!("j{index}"), "1.00", "USD"))
        .collect();
    assert!(build(&four, &four_records).distribution.is_empty());
}

#[test]
fn the_distribution_keeps_source_precision_and_names_its_method() {
    let amounts = ["4.00", "1.00", "3.00", "2.00", "5.00"];
    let jobs: Vec<CostJob> = (0..5)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let records: Vec<CostRecord> = amounts
        .iter()
        .enumerate()
        .map(|(index, amount)| verified(&format!("j{index}"), amount, "USD"))
        .collect();
    let report = build(&jobs, &records);
    assert_eq!(report.distribution.len(), 1);
    let distribution = &report.distribution[0];
    assert_eq!(distribution.samples, 5);
    assert_eq!(distribution.minimum, "1.00");
    assert_eq!(distribution.median, "3.00");
    assert_eq!(distribution.maximum, "5.00");
    assert_eq!(distribution.mean, "3");
    assert!(distribution.method.contains("exact decimal"));
}

#[test]
fn an_even_sample_median_is_the_exact_average_of_the_middle_pair() {
    let amounts = ["1.00", "2.00", "3.00", "4.00", "5.00", "6.00"];
    let jobs: Vec<CostJob> = (0..6)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let records: Vec<CostRecord> = amounts
        .iter()
        .enumerate()
        .map(|(index, amount)| verified(&format!("j{index}"), amount, "USD"))
        .collect();
    let report = build(&jobs, &records);
    assert_eq!(report.distribution[0].median, "3.5");
}

// ---------------------------------------------------------------------------
// Exclusion policies
// ---------------------------------------------------------------------------

#[test]
fn estimates_are_reported_apart_from_actual_cost() {
    let mut record = verified("j1", "12.00", "USD");
    record.source = CostSource::Estimated;
    let report = build(&[job("j1", "completed")], &[record]);
    assert!(report.actual.is_empty());
    assert_eq!(report.estimated.len(), 1);
    assert_eq!(report.estimated[0].total.as_deref(), Some("12.00"));
    assert_eq!(report.integrity.estimated_records, 1);
    assert_eq!(report.population.estimated, 1);
    assert_eq!(report.population.with_verified_cost, 0);
}

#[test]
fn pending_legacy_and_unknown_sources_are_excluded_from_actual_cost() {
    let jobs = vec![
        job("j1", "completed"),
        job("j2", "completed"),
        job("j3", "completed"),
    ];
    let mut pending = verified("j1", "1.00", "USD");
    pending.pending = true;
    let mut legacy = verified("j2", "2.00", "USD");
    legacy.source = CostSource::Legacy;
    let mut unknown = verified("j3", "3.00", "USD");
    unknown.source = CostSource::Unknown;
    let report = build(&jobs, &[pending, legacy, unknown]);
    assert!(report.actual.is_empty());
    assert_eq!(report.integrity.pending_records, 1);
    assert_eq!(report.integrity.legacy_records, 1);
    assert_eq!(report.integrity.unknown_source_records, 1);
    assert_eq!(report.population.pending, 1);
    assert_eq!(report.population.legacy, 1);
    assert_eq!(report.population.unknown, 1);
}

#[test]
fn a_missing_cost_on_a_failed_job_is_still_missing() {
    let report = build(&[job("j1", "failed")], &[]);
    assert_eq!(report.population.missing, 1);
    assert!(report.actual.is_empty());
    let failed = report
        .by_outcome
        .iter()
        .find(|entry| entry.outcome == CostOutcome::Failed)
        .unwrap();
    assert_eq!(failed.coverage.percent, Some(0));
    assert!(failed.totals.is_empty());
}

// ---------------------------------------------------------------------------
// Coverage
// ---------------------------------------------------------------------------

#[test]
fn the_coverage_denominator_is_every_job_and_is_stated() {
    let jobs: Vec<CostJob> = (0..7)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let report = build(&jobs, &[]);
    assert_eq!(report.coverage.denominator, 7);
    assert!(
        report
            .coverage
            .denominator_definition
            .starts_with("Every job row")
    );
    let summed: i64 = report
        .population
        .buckets
        .iter()
        .map(|bucket| bucket.jobs)
        .sum();
    assert_eq!(summed, 7);
    assert_eq!(report.population.buckets.len(), 9);
}

#[test]
fn partial_coverage_is_labelled_partial_with_its_counts() {
    let jobs: Vec<CostJob> = (0..6)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let records: Vec<CostRecord> = (0..3)
        .map(|index| verified(&format!("j{index}"), "1.00", "USD"))
        .collect();
    let report = build(&jobs, &records);
    assert_eq!(report.coverage.covered, 3);
    assert_eq!(report.coverage.denominator, 6);
    assert_eq!(report.coverage.state, CostCoverageState::Partial);
    assert_eq!(report.population.missing, 3);
    assert_eq!(report.coverage.ratio.percent, Some(50));
}

#[test]
fn a_large_history_is_summed_exactly_in_one_query() {
    let jobs: Vec<CostJob> = (0..500)
        .map(|index| job(&format!("j{index}"), "completed"))
        .collect();
    let records: Vec<CostRecord> = (0..500)
        .map(|index| verified(&format!("j{index}"), "0.01", "USD"))
        .collect();
    let report = build(&jobs, &records);
    assert_eq!(total_for(&report, "USD").as_deref(), Some("5.00"));
    assert_eq!(report.actual[0].jobs, 500);
    assert_eq!(report.population.with_verified_cost, 500);
    assert_eq!(report.coverage.state, CostCoverageState::Complete);
    assert_eq!(report.queries, 1);
}

// ---------------------------------------------------------------------------
// Determinism and privacy
// ---------------------------------------------------------------------------

#[test]
fn the_same_evidence_produces_the_same_report() {
    let jobs = vec![job("j1", "completed"), job("j2", "failed")];
    let records = vec![verified("j1", "1.00", "USD"), verified("j2", "2.00", "EUR")];
    assert_eq!(build(&jobs, &records), build(&jobs, &records));
}

#[test]
fn the_report_serialises_without_payloads_credentials_or_job_ids() {
    let report = build(
        &[job("job-secret-id", "completed")],
        &[verified("job-secret-id", "1.00", "USD")],
    );
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("job-secret-id"));
    assert!(!json.contains("apiKey"));
    assert!(!json.contains("sk-"));
    assert!(!json.contains("Bearer"));
    assert!(!json.contains("C:\\\\"));
    assert!(!json.contains("prompt"));
    assert!(json.contains("\"coverage\""));
    assert!(json.contains("\"futureRequirements\""));
}

#[test]
fn every_audited_source_states_why_it_is_not_actual_cost() {
    let report = build(&[], &[]);
    assert!(report.sources.len() >= 6);
    for source in &report.sources {
        assert!(!source.reason.trim().is_empty());
        if source.usable_for_actual_cost {
            panic!(
                "{} claimed to be actual cost without a captured amount",
                source.name
            );
        }
        if source.classification == SourceClass::ProviderReported {
            assert!(source.attributable);
        }
    }
}
