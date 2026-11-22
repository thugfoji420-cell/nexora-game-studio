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
/// Phase 2A.23: the exact score components the router used for one candidate.
///
/// They were not kept before this phase, which is why an older record has none:
/// a weight change cannot be evaluated against a ranking whose components were
/// never stored, and reconstructing them later would be invention.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateScore {
    pub provider_id: String,
    pub model_id: Option<String>,
    pub compatibility: u8,
    pub availability: u8,
    pub admission: u8,
    pub preference: u8,
    pub total: u16,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionSummary {
    pub candidates: Vec<Identity>,
    /// Absent on records written before Phase 2A.23.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scored: Vec<CandidateScore>,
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

/// The ranked candidates' own score components, in rank order. Bounded: a
/// candidate beyond the limit is dropped rather than silently changing a
/// ranking, and a candidate without a score (blocked before ranking) has
/// nothing to record.
pub const MAX_SCORED_CANDIDATES: usize = 8;

fn scored_candidates(recommendation: &Recommendation) -> Vec<CandidateScore> {
    recommendation
        .recommended
        .iter()
        .chain(recommendation.alternatives.iter())
        .filter_map(|candidate| {
            let score = candidate.score.as_ref()?;
            Some(CandidateScore {
                provider_id: candidate.provider_id.clone(),
                model_id: candidate.model_id.clone(),
                compatibility: score.compatibility,
                availability: score.availability,
                admission: score.admission,
                preference: score.preference,
                total: score.total,
            })
        })
        .take(MAX_SCORED_CANDIDATES)
        .collect()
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
        scored: scored_candidates(recommendation),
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
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'none', ?3, ?9)
         ON CONFLICT(decision_id) DO NOTHING",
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
    let stored = read(project, decision_id)?.ok_or_else(|| {
        FeedbackError::Database("the decision record vanished after insert".into())
    })?;
    // A repeated write is idempotent only when it describes the same decision.
    // Retrying the same record returns the stored row (with any selection the
    // user made since); a different record under the same id is a conflict and
    // is refused rather than overwriting history.
    let stored_summary = serde_json::to_string(&stored.summary)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    if stored_summary != record_json
        || stored.task_category != category
        || stored.outcome != outcome
    {
        return Err(FeedbackError::Conflict(format!(
            "decision {decision_id} already records different evidence"
        )));
    }
    Ok(stored)
}

const DECISION_COLUMNS: &str = "decision_id, schema_version, decided_at_ms, task_category, outcome, confidence, recommended_provider_id, recommended_model_id, selected_provider_id, selected_model_id, selection, job_id, output_evaluation, rating, feedback_note, updated_at_ms, record_json";

/// A decision row exactly as stored. The job it points at is resolved
/// separately, so a whole-project report loads every row once and attaches jobs
/// in bulk instead of issuing a query per record.
struct StoredDecision {
    decision_id: String,
    schema_version: u32,
    decided_at_ms: i64,
    task_category: String,
    outcome: String,
    confidence: String,
    recommended_provider_id: Option<String>,
    recommended_model_id: Option<String>,
    selected_provider_id: Option<String>,
    selected_model_id: Option<String>,
    selection: String,
    job_id: Option<String>,
    evaluation: String,
    rating: Option<u8>,
    feedback_note: Option<String>,
    updated_at_ms: i64,
    record_json: String,
}

fn decode_stored_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredDecision> {
    Ok(StoredDecision {
        decision_id: row.get(0)?,
        schema_version: row.get(1)?,
        decided_at_ms: row.get(2)?,
        task_category: row.get(3)?,
        outcome: row.get(4)?,
        confidence: row.get(5)?,
        recommended_provider_id: row.get(6)?,
        recommended_model_id: row.get(7)?,
        selected_provider_id: row.get(8)?,
        selected_model_id: row.get(9)?,
        selection: row.get(10)?,
        job_id: row.get(11)?,
        evaluation: row.get(12)?,
        rating: row.get(13)?,
        feedback_note: row.get(14)?,
        updated_at_ms: row.get(15)?,
        record_json: row.get(16)?,
    })
}

impl StoredDecision {
    /// Build the record the UI sees. The job status is passed in from the jobs
    /// table (single row or bulk), which stays the only authority on whether the
    /// job exists and how it ended.
    fn decode(self, job_status: Option<String>) -> Result<DecisionRecord, FeedbackError> {
        let summary: DecisionSummary = serde_json::from_str(&self.record_json)
            .map_err(|error| FeedbackError::Database(error.to_string()))?;
        let recommended = self.recommended_provider_id.map(|provider_id| Identity {
            provider_id,
            model_id: self.recommended_model_id,
        });
        let selected = self.selected_provider_id.map(|provider_id| Identity {
            provider_id,
            model_id: self.selected_model_id,
        });
        let job_outcome = job_status
            .as_deref()
            .map(JobOutcome::from_status)
            .unwrap_or(JobOutcome::Unknown);
        Ok(DecisionRecord {
            decision_id: self.decision_id,
            schema_version: self.schema_version,
            decided_at_ms: self.decided_at_ms,
            task_category: self.task_category,
            outcome: self.outcome,
            confidence: self.confidence,
            recommended,
            selected,
            selection: Selection::parse(&self.selection).unwrap_or(Selection::None),
            job_id: self.job_id,
            job_status,
            job_outcome,
            output_evaluation: OutputEvaluation::parse(&self.evaluation)
                .unwrap_or(OutputEvaluation::Unknown),
            rating: self.rating,
            feedback_note: self.feedback_note,
            updated_at_ms: self.updated_at_ms,
            summary,
        })
    }
}

fn read_stored(
    db: &rusqlite::Connection,
    decision_id: &str,
) -> Result<Option<StoredDecision>, FeedbackError> {
    db.query_row(
        &format!("SELECT {DECISION_COLUMNS} FROM routing_decisions WHERE decision_id=?1"),
        [decision_id],
        decode_stored_row,
    )
    .optional()
    .map_err(Into::into)
}

fn load_stored(db: &rusqlite::Connection) -> Result<Vec<StoredDecision>, FeedbackError> {
    let mut statement = db.prepare(&format!(
        "SELECT {DECISION_COLUMNS} FROM routing_decisions ORDER BY decided_at_ms ASC, decision_id ASC"
    ))?;
    let rows = statement.query_map([], decode_stored_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Phase 2A.27 — newest-first, explicitly bounded. One extra row is read so the
/// caller can say truthfully whether older records exist beyond the scan.
fn load_stored_limited(
    db: &rusqlite::Connection,
    limit: usize,
) -> Result<Vec<StoredDecision>, FeedbackError> {
    let mut statement = db.prepare(&format!(
        "SELECT {DECISION_COLUMNS} FROM routing_decisions ORDER BY decided_at_ms DESC, decision_id DESC LIMIT ?1"
    ))?;
    let rows = statement.query_map([limit as i64], decode_stored_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn read(
    project: &ProjectState,
    decision_id: &str,
) -> Result<Option<DecisionRecord>, FeedbackError> {
    validate_decision_id(decision_id)?;
    let stored = {
        let db = project.db.lock().unwrap();
        read_stored(&db, decision_id)?
    };
    let Some(stored) = stored else {
        return Ok(None);
    };
    let job_status = stored
        .job_id
        .as_deref()
        .and_then(|job_id| jobs::get(project, job_id).ok())
        .map(|job| job.status);
    Ok(Some(stored.decode(job_status)?))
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
    // Re-check membership at link time: a damaged or externally edited record
    // must not acquire a job for a choice this decision never offered.
    if !current.summary.candidates.contains(&selected) {
        return Err(FeedbackError::Conflict(
            "the recorded choice is not one of this decision's candidates".into(),
        ));
    }
    let job: JobInfo = jobs::get(project, job_id)
        .map_err(|_| FeedbackError::Invalid("job not found with that id".into()))?;
    let job_provider = jobs::stored_job_provider_id(project, job_id);
    let job_model = jobs::resource_admission(project, job_id)
        .ok()
        .flatten()
        .and_then(|record| record.model_id);
    if let Some(reason) = attribution_blocker(
        &job.job_type,
        &current.task_category,
        &selected,
        job_provider.as_deref(),
        job_model.as_deref(),
    ) {
        return Err(FeedbackError::Conflict(reason));
    }
    let linked = {
        let db = project.db.lock().unwrap();
        // `job_id IS NULL` is the same guard `select` uses: a link that lands
        // between the read above and this write can never be silently replaced
        // by a second job.
        db.execute(
            "UPDATE routing_decisions SET job_id=?2, updated_at_ms=?3
             WHERE decision_id=?1 AND job_id IS NULL",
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
        return Err(FeedbackError::Conflict(
            "decision changed while linking; reload it and inspect the current job".into(),
        ));
    }
    read(project, decision_id)?.ok_or_else(|| FeedbackError::NotFound("routing decision".into()))
}

/// The one shared rule for whether an existing job may be attributed to a
/// decision. Used by the linker and by the read-only candidate inspector, so a
/// job can never be described as linkable and then refused.
fn attribution_blocker(
    job_type: &str,
    task_category: &str,
    selected: &Identity,
    provider_id: Option<&str>,
    model_id: Option<&str>,
) -> Option<String> {
    if !job_type_supports_category(job_type, task_category) {
        return Some(format!(
            "job is {job_type}, but the decision is for {task_category}"
        ));
    }
    match provider_id {
        Some(provider) if provider == selected.provider_id => {}
        Some(provider) => {
            return Some(format!(
                "job ran on {provider}, not the selected provider {}",
                selected.provider_id
            ));
        }
        None => {
            return Some(
                "job does not name a provider, so it cannot be attributed to this decision"
                    .to_string(),
            );
        }
    }
    if let (Some(selected_model), Some(job_model)) = (selected.model_id.as_deref(), model_id)
        && selected_model != job_model
    {
        return Some(format!(
            "job ran model {job_model}, not the selected model {selected_model}"
        ));
    }
    None
}

/// A real job that could legitimately be linked to this decision: it is not
/// already linked to any decision, it names the chosen provider, it is a routed
/// task type for the decision's category, and it does not contradict a recorded
/// model. Existing jobs only — nothing is created or probed to build this list.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkableJob {
    pub job_id: String,
    pub job_type: String,
    pub status: String,
    pub created_at_ms: i64,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub attempt_count: u32,
    /// The job has already reached a terminal status.
    pub terminal: bool,
}

pub const MAX_LINKABLE_JOBS: usize = 12;
/// Rows read before the task and model filters are applied. Bounded, so a large
/// job history never has to be loaded to answer this.
const LINKABLE_JOB_SCAN: i64 = 80;

/// The jobs that may honestly be attributed to this decision, newest first.
/// Empty when the decision has no choice, is dismissed, or is already linked.
pub fn linkable_jobs(
    project: &ProjectState,
    decision_id: &str,
) -> Result<Vec<LinkableJob>, FeedbackError> {
    let current = read(project, decision_id)?
        .ok_or_else(|| FeedbackError::NotFound("routing decision".into()))?;
    if current.job_id.is_some()
        || !matches!(
            current.selection,
            Selection::Recommended | Selection::Alternative
        )
    {
        return Ok(Vec::new());
    }
    let Some(selected) = current.selected.as_ref() else {
        return Ok(Vec::new());
    };
    let db = project.db.lock().unwrap();
    let mut statement = db.prepare(
        "SELECT j.job_id, j.job_type, j.status, j.created_at_ms, j.attempt_count,
                json_extract(j.payload_json, '$.providerId'),
                json_extract(a.record_json, '$.modelId')
         FROM jobs j
         LEFT JOIN job_resource_admissions a ON a.job_id = j.job_id
         WHERE NOT EXISTS (
             SELECT 1 FROM routing_decisions d WHERE d.job_id = j.job_id
         )
           AND json_extract(j.payload_json, '$.providerId') = ?1
         ORDER BY j.created_at_ms DESC, j.job_id DESC
         LIMIT ?2",
    )?;
    let rows = statement.query_map(
        rusqlite::params![selected.provider_id, LINKABLE_JOB_SCAN],
        |row| {
            Ok(LinkableJob {
                job_id: row.get(0)?,
                job_type: row.get(1)?,
                status: row.get(2)?,
                created_at_ms: row.get(3)?,
                attempt_count: row.get(4)?,
                provider_id: row.get(5)?,
                model_id: row.get(6)?,
                terminal: false,
            })
        },
    )?;
    let mut candidates = Vec::new();
    for row in rows {
        let mut job = row?;
        if !job_type_supports_category(&job.job_type, &current.task_category) {
            continue;
        }
        if let (Some(selected_model), Some(job_model)) =
            (selected.model_id.as_deref(), job.model_id.as_deref())
            && selected_model != job_model
        {
            continue;
        }
        job.terminal = matches!(
            JobOutcome::from_status(&job.status),
            JobOutcome::Succeeded | JobOutcome::Failed | JobOutcome::Cancelled
        );
        candidates.push(job);
        if candidates.len() >= MAX_LINKABLE_JOBS {
            break;
        }
    }
    Ok(candidates)
}

/// One existing job considered for attribution to a decision, with the real
/// reason it is or is not linkable. Read-only: nothing is attached here.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionJobCandidate {
    pub job_id: String,
    pub job_type: String,
    pub status: String,
    pub created_at_ms: i64,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub terminal: bool,
    pub linkable: bool,
    /// Exactly why this job cannot be attributed; `None` only when linkable.
    pub reason: Option<String>,
}

/// The bounded, read-only job-candidate view for one decision. It never links a
/// job; a link still requires the explicit [`link_job`] action.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionJobReport {
    pub decision_id: String,
    pub selected: Identity,
    pub task_category: String,
    pub scanned: i64,
    pub truncated: bool,
    pub candidates: Vec<AttributionJobCandidate>,
    pub notes: Vec<String>,
}

pub const MAX_ATTRIBUTION_CANDIDATES: usize = 12;

/// Every existing unlinked job that was considered, linkable ones first, newest
/// first within each group. `scanned` is the real number evaluated, so the UI can
/// say truthfully whether the list is complete.
pub fn attribution_candidates(
    project: &ProjectState,
    decision_id: &str,
) -> Result<AttributionJobReport, FeedbackError> {
    let current = read(project, decision_id)?
        .ok_or_else(|| FeedbackError::NotFound("routing decision".into()))?;
    if let Some(job_id) = &current.job_id {
        return Err(FeedbackError::Conflict(format!(
            "decision is already linked to job {job_id}"
        )));
    }
    if !matches!(
        current.selection,
        Selection::Recommended | Selection::Alternative
    ) {
        return Err(FeedbackError::Conflict(
            "record which candidate was chosen before inspecting candidate jobs".into(),
        ));
    }
    let Some(selected) = current
        .selected
        .clone()
        .filter(|identity| current.summary.candidates.contains(identity))
    else {
        return Err(FeedbackError::Conflict(
            "the recorded choice is not one of this decision's candidates".into(),
        ));
    };
    let scanned: Vec<AttributionJobCandidate> = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(
            "SELECT j.job_id, j.job_type, j.status, j.created_at_ms,
                    json_extract(j.payload_json, '$.providerId'),
                    json_extract(a.record_json, '$.modelId')
             FROM jobs j
             LEFT JOIN job_resource_admissions a ON a.job_id = j.job_id
             WHERE NOT EXISTS (
                 SELECT 1 FROM routing_decisions d WHERE d.job_id = j.job_id
             )
             ORDER BY j.created_at_ms DESC, j.job_id DESC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(rusqlite::params![LINKABLE_JOB_SCAN], |row| {
            Ok(AttributionJobCandidate {
                job_id: row.get(0)?,
                job_type: row.get(1)?,
                status: row.get(2)?,
                created_at_ms: row.get(3)?,
                provider_id: row.get(4)?,
                model_id: row.get(5)?,
                terminal: false,
                linkable: false,
                reason: None,
            })
        })?;
        let mut jobs = Vec::new();
        for row in rows {
            let mut job = row?;
            job.reason = attribution_blocker(
                &job.job_type,
                &current.task_category,
                &selected,
                job.provider_id.as_deref(),
                job.model_id.as_deref(),
            );
            job.linkable = job.reason.is_none();
            job.terminal = matches!(
                JobOutcome::from_status(&job.status),
                JobOutcome::Succeeded | JobOutcome::Failed | JobOutcome::Cancelled
            );
            jobs.push(job);
        }
        jobs
    };
    let total = scanned.len();
    let (mut linkable, blocked): (Vec<_>, Vec<_>) =
        scanned.into_iter().partition(|job| job.linkable);
    linkable.extend(blocked);
    let truncated = linkable.len() > MAX_ATTRIBUTION_CANDIDATES;
    linkable.truncate(MAX_ATTRIBUTION_CANDIDATES);
    Ok(AttributionJobReport {
        decision_id: decision_id.to_string(),
        selected,
        task_category: current.task_category,
        scanned: total as i64,
        truncated,
        candidates: linkable,
        notes: vec![
            "Only existing, unlinked jobs are considered; nothing is created or probed.".into(),
            "Linking remains an explicit action. A candidate is never attached automatically, even when it is the only plausible job.".into(),
            "A job whose provider or model contradicts the recorded choice is shown with the reason instead of being hidden.".into(),
        ],
    })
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
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ratio {
    pub numerator: i64,
    pub denominator: i64,
    pub percent: Option<u32>,
    pub level: EvidenceLevel,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceLevel {
    #[default]
    Insufficient,
    Preliminary,
    Usable,
}

pub(crate) fn ratio(numerator: i64, denominator: i64) -> Ratio {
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

/// How much of the eligible evidence a coverage metric actually covers.
/// `Unavailable` is not 0 %: nothing eligible was recorded, so no ratio exists.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageStatus {
    #[default]
    Unavailable,
    InsufficientData,
    Complete,
    Low,
    Partial,
}

/// The status is derived from the same counts the ratio is derived from, so a
/// label can never disagree with the numbers. A tiny sample is labelled as such
/// even when it is complete: 2 of 2 is not proof of anything.
pub fn coverage_status(verified: i64, eligible: i64) -> CoverageStatus {
    if eligible <= 0 {
        CoverageStatus::Unavailable
    } else if eligible < MIN_SAMPLE {
        CoverageStatus::InsufficientData
    } else if verified == eligible {
        CoverageStatus::Complete
    } else if verified * 2 < eligible {
        CoverageStatus::Low
    } else {
        CoverageStatus::Partial
    }
}

/// Identity coverage for one dimension (provider or model). Every decision that
/// makes an identity claim lands in exactly one of `verified`, `unknown`,
/// `unverifiable` or `invalid`; `not_recorded` covers decisions that made no
/// claim at all, so it is reported but excluded from the ratio.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityCoverage {
    pub verified: i64,
    /// Present but genuinely unidentifiable (the registry named no model).
    pub unknown: i64,
    /// Recorded, but the decision kept no candidate snapshot to check it against.
    pub unverifiable: i64,
    /// Recorded but contradicting the decision's own candidate snapshot.
    pub invalid: i64,
    pub not_recorded: i64,
    pub ratio: Ratio,
    pub status: CoverageStatus,
}

impl IdentityCoverage {
    pub fn eligible(&self) -> i64 {
        self.verified + self.unknown + self.unverifiable + self.invalid
    }

    fn finish(&mut self) {
        self.ratio = ratio(self.verified, self.eligible());
        self.status = coverage_status(self.verified, self.eligible());
    }
}

/// Whether a chosen decision actually became an attributable job.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrelationCoverage {
    pub linked_verified: i64,
    /// Chosen, but no job was ever attributed. History, never a failure.
    pub unlinked: i64,
    pub deleted_job: i64,
    /// The linked job is not a routed task for this category, or its payload
    /// names no provider to attribute it to.
    pub unverifiable: i64,
    /// No candidate was chosen, so no job could legitimately be linked.
    pub not_applicable: i64,
    pub ratio: Ratio,
    pub status: CoverageStatus,
}

impl CorrelationCoverage {
    pub fn eligible(&self) -> i64 {
        self.linked_verified + self.unlinked + self.deleted_job + self.unverifiable
    }

    fn finish(&mut self) {
        self.ratio = ratio(self.linked_verified, self.eligible());
        self.status = coverage_status(self.linked_verified, self.eligible());
    }
}

/// Whether a linked job's own lifecycle result is known.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeCoverage {
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
    /// The job exists but its stored status is not recognised.
    pub unknown: i64,
    /// Queued or running: no outcome exists yet, so it is not an evidence gap.
    pub non_terminal: i64,
    /// Linked, but the job row was deleted. Never a success and never a failure.
    pub deleted_job: i64,
    pub ratio: Ratio,
    pub status: CoverageStatus,
}

impl OutcomeCoverage {
    fn known(&self) -> i64 {
        self.succeeded + self.failed + self.cancelled
    }

    fn eligible(&self) -> i64 {
        self.known() + self.unknown
    }

    fn finish(&mut self) {
        self.ratio = ratio(self.known(), self.eligible());
        self.status = coverage_status(self.known(), self.eligible());
    }
}

/// Whether a finished job has a usable measured duration.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DurationCoverage {
    pub valid: i64,
    pub missing: i64,
    /// Both timestamps exist but the result is unusable (ended before it began).
    pub invalid: i64,
    /// Not finished yet: nothing to measure, so excluded from the ratio.
    pub pending: i64,
    /// Linked job row deleted.
    pub deleted_job: i64,
    pub ratio: Ratio,
    pub status: CoverageStatus,
}

impl DurationCoverage {
    pub fn eligible(&self) -> i64 {
        self.valid + self.missing + self.invalid
    }

    fn finish(&mut self) {
        self.ratio = ratio(self.valid, self.eligible());
        self.status = coverage_status(self.valid, self.eligible());
    }
}

/// Whether a successful output was actually reviewed.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputCoverage {
    pub reviewed: i64,
    pub accepted: i64,
    pub rejected: i64,
    pub declared_unknown: i64,
    pub unreviewed: i64,
    /// A judgement that cannot be attached to a successful output.
    pub invalid: i64,
    /// No reviewable output exists (no job, deleted job, unfinished or failed).
    pub no_reviewable_output: i64,
    pub ratio: Ratio,
    pub status: CoverageStatus,
}

impl OutputCoverage {
    pub fn eligible(&self) -> i64 {
        self.reviewed + self.declared_unknown + self.unreviewed
    }

    fn finish(&mut self) {
        self.ratio = ratio(self.reviewed, self.eligible());
        self.status = coverage_status(self.reviewed, self.eligible());
    }
}

/// One model inside a provider stratum. `model_id: None` is the honest unknown
/// bucket; an unknown model is never placed under a known one.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCoverage {
    pub model_id: Option<String>,
    pub decisions: i64,
    pub linked_jobs: i64,
    pub succeeded_jobs: i64,
    /// Model identity could not be confirmed against the decision's snapshot.
    pub unverified: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCoverage {
    pub provider_id: String,
    pub decisions: i64,
    pub verified_model_identities: i64,
    pub unknown_model_identities: i64,
    pub unverified_model_identities: i64,
    pub models: Vec<ModelCoverage>,
}

/// One task category's identity strata. Tasks are never pooled.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCoverage {
    pub task_category: String,
    pub decisions: i64,
    pub provider_verified: i64,
    pub provider_not_recorded: i64,
    pub provider_unverified: i64,
    pub provider_ratio: Ratio,
    pub provider_status: CoverageStatus,
    pub providers: Vec<ProviderCoverage>,
}

/// The whole read-only coverage view of the recorded routing evidence.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCoverage {
    pub decisions: i64,
    pub provider: IdentityCoverage,
    pub model: IdentityCoverage,
    pub correlation: CorrelationCoverage,
    pub outcomes: OutcomeCoverage,
    pub duration: DurationCoverage,
    pub outputs: OutputCoverage,
    /// Jobs with no routing decision at all: history, excluded from every
    /// decision-scoped ratio by definition.
    pub jobs_without_decision: i64,
    pub by_task: Vec<TaskCoverage>,
    pub notes: Vec<String>,
}

/// How a recorded output judgement relates to the job it claims to describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputClass {
    Unreviewed,
    Accepted,
    Rejected,
    Unknown,
    Unattributable,
}

/// One classifier for output evidence, shared by the metrics and by coverage so
/// the two can never disagree about what counts.
pub fn classify_output(evaluation: OutputEvaluation, job: Option<&JobInfo>) -> OutputClass {
    match evaluation {
        OutputEvaluation::Unreviewed => OutputClass::Unreviewed,
        OutputEvaluation::Unknown => match job {
            Some(_) => OutputClass::Unknown,
            None => OutputClass::Unattributable,
        },
        OutputEvaluation::Accepted | OutputEvaluation::Rejected => {
            let succeeded = job
                .is_some_and(|job| JobOutcome::from_status(&job.status) == JobOutcome::Succeeded);
            if !succeeded {
                return OutputClass::Unattributable;
            }
            if evaluation == OutputEvaluation::Accepted {
                OutputClass::Accepted
            } else {
                OutputClass::Rejected
            }
        }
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

/// The largest candidate snapshot a learning consumer may rank. Shared with the
/// learned-weight proposal gate so both use exactly one bound.
pub const MAX_EVIDENCE_CANDIDATES: usize = 8;

/// One honest, reconciled view of whether the recorded decisions can support
/// learning at all. Every decision lands in exactly one completeness bucket, and
/// the two attribution counts are separate totals rather than a second partition.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceHealth {
    pub decisions: i64,
    /// Carries a rankable candidate snapshot, a choice from it, a verified
    /// linked job and a decided terminal outcome. A cancelled job is complete
    /// evidence of cancellation but is not learning-eligible.
    pub complete: i64,
    /// `decisions - complete`. Reported so the UI never has to derive it.
    pub incomplete: i64,
    /// Fewer than two stored score components: the ranking cannot be recomputed.
    pub missing_scores: i64,
    /// No candidate was chosen (or the recommendation was dismissed).
    pub no_choice: i64,
    /// A choice was recorded, but it is not one of this decision's candidates.
    pub unattributable: i64,
    /// Chosen, but no job was ever attributed.
    pub not_linked: i64,
    /// Linked, but the job row no longer exists.
    pub job_deleted: i64,
    /// The linked job is queued or running: no outcome exists yet.
    pub unfinished: i64,
    /// The linked job's stored status is not recognised.
    pub outcome_unknown: i64,
    /// The linked job does not verify the chosen provider.
    pub unverifiable_identity: i64,
    /// Decisions with a verified execution and a decided outcome, whatever their
    /// candidate snapshot allows.
    pub outcome_attributable: i64,
    /// Decisions a learned-weight or calibration consumer can actually use.
    pub learning_eligible: i64,
    pub latest_decided_at_ms: Option<i64>,
    pub notes: Vec<String>,
}

impl EvidenceHealth {
    /// Every decision is in exactly one completeness bucket.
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

/// The single completeness classification a decision can occupy. The buckets
/// are mutually exclusive: a record is reported under the first fact it is
/// missing, in the same order the health report counts them. Phase 2A.27 exposes
/// this classification per record instead of deriving it again anywhere else.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceBucket {
    Complete,
    MissingScores,
    NoChoice,
    Unattributable,
    NotLinked,
    JobDeleted,
    Unfinished,
    OutcomeUnknown,
    UnverifiableIdentity,
}

impl EvidenceBucket {
    pub fn as_str(self) -> &'static str {
        match self {
            EvidenceBucket::Complete => "complete",
            EvidenceBucket::MissingScores => "missing_scores",
            EvidenceBucket::NoChoice => "no_choice",
            EvidenceBucket::Unattributable => "unattributable",
            EvidenceBucket::NotLinked => "not_linked",
            EvidenceBucket::JobDeleted => "job_deleted",
            EvidenceBucket::Unfinished => "unfinished",
            EvidenceBucket::OutcomeUnknown => "outcome_unknown",
            EvidenceBucket::UnverifiableIdentity => "unverifiable_identity",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "complete" => Some(EvidenceBucket::Complete),
            "missing_scores" => Some(EvidenceBucket::MissingScores),
            "no_choice" => Some(EvidenceBucket::NoChoice),
            "unattributable" => Some(EvidenceBucket::Unattributable),
            "not_linked" => Some(EvidenceBucket::NotLinked),
            "job_deleted" => Some(EvidenceBucket::JobDeleted),
            "unfinished" => Some(EvidenceBucket::Unfinished),
            "outcome_unknown" => Some(EvidenceBucket::OutcomeUnknown),
            "unverifiable_identity" => Some(EvidenceBucket::UnverifiableIdentity),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EvidenceBucket::Complete => "Complete",
            EvidenceBucket::MissingScores => "Missing candidate scores",
            EvidenceBucket::NoChoice => "No choice recorded",
            EvidenceBucket::Unattributable => "Choice not among the candidates",
            EvidenceBucket::NotLinked => "No linked job",
            EvidenceBucket::JobDeleted => "Linked job deleted",
            EvidenceBucket::Unfinished => "Job still unfinished",
            EvidenceBucket::OutcomeUnknown => "Outcome not recognised",
            EvidenceBucket::UnverifiableIdentity => "Provider identity unverified",
        }
    }
}

/// The authoritative classification of one stored decision, computed from the
/// same stored facts the health report uses.
#[derive(Clone, Copy, Debug)]
pub struct RecordClassification {
    pub bucket: EvidenceBucket,
    pub complete: bool,
    pub learning_eligible: bool,
    pub outcome_attributable: bool,
    /// The recorded selected identity is one this decision actually offered.
    pub choice_valid: bool,
}

/// Classify one decision exactly once. A legacy or damaged record is reported in
/// its first missing bucket and is never upgraded.
pub fn classify_decision(
    decision: &DecisionRecord,
    jobs: &std::collections::HashMap<String, JobInfo>,
    job_providers: &std::collections::HashMap<String, String>,
) -> RecordClassification {
    let selected = decision
        .selected
        .as_ref()
        .filter(|identity| decision.summary.candidates.contains(identity));
    let chosen = matches!(
        decision.selection,
        Selection::Recommended | Selection::Alternative
    );
    let job = decision.job_id.as_deref().and_then(|id| jobs.get(id));
    let provider_verified = job.is_some_and(|job| {
        job_providers
            .get(&job.job_id)
            .is_some_and(|provider| selected.is_some_and(|s| &s.provider_id == provider))
    });
    let terminal = job
        .map(|job| JobOutcome::from_status(&job.status))
        .is_some_and(|outcome| {
            matches!(
                outcome,
                JobOutcome::Succeeded | JobOutcome::Failed | JobOutcome::Cancelled
            )
        });
    let learning_eligible = learning_ready(decision, jobs, job_providers);

    let bucket = if decision.summary.scored.len() < 2 {
        EvidenceBucket::MissingScores
    } else if !chosen || decision.selection == Selection::Dismissed {
        EvidenceBucket::NoChoice
    } else if selected.is_none() {
        EvidenceBucket::Unattributable
    } else if decision.job_id.is_none() {
        EvidenceBucket::NotLinked
    } else if job.is_none() {
        EvidenceBucket::JobDeleted
    } else {
        match job.map(|job| JobOutcome::from_status(&job.status)) {
            Some(JobOutcome::Queued | JobOutcome::Running) => EvidenceBucket::Unfinished,
            Some(JobOutcome::Unknown) => EvidenceBucket::OutcomeUnknown,
            _ if !provider_verified => EvidenceBucket::UnverifiableIdentity,
            _ => EvidenceBucket::Complete,
        }
    };
    RecordClassification {
        bucket,
        complete: bucket == EvidenceBucket::Complete,
        learning_eligible,
        outcome_attributable: chosen && provider_verified && terminal,
        choice_valid: selected.is_some(),
    }
}

/// The shared bar for one decision to be usable as a learning observation: a
/// rankable candidate snapshot, a choice from it, a verified linked job, and a
/// decided succeeded/failed outcome. Only the candidate that ran is attributed.
pub fn learning_ready(
    decision: &DecisionRecord,
    jobs: &std::collections::HashMap<String, JobInfo>,
    job_providers: &std::collections::HashMap<String, String>,
) -> bool {
    let scored = &decision.summary.scored;
    if scored.len() < 2 || scored.len() > MAX_EVIDENCE_CANDIDATES {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    if scored
        .iter()
        .any(|candidate| !seen.insert((candidate.provider_id.clone(), candidate.model_id.clone())))
    {
        return false;
    }
    if !matches!(
        decision.selection,
        Selection::Recommended | Selection::Alternative
    ) {
        return false;
    }
    let Some(selected) = decision.selected.as_ref() else {
        return false;
    };
    if !decision.summary.candidates.contains(selected) {
        return false;
    }
    if !scored.iter().any(|candidate| {
        candidate.provider_id == selected.provider_id && candidate.model_id == selected.model_id
    }) {
        return false;
    }
    let Some(job_id) = decision.job_id.as_deref() else {
        return false;
    };
    let Some(job) = jobs.get(job_id) else {
        return false;
    };
    if !matches!(
        JobOutcome::from_status(&job.status),
        JobOutcome::Succeeded | JobOutcome::Failed
    ) {
        return false;
    }
    job_providers
        .get(job_id)
        .is_some_and(|provider| provider == &selected.provider_id)
}

/// Classify the recorded decisions. Pure and deterministic: the same records and
/// jobs always produce the same counts, and a legacy record is never upgraded.
pub fn evidence_health(
    decisions: &[DecisionRecord],
    jobs: &std::collections::HashMap<String, JobInfo>,
    job_providers: &std::collections::HashMap<String, String>,
) -> EvidenceHealth {
    let mut health = EvidenceHealth {
        decisions: decisions.len() as i64,
        latest_decided_at_ms: decisions.iter().map(|record| record.decided_at_ms).max(),
        ..EvidenceHealth::default()
    };
    for decision in decisions {
        let classification = classify_decision(decision, jobs, job_providers);
        if classification.outcome_attributable {
            health.outcome_attributable += 1;
        }
        if classification.learning_eligible {
            health.learning_eligible += 1;
        }
        match classification.bucket {
            EvidenceBucket::Complete => health.complete += 1,
            EvidenceBucket::MissingScores => health.missing_scores += 1,
            EvidenceBucket::NoChoice => health.no_choice += 1,
            EvidenceBucket::Unattributable => health.unattributable += 1,
            EvidenceBucket::NotLinked => health.not_linked += 1,
            EvidenceBucket::JobDeleted => health.job_deleted += 1,
            EvidenceBucket::Unfinished => health.unfinished += 1,
            EvidenceBucket::OutcomeUnknown => health.outcome_unknown += 1,
            EvidenceBucket::UnverifiableIdentity => health.unverifiable_identity += 1,
        }
    }
    health.incomplete = health.decisions - health.complete;
    debug_assert!(
        health.reconciles(),
        "evidence health buckets must reconcile with the decision count"
    );
    health.notes = vec![
        "A decision is complete only when it carries at least two stored score components, a choice from that candidate list, a linked job whose provider verifies the choice, and a decided terminal outcome. A cancelled outcome is complete evidence but is excluded from learning eligibility.".into(),
        "A selected or ranked candidate is never counted as having executed. An unexecuted candidate is never counted as a failure.".into(),
        "Incomplete records are counted by reason and excluded from the metrics that need the missing fact; none is reconstructed or upgraded.".into(),
    ];
    health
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
    /// Phase 2A.15 — how much of the evidence behind these numbers is actually
    /// verified. Descriptive only: nothing reads it back into ranking.
    pub coverage: EvidenceCoverage,
    /// Phase 2A.25 — one reconciled answer to "can this evidence support
    /// learning?", with every exclusion counted. Descriptive only.
    pub health: EvidenceHealth,
    /// Phase 2A.16 — measured latency from stored job timestamps. Descriptive
    /// only: no ranking or admission path reads it.
    pub latency: crate::latency_evidence::LatencyReport,
    /// Phase 2A.17 — retry and attempt evidence. Descriptive only: no retry
    /// policy, ranking or admission path reads it.
    pub retries: crate::retry_evidence::RetryReport,
    /// Phase 2A.18 — cost evidence. Descriptive only: no routing, pricing or
    /// execution path reads it, and nothing here can change what a job costs.
    pub cost: crate::cost_evidence::CostReport,
    /// Phase 2A.19 — confidence calibration evidence. Descriptive only: it
    /// measures whether the stored ordinal labels predicted outcomes and can
    /// never change a confidence, a route or a job.
    pub calibration: crate::calibration_evidence::CalibrationReport,
    /// Phase 2A.20 — offline replay of the recorded decisions. Read-only and
    /// deterministic: it re-evaluates each stored conclusion against the
    /// evidence stored with it, writes nothing, and no routing, ranking,
    /// admission, retry or execution path reads it.
    pub replay: crate::offline_replay::ReplayReport,
    /// Phase 2A.21 — shadow ranking. Descriptive only: it re-orders the
    /// candidates a decision already recorded using alternative strategies and
    /// compares the orders. It changes no ranking, selects nothing, and no
    /// production routing or execution path reads it.
    pub shadow_ranking: crate::shadow_ranking::ShadowReport,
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

/// Jobs that carry no routing decision at all. Counted with one aggregate so a
/// large history never has to be loaded to answer the question.
fn jobs_without_decisions(project: &ProjectState) -> Result<i64, FeedbackError> {
    let db = project.db.lock().unwrap();
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM jobs WHERE NOT EXISTS (
             SELECT 1 FROM routing_decisions WHERE routing_decisions.job_id = jobs.job_id
         )",
        [],
        |row| row.get(0),
    )?;
    Ok(count)
}

/// Compute the coverage view from records that were already loaded. Pure and
/// deterministic: the same evidence always produces the same coverage, and no
/// extra query is issued while counting.
pub fn coverage(
    decisions: &[DecisionRecord],
    jobs: &std::collections::HashMap<String, JobInfo>,
    job_providers: &std::collections::HashMap<String, String>,
    jobs_without_decision: i64,
) -> EvidenceCoverage {
    #[derive(Default)]
    struct ModelAgg {
        decisions: i64,
        linked: i64,
        succeeded: i64,
        unverified: i64,
    }
    #[derive(Default)]
    struct ProviderAgg {
        decisions: i64,
        verified_models: i64,
        unknown_models: i64,
        unverified_models: i64,
        models: std::collections::BTreeMap<Option<String>, ModelAgg>,
    }
    #[derive(Default)]
    struct TaskAgg {
        decisions: i64,
        verified: i64,
        not_recorded: i64,
        unverified: i64,
        providers: std::collections::BTreeMap<String, ProviderAgg>,
    }

    let mut provider = IdentityCoverage::default();
    let mut model = IdentityCoverage::default();
    let mut correlation = CorrelationCoverage::default();
    let mut outcomes = OutcomeCoverage::default();
    let mut durations = DurationCoverage::default();
    let mut outputs = OutputCoverage::default();
    let mut by_task: std::collections::BTreeMap<String, TaskAgg> =
        std::collections::BTreeMap::new();

    for record in decisions {
        let job = record.job_id.as_deref().and_then(|job_id| jobs.get(job_id));
        let outcome = job
            .map(|job| JobOutcome::from_status(&job.status))
            .unwrap_or(JobOutcome::Unknown);
        let task = by_task.entry(record.task_category.clone()).or_default();
        task.decisions += 1;

        // Identity: provider first, because a model only means something once
        // the provider it belongs to has been confirmed.
        match record.selected.as_ref() {
            None => {
                provider.not_recorded += 1;
                model.not_recorded += 1;
                task.not_recorded += 1;
            }
            Some(identity) => {
                let candidates = &record.summary.candidates;
                if candidates.is_empty() {
                    // Recorded without a candidate snapshot: nothing to check the
                    // claim against, so it is unverifiable rather than wrong.
                    provider.unverifiable += 1;
                    model.unverifiable += 1;
                    task.unverified += 1;
                } else if !candidates
                    .iter()
                    .any(|candidate| candidate.provider_id == identity.provider_id)
                {
                    provider.invalid += 1;
                    model.unverifiable += 1;
                    task.unverified += 1;
                } else {
                    provider.verified += 1;
                    task.verified += 1;
                    let entry = task
                        .providers
                        .entry(identity.provider_id.clone())
                        .or_default();
                    entry.decisions += 1;
                    let model_agg = entry.models.entry(identity.model_id.clone()).or_default();
                    model_agg.decisions += 1;
                    if job.is_some() {
                        model_agg.linked += 1;
                    }
                    if outcome == JobOutcome::Succeeded {
                        model_agg.succeeded += 1;
                    }
                    match identity.model_id.as_deref() {
                        None => {
                            model.unknown += 1;
                            entry.unknown_models += 1;
                        }
                        Some(model_id) => {
                            let confirmed = candidates.iter().any(|candidate| {
                                candidate.provider_id == identity.provider_id
                                    && candidate.model_id.as_deref() == Some(model_id)
                            });
                            if confirmed {
                                model.verified += 1;
                                entry.verified_models += 1;
                            } else {
                                model.invalid += 1;
                                entry.unverified_models += 1;
                                model_agg.unverified += 1;
                            }
                        }
                    }
                }
            }
        }

        // Correlation: only a chosen candidate could legitimately be linked.
        match record.selection {
            Selection::Recommended | Selection::Alternative => match record.job_id.as_deref() {
                None => correlation.unlinked += 1,
                Some(job_id) => match jobs.get(job_id) {
                    None => correlation.deleted_job += 1,
                    Some(linked) => {
                        let type_matches =
                            job_type_supports_category(&linked.job_type, &record.task_category);
                        let provider_matches = match (
                            record
                                .selected
                                .as_ref()
                                .map(|identity| &identity.provider_id),
                            job_providers.get(job_id),
                        ) {
                            (Some(selected), Some(ran)) => selected == ran,
                            _ => false,
                        };
                        if type_matches && provider_matches {
                            correlation.linked_verified += 1;
                        } else {
                            correlation.unverifiable += 1;
                        }
                    }
                },
            },
            Selection::None | Selection::Dismissed => correlation.not_applicable += 1,
        }

        // Outcome, duration and output evidence all need the job row.
        let Some(linked) = job else {
            if record.job_id.is_some() {
                outcomes.deleted_job += 1;
                durations.deleted_job += 1;
            }
            match classify_output(record.output_evaluation, None) {
                OutputClass::Unattributable => outputs.invalid += 1,
                _ => outputs.no_reviewable_output += 1,
            }
            continue;
        };

        match outcome {
            JobOutcome::Succeeded => outcomes.succeeded += 1,
            JobOutcome::Failed => outcomes.failed += 1,
            JobOutcome::Cancelled => outcomes.cancelled += 1,
            JobOutcome::Queued | JobOutcome::Running => outcomes.non_terminal += 1,
            JobOutcome::Unknown => outcomes.unknown += 1,
        }

        if outcome.terminal() {
            if duration(linked).is_some() {
                durations.valid += 1;
            } else if linked.started_at_ms.is_some() && linked.completed_at_ms.is_some() {
                durations.invalid += 1;
            } else {
                durations.missing += 1;
            }
        } else {
            durations.pending += 1;
        }

        match classify_output(record.output_evaluation, Some(linked)) {
            OutputClass::Unreviewed => {
                if outcome == JobOutcome::Succeeded {
                    outputs.unreviewed += 1;
                } else {
                    outputs.no_reviewable_output += 1;
                }
            }
            OutputClass::Unknown => outputs.declared_unknown += 1,
            OutputClass::Accepted => {
                outputs.accepted += 1;
                outputs.reviewed += 1;
            }
            OutputClass::Rejected => {
                outputs.rejected += 1;
                outputs.reviewed += 1;
            }
            OutputClass::Unattributable => outputs.invalid += 1,
        }
    }

    provider.finish();
    model.finish();
    correlation.finish();
    outcomes.finish();
    durations.finish();
    outputs.finish();

    let by_task: Vec<TaskCoverage> = by_task
        .into_iter()
        .map(|(task_category, agg)| {
            let eligible = agg.verified + agg.unverified;
            TaskCoverage {
                task_category,
                decisions: agg.decisions,
                provider_verified: agg.verified,
                provider_not_recorded: agg.not_recorded,
                provider_unverified: agg.unverified,
                provider_ratio: ratio(agg.verified, eligible),
                provider_status: coverage_status(agg.verified, eligible),
                providers: agg
                    .providers
                    .into_iter()
                    .map(|(provider_id, provider_agg)| ProviderCoverage {
                        provider_id,
                        decisions: provider_agg.decisions,
                        verified_model_identities: provider_agg.verified_models,
                        unknown_model_identities: provider_agg.unknown_models,
                        unverified_model_identities: provider_agg.unverified_models,
                        models: provider_agg
                            .models
                            .into_iter()
                            .map(|(model_id, model_agg)| ModelCoverage {
                                model_id,
                                decisions: model_agg.decisions,
                                linked_jobs: model_agg.linked,
                                succeeded_jobs: model_agg.succeeded,
                                unverified: model_agg.unverified,
                            })
                            .collect(),
                    })
                    .collect(),
            }
        })
        .collect();

    let mut notes = vec![
        "Coverage counts only evidence that exists: a decision with no chosen candidate is excluded from the identity and correlation ratios instead of being counted as a gap."
            .to_string(),
        "An unknown model identity keeps its own bucket and is never counted as a known model."
            .to_string(),
        "A deleted job is counted apart; it is never treated as a successful or a failed outcome."
            .to_string(),
        "Only a job that completed successfully can carry an output review.".to_string(),
        format!(
            "Fewer than {MIN_SAMPLE} eligible records is reported as insufficient data, never as a coverage rate."
        ),
    ];
    if jobs_without_decision > 0 {
        notes.push(format!(
            "{jobs_without_decision} job(s) have no routing decision and are excluded from every decision-scoped ratio."
        ));
    }
    if decisions.is_empty() {
        notes.push("No routing decisions have been recorded yet.".into());
    }

    EvidenceCoverage {
        decisions: decisions.len() as i64,
        provider,
        model,
        correlation,
        outcomes,
        duration: durations,
        outputs,
        jobs_without_decision,
        by_task,
        notes,
    }
}

/// Phase 2A.26 — the small, honest evidence summary the readiness view needs.
/// It reads the same stored decisions and job rows as [`report`] and computes
/// health with the same classifier, but it runs none of the analysis reports.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSnapshot {
    pub health: EvidenceHealth,
    /// Recommended or alternative chosen; a dismissal is not execution intent.
    pub chosen: i64,
    pub linked_jobs: i64,
    /// Linked jobs whose stored status is succeeded or failed.
    pub decided_outcomes: i64,
}

pub fn evidence_snapshot(project: &ProjectState) -> Result<EvidenceSnapshot, FeedbackError> {
    let stored = {
        let db = project.db.lock().unwrap();
        load_stored(&db)?
    };
    let job_ids: Vec<String> = stored.iter().filter_map(|row| row.job_id.clone()).collect();
    let job_rows = jobs::get_many(project, &job_ids)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let job_providers = jobs::provider_ids(project, &job_ids)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let mut records: Vec<DecisionRecord> = Vec::with_capacity(stored.len());
    for row in stored {
        let job_status = row
            .job_id
            .as_deref()
            .and_then(|job_id| job_rows.get(job_id))
            .map(|job| job.status.clone());
        records.push(row.decode(job_status)?);
    }
    let mut snapshot = EvidenceSnapshot {
        health: evidence_health(&records, &job_rows, &job_providers),
        ..EvidenceSnapshot::default()
    };
    for record in &records {
        if matches!(
            record.selection,
            Selection::Recommended | Selection::Alternative
        ) {
            snapshot.chosen += 1;
        }
        let Some(job_id) = record.job_id.as_deref() else {
            continue;
        };
        snapshot.linked_jobs += 1;
        if job_rows.get(job_id).is_some_and(|job| {
            matches!(
                JobOutcome::from_status(&job.status),
                JobOutcome::Succeeded | JobOutcome::Failed
            )
        }) {
            snapshot.decided_outcomes += 1;
        }
    }
    Ok(snapshot)
}

/// Phase 2A.27 — the bounded source for record-level inspection. It uses the
/// same decision decoding and the same bulk job reads as the health report, so a
/// record's classification cannot disagree with the aggregate it came from.
pub const MAX_INSPECTION_SCAN: usize = 2_000;

pub struct EvidenceInspectionSource {
    pub records: Vec<DecisionRecord>,
    pub jobs: std::collections::HashMap<String, JobInfo>,
    pub job_providers: std::collections::HashMap<String, String>,
    pub scan_limit: i64,
    /// True when older records exist beyond [`MAX_INSPECTION_SCAN`]. The report
    /// then says explicitly that its counts cover only the newest scanned rows.
    pub scan_truncated: bool,
}

pub fn inspection_source(
    project: &ProjectState,
) -> Result<EvidenceInspectionSource, FeedbackError> {
    let stored = {
        let db = project.db.lock().unwrap();
        load_stored_limited(&db, MAX_INSPECTION_SCAN + 1)?
    };
    let scan_truncated = stored.len() > MAX_INSPECTION_SCAN;
    let stored: Vec<StoredDecision> = stored.into_iter().take(MAX_INSPECTION_SCAN).collect();
    let job_ids: Vec<String> = stored.iter().filter_map(|row| row.job_id.clone()).collect();
    let job_rows = jobs::get_many(project, &job_ids)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let job_providers = jobs::provider_ids(project, &job_ids)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let mut records: Vec<DecisionRecord> = Vec::with_capacity(stored.len());
    for row in stored {
        let job_status = row
            .job_id
            .as_deref()
            .and_then(|job_id| job_rows.get(job_id))
            .map(|job| job.status.clone());
        records.push(row.decode(job_status)?);
    }
    Ok(EvidenceInspectionSource {
        records,
        jobs: job_rows,
        job_providers,
        scan_limit: MAX_INSPECTION_SCAN as i64,
        scan_truncated,
    })
}

/// Read-only aggregate. Every ratio names its own scope; tiny samples are
/// labelled instead of being presented as a result.
pub fn report(project: &ProjectState, now_ms: i64) -> Result<QualityReport, FeedbackError> {
    let stored = {
        let db = project.db.lock().unwrap();
        load_stored(&db)?
    };
    // Two bounded queries attach everything the records point at, instead of one
    // round trip per record.
    let job_ids: Vec<String> = stored.iter().filter_map(|row| row.job_id.clone()).collect();
    let job_rows = jobs::get_many(project, &job_ids)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let job_providers = jobs::provider_ids(project, &job_ids)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let jobs_without_decision = jobs_without_decisions(project)?;
    let mut records: Vec<DecisionRecord> = Vec::with_capacity(stored.len());
    for row in stored {
        let job_status = row
            .job_id
            .as_deref()
            .and_then(|job_id| job_rows.get(job_id))
            .map(|job| job.status.clone());
        records.push(row.decode(job_status)?);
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
        // still exists and how it ended; those rows were read in bulk above.
        let job = record
            .job_id
            .as_deref()
            .and_then(|job_id| job_rows.get(job_id));
        let outcome = job
            .map(|job| JobOutcome::from_status(&job.status))
            .unwrap_or(JobOutcome::Unknown);
        // A judgement is counted only while it can be attributed to a real,
        // successful output. One whose job was deleted, never succeeded or was
        // never linked is evidence of an invalid association — not an
        // acceptance and not a rejection — so it is counted apart.
        match classify_output(record.output_evaluation, job) {
            OutputClass::Unreviewed => outputs.unreviewed += 1,
            OutputClass::Unknown => outputs.unknown += 1,
            OutputClass::Accepted => outputs.accepted += 1,
            OutputClass::Rejected => outputs.rejected += 1,
            OutputClass::Unattributable => outputs.invalid += 1,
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
        let attempt = job.is_some_and(|job| job.attempt_count > 1 && outcome.terminal());
        if attempt {
            retried += 1;
        }
        if let Some(duration) = job.and_then(duration) {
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
    let latency = crate::latency_evidence::report(project)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let retries = crate::retry_evidence::report(project)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let cost = crate::cost_evidence::report(project)
        .map_err(|error| FeedbackError::Database(error.to_string()))?;
    let calibration = crate::calibration_evidence::report(&records, &job_rows, now_ms);
    let replay = crate::offline_replay::report(&records, &job_rows, now_ms);
    let shadow_ranking = crate::shadow_ranking::report(&records, &job_rows, now_ms);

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
        health: evidence_health(&records, &job_rows, &job_providers),
        coverage: coverage(&records, &job_rows, &job_providers, jobs_without_decision),
        latency,
        retries,
        cost,
        calibration,
        replay,
        shadow_ranking,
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
        let (_probe_server, probe_config, probe_evidence) =
            crate::image_generation::verified_local_probe_for_tests(None);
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
                    checkpoint: None,
                    intent: crate::image_generation::ImageIntent::ConceptArt,
                },
                provider_id: Some("local.a1111".into()),
            },
            &probe_evidence,
            &probe_config,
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
    fn the_quality_report_carries_read_only_calibration_evidence() {
        let (_dir, project) = project();
        let _job = settled_job(&project, DECISION);
        let report = super::report(&project, 3_000).unwrap();
        let calibration = &report.calibration;
        assert_eq!(
            calibration.semantics.scale,
            crate::calibration_evidence::ConfidenceScale::Ordinal
        );
        assert!(!calibration.semantics.probabilistic);
        assert_eq!(calibration.coverage.decisions, 1);
        assert!(calibration.coverage.reconciles());
        assert_eq!(
            calibration
                .levels
                .iter()
                .map(|level| level.decisions)
                .sum::<i64>(),
            calibration.coverage.recognized_confidence
        );
        // The decision was recorded before any outcome existed, so the report
        // is descriptive evidence only and cannot have altered it.
        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(stored.selection, Selection::Recommended);
    }

    /// Phase 2A.20 — the quality report carries the offline replay, and replay
    /// neither rewrites the decision it reads nor reaches any live path.
    #[test]
    fn the_quality_report_carries_an_isolated_offline_replay() {
        let (_dir, project) = project();
        let job = settled_job(&project, DECISION);
        let report = super::report(&project, 3_000).unwrap();
        let replay = &report.replay;
        assert!(replay.read_only);
        assert!(!replay.live_influence);
        assert!(replay.deterministic);
        assert_eq!(replay.coverage.decisions, 1);
        assert!(replay.coverage.reconciles());
        // The recommendation's conclusion follows from its recorded evidence;
        // its ranking was never stored, so it is not called fully replayed.
        assert_eq!(
            replay.decisions[0].integrity,
            crate::offline_replay::ReplayIntegrity::PartiallyReplayable
        );
        assert_eq!(
            replay.decisions[0].outcome_state,
            crate::offline_replay::ReplayOutcomeState::Succeeded
        );
        assert_eq!(
            replay.decisions[0].recorded_outcome, "recommended",
            "replay must report the stored outcome, never invent a new one"
        );
        // Read-only: the stored decision, its selection and its link are as the
        // lifecycle left them.
        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(stored.selection, Selection::Recommended);
        assert_eq!(stored.job_id.as_deref(), Some(job.job_id.as_str()));
        assert_eq!(stored.confidence, "high");
    }

    /// Phase 2A.21 — the quality report carries the shadow evaluation, and it
    /// changes neither the stored decision nor anything the Brain routes on.
    #[test]
    fn the_quality_report_carries_an_isolated_shadow_ranking() {
        let (_dir, project) = project();
        let job = settled_job(&project, DECISION);
        let report = super::report(&project, 3_000).unwrap();
        let shadow = &report.shadow_ranking;
        assert!(shadow.read_only);
        assert!(!shadow.live_influence);
        assert!(!shadow.production_ranking_changed);
        assert!(shadow.deterministic);
        assert_eq!(shadow.coverage.decisions, 1);
        assert!(shadow.coverage.reconciles());
        // One decision with two candidates is rankable, but it has no earlier
        // evidence, so no shadow strategy may invent an order for it.
        assert_eq!(shadow.coverage.rankable, 1);
        assert_eq!(
            shadow.status,
            crate::shadow_ranking::ShadowStatus::InsufficientEvidence
        );
        assert!(shadow.results.iter().all(|result| result.comparisons == 0));
        assert!(!shadow.sufficient_for_investigation);
        assert!(
            shadow
                .decisions
                .iter()
                .flat_map(|decision| decision.candidates.iter())
                .all(|candidate| candidate.prior_success.is_none()),
            "absent history must stay absent, never become a zero rate"
        );
        // Read-only: the stored decision and its link are untouched.
        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(stored.selection, Selection::Recommended);
        assert_eq!(stored.job_id.as_deref(), Some(job.job_id.as_str()));
        assert_eq!(stored.summary.candidates.len(), 2);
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

    /// Create an image job, link it to `decision`, and give it a lifecycle state.
    fn linked_job_in(
        project: &ProjectState,
        decision: &str,
        status: &str,
        started: bool,
        completed: bool,
    ) -> JobInfo {
        let job = image_job(project);
        record(project, decision, TaskCategory::TextToImage);
        select_recommended(project, decision);
        link_job(project, decision, &job.job_id, 2_000).unwrap();
        set_job(project, &job.job_id, status, 1, started, completed);
        job
    }

    #[test]
    fn coverage_of_an_empty_project_is_unavailable_not_zero() {
        let (_dir, project) = project();
        let report = super::report(&project, 1_000).unwrap();
        let coverage = &report.coverage;
        assert_eq!(coverage.decisions, 0);
        assert_eq!(coverage.provider.status, CoverageStatus::Unavailable);
        assert_eq!(coverage.provider.ratio.percent, None, "0 of 0 is not 0 %");
        assert_eq!(coverage.model.status, CoverageStatus::Unavailable);
        assert_eq!(coverage.correlation.status, CoverageStatus::Unavailable);
        assert_eq!(coverage.outcomes.status, CoverageStatus::Unavailable);
        assert_eq!(coverage.duration.status, CoverageStatus::Unavailable);
        assert_eq!(coverage.outputs.status, CoverageStatus::Unavailable);
        assert!(coverage.by_task.is_empty());
        assert!(
            coverage
                .notes
                .iter()
                .any(|note| note.contains("No routing decisions"))
        );
    }

    #[test]
    fn a_decision_without_a_choice_is_not_counted_as_a_coverage_gap() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let coverage = super::report(&project, 2_000).unwrap().coverage;
        assert_eq!(coverage.provider.not_recorded, 1);
        assert_eq!(coverage.provider.eligible(), 0);
        assert_eq!(coverage.provider.status, CoverageStatus::Unavailable);
        assert_eq!(coverage.model.not_recorded, 1);
        assert_eq!(coverage.outputs.no_reviewable_output, 1);
        assert_eq!(coverage.by_task[0].provider_not_recorded, 1);
    }

    #[test]
    fn verified_and_unknown_model_identities_are_counted_separately() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let mut unnamed = recommendation(TaskCategory::TextToImage);
        unnamed.alternatives = vec![candidate("cloud.gemini", None, 2, true)];
        super::record(&project, DECISION_B, &unnamed, 1_000).unwrap();
        super::select(
            &project,
            DECISION_B,
            Selection::Alternative,
            Some("cloud.gemini"),
            None,
            2_000,
        )
        .unwrap();

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.provider.verified, 2);
        assert_eq!(coverage.provider.eligible(), 2);
        assert_eq!(coverage.model.verified, 1);
        assert_eq!(coverage.model.unknown, 1, "an unnamed model stays unknown");
        assert_eq!(coverage.model.eligible(), 2);
        assert_eq!(coverage.model.ratio.percent, Some(50));
        assert_eq!(coverage.model.status, CoverageStatus::InsufficientData);
    }

    /// Replace the stored evidence summary, simulating a record written before
    /// candidate snapshots were kept.
    fn strip_candidates(project: &ProjectState, decision: &str) {
        let empty = DecisionSummary {
            scored: Vec::new(),
            candidates: Vec::new(),
            blocked_count: 0,
            reasons: Vec::new(),
            unknowns: Vec::new(),
            snapshot_age_ms: 0,
            snapshot_stale: false,
            snapshot_available: false,
            models_discovered: false,
        };
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE routing_decisions SET record_json=?2 WHERE decision_id=?1",
                    rusqlite::params![decision, serde_json::to_string(&empty).unwrap()],
                )
            })
            .unwrap();
    }

    #[test]
    fn evidence_without_a_candidate_snapshot_is_unverifiable_not_invalid() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        strip_candidates(&project, DECISION);

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.provider.unverifiable, 1);
        assert_eq!(
            coverage.provider.invalid, 0,
            "nothing contradicts the record"
        );
        assert_eq!(coverage.provider.eligible(), 1);
        assert_eq!(coverage.provider.ratio.percent, Some(0));
        assert_eq!(coverage.model.unverifiable, 1);
    }

    #[test]
    fn an_identity_outside_the_snapshot_is_invalid() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE routing_decisions SET selected_provider_id='local.ghost' WHERE decision_id=?1",
                    [DECISION],
                )
            })
            .unwrap();

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.provider.invalid, 1);
        assert_eq!(coverage.provider.verified, 0);
        assert_eq!(coverage.model.unverifiable, 1, "model follows its provider");
        assert_eq!(coverage.provider.ratio.percent, Some(0));
    }

    #[test]
    fn correlation_separates_verified_unlinked_and_deleted() {
        let (_dir, project) = project();
        let job = linked_job_in(&project, DECISION, "completed", true, true);
        record(&project, DECISION_B, TaskCategory::TextToImage);
        select_recommended(&project, DECISION_B);
        let third = linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e71",
            "completed",
            true,
            true,
        );
        project
            .with_db(|db| db.execute("DELETE FROM jobs WHERE job_id=?1", [&third.job_id]))
            .unwrap();
        assert!(job.job_id != third.job_id);

        let coverage = super::report(&project, 4_000).unwrap().coverage;
        assert_eq!(coverage.correlation.linked_verified, 1);
        assert_eq!(coverage.correlation.unlinked, 1);
        assert_eq!(coverage.correlation.deleted_job, 1);
        assert_eq!(coverage.correlation.eligible(), 3);
        assert_eq!(coverage.correlation.ratio.percent, Some(33));
        assert_eq!(
            coverage.outcomes.deleted_job, 1,
            "a deleted job is never a success"
        );
        assert_eq!(coverage.outcomes.succeeded, 1);
    }

    #[test]
    fn a_dismissed_decision_is_not_applicable_for_correlation() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        super::select(&project, DECISION, Selection::Dismissed, None, None, 1_000).unwrap();
        let coverage = super::report(&project, 2_000).unwrap().coverage;
        assert_eq!(coverage.correlation.not_applicable, 1);
        assert_eq!(coverage.correlation.eligible(), 0);
        assert_eq!(coverage.correlation.status, CoverageStatus::Unavailable);
    }

    #[test]
    fn a_link_that_no_longer_matches_its_task_is_unverifiable() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE routing_decisions SET task_category='mesh_processing' WHERE decision_id=?1",
                    [DECISION],
                )
            })
            .unwrap();
        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.correlation.linked_verified, 0);
        assert_eq!(coverage.correlation.unverifiable, 1);
        assert_eq!(coverage.correlation.ratio.percent, Some(0));
    }

    #[test]
    fn outcome_coverage_counts_known_results_and_keeps_gaps_apart() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e72",
            "failed",
            true,
            true,
        );
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e73",
            "cancelled",
            true,
            false,
        );
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e74",
            "running",
            true,
            false,
        );

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.outcomes.succeeded, 1);
        assert_eq!(coverage.outcomes.failed, 1);
        assert_eq!(coverage.outcomes.cancelled, 1);
        assert_eq!(coverage.outcomes.non_terminal, 1);
        assert_eq!(coverage.outcomes.unknown, 0);
        assert_eq!(coverage.outcomes.eligible(), 3, "a running job is pending");
        assert_eq!(coverage.outcomes.ratio.percent, Some(100));
        assert_eq!(coverage.outcomes.status, CoverageStatus::InsufficientData);
        assert_eq!(coverage.duration.pending, 1);
    }

    #[test]
    fn duration_coverage_separates_valid_missing_and_invalid() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        let missing = linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e75",
            "completed",
            true,
            true,
        );
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET started_at_ms=NULL, completed_at_ms=NULL WHERE job_id=?1",
                    [&missing.job_id],
                )
            })
            .unwrap();
        let invalid = linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e76",
            "completed",
            true,
            true,
        );
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET started_at_ms=6000, completed_at_ms=1000 WHERE job_id=?1",
                    [&invalid.job_id],
                )
            })
            .unwrap();

        let coverage = super::report(&project, 4_000).unwrap().coverage;
        assert_eq!(coverage.duration.valid, 1);
        assert_eq!(coverage.duration.missing, 1);
        assert_eq!(coverage.duration.invalid, 1);
        assert_eq!(coverage.duration.eligible(), 3);
        assert_eq!(coverage.duration.ratio.percent, Some(33));
    }

    #[test]
    fn output_review_coverage_only_counts_reviewable_outputs() {
        let (_dir, project) = project();
        let reviewed = linked_job_in(&project, DECISION, "completed", true, true);
        super::feedback(
            &project,
            DECISION,
            OutputEvaluation::Accepted,
            None,
            None,
            3_000,
        )
        .unwrap();
        let unreviewed = linked_job_in(&project, DECISION_B, "completed", true, true);
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e77",
            "running",
            true,
            false,
        );
        assert!(reviewed.job_id != unreviewed.job_id);

        let report = super::report(&project, 4_000).unwrap();
        let coverage = &report.coverage;
        assert_eq!(coverage.outputs.reviewed, 1);
        assert_eq!(coverage.outputs.accepted, 1);
        assert_eq!(coverage.outputs.unreviewed, 1);
        assert_eq!(
            coverage.outputs.no_reviewable_output, 1,
            "a running job has nothing to review"
        );
        assert_eq!(coverage.outputs.eligible(), 2);
        assert_eq!(coverage.outputs.ratio.percent, Some(50));
        assert_eq!(
            report.outputs.unreviewed, 2,
            "the metric counts decisions, the coverage ratio counts reviewable outputs"
        );
        assert_eq!(report.outputs.accepted, 1);
    }

    #[test]
    fn an_unknown_model_keeps_its_own_stratum() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let mut unnamed = recommendation(TaskCategory::TextToImage);
        unnamed.alternatives = vec![candidate("cloud.gemini", None, 2, true)];
        super::record(&project, DECISION_B, &unnamed, 1_000).unwrap();
        super::select(
            &project,
            DECISION_B,
            Selection::Alternative,
            Some("cloud.gemini"),
            None,
            2_000,
        )
        .unwrap();

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        let task = &coverage.by_task[0];
        assert_eq!(task.task_category, "text_to_image");
        assert_eq!(task.provider_verified, 2);
        let cloud = task
            .providers
            .iter()
            .find(|provider| provider.provider_id == "cloud.gemini")
            .unwrap();
        assert_eq!(cloud.unknown_model_identities, 1);
        assert_eq!(cloud.verified_model_identities, 0);
        assert_eq!(cloud.models.len(), 1);
        assert_eq!(cloud.models[0].model_id, None, "unknown stays unknown");
        assert!(
            !cloud
                .models
                .iter()
                .any(|model| model.model_id.as_deref().is_some_and(str::is_empty)),
            "no empty placeholder model id"
        );
        let local = task
            .providers
            .iter()
            .find(|provider| provider.provider_id == "local.a1111")
            .unwrap();
        assert_eq!(local.verified_model_identities, 1);
        assert_eq!(
            local.models[0].model_id.as_deref(),
            Some("sdxl.safetensors")
        );
    }

    #[test]
    fn task_strata_are_never_pooled() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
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

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.by_task.len(), 2);
        let image = coverage
            .by_task
            .iter()
            .find(|task| task.task_category == "text_to_image")
            .unwrap();
        let mesh = coverage
            .by_task
            .iter()
            .find(|task| task.task_category == "mesh_processing")
            .unwrap();
        assert_eq!(image.providers.len(), 1);
        assert_eq!(image.providers[0].provider_id, "local.a1111");
        assert_eq!(mesh.providers.len(), 1);
        assert_eq!(mesh.providers[0].provider_id, "cloud.gemini");
        assert_eq!(image.provider_verified, 1);
        assert_eq!(mesh.provider_verified, 1);
    }

    #[test]
    fn coverage_counts_stay_within_their_bounds() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        record(&project, DECISION_B, TaskCategory::TextToImage);
        select_recommended(&project, DECISION_B);
        record(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e78",
            TaskCategory::TextToImage,
        );
        super::select(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e78",
            Selection::Dismissed,
            None,
            None,
            2_000,
        )
        .unwrap();
        record(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e79",
            TaskCategory::TextToImage,
        );

        let coverage = super::report(&project, 3_000).unwrap().coverage;
        assert_eq!(coverage.decisions, 4);
        assert_eq!(
            coverage.provider.eligible() + coverage.provider.not_recorded,
            coverage.decisions,
            "every decision lands in exactly one identity bucket"
        );
        assert_eq!(
            coverage.correlation.eligible() + coverage.correlation.not_applicable,
            coverage.decisions
        );
        for metric in [&coverage.provider, &coverage.model] {
            assert!(metric.ratio.numerator <= metric.ratio.denominator);
            assert!(metric.ratio.percent.unwrap_or(0) <= 100);
        }
        for dimension in [
            coverage.correlation.ratio.clone(),
            coverage.outcomes.ratio.clone(),
            coverage.duration.ratio.clone(),
            coverage.outputs.ratio.clone(),
        ] {
            assert!(dimension.numerator <= dimension.denominator);
            assert!(dimension.percent.unwrap_or(0) <= 100);
        }
    }

    #[test]
    fn coverage_reports_jobs_that_have_no_decision() {
        let (_dir, project) = project();
        image_job(&project);
        let coverage = super::report(&project, 2_000).unwrap().coverage;
        assert_eq!(coverage.decisions, 0);
        assert_eq!(coverage.jobs_without_decision, 1);
        assert!(
            coverage
                .notes
                .iter()
                .any(|note| note.contains("no routing decision"))
        );
    }

    #[test]
    fn coverage_serializes_with_the_frontend_field_names_and_no_prompt() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        let json = serde_json::to_value(super::report(&project, 3_000).unwrap()).unwrap();
        let coverage = &json["coverage"];
        for key in [
            "decisions",
            "provider",
            "model",
            "correlation",
            "outcomes",
            "duration",
            "outputs",
            "jobsWithoutDecision",
            "byTask",
            "notes",
        ] {
            assert!(coverage.get(key).is_some(), "missing coverage.{key}");
        }
        for key in [
            "verified",
            "unknown",
            "unverifiable",
            "invalid",
            "notRecorded",
            "ratio",
            "status",
        ] {
            assert!(
                coverage["provider"].get(key).is_some(),
                "missing provider.{key}"
            );
        }
        assert_eq!(coverage["provider"]["status"], "insufficient_data");
        assert_eq!(coverage["correlation"]["linkedVerified"], 1);
        assert_eq!(coverage["byTask"][0]["taskCategory"], "text_to_image");
        let task = &coverage["byTask"][0];
        assert!(task["providers"][0].get("models").is_some());
        assert!(
            !json.to_string().contains("a lighthouse"),
            "no prompt may reach the report"
        );
    }

    #[test]
    fn repeated_reporting_is_stable_and_does_not_double_count() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        let first = super::report(&project, 3_000).unwrap();
        let second = super::report(&project, 3_000).unwrap();
        assert_eq!(first.coverage, second.coverage);
        assert_eq!(first.coverage.provider.verified, 1);
        assert_eq!(first.coverage.provider.eligible(), 1);
        assert_eq!(first.coverage.correlation.linked_verified, 1);
    }
    // -----------------------------------------------------------------------
    // Phase 2A.25 — real-world evidence pipeline readiness
    // -----------------------------------------------------------------------

    #[test]
    fn a_repeated_record_write_is_idempotent_and_never_rewrites_history() {
        let (_dir, project) = project();
        let first = record(&project, DECISION, TaskCategory::TextToImage);
        let second = record(&project, DECISION, TaskCategory::TextToImage);
        assert_eq!(first.decision_id, second.decision_id);
        assert_eq!(first.summary, second.summary);
        assert_eq!(first.decided_at_ms, second.decided_at_ms);
        let rows: i64 = project
            .with_db(|db| {
                db.query_row("SELECT COUNT(*) FROM routing_decisions", [], |row| {
                    row.get(0)
                })
            })
            .unwrap();
        assert_eq!(rows, 1, "a retried write cannot duplicate the decision");

        // A retry must not erase what the user has already recorded.
        select_recommended(&project, DECISION);
        let retried = record(&project, DECISION, TaskCategory::TextToImage);
        assert_eq!(retried.selection, Selection::Recommended);
        assert_eq!(
            retried.selected.as_ref().unwrap().provider_id,
            "local.a1111"
        );
    }

    #[test]
    fn a_different_record_under_the_same_id_is_refused() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let mut other = recommendation(TaskCategory::TextToImage);
        other.reasons = vec!["a different decision".into()];
        let error = super::record(&project, DECISION, &other, 1_700_000_000_000).unwrap_err();
        assert!(error.to_string().contains("different evidence"));
        let stored = read(&project, DECISION).unwrap().unwrap();
        assert_eq!(
            stored.summary.reasons,
            vec!["sdxl.safetensors matches text to image".to_string()]
        );
    }

    #[test]
    fn linkable_jobs_offers_only_real_matching_unlinked_jobs() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        assert!(
            linkable_jobs(&project, DECISION).unwrap().is_empty(),
            "no choice has been recorded yet"
        );
        select_recommended(&project, DECISION);
        let job = image_job(&project);
        let candidates = linkable_jobs(&project, DECISION).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].job_id, job.job_id);
        assert!(!candidates[0].terminal);
        assert_eq!(candidates[0].provider_id.as_deref(), Some("local.a1111"));
        link_job(&project, DECISION, &job.job_id, 2_000).unwrap();
        assert!(
            linkable_jobs(&project, DECISION).unwrap().is_empty(),
            "an attributed job is never offered again"
        );
    }

    #[test]
    fn linkable_jobs_never_cross_task_or_provider() {
        let (_dir, project) = project();
        // A text-to-3D decision cannot be attributed to an image job.
        record(&project, DECISION, TaskCategory::TextTo3d);
        super::select(
            &project,
            DECISION,
            Selection::Recommended,
            Some("local.a1111"),
            Some("sdxl.safetensors"),
            1_000,
        )
        .unwrap();
        let _job = image_job(&project);
        assert!(linkable_jobs(&project, DECISION).unwrap().is_empty());

        record(&project, DECISION_B, TaskCategory::TextToImage);
        super::select(
            &project,
            DECISION_B,
            Selection::Dismissed,
            None,
            None,
            1_000,
        )
        .unwrap();
        assert!(linkable_jobs(&project, DECISION_B).unwrap().is_empty());
    }

    #[test]
    fn evidence_health_counts_each_exclusion_once() {
        let (_dir, project) = project();
        // No choice recorded.
        record(&project, DECISION, TaskCategory::TextToImage);
        // Chosen, but no job attributed.
        record(&project, DECISION_B, TaskCategory::TextToImage);
        select_recommended(&project, DECISION_B);
        // Complete, unfinished and failed executions.
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e62",
            "completed",
            true,
            true,
        );
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e63",
            "running",
            true,
            false,
        );
        linked_job_in(
            &project,
            "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e64",
            "failed",
            true,
            true,
        );

        let health = super::report(&project, 4_000).unwrap().health;
        assert_eq!(health.decisions, 5);
        assert_eq!(health.no_choice, 1);
        assert_eq!(health.not_linked, 1);
        assert_eq!(health.unfinished, 1);
        assert_eq!(health.complete, 2);
        assert_eq!(health.incomplete, 3);
        assert_eq!(health.outcome_attributable, 2);
        assert_eq!(health.learning_eligible, 2);
        assert!(health.reconciles());
        assert_eq!(health.latest_decided_at_ms, Some(1_700_000_000_000));
    }

    #[test]
    fn a_selected_but_unexecuted_choice_is_never_a_failure() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let report = super::report(&project, 4_000).unwrap();
        assert_eq!(report.health.not_linked, 1);
        assert_eq!(report.health.learning_eligible, 0);
        assert_eq!(report.outcomes.failed, 0);
        assert_eq!(report.outcomes.succeeded, 0);
    }

    #[test]
    fn a_deleted_job_is_counted_apart_and_never_attributed() {
        let (_dir, project) = project();
        let job = linked_job_in(&project, DECISION, "completed", true, true);
        project
            .with_db(|db| db.execute("DELETE FROM jobs WHERE job_id=?1", [&job.job_id]))
            .unwrap();
        let health = super::report(&project, 4_000).unwrap().health;
        assert_eq!(health.job_deleted, 1);
        assert_eq!(health.complete, 0);
        assert_eq!(health.outcome_attributable, 0);
        assert!(health.reconciles());
    }

    #[test]
    fn an_unverified_provider_identity_is_not_complete() {
        let (_dir, project) = project();
        let job = linked_job_in(&project, DECISION, "completed", true, true);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET payload_json = json_set(payload_json, '$.providerId', 'cloud.gemini') WHERE job_id=?1",
                    [&job.job_id],
                )
            })
            .unwrap();
        let health = super::report(&project, 4_000).unwrap().health;
        assert_eq!(health.unverifiable_identity, 1);
        assert_eq!(health.complete, 0);
        assert_eq!(health.learning_eligible, 0);
        assert!(health.reconciles());
    }

    #[test]
    fn a_record_without_score_components_is_never_complete() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        let mut summary = read(&project, DECISION).unwrap().unwrap().summary;
        summary.scored.clear();
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE routing_decisions SET record_json=?2 WHERE decision_id=?1",
                    rusqlite::params![DECISION, serde_json::to_string(&summary).unwrap()],
                )
            })
            .unwrap();
        let health = super::report(&project, 4_000).unwrap().health;
        assert_eq!(health.missing_scores, 1);
        assert_eq!(health.complete, 0);
        assert_eq!(health.learning_eligible, 0);
        assert!(health.reconciles());
    }

    #[test]
    fn evidence_health_of_an_empty_project_says_nothing_was_recorded() {
        let (_dir, project) = project();
        let health = super::report(&project, 1_000).unwrap().health;
        assert_eq!(health.decisions, 0);
        assert_eq!(health.complete, 0);
        assert_eq!(health.latest_decided_at_ms, None);
        assert!(health.reconciles());
    }

    #[test]
    fn evidence_health_is_deterministic_for_the_same_evidence() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        let first = super::report(&project, 4_000).unwrap().health;
        let second = super::report(&project, 9_000).unwrap().health;
        assert_eq!(first, second);
    }

    #[test]
    fn a_linked_decision_never_accepts_a_second_job() {
        let (_dir, project) = project();
        let first = linked_job_in(&project, DECISION, "completed", true, true);
        let second = image_job(&project);
        let error = super::link_job(&project, DECISION, &second.job_id, 3_000).unwrap_err();
        assert!(error.to_string().contains("already linked"), "{error}");
        assert_eq!(
            super::read(&project, DECISION).unwrap().unwrap().job_id,
            Some(first.job_id)
        );
    }

    #[test]
    fn the_integrity_audit_reports_a_child_mismatch_without_writing() {
        let (_dir, project) = project();
        let job = linked_job_in(&project, DECISION, "completed", true, true);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE routing_decisions SET updated_at_ms=9999999999999 WHERE decision_id=?1",
                    [DECISION],
                )
            })
            .unwrap();
        let before = super::read(&project, DECISION).unwrap().unwrap();
        let source = super::inspection_source(&project).unwrap();
        let duplicates = crate::evidence_integrity::duplicate_job_links(&project).unwrap();
        assert!(
            duplicates.is_empty(),
            "the unique index prevents duplicates"
        );
        let report = crate::evidence_integrity::audit(
            &source.records,
            &source.jobs,
            &source.job_providers,
            &duplicates,
            9_999_999_999_999,
            source.scan_limit,
            source.scan_truncated,
        );
        assert!(report.read_only);
        assert!(
            !report
                .findings
                .iter()
                .any(|finding| finding.kind == "job_provider_mismatch")
        );

        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET payload_json=json_set(payload_json, '$.providerId', 'cloud.other') WHERE job_id=?1",
                    [&job.job_id],
                )
            })
            .unwrap();
        let source = super::inspection_source(&project).unwrap();
        let report = crate::evidence_integrity::audit(
            &source.records,
            &source.jobs,
            &source.job_providers,
            &duplicates,
            9_999_999_999_999,
            source.scan_limit,
            source.scan_truncated,
        );
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.kind == "job_provider_mismatch")
        );
        let after = super::read(&project, DECISION).unwrap().unwrap();
        assert_eq!(after.job_id, before.job_id);
        assert_eq!(after.updated_at_ms, before.updated_at_ms);
    }

    #[test]
    fn a_choice_outside_the_candidate_list_cannot_be_linked() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE routing_decisions SET selected_provider_id='local.ghost' WHERE decision_id=?1",
                    [DECISION],
                )
            })
            .unwrap();
        let job = image_job(&project);
        let error = super::link_job(&project, DECISION, &job.job_id, 2_500).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not one of this decision's candidates"),
            "{error}"
        );
        assert!(
            super::read(&project, DECISION)
                .unwrap()
                .unwrap()
                .job_id
                .is_none(),
            "a refused link must write nothing"
        );
    }

    #[test]
    fn attribution_candidates_list_real_jobs_without_linking_them() {
        let (_dir, project) = project();
        record(&project, DECISION, TaskCategory::TextToImage);
        select_recommended(&project, DECISION);
        let _job = image_job(&project);
        let report = super::attribution_candidates(&project, DECISION).unwrap();
        assert_eq!(report.scanned, 1);
        assert_eq!(report.candidates.len(), 1);
        assert!(!report.truncated);
        assert!(
            report.candidates[0].linkable || report.candidates[0].reason.is_some(),
            "every candidate either fits or carries a reason"
        );
        assert!(
            super::read(&project, DECISION)
                .unwrap()
                .unwrap()
                .job_id
                .is_none(),
            "inspecting candidates must not link one"
        );
    }

    #[test]
    fn an_already_linked_decision_refuses_candidate_inspection() {
        let (_dir, project) = project();
        linked_job_in(&project, DECISION, "completed", true, true);
        let error = super::attribution_candidates(&project, DECISION).unwrap_err();
        assert!(error.to_string().contains("already linked"), "{error}");
    }

    #[test]
    fn attribution_reasons_are_specific_and_shared_with_linking() {
        let selected = Identity {
            provider_id: "local.a1111".into(),
            model_id: Some("sdxl.safetensors".into()),
        };
        assert!(
            super::attribution_blocker(
                "image.generate",
                "text_to_image",
                &selected,
                Some("local.a1111"),
                Some("sdxl.safetensors")
            )
            .is_none()
        );
        assert!(
            super::attribution_blocker(
                "model3d.processing",
                "text_to_image",
                &selected,
                Some("local.a1111"),
                None
            )
            .unwrap()
            .contains("but the decision is for")
        );
        assert!(
            super::attribution_blocker(
                "image.generate",
                "text_to_image",
                &selected,
                Some("cloud.gemini"),
                None
            )
            .unwrap()
            .contains("not the selected provider")
        );
        assert!(
            super::attribution_blocker("image.generate", "text_to_image", &selected, None, None)
                .unwrap()
                .contains("does not name a provider")
        );
        assert!(
            super::attribution_blocker(
                "image.generate",
                "text_to_image",
                &selected,
                Some("local.a1111"),
                Some("other.safetensors")
            )
            .unwrap()
            .contains("ran model")
        );
    }

    #[test]
    fn the_health_view_carries_no_prompt_or_secret() {
        let (_dir, project) = project();
        let _job = linked_job_in(&project, DECISION, "completed", true, true);
        let health = super::report(&project, 4_000).unwrap().health;
        let json = serde_json::to_string(&health).unwrap();
        assert!(!json.contains("lighthouse"));
        assert!(!json.contains("prompt"));
        assert!(!json.contains("api_key"));
        assert!(!json.contains("payload"));
        assert!(!json.contains("authorization"));
    }
}

/// Phase 2A.16 — latency is read from the same stored rows the rest of the
/// report reads, and no duration is invented when the evidence cannot carry one.
#[cfg(test)]
mod latency_report_tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Latency").unwrap();
        (dir, project)
    }

    fn diagnostic(project: &ProjectState) -> jobs::JobInfo {
        jobs::create(
            project,
            jobs::CreateDiagnosticJobInput {
                duration_ms: 10,
                failure_mode: jobs::FailureMode::None,
                max_attempts: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_queued_job_is_pending_rather_than_zero_latency() {
        let (_dir, project) = project();
        let job = diagnostic(&project);
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        assert_eq!(report.latency.jobs, 1);
        assert_eq!(job.status, "queued");
        assert_eq!(report.latency.queue.samples, 0);
        assert_eq!(report.latency.queue.pending, 1);
        assert!(report.latency.queue.distribution.is_none());
        assert_eq!(report.latency.execution.pending, 1);
        assert_eq!(report.latency.by_task.len(), 1);
        assert_eq!(report.latency.by_task[0].task, "diagnostic.delay");
        assert_eq!(report.latency.by_task[0].queue.samples, 0);
        // A job with no provider stays out of the provider strata.
        assert!(report.latency.by_provider.is_empty());
    }

    #[test]
    fn a_backwards_timestamp_is_counted_invalid_and_kept_out_of_the_stats() {
        let (_dir, project) = project();
        let job = diagnostic(&project);
        {
            let db = project.db.lock().unwrap();
            db.execute(
                "UPDATE jobs SET status='completed', attempt_count=1,
                        started_at_ms=created_at_ms-5000,
                        completed_at_ms=created_at_ms+1000
                  WHERE job_id=?1",
                [&job.job_id],
            )
            .unwrap();
        }
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        assert_eq!(report.latency.queue.samples, 0);
        assert_eq!(report.latency.queue.invalid, 1);
        assert_eq!(report.latency.execution.samples, 1);
        assert!(report.latency.execution.distribution.is_none());
        assert_eq!(report.latency.end_to_end.samples, 1);
        // The rest of the report is unaffected by the added dimension.
        assert_eq!(report.decisions, 0);
        assert_eq!(report.coverage.decisions, 0);
    }

    #[test]
    fn the_latency_report_serializes_without_prompt_or_payload() {
        let (_dir, project) = project();
        let _job = diagnostic(&project);
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        let json = serde_json::to_string(&report).unwrap();
        let latency = serde_json::to_string(&report.latency).unwrap();
        assert!(json.contains("\"latency\""));
        assert!(latency.contains("\"endToEnd\""));
        assert!(latency.contains("\"stages\""));
        assert!(!latency.contains("prompt"));
        assert!(!latency.contains("payload"));
        assert!(!latency.contains("jobId"));
    }
}

/// Phase 2A.17 — retry evidence is read from the same stored rows, and the
/// report never carries a prompt, payload or identifier.
#[cfg(test)]
mod retry_report_tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Retries").unwrap();
        (dir, project)
    }

    fn diagnostic(project: &ProjectState) -> jobs::JobInfo {
        jobs::create(
            project,
            jobs::CreateDiagnosticJobInput {
                duration_ms: 10,
                failure_mode: jobs::FailureMode::None,
                max_attempts: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_finished_job_between_attempts_is_reported_as_exhausted_not_guessed() {
        let (_dir, project) = project();
        let job = diagnostic(&project);
        {
            let db = project.db.lock().unwrap();
            db.execute(
                "UPDATE jobs SET status='failed', attempt_count=2, max_attempts=2,
                        retryable=1, error_code='DIAGNOSTIC_RETRY_EXHAUSTED'
                  WHERE job_id=?1",
                [&job.job_id],
            )
            .unwrap();
        }
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        assert_eq!(report.retries.jobs, 1);
        assert_eq!(report.retries.eligible, 1);
        assert_eq!(report.retries.retries.jobs_with_retries, 1);
        assert_eq!(report.retries.retries.retries, 1);
        assert_eq!(report.retries.failures.exhausted, 1);
        assert_eq!(report.retries.failures.retryable, 1);
        // No requeue event survives, so the first attempt stays unverified.
        assert_eq!(report.retries.first_attempt.unverified, 1);
        assert_eq!(report.retries.integrity.missing_history_jobs, 1);
        // The addition does not disturb the earlier dimensions.
        assert_eq!(report.decisions, 0);
        assert_eq!(report.latency.jobs, 1);
    }

    #[test]
    fn the_retry_report_serializes_without_prompt_payload_or_identifiers() {
        let (_dir, project) = project();
        let _job = diagnostic(&project);
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        let json = serde_json::to_string(&report).unwrap();
        let retry = serde_json::to_string(&report.retries).unwrap();
        assert!(json.contains("\"retries\""));
        assert!(retry.contains("\"retryRate\""));
        assert!(retry.contains("\"firstAttempt\""));
        assert!(!retry.contains("jobId"));
        assert!(!retry.contains("prompt"));
        assert!(!retry.contains("payload"));
        assert!(!retry.contains("errorCode"));
    }
}

/// Phase 2A.18 — cost evidence reads the same stored rows, reports actual cost
/// as unavailable rather than zero, and carries no identifier or payload.
#[cfg(test)]
mod cost_report_tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Costs").unwrap();
        (dir, project)
    }

    fn diagnostic(project: &ProjectState) -> jobs::JobInfo {
        jobs::create(
            project,
            jobs::CreateDiagnosticJobInput {
                duration_ms: 10,
                failure_mode: jobs::FailureMode::None,
                max_attempts: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_store_with_no_financial_records_reports_cost_unavailable() {
        let (_dir, project) = project();
        let job = diagnostic(&project);
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        assert_eq!(job.status, "queued");
        assert_eq!(report.cost.population.jobs, 1);
        assert_eq!(report.cost.population.missing, 1);
        assert_eq!(report.cost.population.with_verified_cost, 0);
        assert!(!report.cost.source_available);
        assert!(report.cost.actual.is_empty());
        assert_eq!(
            report.cost.coverage.state,
            crate::cost_evidence::CostCoverageState::NoSource
        );
        assert_eq!(report.cost.queries, crate::cost_evidence::COST_QUERY_COUNT);
        // Nothing was invented, and the earlier dimensions still read the job.
        assert_eq!(report.latency.jobs, 1);
        assert_eq!(report.retries.jobs, 1);
        assert_eq!(report.decisions, 0);
    }

    #[test]
    fn the_cost_report_serializes_without_prompt_or_identifiers() {
        let (_dir, project) = project();
        let _job = diagnostic(&project);
        let report = super::report(&project, 1_700_000_000_000).unwrap();
        let json = serde_json::to_string(&report).unwrap();
        let cost = serde_json::to_string(&report.cost).unwrap();
        assert!(json.contains("\"cost\""));
        assert!(cost.contains("\"sourceAvailable\""));
        assert!(!cost.contains("jobId"));
        assert!(!cost.contains("prompt"));
        assert!(!cost.contains("payload"));
    }
}
