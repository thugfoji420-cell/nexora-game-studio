//! Phase 2A.14 — routing decision evidence, feedback and quality measurement.
//!
//! The 2A.13 router recommends; this module records what was decided, what the
//! user did with it and how the linked job actually turned out. It is evidence,
//! never control: nothing here changes ranking weights, selects a provider,
//! retries a job, executes anything or infers approval from silence.
//!
//! ## What is stored
//!
//! One bounded row per recommendation: identifiers, outcome/confidence labels,
//! the candidate identities that were on the table, the evidence summary
//! (snapshot age, whether models were discovered, how many candidates were
//! blocked), the user's selection, an optional output evaluation with an
//! optional 1–5 rating and short note, and at most one linked job.
//!
//! Never stored: prompts, generated content, API keys, headers, tokens,
//! credentials, file contents or anything derived as a personal attribute.
//!
//! ## Three feedback categories, never merged
//!
//! * Recommendation feedback — what the user did with the advice (`none` ·
//!   `recommended` · `alternative` · `dismissed`). It needs no job: choosing an
//!   alternative or dismissing the advice before starting anything is real
//!   evidence, and stays available.
//! * Job outcome — the job's own lifecycle result, read from the jobs table.
//! * Output quality — `accepted`/`rejected` with an optional 1–5 rating and a
//!   short note. It is a claim about a produced artifact, so it requires a job
//!   linked to *this* decision that still exists and whose stored status is
//!   `completed`. A queued, failed, cancelled or deleted job has no output to
//!   judge, and the attempt is refused with an explicit error instead of
//!   succeeding silently. `unreviewed` retracts a judgement; `unknown` records
//!   that the user could not judge a real job's output.
//!
//! ## Separate states (deliberately not one success boolean)
//!
//! * routing: `none` · `recommended` · `alternative` · `dismissed`
//! * job: `queued`/`running` · `succeeded` · `failed` · `cancelled` · `unknown`
//! * output: `unreviewed` · `accepted` · `rejected` · `unknown`
//!
//! A completed job with an unreviewed output is not an accepted output, and a
//! failed job says nothing about quality. Metrics keep those apart.
//!
//! ## Metric semantics
//!
//! Every ratio carries its numerator and denominator and an evidence level:
//! fewer than [`MIN_SAMPLE`] observations is `Insufficient`, fewer than
//! [`USABLE_SAMPLE`] is `Preliminary`, otherwise `Usable`. Unknown values are
//! excluded from denominators and counted separately — they are never treated
//! as a negative or a positive result. The report is grouped by task category
//! and by selected provider; different task categories are never pooled into
//! one success rate.

use crate::jobs::{self, JobInfo};
use crate::project::ProjectState;
use crate::routing::Recommendation;
use serde::{Deserialize, Serialize};

pub const ROUTING_FEEDBACK_SCHEMA_VERSION: u32 = 1;
/// A record larger than this is refused rather than truncated silently.
pub const MAX_RECORD_BYTES: usize = 8_000;
pub const MAX_NOTE_CHARS: usize = 280;
pub const MAX_PAGE: u32 = 50;
pub const MAX_REASONS: usize = 8;
pub const MAX_UNKNOWNS: usize = 6;
/// Below this many observations a ratio is reported as insufficient evidence.
pub const MIN_SAMPLE: i64 = 5;
/// At or above this many observations a ratio is reported as usable.
pub const USABLE_SAMPLE: i64 = 20;

#[derive(Debug)]
pub enum FeedbackError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Database(String),
}

impl std::fmt::Display for FeedbackError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeedbackError::Invalid(detail) => write!(formatter, "invalid input: {detail}"),
            FeedbackError::NotFound(detail) => write!(formatter, "not found: {detail}"),
            FeedbackError::Conflict(detail) => write!(formatter, "conflict: {detail}"),
            FeedbackError::Database(detail) => write!(formatter, "database: {detail}"),
        }
    }
}

impl From<rusqlite::Error> for FeedbackError {
    fn from(error: rusqlite::Error) -> Self {
        FeedbackError::Database(error.to_string())
    }
}

/// What the user did with the recommendation.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Selection {
    /// Presented but not acted on. Silence is never read as acceptance.
    None,
    Recommended,
    Alternative,
    Dismissed,
}

impl Selection {
    pub fn as_str(self) -> &'static str {
        match self {
            Selection::None => "none",
            Selection::Recommended => "recommended",
            Selection::Alternative => "alternative",
            Selection::Dismissed => "dismissed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Selection::None),
            "recommended" => Some(Selection::Recommended),
            "alternative" => Some(Selection::Alternative),
            "dismissed" => Some(Selection::Dismissed),
            _ => None,
        }
    }
}

/// What the user said about the produced output — separate from the job state.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputEvaluation {
    /// No judgement was given. Never treated as accepted.
    Unreviewed,
    Accepted,
    Rejected,
    /// The user could not judge (missing output, unknown failure).
    Unknown,
}

impl OutputEvaluation {
    pub fn as_str(self) -> &'static str {
        match self {
            OutputEvaluation::Unreviewed => "unreviewed",
            OutputEvaluation::Accepted => "accepted",
            OutputEvaluation::Rejected => "rejected",
            OutputEvaluation::Unknown => "unknown",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "unreviewed" => Some(OutputEvaluation::Unreviewed),
            "accepted" => Some(OutputEvaluation::Accepted),
            "rejected" => Some(OutputEvaluation::Rejected),
            "unknown" => Some(OutputEvaluation::Unknown),
            _ => None,
        }
    }
}

/// The job's own lifecycle result, mapped from the jobs table.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutcome {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Unknown,
}

impl JobOutcome {
    pub fn from_status(status: &str) -> Self {
        match status {
            "queued" => JobOutcome::Queued,
            "running" => JobOutcome::Running,
            "completed" => JobOutcome::Succeeded,
            "failed" => JobOutcome::Failed,
            "cancelled" => JobOutcome::Cancelled,
            _ => JobOutcome::Unknown,
        }
    }

    fn terminal(self) -> bool {
        matches!(
            self,
            JobOutcome::Succeeded | JobOutcome::Failed | JobOutcome::Cancelled
        )
    }
}

/// A provider/model pair. `model_id` is only ever the genuine identifier the
/// registry reported; an unknown model stays `None`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub provider_id: String,
    pub model_id: Option<String>,
}

/// What the decision was based on, kept with the record so a later reader can
/// tell a measured decision from an unmeasured one without re-probing.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionSummary {
    pub candidates: Vec<Identity>,
    pub blocked_count: u32,
    pub reasons: Vec<String>,
    pub unknowns: Vec<String>,
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
    pub snapshot_available: bool,
    pub models_discovered: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionRecord {
    pub decision_id: String,
    pub schema_version: u32,
    pub decided_at_ms: i64,
    pub task_category: String,
    pub outcome: String,
    pub confidence: String,
    pub recommended: Option<Identity>,
    pub selected: Option<Identity>,
    pub selection: Selection,
    pub job_id: Option<String>,
    /// The linked job's own stored status, read at query time. It is never
    /// written by this module: the job record stays the only authority.
    pub job_status: Option<String>,
    pub job_outcome: JobOutcome,
    pub output_evaluation: OutputEvaluation,
    pub rating: Option<u8>,
    pub feedback_note: Option<String>,
    pub updated_at_ms: i64,
    pub summary: DecisionSummary,
}

fn clean(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

fn clean_identifier(value: &str) -> Option<String> {
    let cleaned = clean(value, 96);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn identity(provider_id: &str, model_id: Option<&str>) -> Identity {
    Identity {
        provider_id: clean_identifier(provider_id).unwrap_or_else(|| "unknown".into()),
        model_id: model_id.and_then(clean_identifier),
    }
}

/// Build the bounded summary of a recommendation. Reasons and unknowns are
/// copied from the decision (they never contain prompts) and capped.
pub fn summarize(recommendation: &Recommendation) -> DecisionSummary {
    let mut candidates: Vec<Identity> = Vec::new();
    if let Some(best) = &recommendation.recommended {
        candidates.push(identity(&best.provider_id, best.model_id.as_deref()));
    }
    for alternative in &recommendation.alternatives {
        candidates.push(identity(
            &alternative.provider_id,
            alternative.model_id.as_deref(),
        ));
    }
    DecisionSummary {
        candidates,
        blocked_count: recommendation.blocked.len().min(u32::MAX as usize) as u32,
        reasons: recommendation
            .reasons
            .iter()
            .take(MAX_REASONS)
            .map(|reason| clean(reason, 240))
            .filter(|reason| !reason.is_empty())
            .collect(),
        unknowns: recommendation
            .unknowns
            .iter()
            .take(MAX_UNKNOWNS)
            .map(|unknown| clean(unknown, 240))
            .filter(|unknown| !unknown.is_empty())
            .collect(),
        snapshot_age_ms: recommendation.evidence.snapshot_age_ms,
        snapshot_stale: recommendation.evidence.snapshot_stale,
        snapshot_available: recommendation.evidence.snapshot_available,
        models_discovered: recommendation.evidence.models_discovered,
    }
}

pub fn validate_decision_id(decision_id: &str) -> Result<(), FeedbackError> {
    let valid = decision_id.len() == 36
        && decision_id
            .chars()
            .enumerate()
            .all(|(index, character)| match index {
                8 | 13 | 18 | 23 => character == '-',
                _ => character.is_ascii_hexdigit(),
            });
    if valid {
        Ok(())
    } else {
        Err(FeedbackError::Invalid(
            "decisionId must be a UUID".to_string(),
        ))
    }
}

/// Record a freshly produced recommendation. The caller supplies the id so the
/// record and the payload handed to the UI can never disagree.
pub fn record(
    project: &ProjectState,
    decision_id: &str,
    recommendation: &Recommendation,
    now_ms: i64,
) -> Result<DecisionRecord, FeedbackError> {
    validate_decision_id(decision_id)?;
    let summary = summarize(recommendation);
    let record_json = serde_json::to_string(&summary)
        .map_err(|error| FeedbackError::Invalid(error.to_string()))?;
    if record_json.len() > MAX_RECORD_BYTES {
        return Err(FeedbackError::Invalid(
            "decision evidence is too large to store".into(),
        ));
    }
    let category = recommendation
        .classification
        .category
        .map(|category| {
            serde_json::to_value(category)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".into())
        })
        .unwrap_or_else(|| "unknown".into());
    let outcome = serde_json::to_value(recommendation.outcome)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into());
    let confidence = serde_json::to_value(recommendation.confidence)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into());
    let recommended = recommendation
        .recommended
        .as_ref()
        .map(|best| identity(&best.provider_id, best.model_id.as_deref()));

    let db = project.db.lock().unwrap();
    db.execute(
        "INSERT INTO routing_decisions (
            decision_id, schema_version, decided_at_ms, task_category, outcome,
            confidence, recommended_provider_id, recommended_model_id, selection,
            updated_at_ms, record_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'none', ?3, ?9)",
        rusqlite::params![
            decision_id,
            ROUTING_FEEDBACK_SCHEMA_VERSION,
            now_ms,
            category,
            outcome,
            confidence,
            recommended
                .as_ref()
                .map(|identity| identity.provider_id.clone()),
            recommended
                .as_ref()
                .and_then(|identity| identity.model_id.clone()),
            record_json,
        ],
    )?;
    drop(db);
    read(project, decision_id)?
        .ok_or_else(|| FeedbackError::Database("the decision record vanished after insert".into()))
}

pub fn read(
    project: &ProjectState,
    decision_id: &str,
) -> Result<Option<DecisionRecord>, FeedbackError> {
    validate_decision_id(decision_id)?;
    let row = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT decision_id, schema_version, decided_at_ms, task_category, outcome,
                    confidence, recommended_provider_id, recommended_model_id,
                    selected_provider_id, selected_model_id, selection, job_id,
                    output_evaluation, rating, feedback_note, updated_at_ms, record_json
             FROM routing_decisions WHERE decision_id=?1",
            [decision_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, Option<u8>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, i64>(15)?,
                    row.get::<_, String>(16)?,
                ))
            },
        )
        .optional()?;
    let Some((
        decision_id,
        schema_version,
        decided_at_ms,
        task_category,
        outcome,
        confidence,
        recommended_provider_id,
        recommended_model_id,
        selected_provider_id,
        selected_model_id,
        selection,
        job_id,
        evaluation,
        rating,
        feedback_note,
        updated_at_ms,
        record_json,
    )) = row
    else {
        return Ok(None);
    };
    let summary: DecisionSummary = serde_json::from_str(&record_json)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let recommended = recommended_provider_id.map(|provider_id| Identity {
        provider_id,
        model_id: recommended_model_id,
    });
    let selected = selected_provider_id.map(|provider_id| Identity {
        provider_id,
        model_id: selected_model_id,
    });
    let job_status = job_id
        .as_deref()
        .and_then(|job_id| jobs::get(project, job_id).ok())
        .map(|job| job.status);
    let job_outcome = job_status
        .as_deref()
        .map(JobOutcome::from_status)
        .unwrap_or(JobOutcome::Unknown);
    Ok(Some(DecisionRecord {
        decision_id,
        schema_version,
        decided_at_ms,
        task_category,
        outcome,
        confidence,
        recommended,
        selected,
        selection: Selection::parse(&selection).unwrap_or(Selection::None),
        job_id,
        job_status,
        job_outcome,
        output_evaluation: OutputEvaluation::parse(&evaluation)
            .unwrap_or(OutputEvaluation::Unknown),
        rating,
        feedback_note,
        updated_at_ms,
        summary,
    }))
}

/// Record which candidate the user chose. The pair must be one that was on the
/// table; a selection is never invented.
pub fn select(
    project: &ProjectState,
    decision_id: &str,
    selection: Selection,
    provider_id: Option<&str>,
    model_id: Option<&str>,
    now_ms: i64,
) -> Result<DecisionRecord, FeedbackError> {
    let current = read(project, decision_id)?
        .ok_or_else(|| FeedbackError::NotFound("routing decision".into()))?;
    if let Some(job_id) = &current.job_id {
        return Err(FeedbackError::Conflict(format!(
            "decision is already linked to job {job_id}; its selection is history"
        )));
    }
    let selected = match selection {
        Selection::None => {
            return Err(FeedbackError::Invalid(
                "selection must be recommended, alternative or dismissed".into(),
            ));
        }
        Selection::Dismissed => None,
        Selection::Recommended | Selection::Alternative => {
            let provider_id = clean_identifier(provider_id.unwrap_or_default())
                .ok_or_else(|| FeedbackError::Invalid("providerId is required".into()))?;
            let model_id = model_id.and_then(clean_identifier);
            let candidate = Identity {
                provider_id,
                model_id,
            };
            if !current.summary.candidates.contains(&candidate) {
                return Err(FeedbackError::Invalid(
                    "the selected provider/model was not one of this decision's candidates".into(),
                ));
            }
            Some(candidate)
        }
    };
    {
        let db = project.db.lock().unwrap();
        // `job_id IS NULL` makes the lock explicit in the same statement: a
        // link that lands between the read and this write cannot be silently
        // overwritten by a late selection.
        let changed = db.execute(
            "UPDATE routing_decisions
             SET selection=?2, selected_provider_id=?3, selected_model_id=?4, updated_at_ms=?5
             WHERE decision_id=?1 AND job_id IS NULL",
            rusqlite::params![
                decision_id,
                selection.as_str(),
                selected
                    .as_ref()
                    .map(|identity| identity.provider_id.clone()),
                selected
                    .as_ref()
                    .and_then(|identity| identity.model_id.clone()),
                now_ms,
            ],
        )?;
        if changed == 0 {
            return Err(FeedbackError::Conflict(
                "decision was linked to a job while you were choosing; its selection is now history"
                    .into(),
            ));
        }
    }
    read(project, decision_id)?.ok_or_else(|| FeedbackError::NotFound("routing decision".into()))
}

/// Link a real job to a decision. Only accepts a job whose type maps to the
/// decision's task and whose stored provider is the selected provider; a job
/// already linked to another decision is refused by the unique index.
pub fn link_job(
    project: &ProjectState,
    decision_id: &str,
    job_id: &str,
    now_ms: i64,
) -> Result<DecisionRecord, FeedbackError> {
    let current = read(project, decision_id)?
        .ok_or_else(|| FeedbackError::NotFound("routing decision".into()))?;
    if let Some(existing) = &current.job_id {
        if existing == job_id {
            return Ok(current);
        }
        return Err(FeedbackError::Conflict(format!(
            "decision is already linked to job {existing}"
        )));
    }
    match current.selection {
        Selection::Recommended | Selection::Alternative => {}
        Selection::Dismissed => {
            return Err(FeedbackError::Conflict(
                "a dismissed decision cannot be linked to a job".into(),
            ));
        }
        Selection::None => {
            return Err(FeedbackError::Conflict(
                "record which candidate was chosen before linking a job".into(),
            ));
        }
    }
    let Some(selected) = current.selected.clone() else {
        return Err(FeedbackError::Conflict(
            "record which candidate was chosen before linking a job".into(),
        ));
    };
    let job: JobInfo = jobs::get(project, job_id)
        .map_err(|_| FeedbackError::Invalid("job not found with that id".into()))?;
    if !job_type_supports_category(&job.job_type, &current.task_category) {
        return Err(FeedbackError::Conflict(format!(
            "job is {}, but the decision is for {}",
            job.job_type, current.task_category
        )));
    }
    let job_provider = jobs::stored_job_provider_id(project, job_id);
    match job_provider {
        Some(provider) if provider == selected.provider_id => {}
        Some(provider) => {
            return Err(FeedbackError::Conflict(format!(
                "job ran on {provider}, not the selected provider {}",
                selected.provider_id
            )));
        }
        None => {
            return Err(FeedbackError::Conflict(
                "job does not name a provider, so it cannot be attributed to this decision".into(),
            ));
        }
    }
    if let Some(job_model) = jobs::resource_admission(project, job_id)
        .ok()
        .flatten()
        .and_then(|record| record.model_id)
        && let Some(selected_model) = selected.model_id.as_deref()
        && job_model != selected_model
    {
        return Err(FeedbackError::Conflict(format!(
            "job ran model {job_model}, not the selected model {selected_model}"
        )));
    }
    let linked = {
        let db = project.db.lock().unwrap();
        db.execute(
            "UPDATE routing_decisions SET job_id=?2, updated_at_ms=?3 WHERE decision_id=?1",
            rusqlite::params![decision_id, job_id, now_ms],
        )
        .map_err(|error| match error {
            rusqlite::Error::SqliteFailure(_, _) => {
                FeedbackError::Conflict("that job is already linked to another decision".into())
            }
            other => FeedbackError::Database(other.to_string()),
        })?
    };
    if linked != 1 {
        return Err(FeedbackError::NotFound("routing decision".into()));
    }
    read(project, decision_id)?.ok_or_else(|| FeedbackError::NotFound("routing decision".into()))
}

/// Whether a decision has an output that can actually be judged. Output
/// feedback is a claim about a produced artifact, so presenting, choosing or
/// dismissing a recommendation is never enough on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputAvailability {
    /// A linked job that exists and completed: its output can be judged.
    Ready,
    /// No job is linked at all.
    NoJob,
    /// A job was linked, but its row no longer exists.
    JobMissing,
    /// The job exists and has not finished.
    Unfinished,
    /// The job ended without producing an output.
    NoOutput,
    /// The job exists but its stored status is not recognised.
    UnknownOutcome,
}

impl OutputAvailability {
    /// Resolve the claim from the jobs table, which stays the only authority on
    /// whether a job exists and how it ended.
    pub fn of(project: &ProjectState, decision: &DecisionRecord) -> Self {
        let Some(job_id) = decision.job_id.as_deref() else {
            return OutputAvailability::NoJob;
        };
        let Ok(job) = jobs::get(project, job_id) else {
            return OutputAvailability::JobMissing;
        };
        match JobOutcome::from_status(&job.status) {
            JobOutcome::Succeeded => OutputAvailability::Ready,
            JobOutcome::Queued | JobOutcome::Running => OutputAvailability::Unfinished,
            JobOutcome::Failed | JobOutcome::Cancelled => OutputAvailability::NoOutput,
            JobOutcome::Unknown => OutputAvailability::UnknownOutcome,
        }
    }

    /// Why this state cannot carry an output judgement, phrased for the user.
    pub fn reason(self) -> &'static str {
        match self {
            OutputAvailability::Ready => "the linked job completed, so its output can be judged",
            OutputAvailability::NoJob => {
                "this decision has no linked job, so there is no output to judge"
            }
            OutputAvailability::JobMissing => {
                "the linked job no longer exists, so its output cannot be judged"
            }
            OutputAvailability::Unfinished => {
                "the linked job has not finished, so there is no output to judge yet"
            }
            OutputAvailability::NoOutput => {
                "the linked job finished without producing an output to judge"
            }
            OutputAvailability::UnknownOutcome => {
                "the linked job's outcome is unknown, so its output stays unknown"
            }
        }
    }
}

/// Optional output-quality feedback. It never modifies the job, and it never
/// succeeds when its prerequisites are absent: an accepted or rejected output
/// needs a job linked to this decision that still exists and completed.
///
/// Recommendation-level feedback does not come through here — choosing or
/// dismissing a recommendation is [`select`], which is available before any job
/// exists. `unreviewed` retracts a judgement and clears the rating and note;
/// `unknown` records that the user could not judge a real job's output.
pub fn feedback(
    project: &ProjectState,
    decision_id: &str,
    evaluation: OutputEvaluation,
    rating: Option<u8>,
    note: Option<&str>,
    now_ms: i64,
) -> Result<DecisionRecord, FeedbackError> {
    let current = read(project, decision_id)?
        .ok_or_else(|| FeedbackError::NotFound("routing decision".into()))?;
    if let Some(rating) = rating
        && !(1..=5).contains(&rating)
    {
        return Err(FeedbackError::Invalid("rating must be 1–5".into()));
    }
    let note = note.map(|note| clean(note, MAX_NOTE_CHARS));
    if note.as_deref().is_some_and(str::is_empty) {
        return Err(FeedbackError::Invalid("note must not be empty".into()));
    }
    let availability = OutputAvailability::of(project, &current);
    match evaluation {
        OutputEvaluation::Unreviewed => {
            if rating.is_some() || note.is_some() {
                return Err(FeedbackError::Invalid(
                    "retracting output feedback clears the rating and note; send neither".into(),
                ));
            }
        }
        OutputEvaluation::Unknown => {
            if rating.is_some() || note.is_some() {
                return Err(FeedbackError::Invalid(
                    "a rating or note is a judgement; record the output as accepted or rejected"
                        .into(),
                ));
            }
            if matches!(
                availability,
                OutputAvailability::NoJob | OutputAvailability::JobMissing
            ) {
                return Err(FeedbackError::Conflict(availability.reason().into()));
            }
        }
        OutputEvaluation::Accepted | OutputEvaluation::Rejected => {
            if availability != OutputAvailability::Ready {
                return Err(FeedbackError::Conflict(availability.reason().into()));
            }
        }
    }
    {
        let db = project.db.lock().unwrap();
        db.execute(
            "UPDATE routing_decisions
             SET output_evaluation=?2, rating=?3, feedback_note=?4, updated_at_ms=?5
             WHERE decision_id=?1",
            rusqlite::params![decision_id, evaluation.as_str(), rating, note, now_ms],
        )?;
    }
    read(project, decision_id)?.ok_or_else(|| FeedbackError::NotFound("routing decision".into()))
}

/// Whether a job type can belong to a decision for `category`. A job payload
/// does not always carry the t2v/i2v (or text/image 3D) split, so the job type
/// admits every mode the same command creates; the selected provider must
/// still match exactly.
pub fn job_type_supports_category(job_type: &str, category: &str) -> bool {
    match job_type {
        "image.generate" => category == "text_to_image",
        "video.generate" => matches!(category, "text_to_video" | "image_to_video"),
        "hunyuan.generate" | "model3d.generate" => {
            matches!(category, "text_to_3d" | "image_to_3d")
        }
        "model3d.processing" => category == "mesh_processing",
        _ => false,
    }
}

/// Bounded, newest-first listing.
pub fn list(
    project: &ProjectState,
    limit: u32,
    offset: u32,
) -> Result<Vec<DecisionRecord>, FeedbackError> {
    let limit = limit.clamp(1, MAX_PAGE);
    let db = project.db.lock().unwrap();
    let mut statement = db.prepare(
        "SELECT decision_id FROM routing_decisions
         ORDER BY decided_at_ms DESC, decision_id DESC LIMIT ?1 OFFSET ?2",
    )?;
    let ids = statement
        .query_map(rusqlite::params![limit, offset], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(statement);
    drop(db);
    let mut records = Vec::new();
    for id in ids {
        if let Some(record) = read(project, &id)? {
            records.push(record);
        }
    }
    Ok(records)
}

/// A ratio with its own denominator and evidence level. `percent` is `None`
/// when the denominator is zero — never 0 %.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ratio {
    pub numerator: i64,
    pub denominator: i64,
    pub percent: Option<u32>,
    pub level: EvidenceLevel,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceLevel {
    Insufficient,
    Preliminary,
    Usable,
}

fn ratio(numerator: i64, denominator: i64) -> Ratio {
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

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeCounts {
    pub queued_or_running: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub unknown: i64,
}

impl OutcomeCounts {
    fn add(&mut self, outcome: JobOutcome) {
        match outcome {
            JobOutcome::Queued | JobOutcome::Running => self.queued_or_running += 1,
            JobOutcome::Succeeded => self.succeeded += 1,
            JobOutcome::Failed => self.failed += 1,
            JobOutcome::Cancelled => self.cancelled += 1,
            JobOutcome::Unknown => self.unknown += 1,
        }
    }

    /// Finished jobs only; queued/running job rows are excluded from success.
    fn terminal(&self) -> i64 {
        self.succeeded + self.failed + self.cancelled
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionCounts {
    pub none: i64,
    pub recommended: i64,
    pub alternative: i64,
    pub dismissed: i64,
}

impl SelectionCounts {
    fn decided(&self) -> i64 {
        self.recommended + self.alternative + self.dismissed
    }
}

/// One task category's evidence. Categories are never pooled.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskQuality {
    pub task_category: String,
    pub decisions: i64,
    pub selection: SelectionCounts,
    pub linked_jobs: i64,
    pub outcomes: OutcomeCounts,
    pub acceptance: Ratio,
    pub job_success: Ratio,
}

/// One selected provider's evidence.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderQuality {
    pub provider_id: String,
    pub linked_jobs: i64,
    pub unknown_model_identities: i64,
    pub outcomes: OutcomeCounts,
    pub job_success: Ratio,
    pub retry: Ratio,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityReport {
    pub generated_at_ms: i64,
    pub decisions: i64,
    pub selection: SelectionCounts,
    pub linked_jobs: i64,
    pub outcomes: OutcomeCounts,
    pub outputs: OutputCounts,
    pub unknown_model_identities: i64,
    pub recommendation_acceptance: Ratio,
    pub job_success: Ratio,
    pub retry: Ratio,
    pub output_acceptance: Ratio,
    pub average_duration_ms: Option<i64>,
    pub duration_samples: i64,
    pub by_task: Vec<TaskQuality>,
    pub by_provider: Vec<ProviderQuality>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputCounts {
    pub unreviewed: i64,
    pub accepted: i64,
    pub rejected: i64,
    pub unknown: i64,
    /// Judgements that can no longer be attributed to a real, successful
    /// output. Counted apart and kept out of the acceptance ratio.
    pub invalid: i64,
}

fn duration(job: &JobInfo) -> Option<i64> {
    match (job.started_at_ms, job.completed_at_ms) {
        (Some(started), Some(completed)) if completed >= started => Some(completed - started),
        _ => None,
    }
}

/// Read-only aggregate. Every ratio names its own scope; tiny samples are
/// labelled instead of being presented as a result.
pub fn report(project: &ProjectState, now_ms: i64) -> Result<QualityReport, FeedbackError> {
    let ids: Vec<String> = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(
            "SELECT decision_id FROM routing_decisions
             ORDER BY decided_at_ms ASC, decision_id ASC",
        )?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut records: Vec<DecisionRecord> = Vec::new();
    for id in &ids {
        if let Some(record) = read(project, id)? {
            records.push(record);
        }
    }

    let mut selection = SelectionCounts::default();
    let mut outcomes = OutcomeCounts::default();
    let mut outputs = OutputCounts::default();
    let mut linked = 0i64;
    let mut unknown_models = 0i64;
    let mut retried = 0i64;
    let mut durations: Vec<i64> = Vec::new();
    let mut by_task: std::collections::BTreeMap<String, TaskQuality> =
        std::collections::BTreeMap::new();
    let mut by_provider: std::collections::BTreeMap<String, (i64, i64, OutcomeCounts, i64)> =
        std::collections::BTreeMap::new();

    for record in &records {
        match record.selection {
            Selection::None => selection.none += 1,
            Selection::Recommended => selection.recommended += 1,
            Selection::Alternative => selection.alternative += 1,
            Selection::Dismissed => selection.dismissed += 1,
        }
        if record
            .selected
            .as_ref()
            .is_some_and(|identity| identity.model_id.is_none())
        {
            unknown_models += 1;
        }
        let task = by_task
            .entry(record.task_category.clone())
            .or_insert_with(|| TaskQuality {
                task_category: record.task_category.clone(),
                decisions: 0,
                selection: SelectionCounts::default(),
                linked_jobs: 0,
                outcomes: OutcomeCounts::default(),
                acceptance: ratio(0, 0),
                job_success: ratio(0, 0),
            });
        task.decisions += 1;
        match record.selection {
            Selection::None => task.selection.none += 1,
            Selection::Recommended => task.selection.recommended += 1,
            Selection::Alternative => task.selection.alternative += 1,
            Selection::Dismissed => task.selection.dismissed += 1,
        }
        let provider_id = record
            .selected
            .as_ref()
            .map(|identity| identity.provider_id.clone());
        if let (Some(provider_id), Some(identity)) = (provider_id.clone(), record.selected.as_ref())
        {
            let entry =
                by_provider
                    .entry(provider_id)
                    .or_insert((0, 0, OutcomeCounts::default(), 0));
            if identity.model_id.is_none() {
                entry.1 += 1;
            }
        }

        // The jobs table stays the only authority on whether the linked job
        // still exists and how it ended.
        let job = record
            .job_id
            .as_deref()
            .and_then(|job_id| jobs::get(project, job_id).ok());
        let outcome = job
            .as_ref()
            .map(|job| JobOutcome::from_status(&job.status))
            .unwrap_or(JobOutcome::Unknown);
        // A judgement is counted only while it can be attributed to a real,
        // successful output. One whose job was deleted, never succeeded or was
        // never linked is evidence of an invalid association — not an
        // acceptance and not a rejection — so it is counted apart.
        match record.output_evaluation {
            OutputEvaluation::Unreviewed => outputs.unreviewed += 1,
            OutputEvaluation::Unknown => {
                if job.is_some() {
                    outputs.unknown += 1;
                } else {
                    outputs.invalid += 1;
                }
            }
            OutputEvaluation::Accepted => {
                if job.is_some() && outcome == JobOutcome::Succeeded {
                    outputs.accepted += 1;
                } else {
                    outputs.invalid += 1;
                }
            }
            OutputEvaluation::Rejected => {
                if job.is_some() && outcome == JobOutcome::Succeeded {
                    outputs.rejected += 1;
                } else {
                    outputs.invalid += 1;
                }
            }
        }

        if record.job_id.is_none() {
            continue;
        }
        // A linked decision is counted even when its job row has since been
        // deleted: the association is still evidence, and its outcome is
        // Unknown rather than quietly excluded.
        linked += 1;
        task.linked_jobs += 1;
        outcomes.add(outcome);
        task.outcomes.add(outcome);
        let attempt = job
            .as_ref()
            .is_some_and(|job| job.attempt_count > 1 && outcome.terminal());
        if attempt {
            retried += 1;
        }
        if let Some(duration) = job.as_ref().and_then(duration) {
            durations.push(duration);
        }
        if let (Some(provider_id), Some(entry)) = (
            provider_id.as_deref(),
            by_provider.get_mut(provider_id.as_deref().unwrap_or("")),
        ) {
            let _ = provider_id;
            entry.0 += 1;
            entry.2.add(outcome);
            if attempt {
                entry.3 += 1;
            }
        }
    }
    for task in by_task.values_mut() {
        task.acceptance = ratio(task.selection.recommended, task.selection.decided());
        task.job_success = ratio(task.outcomes.succeeded, task.outcomes.terminal());
    }

    let by_provider = by_provider
        .into_iter()
        .map(
            |(provider_id, (linked_jobs, unknown_models, outcomes, retried))| ProviderQuality {
                provider_id,
                linked_jobs,
                unknown_model_identities: unknown_models,
                job_success: ratio(outcomes.succeeded, outcomes.terminal()),
                retry: ratio(retried, outcomes.terminal()),
                outcomes,
            },
        )
        .collect();

    let mut notes = vec![
        "Recommendation acceptance counts only decisions the user acted on; silence is excluded."
            .to_string(),
        "Job success counts finished jobs only; queued and running jobs are excluded.".to_string(),
        "Output acceptance counts explicit user judgements; unreviewed output is excluded."
            .to_string(),
        format!("Fewer than {MIN_SAMPLE} observations is reported as insufficient evidence."),
    ];
    if records.is_empty() {
        notes.push("No routing decisions have been recorded yet.".into());
    }
    if outputs.invalid > 0 {
        notes.push(
            "Output judgements whose linked job is missing or did not succeed are counted as invalid and excluded from output acceptance."
                .into(),
        );
    }
    let average_duration_ms = (!durations.is_empty())
        .then(|| durations.iter().copied().sum::<i64>() / durations.len() as i64);
    Ok(QualityReport {
        generated_at_ms: now_ms,
        decisions: records.len() as i64,
        recommendation_acceptance: ratio(selection.recommended, selection.decided()),
        job_success: ratio(outcomes.succeeded, outcomes.terminal()),
        retry: ratio(retried, outcomes.terminal()),
        output_acceptance: ratio(outputs.accepted, outputs.accepted + outputs.rejected),
        selection,
        linked_jobs: linked,
        outcomes,
        outputs,
        unknown_model_identities: unknown_models,
        average_duration_ms,
        duration_samples: durations.len() as i64,
        by_task: by_task.into_values().collect(),
        by_provider,
        notes,
    })
}

use rusqlite::OptionalExtension;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::HardwareSnapshot;
    use crate::providers::{HealthState, ProviderRegistry};
    use crate::resource_pressure::AdmissionState;
    use crate::routing::{
        Candidate, CandidateEligibility, Classification, ClassificationConfidence, Confidence,
        EvidenceFreshness, RoutingOutcome, ScoreBreakdown, TaskCategory, TaskRequirements,
    };

    const DECISION: &str = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60";
    const DECISION_B: &str = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e61";

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let project =
            ProjectState::create(&dir.path().join("project"), "Routing Feedback").unwrap();
        (dir, project)
    }

    fn candidate(
        provider_id: &str,
        model_id: Option<&str>,
        rank: usize,
        remote: bool,
    ) -> Candidate {
        Candidate {
            provider_id: provider_id.into(),
            provider_label: provider_id.replace('.', " "),
            model_id: model_id.map(str::to_string),
            registry_id: model_id.map(|model| format!("{provider_id}:{model}")),
            capability: None,
            capability_status: None,
            eligibility: CandidateEligibility::Eligible,
            admission: Some(AdmissionState::Safe),
            availability: None,
            remote,
            score: Some(ScoreBreakdown {
                compatibility: 3,
                availability: 2,
                admission: 3,
                preference: 0,
                total: 19,
            }),
            confidence: Confidence::Medium,
            rank: Some(rank),
            advantages: vec!["task compatibility is backed by the registry".into()],
            limitations: Vec::new(),
            missing_evidence: Vec::new(),
            blockers: Vec::new(),
        }
    }

    fn classification(category: TaskCategory) -> Classification {
        Classification {
            category: Some(category),
            supported: true,
            confidence: ClassificationConfidence::Explicit,
            evidence: vec!["fixture".into()],
            alternatives: Vec::new(),
            missing_information: Vec::new(),
            needs_clarification: false,
        }
    }

    fn recommendation(category: TaskCategory) -> Recommendation {
        let mut best = candidate("local.a1111", Some("sdxl.safetensors"), 1, false);
        best.confidence = Confidence::High;
        Recommendation {
            schema_version: 1,
            decision_id: None,
            classification: classification(category),
            requirements: TaskRequirements::default(),
            outcome: RoutingOutcome::Recommended,
            recommended: Some(best),
            alternatives: vec![candidate(
                "cloud.gemini",
                Some("gemini-nano-banana-2.1"),
                2,
                true,
            )],
            blocked: vec![candidate("local.comfyui", None, 0, false)],
            reasons: vec!["sdxl.safetensors matches text to image".into()],
            trade_offs: Vec::new(),
            unknowns: vec!["no measured latency".into()],
            confidence: Confidence::High,
            evidence: EvidenceFreshness {
                snapshot_age_ms: 400,
                snapshot_stale: false,
                snapshot_available: true,
                models_discovered: true,
                decided_at_ms: 1_700_000_000_000,
            },
            advisory: "Recommendation only.".into(),
        }
    }

    fn record(project: &ProjectState, id: &str, category: TaskCategory) -> DecisionRecord {
        record_at(project, id, category, 1_700_000_000_000)
    }

    fn record_at(
        project: &ProjectState,
        id: &str,
        category: TaskCategory,
        now: i64,
    ) -> DecisionRecord {
        super::record(project, id, &recommendation(category), now).unwrap()
    }

    fn image_registry() -> ProviderRegistry {
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, HealthState::Healthy, None)
            .unwrap();
        registry
    }

    fn image_job(project: &ProjectState) -> JobInfo {
        use crate::image_generation::ImageGenerationRequest;
        jobs::create_image_generation(
            project,
            &image_registry(),
            &HardwareSnapshot::unknown(),
            jobs::CreateImageGenerationJobInput {
                request: ImageGenerationRequest {
                    schema_version: 1,
                    prompt: "a lighthouse".into(),
                    negative_prompt: None,
                    width: 512,
                    height: 512,
                    seed: Some(1),
                    steps: 20,
                    guidance: 7.0,
                    output_count: 1,
                },
                provider_id: Some("local.a1111".into()),
            },
        )
        .unwrap()
        .job
    }

    fn set_job(
        project: &ProjectState,
        job_id: &str,
        status: &str,
        attempt_count: u32,
        started: bool,
        completed: bool,
    ) {
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status=?2, attempt_count=?3,
                        started_at_ms=CASE WHEN ?4 THEN 1000 ELSE NULL END,
                        completed_at_ms=CASE WHEN ?5 THEN 6000 ELSE NULL END
                     WHERE job_id=?1",
                    rusqlite::params![job_id, status, attempt_count, started, completed],
                )
            })
            .unwrap();
    }

    fn select_recommended(project: &ProjectState, id: &str) -> DecisionRecord {
        super::select(
            project,
            id,
            Selection::Recommended,
            Some("local.a1111"),
            Some("sdxl.safetensors"),
            1_700_000_001_000,
        )
        .unwrap()
    }

    #[test]
    fn a_decision_records_its_evidence_without_a_prompt() {
        let (_dir, project) = project();
        let stored = record(&project, DECISION, TaskCategory::TextToImage);
        assert_eq!(stored.task_category, "text_to_image");
        assert_eq!(stored.selection, Selection::None);
        assert_eq!(stored.output_evaluation, OutputEvaluation::Unreviewed);
        assert_eq!(
            stored.recommended,
            Some(Identity {
                provider_id: "local.a1111".into(),
                model_id: Some("sdxl.safetensors".into())
            })
        );
        assert_eq!(stored.summary.candidates.len(), 2);
        assert_eq!(stored.summary.blocked_count, 1);
        assert!(stored.summary.models_discovered);
        let raw: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT record_json FROM routing_decisions WHERE decision_id=?1",
                    [DECISION],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert!(!raw.contains("a lighthouse"));
    }

    #[test]
    fn list_is_newest_first_and_bounded() {
        let (_dir, project) = project();
        record_at(&project, DECISION, TaskCategory::TextToImage, 1_000);
        record_at(&project, DECISION_B, TaskCategory::MeshProcessing, 2_000);
        let rows = list(&project, 10, 0).unwrap();
        assert_eq!(rows[0].decision_id, DECISION_B);
        assert_eq!(list(&project, 10, 1).unwrap()[0].decision_id, DECISION);
        assert_eq!(list(&project, 0, 0).unwrap().len(), 1, "limit clamps to 1");
    }

    #[test]
    fn a_non_uuid_decision_id_is_rejected() {
        let (_dir, project) = project();
        let error = super::record(
            &project,
            "not-a-uuid",
            &recommendation(TaskCategory::TextToImage),
            1_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("UUID"));
        assert!(validate_decision_id(DECISION).is_ok());
    }

    #[test]
    fn selecting_the_recommendation_stores_the_genuine_identity() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let stored = select_recommended(&project, DECISION);
        assert_eq!(stored.selection, Selection::Recommended);
        assert_eq!(stored.selected.as_ref().unwrap().provider_id, "local.a1111");
        assert_eq!(
            stored.selected.as_ref().unwrap().model_id.as_deref(),
            Some("sdxl.safetensors")
        );
    }

    #[test]
    fn an_alternative_selection_is_recorded_as_such() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let stored = super::select(
            &project,
            DECISION,
            Selection::Alternative,
            Some("cloud.gemini"),
            Some("gemini-nano-banana-2.1"),
            1_000,
        )
        .unwrap();
        assert_eq!(stored.selection, Selection::Alternative);
        assert_eq!(stored.selected.unwrap().provider_id, "cloud.gemini");
    }

    #[test]
    fn a_candidate_that_was_not_on_the_table_is_rejected() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let error = super::select(
            &project,
            DECISION,
            Selection::Recommended,
            Some("local.hunyuan"),
            None,
            1_000,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not one of this decision's candidates")
        );
    }

    #[test]
    fn a_dismissed_decision_cannot_be_linked_to_a_job() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let dismissed =
            super::select(&project, DECISION, Selection::Dismissed, None, None, 1_000).unwrap();
        assert_eq!(dismissed.selection, Selection::Dismissed);
        assert!(dismissed.selected.is_none());
        let job = image_job(&project);
        let error = link_job(&project, DECISION, &job.job_id, 2_000).unwrap_err();
        assert!(error.to_string().contains("dismissed"));
    }

    #[test]
    fn linking_requires_a_recorded_selection() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let job = image_job(&project);
        let error = link_job(&project, DECISION, &job.job_id, 2_000).unwrap_err();
        assert!(error.to_string().contains("record which candidate"));
    }

    #[test]
    fn linking_rejects_an_unknown_job() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let error = link_job(
            &project,
            DECISION,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5eff",
            2_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("job not found"));
    }

    #[test]
    fn linking_rejects_a_job_from_another_task() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::MeshProcessing);
        super::select(
            &project,
            DECISION,
            Selection::Recommended,
            Some("local.a1111"),
            Some("sdxl.safetensors"),
            1_000,
        )
        .unwrap();
        let job = image_job(&project);
        let error = link_job(&project, DECISION, &job.job_id, 2_000).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("decision is for mesh_processing")
        );
    }

    #[test]
    fn linking_rejects_a_job_with_another_provider() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        super::select(
            &project,
            DECISION,
            Selection::Recommended,
            Some("local.a1111"),
            Some("sdxl.safetensors"),
            1_000,
        )
        .unwrap();
        let diagnostic = jobs::create(
            &project,
            jobs::CreateDiagnosticJobInput {
                duration_ms: 10,
                failure_mode: jobs::FailureMode::None,
                max_attempts: 2,
            },
        )
        .unwrap();
        let error = link_job(&project, DECISION, &diagnostic.job_id, 2_000).unwrap_err();
        // A diagnostic job is not a routed task at all.
        assert!(error.to_string().contains("decision is for text_to_image"));
    }

    #[test]
    fn a_linked_job_cannot_be_claimed_by_another_decision() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();

        record(&project, DECISION_B, TaskCategory::TextToImage);
        select_recommended(&project, DECISION_B);
        let error = link_job(&project, DECISION_B, &job.job_id, 3_000).unwrap_err();
        assert!(error.to_string().contains("already linked"));
        assert!(
            read(&project, DECISION_B)
                .unwrap()
                .unwrap()
                .job_id
                .is_none()
        );
    }

    #[test]
    fn linking_is_idempotent_and_locks_the_selection() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let first = link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        let again = link_job(&project, DECISION, &job.job_id, 3_000).unwrap();
        assert_eq!(first.job_id, again.job_id);
        let error = super::select(
            &project,
            DECISION,
            Selection::Alternative,
            Some("cloud.gemini"),
            Some("gemini-nano-banana-2.1"),
            4_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("history"));
    }

    #[test]
    fn feedback_is_optional_and_never_touches_the_job() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "completed", 1, true, true);
        let before = jobs::get(&project, &job.job_id).unwrap();

        let reviewed = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            Some(4),
            Some("  crisp\u{0007} result  "),
            3_000,
        )
        .unwrap();
        assert_eq!(reviewed.output_evaluation, OutputEvaluation::Accepted);
        assert_eq!(reviewed.rating, Some(4));
        assert_eq!(reviewed.feedback_note.as_deref(), Some("crisp result"));
        let after = jobs::get(&project, &job.job_id).unwrap();
        assert_eq!(before.status, after.status);
        assert_eq!(before.attempt_count, after.attempt_count);
    }

    #[test]
    fn feedback_validation_refuses_impossible_values() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let bad_rating = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Rejected,
            Some(9),
            None,
            1_000,
        )
        .unwrap_err();
        assert!(bad_rating.to_string().contains("1–5"));
        let empty_note = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Rejected,
            None,
            Some("   "),
            1_000,
        )
        .unwrap_err();
        assert!(empty_note.to_string().contains("must not be empty"));
        let missing = super::feedback(
            &project,
            DECISION_B,
            OutputEvaluation::Rejected,
            None,
            None,
            1_000,
        )
        .unwrap_err();
        assert!(missing.to_string().contains("not found"));
    }

    #[test]
    fn notes_are_bounded() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "completed", 1, true, true);
        let long = "x".repeat(MAX_NOTE_CHARS + 50);
        let stored = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            None,
            Some(&long),
            1_000,
        )
        .unwrap();
        assert_eq!(
            stored.feedback_note.as_deref().map(|note| note.len()),
            Some(MAX_NOTE_CHARS)
        );
    }

    #[test]
    fn an_empty_project_reports_insufficient_evidence_not_zero_quality() {
        let (_dir, project) = project();
        let report = super::report(&project, 1_000).unwrap();
        assert_eq!(report.decisions, 0);
        assert_eq!(report.recommendation_acceptance.percent, None);
        assert_eq!(
            report.recommendation_acceptance.level,
            EvidenceLevel::Insufficient
        );
        assert_eq!(report.job_success.percent, None);
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("No routing decisions"))
        );
    }

    #[test]
    fn outcomes_and_selections_are_counted_separately() {
        let (_dir, project) = project();
        // Three accepted recommendations with different job results, one
        // dismissed, two presented-but-ignored.
        let mut job_ids = Vec::new();
        for decision in [DECISION, DECISION_B, "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e62"] {
            record(&project, decision, TaskCategory::TextToImage);
            select_recommended(&project, decision);
            let job = image_job(&project);
            link_job(&project, decision, &job.job_id, 2_000).unwrap();
            job_ids.push(job.job_id);
        }
        set_job(&project, &job_ids[0], "completed", 1, true, true);
        set_job(&project, &job_ids[1], "failed", 2, true, true);
        set_job(&project, &job_ids[2], "running", 1, true, false);
        record(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e63",
            TaskCategory::TextToImage,
        );
        super::select(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e63",
            Selection::Dismissed,
            None,
            None,
            2_000,
        )
        .unwrap();
        record(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e64",
            TaskCategory::TextToImage,
        );
        record(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e65",
            TaskCategory::TextToImage,
        );

        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.decisions, 6);
        assert_eq!(report.selection.recommended, 3);
        assert_eq!(report.selection.dismissed, 1);
        assert_eq!(report.selection.none, 2);
        assert_eq!(
            report.recommendation_acceptance.numerator, 3,
            "only acted-on decisions form the denominator"
        );
        assert_eq!(report.recommendation_acceptance.denominator, 4);
        assert_eq!(report.linked_jobs, 3);
        assert_eq!(report.outcomes.succeeded, 1);
        assert_eq!(report.outcomes.failed, 1);
        assert_eq!(report.outcomes.queued_or_running, 1);
        assert_eq!(
            report.job_success.denominator, 2,
            "running jobs are excluded from success"
        );
        assert_eq!(report.retry.numerator, 1);
        assert_eq!(
            report.duration_samples, 2,
            "only finished jobs have a duration"
        );
        assert_eq!(report.average_duration_ms, Some(5_000));
        assert_eq!(
            report.unknown_model_identities, 0,
            "a genuine model id is not counted as unknown"
        );
    }

    #[test]
    fn job_success_and_output_acceptance_stay_separate() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "completed", 1, true, true);
        super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Rejected,
            None,
            None,
            3_000,
        )
        .unwrap();

        let report = super::report(&project, 4_000).unwrap();
        assert_eq!(report.outcomes.succeeded, 1);
        assert_eq!(report.outputs.rejected, 1);
        assert_eq!(report.outputs.accepted, 0);
        assert_eq!(report.output_acceptance.percent, Some(0));
        assert_eq!(report.job_success.percent, Some(100));
    }

    #[test]
    fn unreviewed_output_is_never_counted_as_accepted() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "completed", 1, true, true);
        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.outputs.unreviewed, 1);
        assert_eq!(report.output_acceptance.denominator, 0);
        assert_eq!(report.output_acceptance.percent, None);
    }

    #[test]
    fn tasks_and_providers_are_grouped_without_pooling() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "completed", 1, true, true);

        record(&project, DECISION_B, TaskCategory::MeshProcessing);
        super::select(
            &project,
            DECISION_B,
            Selection::Recommended,
            Some("cloud.gemini"),
            Some("gemini-nano-banana-2.1"),
            2_000,
        )
        .unwrap();

        let report = super::report(&project, 3_000).unwrap();
        let image = report
            .by_task
            .iter()
            .find(|task| task.task_category == "text_to_image")
            .unwrap();
        let mesh = report
            .by_task
            .iter()
            .find(|task| task.task_category == "mesh_processing")
            .unwrap();
        assert_eq!(image.job_success.numerator, 1);
        assert_eq!(mesh.job_success.denominator, 0);
        assert_eq!(mesh.linked_jobs, 0);
        let gemini = report
            .by_provider
            .iter()
            .find(|provider| provider.provider_id == "cloud.gemini")
            .unwrap();
        assert_eq!(
            gemini.unknown_model_identities, 0,
            "genuine model ids are known"
        );
        assert_eq!(gemini.linked_jobs, 0);
    }

    #[test]
    fn a_small_sample_is_labelled_preliminary_not_proven() {
        let (_dir, project) = project();
        for index in 0..MIN_SAMPLE {
            let id = format!("0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e7{index}");
            record(&project, &id, TaskCategory::TextToImage);
            select_recommended(&project, &id);
        }
        let report = super::report(&project, 1_000).unwrap();
        assert_eq!(report.recommendation_acceptance.denominator, MIN_SAMPLE);
        assert_eq!(
            report.recommendation_acceptance.level,
            EvidenceLevel::Preliminary
        );
        assert!(report.recommendation_acceptance.denominator < USABLE_SAMPLE);
    }

    #[test]
    fn a_cancelled_job_is_counted_without_becoming_a_success() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "cancelled", 1, true, false);
        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.outcomes.cancelled, 1);
        assert_eq!(report.outcomes.succeeded, 0);
        assert_eq!(report.job_success.percent, Some(0));
    }

    #[test]
    fn an_unknown_job_status_stays_unknown() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='queued' WHERE job_id=?1",
                    [&job.job_id],
                )
            })
            .unwrap();
        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.outcomes.queued_or_running, 1);
        assert_eq!(report.job_success.denominator, 0);
        assert_eq!(JobOutcome::from_status("teleported"), JobOutcome::Unknown);
    }

    #[test]
    fn an_unknown_model_identity_is_counted_as_unknown() {
        let (_dir, project) = project();
        let mut fixture = recommendation(TaskCategory::TextToImage);
        fixture.alternatives = vec![candidate("cloud.gemini", None, 2, true)];
        super::record(&project, DECISION, &fixture, 1_000).unwrap();
        super::select(
            &project,
            DECISION,
            Selection::Alternative,
            Some("cloud.gemini"),
            None,
            2_000,
        )
        .unwrap();
        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.unknown_model_identities, 1);
        let gemini = &report.by_provider[0];
        assert_eq!(gemini.unknown_model_identities, 1);
        assert_eq!(gemini.provider_id, "cloud.gemini");
    }

    #[test]
    fn a_deleted_job_keeps_its_association_and_reads_as_unknown() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        project
            .with_db(|db| db.execute("DELETE FROM jobs WHERE job_id=?1", [&job.job_id]))
            .unwrap();

        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(stored.job_id.as_deref(), Some(job.job_id.as_str()));
        assert_eq!(stored.job_outcome, JobOutcome::Unknown);
        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.linked_jobs, 1);
        assert_eq!(report.outcomes.unknown, 1);
        assert_eq!(
            report.job_success.denominator, 0,
            "unknown is not a failure"
        );
    }

    #[test]
    fn a_damaged_decision_table_is_an_error_not_an_empty_history() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        project
            .with_db(|db| db.execute_batch("DROP TABLE routing_decisions;"))
            .unwrap();
        assert!(list(&project, 10, 0).is_err());
        assert!(super::report(&project, 1_000).is_err());
        assert!(read(&project, DECISION).is_err());
    }

    #[test]
    fn the_command_payload_uses_the_frontend_field_names() {
        let (_dir, project) = project();
        let weight = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let stored = link_job(&project, DECISION, &weight.job_id, 2_000).unwrap();
        let json = serde_json::to_value(&stored).unwrap();
        for key in [
            "decisionId",
            "taskCategory",
            "outputEvaluation",
            "jobOutcome",
            "jobStatus",
            "recommended",
            "selected",
            "summary",
        ] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        assert_eq!(json["jobOutcome"], "queued");
        assert_eq!(json["selection"], "recommended");
        let raw = json.to_string();
        assert!(!raw.contains("a lighthouse"), "no prompt may be stored");
        assert!(!raw.contains("prompt"), "no prompt field may be stored");

        let quality = serde_json::to_value(super::report(&project, 3_000).unwrap()).unwrap();
        for key in ["unreviewed", "accepted", "rejected", "unknown", "invalid"] {
            assert!(
                quality["outputs"].get(key).is_some(),
                "missing outputs.{key}"
            );
        }
        assert_eq!(quality["outputs"]["invalid"], 0);
    }

    #[test]
    fn feedback_never_renders_silence_as_acceptance() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(stored.output_evaluation, OutputEvaluation::Unreviewed);
        assert_eq!(stored.rating, None);
        let report = super::report(&project, 2_000).unwrap();
        assert_eq!(report.output_acceptance.percent, None);
    }

    #[test]
    fn a_decision_cannot_be_read_with_a_bad_id() {
        let (_dir, project) = project();
        assert!(read(&project, "nope").is_err());
    }

    fn settled_job(project: &ProjectState, decision: &str) -> JobInfo {
        let job = image_job(project);
        record(project, decision, TaskCategory::TextToImage);
        select_recommended(project, decision);
        link_job(project, decision, &job.job_id, 2_000).unwrap();
        set_job(project, &job.job_id, "completed", 1, true, true);
        job
    }

    #[test]
    fn output_feedback_requires_a_linked_job() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        for evaluation in [OutputEvaluation::Accepted, OutputEvaluation::Rejected] {
            let error =
                super::feedback(&project, DECISION, evaluation, None, None, 1_000).unwrap_err();
            assert!(matches!(error, FeedbackError::Conflict(_)), "{error}");
            assert!(error.to_string().contains("no linked job"), "{error}");
        }
        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(
            stored.output_evaluation,
            OutputEvaluation::Unreviewed,
            "a refused claim must not be stored"
        );
        let report = super::report(&project, 2_000).unwrap();
        assert_eq!(report.outputs.accepted, 0);
        assert_eq!(report.outputs.rejected, 0);
        assert_eq!(report.output_acceptance.denominator, 0);
    }

    #[test]
    fn recommendation_feedback_needs_no_job_and_stays_separate() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        record(&project, DECISION_B, TaskCategory::TextToImage);
        let dismissed =
            super::select(&project, DECISION, Selection::Dismissed, None, None, 1_000).unwrap();
        assert_eq!(dismissed.selection, Selection::Dismissed);
        assert!(dismissed.job_id.is_none());
        let alternative = super::select(
            &project,
            DECISION_B,
            Selection::Alternative,
            Some("cloud.gemini"),
            Some("gemini-nano-banana-2.1"),
            1_000,
        )
        .unwrap();
        assert_eq!(alternative.selection, Selection::Alternative);
        assert!(alternative.job_id.is_none());

        // A choice is not an output: output feedback stays refused.
        let error = super::feedback(
            &project,
            DECISION_B,
            OutputEvaluation::Accepted,
            None,
            None,
            2_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("no linked job"), "{error}");

        let report = super::report(&project, 3_000).unwrap();
        assert_eq!(report.selection.alternative, 1);
        assert_eq!(report.selection.dismissed, 1);
        assert_eq!(report.linked_jobs, 0);
        assert_eq!(report.outputs.unreviewed, 2);
        assert_eq!(report.outputs.accepted, 0);
    }

    #[test]
    fn a_queued_or_running_job_has_no_output_to_evaluate() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();

        let queued = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap_err();
        assert!(queued.to_string().contains("has not finished"), "{queued}");
        set_job(&project, &job.job_id, "running", 1, true, false);
        let running = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Rejected,
            None,
            None,
            4_000,
        )
        .unwrap_err();
        assert!(
            running.to_string().contains("has not finished"),
            "{running}"
        );

        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(stored.output_evaluation, OutputEvaluation::Unreviewed);
        // "I cannot judge this yet" remains recordable for a real job.
        let unknown = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Unknown,
            None,
            None,
            5_000,
        )
        .unwrap();
        assert_eq!(unknown.output_evaluation, OutputEvaluation::Unknown);
    }

    #[test]
    fn a_failed_or_cancelled_job_never_becomes_an_output_rejection() {
        let (_dir, project) = project();
        let job = image_job(&project);
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        set_job(&project, &job.job_id, "failed", 2, true, true);
        let failed = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Rejected,
            None,
            None,
            3_000,
        )
        .unwrap_err();
        assert!(matches!(failed, FeedbackError::Conflict(_)), "{failed}");
        assert!(
            failed.to_string().contains("without producing an output"),
            "{failed}"
        );

        let cancelled_job = image_job(&project);
        record(&project, DECISION_B, TaskCategory::TextToImage);
        select_recommended(&project, DECISION_B);
        link_job(&project, DECISION_B, &cancelled_job.job_id, 2_000).unwrap();
        set_job(&project, &cancelled_job.job_id, "cancelled", 1, true, false);
        let cancelled = super::feedback(
            &project,
            DECISION_B,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap_err();
        assert!(
            cancelled
                .to_string()
                .contains("without producing an output"),
            "{cancelled}"
        );

        let report = super::report(&project, 4_000).unwrap();
        assert_eq!(report.outcomes.failed, 1);
        assert_eq!(report.outcomes.cancelled, 1);
        assert_eq!(report.outputs.rejected, 0);
        assert_eq!(report.outputs.accepted, 0);
        assert_eq!(report.outputs.invalid, 0);
        assert_eq!(report.output_acceptance.denominator, 0);
        assert_eq!(report.job_success.percent, Some(0));
    }

    #[test]
    fn a_deleted_job_cannot_have_its_output_judged() {
        let (_dir, project) = project();
        let job = settled_job(&project, DECISION);
        project
            .with_db(|db| db.execute("DELETE FROM jobs WHERE job_id=?1", [&job.job_id]))
            .unwrap();
        let error = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap_err();
        assert!(matches!(error, FeedbackError::Conflict(_)), "{error}");
        assert!(error.to_string().contains("no longer exists"), "{error}");
        assert_eq!(
            read(&project, DECISION).unwrap().unwrap().output_evaluation,
            OutputEvaluation::Unreviewed
        );
    }

    #[test]
    fn output_feedback_cannot_borrow_another_decisions_job() {
        let (_dir, project) = project();
        let job = settled_job(&project, DECISION);
        record(&project, DECISION_B, TaskCategory::TextToImage);
        select_recommended(&project, DECISION_B);
        let error = super::feedback(
            &project,
            DECISION_B,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("no linked job"), "{error}");
        assert_eq!(
            read(&project, DECISION).unwrap().unwrap().job_id.as_deref(),
            Some(job.job_id.as_str()),
            "the owning decision keeps its job"
        );
        let report = super::report(&project, 4_000).unwrap();
        assert_eq!(report.linked_jobs, 1);
        assert_eq!(report.outputs.accepted, 0);
    }

    #[test]
    fn repeated_feedback_is_last_write_wins() {
        let (_dir, project) = project();
        let _job = settled_job(&project, DECISION);
        super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            Some(5),
            Some("first"),
            3_000,
        )
        .unwrap();
        let stored = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Rejected,
            Some(2),
            Some("second"),
            4_000,
        )
        .unwrap();
        assert_eq!(stored.output_evaluation, OutputEvaluation::Rejected);
        assert_eq!(stored.rating, Some(2));
        assert_eq!(stored.feedback_note.as_deref(), Some("second"));
        assert_eq!(stored.updated_at_ms, 4_000);
        let report = super::report(&project, 5_000).unwrap();
        assert_eq!(report.outputs.accepted, 0);
        assert_eq!(report.outputs.rejected, 1);
        assert_eq!(report.output_acceptance.percent, Some(0));
    }

    #[test]
    fn retracting_feedback_clears_the_judgement() {
        let (_dir, project) = project();
        let _job = settled_job(&project, DECISION);
        super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            Some(4),
            Some("good"),
            3_000,
        )
        .unwrap();
        let retracted = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Unreviewed,
            None,
            None,
            4_000,
        )
        .unwrap();
        assert_eq!(retracted.output_evaluation, OutputEvaluation::Unreviewed);
        assert_eq!(retracted.rating, None);
        assert_eq!(retracted.feedback_note, None);
        let report = super::report(&project, 5_000).unwrap();
        assert_eq!(report.outputs.unreviewed, 1);
        assert_eq!(report.outputs.accepted, 0);
        assert_eq!(report.output_acceptance.denominator, 0);
    }

    #[test]
    fn a_rating_or_note_requires_an_explicit_judgement() {
        let (_dir, project) = project();
        let _job = settled_job(&project, DECISION);
        let rated_unknown = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Unknown,
            Some(3),
            None,
            3_000,
        )
        .unwrap_err();
        assert!(
            rated_unknown.to_string().contains("is a judgement"),
            "{rated_unknown}"
        );
        let noted_unknown = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Unknown,
            None,
            Some("wobbly"),
            3_000,
        )
        .unwrap_err();
        assert!(
            noted_unknown.to_string().contains("is a judgement"),
            "{noted_unknown}"
        );
        let rated_retraction = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Unreviewed,
            Some(3),
            None,
            3_000,
        )
        .unwrap_err();
        assert!(
            rated_retraction.to_string().contains("clears the rating"),
            "{rated_retraction}"
        );
        assert_eq!(
            read(&project, DECISION).unwrap().unwrap().output_evaluation,
            OutputEvaluation::Unreviewed
        );
    }

    #[test]
    fn a_judgement_whose_job_disappears_leaves_the_ratio_alone() {
        let (_dir, project) = project();
        let job = settled_job(&project, DECISION);
        super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap();
        let before = super::report(&project, 4_000).unwrap();
        assert_eq!(before.outputs.accepted, 1);
        assert_eq!(before.output_acceptance.percent, Some(100));

        project
            .with_db(|db| db.execute("DELETE FROM jobs WHERE job_id=?1", [&job.job_id]))
            .unwrap();
        let after = super::report(&project, 5_000).unwrap();
        assert_eq!(after.linked_jobs, 1, "the association is still history");
        assert_eq!(after.outcomes.unknown, 1);
        assert_eq!(
            after.outputs.accepted, 0,
            "a deleted job is not a successful output"
        );
        assert_eq!(after.outputs.invalid, 1);
        assert_eq!(after.output_acceptance.denominator, 0);
        assert_eq!(after.output_acceptance.percent, None);
        assert!(after.notes.iter().any(|note| note.contains("invalid")));
    }

    #[test]
    fn a_linked_job_with_an_unknown_status_offers_no_output() {
        let (_dir, project) = project();
        let job = settled_job(&project, DECISION);
        // A stored status the schema would not accept normally: the defensive
        // mapping must report it as unknown rather than as a success.
        project
            .with_db(|db| {
                db.execute_batch("PRAGMA ignore_check_constraints = ON;")?;
                db.execute(
                    "UPDATE jobs SET status='teleported' WHERE job_id=?1",
                    [&job.job_id],
                )?;
                Ok(())
            })
            .unwrap();
        let error = super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("outcome is unknown"), "{error}");
        assert_eq!(
            OutputAvailability::of(&project, &read(&project, DECISION).unwrap().unwrap()),
            OutputAvailability::UnknownOutcome
        );
    }
}
