//! Phase 2A.12: the resource admission evidence attached to a job.
//!
//! Every field here is a *record of what was known and recommended when the
//! job was created*, not a live reading. Nothing in this module starts an
//! engine, reserves memory, reroutes a provider or changes a job's state; the
//! admission layer only answers "would this fit, and why" and the existing
//! `resource_guard` preflight stays the sole execution gate.
//!
//! The record deliberately carries **no** measured-usage field. NEXORA does
//! not sample per-job RAM/VRAM, so the only honest numbers available are the
//! estimator's (labelled `reported`/`estimated`/`unknown`) and the machine's
//! headroom at decision time. A reader must never be able to mistake the two
//! for a measurement of the job.
//!
//! Records are bounded on the way in: a job creation path must never be able
//! to grow the database with an unbounded explanation, blocker list or
//! parameter dump.

use crate::jobs::JobInfo;
use crate::resource_pressure::{
    Admission, JobScale, JobTask, MeasurementConfidence, ResourceSnapshot,
};
use serde::{Deserialize, Serialize};

/// Schema version of the persisted JSON. A record written by an unknown
/// version is left unread rather than misinterpreted.
pub const JOB_ADMISSION_SCHEMA_VERSION: u32 = 1;

/// Hard ceiling for one serialized record (bytes). The column is TEXT and the
/// UI reads it on every job list, so the size is capped rather than trusted.
pub const MAX_RECORD_BYTES: usize = 12_000;

/// How many provider parameters may be recorded. They only exist to explain
/// why an estimate was scaled (quality, steps, frames), never to store a
/// request.
pub const MAX_PARAMETERS: usize = 12;
const MAX_PARAMETER_CHARS: usize = 96;
const MAX_ERRORS: usize = 4;
const MAX_MISSING_MEASUREMENTS: usize = 8;
const MAX_MISSING_CHARS: usize = 160;

/// One plainly-rendered provider parameter that materially moved the estimate.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdmissionParameter {
    pub key: String,
    pub value: String,
}

/// The snapshot's identity at decision time, so a reader can tell a fresh
/// decision from one made on old numbers.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotEvidence {
    pub captured_at_ms: u64,
    pub age_ms: u64,
    pub stale: bool,
    pub confidence: MeasurementConfidence,
    /// Measurement problems that existed then (never re-collected).
    pub errors: Vec<String>,
}

/// Headroom that existed at decision time. A missing reading stays `None`;
/// it is never back-filled with the current machine or with zero.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionAvailability {
    pub physical_free_mib: Option<u64>,
    pub commit_headroom_mib: Option<u64>,
    pub vram_free_mib: Option<u64>,
    pub cpu_utilization_percent: Option<u32>,
}

/// How a job ended, derived from its lifecycle row at read time.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutcomeKind {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// The outcome half of the record. It is derived, never persisted: a retry or
/// a late cancellation must not rewrite history, and a stored copy would.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobOutcome {
    pub kind: JobOutcomeKind,
    pub status: String,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    /// Wall-clock duration from the lifecycle timestamps, only when both exist.
    pub duration_ms: Option<i64>,
    pub attempt_count: u32,
    pub max_attempts: u32,
    pub cancellation_requested: bool,
    pub error_code: Option<String>,
}

/// The persisted admission evidence for one job.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobAdmissionRecord {
    pub schema_version: u32,
    pub recorded_at_ms: u64,
    pub job_type: String,
    pub task: JobTask,
    /// The provider the job was created for, when the job type names one.
    pub provider_id: Option<String>,
    /// A concrete model identifier, when the request names one. NEXORA does
    /// not invent one from a provider or a filename.
    pub model_id: Option<String>,
    /// The scale inputs the estimate used (batch, resolution, frames).
    pub scale: JobScale,
    pub parameters: Vec<AdmissionParameter>,
    /// The 2A.11 decision, reused verbatim: state, task, provider, estimate,
    /// blockers, explanation and the snapshot's age/staleness at the time.
    pub admission: Admission,
    pub snapshot: SnapshotEvidence,
    pub availability: DecisionAvailability,
    /// Inputs that were unknown when the estimate was made.
    pub missing_measurements: Vec<String>,
    /// True when the record had to be shortened to stay inside the bound.
    pub truncated: bool,
}

/// Drop control characters and cap a string at `max` characters. Parameters
/// come from validated enums and numbers, but a record is stored data and is
/// treated as such.
fn clean(value: &str, max: usize) -> String {
    let filtered: String = value
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    truncate_chars(&filtered, max)
}

fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let kept: String = value.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// Build the record for a freshly created job.
#[allow(clippy::too_many_arguments)]
pub fn build(
    now_ms: u64,
    job_type: &str,
    task: JobTask,
    provider_id: Option<&str>,
    model_id: Option<&str>,
    scale: &JobScale,
    parameters: Vec<(String, String)>,
    admission: Admission,
    snapshot: &ResourceSnapshot,
) -> JobAdmissionRecord {
    let mut missing: Vec<String> = admission
        .estimate
        .missing_inputs
        .iter()
        .map(|input| clean(input, MAX_MISSING_CHARS))
        .collect();
    for error in &snapshot.errors {
        missing.push(clean(error, MAX_MISSING_CHARS));
    }
    missing.retain(|entry| !entry.is_empty());
    missing.dedup();
    missing.truncate(MAX_MISSING_MEASUREMENTS);
    JobAdmissionRecord {
        schema_version: JOB_ADMISSION_SCHEMA_VERSION,
        recorded_at_ms: now_ms,
        job_type: clean(job_type, 64),
        task,
        provider_id: provider_id.map(|id| clean(id, 96)),
        model_id: model_id.map(|id| clean(id, 160)),
        scale: *scale,
        parameters: parameters
            .into_iter()
            .take(MAX_PARAMETERS)
            .map(|(key, value)| AdmissionParameter {
                key: clean(&key, 48),
                value: clean(&value, MAX_PARAMETER_CHARS),
            })
            .collect(),
        admission,
        snapshot: SnapshotEvidence {
            captured_at_ms: snapshot.captured_at_ms,
            age_ms: snapshot.age_ms,
            stale: snapshot.stale,
            confidence: snapshot.confidence,
            errors: snapshot
                .errors
                .iter()
                .take(MAX_ERRORS)
                .map(|error| clean(error, MAX_MISSING_CHARS))
                .collect(),
        },
        availability: DecisionAvailability {
            physical_free_mib: snapshot.memory.available_mib,
            commit_headroom_mib: snapshot.commit.headroom_mib,
            vram_free_mib: primary_dedicated_free_mib(snapshot),
            cpu_utilization_percent: snapshot.cpu.utilization_percent,
        },
        missing_measurements: missing,
        truncated: false,
    }
}

/// Dedicated VRAM free on the adapter the estimate names. Integrated adapters
/// and unknown readings are skipped — shared memory is never VRAM.
fn primary_dedicated_free_mib(snapshot: &ResourceSnapshot) -> Option<u64> {
    snapshot
        .gpus
        .iter()
        .find(|gpu| gpu.vendor == "nvidia" && gpu.dedicated_measurable())
        .or_else(|| snapshot.gpus.iter().find(|gpu| gpu.dedicated_measurable()))
        .and_then(|gpu| gpu.dedicated_free_mib)
}

/// Serialize the record, enforcing [`MAX_RECORD_BYTES`].
///
/// A record that does not fit is shortened (parameters dropped, explanation
/// and blocker text truncated) and marked `truncated`; it is never silently
/// written half-serialized. `None` means the record could not be bounded at
/// all, and the caller stores nothing rather than storing a lie.
pub fn encode(record: &JobAdmissionRecord) -> Option<String> {
    let mut candidate = record.clone();
    candidate.truncated = false;
    if let Ok(json) = serde_json::to_string(&candidate)
        && json.len() <= MAX_RECORD_BYTES
    {
        return Some(json);
    }

    candidate.truncated = true;
    candidate.parameters.clear();
    candidate.admission.explanation = truncate_chars(&candidate.admission.explanation, 600);
    candidate.admission.blockers.truncate(4);
    for blocker in &mut candidate.admission.blockers {
        blocker.detail = truncate_chars(&blocker.detail, 240);
    }
    candidate.snapshot.errors.truncate(2);
    candidate.missing_measurements.truncate(4);
    let json = serde_json::to_string(&candidate).ok()?;
    (json.len() <= MAX_RECORD_BYTES).then_some(json)
}

/// Read a stored record. Unknown schema versions and malformed JSON read as
/// `None` (the job simply has no usable admission evidence) instead of
/// surfacing fabricated defaults.
pub fn decode(json: &str) -> Option<JobAdmissionRecord> {
    if json.len() > MAX_RECORD_BYTES {
        return None;
    }
    let record: JobAdmissionRecord = serde_json::from_str(json).ok()?;
    (record.schema_version == JOB_ADMISSION_SCHEMA_VERSION).then_some(record)
}

/// Derive the outcome half from the job row. Retries, cancellations and
/// failures therefore always agree with the job itself, and no historical
/// decision is rewritten by them.
pub fn outcome_for(job: &JobInfo) -> JobOutcome {
    let kind = match job.status.as_str() {
        "completed" => JobOutcomeKind::Completed,
        "failed" => JobOutcomeKind::Failed,
        "cancelled" => JobOutcomeKind::Cancelled,
        "running" => JobOutcomeKind::Running,
        _ => JobOutcomeKind::Queued,
    };
    let duration_ms = match (job.started_at_ms, job.completed_at_ms) {
        (Some(started), Some(completed)) if completed >= started => Some(completed - started),
        _ => None,
    };
    JobOutcome {
        kind,
        status: job.status.clone(),
        started_at_ms: job.started_at_ms,
        completed_at_ms: job.completed_at_ms,
        duration_ms,
        attempt_count: job.attempt_count,
        max_attempts: job.max_attempts,
        cancellation_requested: job.cancellation_requested,
        error_code: job.error_code.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job_admission::JobOutcomeKind;
    use crate::resource_pressure::{
        self, AdmissionBlocker, AdmissionRequest, AdmissionState, BlockerKind, CommitPressure,
        CpuPressure, EngineResourceView, EstimateConfidence, ExistingGate, GpuPressure,
        MemoryPressure, PressureLevel, ResourceEstimate,
    };

    fn snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            schema_version: 1,
            captured_at_ms: 1_000,
            age_ms: 0,
            stale: false,
            memory: MemoryPressure {
                total_mib: Some(16_384),
                available_mib: Some(7_000),
                used_mib: Some(9_384),
                pressure_percent: Some(57),
                level: PressureLevel::Normal,
                ..Default::default()
            },
            commit: CommitPressure {
                used_mib: Some(10_000),
                limit_mib: Some(42_000),
                headroom_mib: Some(29_000),
                pressure_percent: Some(24),
                level: PressureLevel::Normal,
                ..Default::default()
            },
            gpus: vec![GpuPressure {
                name: "NVIDIA RTX 3050".into(),
                vendor: "nvidia".into(),
                dedicated_total_mib: Some(4_096),
                dedicated_used_mib: Some(0),
                dedicated_free_mib: Some(4_096),
                shared_total_mib: None,
                shared_used_mib: None,
                utilization_percent: None,
                level: PressureLevel::Normal,
                ..Default::default()
            }],
            cpu: CpuPressure {
                logical_count: Some(16),
                utilization_percent: Some(9),
                level: PressureLevel::Normal,
                ..Default::default()
            },
            engines: Vec::<EngineResourceView>::new(),
            busy_engines: vec![],
            active_jobs: 0,
            heavy_work_active: false,
            confidence: MeasurementConfidence::Reported,
            errors: vec!["gpu probe skipped".into()],
        }
    }

    fn request(state_estimate: ResourceEstimate) -> AdmissionRequest {
        AdmissionRequest {
            task: JobTask::TextToImage,
            provider_id: "local.a1111".into(),
            provider_label: "Local Automatic1111".into(),
            enabled: true,
            ready: true,
            startable: true,
            busy: false,
            remote: false,
            task_supported: true,
            already_running: false,
            existing_gate: ExistingGate::Allowed,
            estimate: state_estimate,
        }
    }

    fn estimate() -> ResourceEstimate {
        ResourceEstimate {
            ram_mib: Some(4_096),
            commit_mib: Some(18_432),
            vram_mib: Some(3_800),
            confidence: EstimateConfidence::Estimated,
            sources: vec!["observed engine demand".into()],
            missing_inputs: vec!["model requirement is unknown".into()],
            explanation: "engine footprint".into(),
        }
    }

    fn record_with(state: AdmissionState) -> JobAdmissionRecord {
        let mut req = request(estimate());
        if state == AdmissionState::AlreadyRunning {
            req.already_running = true;
        }
        if state == AdmissionState::Blocked {
            req.existing_gate = ExistingGate::Refused("commit headroom is 1 MiB".into());
        }
        let snapshot = snapshot();
        let admission = resource_pressure::admit(&snapshot, &req, 1_500);
        build(
            1_500,
            "image.generate",
            JobTask::TextToImage,
            Some("local.a1111"),
            None,
            &JobScale {
                batch: Some(1),
                width: Some(768),
                height: Some(768),
                frames: None,
            },
            vec![
                ("steps".into(), "25".into()),
                ("guidance".into(), "7".into()),
            ],
            admission,
            &snapshot,
        )
    }

    #[test]
    fn record_carries_the_decision_the_estimate_and_the_machine_facts() {
        let record = record_with(AdmissionState::Safe);
        assert_eq!(record.schema_version, JOB_ADMISSION_SCHEMA_VERSION);
        assert_eq!(record.job_type, "image.generate");
        assert_eq!(record.admission.state, AdmissionState::Safe);
        assert_eq!(record.admission.estimate.vram_mib, Some(3_800));
        assert_eq!(record.availability.physical_free_mib, Some(7_000));
        assert_eq!(record.availability.commit_headroom_mib, Some(29_000));
        assert_eq!(record.availability.vram_free_mib, Some(4_096));
        assert_eq!(record.availability.cpu_utilization_percent, Some(9));
        assert_eq!(record.snapshot.confidence, MeasurementConfidence::Reported);
        assert!(!record.snapshot.stale);
        assert_eq!(record.scale.width, Some(768));
        assert_eq!(record.parameters.len(), 2);
        assert!(!record.truncated);
    }

    #[test]
    fn record_keeps_the_decision_state_it_was_given() {
        // A record stores whatever the advisor decided: every state must
        // survive persistence verbatim, including the pessimistic ones.
        let snapshot = snapshot();
        for state in [
            AdmissionState::Safe,
            AdmissionState::SafeWithWarning,
            AdmissionState::WaitForResources,
            AdmissionState::Blocked,
            AdmissionState::AlreadyRunning,
            AdmissionState::Unsupported,
            AdmissionState::Unknown,
        ] {
            let admission = Admission {
                state,
                task: JobTask::TextToImage,
                provider_id: "local.a1111".into(),
                provider_label: "Local Automatic1111".into(),
                estimate: estimate(),
                blockers: if state == AdmissionState::WaitForResources {
                    vec![AdmissionBlocker {
                        kind: BlockerKind::InsufficientVram,
                        detail: "needs 4 056 MiB but only 3 100 MiB is free".into(),
                        required_mib: Some(4_056),
                        available_mib: Some(3_100),
                    }]
                } else {
                    vec![]
                },
                explanation: "fixture decision".into(),
                snapshot_age_ms: 0,
                snapshot_stale: false,
                decided_at_ms: 1_500,
            };
            let record = build(
                1_500,
                "image.generate",
                JobTask::TextToImage,
                Some("local.a1111"),
                None,
                &JobScale::default(),
                vec![],
                admission,
                &snapshot,
            );
            let decoded = decode(&encode(&record).unwrap()).unwrap();
            assert_eq!(decoded.admission.state, state);
        }
    }

    #[test]
    fn a_refusal_from_the_existing_gate_is_never_stored_as_safe() {
        let blocked = record_with(AdmissionState::Blocked);
        assert_eq!(blocked.admission.state, AdmissionState::Blocked);
        assert_eq!(
            blocked.admission.blockers[0].kind,
            BlockerKind::ExistingGateRejected
        );
        assert!(blocked.admission.explanation.contains("refused"));
    }

    #[test]
    fn unknown_measurements_never_become_zero() {
        let mut snapshot = snapshot();
        snapshot.memory.available_mib = None;
        snapshot.commit.headroom_mib = None;
        snapshot.gpus[0].dedicated_free_mib = None;
        snapshot.cpu.utilization_percent = None;
        let admission = resource_pressure::admit(&snapshot, &request(estimate()), 1_500);
        let record = build(
            1_500,
            "image.generate",
            JobTask::TextToImage,
            Some("local.a1111"),
            None,
            &JobScale::default(),
            vec![],
            admission,
            &snapshot,
        );
        assert_eq!(record.availability.physical_free_mib, None);
        assert_eq!(record.availability.commit_headroom_mib, None);
        assert_eq!(record.availability.vram_free_mib, None);
        assert_eq!(record.availability.cpu_utilization_percent, None);
        // The decision itself must not read as safe on unknown numbers.
        assert_ne!(record.admission.state, AdmissionState::Safe);
    }

    #[test]
    fn integrated_gpu_shared_memory_is_never_reported_as_vram() {
        let mut snapshot = snapshot();
        snapshot.gpus.insert(
            0,
            GpuPressure {
                name: "Intel UHD".into(),
                vendor: "intel".into(),
                dedicated_total_mib: Some(128),
                dedicated_used_mib: None,
                dedicated_free_mib: None,
                shared_total_mib: Some(8_000),
                shared_used_mib: Some(200),
                utilization_percent: None,
                level: PressureLevel::Unknown,
                ..Default::default()
            },
        );
        let admission = resource_pressure::admit(&snapshot, &request(estimate()), 1_500);
        let record = build(
            1_500,
            "image.generate",
            JobTask::TextToImage,
            None,
            None,
            &JobScale::default(),
            vec![],
            admission,
            &snapshot,
        );
        // Falls through to the discrete card, never to shared memory.
        assert_eq!(record.availability.vram_free_mib, Some(4_096));
    }

    #[test]
    fn encode_decode_round_trips_and_stays_inside_the_bound() {
        let record = record_with(AdmissionState::WaitForResources);
        let json = encode(&record).expect("bounded");
        assert!(json.len() <= MAX_RECORD_BYTES);
        let decoded = decode(&json).expect("decodes");
        assert_eq!(decoded, record);
    }

    #[test]
    fn oversized_records_are_shortened_and_flagged() {
        let mut record = record_with(AdmissionState::Blocked);
        record.parameters = (0..MAX_PARAMETERS)
            .map(|index| AdmissionParameter {
                key: format!("parameter-{index}"),
                value: "x".repeat(MAX_PARAMETER_CHARS),
            })
            .collect();
        record.admission.explanation = "why ".repeat(5_000);
        record.admission.blockers = (0..40)
            .map(|index| AdmissionBlocker {
                kind: BlockerKind::InsufficientVram,
                detail: format!("blocker {index} {}", "detail ".repeat(80)),
                required_mib: Some(3_800),
                available_mib: Some(3_100),
            })
            .collect();
        let json = encode(&record).expect("still encodable");
        assert!(json.len() <= MAX_RECORD_BYTES);
        let decoded = decode(&json).expect("decodes");
        assert!(decoded.truncated);
        assert!(decoded.parameters.is_empty());
        assert!(decoded.admission.blockers.len() <= 4);
        assert!(decoded.admission.explanation.chars().count() <= 600);
    }

    #[test]
    fn unknown_schema_and_malformed_json_read_as_absent() {
        assert!(decode("not json").is_none());
        assert!(decode("{}").is_none());
        let mut record = record_with(AdmissionState::Safe);
        record.schema_version = 99;
        let json = serde_json::to_string(&record).unwrap();
        assert!(decode(&json).is_none());
        // Over the ceiling: not even parsed.
        assert!(decode(&"x".repeat(MAX_RECORD_BYTES + 1)).is_none());
    }

    #[test]
    fn record_never_contains_a_credential_or_measured_usage() {
        let mut record = record_with(AdmissionState::Safe);
        record.parameters = vec![AdmissionParameter {
            key: "checkpoint".into(),
            value: "sdxl.safetensors".into(),
        }];
        let json = encode(&record).unwrap();
        for forbidden in ["api_key", "apiKey", "authorization", "bearer", "password"] {
            assert!(!json.contains(forbidden), "{forbidden} leaked into {json}");
        }
        assert!(!json.contains("measured_usage"));
        assert!(!json.contains("measuredUsage"));
        // The only numeric claims are estimates with explicit provenance.
        assert_eq!(
            record.admission.estimate.confidence,
            EstimateConfidence::Estimated
        );
        assert!(!record.admission.estimate.sources.is_empty());
    }

    #[test]
    fn parameters_are_cleaned_and_capped() {
        let parameters = (0..40)
            .map(|index| (format!("k{index}\u{0000}"), "v\n".repeat(200)))
            .collect();
        let snapshot = snapshot();
        let admission = resource_pressure::admit(&snapshot, &request(estimate()), 1_500);
        let record = build(
            1_500,
            "image.generate",
            JobTask::TextToImage,
            None,
            None,
            &JobScale::default(),
            parameters,
            admission,
            &snapshot,
        );
        assert_eq!(record.parameters.len(), MAX_PARAMETERS);
        for parameter in &record.parameters {
            assert!(!parameter.key.contains('\u{0000}'));
            assert!(parameter.value.chars().count() <= MAX_PARAMETER_CHARS);
            assert!(!parameter.value.contains('\n'));
        }
    }

    #[test]
    fn missing_measurements_are_deduplicated_and_bounded() {
        let mut snapshot = snapshot();
        snapshot.errors = (0..20)
            .map(|index| format!("probe {index} failed"))
            .collect();
        let mut req = request(estimate());
        req.estimate.missing_inputs = vec![
            "model requirement is unknown".into(),
            "model requirement is unknown".into(),
            "gpu probe skipped".into(),
        ];
        let admission = resource_pressure::admit(&snapshot, &req, 1_500);
        let record = build(
            1_500,
            "image.generate",
            JobTask::TextToImage,
            None,
            None,
            &JobScale::default(),
            vec![],
            admission,
            &snapshot,
        );
        assert!(record.missing_measurements.len() <= MAX_MISSING_MEASUREMENTS);
        assert_eq!(
            record
                .missing_measurements
                .iter()
                .filter(|entry| *entry == "model requirement is unknown")
                .count(),
            1
        );
        assert!(record.snapshot.errors.len() <= MAX_ERRORS);
    }

    fn job(status: &str, started: Option<i64>, completed: Option<i64>) -> JobInfo {
        JobInfo {
            job_id: "job-1".into(),
            job_type: "image.generate".into(),
            status: status.into(),
            created_at_ms: 100,
            updated_at_ms: completed.unwrap_or(200),
            started_at_ms: started,
            completed_at_ms: completed,
            progress: 100,
            attempt_count: 1,
            max_attempts: 2,
            error_code: None,
            error_message: None,
            cancellation_requested: false,
            payload_version: 1,
            retryable: false,
            queue_position: None,
            not_before_ms: None,
            resource_admission: None,
            routing_decision: crate::jobs::JobRoutingLink::unknown(),
        }
    }

    #[test]
    fn outcomes_are_derived_from_the_job_row() {
        assert_eq!(
            outcome_for(&job("completed", Some(200), Some(1_200))).kind,
            JobOutcomeKind::Completed
        );
        assert_eq!(
            outcome_for(&job("failed", Some(200), Some(900))).kind,
            JobOutcomeKind::Failed
        );
        assert_eq!(
            outcome_for(&job("cancelled", None, Some(300))).kind,
            JobOutcomeKind::Cancelled
        );
        assert_eq!(
            outcome_for(&job("running", Some(200), None)).kind,
            JobOutcomeKind::Running
        );
        assert_eq!(
            outcome_for(&job("queued", None, None)).kind,
            JobOutcomeKind::Queued
        );
        assert_eq!(
            outcome_for(&job("completed", Some(200), Some(1_200))).duration_ms,
            Some(1_000)
        );
        // A cancelled job is not a failure, and a missing start has no duration.
        let cancelled = outcome_for(&job("cancelled", None, Some(300)));
        assert_ne!(cancelled.kind, JobOutcomeKind::Failed);
        assert_eq!(cancelled.duration_ms, None);
    }
}
