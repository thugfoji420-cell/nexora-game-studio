//! Phase 2A.16 — latency evidence derived only from stored job timestamps.
//!
//! Every value here comes from a column the job lifecycle wrote: `created_at_ms`,
//! `started_at_ms`, `completed_at_ms`. Nothing is inferred from progress events,
//! log text, percentages, provider type or the current time, and no reading of
//! this module ever feeds ranking, admission or execution.
//!
//! ## What the stored evidence can and cannot answer
//!
//! * **Queue latency** — `created → started`. `started_at_ms` is overwritten on
//!   every attempt, so a retried job has lost its first wait; those jobs are
//!   reported as [`Timing::Unmeasurable`] rather than as a shorter wait.
//! * **Execution duration** — `started → completed`, for runs that finished
//!   normally. A cancelled job has a real interval but never completed, so it
//!   is excluded from execution statistics (it still contributes end-to-end).
//! * **End-to-end** — `created → completed`, including cancellations.
//! * **Pipeline stages** — *unavailable*. `job_events` stores free-text progress
//!   (`"generating — step 3/8 · ~4s left"`), which is a display message, not an
//!   authoritative stage boundary. Splitting a duration across stages would be
//!   invention, so the report says so instead.
//!
//! Timestamps are wall-clock UNIX milliseconds (not monotonic). A backwards
//! clock therefore produces a negative interval, which is counted as `invalid`
//! and kept out of every statistic — never clamped and never dropped silently.
//!
//! ## Statistics
//!
//! Percentiles use nearest rank over the sorted samples and are published only
//! at [`MIN_SAMPLE`] observations or more; below that the samples are counted
//! and the distribution is absent. [`USABLE_SAMPLE`] marks the point where the
//! sample stops being labelled preliminary.

use crate::project::ProjectState;
use crate::routing_feedback::{EvidenceLevel, MIN_SAMPLE, USABLE_SAMPLE};
use serde::{Deserialize, Serialize};

pub const LATENCY_SCHEMA_VERSION: u32 = 1;

/// The honest state of one interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    Measured(i64),
    /// The job has not reached the second endpoint yet.
    Pending,
    /// An endpoint was never written.
    Missing,
    /// Both endpoints exist but contradict each other (a backwards clock).
    Invalid,
    /// The stored row cannot answer this question at all.
    Unmeasurable,
}

impl Timing {
    pub fn value(self) -> Option<i64> {
        match self {
            Timing::Measured(milliseconds) => Some(milliseconds),
            _ => None,
        }
    }
}

/// A job reduced to the only fields timing needs: no payload, no prompt, no
/// output reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatencyJob {
    pub job_id: String,
    pub task: String,
    pub status: String,
    pub created_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub attempt_count: u32,
    /// The provider the job was created for, as stored in its own payload.
    pub provider_id: Option<String>,
    /// The model named at creation, when the request named one.
    pub model_id: Option<String>,
}

impl LatencyJob {
    fn sample(&self) -> TimingSample {
        TimingSample {
            status: self.status.clone(),
            created_at_ms: self.created_at_ms,
            started_at_ms: self.started_at_ms,
            completed_at_ms: self.completed_at_ms,
            attempt_count: self.attempt_count,
        }
    }
}

/// The raw inputs of a timing calculation, split out so the rules can be tested
/// without a database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimingSample {
    pub status: String,
    pub created_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub attempt_count: u32,
}

fn interval(start: Option<i64>, end: Option<i64>) -> Timing {
    match (start, end) {
        (Some(start), Some(end)) => match end.checked_sub(start) {
            Some(delta) if delta >= 0 => Timing::Measured(delta),
            _ => Timing::Invalid,
        },
        _ => Timing::Missing,
    }
}

fn unfinished(status: &str) -> bool {
    matches!(status, "queued" | "running")
}

/// `created → started`. A retried job's first wait was erased when the retry
/// cleared `started_at_ms`, so it is unmeasurable rather than a short queue.
pub fn queue_latency(job: &TimingSample) -> Timing {
    if job.status == "queued" {
        return Timing::Pending;
    }
    if job.attempt_count > 1 {
        return Timing::Unmeasurable;
    }
    interval(Some(job.created_at_ms), job.started_at_ms)
}

/// `started → completed`, only for runs that finished on their own. A
/// cancelled run has an interval but it is not a completed execution.
pub fn execution_latency(job: &TimingSample) -> Timing {
    if unfinished(&job.status) {
        return Timing::Pending;
    }
    if job.status == "cancelled" {
        return Timing::Unmeasurable;
    }
    interval(job.started_at_ms, job.completed_at_ms)
}

/// `created → completed`, including cancellations: the job did end.
pub fn end_to_end_latency(job: &TimingSample) -> Timing {
    if unfinished(&job.status) {
        return Timing::Pending;
    }
    interval(Some(job.created_at_ms), job.completed_at_ms)
}

/// Nearest-rank percentile over an ascending slice: the value at index
/// `ceil(percent/100 × n) − 1`.
pub fn percentile(sorted: &[i64], percent: u32) -> Option<i64> {
    if sorted.is_empty() || percent == 0 || percent > 100 {
        return None;
    }
    let count = sorted.len() as i64;
    let rank = ((percent as i64 * count) + 99) / 100;
    let index = (rank - 1).clamp(0, count - 1) as usize;
    sorted.get(index).copied()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Distribution {
    pub samples: i64,
    pub minimum_ms: i64,
    pub median_ms: i64,
    pub p75_ms: i64,
    pub p90_ms: i64,
    pub maximum_ms: i64,
    pub mean_ms: i64,
    /// The percentile method, so a reader never has to guess which one it is.
    pub method: String,
}

/// Build the distribution, or `None` when fewer than [`MIN_SAMPLE`] samples
/// exist: a percentile over three observations is not a distribution.
pub fn distribution(values: &[i64]) -> Option<Distribution> {
    if (values.len() as i64) < MIN_SAMPLE {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let total: i128 = sorted.iter().map(|value| *value as i128).sum();
    let mean = (total / sorted.len() as i128) as i64;
    Some(Distribution {
        samples: sorted.len() as i64,
        minimum_ms: sorted[0],
        median_ms: percentile(&sorted, 50)?,
        p75_ms: percentile(&sorted, 75)?,
        p90_ms: percentile(&sorted, 90)?,
        maximum_ms: *sorted.last()?,
        mean_ms: mean,
        method: "nearest rank".into(),
    })
}

fn evidence_level(samples: i64) -> EvidenceLevel {
    if samples < MIN_SAMPLE {
        EvidenceLevel::Insufficient
    } else if samples < USABLE_SAMPLE {
        EvidenceLevel::Preliminary
    } else {
        EvidenceLevel::Usable
    }
}

/// One reported metric: how many valid samples exist, what was excluded and
/// why, and the distribution when the sample policy permits it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyMetric {
    pub samples: i64,
    pub pending: i64,
    pub missing: i64,
    pub invalid: i64,
    pub unmeasurable: i64,
    pub distribution: Option<Distribution>,
    pub status: EvidenceLevel,
}

impl Default for LatencyMetric {
    fn default() -> Self {
        LatencyMetric {
            samples: 0,
            pending: 0,
            missing: 0,
            invalid: 0,
            unmeasurable: 0,
            distribution: None,
            status: EvidenceLevel::Insufficient,
        }
    }
}

#[derive(Default)]
struct Accumulator {
    values: Vec<i64>,
    pending: i64,
    missing: i64,
    invalid: i64,
    unmeasurable: i64,
}

impl Accumulator {
    fn add(&mut self, timing: Timing) {
        match timing {
            Timing::Measured(milliseconds) => self.values.push(milliseconds),
            Timing::Pending => self.pending += 1,
            Timing::Missing => self.missing += 1,
            Timing::Invalid => self.invalid += 1,
            Timing::Unmeasurable => self.unmeasurable += 1,
        }
    }

    fn finish(&mut self) -> LatencyMetric {
        let samples = self.values.len() as i64;
        LatencyMetric {
            samples,
            pending: self.pending,
            missing: self.missing,
            invalid: self.invalid,
            unmeasurable: self.unmeasurable,
            distribution: distribution(&self.values),
            status: evidence_level(samples),
        }
    }
}

/// One stratum of latency evidence. `provider`/`model` are `None` at the level
/// they are not stratified by, and `model: None` inside `by_model` is the
/// genuine unknown-model bucket.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyStratum {
    pub task: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub jobs: i64,
    pub queue: LatencyMetric,
    pub execution: LatencyMetric,
    pub end_to_end: LatencyMetric,
}

/// Stage timing is not derivable from the stored events; the report says so
/// rather than dividing a duration into invented stages.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageEvidence {
    pub available: bool,
    pub stages: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyReport {
    pub schema_version: u32,
    pub jobs: i64,
    pub queue: LatencyMetric,
    pub execution: LatencyMetric,
    pub end_to_end: LatencyMetric,
    pub stages: StageEvidence,
    pub by_task: Vec<LatencyStratum>,
    pub by_provider: Vec<LatencyStratum>,
    pub by_model: Vec<LatencyStratum>,
    pub notes: Vec<String>,
}

#[derive(Default)]
struct StratumAccumulator {
    jobs: i64,
    queue: Accumulator,
    execution: Accumulator,
    end_to_end: Accumulator,
}

impl StratumAccumulator {
    fn finish(
        mut self,
        task: String,
        provider: Option<String>,
        model: Option<String>,
    ) -> LatencyStratum {
        LatencyStratum {
            task,
            provider,
            model,
            jobs: self.jobs,
            queue: self.queue.finish(),
            execution: self.execution.finish(),
            end_to_end: self.end_to_end.finish(),
        }
    }
}

/// Build the whole report from job rows. Pure: same rows in, same report out.
pub fn build(jobs: &[LatencyJob]) -> LatencyReport {
    let mut queue = Accumulator::default();
    let mut execution = Accumulator::default();
    let mut end_to_end = Accumulator::default();
    let mut by_task: std::collections::BTreeMap<String, StratumAccumulator> =
        std::collections::BTreeMap::new();
    let mut by_provider: std::collections::BTreeMap<(String, String), StratumAccumulator> =
        std::collections::BTreeMap::new();
    let mut by_model: std::collections::BTreeMap<
        (String, Option<String>, Option<String>),
        StratumAccumulator,
    > = std::collections::BTreeMap::new();

    for job in jobs {
        let sample = job.sample();
        let job_queue = queue_latency(&sample);
        let job_execution = execution_latency(&sample);
        let job_end_to_end = end_to_end_latency(&sample);
        queue.add(job_queue);
        execution.add(job_execution);
        end_to_end.add(job_end_to_end);

        let task = by_task.entry(job.task.clone()).or_default();
        task.jobs += 1;
        task.queue.add(job_queue);
        task.execution.add(job_execution);
        task.end_to_end.add(job_end_to_end);

        if let Some(provider) = &job.provider_id {
            let key = (job.task.clone(), provider.clone());
            let stratum = by_provider.entry(key).or_default();
            stratum.jobs += 1;
            stratum.queue.add(job_queue);
            stratum.execution.add(job_execution);
            stratum.end_to_end.add(job_end_to_end);

            let key = (
                job.task.clone(),
                Some(provider.clone()),
                job.model_id.clone(),
            );
            let stratum = by_model.entry(key).or_default();
            stratum.jobs += 1;
            stratum.queue.add(job_queue);
            stratum.execution.add(job_execution);
            stratum.end_to_end.add(job_end_to_end);
        }
    }

    let by_task = by_task
        .into_iter()
        .map(|(task, stratum)| stratum.finish(task, None, None))
        .collect();
    let by_provider = by_provider
        .into_iter()
        .map(|((task, provider), stratum)| stratum.finish(task, Some(provider), None))
        .collect();
    let by_model = by_model
        .into_iter()
        .map(|((task, provider, model), stratum)| stratum.finish(task, provider, model))
        .collect();

    let mut notes = vec![
        "Latency comes only from stored wall-clock timestamps (created, started, completed); no timestamp is inferred."
            .to_string(),
        "A retried job's first wait is erased by the retry, so its queue latency is counted as unmeasurable rather than as a shorter wait."
            .to_string(),
        "Cancelled jobs contribute end-to-end time but not execution time: execution means a run that reached completion."
            .to_string(),
        format!(
            "Percentiles use nearest rank and are published only at {MIN_SAMPLE} samples or more."
        ),
        "Stage durations are unavailable: job events record free-text progress, not authoritative stage boundaries."
            .to_string(),
    ];
    if jobs.is_empty() {
        notes.push("No jobs have been recorded yet.".into());
    }
    if jobs.iter().all(|job| job.provider_id.is_none()) && !jobs.is_empty() {
        notes.push(
            "No job names a provider in its own record, so no provider latency stratum exists."
                .into(),
        );
    }

    LatencyReport {
        schema_version: LATENCY_SCHEMA_VERSION,
        jobs: jobs.len() as i64,
        queue: queue.finish(),
        execution: execution.finish(),
        end_to_end: end_to_end.finish(),
        stages: StageEvidence {
            available: false,
            stages: Vec::new(),
            reason: "The job event log records free-text progress messages, not authoritative stage boundaries; a stage duration would have to be invented.".into(),
        },
        by_task,
        by_provider,
        by_model,
        notes,
    }
}

/// Read every job in one bounded query (no payload is loaded: both identifiers
/// are extracted by SQLite) and build the report.
pub fn report(project: &ProjectState) -> Result<LatencyReport, rusqlite::Error> {
    let jobs = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(
            "SELECT j.job_id, j.job_type, j.status, j.created_at_ms, j.started_at_ms,
                    j.completed_at_ms, j.attempt_count,
                    json_extract(j.payload_json, '$.providerId'),
                    json_extract(a.record_json, '$.modelId'),
                    d.task_category
               FROM jobs j
               LEFT JOIN job_resource_admissions a ON a.job_id = j.job_id
               LEFT JOIN routing_decisions d ON d.job_id = j.job_id
              ORDER BY j.created_at_ms ASC, j.job_id ASC",
        )?;
        let rows = statement.query_map([], |row| {
            let job_type: String = row.get(1)?;
            let task: Option<String> = row.get(9)?;
            Ok(LatencyJob {
                job_id: row.get(0)?,
                // The linked decision's category is authoritative when it
                // exists; otherwise the job type is the honest label.
                task: task.unwrap_or(job_type),
                status: row.get(2)?,
                created_at_ms: row.get(3)?,
                started_at_ms: row.get(4)?,
                completed_at_ms: row.get(5)?,
                attempt_count: row.get(6)?,
                provider_id: row.get(7)?,
                model_id: row.get(8)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    Ok(build(&jobs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(
        status: &str,
        created: i64,
        started: Option<i64>,
        completed: Option<i64>,
        attempts: u32,
    ) -> TimingSample {
        TimingSample {
            status: status.into(),
            created_at_ms: created,
            started_at_ms: started,
            completed_at_ms: completed,
            attempt_count: attempts,
        }
    }

    fn job(id: &str, task: &str, provider: Option<&str>, model: Option<&str>) -> LatencyJob {
        LatencyJob {
            job_id: id.into(),
            task: task.into(),
            status: "completed".into(),
            created_at_ms: 1_000,
            started_at_ms: Some(1_500),
            completed_at_ms: Some(4_500),
            attempt_count: 1,
            provider_id: provider.map(str::to_string),
            model_id: model.map(str::to_string),
        }
    }

    #[test]
    fn queue_latency_needs_both_endpoints() {
        assert_eq!(
            queue_latency(&sample("running", 1_000, Some(4_000), None, 1)),
            Timing::Measured(3_000)
        );
        assert_eq!(
            queue_latency(&sample("queued", 1_000, None, None, 0)),
            Timing::Pending
        );
        assert_eq!(
            queue_latency(&sample("completed", 1_000, None, Some(4_000), 1)),
            Timing::Missing
        );
    }

    #[test]
    fn a_retried_job_has_no_measurable_queue_latency() {
        // The retry clears started_at_ms, so the only remaining start is the
        // last attempt's. Reporting it as queue latency would understate it.
        assert_eq!(
            queue_latency(&sample("completed", 1_000, Some(9_000), Some(10_000), 2)),
            Timing::Unmeasurable
        );
    }

    #[test]
    fn execution_latency_excludes_unfinished_and_cancelled_runs() {
        assert_eq!(
            execution_latency(&sample("completed", 1_000, Some(2_000), Some(5_000), 1)),
            Timing::Measured(3_000)
        );
        assert_eq!(
            execution_latency(&sample("running", 1_000, Some(2_000), None, 1)),
            Timing::Pending
        );
        assert_eq!(
            execution_latency(&sample("cancelled", 1_000, Some(2_000), Some(5_000), 1)),
            Timing::Unmeasurable
        );
        assert_eq!(
            execution_latency(&sample("failed", 1_000, Some(2_000), None, 1)),
            Timing::Missing
        );
    }

    #[test]
    fn end_to_end_includes_cancellation_but_not_pending_jobs() {
        assert_eq!(
            end_to_end_latency(&sample("cancelled", 1_000, Some(2_000), Some(8_000), 1)),
            Timing::Measured(7_000)
        );
        assert_eq!(
            end_to_end_latency(&sample("queued", 1_000, None, None, 0)),
            Timing::Pending
        );
    }

    #[test]
    fn a_backwards_clock_is_invalid_not_clamped() {
        assert_eq!(
            queue_latency(&sample("completed", 9_000, Some(1_000), Some(10_000), 1)),
            Timing::Invalid
        );
        assert_eq!(
            execution_latency(&sample("completed", 1_000, Some(9_000), Some(2_000), 1)),
            Timing::Invalid
        );
        assert_eq!(
            end_to_end_latency(&sample("completed", 9_000, Some(9_500), Some(2_000), 1)),
            Timing::Invalid
        );
    }

    #[test]
    fn extreme_timestamps_do_not_overflow() {
        assert_eq!(
            end_to_end_latency(&sample(
                "completed",
                i64::MIN,
                Some(i64::MIN),
                Some(i64::MAX),
                1
            )),
            Timing::Invalid
        );
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let sorted = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
        assert_eq!(percentile(&sorted, 50), Some(50));
        assert_eq!(percentile(&sorted, 75), Some(80));
        assert_eq!(percentile(&sorted, 90), Some(90));
        assert_eq!(percentile(&sorted, 100), Some(100));
        assert_eq!(percentile(&sorted, 0), None);
        assert_eq!(percentile(&[], 50), None);
        assert_eq!(percentile(&[7], 90), Some(7));
    }

    #[test]
    fn a_small_sample_has_no_distribution() {
        assert!(distribution(&[1_000, 2_000, 3_000]).is_none());
        assert!(distribution(&[]).is_none());
        let five = distribution(&[1_000, 2_000, 3_000, 4_000, 5_000]).unwrap();
        assert_eq!(five.samples, 5);
        assert_eq!(five.minimum_ms, 1_000);
        assert_eq!(five.median_ms, 3_000);
        assert_eq!(five.maximum_ms, 5_000);
        assert_eq!(five.mean_ms, 3_000);
        assert_eq!(five.p90_ms, 5_000);
        assert_eq!(five.method, "nearest rank");
    }

    #[test]
    fn a_flat_empty_report_is_insufficient_not_zero() {
        let report = build(&[]);
        assert_eq!(report.jobs, 0);
        assert_eq!(report.queue.samples, 0);
        assert_eq!(report.queue.status, EvidenceLevel::Insufficient);
        assert!(report.queue.distribution.is_none());
        assert!(report.by_task.is_empty());
        assert!(!report.stages.available);
        assert!(report.stages.reason.contains("not authoritative"));
        assert!(report.notes.iter().any(|note| note.contains("No jobs")));
    }

    #[test]
    fn strata_keep_tasks_providers_and_models_apart() {
        let jobs = vec![
            job(
                "a",
                "text_to_image",
                Some("local.a1111"),
                Some("sdxl.safetensors"),
            ),
            job(
                "b",
                "text_to_image",
                Some("local.a1111"),
                Some("sdxl.safetensors"),
            ),
            job("c", "text_to_image", Some("local.a1111"), None),
            job("d", "mesh_processing", Some("local.blender"), None),
        ];
        let report = build(&jobs);
        assert_eq!(report.jobs, 4);
        assert_eq!(report.queue.samples, 4);
        assert_eq!(report.by_task.len(), 2);
        assert_eq!(report.by_task[0].task, "mesh_processing");
        assert_eq!(report.by_task[1].task, "text_to_image");
        assert_eq!(report.by_provider.len(), 2);
        let model_strata: Vec<Option<String>> = report
            .by_model
            .iter()
            .map(|stratum| stratum.model.clone())
            .collect();
        assert!(model_strata.contains(&Some("sdxl.safetensors".into())));
        assert!(
            model_strata.contains(&None),
            "unknown model keeps its own bucket"
        );
        assert_eq!(report.by_model.len(), 3);
        let known = report
            .by_model
            .iter()
            .find(|stratum| stratum.model.as_deref() == Some("sdxl.safetensors"))
            .unwrap();
        assert_eq!(
            known.queue.samples, 2,
            "an unknown model is not pooled into it"
        );
    }

    #[test]
    fn a_job_without_a_provider_is_counted_but_not_stratified() {
        let jobs = vec![job("a", "diagnostic.delay", None, None)];
        let report = build(&jobs);
        assert_eq!(report.jobs, 1);
        assert_eq!(report.queue.samples, 1);
        assert!(report.by_provider.is_empty());
        assert!(report.by_model.is_empty());
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("no provider latency stratum"))
        );
    }

    #[test]
    fn invalid_and_pending_samples_never_enter_the_distribution() {
        let mut jobs = vec![
            job("a", "text_to_image", Some("local.a1111"), None),
            job("b", "text_to_image", Some("local.a1111"), None),
            job("c", "text_to_image", Some("local.a1111"), None),
            job("d", "text_to_image", Some("local.a1111"), None),
            job("e", "text_to_image", Some("local.a1111"), None),
        ];
        jobs[0].created_at_ms = 9_000; // backwards clock → invalid queue
        jobs[1].status = "running".into();
        jobs[1].completed_at_ms = None;
        jobs[1].started_at_ms = Some(1_600);
        let report = build(&jobs);
        assert_eq!(
            report.queue.samples, 4,
            "a running job has already waited: only the invalid interval is excluded"
        );
        assert_eq!(report.queue.invalid, 1);
        assert_eq!(report.queue.pending, 0);
        assert!(
            report.queue.distribution.is_none(),
            "4 samples is below policy"
        );
        assert_eq!(report.execution.samples, 4);
        assert_eq!(report.execution.pending, 1);
    }
}
